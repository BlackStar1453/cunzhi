//! 打字即回答（ADR-0007 第 4 步）：把手机上打的一段字解析成回答。
//! 纯数字映射为选项：`2` = 第 2 个；`1 3`、`1,3` = 多选；`2 先别推` = 选项 + 补充说明；
//! 超出范围的数字、和字粘在一起的数字（`3个`）按普通文字处理。
use super::answer::Reply;

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | '，' | '、')
}

pub fn parse(text: &str, options: &[String]) -> Reply {
    let text = text.trim();
    let plain = || Reply::Send { selected: Vec::new(), text: text.to_string() };
    let mut picked: Vec<usize> = Vec::new();
    let mut rest = text;
    loop {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            break;
        }
        let after = &rest[digits..];
        // 数字后面必须是分隔符或结尾，「3个」这种是普通文字
        if !after.is_empty() && !after.starts_with(is_separator) {
            break;
        }
        match rest[..digits].parse::<usize>() {
            Ok(n) if (1..=options.len()).contains(&n) => picked.push(n - 1),
            _ => return plain(), // 超出范围：整段按普通文字
        }
        rest = after.trim_start_matches(is_separator);
    }
    if picked.is_empty() {
        return plain();
    }
    picked.sort_unstable();
    picked.dedup();
    Reply::Send { selected: picked.into_iter().map(|i| options[i].clone()).collect(), text: rest.trim().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Vec<String> {
        vec!["继续".into(), "先停".into(), "再看看".into()]
    }

    fn send(selected: &[&str], text: &str) -> Reply {
        Reply::Send { selected: selected.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    #[test]
    fn single_number_picks_option() {
        assert_eq!(parse("2", &opts()), send(&["先停"], ""));
        assert_eq!(parse(" 1 ", &opts()), send(&["继续"], ""));
    }

    #[test]
    fn several_numbers_pick_several_in_option_order() {
        assert_eq!(parse("3 1", &opts()), send(&["继续", "再看看"], ""));
        assert_eq!(parse("1,3", &opts()), send(&["继续", "再看看"], ""));
        assert_eq!(parse("1，3、2", &opts()), send(&["继续", "先停", "再看看"], ""));
        assert_eq!(parse("1 1", &opts()), send(&["继续"], ""));
    }

    #[test]
    fn number_then_text_is_option_plus_note() {
        assert_eq!(parse("2 先别推", &opts()), send(&["先停"], "先别推"));
        assert_eq!(parse("1,3 理由：太慢", &opts()), send(&["继续", "再看看"], "理由：太慢"));
    }

    #[test]
    fn out_of_range_or_glued_numbers_are_plain_text() {
        assert_eq!(parse("4", &opts()), send(&[], "4"));
        assert_eq!(parse("0", &opts()), send(&[], "0"));
        assert_eq!(parse("1 4", &opts()), send(&[], "1 4"));
        assert_eq!(parse("3个文件太多", &opts()), send(&[], "3个文件太多"));
        assert_eq!(parse("99999999999999999999", &opts()), send(&[], "99999999999999999999"));
    }

    #[test]
    fn plain_text_and_no_options() {
        assert_eq!(parse("先别推，等我回来", &opts()), send(&[], "先别推，等我回来"));
        assert_eq!(parse("2", &[]), send(&[], "2"));
        assert_eq!(parse("  好的  ", &opts()), send(&[], "好的"));
    }
}
