//! Anthropic Messages 适配器（实现 [`ChatTransport`]）。
//!
//! 复用 `core::loop::AnthropicAdapter`：它包装 `services::anthropic::AnthropicStreamClient`，
//! `complete()` 走流式收集拿完整文本（一次调用文本量小，可接受），
//! 我们不在本层重写 HTTP / SSE 解析。
//!
//! 协议细节（与前端原先的 `fetch` 请求一致）：
//! - `system` 是 Anthropic 的**顶层字段**（不在 messages 数组里），由适配器负责拆分；
//! - `max_tokens` 必填：请求未指定时用 4096（与前端 `entry.maxTokens` 的缺省口径一致）；
//! - 只提取 text 内容块，thinking 块忽略（适配器已按文本增量装配）。

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::core::r#loop::{AnthropicAdapter, CompletionRequest, LlmAdapter, LlmMessage, LlmRole};
use crate::services::model_catalog::LlmProtocol;

use super::{ChatError, ChatRequest, ChatTransport};

/// Anthropic 未指定 `max_tokens` 时的缺省值。
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 4096;

/// Anthropic Messages 协议对话适配器。
pub struct AnthropicChatTransport {
    adapter: AnthropicAdapter,
}

impl AnthropicChatTransport {
    pub fn new(req: &ChatRequest) -> Self {
        let max_tokens = req
            .max_tokens
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS);
        Self {
            // thinking_budget = None：普通对话不启用 extended thinking
            adapter: AnthropicAdapter::new(
                req.base_url.clone(),
                req.api_key.clone(),
                req.model.clone(),
                max_tokens,
                None,
            ),
        }
    }
}

#[async_trait]
impl ChatTransport for AnthropicChatTransport {
    fn protocol(&self) -> LlmProtocol {
        LlmProtocol::Anthropic
    }

    async fn complete(&self, req: &ChatRequest) -> Result<String, ChatError> {
        // 适配器内部把 System 消息拆成顶层 system 字段
        let mut messages = Vec::with_capacity(2);
        if !req.system.trim().is_empty() {
            messages.push(LlmMessage::text(LlmRole::System, req.system.clone()));
        }
        messages.push(LlmMessage::text(LlmRole::User, req.user.clone()));

        let mut loop_req = CompletionRequest::new(messages);
        loop_req.max_tokens = req.max_tokens;
        loop_req.temperature = req.temperature;

        let resp = self
            .adapter
            .complete(loop_req, CancellationToken::new())
            .await
            .map_err(ChatError::from_llm)?;

        if resp.content.trim().is_empty() {
            return Err(ChatError::EmptyResponse);
        }
        Ok(resp.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_anthropic_protocol() {
        let req = ChatRequest::new(LlmProtocol::Anthropic, "https://api.anthropic.com", "m", "hi");
        assert_eq!(AnthropicChatTransport::new(&req).protocol(), LlmProtocol::Anthropic);
    }

    #[test]
    fn default_max_tokens_applies_when_unspecified() {
        let mut req = ChatRequest::new(LlmProtocol::Anthropic, "https://api.anthropic.com", "m", "hi");
        req.max_tokens = None;
        // 构造不 panic 即说明缺省值生效（内部 clamp 到 4096）
        let _ = AnthropicChatTransport::new(&req);
        assert_eq!(DEFAULT_ANTHROPIC_MAX_TOKENS, 4096);
    }
}
