//! LLM 调用层（OpenAI 兼容 /chat/completions），支持非流式与 SSE 流式。
//! 流式层保留跨 chunk 的 UTF-8 字节（按字节缓冲到换行再解码），并把
//! reasoning_content 与内嵌 <think> 段归入 thinking 回调。

use crate::config::LlmConfig;
use crate::logger;
use futures_util::StreamExt;
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct LlmError {
    pub message: String,
    pub aborted: bool,
}

impl LlmError {
    fn msg(message: impl Into<String>) -> Self {
        LlmError {
            message: message.into(),
            aborted: false,
        }
    }

    fn aborted() -> Self {
        LlmError {
            message: "aborted".to_string(),
            aborted: true,
        }
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[derive(Clone, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        ChatMessage {
            role: role.to_string(),
            content: content.into(),
        }
    }
}

/// 客户端断开信号：路由层的 SSE 流被丢弃时触发 abort，中止上游请求。
#[derive(Clone)]
pub struct AbortSignal {
    inner: Arc<AbortInner>,
}

struct AbortInner {
    flag: AtomicBool,
    notify: Notify,
}

impl AbortSignal {
    pub fn new() -> Self {
        AbortSignal {
            inner: Arc::new(AbortInner {
                flag: AtomicBool::new(false),
                notify: Notify::new(),
            }),
        }
    }

    pub fn abort(&self) {
        self.inner.flag.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_aborted(&self) -> bool {
        self.inner.flag.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        loop {
            if self.is_aborted() {
                return;
            }
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_aborted() {
                return;
            }
            notified.await;
        }
    }
}

/// 流式 <think> 标签分离器：标签可能跨 chunk，hold 住可能是半个标签的尾部。
struct ThinkSplitter {
    in_think: bool,
    buf: String,
}

fn suffix_prefix_len(text: &str, tag: &str) -> usize {
    let max = text.len().min(tag.len().saturating_sub(1));
    for i in (1..=max).rev() {
        if text.ends_with(&tag[..i]) {
            return i;
        }
    }
    0
}

impl ThinkSplitter {
    fn new() -> Self {
        ThinkSplitter {
            in_think: false,
            buf: String::new(),
        }
    }

    fn feed(
        &mut self,
        text: &str,
        on_thinking: &mut impl FnMut(&str),
        on_content: &mut impl FnMut(&str),
    ) {
        self.buf.push_str(text);
        loop {
            let tag = if self.in_think { "</think>" } else { "<think>" };
            if let Some(idx) = self.buf.find(tag) {
                if idx > 0 {
                    let head = self.buf[..idx].to_string();
                    if self.in_think {
                        on_thinking(&head);
                    } else {
                        on_content(&head);
                    }
                }
                let drain_len = idx + tag.len();
                self.buf.drain(..drain_len);
                self.in_think = !self.in_think;
            } else {
                let hold = suffix_prefix_len(&self.buf, tag);
                let emit_len = self.buf.len() - hold;
                if emit_len > 0 {
                    let head = self.buf[..emit_len].to_string();
                    if self.in_think {
                        on_thinking(&head);
                    } else {
                        on_content(&head);
                    }
                    self.buf.drain(..emit_len);
                }
                break;
            }
        }
    }

    fn finalize(&mut self, on_thinking: &mut impl FnMut(&str), on_content: &mut impl FnMut(&str)) {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            if self.in_think {
                on_thinking(&rest);
            } else {
                on_content(&rest);
            }
        }
    }
}

#[derive(Clone)]
pub struct LlmService {
    base_url: String,
    api_key: String,
    model: String,
    temperature: f64,
    max_tokens: i64,
    timeout_ms: i64,
    client: reqwest::Client,
}

impl LlmService {
    pub fn new(config: &LlmConfig) -> Self {
        let timeout_ms = config.timeout.max(0) * 1000;
        let mut builder = reqwest::Client::builder();
        if timeout_ms > 0 {
            let dur = std::time::Duration::from_millis(timeout_ms as u64);
            builder = builder.connect_timeout(dur).read_timeout(dur);
        }
        let client = builder.build().unwrap_or_else(|_| reqwest::Client::new());
        LlmService {
            base_url: config.base_url.clone(),
            api_key: config.api_key.clone(),
            model: config.model.clone(),
            temperature: config.temperature,
            max_tokens: config.max_tokens,
            timeout_ms,
            client,
        }
    }

    fn endpoint(&self) -> Result<Url, LlmError> {
        let mut url = Url::parse(&self.base_url)
            .map_err(|e| LlmError::msg(format!("Request failed: invalid LLM_API_BASE_URL: {}", e)))?;
        let path = url.path().to_string();
        if !path.ends_with("/chat/completions") {
            let next = format!("{}/chat/completions", path.trim_end_matches('/'));
            url.set_path(&next);
        }
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    fn payload(&self, messages: &[ChatMessage], system_prompt: Option<&str>, stream: bool) -> Value {
        let mut full: Vec<ChatMessage> = Vec::with_capacity(messages.len() + 1);
        if let Some(prompt) = system_prompt {
            if !prompt.is_empty() {
                full.push(ChatMessage::new("system", prompt));
            }
        }
        full.extend_from_slice(messages);
        let mut payload = json!({
            "model": self.model,
            "messages": full,
            "temperature": self.temperature,
        });
        if stream {
            payload["stream"] = json!(true);
        }
        // max_tokens 在非正时省略：-1 表示不限制，避免深度思考占满配额
        if self.max_tokens > 0 {
            payload["max_tokens"] = json!(self.max_tokens);
        }
        payload
    }

    fn timeout_message(&self) -> String {
        format!("Request timeout after {}ms", self.timeout_ms)
    }

    fn ensure_configured(&self) -> Result<(), LlmError> {
        if self.base_url.is_empty() || self.api_key.is_empty() || self.model.is_empty() {
            return Err(LlmError::msg(
                "LLM 未配置：请点击右上角“设置”填写 LLM_API_BASE_URL、LLM_API_KEY、LLM_MODEL",
            ));
        }
        Ok(())
    }

    pub async fn chat(
        &self,
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
    ) -> Result<String, LlmError> {
        self.ensure_configured()?;
        let url = self.endpoint()?;
        let payload = self.payload(messages, system_prompt, false);
        logger::info(&format!("Sending request to LLM, model: {}", self.model));
        logger::debug(&format!("LLM request URL: {}", url));

        let resp = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                logger::error(&format!("LLM request error: {}", e));
                if e.is_timeout() {
                    LlmError::msg(self.timeout_message())
                } else {
                    LlmError::msg(format!("Request failed: {}", e))
                }
            })?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| LlmError::msg(format!("Request failed: {}", e)))?;
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| LlmError::msg(format!("Failed to parse API response: {}", e)))?;

        if !status.is_success() {
            let message = parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("API error: {}", status.as_u16()));
            logger::error(&format!("LLM API error: {} {}", status.as_u16(), message));
            return Err(LlmError::msg(message));
        }

        Ok(parsed
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string())
    }

    /// TCP 连通性探活（不发推理请求），返回 health 里的 llm 对象。
    pub async fn ping(&self) -> Value {
        if self.base_url.is_empty() || self.api_key.is_empty() || self.model.is_empty() {
            return json!({"reachable": false, "model": self.model, "error": "LLM 未配置"});
        }
        let timeout = std::time::Duration::from_millis(2000);
        let parsed = match Url::parse(&self.base_url) {
            Ok(u) => u,
            Err(e) => {
                return json!({"reachable": false, "model": self.model, "error": e.to_string()});
            }
        };
        let host = parsed.host_str().unwrap_or("").to_string();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let result = tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host.as_str(), port))).await;
        match result {
            Ok(Ok(_)) => json!({"reachable": true, "model": self.model}),
            Ok(Err(e)) => json!({"reachable": false, "model": self.model, "error": e.to_string()}),
            Err(_) => json!({"reachable": false, "model": self.model, "error": "TCP connect timeout"}),
        }
    }

    pub async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        on_thinking: &mut impl FnMut(&str),
        on_content: &mut impl FnMut(&str),
        signal: &AbortSignal,
    ) -> Result<(), LlmError> {
        self.ensure_configured()?;
        let url = self.endpoint()?;
        let payload = self.payload(messages, system_prompt, true);
        logger::info(&format!(
            "Sending streaming request to LLM, model: {}",
            self.model
        ));

        let mut splitter = ThinkSplitter::new();
        {
            let mut on_delta = |delta: &Value| {
                if let Some(reasoning) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                    if !reasoning.is_empty() {
                        on_thinking(reasoning);
                    }
                }
                if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                    if !content.is_empty() {
                        splitter.feed(content, on_thinking, on_content);
                    }
                }
            };
            self.make_stream_request(&url, &payload, signal, &mut on_delta)
                .await?;
        }
        splitter.finalize(on_thinking, on_content);
        Ok(())
    }

    async fn make_stream_request<F>(
        &self,
        url: &Url,
        payload: &Value,
        signal: &AbortSignal,
        on_delta: &mut F,
    ) -> Result<(), LlmError>
    where
        F: FnMut(&Value),
    {
        if signal.is_aborted() {
            return Err(LlmError::aborted());
        }

        let send_fut = self
            .client
            .post(url.clone())
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Accept", "text/event-stream")
            .json(payload)
            .send();

        let resp = tokio::select! {
            _ = signal.cancelled() => return Err(LlmError::aborted()),
            res = send_fut => res.map_err(|e| {
                logger::error(&format!("LLM request error: {}", e));
                if e.is_timeout() {
                    LlmError::msg(self.timeout_message())
                } else {
                    LlmError::msg(format!("Request failed: {}", e))
                }
            })?,
        };

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| format!("API error: {}", status.as_u16()));
            logger::error(&format!("LLM stream API error: {} {}", status.as_u16(), message));
            return Err(LlmError::msg(message));
        }

        let mut stream = resp.bytes_stream();
        let mut line_buf: Vec<u8> = Vec::new();

        loop {
            let next = tokio::select! {
                _ = signal.cancelled() => return Err(LlmError::aborted()),
                item = stream.next() => item,
            };
            match next {
                None => break,
                Some(Err(e)) => {
                    if signal.is_aborted() {
                        return Err(LlmError::aborted());
                    }
                    return Err(LlmError::msg(format!("Request failed: {}", e)));
                }
                Some(Ok(chunk)) => {
                    line_buf.extend_from_slice(&chunk);
                    while let Some(pos) = line_buf.iter().position(|b| *b == b'\n') {
                        let line: Vec<u8> = line_buf.drain(..=pos).collect();
                        let line = String::from_utf8_lossy(&line);
                        handle_sse_line(line.trim(), on_delta);
                    }
                }
            }
        }
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf);
            handle_sse_line(line.trim(), on_delta);
        }
        Ok(())
    }
}

fn handle_sse_line<F>(line: &str, on_delta: &mut F)
where
    F: FnMut(&Value),
{
    if line.is_empty() || !line.starts_with("data:") {
        return;
    }
    let json_str = line[5..].trim();
    if json_str == "[DONE]" {
        return;
    }
    let Ok(parsed) = serde_json::from_str::<Value>(json_str) else {
        return;
    };
    if let Some(delta) = parsed
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("delta"))
    {
        on_delta(delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_splitter_handles_split_tags() {
        let mut s = ThinkSplitter::new();
        let mut thinking = String::new();
        let mut content = String::new();
        let mut th = |t: &str| thinking.push_str(t);
        let mut ct = |t: &str| content.push_str(t);
        s.feed("ab<th", &mut th, &mut ct);
        s.feed("ink>secret</thi", &mut th, &mut ct);
        s.feed("nk>flowchart TD", &mut th, &mut ct);
        s.finalize(&mut th, &mut ct);
        assert_eq!(thinking, "secret");
        assert_eq!(content, "abflowchart TD");
    }
}
