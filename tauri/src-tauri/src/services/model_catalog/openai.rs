//! OpenAI 兼容适配器：`GET {base}/models` 发现模型列表。
//!
//! 这是覆盖绝大多数 provider 的通道（OpenAI / DeepSeek / 火山方舟 / 通义 /
//! LM Studio / Ollama 等均提供 `/models`）。
//!
//! 契约细节（与前端原有 `fetch` 分支保持一致）：
//! - 鉴权：`Authorization: Bearer <key>`；**key 为空时不下发该头**——本地推理服务
//!   （LM Studio / Ollama）允许匿名访问，下发空 Bearer 反而可能被网关拒绝；
//! - `404`：明确提示"不支持模型列表接口，请手动填写模型名称"（部分网关只实现
//!   `chat/completions`，这是预期内的能力缺失，不是错误配置）；
//! - 其它非 2xx：尽量取出 provider 的错误描述再报错。

use async_trait::async_trait;

use crate::core::http;

use super::{
    CatalogError, LlmProtocol, ModelDiscovery, PROBE_TIMEOUT, ProbeRequest, openai_endpoints,
    read_error_message,
};

/// OpenAI 兼容协议适配器（无状态，可零成本构造）。
pub struct OpenAiCompatibleDiscovery;

#[async_trait]
impl ModelDiscovery for OpenAiCompatibleDiscovery {
    fn protocol(&self) -> LlmProtocol {
        LlmProtocol::OpenAiCompatible
    }

    async fn discover(&self, req: &ProbeRequest) -> Result<Vec<String>, CatalogError> {
        let (_, models_url) = openai_endpoints(&req.base_url);
        let api_key = req.api_key.trim();

        // 请求前先记目标地址：地址推导错了（例如少了 /v1、多了重复后缀）这里能立刻看出来
        log::info!(
            "[model_catalog][openai] GET {} (api_key={})",
            models_url,
            if api_key.is_empty() { "未配置" } else { "已配置" }
        );

        let mut builder = http::shared().get(&models_url).timeout(PROBE_TIMEOUT);
        if !api_key.is_empty() {
            builder = builder.bearer_auth(api_key);
        }

        let resp = builder.send().await.map_err(|e| {
            // 网络层失败（DNS/连接/TLS/超时）：把目标地址一起记下，便于区分"地址不存在"与"网络不通"
            log::warn!("[model_catalog][openai] 请求失败 url={} err={}", models_url, e);
            CatalogError::Transport(e.to_string())
        })?;

        let status = resp.status();
        log::info!("[model_catalog][openai] 响应 status={}", status);

        if status == reqwest::StatusCode::NOT_FOUND {
            log::warn!(
                "[model_catalog][openai] 404: 该服务未实现 GET /models（预期内，引导用户手填模型名）"
            );
            return Err(CatalogError::ModelsNotSupported);
        }
        if !status.is_success() {
            let message = read_error_message(resp).await;
            log::warn!(
                "[model_catalog][openai] 非 2xx status={} message={}",
                status.as_u16(),
                message
            );
            return Err(CatalogError::Http {
                status: status.as_u16(),
                message,
            });
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| CatalogError::Parse(e.to_string()))?;
        let ids = parse_model_ids(&body);
        log::info!("[model_catalog][openai] 解析完成 models={}", ids.len());
        Ok(ids)
    }
}

/// 从 `/models` 响应体中提取模型 id。
///
/// 标准形态是 `{ "data": [ { "id": "..." }, ... ] }`；部分自建网关直接回
/// `{ "data": [ "model-a", "model-b" ] }` 或数组根，一并兼容（都是"列出 id"的语义）。
/// 去重后按响应顺序返回——顺序即 provider 的推荐顺序，前端会用它预填模型名。
pub(crate) fn parse_model_ids(body: &serde_json::Value) -> Vec<String> {
    let items: Vec<&serde_json::Value> = match body {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(_) => match body.get("data").and_then(|v| v.as_array()) {
            Some(items) => items.iter().collect(),
            None => Vec::new(),
        },
        _ => Vec::new(),
    };

    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let id = match item {
            serde_json::Value::String(s) => s.trim(),
            serde_json::Value::Object(_) => item
                .get("id")
                .and_then(|v| v.as_str())
                .or_else(|| item.get("name").and_then(|v| v.as_str()))
                .unwrap_or("")
                .trim(),
            _ => "",
        };
        if !id.is_empty() && !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_standard_openai_shape() {
        let body = json!({ "object": "list", "data": [
            { "id": "gpt-4o", "object": "model" },
            { "id": "doubao-seed-1-6", "object": "model" }
        ]});
        assert_eq!(parse_model_ids(&body), vec!["gpt-4o", "doubao-seed-1-6"]);
    }

    #[test]
    fn parses_string_array_shape() {
        let body = json!({ "data": ["model-a", "model-b"] });
        assert_eq!(parse_model_ids(&body), vec!["model-a", "model-b"]);
    }

    #[test]
    fn parses_array_root_shape() {
        let body = json!([{ "id": "root-a" }, { "name": "root-b" }]);
        assert_eq!(parse_model_ids(&body), vec!["root-a", "root-b"]);
    }

    #[test]
    fn deduplicates_and_skips_invalid_entries() {
        let body = json!({ "data": [
            { "id": "a" }, { "id": "a" }, { "id": "" }, { "object": "model" }, "a"
        ]});
        assert_eq!(parse_model_ids(&body), vec!["a"]);
    }

    #[test]
    fn missing_data_yields_empty_list() {
        assert!(parse_model_ids(&json!({ "object": "list" })).is_empty());
        assert!(parse_model_ids(&json!("not-an-object")).is_empty());
    }
}
