//! Telegram 实现 `ImChannel`（ADR-0007 第 2 步）。行为与迁移前相同，迁入后冻结：
//! 一次只同步队首一张（ADR-0001），按钮提交，不标「已回答」。
use super::channel::{BoxFuture, CardView, ImChannel, ImEvent};
use crate::telegram::{guard, handle_callback_query, handle_text_message, TelegramCore, TelegramEvent};
use std::sync::Mutex;
use teloxide::prelude::*;

/// 当前这张卡片在 Telegram 上的消息与轮询位置。
#[derive(Default)]
struct Posted {
    card_id: String,
    options: Vec<String>,
    /// 选项消息：只认它上面的按钮
    options_message_id: Option<i32>,
    /// 操作消息：它之后的文字才算本卡片的（ADR-0003）
    operation_message_id: Option<i32>,
    offset: i32,
}

pub struct TelegramChannel {
    core: TelegramCore,
    continue_reply_enabled: bool,
    posted: Mutex<Posted>,
}

impl TelegramChannel {
    pub fn new(core: TelegramCore, continue_reply_enabled: bool) -> Self {
        Self { core, continue_reply_enabled, posted: Mutex::default() }
    }

    pub fn core(&self) -> &TelegramCore {
        &self.core
    }

    async fn post(&self, card: &CardView) -> Result<(), String> {
        // 顺序固定（ADR-0003）：清积压拿基准 offset → 发选项消息 → 发操作消息 → 才开始轮询
        let offset = match guard::drain_pending(&self.core.bot).await {
            Ok(offset) => offset,
            Err(e) => {
                crate::log_important!(warn, "清理 Telegram 积压更新失败，从 0 开始: {}", e);
                0
            }
        };
        let options_message_id = self
            .core
            .send_options_message_with_id(&card.message, &card.options, card.is_markdown)
            .await
            .map_err(|e| format!("发送选项消息失败: {}", e))?;
        // 短暂延迟确保消息顺序
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let operation_message_id = self
            .core
            .send_operation_message(self.continue_reply_enabled)
            .await
            .map_err(|e| format!("发送操作消息失败: {}", e))?;
        *self.posted.lock().unwrap() = Posted {
            card_id: card.id.clone(),
            options: card.options.clone(),
            options_message_id,
            operation_message_id: Some(operation_message_id),
            offset,
        };
        Ok(())
    }

    async fn poll(&self) -> Result<Vec<ImEvent>, String> {
        let (offset, card_id, has_options, own_message_id, operation_message_id) = {
            let p = self.posted.lock().unwrap();
            (p.offset, p.card_id.clone(), !p.options.is_empty(), p.options_message_id, p.operation_message_id)
        };
        let updates = self.core.bot.get_updates().offset(offset).timeout(10).await.map_err(|e| {
            // 409 Conflict（别的进程在轮询同一 Bot）、网络断开等：记日志，驱动会告诉卡片
            crate::log_important!(warn, "Telegram getUpdates 失败: {}", e);
            e.to_string()
        })?;
        let mut events = Vec::new();
        for update in updates {
            self.posted.lock().unwrap().offset = update.id.0 as i32 + 1;
            match update.kind {
                teloxide::types::UpdateKind::CallbackQuery(query) => {
                    if !has_options {
                        continue;
                    }
                    // 只认本张卡片那条选项消息上的按钮：同一聊天里其他卡片的旧消息不作数（ADR-0001）
                    let clicked = query.message.as_ref().map(|m| m.id().0);
                    if own_message_id.is_some() && clicked != own_message_id {
                        continue;
                    }
                    if let Ok(Some(option)) = handle_callback_query(&self.core.bot, &query, self.core.chat_id).await {
                        events.push(ImEvent::Toggle { card_id: card_id.clone(), option });
                    }
                }
                teloxide::types::UpdateKind::Message(message) => {
                    // 只认本卡片操作消息之后的文本：换卡瞬间打的字、更早的旧消息不作数（ADR-0003）
                    if !guard::text_is_for_card(message.id.0, operation_message_id) {
                        continue;
                    }
                    let id = Some(card_id.clone());
                    match handle_text_message(&message, self.core.chat_id, None).await {
                        Ok(Some(TelegramEvent::SendPressed)) => events.push(ImEvent::Send { card_id: id }),
                        Ok(Some(TelegramEvent::ContinuePressed)) => events.push(ImEvent::Continue { card_id: id }),
                        Ok(Some(TelegramEvent::TextUpdated { text })) => events.push(ImEvent::Text { card_id: id, text }),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(events)
    }
}

impl ImChannel for TelegramChannel {
    fn name(&self) -> &'static str {
        "telegram"
    }

    fn post_card<'a>(&'a self, card: &'a CardView) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(self.post(card))
    }

    fn show_selection<'a>(&'a self, _card_id: &'a str, selected: &'a [String]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (message_id, options) = {
                let p = self.posted.lock().unwrap();
                (p.options_message_id, p.options.clone())
            };
            if let Some(id) = message_id {
                // 键盘更新失败不是致命错误
                let _ = self.core.update_inline_keyboard(id, &options, selected).await;
            }
            Ok(())
        })
    }

    fn mark_answered<'a>(&'a self, _card_id: &'a str, _by: &'a str) -> BoxFuture<'a, Result<(), String>> {
        // Telegram 冻结（ADR-0007）：不标「已回答」
        Box::pin(async { Ok(()) })
    }

    fn ask_which<'a>(&'a self, _text: &'a str, _candidates: &'a [(String, String)]) -> BoxFuture<'a, Result<(), String>> {
        // Telegram 一次只推一张，不会反问（ADR-0007）
        Box::pin(async { Ok(()) })
    }

    fn notify<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.core.send_message(text).await.map_err(|e| e.to_string()) })
    }

    fn poll_events(&self) -> BoxFuture<'_, Result<Vec<ImEvent>, String>> {
        Box::pin(self.poll())
    }
}
