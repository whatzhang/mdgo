//! OpenAI 兼容适配器（实现 [`ChatTransport`]）。
//!
//! 不在本层重写 HTTP：直接复用 `core::loop::OpenAiAdapter`（传输 seam），
//! 它已负责 base_url 归一化、流式/非流式解析与错误映射，底层走共享连接池。
//!
//! 协议细节：
//! - `system` 作为 `messages[0]`（OpenAI 兼容协议把 system 放消息数组里）；
//! - `max_tokens` / `temperature` 透传到请求体；
//! - 空内容（只有 reasoning_content 或 content 为空）视为失败，避免前端静默显示空白。

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::core::r#loop::{
    CompletionRequest, LlmAdapter, LlmMessage, LlmRole, OpenAiAdapter,
};
use crate::services::model_catalog::LlmProtocol;

use super::{ChatError, ChatRequest, ChatTransport};

/// OpenAI 兼容协议对话适配器。
pub struct OpenAiChatTransport {
    adapter: OpenAiAdapter,
}

impl OpenAiChatTransport {
    /// 按请求构造（`model` / `base_url` / `api_key` 都来自请求）。
    pub fn new(req: &ChatRequest) -> Self {
        Self {
            adapter: OpenAiAdapter::new(
                req.base_url.clone(),
                req.model.clone(),
                req.api_key.clone(),
                None,
            ),
        }
    }
}

#[async_trait]
impl ChatTransport for OpenAiChatTransport {
    fn protocol(&self) -> LlmProtocol {
        LlmProtocol::OpenAiCompatible
    }

    async fn complete(&self, req: &ChatRequest) -> Result<String, ChatError> {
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
    fn reports_openai_protocol() {
        let req = ChatRequest::new(LlmProtocol::OpenAiCompatible, "https://a.com/v1", "m", "hi");
        assert_eq!(OpenAiChatTransport::new(&req).protocol(), LlmProtocol::OpenAiCompatible);
    }
}
