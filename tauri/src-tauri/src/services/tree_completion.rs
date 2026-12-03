//! 思维导图 / 大纲笔记 AI 节点补全——服务编排层。
//!
//! 职责（单一）：参数校验 → 复用 [`InlineCompletionState`] 注册在途请求 → 读中央 LLM 配置
//! → 按长度档构造 [`LlmAdapter`]（OpenAI 兼容 / Anthropic）→ 调 Prompt / 输出清洗 →
//! 12s 超时与取消 → 遥测计数。**不自动重试**（与 Markdown 内联建议一致：内联交互讲究
//! 即时反馈，失败即静默降级）。
//!
//! 依赖方向：本服务使用 `commands::tree_completion` 的 IPC DTO（同 crate 内模块引用，
//! DTO 定义在 IPC 边界，服务只消费不定义）；Prompt/清洗为纯函数，便于单测。
//!
//! 错误约定：`Err("CATEGORY|可读消息")`，CATEGORY ∈ INVALID | LLM_NOT_CONFIGURED |
//! TIMEOUT | CANCELLED | LLM_CALL | INTERNAL。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::commands::inline_completion::CompletionUsage;
use crate::commands::tree_completion::{TreeNodeCompletionRequest, TreeNodeCompletionResponse};
use crate::core::r#loop::{
    AnthropicAdapter, CompletionRequest, FinishReason, LlmAdapter, LlmError, LlmMessage, LlmRole,
    OpenAiAdapter,
};
use crate::services::{tree_output, tree_prompt};
use crate::{AppState, LlmConfig};

/// 单次生成超时（与 Markdown 内联建议一致：12s）
const LLM_TIMEOUT_SECS: u64 = 12;
/// 生成温度（节点标题续写偏保守，降低跑题概率）
const TEMPERATURE: f32 = 0.4;
/// 当前节点已输入文本上限（防御异常超长节点）
const MAX_NODE_TEXT_CHARS: usize = 2_000;
/// 父链最多段数
const MAX_PATH_ITEMS: usize = 8;
/// 兄弟/子节点最多条数
const MAX_LIST_ITEMS: usize = 12;
/// 父链/兄弟/子节点单条字符上限
const MAX_ITEM_CHARS: usize = 200;
/// 备注字符上限
const MAX_NOTE_CHARS: usize = 500;
/// 候选数缺省值
const DEFAULT_CANDIDATE_COUNT: u32 = 2;
/// 候选数上限
const MAX_CANDIDATE_COUNT: u32 = 3;

/// 生成节点补全候选（命令层入口；注册表清理由本函数统一负责）。
pub async fn complete(
    state: &AppState,
    request: &TreeNodeCompletionRequest,
) -> Result<TreeNodeCompletionResponse, String> {
    let started = Instant::now();
    // ── 1. 参数校验（非法请求不登记注册表、不计数）──
    let candidate_count = validate(request)?;

    // ── 2. 登记在途请求（同 editor_id 新请求顶掉旧请求）──
    let request_id = request.request_id.trim();
    let editor_id = request.editor_id.trim();
    let token = state.inline_completion.register(request_id, editor_id);

    // ── 3..9. 生成与输出处理（退出前统一清理注册表，只清自己那条）──
    let result = run(state, request, candidate_count, &token, started).await;
    state.inline_completion.finish(request_id, editor_id);
    result
}

/// 生成主流程（注册表清理由 [`complete`] 负责）。
async fn run(
    state: &AppState,
    request: &TreeNodeCompletionRequest,
    candidate_count: u32,
    token: &CancellationToken,
    started: Instant,
) -> Result<TreeNodeCompletionResponse, String> {
    // ── 3. 读中央 LLM 配置（模式照抄 inline_completion.rs / git_ai.rs）──
    let cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if cfg.endpoint.trim().is_empty() || cfg.model.trim().is_empty() {
        state.inline_completion.record_error();
        return Err("LLM_NOT_CONFIGURED|未配置 LLM 模型".into());
    }

    // ── 4. 长度预算 + 按 protocol 构造适配器 ──
    let length = SuggestionLength::parse(request.max_suggestion_length.as_deref());
    let max_tokens = length.max_tokens();
    let max_chars = length.char_limit();
    let adapter = build_adapter(&cfg, max_tokens);

    // ── 5. Prompt 构建（纯函数）──
    let (system_prompt, user_prompt) = tree_prompt::build(&request.mode, request, max_chars);

    // ── 6/7. 单次生成（超时/取消即时失败，不自动重试）──
    let mut completion = CompletionRequest::new(vec![
        LlmMessage::text(LlmRole::System, system_prompt),
        LlmMessage::text(LlmRole::User, user_prompt),
    ]);
    completion.max_tokens = Some(max_tokens);
    completion.temperature = Some(TEMPERATURE);
    // stream 保持 false：节点补全一次性返回（与内联建议一致）

    let response = match tokio::time::timeout(
        Duration::from_secs(LLM_TIMEOUT_SECS),
        adapter.complete(completion, token.clone()),
    )
    .await
    {
        Err(_) => {
            // 超时：取消底层请求，避免继续占用连接/算力
            token.cancel();
            state.inline_completion.record_timeout();
            return Err("TIMEOUT|生成超时".into());
        }
        Ok(Err(e)) => {
            if matches!(e, LlmError::Cancelled) || token.is_cancelled() {
                return Err("CANCELLED|已取消".into());
            }
            state.inline_completion.record_error();
            return Err(format!("LLM_CALL|生成失败: {}", e));
        }
        Ok(Ok(response)) => response,
    };

    // ── 8. 输出清洗（纯函数；全空/全被拒 = 「无建议」，不是错误）──
    let processed = tree_output::process(
        &request.mode,
        &response.content,
        request,
        max_chars,
        candidate_count,
    );

    // ── 9. 遥测：成功调用记 completed + 延迟/usage；无候选再区分 empty/rejected ──
    state
        .inline_completion
        .record_completed(started.elapsed().as_millis() as u64, response.usage.as_ref());
    if processed.empty {
        state.inline_completion.record_empty();
    }
    if processed.rejected {
        state.inline_completion.record_rejected();
    }

    Ok(TreeNodeCompletionResponse {
        request_id: request.request_id.clone(),
        document_id: request.document_id.clone(),
        tree_revision: request.tree_revision,
        text: processed.candidates.first().cloned().unwrap_or_default(),
        candidates: processed.candidates,
        finish_reason: finish_reason_label(&response.finish_reason),
        usage: response.usage.map(|u| CompletionUsage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            total_tokens: u.total_tokens,
        }),
    })
}

// ─── 参数校验 ───

/// 校验 IPC 请求并返回 clamp 后的候选数。
fn validate(request: &TreeNodeCompletionRequest) -> Result<u32, String> {
    let surface = request.surface.trim();
    if !matches!(surface, "mindmap" | "outline") {
        return Err("INVALID|surface 必须为 mindmap 或 outline".into());
    }
    let mode = request.mode.trim();
    if !matches!(mode, "node_text" | "child_nodes") {
        return Err("INVALID|mode 必须为 node_text 或 child_nodes".into());
    }
    if request.request_id.trim().is_empty() {
        return Err("INVALID|request_id 不能为空".into());
    }
    if request.editor_id.trim().is_empty() {
        return Err("INVALID|editor_id 不能为空".into());
    }
    if request.document_id.trim().is_empty() {
        return Err("INVALID|document_id 不能为空".into());
    }
    if request.node_text.chars().count() > MAX_NODE_TEXT_CHARS {
        return Err(format!("INVALID|node_text 超过 {} 字符", MAX_NODE_TEXT_CHARS));
    }
    if request.node_id.trim().is_empty() {
        return Err("INVALID|node_id 不能为空".into());
    }
    if request.node_path.len() > MAX_PATH_ITEMS {
        return Err(format!("INVALID|node_path 超过 {} 段", MAX_PATH_ITEMS));
    }
    if request.siblings.len() > MAX_LIST_ITEMS {
        return Err(format!("INVALID|siblings 超过 {} 条", MAX_LIST_ITEMS));
    }
    if request.children.len() > MAX_LIST_ITEMS {
        return Err(format!("INVALID|children 超过 {} 条", MAX_LIST_ITEMS));
    }
    if let Some(item) = request
        .node_path
        .iter()
        .chain(request.siblings.iter())
        .chain(request.children.iter())
        .find(|item| item.chars().count() > MAX_ITEM_CHARS)
    {
        return Err(format!(
            "INVALID|节点标题超过 {} 字符: {}",
            MAX_ITEM_CHARS,
            truncate_for_message(item)
        ));
    }
    if let Some(note) = request.note.as_deref() {
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(format!("INVALID|note 超过 {} 字符", MAX_NOTE_CHARS));
        }
    }
    Ok(clamp_candidate_count(request.candidate_count))
}

/// 候选数 clamp 到 1..=3（缺省 2）。
fn clamp_candidate_count(value: Option<u32>) -> u32 {
    value
        .unwrap_or(DEFAULT_CANDIDATE_COUNT)
        .clamp(1, MAX_CANDIDATE_COUNT)
}

/// 错误消息里的超限片段只保留前 32 字，避免回显整段正文。
fn truncate_for_message(text: &str) -> String {
    text.chars().take(32).collect()
}

// ─── 长度映射 ───

/// 建议长度档（兼容 short|medium|long 与 短|中|长）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuggestionLength {
    Short,
    Medium,
    Long,
}

impl SuggestionLength {
    /// 解析长度档（未知/缺省按「中」处理）。
    fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("短") | Some("short") => SuggestionLength::Short,
            Some("长") | Some("long") => SuggestionLength::Long,
            _ => SuggestionLength::Medium,
        }
    }

    /// 输出 token 预算（96/256/512）。
    fn max_tokens(self) -> u32 {
        match self {
            SuggestionLength::Short => 96,
            SuggestionLength::Medium => 256,
            SuggestionLength::Long => 512,
        }
    }

    /// 输出字符上限（节点标题 20/30/50，两种模式一致）。
    fn char_limit(self) -> usize {
        match self {
            SuggestionLength::Short => 20,
            SuggestionLength::Medium => 30,
            SuggestionLength::Long => 50,
        }
    }
}

// ─── LlmAdapter 工厂 ───

/// 按 `cfg.protocol` 构造适配器（单次尝试，超时由外层 `tokio::time::timeout` 兜底）。
///
/// 这里保留一份与 `commands/inline_completion.rs` 等价的私有实现，而**不**去改造既有
/// 内联建议流程：`complete_markdown_inline` 是已上线且被 20 个单测保护的热路径，
/// 抽公共工厂需要改动它并承担回归风险；而工厂只有 10 行、无业务语义。等后续确有第三个
/// 调用方时再抽 `completion_llm.rs`（技术方案 §4.1 的可选抽取），届时两处一起迁移。
fn build_adapter(cfg: &LlmConfig, max_tokens: u32) -> Arc<dyn LlmAdapter> {
    if cfg.protocol.trim() == "anthropic" {
        // base_url 直接传 endpoint（AnthropicStreamClient 内部归一：去尾部 / 再拼 /v1/messages）
        Arc::new(AnthropicAdapter::new(
            cfg.endpoint.clone(),
            cfg.api_key.clone(),
            cfg.model.clone(),
            max_tokens,
            None,
        ))
    } else {
        Arc::new(
            OpenAiAdapter::new(
                cfg.endpoint.clone(),
                cfg.model.clone(),
                cfg.api_key.clone(),
                cfg.reasoning_effort.clone(),
            )
            .with_timeout(Duration::from_secs(LLM_TIMEOUT_SECS)),
        )
    }
}

/// finish_reason → 前端可见字符串（与 Markdown 内联建议保持同一取值口径）。
fn finish_reason_label(finish_reason: &Option<FinishReason>) -> Option<String> {
    match finish_reason {
        Some(FinishReason::Stop) => Some("stop".to_string()),
        Some(FinishReason::ToolCalls) => Some("tool_calls".to_string()),
        Some(FinishReason::Length) => Some("length".to_string()),
        Some(FinishReason::ContentFilter) => Some("content_filter".to_string()),
        Some(FinishReason::Other(s)) => Some(s.clone()),
        None => None,
    }
}

// ─── 单测（校验/预算/工厂；模型调用不打网络） ───

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TreeNodeCompletionRequest {
        TreeNodeCompletionRequest {
            request_id: "r1".to_string(),
            surface: "mindmap".to_string(),
            mode: "node_text".to_string(),
            editor_id: "mm:doc".to_string(),
            document_id: "d1".to_string(),
            tree_revision: 1,
            node_id: "n1".to_string(),
            node_text: "项目".to_string(),
            node_depth: 1,
            node_path: vec!["根".to_string()],
            siblings: vec![],
            children: vec![],
            note: None,
            tree_size: 5,
            language: None,
            style_preference: None,
            max_suggestion_length: None,
            candidate_count: None,
        }
    }

    #[test]
    fn validates_surface_mode_and_ids() {
        let mut req = request();
        assert_eq!(validate(&req).expect("合法请求"), 2);

        req.surface = "kanban".to_string();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|surface"));

        req = request();
        req.mode = "sibling_nodes".to_string();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|mode"));

        req = request();
        req.request_id = "  ".to_string();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|request_id"));

        req = request();
        req.editor_id = String::new();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|editor_id"));

        req = request();
        req.document_id = String::new();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|document_id"));

        req = request();
        req.node_id = "  ".to_string();
        assert!(validate(&req).unwrap_err().starts_with("INVALID|node_id"));
    }

    #[test]
    fn validates_context_limits() {
        let mut req = request();
        req.node_text = "字".repeat(MAX_NODE_TEXT_CHARS + 1);
        assert!(validate(&req).unwrap_err().starts_with("INVALID|node_text"));

        req = request();
        req.node_path = vec!["p".to_string(); MAX_PATH_ITEMS + 1];
        assert!(validate(&req).unwrap_err().starts_with("INVALID|node_path"));

        req = request();
        req.siblings = vec!["s".to_string(); MAX_LIST_ITEMS + 1];
        assert!(validate(&req).unwrap_err().starts_with("INVALID|siblings"));

        req = request();
        req.children = vec!["c".to_string(); MAX_LIST_ITEMS + 1];
        assert!(validate(&req).unwrap_err().starts_with("INVALID|children"));

        req = request();
        req.children = vec!["字".repeat(MAX_ITEM_CHARS + 1)];
        assert!(validate(&req).unwrap_err().starts_with("INVALID|节点标题"));

        req = request();
        req.note = Some("字".repeat(MAX_NOTE_CHARS + 1));
        assert!(validate(&req).unwrap_err().starts_with("INVALID|note"));
    }

    #[test]
    fn clamps_candidate_count() {
        assert_eq!(clamp_candidate_count(None), 2);
        assert_eq!(clamp_candidate_count(Some(0)), 1);
        assert_eq!(clamp_candidate_count(Some(2)), 2);
        assert_eq!(clamp_candidate_count(Some(9)), 3);
    }

    #[test]
    fn maps_length_to_token_and_char_budgets() {
        assert_eq!(SuggestionLength::parse(Some("短")).max_tokens(), 96);
        assert_eq!(SuggestionLength::parse(Some("short")).char_limit(), 20);
        assert_eq!(SuggestionLength::parse(Some("中")).max_tokens(), 256);
        assert_eq!(SuggestionLength::parse(Some("medium")).char_limit(), 30);
        assert_eq!(SuggestionLength::parse(Some("长")).max_tokens(), 512);
        assert_eq!(SuggestionLength::parse(Some("long")).char_limit(), 50);
        assert_eq!(SuggestionLength::parse(None), SuggestionLength::Medium);
    }

    #[test]
    fn builds_adapter_by_protocol() {
        let mut cfg = LlmConfig {
            endpoint: "http://127.0.0.1:1234".to_string(),
            model: "m1".to_string(),
            ..LlmConfig::default()
        };
        let openai = build_adapter(&cfg, 96);
        assert_eq!(openai.model(), "m1");

        cfg.protocol = "anthropic".to_string();
        let anthropic = build_adapter(&cfg, 96);
        assert_eq!(anthropic.model(), "m1");
    }
}
