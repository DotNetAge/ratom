//! `subagent`：把「我要派活」上交成一份纯数据单据（只构造请求，不执行任何 Agent）。
//!
//! 工具永远以 `ToolResult::delegate(DelegateRequest::new(tasks))` 结束本轮，
//! `tool_call_id` 由内核回填，宿主据此调度与兑现。先后、并行度、join、重试都不在这里。

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::input::{DelegateRequest, DelegatedTask};
use crate::lang::{Lang, pick};
use crate::tool::{Tool, ToolResult};

use super::error;

/// 一次最多携带的子任务数：再多就说明该拆调用或该由宿主编排。
const MAX_TASKS: usize = 8;

const DESC_ZH: &str = "把一件可独立完成的工作派出去，本轮到此结束，宿主跑完后带结果重起一次。\n\n一次调用传多个任务即并行，任务是数组而不是多次调用：内核在本轮第一个交单就终止，同批后续调用不会执行。每个任务给一个稳定 id 与自足的 prompt（子会话看不到本会话的上下文），preset 与 budget 只是建议，宿主可以忽略。需要在拿到结果后继续推理的，宿主会把汇总结果作为本轮工具结果送回。";
const DESC_EN: &str = "Hand a self-contained piece of work to another session; this turn ends here and the host restarts with the result.\n\nPass several tasks in one call to run them in parallel — tasks is an array, not repeated calls: the kernel ends the turn at the first hand-off, so later calls in the same batch never execute. Give every task a stable id and a self-contained prompt (the child session cannot see this conversation); preset and budget are hints the host may ignore. When the result must feed further reasoning, the host sends the combined result back as this turn's tool result.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

/// `subagent` 工具：只上交请求，不执行任何 `Agent`。
pub struct SubagentTool;

impl SubagentTool {
    /// 创建 `subagent` 工具（无构造参数）。
    pub fn new() -> Self {
        Self
    }
}

impl Default for SubagentTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        "subagent"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, _lang: Lang) -> Value {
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
                            "id": {"type": "string", "description": "子任务标识，宿主用它命名子会话"},
                            "prompt": {"type": "string", "description": "自足的任务描述，子会话看不到本会话上下文"},
                            "preset": {"type": "string", "description": "工具集预设名，宿主可忽略"},
                            "budget": {"type": "integer", "minimum": 1, "description": "轮数或 token 预算上限，宿主可忽略"}
                        },
                        "required": ["id", "prompt"]
                    }
                }
            },
            "required": ["tasks"]
        })
    }

    /// 交单不做实事，与同批其它工具无共享资源，可以并行。
    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let tasks = parse_tasks(args).map_err(RatomToolError::into_box)?;
        Ok(ToolResult::delegate(DelegateRequest::new(tasks)))
    }
}

/// 参数校验失败：带上人话引导，作为工具错误回给模型。
struct RatomToolError(String);

impl RatomToolError {
    fn into_box(self) -> BoxError {
        Box::new(std::io::Error::other(self.0))
    }
}

fn parse_tasks(args: Value) -> Result<Vec<DelegatedTask>, RatomToolError> {
    let lang = Lang::Zh;
    let Some(arr) = args.get("tasks").and_then(Value::as_array) else {
        return Err(RatomToolError(error::invalid_args(
            lang,
            "subagent",
            "tasks 必须是数组，每项形如 {id, prompt, preset?, budget?}",
        )));
    };
    if arr.is_empty() {
        return Err(RatomToolError(error::invalid_value(
            lang,
            "subagent",
            "tasks",
            "[]",
            "至少派 1 个任务；一次最多 8 个",
        )));
    }
    if arr.len() > MAX_TASKS {
        return Err(RatomToolError(error::invalid_value(
            lang,
            "subagent",
            "tasks",
            &arr.len().to_string(),
            &format!("一次最多派 {MAX_TASKS} 个任务；拆成多次调用或交给宿主编排"),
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
                RatomToolError(error::invalid_value(
                    lang,
                    "subagent",
                    &format!("tasks[{i}].prompt"),
                    "",
                    "每个任务都要有自足的任务描述（子会话看不到本会话上下文）",
                ))
            })?;
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("task-{}", i + 1));
        let preset = item
            .get("preset")
            .and_then(Value::as_str)
            .map(str::to_string);
        let budget = item.get("budget").and_then(Value::as_u64);
        out.push(DelegatedTask {
            id,
            prompt: prompt.to_string(),
            preset,
            budget,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_support::cx;

    #[tokio::test]
    async fn hands_off_one_request_with_all_tasks() {
        let tool = SubagentTool::new();
        let out = tool
            .execute(
                &cx(),
                json!({"tasks": [
                    {"id": "a", "prompt": "统计 src 下有多少个文件"},
                    {"prompt": "写一个 README 草稿", "budget": 5}
                ]}),
            )
            .await
            .unwrap();

        let req = out.request.expect("必须上交委派单据");
        let Some(req) = req.as_delegate() else {
            panic!("应是委派单据");
        };
        assert_eq!(req.tasks.len(), 2);
        assert_eq!(req.tasks[0].id, "a");
        assert_eq!(req.tasks[0].prompt, "统计 src 下有多少个文件");
        // 没给 id 时用位置兜底，没给 preset / budget 时留 None（宿主可忽略）。
        assert_eq!(req.tasks[1].id, "task-2");
        assert_eq!(req.tasks[1].budget, Some(5));
        assert!(req.tasks[1].preset.is_none());
        // 工具自己不填 tool_call_id，靠内核回填。
        assert!(req.tool_call_id.is_empty());
    }

    #[tokio::test]
    async fn rejects_empty_or_malformed_tasks() {
        let tool = SubagentTool::new();
        assert!(tool.execute(&cx(), json!({})).await.is_err());
        assert!(tool.execute(&cx(), json!({"tasks": []})).await.is_err());
        assert!(
            tool.execute(&cx(), json!({"tasks": [{"id": "a"}]}))
                .await
                .is_err()
        );
    }
}
