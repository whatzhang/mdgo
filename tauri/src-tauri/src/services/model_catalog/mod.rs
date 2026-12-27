//! LLM 端点探测服务（端口 + 适配器）：模型列表发现 / 连通性测试。
//!
//! # 背景（为什么必须放在后端）
//!
//! 设置页「测试连接」原先在**浏览器**里直接 `fetch` provider 的 `/models`。
//! 浏览器受同源策略约束：只要跨域且带 `Authorization` / `Content-Type: application/json`
//! 这类非简单头，就必须先发 `OPTIONS` 预检；而 provider（如火山方舟
//! `ark.cn-beijing.volces.com`）并不返回 `Access-Control-Allow-Origin`，
//! 预检即失败，真实请求被拦。**这不是接口错误，也无法在 provider 侧开关 CORS**。
//!
//! 把请求移到 Rust 侧即可根治：原生 HTTP 不参与同源策略，且 API Key 不再经过
//! WebView 的网络层。
//!
//! # 职责边界（SOLID）
//!
//! - **本模块**只定义端口 [`ModelDiscovery`]、协议枚举、入参/出参、错误类型，
//!   并承担 URL 归一化与协议分派——不含任何具体协议细节；
//! - **协议差异**收敛在适配器（[`openai`] / [`anthropic`]）。新增一种协议只需
//!   加一个适配器并在 [`discovery_for`] 注册一行，调用方零改动（OCP）；
//! - **传输**复用进程级共享客户端 [`crate::core::http::shared`]，
//!   不在本层新建客户端（连接池/TLS 会话跨请求复用）；
//! - **IPC 与 JSON 契约**在 `commands::model_catalog`（边界适配），本模块不感知 Tauri。
//!
//! # 与前端的一致性
//!
//! URL 归一化口径必须与前端 `normalizeLlmEndpoint` / `anthropicMessagesUrl` 一致，
//! 否则同一份配置在「浏览器兜底」与「后端转发」两条路径下会打到不同地址。
//! 见 [`openai_endpoints`] / [`anthropic_messages_url`] 的单测对照。

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

pub mod anthropic;
pub mod openai;

/// 探测超时。
///
/// 连通性测试是**交互式**操作（用户点了按钮在等结果），超时要比业务请求短：
/// 30s 既覆盖跨境高延迟网络的 TLS 握手，又不至于让设置页长时间无响应。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// `max_tokens` 缺省值（与前端 `cfg.maxTokens || 4096` 一致）。
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// Anthropic 探测请求的 token 上限。
///
/// Anthropic `messages` 接口要求 `max_tokens` 必填，而这里只发一个 `ping`；
/// 取 1024 与前端 `min(maxTokens || 4096, 1024)` 的口径一致，探测成本可忽略。
pub const ANTHROPIC_PROBE_MAX_TOKENS: u32 = 1024;

/// provider 协议：决定由哪个发现适配器处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmProtocol {
    /// OpenAI 兼容（`GET {base}/models` 返回模型列表）
    OpenAiCompatible,
    /// Anthropic Messages API（**没有**模型列表接口，退化为最小 messages 探测）
    Anthropic,
}

impl LlmProtocol {
    /// 解析前端传入的协议标识。
    ///
    /// 宽容策略：只有明确 `anthropic` 才走 Messages 探测，其余（含空串、`openai`、
    /// `openai_compatible` 等写法）一律按 OpenAI 兼容处理——与前端
    /// `cfg.protocol === 'anthropic' ? ... : ...` 的分支口径一致。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anthropic" => Self::Anthropic,
            _ => Self::OpenAiCompatible,
        }
    }

    /// 稳定的字符串标识（回显给前端、写日志用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai",
            Self::Anthropic => "anthropic",
        }
    }
}

/// 探测入参（协议无关）。
#[derive(Debug, Clone)]
pub struct ProbeRequest {
    /// 用户填写的原始接口地址（未归一化；归一化在 [`probe`] 里做）
    pub base_url: String,
    /// API Key（可空：本地推理服务如 LM Studio 允许无鉴权）
    pub api_key: String,
    /// 模型名（仅 Anthropic 探测需要；空则用内置默认）
    pub model: String,
    /// 最大输出 token（仅 Anthropic 探测需要）
    pub max_tokens: u32,
}

/// 探测结果（协议无关；也是 IPC 响应契约）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeOutcome {
    /// 实际使用的协议（回显，便于前端/日志核对分派结果）
    pub protocol: String,
    /// 发现的模型 id 列表（Anthropic 无列表接口时为空）
    pub models: Vec<String>,
    /// 端到端耗时（毫秒，含 DNS/TLS/请求/解析）
    pub latency_ms: u64,
}

/// 探测错误（类型化；命令层再转成用户可读文本）。
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    /// 接口地址缺失、不可解析，或非本机地址使用明文 HTTP
    #[error("接口地址无效：请使用 https://（仅 localhost/127.0.0.1/::1 可使用 http://），且不要包含用户名密码、查询参数或片段")]
    InvalidEndpoint,
    /// 服务未实现 `GET /models`（404）
    #[error("该服务不支持模型列表接口（GET /models），请手动填写模型名称")]
    ModelsNotSupported,
    /// 非 2xx 且带 provider 的错误描述
    #[error("HTTP {status}：{message}")]
    Http { status: u16, message: String },
    /// 网络层失败（DNS / 连接 / TLS / 超时）
    #[error("网络请求失败：{0}")]
    Transport(String),
    /// 响应不是预期 JSON
    #[error("响应解析失败：{0}")]
    Parse(String),
}

/// 模型发现端口：一个协议一个实现。
///
/// 契约（LSP）：无论实现细节如何，成功时返回"可用的模型 id 列表"（允许为空，
/// 表示该协议没有列表能力但连通性已验证），失败时返回 [`CatalogError`]。
#[async_trait]
pub trait ModelDiscovery: Send + Sync {
    /// 本适配器负责的协议。
    fn protocol(&self) -> LlmProtocol;

    /// 执行一次探测。
    ///
    /// **单次尝试**，不含重试——重试属于调用方策略，适配器只负责一次请求的成败。
    async fn discover(&self, req: &ProbeRequest) -> Result<Vec<String>, CatalogError>;
}

/// 端口注册表：按协议取适配器。
///
/// 新增协议的唯一改动点：加一个适配器实现，再在这里加一条分支。
pub fn discovery_for(protocol: LlmProtocol) -> Arc<dyn ModelDiscovery> {
    match protocol {
        LlmProtocol::OpenAiCompatible => Arc::new(openai::OpenAiCompatibleDiscovery),
        LlmProtocol::Anthropic => Arc::new(anthropic::AnthropicDiscovery),
    }
}

/// 统一入口：归一化地址 → 按协议分派 → 计时。
///
/// 结果里的 `protocol` 取**适配器自报**的值（而非入参），这样分派错配（例如注册表
/// 把某协议指向了别的适配器）会直接暴露在响应里，而不是被入参掩盖。
pub async fn probe(protocol: LlmProtocol, req: &ProbeRequest) -> Result<ProbeOutcome, CatalogError> {
    // 归一化结果单独打一条：地址拼错（缺协议前缀/多余尾斜杠/漏了 /v1）在这里一眼可见
    let normalized = ProbeRequest {
        base_url: normalize_base(&req.base_url)?,
        ..req.clone()
    };
    log::info!(
        "[model_catalog] 开始探测: protocol={} normalized_base_url={:?}",
        protocol.as_str(),
        normalized.base_url
    );

    let discovery = discovery_for(protocol);
    let started = Instant::now();
    let models = discovery.discover(&normalized).await?;
    Ok(ProbeOutcome {
        protocol: discovery.protocol().as_str().to_string(),
        models,
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

/// 归一化接口地址：去首尾空白与尾斜杠，并校验协议前缀。
///
/// 与前端保存时的 `baseURL.replace(/\/+$/, '')` 同一口径，避免「末尾斜杠」
/// 把 `/v1/models` 拼成 `/v1//models`。
pub fn normalize_base(raw: &str) -> Result<String, CatalogError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(CatalogError::InvalidEndpoint);
    }
    crate::core::http::validate_model_base_url(trimmed)
        .map_err(|_| CatalogError::InvalidEndpoint)?;
    Ok(trimmed.to_string())
}

/// 判断 URL 路径中是否已包含版本段（`/v1`、`/v3`、`/v4` 等）。
///
/// 用途：各厂商的 base 常常自带版本段（OpenAI `/v1`、百度千帆 `/v2`、
/// 智谱 `/api/paas/v4`、火山方舟 `/api/v3`）。盲目再补 `/v1` 会拼出
/// `/api/v3/v1/models` 这类**不存在的地址**（真实故障：探测返回 401/404，
/// 而用户以为地址没写错）。只有裸地址（如 `https://api.openai.com`）才需要补 `/v1`。
fn has_version_segment(url: &str) -> bool {
    url.split('/').any(|segment| {
        let mut chars = segment.trim().chars();
        matches!(chars.next(), Some('v' | 'V'))
            && {
                let rest: String = chars.collect();
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
            }
    })
}

/// 由用户填写的 base 推出 OpenAI 兼容的两个端点：`(chat_completions, models)`。
///
/// 口径与**后端真实聊天路径**一致（`core::loop::openai::normalize_base_url` +
/// `{base}/chat/completions`），这样「测试连接」验的就是实际会调用的地址：
/// - 已含 `/chat/completions` → 去掉后缀取 base；
/// - base 已含版本段（`/v1`、`/api/v3`、`/api/paas/v4` …）→ 直接拼 `/chat/completions`；
/// - 裸地址/无版本段的自定义路径 → 先补 `/v1` 再拼（LM Studio 等网关不接受缺 `/v1`）。
///
/// `models` 端点用同一个 base 拼 `/models`。
pub fn openai_endpoints(base: &str) -> (String, String) {
    let trimmed = base.trim().trim_end_matches('/');
    let root = trimmed.strip_suffix("/chat/completions").unwrap_or(trimmed);
    let root = if has_version_segment(root) {
        root.to_string()
    } else {
        format!("{}/v1", root)
    };
    let chat = format!("{}/chat/completions", root);
    let models = format!("{}/models", root);
    (chat, models)
}

/// 由用户填写的 base 推出 Anthropic Messages 端点。
///
/// 同一条版本段规则：base 已含版本段 → 直接补 `/messages`；否则补 `/v1/messages`
/// （Anthropic 官方 base `https://api.anthropic.com` 属于后者）。
pub fn anthropic_messages_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    let root = if has_version_segment(trimmed) {
        trimmed.to_string()
    } else {
        format!("{}/v1", trimmed)
    };
    format!("{}/messages", root)
}

/// 从失败响应里提取用户可读的错误描述。
///
/// provider 的错误体不统一（OpenAI 兼容多为 `error.message`，Anthropic 为
/// `error.message`，部分网关直接回 `message` / `error`），逐级兜底；
/// 最终退回原始文本（截断，避免把整页 HTML 塞进提示）。
pub(crate) async fn read_error_message(resp: reqwest::Response) -> String {
    let status_text = resp.status().to_string();
    let raw = resp.text().await.unwrap_or_default();
    if raw.trim().is_empty() {
        return status_text;
    }
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
        let message = json
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .or_else(|| json.get("error").and_then(|v| v.as_str()))
            .or_else(|| json.get("message").and_then(|v| v.as_str()))
            .or_else(|| json.get("error_msg").and_then(|v| v.as_str()));
        if let Some(m) = message {
            if !m.trim().is_empty() {
                return m.trim().to_string();
            }
        }
    }
    const MAX_CHARS: usize = 300;
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    match compact.char_indices().nth(MAX_CHARS) {
        Some((idx, _)) => format!("{}…", &compact[..idx]),
        None => compact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_base_rejects_empty_and_schemeless() {
        assert!(matches!(normalize_base("   "), Err(CatalogError::InvalidEndpoint)));
        assert!(matches!(normalize_base("ark.cn-beijing.volces.com"), Err(CatalogError::InvalidEndpoint)));
        assert!(matches!(normalize_base("ftp://x"),
            Err(CatalogError::InvalidEndpoint)));
    }

    #[test]
    fn normalize_base_trims_slash_and_space() {
        assert_eq!(normalize_base("  https://a.com/v1// ").unwrap(), "https://a.com/v1");
    }

    #[test]
    fn openai_endpoints_match_frontend_rules() {
        // 已在 /chat/completions：剥离后重拼
        let (chat, models) = openai_endpoints("https://a.com/v1/chat/completions");
        assert_eq!(chat, "https://a.com/v1/chat/completions");
        assert_eq!(models, "https://a.com/v1/models");

        // 以 /v1 结尾：补 chat/completions
        let (chat, models) = openai_endpoints("https://a.com/v1");
        assert_eq!(chat, "https://a.com/v1/chat/completions");
        assert_eq!(models, "https://a.com/v1/models");

        // 裸地址：补 /v1/chat/completions（LM Studio 等不接受缺 /v1）
        let (chat, models) = openai_endpoints("https://a.com");
        assert_eq!(chat, "https://a.com/v1/chat/completions");
        assert_eq!(models, "https://a.com/v1/models");
    }

    /// 回归：base 已带版本段时**不得**再补 `/v1`。
    ///
    /// 真实故障：火山方舟 base `.../api/v3` 曾被拼成 `.../api/v3/v1/models`
    /// （双版本路径），探测必然 404/401，表现为「地址没写错却连不上」。
    #[test]
    fn version_segment_in_base_is_not_double_prefixed() {
        // 火山方舟（/api/v3）
        let (chat, models) = openai_endpoints("https://ark.cn-beijing.volces.com/api/v3");
        assert_eq!(chat, "https://ark.cn-beijing.volces.com/api/v3/chat/completions");
        assert_eq!(models, "https://ark.cn-beijing.volces.com/api/v3/models");

        // 智谱（/api/paas/v4）
        let (_, models) = openai_endpoints("https://open.bigmodel.cn/api/paas/v4");
        assert_eq!(models, "https://open.bigmodel.cn/api/paas/v4/models");

        // 自定义路径里的版本段（v3 不是 /v1 也要认）
        let (_, models) = openai_endpoints("https://gw.example.com/api/plan/v3");
        assert_eq!(models, "https://gw.example.com/api/plan/v3/models");
    }

    /// 回归：用户实际报错的地址——方舟 Agent Plan base 不能拼出 `/api/plan/v3/v1/...`。
    #[test]
    fn ark_plan_endpoint_has_no_duplicated_version_prefix() {
        let base = "https://ark.cn-beijing.volces.com/api/plan/v3";
        let (chat, models) = openai_endpoints(base);
        assert_eq!(chat, "https://ark.cn-beijing.volces.com/api/plan/v3/chat/completions");
        assert_eq!(models, "https://ark.cn-beijing.volces.com/api/plan/v3/models");
        assert!(!models.contains("/v3/v1/"), "不得出现双版本路径: {}", models);

        // Anthropic 推导同理：不能在 /api/plan/v3 后面再补 /v1
        let messages = anthropic_messages_url(base);
        assert_eq!(messages, "https://ark.cn-beijing.volces.com/api/plan/v3/messages");
        assert!(!messages.contains("/v3/v1/"), "不得出现双版本路径: {}", messages);
    }

    #[test]
    fn has_version_segment_matches_only_bare_version_segments() {
        assert!(has_version_segment("https://a.com/v1"));
        assert!(has_version_segment("https://a.com/api/v3"));
        assert!(has_version_segment("https://a.com/V2"));
        // 不是版本段：无 v 前缀 / 带其他字符 / 只是路径片段
        assert!(!has_version_segment("https://a.com"));
        assert!(!has_version_segment("https://a.com/api"));
        assert!(!has_version_segment("https://a.com/v1beta"));
        assert!(!has_version_segment("https://a.com/version2"));
        assert!(!has_version_segment("https://v1.example.com"));
    }

    #[test]
    fn anthropic_url_matches_frontend_rule() {
        // 官方 base（无版本段）→ 补 /v1/messages
        assert_eq!(anthropic_messages_url("https://api.anthropic.com"),
            "https://api.anthropic.com/v1/messages");
        // 已带 /v1 → 直接补 /messages
        assert_eq!(anthropic_messages_url("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages");
    }

    #[test]
    fn protocol_parse_is_tolerant() {
        assert_eq!(LlmProtocol::parse("anthropic"), LlmProtocol::Anthropic);
        assert_eq!(LlmProtocol::parse(" ANTHROPIC "), LlmProtocol::Anthropic);
        assert_eq!(LlmProtocol::parse("openai"), LlmProtocol::OpenAiCompatible);
        assert_eq!(LlmProtocol::parse(""), LlmProtocol::OpenAiCompatible);
        assert_eq!(LlmProtocol::parse("weird"), LlmProtocol::OpenAiCompatible);
        assert_eq!(LlmProtocol::Anthropic.as_str(), "anthropic");
    }

    #[test]
    fn registry_returns_adapter_per_protocol() {
        let a = discovery_for(LlmProtocol::OpenAiCompatible);
        assert_eq!(a.protocol(), LlmProtocol::OpenAiCompatible);
        let b = discovery_for(LlmProtocol::Anthropic);
        assert_eq!(b.protocol(), LlmProtocol::Anthropic);
    }

    // ─── 真实网络往返（本地最小 HTTP 服务，验证"能发得出去、能解析回来"）───
    //
    // 为什么要有：这条链路的核心价值是"绕开浏览器 CORS 由 Rust 发请求"，
    // 只测纯函数（URL/JSON 解析）无法证明请求真的能发、状态码真的能映射。

    /// 起一个只回一次的极简 HTTP 服务，返回 (基址, 线程句柄)。
    fn serve_once(status_line: &'static str, body: &'static str) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("监听本地端口失败");
        let port = listener.local_addr().expect("取本地地址失败").port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // 只需读到请求头即可响应；探测请求体很小，一次读足够触发响应
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status_line,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{}", port), handle)
    }

    fn probe_req(base_url: &str, api_key: &str) -> ProbeRequest {
        ProbeRequest {
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            model: String::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }

    #[tokio::test]
    async fn probe_openai_returns_models_over_http() {
        let (base, server) = serve_once(
            "HTTP/1.1 200 OK",
            r#"{"object":"list","data":[{"id":"model-a"},{"id":"model-b"}]}"#,
        );
        let outcome = probe(LlmProtocol::OpenAiCompatible, &probe_req(&base, "sk-test"))
            .await
            .expect("探测应成功");
        assert_eq!(outcome.models, vec!["model-a", "model-b"]);
        // 结果里的协议来自适配器自报
        assert_eq!(outcome.protocol, "openai");
        server.join().expect("服务线程异常");
    }

    #[tokio::test]
    async fn probe_openai_maps_404_to_models_not_supported() {
        let (base, server) = serve_once("HTTP/1.1 404 Not Found", r#"{"error":"not found"}"#);
        let err = probe(LlmProtocol::OpenAiCompatible, &probe_req(&base, ""))
            .await
            .expect_err("404 应报不支持模型列表");
        assert!(matches!(err, CatalogError::ModelsNotSupported));
        // 提示语必须能直接展示给用户（引导其手填模型名）
        assert!(err.to_string().contains("不支持模型列表接口"));
        server.join().expect("服务线程异常");
    }

    #[tokio::test]
    async fn probe_openai_surfaces_provider_error_message() {
        let (base, server) = serve_once(
            "HTTP/1.1 401 Unauthorized",
            r#"{"error":{"message":"invalid api key"}}"#,
        );
        let err = probe(LlmProtocol::OpenAiCompatible, &probe_req(&base, "sk-bad"))
            .await
            .expect_err("401 应失败");
        match err {
            CatalogError::Http { status, message } => {
                assert_eq!(status, 401);
                assert_eq!(message, "invalid api key");
            }
            other => panic!("应映射为 Http 错误，实际: {:?}", other),
        }
        server.join().expect("服务线程异常");
    }

    #[tokio::test]
    async fn probe_anthropic_ping_succeeds_with_empty_models() {
        let (base, server) = serve_once("HTTP/1.1 200 OK", r#"{"content":[{"type":"text","text":"pong"}]}"#);
        let outcome = probe(LlmProtocol::Anthropic, &probe_req(&base, "sk-ant"))
            .await
            .expect("Anthropic 探测应成功");
        // 无模型列表能力：连通即可，返回空列表（前端据此不覆盖用户手填模型名）
        assert!(outcome.models.is_empty());
        assert_eq!(outcome.protocol, "anthropic");
        server.join().expect("服务线程异常");
    }

    #[tokio::test]
    async fn probe_rejects_invalid_endpoint_before_network() {
        let err = probe(LlmProtocol::OpenAiCompatible, &probe_req("ark.cn-beijing.volces.com", ""))
            .await
            .expect_err("无协议前缀应被拒");
        assert!(matches!(err, CatalogError::InvalidEndpoint));
    }
}
