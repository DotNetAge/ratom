//! 唯一标准消息结构及其配套类型。

use std::ops::AddAssign;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 消息角色。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// 系统提示。
    System,
    /// 开发者指令（部分端点支持）。
    Developer,
    /// 用户输入。
    User,
    /// 模型输出。
    Assistant,
    /// 工具结果。
    Tool,
}

impl Role {
    /// 线格式角色字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// 消息内容片段。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// 纯文本片段。
    Text {
        /// 文本内容。
        ///
        /// 用 `Arc<str>` 而非 `String`：上下文每轮都要整体复制给模型与快照，
        /// 共享底层缓冲让复制只搬指针。
        text: Arc<str>,
    },
    /// 图片片段（多模态输入）。
    Image {
        /// MIME 类型，如 `image/png`。
        mime: Arc<str>,
        /// 视觉细节档位（`auto` / `low` / `high` / `original`）；`None` 时线格式省略该键。
        ///
        /// 严格照 OpenAI `image_url.detail` 的取值；端点不认识这个值的，由它自己拒。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Arc<str>>,
        /// base64 编码的图片数据。
        ///
        /// 用 `Arc<str>` 而非 `String`：图片是上下文里唯一体积可达兆级的字段，
        /// 内核每轮都要把完整历史复制给模型与快照，共享底层缓冲可让复制只搬指针。
        data: Arc<str>,
    },
    /// 档案态的图片片段：只存文件路径，**不存 base64**。
    ///
    /// 落盘时 `Part::Image` 会把数据溢出到 `<会话目录>/images/<hash>.<ext>` 并把
    /// 片段改写成它，于是会话文件不再因几张大图膨胀到几十兆；发送前由
    /// `build_messages` 统一读回成 `Part::Image`，文件已不在就降级成文本占位
    /// （`[图片已失效: path]`），不阻断对话。
    ImageFile {
        /// MIME 类型，如 `image/png`。
        mime: Arc<str>,
        /// 视觉细节档位，含义同 `Image`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Arc<str>>,
        /// 图片文件的绝对路径。
        path: Arc<str>,
    },
}

impl Part {
    /// 图片片段的 MIME（两种形态都算）。
    pub fn image_mime(&self) -> Option<&str> {
        match self {
            Part::Image { mime, .. } | Part::ImageFile { mime, .. } => Some(mime),
            Part::Text { .. } => None,
        }
    }

    /// 档案态图片的路径；内联图片与文本返回 `None`。
    pub fn image_path(&self) -> Option<&str> {
        match self {
            Part::ImageFile { path, .. } => Some(path),
            _ => None,
        }
    }
}

/// 模型发起的一次工具调用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    /// 调用 ID，`role=tool` 的结果消息用它配对。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 原始 JSON 文本，按模型输出原样保留。
    pub arguments: Arc<str>,
}

/// 流式工具调用增量。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallDelta {
    /// 本次增量属于第几个调用（同一轮内从 0 起）。
    pub index: usize,
    /// 调用 ID，仅在首个增量里出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 工具名，仅在首个增量里出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// JSON 参数片段，需要按到达顺序拼接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// 工具声明（名称、描述、JSON Schema）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSpec {
    /// 工具名。
    pub name: String,
    /// 用途说明，模型据此决定是否调用。
    pub description: String,
    /// JSON Schema 形式的参数定义。
    pub parameters: Value,
}

/// 输入侧的 token 明细（OpenAI `prompt_tokens_details`）。
///
/// 全部可缺省：端点不返回明细时整字段省略，预算与计费退回三数口径。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptTokensDetails {
    /// 命中前缀缓存的输入 token 数（缓存价与全价的分界就靠它）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u32>,
    /// 写入缓存的输入 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u32>,
    /// 输入里的音频 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_tokens: Option<u32>,
    /// 输入里的图片 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_tokens: Option<u32>,
    /// 输入里的文本 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_tokens: Option<u32>,
}

impl PromptTokensDetails {
    fn merge(&mut self, rhs: Self) {
        fn add(a: &mut Option<u32>, b: Option<u32>) {
            if let Some(b) = b {
                *a = Some(a.unwrap_or(0) + b);
            }
        }
        add(&mut self.cached_tokens, rhs.cached_tokens);
        add(&mut self.cache_write_tokens, rhs.cache_write_tokens);
        add(&mut self.audio_tokens, rhs.audio_tokens);
        add(&mut self.image_tokens, rhs.image_tokens);
        add(&mut self.text_tokens, rhs.text_tokens);
    }
}

/// 输出侧的 token 明细（OpenAI `completion_tokens_details`）。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompletionTokensDetails {
    /// 思考（reasoning）token 数；它已计入 `completion_tokens`，别再重复累加。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
    /// 输出里的音频 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_tokens: Option<u32>,
    /// Predicted Outputs 命中预测的 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_prediction_tokens: Option<u32>,
    /// Predicted Outputs 未命中预测的 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_prediction_tokens: Option<u32>,
    /// 输出里的文本 token 数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_tokens: Option<u32>,
}

impl CompletionTokensDetails {
    fn merge(&mut self, rhs: Self) {
        fn add(a: &mut Option<u32>, b: Option<u32>) {
            if let Some(b) = b {
                *a = Some(a.unwrap_or(0) + b);
            }
        }
        add(&mut self.reasoning_tokens, rhs.reasoning_tokens);
        add(&mut self.audio_tokens, rhs.audio_tokens);
        add(
            &mut self.accepted_prediction_tokens,
            rhs.accepted_prediction_tokens,
        );
        add(
            &mut self.rejected_prediction_tokens,
            rhs.rejected_prediction_tokens,
        );
        add(&mut self.text_tokens, rhs.text_tokens);
    }
}

/// token 消耗。
///
/// 三个计数是骨感事实（每个端点都有），两个明细按 OpenAI 的
/// `prompt_tokens_details` / `completion_tokens_details` 对齐；端点不返回就整段省略。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    /// 输入 token 数。
    #[serde(default)]
    pub prompt_tokens: u32,
    /// 输出 token 数。
    #[serde(default)]
    pub completion_tokens: u32,
    /// 总 token 数。
    #[serde(default)]
    pub total_tokens: u32,
    /// 输入侧明细。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// 输出侧明细。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

impl Usage {
    /// 命中缓存的输入 token 数；端点没报明细时为 `None`（调用方据此退回全价，而不是猜 0）。
    #[must_use]
    pub fn cached_tokens(&self) -> Option<u32> {
        self.prompt_tokens_details.and_then(|d| d.cached_tokens)
    }

    /// 思考 token 数；端点没报明细时为 `None`。
    #[must_use]
    pub fn reasoning_tokens(&self) -> Option<u32> {
        self.completion_tokens_details
            .and_then(|d| d.reasoning_tokens)
    }
}

impl AddAssign for Usage {
    fn add_assign(&mut self, rhs: Usage) {
        self.prompt_tokens += rhs.prompt_tokens;
        self.completion_tokens += rhs.completion_tokens;
        self.total_tokens += rhs.total_tokens;
        if let Some(rhs) = rhs.prompt_tokens_details {
            self.prompt_tokens_details
                .get_or_insert_with(PromptTokensDetails::default)
                .merge(rhs);
        }
        if let Some(rhs) = rhs.completion_tokens_details {
            self.completion_tokens_details
                .get_or_insert_with(CompletionTokensDetails::default)
                .merge(rhs);
        }
    }
}

/// 对话消息。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Message {
    /// 说话方。
    pub role: Role,
    /// 内容片段（文本 / 图片），可为空：只带工具调用的 assistant 消息没有内容。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Part>,
    /// 模型输出的思考内容，独立于 `content`；是否回传由 `.echo_reasoning` 控制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Arc<str>>,
    /// 拒答文本（OpenAI assistant 消息的 `refusal`）；与 `content` 分列，不混成一段正文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Arc<str>>,
    /// 本条 assistant 消息发起的工具调用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// `role == Tool` 时指向它回应的那次调用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 这条消息的真实来源（不是用户写的）：`tool_vision` 表示工具读取的图片以
    /// 视觉附件形式注入；`None` 表示用户/模型的正常发言。
    ///
    /// 它不是上下文的一部分（线格式里没有这个键），只是给宿主的渲染线索：
    /// 同一句「这是那张图」，用户附的和工具读的，界面上不该长得一样。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Arc<str>>,
    /// 这条消息产生的时刻（Unix 毫秒）。**不进线格式**——线格式由 `WireMessage` 独占
    /// 映射（见 `llm/openai.rs`），多一个键就会被 OpenAI 兼容端点拒。
    ///
    /// 它带来三件原本算不出来的事：一条消息什么时候说的（界面显示时间）、一次 run 的墙钟
    /// （首条到末条）、每次工具执行多久（`tool_calls` 那条 assistant 到配对的 `role=tool`
    /// 之间的差）。`Turn.duration` 只量模型调用，不含工具执行，两者互补而不是重复。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// 消息来源标记：工具读取的图片附件。
pub const SOURCE_TOOL_VISION: &str = "tool_vision";

/// 空白消息（`Role::User`、无内容、无时刻）。给外部「先建再填」和
/// `Message { role, ..Default::default() }` 用：`Message` 的字段会继续长，
/// 靠它构造的代码不必每加一个字段就改一次。
impl Default for Message {
    fn default() -> Self {
        Self {
            role: Role::User,
            content: Vec::new(),
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        }
    }
}

impl Message {
    /// 构造 system 消息。
    pub fn system(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::System,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        }
    }

    /// 构造 user 消息。
    pub fn user(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::User,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        }
    }

    /// 构造一条纯文本 assistant 消息。
    ///
    /// 内核自己产出的 assistant 消息由流式累积器构造（可能同时带 `tool_calls`），
    /// 这个构造器是给宿主用的：注入历史、伪造示例对话、写测试。
    pub fn assistant(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::Assistant,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        }
    }

    /// 构造与某个工具调用配对的 tool 结果消息。
    pub fn tool(call_id: &str, text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::Tool,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_string()),
            source: None,
            at: None,
        }
    }

    /// 构造一条只含图片片段的 user 消息。
    ///
    /// 工具回传的图片附件（`ToolResult.images`）与 `.image()` 附加的用户图片都走它：
    /// OpenAI 兼容端点的 `role=tool` 消息只接受文本，图片必须作为独立的 user 消息追加。
    pub fn images(parts: Vec<Part>) -> Self {
        Self {
            role: Role::User,
            content: parts,
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        }
    }

    /// 打上时刻；**已有就不动**——起点历史自带的时间不该被本次运行覆盖。
    #[must_use]
    pub fn stamped(mut self, at_ms: u64) -> Self {
        self.stamp(at_ms);
        self
    }

    /// 就地补时刻，规则同 `stamped`。
    pub fn stamp(&mut self, at_ms: u64) {
        if self.at.is_none() {
            self.at = Some(at_ms);
        }
    }

    /// 拼接全部文本片段。
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Text { text } = part {
                out.push_str(text);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_part_roundtrips_through_json() {
        let msg = Message {
            role: Role::User,
            content: vec![
                Part::Text {
                    text: "看图".into(),
                },
                Part::Image {
                    mime: "image/png".into(),
                    data: "QUJD".into(),

                    detail: None,
                },
            ],
            reasoning: None,
            refusal: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            source: None,
            at: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            json.contains("\"data\":\"QUJD\""),
            "图片数据应扁平序列化: {json}"
        );
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, msg);
        assert_eq!(back.text(), "看图");
    }

    #[test]
    fn cloned_image_part_shares_payload() {
        let original = Part::Image {
            mime: "image/png".into(),
            data: "QUJD".into(),
            detail: None,
        };
        let cloned = original.clone();
        match (&original, &cloned) {
            (Part::Image { data: a, .. }, Part::Image { data: b, .. }) => assert!(
                std::sync::Arc::ptr_eq(a, b),
                "图片载荷应共享底层缓冲，而不是复制"
            ),
            _ => panic!("类型不应改变"),
        }
    }
}
