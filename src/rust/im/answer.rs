//! 把 IM 上的一次「发送 / 继续」组装成回答，直接交给提问窗口（ADR-0007 第 1 步）。
use crate::config::CustomPrompt;
use serde_json::{json, Value};

/// 手机上做了什么。
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// 发送：勾选的选项 + 打的字
    Send { selected: Vec<String>, text: String },
    /// 继续：发配置里的继续提示词
    Continue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnswerError {
    /// 没选选项也没打字
    Empty,
    /// 卡片已经回答过或已撤销
    Gone,
}

impl AnswerError {
    /// 发回手机的报错文字。
    pub fn message(&self) -> &'static str {
        match self {
            Self::Empty => "❌ 没有发出去：回答是空的。先选选项或发一段文字，再点发送。",
            Self::Gone => "❌ 没有发出去：这张卡片已经回答过或已撤销（可能在电脑上答了）。",
        }
    }
}

/// 组装回答需要的上下文：都从配置里读。
pub struct Context<'a> {
    pub prompts: &'a [CustomPrompt],
    pub continue_prompt: &'a str,
    /// `telegram` / `feishu`
    pub source: &'a str,
}

/// 能收回答的一方（提问窗口的 `QueueHost`；测试里用假的）。返回卡片是否还在。
pub trait AnswerSink {
    fn answer(&self, id: &str, response: String) -> bool;
}

#[cfg(unix)]
impl AnswerSink for crate::queue::host::QueueHost {
    fn answer(&self, id: &str, response: String) -> bool {
        crate::queue::host::QueueHost::answer(self, id, response)
    }
}

/// 与提问窗口 `generateConditionalContent` 一致：按 sort_order，开关开用 template_true，关用 template_false。
pub fn conditional_append(prompts: &[CustomPrompt]) -> String {
    let mut conditional: Vec<&CustomPrompt> = prompts.iter().filter(|p| p.r#type == "conditional").collect();
    conditional.sort_by_key(|p| p.sort_order);
    let texts: Vec<&str> = conditional
        .into_iter()
        .filter_map(|p| if p.current_state { p.template_true.as_deref() } else { p.template_false.as_deref() })
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if texts.is_empty() { String::new() } else { format!("\n\n{}", texts.join("\n")) }
}

/// 组装回答 JSON（格式与提问窗口 `handleSubmit` / `handleContinue` 相同）。
pub fn build_response(request_id: &str, reply: &Reply, ctx: &Context, now_iso: &str) -> Result<Value, AnswerError> {
    let (user_input, selected, source) = match reply {
        Reply::Send { selected, text } => {
            if selected.is_empty() && text.trim().is_empty() {
                return Err(AnswerError::Empty);
            }
            let full = format!("{}{}", text, conditional_append(ctx.prompts));
            let trimmed = full.trim();
            let input = if trimmed.is_empty() { Value::Null } else { json!(trimmed) };
            (input, selected.clone(), ctx.source.to_string())
        }
        Reply::Continue => (json!(ctx.continue_prompt), Vec::new(), format!("{}_continue", ctx.source)),
    };
    Ok(json!({
        "user_input": user_input,
        "selected_options": selected,
        "images": [],
        "metadata": { "timestamp": now_iso, "request_id": request_id, "source": source },
    }))
}

/// 组装并交给提问窗口；只有真的交上去才返回 Ok。
pub fn submit(sink: &dyn AnswerSink, request_id: &str, reply: &Reply, ctx: &Context) -> Result<Value, AnswerError> {
    let response = build_response(request_id, reply, ctx, &chrono::Utc::now().to_rfc3339())?;
    if sink.answer(request_id, response.to_string()) { Ok(response) } else { Err(AnswerError::Gone) }
}

/// 提问窗口常驻：每次从磁盘重读配置（设置进程里改过的提示词立即生效），按和窗口一样的规则组装并交上去。
pub fn submit_with_saved_config(sink: &dyn AnswerSink, request_id: &str, reply: &Reply, source: &str) -> Result<(), AnswerError> {
    let config = crate::config::load_standalone_config().unwrap_or_default();
    let ctx = Context {
        prompts: &config.custom_prompt_config.prompts,
        continue_prompt: &config.reply_config.continue_prompt,
        source,
    };
    let result = submit(sink, request_id, reply, &ctx).map(|_| ());
    crate::log_important!(info, "{} 回答卡片 {}: {:?}", source, request_id, result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn prompt(order: i32, on: bool, t: Option<&str>, f: Option<&str>) -> CustomPrompt {
        CustomPrompt {
            id: format!("p{order}"),
            name: String::new(),
            content: String::new(),
            description: None,
            sort_order: order,
            created_at: String::new(),
            updated_at: String::new(),
            r#type: "conditional".into(),
            condition_text: None,
            template_true: t.map(Into::into),
            template_false: f.map(Into::into),
            current_state: on,
        }
    }

    fn ctx<'a>(prompts: &'a [CustomPrompt]) -> Context<'a> {
        Context { prompts, continue_prompt: "请按照最佳实践继续", source: "telegram" }
    }

    fn send(selected: &[&str], text: &str) -> Reply {
        Reply::Send { selected: selected.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    #[test]
    fn append_follows_sort_order_and_switch_state() {
        let mut normal = prompt(0, true, Some("不该出现"), None);
        normal.r#type = "normal".into();
        let prompts = vec![
            prompt(2, false, Some("开2"), Some("关2")),
            prompt(1, true, Some(" 开1 "), Some("关1")),
            prompt(3, true, Some("  "), Some("关3")),
            normal,
        ];
        assert_eq!(conditional_append(&prompts), "\n\n开1\n关2");
        assert_eq!(conditional_append(&[]), "");
    }

    #[test]
    fn send_with_text_and_options() {
        let prompts = vec![prompt(1, true, Some("记得写测试"), None)];
        let v = build_response("req1", &send(&["A"], " 先别推 "), &ctx(&prompts), "T").unwrap();
        assert_eq!(v["user_input"], "先别推 \n\n记得写测试");
        assert_eq!(v["selected_options"], json!(["A"]));
        assert_eq!(v["images"], json!([]));
        assert_eq!(v["metadata"]["source"], "telegram");
        assert_eq!(v["metadata"]["request_id"], "req1");
        assert_eq!(v["metadata"]["timestamp"], "T");
    }

    #[test]
    fn send_only_options_keeps_append_or_null() {
        let v = build_response("r", &send(&["A"], ""), &ctx(&[]), "T").unwrap();
        assert_eq!(v["user_input"], Value::Null);
        let prompts = vec![prompt(1, false, None, Some("不用写测试"))];
        let v = build_response("r", &send(&["A"], ""), &ctx(&prompts), "T").unwrap();
        assert_eq!(v["user_input"], "不用写测试");
    }

    #[test]
    fn empty_send_is_rejected_even_with_append() {
        let prompts = vec![prompt(1, true, Some("记得写测试"), None)];
        assert_eq!(build_response("r", &send(&[], "   "), &ctx(&prompts), "T"), Err(AnswerError::Empty));
    }

    #[test]
    fn continue_uses_continue_prompt() {
        let v = build_response("r", &Reply::Continue, &ctx(&[]), "T").unwrap();
        assert_eq!(v["user_input"], "请按照最佳实践继续");
        assert_eq!(v["selected_options"], json!([]));
        assert_eq!(v["metadata"]["source"], "telegram_continue");
    }

    struct FakeSink {
        alive: bool,
        got: Mutex<Vec<(String, String)>>,
    }
    impl AnswerSink for FakeSink {
        fn answer(&self, id: &str, response: String) -> bool {
            self.got.lock().unwrap().push((id.into(), response));
            self.alive
        }
    }

    #[test]
    fn submit_delivers_serialized_response() {
        let sink = FakeSink { alive: true, got: Mutex::default() };
        let v = submit(&sink, "r", &send(&[], "好"), &ctx(&[])).unwrap();
        let got = sink.got.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "r");
        assert_eq!(serde_json::from_str::<Value>(&got[0].1).unwrap(), v);
    }

    #[test]
    fn submit_reports_gone_card() {
        let sink = FakeSink { alive: false, got: Mutex::default() };
        assert_eq!(submit(&sink, "r", &send(&[], "好"), &ctx(&[])), Err(AnswerError::Gone));
    }

    #[test]
    fn submit_empty_never_reaches_sink() {
        let sink = FakeSink { alive: true, got: Mutex::default() };
        assert_eq!(submit(&sink, "r", &send(&[], ""), &ctx(&[])), Err(AnswerError::Empty));
        assert!(sink.got.lock().unwrap().is_empty());
    }
}
