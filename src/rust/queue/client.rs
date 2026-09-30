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

/// 托管方绑定 socket。已有活着的托管方时返回 None；残留文件连不上则删掉重绑。
pub async fn bind_host(path: &Path) -> io::Result<Option<UnixListener>> {
    match UnixListener::bind(path) {
        Ok(listener) => Ok(Some(listener)),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            if UnixStream::connect(path).await.is_ok() {
                return Ok(None);
            }
            std::fs::remove_file(path)?;
            UnixListener::bind(path).map(Some)
        }
        Err(e) => Err(e),
    }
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

async fn ask_on(stream: UnixStream, request: &serde_json::Value) -> io::Result<Option<String>> {
    let (read, mut write) = stream.into_split();
    write.write_all(format!("{}\n", serde_json::to_string(request)?).as_bytes()).await?;
    let mut line = String::new();
    if BufReader::new(read).read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end().to_string()))
}
