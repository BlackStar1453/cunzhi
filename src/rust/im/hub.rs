//! 把路由器接到一个 IM 通道上跑（飞书用，ADR-0007 第 3、4 步）。
//! 队列变化和手机事件谁先来先处理；回答交给 `answer`（提问窗口里是 `QueueHost`）。
use super::answer::{AnswerError, Reply};
use super::channel::ImChannel;
use super::router::{Action, PendingCard, Router};
use crate::queue::host::Resolution;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// 一次队列变化：待答卡片（队列 + 待会处理）和离开的卡片。
#[derive(Debug, Clone, Default)]
pub struct QueueUpdate {
    pub pending: Vec<PendingCard>,
    pub resolved: Vec<(String, Resolution)>,
}

pub type AnswerFn = Box<dyn Fn(&str, &Reply) -> Result<(), AnswerError> + Send + Sync>;

/// 一直跑到队列变化的发送端关掉。`poll_events` 会在等事件时被打断，通道实现要保证打断不丢事件。
pub async fn run(channel: Arc<dyn ImChannel>, mut updates: UnboundedReceiver<QueueUpdate>, answer: AnswerFn, retry: Duration) {
    let mut router = Router::default();
    loop {
        let actions = tokio::select! {
            update = updates.recv() => match update {
                Some(update) => router.on_queue(&update.pending, &update.resolved),
                None => return,
            },
            events = channel.poll_events() => match events {
                Ok(events) => events.iter().flat_map(|e| router.on_event(e)).collect(),
                Err(_) => {
                    // 日志由通道自己记；稍后重试
                    tokio::time::sleep(retry).await;
                    Vec::new()
                }
            },
        };
        for action in actions {
            let post_id = match &action {
                Action::Post(card) => Some(card.id.clone()),
                _ => None,
            };
            if !execute(channel.as_ref(), &answer, action).await {
                if let Some(id) = post_id {
                    router.post_failed(&id);
                }
            }
        }
    }
}

/// 执行一个动作；返回是否成功。
async fn execute(channel: &dyn ImChannel, answer: &AnswerFn, action: Action) -> bool {
    let name = channel.name();
    let result = match &action {
        Action::Post(card) => channel.post_card(card).await,
        Action::MarkAnswered { card_id, status } => channel.mark_answered(card_id, status).await,
        Action::Notify(text) => channel.notify(text).await,
        Action::AskWhich { text, candidates } => channel.ask_which(text, candidates).await,
        // 答上了不用另发确认：队列变化会把这张卡片标成「已在 X 回答」
        Action::Answer { card_id, reply } => match answer(card_id, reply) {
            Ok(()) => Ok(()),
            Err(e) => channel.notify(e.message()).await,
        },
    };
    if let Err(e) = &result {
        crate::log_important!(warn, "{} 执行 {:?} 失败: {}", name, action, e);
    }
    result.is_ok()
}

#[cfg(test)]
mod tests {
    use super::super::channel::{BoxFuture, CardView, ImEvent};
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    /// 假通道：事件从测试里的 mpsc 推进来（可打断不丢），记下所有调用。
    struct FakeChannel {
        events: tokio::sync::Mutex<mpsc::UnboundedReceiver<ImEvent>>,
        log: Mutex<Vec<String>>,
        /// 还要失败几次发卡片
        fail_posts: Mutex<u32>,
    }

    impl ImChannel for FakeChannel {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn post_card<'a>(&'a self, card: &'a CardView) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let mut fail = self.fail_posts.lock().unwrap();
                if *fail > 0 {
                    *fail -= 1;
                    return Err("网络抖动".into());
                }
                self.log.lock().unwrap().push(format!("post {}", card.id));
                Ok(())
            })
        }
        fn show_selection<'a>(&'a self, _: &'a str, _: &'a [String]) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn mark_answered<'a>(&'a self, card_id: &'a str, by: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("mark {} {}", card_id, by));
                Ok(())
            })
        }
        fn ask_which<'a>(&'a self, text: &'a str, c: &'a [(String, String)]) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("ask {} {}", text, c.len()));
                Ok(())
            })
        }
        fn notify<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("notify {}", text));
                Ok(())
            })
        }
        fn poll_events(&self) -> BoxFuture<'_, Result<Vec<ImEvent>, String>> {
            Box::pin(async move {
                match self.events.lock().await.recv().await {
                    Some(e) => Ok(vec![e]),
                    None => std::future::pending().await,
                }
            })
        }
    }

    fn pending(id: &str) -> PendingCard {
        CardView { id: id.into(), message: format!("问题 {id}"), options: vec!["继续".into()], is_markdown: true, label: id.into() }
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    struct Rig {
        channel: Arc<FakeChannel>,
        updates: mpsc::UnboundedSender<QueueUpdate>,
        events: mpsc::UnboundedSender<ImEvent>,
        answers: Arc<Mutex<Vec<(String, Reply)>>>,
    }

    fn rig(answer_result: Result<(), AnswerError>) -> Rig {
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (up_tx, up_rx) = mpsc::unbounded_channel();
        let channel = Arc::new(FakeChannel { events: tokio::sync::Mutex::new(ev_rx), log: Mutex::default(), fail_posts: Mutex::new(0) });
        let answers: Arc<Mutex<Vec<(String, Reply)>>> = Arc::default();
        let sink = answers.clone();
        let answer: AnswerFn = Box::new(move |id, reply| {
            sink.lock().unwrap().push((id.to_string(), reply.clone()));
            answer_result.clone()
        });
        tokio::spawn(run(channel.clone(), up_rx, answer, Duration::ZERO));
        Rig { channel, updates: up_tx, events: ev_tx, answers }
    }

    fn log(r: &Rig) -> Vec<String> {
        r.channel.log.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn all_cards_are_posted_and_answered_elsewhere_gets_marked() {
        let r = rig(Ok(()));
        r.updates.send(QueueUpdate { pending: vec![pending("a"), pending("b"), pending("c")], resolved: vec![] }).unwrap();
        settle().await;
        assert_eq!(log(&r), ["post a", "post b", "post c"]);
        // 在电脑上答了 b
        r.updates
            .send(QueueUpdate {
                pending: vec![pending("a"), pending("c")],
                resolved: vec![("b".into(), Resolution::Answered { source: "popup".into() })],
            })
            .unwrap();
        settle().await;
        assert_eq!(log(&r)[3], "mark b ✅ 已在电脑端回答");
    }

    #[tokio::test]
    async fn failed_post_is_retried_on_next_queue_change() {
        let r = rig(Ok(()));
        *r.channel.fail_posts.lock().unwrap() = 1;
        r.updates.send(QueueUpdate { pending: vec![pending("a")], resolved: vec![] }).unwrap();
        settle().await;
        assert!(log(&r).is_empty());
        r.updates.send(QueueUpdate { pending: vec![pending("a"), pending("b")], resolved: vec![] }).unwrap();
        settle().await;
        assert_eq!(log(&r), ["post a", "post b"]);
    }

    #[tokio::test]
    async fn typing_answers_the_only_card_and_failure_is_reported() {
        let r = rig(Err(AnswerError::Gone));
        r.updates.send(QueueUpdate { pending: vec![pending("a")], resolved: vec![] }).unwrap();
        settle().await;
        r.events.send(ImEvent::Text { card_id: None, text: "1 好".into() }).unwrap();
        settle().await;
        assert_eq!(
            *r.answers.lock().unwrap(),
            vec![("a".to_string(), Reply::Send { selected: vec!["继续".into()], text: "好".into() })]
        );
        assert!(log(&r).last().unwrap().contains("已经回答过或已撤销"));
    }

    #[tokio::test]
    async fn several_cards_ask_which_then_pick() {
        let r = rig(Ok(()));
        r.updates.send(QueueUpdate { pending: vec![pending("a"), pending("b")], resolved: vec![] }).unwrap();
        settle().await;
        r.events.send(ImEvent::Text { card_id: None, text: "先别推".into() }).unwrap();
        settle().await;
        assert_eq!(log(&r).last().unwrap(), "ask 先别推 2");
        r.events.send(ImEvent::Pick { card_id: "b".into() }).unwrap();
        settle().await;
        assert_eq!(
            *r.answers.lock().unwrap(),
            vec![("b".to_string(), Reply::Send { selected: vec![], text: "先别推".into() })]
        );
    }
}
