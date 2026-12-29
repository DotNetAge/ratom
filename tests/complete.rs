//! 单次调用不需要 Agent：外部 crate 只要实现 `Llm`，就能用 `complete` 收一整段。
//!
//! 这条测试的意义在「外部可见性」：以前 `RunCx::new` 是 `pub(crate)`，`Llm::stream`
//! 又要 `&RunCx`，于是 agent 之外根本调不动模型，宿主只好自己手拼 HTTP。
//! 这里从集成测试（等价外部 crate）走一遍，证明那个口子开了。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    ChatRequest, Chunk, Lang, Llm, LlmError, LlmStream, Message, ModelParams, Role, RunCx, Usage,
};

/// 两段正文 + 一段思考 + 一次工具调用增量 + 收尾。
struct Scripted {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Llm for Scripted {
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
        // 证明 `detached` 给的 cx 是可用的：取消令牌没被触发，语言是英文缺省。
        assert!(!cx.is_cancelled());
        assert_eq!(cx.lang(), Lang::En);
        // 请求本身是调用方拼的：没有 system、没有工具，只有一条 user。
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0].role, Role::User);
        assert!(req.tools.is_empty());
        self.calls.fetch_add(1, Ordering::Relaxed);
        let chunks = vec![
            Chunk::Thinking("想一想".into()),
            Chunk::Content("Hel".into()),
            Chunk::Content("lo".into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: Some(Usage {
                    prompt_tokens: 3,
                    completion_tokens: 2,
                    total_tokens: 5,
                    ..Usage::default()
                }),
            },
        ];
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

#[tokio::test]
async fn complete_collects_a_whole_message_without_any_agent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let llm = Scripted {
        calls: Arc::clone(&calls),
    };
    let req = ChatRequest {
        model: "fake".into(),
        messages: vec![Message::user("你好")],
        tools: Vec::new(),
        temperature: 0.0,
        thinking: false,
        params: ModelParams::default(),
    };
    let done = llm.complete(req).await.expect("单次调用应当成功");
    assert_eq!(done.message.role, Role::Assistant);
    assert_eq!(done.message.text(), "Hello");
    assert_eq!(done.message.reasoning.as_deref(), Some("想一想"));
    assert_eq!(done.finish_reason, "stop");
    assert_eq!(done.usage.unwrap().total_tokens, 5);
    assert_eq!(calls.load(Ordering::Relaxed), 1, "一次调用只打一次端点");
}

/// 越界的工具调用索引仍然报协议错误，不静默通过。
struct Overflowing;

#[async_trait]
impl Llm for Overflowing {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = vec![Chunk::ToolCall(ratom::ToolCallDelta {
            index: 999,
            id: Some("x".into()),
            name: Some("y".into()),
            arguments: None,
        })];
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

#[tokio::test]
async fn complete_rejects_out_of_range_tool_index() {
    let req = ChatRequest {
        model: "fake".into(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        temperature: 0.0,
        thinking: false,
        params: ModelParams::default(),
    };
    match Overflowing.complete(req).await {
        Err(LlmError::Protocol(msg)) => assert!(msg.contains("工具调用数量超出单轮上限")),
        other => panic!("应当报协议错误，实际 {:?}", other.map(|c| c.finish_reason)),
    }
}

/// `Part` 的构造没变：模型正文仍然是 `Part::Text`。
#[test]
fn assistant_text_is_still_a_text_part() {
    let msg = Message::assistant("hi");
    assert_eq!(msg.text(), "hi");
}
