//! Tell 型子代理编排：`subagent` 派单当场回执，父会话不等待，结论由完成看护带回。
//!
//! 适用面（选它之前先确认）：长时运行、多会话并发的宿主，必须给所有会话一个公平名额上限，
//! 子任务结论可以晚一轮回来。反过来说，结论必须回到**同一轮**才能继续的宿主不该选它
//! ——那属于姊妹包 `ratom-workers`。**一个宿主只装一种**，运行期不能切。
//!
//! 本包只做编排：账本、回执文案、收割措辞、看护条件。凡是要碰会话本身（怎么建、怎么跑、
//! 怎么读历史、名额怎么给）都经 [`DispatchHost`] 回到宿主。内核 `ratom` 只提供委派单据，
//! 不认识「等」或「不等」。

mod dispatch;
mod harvest;
mod host;
/// 账本：宿主要给 `session.children` 之类只读查询时直接用，不必自己解析。
pub mod ledger;
mod text;
mod tools;
mod watch;

pub use dispatch::dispatch;
pub use harvest::harvest;
pub use host::{ChildFacts, DispatchHost, HarvestRequest, Spawned, Wake};
pub use ledger::ChildRecord;
pub use tools::{collect_result_spec, install, subagent_spec};
pub use watch::watch;

/// 内核 `Toolkit` 之外、本包提供的全部工具定义（`subagent` 与 `collect_result`）。
///
/// 两件的描述与参数都不依赖实例——统计上下文时按这一份算，不要漏算 `collect_result`。
pub fn specs(lang: ratom::Lang) -> Vec<ratom::ToolSpec> {
    vec![subagent_spec(lang), collect_result_spec(lang)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ratom::{DelegatedTask, Lang};

    #[derive(Default)]
    struct Inner {
        spawned: Vec<(String, String)>,
        facts: BTreeMap<String, ChildFacts>,
        running: Vec<String>,
        queued: Vec<String>,
        appended: Vec<(String, String)>,
        woken: Vec<String>,
        parent: Option<String>,
    }

    /// 一张桌面型的假宿主：不排队、名额无限，只记账。
    struct FakeHost {
        dir: PathBuf,
        inner: Mutex<Inner>,
    }

    impl FakeHost {
        fn new(tag: &str) -> Arc<Self> {
            let dir = std::env::temp_dir().join(format!("ratom-disp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Arc::new(Self {
                dir,
                inner: Mutex::new(Inner::default()),
            })
        }
    }

    #[async_trait::async_trait]
    impl DispatchHost for FakeHost {
        async fn spawn(&self, parent: &str, task: &DelegatedTask) -> Result<Spawned, String> {
            let sid = format!("c-{}", task.id);
            self.inner
                .lock()
                .unwrap()
                .spawned
                .push((parent.to_string(), sid.clone()));
            Ok(Spawned {
                session: sid,
                queued: false,
            })
        }

        async fn child_facts(&self, sid: &str) -> Option<ChildFacts> {
            self.inner.lock().unwrap().facts.get(sid).cloned()
        }

        async fn is_running(&self, sid: &str) -> bool {
            self.inner.lock().unwrap().running.iter().any(|s| s == sid)
        }

        async fn is_queued(&self, sid: &str) -> bool {
            self.inner.lock().unwrap().queued.iter().any(|s| s == sid)
        }

        async fn parent_of(&self, sid: &str) -> Option<String> {
            self.inner
                .lock()
                .unwrap()
                .parent
                .clone()
                .or_else(|| Some(sid.to_string()))
        }

        async fn is_idle(&self, _sid: &str) -> bool {
            true
        }

        async fn ledger_dir(&self, _sid: &str) -> Option<PathBuf> {
            Some(self.dir.clone())
        }

        async fn append_assistant(&self, sid: &str, text: &str) -> bool {
            self.inner
                .lock()
                .unwrap()
                .appended
                .push((sid.to_string(), text.to_string()));
            true
        }

        async fn wake(&self, sid: &str) -> Wake {
            self.inner.lock().unwrap().woken.push(sid.to_string());
            Wake::Started
        }

        fn wait_budget(&self) -> Duration {
            Duration::from_millis(10)
        }
    }

    fn task(id: &str) -> DelegatedTask {
        DelegatedTask {
            id: id.to_string(),
            prompt: "自己去把事办了".to_string(),
            preset: None,
            budget: None,
        }
    }

    #[tokio::test]
    async fn dispatch_returns_receipts_and_writes_the_ledger() {
        let host = FakeHost::new("dispatch");
        let out = dispatch(host.as_ref(), "p1", vec![task("t1"), task("t2")], Lang::Zh).await;
        assert!(out.contains("`t1` → 会话 `c-t1`（已起跑）"), "{out}");
        assert!(out.contains("结论不在这里返回"), "{out}");
        let rows = ledger::read(&host.dir, "p1");
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].notified, "派单不该顺手算通知过");
        assert!(!rows[0].harvested);
    }

    #[tokio::test]
    async fn watch_notifies_once_and_brings_the_conclusion_along() {
        let host = FakeHost::new("watch");
        dispatch(host.as_ref(), "p1", vec![task("t1")], Lang::Zh).await;
        {
            let mut inner = host.inner.lock().unwrap();
            inner.facts.insert(
                "c-t1".into(),
                ChildFacts {
                    state: "stopped".into(),
                    answer: Some("结论：42".into()),
                    ..Default::default()
                },
            );
        }
        watch(host.as_ref(), "p1", Lang::Zh).await;
        {
            let inner = host.inner.lock().unwrap();
            assert_eq!(inner.appended.len(), 1, "一次派活只通知一次");
            let (to, text) = &inner.appended[0];
            assert_eq!(to, "p1");
            assert!(text.contains("结论：42"), "结论要随通知一起带回来：{text}");
            assert!(text.contains("我派出去的那 1 个子会话"), "{text}");
            assert_eq!(
                inner.woken,
                vec!["p1".to_string()],
                "通知完要把父会话捞回来"
            );
        }
        // 第二次走：账本已标 notified，什么都不做。
        watch(host.as_ref(), "p1", Lang::Zh).await;
        assert_eq!(host.inner.lock().unwrap().appended.len(), 1);
        let _ = std::fs::remove_dir_all(&host.dir);
    }

    #[tokio::test]
    async fn watch_waits_while_a_child_is_still_running() {
        let host = FakeHost::new("watch-running");
        dispatch(host.as_ref(), "p1", vec![task("t1")], Lang::Zh).await;
        host.inner.lock().unwrap().running.push("c-t1".into());
        watch(host.as_ref(), "p1", Lang::Zh).await;
        assert!(
            host.inner.lock().unwrap().appended.is_empty(),
            "还有子会话在跑就不能通知"
        );
    }

    #[tokio::test]
    async fn harvest_reports_progress_and_marks_collected() {
        let host = FakeHost::new("harvest");
        dispatch(host.as_ref(), "p1", vec![task("t1"), task("t2")], Lang::Zh).await;
        {
            let mut inner = host.inner.lock().unwrap();
            inner.facts.insert(
                "c-t1".into(),
                ChildFacts {
                    state: "stopped".into(),
                    answer: Some("头".repeat(9000)),
                    ..Default::default()
                },
            );
            // t2 还在跑：如实回报，不能当结论。
            inner.running.push("c-t2".into());
            inner.facts.insert(
                "c-t2".into(),
                ChildFacts {
                    state: "running".into(),
                    run_id: Some("r-7".into()),
                    ..Default::default()
                },
            );
        }
        let req = HarvestRequest::default();
        let out = harvest(host.as_ref(), "p1", req, Lang::Zh).await;
        assert!(out.contains("中间省略"), "长结论要掐头去尾保留两端：{out}");
        assert!(out.contains("· 还在跑"), "状态要说人话：{out}");
        assert!(out.contains("run `r-7`"), "在跑的那一轮要报出来：{out}");
        let rows = ledger::read(&host.dir, "p1");
        assert!(rows[0].harvested, "落定的那条算收过");
        assert!(!rows[1].harvested, "还在跑的那条不算收过");

        // 再收一次：默认只收没收过的，于是只剩还在跑的那条。
        let out = harvest(host.as_ref(), "p1", HarvestRequest::default(), Lang::Zh).await;
        assert!(out.contains("c-t2"), "{out}");
        assert!(!out.contains("c-t1"), "收过的不再重复：{out}");
        let _ = std::fs::remove_dir_all(&host.dir);
    }

    #[tokio::test]
    async fn harvest_reports_when_nothing_was_ever_delegated() {
        let host = FakeHost::new("harvest-empty");
        let out = harvest(host.as_ref(), "p1", HarvestRequest::default(), Lang::Zh).await;
        assert!(out.contains("还没派过子任务"), "{out}");
    }
}
