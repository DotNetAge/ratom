//! 文件会话参考实现与契约：单一 JSONL 事件流 + 旁路用量台账。
//!
//! 记录形状（本文件即契约）：`open` 首行、`msg` 一行一条已提交消息、
//! `base` 是视图游标（最后一条生效）、`fork` 由父线声明派生。不认识的 `t` 一律忽略，
//! 因此 `ref` 这类宿主扩展记录不会破坏读取。
//!
//! 契约：文件内容 === 已提交轮次，一个不多一个不少；重建只搬磁盘上的事实，不补算。

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use ratom::ToolCallDelta;
use ratom::{
    Agent, BoxError, ChatRequest, Chunk, DelegateRequest, DelegatedTask, FileSessionStore, Identity,
    Llm, LlmError, LlmStream, MemorySession, Message, RefMode, RefNode, RefStatus, RunCx, Session,
    SessionId, Tool, ToolResult, TurnStart, Usage, WindowState,
};
use serde_json::json;

// ─────────────────────────── 脚本化模型 ───────────────────────────

/// 按调用顺序回放；顺带记下每次请求的上下文，用来断言「视图」。
#[derive(Clone)]
struct Scripted {
    replies: Arc<Vec<&'static str>>,
    usage: Option<Usage>,
    seen: Arc<Mutex<Vec<Vec<Message>>>>,
    calls: Arc<AtomicUsize>,
}

impl Scripted {
    fn new(replies: Vec<&'static str>) -> Self {
        Self {
            replies: Arc::new(replies),
            usage: None,
            seen: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn with_usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    fn requests(&self) -> Vec<Vec<Message>> {
        self.seen.lock().unwrap().clone()
    }

    fn last_request(&self) -> Vec<Message> {
        self.seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl Llm for Scripted {
    async fn stream(&self, _cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let i = self.calls.fetch_add(1, Ordering::Relaxed);
        let text = self.replies.get(i).copied().unwrap_or("done");
        let chunks = vec![
            Chunk::Thinking("内部推理".into()),
            Chunk::Content(text.into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: self.usage,
            },
        ];
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

fn tmp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ratom-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

// ─────────────────────────── 契约 ───────────────────────────

#[tokio::test]
async fn file_shares_one_event_stream_per_session() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("stream"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();

    let llm = Scripted::new(vec!["一", "二"]).with_usage(Usage {
        prompt_tokens: 100,
        completion_tokens: 10,
        total_tokens: 110,
        ..Usage::default()
    });
    session.run(Agent::ask("问一").llm(llm.clone())).await?;
    session.run(Agent::ask("问二").llm(llm.clone())).await?;

    // 首行 open，其后一行一条消息，行数 = 1 + 4
    let text = fs::read_to_string(&path)?;
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 5, "open + 两问两答: {text}");
    assert!(lines[0].contains("\"t\":\"open\""));
    assert!(
        !text.contains("reasoning"),
        "落盘必须剥离 reasoning: {text}"
    );
    assert!(!text.contains("\"usage\""), "msg 行不得含用量: {text}");

    // 重开：消息与轮次都从磁盘重建，用量在旁路
    let mut reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.load()?.len(), 4);
    assert_eq!(reopened.turns().len(), 2);
    assert_eq!(reopened.usages().spent.total_tokens, 220);
    assert_eq!(
        reopened.turns()[0].start,
        TurnStart::Prompt,
        "轮次起点是从磁盘重建出来的"
    );
    assert!(reopened.usages().last_prompt_tokens.is_none());

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn rewind_truncates_file_and_releases_seq() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("rewind"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二", "三"]).with_usage(Usage {
        prompt_tokens: 10,
        completion_tokens: 1,
        total_tokens: 11,
        ..Usage::default()
    });
    for q in ["问一", "问二", "问三"] {
        session.run(Agent::ask(q).llm(llm.clone())).await?;
    }

    let r = session.rewind(1)?;
    assert_eq!((r.requested, r.effective, r.dropped_turns), (1, 1, 2));
    assert_eq!(session.load()?.len(), 2);
    assert_eq!(session.turns().len(), 1);
    // 编号释放：下一条消息仍从 seq 2 起，文件里不跳号
    let text = fs::read_to_string(session.path())?;
    assert!(text.contains("\"seq\":1"), "{text}");
    assert!(!text.contains("\"seq\":3"), "被删区间不得留行: {text}");

    // 重开仍是一致状态
    let mut reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.load()?.len(), 2);
    assert_eq!(reopened.turns().len(), 1);

    // 接着聊：编号继续用 2
    session.run(Agent::ask("重问").llm(llm.clone())).await?;
    let text = fs::read_to_string(session.path())?;
    assert!(text.contains("\"seq\":2"), "编号复用而不是跳号: {text}");

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn fork_copies_prefix_and_records_child_side_parent() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("fork"));
    let mut parent = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二"]).with_usage(Usage {
        prompt_tokens: 7,
        completion_tokens: 1,
        total_tokens: 8,
        ..Usage::default()
    });
    parent.run(Agent::ask("问一").llm(llm.clone())).await?;
    parent.run(Agent::ask("问二").llm(llm.clone())).await?;

    let mut child = store.fork(
        &parent,
        1,
        Identity::Human("ray".into()),
        Identity::Agent("b".into()),
    )?;
    assert_eq!(child.load()?.len(), 2, "子会话拿父线前 2 条");
    assert_eq!(child.turns().len(), 1);
    assert_eq!(child.usages().spent.total_tokens, 8, "前缀账随前缀复制");

    // 归属只记子侧
    let origin = child.origin().expect("子会话记录来处");
    assert_eq!(origin.parent, *parent.id());
    assert_eq!(origin.from, 2);
    assert_eq!(store.children(parent.id())?, vec![child.id().clone()]);
    assert_eq!(
        store.children_at(parent.id(), 2)?,
        vec![child.id().clone()],
        "第 0 轮派生了这一个"
    );
    assert!(store.children_at(parent.id(), 4)?.is_empty());
    // 父线留一条 fork 记录（声明自己派生过）
    let text = fs::read_to_string(parent.path())?;
    assert!(text.contains("\"t\":\"fork\""), "{text}");

    // 两边独立演化：子会话再聊不影响父线
    child.run(Agent::ask("子问").llm(llm.clone())).await?;
    assert_eq!(parent.load()?.len(), 4);
    assert_eq!(child.load()?.len(), 4);

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn base_record_crops_view_and_carries_brief() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("base"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二", "三"]);
    session.run(Agent::ask("问一").llm(llm.clone())).await?;
    session.run(Agent::ask("问二").llm(llm.clone())).await?;

    // 宿主滑动：游标移到第 2 条消息处，并给一句摘要
    let turns = session.turns().to_vec();
    let ledger = session.usages().clone();
    session.state_mut().restore(
        4,
        turns,
        WindowState {
            base: 2,
            brief: Some(Arc::from("前面聊过两轮")),
            ..Default::default()
        },
        ledger,
    );
    session.persist_window()?;

    // 重开：游标与摘要都从磁盘回来
    let mut reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.window().base, 2);
    assert_eq!(reopened.window().brief.as_deref(), Some("前面聊过两轮"));

    let llm = Scripted::new(vec!["三"]);
    reopened.run(Agent::ask("问三").llm(llm.clone())).await?;
    let sent = llm.last_request();
    // 视图 = 一条摘要横幅 + 从 base 起的后缀 + 本问
    assert!(
        sent[0].text().contains("前面聊过两轮"),
        "摘要应作为首条横幅: {:?}",
        sent.iter().map(Message::text).collect::<Vec<_>>()
    );
    assert_eq!(sent.len(), 4, "横幅 + 后两条 + 本问: {sent:?}");
    assert_eq!(sent[1].text(), "问二");

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn unknown_records_are_ignored_not_fatal() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("unknown"));
    let session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();
    let id = session.id().as_str().to_string();
    drop(session);

    // 宿主扩展记录（`ref` 由不认识的实现忽略）与末行残行都不该让读取失败
    let mut text = fs::read_to_string(&path)?;
    text.push_str(
        "{\"t\":\"ref\",\"v\":1,\"span\":[0,1],\"into\":\"x\",\"mode\":\"summary\",\"summary\":\"…\"}\n",
    );
    text.push_str("{\"t\":\"msg\",\"seq\":0,\"m\":{\"role\":\"us");
    fs::write(&path, text)?;

    let mut reopened = store.open(&id)?;
    assert!(reopened.load()?.is_empty());
    let after = fs::read_to_string(&path)?;
    assert!(
        !after.contains("{\"t\":\"msg\""),
        "末行残行必须被物理截掉，否则后续 append 全接在坏行后面: {after:?}"
    );
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// §6.2：中间坏行是错误（后面的行不可信），末行坏行是崩溃残行（截断后继续）。
#[tokio::test]
async fn middle_corrupt_line_is_rejected_while_tail_residue_is_truncated()
-> Result<(), Box<dyn Error>> {
    const GOOD: &str = "{\"t\":\"msg\",\"seq\":0,\"m\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n";

    // ── 中间坏行：报错并指出行号，不静默跳过
    let store = FileSessionStore::at(tmp_root("corrupt-middle"));
    let session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();
    let id = session.id().as_str().to_string();
    drop(session);

    let mut text = fs::read_to_string(&path)?;
    text.push_str("{\"t\":\"msg\",\"seq\":0,\"m\":{\"role\":\"us\n");
    text.push_str(GOOD);
    fs::write(&path, text)?;

    match store.open(&id) {
        Err(ratom::Error::Config(msg)) => assert!(msg.contains("第 2 行"), "行号要指对: {msg}"),
        Err(e) => panic!("中间坏行应报 Config，得到 {e}"),
        Ok(_) => panic!("中间坏行必须报错，不许静默跳过"),
    }
    fs::remove_dir_all(store.root())?;

    // ── 末行残行：截掉后正常返回，合法部分照常读回
    let store = FileSessionStore::at(tmp_root("corrupt-tail"));
    let session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();
    let id = session.id().as_str().to_string();
    drop(session);

    let mut text = fs::read_to_string(&path)?;
    text.push_str(GOOD);
    text.push_str("{\"t\":\"msg\",\"seq\":1,\"m\":{\"role\":\"us");
    fs::write(&path, text)?;

    let mut reopened = store.open(&id)?;
    assert_eq!(reopened.load()?.len(), 1);
    let after = fs::read_to_string(&path)?;
    assert!(
        after.ends_with("}\n") && !after.contains("\"seq\":1"),
        "残行必须被物理截掉: {after:?}"
    );
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 截断只丢指向已删区间的派生记录：界内的 `ref` 与不认识的宿主记录都留着。
#[tokio::test]
async fn truncation_drops_stale_refs_and_keeps_the_rest() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("derived"));
    let session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();
    drop(session);

    let mut text = fs::read_to_string(&path)?;
    text.push_str("{\"t\":\"msg\",\"seq\":0,\"m\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"a\"}]}}\n");
    text.push_str("{\"t\":\"msg\",\"seq\":1,\"m\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"b\"}]}}\n");
    text.push_str("{\"t\":\"ref\",\"span\":[0,1],\"into\":\"in-range\"}\n");
    text.push_str("{\"t\":\"ref\",\"span\":[1,2],\"into\":\"stale\"}\n");
    text.push_str("{\"t\":\"host_note\",\"x\":1}\n");
    fs::write(&path, text)?;

    let session = ratom::FileSession::open_at(path.clone())?;
    session.truncate_files(1, 0)?;

    let after = fs::read_to_string(&path)?;
    assert!(after.contains("in-range"), "界内的 ref 必须保留: {after:?}");
    assert!(
        !after.contains("stale"),
        "指向已删区间的 ref 必须丢掉: {after:?}"
    );
    assert!(
        after.contains("host_note"),
        "宿主扩展记录不由库删: {after:?}"
    );
    assert_eq!(after.lines().filter(|l| l.contains("\"msg\"")).count(), 1);
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// `rewind` 与 `fork` 的边界都不能落在半轮上：带未兑现工具的轮会被继续往前收。
#[tokio::test]
async fn rewind_boundary_skips_rounds_with_open_tool_calls() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("boundary"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;

    // 造两轮：第一轮带一个工具调用（tools 非空），第二轮是终答
    let tool_llm = Scripted::new(vec!["one"]).with_usage(Usage {
        prompt_tokens: 1,
        completion_tokens: 1,
        total_tokens: 2,
        ..Usage::default()
    });
    session
        .run(Agent::ask("问一").llm(tool_llm.clone()))
        .await?;
    session
        .run(Agent::ask("问二").llm(tool_llm.clone()))
        .await?;

    // 手工把第一轮标成「发起过工具」：回收请求落在第二轮，必须继续往前收
    let mut turns = session.turns().to_vec();
    turns[0].tools = vec!["bash".into()];
    let seq = session.state().seq();
    let window = session.window();
    let ledger = session.usages().clone();
    session.state_mut().restore(seq, turns, window, ledger);
    let r = session.rewind(1)?;
    assert_eq!(r.effective, 0, "前一轮有未兑现调用，边界收到最前");
    assert_eq!(session.load()?.len(), 0);

    fs::remove_dir_all(store.root())?;
    Ok(())
}

// ─────────────────────────── 委派兑现 ───────────────────────────

/// 驱动器自带的交单器：模型发出 `subagent` 调用，这里只把参数变成委派单据。
/// 内核不提供这个工具；它是宿主 / 驱动器层的最小样本。
struct DelegateStub;

#[async_trait]
impl Tool for DelegateStub {
    fn name(&self) -> &str {
        "subagent"
    }

    fn description(&self, _lang: ratom::Lang) -> &str {
        "test stub: hand tasks to the host"
    }

    fn parameters(&self, _lang: ratom::Lang) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(
        &self,
        _cx: &RunCx,
        args: serde_json::Value,
    ) -> Result<ToolResult, BoxError> {
        let tasks: Vec<DelegatedTask> = serde_json::from_value(
            args.get("tasks").cloned().unwrap_or(serde_json::Value::Null),
        )?;
        Ok(ToolResult::delegate(DelegateRequest::new(tasks)))
    }
}

/// 回放多段式回答（含工具调用段），用于「派活 → 子会话跑 → 带结果重起」。
#[derive(Clone)]
struct Planner {
    replies: Arc<Vec<Vec<Chunk>>>,
    calls: Arc<AtomicUsize>,
}

impl Planner {
    fn new(replies: Vec<Vec<Chunk>>) -> Self {
        Self {
            replies: Arc::new(replies),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Llm for Planner {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let i = self.calls.fetch_add(1, Ordering::Relaxed);
        let chunks = self
            .replies
            .get(i)
            .cloned()
            .unwrap_or_else(|| vec![Chunk::Content("done".into()), done("stop")]);
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

fn done(reason: &str) -> Chunk {
    Chunk::Done {
        finish_reason: reason.to_string(),
        usage: Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 2,
            total_tokens: 12,
            ..Usage::default()
        }),
    }
}

fn hand_off(call_id: &str, tasks: serde_json::Value) -> Vec<Chunk> {
    vec![
        Chunk::ToolCall(ToolCallDelta {
            index: 0,
            id: Some(call_id.to_string()),
            name: Some("subagent".to_string()),
            arguments: Some(json!({ "tasks": tasks }).to_string()),
        }),
        done("tool_calls"),
    ]
}

#[tokio::test]
async fn delegation_fulfilled_by_child_sessions_then_resumes() -> Result<(), Box<dyn Error>> {
    use ratom::{ExternalRequest, Origin, Outcome, StopReason};
    let store = FileSessionStore::at(tmp_root("delegation"));
    let mut parent = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("lead".into()),
        None,
        None,
    )?;

    let lead = Planner::new(vec![
        hand_off(
            "call-1",
            json!([
                {"id": "a", "prompt": "查一下价格"},
                {"id": "b", "prompt": "查一下库存"}
            ]),
        ),
        vec![Chunk::Content("两件事都问清了".into()), done("stop")],
    ]);
    let out = parent
        .run(
            Agent::ask("分头去问")
                .tool(DelegateStub)
                .llm(lead.clone()),
        )
        .await?;

    // 兑现的输入只有这张单据：任务清单与 call_id
    let Outcome::Stopped {
        reason: StopReason::Delegated,
        request: Some(ExternalRequest::Delegate(req)),
        ..
    } = &out
    else {
        panic!("委派应停下来交单: {out:?}");
    };
    let fork_point = parent.state().seq();
    assert_eq!(req.tasks.len(), 2);

    // 宿主按任务起子会话，并行跑完。子会话归属只记子侧。
    let mut answers = Vec::new();
    for task in req.tasks.clone() {
        let mut child = store.create(
            Identity::Agent("lead".into()),
            Identity::Agent("worker".into()),
            None,
            Some(Origin {
                parent: parent.id().clone(),
                from: fork_point,
            }),
        )?;
        let worker = Scripted::new(vec!["价格 42", "库存 7"]);
        let out = child
            .run(Agent::ask(task.prompt.clone()).llm(worker))
            .await?;
        answers.push(format!(
            "{}: {}",
            task.id,
            out.answer().unwrap_or("没答上来")
        ));
    }
    assert_eq!(store.children(parent.id())?.len(), 2, "子会话可回扫出来");
    for child_id in store.children(parent.id())? {
        let child = store.open(child_id.as_str())?;
        let origin = child.origin().expect("子会话记录来处");
        assert_eq!(origin.parent, *parent.id());
        assert_eq!(origin.from, fork_point);
    }

    // 写回一条汇总工具结果，带结果重起；起点就是会话现有前缀
    parent.admit(&Message::tool(&req.tool_call_id, answers.join("；")))?;
    let mut resume = Agent::resume(parent.load()?);
    resume = resume.llm(lead.clone());
    let final_out = parent.run(resume).await?;
    assert_eq!(final_out.answer(), Some("两件事都问清了"));

    // 落盘内容：委派轮的工具结果已补上，父线自洽
    let text = fs::read_to_string(parent.path())?;
    assert!(text.contains("价格 42"), "汇总结果进了消息线: {text}");
    assert_eq!(store.open(parent.id().as_str())?.turns().len(), 2);

    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 视图只认最后一条 `base`：前面的游标记录不生效。
#[tokio::test]
async fn last_base_wins() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("last-base"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二"]);
    session.run(Agent::ask("问一").llm(llm.clone())).await?;
    session.run(Agent::ask("问二").llm(llm.clone())).await?;
    let path = session.path().to_path_buf();

    let mut text = fs::read_to_string(&path)?;
    text.push_str("{\"t\":\"base\",\"v\":1,\"at\":1,\"seq\":2,\"brief\":\"旧的\"}\n");
    text.push_str("{\"t\":\"base\",\"v\":1,\"at\":2,\"seq\":4,\"brief\":\"新的\"}\n");
    fs::write(&path, text)?;

    let reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.window().base, 4);
    assert_eq!(reopened.window().brief.as_deref(), Some("新的"));
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 回收跨过压缩点时视图回到全量；`spent` 不减，`last_prompt_tokens` 归零。
#[tokio::test]
async fn rewind_before_base_restores_full_view() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("rewind-base"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二", "三"]).with_usage(Usage {
        prompt_tokens: 50,
        completion_tokens: 5,
        total_tokens: 55,
        ..Usage::default()
    });
    for q in ["问一", "问二", "问三"] {
        session.run(Agent::ask(q).llm(llm.clone())).await?;
    }
    let spent_before = session.usages().spent.total_tokens;
    assert!(session.usages().last_prompt_tokens.is_some());

    // 把游标推到第 2 条消息之后，再回收第 1 轮 —— 落点早于游标
    session.state_mut().set_window(4, Some(Arc::from("早前")));
    session.persist_window()?;
    let r = session.rewind(1)?;
    assert_eq!(r.effective, 1);
    assert_eq!(session.window().base, 2, "游标收到截断点上");
    assert_eq!(session.usages().spent.total_tokens, spent_before, "钱不退");
    assert!(session.usages().last_prompt_tokens.is_none(), "旧观测作废");

    // 磁盘上也一样
    let reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.window().base, 2);
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 端点不返回 usage：账本不假装知道，消息行仍不带用量键。
#[tokio::test]
async fn missing_usage_degrades_without_lying() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("no-usage"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["答"]);
    session.run(Agent::ask("问").llm(llm)).await?;

    assert!(session.usages().last_prompt_tokens.is_none());
    assert_eq!(session.usages().spent.total_tokens, 0);
    assert_eq!(session.turns().len(), 1);
    assert!(session.turns()[0].usage.is_none());
    let text = fs::read_to_string(session.path())?;
    assert!(!text.contains("\"usage\""), "msg 行不带用量: {text}");
    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 用量旁路不是会话：`*.usage.jsonl` 不得出现在列举与「最近一条」里。
#[tokio::test]
async fn usage_sidecar_is_not_a_session() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("sidecar"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["答"]).with_usage(Usage {
        prompt_tokens: 1,
        completion_tokens: 1,
        total_tokens: 2,
        ..Usage::default()
    });
    session.run(Agent::ask("问").llm(llm)).await?;

    let sidecar = session.path().with_extension("usage.jsonl");
    assert!(sidecar.exists(), "旁路应已随轮次写出");
    assert_eq!(store.list()?, vec![session.id().clone()], "只认真会话");
    assert_eq!(store.latest()?, Some(session.id().clone()));

    fs::remove_dir_all(store.root())?;
    Ok(())
}

/// 档案目录与工作区是两个参数：`workspace` 不是档案目录。
#[tokio::test]
async fn workspace_is_not_the_archive_dir() -> Result<(), Box<dyn Error>> {
    let root = tmp_root("workspace");
    let store = FileSessionStore::at(&root);
    let ws = PathBuf::from("/tmp/some-project");
    let session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        Some(ws.clone()),
        None,
    )?;

    assert_eq!(session.workspace(), Some(ws.as_path()));
    assert_ne!(session.workspace(), Some(root.as_path()));
    let reopened = store.open(session.id().as_str())?;
    assert_eq!(
        reopened.workspace(),
        Some(ws.as_path()),
        "工作区从 open 记录回来"
    );

    fs::remove_dir_all(&root)?;
    Ok(())
}

/// 从任意路径打开一个还不存在的文件：首次落盘先补 `open` 首行，而不是直接写 `msg`。
#[tokio::test]
async fn open_at_missing_file_writes_open_record_first() -> Result<(), Box<dyn Error>> {
    let root = tmp_root("lazy-open");
    let path = root.join("manual.jsonl");
    let mut session = ratom::FileSession::open_at(path.clone())?;

    let llm = Scripted::new(vec!["答"]);
    session.run(Agent::ask("问").llm(llm)).await?;

    let text = fs::read_to_string(&path)?;
    let first = text.lines().next().unwrap_or_default();
    assert!(first.contains("\"t\":\"open\""), "首行必须是 open: {first}");
    assert!(
        first.contains("\"responder\""),
        "身份要写在 open 里: {first}"
    );

    fs::remove_dir_all(&root)?;
    Ok(())
}

/// 跨进程：第二个进程拿不到同一会话的写者席位（`<id>.lock` 上的 flock）。
///
/// 子进程就是本测试二进制自己：带 `RATOM_LOCK_CHILD` 环境变量时只做「试着抢席位」这一步，
/// 抢到退出 1、被拒退出 0。
#[test]
fn writer_seat_is_exclusive_across_processes() -> Result<(), Box<dyn Error>> {
    if let Ok(path) = std::env::var("RATOM_LOCK_CHILD") {
        let got = ratom::FileSession::open_at(PathBuf::from(path)).is_ok();
        // 留一句标记：父进程据此确认子进程真的跑到了这一步，而不是 libtest 一个用例都没选中。
        eprintln!(
            "child-lock-probe: {}",
            if got { "acquired" } else { "refused" }
        );
        std::process::exit(if got { 1 } else { 0 });
    }

    let root = tmp_root("seat");
    let store = FileSessionStore::at(root.clone());
    let writer = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;

    let out = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "writer_seat_is_exclusive_across_processes",
            "--nocapture",
        ])
        .env("RATOM_LOCK_CHILD", writer.path())
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("child-lock-probe: refused"),
        "子进程没跑到抢席位那一步，这条测试等于没跑；stderr={stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "子进程不该抢到写者席位；stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout),
    );

    drop(writer);
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// 写者与只读视图可以同时存在：写者照常写，视图只读，视图上任何写都被拒。
#[tokio::test]
async fn snapshot_view_reads_alongside_the_writer_but_refuses_to_write()
-> Result<(), Box<dyn Error>> {
    let root = tmp_root("snapshot");
    let store = FileSessionStore::at(root.clone());
    let mut writer = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = writer.path().to_path_buf();
    let llm = Scripted::new(vec!["一"]);
    writer.run(Agent::ask("问").llm(llm)).await?;

    let mut view = ratom::FileSession::open_snapshot(path.clone())?;
    assert!(view.is_readonly());
    assert_eq!(
        view.load()?.len(),
        Session::load(&mut writer)?.len(),
        "视图要看到写者已提交的消息"
    );

    // 三个写口都必须在只读视图上被拒，而不是只挡住 `append`。
    let err = Session::append(&mut view, &Message::user("偷偷写")).unwrap_err();
    assert!(err.to_string().contains("只读视图"), "append 应被拒: {err}");
    assert!(Session::set_title(&mut view, Some("改名".into())).is_err());
    assert!(view.truncate_files(0, 0).is_err());

    // 写者仍然能写：视图不是第二把锁。
    let before = fs::read_to_string(&path)?.lines().count();
    Session::append(&mut writer, &Message::user("照常写"))?;
    let after = fs::read_to_string(&path)?.lines().count();
    assert_eq!(after, before + 1, "写者应追加一行，且只追加一行");

    drop(view);
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// `ref` 落在 `base` 之前被忽略；落在视图内按 `status` 渲染（摘要与占位两种形态）。
#[tokio::test]
async fn ref_renders_inside_the_view_and_is_ignored_before_base() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("ref"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let llm = Scripted::new(vec!["一", "二"]);
    session.run(Agent::ask("问一").llm(llm.clone())).await?;
    session.run(Agent::ask("问二").llm(llm.clone())).await?;

    // 游标移到第 2 条消息（问二），两条替换都追加在这之后
    session
        .state_mut()
        .set_window(2, Some(Arc::from("前面聊过两轮")));
    session.persist_window()?;

    // 一、整段在 base 之前：忽略
    session.append_ref(RefNode {
        span: (0, 1),
        into: SessionId::from_string("child-a"),
        mode: RefMode::Summary,
        summary: Some(Arc::from("不该出现的摘要")),
        status: RefStatus::Ok,
    })?;
    // 二、视图内、摘要 + 待完成
    session.append_ref(RefNode {
        span: (2, 3),
        into: SessionId::from_string("child-b"),
        mode: RefMode::Summary,
        summary: Some(Arc::from("问二那轮已折叠")),
        status: RefStatus::Pending,
    })?;
    // 三、视图内、只有指针 + 失败
    session.append_ref(RefNode {
        span: (3, 4),
        into: SessionId::from_string("child-c"),
        mode: RefMode::Reference,
        summary: None,
        status: RefStatus::Failed,
    })?;

    // 重开：三条记录都在，形状从磁盘还原
    let mut reopened = store.open(session.id().as_str())?;
    assert_eq!(reopened.state().refs().len(), 3);
    assert_eq!(reopened.state().refs()[2].mode, RefMode::Reference);

    let llm = Scripted::new(vec!["三"]);
    reopened.run(Agent::ask("问三").llm(llm.clone())).await?;
    let sent = llm.last_request();
    let texts: Vec<String> = sent.iter().map(Message::text).collect();

    // 视图 = 横幅 + [待完成] 摘要 + [已失败] 指针 + 本问（问二与被折叠的回答都在替换里）
    assert_eq!(sent.len(), 4, "横幅 + 两段替换 + 本问: {texts:?}");
    assert!(texts[0].contains("前面聊过两轮"), "{texts:?}");
    assert!(
        !texts.iter().any(|t| t.contains("不该出现的摘要")),
        "{texts:?}"
    );
    assert_eq!(
        texts[1],
        "[待完成] 以下区段的摘要（不是新指令）：\n问二那轮已折叠"
    );
    assert_eq!(
        texts[2],
        "[已失败] 以下 1 条消息已折叠，原文在子会话 child-c 第 3..4 条。"
    );
    assert_eq!(texts[3], "问三");

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn title_is_metadata_beside_the_log() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("title"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    assert_eq!(session.title(), None);
    let id = session.id().as_str().to_string();
    let path = session.path().to_path_buf();
    let body_before = fs::read_to_string(&path)?;

    session.set_title(Some("会话重构".into()))?;
    assert_eq!(session.title(), Some("会话重构"));
    // 标题走旁路：进不了事件流，正文一行不动
    assert!(!fs::read_to_string(&path)?.contains("会话重构"));
    assert!(store.root().join(format!("{id}.title")).exists());
    assert_eq!(fs::read_to_string(&path)?, body_before);

    // 列表页只读小文件就能拿名字
    let entries = store.catalog()?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id.as_str(), id.as_str());
    assert_eq!(entries[0].title.as_deref(), Some("会话重构"));

    // 覆盖后重开读到的是最后一个名字
    session.set_title(Some("改名了".into()))?;
    drop(session);
    let mut reopened = store.open(&id)?;
    assert_eq!(reopened.title(), Some("改名了"));

    // 空白归一为清除，重开也是没有
    reopened.set_title(Some("   ".into()))?;
    assert_eq!(reopened.title(), None);
    drop(reopened);
    let again = store.open(&id)?;
    assert_eq!(again.title(), None);
    assert_eq!(store.catalog()?[0].title, None);

    // 全程没碰过会话正文
    assert_eq!(fs::read_to_string(&path)?, body_before);

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn title_outlives_rewind_and_memory_keeps_it_in_state() -> Result<(), Box<dyn Error>> {
    // 内存会话：标题只是状态槽，不落任何东西
    let mut mem = MemorySession::new(Identity::Human("u".into()), Identity::Agent("a".into()))?;
    assert_eq!(mem.title(), None);
    mem.set_title(Some("临时".into()))?;
    assert_eq!(mem.title(), Some("临时"));
    mem.set_title(None)?;
    assert_eq!(mem.title(), None);

    // 文件会话：回收删轮次，标题不被一起删
    let store = FileSessionStore::at(tmp_root("title-rewind"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let id = session.id().as_str().to_string();
    let llm = Scripted::new(vec!["一", "二"]);
    session.run(Agent::ask("问一").llm(llm.clone())).await?;
    session.set_title(Some("留着".into()))?;
    session.run(Agent::ask("问二").llm(llm.clone())).await?;

    let rewind = session.rewind(0)?;
    assert_eq!(rewind.dropped_turns, 2);
    assert_eq!(session.title(), Some("留着"));
    drop(session);

    let mut reopened = store.open(&id)?;
    assert!(reopened.load()?.is_empty());
    assert_eq!(reopened.title(), Some("留着"));

    fs::remove_dir_all(store.root())?;
    Ok(())
}

#[tokio::test]
async fn broken_title_sidecar_degrades_to_none() -> Result<(), Box<dyn Error>> {
    // 旁路损坏只降级：标题读不出来，会话照常打开、照常列举
    let store = FileSessionStore::at(tmp_root("title-broken"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let id = session.id().as_str().to_string();
    session
        .run(Agent::ask("问").llm(Scripted::new(vec!["答"])))
        .await?;
    fs::write(session.path().with_extension("title"), [0xff, 0xfe, 0x00])?;
    drop(session);

    let reopened = store.open(&id)?;
    assert_eq!(reopened.title(), None);
    let listed = store.catalog()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, None);

    fs::remove_dir_all(store.root())?;
    Ok(())
}

// ─────────────────────────── 图片：档案只存路径 ───────────────────────────
/// 测试侧的最小 base64 编码（内核那份不对外暴露，这里不引入依赖自己算）。
fn top_level_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

use ratom::{Part, Role};

fn tiny_png() -> Vec<u8> {
    // 1x1 透明 PNG，够真实也够小。
    const B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let mut out = Vec::new();
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut buf = 0u32;
    let mut bits = 0;
    for ch in B64.bytes() {
        if ch == b'=' {
            break;
        }
        let Some(v) = table.iter().position(|c| *c == ch) else {
            continue;
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

#[tokio::test]
async fn inline_images_spill_into_files_on_append() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("images-spill"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let path = session.path().to_path_buf();
    let png = tiny_png();
    let b64 = top_level_b64(&png);
    session.append(&Message::images(vec![Part::Image {
        mime: "image/png".into(),
        data: b64.clone().into(),
        detail: Some("high".into()),
    }]))?;

    let text = fs::read_to_string(&path)?;
    assert!(
        !text.contains(b64.as_str()),
        "档案不得存 base64，否则会话文件会被图片撑爆: {text}"
    );
    assert!(text.contains("\"image_file\""), "应改写成路径引用: {text}");

    // 图片文件落在与档案同级的 images/ 里，内容就是那份字节
    let images = path.parent().unwrap().join("images");
    let files: Vec<_> = fs::read_dir(&images)?.filter_map(Result::ok).collect();
    assert_eq!(files.len(), 1, "一张图一个文件");
    let body = fs::read(files[0].path())?;
    assert_eq!(body, png, "落盘的必须逐字节等于原文");

    // 重新打开：内存里也是路径形态（内存与磁盘同一份形态）
    let mut reopened = store.open(session.id().as_str())?;
    let history = reopened.load()?;
    assert!(matches!(
        &history[0].content[0],
        Part::ImageFile { mime, detail, .. }
            if mime.as_ref() == "image/png" && detail.as_deref() == Some("high")
    ));
    Ok(())
}

#[tokio::test]
async fn image_files_are_resolved_before_the_request() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("images-resolve"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let dir = tmp_root("images-resolve-src");
    fs::create_dir_all(&dir)?;
    let src = dir.join("dot.png");
    fs::write(&src, tiny_png())?;
    session.append(&Message::images(vec![Part::ImageFile {
        mime: "image/png".into(),
        detail: None,
        path: src.display().to_string().into(),
    }]))?;

    // 「原封不动重发一次」＝ 不带新问题、只带历史续跑
    let llm = Scripted::new(vec!["收到"]);
    session
        .run(Agent::resume(Vec::<Message>::new()).llm(llm.clone()))
        .await?;

    let sent = llm.last_request();
    let base64 = match &sent[0].content[0] {
        Part::Image { mime, data, .. } => {
            assert_eq!(mime.as_ref(), "image/png");
            data.to_string()
        }
        other => panic!("发送前必须读回内联，得到 {other:?}"),
    };
    assert!(!base64.is_empty(), "读回的图片不得为空");
    Ok(())
}

#[tokio::test]
async fn missing_image_file_degrades_to_a_text_placeholder() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("images-missing"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let missing = std::env::temp_dir().join("ratom-not-here.png");
    let _ = fs::remove_file(&missing);
    session.append(&Message::images(vec![Part::ImageFile {
        mime: "image/png".into(),
        detail: None,
        path: missing.display().to_string().into(),
    }]))?;

    let llm = Scripted::new(vec!["看到了占位"]);
    session
        .run(Agent::resume(Vec::<Message>::new()).llm(llm.clone()))
        .await?;
    let sent = llm.last_request();
    let plain = sent[0].text();
    assert!(
        plain.contains("[图片已失效") && plain.contains("ratom-not-here.png"),
        "文件没了要降级成占位而不是报错: {plain}"
    );
    Ok(())
}

#[tokio::test]
async fn attached_user_image_is_committed_as_a_path_reference() -> Result<(), Box<dyn Error>> {
    let store = FileSessionStore::at(tmp_root("images-attach"));
    let mut session = store.create(
        Identity::Human("ray".into()),
        Identity::Agent("a".into()),
        None,
        None,
    )?;
    let dir = tmp_root("images-attach-src");
    fs::create_dir_all(&dir)?;
    let src = dir.join("ask.png");
    fs::write(&src, tiny_png())?;

    let llm = Scripted::new(vec!["这图不错"]);
    session
        .run(Agent::ask("看这张").image(src.clone()).llm(llm.clone()))
        .await?;

    let path = session.path().to_path_buf();
    let text = fs::read_to_string(&path)?;
    assert!(
        text.contains(&src.display().to_string()),
        "附件的图要随首问落档（路径引用），追问时才不用重新附着: {text}"
    );
    assert!(
        !text.contains("iVBORw0KGgo"),
        "附件图同样不落 base64: {text}"
    );

    // 首次请求里图片与问题同一条消息
    let first = llm.requests().first().cloned().unwrap_or_default();
    let user = first.iter().find(|m| m.role == Role::User).unwrap();
    assert!(
        user.content
            .iter()
            .any(|p| p.image_mime() == Some("image/png"))
    );
    Ok(())
}
