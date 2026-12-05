//! LLM 单轮对话服务（端口 + 适配器）：把「系统提示 + 用户输入 → 文本」从 WebView 移到 Rust。
//!
//! # 背景（为什么必须放在后端）
//!
//! 前端原先在浏览器里直接 `fetch` provider 的 `/chat/completions` 与 `/messages`。
//! 浏览器受同源策略约束：跨域 + `Authorization` / `Content-Type: application/json`
//! 这类非简单头必然先发 `OPTIONS` 预检；provider（如火山方舟）不返回
//! `Access-Control-Allow-Origin`，预检失败即 `net::ERR_FAILED`——**这不是接口错误，
//! 也无法在 provider 侧开关 CORS**。请求移到 Rust 侧即根治，且 API Key 不再经过
//! WebView 的网络层。
//!
//! # 复用既有实现（不重复造轮子）
//!
//! - 协议无关的传输 seam：[`LlmAdapter`]（`core::loop`），已有 [`OpenAiAdapter`] 与
//!   [`AnthropicAdapter`] 两个现成实现；
//! - 两侧 HTTP 传输都复用进程级共享客户端 `core::http::shared()`（连接池/TLS 复用）；
//! - 协议枚举与地址归一化复用 `services::model_catalog`（[`LlmProtocol`] /
//!   [`model_catalog::normalize_base`]），保证「测试连接」与「真实对话」口径一致。
//!
//! # 职责边界（SOLID）
//!
//! - 本模块定义**端口** [`ChatTransport`]、入参/出参、错误类型与协议分派；
//! - 具体协议差异在适配器（[`openai`] / [`anthropic`]）：新增协议只需加适配器 +
//!   [`transport_for`] 一行分支，调用方零改动（OCP）；
//! - IPC / JSON 契约在 `commands::llm_chat`（SRP）；
//! - 命令层依赖 [`complete`] 这一抽象入口，不感知具体协议与 HTTP 细节（DIP）。

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;

use crate::services::model_catalog::{self, LlmProtocol};

pub mod anthropic;
pub mod openai;

/// 单轮对话入参（协议 + 端点 + 提示词）。
#[derive(Debug, Clone)]
pub struct ChatRequest {
    /// 协议（决定分派到哪个适配器）
    pub protocol: LlmProtocol,
    /// 用户填写的接口地址（未归一化；归一化在 [`complete`] 里做）
    pub base_url: String,
    /// API Key（可空：本地推理服务允许匿名）
    pub api_key: String,
    /// 模型名（必填）
    pub model: String,
    /// 系统提示词（可空）
    pub system: String,
    /// 用户输入（可空，但 system 与 user 不能同时为空）
    pub user: String,
    /// 输出上限（None = 由 provider/模型默认）
    pub max_tokens: Option<u32>,
    /// 采样温度（None = provider 默认）
    pub temperature: Option<f32>,
}

impl ChatRequest {
    /// 便捷构造：协议 + 端点 + 模型 + 用户输入；system/采样参数留空。
    pub fn new(
        protocol: LlmProtocol,
        base_url: impl Into<String>,
        model: impl Into<String>,
        user: impl Into<String>,
    ) -> Self {
        Self {
            protocol,
            base_url: base_url.into(),
            api_key: String::new(),
            model: model.into(),
            system: String::new(),
            user: user.into(),
            max_tokens: None,
            temperature: None,
        }
    }
}

/// 单轮对话结果（协议无关；也是 IPC 响应契约）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatOutcome {
    /// 实际使用的协议（回显，便于前端/日志核对分派结果）
    pub protocol: String,
    /// 模型返回的纯文本
    pub text: String,
    /// 端到端耗时（毫秒，含 DNS/TLS/请求/解析）
    pub latency_ms: u64,
}

/// 对话错误（类型化；命令层再转成用户可读文本）。
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// 接口地址缺失或缺少协议前缀
    #[error("接口地址无效：需以 http:// 或 https:// 开头")]
    InvalidEndpoint,
    /// 模型名为空
    #[error("缺少模型名称")]
    MissingModel,
    /// 提示词为空
    #[error("系统提示与用户输入均为空")]
    EmptyPrompt,
    /// 模型未返回任何文本
    #[error("模型未返回内容（可能是配额、内容过滤或参数问题），请检查模型配置")]
    EmptyResponse,
    /// 上游调用失败（HTTP 状态码 / 传输 / 解析，含 provider 错误描述）
    #[error("LLM 调用失败：{0}")]
    Upstream(String),
}

impl ChatError {
    /// 由传输 seam 的错误映射而来（保留 provider 的可读描述）。
    fn from_llm(err: crate::core::r#loop::LlmError) -> Self {
        ChatError::Upstream(err.to_string())
    }
}

/// 对话传输端口：一个协议一个实现。
///
/// 契约（LSP）：成功返回模型纯文本（保证非空），失败返回 [`ChatError`]。
#[async_trait]
pub trait ChatTransport: Send + Sync {
    /// 本适配器负责的协议。
    fn protocol(&self) -> LlmProtocol;

    /// 执行一次单轮补全。
    ///
    /// **单次尝试**，不含重试——重试属于调用方策略（本链路由前端重试）。
    async fn complete(&self, req: &ChatRequest) -> Result<String, ChatError>;
}

/// 端口注册表：按协议取适配器。
///
/// 适配器需要 `model` / `max_tokens` 等请求级配置，故按请求构造（构造极廉价）。
/// 新增协议的唯一改动点：加一个适配器实现，再在这里加一条分支。
pub fn transport_for(req: &ChatRequest) -> Arc<dyn ChatTransport> {
    match req.protocol {
        LlmProtocol::OpenAiCompatible => Arc::new(openai::OpenAiChatTransport::new(req)),
        LlmProtocol::Anthropic => Arc::new(anthropic::AnthropicChatTransport::new(req)),
    }
}

/// 统一入口：校验 → 按协议分派 → 计时。
pub async fn complete(req: &ChatRequest) -> Result<ChatOutcome, ChatError> {
    let base_url = model_catalog::normalize_base(&req.base_url)
        .map_err(|_| ChatError::InvalidEndpoint)?;
    let model = req.model.trim().to_string();
    if model.is_empty() {
        return Err(ChatError::MissingModel);
    }
    if req.system.trim().is_empty() && req.user.trim().is_empty() {
        return Err(ChatError::EmptyPrompt);
    }
    let normalized = ChatRequest {
        base_url,
        model,
        ..req.clone()
    };

    log::info!(
        "[llm_chat] 发起对话: protocol={} model={:?} base_url={:?} system_chars={} user_chars={} max_tokens={:?}",
        normalized.protocol.as_str(),
        normalized.model,
        normalized.base_url,
        normalized.system.chars().count(),
        normalized.user.chars().count(),
        normalized.max_tokens
    );

    let transport = transport_for(&normalized);
    let started = Instant::now();
    let text = transport.complete(&normalized).await?;
    log::info!(
        "[llm_chat] 对话完成: protocol={} text_chars={} latencyMs={}",
        transport.protocol().as_str(),
        text.chars().count(),
        started.elapsed().as_millis()
    );
    Ok(ChatOutcome {
        protocol: transport.protocol().as_str().to_string(),
        text,
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(protocol: LlmProtocol) -> ChatRequest {
        ChatRequest::new(protocol, "https://a.com/v1", "m", "hi")
    }

    #[test]
    fn registry_returns_adapter_per_protocol() {
        let a = transport_for(&req(LlmProtocol::OpenAiCompatible));
        assert_eq!(a.protocol(), LlmProtocol::OpenAiCompatible);
        let b = transport_for(&req(LlmProtocol::Anthropic));
        assert_eq!(b.protocol(), LlmProtocol::Anthropic);
    }

    #[tokio::test]
    async fn invalid_endpoint_is_rejected_before_network() {
        let mut r = req(LlmProtocol::OpenAiCompatible);
        r.base_url = "ark.cn-beijing.volces.com".into();
        assert!(matches!(complete(&r).await, Err(ChatError::InvalidEndpoint)));
    }

    #[tokio::test]
    async fn missing_model_is_rejected_before_network() {
        let mut r = req(LlmProtocol::OpenAiCompatible);
        r.model = "   ".into();
        assert!(matches!(complete(&r).await, Err(ChatError::MissingModel)));
    }

    #[tokio::test]
    async fn empty_prompt_is_rejected_before_network() {
        let mut r = req(LlmProtocol::OpenAiCompatible);
        r.user = String::new();
        r.system = String::new();
        assert!(matches!(complete(&r).await, Err(ChatError::EmptyPrompt)));
    }

    // ─── 真实网络往返（本地最小 HTTP 服务） ───
    //
    // 为什么要有：这条链路的核心价值是"由 Rust 发请求绕开浏览器 CORS"，
    // 只测纯函数无法证明请求真的能发、响应真的能解析回来。

    /// 起一个只回一次的极简 HTTP 服务，返回 (基址, 线程句柄[捕获到的原始请求])。
    fn serve_once(
        status_line: &'static str,
        content_type: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("监听本地端口失败");
        let port = listener.local_addr().expect("取本地地址失败").port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept 失败");
            let mut raw: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 4096];

            // 读完整请求：先读到空行，再按 Content-Length 补齐 body（避免提前响应导致截断）
            let mut content_length = 0usize;
            let mut header_end = None;
            loop {
                let n = match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                raw.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                        content_length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_length {
                        break;
                    }
                }
            }

            let response = format!(
                "{}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status_line,
                content_type,
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            String::from_utf8_lossy(&raw).to_string()
        });
        (format!("http://127.0.0.1:{}", port), handle)
    }

    #[tokio::test]
    async fn openai_roundtrip_returns_text_and_sends_system_message() {
        let (base, server) = serve_once(
            "HTTP/1.1 200 OK",
            "application/json",
            r#"{"choices":[{"message":{"role":"assistant","content":"你好，世界"},"finish_reason":"stop"}]}"#,
        );
        // OpenAI 兼容的版本前缀由 base_url 自带（与既有 LLMClient 口径一致：不在后端补 /v1）
        let base = format!("{}/v1", base);
        let mut r = ChatRequest::new(LlmProtocol::OpenAiCompatible, &base, "m-1", "写一句问候");
        r.api_key = "sk-test".into();
        r.system = "你是助手".into();

        let outcome = complete(&r).await.expect("OpenAI 对话应成功");
        assert_eq!(outcome.text, "你好，世界");
        assert_eq!(outcome.protocol, "openai");

        let captured = server.join().expect("服务线程异常");
        let lower = captured.to_ascii_lowercase();
        assert!(captured.starts_with("POST /v1/chat/completions"), "请求路径应为 /v1/chat/completions: {}", captured.lines().next().unwrap_or(""));
        assert!(lower.contains("authorization: bearer sk-test"), "应带 Bearer 鉴权: {lower}");
        assert!(lower.contains("\"model\":\"m-1\""), "应带模型名");
        assert!(lower.contains("\"role\":\"system\""), "system 应在 messages 里");
        assert!(!lower.contains("\"stream\":true"), "非流式请求");
    }

    #[tokio::test]
    async fn openai_http_error_is_reported_with_status() {
        let (base, server) = serve_once(
            "HTTP/1.1 401 Unauthorized",
            "application/json",
            r#"{"error":{"message":"invalid api key"}}"#,
        );
        let r = ChatRequest::new(LlmProtocol::OpenAiCompatible, &base, "m-1", "hi");
        let err = complete(&r).await.expect_err("401 应失败");
        let msg = err.to_string();
        assert!(msg.contains("401"), "错误应含状态码: {msg}");
        assert!(msg.contains("invalid api key") || msg.contains("status"), "错误应含 provider 描述: {msg}");
        server.join().expect("服务线程异常");
    }

    #[tokio::test]
    async fn anthropic_roundtrip_assembles_text_from_sse() {
        // Anthropic 适配器用流式协议取非流式结果：本地返回两帧 text_delta
        let sse = concat!(
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let (base, server) = serve_once("HTTP/1.1 200 OK", "text/event-stream", sse);
        let mut r = ChatRequest::new(LlmProtocol::Anthropic, &base, "claude-x", "hi");
        r.api_key = "sk-ant".into();
        r.max_tokens = Some(1024);

        let outcome = complete(&r).await.expect("Anthropic 对话应成功");
        assert_eq!(outcome.text, "Hello");
        assert_eq!(outcome.protocol, "anthropic");

        let captured = server.join().expect("服务线程异常");
        assert!(captured.starts_with("POST /v1/messages"), "请求路径应为 /v1/messages: {}", captured.lines().next().unwrap_or(""));
        assert!(captured.contains("x-api-key: sk-ant"), "应带 x-api-key");
        assert!(captured.contains("anthropic-version"), "应带 anthropic-version");
        assert!(captured.contains("\"stream\":true"), "Anthropic 适配器走流式协议");
    }
}
