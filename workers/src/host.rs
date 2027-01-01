//! 宿主只做四件事：起一条、递一句话、等一批、收一条。
//!
//! 编排判断（等谁、等多久、什么时候回话、什么时候收掉）全在本包里；凡是碰到
//! 「会话怎么建、怎么跑、怎么读状态」的部分都通过 [`AgentHost`] 回到宿主。
//! 换一个宿主（本地进程、单进程多会话、桌面应用）只需要实现这一个 trait。

use std::time::Duration;

use async_trait::async_trait;
use ratom::DelegatedTask;

use crate::handle::AgentHandle;

/// 一条子会话当下的处境。**等到谁落定就是靠它判断的**，不存在第二条通道。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerStatus {
    /// 正在跑它自己那一轮。
    Running,
    /// 停在「等我回话」上（它问了问题、要授权）。它不会自己往下走，必须 `send_input`。
    NeedsInput,
    /// 跑完了，结论在 [`AgentDone::answer`]。
    Done,
    /// 没能跑完（模型/网络/工具失败）。原因在 [`AgentDone::reason`]。
    Failed,
    /// 已经收掉。之后 `send_input` 与 `wait` 都不该再把它算进来。
    Closed,
}

impl WorkerStatus {
    /// 是不是这一批的「终局」——`NeedsInput` **不算**：它在等人，不是跑完了。
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Closed)
    }

    /// 需要我（父会话）出手的那一种。
    pub fn needs_me(self) -> bool {
        matches!(self, Self::NeedsInput)
    }
}

/// 一次 `wait` 回来时，某条子会话的现场快照。
#[derive(Clone, Debug)]
pub struct AgentDone {
    pub handle: AgentHandle,
    pub status: WorkerStatus,
    /// 它停在什么问题上（`NeedsInput` 时才有）。
    pub question: Option<String>,
    /// 它说的最后一段话（`Done` 时就是结论）。
    pub answer: Option<String>,
    /// 为什么没跑完（`Failed` 时才有）。
    pub reason: Option<String>,
}

impl AgentDone {
    pub fn new(handle: impl Into<AgentHandle>, status: WorkerStatus) -> Self {
        Self {
            handle: handle.into(),
            status,
            question: None,
            answer: None,
            reason: None,
        }
    }

    pub fn with_answer(mut self, answer: impl Into<String>) -> Self {
        self.answer = Some(answer.into());
        self
    }

    pub fn with_question(mut self, question: impl Into<String>) -> Self {
        self.question = Some(question.into());
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

/// 宿主给本包的全部能力。**内核不认识它**，纯本包契约。
#[async_trait]
pub trait AgentHost: Send + Sync {
    /// 给 `parent` 起一条子会话：`task` 是它的第一件事。
    ///
    /// `fork_turns` 是「让它继承父会话最近 N 轮上下文」的请求；宿主不支持就按 0 处理，
    /// 不要报错——它是省 token 的便利，不是正确性条件。
    ///
    /// 返回即代表**这条子会话已经在跑**（本包不等它跑完；跑没跑完用 [`AgentHost::wait`] 看）。
    async fn spawn(
        &self,
        parent: &str,
        task: &DelegatedTask,
        fork_turns: u32,
    ) -> Result<AgentHandle, String>;

    /// 给一条已起的子会话递一句话：回答它的问题、追加指令、纠偏。
    ///
    /// 句柄不认识、会话已收掉，都回 `Err`（人能看懂的一句话）。
    async fn send(&self, handle: &AgentHandle, input: &str) -> Result<(), String>;

    /// 等这批里**任意一条有变化**，最多等 `timeout`。
    ///
    /// 契约两条，缺一不可：
    /// 1. **最迟 `timeout` 必须返回**（宿主自己保证，不许无限等）；
    /// 2. 返回的是**入参顺序**上每条子会话此刻的快照，不是「变了的那几条」——
    ///    包要拿全量快照判断「齐了没有」，缺项会被当成「还在跑」而误判。
    ///
    /// 早返回（有变化就先回）是本包的等待方式：包按小片反复调它，直到齐了或到点。
    async fn wait(
        &self,
        handles: &[AgentHandle],
        timeout: Duration,
    ) -> Result<Vec<AgentDone>, String>;

    /// 收掉一条子会话，释放它占的资源。收掉之后 `wait` 应回 [`WorkerStatus::Closed`]。
    ///
    /// 包在等不到、又不想再等时用它兜底：**父轮次不能被一条挂死的子会话钉住**。
    async fn close(&self, handle: &AgentHandle) -> Result<(), String>;
}
