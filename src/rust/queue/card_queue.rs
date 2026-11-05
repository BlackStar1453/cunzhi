use serde::Serialize;
use std::collections::VecDeque;

/// 一次提问在窗口里的呈现；request 原样保留提问内容，交给前端渲染。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Card {
    pub id: String,
    pub request: serde_json::Value,
    pub enqueued_at_ms: i64,
}

/// 还没回答的卡片，按到达先后排好；窗口只显示队首。
/// 按过「待会处理」的卡片另放在 parked 里，不算在队列中（ADR-0005）。
#[derive(Debug, Default)]
pub struct CardQueue {
    cards: VecDeque<Card>,
    parked: Vec<Card>,
}

impl CardQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 放到队尾；返回它是否成了队首（窗口要不要换内容）。
    pub fn push(&mut self, card: Card) -> bool {
        self.cards.push_back(card);
        self.cards.len() == 1
    }

    pub fn head(&self) -> Option<&Card> {
        self.cards.front()
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// 回答或提问方断开：移出这张卡片（不论在队列里还是待会处理）。
    pub fn remove(&mut self, id: &str) -> Option<Card> {
        if let Some(index) = self.cards.iter().position(|c| c.id == id) {
            return self.cards.remove(index);
        }
        let index = self.parked.iter().position(|c| c.id == id)?;
        Some(self.parked.remove(index))
    }

    /// 待会处理：移出队列，放到待会处理列表末尾；只剩一张也可以。返回是否移动了。
    pub fn park(&mut self, id: &str) -> bool {
        let Some(index) = self.cards.iter().position(|c| c.id == id) else { return false };
        let card = self.cards.remove(index).expect("index 来自 position");
        self.parked.push(card);
        true
    }

    /// 从待会处理放回队首。返回是否移动了。
    pub fn resume(&mut self, id: &str) -> bool {
        let Some(index) = self.parked.iter().position(|c| c.id == id) else { return false };
        let card = self.parked.remove(index);
        self.cards.push_front(card);
        true
    }

    /// 卡片队列（不含待会处理的卡片）。
    pub fn snapshot(&self) -> Vec<Card> {
        self.cards.iter().cloned().collect()
    }

    /// 待会处理的卡片，按放进去的先后。
    pub fn parked_snapshot(&self) -> Vec<Card> {
        self.parked.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str) -> Card {
        Card { id: id.into(), request: serde_json::json!({ "id": id }), enqueued_at_ms: 0 }
    }

    fn ids(q: &CardQueue) -> Vec<String> {
        q.snapshot().into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn first_card_becomes_head_later_ones_queue_behind() {
        let mut q = CardQueue::new();
        assert!(q.push(card("a")));
        assert!(!q.push(card("b")));
        assert_eq!(q.head().unwrap().id, "a");
        assert_eq!(q.len(), 2);
        assert_eq!(ids(&q), ["a", "b"]);
    }

    #[test]
    fn answering_head_moves_to_next() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        assert_eq!(q.remove("a").unwrap().id, "a");
        assert_eq!(q.head().unwrap().id, "b");
        q.remove("b");
        assert!(q.is_empty());
        assert!(q.head().is_none());
    }

    #[test]
    fn removing_a_waiting_card_keeps_head() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        q.push(card("c"));
        q.remove("b");
        assert_eq!(ids(&q), ["a", "c"]);
        assert!(q.remove("zzz").is_none());
    }

    fn parked_ids(q: &CardQueue) -> Vec<String> {
        q.parked_snapshot().into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn park_moves_head_out_of_queue() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        assert!(q.park("a"));
        assert_eq!(ids(&q), ["b"]);
        assert_eq!(parked_ids(&q), ["a"]);
    }

    #[test]
    fn park_works_on_the_only_card() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        assert!(q.park("a"));
        assert!(q.is_empty());
        assert_eq!(parked_ids(&q), ["a"]);
    }

    #[test]
    fn park_unknown_or_already_parked_does_nothing() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        assert!(!q.park("zzz"));
        assert!(q.park("a"));
        assert!(!q.park("a"));
        assert_eq!(parked_ids(&q), ["a"]);
    }

    #[test]
    fn parked_cards_keep_parking_order() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        q.park("b");
        q.park("a");
        assert_eq!(parked_ids(&q), ["b", "a"]);
    }

    #[test]
    fn resume_puts_parked_card_at_head() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        q.push(card("c"));
        q.park("a");
        assert!(q.resume("a"));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert!(parked_ids(&q).is_empty());
        assert!(!q.resume("a"));
        assert!(!q.resume("b"));
    }

    #[test]
    fn remove_also_drops_parked_card() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.park("a");
        assert_eq!(q.remove("a").unwrap().id, "a");
        assert!(parked_ids(&q).is_empty());
    }
}
