//! 提问窗口的卡片队列（ADR-0001）：所有提问进同一个窗口，逐张回答。
pub mod card_queue;
#[cfg(unix)]
pub mod host;
#[cfg(unix)]
pub mod client;
pub mod window;
#[cfg(all(test, unix))]
mod tests;

pub use card_queue::{Card, CardQueue};
pub use window::is_host_mode;
