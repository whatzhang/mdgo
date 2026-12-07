//! Provider registry（P1-7 的第一层）。
//!
//! 目标不是替代现有 `LlmConfig`，而是把「provider 能力」从 UI 硬编码里抽出来：
//! 协议、默认端点、工具协议面、上下文/输出上限、认证方式。前端/命令层可据此
//! 渲染模型选择与能力提示；OAuth 只是 `auth_kind` 的一个取值，后续接入时不需要
//! 再改 provider 列表结构。

use serde::{Deserialize, Serialize};

/// 通用 OAuth PKCE 配置（P1-7）。端点/Client ID 由调用方提供，仓库不硬编码
/// 任何 provider 的私有 OAuth 客户端；避免把未公开的授权流程当成稳定 API。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProviderConfig {
    pub provider_id: String,
    pub auth_url: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// 额外授权参数（如 audience、prompt）
    #[serde(default)]
    pub extra_params: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthTokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    pub expires_in: Option<u64>,
}

/// 认证方式。`OAuth` 目前只声明能力，实际授权流程仍走 API Key（后续接入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum ProviderAuth {
    ApiKey,
    OAuth,
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderProfile {
    pub id: &'static str,
    pub name: &'static str,
    /// openai / anthropic
    pub protocol: &'static str,
    pub default_endpoint: &'static str,
    /// 是否支持 tool_use / function calling 协议面
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    pub auth: ProviderAuth,
    pub default_context_window: u32,
    pub default_max_output_tokens: u32,
}

/// 内置 provider 列表。所有数值按统一 1024K/128K 标准，模型级配置仍可覆盖。
pub fn builtin_providers() -> Vec<ProviderProfile> {
    vec![
        ProviderProfile {
            id: "openai",
            name: "OpenAI",
            protocol: "openai",
            default_endpoint: "https://api.openai.com/v1",
            supports_tools: true,
            supports_reasoning: true,
            auth: ProviderAuth::ApiKey,
            default_context_window: 1_048_576,
            default_max_output_tokens: 131_072,
        },
        ProviderProfile {
            id: "anthropic",
            name: "Anthropic",
            protocol: "anthropic",
            default_endpoint: "https://api.anthropic.com",
            supports_tools: true,
            supports_reasoning: true,
            auth: ProviderAuth::ApiKey,
            default_context_window: 1_048_576,
            default_max_output_tokens: 131_072,
        },
        ProviderProfile {
            id: "deepseek",
            name: "DeepSeek",
            protocol: "openai",
            default_endpoint: "https://api.deepseek.com/v1",
            supports_tools: true,
            supports_reasoning: true,
            auth: ProviderAuth::ApiKey,
            default_context_window: 1_048_576,
            default_max_output_tokens: 131_072,
        },
        ProviderProfile {
            id: "openai_compatible",
            name: "OpenAI-Compatible (LM Studio / vLLM / Ollama)",
            protocol: "openai",
            default_endpoint: "http://127.0.0.1:1234/v1",
            supports_tools: true,
            supports_reasoning: false,
            auth: ProviderAuth::None,
            default_context_window: 1_048_576,
            default_max_output_tokens: 131_072,
        },
    ]
}

/// 按协议取默认能力（未知协议按 OpenAI 兼容处理）。
pub fn profile_for_protocol(protocol: &str) -> ProviderProfile {
    builtin_providers()
        .into_iter()
        .find(|p| p.protocol == protocol)
        .unwrap_or_else(|| builtin_providers()[0].clone())
}

/// 通用 OAuth 2.0 Authorization Code + PKCE（loopback 回调，180s 超时）。
///
/// 只负责“拿到 token”，不持久化、不绑定 UI；调用方决定把 token 放 keyring
/// 还是 LlmConfig。端点必须是 https（本机回环除外）。
pub async fn oauth_authorize(config: OAuthProviderConfig) -> Result<OAuthTokens, String> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    if !config.auth_url.starts_with("https://")
        && !config.auth_url.starts_with("http://127.0.0.1")
    {
        return Err("auth_url 必须是 https（或本机回环）".into());
    }
    if !config.token_url.starts_with("https://")
        && !config.token_url.starts_with("http://127.0.0.1")
    {
        return Err("token_url 必须是 https（或本机回环）".into());
    }
    if config.client_id.trim().is_empty() {
        return Err("client_id 不能为空".into());
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("无法启动 OAuth 回调: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/");
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());
    let state = uuid::Uuid::new_v4().simple().to_string();
    let scope = config.scopes.join(" ");
    let mut query: Vec<(String, String)> = vec![
        ("client_id".into(), config.client_id.clone()),
        ("redirect_uri".into(), redirect.clone()),
        ("response_type".into(), "code".into()),
        ("scope".into(), scope),
        ("code_challenge".into(), challenge),
        ("code_challenge_method".into(), "S256".into()),
        ("state".into(), state.clone()),
    ];
    query.extend(config.extra_params.iter().cloned());
    let auth_url = format!(
        "{}{}{}",
        config.auth_url.trim_end_matches('?'),
        if config.auth_url.contains('?') { '&' } else { '?' },
        query
            .iter()
            .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    );
    open::that(&auth_url).map_err(|e| format!("无法打开浏览器: {e}"))?;

    let accept = tokio::time::timeout(std::time::Duration::from_secs(180), listener.accept())
        .await
        .map_err(|_| "OAuth 授权超时".to_string())?
        .map_err(|e| e.to_string())?;
    let (mut stream, _) = accept;
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    let path = request
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("");
    let returned_state = path
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("state="))
        .map(pct_decode)
        .unwrap_or_default();
    let code = path
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("code="))
        .map(pct_decode);
    let body = "<html><body>mdgo 已完成 OAuth 授权，可以关闭此页面。</body></html>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    if returned_state != state {
        return Err("OAuth state 校验失败".into());
    }
    let code = code.ok_or_else(|| "OAuth 未返回 code".to_string())?;

    let client = reqwest::Client::new();
    let mut form = vec![
        ("client_id", config.client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect.as_str()),
    ];
    if let Some(secret) = config.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let resp = client
        .post(&config.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("OAuth token 请求失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("OAuth token 交换失败 HTTP {}", resp.status()));
    }
    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if access_token.is_empty() {
        return Err("OAuth 未返回 access_token".into());
    }
    Ok(OAuthTokens {
        access_token,
        refresh_token: json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        expires_in: json.get("expires_in").and_then(|v| v.as_u64()),
    })
}

fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_covers_both_protocols_and_1m_standard() {
        let all = builtin_providers();
        assert!(all.iter().any(|p| p.protocol == "openai"));
        assert!(all.iter().any(|p| p.protocol == "anthropic"));
        assert!(all.iter().all(|p| p.default_context_window == 1_048_576));
        assert_eq!(profile_for_protocol("anthropic").id, "anthropic");
    }

    #[test]
    fn oauth_percent_codec_round_trips() {
        let raw = "https://x.test/cb?q=a b&s=中文";
        let encoded = pct_encode(raw);
        assert!(!encoded.contains(' '));
        assert_eq!(pct_decode(&encoded), raw);
        assert_eq!(pct_decode("%E4%B8%AD"), "中");
        assert_eq!(pct_decode("%zz"), "%zz");
    }
}
