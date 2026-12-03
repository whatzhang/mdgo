//! Markdown 编辑器 AI 内联续写（Ghost Text）——4 个 IPC 命令的后端实现。
//!
//! 设计要点：
//! - **模型调用复用 LLM seam**（[`crate::core::r#loop::llm_seam`]）：按 `protocol` 选
//!   OpenAI 兼容 / Anthropic 适配器，`complete()` 单次尝试——内联建议按 PRD 要求
//!   **不自动重试**，超时/取消即时失败，保证 Ghost Text 的即时反馈体验。
//! - **请求注册表**：同编辑器（editor_id）的新请求顶掉旧请求（旧 token 立即取消），
//!   请求结束/超时/取消后只清理自己那条登记，避免误删后继请求。
//! - **输出处理器**（纯函数，便于单测）：去前言/尾部客套、代码围栏整体丢弃、
//!   光标前后重叠去重、列表/引用结构前缀归属编辑器、按句边界截断。
//! - **遥测**：后端自记请求链路计数（completed/empty/rejected/timeout/errors 与
//!   p50/p90 延迟、token 均值），前端埋点经 `markdown_completion_event` 补充
//!   shown/accepted/rejected/expired；api key 等敏感信息绝不落日志。
//! - 错误约定对齐 [`crate::commands::git_ai`]：`Err("CATEGORY|可读消息")`，
//!   CATEGORY ∈ INVALID | LLM_NOT_CONFIGURED | TIMEOUT | CANCELLED | LLM_CALL | INTERNAL。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::State;
use tokio_util::sync::CancellationToken;

use crate::core::r#loop::{
    AnthropicAdapter, CompletionRequest, FinishReason, LlmAdapter, LlmError, LlmMessage, LlmRole,
    OpenAiAdapter, TokenUsage,
};
use crate::{AppState, ModelRole};

/// 单次生成超时（内联建议讲究即时反馈，给短超时；超时/取消均不重试）
const LLM_TIMEOUT_SECS: u64 = 12;
/// 生成温度（续写任务兼顾稳定与自然，取偏保守值）
const TEMPERATURE: f32 = 0.4;
/// 光标前上下文字符上限（防御异常超长文档）
const MAX_PREFIX_CHARS: usize = 20_000;
/// 光标后上下文字符上限
const MAX_SUFFIX_CHARS: usize = 8_000;
/// prefix 重叠去重的搜索上限（字符）
const MAX_PREFIX_OVERLAP: usize = 300;
/// suffix 重叠去重的搜索上限（字符）
const MAX_SUFFIX_OVERLAP: usize = 200;
/// 延迟样本环形容量（p50/p90 分位数据源）
const LATENCY_RING_CAPACITY: usize = 200;
/// 多候选分隔行（单候选时模型不输出该行）
const CANDIDATE_SEPARATOR: &str = "<MDGO_SEP>";

/// System prompt（技术方案 §6.2）：续写规则全集。
const SYSTEM_PROMPT: &str = r#"你是 Markdown 文档写作续写助手。你的任务是根据用户当前文档上下文，生成光标位置之后最自然的一小段续写文本。

规则：
1. 只输出可以直接插入文档的正文，不要解释，不要使用"以下是建议"等前言。
2. 不重复光标前已经存在的文本。
3. 如果光标后还有内容，必须与后文自然衔接，不得重复后文。
4. 保持文档当前使用的语言、术语、人称和表达风格。
5. 保持当前 Markdown 结构。当前为列表时继续列表语义；当前为引用时保持引用语义。
6. 不要擅自新增标题、章节或总结。
7. 不要编造数据、事实、出处或具体结论；上下文不足时返回空内容。
8. 不生成代码、代码块或编程内容。
9. 建议保持简短，优先续写当前句子或段落。
10. 不要重复已有的列表符号（-、*、数字编号）和引用符号（>），这些由编辑器负责添加。

"#;

// ─── IPC DTO（camelCase JSON） ───

/// 内联补全请求（前端 → 后端）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownCompletionRequest {
    pub request_id: String,
    pub editor_id: String,
    pub document_id: String,
    pub document_version: u32,
    pub cursor_offset: u32,
    pub language: String,
    pub block_type: String,
    pub heading_path: Vec<String>,
    pub prefix: String,
    pub suffix: String,
    #[serde(default)]
    pub local_block: Option<String>,
    #[serde(default)]
    pub style_preference: Option<String>,
    #[serde(default)]
    pub max_suggestion_length: Option<String>,
    #[serde(default)]
    pub candidate_count: Option<u32>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
}

/// 内联补全响应（后端 → 前端）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownCompletionResponse {
    pub request_id: String,
    pub document_id: String,
    pub document_version: u32,
    /// 首选建议（= candidates[0]，无候选时为空串，前端按"无建议"处理）
    pub text: String,
    /// 已清洗的候选（0..=3 条）
    pub candidates: Vec<String>,
    pub finish_reason: Option<String>,
    pub usage: Option<CompletionUsage>,
}

/// token 用量（与 `TokenUsage` 主字段对齐的传输视图）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// 前端埋点上报事件（更新内存遥测；带 dirPath 时同时入库供知识库大屏统计）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionEventDto {
    pub request_id: Option<String>,
    /// suggestion_shown | suggestion_accepted | suggestion_rejected |
    /// suggestion_expired | suggestion_error
    pub kind: String,
    /// 埋点来源（markdown | mindmap | outline；缺省按 markdown 兼容旧调用）
    #[serde(default)]
    pub surface: Option<String>,
    /// 补全模式（node_text | child_nodes；Markdown 内联建议留空）
    #[serde(default)]
    pub mode: Option<String>,
    pub latency_ms: Option<u64>,
    pub text_length: Option<u32>,
    pub accepted_length: Option<u32>,
    /// full | partial（accepted 按此分流）
    pub full_or_partial: Option<String>,
    pub reason: Option<String>,
    pub error_category: Option<String>,
    /// 知识库目录（有则落库；仅元数据，不含正文）
    #[serde(default)]
    pub dir_path: Option<String>,
    /// 本地日期 `YYYY-MM-DD`（前端按本地日历计算，供日维度聚合）
    #[serde(default)]
    pub date: Option<String>,
}

/// 按 surface 分桶的埋点计数（shown/accepted/rejected/expired/errors）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct SurfaceCounters {
    pub shown: u64,
    pub accepted_full: u64,
    pub accepted_partial: u64,
    pub rejected: u64,
    pub expired: u64,
    pub errors: u64,
}

/// 遥测快照（dashboard 展示用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionStatsSnapshot {
    pub requested: u64,
    pub completed: u64,
    pub empty: u64,
    pub cancelled_by_new: u64,
    pub cancelled_by_client: u64,
    pub timeout: u64,
    pub errors: u64,
    pub shown: u64,
    pub accepted_full: u64,
    pub accepted_partial: u64,
    pub rejected_by_user: u64,
    pub expired: u64,
    pub p50_latency_ms: u64,
    pub p90_latency_ms: u64,
    pub avg_input_tokens: u64,
    pub avg_output_tokens: u64,
    /// 按 surface 分桶的埋点计数（追加字段；旧字段语义不变）
    #[serde(default)]
    pub by_surface: HashMap<String, SurfaceCounters>,
}

// ─── 遥测 ───

/// 内联建议遥测计数（后端自记 + 前端埋点合并，单 Mutex 持有）。
#[derive(Debug, Default)]
struct CompletionTelemetry {
    requested: u64,
    completed: u64,
    empty: u64,
    cancelled_by_new: u64,
    cancelled_by_client: u64,
    timeout: u64,
    errors: u64,
    shown: u64,
    accepted_full: u64,
    accepted_partial: u64,
    rejected_by_user: u64,
    expired: u64,
    /// 输出被清洗规则整体过滤的次数（OUTPUT_REJECTED 语义；快照契约未包含该维度）
    rejected: u64,
    /// 延迟样本（环形：满则淘汰最旧）
    latencies: VecDeque<u64>,
    /// 累计输入/输出 token（仅 usage 存在时计入）
    total_input_tokens: u64,
    total_output_tokens: u64,
    /// 有 usage 的完成次数（均值分母）
    usage_samples: u64,
    /// 按 surface 分桶的埋点计数（markdown/mindmap/outline…；旧字段仍只统计 markdown）
    by_surface: HashMap<String, SurfaceCounters>,
}

/// 最近秩分位数（nearest-rank）：升序样本取第 ceil(p%·n) 位（1-based）。
fn percentile(sorted: &[u64], p: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len() * p + 99) / 100;
    sorted[rank.max(1) - 1]
}

// ─── 在途请求注册表 + 遥测状态 ───

/// 内联补全共享状态：在途请求注册表（取消路由）+ 遥测计数。
#[derive(Default)]
pub struct InlineCompletionState {
    /// request_id → 取消令牌（在途请求；结束/超时/取消后摘除）
    requests: Mutex<HashMap<String, CancellationToken>>,
    /// editor_id → 当前在途 request_id（同编辑器新请求顶掉旧请求）
    by_editor: Mutex<HashMap<String, String>>,
    /// 遥测计数（后端自记 + 前端埋点）
    telemetry: Mutex<CompletionTelemetry>,
}

impl InlineCompletionState {
    /// 登记新请求（步骤 1 校验通过后调用）：同编辑器的旧请求立即取消并计入
    /// `cancelled_by_new`；返回新请求的取消令牌。
    pub fn register(&self, request_id: &str, editor_id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        let mut superseded = false;
        {
            let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            let mut by_editor = self.by_editor.lock().unwrap_or_else(|e| e.into_inner());
            // 同编辑器已有旧请求：cancel 旧 token、移除旧登记
            if let Some(old_id) = by_editor.insert(editor_id.to_string(), request_id.to_string()) {
                if old_id != request_id {
                    if let Some(old_token) = requests.remove(&old_id) {
                        old_token.cancel();
                        superseded = true;
                    }
                }
            }
            requests.insert(request_id.to_string(), token.clone());
        }
        let mut t = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        t.requested += 1;
        if superseded {
            t.cancelled_by_new += 1;
        }
        token
    }

    /// 请求收尾：清理注册表（只清自己那条——同编辑器可能已被新请求顶替）。
    pub fn finish(&self, request_id: &str, editor_id: &str) {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        let mut by_editor = self.by_editor.lock().unwrap_or_else(|e| e.into_inner());
        // 仅当 by_editor 仍指向自己时才移除，避免误删新请求的登记
        if by_editor.get(editor_id).map(|id| id == request_id).unwrap_or(false) {
            by_editor.remove(editor_id);
        }
    }

    /// 客户端显式取消：取消令牌并摘除登记（返回是否命中在途请求；幂等）。
    pub fn cancel(&self, request_id: &str) -> bool {
        let token = self
            .requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        let hit = match token {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        };
        if hit {
            self.by_editor
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|_, id| id != request_id);
            self.telemetry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancelled_by_client += 1;
        }
        hit
    }

    /// 生成成功（无论是否产出可用候选）：记延迟样本与 usage 累计。
    pub fn record_completed(&self, latency_ms: u64, usage: Option<&TokenUsage>) {
        let mut t = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        t.completed += 1;
        if t.latencies.len() >= LATENCY_RING_CAPACITY {
            t.latencies.pop_front();
        }
        t.latencies.push_back(latency_ms);
        if let Some(u) = usage {
            t.usage_samples += 1;
            t.total_input_tokens += u.prompt_tokens as u64;
            t.total_output_tokens += u.completion_tokens as u64;
        }
    }

    /// 模型输出为空（前端按"无建议"展示）。
    pub fn record_empty(&self) {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner()).empty += 1;
    }

    /// 有输出但全部被清洗规则过滤（OUTPUT_REJECTED 语义）。
    pub fn record_rejected(&self) {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner()).rejected += 1;
    }

    /// 生成超时。
    pub fn record_timeout(&self) {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner()).timeout += 1;
    }

    /// 生成失败（非超时/取消：未配置、LLM 调用、内部错误）。
    pub fn record_error(&self) {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner()).errors += 1;
    }

    /// 前端埋点计数（旧调用：等价于 surface = markdown）。
    ///
    /// 保留该入口是为了 `markdown_completion_event` 等既有调用零改动；内部委托到
    /// [`Self::record_event_with_surface`]，因此 markdown 的旧计数语义完全不变。
    pub fn record_event(&self, event: &CompletionEventDto) {
        self.record_event_with_surface(event);
    }

    /// 前端埋点计数（按 `event.surface` 分桶；accepted 按 full_or_partial 分流）。
    ///
    /// 兼容语义：**顶层旧字段只累计 surface = markdown 的事件**（缺省即 markdown），
    /// 因此思维导图/大纲的埋点不会污染设置页既有的 Markdown 统计；非 markdown 事件
    /// 只进入 `by_surface` 桶。
    pub fn record_event_with_surface(&self, event: &CompletionEventDto) {
        let surface = event
            .surface
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("markdown")
            .to_ascii_lowercase();
        let is_markdown = surface == "markdown";
        let mut t = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());

        // 1) 旧字段：仅 markdown（suggestion_error 仍不计入顶层 errors，保持旧语义）
        if is_markdown {
            match event.kind.as_str() {
                "suggestion_shown" => t.shown += 1,
                "suggestion_accepted" => {
                    if event.full_or_partial.as_deref() == Some("partial") {
                        t.accepted_partial += 1;
                    } else {
                        t.accepted_full += 1;
                    }
                }
                "suggestion_rejected" => t.rejected_by_user += 1,
                "suggestion_expired" => t.expired += 1,
                // suggestion_error 等其余埋点：错误链路计数（errors/timeout/cancelled_*）
                // 已由后端生成流程自记，这里不再重复
                _ => {}
            }
        }

        // 2) surface 桶：包含 errors（前端上报的 suggestion_error 计入该 surface）
        let counters = t.by_surface.entry(surface).or_default();
        match event.kind.as_str() {
            "suggestion_shown" => counters.shown += 1,
            "suggestion_accepted" => {
                if event.full_or_partial.as_deref() == Some("partial") {
                    counters.accepted_partial += 1;
                } else {
                    counters.accepted_full += 1;
                }
            }
            "suggestion_rejected" => counters.rejected += 1,
            "suggestion_expired" => counters.expired += 1,
            "suggestion_error" => counters.errors += 1,
            _ => {}
        }
    }

    /// 生成遥测快照（p50/p90 延迟 + token 均值）。
    pub fn snapshot(&self) -> CompletionStatsSnapshot {
        let t = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        let mut sorted: Vec<u64> = t.latencies.iter().copied().collect();
        sorted.sort_unstable();
        let avg_input_tokens = if t.usage_samples == 0 {
            0
        } else {
            t.total_input_tokens / t.usage_samples
        };
        let avg_output_tokens = if t.usage_samples == 0 {
            0
        } else {
            t.total_output_tokens / t.usage_samples
        };
        CompletionStatsSnapshot {
            requested: t.requested,
            completed: t.completed,
            empty: t.empty,
            cancelled_by_new: t.cancelled_by_new,
            cancelled_by_client: t.cancelled_by_client,
            timeout: t.timeout,
            errors: t.errors,
            shown: t.shown,
            accepted_full: t.accepted_full,
            accepted_partial: t.accepted_partial,
            rejected_by_user: t.rejected_by_user,
            expired: t.expired,
            p50_latency_ms: percentile(&sorted, 50),
            p90_latency_ms: percentile(&sorted, 90),
            avg_input_tokens,
            avg_output_tokens,
            by_surface: t.by_surface.clone(),
        }
    }
}

// ─── Prompt 构建（纯函数） ───

/// System prompt：规则全集 + 多候选分隔约定（单候选不追加）。
fn build_system_prompt(candidate_count: u32) -> String {
    let mut prompt = SYSTEM_PROMPT.to_string();
    if candidate_count > 1 {
        prompt.push_str(&format!(
            "本次需要 {} 个不同的续写候选，请用单独一行 {} 分隔每个候选（单候选时不要输出该分隔行）。\n",
            candidate_count, CANDIDATE_SEPARATOR
        ));
    }
    prompt
}

/// block_type → 中文标签（用户提示词"当前区域"；未知取值保留原值）。
fn block_type_label(block_type: &str) -> String {
    let key = block_type.trim().to_ascii_lowercase();
    match key.as_str() {
        "list" | "list_item" | "ul" | "ol" | "bullet" => "列表".to_string(),
        "blockquote" | "quote" | "block_quote" => "引用块".to_string(),
        "heading" | "header" | "title" => "标题".to_string(),
        "table" => "表格".to_string(),
        "" => "普通段落".to_string(),
        _ => block_type.trim().to_string(),
    }
}

/// 写作风格标签（缺省/未知 → 跟随文档）。
fn style_label(style_preference: Option<&str>) -> &'static str {
    match style_preference.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("简洁") | Some("concise") | Some("brief") => "简洁",
        Some("正式") | Some("formal") => "正式",
        Some("自然") | Some("natural") => "自然",
        _ => "跟随文档",
    }
}

/// User prompt：文档上下文（当前块/光标前后内容）+ 生成约束。
fn build_user_prompt(request: &MarkdownCompletionRequest, length_label: &str) -> String {
    let heading_path = if request.heading_path.is_empty() {
        "无".to_string()
    } else {
        request.heading_path.join(" > ")
    };
    let mut prompt = format!(
        "文档语言：{}\n当前区域：{}\n当前章节：{}\n建议长度：{}\n写作风格：{}\n\n",
        request.language,
        block_type_label(&request.block_type),
        heading_path,
        length_label,
        style_label(request.style_preference.as_deref()),
    );
    // 当块（local_block）附在光标前内容之前，便于模型聚焦当前结构
    if let Some(block) = request.local_block.as_deref().filter(|s| !s.trim().is_empty()) {
        prompt.push_str(&format!("当前块：\n{}\n\n", block));
    }
    prompt.push_str(&format!(
        "光标前内容：\n{}\n\n光标后内容：\n{}\n\n请只生成光标处应插入的续写文本。",
        request.prefix, request.suffix
    ));
    prompt
}

// ─── 长度映射 ───

/// 建议长度档（max_suggestion_length 兼容 short|medium|long 与 短|中|长）。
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

    /// 输出字符上限（120/320/700）。
    fn char_limit(self) -> usize {
        match self {
            SuggestionLength::Short => 120,
            SuggestionLength::Medium => 320,
            SuggestionLength::Long => 700,
        }
    }

    /// 用户提示词中的中文标签。
    fn label(self) -> &'static str {
        match self {
            SuggestionLength::Short => "短",
            SuggestionLength::Medium => "中",
            SuggestionLength::Long => "长",
        }
    }
}

/// 解析输出预算（纯函数）：(长度档, 输出 token 上限, 输出字符上限)。
/// `max_output_tokens` 显式指定时优先于长度档映射。
fn resolve_budget(request: &MarkdownCompletionRequest) -> (SuggestionLength, u32, usize) {
    let length = SuggestionLength::parse(request.max_suggestion_length.as_deref());
    let max_tokens = request.max_output_tokens.unwrap_or(length.max_tokens());
    (length, max_tokens, length.char_limit())
}

/// 候选数 clamp 到 1..=3（缺省 1）。
fn clamp_candidate_count(value: Option<u32>) -> u32 {
    value.unwrap_or(1).clamp(1, 3)
}

// ─── 输出处理器（纯函数，技术方案 §7） ───

/// 前言剥离正则（大小写不敏感）：“好的，”“以下是建议：”“Sure,” 等开场白。
fn preamble_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(好的[，,、。：:]?\s*|嗯[，,]?\s*|以下是[^\n]{0,30}[：:]?\s*|这是[^\n]{0,30}[：:]?\s*|建议[：:]?\s*|Sure[,，]?\s*|Here(?:'s| is)[^\n]{0,40}[:：]?\s*|Okay[,，]?\s*|当然[，,]?\s*)",
        )
        .expect("前言正则合法")
    })
}

/// 尾部客套剥离正则：“希望…帮助/有用/满意…！”“如有…，…。”“Let me know…”等。
fn politeness_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(希望[^\n]{0,25}(帮助|有用|满意)[^\n]{0,12}[。！!~]?\s*|如有[^\n]{0,20}[，,][^\n]{0,20}[。！!]?\s*|Let me know[^\n]*\.?\s*|I hope[^\n]*\.?\s*)$",
        )
        .expect("客套正则合法")
    })
}

/// 列表项标记剥离正则（`- ` `* ` `+ ` `1. ` `1) ` 等；结构前缀归编辑器所有）。
fn list_marker_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"^\s*([-*+]|\d+[.)])\s+").expect("列表标记正则合法")
    })
}

/// 引用标记剥离正则（`> ` `>> ` 等）。
fn blockquote_marker_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^\s*>+\s?").expect("引用标记正则合法"))
}

/// 剥离开场前言（“好的，”“以下是续写：”“Sure,” 等）。
fn strip_preamble(text: &str) -> String {
    preamble_re().replace(text, "").into_owned()
}

/// 剥离尾部客套话（“希望对你有帮助。”“如有疑问请联系我们。”等）。
fn strip_trailing_politeness(text: &str) -> String {
    politeness_re().replace(text, "").into_owned()
}

/// prefix 重叠去重：取 prefix 尾部与候选开头的最长精确重叠（搜索上限
/// `MAX_PREFIX_OVERLAP` 字符）并剥掉候选头部（光标前已有的文字不得重复出现）。
fn strip_prefix_overlap(prefix: &str, candidate: &str) -> String {
    let p: Vec<char> = prefix.chars().collect();
    let c: Vec<char> = candidate.chars().collect();
    let max = MAX_PREFIX_OVERLAP.min(p.len()).min(c.len());
    for k in (1..=max).rev() {
        if &p[p.len() - k..] == &c[..k] {
            return c[k..].iter().collect();
        }
    }
    candidate.to_string()
}

/// suffix 重叠去重：候选结尾与 suffix 开头的最长精确重叠（搜索上限
/// `MAX_SUFFIX_OVERLAP` 字符）并剥掉候选尾部（不得与后文重复）。
fn strip_suffix_overlap(candidate: &str, suffix: &str) -> String {
    let c: Vec<char> = candidate.chars().collect();
    let s: Vec<char> = suffix.chars().collect();
    let max = MAX_SUFFIX_OVERLAP.min(c.len()).min(s.len());
    for k in (1..=max).rev() {
        if &c[c.len() - k..] == &s[..k] {
            return c[..c.len() - k].iter().collect();
        }
    }
    candidate.to_string()
}

/// block_type 归一判断：列表区域（结构前缀剥离用）。
fn is_list_block(block_type: &str) -> bool {
    matches!(
        block_type.trim().to_ascii_lowercase().as_str(),
        "list" | "list_item" | "ul" | "ol" | "bullet"
    )
}

/// block_type 归一判断：引用块区域（结构前缀剥离用）。
fn is_blockquote_block(block_type: &str) -> bool {
    matches!(
        block_type.trim().to_ascii_lowercase().as_str(),
        "blockquote" | "quote" | "block_quote"
    )
}

/// 结构前缀归属：列表/引用的符号由编辑器负责添加，候选自带的首个标记剥掉。
fn strip_structure_marker(text: &str, block_type: &str) -> String {
    if is_list_block(block_type) {
        list_marker_re().replace(text, "").into_owned()
    } else if is_blockquote_block(block_type) {
        blockquote_marker_re().replace(text, "").into_owned()
    } else {
        text.to_string()
    }
}

/// 长度截断：超上限时按句边界（。！？!?. 与换行）截到最后一个边界，无边界则硬截。
/// 返回值可能带尾部边界符/换行，由调用方统一 trim。
fn truncate_at_sentence(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let mut cut = None;
    for (i, ch) in chars[..limit].iter().enumerate() {
        if matches!(ch, '。' | '！' | '？' | '!' | '?' | '.' | '\n') {
            cut = Some(i + 1);
        }
    }
    match cut {
        Some(n) => chars[..n].iter().collect(),
        None => chars[..limit].iter().collect(),
    }
}

/// 单候选清洗（纯函数）。返回 `None` 表示该候选被丢弃（空内容或含代码围栏）。
fn clean_candidate(
    raw: &str,
    prefix: &str,
    suffix: &str,
    block_type: &str,
    char_limit: usize,
) -> Option<String> {
    // a. 去首尾空白
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    // b. 去前言（“好的，”“以下是建议：”“Sure,” 等）
    let text = strip_preamble(text);
    // c. 去尾部客套（“希望…有用。”“如有疑问…！”等）
    let text = strip_trailing_politeness(&text);
    // d. 含代码围栏 → 整个候选丢弃（不生成代码、代码块）
    if text.contains("```") || text.contains("~~~") {
        return None;
    }
    // e./f. 与光标前后文的精确重叠去重
    let text = strip_prefix_overlap(prefix, &text);
    let text = strip_suffix_overlap(&text, suffix);
    // g. 结构前缀归属（列表/引用符号由编辑器添加）
    let text = strip_structure_marker(&text, block_type);
    // h. 超长按句边界截断
    let text = truncate_at_sentence(&text, char_limit);
    // i. 再 trim；仍空则丢弃
    let text = text.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 按分隔行 `<MDGO_SEP>` 切分多候选（单候选时整体返回一段）。
fn split_candidates(raw: &str) -> Vec<String> {
    let mut segments: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in raw.lines() {
        // 精确行匹配（容忍 CRLF 的 \r）；行内出现的分隔文本不切分
        if line.trim_end_matches('\r') == CANDIDATE_SEPARATOR {
            segments.push(current.join("\n"));
            current.clear();
        } else {
            current.push(line);
        }
    }
    segments.push(current.join("\n"));
    segments
}

/// 候选切分 + 清洗 + 截断（纯函数）：逐段清洗、去空段、clamp 到 candidate_count。
fn process_candidates(
    raw: &str,
    prefix: &str,
    suffix: &str,
    block_type: &str,
    char_limit: usize,
    candidate_count: u32,
) -> Vec<String> {
    split_candidates(raw)
        .iter()
        .filter_map(|segment| clean_candidate(segment, prefix, suffix, block_type, char_limit))
        .take(candidate_count as usize)
        .collect()
}

/// finish_reason → 前端可见字符串。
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

// ─── Tauri 命令 ───

/// 生成内联续写候选（主流程；单次调用、不自动重试）。
#[tauri::command]
pub async fn complete_markdown_inline(
    state: State<'_, AppState>,
    request: MarkdownCompletionRequest,
) -> Result<MarkdownCompletionResponse, String> {
    let started = Instant::now();

    // ── 1. 参数校验 ──
    let request_id = request.request_id.trim().to_string();
    let editor_id = request.editor_id.trim().to_string();
    if request_id.is_empty() {
        return Err("INVALID|request_id 不能为空".into());
    }
    if editor_id.is_empty() {
        return Err("INVALID|editor_id 不能为空".into());
    }
    if request.document_id.trim().is_empty() {
        return Err("INVALID|document_id 不能为空".into());
    }
    if request.prefix.chars().count() > MAX_PREFIX_CHARS
        || request.suffix.chars().count() > MAX_SUFFIX_CHARS
    {
        return Err("INVALID|上下文超限".into());
    }
    let candidate_count = clamp_candidate_count(request.candidate_count);

    // ── 2. 注册在途请求（同编辑器新请求顶掉旧请求）──
    let token = state.inline_completion.register(&request_id, &editor_id);

    // ── 3..9. 生成与输出处理（退出前统一清理注册表，只清自己那条）──
    let result = run_completion(&state, &request, candidate_count, &token, started).await;
    state.inline_completion.finish(&request_id, &editor_id);
    result
}

/// 生成主流程（注册表清理由调用方负责）。
async fn run_completion(
    state: &AppState,
    request: &MarkdownCompletionRequest,
    candidate_count: u32,
    token: &CancellationToken,
    started: Instant,
) -> Result<MarkdownCompletionResponse, String> {
    // ── 3. 读配置（模式照抄 git_ai.rs）──
    let cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if cfg.endpoint.trim().is_empty() || cfg.model.trim().is_empty() {
        state.inline_completion.record_error();
        return Err("LLM_NOT_CONFIGURED|未配置 LLM 模型".into());
    }

    // ── 4. 输出预算 + 按 protocol 构造适配器 ──
    let (length, max_tokens, char_limit) = resolve_budget(request);
    let model = cfg.model_for_role(ModelRole::Main).to_string();
    let adapter: Arc<dyn LlmAdapter> = if cfg.protocol.trim() == "anthropic" {
        // base_url 直接传 endpoint（AnthropicStreamClient 内部归一：去尾部 / 再拼 /v1/messages）
        Arc::new(AnthropicAdapter::new(
            cfg.endpoint.clone(),
            cfg.api_key.clone(),
            model,
            max_tokens,
            None,
        ))
    } else {
        Arc::new(
            OpenAiAdapter::new(
                cfg.endpoint.clone(),
                model,
                cfg.api_key.clone(),
                cfg.reasoning_effort.clone(),
            )
            .with_timeout(Duration::from_secs(LLM_TIMEOUT_SECS)),
        )
    };

    // ── 5. Prompt 构建 ──
    let system_prompt = build_system_prompt(candidate_count);
    let user_prompt = build_user_prompt(request, length.label());

    // ── 6/7. 单次生成（超时/取消即时失败，不自动重试）──
    let mut completion = CompletionRequest::new(vec![
        LlmMessage::text(LlmRole::System, system_prompt),
        LlmMessage::text(LlmRole::User, user_prompt),
    ]);
    completion.max_tokens = Some(max_tokens);
    completion.temperature = Some(TEMPERATURE);
    // stream 保持 false：内联建议一次性返回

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

    // ── 8/9. 输出清洗 + 候选切分（纯函数；全无效 = “无建议”，不是错误）──
    let raw = response.content;
    let candidates = process_candidates(
        &raw,
        &request.prefix,
        &request.suffix,
        &request.block_type,
        char_limit,
        candidate_count,
    );

    // ── 10. 遥测：成功的调用记 completed + 延迟样本 + usage 累计 ──
    let latency_ms = started.elapsed().as_millis() as u64;
    state
        .inline_completion
        .record_completed(latency_ms, response.usage.as_ref());
    if candidates.is_empty() {
        if raw.trim().is_empty() {
            state.inline_completion.record_empty();
        } else {
            // 有输出但全部被清洗规则过滤（OUTPUT_REJECTED 语义，不返回 Err）
            state.inline_completion.record_rejected();
        }
    }

    Ok(MarkdownCompletionResponse {
        request_id: request.request_id.clone(),
        document_id: request.document_id.clone(),
        document_version: request.document_version,
        text: candidates.first().cloned().unwrap_or_default(),
        candidates,
        finish_reason: finish_reason_label(&response.finish_reason),
        usage: response.usage.map(|u| CompletionUsage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            total_tokens: u.total_tokens,
        }),
    })
}

/// 取消指定请求（前端主动取消 / 光标移动等场景；未命中视为已结束，幂等成功）。
#[tauri::command]
pub fn cancel_markdown_completion(
    state: State<'_, AppState>,
    request_id: String,
) -> Result<(), String> {
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return Err("INVALID|request_id 不能为空".into());
    }
    state.inline_completion.cancel(request_id);
    Ok(())
}

/// 前端埋点上报：更新内存遥测，并在提供 dirPath 时落库（知识库大屏数据源）。
/// 恒 Ok —— 统计失败绝不影响编辑。
#[tauri::command]
pub async fn markdown_completion_event(
    state: State<'_, AppState>,
    event: CompletionEventDto,
) -> Result<(), String> {
    // surface 缺省 markdown：既更新旧字段（仅 markdown），也写入对应 surface 桶
    state.inline_completion.record_event_with_surface(&event);

    // 入库（仅元数据）：异步阻塞任务隔离，失败只告警
    let dir_path = event.dir_path.as_deref().map(str::trim).filter(|p| !p.is_empty());
    let date = event.date.as_deref().map(str::trim).filter(|d| !d.is_empty());
    if let (Some(dir), Some(date)) = (dir_path, date) {
        let store = match state.get_inline_suggest_store(dir) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("[inline_suggest] 统计存储不可用: {}", e);
                return Ok(());
            }
        };
        let ev = crate::services::inline_suggest::InlineSuggestEvent {
            kind: event.kind.clone(),
            date: date.to_string(),
            latency_ms: event.latency_ms,
            text_length: event.text_length,
            accepted_length: event.accepted_length,
            full_or_partial: event.full_or_partial.clone(),
            reason: event.reason.clone(),
            error_category: event.error_category.clone(),
            // surface 缺省 markdown（旧调用方/旧前端兼容）；非法值由存储层归一
            surface: event
                .surface
                .clone()
                .unwrap_or_else(|| "markdown".to_string()),
            mode: event.mode.clone(),
        };
        let _ = tokio::task::spawn_blocking(move || {
            match crate::core::db::with_busy_retry(3, || store.record(std::slice::from_ref(&ev))) {
                Ok(_) => {}
                Err(e) => log::warn!("[inline_suggest] 统计入库失败: {}", e),
            }
        })
        .await;
    }
    Ok(())
}

/// 遥测快照（设置页展示用：进程内会话统计）。
#[tauri::command]
pub fn markdown_completion_stats(state: State<'_, AppState>) -> CompletionStatsSnapshot {
    state.inline_completion.snapshot()
}

/// 知识库大屏：内联建议交互统计（从 `{dir}/.mdgo/mdgo.db` 聚合，跨会话持久）。
#[tauri::command]
pub async fn inline_suggest_stats(
    state: State<'_, AppState>,
    dir_path: String,
) -> Result<crate::services::inline_suggest::InlineSuggestStats, String> {
    let store = state.get_inline_suggest_store(&dir_path)?;
    tokio::task::spawn_blocking(move || {
        crate::core::db::with_busy_retry(3, || store.stats())
    })
    .await
    .map_err(|e| format!("任务执行失败: {}", e))?
}

// ─── 单测 ───

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造最小请求 DTO（测试默认：中等长度、单候选、普通段落）。
    fn make_request() -> MarkdownCompletionRequest {
        MarkdownCompletionRequest {
            request_id: "r1".to_string(),
            editor_id: "e1".to_string(),
            document_id: "d1".to_string(),
            document_version: 1,
            cursor_offset: 0,
            language: "zh-CN".to_string(),
            block_type: "paragraph".to_string(),
            heading_path: vec![],
            prefix: String::new(),
            suffix: String::new(),
            local_block: None,
            style_preference: None,
            max_suggestion_length: None,
            candidate_count: None,
            max_output_tokens: None,
        }
    }

    // ── 前言剥离 ──

    #[test]
    fn strips_preamble_chinese_and_english() {
        assert_eq!(strip_preamble("好的，续写一段内容。"), "续写一段内容。");
        assert_eq!(strip_preamble("以下是续写：\n自然的一段。"), "自然的一段。");
        assert_eq!(strip_preamble("Sure, the next sentence."), "the next sentence.");
        assert_eq!(strip_preamble("当然，继续写。"), "继续写。");
        assert_eq!(strip_preamble("Okay, done."), "done.");
        // 无前言时保持原样
        assert_eq!(strip_preamble("直接就是正文。"), "直接就是正文。");
    }

    #[test]
    fn clean_candidate_strips_preamble_before_processing() {
        let out = clean_candidate("好的，\n这是续写正文。", "", "", "paragraph", 700);
        // “好的，”连同其后的空白被剥离，正文保留
        assert_eq!(out.as_deref(), Some("这是续写正文。"));
    }

    // ── 尾部客套剥离 ──

    #[test]
    fn strips_trailing_politeness() {
        assert_eq!(
            strip_trailing_politeness("一段正文。希望这些建议对你有帮助。"),
            "一段正文。"
        );
        assert_eq!(
            strip_trailing_politeness("一段正文。如有疑问，请随时联系我们。"),
            "一段正文。"
        );
        assert_eq!(
            strip_trailing_politeness("Body text. Let me know if you need anything."),
            "Body text. "
        );
        assert_eq!(
            strip_trailing_politeness("Body text. I hope this helps."),
            "Body text. "
        );
        // 中部出现的客套词不剥离
        assert_eq!(
            strip_trailing_politeness("希望工程继续推进。后面还有内容。"),
            "希望工程继续推进。后面还有内容。"
        );
    }

    // ── prefix / suffix 重叠去重 ──

    #[test]
    fn prefix_overlap_none_partial_and_capped() {
        // 不重叠
        assert_eq!(strip_prefix_overlap("abc", "xyz"), "xyz");
        // 部分重叠：prefix 尾“写作” == 候选头“写作” → 剥掉 2 字
        assert_eq!(strip_prefix_overlap("文档写作", "写作助手"), "助手");
        // 超上限（300）：真实重叠 350 字，只按搜索上限剥 300 字
        let common = "字".repeat(350);
        let prefix = format!("P{}", common);
        let candidate = format!("{}END", common);
        let out = strip_prefix_overlap(&prefix, &candidate);
        assert_eq!(out, format!("{}END", "字".repeat(50)));
    }

    #[test]
    fn suffix_overlap_none_partial_and_capped() {
        // 不重叠
        assert_eq!(strip_suffix_overlap("xyz", "abc"), "xyz");
        // 部分重叠：候选尾“内容” == suffix 头“内容” → 剥掉 2 字
        assert_eq!(strip_suffix_overlap("续写内容", "内容之后"), "续写");
        // 超上限（200）：真实重叠 250 字，只按搜索上限剥 200 字
        let common = "字".repeat(250);
        let candidate = format!("END{}", common);
        let suffix = format!("{}S", common);
        let out = strip_suffix_overlap(&candidate, &suffix);
        assert_eq!(out, format!("END{}", "字".repeat(50)));
    }

    // ── 代码围栏丢弃 ──

    #[test]
    fn drops_code_fence_candidates() {
        assert_eq!(clean_candidate("```rust\nfn main() {}\n```", "", "", "paragraph", 700), None);
        assert_eq!(clean_candidate("~~~\ncode here\n~~~", "", "", "paragraph", 700), None);
        // 一段正常 + 一段围栏：只保留正常段
        let out = process_candidates(
            "正常候选\n<MDGO_SEP>\n```js\nx\n```",
            "",
            "",
            "paragraph",
            700,
            3,
        );
        assert_eq!(out, vec!["正常候选"]);
    }

    // ── 列表/引用前缀剥离 ──

    #[test]
    fn strips_list_and_blockquote_markers() {
        // 列表区域：首个列表标记剥掉（符号由编辑器负责添加）
        assert_eq!(
            clean_candidate("- 一项内容", "", "", "list", 700).as_deref(),
            Some("一项内容")
        );
        assert_eq!(
            clean_candidate("3. 第三项", "", "", "list", 700).as_deref(),
            Some("第三项")
        );
        // 引用块区域：引用符号剥掉
        assert_eq!(
            clean_candidate("> 引用续写", "", "", "blockquote", 700).as_deref(),
            Some("引用续写")
        );
        assert_eq!(
            clean_candidate(">> 双层引用", "", "", "blockquote", 700).as_deref(),
            Some("双层引用")
        );
        // 其他区域不动
        assert_eq!(
            clean_candidate("- 列表项", "", "", "paragraph", 700).as_deref(),
            Some("- 列表项")
        );
        assert_eq!(
            clean_candidate("> 引用", "", "", "paragraph", 700).as_deref(),
            Some("> 引用")
        );
    }

    // ── 句边界截断 ───

    #[test]
    fn truncates_at_sentence_boundaries() {
        // 中文句号
        assert_eq!(truncate_at_sentence("这是第一句。这是第二句。", 10), "这是第一句。");
        // 英文句点
        assert_eq!(
            truncate_at_sentence("Hello world. Next sentence here.", 20),
            "Hello world."
        );
        // 感叹号/问号
        assert_eq!(truncate_at_sentence("Wow! Amazing! Really", 8), "Wow!");
        assert_eq!(truncate_at_sentence("真的吗？后面还有。", 6), "真的吗？");
        // 换行也是句边界（调用方随后 trim）
        assert_eq!(truncate_at_sentence("第一段文字\n第二段文字", 8), "第一段文字\n");
        // 无句边界 → 硬截
        assert_eq!(truncate_at_sentence("无句边界的很长文本内容", 5), "无句边界的");
        // 未超限不动
        assert_eq!(truncate_at_sentence("短文本。", 100), "短文本。");
    }

    // ── 候选切分 + candidate_count 截断 ──

    #[test]
    fn splits_candidates_and_clamps_count() {
        let raw = "第一个候选\n<MDGO_SEP>\n第二个候选\n<MDGO_SEP>\n第三个候选";
        let out = process_candidates(raw, "", "", "paragraph", 700, 2);
        assert_eq!(out, vec!["第一个候选", "第二个候选"]);
        // 候选不足时不补空
        let out = process_candidates(raw, "", "", "paragraph", 700, 3);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn single_candidate_without_separator_stays_whole() {
        let out = process_candidates("只有一个候选", "", "", "paragraph", 700, 3);
        assert_eq!(out, vec!["只有一个候选"]);
        assert!(!out[0].contains(CANDIDATE_SEPARATOR));
        // 分隔文本出现在行内（非独立行）不切分
        let out = process_candidates("提及 <MDGO_SEP> 但不切分", "", "", "paragraph", 700, 3);
        assert_eq!(out.len(), 1);
        assert!(out[0].contains(CANDIDATE_SEPARATOR));
    }

    #[test]
    fn clamps_candidate_count_range() {
        assert_eq!(clamp_candidate_count(None), 1);
        assert_eq!(clamp_candidate_count(Some(0)), 1);
        assert_eq!(clamp_candidate_count(Some(2)), 2);
        assert_eq!(clamp_candidate_count(Some(10)), 3);
    }

    // ── 长度映射 ──

    #[test]
    fn maps_suggestion_length_to_budgets() {
        assert_eq!(SuggestionLength::parse(Some("短")).max_tokens(), 96);
        assert_eq!(SuggestionLength::parse(Some("short")).char_limit(), 120);
        assert_eq!(SuggestionLength::parse(Some("中")).max_tokens(), 256);
        assert_eq!(SuggestionLength::parse(Some("medium")).char_limit(), 320);
        assert_eq!(SuggestionLength::parse(Some("长")).max_tokens(), 512);
        assert_eq!(SuggestionLength::parse(Some("long")).char_limit(), 700);
        // 未知/缺省按「中」
        assert_eq!(SuggestionLength::parse(None), SuggestionLength::Medium);
        assert_eq!(SuggestionLength::parse(Some("未知")), SuggestionLength::Medium);
    }

    #[test]
    fn budget_prefers_max_output_tokens() {
        // 缺省 → 长度档映射（中：256/320）
        let request = make_request();
        let (_, tokens, chars) = resolve_budget(&request);
        assert_eq!((tokens, chars), (256, 320));
        // 长度档映射（长：512/700）
        let mut request = make_request();
        request.max_suggestion_length = Some("长".to_string());
        let (_, tokens, chars) = resolve_budget(&request);
        assert_eq!((tokens, chars), (512, 700));
        // max_output_tokens 显式指定优先（字符上限仍随长度档）
        let mut request = make_request();
        request.max_output_tokens = Some(64);
        let (_, tokens, chars) = resolve_budget(&request);
        assert_eq!((tokens, chars), (64, 320));
    }

    // ── Prompt 构建 ──

    #[test]
    fn builds_prompts_with_context_and_candidates() {
        let mut request = make_request();
        request.block_type = "list".to_string();
        request.heading_path = vec!["第一章".to_string(), "小节".to_string()];
        request.prefix = "光标前".to_string();
        request.suffix = "光标后".to_string();
        request.local_block = Some("- 当前列表项".to_string());

        let system = build_system_prompt(2);
        assert!(system.contains("Markdown 文档写作续写助手"));
        assert!(system.contains(&format!("单独一行 {} 分隔", CANDIDATE_SEPARATOR)));
        // 单候选不追加分隔约定
        let system_single = build_system_prompt(1);
        assert!(!system_single.contains(CANDIDATE_SEPARATOR));

        let user = build_user_prompt(&request, "短");
        assert!(user.contains("当前区域：列表"));
        assert!(user.contains("当前章节：第一章 > 小节"));
        assert!(user.contains("建议长度：短"));
        assert!(user.contains("写作风格：跟随文档"));
        assert!(user.contains("当前块：\n- 当前列表项"));
        assert!(user.contains("光标前内容：\n光标前"));
        assert!(user.contains("光标后内容：\n光标后"));
    }

    // ── 遥测：p50/p90 与事件计数 ──

    #[test]
    fn telemetry_latency_percentiles_and_token_averages() {
        let state = InlineCompletionState::default();
        let usage = TokenUsage {
            prompt_tokens: 100,
            completion_tokens: 10,
            ..TokenUsage::default()
        };
        // 100 个样本（1..=100）：p50=50、p90=90；其中 10 个带 usage
        for i in 1..=100u64 {
            let usage_ref = if i <= 10 { Some(&usage) } else { None };
            state.record_completed(i, usage_ref);
        }
        let snap = state.snapshot();
        assert_eq!(snap.completed, 100);
        assert_eq!(snap.p50_latency_ms, 50);
        assert_eq!(snap.p90_latency_ms, 90);
        assert_eq!(snap.avg_input_tokens, 100);
        assert_eq!(snap.avg_output_tokens, 10);

        // 环形容量 200：继续推入样本后只保留最近 200 个
        for i in 101..=250u64 {
            state.record_completed(i, None);
        }
        let snap = state.snapshot();
        assert_eq!(snap.completed, 250);
        {
            let t = state.telemetry.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(t.latencies.len(), LATENCY_RING_CAPACITY);
        }
        // 最近 200 个样本 = 51..=250：p50 = 第 100 位 = 150
        assert_eq!(snap.p50_latency_ms, 150);

        // 空状态：分位数与均值均为 0
        let empty = InlineCompletionState::default().snapshot();
        assert_eq!(empty.p50_latency_ms, 0);
        assert_eq!(empty.avg_input_tokens, 0);
    }

    #[test]
    fn telemetry_event_counters() {
        let state = InlineCompletionState::default();
        let mut event = CompletionEventDto {
            request_id: Some("r1".to_string()),
            kind: "suggestion_shown".to_string(),
            surface: None,
            mode: None,
            latency_ms: Some(10),
            text_length: Some(20),
            accepted_length: None,
            full_or_partial: None,
            reason: None,
            error_category: None,
            dir_path: None,
            date: None,
        };
        state.record_event(&event);
        event.kind = "suggestion_accepted".to_string();
        event.full_or_partial = Some("full".to_string());
        state.record_event(&event);
        event.full_or_partial = Some("partial".to_string());
        state.record_event(&event);
        event.kind = "suggestion_rejected".to_string();
        state.record_event(&event);
        event.kind = "suggestion_expired".to_string();
        state.record_event(&event);
        // 未知埋点不计数
        event.kind = "unknown_kind".to_string();
        state.record_event(&event);

        let snap = state.snapshot();
        assert_eq!(snap.shown, 1);
        assert_eq!(snap.accepted_full, 1);
        assert_eq!(snap.accepted_partial, 1);
        assert_eq!(snap.rejected_by_user, 1);
        assert_eq!(snap.expired, 1);
    }

    /// 构造埋点事件（测试用：surface/mode 可空，其余字段留空）。
    fn make_event(
        surface: Option<&str>,
        kind: &str,
        full_or_partial: Option<&str>,
    ) -> CompletionEventDto {
        CompletionEventDto {
            request_id: Some("r1".to_string()),
            kind: kind.to_string(),
            surface: surface.map(str::to_string),
            mode: None,
            latency_ms: None,
            text_length: None,
            accepted_length: None,
            full_or_partial: full_or_partial.map(str::to_string),
            reason: None,
            error_category: None,
            dir_path: None,
            date: None,
        }
    }

    #[test]
    fn record_event_with_surface_buckets_and_keeps_markdown_legacy_counts() {
        let state = InlineCompletionState::default();

        // 旧入口（surface 缺省）→ 顶层旧字段与 markdown 桶同步累计
        state.record_event(&make_event(None, "suggestion_shown", None));
        state.record_event(&make_event(None, "suggestion_accepted", Some("full")));
        state.record_event(&make_event(None, "suggestion_accepted", Some("partial")));
        state.record_event(&make_event(None, "suggestion_rejected", None));
        state.record_event(&make_event(None, "suggestion_expired", None));
        // suggestion_error 不计入顶层 errors（旧语义），但计入 surface 桶
        state.record_event(&make_event(None, "suggestion_error", None));

        // mindmap / outline：只进各自桶，不污染 markdown 顶层计数
        state.record_event_with_surface(&make_event(Some("mindmap"), "suggestion_shown", None));
        state.record_event_with_surface(&make_event(
            Some("mindmap"),
            "suggestion_accepted",
            Some("full"),
        ));
        state.record_event_with_surface(&make_event(
            Some("mindmap"),
            "suggestion_rejected",
            None,
        ));
        state.record_event_with_surface(&make_event(
            Some("mindmap"),
            "suggestion_error",
            None,
        ));
        state.record_event_with_surface(&make_event(Some("outline"), "suggestion_shown", None));
        state.record_event_with_surface(&make_event(
            Some("outline"),
            "suggestion_expired",
            None,
        ));
        // surface 大小写归一
        state.record_event_with_surface(&make_event(Some("MindMap"), "suggestion_shown", None));

        let snap = state.snapshot();
        // 顶层旧字段：只统计 markdown（mindmap/outline 不参与）
        assert_eq!(snap.shown, 1);
        assert_eq!(snap.accepted_full, 1);
        assert_eq!(snap.accepted_partial, 1);
        assert_eq!(snap.rejected_by_user, 1);
        assert_eq!(snap.expired, 1);
        assert_eq!(snap.errors, 0);

        let markdown = snap.by_surface.get("markdown").expect("markdown 桶");
        assert_eq!(markdown.shown, 1);
        assert_eq!(markdown.accepted_full, 1);
        assert_eq!(markdown.accepted_partial, 1);
        assert_eq!(markdown.rejected, 1);
        assert_eq!(markdown.expired, 1);
        assert_eq!(markdown.errors, 1);

        let mindmap = snap.by_surface.get("mindmap").expect("mindmap 桶");
        assert_eq!(mindmap.shown, 2);
        assert_eq!(mindmap.accepted_full, 1);
        assert_eq!(mindmap.accepted_partial, 0);
        assert_eq!(mindmap.rejected, 1);
        assert_eq!(mindmap.expired, 0);
        assert_eq!(mindmap.errors, 1);

        let outline = snap.by_surface.get("outline").expect("outline 桶");
        assert_eq!(outline.shown, 1);
        assert_eq!(outline.expired, 1);
        assert_eq!(outline.errors, 0);
    }

    #[test]
    fn record_event_with_unknown_kind_is_ignored() {
        let state = InlineCompletionState::default();
        state.record_event_with_surface(&make_event(Some("mindmap"), "unknown_kind", None));
        let snap = state.snapshot();
        let mindmap = snap.by_surface.get("mindmap").expect("mindmap 桶（未知埋点也会建桶）");
        assert_eq!(
            (
                mindmap.shown,
                mindmap.accepted_full,
                mindmap.accepted_partial,
                mindmap.rejected,
                mindmap.expired,
                mindmap.errors
            ),
            (0, 0, 0, 0, 0, 0)
        );
        assert_eq!(snap.shown, 0);
    }

    #[test]
    fn telemetry_empty_and_filtered_counters() {
        let state = InlineCompletionState::default();
        state.record_empty();
        state.record_rejected();
        state.record_timeout();
        state.record_error();
        let snap = state.snapshot();
        assert_eq!(snap.empty, 1);
        assert_eq!(snap.timeout, 1);
        assert_eq!(snap.errors, 1);
        // 输出被过滤（rejected）是内部维度：快照契约不含该字段，仅内部计数
        let t = state.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(t.rejected, 1);
    }

    // ── registry：同编辑器顶掉旧请求 + 取消语义 ──

    #[test]
    fn registry_supersedes_old_request_per_editor() {
        let state = InlineCompletionState::default();
        let token1 = state.register("r1", "e1");
        let token2 = state.register("r2", "e1");
        // 旧请求被新请求顶掉：旧 token 立即取消，新 token 存活
        assert!(token1.is_cancelled());
        assert!(!token2.is_cancelled());
        let snap = state.snapshot();
        assert_eq!(snap.requested, 2);
        assert_eq!(snap.cancelled_by_new, 1);

        // 不同编辑器互不影响
        let token3 = state.register("r3", "e2");
        assert!(!token2.is_cancelled());
        assert!(!token3.is_cancelled());
    }

    #[test]
    fn registry_cancel_semantics() {
        let state = InlineCompletionState::default();
        let token = state.register("r1", "e1");
        // 命中：token 取消 + 摘除登记 + 遥测 cancelled_by_client
        assert!(state.cancel("r1"));
        assert!(token.is_cancelled());
        // 幂等：二次取消未命中
        assert!(!state.cancel("r1"));
        // 未登记的 request_id 未命中
        assert!(!state.cancel("unknown"));
        let snap = state.snapshot();
        assert_eq!(snap.cancelled_by_client, 1);
    }

    #[test]
    fn registry_finish_only_clears_own_entries() {
        let state = InlineCompletionState::default();
        let _token1 = state.register("r1", "e1");
        let token2 = state.register("r2", "e1");
        // 旧请求收尾：不得清掉新请求（r2）的登记
        state.finish("r1", "e1");
        assert!(!token2.is_cancelled());
        assert!(state.cancel("r2"));
        // 自己收尾后登记清空
        let token3 = state.register("r3", "e1");
        state.finish("r3", "e1");
        assert!(!state.cancel("r3"));
        assert!(!token3.is_cancelled());
    }
}
