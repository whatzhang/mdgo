//! LLM 单轮对话命令层（IPC 边界适配）。
//!
//! 只做三件事（SOLID：SRP / DIP）：
//! 1. 把前端扁平参数装配成领域入参 [`ChatRequest`]；
//! 2. 解析协议标识（复用 `model_catalog::LlmProtocol::parse` 的宽容口径）；
//! 3. 调 [`llm_chat::complete`] 并把错误抹平成前端可展示的字符串。
//!
//! 为什么这条链路必须走后端：浏览器 `fetch` 受同源策略约束，provider（如火山方舟）
//! 不返回 CORS 头，预检（OPTIONS）直接失败（`net::ERR_FAILED`）。
//! Rust 侧原生 HTTP 不参与同源策略，同时让 API Key 不经过 WebView 网络层。
//!
//! # 日志约定（排障用，勿删）
//!
//! 入口第一条 `[llm_chat] 收到对话请求` 是**故障分界点**：
//! - 有这条 → 请求已到达 Rust，往下看 `[llm_chat] 发起对话` 与上游错误；
//! - 没有这条 → 请求没进命令层（旧构建 / 参数名不匹配 / 前端没走后端分支）。
//!
//! API Key 绝不明文落日志（复用 `commands::model_catalog::describe_api_key`）。

use log::{info, warn};

use crate::commands::model_catalog::describe_api_key;
use crate::services::llm_chat::{self, ChatOutcome, ChatRequest};
use crate::services::model_catalog::LlmProtocol;

/// 调用 LLM 完成一次单轮对话（system + user → 文本）。
///
/// - `base_url`：用户填写的接口地址（允许带尾斜杠，内部归一化）
/// - `api_key`：API Key（可空，本地推理服务允许匿名）
/// - `protocol`：`"openai"`（缺省）/ `"anthropic"`
/// - `model`：模型名（必填）
/// - `system`：系统提示词（可空）
/// - `user`：用户输入（system 与 user 不能同时为空）
/// - `max_tokens` / `temperature`：可选采样参数
///
/// 返回 [`ChatOutcome`]（camelCase JSON）：`{ protocol, text, latencyMs }`。
#[tauri::command]
pub async fn llm_chat_complete(
    base_url: String,
    model: String,
    user: String,
    api_key: Option<String>,
    protocol: Option<String>,
    system: Option<String>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
) -> Result<ChatOutcome, String> {
    // 入口日志：只要这条出现，就能排除"命令未注册/参数不匹配"这类 IPC 故障。
    info!(
        "[llm_chat] 收到对话请求: base_url={:?} protocol={:?} model={:?} system_chars={} user_chars={} max_tokens={:?} api_key={}",
        base_url,
        protocol.as_deref().unwrap_or(""),
        model,
        system.as_deref().map(|s| s.chars().count()).unwrap_or(0),
        user.chars().count(),
        max_tokens,
        describe_api_key(api_key.as_deref())
    );

    let protocol = LlmProtocol::parse(protocol.as_deref().unwrap_or_default());
    let mut req = ChatRequest::new(protocol, base_url, model, user);
    req.api_key = api_key.unwrap_or_default();
    req.system = system.unwrap_or_default();
    req.max_tokens = max_tokens.filter(|v| *v > 0);
    req.temperature = temperature.filter(|v| (0.0..=2.0).contains(v));

    match llm_chat::complete(&req).await {
        Ok(outcome) => {
            info!(
                "[llm_chat] 对话成功: protocol={} text_chars={} latencyMs={}",
                outcome.protocol,
                outcome.text.chars().count(),
                outcome.latency_ms
            );
            Ok(outcome)
        }
        Err(err) => {
            // 失败必留痕：错误文案同时是前端提示语，便于"日志 ↔ UI"对照
            warn!(
                "[llm_chat] 对话失败: protocol={} err={}",
                protocol.as_str(),
                err
            );
            Err(err.to_string())
        }
    }
}
