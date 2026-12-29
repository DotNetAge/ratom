//! 会话：会话边界与驱动者。
//!
//! 会话是内核里唯一有状态的东西，也是唯一被 `&mut` 借用的东西。它做三件事：
//! 保存已提交的消息、按视图把它们交回去、驱动一次运行并在轮边界提交。
//! 摘要、检索、编排策略都不在这一层：库只给介入点，内容归宿主。

use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web_time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::agent::{Agent, Outcome};
use crate::context::Cancel;
use crate::error::{BoxError, Error, Failure};
use crate::event::{Event, StopReason};
use crate::hook::LoopHook;
use crate::lang::Lang;
use crate::message::{Message, Part, Role, Usage};
use crate::runtime::{RunId, new_run_id};

/// 会话标识。
///
/// 格式：`<毫秒时间戳 base36>-<8 位随机 base36>`。时间前缀让同目录下的会话
/// 按创建顺序即可排序，随机后缀保证同毫秒内不撞。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(String);

impl SessionId {
    /// 生成一个新标识。
    pub fn new() -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self(format!("{}-{}", to_base36(ts), random_base36()))
    }

    /// 由既有字符串还原（读取落盘会话时用）。
    pub fn from_string(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 借用内部字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 会话中的一方。
///
/// `Human` 与 `Agent` 各带一个名字，`System` 是无名的一方（自动化任务、定时器）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Identity {
    /// 人。
    Human(String),
    /// 某个 Agent。
    Agent(String),
    /// 系统自身。
    System,
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Identity::Human(name) => write!(f, "human:{name}"),
            Identity::Agent(name) => write!(f, "agent:{name}"),
            Identity::System => f.write_str("system"),
        }
    }
}

/// 一次调用的用量账。
///
/// 两个量不可互换：`last_prompt_tokens` 是上下文当前的真实占用（判阈值用），
/// `spent` 是含丢弃轮在内的累计消耗（核算成本用）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageLedger {
    /// 最近一次调用的输入占用；端点一次都没返回 usage 时为 `None`。
    pub last_prompt_tokens: Option<u32>,
    /// 每次调用都累加，与是否提交无关。
    pub spent: Usage,
}

/// 一轮从什么开始。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStart {
    /// 输入尾部是 `user`：人（或上层 Agent）追问。
    Prompt,
    /// 输入尾部是 `system`：会话注入或钩子追加。
    Injected,
    /// 输入尾部是上一轮的工具结果：模型自己在续。
    ToolLoop,
}

impl TurnStart {
    /// 能不能把视图起点落在这里。工具续轮不行：视图会以悬空的 `tool` 消息开头。
    pub fn is_view_start(self) -> bool {
        matches!(self, TurnStart::Prompt | TurnStart::Injected)
    }
}

fn classify(tail: Option<Role>) -> TurnStart {
    match tail {
        Some(Role::User) => TurnStart::Prompt,
        Some(Role::System) => TurnStart::Injected,
        _ => TurnStart::ToolLoop,
    }
}

/// 一次模型调用在会话里留下的事实。只读。
#[derive(Clone, Debug)]
pub struct Turn {
    /// 会话内全局递增（0 起）。
    pub index: usize,
    /// 产出它的那次 run。
    pub run: RunId,
    /// 该 run 内的迭代号。
    pub iteration: usize,
    /// 本轮的输入：提交序列里的 `seq` 区间（左闭右开，不含本轮产出）。
    pub input: Range<u64>,
    /// 本轮产出的 assistant 消息 `seq`。
    pub output: u64,
    /// 本轮发起的工具名，按调用顺序；终答轮为空。
    pub tools: Vec<String>,
    /// 这一轮是谁开的。
    pub start: TurnStart,
    /// 本轮那一次调用的用量；端点没给则为 `None`。
    pub usage: Option<Usage>,
    /// 本轮耗时。
    pub duration: Duration,
}

/// 会话此刻的活状态：界面靠它区分「在跑 / 停了 / 上次怎么没跑完」。
///
/// 这是运行期事实，**不落盘**：重启后的会话一律 `Idle`。把 `Running` 写进文件只会
/// 让下次打开时把崩溃当成在跑，比丢掉这条信息更糟。`Stopped` / `Failed` 记的是
/// **上一次**运行的结果，新一次 `run` 开始即被 `Running` 覆盖。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum SessionStatus {
    /// 空闲：新会话，或上次运行已收尾（含从磁盘重开）。
    #[default]
    Idle,
    /// 正在跑一次 `run`。
    Running,
    /// 上次运行自己收尾了，附停止原因（`ToolLoop` 不会出现在这里）。
    Stopped(StopReason),
    /// 上次运行被取消。取消不是失败，会话可以接着跑。
    Cancelled,
    /// 上次运行失败，附一句人能读的原因。
    Failed(Arc<str>),
}

impl SessionStatus {
    /// 从 `run` 的结果归纳出状态。
    fn from_outcome(out: &Result<Outcome, Failure>) -> Self {
        match out {
            Ok(Outcome::Answer { .. }) => Self::Stopped(StopReason::Finished),
            Ok(Outcome::Stopped { reason, .. }) => Self::Stopped(*reason),
            Err(f) => match f.error() {
                Error::Cancelled => Self::Cancelled,
                e => Self::Failed(Arc::from(e.to_string())),
            },
        }
    }
}

/// `ref` 节点的状态。内容只承载正文，状态单独记：状态要被机器读
/// （重试、展开、渲染、统计），文本里的一句状态串既不可判定也不可过滤。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefStatus {
    /// 子会话已交付，摘要可信。
    #[default]
    Ok,
    /// 子会话还没交。
    Pending,
    /// 子会话失败，摘要只是错误说明。
    Failed,
}

impl RefStatus {
    /// 渲染时加在替换段前面的标记；`ok` 不加。
    pub fn tag(self) -> &'static str {
        match self {
            Self::Ok => "",
            Self::Pending => "[待完成] ",
            Self::Failed => "[已失败] ",
        }
    }
}

/// `ref` 节点的替换形态（§9.3）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefMode {
    /// 存一段摘要文本，最省上下文。
    #[default]
    Summary,
    /// 存子会话 id + 区间，展开时读子文件。
    Reference,
    /// 复制整段原文。
    Inline,
}

/// 视图上的一个区间替换：把 `span`（半开区间 `[start, end)`，单位是 `seq`）
/// 在请求视图里换成一段文本。原 `msg` 行不动，因此可逆（§4.4）。
#[derive(Clone, Debug)]
pub struct RefNode {
    /// 被替换的 `seq` 区间，半开。
    pub span: (u64, u64),
    /// 内容来源的子会话。
    pub into: SessionId,
    /// 替换形态。
    pub mode: RefMode,
    /// `summary` 形态的正文；没有文本时退化为占位说明。
    pub summary: Option<Arc<str>>,
    /// 交付状态。
    pub status: RefStatus,
}

/// 视图状态：请求真正发给模型的那一段的起点、摘要与区间替换。
#[derive(Clone, Debug, Default)]
pub struct WindowState {
    /// 视图起点 `seq`；0 表示不裁剪。
    pub base: u64,
    /// 进入视图的摘要；没有时为 `None`。
    pub brief: Option<Arc<str>>,
    /// 区间替换，按 `span` 起点排序后生效；落在 `base` 之前的直接忽略。
    pub refs: Vec<Arc<RefNode>>,
}

/// 回收的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rewind {
    /// 调用方请求的轮。
    pub requested: usize,
    /// 实际截断到的轮；因工具配对可能更早。
    pub effective: usize,
    /// 被删掉的轮数。
    pub dropped_turns: usize,
    /// 会话给出的原因；正常时为空。
    pub note: Option<&'static str>,
}

/// 供 fork 使用的前缀：消息、轮次、已花的量与末尾 `seq`。
#[derive(Clone, Debug)]
pub struct Prefix {
    /// 前缀消息。
    pub messages: Vec<Message>,
    /// 前缀里的轮次。
    pub turns: Vec<Turn>,
    /// 前缀已花的量（复制给新会话作起点账）。
    pub spent: Usage,
    /// 前缀末尾的 `seq`。
    pub end_seq: u64,
}

/// 子会话的来处：哪个会话、从它的哪个 `seq` 分出。
///
/// 归属只记在子侧。父侧要列子会话就回扫一遍，不落第二份真相——父侧那份缓存一旦
/// 与子侧不一致，回收、删除就会互相牵连。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// 父会话。
    pub parent: SessionId,
    /// 分叉点：父会话前缀的末尾 `seq`。
    pub from: u64,
}

/// 上下文压力的观测值：够算占用比，也够算滑多少。
#[derive(Clone, Copy, Debug)]
pub struct Pressure {
    /// 最近一次调用的输入占用。
    pub prompt_tokens: u32,
    /// 声明的上下文上限。
    pub limit: u32,
    /// 当前视图起点。
    pub base: u64,
    /// 当前提交序列的末尾 `seq`。
    pub end: u64,
}

/// 宿主对一次压力事件的处置。
#[derive(Clone, Debug)]
pub enum Slide {
    /// 游标落到 `at`（必须是自洽边界），可选带一份摘要。
    To {
        /// 新的视图起点 `seq`。
        at: u64,
        /// 摘要文本；库不生成也不校验。
        brief: Option<Arc<str>>,
    },
    /// 明确不动游标。
    Decline,
}

/// 上下文策略：越过阈值时宿主先动，库兜底。
///
/// 库不管摘要内容：生成、校验、长度、要不要生成全在应用端。返回错误或
/// `Decline` 都表示「不动游标」——库不覆盖宿主的判断。
pub trait ContextPolicy: Send {
    /// `&mut self`：策略可以自己记状态，库不替它保存任何东西。
    fn on_pressure(&mut self, p: &Pressure) -> Result<Slide, BoxError>;
}

/// 会话的驱动状态槽：账本、轮次、视图与游标。
///
/// 默认方法只经它工作，因此任何实现共享同一套提交与阈值语义；实现只需持有它，
/// 并在 [`Session::state`] 里交出来。
pub struct SessionState {
    ledger: UsageLedger,
    turns: Vec<Turn>,
    window: WindowState,
    origin: Option<Origin>,
    /// 下一条消息的 `seq`。
    seq: u64,
    hooks: Vec<Arc<dyn LoopHook>>,
    policy: Option<Box<dyn ContextPolicy>>,
    context_limit: u32,
    pressure_at: f32,
    cancel: Cancel,
    status: SessionStatus,
    title: Option<String>,
}

impl fmt::Debug for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionState")
            .field("ledger", &self.ledger)
            .field("turns", &self.turns)
            .field("window", &self.window)
            .field("origin", &self.origin)
            .field("seq", &self.seq)
            .field("context_limit", &self.context_limit)
            .field("pressure_at", &self.pressure_at)
            .field("status", &self.status)
            .field("title", &self.title)
            .finish()
    }
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            ledger: UsageLedger::default(),
            turns: Vec::new(),
            window: WindowState::default(),
            origin: None,
            seq: 0,
            hooks: Vec::new(),
            policy: None,
            context_limit: DEFAULT_CONTEXT_LIMIT,
            pressure_at: DEFAULT_PRESSURE_AT,
            cancel: Cancel::new(),
            status: SessionStatus::Idle,
            title: None,
        }
    }
}

/// 上下文上限的缺省值。宿主不传就按 1M 算：宁可漏报，不在短会话上频繁打断。
pub const DEFAULT_CONTEXT_LIMIT: u32 = 1_000_000;

/// 占用比阈值的缺省值。
pub const DEFAULT_PRESSURE_AT: f32 = 0.80;

/// 兜底滑动的目标水位：上限的这个比例。
const FALLBACK_WATERMARK: f32 = 0.50;

/// 标题归一：首尾空白不入档案，纯空白即清除。内存与落盘两侧共用同一条规则。
pub(crate) fn normalize_title(title: Option<String>) -> Option<String> {
    title.and_then(|t| {
        let t = t.trim();
        (!t.is_empty()).then(|| t.to_owned())
    })
}

impl SessionState {
    /// 装一个上下文策略。
    pub fn set_policy(&mut self, policy: Box<dyn ContextPolicy>) {
        self.policy = Some(policy);
    }

    /// 声明上下文上限。
    pub fn set_context_limit(&mut self, limit: u32) {
        self.context_limit = limit.max(1);
    }

    /// 声明占用比阈值。
    pub fn set_pressure_at(&mut self, ratio: f32) {
        self.pressure_at = ratio.clamp(0.01, 1.0);
    }

    /// 装一个轮内钩子。
    pub fn push_hook(&mut self, hook: Arc<dyn LoopHook>) {
        self.hooks.push(hook);
        self.hooks.sort_by_key(|h| h.priority());
    }

    /// 账本。
    pub fn ledger(&self) -> &UsageLedger {
        &self.ledger
    }

    /// 已落成的轮次。
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// 视图状态。
    pub fn window(&self) -> WindowState {
        self.window.clone()
    }

    /// 已装配的轮内钩子。
    pub fn hooks(&self) -> &[Arc<dyn LoopHook>] {
        &self.hooks
    }

    /// 驱动侧的取消令牌：会话持有一个，每次 run 交给 Agent。
    pub fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    /// 已提交消息条数，也就是下一个 `seq`。
    pub fn seq(&self) -> u64 {
        self.seq
    }

    fn advance(&mut self) -> u64 {
        let at = self.seq;
        self.seq += 1;
        at
    }

    /// 落盘实现重建状态用：`load()` 之后把 `seq` / 轮次 / 视图 / 账本一次性装回去。
    ///
    /// 只认已经落盘的事实：传进来的轮次必须是文件中真实存在的那几轮，`seq` 必须是
    /// 文件里消息的条数——重建是把磁盘上的东西搬到内存，不是补算。
    pub fn restore(
        &mut self,
        seq: u64,
        turns: Vec<Turn>,
        window: WindowState,
        ledger: UsageLedger,
    ) {
        self.seq = seq;
        self.turns = turns;
        self.window = window;
        self.ledger = ledger;
        // 重建状态槽后没有任何运行在跑；上一次的终态不属于新实例。
        self.status = SessionStatus::Idle;
    }

    /// 会话此刻的活状态。
    pub fn status(&self) -> &SessionStatus {
        &self.status
    }

    /// 驱动侧在 `run` 前后改写状态；宿主不写。
    pub(crate) fn set_status(&mut self, status: SessionStatus) {
        self.status = status;
    }

    /// 子会话的来处；主会话为 `None`。
    pub fn origin(&self) -> Option<&Origin> {
        self.origin.as_ref()
    }

    /// 声明子会话的来处（fork 与恢复时用）。
    pub fn set_origin(&mut self, origin: Origin) {
        self.origin = Some(origin);
    }

    /// 界面用来标识这条会话的标题；`None` 表示还没起名。
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// 改标题：空白归一为 `None`（清除）。只动状态槽，落盘归实现方。
    pub fn set_title(&mut self, title: Option<String>) {
        self.title = normalize_title(title);
    }

    /// 直接设定视图（宿主滑动、测试与恢复用）。`base` 必须是自洽起点，否则下一次
    /// 请求的视图会切在半轮里；调用方用 [`SessionState::is_view_start`] 先行判断。
    ///
    /// 只动游标与摘要，不碰区间替换：替换是另一件事（`ref`），由
    /// [`SessionState::push_ref`] 单独追加。
    pub fn set_window(&mut self, base: u64, brief: Option<Arc<str>>) {
        self.window.base = base;
        self.window.brief = brief;
    }

    /// 追加一条区间替换；`span` 起点之前的插入顺序不影响结果（渲染时按起点排序）。
    pub fn push_ref(&mut self, node: RefNode) {
        self.window.refs.push(Arc::new(node));
    }

    /// 当前区间替换，按 `span` 起点排序。
    pub fn refs(&self) -> Vec<Arc<RefNode>> {
        let mut out = self.window.refs.clone();
        out.sort_by_key(|r| r.span.0);
        out
    }

    /// 回收边界：`turn` 起往后全删，边界自动收到自洽处。
    ///
    /// 物理截断的实现方先用它拿到 `effective`（可能比请求更早），再按结果截文件，
    /// 最后调 [`SessionState::truncate_to`] 收敛状态。
    pub fn plan_rewind(&self, turn: usize) -> Rewind {
        plan_rewind(&self.turns, turn)
    }

    /// 某个 `seq` 能不能当视图起点（落在某一轮的输入起点，且那一轮由外部起）。
    ///
    /// 宿主实现 `ContextPolicy` 时用它把 `at` 对齐到自洽边界，否则库会拒绝这次滑动。
    pub fn is_view_start(&self, at: u64) -> bool {
        is_self_consistent(&self.turns, at)
    }

    /// 物理截断后收敛状态：回收与 fork 的实现方截完文件就调这一下。
    ///
    /// `at_seq` 是保留的消息条数（也就是新的 `seq`），`keep_turns` 是保留的轮数。
    pub fn truncate_to(&mut self, at_seq: u64, keep_turns: usize) {
        self.after_truncate(at_seq, keep_turns);
    }

    /// 截断后收拾三个伴生事实。
    fn after_truncate(&mut self, at_seq: u64, keep_turns: usize) {
        self.seq = at_seq;
        self.turns.truncate(keep_turns);
        self.window.base = self.window.base.min(at_seq);
        if self.window.base == 0 {
            self.window.brief = None;
        }
        // 指向已删区间的替换随边界失效；仍有效的原样保留（§5.7）。
        self.window.refs.retain(|r| r.span.1 <= at_seq);
        self.ledger.last_prompt_tokens = None;
    }
}

/// 一次对话的驱动者与会话边界。
///
/// 读类九个（`id` / `sponsor` / `responder` / `workspace` / `usages` / `turns` /
/// `window` / `hooks` / `prefix_upto`）、写类三个（`append` / `load` / `rewind`）、
/// 一个执行入口（`run`），外加一个实现侧状态槽（`state`）。默认方法只经状态槽与
/// `append` / `load` 工作：换实现不换语义。
///
/// `Send` 是驱动入口的要求：`run` 的 future 必须能跨线程移动。
pub trait Session: Send {
    /// 会话标识。
    fn id(&self) -> &SessionId;

    /// 发起者。
    fn sponsor(&self) -> &Identity;

    /// 应答者。构造期不变量：与 [`Session::sponsor`] 不同。
    fn responder(&self) -> &Identity;

    /// 会话自持的目录；内存会话没有，返回 `None`。
    fn workspace(&self) -> Option<&Path> {
        None
    }

    /// 用量账本。
    fn usages(&self) -> &UsageLedger {
        self.state().ledger()
    }

    /// 已落成的轮次。
    fn turns(&self) -> &[Turn] {
        self.state().turns()
    }

    /// 视图状态。
    fn window(&self) -> WindowState {
        self.state().window()
    }

    /// 已装配的轮内钩子。
    fn hooks(&self) -> &[Arc<dyn LoopHook>] {
        self.state().hooks()
    }

    /// 追加一条消息。驱动方只在轮边界调用。
    fn append(&mut self, msg: &Message) -> Result<(), Error>;

    /// 取出已提交的全部消息，顺序即追加顺序。**不裁剪**：视图由 [`Session::run`] 装配。
    fn load(&mut self) -> Result<Vec<Message>, Error>;

    /// 宿主引入一条既有事实（外部结果，`needs_input` / 委派的兑现）。
    ///
    /// 与 `append` 的区别只有一个：它同时占用编号，于是下一次 `run` 的起点自然接在
    /// 这条消息之后。不参与任何提交判定——提交的是模型这一轮说了什么，宿主写回的是
    /// 别人已经回答了什么。返回这条消息的 `seq`。
    fn admit(&mut self, msg: &Message) -> Result<u64, Error> {
        let seq = self.state().seq();
        self.append(msg)?;
        self.state_mut().advance();
        Ok(seq)
    }

    /// 子会话的来处；主会话为 `None`。
    fn origin(&self) -> Option<&Origin> {
        self.state().origin()
    }

    /// 一轮落成时被调用一次；用量旁路（如 `usage.jsonl`）由实现方在这里写。
    ///
    /// 默认空实现：不持久化轮次的会话（如 `MemorySession`）无需覆写。调用发生在
    /// 轮次进入内存之前，返回错误即本轮作废、本次 `run` 以 `Error::State` 收尾。
    fn record_turn(&mut self, _turn: &Turn) -> Result<(), Error> {
        Ok(())
    }

    /// 从某一轮起到末尾全部删除，边界自动收到自洽点。
    ///
    /// 这是物理截断，属于写钩子；不给默认实现，因为默认方法不许绕过 `append` / `load`
    /// 去动存储。
    fn rewind(&mut self, turn: usize) -> Result<Rewind, Error> {
        let _ = turn;
        Err(Error::State(
            "此实现未提供回收：截断是写钩子，需实现方覆写".to_string(),
        ))
    }

    /// 取出可安全分叉的前缀。
    fn prefix_upto(&self, turn: usize) -> Result<Prefix, Error> {
        let _ = turn;
        Err(Error::State(
            "此实现未提供前缀：需实现方按自己的存储读出".to_string(),
        ))
    }

    /// 驱动一次运行：取起点、装钩子、订阅提交、按边界提交，再处置阈值。
    ///
    /// 默认实现走 [`CommitTracker`] 那一套；要改驱动策略（重试、编排）就覆写它，
    /// 但仍须经同一个提交构件。`dyn Session` 侧的入口见 [`dyn Session::run`]。
    fn run(&mut self, agent: Agent) -> SessionFuture<'_>
    where
        Self: Sized,
    {
        Box::pin(drive(self, agent))
    }

    /// 会话的活状态：`Idle` / `Running` / `Stopped` / `Cancelled` / `Failed`。
    ///
    /// 默认实现读状态槽，存储实现不必覆写。
    fn status(&self) -> &SessionStatus {
        self.state().status()
    }

    /// 界面用来标识这条会话的标题；`None` 表示还没起名。
    ///
    /// 它是元数据，不是上下文：发给模型的请求里永不出现。
    fn title(&self) -> Option<&str> {
        self.state().title()
    }

    /// 改标题；`None` 或空白表示清除。默认只改状态槽，落盘实现在这里写存储。
    fn set_title(&mut self, title: Option<String>) -> Result<(), Error> {
        self.state_mut().set_title(title);
        Ok(())
    }

    /// 驱动状态槽（读）。
    ///
    /// 默认方法只经它读账本、轮次、视图与钩子。
    fn state(&self) -> &SessionState;

    /// 驱动状态槽（写）。默认方法只经它改账本、轮次与视图。
    #[doc(hidden)]
    fn state_mut(&mut self) -> &mut SessionState;
}

impl dyn Session + '_ {
    /// `dyn Session` 侧的驱动入口：默认实现的 `where Self: Sized` 挡不住对象调用，
    /// 这里补一个同名固有方法转发给同一个 `drive`。
    pub fn run(&mut self, agent: Agent) -> SessionFuture<'_> {
        Box::pin(drive(self, agent))
    }
}

/// 驱动入口的装箱返回类型。手写装箱，不因此额外引依赖。
pub type SessionFuture<'a> = Pin<Box<dyn Future<Output = Result<Outcome, Failure>> + Send + 'a>>;

/// 一段待落盘的消息，附带认定好的轮次事实。
#[derive(Debug)]
pub struct Segment {
    pub(crate) msgs: Vec<Message>,
    pub(crate) start: TurnStart,
    pub(crate) iteration: usize,
    pub(crate) usage: Option<Usage>,
    pub(crate) duration: Duration,
    pub(crate) tools: Vec<String>,
}

/// 提交状态机：唯一一处认定「哪一轮该落盘」。
///
/// 把缓冲、边界判定、占位补齐收在一个类型里：重写驱动的实现也必须用它，
/// 「重写驱动」与「写错提交边界」因此不再同时发生。
pub struct CommitTracker {
    run: RunId,
    lang: Lang,
    /// 当前轮的缓冲。
    round: Vec<Message>,
    /// 已闭段，按闭段顺序等待落盘。
    segs: Vec<Segment>,
    /// 最近一条消息的角色（含已提交与缓冲）。
    tail: Option<Role>,
    /// 本轮开始时的输入尾部。
    base_tail: Option<Role>,
    /// 本轮认定出的起点；以产出第一条 assistant 之前的输入尾部为准。
    start: Option<TurnStart>,
    /// 最近一次 `TokenUsage`。
    iter: usize,
    usage: Option<Usage>,
    duration: Duration,
    run_usage: Usage,
    /// 最近一次调用的输入占用，含丢弃轮。
    last_prompt_tokens: Option<u32>,
    /// 被委派的 `tool_call.id`：那条结果留给宿主兑现，不补占位。
    delegated: Option<String>,
    /// 是否已因越过阈值请求取消。
    pressure: bool,
}

impl CommitTracker {
    /// 为一次 run 建一个空状态机；`tail` 是起点里最后一条消息的角色。
    pub fn new(run: RunId, lang: Lang, tail: Option<Role>) -> Self {
        Self {
            run,
            lang,
            round: Vec::new(),
            segs: Vec::new(),
            tail,
            base_tail: tail,
            start: None,
            iter: 0,
            usage: None,
            duration: Duration::ZERO,
            run_usage: Usage::default(),
            last_prompt_tokens: None,
            delegated: None,
            pressure: false,
        }
    }

    /// 观察一个事件，按边界规则闭段或丢弃。
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::MessageAppended(msg) => self.push(msg),
            Event::TokenUsage {
                iteration,
                usage,
                duration,
            } => {
                self.iter = *iteration;
                self.duration = *duration;
                self.usage = *usage;
                if let Some(u) = usage {
                    self.last_prompt_tokens = Some(u.prompt_tokens);
                    self.run_usage.prompt_tokens += u.prompt_tokens;
                    self.run_usage.completion_tokens += u.completion_tokens;
                    self.run_usage.total_tokens += u.total_tokens;
                }
            }
            Event::Delegated(req) => self.delegated = Some(req.tool_call_id.clone()),
            // 一轮完整结束：工具结果与图片都已回填，可以落盘。
            Event::LoopEnd { .. } => self.close(),
            // 答完收尾：把收尾轮也落进会话。
            Event::Stop(StopReason::Finished) => self.close(),
            // 委派：`tool_use` 已产生且必须被兑现，落盘并给同批其余调用补占位。
            Event::Stop(StopReason::Delegated) => {
                self.fill_unrun_tools();
                self.close();
            }
            // `Stop(ToolLoop)` 在工具执行**之前**发出，不是 flush 点也不是丢弃点：
            // 丢掉缓冲会连同本轮的 `tool_use` 一起丢。
            Event::Stop(StopReason::ToolLoop) => {}
            // 问人、出错、钩子中止、超轮数：这一轮没确定成功，丢弃。
            Event::Stop(_) => self.discard(),
            _ => {}
        }
    }

    /// 预置一条本轮输入（首问）：它与本轮其它消息一起提交或一起丢弃。
    pub fn preload(&mut self, msg: Message) {
        self.push(&msg);
    }

    fn push(&mut self, msg: &Message) {
        if self.round.is_empty() {
            self.base_tail = self.tail;
        }
        // 起点看的是「产出第一条 assistant 之前的输入尾部」。
        if msg.role == Role::Assistant && self.start.is_none() {
            self.start = Some(classify(self.tail));
        }
        self.tail = Some(msg.role);
        self.round.push(msg.clone());
    }

    fn close(&mut self) {
        if self.round.is_empty() {
            return;
        }
        let msgs = std::mem::take(&mut self.round);
        let start = self
            .start
            .take()
            .unwrap_or_else(|| classify(self.base_tail));
        let tools = msgs
            .first()
            .map(|m| m.tool_calls.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        self.segs.push(Segment {
            msgs,
            start,
            iteration: self.iter,
            usage: self.usage,
            duration: self.duration,
            tools,
        });
    }

    fn discard(&mut self) {
        self.round.clear();
        self.start = None;
        self.usage = None;
        self.duration = Duration::ZERO;
    }

    /// 为同一批里没执行到的 `tool_call` 补占位结果；被委派那条留给宿主兑现。
    fn fill_unrun_tools(&mut self) {
        let Some(calls) = self.round.first().map(|m| m.tool_calls.clone()) else {
            return;
        };
        if calls.is_empty() {
            return;
        }
        let answered: Vec<String> = self
            .round
            .iter()
            .filter(|m| m.role == Role::Tool)
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        for call in calls {
            if self.delegated.as_deref() == Some(call.id.as_str()) || answered.contains(&call.id) {
                continue;
            }
            self.round.push(Message::tool(
                &call.id,
                crate::lang::pick(
                    self.lang,
                    "工具调用未执行: 会话在结果返回前中断",
                    "tool call not executed: the session was interrupted before the result arrived",
                ),
            ));
        }
    }

    /// 已闭段，按顺序交给会话落盘。
    pub fn take_segments(&mut self) -> Vec<Segment> {
        std::mem::take(&mut self.segs)
    }

    /// 本次 run 花掉的量（含丢弃轮）。
    pub fn run_usage(&self) -> Usage {
        self.run_usage
    }

    /// 最近一次调用的输入占用（含丢弃轮）。
    pub fn last_prompt_tokens(&self) -> Option<u32> {
        self.last_prompt_tokens
    }

    /// 是否已因越过阈值请求取消。
    pub fn pressure(&self) -> bool {
        self.pressure
    }

    /// 记一次阈值越界。
    pub fn mark_pressure(&mut self) {
        self.pressure = true;
    }

    /// 这次 run 的标识。
    pub fn run_id(&self) -> &RunId {
        &self.run
    }
}

/// 进程内的会话：跑完即弃，语义是「这次对话不存」。
pub struct MemorySession {
    id: SessionId,
    sponsor: Identity,
    responder: Identity,
    workspace: Option<PathBuf>,
    messages: Vec<Message>,
    state: SessionState,
}

impl fmt::Debug for MemorySession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemorySession")
            .field("id", &self.id)
            .field("sponsor", &self.sponsor)
            .field("responder", &self.responder)
            .field("messages", &self.messages.len())
            .field("state", &self.state)
            .finish()
    }
}

impl MemorySession {
    /// 以指定的发起者 / 应答者构造。两者相同则返回 [`Error::State`]。
    pub fn new(sponsor: Identity, responder: Identity) -> Result<Self, Error> {
        if sponsor == responder {
            return Err(Error::State(format!(
                "会话发起者与应答者不能相同: {sponsor}"
            )));
        }
        Ok(Self {
            id: SessionId::new(),
            sponsor,
            responder,
            workspace: None,
            messages: Vec::new(),
            state: SessionState::default(),
        })
    }

    /// 指定会话标识（测试与恢复场景）。
    #[must_use]
    pub fn with_id(mut self, id: SessionId) -> Self {
        self.id = id;
        self
    }

    /// 声明会话自持的工作目录。
    #[must_use]
    pub fn with_workspace(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workspace = Some(dir.into());
        self
    }

    /// 装一个轮内钩子。
    #[must_use]
    pub fn hook(mut self, hook: impl LoopHook + 'static) -> Self {
        self.state.push_hook(Arc::new(hook));
        self
    }

    /// 装一个上下文策略。
    #[must_use]
    pub fn context_policy(mut self, policy: impl ContextPolicy + 'static) -> Self {
        self.state.set_policy(Box::new(policy));
        self
    }

    /// 声明上下文上限。
    #[must_use]
    pub fn context_limit(mut self, limit: u32) -> Self {
        self.state.set_context_limit(limit);
        self
    }

    /// 声明占用比阈值。
    #[must_use]
    pub fn pressure_at(mut self, ratio: f32) -> Self {
        self.state.set_pressure_at(ratio);
        self
    }

    /// 已提交消息条数。
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// 是否还没有任何已提交消息。
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

impl Default for MemorySession {
    /// 单 Agent 场景的默认身份：人问、Agent 答。
    fn default() -> Self {
        Self::new(
            Identity::Human("user".to_string()),
            Identity::Agent("agent".to_string()),
        )
        .expect("默认身份必然不同")
    }
}

impl Session for MemorySession {
    fn id(&self) -> &SessionId {
        &self.id
    }

    fn sponsor(&self) -> &Identity {
        &self.sponsor
    }

    fn responder(&self) -> &Identity {
        &self.responder
    }

    fn workspace(&self) -> Option<&Path> {
        self.workspace.as_deref()
    }

    fn append(&mut self, msg: &Message) -> Result<(), Error> {
        self.messages.push(msg.clone());
        Ok(())
    }

    fn load(&mut self) -> Result<Vec<Message>, Error> {
        Ok(self.messages.clone())
    }

    fn rewind(&mut self, turn: usize) -> Result<Rewind, Error> {
        let planned = plan_rewind(&self.state.turns, turn);
        let keep = planned.effective.min(self.state.turns.len());
        let cut = self
            .state
            .turns
            .get(keep)
            .map(|t| t.input.start)
            .unwrap_or(self.state.seq);
        self.messages.truncate(cut as usize);
        self.state.after_truncate(cut, keep);
        Ok(planned)
    }

    fn prefix_upto(&self, turn: usize) -> Result<Prefix, Error> {
        if turn > self.state.turns.len() {
            return Err(Error::State(format!(
                "轮次越界: 请求 {turn}，共 {} 轮",
                self.state.turns.len()
            )));
        }
        // 与回收同一套边界：分叉点也必须落在自洽处，否则新会话开局带残缺工具对。
        let keep = plan_rewind(&self.state.turns, turn).effective;
        let at = self
            .state
            .turns
            .get(keep)
            .map(|t| t.input.start)
            .unwrap_or(self.state.seq);
        Ok(Prefix {
            messages: self.messages[..at as usize].to_vec(),
            turns: self.state.turns[..keep].to_vec(),
            spent: sum_usage(&self.state.turns[..keep]),
            end_seq: at,
        })
    }

    fn run(&mut self, agent: Agent) -> SessionFuture<'_> {
        Box::pin(drive(self, agent))
    }

    fn state(&self) -> &SessionState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut SessionState {
        &mut self.state
    }
}

/// 开一次运行：取起点、装钩子、订阅提交、按边界提交，再处置阈值。
async fn drive(session: &mut dyn Session, agent: Agent) -> Result<Outcome, Failure> {
    // 活状态在唯一入口处翻牌：`Running` 只在这一次 `run` 期间成立。
    session.state_mut().set_status(SessionStatus::Running);
    let out = drive_inner(session, agent).await;
    session
        .state_mut()
        .set_status(SessionStatus::from_outcome(&out));
    out
}

async fn drive_inner(session: &mut dyn Session, agent: Agent) -> Result<Outcome, Failure> {
    let run = agent.run_id_value().cloned().unwrap_or_else(new_run_id);
    let lang = agent.lang_value();
    let cancel = session.state().cancel().clone();
    let hooks = session.hooks().to_vec();
    let (limit, pressure_at) = {
        let st = session.state();
        (st.context_limit, st.pressure_at)
    };

    let history = session
        .load()
        .map_err(|e| Failure::new(e, Arc::from(Vec::new())))?;
    let window = session.window();
    let from = (window.base as usize).min(history.len());
    // 起点里最后一条消息的角色：它是本轮「输入尾部」的初值。
    let tail = history.last().map(|m| m.role);
    // 续接形态：宿主给的那份的已提交部分必须与会话前缀逐条相等，否则拒绝。
    // 校验在驱动侧而不在 `exec_loop`：直连 `Agent::resume` 的语义是「不存」，没有前缀可言。
    if let Some(msgs) = agent.start_messages()
        && !msgs.starts_with(&history[from..])
    {
        return Err(Failure::new(
            Error::State("起点历史与会话前缀不一致".to_string()),
            Arc::from(Vec::new()),
        ));
    }
    let start = assemble_start(&window, &history, agent.start_messages());
    let mut agent = agent;
    // 宿主自己的订阅者不能因会话接管而丢失：两个 sink 同时挂上，提交先行。
    let host = agent.take_event();
    // 首问的时刻只取一次：会话消息线上那条与会话发给模型的起点里那条同刻，
    // 否则同一句话在盘上和上下文里会有两个时间，界面与耗时都对不齐。
    let asked_at = crate::now_ms();
    let has_question = agent.question_value().is_some();
    let agent = agent.inject_run(
        run.clone(),
        cancel.clone(),
        hooks,
        start,
        has_question.then_some(asked_at),
    );
    // 宿主附的图片在驱动器手里落成「档案态片段」（只带路径）：它要随首问一起
    // 被提交，否则回放时看不到当时那张图。请求侧仍由 `build_messages` 读文件内联，
    // 提交缓冲不参与发送，所以同一张图不会进上下文两遍。
    let image_parts: Vec<Part> = agent
        .images_value()
        .iter()
        .map(|p| Part::ImageFile {
            mime: crate::agent::mime_by_ext(p).into(),
            detail: None,
            path: p.display().to_string().into(),
        })
        .collect();

    // 首问不在事件基线里，但它是会话消息线的一部分：由驱动器预置进本轮缓冲，
    // 于是它与本轮其余消息同生共死——问人/出错的那轮照样被丢弃。
    let mut tracker = CommitTracker::new(run.clone(), lang, tail);
    if let Some(q) = agent.question_value() {
        let mut msg = Message::user(q.to_string()).stamped(asked_at);
        msg.content.extend(image_parts);
        tracker.preload(msg);
    } else if !image_parts.is_empty() {
        tracker.preload(Message::images(image_parts).stamped(asked_at));
    }
    let tracker = Arc::new(Mutex::new(tracker));
    let sink = {
        let tracker = tracker.clone();
        let cancel = cancel.clone();
        move |event: Event| {
            {
                let Ok(mut t) = tracker.lock() else {
                    return;
                };
                t.observe(&event);
                if matches!(event, Event::LoopEnd { .. })
                    && let Some(p) = t.last_prompt_tokens()
                    && (p as f32) / (limit as f32) >= pressure_at
                {
                    t.mark_pressure();
                    cancel.cancel();
                }
            }
            if let Some(host) = &host {
                host(event);
            }
        }
    };

    let result = agent.on_event(sink).run().await;

    let (segs, last_prompt, run_usage, raised) = {
        let Ok(mut t) = tracker.lock() else {
            return Err(Failure::new(
                Error::State("提交状态机不可用".to_string()),
                Arc::from(Vec::new()),
            ));
        };
        let segs = t.take_segments();
        (segs, t.last_prompt_tokens(), t.run_usage(), t.pressure())
    };

    // 账本先记：`spent` 含丢弃轮，`last_prompt_tokens` 是上下文当前占用。
    {
        let st = session.state_mut();
        st.ledger.spent.prompt_tokens += run_usage.prompt_tokens;
        st.ledger.spent.completion_tokens += run_usage.completion_tokens;
        st.ledger.spent.total_tokens += run_usage.total_tokens;
        st.ledger.last_prompt_tokens = last_prompt;
    }

    // 落盘：按闭段顺序提交；任一段写入失败就中止并把存储错误上报。
    if let Err(e) = commit_segments(session, &run, segs) {
        return Err(Failure::new(e, Arc::from(Vec::new())));
    }

    if raised {
        session.state_mut().ledger.last_prompt_tokens = None;
        apply_pressure(session, last_prompt.unwrap_or(0));
        if let Err(f) = &result
            && matches!(f.error(), Error::Cancelled)
        {
            return Ok(Outcome::Stopped {
                reason: StopReason::ContextPressure,
                request: None,
                detail: None,
                messages: Arc::from(f.messages().to_vec()),
                usage: run_usage,
                run_id: run,
            });
        }
    }
    result
}

fn commit_segments(
    session: &mut dyn Session,
    run: &RunId,
    segs: Vec<Segment>,
) -> Result<(), Error> {
    for seg in segs {
        let start_seq = session.state().seq();
        for msg in &seg.msgs {
            // system 每轮由驱动方重建，永不入会话：真进了消息线就会随历史重复堆积。
            if msg.role == Role::System {
                continue;
            }
            session.append(msg)?;
            session.state_mut().advance();
        }
        let output = start_seq;
        let turn = Turn {
            index: session.state().turns.len(),
            run: run.clone(),
            iteration: seg.iteration,
            input: start_seq..output,
            output,
            tools: seg.tools,
            start: seg.start,
            usage: seg.usage,
            duration: seg.duration,
        };
        // 先落旁路再入内存：落盘失败即本轮作废，不给「内存有、磁盘无」的中间态。
        session.record_turn(&turn)?;
        session.state_mut().turns.push(turn);
    }
    Ok(())
}

/// 处置一次压力事件：宿主策略先动，没有策略就兜底滑动。
///
/// 返回实际落到的新起点；没动返回 `None`。
fn apply_pressure(session: &mut dyn Session, prompt_tokens: u32) -> Option<u64> {
    let (mut policy, limit, turns, base, end) = {
        let st = session.state_mut();
        (
            st.policy.take(),
            st.context_limit,
            st.turns.clone(),
            st.window.base,
            st.seq,
        )
    };
    let slide = match policy.as_mut() {
        Some(p) => p
            .on_pressure(&Pressure {
                prompt_tokens,
                limit,
                base,
                end,
            })
            .unwrap_or(Slide::Decline),
        None => fallback_slide(&turns, prompt_tokens, limit),
    };
    session.state_mut().policy = policy;

    match slide {
        Slide::To { at, brief } if is_self_consistent(&turns, at) => {
            let st = session.state_mut();
            st.window.base = at;
            st.window.brief = brief;
            Some(at)
        }
        _ => None,
    }
}

/// `at` 只能落在某一轮输入的起点，且那轮必须从 `user` / `system` 起。
fn is_self_consistent(turns: &[Turn], at: u64) -> bool {
    turns
        .iter()
        .any(|t| t.input.start == at && t.start.is_view_start())
}

/// 兜底滑动：按平均每轮成本估要滑掉几轮，再对齐到自洽边界。
fn fallback_slide(turns: &[Turn], prompt_tokens: u32, limit: u32) -> Slide {
    if turns.is_empty() {
        return Slide::Decline;
    }
    let target = limit as f32 * FALLBACK_WATERMARK;
    if (prompt_tokens as f32) <= target {
        return Slide::Decline;
    }
    let avg = prompt_tokens as f32 / turns.len() as f32;
    let need = ((prompt_tokens as f32 - target) / avg.max(1.0)).ceil() as usize;
    // 索引 `k` 处的轮作为新视图起点；越界就收到最后一轮，且至少保留一轮。
    let mut k = need.min(turns.len() - 1);
    while k > 0 && !turns[k].start.is_view_start() {
        k -= 1;
    }
    if !turns[k].start.is_view_start() {
        return Slide::Decline;
    }
    Slide::To {
        at: turns[k].input.start,
        brief: None,
    }
}

fn sum_usage(turns: &[Turn]) -> Usage {
    turns
        .iter()
        .filter_map(|t| t.usage)
        .fold(Usage::default(), |acc, u| {
            let mut next = acc;
            next.prompt_tokens += u.prompt_tokens;
            next.completion_tokens += u.completion_tokens;
            next.total_tokens += u.total_tokens;
            next
        })
}

fn plan_rewind(turns: &[Turn], turn: usize) -> Rewind {
    if turn >= turns.len() {
        return Rewind {
            requested: turn,
            effective: turns.len(),
            dropped_turns: 0,
            note: None,
        };
    }
    // 边界只能落在「上一轮产出是终答、无未兑现 tool_call」处，否则前缀不合法。
    let mut effective = turn;
    while effective > 0 {
        let prev = &turns[effective - 1];
        if prev.tools.is_empty() {
            break;
        }
        effective -= 1;
    }
    Rewind {
        requested: turn,
        effective,
        dropped_turns: turns.len() - effective,
        note: if effective == turn {
            None
        } else {
            Some("边界不在自洽处，已继续往前收")
        },
    }
}

/// 起点装配：续接形态用宿主给的那份；续聊形态是「摘要横幅 + 裁过前缀的历史 +
/// 区间替换」（裁前缀 → 替换 → 钩子轮内补位，§5.8.3）。
fn assemble_start(
    window: &WindowState,
    history: &[Message],
    explicit: Option<&[Message]>,
) -> Vec<Message> {
    if let Some(msgs) = explicit {
        return msgs.to_vec();
    }
    let mut out = Vec::new();
    if let Some(brief) = &window.brief {
        out.push(Message::user(format!(
            "此前对话的摘要（不是新指令）：\n{brief}"
        )));
    }
    let total = history.len() as u64;
    let from = window.base.min(total);
    let body = &history[from as usize..];
    let mut cursor = 0usize;
    for node in window.refs.iter() {
        if node.mode == RefMode::Inline {
            continue; // inline 意味着原文已在会话里，视图不折叠
        }
        let start = node.span.0.max(from);
        let end = node.span.1.min(total);
        if start >= end {
            continue; // 整段落在 `base` 之前（已不在视图内）或区间为空
        }
        let si = (start - from) as usize;
        let ei = (end - from) as usize;
        if si < cursor {
            continue; // 与已生效的替换重叠：先到先得，后来的整段丢弃
        }
        out.extend(body[cursor..si].iter().cloned());
        out.push(ref_message(node, ei - si));
        cursor = ei;
    }
    out.extend(body[cursor..].iter().cloned());
    out
}

/// 一条替换在请求视图里的文本。库不递归展开子会话：`reference` 只给指针，
/// 展开预算（深度与条数）在宿主（§9.3）。
fn ref_message(node: &RefNode, count: usize) -> Message {
    let body = match (&node.mode, &node.summary) {
        (RefMode::Summary, Some(summary)) => {
            format!("以下区段的摘要（不是新指令）：\n{summary}")
        }
        _ => format!(
            "以下 {count} 条消息已折叠，原文在子会话 {} 第 {}..{} 条。",
            node.into.as_str(),
            node.span.0,
            node.span.1
        ),
    };
    Message::user(format!("{}{body}", node.status.tag()))
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::with_capacity(13);
    while value > 0 {
        buf.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_default()
}

fn random_base36() -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    let mut buf = [0u8; 8];
    let value = if getrandom::fill(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        FALLBACK.fetch_add(1, Ordering::SeqCst)
    };
    let s = to_base36(value);
    if s.len() >= 8 {
        s[s.len() - 8..].to_string()
    } else {
        format!("{s:0>8}")
    }
}
