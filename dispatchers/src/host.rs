//! 宿主只做四件事：派出去、报现场、写一句话、自己起一轮。
//!
//! 编排逻辑（账本、回执文案、收割措辞、看护何时把父会话叫回来）全在本包里；
//! 凡是碰到「会话怎么建、怎么跑、怎么读历史」的部分都通过 [`DispatchHost`] 回到宿主。
//! 这样换一个宿主（本地进程、服务、桌面应用）只需要实现这一个 trait。

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use ratom::DelegatedTask;

/// 派出去之后子会话「当下」的处境。**不是结果**：结果事后才有。
#[derive(Clone, Debug)]
pub struct Spawned {
    /// 子会话 id：模型拿到它就够，用它 `collect_result`。
    pub session: String,
    /// 建好了但没抢到 run 名额——诚实地说「在排队」，别让它看着像已经跑了。
    pub queued: bool,
}

/// 一条子会话的现场事实。
#[derive(Clone, Debug, Default)]
pub struct ChildFacts {
    /// 宿主自己的状态词（`running` / `stopped` / `failed` / `cancelled` / `answer`…）。
    pub state: String,
    /// 正在跑的那一轮 id。
    pub run_id: Option<String>,
    /// 停在「等回答」上时，那个问题的正文。
    pub question: Option<String>,
    /// 最后一段模型自己说的话（子会话的结论就在这儿）。
    pub answer: Option<String>,
    /// 终局原因（失败/取消的说明）。
    pub reason: Option<String>,
}

/// 宿主自己起一轮的结果。
#[derive(Clone, Debug)]
pub enum Wake {
    /// 已经起跑。
    Started,
    /// 名额没空出来，宿主已把它排进自己的起跑队列，稍后自动起（**不是失败**）。
    Queued,
    /// 起不来，附一句人能看懂的理由。
    Failed(String),
}

/// 收割请求：按任务号或按子会话号，挑一部分子会话把事实取回来。
#[derive(Clone, Debug, Default)]
pub struct HarvestRequest {
    pub task_ids: Vec<String>,
    pub session_ids: Vec<String>,
    /// 只在显式 `true` 时等落定；缺省「派发即回执」，绝不为一条挂死的子会话拖住父会话。
    pub wait: bool,
}

/// 宿主给编排包的全部能力。**内核不认识它**，纯本包契约。
#[async_trait]
pub trait DispatchHost: Send + Sync {
    /// 给 `parent` 派一条子任务：建会话（不保证已起跑）。
    ///
    /// 身份、项目、语言怎么继承是宿主的事；本包只给任务本身。
    async fn spawn(&self, parent: &str, task: &DelegatedTask) -> Result<Spawned, String>;

    /// 子会话现场；找不到（被删了、id 不对）回 `None`。
    async fn child_facts(&self, sid: &str) -> Option<ChildFacts>;

    /// 这条会话正在跑。
    async fn is_running(&self, sid: &str) -> bool;

    /// 这条会话建好了、还在等 run 名额。
    async fn is_queued(&self, sid: &str) -> bool;

    /// 我是子会话就回父会话 id；顶层会话回自己；找不到回 `None`。
    async fn parent_of(&self, sid: &str) -> Option<String>;

    /// 这条会话此刻「空着」么：没在跑，也没有挂着未兑现的单据（等回答/等授权）。
    ///
    /// 看护靠它决定「能不能现在叫回来」——叫一个正忙的会话等于把通知丢掉。
    async fn is_idle(&self, sid: &str) -> bool;

    /// 一条会话的子会话账本落在哪个目录（宿主按项目分目录）。
    async fn ledger_dir(&self, sid: &str) -> Option<PathBuf>;

    /// 把一段话**以模型自己的口吻**追加进会话历史。
    ///
    /// 写不进去（会话正被别人的请求占着、正在起跑）回 `false`：调用方必须当「这次没成」，
    /// 而不是当「写过了」。
    async fn append_assistant(&self, sid: &str, text: &str) -> bool;

    /// 宿主自己起一轮：不追加 user 消息，历史接着跑。
    async fn wake(&self, sid: &str) -> Wake;

    /// 尽力把等着 run 名额的子会话拉起来。
    ///
    /// 名额本来就是宿主的资源，编排包不碰它：派完活叫一次，**抢不到就留在宿主的队列里**，
    /// 由宿主在每一轮收尾时自己再拉。默认空实现——没有并发名额概念的宿主（单前台、CLI）
    /// 什么都不用做。
    async fn drain(&self) {}

    /// `collect_result` 带 `wait` 时最多等多久。
    fn wait_budget(&self) -> Duration {
        Duration::from_secs(30)
    }
}
