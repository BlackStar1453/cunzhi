//! 手机端 IM 路由（ADR-0007）：IM 上的回答由后端直接交给提问窗口，不再绕前端。
pub mod answer;
pub mod buttons;
pub mod channel;
pub mod telegram;
pub mod typed;
#[cfg(unix)] // 依赖提问窗口（queue::host），Windows 不走提问窗口
pub mod router;
#[cfg(unix)] // 依赖提问窗口（queue::host），Windows 不走提问窗口
pub mod hub;
#[cfg(unix)] // 依赖提问窗口（queue::host），Windows 不走提问窗口
pub mod feishu;
