//! 账本、看护、收割三处共用的说法与截断：同一件事只准一种讲法，中英各一份。

use ratom::Lang;

use crate::host::ChildFacts;

/// 子会话状态的人话。
pub fn state_words(state: &str, lang: Lang) -> String {
    match (state, lang) {
        ("stopped", Lang::Zh) => "已收尾".to_string(),
        ("stopped", Lang::En) => "finished".to_string(),
        ("failed", Lang::Zh) => "失败了".to_string(),
        ("failed", Lang::En) => "failed".to_string(),
        ("cancelled", Lang::Zh) => "被掐断了".to_string(),
        ("cancelled", Lang::En) => "was cut off".to_string(),
        ("queued", Lang::Zh) => "还在起跑队列里".to_string(),
        ("queued", Lang::En) => "still queued for a run slot".to_string(),
        ("idle" | "running", Lang::Zh) => "还在跑".to_string(),
        ("idle" | "running", Lang::En) => "still running".to_string(),
        (other, _) => other.to_string(),
    }
}

pub fn state_label(facts: &ChildFacts, lang: Lang) -> String {
    state_words(&facts.state, lang)
}

/// 把一段正文缩进成列表项下面的块：多行也留在同一个任务项里，不要散成好几条。
pub fn push_quote(out: &mut String, text: &str) {
    let body = text.trim_end();
    for line in body.lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    if out.ends_with('\n') {
        out.pop();
    }
}

/// 看护自述里随带结论的上限：一条子会话最多带这么多字。
///
/// 比 `trim_for_tool`（8000）小一个量级，因为这笔账不一样：`collect_result` 的结果是
/// **要了才进**上下文，自述是**无条件**贴进父会话的，一次派十个就是十份。按最坏情况
/// 留出窗口——超出的部分不丢，写明去哪看全文。
pub const WATCH_ANSWER_CHARS: usize = 1500;

/// 一条结论进自述前先掐一遍：留头、说明还有多少字、点明全文的取法。
pub fn answer_preview(text: &str, lang: Lang) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= WATCH_ANSWER_CHARS {
        return text.to_string();
    }
    let head: String = text.chars().take(WATCH_ANSWER_CHARS).collect();
    let rest = count - WATCH_ANSWER_CHARS;
    match lang {
        Lang::Zh => format!("{head}\n…（后面还有 {rest} 字，全文用 `collect_result` 看）"),
        Lang::En => format!("{head}\n…({rest} more chars; use `collect_result` for the full text)"),
    }
}

/// 工具结果里的正文上限：单条子会话最多带这么多字，超了头尾保留。
pub fn trim_for_tool(text: &str, lang: Lang) -> String {
    const MAX: usize = 8000;
    let count = text.chars().count();
    if count <= MAX {
        return text.to_string();
    }
    let head: String = text.chars().take(MAX * 2 / 3).collect();
    let tail: String = text.chars().skip(count - MAX / 3).collect::<String>();
    let cut = count - MAX;
    match lang {
        Lang::Zh => format!("{head}\n\n…（中间省略 {cut} 字）…\n\n{tail}"),
        Lang::En => format!("{head}\n\n…({cut} chars elided)…\n\n{tail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_preview_is_bounded_and_points_at_the_full_text() {
        assert_eq!(answer_preview("  结论：42\n", Lang::Zh), "结论：42");
        let long = "头".repeat(WATCH_ANSWER_CHARS) + &"尾".repeat(200);
        let cut = answer_preview(&long, Lang::Zh);
        assert!(cut.starts_with('头'), "先留头");
        assert!(cut.contains("全文用 `collect_result` 看"), "{cut}");
        // 摘要加上那句提示，仍然远小于「十条子会话塞满窗口」的量级。
        assert!(cut.chars().count() < WATCH_ANSWER_CHARS + 40, "{cut}");
        // 英文会话拿到的是英文提示，不是中文。
        let en = answer_preview(&long, Lang::En);
        assert!(
            en.contains("collect_result") && !en.contains("全文"),
            "{en}"
        );
    }

    /// 多行结论要留在同一个任务项里：每行都缩进，末尾不留空行（后面还要拼下一项）。
    #[test]
    fn push_quote_keeps_a_block_inside_one_item() {
        let mut out = String::from("- `t1` 它是这么说的：\n");
        push_quote(&mut out, "第一行\n第二行\n");
        assert_eq!(out, "- `t1` 它是这么说的：\n  第一行\n  第二行");
    }

    #[test]
    fn trim_for_tool_keeps_head_and_tail() {
        let long = "头".repeat(9000) + &"尾".repeat(9000);
        let trimmed = trim_for_tool(&long, Lang::Zh);
        assert!(trimmed.chars().count() < 9000, "必须真的短下来");
        assert!(trimmed.contains("中间省略"), "{trimmed}");
        assert!(
            !trim_for_tool(&long, Lang::En).contains("省略"),
            "英文会话不该看到中文提示"
        );
        assert_eq!(trim_for_tool("短", Lang::Zh), "短");
    }
}
