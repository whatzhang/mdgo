//! Anthropic 适配器：用最小 `messages` 请求验证连通性。
//!
//! Anthropic Messages API **没有** `GET /models` 之类的列表接口
//! （模型清单是静态的，写在前端厂商配置里），因此连通性测试退化为：
//! 发一次 `max_tokens` 极小的 `messages` 请求，能拿到非 2xx 之外的响应即视为通。
//!
//! 契约细节（与前端原有 `anthropic` 分支保持一致）：
//! - 头：`x-api-key` + `anthropic-version: 2023-06-01`；
//! - 体：`{ model, max_tokens, messages: [{role:"user", content:"ping"}] }`，
//!   `model` 为空时用内置默认（前端同为 `claude-sonnet-4-5`）；
//! - 成功时返回**空模型列表**：该协议无列表能力，但连通性已验证，
//!   调用方据此不覆盖用户手填的模型名。

use async_trait::async_trait;
use serde_json::json;

use crate::core::http;

use super::{
    ANTHROPIC_PROBE_MAX_TOKENS, CatalogError, LlmProtocol, ModelDiscovery,
    PROBE_TIMEOUT, ProbeRequest, anthropic_messages_url, read_error_message,
};

/// 未填模型名时用于探测的默认模型（与前端一致）。
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-4-5";

/// Anthropic Messages 协议适配器。
pub struct AnthropicDiscovery;

#[async_trait]
impl ModelDiscovery for AnthropicDiscovery {
    fn protocol(&self) -> LlmProtocol {
        LlmProtocol::Anthropic
    }

    async fn discover(&self, req: &ProbeRequest) -> Result<Vec<String>, CatalogError> {
        let url = anthropic_messages_url(&req.base_url);
        let model = if req.model.trim().is_empty() {
            DEFAULT_ANTHROPIC_MODEL
        } else {
            req.model.trim()
        };
        // `max_tokens` 必填且必须为正；取 min(用户值, 1024)，至少 1
        let max_tokens = req.max_tokens.clamp(1, ANTHROPIC_PROBE_MAX_TOKENS);
        let body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": [{ "role": "user", "content": "ping" }],
        });

        // 请求前先记目标地址与探测参数：地址/模型推导错了这里能立刻看出来
        log::info!(
            "[model_catalog][anthropic] POST {} (model={} max_tokens={} api_key={})",
            url,
            model,
            max_tokens,
            if req.api_key.trim().is_empty() { "未配置" } else { "已配置" }
        );

        let resp = http::shared()
            .post(&url)
            .timeout(PROBE_TIMEOUT)
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", req.api_key.trim())
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                log::warn!("[model_catalog][anthropic] 请求失败 url={} err={}", url, e);
                CatalogError::Transport(e.to_string())
            })?;

        let status = resp.status();
        log::info!("[model_catalog][anthropic] 响应 status={}", status);
        if !status.is_success() {
            let message = read_error_message(resp).await;
            log::warn!(
                "[model_catalog][anthropic] 非 2xx status={} message={}",
                status.as_u16(),
                message
            );
            return Err(CatalogError::Http {
                status: status.as_u16(),
                message,
            });
        }

        // 该协议没有模型列表接口：连通性已验证，返回空列表
        log::info!("[model_catalog][anthropic] 探测成功（无列表接口，返回空列表）");
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_max_tokens_into_anthropic_probe_range() {
        // 探测请求只需极小输出：上限 1024、下限 1，避免用户填入极大值把成本放大
        assert_eq!(0u32.clamp(1, ANTHROPIC_PROBE_MAX_TOKENS), 1);
        assert_eq!(4096u32.clamp(1, ANTHROPIC_PROBE_MAX_TOKENS), 1024);
        assert_eq!(512u32.clamp(1, ANTHROPIC_PROBE_MAX_TOKENS), 512);
    }

    #[test]
    fn adapter_reports_anthropic_protocol() {
        assert_eq!(AnthropicDiscovery.protocol(), LlmProtocol::Anthropic);
    }
}
