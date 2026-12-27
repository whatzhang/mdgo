//! PlantUML 渲染服务：由 Rust 侧请求 plantuml.com 取 SVG。
//!
//! 背景：前端原先在浏览器里 `fetch('https://www.plantuml.com/plantuml/svg/...')`，
//! 跨域请求同样受同源策略约束（该站点未对 WebView 源开放 CORS），会直接
//! `net::ERR_FAILED`。移到后端后不受 CORS 限制，并复用进程级共享 HTTP 客户端
//! （`core::http::shared()`，连接池 / TLS 会话复用）。
//!
//! 职责：只负责"编码串 → URL → SVG 文本"这一次外部请求；UI 缓存、iframe 渲染
//! 仍在前端（SRP）。

use std::time::Duration;

use crate::core::http;

/// 渲染超时：外部公共服务，15s 足够；超时视为服务不可用。
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(15);

/// PlantUML 公开渲染端点（SVG 输出）。
pub const PLANTUML_SVG_ENDPOINT: &str = "https://www.plantuml.com/plantuml/svg/";

/// 校验 PlantUML 编码串。
///
/// 编码由前端的 `plantumlEncoder`（deflate + PlantUML 自定义 base64 变体）产出，
/// 字符集为 `0-9 A-Z a-z - _`；这里只放行这些字符（再加 URL 安全的 `.` `~`），
/// 拒绝 `:` `/` `?` `#` 等可以改变 URL 结构的字符——避免把"路径片段"变成任意 URL
/// （SSRF / 跳转到别的站点）。
fn is_valid_encoded(encoded: &str) -> bool {
    !encoded.is_empty()
        && encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'))
}

/// 请求 PlantUML 渲染 SVG，返回原始文本（通常是 `<svg ...>`，语法错误时是错误页）。
pub async fn render_svg(encoded: &str) -> Result<String, String> {
    let encoded = encoded.trim().trim_start_matches('/');
    if !is_valid_encoded(encoded) {
        return Err("PlantUML 编码非法（只允许 base64 变体字符）".to_string());
    }
    let url = format!("{}{}", PLANTUML_SVG_ENDPOINT, encoded);
    // 编码串可还原图内文本/注释，不写入日志；只记录长度用于诊断。
    log::info!(
        "[plantuml] GET encode payload (encoded_chars={})",
        encoded.chars().count()
    );

    let resp = http::shared()
        .get(&url)
        .timeout(RENDER_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            // reqwest::Error 的 Display 会附带完整 URL，URL 内是编码后的图文本；
            // 错误日志与外传错误串都必须去掉 URL，只保留超时/连接阶段信息。
            let timed_out = e.is_timeout();
            let safe = e.without_url().to_string();
            log::warn!("[plantuml] 请求失败 timeout={} err={}", timed_out, safe);
            format!("请求 plantuml.com 失败: {}", safe)
        })?;

    let status = resp.status();
    log::info!("[plantuml] 响应 status={}", status);
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        log::warn!(
            "[plantuml] 非 2xx status={} response_chars={}",
            status.as_u16(),
            body.chars().count()
        );
        return Err(format!("植物 UML 渲染失败（HTTP {}）", status.as_u16()));
    }

    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取 plantuml 响应失败: {}", e))?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plantuml_base64_alphabet() {
        assert!(is_valid_encoded("Syp9J4vLqBLJSCfFib9KVN8mKa1o2a0q"));
        assert!(is_valid_encoded("abc-_~."));
    }

    #[test]
    fn rejects_url_control_characters() {
        assert!(!is_valid_encoded(""));
        // 这些字符可以改变 URL 结构（跳到别的站点/注入查询串）
        for bad in ["abc:def", "abc/def", "abc?q=1", "abc#frag", "abc def", "abc%2F", "http://x"] {
            assert!(!is_valid_encoded(bad), "应拒绝: {}", bad);
        }
    }
}
