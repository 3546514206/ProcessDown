//! HTTP 服务：axum fallback 手动复刻 Web 版中间件链与全部 /api 契约，
//! 静态资源来自内嵌的 ../web/public（rust-embed），前端代码零改动复用。

use crate::config::{
    read_user_llm_settings, write_user_llm_settings, Config, LlmPatch, LlmRuntime,
};
use crate::export;
use crate::extractor::{auto_fix_mermaid_code, extract_mermaid_code};
use crate::generator::GeneratorService;
use crate::llm::{AbortSignal, ChatMessage, LlmError};
use crate::logger;
use crate::session_store::SessionStore;
use crate::user_store::{now_ms, RegisterError, UserStore};
use crate::welcome;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use axum::response::Response;
use axum::Router;
use chrono::{SecondsFormat, Utc};
use futures_util::{Stream, StreamExt};
use regex::Regex;
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;

const MAX_BODY_SIZE: usize = 1024 * 1024;

#[derive(RustEmbed)]
#[folder = "../web/public"]
struct PublicAssets;

const PROTECTED_USER_ROUTES: [&str; 10] = [
    "/api/generate",
    "/api/generate/stream",
    "/api/regenerate",
    "/api/export/png",
    "/api/session",
    "/api/session/check",
    "/api/sessions",
    "/api/auth/me",
    "/api/auth/logout",
    "/api/settings/llm",
];

struct RateEntry {
    count: i64,
    window_start: i64,
}

pub struct AppState {
    pub config: Config,
    pub generator: GeneratorService,
    pub user_store: UserStore,
    /// 当前生效的 LLM 配置与来源；设置页保存后与 generator 一起热更新。
    pub llm: RwLock<LlmRuntime>,
    rate: Mutex<HashMap<String, RateEntry>>,
    sessions: Mutex<HashMap<String, Arc<SessionStore>>>,
}

impl AppState {
    pub fn new(config: Config) -> Arc<Self> {
        let user_store = UserStore::new(&config);
        let generator = GeneratorService::new(&config);
        let llm = RwLock::new(LlmRuntime::from_config(&config));
        Arc::new(AppState {
            config,
            generator,
            user_store,
            llm,
            rate: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    fn session_store_for(&self, username: &str) -> Arc<SessionStore> {
        let mut map = self.sessions.lock().unwrap();
        if let Some(store) = map.get(username) {
            return store.clone();
        }
        let dir = self.config.users.dir.join(username).join("sessions");
        let store = Arc::new(SessionStore::new(dir, self.config.session.max_history));
        map.insert(username.to_string(), store.clone());
        store
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new().fallback(handle).with_state(state)
}

// ---------------------------------------------------------------------------
// 通用工具
// ---------------------------------------------------------------------------

fn json_resp(status: u16, value: &Value) -> Response {
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(Body::from(value.to_string()))
        .unwrap()
}

fn with_base(mut resp: Response, base: &[(HeaderName, HeaderValue)]) -> Response {
    for (name, value) in base {
        resp.headers_mut().insert(name.clone(), value.clone());
    }
    resp
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn js_to_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn js_parse_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().map(|f| f.trunc() as i64),
        Some(Value::String(s)) => {
            let re = Regex::new(r"^\s*([+-]?\d+)").ok()?;
            re.captures(s).and_then(|c| c[1].parse::<i64>().ok())
        }
        _ => None,
    }
}

fn internal_error(state: &AppState, msg: &str) -> Response {
    logger::error(&format!("Unhandled error: {}", msg));
    if state.config.production {
        json_resp(
            500,
            &json!({"error": "Internal Server Error", "message": "An unexpected error occurred. Please try again later."}),
        )
    } else {
        json_resp(500, &json!({"error": "Error", "message": msg}))
    }
}

// ---------------------------------------------------------------------------
// 中间件
// ---------------------------------------------------------------------------

fn apply_cors(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
    base: &mut Vec<(HeaderName, HeaderValue)>,
) -> Option<Response> {
    let origin = headers.get("origin").and_then(|v| v.to_str().ok())?;
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_url = format!("http://{}", host);
    if origin == origin_url || origin == format!("https://{}", host) {
        return None;
    }
    let allowed_origins = &state.config.cors.origins;
    if allowed_origins.is_empty() {
        return None;
    }
    let normalized = origin.to_lowercase();
    let is_allowed = allowed_origins.iter().any(|allowed| {
        let al = allowed.to_lowercase();
        normalized == al || normalized.ends_with(&al.trim_start_matches('*'))
    });
    if !is_allowed {
        logger::warn(&format!(
            "CORS blocked: origin not in whitelist {} allowed: {:?}",
            origin, allowed_origins
        ));
        return Some(json_resp(
            403,
            &json!({"error": "Forbidden", "message": "Origin not allowed by CORS policy."}),
        ));
    }
    if let Ok(v) = HeaderValue::from_str(origin) {
        base.push((HeaderName::from_static("access-control-allow-origin"), v));
    }
    base.push((
        HeaderName::from_static("access-control-allow-methods"),
        HeaderValue::from_static("GET, POST, OPTIONS"),
    ));
    base.push((
        HeaderName::from_static("access-control-allow-headers"),
        HeaderValue::from_static("Content-Type, X-API-Key, Authorization"),
    ));
    if method == Method::OPTIONS {
        return Some(Response::builder().status(204).body(Body::empty()).unwrap());
    }
    None
}

fn apply_rate_limit(
    state: &AppState,
    addr: &SocketAddr,
    base: &mut Vec<(HeaderName, HeaderValue)>,
) -> Option<Response> {
    if !state.config.rate_limit.enabled {
        return None;
    }
    let ip = addr.ip().to_string();
    let now = now_ms();
    let max = state.config.rate_limit.max_requests;
    let window_ms = state.config.rate_limit.window_ms;
    let (count, window_start) = {
        let mut map = state.rate.lock().unwrap();
        let entry = map.entry(ip.clone()).or_insert(RateEntry {
            count: 0,
            window_start: now,
        });
        if now - entry.window_start > window_ms {
            entry.count = 0;
            entry.window_start = now;
        }
        entry.count += 1;
        (entry.count, entry.window_start)
    };
    let remaining = std::cmp::max(0, max - count);
    base.push((
        HeaderName::from_static("x-ratelimit-limit"),
        HeaderValue::from_str(&max.to_string()).unwrap(),
    ));
    base.push((
        HeaderName::from_static("x-ratelimit-remaining"),
        HeaderValue::from_str(&remaining.to_string()).unwrap(),
    ));
    if count > max {
        logger::warn(&format!("Rate limit exceeded {} count: {}", ip, count));
        let retry_after = ((window_start + window_ms - now) as f64 / 1000.0).ceil() as i64;
        let resp = Response::builder()
            .status(429)
            .header("Content-Type", "application/json")
            .header("Retry-After", retry_after.to_string())
            .body(Body::from(
                json!({
                    "error": "Too Many Requests",
                    "message": "Rate limit exceeded. Please try again later.",
                    "retryAfter": retry_after
                })
                .to_string(),
            ))
            .unwrap();
        return Some(resp);
    }
    None
}

fn check_api_key(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if !state.config.auth.enabled {
        return None;
    }
    let provided = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .filter(|k| !k.is_empty());
    let Some(provided) = provided else {
        logger::warn("Request rejected: missing API key");
        return Some(json_resp(
            401,
            &json!({"error": "Unauthorized", "message": "API key is required. Please provide X-API-Key header."}),
        ));
    };
    if Some(provided) != state.config.auth.api_key.as_deref() {
        logger::warn("Request rejected: invalid API key");
        return Some(json_resp(
            401,
            &json!({"error": "Unauthorized", "message": "Invalid API key."}),
        ));
    }
    None
}

fn check_user_auth(state: &AppState, headers: &HeaderMap) -> Result<String, Response> {
    let header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !header.starts_with("Bearer ") {
        logger::warn("User auth rejected: 缺少登录凭证");
        return Err(json_resp(
            401,
            &json!({"error": "Unauthorized", "message": "缺少登录凭证"}),
        ));
    }
    let token = header["Bearer ".len()..].trim();
    match state.user_store.verify_token(token) {
        Some(username) => Ok(username),
        None => {
            logger::warn("User auth rejected: 登录已失效或凭证无效");
            Err(json_resp(
                401,
                &json!({"error": "Unauthorized", "message": "登录已失效或凭证无效"}),
            ))
        }
    }
}

fn mime_for(ext: &str) -> &'static str {
    match ext {
        "html" => "text/html",
        "css" => "text/css",
        "js" => "application/javascript",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn serve_static(path: &str) -> Response {
    let mut file_path = path.to_string();
    if file_path == "/" {
        file_path = "/index.html".to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in file_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let clean = parts.join("/");
    let Some(asset) = PublicAssets::get(&clean) else {
        return Response::builder()
            .status(404)
            .header("Content-Type", "text/plain")
            .body(Body::from("Not Found"))
            .unwrap();
    };
    let ext = clean
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    let mime = mime_for(&ext);
    let cache = if clean.starts_with("vendor/") {
        "public, max-age=86400"
    } else {
        "no-cache"
    };
    Response::builder()
        .status(200)
        .header("Content-Type", mime)
        .header("Content-Length", asset.data.len().to_string())
        .header("Cache-Control", cache)
        .body(Body::from(asset.data.into_owned()))
        .unwrap()
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

async fn handle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let headers = req.headers().clone();
    let (_parts, body) = req.into_parts();
    let mut base: Vec<(HeaderName, HeaderValue)> = Vec::new();

    if let Some(resp) = apply_cors(&state, &method, &headers, &mut base) {
        return with_base(resp, &base);
    }
    if let Some(resp) = apply_rate_limit(&state, &addr, &mut base) {
        return with_base(resp, &base);
    }

    if !path.starts_with("/api/") {
        let resp = serve_static(&path);
        return with_base(resp, &base);
    }

    if path != "/api/health" && !path.starts_with("/api/auth/") {
        if let Some(resp) = check_api_key(&state, &headers) {
            return with_base(resp, &base);
        }
    }

    if method == Method::POST {
        let content_type = headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !content_type.contains("application/json") {
            return with_base(
                json_resp(
                    415,
                    &json!({"error": "Unsupported Media Type", "message": "Content-Type must be application/json"}),
                ),
                &base,
            );
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    if content_length > MAX_BODY_SIZE as i64 {
        logger::warn(&format!("Request body too large {} size: {}", path, content_length));
        return with_base(
            json_resp(
                413,
                &json!({"error": "Payload Too Large", "message": "Request body exceeds 1MB limit"}),
            ),
            &base,
        );
    }

    let mut parsed_body: Option<Value> = None;
    if method == Method::POST || method == Method::PATCH {
        match axum::body::to_bytes(body, MAX_BODY_SIZE + 1).await {
            Ok(bytes) => {
                if bytes.len() > MAX_BODY_SIZE {
                    return with_base(
                        json_resp(
                            413,
                            &json!({"error": "Payload Too Large", "message": "Request body exceeds 1MB limit"}),
                        ),
                        &base,
                    );
                }
                let text = String::from_utf8_lossy(&bytes);
                if text.is_empty() {
                    parsed_body = Some(json!({}));
                } else {
                    match serde_json::from_str::<Value>(&text) {
                        Ok(v) => parsed_body = Some(v),
                        Err(_) => {
                            return with_base(
                                json_resp(400, &json!({"error": "Invalid JSON", "message": "Invalid JSON"})),
                                &base,
                            )
                        }
                    }
                }
            }
            Err(_) => {
                return with_base(
                    json_resp(
                        413,
                        &json!({"error": "Payload Too Large", "message": "Request body exceeds 1MB limit"}),
                    ),
                    &base,
                );
            }
        }
    }

    let is_protected = PROTECTED_USER_ROUTES.contains(&path.as_str())
        || Regex::new(r"^/api/session/[^/]+/diagram$")
            .unwrap()
            .is_match(&path);
    let mut user: Option<String> = None;
    if is_protected {
        match check_user_auth(&state, &headers) {
            Ok(u) => user = Some(u),
            Err(resp) => return with_base(resp, &base),
        }
    }

    let resp = dispatch(&state, &method, &path, parsed_body.as_ref(), user.as_deref()).await;
    with_base(resp, &base)
}

async fn dispatch(
    state: &Arc<AppState>,
    method: &Method,
    path: &str,
    body: Option<&Value>,
    user: Option<&str>,
) -> Response {
    match path {
        "/api/auth/register" => api_register(state, method, body),
        "/api/auth/login" => api_login(state, method, body),
        "/api/auth/logout" => api_logout(state, method, user),
        "/api/auth/me" => api_me(method, user),
        "/api/sessions" => api_list_sessions(state, method, user),
        "/api/session" => api_create_session(state, method, user),
        "/api/session/check" => api_check_session(state, method, body, user),
        "/api/generate" => api_generate(state, body, user).await,
        "/api/generate/stream" => api_generate_stream(state, body, user).await,
        "/api/regenerate" => api_regenerate(state, body).await,
        "/api/config" => api_config(state),
        "/api/health" => api_health(state).await,
        "/api/settings/llm" => api_llm_settings(state, method, body),
        "/api/export/png" => api_export_png(state, body).await,
        _ => {
            if method == Method::PATCH {
                if let Some(sid) = path
                    .strip_prefix("/api/session/")
                    .and_then(|rest| rest.strip_suffix("/diagram"))
                {
                    if !sid.is_empty() && !sid.contains('/') {
                        return api_patch_diagram(state, method, sid, body, user);
                    }
                }
            }
            json_resp(404, &json!({"error": "Not Found"}))
        }
    }
}

// ---------------------------------------------------------------------------
// 请求校验
// ---------------------------------------------------------------------------

fn validate_generate_request(body: Option<&Value>) -> Result<(), String> {
    let Some(body) = body.filter(|b| !b.is_null()) else {
        return Err("Request body is required".to_string());
    };
    let prompt = body.get("prompt");
    let mermaid = body.get("mermaid");
    let prompt_truthy = prompt.map(js_truthy).unwrap_or(false);
    let mermaid_truthy = mermaid.map(js_truthy).unwrap_or(false);
    let mut errors: Vec<&str> = Vec::new();
    if !prompt_truthy && !mermaid_truthy {
        errors.push("Either \"prompt\" or \"mermaid\" field is required");
    }
    if prompt_truthy && prompt.and_then(|v| v.as_str()).is_none() {
        errors.push("\"prompt\" must be a string");
    }
    if mermaid_truthy && mermaid.and_then(|v| v.as_str()).is_none() {
        errors.push("\"mermaid\" must be a string");
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(", "))
    }
}

fn resolve_welcome_code(body: &Value) -> Result<Option<String>, String> {
    let key_value = match body.get("welcomeKey") {
        None => return Ok(None),
        Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    let Some(key) = key_value.as_str() else {
        return Err("\"welcomeKey\" must be a string".to_string());
    };
    if !welcome::is_valid_welcome_key(key) {
        return Err("\"welcomeKey\" is not a recognized example key".to_string());
    }
    match welcome::load_welcome_code(key) {
        Some(code) => Ok(Some(code)),
        None => Err(format!("welcome code not found for key \"{}\"", key)),
    }
}

fn llm_error_response(err: &LlmError, error_label: &str) -> Value {
    let msg = &err.message;
    let mut message = msg.clone();
    let mut hint = String::new();
    let re_notcfg = Regex::new(r"LLM 未配置").unwrap();
    let re_conn = Regex::new(r"(?i)Request failed|ECONNREFUSED|ENOTFOUND|ECONNRESET|ETIMEDOUT|Request timeout").unwrap();
    let re_api = Regex::new(r"(?i)API error|Failed to parse API response").unwrap();
    let re_extract = Regex::new(r"(?i)Could not extract Mermaid").unwrap();
    if re_notcfg.is_match(msg) {
        message = "LLM 服务未配置".to_string();
        hint = "请点击右上角“设置”填写 LLM_API_BASE_URL、LLM_API_KEY、LLM_MODEL".to_string();
    } else if re_conn.is_match(msg) {
        message = "LLM 服务连接失败".to_string();
        hint = "请检查 LLM_API_BASE_URL（地址/端口）与 LLM 服务是否在运行".to_string();
    } else if re_api.is_match(msg) {
        message = "LLM 服务返回异常".to_string();
        hint = "请检查 API Key、模型名或 LLM 服务状态".to_string();
    } else if re_extract.is_match(msg) {
        hint = "请确保输入的是流程图描述（如“用户登录流程”），而非对话内容".to_string();
    }
    json!({"error": error_label, "message": message, "hint": hint})
}

// ---------------------------------------------------------------------------
// 认证 / 会话路由
// ---------------------------------------------------------------------------

fn api_register(state: &Arc<AppState>, method: &Method, body: Option<&Value>) -> Response {
    if method != Method::POST {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use POST to register"}),
        );
    }
    let username = body.and_then(|b| b.get("username")).and_then(|v| v.as_str()).unwrap_or("");
    let password = body.and_then(|b| b.get("password")).and_then(|v| v.as_str()).unwrap_or("");
    match state.user_store.register(username, password) {
        Ok(result) => json_resp(
            200,
            &json!({"success": true, "token": result.token, "username": result.username}),
        ),
        Err(RegisterError::InvalidUsername) => json_resp(
            400,
            &json!({"error": "invalid_username", "message": "用户名需为 3-32 位字母数字、下划线或连字符"}),
        ),
        Err(RegisterError::InvalidPassword) => json_resp(
            400,
            &json!({"error": "invalid_password", "message": "密码至少 6 位"}),
        ),
        Err(RegisterError::UserExists) => {
            json_resp(409, &json!({"error": "user_exists", "message": "用户名已存在"}))
        }
        Err(RegisterError::Io(msg)) => internal_error(state, &msg),
    }
}

fn api_login(state: &Arc<AppState>, method: &Method, body: Option<&Value>) -> Response {
    if method != Method::POST {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use POST to login"}),
        );
    }
    let username = body.and_then(|b| b.get("username")).and_then(|v| v.as_str()).unwrap_or("");
    let password = body.and_then(|b| b.get("password")).and_then(|v| v.as_str()).unwrap_or("");
    match state.user_store.login(username, password) {
        Some(result) => json_resp(
            200,
            &json!({"success": true, "token": result.token, "username": result.username}),
        ),
        None => json_resp(
            401,
            &json!({"error": "invalid_credentials", "message": "用户名或密码错误"}),
        ),
    }
}

fn api_logout(state: &Arc<AppState>, method: &Method, user: Option<&str>) -> Response {
    if method != Method::POST {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use POST to logout"}),
        );
    }
    if let Some(username) = user {
        state.user_store.logout(username);
    }
    json_resp(200, &json!({"success": true}))
}

fn api_me(method: &Method, user: Option<&str>) -> Response {
    if method != Method::GET {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use GET for /api/auth/me"}),
        );
    }
    json_resp(200, &json!({"success": true, "username": user.unwrap_or("")}))
}

fn api_list_sessions(state: &Arc<AppState>, method: &Method, user: Option<&str>) -> Response {
    if method != Method::GET {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use GET for /api/sessions"}),
        );
    }
    let sessions = state.user_store.list_sessions(user.unwrap_or(""));
    json_resp(200, &json!({"success": true, "sessions": sessions}))
}

fn api_create_session(state: &Arc<AppState>, method: &Method, user: Option<&str>) -> Response {
    if method != Method::POST {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use POST to create a session"}),
        );
    }
    let store = state.session_store_for(user.unwrap_or(""));
    match store.create() {
        Ok(session_id) => json_resp(200, &json!({"success": true, "sessionId": session_id})),
        Err(e) => {
            logger::error(&format!("Create session error: {}", e));
            json_resp(
                500,
                &json!({"error": "Session Creation Failed", "message": e.to_string()}),
            )
        }
    }
}

fn api_check_session(
    state: &Arc<AppState>,
    method: &Method,
    body: Option<&Value>,
    user: Option<&str>,
) -> Response {
    if method != Method::POST {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use POST to check a session"}),
        );
    }
    let raw_id = body.and_then(|b| b.get("sessionId")).and_then(|v| v.as_str());
    let Some(raw_id) = raw_id else {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"sessionId\" field is required"}),
        );
    };
    let session_id = raw_id.trim();
    if session_id.is_empty() {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"sessionId\" field is required"}),
        );
    }
    let store = state.session_store_for(user.unwrap_or(""));
    if !store.is_valid_id(session_id) {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "Invalid sessionId format"}),
        );
    }
    let history_exists = store.exists(session_id);
    let diagram = store.read_diagram(session_id);
    let exists = history_exists || diagram.is_some();

    let mut last_mermaid: Option<String> = None;
    let mut history_out: Option<Vec<ChatMessage>> = None;
    if exists {
        if history_exists {
            let mut history = store.read_history(session_id);
            for entry in history.iter_mut() {
                if entry.role == "assistant" && !entry.content.is_empty() {
                    if let Some(extracted) = extract_mermaid_code(&entry.content) {
                        entry.content = auto_fix_mermaid_code(&extracted).code;
                    }
                }
            }
            if let Some(d) = &diagram {
                last_mermaid = Some(d.code.clone());
            } else {
                for entry in history.iter().rev() {
                    if entry.role == "assistant" {
                        last_mermaid = Some(entry.content.clone());
                        break;
                    }
                }
            }
            history_out = Some(history);
        } else if let Some(d) = &diagram {
            last_mermaid = Some(d.code.clone());
        }
    }

    json_resp(
        200,
        &json!({
            "success": true,
            "exists": exists,
            "sessionId": session_id,
            "lastMermaid": last_mermaid,
            "history": history_out
        }),
    )
}

fn api_patch_diagram(
    state: &Arc<AppState>,
    method: &Method,
    session_id: &str,
    body: Option<&Value>,
    user: Option<&str>,
) -> Response {
    if method != Method::PATCH {
        return json_resp(
            405,
            &json!({"error": "Method Not Allowed", "message": "Use PATCH to update the diagram"}),
        );
    }
    let store = state.session_store_for(user.unwrap_or(""));
    if !store.is_valid_id(session_id) {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "Invalid sessionId format"}),
        );
    }
    let code_value = body.and_then(|b| b.get("code"));
    let Some(code) = code_value.and_then(|v| v.as_str()) else {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"code\" must be a string"}),
        );
    };
    if code.encode_utf16().count() > 200000 {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"code\" exceeds maximum size of 200KB"}),
        );
    }
    match store.save_diagram(session_id, code) {
        Ok(()) => json_resp(
            200,
            &json!({"success": true, "sessionId": session_id, "savedAt": now_ms()}),
        ),
        Err(e) => {
            logger::error(&format!("Save diagram error: {}", e));
            json_resp(500, &json!({"error": "Save Failed", "message": e.to_string()}))
        }
    }
}

// ---------------------------------------------------------------------------
// 生成路由
// ---------------------------------------------------------------------------

async fn api_generate(
    state: &Arc<AppState>,
    body: Option<&Value>,
    user: Option<&str>,
) -> Response {
    if let Err(message) = validate_generate_request(body) {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": message}),
        );
    }
    let body = body.unwrap();
    let welcome_code = match resolve_welcome_code(body) {
        Ok(c) => c,
        Err(message) => {
            return json_resp(
                400,
                &json!({"error": "Validation Error", "message": message}),
            )
        }
    };
    let prompt = js_to_string(body.get("prompt"));
    let current_mermaid = body.get("mermaid").and_then(|v| v.as_str()).map(|s| s.to_string());
    let theme = if body.get("theme").and_then(|v| v.as_str()) == Some("dark") {
        "dark"
    } else {
        "light"
    };

    let mut session: Option<(Arc<SessionStore>, String)> = None;
    if body.as_object().map(|o| o.contains_key("sessionId")).unwrap_or(false) {
        let store = state.session_store_for(user.unwrap_or(""));
        let sid = body.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
        if !store.is_valid_id(sid) {
            return json_resp(
                400,
                &json!({"error": "Validation Error", "message": "Invalid sessionId format"}),
            );
        }
        session = Some((store, sid.to_string()));
    }
    let history: Vec<ChatMessage> = match &session {
        Some((store, sid)) => store.read_history(sid),
        None => Vec::new(),
    };

    match state
        .generator
        .generate(&prompt, current_mermaid.as_deref(), &history, theme, welcome_code.as_deref())
        .await
    {
        Ok(generated_code) => {
            let mut response_history: Vec<ChatMessage> = Vec::new();
            if let Some((store, sid)) = &session {
                store.append(sid, &prompt, &generated_code);
                if let Err(e) = store.save_diagram(sid, &generated_code) {
                    logger::error(&format!("Failed to persist session history: {}", e));
                }
                let all = store.read_history(sid);
                let start = all.len().saturating_sub(10);
                response_history = all[start..].to_vec();
            }
            json_resp(
                200,
                &json!({"success": true, "mermaid": generated_code, "history": response_history}),
            )
        }
        Err(e) => {
            logger::error(&format!("Generate error: {}", e.message));
            json_resp(500, &llm_error_response(&e, "Generation Failed"))
        }
    }
}

fn sse_event(value: &Value) -> String {
    format!("data: {}\n\n", value)
}

struct AbortOnDropStream {
    inner: UnboundedReceiverStream<String>,
    signal: AbortSignal,
}

impl Stream for AbortOnDropStream {
    type Item = String;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<String>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl Drop for AbortOnDropStream {
    fn drop(&mut self) {
        self.signal.abort();
    }
}

async fn api_generate_stream(
    state: &Arc<AppState>,
    body: Option<&Value>,
    user: Option<&str>,
) -> Response {
    if let Err(message) = validate_generate_request(body) {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": message}),
        );
    }
    let body = body.unwrap();
    let welcome_code = match resolve_welcome_code(body) {
        Ok(c) => c,
        Err(message) => {
            return json_resp(
                400,
                &json!({"error": "Validation Error", "message": message}),
            )
        }
    };
    let prompt = js_to_string(body.get("prompt"));
    let current_mermaid = body.get("mermaid").and_then(|v| v.as_str()).map(|s| s.to_string());
    let theme = if body.get("theme").and_then(|v| v.as_str()) == Some("dark") {
        "dark".to_string()
    } else {
        "light".to_string()
    };

    let mut session: Option<(Arc<SessionStore>, String)> = None;
    if body.as_object().map(|o| o.contains_key("sessionId")).unwrap_or(false) {
        let store = state.session_store_for(user.unwrap_or(""));
        let sid = body.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
        if !store.is_valid_id(sid) {
            return json_resp(
                400,
                &json!({"error": "Validation Error", "message": "Invalid sessionId format"}),
            );
        }
        session = Some((store, sid.to_string()));
    }
    let history: Vec<ChatMessage> = match &session {
        Some((store, sid)) => store.read_history(sid),
        None => Vec::new(),
    };

    let (tx, rx) = mpsc::unbounded_channel::<String>();
    let signal = AbortSignal::new();
    let state_task = state.clone();
    let signal_task = signal.clone();
    let prompt_task = prompt.clone();
    let session_task = session.clone();
    let welcome_task = welcome_code.clone();

    tokio::spawn(async move {
        let mut on_thinking = |delta: &str| {
            let _ = tx.send(sse_event(&json!({"type": "thinking", "delta": delta})));
        };
        let mut on_content = |delta: &str| {
            let _ = tx.send(sse_event(&json!({"type": "content", "delta": delta})));
        };
        let result = state_task
            .generator
            .generate_stream(
                &prompt_task,
                current_mermaid.as_deref(),
                &history,
                &mut on_thinking,
                &mut on_content,
                &signal_task,
                &theme,
                welcome_task.as_deref(),
            )
            .await;
        match result {
            Ok(res) => {
                if let Some((store, sid)) = &session_task {
                    store.append(sid, &prompt_task, &res.mermaid);
                    if let Err(e) = store.save_diagram(sid, &res.mermaid) {
                        logger::error(&format!("Failed to persist session history: {}", e));
                    }
                }
                let _ = tx.send(sse_event(&json!({
                    "type": "done",
                    "mermaid": res.mermaid,
                    "fixes": res.fixes,
                    "extracted": res.extracted
                })));
                let _ = tx.send("data: [DONE]\n\n".to_string());
            }
            Err(e) => {
                if e.aborted {
                    return;
                }
                logger::error(&format!("Generate stream error: {}", e.message));
                let resp = llm_error_response(&e, "Generation Failed");
                let _ = tx.send(sse_event(&json!({
                    "type": "error",
                    "message": resp["message"],
                    "hint": resp["hint"]
                })));
                let _ = tx.send("data: [DONE]\n\n".to_string());
            }
        }
    });

    let stream = AbortOnDropStream {
        inner: UnboundedReceiverStream::new(rx),
        signal: signal.clone(),
    };
    let body = Body::from_stream(
        stream.map(|item| Ok::<Bytes, Infallible>(Bytes::from(item))),
    );
    Response::builder()
        .status(200)
        .header("Content-Type", "text/event-stream")
        .header("Cache-Control", "no-cache, no-transform")
        .header("Connection", "keep-alive")
        .header("X-Accel-Buffering", "no")
        .body(body)
        .unwrap()
}

async fn api_regenerate(state: &Arc<AppState>, body: Option<&Value>) -> Response {
    let Some(body) = body.filter(|b| !b.is_null()) else {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"mermaid\" and \"instruction\" fields are required"}),
        );
    };
    let mermaid = body.get("mermaid");
    let instruction = body.get("instruction");
    let mermaid_truthy = mermaid.map(js_truthy).unwrap_or(false);
    let instruction_truthy = instruction.map(js_truthy).unwrap_or(false);
    if !mermaid_truthy || !instruction_truthy {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"mermaid\" and \"instruction\" fields are required"}),
        );
    }
    let mermaid_str = mermaid.and_then(|v| v.as_str()).unwrap_or("");
    let instruction_str = instruction.and_then(|v| v.as_str()).unwrap_or("");
    let theme = if body.get("theme").and_then(|v| v.as_str()) == Some("dark") {
        "dark"
    } else {
        "light"
    };
    match state.generator.regenerate(mermaid_str, instruction_str, theme).await {
        Ok(code) => json_resp(200, &json!({"success": true, "mermaid": code})),
        Err(e) => {
            logger::error(&format!("Regenerate error: {}", e.message));
            json_resp(500, &llm_error_response(&e, "Regeneration Failed"))
        }
    }
}

fn api_config(state: &Arc<AppState>) -> Response {
    let config = &state.config;
    let (model, temperature, max_tokens) = {
        let llm = state.llm.read().unwrap();
        (
            llm.llm.model.clone(),
            llm.llm.temperature,
            llm.llm.max_tokens,
        )
    };
    json_resp(
        200,
        &json!({
            "server": {"port": config.server.port, "timeout": config.server.timeout},
            "cors": {"enabled": config.cors.enabled, "origins": config.cors.origins},
            "rateLimit": {
                "enabled": config.rate_limit.enabled,
                "maxRequests": config.rate_limit.max_requests,
                "windowMs": config.rate_limit.window_ms
            },
            "llm": {
                "model": model,
                "temperature": temperature,
                "maxTokens": max_tokens
            },
            "auth": {"enabled": config.auth.enabled}
        }),
    )
}

/// GET 返回当前生效值/用户覆盖/来源；POST|PATCH 保存到 ~/.processdown/settings.json 并热更新。
fn api_llm_settings(state: &Arc<AppState>, method: &Method, body: Option<&Value>) -> Response {
    if method == Method::GET {
        let user = read_user_llm_settings();
        let llm = state.llm.read().unwrap();
        return json_resp(200, &llm.view(&user));
    }
    if method != Method::POST && method != Method::PATCH {
        return json_resp(405, &json!({"error": "Method Not Allowed"}));
    }
    let Some(obj) = body.and_then(|b| b.as_object()) else {
        return json_resp(
            400,
            &json!({
                "error": "Validation Error",
                "message": "Request body must be a JSON object"
            }),
        );
    };
    let mut patch = LlmPatch::default();
    let slots: [(&str, &mut Option<String>); 3] = [
        ("base_url", &mut patch.base_url),
        ("api_key", &mut patch.api_key),
        ("model", &mut patch.model),
    ];
    for (key, slot) in slots {
        if let Some(value) = obj.get(key) {
            let Some(text) = value.as_str() else {
                return json_resp(
                    400,
                    &json!({
                        "error": "Validation Error",
                        "message": format!("\"{}\" must be a string", key)
                    }),
                );
            };
            *slot = Some(text.trim().to_string());
        }
    }
    if let Some(value) = &patch.base_url {
        if !value.is_empty() {
            let lower = value.to_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                return json_resp(
                    400,
                    &json!({
                        "error": "Validation Error",
                        "message": "LLM_API_BASE_URL must start with http:// or https://"
                    }),
                );
            }
            if value.chars().count() > 2048 {
                return json_resp(
                    400,
                    &json!({
                        "error": "Validation Error",
                        "message": "LLM_API_BASE_URL is too long"
                    }),
                );
            }
        }
    }
    if let Some(value) = &patch.api_key {
        if value.chars().count() > 4096 {
            return json_resp(
                400,
                &json!({
                    "error": "Validation Error",
                    "message": "LLM_API_KEY is too long"
                }),
            );
        }
    }
    if let Some(value) = &patch.model {
        if value.chars().count() > 200 {
            return json_resp(
                400,
                &json!({
                    "error": "Validation Error",
                    "message": "LLM_MODEL is too long"
                }),
            );
        }
    }
    if let Err(e) = write_user_llm_settings(&patch) {
        eprintln!("Failed to save user settings: {}", e);
        return json_resp(
            500,
            &json!({
                "error": "Internal Server Error",
                "message": "保存设置失败，请检查 ~/.processdown 目录权限"
            }),
        );
    }
    let user = read_user_llm_settings();
    let view = {
        let mut llm = state.llm.write().unwrap();
        llm.apply_user(&user);
        state.generator.reload_llm(&llm.llm);
        llm.view(&user)
    };
    json_resp(200, &view)
}

async fn api_health(state: &Arc<AppState>) -> Response {
    let mut body = json!({
        "status": "ok",
        "timestamp": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
    });
    if state.config.health.check_llm {
        body["llm"] = state.generator.check_llm().await;
    }
    json_resp(200, &body)
}

async fn api_export_png(state: &Arc<AppState>, body: Option<&Value>) -> Response {
    let _ = state;
    let empty = json!({});
    let body = body.unwrap_or(&empty);
    let svg_value = body.get("svg");
    if !svg_value.map(js_truthy).unwrap_or(false) {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "\"svg\" field is required"}),
        );
    }
    let svg = svg_value.and_then(|v| v.as_str()).unwrap_or("");
    if svg.encode_utf16().count() > 500000 {
        return json_resp(
            400,
            &json!({"error": "Validation Error", "message": "SVG exceeds maximum size of 500KB"}),
        );
    }
    let parsed_scale = js_parse_int(body.get("scale")).unwrap_or(0);
    let raw_scale = if parsed_scale == 0 { 1 } else { parsed_scale };
    let scale = raw_scale.clamp(1, 3);
    let bg_type = body
        .get("bg")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("dark");
    let bg_color = export::parse_background_color(bg_type).to_string();

    let svg_owned = svg.to_string();
    let bg_owned = bg_color.clone();
    let result = tokio::task::spawn_blocking(move || {
        export::svg_to_png(&svg_owned, scale as f64, &bg_owned)
    })
    .await;

    let png = match result {
        Ok(Ok(png)) => png,
        Ok(Err(msg)) => {
            logger::error(&format!("Export PNG error: {}", msg));
            return json_resp(500, &json!({"error": "Export Failed", "message": msg}));
        }
        Err(e) => {
            logger::error(&format!("Export PNG error: {}", e));
            return json_resp(500, &json!({"error": "Export Failed", "message": e.to_string()}));
        }
    };

    let filename = format!("flowchart-{}-{}x.png", now_ms(), scale);
    Response::builder()
        .status(200)
        .header("Content-Type", "image/png")
        .header("Content-Length", png.len().to_string())
        .header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", filename),
        )
        .body(Body::from(png))
        .unwrap()
}
