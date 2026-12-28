//! 会话持久化契约：跨运行的增量落盘、system 不入会话、reasoning 剥离。
//!
//! 用脚本化 `Llm` 驱动同一个文件会话两次，断言磁盘上只有「已提交轮次」的增量。

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, ChatRequest, Chunk, FileSessionStore, Identity, Llm, LlmError, LlmStream, Message,
    RunCx, Session,
};

/// 按调用顺序返回预设回答，每次都带一段思考内容用于验证剥离。
struct Scripted {
    reply: &'static str,
    calls: AtomicUsize,
}

#[async_trait]
impl Llm for Scripted {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let first = self.calls.fetch_add(1, Ordering::Relaxed) == 0;
        let chunks = vec![
            Chunk::Thinking("内部推理".into()),
            Chunk::Content(if first { self.reply } else { "done" }.into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: None,
            },
        ];
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

/// 宿主逻辑：打开同一个会话，已有 system 时不再注。
async fn run_once(
    store: &FileSessionStore,
    id: &str,
    question: &str,
    reply: &'static str,
) -> Result<(), Box<dyn Error>> {
    let mut session = store.open(id)?;
    let has_system = session
        .load()?
        .first()
        .is_some_and(|m| matches!(m.role, ratom::Role::System));

    let mut agent = Agent::ask(question).llm(Scripted {
        reply,
        calls: AtomicUsize::new(0),
    });
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }
    session.run(agent).await?;
    Ok(())
}

fn tmp_root() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ratom-persist-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[tokio::test]
async fn session_appends_only_new_messages_across_runs() -> Result<(), Box<dyn Error>> {
    let root = tmp_root();
    let store = FileSessionStore::at(&root);
    let id = store
        .create(
            Identity::Human("user".into()),
            Identity::Agent("ratom".into()),
            None,
            None,
        )?
        .id()
        .as_str()
        .to_string();

    // ── 第一次运行：system 不入会话，落盘的是首问 + 回答 ──
    run_once(&store, &id, "第一问", "first").await?;
    let mut session = store.open(&id)?;
    let first = session.load()?;
    assert_eq!(first.len(), 2, "首轮应落盘 2 条: {first:?}");
    assert_eq!(first[0].text(), "第一问");
    assert_eq!(first[1].text(), "first");

    // ── 第二次运行：历史不得重复，只追加新问题与新回答 ──
    run_once(&store, &id, "第二问", "second").await?;
    let second = store.open(&id)?.load()?;
    assert_eq!(
        second.len(),
        4,
        "第二次运行应按增量落盘，实际 {} 条: {:?}",
        second.len(),
        second.iter().map(Message::text).collect::<Vec<_>>()
    );
    assert_eq!(second[2].text(), "第二问");
    assert_eq!(second[3].text(), "second");

    // 文件里不得出现 reasoning 字段名
    let raw = fs::read_to_string(root.join(format!("{id}.jsonl")))?;
    assert!(
        !raw.contains("reasoning"),
        "落盘文件不应含 reasoning: {raw}"
    );

    fs::remove_dir_all(&root)?;
    Ok(())
}
