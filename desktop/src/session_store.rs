//! 会话存储：run/users/<username>/sessions/<uuid>/history.json + diagram.json。
//! history 是不可变审计轨迹；diagram.json 是可编辑覆盖层（原子写：tmp + rename）。
//! 损坏文件先备份为 .corrupt-<ts> 再重建，不静默丢原始字节。

use crate::config::Config;
use crate::llm::ChatMessage;
use crate::logger;
use crate::user_store::now_ms;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

fn uuid_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    })
}

pub fn is_valid_session_id(session_id: &str) -> bool {
    uuid_pattern().is_match(session_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub ts: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagram {
    pub code: String,
    #[serde(default)]
    pub ts: Option<i64>,
}

pub struct SessionStore {
    dir: PathBuf,
    max_history: usize,
}

impl SessionStore {
    pub fn new(dir: PathBuf, max_history: usize) -> Self {
        let _ = fs::create_dir_all(&dir);
        SessionStore { dir, max_history }
    }

    pub fn is_valid_id(&self, session_id: &str) -> bool {
        is_valid_session_id(session_id)
    }

    fn history_path(&self, session_id: &str) -> PathBuf {
        self.dir.join(session_id).join("history.json")
    }

    fn diagram_path(&self, session_id: &str) -> PathBuf {
        self.dir.join(session_id).join("diagram.json")
    }

    /// 纯 stat 探测，不触发 read_history 的透明重建副作用。
    pub fn exists(&self, session_id: &str) -> bool {
        self.is_valid_id(session_id) && self.history_path(session_id).is_file()
    }

    pub fn create(&self) -> std::io::Result<String> {
        let session_id = uuid::Uuid::new_v4().to_string();
        fs::create_dir_all(self.dir.join(&session_id))?;
        fs::write(self.history_path(&session_id), "[]")?;
        Ok(session_id)
    }

    fn load_raw(&self, session_id: &str) -> Vec<HistoryEntry> {
        let file_path = self.history_path(session_id);
        let parsed = fs::read_to_string(&file_path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<HistoryEntry>>(&text).ok());
        if let Some(entries) = parsed {
            return entries;
        }
        // 文件缺失或损坏：损坏文件先备份（保留原始字节供取证），再重建空数组
        if file_path.exists() {
            let backup = format!("{}.corrupt-{}", file_path.display(), now_ms());
            if fs::rename(&file_path, &backup).is_ok() {
                logger::warn(&format!(
                    "Corrupted history backed up, starting fresh: {}",
                    file_path.display()
                ));
            } else {
                logger::warn(&format!(
                    "Could not back up corrupted history: {}",
                    file_path.display()
                ));
            }
        }
        let _ = fs::create_dir_all(self.dir.join(session_id));
        let _ = fs::write(&file_path, "[]");
        Vec::new()
    }

    pub fn read_history(&self, session_id: &str) -> Vec<ChatMessage> {
        let entries = self.load_raw(session_id);
        let start = entries.len().saturating_sub(self.max_history);
        entries[start..]
            .iter()
            .map(|e| ChatMessage::new(&e.role, e.content.clone()))
            .collect()
    }

    pub fn append(&self, session_id: &str, user_content: &str, assistant_content: &str) {
        let mut entries = self.load_raw(session_id);
        let ts = now_ms();
        entries.push(HistoryEntry {
            role: "user".to_string(),
            content: user_content.to_string(),
            ts: Some(ts),
        });
        entries.push(HistoryEntry {
            role: "assistant".to_string(),
            content: assistant_content.to_string(),
            ts: Some(ts),
        });
        if entries.len() > self.max_history {
            let start = entries.len() - self.max_history;
            entries = entries[start..].to_vec();
        }
        let text = serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_string());
        let _ = fs::write(self.history_path(session_id), text);
    }

    pub fn save_diagram(&self, session_id: &str, code: &str) -> std::io::Result<()> {
        let file_path = self.diagram_path(session_id);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = format!("{}.tmp-{}", file_path.display(), std::process::id());
        let payload = Diagram {
            code: code.to_string(),
            ts: Some(now_ms()),
        };
        let text = serde_json::to_string(&payload).unwrap_or_default();
        fs::write(&tmp_path, text)?;
        fs::rename(&tmp_path, &file_path)
    }

    pub fn read_diagram(&self, session_id: &str) -> Option<Diagram> {
        if !self.is_valid_id(session_id) {
            return None;
        }
        let file_path = self.diagram_path(session_id);
        if !file_path.is_file() {
            return None;
        }
        let parsed = fs::read_to_string(&file_path)
            .ok()
            .and_then(|text| serde_json::from_str::<Diagram>(&text).ok());
        if parsed.is_some() {
            return parsed;
        }
        // 损坏文件备份后返回 null，让 checkSession 回退到 history 派生路径
        let backup = format!("{}.corrupt-{}", file_path.display(), now_ms());
        if fs::rename(&file_path, &backup).is_ok() {
            logger::warn(&format!(
                "Corrupted diagram.json backed up, falling back to history: {}",
                file_path.display()
            ));
        }
        None
    }
}

/// 仅清理旧的全局会话目录（config.session.dir），绝不触碰 run/users/。
pub fn cleanup_expired_sessions(config: &Config) {
    let dir = &config.session.dir;
    if !dir.exists() {
        return;
    }
    if config.session.ttl_days <= 0 {
        return;
    }
    let ttl_ms = config.session.ttl_days.saturating_mul(86_400_000);
    let now = now_ms();
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let folder = entry.path();
        let history = folder.join("history.json");
        let target = if history.exists() { history } else { folder.clone() };
        let Ok(meta) = fs::metadata(&target) else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if now - mtime > ttl_ms {
            if fs::remove_dir_all(&folder).is_ok() {
                logger::info(&format!(
                    "Cleaned up expired session: {}",
                    entry.file_name().to_string_lossy()
                ));
            }
        }
    }
}

#[allow(dead_code)]
pub fn _unused_path(_p: &Path) {}
