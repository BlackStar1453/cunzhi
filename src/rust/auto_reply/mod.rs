//! 无人值守模式（ADR-0006）：卡片没人答时，寸止按推荐代答。
pub mod decide;
#[cfg(unix)]
pub mod host;
pub mod store;

pub use decide::{decide, AutoAnswer, Reason};
pub use store::{AutoReplyConfig, Mode};
