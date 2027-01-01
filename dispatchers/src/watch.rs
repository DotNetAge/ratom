//! 完成看护：一批子会话全落定之后，把父会话「捞回来」。
//!
//! 触发点是**任意一轮 run 收尾**（宿主顺手看一眼），没有任何东西在等谁：翻开账本核两件事
//! ——① 这批子任务都停了么（没在跑、也不在起跑队列里）；② 父会话此刻空着么（没在跑、
//! 也没挂着没兑现的单据）。两件都成立就补一句以模型口吻写的话，再让宿主自己起一轮。
//!
//! 为什么不用「谁等谁」：父子之间没有进程关系，也没有反向引用——会话不知道谁在看它，
//! 看护只认账本与状态。子会话跑完不会「回来」找父会话，是宿主把它捞回来。

use ratom::Lang;

use crate::host::{DispatchHost, Wake};
use crate::ledger;
use crate::text::{answer_preview, push_quote, state_words};

/// 看一眼 `sid` 这条会话的账本；该通知就通知，该叫回来就叫回来。
///
/// 并发安全由宿主保证：同一批子会话同时落定时，父会话只能被捞一次。
pub async fn watch(host: &dyn DispatchHost, sid: &str, lang: Lang) {
    // 我是子会话 → 看我的父；我是父会话（顶层）→ 看我自己那一摊。
    let Some(parent) = host.parent_of(sid).await else {
        return;
    };
    let Some(dir) = host.ledger_dir(&parent).await else {
        return;
    };
    let mut rows = ledger::read(&dir, &parent);
    if !rows.iter().any(|r| !r.notified && r.session.is_some()) {
        return;
    }
    // ① 这批里只要还有一个没落定（在跑 / 在起跑队列里）就等下一次收尾。
    for row in rows.iter().filter(|r| !r.notified) {
        let Some(csid) = row.session.as_deref() else {
            continue;
        };
        if host.is_queued(csid).await {
            return;
        }
        if host.is_running(csid).await {
            return;
        }
    }
    // ② 父会话自己在跑，或正挂着等回答/授权的单据：它会再动起来，那时自然会走到这里。
    if !host.is_idle(&parent).await {
        return;
    }

    // 三件事都成立：备好通知正文（顺带把账本的状态对齐到子会话的活状态）。
    let mut lines = Vec::new();
    let mut fresh = Vec::new();
    for (i, row) in rows.iter_mut().enumerate() {
        if row.notified {
            continue;
        }
        let Some(csid) = row.session.clone() else {
            lines.push(match lang {
                Lang::Zh => format!("- `{}` 那条没派出去（{}）", row.task_id, row.state),
                Lang::En => format!("- `{}` never started ({})", row.task_id, row.state),
            });
            fresh.push(i);
            continue;
        };
        let facts = host.child_facts(&csid).await;
        if let Some(f) = &facts {
            row.state = f.state.clone();
        }
        let mut line = match lang {
            Lang::Zh => format!(
                "- `{}` 那条（会话 `{}`）{}",
                row.task_id,
                csid,
                state_words(&row.state, lang)
            ),
            Lang::En => format!(
                "- `{}` (session `{}`) {}",
                row.task_id,
                csid,
                state_words(&row.state, lang)
            ),
        };
        // 结论随这句话一起带回来：结论本来就在手上（`child_facts` 顺手就取到了），
        // 此刻不塞就得让父会话为一句话再跑一轮工具。停在问句上的子会话没有结论，
        // 带的是那个问题——父会话（或人）得先看见它才知道怎么回。
        if let Some(q) = facts.as_ref().and_then(|f| f.question.as_deref()) {
            line.push_str(match lang {
                Lang::Zh => "，它停在一个问题上，得我回去看一眼：\n",
                Lang::En => ", and it is stuck on a question I have to look at:\n",
            });
            push_quote(&mut line, q);
        } else if let Some(a) = facts
            .as_ref()
            .and_then(|f| f.answer.as_deref())
            .filter(|a| !a.trim().is_empty())
        {
            line.push_str(match lang {
                Lang::Zh => "，它是这么说的：\n",
                Lang::En => ", and this is what it said:\n",
            });
            push_quote(&mut line, &answer_preview(a, lang));
        }
        lines.push(line);
        fresh.push(i);
    }
    if lines.is_empty() {
        return;
    }
    // 这段以**模型自己的口吻**写成（第一人称、无任何「宿主/系统/通知」字样）：
    // 它落在历史里就是模型说过的一句话，模型下次读到不会觉得「外面有人插手」。
    let text = match lang {
        Lang::Zh => format!(
            "我派出去的那 {} 个子会话好像都跑完了：\n{}\n\n\
             它们的中间过程我这里没有，能拿到的结论已经摆在上面了。手上的事直接往下推；\
             哪条我想再细看——要它完整的长结论、要它挂着的那个问题，用 `collect_result` \
             按 `task_ids` 或 `session_ids` 点开就行。",
            lines.len(),
            lines.join("\n")
        ),
        Lang::En => format!(
            "The {} child sessions I delegated to all seem to have finished:\n{}\n\n\
             I do not have their intermediate steps; whatever conclusions were available are above. \
             Carry straight on with what I am doing; if I want a closer look at one — its full long \
             conclusion or the question it is stuck on — open it with `collect_result` by `task_ids` \
             or `session_ids`.",
            lines.len(),
            lines.join("\n")
        ),
    };

    // 先写信、再落账：写不进去（会话又被别的请求抢走、或正好在起跑）就什么都不改，
    // 下一次收尾再来看。反过来先标 `notified` 会永久丢掉这次通知。
    if !host.append_assistant(&parent, &text).await {
        return;
    }
    for i in fresh {
        rows[i].notified = true;
    }
    ledger::write(&dir, &parent, &rows);

    // 宿主自己发起这一轮：不经过任何客户端。起不来的理由已经由宿主落成终局事件。
    match host.wake(&parent).await {
        Wake::Started | Wake::Queued | Wake::Failed(_) => {}
    }
}
