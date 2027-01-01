//! 四个工具：`spawn_agent` / `wait_agent` / `send_input` / `close_agent`。
//!
//! 动词照业界惯例，一个动作一件工具：参数形状、返回形状、花的时间都不一样，合并成
//! 一件会让同一个工具同时带着「立刻返回」和「阻塞到超时」两种延迟，模型反而选不准。
//!
//! 这四个都**不发内核单据**（`ToolResult::delegate`）：父在本轮里等，本轮不结束。

use std::sync::Weak;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};
use serde_json::{Value, json};

use crate::handle::AgentHandle;
use crate::host::{AgentDone, AgentHost};
use crate::report;
use crate::roster::Roster;

/// 一次最多起几条子会话：再多就该拆调用，或该由人编排。
const MAX_TASKS: usize = 8;
/// `wait_agent` 的下限：比这更短没有等待的意义，只会白烧一次往返。
const MIN_WAIT_MS: u64 = 1_000;
/// `wait_agent` 的上限：再长就把父轮次钉在一件看不见进展的事上。
const MAX_WAIT_MS: u64 = 600_000;
/// 每片等多久：包按小片调宿主，好在中途看取消、掐到点（不是给模型的参数）。
const WAIT_SLICE: Duration = Duration::from_millis(250);

const SPAWN_DESC_ZH: &str = "起子会话，**拿到句柄就返回**——它们各自跑在自己那一轮里，结论不在这里出现。\n\n一次传多个任务就是一次并行铺开（数组，不是多次调用）。每个任务给一个稳定 id 与自足的 prompt；fork_turns > 0 表示让它继承我最近这么多轮上下文，背景就不必重讲。\n\n要结论用 `wait_agent`（必须给 `timeout_ms`）：等齐的那次回执里就是全部结论，我在同一轮里一次看到。";
const SPAWN_DESC_EN: &str = "Start child sessions and **return as soon as I have their handles** — each runs its own turn, and results do not appear here.\n\nSeveral tasks in one call fan out in parallel (an array, not repeated calls). Give every task a stable id and a self-contained prompt; fork_turns > 0 means it inherits my last N turns, so the background need not be restated.\n\nTo get results use `wait_agent` (with `timeout_ms`): the reply that comes back settled carries every conclusion, all in this same turn.";

const WAIT_DESC_ZH: &str = "**在本轮里等**这批子会话：齐了就一次性拿到全部结论，没齐就如实说还差什么。\n\n必须给 `timeout_ms`：等到这个点还没齐就带着此刻的现场回来，不是失败，再等一次即可。不给 handles 就是等我在册的全部；给了就只等这几条。\n\n哪条停在问题上（它问了问题、要授权）会单独点出来——那种不会自己往下走，要用 `send_input` 回它。";
const WAIT_DESC_EN: &str = "**Wait inside this turn** for these child sessions: when they all settle I get every conclusion at once; if not, I get an honest snapshot of what is still missing.\n\n`timeout_ms` is required: at that deadline it returns the current state — not a failure, just wait again. Omit handles to wait for everything on my roster; pass them to wait for just those.\n\nAny child stuck on a question (it asked something, or needs approval) is called out separately — those will not move on their own, so answer them with `send_input`.";

const SEND_DESC_ZH: &str = "给一条已起的子会话递话：回答它卡着的问题、追加指令、纠偏。\n\n已经收掉的句柄递不进去（会明确报错）。递完接着 `wait_agent` 等它。";
const SEND_DESC_EN: &str = "Send a message to a child session that already exists: answer what it is stuck on, add instructions, correct it.\n\nA closed handle rejects input (you get a clear error). After sending, `wait_agent` for it again.";

const CLOSE_DESC_ZH: &str = "收掉子会话，释放它占的资源。\n\n等不下去、或者结论已经用完了就收掉——**父这一轮不能被一条挂死的子会话钉住**。给 `handles` 收这几条，`all: true` 收在册的全部。";
const CLOSE_DESC_EN: &str = "Close child sessions and release what they hold.\n\nClose them when waiting is pointless or their results are already used — **this turn must not be pinned by one stuck child**. Pass `handles` to close those, or `all: true` to close everything on the roster.";

fn pick(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// 四个工具的定义：上下文统计与真正装配的工具面必须同一份（一个字符都不差）。
pub fn specs(lang: Lang) -> Vec<ratom::ToolSpec> {
    vec![
        spawn_spec(lang),
        wait_spec(lang),
        send_spec(lang),
        close_spec(lang),
    ]
}

pub fn spawn_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "spawn_agent".to_string(),
        description: pick(lang, SPAWN_DESC_ZH, SPAWN_DESC_EN).to_string(),
        parameters: spawn_params(lang),
    }
}

pub fn wait_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "wait_agent".to_string(),
        description: pick(lang, WAIT_DESC_ZH, WAIT_DESC_EN).to_string(),
        parameters: wait_params(lang),
    }
}

pub fn send_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "send_input".to_string(),
        description: pick(lang, SEND_DESC_ZH, SEND_DESC_EN).to_string(),
        parameters: send_params(lang),
    }
}

pub fn close_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "close_agent".to_string(),
        description: pick(lang, CLOSE_DESC_ZH, CLOSE_DESC_EN).to_string(),
        parameters: close_params(lang),
    }
}

fn spawn_params(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "tasks": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_TASKS,
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": pick(lang, "子任务标识，回执里用它指代这条子会话", "stable id for this piece of work; the reply refers to the child by it")},
                        "prompt": {"type": "string", "description": pick(lang, "自足的任务描述（fork_turns 为 0 时子会话看不到本会话上下文）", "self-contained task description (with fork_turns 0 the child cannot see this conversation)")},
                        "preset": {"type": "string", "description": pick(lang, "工具集预设名，宿主可忽略", "tool-set preset name; the host may ignore it")},
                        "budget": {"type": "integer", "minimum": 1, "description": pick(lang, "轮数预算上限，宿主可忽略", "turn budget ceiling; the host may ignore it")}
                    },
                    "required": ["id", "prompt"]
                }
            },
            "fork_turns": {
                "type": "integer",
                "minimum": 0,
                "description": pick(lang, "让子会话继承我最近 N 轮上下文；0 或不给就是不继承（要求宿主不支持时按 0 处理）", "have the child inherit my last N turns; 0 or omitted means fresh (a host that cannot fork treats it as 0)")
            }
        },
        "required": ["tasks"]
    })
}

fn wait_params(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "timeout_ms": {
                "type": "integer",
                "minimum": MIN_WAIT_MS,
                "maximum": MAX_WAIT_MS,
                "description": pick(lang, "最多等到几点（毫秒）：到点没齐就带着此刻现场回来", "wait at most this long in milliseconds; at the deadline it returns the current state")
            },
            "handles": {
                "type": "array",
                "items": {"type": "string"},
                "description": pick(lang, "只等这几条；不给就等我在册的全部", "wait only for these; omit to wait for everything on my roster")
            }
        },
        "required": ["timeout_ms"]
    })
}

fn send_params(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "handle": {"type": "string", "description": pick(lang, "要递给哪条子会话", "which child session to talk to")},
            "input": {"type": "string", "description": pick(lang, "要说的话：回答它的问题、追加指令、纠偏", "what to say: an answer to its question, extra instructions, a correction")}
        },
        "required": ["handle", "input"]
    })
}

fn close_params(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "handles": {
                "type": "array",
                "items": {"type": "string"},
                "description": pick(lang, "要收掉的句柄", "handles to close")
            },
            "all": {
                "type": "boolean",
                "description": pick(lang, "收掉在册的全部", "close everything on the roster")
            }
        }
    })
}

/// 把四个工具装到一条会话上（只在该会话允许派活时调）。
///
/// 同一宿主只装本包或 `ratom-dispatchers` 之一：两套编排的终局语义与名额模型互斥，
/// 运行期不能切。
pub fn install(
    agent: ratom::Agent,
    host: Weak<dyn AgentHost>,
    parent: impl Into<String>,
) -> ratom::Agent {
    let parent = parent.into();
    let roster = Roster::new();
    agent
        .tool(SpawnTool::new(host.clone(), parent, roster.clone()))
        .tool(WaitTool::new(host.clone(), roster.clone()))
        .tool(SendTool::new(host.clone()))
        .tool(CloseTool::new(host, roster))
}

/// 参数校验失败：带上人话引导，作为工具错误回给模型（与内核同一套形状）。
#[derive(Debug)]
struct ArgsError(String);

impl From<ArgsError> for BoxError {
    fn from(e: ArgsError) -> Self {
        Box::new(std::io::Error::other(e.0))
    }
}

// ---------------------------------------------------------------- spawn_agent

/// 起子会话。
pub struct SpawnTool {
    host: Weak<dyn AgentHost>,
    /// 这条工具实例属于哪条会话（父会话 id），交给宿主建子会话时用。
    parent: String,
    roster: Roster,
}

impl SpawnTool {
    pub fn new(host: Weak<dyn AgentHost>, parent: impl Into<String>, roster: Roster) -> Self {
        Self {
            host,
            parent: parent.into(),
            roster,
        }
    }
}

#[async_trait]
impl Tool for SpawnTool {
    fn name(&self) -> &str {
        "spawn_agent"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, SPAWN_DESC_ZH, SPAWN_DESC_EN)
    }

    fn parameters(&self, lang: Lang) -> Value {
        spawn_params(lang)
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let (tasks, fork_turns) = parse_spawn(args, lang)?;
        let lang = cx.lang();
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(match lang {
                Lang::Zh => "宿主已经释放，起不了子会话。把手上的事做完，或者把任务写下来。".to_string(),
                Lang::En => "The host is gone, so no child session can start. Finish what I have, or write the task down.".to_string(),
            }));
        };

        let mut rows = Vec::with_capacity(tasks.len());
        let mut failures = Vec::new();
        for task in tasks {
            match host.spawn(&self.parent, &task, fork_turns).await {
                Ok(handle) => {
                    self.roster.remember(handle.clone());
                    rows.push((task.id.clone(), handle));
                }
                Err(why) => failures.push(format!("`{}`：{why}", task.id)),
            }
        }

        // 一条都没起来就不是「派出去了」：如实当错误回给模型，别让它以为在等。
        if rows.is_empty() {
            return Err(Box::new(std::io::Error::other(match lang {
                Lang::Zh => format!("一条子会话都没起来：{}", failures.join("；")),
                Lang::En => format!("No child session started: {}", failures.join("; ")),
            })));
        }

        let mut text = report::spawned(lang, &rows, fork_turns);
        if !failures.is_empty() {
            text.push('\n');
            text.push_str(match lang {
                Lang::Zh => "这几条没起来：",
                Lang::En => "These did not start:",
            });
            text.push_str(&failures.join(match lang {
                Lang::Zh => "；",
                Lang::En => "; ",
            }));
        }
        Ok(ToolResult::text(text))
    }
}

fn parse_spawn(args: Value, lang: Lang) -> Result<(Vec<ratom::DelegatedTask>, u32), ArgsError> {
    let Some(arr) = args.get("tasks").and_then(Value::as_array) else {
        return Err(ArgsError(match lang {
            Lang::Zh => "tasks 必须是一个非空数组：每条至少给 id 与 prompt。".to_string(),
            Lang::En => "tasks must be a non-empty array; every item needs at least id and prompt."
                .to_string(),
        }));
    };
    if arr.is_empty() {
        return Err(ArgsError(match lang {
            Lang::Zh => "tasks 是空的：至少派一条。".to_string(),
            Lang::En => "tasks is empty: delegate at least one.".to_string(),
        }));
    }
    if arr.len() > MAX_TASKS {
        let n = arr.len();
        return Err(ArgsError(match lang {
            Lang::Zh => format!(
                "一次最多起 {MAX_TASKS} 条子会话，这次给了 {n} 条——拆成两次调用，或交给子会话再分。"
            ),
            Lang::En => format!(
                "At most {MAX_TASKS} child sessions per call; this one carried {n} — split it, or let a child fan out further."
            ),
        }));
    }
    let fork_turns = args
        .get("fork_turns")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;

    let mut tasks = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("t{}", i + 1));
        let prompt = item
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArgsError(match lang {
                    Lang::Zh => format!("第 {} 条任务（`{id}`）没有 prompt。", i + 1),
                    Lang::En => format!("Task {} (`{id}`) has no prompt.", i + 1),
                })
            })?;
        let preset = item
            .get("preset")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // schema 下限是 1：0 当「没给」，不把它当成「一轮也不许跑」。
        let budget = item
            .get("budget")
            .and_then(Value::as_u64)
            .filter(|b| *b > 0);
        tasks.push(ratom::DelegatedTask {
            id,
            prompt: prompt.to_string(),
            preset,
            budget,
        });
    }
    Ok((tasks, fork_turns))
}

// ---------------------------------------------------------------- wait_agent

/// 在本轮里等一批子会话。
pub struct WaitTool {
    host: Weak<dyn AgentHost>,
    roster: Roster,
}

impl WaitTool {
    pub fn new(host: Weak<dyn AgentHost>, roster: Roster) -> Self {
        Self { host, roster }
    }
}

#[async_trait]
impl Tool for WaitTool {
    fn name(&self) -> &str {
        "wait_agent"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, WAIT_DESC_ZH, WAIT_DESC_EN)
    }

    fn parameters(&self, lang: Lang) -> Value {
        wait_params(lang)
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let (timeout, handles) = parse_wait(args, &self.roster, lang)?;
        if handles.is_empty() {
            return Ok(ToolResult::text(report::roster_is_empty(lang)));
        }
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(match lang {
                Lang::Zh => "宿主已经释放，等不到了。".to_string(),
                Lang::En => "The host is gone, so there is nothing to wait for.".to_string(),
            }));
        };

        let deadline = Instant::now() + timeout;
        let mut last: Vec<AgentDone> = Vec::new();
        let mut timed_out = false;
        loop {
            if cx.is_cancelled() {
                return Ok(ToolResult::text(match lang {
                    Lang::Zh => "这一轮被取消了，子会话的结果我没等到。".to_string(),
                    Lang::En => "This turn was cancelled, so I never received the child results."
                        .to_string(),
                }));
            }
            let now = Instant::now();
            if now >= deadline {
                timed_out = true;
                break;
            }
            let slice = (deadline - now).min(WAIT_SLICE);
            last = host.wait(&handles, slice).await.map_err(|why| {
                std::io::Error::other(match lang {
                    Lang::Zh => format!("等子会话时宿主出错：{why}"),
                    Lang::En => format!("The host failed while waiting: {why}"),
                })
            })?;
            // 齐了、或者有人要我问话——这两种都该立刻把回执交回去。
            let settled = last.iter().all(|d| d.status.is_settled());
            let asking = last.iter().any(|d| d.status.needs_me());
            if settled || asking {
                break;
            }
        }

        if last.is_empty() {
            // 宿主没给快照：按「还在跑」如实回，不要编结论。
            last = handles
                .iter()
                .map(|h| AgentDone::new(h.clone(), crate::host::WorkerStatus::Running))
                .collect();
        }
        Ok(ToolResult::text(report::waited(
            lang,
            &last,
            timeout.as_millis() as u64,
            timed_out,
        )))
    }
}

fn parse_wait(
    args: Value,
    roster: &Roster,
    lang: Lang,
) -> Result<(Duration, Vec<AgentHandle>), ArgsError> {
    let Some(ms) = args.get("timeout_ms").and_then(Value::as_u64) else {
        return Err(ArgsError(match lang {
            Lang::Zh => format!(
                "wait_agent 必须给 timeout_ms（{MIN_WAIT_MS}–{MAX_WAIT_MS} 毫秒）：等，但一定有个点。"
            ),
            Lang::En => format!(
                "wait_agent requires timeout_ms ({MIN_WAIT_MS}–{MAX_WAIT_MS} ms): wait, but always with a deadline."
            ),
        }));
    };
    if !(MIN_WAIT_MS..=MAX_WAIT_MS).contains(&ms) {
        return Err(ArgsError(match lang {
            Lang::Zh => {
                format!("timeout_ms 给的是 {ms}，超出 {MIN_WAIT_MS}–{MAX_WAIT_MS} 毫秒的范围。")
            }
            Lang::En => {
                format!("timeout_ms was {ms}, outside the {MIN_WAIT_MS}–{MAX_WAIT_MS} ms range.")
            }
        }));
    }
    let handles = match args.get("handles").and_then(Value::as_array) {
        Some(arr) if !arr.is_empty() => {
            let mut list: Vec<AgentHandle> = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(ArgsError(match lang {
                        Lang::Zh => "handles 里有一项不是字符串。".to_string(),
                        Lang::En => "One entry in handles is not a non-empty string.".to_string(),
                    }));
                };
                let handle = AgentHandle::new(id);
                if !list.contains(&handle) {
                    list.push(handle);
                }
            }
            list
        }
        _ => roster.snapshot(),
    };
    Ok((Duration::from_millis(ms), handles))
}

// ---------------------------------------------------------------- send_input

/// 给一条已起的子会话递话。
pub struct SendTool {
    host: Weak<dyn AgentHost>,
}

impl SendTool {
    pub fn new(host: Weak<dyn AgentHost>) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Tool for SendTool {
    fn name(&self) -> &str {
        "send_input"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, SEND_DESC_ZH, SEND_DESC_EN)
    }

    fn parameters(&self, lang: Lang) -> Value {
        send_params(lang)
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let handle =
            args.get("handle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ArgsError(match lang {
                        Lang::Zh => "send_input 必须给 handle：递给哪条子会话。".to_string(),
                        Lang::En => "send_input requires handle: which child session to talk to."
                            .to_string(),
                    })
                })?;
        let input = args
            .get("input")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ArgsError(match lang {
                    Lang::Zh => "send_input 必须给非空的 input：要说什么。".to_string(),
                    Lang::En => "send_input requires a non-empty input: what to say.".to_string(),
                })
            })?;
        let handle = AgentHandle::new(handle);
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(match lang {
                Lang::Zh => "宿主已经释放，话递不进去。".to_string(),
                Lang::En => "The host is gone, so the message could not be delivered.".to_string(),
            }));
        };
        host.send(&handle, input).await.map_err(|why| {
            std::io::Error::other(match lang {
                Lang::Zh => format!("递给 `{handle}` 失败：{why}"),
                Lang::En => format!("Delivering to `{handle}` failed: {why}"),
            })
        })?;
        Ok(ToolResult::text(report::sent(lang, &handle)))
    }
}

// ---------------------------------------------------------------- close_agent

/// 收掉子会话。
pub struct CloseTool {
    host: Weak<dyn AgentHost>,
    roster: Roster,
}

impl CloseTool {
    pub fn new(host: Weak<dyn AgentHost>, roster: Roster) -> Self {
        Self { host, roster }
    }
}

#[async_trait]
impl Tool for CloseTool {
    fn name(&self) -> &str {
        "close_agent"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, CLOSE_DESC_ZH, CLOSE_DESC_EN)
    }

    fn parameters(&self, lang: Lang) -> Value {
        close_params(lang)
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
        let mut targets: Vec<AgentHandle> = match args.get("handles").and_then(Value::as_array) {
            Some(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(AgentHandle::new)
                .collect(),
            None => Vec::new(),
        };
        if all {
            for handle in self.roster.snapshot() {
                if !targets.contains(&handle) {
                    targets.push(handle);
                }
            }
        }
        let lang = cx.lang();
        if targets.is_empty() {
            return Ok(ToolResult::text(report::closed(lang, &[], &[])));
        }
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(report::closed(lang, &[], &[])));
        };

        let mut closed = Vec::with_capacity(targets.len());
        let mut failures = Vec::new();
        for handle in targets {
            match host.close(&handle).await {
                Ok(()) => {
                    self.roster.forget(&handle);
                    closed.push(handle);
                }
                Err(why) => failures.push((handle, why)),
            }
        }
        Ok(ToolResult::text(report::closed(lang, &closed, &failures)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_match_the_installed_tools() {
        let specs = specs(Lang::Zh);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["spawn_agent", "wait_agent", "send_input", "close_agent"]
        );
        for spec in &specs {
            assert!(!spec.description.is_empty());
            assert!(spec.parameters.get("properties").is_some());
        }
    }

    #[test]
    fn parse_spawn_rejects_empty_and_over_limit() {
        assert!(parse_spawn(json!({"tasks": []}), Lang::Zh).is_err());
        assert!(parse_spawn(json!({}), Lang::Zh).is_err());
        let many: Vec<Value> = (0..=MAX_TASKS)
            .map(|i| json!({"id": format!("t{i}"), "prompt": "x"}))
            .collect();
        let err = parse_spawn(json!({"tasks": many}), Lang::Zh).unwrap_err();
        assert!(err.0.contains("最多"), "{}", err.0);
        // 英文会话拿到英文提示，不是中文。
        let en = parse_spawn(json!({"tasks": many}), Lang::En).unwrap_err();
        assert!(en.0.contains("At most"), "{}", en.0);
    }

    #[test]
    fn parse_spawn_fills_defaults_and_reads_fork_turns() {
        let (tasks, fork) = parse_spawn(
            json!({
                "tasks": [{"prompt": "干这件事"}, {"id": " b ", "prompt": "再干一件", "budget": 3}],
                "fork_turns": 2
            }),
            Lang::Zh,
        )
        .unwrap();
        assert_eq!(fork, 2);
        assert_eq!(tasks[0].id, "t1");
        assert_eq!(tasks[0].prompt, "干这件事");
        assert_eq!(tasks[1].id, "b");
        assert_eq!(tasks[1].budget, Some(3));
        // budget 0 当「没给」：不把一条子会话按 0 轮预算掐死。
        let (zero, _) =
            parse_spawn(json!({"tasks": [{"prompt": "x", "budget": 0}]}), Lang::Zh).unwrap();
        assert_eq!(zero[0].budget, None);
    }

    #[test]
    fn parse_spawn_requires_prompt() {
        let err = parse_spawn(json!({"tasks": [{"id": "a"}]}), Lang::Zh).unwrap_err();
        assert!(err.0.contains("prompt"), "{}", err.0);
    }

    #[test]
    fn parse_wait_requires_timeout_in_range() {
        let roster = Roster::new();
        roster.remember(AgentHandle::new("h1"));
        assert!(parse_wait(json!({}), &roster, Lang::Zh).is_err());
        assert!(parse_wait(json!({"timeout_ms": 10}), &roster, Lang::Zh).is_err());
        assert!(parse_wait(json!({"timeout_ms": MAX_WAIT_MS + 1}), &roster, Lang::Zh).is_err());
        let (timeout, handles) =
            parse_wait(json!({"timeout_ms": 5000}), &roster, Lang::Zh).unwrap();
        assert_eq!(timeout, Duration::from_millis(5000));
        assert_eq!(handles, vec![AgentHandle::new("h1")]);
    }

    #[test]
    fn parse_wait_uses_explicit_handles_when_given() {
        let roster = Roster::new();
        roster.remember(AgentHandle::new("h1"));
        let (_, handles) = parse_wait(
            json!({"timeout_ms": 2000, "handles": ["h2", "h2", " h3 "]}),
            &roster,
            Lang::Zh,
        )
        .unwrap();
        assert_eq!(
            handles,
            vec![AgentHandle::new("h2"), AgentHandle::new("h3")]
        );
    }
}
