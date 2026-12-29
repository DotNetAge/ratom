//! 模型接口与内置 OpenAI 兼容客户端。

#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "openai")]
mod sse;

use std::collections::BTreeMap;
use std::pin::Pin;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accum::{Accum, TOOL_CALL_LIMIT};
use crate::context::RunCx;
use crate::error::LlmError;
use crate::lang::Lang;
use crate::message::{Message, ToolCallDelta, ToolSpec, Usage};

/// 请求体中已由类型化字段占用、禁止经 [`ModelParams::extra`] 覆盖或重复的顶层键。
///
/// 与 `src/llm/openai.rs` 的 `WireRequest` 字段一一对应；新增类型化 wire 字段时必须同步加入。
pub const RESERVED_WIRE_KEYS: &[&str] = &[
    "model",
    "messages",
    "tools",
    "temperature",
    "stream",
    "stream_options",
    "enable_thinking",
    "max_tokens",
    "max_completion_tokens",
    "top_p",
    "top_k",
    "seed",
    "stop",
    "presence_penalty",
    "frequency_penalty",
    "tool_choice",
    "parallel_tool_calls",
    "response_format",
    "reasoning_effort",
    "service_tier",
    "store",
    "metadata",
    "safety_identifier",
    "prompt_cache_key",
    "verbosity",
    "logit_bias",
];

/// 校验 [`ModelParams::extra`]：键非空，且不得与类型化 wire 字段（[`RESERVED_WIRE_KEYS`]）冲突。
///
/// 只做本地校验、不发请求；冲突时返回 [`LlmError::Protocol`]，错误信息可直接给宿主阅读。
pub fn validate_extra(extra: &BTreeMap<String, Value>) -> Result<(), LlmError> {
    for key in extra.keys() {
        if key.is_empty() {
            return Err(LlmError::Protocol(
                "ModelParams.extra 不允许空字符串键".to_string(),
            ));
        }
        if RESERVED_WIRE_KEYS.contains(&key.as_str()) {
            return Err(LlmError::Protocol(format!(
                "ModelParams.extra 不能包含保留键 `{key}`：该顶层键已由类型化字段占用，\
                 请改用对应的 ModelParams 字段或 Agent builder，避免覆盖或在请求体里重复发送"
            )));
        }
    }
    Ok(())
}

#[cfg(feature = "openai")]
pub use openai::OpenAi;

/// 工具选择策略（OpenAI `tool_choice`）。
///
/// 线格式三态是字符串（`auto` / `none` / `required`），指定某个工具时是对象
/// `{"type":"function","function":{"name":"…"}}`——对象形态与字符串形态混在一个枚举里，
/// 所以序列化手写（派生会漏掉 `type` 字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolChoice {
    /// 模型自己决定要不要调工具（有工具时的缺省）。
    Auto,
    /// 禁止调用任何工具。
    None,
    /// 必须调一个工具。
    Required,
    /// 只许调指定名字的那一个工具。
    Function {
        /// 工具名。
        name: String,
    },
}

impl Serialize for ToolChoice {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            ToolChoice::Auto => serializer.serialize_str("auto"),
            ToolChoice::None => serializer.serialize_str("none"),
            ToolChoice::Required => serializer.serialize_str("required"),
            ToolChoice::Function { name } => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "function")?;
                let mut inner = std::collections::BTreeMap::new();
                inner.insert("name", name.as_str());
                map.serialize_entry("function", &inner)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ToolChoice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match &value {
            Value::String(s) => match s.as_str() {
                "auto" => Ok(ToolChoice::Auto),
                "none" => Ok(ToolChoice::None),
                "required" => Ok(ToolChoice::Required),
                other => Err(serde::de::Error::custom(format!(
                    "未知的 tool_choice 字符串 `{other}`"
                ))),
            },
            Value::Object(map) => match map.get("function").and_then(|f| f.get("name")) {
                Some(Value::String(name)) => Ok(ToolChoice::Function { name: name.clone() }),
                _ => Err(serde::de::Error::custom(
                    "tool_choice 对象缺少 function.name",
                )),
            },
            _ => Err(serde::de::Error::custom("tool_choice 形态非法")),
        }
    }
}

/// 输出格式约束（OpenAI `response_format`）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormat {
    /// 普通文本（缺省）。
    Text,
    /// 必须是合法 JSON 对象（老 JSON 模式）。
    JsonObject,
    /// 必须匹配给定 JSON Schema（Structured Outputs）。
    JsonSchema {
        /// 这个 schema 的名字（端点要求非空）。
        name: String,
        /// JSON Schema 本体。
        schema: Value,
        /// 是否严格按 schema 校验。
        strict: Option<bool>,
        /// 给人看的说明。
        description: Option<String>,
    },
}

/// 思考强度（OpenAI `reasoning_effort`；不是所有推理模型都支持全部取值）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// 不思考。
    None,
    /// 最低。
    Minimal,
    /// 低。
    Low,
    /// 中（多数模型的缺省）。
    Medium,
    /// 高。
    High,
    /// 极高。
    XHigh,
    /// 最高。
    Max,
}

/// 服务档位（OpenAI `service_tier`）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTier {
    /// 按项目设置。
    Auto,
    /// 标准档。
    Default,
    /// Flex 处理（更慢更便宜）。
    Flex,
    /// Scale 档。
    Scale,
    /// 优先档。
    Priority,
    /// 快速档。
    Fast,
}

/// 回答详略（OpenAI `verbosity`）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verbosity {
    /// 简要。
    Low,
    /// 中等（缺省）。
    Medium,
    /// 详尽。
    High,
}

/// 采样与生成参数（与 `temperature` 同级，挂在 [`ChatRequest`] 上）。
///
/// 除 `extra` 外全部字段类型化；`None`（`stop` 为空向量）表示不设置，线格式里对应键整个省略，
/// 严格 OpenAI 端点不会收到未知或空值字段。默认值等于「一个参数都没设」，
/// 此时请求体与旧版逐键等价。
///
/// 不使用 `serde_json::Value` 充当万能载荷：类型化字段的类型与线格式都在编译期固定。
/// 唯一窄口径例外是 [`ModelParams::extra`]（见该字段文档与 `AGENTS.md` §2、`DESIGN.md` 决策 17），
/// 仅用于透传端点专有、尚无类型化字段的顶层键，且受保留键黑名单约束。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelParams {
    /// 生成 token 数上限；`None` 时不发 `max_tokens`。
    pub max_tokens: Option<u32>,
    /// nucleus sampling 概率；`None` 时不发 `top_p`。
    pub top_p: Option<f32>,
    /// 候选词数（厂商扩展，Ollama / vLLM 等支持；官方 OpenAI 线协议无此字段）；`None` 时不发 `top_k`。
    pub top_k: Option<u32>,
    /// 随机种子（有符号整数）；`None` 时不发 `seed`。
    pub seed: Option<i64>,
    /// 停止序列；空向量时不发 `stop`（线格式为字符串数组）。
    pub stop: Vec<String>,
    /// 存在惩罚；`None` 时不发 `presence_penalty`。
    pub presence_penalty: Option<f32>,
    /// 频率惩罚；`None` 时不发 `frequency_penalty`。
    pub frequency_penalty: Option<f32>,
    /// 生成 token 数上限（含思考 token；`max_tokens` 的替代者）；`None` 时不发。
    pub max_completion_tokens: Option<u32>,
    /// 工具选择策略；`None` 时不发（端点默认「有工具就 auto」）。
    pub tool_choice: Option<ToolChoice>,
    /// 是否允许一轮里并发多个工具调用；`None` 时不发。
    pub parallel_tool_calls: Option<bool>,
    /// 输出格式约束；`None` 时不发。
    pub response_format: Option<ResponseFormat>,
    /// 思考强度；`None` 时不发。
    pub reasoning_effort: Option<ReasoningEffort>,
    /// 服务档位；`None` 时不发。
    pub service_tier: Option<ServiceTier>,
    /// 是否让端点存这次请求（蒸馏/评测用）；`None` 时不发。
    pub store: Option<bool>,
    /// 附在请求上的键值元数据（键 ≤64、值 ≤512 字符，由端点校验）。
    pub metadata: Option<BTreeMap<String, String>>,
    /// 终端用户稳定标识（滥用检测用），建议哈希后传。
    pub safety_identifier: Option<String>,
    /// 前缀缓存分组键（取代已弃用的 `user`）。
    pub prompt_cache_key: Option<String>,
    /// 回答详略；`None` 时不发。
    pub verbosity: Option<Verbosity>,
    /// 按 token 改概率（键是 tokenizer 里的 token id，值 -100..100）。
    pub logit_bias: Option<BTreeMap<String, i32>>,
    /// 端点专有顶层键透传通道（**窄口径 `any` 例外**，见 `AGENTS.md` §2 与 `DESIGN.md` 决策 17）。
    ///
    /// 键是请求体顶层的端点专有/未类型化键（如 Ollama `/v1` 的 `reasoning_effort`、
    /// 原生 `/api/chat` 的 `think`、`keep_alive`、`options`），值为任意 JSON；
    /// 序列化时与类型化字段**平铺在同一层级**，不会嵌套在 `extra` 对象里。
    /// 键是否被端点识别取决于端点与通道，本层只负责原样透传与保留键校验。
    ///
    /// 默认空 map：不产生任何 wire 键，请求体与旧版逐键等价（不发空对象）。
    /// 保留键（[`RESERVED_WIRE_KEYS`]）禁止出现，否则发送前本地返回 `LlmError::Protocol`。
    /// 这不是业务参数的万能载荷：只用于尚无类型化字段的端点专有协议键。
    pub extra: BTreeMap<String, Value>,
}

/// 一轮模型请求。
///
/// `messages` 已由内核做过工具配对规范化（`tool_call` 与 `role=tool` 结果成对且相邻），
/// 自定义 `Llm` 实现可以直接按收到的顺序发出去。
#[derive(Clone, Debug)]
pub struct ChatRequest {
    /// 模型名。
    pub model: String,
    /// 完整上下文（请求副本，内核自己的历史不受影响）。
    pub messages: Vec<Message>,
    /// 本轮可用工具定义。
    pub tools: Vec<ToolSpec>,
    /// 采样温度。
    pub temperature: f32,
    /// 是否开启模型思考（`enable_thinking`）。
    pub thinking: bool,
    /// 采样/生成参数聚合；缺省字段在线格式中省略。
    pub params: ModelParams,
}

/// 归一化后的流式分片。
#[derive(Clone, Debug)]
pub enum Chunk {
    /// 回答文本增量。
    Content(String),
    /// 思考增量。
    Thinking(String),
    /// 拒答增量（OpenAI `delta.refusal`）。
    ///
    /// 与 [`Chunk::Content`] 分列：拒答不是正文，拼在一起会让宿主把「我不做」当成回答。
    Refusal(String),
    /// 工具调用增量。
    ToolCall(ToolCallDelta),
    /// 流尾：`finish_reason` 与 `usage` 归一化后恰好出现一次。
    Done {
        /// 端点给的结束原因；缺失时为空串。
        finish_reason: String,
        /// 端点返回的用量；不支持时 `None`。
        usage: Option<Usage>,
    },
}

/// 模型流。
pub type LlmStream = Pin<Box<dyn Stream<Item = Result<Chunk, LlmError>> + Send>>;

/// 一次不带头尾的单次调用结果：一条 assistant 消息 + 端点给的结束原因与用量。
#[derive(Debug, Clone)]
pub struct Completion {
    /// 收完的 assistant 消息（正文 / 思考 / 拒绝 / 工具调用都在里面）。
    pub message: Message,
    /// 端点给的 `finish_reason`；缺失时为空串。
    pub finish_reason: String,
    /// 端点报的用量；不支持时为 `None`。
    pub usage: Option<Usage>,
}

/// 模型客户端接口：内核只走流式一条路径。
#[async_trait]
pub trait Llm: Send + Sync {
    /// 发起一轮流式调用。
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError>;

    /// 单次调用：把 [`Llm::stream`] 一口气收完。
    ///
    /// 这条路**没有 Agent、没有会话、没有 system prompt、没有工具循环**，也不落盘
    /// ——给「只要一句话」的场景用（起标题、探测端点、宿主自己的 `complete`）。
    /// 想带工具、想多轮、想记历史，就得用 `Agent`。
    ///
    /// 取消：这里没有外部取消入口（`RunCx::detached` 造的是独立令牌），
    /// 要能中断就自己用 `stream` + 自己的 `RunCx`。
    async fn complete(&self, req: ChatRequest) -> Result<Completion, LlmError> {
        let cx = RunCx::detached(Lang::En);
        let mut stream = self.stream(&cx, req).await?;
        let mut acc = Accum::new();
        let mut finish_reason = String::new();
        let mut usage = None;
        while let Some(item) = stream.next().await {
            match item? {
                Chunk::Content(s) => acc.push_content(&s),
                Chunk::Thinking(s) => acc.push_reasoning(&s),
                Chunk::Refusal(s) => acc.push_refusal(&s),
                Chunk::ToolCall(delta) => acc.merge_tool_delta(delta),
                Chunk::Done {
                    finish_reason: fr,
                    usage: u,
                } => {
                    finish_reason = fr;
                    usage = u;
                }
            }
        }
        if acc.overflowed() {
            return Err(LlmError::Protocol(format!(
                "工具调用数量超出单轮上限 {TOOL_CALL_LIMIT}（模型返回了异常的工具索引）"
            )));
        }
        Ok(Completion {
            message: acc.finish(),
            finish_reason,
            usage,
        })
    }
}
