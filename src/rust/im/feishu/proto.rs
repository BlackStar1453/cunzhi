//! 飞书事件解析与卡片 JSON（纯函数）。
//! - `im.message.receive_v1`：单聊文本；引用回复时 parent_id 指向被引用的消息 → 找到卡片
//! - `card.action.trigger`：卡片按钮，value = {"k": "opt"|"cont"|"pick", "c": 卡片编号, "o": 选项}
//! - 只认本人（open_id 白名单，ADR-0007 D6）
use crate::im::channel::{CardView, ImEvent};
use serde_json::{json, Value};

/// 解析一条事件的结果。
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub event: Option<ImEvent>,
    /// 发消息 / 点按钮的人；不在白名单时也返回，设置页用它「设为本人」
    pub sender: Option<String>,
    /// 是卡片按钮回调（要在 ack 里回 toast）
    pub is_card_action: bool,
}

/// `msg_to_card`：飞书消息 ID → 卡片编号（发卡片时记下的）。
pub fn parse_event(payload: &[u8], allowed_open_id: &str, msg_to_card: &dyn Fn(&str) -> Option<String>) -> Parsed {
    let Ok(v) = serde_json::from_slice::<Value>(payload) else { return Parsed::default() };
    let str_at = |path: &str| v.pointer(path).and_then(Value::as_str).map(str::to_string);
    let mut parsed = Parsed::default();
    match str_at("/header/event_type").as_deref() {
        Some("im.message.receive_v1") => {
            parsed.sender = str_at("/event/sender/sender_id/open_id");
            if str_at("/event/message/chat_type").as_deref() != Some("p2p")
                || str_at("/event/message/message_type").as_deref() != Some("text")
            {
                return parsed;
            }
            let Some(text) = str_at("/event/message/content")
                .and_then(|c| serde_json::from_str::<Value>(&c).ok())
                .and_then(|c| c["text"].as_str().map(str::to_string))
            else {
                return parsed;
            };
            // 引用了别的消息：找不到卡片也保留消息 ID，路由器会回「这张卡片已不在」，不当成没引用
            let card_id = str_at("/event/message/parent_id")
                .filter(|p| !p.is_empty())
                .map(|p| msg_to_card(&p).unwrap_or(p));
            parsed.event = Some(ImEvent::Text { card_id, text });
        }
        Some("card.action.trigger") => {
            parsed.is_card_action = true;
            parsed.sender = str_at("/event/operator/open_id");
            let value = &v["event"]["action"]["value"];
            let card = value["c"].as_str().map(str::to_string);
            parsed.event = match (value["k"].as_str(), card) {
                (Some("opt"), Some(card_id)) => {
                    value["o"].as_str().map(|o| ImEvent::Toggle { card_id, option: o.to_string() })
                }
                (Some("cont"), Some(card_id)) => Some(ImEvent::Continue { card_id: Some(card_id) }),
                (Some("pick"), Some(card_id)) => Some(ImEvent::Pick { card_id }),
                _ => None,
            };
        }
        _ => return parsed,
    }
    // 只认本人；白名单没配谁都不认
    if allowed_open_id.is_empty() || parsed.sender.as_deref() != Some(allowed_open_id) {
        parsed.event = None;
    }
    parsed
}

fn truncate(text: &str) -> String {
    if text.chars().count() <= MAX_MESSAGE_CHARS {
        return text.to_string();
    }
    let head: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
    format!("{head}\n\n……（太长，已截断，完整内容在电脑上看）")
}

fn card_shell(title: &str, template: &str, elements: Vec<Value>) -> Value {
    json!({
        "schema": "2.0",
        // 原地更新（PATCH）要求前后两份卡片都带 update_multi
        "config": { "update_multi": true },
        "header": { "title": { "tag": "plain_text", "content": title }, "template": template },
        "body": { "elements": elements },
    })
}

fn button(text: &str, kind: &str, value: Value) -> Value {
    json!({
        "tag": "button",
        "text": { "tag": "plain_text", "content": text },
        "type": kind,
        "width": "fill",
        "behaviors": [{ "type": "callback", "value": value }],
    })
}

fn markdown(content: &str) -> Value {
    json!({ "tag": "markdown", "content": content })
}

/// 卡片正文最长多少字（卡片上限 30 KB）。
const MAX_MESSAGE_CHARS: usize = 8000;

pub fn question_card(card: &CardView) -> Value {
    let mut elements = vec![markdown(&truncate(&card.message))];
    for option in &card.options {
        elements.push(button(option, "default", json!({ "k": "opt", "c": card.id, "o": option })));
    }
    elements.push(button("⏩ 继续", "primary", json!({ "k": "cont", "c": card.id })));
    let hint = if card.options.is_empty() {
        "💬 引用本卡片回复，或只有这一张时直接打字，就是回答"
    } else {
        "💬 引用本卡片打字：数字 = 选项（如 `1 3 先别推`），可加补充说明"
    };
    elements.push(json!({ "tag": "markdown", "content": hint, "text_size": "notation" }));
    card_shell(&card.label, "blue", elements)
}

pub fn answered_card(card: &CardView, status: &str) -> Value {
    card_shell(&card.label, "grey", vec![markdown(&truncate(&card.message)), markdown(&format!("**{status}**"))])
}

pub fn ask_which_card(text: &str, candidates: &[(String, String)]) -> Value {
    let quoted: String = text.lines().map(|l| format!("> {l}\n")).collect();
    let mut elements = vec![markdown(&format!("有 {} 张卡片在等，这段话答哪张？\n\n{quoted}", candidates.len()))];
    for (id, label) in candidates {
        elements.push(button(label, "default", json!({ "k": "pick", "c": id })));
    }
    card_shell("答哪张？", "orange", elements)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "ou_me";

    fn lookup(id: &str) -> Option<String> {
        (id == "om_card_a").then(|| "a".to_string())
    }

    fn message(sender: &str, text: &str, parent: Option<&str>, chat_type: &str, msg_type: &str) -> Vec<u8> {
        let mut msg = json!({
            "message_id": "om_new", "chat_id": "oc_1", "chat_type": chat_type, "message_type": msg_type,
            "content": json!({ "text": text }).to_string(),
        });
        if let Some(p) = parent {
            msg["parent_id"] = json!(p);
            msg["root_id"] = json!(p);
        }
        json!({
            "schema": "2.0",
            "header": { "event_type": "im.message.receive_v1" },
            "event": { "sender": { "sender_id": { "open_id": sender } }, "message": msg },
        })
        .to_string()
        .into_bytes()
    }

    fn action(operator: &str, value: Value) -> Vec<u8> {
        json!({
            "schema": "2.0",
            "header": { "event_type": "card.action.trigger" },
            "event": {
                "operator": { "open_id": operator },
                "action": { "value": value, "tag": "button" },
                "context": { "open_message_id": "om_card_a", "open_chat_id": "oc_1" },
            },
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn plain_text_from_me() {
        let p = parse_event(&message(ME, " 1 好 ", None, "p2p", "text"), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Text { card_id: None, text: " 1 好 ".into() }));
        assert_eq!(p.sender.as_deref(), Some(ME));
        assert!(!p.is_card_action);
    }

    #[test]
    fn quoted_reply_maps_to_card_and_unknown_quote_is_gone_card() {
        let p = parse_event(&message(ME, "好", Some("om_card_a"), "p2p", "text"), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Text { card_id: Some("a".into()), text: "好".into() }));
        // 引用了别的消息（比如已经过期的卡片）：仍按「引用了一张不在的卡片」处理，不当成没引用
        let p = parse_event(&message(ME, "好", Some("om_other"), "p2p", "text"), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Text { card_id: Some("om_other".into()), text: "好".into() }));
    }

    #[test]
    fn others_group_chats_and_non_text_are_ignored() {
        let p = parse_event(&message("ou_stranger", "好", None, "p2p", "text"), ME, &lookup);
        assert_eq!(p.event, None);
        assert_eq!(p.sender.as_deref(), Some("ou_stranger"));
        assert_eq!(parse_event(&message(ME, "好", None, "group", "text"), ME, &lookup).event, None);
        assert_eq!(parse_event(&message(ME, "好", None, "p2p", "image"), ME, &lookup).event, None);
        // 白名单没配：谁都不认
        assert_eq!(parse_event(&message(ME, "好", None, "p2p", "text"), "", &lookup).event, None);
        assert_eq!(parse_event(b"not json", ME, &lookup), Parsed::default());
    }

    #[test]
    fn card_buttons() {
        let p = parse_event(&action(ME, json!({"k": "opt", "c": "a", "o": "继续"})), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Toggle { card_id: "a".into(), option: "继续".into() }));
        assert!(p.is_card_action);
        let p = parse_event(&action(ME, json!({"k": "cont", "c": "a"})), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Continue { card_id: Some("a".into()) }));
        let p = parse_event(&action(ME, json!({"k": "pick", "c": "b"})), ME, &lookup);
        assert_eq!(p.event, Some(ImEvent::Pick { card_id: "b".into() }));
        let p = parse_event(&action("ou_x", json!({"k": "pick", "c": "b"})), ME, &lookup);
        assert_eq!(p.event, None);
        assert!(p.is_card_action);
        assert_eq!(parse_event(&action(ME, json!({"k": "??"})), ME, &lookup).event, None);
    }

    fn view() -> CardView {
        CardView { id: "a".into(), message: "要继续吗？".into(), options: vec!["继续".into(), "先停".into()], is_markdown: true, label: String::new() }
    }

    fn buttons(card: &Value) -> Vec<Value> {
        card["body"]["elements"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| if e["tag"] == "column_set" { e["columns"].as_array().unwrap().clone() } else { vec![e.clone()] })
            .flat_map(|e| if e["tag"] == "column" { e["elements"].as_array().unwrap().clone() } else { vec![e] })
            .filter(|e| e["tag"] == "button")
            .collect()
    }

    #[test]
    fn question_card_has_option_and_continue_buttons_and_can_be_updated() {
        let c = question_card(&CardView { label: "cunzhi · main".into(), ..view() });
        assert_eq!(c["schema"], "2.0");
        assert_eq!(c["config"]["update_multi"], true);
        assert_eq!(c["header"]["title"]["content"], "cunzhi · main");
        let values: Vec<Value> = buttons(&c).iter().map(|b| b["behaviors"][0]["value"].clone()).collect();
        assert_eq!(
            values,
            vec![json!({"k": "opt", "c": "a", "o": "继续"}), json!({"k": "opt", "c": "a", "o": "先停"}), json!({"k": "cont", "c": "a"})]
        );
        assert!(c.to_string().contains("要继续吗？"));
    }

    #[test]
    fn long_message_is_truncated() {
        let mut v = view();
        v.message = "字".repeat(20000);
        assert!(question_card(&v).to_string().chars().count() < 12000);
    }

    #[test]
    fn answered_card_has_status_and_no_buttons() {
        let c = answered_card(&view(), "✅ 已在电脑端回答");
        assert_eq!(c["config"]["update_multi"], true);
        assert!(buttons(&c).is_empty());
        assert!(c.to_string().contains("✅ 已在电脑端回答"));
        assert!(c.to_string().contains("要继续吗？"));
    }

    #[test]
    fn ask_which_card_has_one_pick_button_per_candidate() {
        let c = ask_which_card("先别推", &[("a".into(), "proj · 问题 a".into()), ("b".into(), "proj · 问题 b".into())]);
        let values: Vec<Value> = buttons(&c).iter().map(|b| b["behaviors"][0]["value"].clone()).collect();
        assert_eq!(values, vec![json!({"k": "pick", "c": "a"}), json!({"k": "pick", "c": "b"})]);
        assert!(c.to_string().contains("先别推"));
    }
}
