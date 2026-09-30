//! 提问方一侧（每个 agent 的 MCP 服务器）：把提问交给提问窗口并等回答。
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// 本机唯一的提问窗口 socket 路径（按用户区分）。
pub fn socket_path() -> PathBuf {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
    std::env::temp_dir().join(format!("cunzhi-queue-{}.sock", user))
}

/// 托管方手里的 socket：连同选举锁一起持有，进程退出时锁自动释放。
pub struct HostBinding {
    pub listener: UnixListener,
    _lock: std::fs::File,
}

/// 托管方绑定 socket。用 `<socket>.lock` 文件锁选举：拿到锁的才托管，
/// 拿不到说明已有活着的托管方，返回 None；拿到锁时残留的 socket 文件直接删掉重绑。
pub async fn bind_host(path: &Path) -> io::Result<Option<HostBinding>> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(Some(HostBinding { listener: UnixListener::bind(path)?, _lock: lock }))
}

/// 提问并等回答。Some(回答)；None = 提问窗口在回答前退出了。
pub async fn ask(path: &Path, request: &serde_json::Value) -> io::Result<Option<String>> {
    ask_on(UnixStream::connect(path).await?, request).await
}

/// 连不上时调用 spawn 拉起提问窗口，再在 wait 时间内重试连接。
pub async fn ask_or_spawn(
    path: &Path,
    request: &serde_json::Value,
    spawn: impl FnOnce() -> io::Result<()>,
    wait: Duration,
) -> io::Result<Option<String>> {
    if let Ok(stream) = UnixStream::connect(path).await {
        return ask_on(stream, request).await;
    }
    spawn()?;
    let deadline = Instant::now() + wait;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        match UnixStream::connect(path).await {
            Ok(stream) => return ask_on(stream, request).await,
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => {}
        }
    }
}

/// 跑 fut 直到出结果，或 ct 被取消（agent 那边放弃了这次提问）。
/// 取消时 fut 被丢弃，它持有的 socket 连接随之关闭，提问窗口按「断开即撤卡」把卡片撤走。
pub async fn until_cancelled<T>(
    ct: &tokio_util::sync::CancellationToken,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        result = fut => Some(result),
        _ = ct.cancelled() => None,
    }
}

async fn ask_on(stream: UnixStream, request: &serde_json::Value) -> io::Result<Option<String>> {
    let (read, mut write) = stream.into_split();
    write.write_all(format!("{}\n", serde_json::to_string(request)?).as_bytes()).await?;
    let mut line = String::new();
    if BufReader::new(read).read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end().to_string()))
}
