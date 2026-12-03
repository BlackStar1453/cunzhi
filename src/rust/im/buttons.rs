//! 「按按钮提交」的单卡流程（Telegram 一次一张，ADR-0003 / ADR-0007）：
//! 勾选、打字只改草稿，点「发送 / 继续」才回答。
use super::answer::{AnswerError, Reply};
use super::channel::{CardView, ImChannel, ImEvent};
use std::sync::Arc;
use std::time::Duration;

/// 驱动一张卡片时要接的外部动作。
pub struct Hooks {
    /// 镜像给提问窗口界面（勾选、文字；没有后端回答时也包括发送 / 继续）
    pub mirror: Box<dyn Fn(&ImEvent) + Send + Sync>,
    /// Some = 后端直接回答（提问窗口进程，ADR-0007）；None = 交给前端（旧的一次一进程弹窗）
    pub answer: Option<Box<dyn Fn(&Reply) -> Result<(), AnswerError> + Send + Sync>>,
    /// 轮询出错 / 恢复：(是否正常, 详情)
    pub status: Box<dyn Fn(bool, &str) + Send + Sync>,
}

/// 轮询间隔（测试里设成 0）。
#[derive(Clone, Copy)]
pub struct Pace {
    pub idle: Duration,
    pub after_error: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self { idle: Duration::from_secs(1), after_error: Duration::from_secs(5) }
    }
}

/// 一张卡片在手机上的草稿：勾了哪些、打了什么。
#[derive(Debug, Default)]
struct Draft {
    selected: Vec<String>,
    text: String,
}

impl Draft {
    /// 切换一个选项，勾选按卡片里的选项顺序排。
    fn toggle(&mut self, card: &CardView, option: &str) {
        if let Some(pos) = self.selected.iter().position(|o| o == option) {
            self.selected.remove(pos);
        } else {
            self.selected.push(option.to_string());
            self.selected.sort_by_key(|o| card.options.iter().position(|c| c == o));
        }
    }
}

/// 成功时发回手机的确认文字。
pub fn success_text(reply: &Reply, continue_prompt: &str) -> String {
    match reply {
        Reply::Continue => format!("✅ 发送成功！\n\n📝 选中的选项：\n• ⏩ {}", continue_prompt),
        Reply::Send { selected, text } => {
            let mut out = "✅ 发送成功！\n\n📝 选中的选项：\n".to_string();
            if selected.is_empty() {
                out.push_str("• 无");
            } else {
                for opt in selected {
                    out.push_str(&format!("• {}\n", opt));
                }
            }
            if !text.is_empty() {
                out.push_str(&format!("\n📝 补充说明：\n{}", text));
            }
            out
        }
    }
}

/// 驱动一张卡片直到它在这里被答上（或被外面 abort）。卡片要先由调用方发出去。
pub async fn drive_card(channel: Arc<dyn ImChannel>, card: CardView, hooks: Hooks, continue_prompt: String, pace: Pace) {
    let mut draft = Draft::default();
    let mut degraded = false;
    loop {
        let events = match channel.poll_events().await {
            Ok(events) => {
                if degraded {
                    degraded = false;
                    (hooks.status)(true, "");
                }
                events
            }
            Err(detail) => {
                // 日志由通道自己记（各家报错不同）
                if !degraded {
                    degraded = true;
                    (hooks.status)(false, &detail);
                }
                tokio::time::sleep(pace.after_error).await;
                continue;
            }
        };
        for event in events {
            let reply = match &event {
                ImEvent::Toggle { card_id, option } => {
                    if card_id != &card.id || !card.options.contains(option) {
                        continue;
                    }
                    draft.toggle(&card, option);
                    let _ = channel.show_selection(&card.id, &draft.selected).await;
                    None
                }
                ImEvent::Text { card_id, text } => {
                    if card_id.as_deref().is_some_and(|id| id != card.id) {
                        continue;
                    }
                    draft.text = text.clone();
                    None
                }
                // 一次一张的流程没有「答哪张」反问
                ImEvent::Pick { .. } => continue,
                ImEvent::Send { card_id } | ImEvent::Continue { card_id } => {
                    if card_id.as_deref().is_some_and(|id| id != card.id) {
                        continue;
                    }
                    Some(match event {
                        ImEvent::Continue { .. } => Reply::Continue,
                        _ => Reply::Send { selected: draft.selected.clone(), text: draft.text.clone() },
                    })
                }
            };
            let Some(reply) = reply else {
                (hooks.mirror)(&event);
                continue;
            };
            let Some(answer) = hooks.answer.as_ref() else {
                // 旧的一次一进程弹窗：和迁移前一样先回「发送成功」，再交给前端提交
                let text = success_text(&reply, &continue_prompt);
                let feedback = channel.clone();
                tokio::spawn(async move {
                    let _ = feedback.notify(&text).await;
                });
                (hooks.mirror)(&event);
                continue;
            };
            let result = answer(&reply);
            let text = match &result {
                Ok(()) => success_text(&reply, &continue_prompt),
                Err(e) => e.message().to_string(),
            };
            // 答上之后队首变了，调用方会 abort 本循环：反馈放进独立任务，不随它一起取消
            let feedback = channel.clone();
            tokio::spawn(async move {
                let _ = feedback.notify(&text).await;
            });
            if result.is_ok() {
                return;
            }
        }
        tokio::time::sleep(pace.idle).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::channel::BoxFuture;
    use super::*;
    use std::sync::Mutex;

    /// 假通道：按脚本一批批吐事件，吐完就一直挂着；记下所有调用。
    #[derive(Default)]
    struct FakeChannel {
        script: Mutex<Vec<Result<Vec<ImEvent>, String>>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeChannel {
        fn new(mut script: Vec<Result<Vec<ImEvent>, String>>) -> Arc<Self> {
            script.reverse();
            Arc::new(Self { script: Mutex::new(script), log: Mutex::default() })
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl ImChannel for FakeChannel {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn post_card<'a>(&'a self, card: &'a CardView) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("post {}", card.id));
                Ok(())
            })
        }
        fn show_selection<'a>(&'a self, card_id: &'a str, selected: &'a [String]) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("select {} {:?}", card_id, selected));
                Ok(())
            })
        }
        fn mark_answered<'a>(&'a self, card_id: &'a str, by: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("answered {} {}", card_id, by));
                Ok(())
            })
        }
        fn ask_which<'a>(&'a self, text: &'a str, _c: &'a [(String, String)]) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.log.lock().unwrap().push(format!("ask {}", text));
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
                let next = self.script.lock().unwrap().pop();
                match next {
                    Some(batch) => batch,
                    None => std::future::pending().await,
                }
            })
        }
    }

    fn card() -> CardView {
        CardView { id: "c1".into(), message: "要继续吗".into(), options: vec!["A".into(), "B".into()], is_markdown: false, label: String::new() }
    }

    fn toggle(id: &str, option: &str) -> ImEvent {
        ImEvent::Toggle { card_id: id.into(), option: option.into() }
    }
    fn text(id: Option<&str>, t: &str) -> ImEvent {
        ImEvent::Text { card_id: id.map(Into::into), text: t.into() }
    }

    type Answers = Arc<Mutex<Vec<Reply>>>;
    type Mirrored = Arc<Mutex<Vec<ImEvent>>>;

    fn hooks(answer_ok: Option<Result<(), AnswerError>>) -> (Hooks, Answers, Mirrored, Arc<Mutex<Vec<(bool, String)>>>) {
        let answers: Answers = Arc::default();
        let mirrored: Mirrored = Arc::default();
        let status: Arc<Mutex<Vec<(bool, String)>>> = Arc::default();
        let (a, m, s) = (answers.clone(), mirrored.clone(), status.clone());
        let hooks = Hooks {
            mirror: Box::new(move |e| m.lock().unwrap().push(e.clone())),
            answer: answer_ok.map(|r| {
                Box::new(move |reply: &Reply| {
                    a.lock().unwrap().push(reply.clone());
                    r.clone()
                }) as Box<dyn Fn(&Reply) -> Result<(), AnswerError> + Send + Sync>
            }),
            status: Box::new(move |ok, d| s.lock().unwrap().push((ok, d.to_string()))),
        };
        (hooks, answers, mirrored, status)
    }

    const FAST: Pace = Pace { idle: Duration::ZERO, after_error: Duration::ZERO };

    /// 跑到驱动自己返回，或挂起 200ms（脚本吐完）为止。返回是否自己结束。
    async fn run(channel: Arc<FakeChannel>, hooks: Hooks) -> bool {
        let finished = tokio::time::timeout(
            Duration::from_millis(200),
            drive_card(channel, card(), hooks, "请按照最佳实践继续".into(), FAST),
        )
        .await
        .is_ok();
        tokio::time::sleep(Duration::from_millis(20)).await; // 让反馈任务跑完
        finished
    }

    #[tokio::test]
    async fn toggles_text_then_send_answers_in_backend() {
        let ch = FakeChannel::new(vec![
            Ok(vec![toggle("c1", "B"), toggle("c1", "A")]),
            Ok(vec![text(Some("c1"), "先别推")]),
            Ok(vec![ImEvent::Send { card_id: Some("c1".into()) }]),
        ]);
        let (h, answers, mirrored, _) = hooks(Some(Ok(())));
        assert!(run(ch.clone(), h).await, "答上后应结束");
        assert_eq!(
            *answers.lock().unwrap(),
            vec![Reply::Send { selected: vec!["A".into(), "B".into()], text: "先别推".into() }]
        );
        let log = ch.log();
        assert_eq!(log[0], r#"select c1 ["B"]"#);
        assert_eq!(log[1], r#"select c1 ["A", "B"]"#);
        assert!(log.last().unwrap().starts_with("notify ✅ 发送成功"));
        // 勾选、文字照样镜像给界面；发送不镜像（后端已经答了）
        assert_eq!(mirrored.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn failed_answer_reports_and_keeps_listening() {
        let ch = FakeChannel::new(vec![
            Ok(vec![ImEvent::Send { card_id: Some("c1".into()) }]),
            Ok(vec![ImEvent::Continue { card_id: None }]),
        ]);
        let (h, answers, _, _) = hooks(Some(Err(AnswerError::Empty)));
        assert!(!run(ch.clone(), h).await, "没答上要继续听");
        assert_eq!(answers.lock().unwrap().len(), 2);
        assert_eq!(answers.lock().unwrap()[1], Reply::Continue);
        assert!(ch.log().iter().all(|l| l.contains("回答是空的")));
    }

    #[tokio::test]
    async fn events_for_other_cards_and_unknown_options_are_ignored() {
        let ch = FakeChannel::new(vec![Ok(vec![
            toggle("old", "A"),
            toggle("c1", "Z"),
            text(Some("old"), "旧卡片的字"),
            ImEvent::Send { card_id: Some("old".into()) },
        ])]);
        let (h, answers, mirrored, _) = hooks(Some(Ok(())));
        assert!(!run(ch.clone(), h).await);
        assert!(answers.lock().unwrap().is_empty());
        assert!(mirrored.lock().unwrap().is_empty());
        assert!(ch.log().is_empty());
    }

    #[tokio::test]
    async fn without_backend_answer_everything_goes_to_frontend() {
        let ch = FakeChannel::new(vec![Ok(vec![text(None, "好"), ImEvent::Send { card_id: None }])]);
        let (h, _, mirrored, _) = hooks(None);
        assert!(!run(ch.clone(), h).await);
        assert_eq!(*mirrored.lock().unwrap(), vec![text(None, "好"), ImEvent::Send { card_id: None }]);
        // 和迁移前一样：先回「发送成功」，再交给前端提交
        assert_eq!(ch.log(), vec![format!("notify {}", success_text(&Reply::Send { selected: vec![], text: "好".into() }, ""))]);
    }

    #[tokio::test]
    async fn poll_errors_are_reported_once_then_cleared() {
        let ch = FakeChannel::new(vec![Err("409".into()), Err("409".into()), Ok(vec![])]);
        let (h, _, _, status) = hooks(Some(Ok(())));
        run(ch, h).await;
        assert_eq!(*status.lock().unwrap(), vec![(false, "409".to_string()), (true, String::new())]);
    }

    #[test]
    fn success_text_matches_old_feedback() {
        assert_eq!(
            success_text(&Reply::Send { selected: vec!["A".into()], text: "补充".into() }, "x"),
            crate::telegram::core::build_feedback_message(&["A".to_string()], "补充", false)
        );
        assert_eq!(
            success_text(&Reply::Send { selected: vec![], text: String::new() }, "x"),
            crate::telegram::core::build_feedback_message(&[], "", false)
        );
        assert_eq!(success_text(&Reply::Continue, "继续吧"), "✅ 发送成功！\n\n📝 选中的选项：\n• ⏩ 继续吧");
    }
}
