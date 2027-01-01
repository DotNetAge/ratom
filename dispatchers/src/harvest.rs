//! `collect_result` 的实现：按账本取子会话的**盘上事实**，不重跑、不阻塞。
//!
//! 子会话全部落定时，看护已经把「哪几条跑完了 + 各自的结论摘要」写进父会话历史
//! （[`crate::watch`]），所以这条工具是**兜底入口**，不是必经之路。它补四件自述补不了的事：
//!
//! 1. 子会话还没落定（等着看进度）：如实说「还在跑」，绝不为一条挂死的子会话拖住父会话；
//! 2. 摘要被掐断了（自述只带 [`crate::text::WATCH_ANSWER_CHARS`] 字）：要全文来这儿；
//! 3. 子会话停在「等用户回答」时，自述只能带那个问题，代答入口与之后的结果在这儿；
//! 4. 派完之后想**再取一次**（父会话压缩把那段刷掉了、或者只想收指定的几条）。
//!
//! 只管措辞与挑行：子会话的事实、怎么代答、怎么删，全是宿主自己的会话操作，
//! 本包不点任何宿主的接口名。

use std::time::Instant;

use ratom::Lang;

use crate::host::{DispatchHost, HarvestRequest};
use crate::ledger;
use crate::text::{state_label, trim_for_tool};

pub async fn harvest(
    host: &dyn DispatchHost,
    parent: &str,
    req: HarvestRequest,
    lang: Lang,
) -> String {
    let Some(dir) = host.ledger_dir(parent).await else {
        return match lang {
            Lang::Zh => "拿不到父会话，收割取消：这条会话可能已经不在了。".to_string(),
            Lang::En => {
                "The parent session is gone, so nothing was collected: it may no longer exist."
                    .to_string()
            }
        };
    };
    let mut rows = ledger::read(&dir, parent);
    if rows.is_empty() {
        return match lang {
            Lang::Zh => "这条会话还没派过子任务（`subagent` 派过才有东西可收）。".to_string(),
            Lang::En => {
                "This session never delegated anything (there is nothing to collect until `subagent` runs)."
                    .to_string()
            }
        };
    }

    let pick = |r: &ledger::ChildRecord| -> bool {
        if !req.task_ids.is_empty() && req.task_ids.iter().any(|t| t == &r.task_id) {
            return true;
        }
        if let (false, Some(sid)) = (req.session_ids.is_empty(), r.session.as_deref())
            && req.session_ids.iter().any(|s| s == sid)
        {
            return true;
        }
        req.task_ids.is_empty() && req.session_ids.is_empty() && !r.harvested
    };
    let picked: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| pick(r))
        .map(|(i, _)| i)
        .collect();
    if picked.is_empty() {
        return match lang {
            Lang::Zh => {
                "没有要收的子会话：都收过了。要重收就按 `task_ids` / `session_ids` 点名。"
                    .to_string()
            }
            Lang::En => {
                "Nothing to collect: everything was already collected. Name `task_ids` / `session_ids` to collect again."
                    .to_string()
            }
        };
    }

    // 只有显式 `wait` 才等：缺省「派发即回执」，一条挂死的子会话不许拖住父会话。
    if req.wait {
        let deadline = Instant::now() + host.wait_budget();
        loop {
            let mut running = false;
            for idx in &picked {
                if let Some(sid) = rows[*idx].session.clone()
                    && host.is_running(&sid).await
                {
                    running = true;
                }
            }
            if !running || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }

    let mut out = String::new();
    for idx in picked {
        let rec = rows[idx].clone();
        let Some(sid) = rec.session.clone() else {
            out.push_str(&match lang {
                Lang::Zh => format!(
                    "### 子任务 `{}` · 未启动\n启动阶段就失败了，没有子会话可收。换更小的一步重派。\n\n",
                    rec.task_id
                ),
                Lang::En => format!(
                    "### sub-task `{}` · never started\nIt failed at the launch step, so there is no child session to collect. Re-delegate a smaller step.\n\n",
                    rec.task_id
                ),
            });
            continue;
        };
        let Some(facts) = host.child_facts(&sid).await else {
            out.push_str(&match lang {
                Lang::Zh => format!(
                    "### 子任务 `{}` · `{sid}` · 找不到了\n子会话可能已经被删掉了。\n\n",
                    rec.task_id
                ),
                Lang::En => format!(
                    "### sub-task `{}` · `{sid}` · not found\nThe child session may have been deleted.\n\n",
                    rec.task_id
                ),
            });
            continue;
        };
        rows[idx].state = facts.state.clone();
        match facts.state.as_str() {
            "queued" => {
                out.push_str(&match lang {
                    Lang::Zh => format!(
                        "### 子任务 `{}` · `{sid}` · 还没起跑\n会话已经建了，在起跑队列里等 run 名额；等它跑完再收一次。\n\n",
                        rec.task_id
                    ),
                    Lang::En => format!(
                        "### sub-task `{}` · `{sid}` · not started yet\nThe session exists and waits in the launch queue for a run slot; collect again after it runs.\n\n",
                        rec.task_id
                    ),
                });
            }
            "running" => {
                out.push_str(&match lang {
                    Lang::Zh => format!(
                        "### 子任务 `{}` · `{sid}` · 还在跑\n还没落定（run `{}`）。等一下再收一次，或先干别的。\n\n",
                        rec.task_id,
                        facts.run_id.unwrap_or_default()
                    ),
                    Lang::En => format!(
                        "### sub-task `{}` · `{sid}` · still running\nNot settled yet (run `{}`). Collect again later, or go do something else.\n\n",
                        rec.task_id,
                        facts.run_id.unwrap_or_default()
                    ),
                });
            }
            _ => {
                rows[idx].harvested = true;
                let head = match lang {
                    Lang::Zh => "子任务",
                    Lang::En => "sub-task",
                };
                out.push_str(&format!(
                    "### {head} `{}` · `{sid}` · {}\n",
                    rec.task_id,
                    state_label(&facts, lang)
                ));
                if let Some(q) = facts.question {
                    out.push_str(&match lang {
                        Lang::Zh => format!(
                            "它停在等你回答，问题：{q}\n（代它回答按宿主给的会话操作来，回答完再收一次。）\n"
                        ),
                        Lang::En => format!(
                            "It is waiting for an answer; the question: {q}\n(Answer on its behalf through the session operations the host provides, then collect again.)\n"
                        ),
                    });
                }
                match facts.answer {
                    Some(text) if !text.trim().is_empty() => {
                        out.push_str(&trim_for_tool(&text, lang));
                        out.push('\n');
                    }
                    _ => {
                        out.push_str(match lang {
                            Lang::Zh => "（没有正文可收：它没有产出答案。）\n",
                            Lang::En => "(nothing to collect: it produced no answer.)\n",
                        });
                    }
                }
                if let Some(reason) = facts.reason {
                    out.push_str(&match lang {
                        Lang::Zh => format!("原因：{reason}\n"),
                        Lang::En => format!("Reason: {reason}\n"),
                    });
                }
                out.push('\n');
            }
        }
    }
    ledger::write(&dir, parent, &rows);
    out.trim_end().to_string()
}
