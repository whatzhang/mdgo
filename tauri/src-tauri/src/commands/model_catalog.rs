//! LLM 端点探测命令层（IPC 边界适配）。
//!
//! 只做三件事，不含业务细节（SOLID：SRP / DIP）：
//! 1. 把前端扁平的命令参数装配成领域入参 [`ProbeRequest`]；
//! 2. 解析协议标识（宽容策略见 [`LlmProtocol::parse`]）；
//! 3. 调 [`model_catalog::probe`] 并把错误抹平成前端可展示的字符串
//!    （命令层是边界：领域错误类型的 `Display` 即用户提示语）。
//!
//! 为什么这条链路必须走后端：浏览器 `fetch` 受同源策略约束，provider（如火山方舟）
//! 不返回 CORS 头，预检（OPTIONS）直接失败。Rust 侧原生 HTTP 不参与同源策略，
//! 同时让 API Key 不经过 WebView 网络层。
//!
//! # 日志约定（排障用，勿删）
//!
//! 入口第一条 `[llm_catalog] 收到探测请求` 是**故障分界点**：
//! - 有这条 → 请求已到达 Rust，往下看 `[model_catalog][openai|anthropic]` 的 URL/状态码日志；
//! - **没有这条** → 请求根本没进命令层，问题在 IPC 侧：命令未注册（旧构建）、
//!   参数名不匹配（反序列化失败）、或前端没走到后端分支。
//!
//! API Key **绝不明文落日志**，只输出"是否配置 + 末尾 4 位"（见 [`describe_api_key`]）。

use log::{info, warn};

use crate::services::model_catalog::{
    self, DEFAULT_MAX_TOKENS, LlmProtocol, ProbeOutcome, ProbeRequest,
};

/// API Key 状态描述（排障需要知道"有没有带 key"，但不能泄露明文）。
///
/// `pub(crate)`：`commands::llm_chat` 复用同一套脱敏口径（单一实现源）。
pub(crate) fn describe_api_key(key: Option<&str>) -> String {
    match key.map(str::trim) {
        Some(k) if !k.is_empty() => {
            let tail: String = k
                .chars()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if k.chars().count() <= 4 {
                // 极短 key：连末尾几位也可能等于全文，一律不输出
                "已配置(****)".to_string()
            } else {
                format!("已配置(****{})", tail)
            }
        }
        _ => "未配置".to_string(),
    }
}

/// 探测 LLM 端点。
///
/// - `base_url`：用户填写的接口地址（允许带尾斜杠，内部归一化）
/// - `api_key`：API Key（可空，本地推理服务允许匿名）
/// - `protocol`：`"openai"`（缺省）/ `"anthropic"`
/// - `model`：模型名（仅 Anthropic 探测使用；空则内置默认）
/// - `max_tokens`：仅 Anthropic 探测使用（会被 clamp 到探测区间）
///
/// 返回 [`ProbeOutcome`]（camelCase JSON）：
/// `{ protocol, models: string[], latencyMs }`。
/// `models` 为空表示"连通性已验证但该协议无模型列表能力"（Anthropic）。
#[tauri::command]
pub async fn llm_catalog_probe(
    base_url: String,
    api_key: Option<String>,
    protocol: Option<String>,
    model: Option<String>,
    max_tokens: Option<u32>,
) -> Result<ProbeOutcome, String> {
    // 入口日志：只要这条出现，就能排除"命令未注册/参数不匹配"这类 IPC 故障。
    info!(
        "[llm_catalog] 收到探测请求: base_url={:?} protocol={:?} model={:?} max_tokens={:?} api_key={}",
        base_url,
        protocol.as_deref().unwrap_or(""),
        model.as_deref().unwrap_or(""),
        max_tokens,
        describe_api_key(api_key.as_deref())
    );

    let protocol = LlmProtocol::parse(protocol.as_deref().unwrap_or_default());
    let req = ProbeRequest {
        base_url,
        api_key: api_key.unwrap_or_default(),
        model: model.unwrap_or_default(),
        max_tokens: max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
    };

    match model_catalog::probe(protocol, &req).await {
        Ok(outcome) => {
            info!(
                "[llm_catalog] 探测成功: protocol={} models={} latencyMs={}",
                outcome.protocol,
                outcome.models.len(),
                outcome.latency_ms
            );
            Ok(outcome)
        }
        Err(err) => {
            // 失败必留痕：错误文案同时是前端提示语，便于"日志 ↔ UI"对照
            warn!(
                "[llm_catalog] 探测失败: protocol={} err={}",
                protocol.as_str(),
                err
            );
            Err(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_description_never_leaks_plaintext() {
        assert_eq!(describe_api_key(None), "未配置");
        assert_eq!(describe_api_key(Some("   ")), "未配置");

        let desc = describe_api_key(Some("sk-1234567890abcdef"));
        assert!(desc.starts_with("已配置"));
        assert!(!desc.contains("sk-1234567890abcdef"), "日志不得包含明文 key: {}", desc);
        assert!(desc.contains("cdef"), "应保留末尾 4 位便于核对: {}", desc);

        // 极短 key 连末尾也等于全文，一律不输出
        assert_eq!(describe_api_key(Some("abcd")), "已配置(****)");
        assert_eq!(describe_api_key(Some("a")), "已配置(****)");
    }
}
