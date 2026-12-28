//! 两类「要外部答复」的单据与回答。
//!
//! 工具需要外部给一个输入时，把单据放进自己的结果里返回，内核看到就把这次运行正常
//! 收尾——**这不是等待**，运行已经结束，宿主补答复后再起一次。两种单据同构：
//! 问人（`Input`，授权 / 选择）与委派（`Delegate`，派活给子会话）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lang::Lang;

/// 工具向宿主要求外部输入的请求。
///
/// 只描述「要问什么」，不描述「问到哪一步」——内核不持有任何与它相关的状态。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExternalInputRequest {
    /// 发起请求的工具名。
    pub tool_name: String,
    /// 对应的 `tool_call.id`。工具可留空，由内核回填。
    pub tool_call_id: String,
    /// 本次工具调用的原始参数。
    pub arguments: Value,
    /// 宿主自定义的附加信息（授权范围、问题列表等），必须可序列化——
    /// 请求要跨进程、跨语言边界（GUI / TUI / WebSocket）。
    pub details: Value,
}

impl ExternalInputRequest {
    /// 构造请求。`tool_call_id` 留空，由内核在收尾前回填。
    pub fn new(tool: &str, args: Value, details: Value) -> Self {
        Self {
            tool_name: tool.to_string(),
            tool_call_id: String::new(),
            arguments: args,
            details,
        }
    }

    /// 指定调用 ID（宿主重建请求、写测试时用）。
    #[must_use]
    pub fn with_call_id(mut self, call_id: impl Into<String>) -> Self {
        self.tool_call_id = call_id.into();
        self
    }
}

/// 两种「要外部答复」的单据，共用一个字段：`ToolResult.request` 与 `Outcome::Stopped.request`。
///
/// 用一个枚举而不是两个字段，是因为内核的处理完全相同（收尾、回填 `tool_call_id`、
/// 由宿主兑现后补一条 `tool_result` 再跑）；差别只在宿主怎么兑现，而那是宿主的策略。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ExternalRequest {
    /// 停下来问人。
    Input(ExternalInputRequest),
    /// 上交委派：一次调用可带多个任务，宿主并行跑完写回一条汇总结果。
    Delegate(DelegateRequest),
}

impl ExternalRequest {
    /// 对应的 `tool_call.id`（内核回填后必有值）。
    pub fn tool_call_id(&self) -> &str {
        match self {
            ExternalRequest::Input(r) => &r.tool_call_id,
            ExternalRequest::Delegate(r) => &r.tool_call_id,
        }
    }

    /// 由内核在收尾前回填调用 ID。
    pub fn set_tool_call_id(&mut self, id: impl Into<String>) {
        let id = id.into();
        match self {
            ExternalRequest::Input(r) => r.tool_call_id = id,
            ExternalRequest::Delegate(r) => r.tool_call_id = id,
        }
    }

    /// 是不是在等人回答。
    pub fn is_input(&self) -> bool {
        matches!(self, ExternalRequest::Input(_))
    }

    /// 取出问人单据；委派单据返回 `None`。
    pub fn as_input(&self) -> Option<&ExternalInputRequest> {
        match self {
            ExternalRequest::Input(r) => Some(r),
            ExternalRequest::Delegate(_) => None,
        }
    }

    /// 取出委派单据；问人单据返回 `None`。
    pub fn as_delegate(&self) -> Option<&DelegateRequest> {
        match self {
            ExternalRequest::Input(_) => None,
            ExternalRequest::Delegate(r) => Some(r),
        }
    }
}

/// 工具上交的委派单据：纯数据，不含 `Session` / `Agent` / 闭包。
///
/// 它的存在只为去掉双向依赖——工具不认识 `Agent`，宿主认识单据。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DelegateRequest {
    /// 对应的 `tool_call.id`。工具留空，由内核回填；宿主据此写回 `tool_result`。
    pub tool_call_id: String,
    /// 一次调用可带多个任务：并行靠这里，不靠同批多个 `tool_call`。
    pub tasks: Vec<DelegatedTask>,
    /// 宿主自定义的附加信息，必须可序列化。
    pub details: Value,
}

impl DelegateRequest {
    /// 用一组任务构造；`tool_call_id` 留空待内核回填。
    pub fn new(tasks: Vec<DelegatedTask>) -> Self {
        Self {
            tool_call_id: String::new(),
            tasks,
            details: Value::Null,
        }
    }
}

/// 委派单据里的一个子任务。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegatedTask {
    /// 子任务标识，宿主用它命名子会话。
    pub id: String,
    /// 交给子会话的首个问题。
    pub prompt: String,
    /// 工具集预设名；宿主可忽略。
    pub preset: Option<String>,
    /// 轮数或 token 预算上限；宿主可忽略。
    pub budget: Option<u64>,
}

/// 人对一次 [`ExternalInputRequest`] 的回答。
///
/// 只有两个字段，覆盖提问与授权两种场景：**取消不是暂停，是一次回答**——
/// 它归入「不配合」，`approved = false`。「人」这个输入源因此必定返回。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalReply {
    /// 配不配合。
    pub approved: bool,
    /// 回答内容或拒绝理由，可空。
    pub answer: Option<String>,
}

impl ExternalReply {
    /// 配合，不带内容（授权通过）。
    pub fn approve() -> Self {
        Self {
            approved: true,
            answer: None,
        }
    }

    /// 配合，附内容（回答提问）。
    pub fn answer(text: impl Into<String>) -> Self {
        Self {
            approved: true,
            answer: Some(text.into()),
        }
    }

    /// 不配合（拒绝授权 / 用户取消），可带理由。
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            approved: false,
            answer: Some(reason.into()),
        }
    }

    /// 不配合，不给理由（用户取消）。
    pub fn cancel() -> Self {
        Self {
            approved: false,
            answer: None,
        }
    }

    /// 转成回灌给模型的文本。宿主持有 `ExternalReply` 时用它造配对的那条 `role=tool` 消息。
    pub fn as_tool_text(&self, lang: Lang) -> String {
        match (self.approved, self.answer.as_deref(), lang) {
            (true, Some(a), Lang::Zh) => format!("用户已授权：{a}"),
            (true, Some(a), Lang::En) => format!("The user approved: {a}"),
            (true, None, Lang::Zh) => "用户已授权".to_string(),
            (true, None, Lang::En) => "The user approved.".to_string(),
            (false, Some(r), Lang::Zh) => format!("用户未授权：{r}"),
            (false, Some(r), Lang::En) => format!("The user denied: {r}"),
            (false, None, Lang::Zh) => "用户未授权".to_string(),
            (false, None, Lang::En) => "The user denied.".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_starts_without_call_id() {
        let req = ExternalInputRequest::new("bash", json!({"command": "ls"}), json!({}));
        assert!(req.tool_call_id.is_empty());
        assert_eq!(req.tool_name, "bash");
        assert_eq!(req.with_call_id("call_1").tool_call_id, "call_1");
    }

    #[test]
    fn request_roundtrips_through_json() {
        let req = ExternalInputRequest::new(
            "bash",
            json!({"command": "ls"}),
            json!({"scope": "sandbox"}),
        )
        .with_call_id("call_9");
        let json = serde_json::to_string(&req).unwrap();
        let back: ExternalInputRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn reply_has_exactly_two_shapes_per_field() {
        assert!(ExternalReply::approve().approved);
        assert!(!ExternalReply::cancel().approved);
        assert_eq!(
            ExternalReply::answer("用 Redis").as_tool_text(Lang::Zh),
            "用户已授权：用 Redis"
        );
        assert_eq!(
            ExternalReply::deny("不许写系统目录").as_tool_text(Lang::Zh),
            "用户未授权：不许写系统目录"
        );
        assert_eq!(ExternalReply::cancel().as_tool_text(Lang::Zh), "用户未授权");
    }

    #[test]
    fn reply_roundtrips_through_json() {
        let reply = ExternalReply::answer("ok");
        let json = serde_json::to_string(&reply).unwrap();
        let back: ExternalReply = serde_json::from_str(&json).unwrap();
        assert_eq!(back, reply);
    }
}
