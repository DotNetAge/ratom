//! Ask 型子代理编排：父会话在本轮里等齐 worker，汇总成一条 `tool_result` 继续。
//!
//! 适用面（选它之前先确认三条）：单前台宿主；没有全局名额墙，或允许父会话在等待期间让位；
//! 子任务结论**必须**回到同一轮才能继续。三条里只要有一条指向另一侧，就该用姊妹包
//! `ratom-dispatchers`（派单即回执、结论事后由看护带回）。
//!
//! 工具面四件，一个动词一件：`spawn_agent`（起、拿句柄）、`wait_agent`（在本轮里等，
//! 必须给 `timeout_ms`）、`send_input`（回它的问题/追加指令）、`close_agent`（收掉）。
//! 它们都**不发内核单据**：父本轮阻塞在工具里，等齐后结论作为一条 `tool_result` 回灌。
//!
//! 本包只做编排：等谁、等多久、怎么把结论讲成一段话。凡是要碰会话本身（怎么建、怎么跑、
//! 怎么读状态、什么时候释放）都经 [`AgentHost`] 回到宿主。内核 `ratom` 只提供委派单据，
//! 不认识「等」或「不等」。**一个宿主只装本包或 `ratom-dispatchers` 之一**，运行期不能切。

mod handle;
mod host;
mod report;
/// 本轮在册的句柄：模型说「等齐」时不必再把 id 抄一遍。
pub mod roster;
mod tools;

pub use handle::AgentHandle;
pub use host::{AgentDone, AgentHost, WorkerStatus};
pub use roster::Roster;
pub use tools::{CloseTool, SendTool, SpawnTool, WaitTool, install};

/// 四个工具的定义（上下文统计与装配必须同一份定义）。
pub fn specs(lang: ratom::Lang) -> Vec<ratom::ToolSpec> {
    tools::specs(lang)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use ratom::{Lang, RunCx, Tool};
    use serde_json::json;

    /// 一条假子会话的剧本：等几片、最后是什么结局。
    #[derive(Clone)]
    enum Fate {
        Finish(String),
        Fail(String),
        Ask(String),
        Never,
    }

    struct Script {
        slices_left: u32,
        fate: Fate,
        status: WorkerStatus,
    }

    #[derive(Default)]
    struct Inner {
        agents: BTreeMap<String, Script>,
        /// 已预置的剧本条数（剧本按 spawn 顺序排队）。
        presets: usize,
        /// (task id, fork_turns)：派单时宿主实际收到的东西。
        spawns: Vec<(String, u32)>,
        sent: Vec<(String, String)>,
    }

    /// 假宿主：不碰任何真实会话，只按剧本推进状态。
    struct FakeHost {
        inner: Mutex<Inner>,
    }

    impl FakeHost {
        fn new() -> Self {
            Self {
                inner: Mutex::new(Inner::default()),
            }
        }

        fn state(&self) -> MutexGuard<'_, Inner> {
            self.inner.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// 按 spawn 顺序预置一条子会话的剧本（第 n 个 spawn 用第 n 个剧本）。
        fn script(&self, fate: Fate, slices: u32) {
            let mut inner = self.state();
            let id = format!("h{}", inner.presets + 1);
            inner.presets += 1;
            inner.agents.insert(
                id,
                Script {
                    slices_left: slices,
                    fate,
                    status: WorkerStatus::Running,
                },
            );
        }
    }

    #[async_trait::async_trait]
    impl AgentHost for FakeHost {
        async fn spawn(
            &self,
            _parent: &str,
            task: &ratom::DelegatedTask,
            fork_turns: u32,
        ) -> Result<AgentHandle, String> {
            let mut inner = self.state();
            inner.spawns.push((task.id.clone(), fork_turns));
            // 剧本按 spawn 顺序取：没预置的就是「一直跑」。
            let id = format!("h{}", inner.spawns.len());
            let (slices, fate) = inner
                .agents
                .get(&id)
                .map(|s| (s.slices_left, s.fate.clone()))
                .unwrap_or((u32::MAX, Fate::Never));
            inner.agents.insert(
                id.clone(),
                Script {
                    slices_left: slices,
                    fate,
                    status: WorkerStatus::Running,
                },
            );
            Ok(AgentHandle::new(id))
        }

        async fn send(&self, handle: &AgentHandle, input: &str) -> Result<(), String> {
            let mut inner = self.state();
            let Some(script) = inner.agents.get_mut(handle.as_str()) else {
                return Err("没有这条句柄".to_string());
            };
            if script.status == WorkerStatus::Closed {
                return Err("它已经收掉了".to_string());
            }
            script.slices_left = 1;
            inner.sent.push((handle.to_string(), input.to_string()));
            Ok(())
        }

        async fn wait(
            &self,
            handles: &[AgentHandle],
            timeout: Duration,
        ) -> Result<Vec<AgentDone>, String> {
            // 一片 = 最多 20ms，够让「等齐」在测试里快进。
            tokio::time::sleep(timeout.min(Duration::from_millis(20))).await;
            let mut inner = self.state();
            let mut out = Vec::with_capacity(handles.len());
            for handle in handles {
                let Some(script) = inner.agents.get_mut(handle.as_str()) else {
                    out.push(AgentDone::new(handle.clone(), WorkerStatus::Closed));
                    continue;
                };
                if script.slices_left > 0 && script.status == WorkerStatus::Running {
                    script.slices_left -= 1;
                }
                if script.slices_left == 0 && script.status == WorkerStatus::Running {
                    script.status = match &script.fate {
                        Fate::Finish(_) => WorkerStatus::Done,
                        Fate::Fail(_) => WorkerStatus::Failed,
                        Fate::Ask(_) => WorkerStatus::NeedsInput,
                        Fate::Never => WorkerStatus::Running,
                    };
                }
                let mut done = AgentDone::new(handle.clone(), script.status);
                match &script.fate {
                    Fate::Finish(a) if script.status == WorkerStatus::Done => {
                        done = done.with_answer(a.clone());
                    }
                    Fate::Fail(r) if script.status == WorkerStatus::Failed => {
                        done = done.with_reason(r.clone());
                    }
                    Fate::Ask(q) if script.status == WorkerStatus::NeedsInput => {
                        done = done.with_question(q.clone());
                    }
                    _ => {}
                }
                out.push(done);
            }
            Ok(out)
        }

        async fn close(&self, handle: &AgentHandle) -> Result<(), String> {
            let mut inner = self.state();
            let Some(script) = inner.agents.get_mut(handle.as_str()) else {
                return Err("没有这条句柄".to_string());
            };
            script.status = WorkerStatus::Closed;
            Ok(())
        }
    }

    fn wired(fake: &Arc<FakeHost>) -> (SpawnTool, WaitTool, SendTool, CloseTool, Roster) {
        let host: Arc<dyn AgentHost> = fake.clone();
        let weak = Arc::downgrade(&host);
        let roster = Roster::new();
        (
            SpawnTool::new(weak.clone(), "parent-1", roster.clone()),
            WaitTool::new(weak.clone(), roster.clone()),
            SendTool::new(weak.clone()),
            CloseTool::new(weak, roster.clone()),
            roster,
        )
    }

    fn zh() -> RunCx {
        RunCx::detached(Lang::Zh)
    }

    async fn text_of(tool: &dyn Tool, args: serde_json::Value) -> String {
        let cx = zh();
        tool.execute(&cx, args).await.unwrap().text
    }

    #[tokio::test]
    async fn spawn_returns_handles_and_hands_fork_turns_to_the_host() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Finish("答案一".into()), 1);
        fake.script(Fate::Finish("答案二".into()), 1);
        let (spawn, _wait, _send, _close, roster) = wired(&fake);

        let text = text_of(
            &spawn,
            json!({"tasks": [{"id": "甲", "prompt": "做甲"}, {"id": "乙", "prompt": "做乙"}], "fork_turns": 3}),
        )
        .await;
        assert!(text.contains("`甲` → 句柄 `h1`"), "{text}");
        assert!(text.contains("`乙` → 句柄 `h2`"), "{text}");
        assert!(
            text.contains("wait_agent"),
            "回执要指出下一步怎么拿结论：{text}"
        );
        assert_eq!(roster.len(), 2);
        let spawns = fake.state().spawns.clone();
        assert_eq!(spawns, vec![("甲".to_string(), 3), ("乙".to_string(), 3)]);
    }

    #[tokio::test]
    async fn wait_joins_both_and_puts_every_conclusion_in_one_reply() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Finish("甲说完了".into()), 2);
        fake.script(Fate::Finish("乙说完了".into()), 4);
        let (spawn, wait, _send, _close, _roster) = wired(&fake);
        text_of(
            &spawn,
            json!({"tasks": [{"id": "甲", "prompt": "x"}, {"id": "乙", "prompt": "y"}]}),
        )
        .await;

        let text = text_of(&wait, json!({"timeout_ms": 5000})).await;
        assert!(text.contains("都落定了"), "{text}");
        assert!(text.contains("甲说完了"), "{text}");
        assert!(text.contains("乙说完了"), "{text}");
    }

    #[tokio::test]
    async fn wait_deadline_returns_running_state_not_a_failure() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Never, u32::MAX);
        let (spawn, wait, _send, _close, _roster) = wired(&fake);
        text_of(&spawn, json!({"tasks": [{"id": "慢", "prompt": "x"}]})).await;

        let started = Instant::now();
        let text = text_of(&wait, json!({"timeout_ms": 1000})).await;
        assert!(
            started.elapsed() >= Duration::from_millis(1000),
            "必须真等满 timeout"
        );
        assert!(text.contains("还没齐"), "{text}");
        assert!(text.contains("还在跑"), "{text}");
        assert!(text.contains("接着等"), "要告诉模型这不是结论：{text}");
    }

    #[tokio::test]
    async fn a_child_asking_a_question_comes_back_before_the_deadline() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Ask("要不要连生产库？".into()), 1);
        let (spawn, wait, _send, _close, _roster) = wired(&fake);
        text_of(&spawn, json!({"tasks": [{"id": "问", "prompt": "x"}]})).await;

        let started = Instant::now();
        let text = text_of(&wait, json!({"timeout_ms": 30_000})).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "有人在问就该早回"
        );
        assert!(text.contains("要不要连生产库？"), "{text}");
        assert!(text.contains("send_input"), "{text}");
    }

    #[tokio::test]
    async fn failed_worker_reports_the_reason() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Fail("模型 429".into()), 1);
        let (spawn, wait, _send, _close, _roster) = wired(&fake);
        text_of(&spawn, json!({"tasks": [{"id": "崩", "prompt": "x"}]})).await;

        let text = text_of(&wait, json!({"timeout_ms": 2000})).await;
        assert!(text.contains("没跑完：模型 429"), "{text}");
    }

    #[tokio::test]
    async fn send_input_delivers_and_unknown_handle_is_an_error() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Finish("好".into()), 1);
        let (spawn, _wait, send, _close, _roster) = wired(&fake);
        text_of(&spawn, json!({"tasks": [{"id": "a", "prompt": "x"}]})).await;

        let text = text_of(&send, json!({"handle": "h1", "input": "同意，继续"})).await;
        assert!(text.contains("h1"), "{text}");
        assert_eq!(
            fake.state().sent.clone(),
            vec![("h1".to_string(), "同意，继续".to_string())]
        );

        let cx = zh();
        let err = send
            .execute(&cx, json!({"handle": "没这条", "input": "喂"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("没有这条句柄"), "{err}");
    }

    #[tokio::test]
    async fn close_all_clears_the_roster_and_empty_wait_says_so() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Never, u32::MAX);
        fake.script(Fate::Never, u32::MAX);
        let (spawn, wait, _send, close, roster) = wired(&fake);
        text_of(
            &spawn,
            json!({"tasks": [{"id": "a", "prompt": "x"}, {"id": "b", "prompt": "y"}]}),
        )
        .await;

        let text = text_of(&close, json!({"all": true})).await;
        assert!(text.contains("收掉了"), "{text}");
        assert!(roster.is_empty());

        let text = text_of(&wait, json!({"timeout_ms": 1000})).await;
        assert!(text.contains("没有可等的句柄"), "{text}");
    }

    #[tokio::test]
    async fn wait_without_handles_waits_the_whole_roster() {
        let fake = Arc::new(FakeHost::new());
        fake.script(Fate::Finish("一".into()), 1);
        fake.script(Fate::Finish("二".into()), 1);
        fake.script(Fate::Finish("三".into()), 1);
        let (spawn, wait, _send, _close, _roster) = wired(&fake);
        text_of(
            &spawn,
            json!({"tasks": [{"id": "a", "prompt": "1"}, {"id": "b", "prompt": "2"}, {"id": "c", "prompt": "3"}]}),
        )
        .await;

        let text = text_of(&wait, json!({"timeout_ms": 3000})).await;
        for answer in ["一", "二", "三"] {
            assert!(text.contains(answer), "缺了 {answer}：{text}");
        }
    }

    #[tokio::test]
    async fn wait_rejects_a_missing_timeout() {
        let fake = Arc::new(FakeHost::new());
        let (_spawn, wait, _send, _close, _roster) = wired(&fake);
        let cx = zh();
        let err = wait.execute(&cx, json!({})).await.unwrap_err();
        assert!(err.to_string().contains("timeout_ms"), "{err}");
    }

    #[tokio::test]
    async fn spawn_reports_when_nothing_could_start() {
        struct DeadHost;
        #[async_trait::async_trait]
        impl AgentHost for DeadHost {
            async fn spawn(
                &self,
                _parent: &str,
                _task: &ratom::DelegatedTask,
                _fork_turns: u32,
            ) -> Result<AgentHandle, String> {
                Err("名额已满".to_string())
            }
            async fn send(&self, _handle: &AgentHandle, _input: &str) -> Result<(), String> {
                Ok(())
            }
            async fn wait(
                &self,
                _handles: &[AgentHandle],
                _timeout: Duration,
            ) -> Result<Vec<AgentDone>, String> {
                Ok(Vec::new())
            }
            async fn close(&self, _handle: &AgentHandle) -> Result<(), String> {
                Ok(())
            }
        }
        let host: Arc<dyn AgentHost> = Arc::new(DeadHost);
        let weak = Arc::downgrade(&host);
        let roster = Roster::new();
        let spawn = SpawnTool::new(weak, "p", roster.clone());
        let cx = zh();
        let err = spawn
            .execute(&cx, json!({"tasks": [{"id": "a", "prompt": "x"}]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("一条子会话都没起来"), "{err}");
        assert!(err.to_string().contains("名额已满"), "{err}");
        assert!(roster.is_empty());
    }

    #[test]
    fn specs_are_bilingual_and_stable() {
        let zh: Vec<String> = specs(Lang::Zh).into_iter().map(|s| s.name).collect();
        let en: Vec<String> = specs(Lang::En).into_iter().map(|s| s.name).collect();
        assert_eq!(zh, en);
        let zh_desc = tools::spawn_spec(Lang::Zh).description;
        let en_desc = tools::spawn_spec(Lang::En).description;
        assert_ne!(zh_desc, en_desc);
    }
}
