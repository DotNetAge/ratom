//! 会话落盘：用库内 [`FileSession`] 跑一轮，跑完即落盘、下次从同一文件接着聊。
//!
//! ```bash
//! cargo run --example session -- 你好
//! cargo run --example session -- 接着说
//! ```
//!
//! 档案落在 `<cwd>/.agents/sessions`（[`FileSessionStore::default`]），续最近一条；目录里
//! 还没有会话就新开一条。这个例子演示的规则只有一条：**落盘是 [`Session`] 的职责，不是
//! 事件的职责**——内核在「这一轮确定成功」之后才调 `append`，所以文件里永远只有成功轮次。
//!
//! 两条由实现代劳、宿主不必再管：历史里已有 `system` 时不再注 system；`reasoning` 落盘即剥离。

use std::error::Error;

use ratom::{Agent, Bash, FileSessionStore, Identity, Outcome, Session};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let question = if words.is_empty() {
        "你好，请用一句话介绍你自己".to_string()
    } else {
        words.join(" ")
    };

    let store = FileSessionStore::default();
    let mut session = match store.latest()? {
        Some(id) => store.open(id.as_str())?,
        None => store.create(
            Identity::Human("user".into()),
            Identity::Agent("ratom".into()),
            Some(std::env::current_dir()?),
            None,
        )?,
    };

    // 界面上的名字：只在还没起名时设一次；改名用同一个方法，传 None 即清除。
    if session.title().is_none() {
        session.set_title(Some("会话示例".into()))?;
    }

    let has_system = session
        .load()?
        .first()
        .is_some_and(|m| matches!(m.role, ratom::Role::System));
    let mut agent = Agent::ask(question).tool(Bash::new());
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }

    let path = session.path().display().to_string();
    match session.run(agent).await? {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}\n\n[用量] {usage:?}\n[会话] {path}");
        }
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("需要回答: {req:?}"),
            (None, Some(reason)) => println!("中止: {reason}"),
            (None, None) => println!("已停止"),
        },
    }
    Ok(())
}
