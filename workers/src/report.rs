//! 回执文案：同一件事只准一种讲法，中英各一份。
//!
//! 全部以**模型自己的口吻**写（第一人称、不出现「宿主/系统/工具正在」这类字样）：
//! 这段落在历史里就是模型说过的一句话，下次读到自己派了什么、等回了什么最顺。

use ratom::Lang;

use crate::handle::AgentHandle;
use crate::host::{AgentDone, WorkerStatus};

/// 一条子会话的结论最多带多少字：再长就掐断并点明去哪儿看全文。
const ANSWER_CHARS: usize = 8000;

/// 把长结论掐成「头 + …… + 尾」。
pub fn trim_answer(text: &str, lang: Lang) -> String {
    let body = text.trim();
    let count = body.chars().count();
    if count <= ANSWER_CHARS {
        return body.to_string();
    }
    let head: String = body.chars().take(ANSWER_CHARS * 2 / 3).collect();
    let tail: String = body
        .chars()
        .skip(count - ANSWER_CHARS / 3)
        .collect::<String>();
    let cut = count - ANSWER_CHARS;
    match lang {
        Lang::Zh => format!("{head}\n\n……（中间省略 {cut} 字）……\n\n{tail}"),
        Lang::En => format!("{head}\n\n…({cut} chars elided)…\n\n{tail}"),
    }
}

/// 把多行正文缩进成列表项下面的块：多行也留在同一个子会话项里，不散成好几条。
fn push_quote(out: &mut String, text: &str) {
    for line in text.trim_end().lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    if out.ends_with('\n') {
        out.pop();
    }
}

/// 起完子会话的回执：它们已经在跑，结论不在这里。
pub fn spawned(lang: Lang, rows: &[(String, AgentHandle)], fork_turns: u32) -> String {
    let mut out = match lang {
        Lang::Zh => {
            let inherited = if fork_turns > 0 {
                format!("它们各自继承了我最近 {fork_turns} 轮上下文，所以不必把背景重讲一遍。")
            } else {
                "它们看不到我这轮上下文，背景我已经在派单里写全了。".to_string()
            };
            format!(
                "我派出去 {} 条子会话，各自跑在自己那一轮里：\n{}\n\n\
                 结论**不会在这里出现**：要拿就 `wait_agent`（必须给 `timeout_ms`），\
                 等齐的那次回执里就是全部结论。{inherited}\
                 哪条反过来问我问题，用 `send_input` 回它；不打算要了就用 `close_agent` 收掉，\
                 别让它一直占着。",
                rows.len(),
                row_lines(rows, lang)
            )
        }
        Lang::En => {
            let inherited = if fork_turns > 0 {
                format!(
                    "Each one inherited my last {fork_turns} turns, so the background did not have to be restated."
                )
            } else {
                "They cannot see this turn's context, so every prompt I sent is self-contained."
                    .to_string()
            };
            format!(
                "I started {} child sessions, each running its own turn:\n{}\n\n\
                 Their results do **not** come back here: call `wait_agent` (with `timeout_ms`) \
                 and the reply that comes back settled holds every conclusion. {inherited} \
                 If one of them asks me something, answer with `send_input`; \
                 if I no longer need one, `close_agent` it instead of leaving it running.",
                rows.len(),
                row_lines(rows, lang)
            )
        }
    };
    out.shrink_to_fit();
    out
}

fn row_lines(rows: &[(String, AgentHandle)], lang: Lang) -> String {
    let mut lines = Vec::new();
    for (task_id, handle) in rows {
        lines.push(match lang {
            Lang::Zh => format!("- `{task_id}` → 句柄 `{handle}`"),
            Lang::En => format!("- `{task_id}` → handle `{handle}`"),
        });
    }
    lines.join("\n")
}

/// 等完一批的回执：齐了就把结论摆在同一条里；没齐就如实说还差什么。
pub fn waited(lang: Lang, dones: &[AgentDone], timeout_ms: u64, timed_out: bool) -> String {
    let asking: Vec<&AgentDone> = dones.iter().filter(|d| d.status.needs_me()).collect();
    let settled = dones.iter().all(|d| d.status.is_settled()) && asking.is_empty();

    let head = if settled {
        match lang {
            Lang::Zh => format!("我等的 {} 条子会话都落定了：", dones.len()),
            Lang::En => format!(
                "All {} child sessions I waited on have settled:",
                dones.len()
            ),
        }
    } else if timed_out {
        match lang {
            Lang::Zh => {
                format!("等到 {timeout_ms}ms 还没齐，此刻是这样（**不是失败**，接着等就行）：")
            }
            Lang::En => format!(
                "Not settled after {timeout_ms}ms — here is where things stand (this is **not** a failure, just keep waiting):"
            ),
        }
    } else {
        match lang {
            Lang::Zh => "它们还没跑完，但有话要给我是这样：".to_string(),
            Lang::En => "Not finished yet, but there is something for me:".to_string(),
        }
    };

    let mut out = String::with_capacity(head.len() + 256 * dones.len());
    out.push_str(&head);
    out.push('\n');
    for done in dones {
        out.push_str(&done_line(lang, done));
        out.push('\n');
    }

    // 收尾一句：告诉模型下一步该干什么，别让它把「没齐」当结论。
    let tail = match lang {
        Lang::Zh => {
            if settled {
                "结论全在上面这一条里，直接往下做；用过的句柄可以 `close_agent` 收掉。"
            } else if !asking.is_empty() {
                "停在问题上的那几条不会自己往下走：`send_input` 回它们，再 `wait_agent` 接着等。"
            } else {
                "还在跑的不用管，再 `wait_agent` 一次接着等；实在等不下去就 `close_agent` 收掉。"
            }
        }
        Lang::En => {
            if settled {
                "Every conclusion is in this one reply; carry on, and `close_agent` the handles I no longer need."
            } else if !asking.is_empty() {
                "The ones stuck on a question will not move by themselves: answer them with `send_input`, then `wait_agent` again."
            } else {
                "Leave the running ones alone and `wait_agent` again; if waiting is pointless, `close_agent` them."
            }
        }
    };
    out.push_str(tail);
    out
}

fn done_line(lang: Lang, done: &AgentDone) -> String {
    let handle = &done.handle;
    match (lang, done.status) {
        (Lang::Zh, WorkerStatus::Done) => {
            let mut line = format!("- 句柄 `{handle}` 跑完了，它是这么说的：");
            match done.answer.as_deref().map(str::trim) {
                Some(a) if !a.is_empty() => {
                    line.push('\n');
                    push_quote(&mut line, &trim_answer(a, lang));
                }
                _ => line.push_str("（它没留下任何正文）"),
            }
            line
        }
        (Lang::Zh, WorkerStatus::Failed) => {
            let why = done.reason.as_deref().unwrap_or("没给原因");
            let mut line = format!("- 句柄 `{handle}` 没跑完：{why}");
            if let Some(a) = done
                .answer
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty())
            {
                line.push_str("\n  它跑到这一步为止说的话：\n");
                push_quote(&mut line, &trim_answer(a, lang));
            }
            line
        }
        (Lang::Zh, WorkerStatus::NeedsInput) => {
            let mut line = format!("- 句柄 `{handle}` 停在一个问题上，得我回它：");
            match done.question.as_deref().map(str::trim) {
                Some(q) if !q.is_empty() => {
                    line.push('\n');
                    push_quote(&mut line, q);
                }
                _ => line.push_str("\n  （它没把问题说清楚，回一句让它讲明白）"),
            }
            line
        }
        (Lang::Zh, WorkerStatus::Closed) => format!("- 句柄 `{handle}` 已经收掉了"),
        (Lang::Zh, WorkerStatus::Running) => format!("- 句柄 `{handle}` 还在跑"),
        (Lang::En, WorkerStatus::Done) => {
            let mut line = format!("- handle `{handle}` finished; it said:");
            match done.answer.as_deref().map(str::trim) {
                Some(a) if !a.is_empty() => {
                    line.push('\n');
                    push_quote(&mut line, &trim_answer(a, lang));
                }
                _ => line.push_str("(it left no text at all)"),
            }
            line
        }
        (Lang::En, WorkerStatus::Failed) => {
            let why = done.reason.as_deref().unwrap_or("no reason given");
            let mut line = format!("- handle `{handle}` did not finish: {why}");
            if let Some(a) = done
                .answer
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty())
            {
                line.push_str("\n  what it had said so far:\n");
                push_quote(&mut line, &trim_answer(a, lang));
            }
            line
        }
        (Lang::En, WorkerStatus::NeedsInput) => {
            let mut line = format!("- handle `{handle}` is stuck on a question I have to answer:");
            match done.question.as_deref().map(str::trim) {
                Some(q) if !q.is_empty() => {
                    line.push('\n');
                    push_quote(&mut line, q);
                }
                _ => line.push_str(
                    "\n  (it did not state the question clearly; ask it to spell it out)",
                ),
            }
            line
        }
        (Lang::En, WorkerStatus::Closed) => format!("- handle `{handle}` is closed"),
        (Lang::En, WorkerStatus::Running) => format!("- handle `{handle}` is still running"),
    }
}

/// 递话的回执。
pub fn sent(lang: Lang, handle: &AgentHandle) -> String {
    match lang {
        Lang::Zh => format!(
            "话已经递给句柄 `{handle}`。它要是接着跑，就 `wait_agent` 等它；已经收掉的句柄递不进去。"
        ),
        Lang::En => format!(
            "Delivered to handle `{handle}`. If it keeps going, `wait_agent` for it; a closed handle accepts nothing."
        ),
    }
}

/// 收掉一批的回执。
pub fn closed(lang: Lang, closed: &[AgentHandle], failures: &[(AgentHandle, String)]) -> String {
    let mut out = String::new();
    match lang {
        Lang::Zh => {
            if !closed.is_empty() {
                let names = closed
                    .iter()
                    .map(|h| format!("`{h}`"))
                    .collect::<Vec<_>>()
                    .join("、");
                out.push_str(&format!("收掉了 {names}。"));
            }
            if !failures.is_empty() {
                let detail = failures
                    .iter()
                    .map(|(h, why)| format!("`{h}`（{why}）"))
                    .collect::<Vec<_>>()
                    .join("、");
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("这几条没收掉：{detail}。"));
            }
            if out.is_empty() {
                out.push_str("没有在册的子会话可收。");
            }
        }
        Lang::En => {
            if !closed.is_empty() {
                let names = closed
                    .iter()
                    .map(|h| format!("`{h}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("Closed {names}."));
            }
            if !failures.is_empty() {
                let detail = failures
                    .iter()
                    .map(|(h, why)| format!("`{h}` ({why})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("These were not closed: {detail}."));
            }
            if out.is_empty() {
                out.push_str("Nothing on the roster to close.");
            }
        }
    }
    out
}

/// 在册为空时的回话：别让模型以为「等」这件事失败了一次。
pub fn roster_is_empty(lang: Lang) -> String {
    match lang {
        Lang::Zh => "这一轮我还没起过子会话（或者已经全收掉了），没有可等的句柄。".to_string(),
        Lang::En => {
            "No child sessions are on the roster this turn (or all were closed); there is nothing to wait on."
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answer_keeps_head_and_tail() {
        let long: String = "头".repeat(6000) + &"中".repeat(6000) + &"尾".repeat(6000);
        let trimmed = trim_answer(&long, Lang::Zh);
        assert!(trimmed.starts_with('头'));
        assert!(trimmed.ends_with('尾'));
        assert!(trimmed.contains("中间省略"));
        assert!(trimmed.chars().count() < long.chars().count());
        assert_eq!(trim_answer("  短  ", Lang::Zh), "短");
        // 英文会话的省略提示不能是中文。
        let en = trim_answer(&long, Lang::En);
        assert!(en.contains("elided") && !en.contains("省略"), "{en:.80}");
    }

    #[test]
    fn multiline_answer_stays_inside_one_item() {
        let mut out = String::new();
        push_quote(&mut out, "第一行\n第二行\n");
        assert_eq!(out, "  第一行\n  第二行");
    }
}
