//! 用户存储：文件系统后端，run/users/<username>/profile.json + sessions/<uuid>/。
//! 密码用 scrypt（N=16384, r=8, p=1, keylen=64）派生，salt 16 字节随机，只存 hex。

use crate::config::Config;
use crate::logger;
use rand::RngCore;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const MIN_PASSWORD_LENGTH: usize = 6;
const SUMMARY_LENGTH: usize = 30;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn username_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[a-zA-Z0-9_-]{3,32}$").unwrap())
}

pub fn is_valid_username(username: &str) -> bool {
    username_pattern().is_match(username)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub username: String,
    pub salt: String,
    pub password_hash: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub token_issued_at: Option<i64>,
    pub created_at: i64,
    pub last_login_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub session_id: String,
    pub summary: String,
    pub updated_at: i64,
}

pub enum RegisterError {
    InvalidUsername,
    InvalidPassword,
    UserExists,
    Io(String),
}

pub struct RegisterResult {
    pub token: String,
    pub username: String,
}

pub struct UserStore {
    dir: PathBuf,
    token_ttl_days: i64,
}

fn const_time_equal(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hash_password(password: &str, salt: &[u8]) -> String {
    let params = scrypt::Params::new(14, 8, 1, 64).expect("valid scrypt params");
    let mut out = [0u8; 64];
    scrypt::scrypt(password.as_bytes(), salt, &params, &mut out).expect("scrypt");
    hex::encode(out)
}

fn random_hex(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn slice_utf16(s: &str, max_units: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().take(max_units).collect();
    String::from_utf16_lossy(&units)
}

impl UserStore {
    pub fn new(config: &Config) -> Self {
        let _ = fs::create_dir_all(&config.users.dir);
        UserStore {
            dir: config.users.dir.clone(),
            token_ttl_days: config.auth.token_ttl_days,
        }
    }

    fn user_dir(&self, username: &str) -> PathBuf {
        self.dir.join(username)
    }

    fn profile_path(&self, username: &str) -> PathBuf {
        self.dir.join(username).join("profile.json")
    }

    fn sessions_dir(&self, username: &str) -> PathBuf {
        self.dir.join(username).join("sessions")
    }

    fn read_profile(&self, username: &str) -> Option<Profile> {
        let text = fs::read_to_string(self.profile_path(username)).ok()?;
        serde_json::from_str::<Profile>(&text).ok()
    }

    fn write_profile(&self, username: &str, profile: &Profile) -> std::io::Result<()> {
        fs::create_dir_all(self.user_dir(username))?;
        let text = serde_json::to_string_pretty(profile).unwrap_or_default();
        fs::write(self.profile_path(username), text)
    }

    pub fn register(&self, username: &str, password: &str) -> Result<RegisterResult, RegisterError> {
        if !is_valid_username(username) {
            return Err(RegisterError::InvalidUsername);
        }
        if password.encode_utf16().count() < MIN_PASSWORD_LENGTH {
            return Err(RegisterError::InvalidPassword);
        }
        if self.read_profile(username).is_some() {
            return Err(RegisterError::UserExists);
        }

        let mut salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let password_hash = hash_password(password, &salt);
        let token = random_hex(32);
        let now = now_ms();
        let profile = Profile {
            username: username.to_string(),
            salt: hex::encode(salt),
            password_hash,
            token: Some(token.clone()),
            token_issued_at: Some(now),
            created_at: now,
            last_login_at: now,
        };
        self.write_profile(username, &profile)
            .map_err(|e| RegisterError::Io(e.to_string()))?;
        let _ = fs::create_dir_all(self.sessions_dir(username));
        logger::info(&format!("User registered: {}", username));
        Ok(RegisterResult {
            token: format!("{}.{}", username, token),
            username: username.to_string(),
        })
    }

    pub fn login(&self, username: &str, password: &str) -> Option<RegisterResult> {
        if !is_valid_username(username) {
            return None;
        }
        let mut profile = self.read_profile(username)?;
        let Ok(salt) = hex::decode(&profile.salt) else {
            return None;
        };
        let hash = hash_password(password, &salt);
        if !const_time_equal(&hash, &profile.password_hash) {
            return None;
        }
        let token = random_hex(32);
        let now = now_ms();
        profile.token = Some(token.clone());
        profile.token_issued_at = Some(now);
        profile.last_login_at = now;
        self.write_profile(username, &profile).ok()?;
        logger::info(&format!("User logged in: {}", username));
        Some(RegisterResult {
            token: format!("{}.{}", username, token),
            username: username.to_string(),
        })
    }

    pub fn logout(&self, username: &str) -> bool {
        if !is_valid_username(username) {
            return false;
        }
        let Some(mut profile) = self.read_profile(username) else {
            return false;
        };
        if profile.token.is_none() {
            return false;
        }
        profile.token = None;
        profile.token_issued_at = None;
        let _ = self.write_profile(username, &profile);
        logger::info(&format!("User logged out: {}", username));
        true
    }

    /// 校验客户端 token（`<username>.<hex>`），成功返回 username。
    pub fn verify_token(&self, token: &str) -> Option<String> {
        let dot = token.find('.')?;
        let username = &token[..dot];
        let random_hex_part = &token[dot + 1..];
        if !is_valid_username(username) {
            return None;
        }
        let profile = self.read_profile(username)?;
        let stored = profile.token.as_deref()?;
        if !const_time_equal(random_hex_part, stored) {
            return None;
        }
        if self.token_ttl_days > 0 {
            if let Some(issued) = profile.token_issued_at {
                let ttl_ms = self.token_ttl_days.saturating_mul(86_400_000);
                if now_ms() - issued > ttl_ms {
                    return None;
                }
            }
        }
        Some(username.to_string())
    }

    pub fn list_sessions(&self, username: &str) -> Vec<SessionSummary> {
        if !is_valid_username(username) {
            return Vec::new();
        }
        let dir = self.sessions_dir(username);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut sessions = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            let history_path = entry.path().join("history.json");
            let Ok(text) = fs::read_to_string(&history_path) else {
                continue;
            };
            let Ok(history) = serde_json::from_str::<serde_json::Value>(&text) else {
                logger::warn(&format!(
                    "Skipped unreadable session while listing: {}",
                    history_path.display()
                ));
                continue;
            };
            let Some(items) = history.as_array() else {
                continue;
            };
            let mut summary = String::new();
            for item in items {
                if item.get("role").and_then(|r| r.as_str()) == Some("user") {
                    if let Some(content) = item.get("content").and_then(|c| c.as_str()) {
                        summary = slice_utf16(content, SUMMARY_LENGTH);
                        break;
                    }
                }
            }
            let updated_at = fs::metadata(&history_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            sessions.push(SessionSummary {
                session_id: entry.file_name().to_string_lossy().to_string(),
                summary,
                updated_at,
            });
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    }
}

#[allow(dead_code)]
pub fn profile_path_for(base: &Path, username: &str) -> PathBuf {
    base.join(username).join("profile.json")
}
