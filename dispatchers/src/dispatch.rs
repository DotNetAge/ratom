//! `subagent` 的实现：派出去、当场回执、不等待。
//!
//! 一段纯逻辑——账本怎么写、回执照什么格式、起不来的怎么说。所有会碰会话的动作都在
//! [`DispatchHost`] 背后。

use ratom::{DelegatedTask, Lang};

use crate::host::DispatchHost;
use crate::ledger::{self, ChildRecord};

/// 派一批子任务，回一段可直接作为工具结果的文本。
///
/// 必须**总是**返回文本（哪怕一条都没派成）：派不出去是回执的一部分，不是宿主错误。
pub async fn dispatch(
    host: &dyn DispatchHost,
    parent: &str,
    tasks: Vec<DelegatedTask>,
    lang: Lang,
) -> String {
    if tasks.is_empty() {
        return match lang {
            Lang::Zh => "（没有可执行的子任务）".to_string(),
            Lang::En => "(no sub-task to run)".to_string(),
        };
    }
    let Some(dir) = host.ledger_dir(parent).await else {
        return match lang {
            Lang::Zh => "拿不到会话目录，派活取消：这条会话可能已经不在了。".to_string(),
            Lang::En => "No session directory, so nothing was delegated: this session may be gone."
                .to_string(),
        };
    };
    // 先读旧账本：多批派活是往里追加，不是覆盖（覆盖会把上一批的子会话弄丢）。
    let mut rows = ledger::read(&dir, parent);
    let mut out = String::from(match lang {
        Lang::Zh => "已派出下面的子会话（派单即回执，这里不等结果）：\n",
        Lang::En => {
            "Delegated to the child sessions below (the receipt is immediate; nothing is awaited here):\n"
        }
    });
    for task in tasks {
        match host.spawn(parent, &task).await {
            Ok(spawned) => {
                let (state, words) = match (spawned.queued, lang) {
                    (false, Lang::Zh) => ("running", "已起跑"),
                    (false, Lang::En) => ("running", "started"),
                    (true, Lang::Zh) => ("queued", "等 run 名额，稍后自动起跑"),
                    (true, Lang::En) => {
                        ("queued", "waiting for a run slot; it will start on its own")
                    }
                };
                out.push_str(&format!(
                    "- `{}` → 会话 `{}`（{}）\n",
                    task.id, spawned.session, words
                ));
                rows.push(ChildRecord {
                    task_id: task.id,
                    session: Some(spawned.session),
                    state: state.to_string(),
                    created_at: ledger::now_iso(),
                    harvested: false,
                    notified: false,
                });
            }
            Err(msg) => {
                out.push_str(&format!("- `{}` → 没派成：{}\n", task.id, msg));
                rows.push(ChildRecord {
                    task_id: task.id,
                    session: None,
                    state: "not_started".to_string(),
                    created_at: ledger::now_iso(),
                    harvested: false,
                    notified: false,
                });
            }
        }
    }
    ledger::write(&dir, parent, &rows);
    // 名额若正好空着就顺手起跑；空不出来就等下一次 run 收尾再拉。
    host.drain().await;
    out.push_str(match lang {
        Lang::Zh => {
            "\n子会话各自在自己的 run 里跑，结论不在这里返回：要收结果用 `collect_result`\
             （按 task_ids 或 session_ids）。现在收只会得到「还在跑」。"
        }
        Lang::En => {
            "\nEach child runs in its own run; results are not returned here. Use `collect_result` \
             (by task_ids or session_ids) to collect them; collecting now only reports \"still running\"."
        }
    });
    out
}
