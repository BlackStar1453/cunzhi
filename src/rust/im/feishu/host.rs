//! 提问窗口里的飞书（ADR-0007 第 5 步）：配置齐了就连上，配置变了就重连。
//! 队列每次变化 → `on_queue_change` → 路由驱动 → 推卡片 / 标已回答；
//! 手机上的回答 → 直接交给 `QueueHost`（source = feishu）。
use super::api::{Api, BASE_URL};
use super::channel::{FeishuChannel, MessageIndex};
use super::store::{self, FeishuConfig};
use crate::im::answer::{self, AnswerError, Reply};
use crate::im::channel::CardView;
use crate::im::hub::{self, QueueUpdate};
use crate::queue::host::{QueueChange, QueueHost};
use crate::queue::Card;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedSender};

/// 当前在跑的飞书连接收队列变化的入口；没连时为 None。
static UPDATES: Mutex<Option<UnboundedSender<QueueUpdate>>> = Mutex::new(None);

/// 提问窗口的卡片 → 飞书上的卡片。
pub fn card_view(card: &Card) -> CardView {
    let str_of = |k: &str| card.request.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    CardView {
        id: card.id.clone(),
        message: str_of("message"),
        options: card
            .request
            .get("predefined_options")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|o| o.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        is_markdown: card.request.get("is_markdown").and_then(|v| v.as_bool()).unwrap_or(true),
        label: crate::queue::window::parked_item_text(card),
    }
}

/// 队列变化转成路由驱动要的：待答 = 卡片队列 + 待会处理的（ADR-0007 盘问 Q8）。
pub fn queue_update(change: &QueueChange) -> QueueUpdate {
    QueueUpdate {
        pending: change.cards.iter().chain(change.parked.iter()).map(card_view).collect(),
        resolved: change.resolved.clone(),
    }
}

/// 提问窗口的队列通知里调用（不阻塞：只往 mpsc 里塞）。
pub fn on_queue_change(change: &QueueChange) {
    if let Some(tx) = UPDATES.lock().unwrap().as_ref() {
        let _ = tx.send(queue_update(change));
    }
}

/// 用和提问窗口一样的规则组装回答（拼上下文追加），交给 QueueHost。
fn answer_with(host: &QueueHost, id: &str, reply: &Reply) -> Result<(), AnswerError> {
    let config = crate::config::load_standalone_config().unwrap_or_default();
    let ctx = answer::Context {
        prompts: &config.custom_prompt_config.prompts,
        continue_prompt: &config.reply_config.continue_prompt,
        source: "feishu",
    };
    let result = answer::submit(host, id, reply, &ctx).map(|_| ());
    crate::log_important!(info, "飞书回答卡片 {}: {:?}", id, result);
    result
}

/// 一次连接：路由驱动 + 长连接，直到被 abort。
async fn connect(config: FeishuConfig, host: QueueHost) {
    // CUNZHI_FEISHU_BASE_URL：端到端测试指向本地假飞书
    let base = std::env::var("CUNZHI_FEISHU_BASE_URL").unwrap_or_else(|_| BASE_URL.to_string());
    let api = match Api::new(&base, &config.app_id, &config.app_secret) {
        Ok(api) => Arc::new(api),
        Err(e) => {
            crate::log_important!(warn, "飞书客户端创建失败: {}", e);
            return;
        }
    };
    let index: MessageIndex = Arc::default();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let channel = Arc::new(FeishuChannel::new(api.clone(), config.user_open_id.clone(), index.clone(), event_rx));

    let (update_tx, update_rx) = mpsc::unbounded_channel();
    // 先把当前队列整份推一次，再接后续变化
    let _ = update_tx.send(QueueUpdate {
        pending: host.snapshot().iter().chain(host.parked_snapshot().iter()).map(card_view).collect(),
        resolved: Vec::new(),
    });
    *UPDATES.lock().unwrap() = Some(update_tx);

    let answer_host = host.clone();
    let answer: hub::AnswerFn = Box::new(move |id, reply| answer_with(&answer_host, id, reply));
    let router = tokio::spawn(hub::run(channel, update_rx, answer, Duration::from_secs(5)));
    super::ws::run(api, config.user_open_id.clone(), index, event_tx).await;
    router.abort();
}

/// 每隔几秒重读 feishu.json（设置页在另一个进程里改）；变了就断开重连。
pub fn start(host: QueueHost) {
    tauri::async_runtime::spawn(async move {
        let mut current: Option<(FeishuConfig, tokio::task::JoinHandle<()>)> = None;
        loop {
            let config = store::load_from(&store::dir());
            let changed = current.as_ref().map(|(c, _)| c != &config).unwrap_or(true);
            if changed {
                if let Some((_, task)) = current.take() {
                    task.abort();
                    *UPDATES.lock().unwrap() = None;
                }
                if config.ready() {
                    crate::log_important!(info, "飞书：配置就绪，开始连接");
                    current = Some((config.clone(), tokio::spawn(connect(config.clone(), host.clone()))));
                } else {
                    current = Some((config, tokio::spawn(async {})));
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::host::Resolution;

    fn card(id: &str, request: serde_json::Value) -> Card {
        Card { id: id.into(), request, enqueued_at_ms: 0 }
    }

    #[test]
    fn card_view_reads_request_fields() {
        let c = card(
            "a",
            serde_json::json!({"message": "## 要继续吗\n细节", "predefined_options": ["继续", 3, "先停"],
                                "is_markdown": false, "session_id": "/Users/me/cunzhi:main"}),
        );
        let v = card_view(&c);
        assert_eq!(v.options, ["继续", "先停"]);
        assert!(!v.is_markdown);
        assert_eq!(v.label, "cunzhi · 要继续吗");
        assert!(card_view(&card("b", serde_json::json!({}))).is_markdown);
    }

    #[test]
    fn queue_update_includes_parked_cards_and_resolutions() {
        let change = QueueChange {
            cards: vec![card("a", serde_json::json!({}))],
            parked: vec![card("p", serde_json::json!({}))],
            head_changed: false,
            resolved: vec![("x".into(), Resolution::Withdrawn)],
        };
        let u = queue_update(&change);
        assert_eq!(u.pending.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "p"]);
        assert_eq!(u.resolved, change.resolved);
    }
}
