//! Anthropic Messages API 流式客户端（v2：双协议支持中的 anthropic 通道）。
//!
//! 仅实现 Chat 普通对话所需的最小协议面：
//! - `POST {base}/v1/messages` + `stream: true`（SSE）
//! - 解析 `content_block_delta`（`text_delta`）为增量文本；`thinking_delta` 忽略
//! - 取消传播：外部 `CancellationToken` 置位即断开连接，返回已累积文本
//!
//! 与 OpenAI 兼容通道（services/llm.rs）隔离：新增协议不改动现有 openai 路径（开闭原则）。

use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// LLM HTTP 请求级总超时（秒）：🟠 L27 旧注释引用的 `LLM_REQUEST_TIMEOUT` 常量
/// 在代码库中不存在（openai 通道实际为 `STREAM_TOTAL_TIMEOUT=1800s` /
/// `DEFAULT_TIMEOUT=600s`），值对齐但命名过时，已更正表述。
const ANTHROPIC_REQUEST_TIMEOUT: Duration = Duration::from_secs(1800);
/// 流式空闲超时（无数据块持续此时间 → 判定死流），对齐 DSH idleWatchdog 并拉长到 10 分钟。
const ANTHROPIC_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// 默认最大输出 tokens（前端未配置时的兜底）。
const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 4096;

/// Anthropic thinking 档位 → budget_tokens（逐档递增，对齐主流 Agent 的 token 预算映射；
/// Anthropic 官方建议范围 1024~32000）。
pub const THINK_BUDGET_LOW: u32 = 2048;
pub const THINK_BUDGET_STANDARD: u32 = 4096;
pub const THINK_BUDGET_HIGH: u32 = 8192;
pub const THINK_BUDGET_MAX: u32 = 16384;

/// 对话消息（与 services::llm::ChatMessage 同构，避免跨模块依赖）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnthropicMessage {
    pub role: String,
    /// string 或 [{type:"text"|"tool_use"|"tool_result",...}]
    pub content: serde_json::Value,
}

/// 流式过程事件（命令层据此转发 llm:delta / llm:usage）。
#[derive(Debug, Clone)]
pub enum AnthropicEvent {
    /// 增量文本
    Delta(String),
    /// 模型发起的完整工具调用（content_block_stop 时解析完成）
    ToolUse { id: String, name: String, input: serde_json::Value },
    /// Anthropic 的 stop_reason（end_turn/tool_use/max_tokens/...）
    Finish(String),
    /// 用量（message_start / message_delta 的 usage）
    Usage {
        input_tokens: u32,
        output_tokens: u32,
        /// 命中 Anthropic 缓存读取的输入 token 数（缓存命中率 = cache_read / input）
        cache_read_input_tokens: u32,
        /// 本次请求写入缓存的输入 token 数
        cache_creation_input_tokens: u32,
    },
}

/// Anthropic Messages API 流式客户端。
#[derive(Debug, Clone)]
pub struct AnthropicStreamClient {
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
    /// 思考档位：None = 不启用 thinking；Some(budget_tokens) = 启用 extended thinking。
    thinking_budget: Option<u32>,
}

/// SSE 事件结构（Anthropic 官方流式事件，仅声明所需字段）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct SseEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    delta: Option<SseDelta>,
    #[serde(default)]
    content_block: Option<SseContentBlock>,
    #[serde(default)]
    message: Option<SseMessageMeta>,
    /// message_delta 事件的 usage 位于顶层（message_start 的在 message 内）
    #[serde(default)]
    usage: Option<SseUsage>,
    #[serde(default)]
    error: Option<SseError>,
}

#[derive(Debug, Deserialize)]
struct SseDelta {
    // content_block_delta 的 delta 含 type；message_delta 的 delta 无 type（stop_reason 等）→ 需 default
    #[serde(rename = "type", default)]
    delta_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SseContentBlock {
    #[serde(rename = "type", default)]
    block_type: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SseMessageMeta {
    #[serde(default)]
    usage: Option<SseUsage>,
}

#[derive(Debug, Deserialize, Default)]
struct SseUsage {
    #[serde(default)]
    input_tokens: u32,
    #[serde(default)]
    output_tokens: u32,
    /// 命中缓存读取的输入 token（Anthropic usage 字段，未启用缓存时缺省为 0）
    #[serde(default)]
    cache_read_input_tokens: u32,
    /// 写入缓存的输入 token（Anthropic usage 字段）
    #[serde(default)]
    cache_creation_input_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct SseError {
    #[serde(default)]
    message: Option<String>,
}

/// Anthropic 调用错误。
///
/// 为什么要保留状态码：旧实现把所有失败压成一个 `String`，适配器只能统一包成
/// `LlmError::Provider`（保守可重试），于是 401/403/400 也会被退避重试；
/// 同时"上下文溢出"无法识别，`OverflowRetryHook` 对 Anthropic 永远不生效。
///
/// `message` 与旧实现**逐字一致**（`Anthropic API 错误 (401 Unauthorized): ...`），
/// 保证前端/日志的既有文案不变。
#[derive(Debug, Clone)]
pub struct AnthropicError {
    /// HTTP 状态码；连接失败/流中断等无响应阶段的错误为 `None`。
    pub status: Option<u16>,
    pub message: String,
}

impl AnthropicError {
    fn new(status: Option<u16>, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    /// 是否属瞬时错误（429/408/5xx/529 限载/传输层）→ 可退避重试。
    pub fn is_retryable(&self) -> bool {
        match self.status {
            Some(code) => {
                code == 429 || code == 408 || code == 529 || (500..=599).contains(&code)
            }
            // 无状态码 = 连接/读取阶段的传输错误，保守按可重试处理
            None => true,
        }
    }

    /// 是否上下文窗口溢出（Anthropic 用 400 + `prompt is too long` 表达）。
    pub fn is_context_overflow(&self) -> bool {
        if self.status != Some(400) {
            return false;
        }
        let m = self.message.to_ascii_lowercase();
        m.contains("prompt is too long")
            || m.contains("context_length_exceeded")
            || m.contains("maximum context length")
            || m.contains("context window")
    }
}

impl std::fmt::Display for AnthropicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// 把 system 拆成「稳定前缀 + 易变尾巴」。
///
/// 易变尾巴从 `[当前时间]` 标记所在的那一段开始（loop 每轮在 system 末尾追加
/// 时间块与预算提醒）。prompt caching 的断点必须只覆盖稳定前缀，否则时间一分钟后
/// 变化，整个缓存键失效，跨请求永远打不中。
fn split_system_stable_prefix(system: &str) -> (&str, Option<&str>) {
    const MARKER: &str = "[当前时间]";
    match system.find(MARKER) {
        Some(pos) => {
            // 回退到标记前的空行分隔处，避免把上一句截断
            let split = system[..pos].rfind("\n\n").unwrap_or(pos);
            (&system[..split], Some(&system[split..]))
        }
        None => (system, None),
    }
}

impl AnthropicStreamClient {
    pub fn new(
        base_url: String,
        api_key: String,
        model: String,
        max_tokens: u32,
        thinking_budget: Option<u32>,
    ) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            model,
            max_tokens: if max_tokens > 0 { max_tokens } else { ANTHROPIC_DEFAULT_MAX_TOKENS },
            thinking_budget,
        }
    }

    fn messages_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.to_ascii_lowercase().ends_with("/v1") {
            format!("{}/messages", base)
        } else {
            format!("{}/v1/messages", base)
        }
    }

    /// 是否已具备发起请求的必要配置。
    pub fn is_configured(&self) -> bool {
        !self.base_url.is_empty() && !self.model.is_empty()
    }

    /// 构造 Anthropic Messages 请求体（纯函数，便于单测缓存断点 / thinking 预算）。
    fn build_request_body(
        &self,
        system: Option<&str>,
        body_messages: Vec<serde_json::Value>,
        tools: &[serde_json::Value],
    ) -> serde_json::Value {
        let mut body = serde_json::json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "messages": body_messages,
            "stream": true,
        });
        if let Some(s) = system.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            // Prompt caching：system 以内容块数组发送，**只给稳定前缀打断点**。
            // 稳定前缀（规约 + 技能指令）可被 provider 缓存复用；时间块/预算提醒
            // 放在不带断点的第二块里，它们变化不会让缓存键整体失效。
            let (stable, volatile) = split_system_stable_prefix(s);
            let mut blocks: Vec<serde_json::Value> = Vec::new();
            let stable = stable.trim();
            if !stable.is_empty() {
                blocks.push(serde_json::json!({
                    "type": "text",
                    "text": stable,
                    "cache_control": { "type": "ephemeral" }
                }));
            }
            if let Some(v) = volatile.map(str::trim).filter(|v| !v.is_empty()) {
                blocks.push(serde_json::json!({ "type": "text", "text": v }));
            }
            if !blocks.is_empty() {
                body["system"] = serde_json::json!(blocks);
            }
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
        }
        if let Some(budget) = self.thinking_budget {
            // thinking 开启时 max_tokens 必须大于 budget_tokens
            let max_tokens = self.max_tokens.max(budget + 1024);
            body["max_tokens"] = serde_json::json!(max_tokens);
            body["thinking"] = serde_json::json!({ "type": "enabled", "budget_tokens": budget });
        }
        body
    }

    /// 发起流式请求并返回可消费的事件流。
    ///
    /// **为什么要把"发起"和"消费"拆开**：只有 `open_stream` 在 `await` 时把 429/5xx
    /// 等启动失败以 `Err` 返回，上层的 `stream_with_retry`（只重试"尚未产出内容"的
    /// 启动失败）才能看到它。旧实现把 HTTP 请求放在 `stream_chat` 内部的 spawn 里，
    /// 错误只能从流里冒出来，启动阶段退避重试对 Anthropic 完全无效。
    pub async fn open_stream(
        &self,
        system: Option<&str>,
        messages: &[AnthropicMessage],
        tools: &[serde_json::Value],
    ) -> Result<AnthropicEventStream, AnthropicError> {
        if !self.is_configured() {
            return Err(AnthropicError::new(
                None,
                "Anthropic 未配置（缺少地址或模型）",
            ));
        }

        // 过滤非法 role：Anthropic 仅接受 user / assistant（system 已提取）
        let body_messages: Vec<serde_json::Value> = messages
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .map(|m| {
                serde_json::json!({ "role": m.role, "content": m.content })
            })
            .collect();
        if body_messages.is_empty() {
            return Err(AnthropicError::new(None, "消息列表为空"));
        }

        let body = self.build_request_body(system, body_messages, tools);

        // 共享客户端（连接池/TLS 跨 step、跨轮复用）；reqwest 总超时覆盖流式 body 读取：
        // 300s 会掐断慢模型的长流式生成（表现为"error decoding response body"），
        // 故流式放宽到 30 分钟，连接阶段由共享 client 的 connect_timeout（15s）快速失败。
        let client = crate::core::http::shared();

        let resp = client
            .post(self.messages_url())
            .timeout(ANTHROPIC_REQUEST_TIMEOUT)
            .header("Content-Type", "application/json")
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(|e| AnthropicError::new(None, format!("Anthropic 请求失败: {}", e)))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let err_msg = parse_error_body(&text).unwrap_or_else(|| format!("HTTP {}", status));
            return Err(AnthropicError::new(
                Some(status.as_u16()),
                format!("Anthropic API 错误 ({}): {}", status, err_msg),
            ));
        }
        Ok(AnthropicEventStream { resp })
    }

    /// 流式对话：`system` 单独提取（Anthropic 顶层字段），`messages` 仅 user/assistant。
    ///
    /// 通过 `on_event` 回调推送增量/用量事件；返回完整文本。
    /// 取消时立即断开并返回已累积文本（不报错）。
    ///
    /// 纯对话通道（`commands/llm.rs` 的 v2 路径）继续用这个一站式入口；
    /// Agent 通道走 [`Self::open_stream`] + [`AnthropicEventStream::pump`]，
    /// 以便让启动失败能被上层重试策略看到。
    pub async fn stream_chat(
        &self,
        system: Option<&str>,
        messages: &[AnthropicMessage],
        cancel: CancellationToken,
        on_event: impl Fn(AnthropicEvent),
    ) -> Result<String, AnthropicError> {
        let stream = self.open_stream(system, messages, &[]).await?;
        stream.pump(cancel, on_event).await
    }
}

/// 已建立的 Anthropic SSE 响应流（发起成功、尚未消费）。
pub struct AnthropicEventStream {
    resp: reqwest::Response,
}

impl AnthropicEventStream {
    /// 消费 SSE 流：逐事件回调，返回完整文本（取消时返回已累积内容）。
    pub async fn pump(
        self,
        cancel: CancellationToken,
        on_event: impl Fn(AnthropicEvent),
    ) -> Result<String, AnthropicError> {
        // SSE 流式解析：按 \n\n 分帧，逐行处理 data:
        let mut stream = self.resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut full_content = String::new();
        let mut input_tokens: u32 = 0;
        let mut output_tokens: u32 = 0;
        let mut cache_read_input_tokens: u32 = 0;
        let mut cache_creation_input_tokens: u32 = 0;
        let mut tool_blocks: std::collections::HashMap<usize, PendingToolUse> =
            std::collections::HashMap::new();

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    // 取消：返回已累积内容，由命令层按"取消保留部分内容"处理
                    break;
                }
                // 空闲看门狗（对齐 DeepSeek Harness idleWatchdog）：无数据块持续
                // ANTHROPIC_STREAM_IDLE_TIMEOUT 判定死流；慢速持续输出每块自动重新计时。
                item = tokio::time::timeout(ANTHROPIC_STREAM_IDLE_TIMEOUT, stream.next()) => {
                    match item {
                        Ok(Some(Ok(chunk))) => {
                            buf.extend_from_slice(&chunk);
                            // 处理完整帧（以 \n\n 分隔）
                            while let Some(pos) = find_frame_end(&buf) {
                                let frame: Vec<u8> = buf.drain(..pos).collect();
                                // 消费分隔符（\n\n 或 \r\n\r\n）——必须消费，
                                // 否则 find_frame_end 下次返回 0，drain(..0) 不推进 → 死循环
                                if buf.starts_with(b"\r\n\r\n") {
                                    buf.drain(..4);
                                } else if buf.starts_with(b"\n\n") {
                                    buf.drain(..2);
                                } else if buf.first() == Some(&b'\n') {
                                    buf.drain(..1);
                                }
                                if let Some(line) = parse_data_line(&frame) {
                                    handle_sse_line_with_tools(
                                        &line,
                                        &mut full_content,
                                        &mut input_tokens,
                                        &mut output_tokens,
                                        &mut cache_read_input_tokens,
                                        &mut cache_creation_input_tokens,
                                        &mut tool_blocks,
                                        &on_event,
                                    );
                                }
                            }
                        }
                        Ok(Some(Err(e))) => {
                            if cancel.is_cancelled() { break; }
                            return Err(AnthropicError::new(
                                None,
                                format!("Anthropic 流式读取失败: {}", e),
                            ));
                        }
                        Ok(None) => break,
                        Err(_) => {
                            // 🟠 L27：空闲超时丢弃已累积内容（与"取消保留部分内容"
                            // 行为不一致）——错误信息中明确说明，提示用户已生成部分内容
                            // 会丢失；完整修复需把部分内容随错误一并返回（改签名，后续排期）。
                            return Err(AnthropicError::new(
                                None,
                                format!(
                                    "Anthropic 流式响应空闲超时（{}s 内无数据，可能为死流）；已累积的部分内容将丢弃",
                                    ANTHROPIC_STREAM_IDLE_TIMEOUT.as_secs()
                                ),
                            ));
                        }
                    }
                }
            }
        }
        Ok(full_content)
    }
}

/// 查找帧结束位置：`\n\n` 或 `\r\n\r\n` 取先出现者，返回**分隔符起始下标**
/// （即帧内容结束位置；分隔符由调用方消费）。
fn find_frame_end(buf: &[u8]) -> Option<usize> {
    let mut lf: Option<usize> = None;
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            lf = Some(i);
            break;
        }
    }
    let mut crlf: Option<usize> = None;
    for i in 0..buf.len().saturating_sub(3) {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' && buf[i + 2] == b'\r' && buf[i + 3] == b'\n' {
            crlf = Some(i);
            break;
        }
    }
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// 提取帧内的 data: 行内容（可能多行 data:，取拼接）。
fn parse_data_line(frame: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(frame);
    let mut data = String::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.trim_start());
            data.push('\n');
        }
    }
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    Some(data.to_string())
}

/// 兼容纯文本测试/旧调用方：不收集工具事件。
#[allow(dead_code)]
fn handle_sse_line(
    line: &str,
    full_content: &mut String,
    input_tokens: &mut u32,
    output_tokens: &mut u32,
    cache_read_input_tokens: &mut u32,
    cache_creation_input_tokens: &mut u32,
    on_event: &impl Fn(AnthropicEvent),
) {
    let mut tools = std::collections::HashMap::new();
    handle_sse_line_with_tools(
        line,
        full_content,
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
        &mut tools,
        on_event,
    );
}

#[derive(Debug, Default)]
struct PendingToolUse {
    id: String,
    name: String,
    json: String,
}

fn handle_sse_line_with_tools(
    line: &str,
    full_content: &mut String,
    input_tokens: &mut u32,
    output_tokens: &mut u32,
    cache_read_input_tokens: &mut u32,
    cache_creation_input_tokens: &mut u32,
    tools: &mut std::collections::HashMap<usize, PendingToolUse>,
    on_event: &impl Fn(AnthropicEvent),
) {
    let event: SseEvent = match serde_json::from_str(line) {
        Ok(e) => e,
        Err(_) => return, // 未知/非事件行忽略
    };
    match event.kind.as_str() {
        "content_block_start" => {
            if let (Some(index), Some(block)) = (event.index, event.content_block) {
                if block.block_type == "tool_use" {
                    tools.insert(index, PendingToolUse {
                        id: block.id.unwrap_or_default(),
                        name: block.name.unwrap_or_default(),
                        json: String::new(),
                    });
                }
            }
        }
        "content_block_delta" => {
            if let Some(d) = event.delta {
                match d.delta_type.as_str() {
                    "text_delta" => {
                        if let Some(t) = d.text {
                            if !t.is_empty() {
                                full_content.push_str(&t);
                                on_event(AnthropicEvent::Delta(t));
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let (Some(index), Some(partial)) = (event.index, d.partial_json) {
                            if let Some(tool) = tools.get_mut(&index) {
                                tool.json.push_str(&partial);
                            }
                        }
                    }
                    // thinking_delta / signature_delta：思考过程，不进入正文
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            if let Some(index) = event.index {
                if let Some(tool) = tools.remove(&index) {
                    let input = if tool.json.trim().is_empty() {
                        serde_json::json!({})
                    } else {
                        serde_json::from_str(&tool.json).unwrap_or_else(|_| serde_json::json!({}))
                    };
                    on_event(AnthropicEvent::ToolUse { id: tool.id, name: tool.name, input });
                }
            }
        }
        "message_start" | "message_delta" => {
            if let Some(reason) = event.delta.as_ref().and_then(|d| d.stop_reason.clone()) {
                on_event(AnthropicEvent::Finish(reason));
            }
            let usage = event.message.and_then(|m| m.usage).or(event.usage);
            if let Some(usage) = usage {
                if usage.input_tokens > 0 {
                    *input_tokens = usage.input_tokens;
                }
                if usage.output_tokens > 0 {
                    *output_tokens = usage.output_tokens;
                }
                if usage.cache_read_input_tokens > 0 {
                    *cache_read_input_tokens = usage.cache_read_input_tokens;
                }
                if usage.cache_creation_input_tokens > 0 {
                    *cache_creation_input_tokens = usage.cache_creation_input_tokens;
                }
                on_event(AnthropicEvent::Usage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    cache_read_input_tokens: *cache_read_input_tokens,
                    cache_creation_input_tokens: *cache_creation_input_tokens,
                });
            }
        }
        "error" => {
            if let Some(err) = event.error {
                let msg = err.message.unwrap_or_else(|| "未知错误".into());
                log::warn!("[anthropic] 流式错误: {}", msg);
                // 错误事件不终止流（模型可能在 error 后仍发送 message_stop）
            }
        }
        _ => { /* message_start/content_block_start/content_block_stop/message_stop/ping 等忽略 */ }
    }
}

/// 从非 2xx 响应体提取可读错误信息。
fn parse_error_body(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            v.get("error")
                .and_then(|e| e.get("type"))
                .and_then(|t| t.as_str())
                .map(|s| s.to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_url_variants() {
        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            None,
        );
        assert_eq!(c.messages_url(), "https://api.anthropic.com/v1/messages");

        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com/v1".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            None,
        );
        assert_eq!(c.messages_url(), "https://api.anthropic.com/v1/messages");
    }

    #[test]
    fn build_body_marks_system_for_prompt_caching() {
        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            None,
        );
        let body = c.build_request_body(
            Some("你是助手"),
            vec![serde_json::json!({"role":"user","content":"hi"})],
            &[],
        );
        assert_eq!(body["system"][0]["type"], "text");
        assert_eq!(body["system"][0]["text"], "你是助手");
        assert_eq!(
            body["system"][0]["cache_control"]["type"], "ephemeral",
            "system 必须带 prompt caching 断点"
        );
        // 无 system 时不写该字段（避免空块）
        let empty = c.build_request_body(None, vec![serde_json::json!({"role":"user","content":"hi"})], &[]);
        assert!(empty.get("system").is_none());
    }

    #[test]
    fn thinking_budget_raises_max_tokens() {
        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            Some(8000),
        );
        let body = c.build_request_body(None, vec![serde_json::json!({"role":"user","content":"hi"})], &[]);
        assert_eq!(body["thinking"]["budget_tokens"], 8000);
        assert!(
            body["max_tokens"].as_u64().unwrap() > 8000,
            "thinking 开启时 max_tokens 必须大于 budget"
        );
    }

    /// 缓存断点只能盖住稳定前缀：时间块/预算提醒必须落在**第二个**无断点的块里，
    /// 否则时间一分钟一变，整个缓存键都失效。
    #[test]
    fn system_is_split_into_stable_and_volatile_blocks() {
        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            None,
        );
        let system = "你是助手，遵守规约。\n\n[当前时间] 本地时间 2026-11-05 21:00（星期四，+08:00）。";
        let body = c.build_request_body(Some(system), vec![serde_json::json!({"role":"user","content":"hi"})], &[]);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["system"][0]["text"], "你是助手，遵守规约。");
        assert_eq!(body["system"][1]["type"], "text");
        assert!(
            body["system"][1].get("cache_control").is_none(),
            "易变块上不能打断点：{}",
            body["system"][1]
        );
        assert!(body["system"][1]["text"].as_str().unwrap().contains("本地时间"));
        // 标记字面量必须与 loop 侧一致（两边各有一份常量，靠这条测试防漂移）
        assert!(
            split_system_stable_prefix(system)
                .1
                .unwrap()
                .contains(crate::core::r#loop::llm_seam::VOLATILE_SYSTEM_MARKER),
            "volatile 块必须由 VOLATILE_SYSTEM_MARKER 起始"
        );
    }

    /// 只有 400 + "prompt is too long" 才算溢出；401/403 不可重试；429/5xx/529 可重试。
    #[test]
    fn build_body_includes_tools_for_agent_mode() {
        let c = AnthropicStreamClient::new(
            "https://api.anthropic.com".into(),
            "k".into(),
            "claude-sonnet-4-5".into(),
            4096,
            None,
        );
        let tools = vec![serde_json::json!({
            "name": "read",
            "description": "read a file",
            "input_schema": {"type":"object"}
        })];
        let body = c.build_request_body(
            None,
            vec![serde_json::json!({"role":"user","content":"hi"})],
            &tools,
        );
        assert_eq!(body["tools"][0]["name"], "read");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn sse_tool_use_and_stop_reason_are_parsed() {
        let events = std::cell::RefCell::new(Vec::<String>::new());
        let mut tools = std::collections::HashMap::new();
        let mut full = String::new();
        let (mut input, mut output, mut cache_read, mut cache_create) = (0u32, 0u32, 0u32, 0u32);
        let lines = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.md\"}"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
        ];
        for line in lines {
            handle_sse_line_with_tools(
                line,
                &mut full,
                &mut input,
                &mut output,
                &mut cache_read,
                &mut cache_create,
                &mut tools,
                &|ev| match ev {
                    AnthropicEvent::ToolUse { id, name, input } => {
                        events.borrow_mut().push(format!("tool:{id}:{name}:{input}"));
                    }
                    AnthropicEvent::Finish(reason) => {
                        events.borrow_mut().push(format!("finish:{reason}"));
                    }
                    _ => {}
                },
            );
        }
        let got = events.into_inner();
        assert_eq!(got[0], r#"tool:toolu_1:read:{"path":"a.md"}"#);
        assert_eq!(got[1], "finish:tool_use");
    }

    #[test]
    fn error_classification_keeps_status_and_retryability() {
        let overflow = AnthropicError::new(
            Some(400),
            "Anthropic API 错误 (400 Bad Request): prompt is too long: 210000 tokens",
        );
        assert!(overflow.is_context_overflow(), "400 prompt is too long 必须识别为溢出");
        assert!(!overflow.is_retryable());

        let bad_key = AnthropicError::new(Some(401), "Anthropic API 错误 (401): invalid x-api-key");
        assert!(!bad_key.is_retryable(), "401 不应被退避重试");
        assert!(!bad_key.is_context_overflow());

        let overloaded = AnthropicError::new(Some(529), "Anthropic API 错误 (529): overloaded");
        assert!(overloaded.is_retryable(), "529 限载应可重试");

        let transport = AnthropicError::new(None, "Anthropic 请求失败: connection reset");
        assert!(transport.is_retryable(), "传输层错误保守可重试");

        // Display 与旧文案逐字一致（前端/日志不感知签名变化）
        assert_eq!(
            bad_key.to_string(),
            "Anthropic API 错误 (401): invalid x-api-key"
        );
    }

    #[test]
    fn parse_frame_with_data_lines() {        let frame = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n";
        let line = parse_data_line(frame).unwrap();
        assert!(line.contains("\"text\":\"hi\""));
    }

    #[test]
    fn sse_event_text_delta() {
        use std::cell::RefCell;
        let line = r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#;
        let mut full = String::new();
        let mut it = 0u32;
        let mut ot = 0u32;
        let mut cr = 0u32;
        let mut cc = 0u32;
        let deltas = RefCell::new(Vec::new());
        handle_sse_line(line, &mut full, &mut it, &mut ot, &mut cr, &mut cc, &|e| {
            if let AnthropicEvent::Delta(t) = e {
                deltas.borrow_mut().push(t);
            }
        });
        assert_eq!(full, "Hello");
        assert_eq!(deltas.into_inner(), vec!["Hello".to_string()]);
    }

    #[test]
    fn sse_event_thinking_ignored() {
        let line = r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"secret"}}"#;
        let mut full = String::new();
        let mut it = 0u32;
        let mut ot = 0u32;
        let mut cr = 0u32;
        let mut cc = 0u32;
        handle_sse_line(line, &mut full, &mut it, &mut ot, &mut cr, &mut cc, &|_| {});
        assert_eq!(full, "");
    }

    #[test]
    fn sse_event_usage() {
        use std::cell::RefCell;
        let line = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#;
        let mut full = String::new();
        let mut it = 0u32;
        let mut ot = 0u32;
        let mut cr = 0u32;
        let mut cc = 0u32;
        let usage = RefCell::new(Vec::new());
        handle_sse_line(line, &mut full, &mut it, &mut ot, &mut cr, &mut cc, &|e| {
            if let AnthropicEvent::Usage { input_tokens, output_tokens, .. } = e {
                usage.borrow_mut().push((input_tokens, output_tokens));
            }
        });
        assert_eq!(usage.into_inner(), vec![(0, 42)]);
        assert_eq!(full, "");
    }

    #[test]
    fn sse_event_usage_cache_fields() {
        use std::cell::RefCell;
        // message_start 携带完整 usage（含缓存字段），验证透传
        let line = r#"{"type":"message_start","message":{"usage":{"input_tokens":100,"output_tokens":0,"cache_read_input_tokens":80,"cache_creation_input_tokens":20}}}"#;
        let mut full = String::new();
        let mut it = 0u32;
        let mut ot = 0u32;
        let mut cr = 0u32;
        let mut cc = 0u32;
        let usage = RefCell::new(Vec::new());
        handle_sse_line(line, &mut full, &mut it, &mut ot, &mut cr, &mut cc, &|e| {
            if let AnthropicEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } = e
            {
                usage.borrow_mut().push((
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                ));
            }
        });
        assert_eq!(usage.into_inner(), vec![(100, 0, 80, 20)]);
        assert_eq!((cr, cc), (80, 20));
        assert_eq!(full, "");
    }
}
