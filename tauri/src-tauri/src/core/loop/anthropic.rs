//! Anthropic Messages 适配器（实现 [`LlmAdapter`]）——完成 LLM seam 的协议统一。
//!
//! 包装 `services::anthropic::AnthropicStreamClient`（Chat 最小协议面：SSE text_delta +
//! usage + 取消传播）：`stream()` 经 mpsc 通道把回调事件转为 [`StreamEvent`] 流；
//! `complete()` 走流式收集。由此 **v3 对话与 Agent 路径均可支持 Anthropic**（消除
//! "Agent 模式暂不支持 Anthropic" 的 rig 路径限制）。
//!
//! 说明：现有客户端不含工具编排（tool_use/tool_result 块），v3 Agent 路径使用 Anthropic
//! 时模型不可见工具（等同纯对话）；工具协议映射后续扩展。

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use super::llm_seam::{CompletionRequest, CompletionResponse, LlmAdapter};
use super::types::{FinishReason, LlmError, LlmMessage, LlmRole, StreamEvent, TokenUsage};
use crate::services::anthropic::{AnthropicEvent, AnthropicMessage, AnthropicStreamClient};

/// Anthropic Messages 适配器。
#[derive(Clone)]
pub struct AnthropicAdapter {
    client: AnthropicStreamClient,
    model: String,
}

impl AnthropicAdapter {
    /// `max_tokens`：0 = 客户端默认（4096）；`thinking_budget`：None = 不启用 extended thinking。
    pub fn new(
        base_url: String,
        api_key: String,
        model: String,
        max_tokens: u32,
        thinking_budget: Option<u32>,
    ) -> Self {
        let client = AnthropicStreamClient::new(base_url, api_key, model.clone(), max_tokens, thinking_budget);
        Self { client, model }
    }
}

/// 把 [`LlmMessage`] 转为 Anthropic Messages 内容块。
///
/// 关键映射：
/// - assistant `ToolCall` → `{type:"tool_use", id, name, input}`
/// - tool/user `ToolResult` → user `{type:"tool_result", tool_use_id, content, is_error}`
/// - system 仍是顶层字段，不进入 messages。
fn split_system(req: &CompletionRequest) -> (Option<String>, Vec<AnthropicMessage>) {
    let system = {
        let mut parts = Vec::new();
        for m in req.messages.iter().filter(|m| m.role == LlmRole::System) {
            let text = m.plain_text();
            if !text.trim().is_empty() {
                parts.push(text);
            }
        }
        if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
    };

    let mut messages: Vec<AnthropicMessage> = Vec::new();
    for m in req.messages.iter().filter(|m| m.role != LlmRole::System) {
        let mut blocks: Vec<serde_json::Value> = Vec::new();
        for block in &m.content {
            match block {
                crate::core::r#loop::ContentBlock::Text(text) => {
                    if !text.is_empty() {
                        blocks.push(serde_json::json!({"type": "text", "text": text}));
                    }
                }
                crate::core::r#loop::ContentBlock::ToolCall(tc) => {
                    let input = serde_json::from_str::<serde_json::Value>(&tc.arguments)
                        .unwrap_or_else(|_| serde_json::json!({}));
                    blocks.push(serde_json::json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": input,
                    }));
                }
                crate::core::r#loop::ContentBlock::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                } => {
                    blocks.push(serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": content,
                        "is_error": is_error,
                    }));
                }
            }
        }
        if blocks.is_empty() {
            continue;
        }
        // Anthropic 只接受 user / assistant；tool 结果必须放进 user 消息。
        // 连续的 tool 消息合并成一个 user 消息，避免出现空 role 或连续 user 被拒。
        let role = if m.role == LlmRole::Assistant { "assistant" } else { "user" };
        let content = serde_json::Value::Array(blocks);
        if role == "user" {
            if let Some(last) = messages.last_mut() {
                if last.role == "user" {
                    if let (Some(arr), serde_json::Value::Array(next)) =
                        (last.content.as_array_mut(), &content)
                    {
                        arr.extend(next.iter().cloned());
                        continue;
                    }
                }
            }
        }
        messages.push(AnthropicMessage { role: role.to_string(), content });
    }
    (system, messages)
}

fn anthropic_tools(req: &CompletionRequest) -> Vec<serde_json::Value> {
    req.tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters.clone(),
            })
        })
        .collect()
}

fn map_stop_reason(reason: &str) -> FinishReason {
    match reason {
        "tool_use" => FinishReason::ToolCalls,
        "max_tokens" => FinishReason::Length,
        "refusal" => FinishReason::ContentFilter,
        "end_turn" | "stop_sequence" | "pause_turn" => FinishReason::Stop,
        other => FinishReason::Other(other.to_string()),
    }
}

#[async_trait]
impl LlmAdapter for AnthropicAdapter {
    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<CompletionResponse, LlmError> {
        // 现有客户端仅流式；complete 走流式收集（可接受：规划/摘要等调用文本量小）
        let mut stream = self.stream(req, cancel).await?;
        let mut content = String::new();
        let mut usage: Option<TokenUsage> = None;
        let mut tool_calls = Vec::new();
        let mut finish_reason = FinishReason::Stop;
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::TextDelta(t)) => content.push_str(&t),
                Ok(StreamEvent::ToolCall { call, .. }) => tool_calls.push(call),
                Ok(StreamEvent::Usage(u)) => usage = Some(u),
                Ok(StreamEvent::Finish(reason)) => { finish_reason = reason; break; }
                Err(e) => return Err(e),
                _ => {}
            }
        }
        Ok(CompletionResponse {
            content,
            tool_calls,
            usage,
            finish_reason: Some(finish_reason),
        })
    }

    async fn stream(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, LlmError>> + Send>>, LlmError> {
        let (system, messages) = split_system(&req);
        if messages.is_empty() {
            return Err(LlmError::InvalidRequest("消息列表为空".into()));
        }
        let tools = anthropic_tools(&req);
        // **先发起请求再返回流**：启动阶段的 429/5xx/连接失败必须以 `Err` 从 stream()
        // 返回，loop 的 `stream_with_retry` 才能退避重试（旧实现在 spawn 内部发起，
        // 错误只能从流里冒出来，启动重试对 Anthropic 完全失效）。
        let opened = self
            .client
            .open_stream(system.as_deref(), &messages, &tools)
            .await
            .map_err(map_anthropic_error)?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent, LlmError>>(64);
        let cancel2 = cancel.clone();
        let tx_cb = tx.clone();
        let tool_index = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // 回调 → 通道（Delta/Usage 实时转发）；结束后发送 Finish/错误并随任务结束关闭通道
        tokio::spawn(async move {
            let result = opened
                .pump(cancel2, |ev| match ev {
                    AnthropicEvent::Delta(t) => {
                        let _ = tx_cb.try_send(Ok(StreamEvent::TextDelta(t)));
                    }
                    AnthropicEvent::ToolUse { id, name, input } => {
                        let index = tool_index.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let call = crate::core::r#loop::ToolCall {
                            id,
                            name,
                            arguments: input.to_string(),
                        };
                        let _ = tx_cb.try_send(Ok(StreamEvent::ToolCall { index, call }));
                    }
                    AnthropicEvent::Finish(reason) => {
                        let _ = tx_cb.try_send(Ok(StreamEvent::Finish(map_stop_reason(&reason))));
                    }
                    AnthropicEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    } => {
                        // 归一化为 OpenAI 口径：prompt_tokens **包含**被缓存的输入 token
                        // （Anthropic 的 input_tokens 只统计未命中缓存的输入），
                        // 这样 cached / prompt 才是真正的命中率，total 也不会漏计缓存部分。
                        let prompt_tokens = input_tokens
                            .saturating_add(cache_read_input_tokens)
                            .saturating_add(cache_creation_input_tokens);
                        let _ = tx_cb.try_send(Ok(StreamEvent::Usage(TokenUsage {
                            prompt_tokens,
                            completion_tokens: output_tokens,
                            total_tokens: prompt_tokens.saturating_add(output_tokens),
                            cached_input_tokens: cache_read_input_tokens,
                            cache_creation_input_tokens,
                        })));
                    }
                })
                .await;
            match result {
                Ok(_) => {
                    let _ = tx.send(Ok(StreamEvent::Finish(FinishReason::Stop))).await;
                }
                Err(e) => {
                    // 保留状态码分类：401/403 不再被当成"可重试 provider 错误"，
                    // 上下文溢出也能被 OverflowRetryHook 识别。
                    let _ = tx.send(Err(map_anthropic_error(e))).await;
                }
            }
        });
        let stream = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

/// 把 Anthropic 客户端错误映射为协议无关的 [`LlmError`]。
///
/// 旧实现所有失败都包成 `LlmError::Provider`（"保守可重试"），副作用是：
/// - 401/403/400 也会被退避重试，一次配错 Key 要多等数秒；
/// - `ContextOverflow` 永远不出现，`OverflowRetryHook`/`emergency_compact` 对 Anthropic 无效。
fn map_anthropic_error(e: crate::services::anthropic::AnthropicError) -> LlmError {
    if e.is_context_overflow() {
        return LlmError::ContextOverflow;
    }
    if e.is_retryable() {
        return match e.status {
            Some(code) => LlmError::StatusCode(code, e.message),
            None => LlmError::Http(e.message),
        };
    }
    LlmError::InvalidRequest(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::anthropic::AnthropicError;

    fn err(status: Option<u16>, message: &str) -> AnthropicError {
        AnthropicError { status, message: message.to_string() }
    }

    /// 三类失败必须映射到不同 `LlmError`：溢出→压缩重试；429/5xx→退避重试；
    /// 401/403/400→立即失败（旧实现全部塌成 Provider，三者都被"可重试"）。
    #[test]
    fn error_mapping_separates_overflow_retryable_and_fatal() {
        assert!(
            matches!(
                map_anthropic_error(err(
                    Some(400),
                    "Anthropic API 错误 (400 Bad Request): prompt is too long: 210000 tokens"
                )),
                LlmError::ContextOverflow
            ),
            "400 + prompt is too long 必须映射为 ContextOverflow"
        );

        match map_anthropic_error(err(Some(429), "Anthropic API 错误 (429): rate limited")) {
            LlmError::StatusCode(code, _) => assert_eq!(code, 429, "429 应保留状态码以便退避重试"),
            other => panic!("429 应映射为 StatusCode，实际：{other:?}"),
        }

        assert!(
            matches!(
                map_anthropic_error(err(Some(401), "Anthropic API 错误 (401): invalid x-api-key")),
                LlmError::InvalidRequest(_)
            ),
            "401 不应被当成可重试错误"
        );

        assert!(
            matches!(
                map_anthropic_error(err(None, "Anthropic 请求失败: connection reset")),
                LlmError::Http(_)
            ),
            "无状态码的传输错误应映射为 Http（可重试）"
        );
    }

    /// 不可重试性必须能被 loop 的通用判定识别（否则请求钩子仍会重试）。
    #[test]
    fn fatal_error_is_not_retryable_but_transient_is() {
        let fatal = map_anthropic_error(err(Some(403), "Anthropic API 错误 (403): forbidden"));
        assert!(
            matches!(fatal, LlmError::InvalidRequest(_)),
            "403 必须是确定性失败"
        );
        let transient = map_anthropic_error(err(Some(529), "Anthropic API 错误 (529): overloaded"));
        assert!(transient.is_retryable(), "529 限载必须可重试");
    }
}
