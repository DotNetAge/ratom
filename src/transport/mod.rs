//! 传输层：native（reqwest）与 wasm（fetch）两种实现，按目标平台 cfg 选择。

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::Stream;

use crate::context::Cancel;
use crate::error::LlmError;

/// 模型响应的字节流。宿主注入自定义传输时返回同类型流即可。
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, LlmError>> + Send>>;

/// 模型 HTTP 传输通道。通过 [`crate::OpenAi::transport`] 注入，
/// 可把请求交给自有代理、宿主原生壳或自定义 JS `fetch`。
#[async_trait]
pub trait Transport: Send + Sync {
    /// 向模型端点发起 POST，返回响应字节流。
    async fn post(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        cancel: &Cancel,
        timeout: Duration,
    ) -> Result<ByteStream, LlmError>;
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(feature = "openai")]
mod native;
#[cfg(target_arch = "wasm32")]
#[cfg(feature = "openai")]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
#[cfg(feature = "openai")]
pub(crate) fn default_transport() -> Box<dyn Transport> {
    Box::new(native::NativeTransport)
}

#[cfg(target_arch = "wasm32")]
#[cfg(feature = "openai")]
pub(crate) fn default_transport() -> Box<dyn Transport> {
    Box::new(wasm::WasmTransport)
}
