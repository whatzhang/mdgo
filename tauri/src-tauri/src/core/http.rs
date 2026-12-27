//! 进程级共享 HTTP 客户端（连接池复用）。
//!
//! 背景：v3 内核里适配器**每次请求**都 `reqwest::Client::builder().build()` 新建客户端
//! （`core/loop/openai.rs`、`services/anthropic.rs`），连接池随对象丢弃，于是每个 step
//! 都要重做 DNS/TCP/TLS 握手（公网端点 50–200ms/次，多步任务累计可达数秒）。
//!
//! 这里收敛为进程内单例：连接池、HTTP keep-alive、TLS session 全进程复用。
//! 单次请求的总超时（流式 30 分钟兜底、非流式 600s）仍由调用方用
//! `RequestBuilder::timeout()` **逐请求**设置——不把超时烘进客户端，避免"一个档位
//! 一个客户端"又把池子拆散。
//!
//! 注意：本模块只提供"传输基础设施"，不承载任何协议/重试语义（策略仍在适配器与
//! `services/llm.rs::retry_loop`）。

use std::sync::OnceLock;
use std::time::Duration;

/// 校验用户自定义的模型服务基址，并拒绝非本机的明文 HTTP。
///
/// 允许：
/// - 任意合法域名的 `https://`；
/// - 仅回环地址（`localhost` / `127.0.0.0/8` / `::1`）的 `http://`，用于
///   Ollama、LM Studio、llama.cpp 等本地推理服务。
///
/// 拒绝用户名密码、query、fragment，避免基址拼接时把凭证或额外参数带到
/// 非预期位置。前端表单只是提前提示，**这里是安全边界**。
pub fn validate_model_base_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| "模型接口地址不是合法 URL，请使用 https:// 地址".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("模型接口地址不能包含用户名或密码，请把 API Key 填在密钥栏".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("模型接口基址不能包含查询参数或片段".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "模型接口地址缺少主机名".to_string())?;
    match url.scheme() {
        "https" => Ok(()),
        "http" => {
            let is_loopback = host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .map(|ip| ip.is_loopback())
                    .unwrap_or(false);
            if is_loopback {
                Ok(())
            } else {
                Err(format!(
                    "不允许向非本机地址 `{host}` 使用明文 HTTP；请改用 HTTPS，或把服务部署在 localhost/127.0.0.1/::1"
                ))
            }
        }
        other => Err(format!(
            "模型接口仅支持 https://（本机可 http://），不支持 `{other}://`"
        )),
    }
}

/// 建连超时：连接阶段快速失败（读超时由各调用方逐请求设置）。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// 空闲连接保持时间：跨 step / 跨轮复用同一连接（默认 90s 足够覆盖一次多步任务）。
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// TCP keep-alive 探测间隔（长时间流式读时保活，避免中间设备静默断链）。
const TCP_KEEPALIVE: Duration = Duration::from_secs(60);

fn build() -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE)
        // 凭据请求不能跟随 HTTPS → 明文 HTTP（或非 HTTP(S)）的重定向，否则安全校验会被绕开。
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("重定向次数过多");
            }
            let target = attempt.url();
            // 仅允许同源重定向。跨域 HTTPS 也可能携带自定义 x-api-key，
            // reqwest 不会像 Authorization 一样自动剥离它，因此必须整体拒绝。
            let same_origin = attempt
                .previous()
                .first()
                .map(|origin| origin.origin() == target.origin())
                .unwrap_or(false);
            let host = target.host_str().unwrap_or("");
            let loopback_http = target.scheme() == "http"
                && (host.eq_ignore_ascii_case("localhost")
                    || host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<std::net::IpAddr>()
                        .map(|ip| ip.is_loopback())
                        .unwrap_or(false));
            if same_origin && (target.scheme() == "https" || loopback_http) {
                attempt.follow()
            } else {
                attempt.error("拒绝跨域或降级重定向，避免 API Key 被转发")
            }
        }));
    // 测试环境禁用系统代理：本机回环 mock 服务（127.0.0.1）若走系统代理（Clash 等）
    // 会被代理返回 502，导致 HTTP 往返测试与机器环境耦合、时好时坏。
    // 生产环境保持系统代理（部分用户的 LLM 端点需要代理才能访问）。
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build().expect("共享 reqwest client 构建失败")
}

/// 取共享客户端（`Client` 内部是 `Arc`，clone 极廉价）。
///
/// 调用方约定：流式/非流式请求各自在 `RequestBuilder` 上设置 `.timeout(...)`。
pub fn shared() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(build).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_client_builds_request_with_per_request_timeout() {
        // 冒烟：共享客户端可复用，且"逐请求超时"能挂在 RequestBuilder 上（不烘进客户端）。
        let client = shared();
        let request = client
            .get("http://example.invalid/chat/completions")
            .timeout(Duration::from_millis(5))
            .build();
        assert!(
            request.is_ok(),
            "共享 client 应能构建请求: {:?}",
            request.err()
        );
    }

    #[test]
    fn model_endpoint_requires_https_except_loopback() {
        for ok in [
            "https://api.example.com/v1",
            "https://api.example.com:8443/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.1:1234/v1",
            "http://[::1]:8080/v1",
        ] {
            assert!(validate_model_base_url(ok).is_ok(), "应接受 {ok}");
        }
        for bad in [
            "http://api.example.com/v1",
            "http://192.168.1.10:11434/v1",
            "ftp://example.com/v1",
            "file:///etc/passwd",
            "https://user:pass@example.com/v1",
            "https://example.com/v1?next=http://evil",
            "not a url",
        ] {
            assert!(validate_model_base_url(bad).is_err(), "应拒绝 {bad}");
        }
    }
}
