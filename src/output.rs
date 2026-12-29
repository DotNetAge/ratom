//! 工具输出增量通道。
//!
//! 内核为**每一次工具调用**建一个 [`OutputSink`]，把它绑在调用级的 [`crate::RunCx`] 上。
//! 工具只管往里写文本，不必知道自己的名字与 `call_id`，也不必知道事件长什么样：
//!
//! ```no_run
//! # use ratom::{RunCx, ToolResult, BoxError};
//! # async fn demo(cx: &RunCx) -> Result<ToolResult, BoxError> {
//! cx.write("正在编译…\n");        // 有人订阅时立刻变成一条 tool_output_delta 事件
//! cx.write("完成：0 error\n");
//! # Ok(ToolResult::text("ok"))
//! # }
//! ```
//!
//! 三条边界（见 `DESIGN.md` §5.2）：
//!
//! - **增量只是预览**：回给模型的正文仍然只有工具收尾时那一整段 `ToolResult.text`，
//!   写进 `role=tool` 消息一次成型。OpenAI 的 `role=tool` 消息没有增量形态，
//!   把增量当正文写会让模型看到重复内容。
//! - **没有订阅者就不做事**：`on_event` 为空时内核根本不建 sink，`cx.write()` 是空操作，
//!   不订阅事件的宿主不为别人的观察成本付费。
//! - **有上限**：单次调用最多推送 [`TOOL_STREAM_MAX_CHARS`] 字符，超了发一次说明就停，
//!   卡死的工具不能把事件带宽与内存吃满。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// 单次工具调用最多推送多少字符的增量（超过即停，并补一条说明）。
pub const TOOL_STREAM_MAX_CHARS: usize = 200_000;

/// 缓冲多少字符发一次事件：太小会被逐行刷屏，太大就失去「实时」的意义。
pub const STREAM_FLUSH_CHARS: usize = 256;

/// 一条工具调用的输出增量通道（可克隆，克隆共享同一份缓冲与计数）。
#[derive(Clone)]
pub struct OutputSink {
    inner: Arc<SinkInner>,
}

struct SinkInner {
    name: String,
    call_id: String,
    emit: Arc<dyn Fn(String) + Send + Sync>,
    buf: Mutex<String>,
    sent: AtomicUsize,
    limit: usize,
    /// 只发一次「已达上限」，之后的写入静默丢弃。
    limit_reported: AtomicBool,
}

impl std::fmt::Debug for OutputSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputSink")
            .field("name", &self.inner.name)
            .field("call_id", &self.inner.call_id)
            .field("sent", &self.inner.sent.load(Ordering::Relaxed))
            .field("limit", &self.inner.limit)
            .finish()
    }
}

impl OutputSink {
    pub(crate) fn new(
        name: String,
        call_id: String,
        emit: Arc<dyn Fn(String) + Send + Sync>,
        limit: usize,
    ) -> Self {
        Self {
            inner: Arc::new(SinkInner {
                name,
                call_id,
                emit,
                buf: Mutex::new(String::new()),
                sent: AtomicUsize::new(0),
                limit,
                limit_reported: AtomicBool::new(false),
            }),
        }
    }

    /// 这条通道绑定的工具名。
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// 这条通道绑定的调用 ID。
    pub fn call_id(&self) -> &str {
        &self.inner.call_id
    }

    /// 已经推送出去的字符数。
    pub fn sent(&self) -> usize {
        self.inner.sent.load(Ordering::Relaxed)
    }

    /// 是否还能继续推送（达到上限后为 `false`，工具可据此停止读取）。
    pub fn is_live(&self) -> bool {
        self.inner.sent.load(Ordering::Relaxed) < self.inner.limit
    }

    /// 写一段增量。空串直接忽略；攒够 [`STREAM_FLUSH_CHARS`] 字符才发一次事件。
    pub fn write(&self, delta: impl AsRef<str>) {
        let delta = delta.as_ref();
        if delta.is_empty() {
            return;
        }
        if !self.is_live() {
            self.report_limit();
            return;
        }
        let mut buf = self.inner.buf.lock().unwrap_or_else(|e| e.into_inner());
        buf.push_str(delta);
        if buf.chars().count() >= STREAM_FLUSH_CHARS {
            let text = std::mem::take(&mut *buf);
            drop(buf);
            self.push(text);
        }
    }

    /// 立刻把缓冲里的增量发出去（工具收尾前调；内核在发 `tool_exec_end` 之前也会调）。
    pub fn flush(&self) {
        let text = {
            let mut buf = self.inner.buf.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *buf)
        };
        if !text.is_empty() {
            self.push(text);
        }
    }

    fn push(&self, text: String) {
        let room = self.inner.limit.saturating_sub(self.sent_all());
        if room == 0 {
            self.report_limit();
            return;
        }
        // 上限按字符计：超出的部分宁可截在 UTF-8 边界上，也不发半条事件。
        let out = if text.chars().count() > room {
            text.chars().take(room).collect::<String>()
        } else {
            text
        };
        let n = out.chars().count();
        self.inner.sent.fetch_add(n, Ordering::Relaxed);
        (self.inner.emit)(out);
    }

    fn sent_all(&self) -> usize {
        self.inner.sent.load(Ordering::Relaxed)
    }

    fn report_limit(&self) {
        if self.inner.limit_reported.swap(true, Ordering::Relaxed) {
            return;
        }
        (self.inner.emit)("…（流式输出已达上限，后续增量不再推送）…".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink_with(limit: usize) -> (OutputSink, Arc<Mutex<Vec<String>>>) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let recorder = got.clone();
        let emit: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |s: String| {
            recorder.lock().unwrap().push(s);
        });
        (
            OutputSink::new("bash".into(), "c1".into(), emit, limit),
            got,
        )
    }

    #[test]
    fn small_writes_are_coalesced_until_flush() {
        let (sink, got) = sink_with(TOOL_STREAM_MAX_CHARS);
        sink.write("a");
        sink.write("b");
        assert!(got.lock().unwrap().is_empty(), "未攒够阈值前不应发事件");
        sink.flush();
        assert_eq!(got.lock().unwrap().as_slice(), ["ab"]);
    }

    #[test]
    fn writes_past_the_threshold_go_out_immediately() {
        let (sink, got) = sink_with(TOOL_STREAM_MAX_CHARS);
        sink.write("x".repeat(STREAM_FLUSH_CHARS));
        assert_eq!(got.lock().unwrap().len(), 1, "攒够一次阈值就应立刻发出");
        assert_eq!(sink.sent(), STREAM_FLUSH_CHARS);
    }

    #[test]
    fn limit_truncates_and_reports_once() {
        let (sink, got) = sink_with(10);
        sink.write("1234567890abcdef");
        sink.flush();
        sink.write("more");
        sink.flush();
        let all = got.lock().unwrap().join("");
        assert!(all.starts_with("1234567890"), "实得 {:?}", all);
        assert_eq!(all.matches("已达上限").count(), 1, "上限说明只发一次");
        assert!(!sink.is_live());
    }

    #[test]
    fn empty_writes_are_ignored() {
        let (sink, got) = sink_with(100);
        sink.write("");
        sink.flush();
        assert!(got.lock().unwrap().is_empty());
    }
}
