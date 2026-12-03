//! 思维导图（jsMind）/ 大纲笔记（OPML）AI 节点补全——2 个 IPC 命令。
//!
//! 设计要点（对齐 [`crate::commands::inline_completion`]）：
//! - **单一职责**：本文件只承载 IPC 契约（DTO）与命令入口；参数校验、注册表、
//!   模型调用、Prompt、输出清洗全部在 [`crate::services::tree_completion`] 及
//!   [`crate::services::tree_prompt`] / [`crate::services::tree_output`] 中，便于纯函数单测。
//! - **复用而非另起一套**：模型配置（`AppState.llm_config`）与取消令牌注册表
//!   （`InlineCompletionState`）完全复用，不存在第二套模型配置。
//! - **错误约定**对齐 `git_ai` / `inline_completion`：`Err("CATEGORY|可读消息")`，
//!   CATEGORY ∈ INVALID | LLM_NOT_CONFIGURED | TIMEOUT | CANCELLED | LLM_CALL | INTERNAL。
//! - **参数包装**：前端 `invoke('complete_tree_node', { request })`、
//!   `invoke('cancel_tree_node_completion', { requestId })`。

use serde::{Deserialize, Serialize};
use tauri::State;

use super::inline_completion::CompletionUsage;
use crate::AppState;

/// 节点补全请求（前端 → 后端；camelCase JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeNodeCompletionRequest {
    pub request_id: String,
    /// 编辑界面：mindmap | outline
    pub surface: String,
    /// 补全模式：node_text（当前节点续写）| child_nodes（子节点候选）
    pub mode: String,
    pub editor_id: String,
    pub document_id: String,
    pub tree_revision: u64,
    pub node_id: String,
    pub node_text: String,
    pub node_depth: u32,
    /// 根 → 父（不含自身）
    pub node_path: Vec<String>,
    pub siblings: Vec<String>,
    pub children: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub tree_size: u32,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub style_preference: Option<String>,
    #[serde(default)]
    pub max_suggestion_length: Option<String>,
    #[serde(default)]
    pub candidate_count: Option<u32>,
}

/// 节点补全响应（后端 → 前端）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeNodeCompletionResponse {
    pub request_id: String,
    pub document_id: String,
    pub tree_revision: u64,
    /// 首选候选（= candidates[0]，无候选时为空串，前端按「无建议」处理）
    pub text: String,
    /// 已清洗的候选（0..=3 条）
    pub candidates: Vec<String>,
    pub finish_reason: Option<String>,
    pub usage: Option<CompletionUsage>,
}

/// 生成节点补全候选（主流程；单次调用、不自动重试）。
#[tauri::command]
pub async fn complete_tree_node(
    state: State<'_, AppState>,
    request: TreeNodeCompletionRequest,
) -> Result<TreeNodeCompletionResponse, String> {
    crate::services::tree_completion::complete(state.inner(), &request).await
}

/// 取消指定节点补全请求（未命中视为已结束，幂等成功）。
#[tauri::command]
pub fn cancel_tree_node_completion(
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
