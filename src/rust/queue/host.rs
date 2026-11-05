//! 提问窗口一侧：在 Unix socket 上收提问、排队，回答后按原连接送回。
use super::{Card, CardQueue};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

/// 队列每次变化后交给界面的内容。
#[derive(Debug, Clone)]
pub struct QueueChange {
    pub cards: Vec<Card>,
    /// 待会处理的卡片（ADR-0005），托盘子菜单用。
    pub parked: Vec<Card>,
    /// 队首换了一张（含由空变有、由有变空）。
    pub head_changed: bool,
}

type Notify = Arc<dyn Fn(QueueChange) + Send + Sync>;

#[derive(Default)]
struct Inner {
    queue: CardQueue,
    waiters: HashMap<String, oneshot::Sender<String>>,
}

#[derive(Clone)]
pub struct QueueHost {
    inner: Arc<Mutex<Inner>>,
    notify: Notify,
    /// 通知串行发出，并记住上次通知的队首；每次都读最新队列，晚到的通知也不会带旧状态
    notified_head: Arc<Mutex<Option<String>>>,
}

impl QueueHost {
    pub fn new(notify: impl Fn(QueueChange) + Send + Sync + 'static) -> Self {
        Self { inner: Arc::default(), notify: Arc::new(notify), notified_head: Arc::default() }
    }

    /// 持续接收提问，直到 listener 出错。
    pub async fn serve(&self, binding: super::client::HostBinding) {
        while let Ok((stream, _)) = binding.listener.accept().await {
            let host = self.clone();
            tokio::spawn(async move { host.handle(stream).await });
        }
    }

    /// 一个连接 = 一次提问：读一行提问，等回答写回一行；对方先断开就撤卡。
    async fn handle(&self, stream: UnixStream) {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return; // 只是探测托管方是否活着
        }
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else { return };
        let Some(id) = request.get("id").and_then(|v| v.as_str()).map(str::to_string) else { return };

        let (tx, rx) = oneshot::channel();
        let card = Card { id: id.clone(), request, enqueued_at_ms: chrono::Utc::now().timestamp_millis() };
        self.mutate(|inner| {
            inner.waiters.insert(id.clone(), tx);
            inner.queue.push(card);
        });

        let mut rest = String::new();
        tokio::select! {
            answer = rx => {
                // Err = 窗口退出（close_all）：直接断开，提问方按取消处理
                if let Ok(answer) = answer {
                    let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                    let _ = write.shutdown().await;
                }
            }
            _ = reader.read_line(&mut rest) => {
                self.mutate(|inner| {
                    inner.waiters.remove(&id);
                    inner.queue.remove(&id);
                });
            }
        }
    }

    /// 在锁内改队列，再通知界面。
    fn mutate<T>(&self, change: impl FnOnce(&mut Inner) -> T) -> T {
        let result = change(&mut self.inner.lock().unwrap());
        self.notify_latest();
        result
    }

    /// 通知时重新读队列：不论多个改动的通知谁先谁后，界面最后看到的都是最新队列。
    fn notify_latest(&self) {
        let mut notified_head = self.notified_head.lock().unwrap();
        let (cards, parked) = {
            let inner = self.inner.lock().unwrap();
            (inner.queue.snapshot(), inner.queue.parked_snapshot())
        };
        let head = cards.first().map(|c| c.id.clone());
        let head_changed = *notified_head != head;
        *notified_head = head;
        (self.notify)(QueueChange { cards, parked, head_changed });
    }

    pub fn snapshot(&self) -> Vec<Card> {
        self.inner.lock().unwrap().queue.snapshot()
    }

    /// 回答一张卡片：移出队列并把回答写回提问方。返回卡片是否还在。
    pub fn answer(&self, id: &str, response: String) -> bool {
        if !self.inner.lock().unwrap().waiters.contains_key(id) {
            return false;
        }
        let waiter = self.mutate(|inner| {
            inner.queue.remove(id);
            inner.waiters.remove(id)
        });
        waiter.map_or(false, |tx| tx.send(response).is_ok())
    }

    pub fn parked_snapshot(&self) -> Vec<Card> {
        self.inner.lock().unwrap().queue.parked_snapshot()
    }

    /// 待会处理：移出队列，提问方继续等。返回是否移动了。
    pub fn park(&self, id: &str) -> bool {
        self.mutate(|inner| inner.queue.park(id))
    }

    /// 把待会处理的卡片放回队首。返回是否移动了。
    pub fn resume(&self, id: &str) -> bool {
        self.mutate(|inner| inner.queue.resume(id))
    }

    /// 退出前调用：所有还在等的提问方都会收到连接关闭。
    pub fn close_all(&self) {
        self.mutate(|inner| {
            inner.waiters.clear();
            inner.queue = CardQueue::new();
        });
    }
}
