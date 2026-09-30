//! Telegram 监听的守卫（ADR-0003）：起监听前的基准 offset、只认本卡片之后的文本、同一 Bot 只许一个监听。
//! 纯逻辑放这里，`commands.rs` / `mcp_handler.rs` 只负责调用。

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// 清完积压后，下一次 `getUpdates` 该从哪个 offset 开始：
/// 有最后一条更新就从它之后开始，没有积压就从 0（Telegram 语义：从最早未确认的开始）。
pub fn baseline_offset(last_update_id: Option<i32>) -> i32 {
    last_update_id.map(|id| id + 1).unwrap_or(0)
}

/// 文本回复是否属于本卡片：只认操作消息之后发来的。
/// 操作消息 ID 未知（`None` 或发送时拿不到 ID 的 0）时不过滤，退回原行为。
pub fn text_is_for_card(message_id: i32, operation_message_id: Option<i32>) -> bool {
    match operation_message_id {
        Some(op) if op > 0 => message_id > op,
        _ => true,
    }
}

/// 同一 Bot token 同一时刻只许一个 getUpdates 监听：拿到锁才起监听，放掉（drop）即释放。
/// 与提问窗口托管方选举同一机制（`File::try_lock`），进程崩溃时系统自动释放。
pub struct ListenerLease {
    _lock: File,
}

impl ListenerLease {
    /// 拿不到锁返回 `Ok(None)`：说明别的进程正在监听这个 Bot。
    pub fn acquire(dir: &Path, bot_token: &str) -> std::io::Result<Option<Self>> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(dir, bot_token))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self { _lock: lock })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// 锁文件路径：文件名只放 token 的哈希，不泄露 token 本身。
pub fn lock_path(dir: &Path, bot_token: &str) -> PathBuf {
    let digest = ring::digest::digest(&ring::digest::SHA256, bot_token.as_bytes());
    let short = hex::encode(&digest.as_ref()[..8]);
    dir.join(format!("cunzhi-telegram-{short}.lock"))
}

/// 把 Telegram 那边积压的更新一次性作废并返回基准 offset。
/// `offset=-1` 是 getUpdates 自带语义：只返回最后一条，并把之前的全部确认掉。
pub async fn drain_pending(bot: &teloxide::Bot) -> Result<i32, teloxide::RequestError> {
    use teloxide::prelude::*;
    let updates = bot.get_updates().offset(-1).limit(1).await?;
    Ok(baseline_offset(updates.last().map(|u| u.id.0 as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 没有积压时从零开始() {
        assert_eq!(baseline_offset(None), 0);
    }

    #[test]
    fn 有积压时从最后一条之后开始() {
        assert_eq!(baseline_offset(Some(41)), 42);
    }

    #[test]
    fn 操作消息之后的文本才算本卡片的() {
        assert!(text_is_for_card(101, Some(100)));
        assert!(!text_is_for_card(100, Some(100)));
        assert!(!text_is_for_card(99, Some(100)));
    }

    #[test]
    fn 操作消息编号未知时不过滤() {
        assert!(text_is_for_card(5, None));
        assert!(text_is_for_card(5, Some(0)));
    }

    #[test]
    fn 锁文件名不含token且不同token不同文件() {
        let dir = Path::new("/tmp/x");
        let a = lock_path(dir, "123456:ABC-secret");
        let b = lock_path(dir, "123456:ABC-other");
        assert_ne!(a, b);
        assert!(a.starts_with(dir));
        assert!(!a.to_string_lossy().contains("secret"));
        assert_eq!(lock_path(dir, "123456:ABC-secret"), a, "同一 token 路径稳定");
    }

    #[test]
    fn 同一bot第二个监听拿不到锁_释放后能拿到() {
        let dir = tempfile::tempdir().unwrap();
        let first = ListenerLease::acquire(dir.path(), "tok").unwrap();
        assert!(first.is_some());
        assert!(ListenerLease::acquire(dir.path(), "tok").unwrap().is_none(), "第二个应被拒");
        assert!(ListenerLease::acquire(dir.path(), "other").unwrap().is_some(), "别的 Bot 不受影响");
        drop(first);
        assert!(ListenerLease::acquire(dir.path(), "tok").unwrap().is_some(), "释放后能再拿");
    }
}
