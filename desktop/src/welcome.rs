//! 欢迎页示例代码：白名单 key → prompts/welcome/<file>.md 里的 fenced mermaid 代码。
//! 路径完全由硬编码映射派生，杜绝路径穿越；失败返回 None，由路由层 400 拒绝。

use crate::logger;
use regex::Regex;
use rust_embed::RustEmbed;
use std::sync::OnceLock;

#[derive(RustEmbed)]
#[folder = "../web/prompts/welcome"]
struct WelcomeAssets;

#[allow(dead_code)]
pub const WELCOME_KEYS: [&str; 4] = [
    "c4-ecommerce",
    "mindmap-genai",
    "git-enterprise-flow",
    "seq-spring-bean",
];

fn file_for_key(key: &str) -> Option<&'static str> {
    match key {
        "c4-ecommerce" => Some("C4Container.md"),
        "mindmap-genai" => Some("mindmap.md"),
        "git-enterprise-flow" => Some("gitGraph.md"),
        "seq-spring-bean" => Some("sequenceDiagram.md"),
        _ => None,
    }
}

pub fn is_valid_welcome_key(key: &str) -> bool {
    file_for_key(key).is_some()
}

fn markdown_fence() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)^```markdown\s*\n([\s\S]*?)\n```\s*$").unwrap())
}

fn plain_fence() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)^```\s*\n([\s\S]*?)\n```\s*$").unwrap())
}

pub fn extract_mermaid_from_markdown(md: &str) -> Option<String> {
    let trimmed = md.trim();
    if trimmed.is_empty() {
        return None;
    }
    let caps = markdown_fence()
        .captures(trimmed)
        .or_else(|| plain_fence().captures(trimmed))?;
    let code = caps[1].replace("\r\n", "\n").trim().to_string();
    if code.is_empty() {
        None
    } else {
        Some(code)
    }
}

pub fn load_welcome_code(key: &str) -> Option<String> {
    let file_name = file_for_key(key)?;
    let Some(file) = WelcomeAssets::get(file_name) else {
        logger::warn(&format!("Welcome code load failed for {}: missing file", key));
        return None;
    };
    let raw = std::str::from_utf8(&file.data).ok()?;
    extract_mermaid_from_markdown(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_markdown_fence() {
        let md = "```markdown\nflowchart TD\n  A-->B\n```\n";
        assert_eq!(extract_mermaid_from_markdown(md).unwrap(), "flowchart TD\n  A-->B");
    }

    #[test]
    fn all_welcome_keys_load() {
        for key in WELCOME_KEYS {
            assert!(load_welcome_code(key).is_some(), "missing welcome code for {}", key);
        }
    }
}
