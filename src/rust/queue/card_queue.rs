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
#[derive(Debug, Default)]
pub struct CardQueue {
    cards: VecDeque<Card>,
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

    /// 回答或提问方断开：移出这张卡片。
    pub fn remove(&mut self, id: &str) -> Option<Card> {
        let index = self.cards.iter().position(|c| c.id == id)?;
        self.cards.remove(index)
    }

    /// 稍后：这张排到队尾；只剩一张时不动，返回是否移动了。
    pub fn later(&mut self, id: &str) -> bool {
        if self.cards.len() < 2 {
            return false;
        }
        match self.remove(id) {
            Some(card) => {
                self.cards.push_back(card);
                true
            }
            None => false,
        }
    }

    pub fn snapshot(&self) -> Vec<Card> {
        self.cards.iter().cloned().collect()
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

    #[test]
    fn later_moves_head_to_tail() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        q.push(card("c"));
        assert!(q.later("a"));
        assert_eq!(ids(&q), ["b", "c", "a"]);
    }

    #[test]
    fn later_on_single_card_does_nothing() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        assert!(!q.later("a"));
        assert_eq!(ids(&q), ["a"]);
    }

    #[test]
    fn later_on_unknown_card_does_nothing() {
        let mut q = CardQueue::new();
        q.push(card("a"));
        q.push(card("b"));
        assert!(!q.later("zzz"));
        assert_eq!(ids(&q), ["a", "b"]);
    }
}
