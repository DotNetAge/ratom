//! 两条宿主工具：`subagent`（派单即回执）与 `collect_result`（事后收割）。
//!
//! 它们**不是**内核的「交单即结束本轮」那条路：内核那条把委派当成单据，本轮因此停下；
//! 这里把任务交给宿主、拿到子会话 id 就返回，父会话这一轮继续跑。

use std::sync::Weak;

use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};
use serde_json::{Value, json};

use crate::host::{DispatchHost, HarvestRequest};

/// 一次最多携带的子任务数：再多就说明该拆调用，或该由人编排。
const MAX_TASKS: usize = 8;

const SUBAGENT_DESC_ZH: &str = "把一件可独立完成的工作派给一条新的子会话，**拿到它的会话 id 就返回**，本轮照常往下跑。\n\n一次调用传多个任务就是一次派多路（数组，不是多次调用）。每个任务给一个稳定 id 与自足的 prompt（子会话看不到本会话上下文），preset 与 budget 只是建议。\n\n派出去的子会话在自己的 run 里跑，结论**不在这里返回**：等它们都跑完，它们的结论会自己出现在我的上下文里；只有要全文、要它挂着的那个问题、或者想再取一次时才用 `collect_result`，按 task_ids 或 session_ids。";
const SUBAGENT_DESC_EN: &str = "Hand one self-contained piece of work to a new child session and return as soon as you have its session id — this turn keeps going.\n\nPass several tasks in one call to fan out (an array, not repeated calls). Give every task a stable id and a self-contained prompt (the child cannot see this conversation); preset and budget are only hints.\n\nThe child runs in its own run; its result is **not** returned here. Once they all finish, their conclusions show up in my own context; use `collect_result` (by task_ids or session_ids) only to get the full text, the question a child is stuck on, or a fresh copy.";

fn subagent_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Zh => SUBAGENT_DESC_ZH,
        Lang::En => SUBAGENT_DESC_EN,
    }
}

fn subagent_params(lang: Lang) -> Value {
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
                        "id": {"type": "string", "description": match lang { Lang::Zh => "子任务标识，宿主用它命名子会话", Lang::En => "stable id for this piece of work; the host names the child session after it" }},
                        "prompt": {"type": "string", "description": match lang { Lang::Zh => "自足的任务描述，子会话看不到本会话上下文", Lang::En => "self-contained task description; the child cannot see this conversation" }},
                        "preset": {"type": "string", "description": match lang { Lang::Zh => "工具集预设名，宿主可忽略", Lang::En => "tool-set preset name; the host may ignore it" }},
                        "budget": {"type": "integer", "minimum": 1, "description": match lang { Lang::Zh => "轮数预算上限，宿主可忽略", Lang::En => "turn budget ceiling; the host may ignore it" }}
                    },
                    "required": ["id", "prompt"]
                }
            }
        },
        "required": ["tasks"]
    })
}

/// `subagent` 的工具定义：上下文统计与真正装配的工具面必须同一份（一个字符都不差）。
pub fn subagent_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "subagent".to_string(),
        description: subagent_desc(lang).to_string(),
        parameters: subagent_params(lang),
    }
}

/// 把两条工具装到一个已经装好内核工具集的 `agent` 上。
///
/// 调用方只在「这条会话允许派活」时调它；同一宿主只装本包或 `ratom-workers` 之一
/// （两套编排的终局语义与名额模型互斥，运行期不能切）。
pub fn install(
    agent: ratom::Agent,
    host: Weak<dyn DispatchHost>,
    session: impl Into<String>,
) -> ratom::Agent {
    let session = session.into();
    agent
        .tool(CollectResultTool::new(host.clone(), session.clone()))
        .tool(SubagentTool::new(host, session))
}

/// 派活：`subagent`。
pub struct SubagentTool {
    host: Weak<dyn DispatchHost>,
    /// 这条工具实例属于哪条会话（父会话 id）。
    session: String,
}

impl SubagentTool {
    pub fn new(host: Weak<dyn DispatchHost>, session: impl Into<String>) -> Self {
        Self {
            host,
            session: session.into(),
        }
    }
}

#[async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        "subagent"
    }

    fn description(&self, lang: Lang) -> &str {
        subagent_desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        subagent_params(lang)
    }

    /// 派活只建会话：与同批其它工具没有共享资源，可以并行。
    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let tasks = parse_tasks(args)?;
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(match lang {
                Lang::Zh => "宿主已经释放，派不了活。把手上的事做完，或者把任务写下来。",
                Lang::En => {
                    "The host is gone, so nothing can be delegated. Finish what I have, or write the task down."
                }
            }));
        };
        Ok(ToolResult::text(
            crate::dispatch::dispatch(host.as_ref(), &self.session, tasks, lang).await,
        ))
    }
}

/// 参数校验失败：带上人话引导，作为工具错误回给模型（与内核同一套形状）。
#[derive(Debug)]
struct TaskArgsError(String);

impl From<TaskArgsError> for BoxError {
    fn from(e: TaskArgsError) -> Self {
        Box::new(std::io::Error::other(e.0))
    }
}

fn parse_tasks(args: Value) -> Result<Vec<ratom::DelegatedTask>, TaskArgsError> {
    let Some(arr) = args.get("tasks").and_then(Value::as_array) else {
        return Err(TaskArgsError(
            "`tasks` 必须是数组，每项形如 {id, prompt, preset?, budget?}".to_string(),
        ));
    };
    if arr.is_empty() {
        return Err(TaskArgsError(
            "`tasks` 是空的：至少派 1 个任务，一次最多 8 个".to_string(),
        ));
    }
    if arr.len() > MAX_TASKS {
        return Err(TaskArgsError(format!(
            "`tasks` 有 {} 个：一次最多派 {MAX_TASKS} 个，拆成多次调用",
            arr.len()
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let prompt = item
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                TaskArgsError(format!(
                    "`tasks[{i}].prompt` 不能空：子会话看不到本会话上下文，任务描述必须自足"
                ))
            })?;
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("t{}", i + 1));
        out.push(ratom::DelegatedTask {
            id,
            prompt: prompt.to_string(),
            preset: item
                .get("preset")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            budget: item.get("budget").and_then(Value::as_u64),
        });
    }
    Ok(out)
}

const COLLECT_DESC_ZH: &str = "把已经派出去的子会话结果取回来（事后收割，不重跑）。\n\n\
                 子会话全部跑完时，它们的结论摘要会自己回到我的上下文里，所以这不是必经的一步：\
                 要长结论的全文、要它挂着的那个问题、要看还没落定的进度、或者想再取一次时才用。\
                 调用即回执，不会阻塞：还在跑的子会话如实回报「还在跑」，稍后再收一次即可。\
                 不传参数表示「把所有我派过、还没收过的子会话都收一遍」；也可以按\
                 `task_ids`（派活时给的任务号）或 `session_ids`（子会话 id）挑。\n\n\
                 子会话停在等我回话时，这里会回报它的问题；怎么代它回答由宿主决定（照宿主\
                 自己给的会话操作来），回答之后再收一次就能拿到结果。";

const COLLECT_DESC_EN: &str = "Harvest results from sessions I already delegated to (no re-run).\n\n\
                 When every child has finished, their conclusions come back into my own context \
                 on their own, so this is not a mandatory step: use it for the full text of a long \
                 conclusion, for the question a child is stuck on, to check progress that has not \
                 settled, or to fetch a fresh copy. The call returns a receipt immediately and \
                 never blocks: a child that is still running is reported as such — collect again \
                 later. With no arguments it harvests every child of this session not yet \
                 collected; otherwise pick by `task_ids` (the id I gave when delegating) or \
                 `session_ids`.\n\n\
                 When a child is waiting for an answer, its question shows up here; how to answer \
                 on its behalf is the host's business (follow the session operations the host \
                 provides), then collect again to get the result.";

fn collect_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Zh => COLLECT_DESC_ZH,
        Lang::En => COLLECT_DESC_EN,
    }
}

/// `collect_result` 的工具定义。描述与参数都不依赖实例，所以上下文统计也能用同一份。
pub fn collect_result_spec(lang: Lang) -> ratom::ToolSpec {
    ratom::ToolSpec {
        name: "collect_result".to_string(),
        description: collect_desc(lang).to_string(),
        parameters: collect_params(lang),
    }
}

fn collect_params(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "task_ids": {
                "type": "array", "items": {"type": "string"},
                "description": match lang { Lang::Zh => "派活时给的任务号；不传表示全部未收割的子会话", Lang::En => "task ids I used when delegating; omit for every unharvested child" }
            },
            "session_ids": {
                "type": "array", "items": {"type": "string"},
                "description": match lang { Lang::Zh => "子会话 id（宿主列会话时能看到父会话指向）", Lang::En => "child session ids (the host lists the parent pointer on them)" }
            },
            "wait": {
                "type": "boolean",
                "description": match lang { Lang::Zh => "true 表示等到落定再回（最长由宿主 timeout 限定）；缺省 false 只回执", Lang::En => "true waits until settled (bounded by the host timeout); default false returns a receipt only" }
            }
        }
    })
}

/// 收割子会话结果：`collect_result`。
///
/// 这条工具是**兜底入口**：子会话全部落定时，看护已经把结论摘要写进父会话历史。
/// 它补四件自述补不了的事——要看还没落定的进度、要长结论的全文、要它挂着的那个问题、
/// 或者想换一组 id 再取一次。**调用即回执，不阻塞**（`wait` 是显式选项，且有上限）。
pub struct CollectResultTool {
    host: Weak<dyn DispatchHost>,
    /// 这条工具实例属于哪条会话：一个工厂只服务一条会话，于是这里可以直接写死。
    session: String,
}

impl CollectResultTool {
    pub fn new(host: Weak<dyn DispatchHost>, session: impl Into<String>) -> Self {
        Self {
            host,
            session: session.into(),
        }
    }
}

#[async_trait]
impl Tool for CollectResultTool {
    fn name(&self) -> &str {
        "collect_result"
    }

    fn description(&self, lang: Lang) -> &str {
        collect_desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        collect_params(lang)
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let Some(host) = self.host.upgrade() else {
            return Ok(ToolResult::text(match lang {
                Lang::Zh => "宿主已经释放，收不到子会话结果了。把已知结论写下来继续。",
                Lang::En => {
                    "The host is gone, so no child results can be collected. Write down what I already know and carry on."
                }
            }));
        };
        let req = HarvestRequest {
            task_ids: string_list(&args, "task_ids"),
            session_ids: string_list(&args, "session_ids"),
            wait: args.get("wait").and_then(Value::as_bool).unwrap_or(false),
        };
        Ok(ToolResult::text(
            crate::harvest::harvest(host.as_ref(), &self.session, req, lang).await,
        ))
    }
}

fn string_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_matches_the_installed_tool() {
        // 上下文统计与真正装上去的工具面必须同一份。
        let spec = subagent_spec(Lang::Zh);
        assert_eq!(spec.name, "subagent");
        assert_eq!(spec.description, subagent_desc(Lang::Zh));
        assert_eq!(spec.parameters, subagent_params(Lang::Zh));
    }

    #[test]
    fn both_specs_are_bilingual_and_static() {
        // 两件工具的描述与参数都不依赖实例，上下文统计拿同一份，不许少算一件。
        let zh: Vec<String> = crate::specs(Lang::Zh).into_iter().map(|s| s.name).collect();
        assert_eq!(zh, vec!["subagent", "collect_result"]);
        assert_eq!(collect_result_spec(Lang::Zh).name, "collect_result");
        assert_ne!(
            collect_desc(Lang::Zh),
            collect_desc(Lang::En),
            "两种语言不能是同一份文案"
        );
        assert_eq!(
            collect_result_spec(Lang::Zh).parameters,
            collect_params(Lang::Zh)
        );
    }

    #[test]
    fn parse_tasks_rejects_empty_and_over_limit() {
        assert!(parse_tasks(json!({})).is_err(), "缺 tasks 要报错");
        assert!(parse_tasks(json!({"tasks": []})).is_err(), "空数组要报错");
        let many: Vec<Value> = (0..=MAX_TASKS)
            .map(|i| json!({"id": format!("t{i}"), "prompt": "p"}))
            .collect();
        let err = parse_tasks(json!({"tasks": many})).unwrap_err();
        assert!(err.0.contains("一次最多派"), "{}", err.0);
    }

    #[test]
    fn parse_tasks_fills_defaults() {
        let got = parse_tasks(json!({"tasks": [{"prompt": "  只给 prompt  "}]})).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "t1", "没给 id 时按序号补");
        assert_eq!(got[0].prompt, "只给 prompt", "两端空白要去掉");
        assert!(got[0].preset.is_none());
        assert!(got[0].budget.is_none());
    }
}
