//! 飞书实现 `ImChannel`。事件由长连接任务解析后塞进 mpsc，这里只读，
//! 被路由驱动的 select 打断也不丢（hub.rs 的要求）。
use super::api::Api;
use super::proto;
use crate::im::channel::{BoxFuture, CardView, ImChannel, ImEvent};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedReceiver;

/// 飞书消息 ID → 卡片编号；长连接任务解析「引用回复」时查它。
pub type MessageIndex = Arc<Mutex<HashMap<String, String>>>;

pub struct FeishuChannel {
    api: Arc<Api>,
    open_id: String,
    /// 卡片编号 → (飞书消息 ID, 卡片)：标已回答时原地更新用
    cards: Mutex<HashMap<String, (String, CardView)>>,
    index: MessageIndex,
    events: tokio::sync::Mutex<UnboundedReceiver<ImEvent>>,
}

impl FeishuChannel {
    pub fn new(api: Arc<Api>, open_id: String, index: MessageIndex, events: UnboundedReceiver<ImEvent>) -> Self {
        Self { api, open_id, cards: Mutex::default(), index, events: tokio::sync::Mutex::new(events) }
    }
}

impl ImChannel for FeishuChannel {
    fn name(&self) -> &'static str {
        "feishu"
    }

    fn post_card<'a>(&'a self, card: &'a CardView) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let message_id = self.api.send_card(&self.open_id, &proto::question_card(card)).await?;
            self.index.lock().unwrap().insert(message_id.clone(), card.id.clone());
            self.cards.lock().unwrap().insert(card.id.clone(), (message_id, card.clone()));
            Ok(())
        })
    }

    fn show_selection<'a>(&'a self, _: &'a str, _: &'a [String]) -> BoxFuture<'a, Result<(), String>> {
        // 飞书点选项就是回答，没有勾选状态
        Box::pin(async { Ok(()) })
    }

    fn mark_answered<'a>(&'a self, card_id: &'a str, status: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // 引用索引保留：之后再引用这张，路由器会回「已不在」
            let Some((message_id, card)) = self.cards.lock().unwrap().remove(card_id) else { return Ok(()) };
            self.api.patch_card(&message_id, &proto::answered_card(&card, status)).await
        })
    }

    fn ask_which<'a>(&'a self, text: &'a str, candidates: &'a [(String, String)]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.api.send_card(&self.open_id, &proto::ask_which_card(text, candidates)).await.map(|_| ()) })
    }

    fn notify<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.api.send_text(&self.open_id, text).await.map(|_| ()) })
    }

    fn poll_events(&self) -> BoxFuture<'_, Result<Vec<ImEvent>, String>> {
        Box::pin(async move {
            let mut rx = self.events.lock().await;
            match rx.recv().await {
                Some(first) => {
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                    }
                    Ok(batch)
                }
                // 长连接任务结束了：不再有事件，挂着等外面重启
                None => std::future::pending().await,
            }
        })
    }
}
