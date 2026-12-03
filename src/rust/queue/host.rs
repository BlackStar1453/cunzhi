//! 提问窗口一侧：在 Unix socket 上收提问、排队，回答后按原连接送回。
use super::{Card, CardQueue};
use crate::auto_reply::{self, AutoAnswer, AutoReplyConfig, Mode, Reason};
use std::collections::{HashMap, HashSet};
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
    /// 上次通知以来离开的卡片和原因（ADR-0007：手机上标「已在 X 端回答」）。待会处理不算离开。
    pub resolved: Vec<(String, Resolution)>,
}

/// 卡片为什么离开。
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    /// 答掉了；source 取自回答的 `metadata.source`（popup / telegram / feishu / auto_reply…，没有为空）
    Answered { source: String },
    /// 提问方断开（agent 被终止、调用被取消）
    Withdrawn,
}

fn answer_source(response: &str) -> String {
    serde_json::from_str::<serde_json::Value>(response)
        .ok()
        .and_then(|v| v.pointer("/metadata/source").and_then(|s| s.as_str()).map(str::to_string))
        .unwrap_or_default()
}

type Notify = Arc<dyn Fn(QueueChange) + Send + Sync>;
type Policy = Arc<dyn Fn() -> AutoReplyConfig + Send + Sync>;
type OnAuto = Arc<dyn Fn(&Card, &AutoAnswer) + Send + Sync>;

#[derive(Default)]
struct Inner {
    queue: CardQueue,
    waiters: HashMap<String, oneshot::Sender<String>>,
    /// 无人值守的计时起点：入队、放回队首、切换模式、输入清空中最晚的（ADR-0006）。
    clock: HashMap<String, i64>,
    /// 输入框里有没发出内容的卡片，不自动回复。
    drafts: HashSet<String>,
    /// 用户从待会处理点回来的卡片：想自己答，全权模式不代答（超时照常计时）。
    user_held: HashSet<String>,
    /// 还没通知出去的离开原因
    resolved: Vec<(String, Resolution)>,
}

impl Inner {
    fn forget(&mut self, id: &str) {
        self.queue.remove(id);
        self.clock.remove(id);
        self.drafts.remove(id);
        self.user_held.remove(id);
    }
}

#[derive(Clone)]
pub struct QueueHost {
    inner: Arc<Mutex<Inner>>,
    notify: Notify,
    /// 通知串行发出，并记住上次通知的队首；每次都读最新队列，晚到的通知也不会带旧状态
    notified_head: Arc<Mutex<Option<String>>>,
    /// 每次提问时读无人值守配置（全权时不进队列）。
    policy: Policy,
    /// 每次自动回复后调用（写自动回复记录）。
    on_auto: OnAuto,
}

impl QueueHost {
    pub fn new(notify: impl Fn(QueueChange) + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::default(),
            notify: Arc::new(notify),
            notified_head: Arc::default(),
            policy: Arc::new(AutoReplyConfig::default),
            on_auto: Arc::new(|_, _| {}),
        }
    }

    /// 接上无人值守：policy 读配置，on_auto 在每次自动回复后调用。
    pub fn with_auto_reply(
        mut self,
        policy: impl Fn() -> AutoReplyConfig + Send + Sync + 'static,
        on_auto: impl Fn(&Card, &AutoAnswer) + Send + Sync + 'static,
    ) -> Self {
        self.policy = Arc::new(policy);
        self.on_auto = Arc::new(on_auto);
        self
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

        let now = chrono::Utc::now().timestamp_millis();
        let card = Card { id: id.clone(), request, enqueued_at_ms: now };
        if (self.policy)().mode == Mode::Full {
            // 全权：不进队列、不弹窗，直接回复
            let (answer, response) = auto_reply::decide::respond(&card.request, Reason::Full);
            if write.write_all(format!("{response}\n").as_bytes()).await.is_ok() {
                let _ = write.shutdown().await;
                (self.on_auto)(&card, &answer);
            }
            return;
        }

        let (tx, rx) = oneshot::channel();
        self.mutate(|inner| {
            inner.waiters.insert(id.clone(), tx);
            inner.clock.insert(id.clone(), now);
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
                    inner.forget(&id);
                    inner.resolved.push((id.clone(), Resolution::Withdrawn));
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
        let (cards, parked, resolved) = {
            let mut inner = self.inner.lock().unwrap();
            (inner.queue.snapshot(), inner.queue.parked_snapshot(), std::mem::take(&mut inner.resolved))
        };
        let head = cards.first().map(|c| c.id.clone());
        let head_changed = *notified_head != head;
        *notified_head = head;
        (self.notify)(QueueChange { cards, parked, head_changed, resolved });
    }

    /// 按最新队列再发一次通知（新接入的订阅方，如飞书刚连上，用它拿全量；与其它通知同样串行，不会乱序）。
    pub fn renotify(&self) {
        self.notify_latest();
    }

    pub fn snapshot(&self) -> Vec<Card> {
        self.inner.lock().unwrap().queue.snapshot()
    }

    /// 回答一张卡片：移出队列并把回答写回提问方。返回卡片是否还在。
    pub fn answer(&self, id: &str, response: String) -> bool {
        if !self.inner.lock().unwrap().waiters.contains_key(id) {
            return false;
        }
        let source = answer_source(&response);
        let waiter = self.mutate(|inner| {
            inner.forget(id);
            let waiter = inner.waiters.remove(id);
            if waiter.is_some() {
                inner.resolved.push((id.to_string(), Resolution::Answered { source }));
            }
            waiter
        });
        waiter.map_or(false, |tx| tx.send(response).is_ok())
    }

    pub fn parked_snapshot(&self) -> Vec<Card> {
        self.inner.lock().unwrap().queue.parked_snapshot()
    }

    /// 待会处理：移出队列，提问方继续等。返回是否移动了。
    pub fn park(&self, id: &str) -> bool {
        self.mutate(|inner| {
            // 卡片卸载后前端不会再报「清空」，这里先清掉
            inner.drafts.remove(id);
            inner.queue.park(id)
        })
    }

    /// 把待会处理的卡片放回队首。返回是否移动了。
    pub fn resume(&self, id: &str) -> bool {
        let now = chrono::Utc::now().timestamp_millis();
        self.mutate(|inner| {
            let moved = inner.queue.resume(id);
            if moved {
                inner.clock.insert(id.to_string(), now);
                inner.user_held.insert(id.to_string());
            }
            moved
        })
    }

    /// 前端报告输入框里有没有没发出的内容；清空时重新计时（ADR-0006）。
    pub fn set_draft(&self, id: &str, has_draft: bool) {
        self.set_draft_at(id, has_draft, chrono::Utc::now().timestamp_millis());
    }

    /// 开始输入、清空输入都从 now_ms 重新计时：卡片之后被挤下队首、输入丢了，
    /// 也不会在用户刚答过一半时立刻被代答。
    pub fn set_draft_at(&self, id: &str, has_draft: bool, now_ms: i64) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.waiters.contains_key(id) {
            return;
        }
        let changed = if has_draft { inner.drafts.insert(id.to_string()) } else { inner.drafts.remove(id) };
        if changed {
            let start = inner.clock.entry(id.to_string()).or_insert(now_ms);
            *start = (*start).max(now_ms);
        }
    }

    /// 切换无人值守模式时调用：队列里的卡片从 now 重新计时；
    /// 「点回来想自己答」只管到下次换模式（之后切到全权照样代答，Q6）。
    pub fn mode_changed(&self, now_ms: i64) {
        let mut inner = self.inner.lock().unwrap();
        inner.user_held.clear();
        for value in inner.clock.values_mut() {
            *value = (*value).max(now_ms);
        }
    }

    /// 按配置自动回复到期的卡片（只看卡片队列，不看待会处理的），返回回复了几张。
    pub fn auto_answer_due(&self, now_ms: i64, config: &AutoReplyConfig) -> usize {
        let reason = match config.mode {
            Mode::Wait => return 0,
            Mode::Timeout => Reason::Timeout { minutes: config.timeout_minutes },
            Mode::Full => Reason::Full,
        };
        let limit_ms = i64::from(config.timeout_minutes) * 60_000;
        let due: Vec<Card> = {
            let inner = self.inner.lock().unwrap();
            let snapshot = inner.queue.snapshot();
            // 只有队首显示着输入框；不是队首的卡片，留下的输入标记不算
            let head = snapshot.first().map(|c| c.id.clone());
            snapshot
                .into_iter()
                .filter(|card| !(Some(&card.id) == head.as_ref() && inner.drafts.contains(&card.id)))
                .filter(|card| !(config.mode == Mode::Full && inner.user_held.contains(&card.id)))
                .filter(|card| {
                    let start = inner.clock.get(&card.id).copied().unwrap_or(card.enqueued_at_ms);
                    config.mode == Mode::Full || now_ms - start >= limit_ms
                })
                .collect()
        };
        let mut answered = 0;
        for card in due {
            let (answer, response) = auto_reply::decide::respond(&card.request, reason);
            if self.answer(&card.id, response) {
                (self.on_auto)(&card, &answer);
                answered += 1;
            }
        }
        answered
    }

    /// 退出前调用：所有还在等的提问方都会收到连接关闭。
    pub fn close_all(&self) {
        self.mutate(|inner| {
            inner.waiters.clear();
            inner.clock.clear();
            inner.drafts.clear();
            inner.user_held.clear();
            inner.queue = CardQueue::new();
        });
    }
}
