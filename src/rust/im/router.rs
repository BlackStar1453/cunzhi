//! 多卡片路由（ADR-0007 第 3、4 步，飞书用；Telegram 仍一次一张，见 buttons.rs）。
//! 纯状态机：吃队列变化和手机事件，吐出要执行的动作，不碰网络。
//! - 推送所有待答卡片（含待会处理的）；卡片离开时原地标「已在 X 端回答」/「已撤销」
//! - 点选项按钮 = 立刻用这个选项回答；「继续」= 继续提示词
//! - 打字：引用了卡片 → 答那张；没引用且只有 1 张 → 答它；多张 → 反问答哪张（按钮）；0 张 → 提示
use super::answer::Reply;
use super::channel::{CardView, ImEvent};
use super::typed;
use crate::queue::host::Resolution;

/// 一张待答卡片（标签在 `CardView.label`）。
pub type PendingCard = CardView;

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Post(CardView),
    MarkAnswered { card_id: String, status: String },
    Answer { card_id: String, reply: Reply },
    Notify(String),
    /// 多张卡片时反问：刚才那段话答哪张（id, 标签）
    AskWhich { text: String, candidates: Vec<(String, String)> },
}

pub const NO_CARDS: &str = "当前没有待答卡片，这段话没有发出。";
pub const CARD_GONE: &str = "引用的不是待答卡片（可能已回答、已撤销或被自动回复），刚才的话没有发出。";
pub const NOTHING_HELD: &str = "没有待发的话：直接打字或引用卡片回复即可。";

/// 卡片离开时手机上显示的状态。
pub fn status_text(resolution: Option<&Resolution>) -> String {
    match resolution {
        Some(Resolution::Answered { source }) => {
            let base = source.split('_').next().unwrap_or("");
            match base {
                "popup" => "✅ 已在电脑端回答",
                "telegram" => "✅ 已在 Telegram 回答",
                "feishu" => "✅ 已在飞书回答",
                "auto" => "🤖 已自动回复",
                _ => "✅ 已在别处回答",
            }
        }
        Some(Resolution::Withdrawn) => "⛔ 已撤销（agent 不再等待）",
        None => "✅ 已在别处处理",
    }
    .to_string()
}

#[derive(Default)]
pub struct Router {
    posted: Vec<PendingCard>,
    /// 反问「答哪张」期间暂存的那段话
    held: Option<String>,
}

impl Router {
    pub fn posted_ids(&self) -> Vec<String> {
        self.posted.iter().map(|c| c.id.clone()).collect()
    }

    /// 队列变了：`pending` = 卡片队列 + 待会处理的卡片（按到达先后）。
    pub fn on_queue(&mut self, pending: &[PendingCard], resolved: &[(String, Resolution)]) -> Vec<Action> {
        let mut actions = Vec::new();
        let still = |id: &str| pending.iter().any(|c| c.id == id);
        for gone in self.posted.iter().filter(|c| !still(&c.id)) {
            let why = resolved.iter().find(|(id, _)| *id == gone.id).map(|(_, r)| r);
            actions.push(Action::MarkAnswered { card_id: gone.id.clone(), status: status_text(why) });
        }
        self.posted.retain(|c| still(&c.id));
        for card in pending {
            if !self.posted.iter().any(|c| c.id == card.id) {
                actions.push(Action::Post(card.clone()));
                self.posted.push(card.clone());
            }
        }
        actions
    }

    /// 卡片没发出去：当作没推送过，下次队列变化时重发；在那之前打字不会答到这张没见过的卡片。
    pub fn post_failed(&mut self, id: &str) {
        self.posted.retain(|c| c.id != id);
    }

    fn find(&self, id: &str) -> Option<&PendingCard> {
        self.posted.iter().find(|c| c.id == id)
    }

    /// 用某张卡片的选项解析一段话，生成回答。
    fn answer_text(&self, id: &str, text: &str) -> Vec<Action> {
        match self.find(id) {
            Some(card) => vec![Action::Answer { card_id: id.to_string(), reply: typed::parse(text, &card.options) }],
            None => vec![Action::Notify(CARD_GONE.into())],
        }
    }

    /// 手机上发生了一件事。
    pub fn on_event(&mut self, event: &ImEvent) -> Vec<Action> {
        match event {
            ImEvent::Toggle { card_id, option } => match self.find(card_id) {
                None => vec![Action::Notify(CARD_GONE.into())],
                Some(card) if !card.options.contains(option) => vec![],
                Some(_) => vec![Action::Answer {
                    card_id: card_id.clone(),
                    reply: Reply::Send { selected: vec![option.clone()], text: String::new() },
                }],
            },
            ImEvent::Continue { card_id: Some(id) } => match self.find(id) {
                Some(_) => vec![Action::Answer { card_id: id.clone(), reply: Reply::Continue }],
                None => vec![Action::Notify(CARD_GONE.into())],
            },
            // 飞书没有「发送」，「继续」总带着卡片
            ImEvent::Continue { card_id: None } | ImEvent::Send { .. } => vec![],
            ImEvent::Text { text, .. } if text.trim().is_empty() => vec![],
            ImEvent::Text { card_id: Some(id), text } => self.answer_text(id, text),
            ImEvent::Text { card_id: None, text } => match self.posted.len() {
                0 => vec![Action::Notify(NO_CARDS.into())],
                1 => {
                    let id = self.posted[0].id.clone();
                    self.answer_text(&id, text)
                }
                _ => {
                    self.held = Some(text.clone());
                    let candidates = self.posted.iter().map(|c| (c.id.clone(), c.label.clone())).collect();
                    vec![Action::AskWhich { text: text.clone(), candidates }]
                }
            },
            ImEvent::Pick { card_id } => {
                let Some(text) = self.held.clone() else {
                    return vec![Action::Notify(NOTHING_HELD.into())];
                };
                let actions = self.answer_text(card_id, &text);
                // 选中的卡片已经不在：保留这段话，让用户换一张
                if matches!(actions.first(), Some(Action::Answer { .. })) {
                    self.held = None;
                }
                actions
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, options: &[&str]) -> PendingCard {
        CardView {
            id: id.into(),
            message: format!("问题 {id}"),
            options: options.iter().map(|s| s.to_string()).collect(),
            is_markdown: true,
            label: format!("proj · 问题 {id}"),
        }
    }

    fn send(selected: &[&str], text: &str) -> Reply {
        Reply::Send { selected: selected.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    fn answer(id: &str, reply: Reply) -> Action {
        Action::Answer { card_id: id.into(), reply }
    }

    fn text(card_id: Option<&str>, t: &str) -> ImEvent {
        ImEvent::Text { card_id: card_id.map(Into::into), text: t.into() }
    }

    fn router_with(cards: &[PendingCard]) -> Router {
        let mut r = Router::default();
        r.on_queue(cards, &[]);
        r
    }

    // ---- 第 3 步：推送所有卡片、标「已回答」----

    #[test]
    fn every_new_card_is_posted_once_in_order() {
        let mut r = Router::default();
        let (a, b) = (card("a", &[]), card("b", &[]));
        assert_eq!(r.on_queue(&[a.clone()], &[]), vec![Action::Post(a.clone())]);
        assert_eq!(r.on_queue(&[a.clone(), b.clone()], &[]), vec![Action::Post(b.clone())]);
        assert_eq!(r.on_queue(&[a, b], &[]), vec![]);
        assert_eq!(r.posted_ids(), ["a", "b"]);
    }

    #[test]
    fn card_that_failed_to_post_is_retried_and_not_answered_blind() {
        let mut r = Router::default();
        let a = card("a", &[]);
        r.on_queue(&[a.clone()], &[]);
        r.post_failed("a");
        // 手机上看不到它：不引用打字不能答到它
        assert_eq!(r.on_event(&text(None, "好")), vec![Action::Notify(NO_CARDS.into())]);
        // 下次队列变化重发
        assert_eq!(r.on_queue(&[a.clone()], &[]), vec![Action::Post(a)]);
    }

    #[test]
    fn card_answered_elsewhere_is_marked_with_its_source() {
        let mut r = router_with(&[card("a", &[]), card("b", &[])]);
        let resolved = vec![("a".to_string(), Resolution::Answered { source: "popup".into() })];
        assert_eq!(
            r.on_queue(&[card("b", &[])], &resolved),
            vec![Action::MarkAnswered { card_id: "a".into(), status: "✅ 已在电脑端回答".into() }]
        );
        assert_eq!(r.posted_ids(), ["b"]);
    }

    #[test]
    fn status_texts() {
        let ans = |s: &str| status_text(Some(&Resolution::Answered { source: s.into() }));
        assert_eq!(ans("popup_continue"), "✅ 已在电脑端回答");
        assert_eq!(ans("telegram_continue"), "✅ 已在 Telegram 回答");
        assert_eq!(ans("feishu"), "✅ 已在飞书回答");
        assert_eq!(ans("auto_reply"), "🤖 已自动回复");
        assert_eq!(ans(""), "✅ 已在别处回答");
        assert_eq!(status_text(Some(&Resolution::Withdrawn)), "⛔ 已撤销（agent 不再等待）");
        assert_eq!(status_text(None), "✅ 已在别处处理");
    }

    // ---- 第 4 步：点按钮 / 打字即回答 ----

    #[test]
    fn option_button_answers_immediately() {
        let mut r = router_with(&[card("a", &["继续", "先停"])]);
        assert_eq!(
            r.on_event(&ImEvent::Toggle { card_id: "a".into(), option: "先停".into() }),
            vec![answer("a", send(&["先停"], ""))]
        );
        assert_eq!(r.on_event(&ImEvent::Continue { card_id: Some("a".into()) }), vec![answer("a", Reply::Continue)]);
    }

    #[test]
    fn button_on_gone_card_or_unknown_option_is_reported() {
        let mut r = router_with(&[card("a", &["继续"])]);
        assert_eq!(
            r.on_event(&ImEvent::Toggle { card_id: "old".into(), option: "继续".into() }),
            vec![Action::Notify(CARD_GONE.into())]
        );
        assert_eq!(r.on_event(&ImEvent::Toggle { card_id: "a".into(), option: "乱来".into() }), vec![]);
        assert_eq!(r.on_event(&ImEvent::Continue { card_id: None }), vec![]);
    }

    #[test]
    fn quoted_text_answers_that_card_with_number_mapping() {
        let mut r = router_with(&[card("a", &["继续", "先停"]), card("b", &["是", "否"])]);
        assert_eq!(r.on_event(&text(Some("b"), "2 再想想")), vec![answer("b", send(&["否"], "再想想"))]);
    }

    #[test]
    fn quoted_text_on_gone_card_is_reported() {
        let mut r = router_with(&[card("a", &[])]);
        assert_eq!(r.on_event(&text(Some("old"), "好")), vec![Action::Notify(CARD_GONE.into())]);
    }

    #[test]
    fn unquoted_text_with_one_card_answers_it() {
        let mut r = router_with(&[card("a", &["继续", "先停"])]);
        assert_eq!(r.on_event(&text(None, "1")), vec![answer("a", send(&["继续"], ""))]);
    }

    #[test]
    fn unquoted_text_with_no_card_is_not_sent() {
        let mut r = Router::default();
        assert_eq!(r.on_event(&text(None, "在吗")), vec![Action::Notify(NO_CARDS.into())]);
    }

    #[test]
    fn unquoted_text_with_several_cards_asks_which_then_pick_answers() {
        let mut r = router_with(&[card("a", &["继续"]), card("b", &["是", "否"])]);
        assert_eq!(
            r.on_event(&text(None, "2")),
            vec![Action::AskWhich {
                text: "2".into(),
                candidates: vec![("a".into(), "proj · 问题 a".into()), ("b".into(), "proj · 问题 b".into())],
            }]
        );
        // 选了 b：用 b 的选项解析暂存的话
        assert_eq!(r.on_event(&ImEvent::Pick { card_id: "b".into() }), vec![answer("b", send(&["否"], ""))]);
        // 已经用掉了
        assert_eq!(r.on_event(&ImEvent::Pick { card_id: "a".into() }), vec![Action::Notify(NOTHING_HELD.into())]);
    }

    #[test]
    fn picking_a_card_that_was_auto_answered_keeps_the_text() {
        let mut r = router_with(&[card("a", &[]), card("b", &[])]);
        r.on_event(&text(None, "先别推"));
        // 反问期间 a 被自动回复掉（Q3：不暂停计时）
        let resolved = vec![("a".to_string(), Resolution::Answered { source: "auto_reply".into() })];
        r.on_queue(&[card("b", &[])], &resolved);
        assert_eq!(r.on_event(&ImEvent::Pick { card_id: "a".into() }), vec![Action::Notify(CARD_GONE.into())]);
        assert_eq!(r.on_event(&ImEvent::Pick { card_id: "b".into() }), vec![answer("b", send(&[], "先别推"))]);
    }

    #[test]
    fn newer_text_replaces_the_held_one() {
        let mut r = router_with(&[card("a", &[]), card("b", &[])]);
        r.on_event(&text(None, "第一句"));
        r.on_event(&text(None, "第二句"));
        assert_eq!(r.on_event(&ImEvent::Pick { card_id: "a".into() }), vec![answer("a", send(&[], "第二句"))]);
    }

    #[test]
    fn blank_text_is_ignored() {
        let mut r = router_with(&[card("a", &[])]);
        assert_eq!(r.on_event(&text(None, "   ")), vec![]);
    }
}
