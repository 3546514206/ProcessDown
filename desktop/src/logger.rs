//! 简单分级日志：同步写 run/processdown.log，仅当 stdout 是 TTY 时镜像到控制台，
//! 落盘前对 API key / Authorization 等敏感串做脱敏（与 Web 版行为一致）。

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use std::fs::OpenOptions;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

const DEBUG: u8 = 0;
const INFO: u8 = 1;
const WARN: u8 = 2;
const ERROR: u8 = 3;

struct Logger {
    level: AtomicU8,
    log_file: Option<PathBuf>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
static MASK_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();

/// 初始化日志级别与日志文件。进程生命周期内只生效一次。
pub fn init(level: &str) {
    let parsed = match level {
        "debug" => DEBUG,
        "info" => INFO,
        "warn" => WARN,
        "error" => ERROR,
        _ => INFO,
    };
    let _ = LOGGER.get_or_init(|| Logger {
        level: AtomicU8::new(parsed),
        log_file: init_log_file(),
    });
}

fn init_log_file() -> Option<PathBuf> {
    let dir = std::env::current_dir().ok()?.join("run");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("processdown.log"))
}

fn logger() -> &'static Logger {
    LOGGER.get_or_init(|| Logger {
        level: AtomicU8::new(INFO),
        log_file: init_log_file(),
    })
}

fn mask_patterns() -> &'static Vec<Regex> {
    MASK_PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r#"(?i)(api[_-]?key["']?\s*[=:]\s*)["']?([a-zA-Z0-9_-]{20,})"#).unwrap(),
            Regex::new(r#"(?i)(LLM_API_KEY["']?\s*[=:]\s*)["']?([a-zA-Z0-9_-]{20,})"#).unwrap(),
            Regex::new(r#"(?i)(Authorization["']?\s*[=:]\s*)["']?(Bearer\s+)?[a-zA-Z0-9_-]{20,}"#)
                .unwrap(),
            Regex::new(r#"(?i)(api[_-]?secret["']?\s*[=:]\s*)["']?([a-zA-Z0-9_-]{20,})"#).unwrap(),
            Regex::new(r#"([a-zA-Z0-9_-]{20,})@[a-zA-Z0-9._-]+"#).unwrap(),
        ]
    })
}

fn mask(text: &str) -> String {
    let mut out = text.to_string();
    let patterns = mask_patterns();
    for (i, re) in patterns.iter().enumerate() {
        out = if i == 4 {
            re.replace_all(&out, "[REDACTED]@[HOST]").into_owned()
        } else {
            re.replace_all(&out, "${1}[REDACTED]").into_owned()
        };
    }
    out
}

fn log(level: u8, label: &str, message: &str) {
    let lg = logger();
    if lg.level.load(Ordering::Relaxed) > level {
        return;
    }
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let line = format!("[{}] [{}] {}", timestamp, label, mask(message));

    if std::io::stdout().is_terminal() {
        if level >= ERROR {
            eprintln!("{}", line);
        } else {
            println!("{}", line);
        }
    }
    if let Some(path) = &lg.log_file {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{}", line);
        }
    }
}

pub fn debug(message: &str) {
    log(DEBUG, "DEBUG", message);
}

pub fn info(message: &str) {
    log(INFO, "INFO", message);
}

pub fn warn(message: &str) {
    log(WARN, "WARN", message);
}

pub fn error(message: &str) {
    log(ERROR, "ERROR", message);
}
