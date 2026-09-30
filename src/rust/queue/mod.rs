//! 提问窗口的卡片队列（ADR-0001）：所有提问进同一个窗口，逐张回答。
pub mod card_queue;

pub use card_queue::{Card, CardQueue};
