//! 飞书长连接（WebSocket + pbbp2 帧）。协议按官方 Go SDK `ws/client.go`：
//! 取地址 → 连上 → 定时 ping（pong 可能带新配置）→ 数据帧拼齐后处理、回 ack → 断了等一会重连。
//! 事件处理要在 3 秒内 ack，否则飞书重推：这里只解析、塞进 mpsc，马上 ack。
use super::api::{Api, WsConfig};
use super::channel::MessageIndex;
use super::frame::{Assembler, Frame, METHOD_CONTROL};
use super::proto;
use super::store::{self, LastSender};
use crate::im::channel::ImEvent;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::Message;

/// 一次连接要用的东西。
pub struct Session {
    pub open_id: String,
    pub index: MessageIndex,
    pub events: UnboundedSender<ImEvent>,
    /// 写连接状态、最近发消息的人的目录（和 feishu.json 同目录）
    pub state_dir: PathBuf,
}

impl Session {
    fn status(&self, text: &str) {
        let line = format!("{}（{}）", text, chrono::Local::now().format("%m-%d %H:%M:%S"));
        let _ = std::fs::write(self.state_dir.join("feishu-status.txt"), line);
    }

    /// 处理一条完整事件，返回 ack 里的响应。
    fn handle_payload(&self, payload: &[u8]) -> Value {
        let index = self.index.clone();
        let lookup = move |m: &str| index.lock().unwrap().get(m).cloned();
        let parsed = proto::parse_event(payload, &self.open_id, &lookup);
        if let Some(sender) = parsed.sender.as_ref().filter(|s| **s != self.open_id) {
            // 不是本人（或还没设本人）：记下来，设置页可以「设为本人」
            let text = serde_json::from_slice::<Value>(payload)
                .ok()
                .and_then(|v| v.pointer("/event/message/content").and_then(Value::as_str).map(str::to_string))
                .and_then(|c| serde_json::from_str::<Value>(&c).ok())
                .and_then(|c| c["text"].as_str().map(|t| t.chars().take(40).collect::<String>()))
                .unwrap_or_else(|| "（点了卡片按钮）".into());
            let at = chrono::Local::now().format("%m-%d %H:%M").to_string();
            let _ = store::save_last_sender_to(&self.state_dir, &LastSender { open_id: sender.clone(), text, at });
            crate::log_important!(info, "飞书：忽略非本人的消息 {}", sender);
        }
        if let Some(event) = parsed.event {
            let _ = self.events.send(event);
        }
        if parsed.is_card_action {
            json!({ "toast": { "type": "info", "content": "已收到" } })
        } else {
            json!({})
        }
    }
}

/// 连一次，直到断开。Err = 断开原因。
pub async fn session(url: &str, service: i32, config: &mut WsConfig, s: &Session) -> Result<(), String> {
    let (ws, _) = tokio_tungstenite::connect_async(url).await.map_err(|e| format!("连接失败：{e}"))?;
    let (mut sink, mut stream) = ws.split();
    s.status("已连接");
    crate::log_important!(info, "飞书长连接已建立");
    let mut ping = tokio::time::interval(Duration::from_secs(config.ping_interval.max(1)));
    let mut assembler = Assembler::default();
    loop {
        tokio::select! {
            _ = ping.tick() => {
                sink.send(Message::Binary(Frame::ping(service).encode())).await.map_err(|e| e.to_string())?;
            }
            message = stream.next() => {
                let bytes = match message {
                    None => return Err("连接被关闭".into()),
                    Some(Err(e)) => return Err(e.to_string()),
                    Some(Ok(Message::Binary(b))) => b,
                    Some(Ok(Message::Ping(p))) => {
                        let _ = sink.send(Message::Pong(p)).await;
                        continue;
                    }
                    Some(Ok(Message::Close(_))) => return Err("服务端关闭了连接".into()),
                    Some(Ok(_)) => continue,
                };
                let started = Instant::now();
                let frame = match Frame::decode(&bytes) {
                    Ok(f) => f,
                    Err(e) => {
                        crate::log_important!(warn, "飞书帧解析失败: {}", e);
                        continue;
                    }
                };
                if frame.method == METHOD_CONTROL {
                    // pong 的 payload 是新的 ClientConfig
                    if frame.header("type") == Some("pong") {
                        if let Some(v) = frame.payload.as_deref().and_then(|p| serde_json::from_slice::<Value>(p).ok()) {
                            let before = config.ping_interval;
                            config.merge(&v);
                            if config.ping_interval != before {
                                ping = tokio::time::interval(Duration::from_secs(config.ping_interval.max(1)));
                                ping.tick().await;
                            }
                        }
                    }
                    continue;
                }
                // 分片没拼齐就先不 ack（与官方 SDK 一致）
                let Some(payload) = assembler.push(&frame, Instant::now(), Duration::from_secs(5)) else { continue };
                let response = s.handle_payload(&payload);
                let ack = frame.ack(200, &response, started.elapsed().as_millis() as u64);
                sink.send(Message::Binary(ack.encode())).await.map_err(|e| e.to_string())?;
            }
        }
    }
}

/// 一直连着：断了等一会重连（官方默认 120 秒太久，最多等 30 秒）。
pub async fn run(api: Arc<Api>, open_id: String, index: MessageIndex, events: UnboundedSender<ImEvent>) {
    let s = Session { open_id, index, events, state_dir: store::dir() };
    let mut failures: u32 = 0;
    loop {
        let wait = match api.ws_endpoint().await {
            Ok((url, mut config, service)) => {
                let started = Instant::now();
                let reason = session(&url, service, &mut config, &s).await.err().unwrap_or_default();
                crate::log_important!(warn, "飞书长连接断开: {}", reason);
                s.status(&format!("已断开，重连中：{reason}"));
                // 连上过一阵子再断，从头计
                if started.elapsed() > Duration::from_secs(60) {
                    failures = 0;
                }
                config.reconnect_interval
            }
            Err(e) => {
                crate::log_important!(warn, "飞书取长连接地址失败: {}", e);
                s.status(&format!("连接失败：{e}"));
                WsConfig::default().reconnect_interval
            }
        };
        failures = failures.saturating_add(1);
        let backoff = (2u64.saturating_pow(failures.min(5))).min(wait).min(30);
        tokio::time::sleep(Duration::from_secs(backoff)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::METHOD_DATA;
    use super::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    fn event_frame(seq: u64, payload: Value) -> Frame {
        Frame {
            seq_id: seq,
            service: 7,
            method: METHOD_DATA,
            headers: vec![("type".into(), "event".into()), ("message_id".into(), format!("m{seq}")), ("sum".into(), "1".into()), ("seq".into(), "0".into())],
            payload: Some(payload.to_string().into_bytes()),
            ..Default::default()
        }
    }

    fn text_event(sender: &str, text: &str) -> Value {
        json!({
            "schema": "2.0",
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_id": { "open_id": sender } },
                "message": { "message_id": "om_x", "chat_type": "p2p", "message_type": "text",
                             "content": json!({ "text": text }).to_string() },
            },
        })
    }

    /// 假飞书：连上后发给定的帧，收回客户端发来的所有帧。
    async fn fake_server(frames: Vec<Frame>) -> (String, mpsc::UnboundedReceiver<Frame>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws?service_id=7", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            for f in frames {
                ws.send(Message::Binary(f.encode())).await.unwrap();
            }
            while let Some(Ok(Message::Binary(b))) = ws.next().await {
                let _ = tx.send(Frame::decode(&b).unwrap());
            }
        });
        (url, rx)
    }

    fn session_for(dir: &std::path::Path) -> (Session, mpsc::UnboundedReceiver<ImEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Session { open_id: "ou_me".into(), index: Arc::default(), events: tx, state_dir: dir.to_path_buf() }, rx)
    }

    #[tokio::test]
    async fn events_from_me_are_forwarded_and_acked() {
        let dir = tempfile::tempdir().unwrap();
        let (s, mut events) = session_for(dir.path());
        let (url, mut sent) = fake_server(vec![event_frame(5, text_event("ou_me", "1 好"))]).await;
        let mut config = WsConfig { ping_interval: 3600, ..Default::default() };
        let task = tokio::spawn(async move { session(&url, 7, &mut config, &s).await });

        let event = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
        assert_eq!(event, ImEvent::Text { card_id: None, text: "1 好".into() });

        // 连上时的 ping 和 ack 谁先发不确定，按类型找
        let mut got = Vec::new();
        for _ in 0..2 {
            got.push(tokio::time::timeout(Duration::from_secs(5), sent.recv()).await.unwrap().unwrap());
        }
        let ping = got.iter().find(|f| f.method == METHOD_CONTROL).expect("应发 ping");
        assert_eq!((ping.header("type"), ping.service), (Some("ping"), 7));
        let ack = got.iter().find(|f| f.method == METHOD_DATA).expect("应回 ack");
        assert_eq!(ack.seq_id, 5);
        assert!(ack.header("biz_rt").is_some());
        let body: Value = serde_json::from_slice(ack.payload.as_ref().unwrap()).unwrap();
        assert_eq!(body["code"], 200);
        assert!(std::fs::read_to_string(dir.path().join("feishu-status.txt")).unwrap().starts_with("已连接"));
        task.abort();
    }

    #[tokio::test]
    async fn stranger_is_recorded_not_forwarded() {
        let dir = tempfile::tempdir().unwrap();
        let (s, mut events) = session_for(dir.path());
        let (url, mut sent) = fake_server(vec![event_frame(1, text_event("ou_other", "你好机器人"))]).await;
        let mut config = WsConfig { ping_interval: 3600, ..Default::default() };
        let task = tokio::spawn(async move { session(&url, 7, &mut config, &s).await });
        // 等 ack 回来，说明已处理完
        tokio::time::timeout(Duration::from_secs(5), sent.recv()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), sent.recv()).await.unwrap();
        assert!(events.try_recv().is_err());
        let last = store::load_last_sender_from(dir.path()).unwrap();
        assert_eq!((last.open_id.as_str(), last.text.as_str()), ("ou_other", "你好机器人"));
        task.abort();
    }

    #[tokio::test]
    async fn closed_connection_ends_session_with_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let _ = ws.close(None).await;
        });
        let dir = tempfile::tempdir().unwrap();
        let (s, _events) = session_for(dir.path());
        let mut config = WsConfig { ping_interval: 3600, ..Default::default() };
        let result = tokio::time::timeout(Duration::from_secs(5), session(&url, 7, &mut config, &s)).await.unwrap();
        assert!(result.is_err());
    }
}
