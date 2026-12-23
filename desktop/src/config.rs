//! 配置加载：与 Web 版相同的优先级——用户设置（~/.processdown/settings.json）> 项目 .env > 环境变量 > config/config.json > 默认值。
//! 敏感项（LLM_API_KEY / API_AUTH_KEY）只走用户设置、环境变量或 .env，不写进 config.json。

use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

/// LLM 三项的 JSON 键（用户设置文件里的命名）与对应的环境变量名。
const LLM_FIELDS: [(&str, &str); 3] = [
    ("base_url", "LLM_API_BASE_URL"),
    ("api_key", "LLM_API_KEY"),
    ("model", "LLM_MODEL"),
];

#[derive(Clone, Debug)]
pub struct Config {
    pub server: ServerConfig,
    pub cors: CorsConfig,
    pub rate_limit: RateLimitConfig,
    pub session: SessionConfig,
    pub users: UsersConfig,
    pub llm: LlmConfig,
    /// 去掉用户覆盖后的 .env / 环境变量结果与来源（清除用户覆盖时回落到这里）。
    pub llm_base: BTreeMap<String, String>,
    pub llm_base_sources: BTreeMap<String, String>,
    /// 当前生效值每项的来源：user / env_file / env / none。
    pub llm_sources: BTreeMap<String, String>,
    pub logging: LoggingConfig,
    pub auth: AuthConfig,
    pub health: HealthConfig,
    pub production: bool,
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub timeout: i64,
}

#[derive(Clone, Debug)]
pub struct CorsConfig {
    pub enabled: bool,
    pub origins: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct RateLimitConfig {
    pub enabled: bool,
    pub max_requests: i64,
    pub window_ms: i64,
}

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub dir: PathBuf,
    pub max_history: usize,
    pub ttl_days: i64,
}

#[derive(Clone, Debug)]
pub struct UsersConfig {
    pub dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f64,
    pub max_tokens: i64,
    pub timeout: i64,
}

#[derive(Clone, Debug)]
pub struct LoggingConfig {
    pub level: String,
}

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub enabled: bool,
    pub api_key: Option<String>,
    pub token_ttl_days: i64,
}

#[derive(Clone, Debug)]
pub struct HealthConfig {
    pub check_llm: bool,
}

#[derive(Clone, Debug, Default)]
pub struct UserLlmSettings {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

/// 设置接口的入参：None 表示该字段未提供（保持不变），Some("") 表示清除该字段的用户覆盖。
#[derive(Debug, Default)]
pub struct LlmPatch {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

/// 运行期可热更新的 LLM 配置（设置页保存后立即生效，无需重启）。
#[derive(Clone, Debug)]
pub struct LlmRuntime {
    pub llm: LlmConfig,
    pub llm_base: BTreeMap<String, String>,
    pub llm_base_sources: BTreeMap<String, String>,
    pub llm_sources: BTreeMap<String, String>,
}

impl LlmRuntime {
    pub fn from_config(config: &Config) -> Self {
        LlmRuntime {
            llm: config.llm.clone(),
            llm_base: config.llm_base.clone(),
            llm_base_sources: config.llm_base_sources.clone(),
            llm_sources: config.llm_sources.clone(),
        }
    }

    /// 应用用户保存的覆盖：有值用用户值，空了回落到 .env / 环境变量基线。
    pub fn apply_user(&mut self, user: &UserLlmSettings) {
        let fields: [(&str, &str, &mut String); 3] = [
            ("base_url", &user.base_url, &mut self.llm.base_url),
            ("api_key", &user.api_key, &mut self.llm.api_key),
            ("model", &user.model, &mut self.llm.model),
        ];
        for (field, user_val, target) in fields {
            if !user_val.is_empty() {
                *target = user_val.to_string();
                self.llm_sources.insert(field.to_string(), "user".to_string());
            } else {
                *target = self.llm_base.get(field).cloned().unwrap_or_default();
                let source = self
                    .llm_base_sources
                    .get(field)
                    .cloned()
                    .unwrap_or_else(|| "none".to_string());
                self.llm_sources.insert(field.to_string(), source);
            }
        }
    }

    pub fn view(&self, user: &UserLlmSettings) -> Value {
        json!({
            "llm": {
                "base_url": self.llm.base_url,
                "api_key": self.llm.api_key,
                "model": self.llm.model
            },
            "user": {
                "base_url": user.base_url,
                "api_key": user.api_key,
                "model": user.model
            },
            "sources": self.llm_sources
        })
    }
}

fn user_settings_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .map(|home| home.join(".processdown"))
}

pub fn read_user_llm_settings() -> UserLlmSettings {
    let empty = UserLlmSettings::default();
    let Some(dir) = user_settings_dir() else {
        return empty;
    };
    let Ok(text) = fs::read_to_string(dir.join("settings.json")) else {
        return empty;
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => UserLlmSettings {
            base_url: json_str(&value, &["llm", "base_url"]).unwrap_or("").to_string(),
            api_key: json_str(&value, &["llm", "api_key"]).unwrap_or("").to_string(),
            model: json_str(&value, &["llm", "model"]).unwrap_or("").to_string(),
        },
        Err(e) => {
            eprintln!("Warning: Could not parse ~/.processdown/settings.json: {}", e);
            empty
        }
    }
}

/// 创建 ~/.processdown（隐藏目录，0700）并原子写 settings.json（0600）。
/// 文件里除 llm 之外的键原样保留；patch 中缺省的字段不动，空串删除该键。
pub fn write_user_llm_settings(patch: &LlmPatch) -> Result<(), String> {
    let Some(dir) = user_settings_dir() else {
        return Err("cannot resolve home directory".to_string());
    };
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create settings directory: {}", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let path = dir.join("settings.json");
    let mut root: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    if !root.is_object() {
        root = json!({});
    }
    let mut llm_obj = root
        .get("llm")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for (key, value) in [
        ("base_url", &patch.base_url),
        ("api_key", &patch.api_key),
        ("model", &patch.model),
    ] {
        if let Some(value) = value {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                llm_obj.remove(key);
            } else {
                llm_obj.insert(key.to_string(), Value::String(trimmed.to_string()));
            }
        }
    }
    root["llm"] = Value::Object(llm_obj);
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    let tmp_path = dir.join("settings.json.tmp");
    fs::write(&tmp_path, text).map_err(|e| format!("failed to write settings: {}", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, &path).map_err(|e| format!("failed to replace settings: {}", e))?;
    Ok(())
}

fn load_env_file() -> BTreeMap<String, String> {
    let mut parsed = BTreeMap::new();
    let Ok(cwd) = env::current_dir() else {
        return parsed;
    };
    let path = cwd.join(".env");
    let Ok(content) = fs::read_to_string(path) else {
        return parsed;
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let mut value = value.trim().to_string();
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = value[1..value.len() - 1].to_string();
        }
        // 与 Web 版一致：环境变量优先，只填充未设置或为空字符串的键
        let present = env::var(key).map(|v| !v.is_empty()).unwrap_or(false);
        parsed.entry(key.to_string()).or_insert_with(|| value.clone());
        if !present {
            env::set_var(key, value);
        }
    }
    parsed
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// 模拟 JS parseInt：允许前导空白与正负号，取最长的数字前缀；无数字返回 None。
fn parse_js_int(input: &str) -> Option<i64> {
    let trimmed = input.trim_start();
    let mut chars = trimmed.chars().peekable();
    let mut sign: i64 = 1;
    match chars.peek() {
        Some('+') => {
            chars.next();
        }
        Some('-') => {
            sign = -1;
            chars.next();
        }
        _ => {}
    }
    let mut digits = String::new();
    while let Some(c) = chars.peek() {
        if c.is_ascii_digit() {
            digits.push(*c);
            chars.next();
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().map(|n| n * sign)
}

fn env_int(name: &str, fallback: i64) -> i64 {
    env::var(name)
        .ok()
        .and_then(|v| parse_js_int(&v))
        .unwrap_or(fallback)
}

fn resolve_env_vars(input: &str) -> String {
    let re = Regex::new(r"\$\{([^}]+)\}").unwrap();
    re.replace_all(input, |caps: &regex::Captures| {
        let name = &caps[1];
        env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| caps[0].to_string())
    })
    .into_owned()
}

fn json_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = value;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

fn json_str<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    json_at(value, path).and_then(|v| v.as_str())
}

fn json_i64(value: &Value, path: &[&str]) -> Option<i64> {
    json_at(value, path).and_then(|v| {
        if let Some(n) = v.as_i64() {
            Some(n)
        } else if let Some(f) = v.as_f64() {
            // JS 的数字不分整数/浮点，截断语义与 parseInt 一致
            Some(f.trunc() as i64)
        } else if let Some(s) = v.as_str() {
            parse_js_int(s)
        } else {
            None
        }
    })
}

fn json_bool(value: &Value, path: &[&str]) -> Option<bool> {
    json_at(value, path).and_then(|v| v.as_bool())
}

fn json_f64(value: &Value, path: &[&str]) -> Option<f64> {
    json_at(value, path).and_then(|v| v.as_f64())
}

pub fn load_config() -> Config {
    // 先记下启动时进程环境里已有的值，.env 只填补空缺；等会儿按“用户设置 > .env > 环境变量”求值。
    let env_values: BTreeMap<String, String> = LLM_FIELDS
        .iter()
        .filter_map(|(_, name)| env_nonempty(name).map(|v| (name.to_string(), v)))
        .collect();
    let env_file_vars = load_env_file();

    let mut llm_base: BTreeMap<String, String> = BTreeMap::new();
    let mut llm_base_sources: BTreeMap<String, String> = BTreeMap::new();
    for (field, env_name) in LLM_FIELDS {
        let from_file = env_file_vars.get(env_name).filter(|v| !v.is_empty());
        let from_env = env_values.get(env_name).filter(|v| !v.is_empty());
        if let Some(value) = from_file {
            llm_base.insert(field.to_string(), value.clone());
            llm_base_sources.insert(field.to_string(), "env_file".to_string());
        } else if let Some(value) = from_env {
            llm_base.insert(field.to_string(), value.clone());
            llm_base_sources.insert(field.to_string(), "env".to_string());
        } else {
            llm_base_sources.insert(field.to_string(), "none".to_string());
        }
    }

    let user_llm = read_user_llm_settings();
    let mut llm_sources: BTreeMap<String, String> = BTreeMap::new();
    let mut effective_llm = |field: &str, user_value: &str| -> String {
        if !user_value.is_empty() {
            llm_sources.insert(field.to_string(), "user".to_string());
            user_value.to_string()
        } else {
            let source = llm_base_sources
                .get(field)
                .cloned()
                .unwrap_or_else(|| "none".to_string());
            llm_sources.insert(field.to_string(), source);
            llm_base.get(field).cloned().unwrap_or_default()
        }
    };
    let base_url = effective_llm("base_url", &user_llm.base_url);
    let llm_api_key = effective_llm("api_key", &user_llm.api_key);
    let llm_model = effective_llm("model", &user_llm.model);

    let missing: Vec<&str> = [
        ("LLM_API_BASE_URL", &base_url),
        ("LLM_API_KEY", &llm_api_key),
        ("LLM_MODEL", &llm_model),
    ]
    .into_iter()
    .filter(|(_, value)| value.is_empty())
    .map(|(name, _)| name)
    .collect();
    // 桌面版不再因缺少 LLM 配置直接退出：先让窗口起来，真正调用生成时由 LLM 层返回明确错误。
    // Finder 启动拿不到终端 stderr，静默退出会被用户当成"点了没反应"。
    if !missing.is_empty() {
        eprintln!("\nWarning: LLM configuration is incomplete:");
        for name in &missing {
            eprintln!("   - {}", name);
        }
        eprintln!("\nThe app will still start, but diagram generation stays unavailable");
        eprintln!("until these are set in Settings (右上角设置), .env or environment.\n");
    }

    if !base_url.is_empty()
        && !base_url.starts_with("http://")
        && !base_url.starts_with("https://")
    {
        eprintln!("\nWarning: LLM_API_BASE_URL should start with http:// or https://\n");
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let config_path = cwd.join("config").join("config.json");
    let file_config: Value = fs::read_to_string(&config_path)
        .ok()
        .and_then(|text| match serde_json::from_str::<Value>(&text) {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("Warning: Could not parse config.json: {}", e);
                None
            }
        })
        .unwrap_or_else(|| Value::Object(Default::default()));

    let host = env_nonempty("SERVER_HOST")
        .or_else(|| json_str(&file_config, &["server", "host"]).map(|s| s.to_string()))
        .unwrap_or_else(|| "127.0.0.1".to_string());

    // parseInt(...) || file || 3000：0 与非法值都回落到下一级
    let port = env::var("SERVER_PORT")
        .ok()
        .and_then(|v| parse_js_int(&v))
        .filter(|n| *n != 0)
        .or_else(|| json_i64(&file_config, &["server", "port"]).filter(|n| *n != 0))
        .unwrap_or(3000);
    let port = port.clamp(1, 65535) as u16;

    let timeout = env::var("REQUEST_TIMEOUT")
        .ok()
        .and_then(|v| parse_js_int(&v))
        .filter(|n| *n != 0)
        .or_else(|| json_i64(&file_config, &["server", "timeout"]).filter(|n| *n != 0))
        .unwrap_or(120);

    let origins = match env_nonempty("ALLOWED_ORIGINS") {
        Some(raw) => raw.split(',').map(|s| s.trim().to_string()).collect(),
        None => json_at(&file_config, &["cors", "origins"])
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(resolve_env_vars)
                    .collect()
            })
            .unwrap_or_default(),
    };

    let rate_limit = RateLimitConfig {
        enabled: json_bool(&file_config, &["rateLimit", "enabled"]).unwrap_or(true),
        max_requests: json_i64(&file_config, &["rateLimit", "maxRequests"])
            .filter(|n| *n != 0)
            .unwrap_or(100),
        window_ms: json_i64(&file_config, &["rateLimit", "windowMs"])
            .filter(|n| *n != 0)
            .unwrap_or(60_000),
    };

    let session_dir = json_str(&file_config, &["session", "dir"])
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("run").join("session"));
    let session = SessionConfig {
        dir: session_dir,
        max_history: env_int(
            "SESSION_MAX_HISTORY",
            json_i64(&file_config, &["session", "maxHistory"]).unwrap_or(20),
        )
        .max(0) as usize,
        ttl_days: env_int(
            "SESSION_TTL_DAYS",
            json_i64(&file_config, &["session", "ttlDays"]).unwrap_or(7),
        ),
    };

    let users_dir = json_str(&file_config, &["users", "dir"])
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join("run").join("users"));

    let temperature = json_f64(&file_config, &["llm", "temperature"])
        .filter(|t| *t != 0.0)
        .unwrap_or(0.3);
    let max_tokens = env_int(
        "LLM_MAX_TOKENS",
        json_i64(&file_config, &["llm", "maxTokens"]).unwrap_or(2000),
    );
    let llm_timeout = env_int(
        "LLM_TIMEOUT",
        json_i64(&file_config, &["llm", "timeout"]).unwrap_or(120),
    );

    let log_level = env_nonempty("LOG_LEVEL")
        .or_else(|| json_str(&file_config, &["logging", "level"]).map(|s| s.to_string()))
        .unwrap_or_else(|| "info".to_string());

    let api_key = env_nonempty("API_AUTH_KEY");
    let auth = AuthConfig {
        enabled: api_key.is_some(),
        api_key,
        token_ttl_days: env_int(
            "AUTH_TOKEN_TTL_DAYS",
            json_i64(&file_config, &["auth", "tokenTtlDays"]).unwrap_or(7),
        ),
    };

    let production = env::var("NODE_ENV").map(|v| v == "production").unwrap_or(false);

    Config {
        server: ServerConfig {
            host,
            port,
            timeout,
        },
        cors: CorsConfig {
            enabled: true,
            origins,
        },
        rate_limit,
        session,
        users: UsersConfig { dir: users_dir },
        llm: LlmConfig {
            base_url,
            api_key: llm_api_key,
            model: llm_model,
            temperature,
            max_tokens,
            timeout: llm_timeout,
        },
        llm_base,
        llm_base_sources,
        llm_sources,
        logging: LoggingConfig { level: log_level },
        auth,
        health: HealthConfig {
            check_llm: env::var("HEALTH_CHECK_LLM").map(|v| v == "true").unwrap_or(false),
        },
        production,
    }
}
