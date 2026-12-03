//! 飞书长连接（待实现：需要 WebSocket 依赖，等用户确认，ADR-0007 盘问 Q10）。
use super::api::Api;
use super::channel::MessageIndex;
use crate::im::channel::ImEvent;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

pub async fn run(_api: Arc<Api>, _open_id: String, _index: MessageIndex, _events: UnboundedSender<ImEvent>) {
    crate::log_important!(warn, "飞书长连接尚未实现");
    std::future::pending::<()>().await
}
