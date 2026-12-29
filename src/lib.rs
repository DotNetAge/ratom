//! ratom：最小化、可嵌入的 Agent Harness 库。
//!
//! 最小用法：
//!
//! ```no_run
//! use ratom::{Agent, Bash, Outcome};
//!
//! # async fn demo() -> Result<(), ratom::Error> {
//! let out = Agent::ask("当前目录下有哪些文件？")
//!     .tool(Bash::new())
//!     .run()
//!     .await?;
//! match out {
//!     Outcome::Answer { text, .. } => println!("{text}"),
//!     Outcome::Stopped { request, detail, .. } => match (request, detail) {
//!         (Some(req), _) => println!("需要人回答: {req:?}"),
//!         (None, Some(reason)) => println!("中止: {reason}"),
//!         (None, None) => println!("已停止"),
//!     },
//! }
//! # Ok(())
//! # }
//! ```
//!
//! 失败时 `run()` 返回 [`Failure`]：错误与失败时刻的完整上下文绑在一起，
//! 宿主不需要再自己订阅事件重放。
//!
//! 要让对话留下来，就把 `Agent` 交给 [`Session::run`]：起点取自会话，成功轮
//! 才 `append`（失败轮丢弃、问人轮连问题一起丢），事件只做事务内的动态流，
//! 不兼任存档。
//!
//! 模型面文案默认英文；中文模型调一次 [`Agent::use_zh()`] 即整套转中文。

#![warn(missing_docs)]

pub mod accum;
pub mod agent;
mod base64;
pub mod context;
pub mod error;
pub mod event;
pub mod hook;
pub mod input;
mod lang;
pub mod llm;
pub mod mcp;
pub mod message;
pub mod output;
pub mod runtime;
pub mod session;
#[cfg(not(target_arch = "wasm32"))]
pub mod session_fs;
pub mod skill;
pub mod tool;
pub mod tools;
pub mod transport;

pub use async_trait::async_trait;

pub use agent::{
    Agent, DEFAULT_API_KEY, DEFAULT_BASE_URL, DEFAULT_MAX_ITERATIONS, DEFAULT_MODEL,
    DEFAULT_TEMPERATURE, DEFAULT_THINKING, DEFAULT_TIMEOUT, Outcome,
};
pub use context::{Cancel, Extensions, RunCx};
pub use error::{BoxError, Error, Failure, LlmError};
pub use event::{Event, StopReason};
pub use hook::{AbortReason, AfterLlm, BeforeLlm, HookResult, LoopHook};
pub use input::{
    DelegateRequest, DelegatedTask, ExternalInputRequest, ExternalReply, ExternalRequest,
};
pub use lang::Lang;
#[cfg(feature = "openai")]
pub use llm::OpenAi;
pub use llm::{
    ChatRequest, Chunk, Completion, Llm, LlmStream, ModelParams, RESERVED_WIRE_KEYS,
    ReasoningEffort, ResponseFormat, ServiceTier, ToolChoice, Verbosity, validate_extra,
};
pub use mcp::{McpConfig, McpServerConfig, McpToolProvider};
pub use message::{
    CompletionTokensDetails, Message, Part, PromptTokensDetails, Role, ToolCall, ToolCallDelta,
    ToolSpec, Usage,
};
pub use output::{OutputSink, STREAM_FLUSH_CHARS, TOOL_STREAM_MAX_CHARS};
#[cfg(feature = "control")]
pub use runtime::{Registry, RunHandle, Status};
pub use runtime::{RunId, new_run_id};
pub use session::{
    CommitTracker, ContextPolicy, DEFAULT_CONTEXT_LIMIT, DEFAULT_PRESSURE_AT, Identity,
    MemorySession, Origin, Prefix, Pressure, RefMode, RefNode, RefStatus, Rewind, Segment, Session,
    SessionFuture, SessionId, SessionState, SessionStatus, Slide, Turn, TurnStart, UsageLedger,
    WindowState,
};
#[cfg(not(target_arch = "wasm32"))]
pub use session_fs::{FileSession, FileSessionStore, SessionEntry};
#[cfg(not(target_arch = "wasm32"))]
pub use skill::fs::FsSkillRegistry;
pub use skill::{
    SKILL_MAX_CHARS, SKILL_TOOL_NAME, SkillDoc, SkillRegistry, SkillSummary, SkillTool,
};
pub use tool::{
    ImageData, TOOL_RESULT_MAX_CHARS, TRUNCATE_MARKER, TRUNCATE_MARKER_EN, Tool, ToolExecutor,
    ToolResult, Toolbox, truncate_middle,
};
#[cfg(not(target_arch = "wasm32"))]
pub use tools::Bash;
#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub use tools::SubagentTool;
pub use transport::{ByteStream, Transport};

/// 现在的 Unix 毫秒。内核只有这一处取墙钟：消息时间戳、会话档案里的 `at`、
/// 轮次起止都用它，避免同一份档案里出现两套时钟口径。
#[must_use]
pub fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
