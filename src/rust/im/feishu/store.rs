//! 飞书配置单独存 `feishu.json`（和 config.json 同目录）：设置页是另一个进程，
//! 放进 AppConfig 会被整份存盘覆盖（ADR-0006 同样的理由）。
//! 「最近给机器人发消息的人」由提问窗口写进另一个文件，避免和设置页互相覆盖。
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FeishuConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
    /// 本人的 open_id；空 = 谁的消息都不处理（ADR-0007 D6）
    #[serde(default)]
    pub user_open_id: String,
}

impl FeishuConfig {
    /// 凭据齐了、也打开了，才连。
    pub fn ready(&self) -> bool {
        self.enabled && !self.app_id.trim().is_empty() && !self.app_secret.trim().is_empty()
    }
}

/// 最近给机器人发消息的人（设置页「设为本人」用）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LastSender {
    pub open_id: String,
    /// 发的那句话（开头），让你认出是不是自己
    pub text: String,
    pub at: String,
}

pub fn dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("cunzhi")
}

fn read<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// 临时文件 + rename，读的一方不会读到半个文件。
fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(value)?)?;
    std::fs::rename(&tmp, path)
}

pub fn load_from(dir: &Path) -> FeishuConfig {
    read(&dir.join("feishu.json"))
}

pub fn save_to(dir: &Path, config: &FeishuConfig) -> io::Result<()> {
    write(&dir.join("feishu.json"), config)
}

pub fn load_last_sender_from(dir: &Path) -> Option<LastSender> {
    let s: LastSender = read(&dir.join("feishu-last-sender.json"));
    (!s.open_id.is_empty()).then_some(s)
}

pub fn save_last_sender_to(dir: &Path, sender: &LastSender) -> io::Result<()> {
    write(&dir.join("feishu-last-sender.json"), sender)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_broken_file_means_disabled() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_from(d.path()), FeishuConfig::default());
        std::fs::write(d.path().join("feishu.json"), "{坏").unwrap();
        assert!(!load_from(d.path()).ready());
    }

    #[test]
    fn roundtrip_and_ready() {
        let d = tempfile::tempdir().unwrap();
        let c = FeishuConfig { enabled: true, app_id: "cli_1".into(), app_secret: "s".into(), user_open_id: String::new() };
        save_to(d.path(), &c).unwrap();
        assert_eq!(load_from(d.path()), c);
        assert!(c.ready());
        assert!(!FeishuConfig { enabled: false, ..c.clone() }.ready());
        assert!(!FeishuConfig { app_secret: " ".into(), ..c }.ready());
    }

    #[test]
    fn last_sender_is_separate_file() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load_last_sender_from(d.path()), None);
        let s = LastSender { open_id: "ou_me".into(), text: "你好".into(), at: "t".into() };
        save_last_sender_to(d.path(), &s).unwrap();
        assert_eq!(load_last_sender_from(d.path()), Some(s));
        assert_eq!(load_from(d.path()), FeishuConfig::default());
    }
}
