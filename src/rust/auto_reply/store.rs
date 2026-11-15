//! 无人值守配置与自动回复记录的读写（ADR-0006）。
//! 配置单独一个文件：设置页是另一个进程，整份 AppConfig 存盘会盖掉托盘刚改的模式。
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// 一直等（和以前一样）。
    #[default]
    Wait,
    /// 超时按推荐。
    Timeout,
    /// 全权：不弹卡片，立刻自动回复。
    Full,
}

pub const DEFAULT_TIMEOUT_MINUTES: u32 = 60;
pub const MAX_TIMEOUT_MINUTES: u32 = 1440;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoReplyConfig {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "default_timeout_minutes")]
    pub timeout_minutes: u32,
}

fn default_timeout_minutes() -> u32 {
    DEFAULT_TIMEOUT_MINUTES
}

impl Default for AutoReplyConfig {
    fn default() -> Self {
        Self { mode: Mode::Wait, timeout_minutes: DEFAULT_TIMEOUT_MINUTES }
    }
}

impl AutoReplyConfig {
    /// 分钟数限制在 1–1440。
    pub fn normalized(self) -> Self {
        Self { timeout_minutes: self.timeout_minutes.clamp(1, MAX_TIMEOUT_MINUTES), ..self }
    }
}

/// 配置和记录所在目录：`CUNZHI_AUTO_REPLY_DIR`（测试隔离用）或 `config.json` 所在目录。
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CUNZHI_AUTO_REPLY_DIR") {
        return PathBuf::from(d);
    }
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("cunzhi")
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("auto_reply.json")
}

pub fn log_path(dir: &Path) -> PathBuf {
    dir.join("auto-replies.md")
}

/// 读不到、读坏了都按「一直等」，绝不默认成全权。
pub fn load_from(dir: &Path) -> AutoReplyConfig {
    std::fs::read_to_string(config_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str::<AutoReplyConfig>(&s).ok())
        .unwrap_or_default()
        .normalized()
}

/// 临时文件 + rename，读的一方不会读到半个文件。
pub fn save_to(dir: &Path, config: &AutoReplyConfig) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("auto_reply.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&config.normalized())?)?;
    std::fs::rename(&tmp, config_path(dir))
}

/// 只改分钟数：先从磁盘重读，不盖掉托盘里刚切的模式。
pub fn set_timeout_in(dir: &Path, minutes: u32) -> io::Result<AutoReplyConfig> {
    let config = AutoReplyConfig { timeout_minutes: minutes, ..load_from(dir) }.normalized();
    save_to(dir, &config)?;
    Ok(config)
}

pub fn load() -> AutoReplyConfig {
    load_from(&dir())
}

pub fn save(config: &AutoReplyConfig) -> io::Result<()> {
    save_to(&dir(), config)
}

/// 记录一次自动回复（追加一节 Markdown）。
pub fn append_log(dir: &Path, card: &crate::queue::Card, answer: &super::AutoAnswer) -> io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let source = card.request.get("session_id").and_then(|v| v.as_str()).unwrap_or("未知来源");
    let message = card.request.get("message").and_then(|v| v.as_str()).unwrap_or("");
    let question: String = message.lines().take(12).collect::<Vec<_>>().join("\n> ");
    let selected = answer.selected.as_deref().map(|s| format!("「{s}」")).unwrap_or_else(|| "（未选选项）".into());
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let entry = format!(
        "## {time} · {source}\n\n> {question}\n\n**选项**：{selected}\n\n{}\n\n---\n\n",
        answer.text
    );
    std::fs::OpenOptions::new().create(true).append(true).open(log_path(dir))?.write_all(entry.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_broken_file_means_wait() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_from(d.path()), AutoReplyConfig::default());
        assert_eq!(load_from(d.path()).mode, Mode::Wait);
        std::fs::write(config_path(d.path()), "{ 坏了").unwrap();
        assert_eq!(load_from(d.path()).mode, Mode::Wait);
        std::fs::write(config_path(d.path()), r#"{"mode":"something_else"}"#).unwrap();
        assert_eq!(load_from(d.path()).mode, Mode::Wait);
    }

    #[test]
    fn save_then_load_round_trips_and_clamps() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("not-yet");
        save_to(&sub, &AutoReplyConfig { mode: Mode::Full, timeout_minutes: 30 }).unwrap();
        assert_eq!(load_from(&sub), AutoReplyConfig { mode: Mode::Full, timeout_minutes: 30 });
        save_to(&sub, &AutoReplyConfig { mode: Mode::Timeout, timeout_minutes: 0 }).unwrap();
        assert_eq!(load_from(&sub).timeout_minutes, 1);
        std::fs::write(config_path(&sub), r#"{"mode":"timeout","timeout_minutes":99999}"#).unwrap();
        assert_eq!(load_from(&sub), AutoReplyConfig { mode: Mode::Timeout, timeout_minutes: 1440 });
        std::fs::write(config_path(&sub), r#"{"mode":"timeout"}"#).unwrap();
        assert_eq!(load_from(&sub).timeout_minutes, 60);
    }

    #[test]
    fn set_timeout_keeps_mode_chosen_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        save_to(d.path(), &AutoReplyConfig { mode: Mode::Full, timeout_minutes: 60 }).unwrap();
        let saved = set_timeout_in(d.path(), 30).unwrap();
        assert_eq!(saved, AutoReplyConfig { mode: Mode::Full, timeout_minutes: 30 });
        assert_eq!(load_from(d.path()), saved);
    }

    #[test]
    fn log_appends_source_question_and_answer() {
        let d = tempfile::tempdir().unwrap();
        let card = crate::queue::Card {
            id: "c1".into(),
            request: serde_json::json!({ "id": "c1", "message": "## 选哪个？\n细节", "session_id": "/u/me/proj:main" }),
            enqueued_at_ms: 0,
        };
        let a = super::super::AutoAnswer { selected: Some("A（推荐）".into()), text: "【自动回复，非用户本人】说明".into() };
        append_log(d.path(), &card, &a).unwrap();
        append_log(d.path(), &card, &super::super::AutoAnswer { selected: None, text: "第二次".into() }).unwrap();
        let log = std::fs::read_to_string(log_path(d.path())).unwrap();
        assert_eq!(log.matches("\n## ").count() + usize::from(log.starts_with("## ")), 2, "{log}");
        assert!(log.contains("/u/me/proj:main"), "{log}");
        assert!(log.contains("选哪个？"), "{log}");
        assert!(log.contains("A（推荐）"), "{log}");
        assert!(log.contains("（未选选项）"), "{log}");
    }
}
