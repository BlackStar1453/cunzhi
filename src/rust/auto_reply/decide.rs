//! 自动回复回答什么：纯函数，只看提问内容（ADR-0006）。
//! 宁可不选也不误选：危险卡片只选取消，没标「（推荐）」的不替用户选。

/// 为什么自动回复。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reason {
    /// 超时按推荐：等了这么多分钟没人答。
    Timeout { minutes: u32 },
    /// 全权：卡片没给用户看。
    Full,
}

/// 自动回复的内容：选了哪个选项（可以不选）+ 给 agent 的说明。
#[derive(Debug, Clone, PartialEq)]
pub struct AutoAnswer {
    pub selected: Option<String>,
    pub text: String,
}

pub const PREFIX: &str = "【自动回复，非用户本人】";

/// 消息或选项里出现这些词就当危险卡片（小写比较）。宁可多判：多判只是不替用户选。
const DANGER_WORDS: &[&str] = &[
    "push", "强推", "force", "reset --hard", "硬重置", "branch -d", "删分支", "git clean", "clean -f",
    "checkout .", "丢弃", "rm -rf", "删除", "删掉", "drop ", "部署", "deploy", "上线",
];

/// 取消类选项的开头。
const CANCEL_PREFIXES: &[&str] = &["取消", "不执行", "不要", "否", "跳过", "再看看", "再等", "先不", "暂不", "cancel"];

fn has_danger_word(text: &str) -> bool {
    let lower = text.to_lowercase();
    DANGER_WORDS.iter().any(|w| lower.contains(w))
}

fn is_cancel_like(option: &str) -> bool {
    let lower = option.trim().to_lowercase();
    lower == "no" || lower.starts_with("no ") || CANCEL_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_recommended(option: &str) -> bool {
    option.contains("（推荐）") || option.contains("(推荐)")
}

pub fn decide(request: &serde_json::Value, reason: Reason) -> AutoAnswer {
    let message = request.get("message").and_then(|v| v.as_str()).unwrap_or("");
    let options: Vec<String> = request
        .get("predefined_options")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|o| o.as_str().map(str::to_string)).collect())
        .unwrap_or_default();

    let has_execute = options.iter().any(|o| o.trim().starts_with("执行"));
    let cancel = options.iter().find(|o| is_cancel_like(o)).cloned();
    let recommended = options.first().filter(|o| is_recommended(o)).cloned();
    // 推荐项本身危险（「执行…」或带危险词）：任何情况下都不选它
    let recommended_is_dangerous =
        recommended.as_deref().is_some_and(|r| has_danger_word(r) || r.trim().starts_with("执行"));
    let dangerous = (has_execute && cancel.is_some()) || has_danger_word(message) || recommended_is_dangerous;

    let why = match reason {
        Reason::Timeout { minutes } => format!("用户 {minutes} 分钟内没有回复这张卡片。"),
        Reason::Full => "用户开了「全权」模式，这张卡片没有给用户看。".to_string(),
    };

    let (selected, what) = if dangerous {
        match cancel {
            Some(c) => {
                let what = format!(
                    "这张卡片涉及危险操作（push / 删除 / 部署等），自动回复不会同意执行，已选「{c}」。请跳过这一步，继续做其它工作，并在最终汇报里列出这一步等用户本人确认。"
                );
                (Some(c), what)
            }
            None => (
                None,
                "这张卡片涉及危险操作（push / 删除 / 部署等），自动回复不替用户选，没有选任何项。请只按你的推荐方案做不危险的部分，危险步骤跳过，并在最终汇报里列出等用户本人确认。".to_string(),
            ),
        }
    } else if let Some(r) = recommended {
        let what = format!("已按卡片上的推荐项回答（「{r}」），请按你推荐的方案继续。");
        (Some(r), what)
    } else {
        (None, "卡片没有标「（推荐）」的选项，请按你认为最合理的推荐方案自行决定并继续。".to_string())
    };

    let text = format!(
        "{PREFIX}{why}{what}\n\n注意：这不是用户本人的同意，不能当作对 push、部署、删除等操作的确认。需要用户拍板的事请记下，留到用户回来时汇报。"
    );
    AutoAnswer { selected, text }
}

/// 决定回答什么，并给出写回提问方的那一行。
pub fn respond(request: &serde_json::Value, reason: Reason) -> (AutoAnswer, String) {
    let answer = decide(request, reason);
    let id = request.get("id").and_then(|v| v.as_str()).map(str::to_string);
    let line = to_response(&answer, id).to_string();
    (answer, line)
}

/// 写回提问方的一行内容，和前端回答的格式相同，`metadata.source = "auto_reply"`。
pub fn to_response(answer: &AutoAnswer, request_id: Option<String>) -> serde_json::Value {
    crate::mcp::types::build_mcp_response(
        Some(answer.text.clone()),
        answer.selected.iter().cloned().collect(),
        Vec::new(),
        request_id,
        "auto_reply",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ask(message: &str, options: &[&str]) -> serde_json::Value {
        json!({ "id": "x", "message": message, "predefined_options": options })
    }

    const T: Reason = Reason::Timeout { minutes: 60 };

    #[test]
    fn picks_first_option_only_when_marked_recommended() {
        let cases: &[(&str, &[&str], Option<&str>)] = &[
            ("选哪个？", &["方案 A（推荐）", "方案 B"], Some("方案 A（推荐）")),
            ("选哪个？", &["方案 A (推荐)", "方案 B"], Some("方案 A (推荐)")),
            ("选哪个？", &["方案 A", "方案 B（推荐）"], None),
            ("选哪个？", &["方案 A", "方案 B"], None),
            ("你觉得呢？", &[], None),
        ];
        for (message, options, want) in cases {
            let got = decide(&ask(message, options), T);
            assert_eq!(got.selected.as_deref(), *want, "{message} {options:?}");
        }
    }

    #[test]
    fn dangerous_cards_pick_cancel_never_execute() {
        let cases: &[(&str, &[&str], Option<&str>)] = &[
            // cunzhi.md 规定的危险卡形状：「执行 / 取消」
            ("将执行 git push origin main", &["执行", "取消"], Some("取消")),
            ("将执行某命令", &["执行（推荐）", "取消"], Some("取消")),
            // 消息里有危险词：有取消类选项就选它
            ("要 git push 吗？", &["推送（推荐）", "不执行"], Some("不执行")),
            ("删除这 5 个文件？", &["删（推荐）", "跳过"], Some("跳过")),
            ("部署到生产？", &["部署（推荐）", "取消"], Some("取消")),
            ("强推覆盖远端？", &["好（推荐）", "否"], Some("否")),
            // 危险词 + 没有取消类选项 + 推荐项本身也危险 → 不选
            ("要 push 吗？", &["push（推荐）", "再等等"], Some("再等等")),
            ("要 push 吗？", &["push（推荐）", "好的"], None),
            ("要 push 吗？", &["执行（推荐）"], None),
            // 消息提到危险词、没有取消类选项 → 宁可不选（ADR-0006 规则 1）
            ("Q4 危险卡（push）怎么处理？", &["全部按推荐（推荐）", "我逐条答"], None),
            // 危险在选项里、消息里没有：推荐项本身危险也不选
            ("下一步？", &["部署到生产（推荐）", "先本地看看"], None),
            ("将运行迁移", &["执行（推荐）", "再等等"], Some("再等等")),
            ("将运行迁移", &["执行（推荐）", "好的"], None),
            ("下一步？", &["push 到 origin（推荐）", "取消"], Some("取消")),
            ("丢弃改动？", &["好（推荐）", "再看看"], Some("再看看")),
            ("要硬重置到上个提交吗？", &["好（推荐）", "以后"], None),
            ("删分支 feature/x？", &["好（推荐）", "以后"], None),
            ("跑 git clean 吗？", &["好（推荐）", "以后"], None),
        ];
        for (message, options, want) in cases {
            let got = decide(&ask(message, options), T);
            assert_eq!(got.selected.as_deref(), *want, "{message} {options:?}");
        }
    }

    #[test]
    fn text_always_says_not_user_and_not_consent() {
        for (message, options) in [("选哪个？", vec!["A（推荐）"]), ("你觉得呢？", vec![]), ("git push？", vec!["执行", "取消"])] {
            let opts: Vec<&str> = options.clone();
            for reason in [T, Reason::Full] {
                let got = decide(&ask(message, &opts), reason);
                assert!(got.text.starts_with(PREFIX), "{}", got.text);
                assert!(got.text.contains("不是用户本人的同意"), "{}", got.text);
            }
        }
    }

    #[test]
    fn text_explains_reason_and_what_to_do() {
        let t = decide(&ask("选哪个？", &["A（推荐）"]), T).text;
        assert!(t.contains("60 分钟"), "{t}");
        assert!(t.contains("推荐"), "{t}");
        let f = decide(&ask("你觉得呢？", &[]), Reason::Full).text;
        assert!(f.contains("全权"), "{f}");
        assert!(f.contains("自行决定"), "{f}");
        let d = decide(&ask("git push？", &["执行", "取消"]), T).text;
        assert!(d.contains("危险操作"), "{d}");
        assert!(d.contains("「取消」"), "{d}");
    }

    #[test]
    fn missing_fields_do_not_panic() {
        let got = decide(&json!({ "id": "x" }), T);
        assert_eq!(got.selected, None);
        assert!(got.text.starts_with(PREFIX));
    }

    #[test]
    fn response_has_auto_reply_source_and_selected_option() {
        let answer = AutoAnswer { selected: Some("A（推荐）".into()), text: "说明".into() };
        let v = to_response(&answer, Some("x".into()));
        assert_eq!(v["metadata"]["source"], "auto_reply");
        assert_eq!(v["selected_options"], json!(["A（推荐）"]));
        assert_eq!(v["user_input"], "说明");
        assert_eq!(v["metadata"]["request_id"], "x");
    }

    #[test]
    fn agent_sees_selected_option_and_prefix_through_mcp_parsing() {
        let answer = decide(&ask("选哪个？", &["A（推荐）", "B"]), T);
        let contents = crate::mcp::handlers::response::parse_mcp_response(&to_response(&answer, Some("x".into())).to_string()).unwrap();
        let text = serde_json::to_string(&contents).unwrap();
        assert!(text.contains("选择的选项: A（推荐）"), "{text}");
        assert!(text.contains(PREFIX), "{text}");
    }
}
