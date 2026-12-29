//! 会话驱动契约：会话是驱动者，Agent 是执行器。
//!
//! 断言只围绕会话能观察到的事实：消息线、轮次、用量账本、视图游标与回收边界。
//! 不依赖真实端点：用脚本化 `Llm` 与自定义工具驱动。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, BoxError, ChatRequest, Chunk, ContextPolicy, DelegateRequest, DelegatedTask,
    ExternalInputRequest, ExternalRequest, Lang, Llm, LlmError, LlmStream, MemorySession, Message,
    Outcome, Pressure, Role, RunCx, Session, SessionStatus, Slide, StopReason, Tool, ToolResult,
    Usage,
};
use serde_json::{Value, json};

/// 按调用顺序返回预设回答。
#[derive(Clone)]
struct Scripted {
    replies: Arc<Vec<Vec<Chunk>>>,
    calls: Arc<AtomicUsize>,
}

impl Scripted {
    fn new(replies: Vec<Vec<Chunk>>) -> Self {
        Self {
            replies: Arc::new(replies),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Llm for Scripted {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let i = self.calls.fetch_add(1, Ordering::Relaxed);
        let chunks = self
            .replies
            .get(i)
            .cloned()
            .unwrap_or_else(|| content("done", None));
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

fn content(text: &str, usage: Option<Usage>) -> Vec<Chunk> {
    vec![
        Chunk::Content(text.into()),
        Chunk::Done {
            finish_reason: "stop".into(),
            usage,
        },
    ]
}

fn tool_call(id: &str, name: &str, args: &str) -> Vec<Chunk> {
    tool_call_usage(id, name, args, None)
}

fn tool_call_usage(id: &str, name: &str, args: &str, usage: Option<Usage>) -> Vec<Chunk> {
    vec![
        Chunk::ToolCall(ratom::ToolCallDelta {
            index: 0,
            id: Some(id.into()),
            name: Some(name.into()),
            arguments: Some(args.into()),
        }),
        Chunk::Done {
            finish_reason: "tool_calls".into(),
            usage,
        },
    ]
}

/// 交付一句就结束的哑工具。
struct Echo;

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self, _lang: Lang) -> &str {
        "回声"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::text("hi"))
    }
}

/// 要求外部输入的工具。
struct Ask;

#[async_trait]
impl Tool for Ask {
    fn name(&self) -> &str {
        "ask"
    }

    fn description(&self, _lang: Lang) -> &str {
        "问人"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
            "ask",
            json!({}),
            Value::Null,
        )))
    }
}

/// 上交委派单的工具。
struct Fan;

#[async_trait]
impl Tool for Fan {
    fn name(&self) -> &str {
        "fan"
    }

    fn description(&self, _lang: Lang) -> &str {
        "委派"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
        let task = DelegatedTask {
            id: "child-1".into(),
            prompt: "把这段独立做完".into(),
            preset: None,
            budget: None,
        };
        Ok(ToolResult::delegate(DelegateRequest::new(vec![task])))
    }
}

/// 阈值事件的固定处置：不动游标。
struct DeclineOnce;

impl ContextPolicy for DeclineOnce {
    fn on_pressure(&mut self, _p: &Pressure) -> Result<Slide, BoxError> {
        Ok(Slide::Decline)
    }
}

/// 每次都断线，用来观察 `SessionStatus::Failed`。
struct Broken;

#[async_trait]
impl Llm for Broken {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        Err(LlmError::Transport("连接被对端重置".into()))
    }
}

fn s() -> MemorySession {
    MemorySession::default()
}

fn texts(msgs: &[Message]) -> Vec<(Role, String)> {
    msgs.iter().map(|m| (m.role, m.text())).collect()
}

#[tokio::test]
async fn chained_runs_share_one_message_line() {
    let llm = Scripted::new(vec![content("一", None), content("二", None)]);
    let mut session = s();

    let out1 = session
        .run(Agent::ask("问一").llm(llm.clone()))
        .await
        .unwrap();
    assert_eq!(out1.answer(), Some("一"));
    let out2 = session
        .run(Agent::ask("问二").llm(llm.clone()))
        .await
        .unwrap();
    assert_eq!(out2.answer(), Some("二"));

    let msgs = session.load().unwrap();
    assert_eq!(
        texts(&msgs),
        vec![
            (Role::User, "问一".to_string()),
            (Role::Assistant, "一".to_string()),
            (Role::User, "问二".to_string()),
            (Role::Assistant, "二".to_string()),
        ]
    );
    // 轮次是只读事实：两次 run 各一轮，都由 `user` 起。
    assert_eq!(session.turns().len(), 2);
    assert!(session.turns().iter().all(|t| t.start.is_view_start()));
    assert_eq!(session.turns()[0].tools.len(), 0);
}

#[tokio::test]
async fn needs_input_round_is_not_committed() {
    let llm = Scripted::new(vec![tool_call("call-1", "ask", "{}")]);
    let mut session = s();

    let out = session
        .run(Agent::ask("要授权").tool(Ask).llm(llm.clone()))
        .await
        .unwrap();

    let Outcome::Stopped {
        reason, request, ..
    } = &out
    else {
        panic!("应停下来等外部答复");
    };
    assert_eq!(*reason, StopReason::NeedsInput);
    assert!(matches!(request, Some(ExternalRequest::Input(_))));

    // 那一轮没有确定成功：消息与轮次都不落。
    assert!(session.load().unwrap().is_empty(), "问人那轮不提交");
    assert!(session.turns().is_empty());
}

#[tokio::test]
async fn delegated_round_commits_tool_use_and_leaves_result_open() {
    let llm = Scripted::new(vec![tool_call("call-9", "fan", "{}")]);
    let mut session = s();

    let out = session
        .run(Agent::ask("分头做").tool(Fan).llm(llm.clone()))
        .await
        .unwrap();
    let Outcome::Stopped {
        reason, request, ..
    } = &out
    else {
        panic!("委派应停下来交单");
    };
    assert_eq!(*reason, StopReason::Delegated);
    let Some(ExternalRequest::Delegate(req)) = request else {
        panic!("应带回委派单");
    };
    assert_eq!(req.tool_call_id.as_str(), "call-9");
    assert_eq!(req.tasks.len(), 1);

    // 委派那轮必须落盘：`tool_use` 已产生且要被兑现；被委派那条结果留空。
    let msgs = session.load().unwrap();
    assert_eq!(msgs.len(), 2, "首问 + assistant 的 tool_use");
    assert_eq!(msgs[1].role, Role::Assistant);
    assert_eq!(msgs[1].tool_calls.len(), 1);
    assert_eq!(session.turns().len(), 1);

    // 宿主兑现后按续接形态续跑：前缀必须与会话线一致。
    let mut next = out.messages().to_vec();
    next.push(Message::tool("call-9", "子会话已完成"));
    let out = session
        .run(
            Agent::resume(next)
                .tool(Fan)
                .llm(Scripted::new(vec![content("收口", None)])),
        )
        .await
        .unwrap();
    assert_eq!(out.answer(), Some("收口"));
    assert_eq!(session.turns().len(), 2);
}

#[tokio::test]
async fn resume_with_diverged_prefix_is_rejected() {
    let llm = Scripted::new(vec![content("一", None)]);
    let mut session = s();
    session
        .run(Agent::ask("问一").llm(llm.clone()))
        .await
        .unwrap();

    // 起点与会话前缀不一致：拒绝，且一条也不提交。
    let bogus = vec![Message::user("别的问题"), Message::assistant("随便")];
    let err = session
        .run(Agent::resume(bogus).llm(llm.clone()))
        .await
        .unwrap_err();
    assert!(format!("{err}").contains("前缀"), "应报前缀不一致: {err}");
    assert_eq!(session.load().unwrap().len(), 2);
    assert_eq!(session.turns().len(), 1);
}

#[tokio::test]
async fn rewind_and_prefix_follow_turn_boundaries() {
    let llm = Scripted::new(vec![content("一", None), content("二", None)]);
    let mut session = s();
    session
        .run(Agent::ask("问一").llm(llm.clone()))
        .await
        .unwrap();
    session
        .run(Agent::ask("问二").llm(llm.clone()))
        .await
        .unwrap();
    assert_eq!(session.load().unwrap().len(), 4);

    let prefix = session.prefix_upto(1).unwrap();
    assert_eq!(prefix.messages.len(), 2);
    assert_eq!(prefix.turns.len(), 1);
    assert_eq!(prefix.end_seq, 2);

    let r = session.rewind(1).unwrap();
    assert_eq!((r.requested, r.effective, r.dropped_turns), (1, 1, 1));
    assert_eq!(session.load().unwrap().len(), 2);
    assert_eq!(session.turns().len(), 1);
    // 回收会作废旧观测；编号是位置不是身份，新轮接着编号。
    assert!(session.usages().last_prompt_tokens.is_none());
}

#[tokio::test]
async fn pressure_stops_the_run_and_reports_context_pressure() {
    // 第一轮就报出 900/1000 的占用：越过 80% 阈值，应在 LoopEnd 上取消。
    let llm = Scripted::new(vec![
        tool_call_usage(
            "call-1",
            "echo",
            "{}",
            Some(Usage {
                prompt_tokens: 900,
                completion_tokens: 10,
                total_tokens: 910,
                ..Usage::default()
            }),
        ),
        content("不该跑到这里", None),
    ]);
    let mut session = s().context_limit(1000).pressure_at(0.80);

    let out = session
        .run(Agent::ask("长会话").tool(Echo).llm(llm.clone()))
        .await
        .unwrap();

    let Outcome::Stopped { reason, .. } = &out else {
        panic!("应因上下文压力停下");
    };
    assert_eq!(*reason, StopReason::ContextPressure);
    // 已完成的那一轮照常提交；旧观测作废，下次调用重新取值。
    assert_eq!(session.turns().len(), 1);
    assert!(session.usages().last_prompt_tokens.is_none());
}

#[tokio::test]
async fn policy_decline_keeps_cursor_where_it_was() {
    let llm = Scripted::new(vec![
        tool_call_usage(
            "call-1",
            "echo",
            "{}",
            Some(Usage {
                prompt_tokens: 900,
                completion_tokens: 10,
                total_tokens: 910,
                ..Usage::default()
            }),
        ),
        content("答完", None),
    ]);
    let mut session = s().context_limit(1000).context_policy(DeclineOnce);

    let before = session.window().base;
    let out = session
        .run(Agent::ask("长会话").tool(Echo).llm(llm.clone()))
        .await
        .unwrap();
    assert_eq!(session.window().base, before, "宿主说不动就不动");
    // 宿主明确不动时库不覆盖：这一轮收尾后循环已取消，仍是上下文压力。
    assert_eq!(out.stop(), StopReason::ContextPressure);
}

/// fork 与回收共用同一条边界：前一轮带未兑现工具时，分叉点必须继续往前收。
#[test]
fn prefix_upto_stops_at_self_consistent_boundary() {
    use ratom::{RunId, Turn, TurnStart, UsageLedger, WindowState};
    use std::time::Duration;

    let mut s = s();
    for text in ["问一", "答一", "问二"] {
        s.admit(&Message::user(text)).unwrap();
    }
    let turns = vec![
        Turn {
            index: 0,
            run: RunId::from("rt-1"),
            iteration: 0,
            input: 0..1,
            output: 1,
            tools: vec!["bash".into()], // 产出带工具调用：它的结果在下一轮输入里
            start: TurnStart::Prompt,
            usage: None,
            duration: Duration::ZERO,
        },
        Turn {
            index: 1,
            run: RunId::from("rt-2"),
            iteration: 0,
            input: 1..3,
            output: 3,
            tools: vec![],
            start: TurnStart::ToolLoop,
            usage: None,
            duration: Duration::ZERO,
        },
    ];
    let window = WindowState::default();
    s.state_mut()
        .restore(3, turns, window, UsageLedger::default());

    // 请求从第 1 轮分叉，但第 0 轮工具未兑现 → 边界收到 0
    let p = s.prefix_upto(1).unwrap();
    assert_eq!(p.end_seq, 0, "分叉点收到自洽处");
    assert!(p.turns.is_empty());
    assert!(p.messages.is_empty());

    // 越界报错，不悄悄夹取
    assert!(s.prefix_upto(9).is_err());
}

/// 活状态：新建 Idle，跑完记上次结果，失败带原因，下一次 `run` 覆盖。
#[tokio::test]
async fn status_reports_idle_then_last_outcome() {
    let mut session = s();
    assert!(
        matches!(session.status(), SessionStatus::Idle),
        "新会话应是 Idle: {:?}",
        session.status()
    );

    session
        .run(Agent::ask("你好").llm(Scripted::new(vec![content("答", None)])))
        .await
        .expect("首问应成功");
    assert!(
        matches!(
            session.status(),
            SessionStatus::Stopped(StopReason::Finished)
        ),
        "跑完应记 Stopped(Finished): {:?}",
        session.status()
    );

    let err = session
        .run(Agent::ask("再问").llm(Broken))
        .await
        .expect_err("断线应失败");
    assert!(
        err.error().to_string().contains("连接被对端重置"),
        "失败原因应可读: {:?}",
        err
    );
    match session.status() {
        SessionStatus::Failed(reason) => {
            assert!(reason.contains("连接被对端重置"), "{reason}")
        }
        other => panic!("应记 Failed: {other:?}"),
    }

    // 新一次 run 覆盖上一次的终态
    session
        .run(Agent::ask("还问").llm(Scripted::new(vec![content("再答", None)])))
        .await
        .expect("恢复后应成功");
    assert!(
        matches!(
            session.status(),
            SessionStatus::Stopped(StopReason::Finished)
        ),
        "成功一次后应回到 Stopped(Finished): {:?}",
        session.status()
    );
}
