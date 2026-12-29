//! 把流式增量收成一条 assistant 消息。
//!
//! 内核只有流式一条路（`Llm::stream`），所有「要一整段」的地方都得自己攒：
//! 一轮 ReAct 的 `round()` 攒一次，`Llm::complete` 攒一次。攒的规则（正文、思考、
//! 拒绝、按 index 合并工具调用、越界判定）只写这一份。

use crate::message::{Message, Part, Role, ToolCall, ToolCallDelta};

/// 单轮允许的工具调用数量上限。
///
/// `ToolCallDelta.index` 来自模型输出，属于不可信输入：越界视为端点异常，
/// 由调用方转成协议错误，**不静默丢弃**（丢掉会让模型以为工具没被执行）。
pub const TOOL_CALL_LIMIT: usize = 64;

/// 一条 assistant 消息的累加器。
#[derive(Default)]
pub struct Accum {
    content: String,
    reasoning: String,
    refusal: String,
    tool_calls: Vec<Option<ToolCallAcc>>,
    overflow: bool,
}

#[derive(Default)]
struct ToolCallAcc {
    id: String,
    name: String,
    arguments: String,
}

impl Accum {
    /// 空累加器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 累加正文增量。
    pub fn push_content(&mut self, s: &str) {
        self.content.push_str(s);
    }

    /// 累加思考增量。
    pub fn push_reasoning(&mut self, s: &str) {
        self.reasoning.push_str(s);
    }

    /// 累加拒绝片段（`refusal`）。
    pub fn push_refusal(&mut self, s: &str) {
        self.refusal.push_str(s);
    }

    /// 按 `index` 合并一条工具调用增量。
    ///
    /// `index` 越界只置标记，不 panic、不丢弃——由调用方读 [`Accum::overflowed`]
    /// 决定怎么报错。
    pub fn merge_tool_delta(&mut self, delta: ToolCallDelta) {
        if delta.index >= TOOL_CALL_LIMIT {
            self.overflow = true;
            return;
        }
        if self.tool_calls.len() <= delta.index {
            self.tool_calls.resize_with(delta.index + 1, || None);
        }
        let slot = self.tool_calls[delta.index].get_or_insert_with(ToolCallAcc::default);
        if let Some(id) = delta.id
            && !id.is_empty()
        {
            slot.id = id;
        }
        if let Some(name) = delta.name
            && !name.is_empty()
        {
            slot.name = name;
        }
        if let Some(arguments) = delta.arguments
            && !arguments.is_empty()
        {
            slot.arguments.push_str(&arguments);
        }
    }

    /// 是否出现过越界的工具调用索引。
    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    /// 收尾：产出一条 `role=assistant` 的消息。
    pub fn finish(self) -> Message {
        let tool_calls = self
            .tool_calls
            .into_iter()
            .flatten()
            .map(|t| ToolCall {
                id: t.id,
                name: t.name,
                arguments: t.arguments.into(),
            })
            .collect();
        Message {
            role: Role::Assistant,
            content: if self.content.is_empty() {
                Vec::new()
            } else {
                vec![Part::Text {
                    text: self.content.into(),
                }]
            },
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning.into())
            },
            refusal: if self.refusal.is_empty() {
                None
            } else {
                Some(self.refusal.into())
            },
            tool_calls,
            tool_call_id: None,
            // assistant 的正文是模型写的，不是注入物。
            source: None,
            // 时刻由落进会话那一刻统一打（`append_message`），这里不猜。
            at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_merge_by_index_and_ignore_empty_fields() {
        let mut acc = Accum::new();
        acc.push_content("he");
        acc.push_content("llo");
        acc.merge_tool_delta(ToolCallDelta {
            index: 0,
            id: Some("call_1".into()),
            name: Some("read".into()),
            arguments: Some("{\"pa".into()),
        });
        acc.merge_tool_delta(ToolCallDelta {
            index: 0,
            id: None,
            name: None,
            arguments: Some("th\":\"a\"}".into()),
        });
        let msg = acc.finish();
        assert_eq!(msg.text(), "hello");
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].name, "read");
        assert_eq!(msg.tool_calls[0].arguments.as_ref(), "{\"path\":\"a\"}");
    }

    #[test]
    fn out_of_range_index_sets_flag_instead_of_panicking() {
        let mut acc = Accum::new();
        acc.merge_tool_delta(ToolCallDelta {
            index: TOOL_CALL_LIMIT + 3,
            id: Some("x".into()),
            name: Some("y".into()),
            arguments: None,
        });
        assert!(acc.overflowed());
        let msg = acc.finish();
        assert!(msg.tool_calls.is_empty());
    }
}
