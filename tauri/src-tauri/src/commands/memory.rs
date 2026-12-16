//! Agent 记忆中心 Tauri 命令（UI 入口）。
//!
//! 边界：
//! - **只读访问入口**：列表 / 搜索 / 详情 / 设置（与现有 Agent 工具 remember/forget/search_memory
//!   区分——本模块是 UI，不暴露给 Agent 工具）。
//! - **写操作**：create / update（带 expected_revision 乐观锁）/ delete_visible；
//!   所有写操作都做参数校验、可见域校验、作用域归一化。
//! - 自动参考开关：通过全局 `app_settings.json` 的 `memory.reference_enabled`
//!   持久化；主 Agent（agent_query）、Chat（kb_llm_query）与 DocAgent（doc_agent_query）共用同一读取函数。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_store::StoreExt;

use crate::core::memory::{
    CreateMemoryResult, MemoryCandidate, MemoryExtractionJob, MemoryInput, MemoryItem, MemoryStore,
    MemorySuggestion, NewMemoryCandidate, UpdateMemoryResult,
};
use crate::core::agent::task_store::AgentTaskStatus;

const STORE_FILE: &str = "app_settings.json";
const MEMORY_REFERENCE_KEY: &str = "memory.reference_enabled";
const AUTO_EXTRACT_ENABLED_KEY: &str = "memory.auto_extract.enabled";
const AUTO_EXTRACT_MODE_KEY: &str = "memory.auto_extract.mode";
const CONSOLIDATION_BACKGROUND_KEY: &str = "memory.consolidation.background_enabled";

/// 默认开启自动参考（与现有行为一致）。
fn default_reference_enabled() -> bool { true }

fn auto_extract_settings(app: &AppHandle) -> (bool, String) {
    match app.store(STORE_FILE) {
        Ok(store) => {
            let enabled = store
                .get(AUTO_EXTRACT_ENABLED_KEY)
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mode = store
                .get(AUTO_EXTRACT_MODE_KEY)
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .filter(|m| m == "rules" || m == "llm")
                .unwrap_or_else(|| "rules".to_string());
            (enabled, mode)
        }
        Err(_) => (false, "rules".to_string()),
    }
}

/// 后台整理扫描开关（默认开启；只生成建议，不改记忆）。
pub fn memory_consolidation_background_enabled(app: &AppHandle) -> bool {
    match app.store(STORE_FILE) {
        Ok(store) => store
            .get(CONSOLIDATION_BACKGROUND_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        Err(_) => true,
    }
}

/// 读取「回答时参考长期记忆」全局开关（主 Agent、Chat 与 DocAgent 共用）。
///
/// store 未安装 / 键缺失 / 非布尔值时回退到默认 `true`，保证现有行为不被静默改变。
pub fn memory_reference_enabled(app: &AppHandle) -> bool {
    match app.store(STORE_FILE) {
        Ok(store) => store
            .get(MEMORY_REFERENCE_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or_else(default_reference_enabled),
        Err(_) => default_reference_enabled(),
    }
}

/// 入参：创建/更新记忆（前端表单）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFormInput {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub keywords: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub scope: String,
    /// 可选过期时间（unix 毫秒）。None = 长期有效。
    #[serde(default)]
    pub expires_at: Option<u64>,
    /// 是否钉住为常驻记忆（不依赖查询命中固定注入）。
    #[serde(default)]
    pub pinned: bool,
    /// 敏感内容二次确认（仅前端在用户确认后重发时设为 true）。
    #[serde(default)]
    pub confirm_sensitive: bool,
}

impl MemoryFormInput {
    /// 业务规则校验：标题/正文/类型/作用域/关键词数量/过期时间。
    ///
    /// 校验通过后归一化为 [`MemoryInput`]（dir_path 由命令层按当前知识库填充）。
    fn validate_and_normalize(&self, dir_path: &str) -> Result<MemoryInput, String> {
        let title = self.title.trim().to_string();
        let body = self.body.trim().to_string();
        if title.is_empty() {
            return Err("记忆标题不能为空".into());
        }
        if title.chars().count() > 60 {
            return Err("记忆标题最多 60 个字符".into());
        }
        if body.is_empty() {
            return Err("记忆内容不能为空".into());
        }
        if body.chars().count() > 2000 {
            return Err("记忆内容最多 2000 个字符".into());
        }
        let kind = match self.kind.as_str() {
            "" | "preference" | "fact" | "reference" => self.kind.clone(),
            other => return Err(format!("非法记忆类型: {other}")),
        };
        let scope = match self.scope.as_str() {
            "" | "project" => "project".to_string(),
            "global" => "global".to_string(),
            other => return Err(format!("非法作用域: {other}")),
        };
        let keywords: Vec<&str> = self
            .keywords
            .split(|c| c == ' ' || c == ',' || c == '，' || c == ';' || c == '；' || c == '\n' || c == '\t')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if keywords.len() > 8 {
            return Err("关键词最多 8 个".into());
        }
        if keywords.join("").chars().count() > 80 {
            return Err("关键词合计不超过 80 个字符".into());
        }
        if let Some(exp) = self.expires_at {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if exp <= now {
                return Err("到期时间必须晚于当前时间".into());
            }
        }
        let dir_path_for_item = if scope == "global" {
            String::new()
        } else {
            if dir_path.trim().is_empty() {
                return Err("没有当前知识库，只能创建全局记忆".into());
            }
            dir_path.trim().to_string()
        };
        Ok(MemoryInput {
            title,
            body,
            keywords: keywords.join(" "),
            scope,
            dir_path: dir_path_for_item,
            kind: if kind.is_empty() { "fact".into() } else { kind },
            source_ref: None,
            expires_at: self.expires_at,
            pinned: self.pinned,
        })
    }
}

fn store(app: &AppHandle) -> Result<Arc<MemoryStore>, String> {
    Ok(app.state::<crate::AppState>().memory_store.clone())
}

/// 列出当前知识库「可见」记忆（当前库 ∪ 全局；未过期；更新时间倒序）。
#[tauri::command]
pub async fn memory_list(app: AppHandle, dir_path: String) -> Result<Vec<MemoryItem>, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.list_visible(&dir_path, 10_000)).await
        .map_err(|e| format!("列出记忆失败: {e}"))?
}

/// 混合检索（关键词 ∪ 向量 RRF；DocAgent/管理页共用；limit 默认 20）。
/// 全局可见域由 `search_hybrid` 内部按 dir_path 过滤。
#[tauri::command]
pub async fn memory_search(
    app: AppHandle,
    dir_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<MemoryItem>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let lim = limit.unwrap_or(20).clamp(1, 20);
    let state = app.state::<crate::AppState>();
    let s = state.memory_store.clone();
    let vectors = state.memory_vectors.clone();
    crate::core::memory::search_hybrid(s, vectors, &q, lim, &dir_path).await
}

/// 读取单条记忆（必须在当前可见域内，否则返回 None）。
#[tauri::command]
pub async fn memory_get(app: AppHandle, dir_path: String, id: String) -> Result<Option<MemoryItem>, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        if !s.is_visible(&id, &dir_path)? {
            return Ok(None);
        }
        s.get(&id)
    }).await.map_err(|e| format!("读取记忆失败: {e}"))?
}

/// 新建记忆。
#[tauri::command]
pub async fn memory_create(
    app: AppHandle,
    dir_path: String,
    input: MemoryFormInput,
) -> Result<MemoryItem, String> {
    let mut normalized = input.validate_and_normalize(&dir_path)?;
    // UI 手工新建的记忆记录来源；后续编辑不会覆盖已有来源（见 MemoryStore::update*）。
    normalized.source_ref = Some("ui:memory-center".to_string());
    let sensitive = crate::core::memory::sensitive::detect_sensitive_fields(
        &normalized.title,
        &normalized.body,
        &normalized.keywords,
    );
    if !sensitive.is_empty() && !input.confirm_sensitive {
        return Err(format!("SENSITIVE_CONFIRM_REQUIRED:{}", sensitive.join("、")));
    }
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        match s.create_unique(&normalized, &dir_path)? {
            CreateMemoryResult::Created(item) => Ok(item),
            CreateMemoryResult::Duplicate(dup) => Err(format!(
                "已存在完全相同的记忆（id={}）：{}",
                dup.id, dup.title
            )),
        }
    })
    .await
        .map_err(|e| format!("创建记忆失败: {e}"))?
}

/// 更新记忆（乐观锁：expected_revision 必须等于当前 revision）。
///
/// 返回：
/// - Ok(Some(item))：更新成功；
/// - Ok(None)：revision 不匹配 / id 不存在 / 不在可见域（前端提示重新加载）。
#[tauri::command]
pub async fn memory_update(
    app: AppHandle,
    dir_path: String,
    id: String,
    expected_revision: u32,
    input: MemoryFormInput,
) -> Result<Option<MemoryItem>, String> {
    let s = store(&app)?;
    // 先校验可见域：跨库记忆不允许修改
    let visible = tauri::async_runtime::spawn_blocking({
        let s = s.clone(); let id = id.clone(); let dp = dir_path.clone();
        move || s.is_visible(&id, &dp)
    }).await.map_err(|e| format!("检查可见域失败: {e}"))??;
    if !visible {
        return Ok(None);
    }
    let normalized = input.validate_and_normalize(&dir_path)?;
    let sensitive_reasons = crate::core::memory::sensitive::detect_sensitive_fields(
        &normalized.title,
        &normalized.body,
        &normalized.keywords,
    )
    .join("、");
    let confirm_sensitive = input.confirm_sensitive;
    tauri::async_runtime::spawn_blocking({
        let s = s.clone();
        let id = id.clone();
        let title = normalized.title.clone();
        let body = normalized.body.clone();
        let keywords = normalized.keywords.clone();
        move || {
            // 只修改 pinned/有效期等非内容字段时，不因历史遗留重复或敏感内容误拦截。
            if let Some(existing) = s.get(&id)? {
                let content_changed = existing.title != title
                    || existing.body != body
                    || existing.keywords != keywords;
                if content_changed && !confirm_sensitive && !sensitive_reasons.is_empty() {
                    return Err(format!("SENSITIVE_CONFIRM_REQUIRED:{}", sensitive_reasons));
                }
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| format!("检查敏感记忆失败: {e}"))??;
    tauri::async_runtime::spawn_blocking(move || {
        match s.update_with_expected_revision_unique(&id, &normalized, expected_revision, &dir_path)? {
            UpdateMemoryResult::Updated(item) => Ok(Some(item)),
            UpdateMemoryResult::Duplicate(dup) => Err(format!(
                "已存在完全相同的记忆（id={}）：{}",
                dup.id, dup.title
            )),
            UpdateMemoryResult::NotFound => Ok(None),
        }
    })
    .await
        .map_err(|e| format!("更新记忆失败: {e}"))?
}

/// 删除记忆（仅可见域内）。
#[tauri::command]
pub async fn memory_delete(app: AppHandle, dir_path: String, id: String) -> Result<bool, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.delete_visible(&id, &dir_path)).await
        .map_err(|e| format!("删除记忆失败: {e}"))?
}

#[derive(Debug, Serialize)]
pub struct MemorySettingsView {
    /// 回答时是否自动参考长期记忆（主 Agent、Chat 与 DocAgent 共用）。
    pub reference_enabled: bool,
}

/// 读取记忆设置（全局）。
#[tauri::command]
pub async fn memory_settings_get(app: AppHandle) -> Result<MemorySettingsView, String> {
    Ok(MemorySettingsView { reference_enabled: memory_reference_enabled(&app) })
}

/// 写入记忆设置（全局，持久化到 app_settings.json）。
#[tauri::command]
pub async fn memory_settings_set(
    app: AppHandle,
    reference_enabled: bool,
) -> Result<(), String> {
    let store = app.store(STORE_FILE).map_err(|e| format!("打开配置存储失败: {e}"))?;
    store.set(MEMORY_REFERENCE_KEY, Value::Bool(reference_enabled));
    store.save().map_err(|e| format!("保存配置失败: {e}"))?;
    log::info!("[memory] reference_enabled = {}", reference_enabled);
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct AutoExtractSettingsView {
    pub enabled: bool,
    pub mode: String,
}

/// 读取自动抽取设置（默认关闭；mode=rules|llm）。
#[tauri::command]
pub async fn memory_auto_extract_settings_get(app: AppHandle) -> Result<AutoExtractSettingsView, String> {
    let (enabled, mode) = auto_extract_settings(&app);
    Ok(AutoExtractSettingsView { enabled, mode })
}

#[tauri::command]
pub async fn memory_auto_extract_settings_set(
    app: AppHandle,
    enabled: bool,
    mode: String,
) -> Result<(), String> {
    let mode = mode.trim().to_lowercase();
    if mode != "rules" && mode != "llm" {
        return Err("自动抽取模式只能是 rules 或 llm".into());
    }
    let store = app.store(STORE_FILE).map_err(|e| format!("打开配置存储失败: {e}"))?;
    store.set(AUTO_EXTRACT_ENABLED_KEY, Value::Bool(enabled));
    store.set(AUTO_EXTRACT_MODE_KEY, Value::String(mode));
    store.save().map_err(|e| format!("保存配置失败: {e}"))?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ConsolidationSettingsView {
    pub background_enabled: bool,
}

#[tauri::command]
pub async fn memory_consolidation_settings_get(
    app: AppHandle,
) -> Result<ConsolidationSettingsView, String> {
    Ok(ConsolidationSettingsView {
        background_enabled: memory_consolidation_background_enabled(&app),
    })
}

#[tauri::command]
pub async fn memory_consolidation_settings_set(
    app: AppHandle,
    background_enabled: bool,
) -> Result<(), String> {
    let store = app.store(STORE_FILE).map_err(|e| format!("打开配置存储失败: {e}"))?;
    store.set(
        CONSOLIDATION_BACKGROUND_KEY,
        Value::Bool(background_enabled),
    );
    store.save().map_err(|e| format!("保存配置失败: {e}"))?;
    Ok(())
}

/// 读取记忆的注入次数与最近使用时间（来自 memory_usage 审计）。
#[tauri::command]
pub async fn memory_usage_stats(
    app: AppHandle,
    ids: Vec<String>,
) -> Result<std::collections::HashMap<String, crate::core::memory::MemoryUsageStat>, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.usage_stats(&ids))
        .await
        .map_err(|e| format!("读取记忆使用统计失败: {e}"))?
}

/// 读取会话级「勿记」状态（后端权威状态，供前端恢复 UI）。
#[tauri::command]
pub async fn memory_session_no_record_get(
    app: AppHandle,
    session_id: String,
) -> Result<bool, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.is_session_no_record(&session_id))
        .await
        .map_err(|e| format!("读取会话勿记状态失败: {e}"))?
}

/// 设置/清除会话级「勿记」；工具和自动抽取值化在每次执行时实时校验。
#[tauri::command]
pub async fn memory_session_no_record_set(
    app: AppHandle,
    session_id: String,
    no_record: bool,
) -> Result<(), String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.set_session_no_record(&session_id, no_record))
        .await
        .map_err(|e| format!("保存会话勿记状态失败: {e}"))?
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ExtractMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
struct LlmMemoryCandidate {
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    keywords: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    scope: String,
}

fn rule_candidates_from_messages(
    messages: &[ExtractMessage],
) -> Vec<crate::core::memory::extract::ExtractedCandidate> {
    let mut out = Vec::new();
    for message in messages {
        if message.role != "user" {
            continue;
        }
        out.extend(crate::core::memory::extract::extract_rule_candidates(&message.content));
        if out.len() >= 3 {
            break;
        }
    }
    out.truncate(3);
    out
}

fn parse_llm_candidates(
    raw: &str,
) -> Result<Vec<crate::core::memory::extract::ExtractedCandidate>, String> {
    let trimmed = raw.trim();
    let start = trimmed
        .find('[')
        .ok_or_else(|| "LLM 输出中没有 JSON 数组".to_string())?;
    let end = trimmed
        .rfind(']')
        .ok_or_else(|| "LLM 输出没有 JSON 数组结尾".to_string())?;
    if end < start {
        return Err("LLM 输出 JSON 数组范围非法".into());
    }
    let parsed: Vec<LlmMemoryCandidate> = serde_json::from_str(&trimmed[start..=end])
        .map_err(|e| format!("解析 LLM 候选记忆失败: {e}"))?;
    let mut out = Vec::new();
    for candidate in parsed {
        let title: String = candidate.title.trim().chars().take(60).collect();
        let body: String = candidate.body.trim().chars().take(2000).collect();
        if title.is_empty() || body.is_empty() {
            continue;
        }
        let kind = match candidate.kind.trim() {
            "preference" => "preference",
            "reference" => "reference",
            _ => "fact",
        };
        let scope = match candidate.scope.trim() {
            "global" => "global",
            _ => "project",
        };
        let keywords = candidate
            .keywords
            .split_whitespace()
            .take(8)
            .collect::<Vec<_>>()
            .join(" ");
        let keywords: String = keywords.chars().take(80).collect();
        out.push(crate::core::memory::extract::ExtractedCandidate {
            title,
            body,
            keywords,
            kind: kind.to_string(),
            scope: scope.to_string(),
            reason: "LLM 抽取".into(),
        });
        if out.len() >= 3 {
            break;
        }
    }
    Ok(out)
}

async fn llm_candidates_from_messages(
    app: &AppHandle,
    messages: &[ExtractMessage],
) -> Result<Vec<crate::core::memory::extract::ExtractedCandidate>, String> {
    let state = app.state::<crate::AppState>();
    let cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner()).clone();
    if cfg.endpoint.trim().is_empty() || cfg.model.trim().is_empty() {
        return Err("LLM 未配置，无法使用 LLM 自动抽取".into());
    }
    let client = state
        .llm_client_for_role(&cfg, crate::ModelRole::Summary)
        .await?;
    let system = "你是长期记忆抽取器。只从对话中抽取用户明确表达的、长期可复用的偏好、项目约定或事实。\
不要抽取一次性信息、敏感内容或猜测。输出一个 JSON 数组，最多 3 条，每条字段为 title、body、keywords、kind、scope；\
kind 只能是 preference/fact/reference，scope 只能是 project/global。没有可抽取内容时输出 []。\
只输出 JSON，不要输出解释或 Markdown 代码围栏。";
    let mut conversation = String::new();
    for message in messages {
        let role = if message.role == "assistant" { "assistant" } else { "user" };
        let content: String = message.content.chars().take(4000).collect();
        conversation.push_str(role);
        conversation.push_str(": ");
        conversation.push_str(&content);
        conversation.push_str("\n");
    }
    let text = client
        .complete_text(
            system,
            &conversation,
            Some(1200),
            Some(0.1),
            tokio_util::sync::CancellationToken::new(),
        )
        .await?;
    parse_llm_candidates(&text)
}

fn insert_extracted_candidates(
    store: Arc<MemoryStore>,
    dir_path: String,
    session_id: String,
    request_id: String,
    engine: String,
    candidates: Vec<crate::core::memory::extract::ExtractedCandidate>,
) -> Result<usize, String> {
    if candidates.is_empty() {
        return Ok(0);
    }
    let source_ref = format!("auto-extract:{}#{}", session_id, request_id);
    let pending = store.list_candidates(&dir_path, "pending", 500)?;
    let mut inserted = 0usize;
    for candidate in candidates.into_iter().take(3) {
        if crate::core::memory::sensitive::is_sensitive(&format!(
            "{}\n{}\n{}",
            candidate.title, candidate.body, candidate.keywords
        )) {
            continue;
        }
        if store
            .find_exact_duplicate(&dir_path, &candidate.title, &candidate.body, None)?
            .is_some()
        {
            continue;
        }
        if pending
            .iter()
            .any(|item| item.title == candidate.title && item.body == candidate.body)
        {
            continue;
        }
        // 代码语义：project 必须归属知识库；无当前知识库时归一为全局，
        // 避免产生 project + 空 dir_path 的“看似项目、实际全局”记忆。
        let effective_scope = if dir_path.trim().is_empty() || candidate.scope == "global" {
            "global"
        } else {
            "project"
        };
        let candidate_dir = if effective_scope == "global" {
            String::new()
        } else {
            dir_path.clone()
        };
        let new_candidate = NewMemoryCandidate {
            dir_path: candidate_dir,
            scope: effective_scope.to_string(),
            kind: candidate.kind,
            title: candidate.title,
            body: candidate.body,
            keywords: candidate.keywords,
            source_ref: source_ref.clone(),
            reason: candidate.reason,
            engine: engine.clone(),
            session_id: session_id.clone(),
            request_id: request_id.clone(),
        };
        if store.insert_candidate(&new_candidate)? {
            inserted += 1;
        }
    }
    Ok(inserted)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 从已结束的后端任务快照补入自动抽取队列（主 Chat/Agent；request_id 唯一）。
///
/// 前端完成事件仍是快速路径；本函数是后端兜底，确保渲染进程错过事件时仍能入队。
fn enqueue_completed_task_extractions(app: &AppHandle) {
    let (enabled, _) = auto_extract_settings(app);
    if !enabled {
        return;
    }
    let Some(state) = app.try_state::<crate::AppState>() else {
        return;
    };
    let now = now_ms();
    for task in state.agent_tasks.list() {
        if task.status != AgentTaskStatus::Done {
            continue;
        }
        if task.mode != "rag" && task.mode != "chat" {
            continue;
        }
        let Some(finished_at) = task.finished_at else {
            continue;
        };
        // 只处理刚完成的任务：避免用户在很久之后打开自动抽取时，把旧任务批量补抽。
        if now.saturating_sub(finished_at) > 120_000 {
            continue;
        }
        if task.user_message.trim().is_empty() || task.content.trim().is_empty() {
            continue;
        }
        let session_id = task.session_id.clone().unwrap_or_default();
        if !session_id.is_empty() {
            match state.memory_store.is_session_no_record(&session_id) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    log::warn!("[memory] 检查会话勿记状态失败，跳过自动抽取: {e}");
                    continue;
                }
            }
        }
        let messages = vec![
            ExtractMessage {
                role: "user".into(),
                content: task.user_message.chars().take(8000).collect(),
            },
            ExtractMessage {
                role: "assistant".into(),
                content: task.content.chars().take(8000).collect(),
            },
        ];
        let Ok(messages_json) = serde_json::to_string(&messages) else {
            continue;
        };
        if let Err(e) = state.memory_store.enqueue_extraction_job(
            &task.dir_path,
            &session_id,
            &task.request_id,
            &messages_json,
        ) {
            log::warn!("[memory] 后端补入自动抽取任务失败: {e}");
        }
    }
}

async fn process_extraction_job(
    app: AppHandle,
    job: MemoryExtractionJob,
) -> Result<usize, String> {
    let (enabled, mode) = auto_extract_settings(&app);
    if !enabled {
        return Ok(0);
    }
    let state = app
        .try_state::<crate::AppState>()
        .ok_or_else(|| "应用状态未就绪".to_string())?;
    let store = state.memory_store.clone();
    let messages: Vec<ExtractMessage> = serde_json::from_str(&job.messages)
        .map_err(|e| format!("解析自动抽取对话失败: {e}"))?;
    if messages.is_empty() {
        return Ok(0);
    }
    {
        let store = store.clone();
        let session_id = job.session_id.clone();
        if tokio::task::spawn_blocking(move || store.is_session_no_record(&session_id))
            .await
            .map_err(|e| format!("检查会话勿记状态失败: {e}"))??
        {
            return Ok(0);
        }
    }
    let candidates = if mode == "llm" {
        match llm_candidates_from_messages(&app, &messages).await {
            Ok(items) => items,
            Err(e) => {
                log::warn!("[memory] LLM 自动抽取失败，回退本地规则: {e}");
                rule_candidates_from_messages(&messages)
            }
        }
    } else {
        rule_candidates_from_messages(&messages)
    };
    if candidates.is_empty() {
        return Ok(0);
    }
    let (enabled_now, _) = auto_extract_settings(&app);
    if !enabled_now {
        return Ok(0);
    }
    let job_for_insert = job.clone();
    tokio::task::spawn_blocking(move || {
        // 生成期间用户可能刚开启勿记：落库前再校验一次。
        if store.is_session_no_record(&job_for_insert.session_id)? {
            return Ok(0);
        }
        insert_extracted_candidates(
            store,
            job_for_insert.dir_path,
            job_for_insert.session_id,
            job_for_insert.request_id,
            mode,
            candidates,
        )
    })
    .await
    .map_err(|e| format!("自动抽取写入任务失败: {e}"))?
}

/// 启动后端自动抽取 worker：启动恢复 running 任务、兜底入队、单并发处理持久队列。
pub fn start_extraction_worker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        if let Some(state) = app.try_state::<crate::AppState>() {
            let store = state.memory_store.clone();
            match tokio::task::spawn_blocking(move || store.reset_running_extraction_jobs()).await {
                Ok(Ok(n)) if n > 0 => log::info!("[memory] 启动恢复自动抽取任务 {} 条", n),
                Ok(Err(e)) => log::warn!("[memory] 恢复自动抽取任务失败: {e}"),
                Err(e) => log::warn!("[memory] 恢复自动抽取任务线程失败: {e}"),
                _ => {}
            }
        }
        loop {
            let handle = app.clone();
            let _ = tokio::task::spawn_blocking(move || {
                enqueue_completed_task_extractions(&handle)
            })
            .await;
            let handle = app.clone();
            let claimed = tokio::task::spawn_blocking(move || {
                let state = handle
                    .try_state::<crate::AppState>()
                    .ok_or_else(|| "应用状态未就绪".to_string())?;
                state.memory_store.claim_next_extraction_job()
            })
            .await;
            let job = match claimed {
                Ok(Ok(Some(job))) => job,
                Ok(Ok(None)) => {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                Ok(Err(e)) => {
                    log::warn!("[memory] 领取自动抽取任务失败: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                Err(e) => {
                    log::warn!("[memory] 领取自动抽取任务线程失败: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
            };
            match process_extraction_job(app.clone(), job.clone()).await {
                Ok(count) => {
                    match tokio::task::spawn_blocking({
                        let handle = app.clone();
                        let id = job.id.clone();
                        move || {
                            let state = handle
                                .try_state::<crate::AppState>()
                                .ok_or_else(|| "应用状态未就绪".to_string())?;
                            state.memory_store.mark_extraction_job_done(&id)
                        }
                    })
                    .await
                    {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => log::warn!("[memory] 标记自动抽取任务完成失败: {e}"),
                        Err(e) => log::warn!("[memory] 标记自动抽取任务线程失败: {e}"),
                    }
                    if count > 0 {
                        log::info!("[memory] 自动抽取候选记忆 {} 条", count);
                        let _ = app.emit(
                            "memory:candidates-changed",
                            serde_json::json!({ "count": count }),
                        );
                    }
                }
                Err(e) => {
                    let delay_ms = (job.attempts as u64 + 1).saturating_mul(30_000);
                    let retry_at = now_ms().saturating_add(delay_ms);
                    let retry_error = e.clone();
                    let _ = tokio::task::spawn_blocking({
                        let handle = app.clone();
                        let id = job.id.clone();
                        move || {
                            let state = handle
                                .try_state::<crate::AppState>()
                                .ok_or_else(|| "应用状态未就绪".to_string())?;
                            state
                                .memory_store
                                .retry_extraction_job(&id, &retry_error, retry_at)
                        }
                    })
                    .await;
                    log::warn!("[memory] 自动抽取任务失败，稍后重试: {e}");
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
}

const MEMORY_USAGE_RETENTION_DAYS: u64 = 180;
const MEMORY_EXTRACTION_JOB_RETENTION_DAYS: u64 = 7;

/// 每日维护：清理超过保留期的使用明细与已结束的自动抽取任务历史。
pub fn start_usage_retention_worker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        loop {
            if let Some(state) = app.try_state::<crate::AppState>() {
                let store = state.memory_store.clone();
                let now = now_ms();
                let usage_cutoff = now.saturating_sub(
                    MEMORY_USAGE_RETENTION_DAYS * 24 * 60 * 60 * 1000,
                );
                let job_cutoff = now.saturating_sub(
                    MEMORY_EXTRACTION_JOB_RETENTION_DAYS * 24 * 60 * 60 * 1000,
                );
                match tokio::task::spawn_blocking(move || -> Result<(usize, usize), String> {
                    let usage = store.prune_usage_before(usage_cutoff)?;
                    let jobs = store.prune_extraction_jobs_before(job_cutoff)?;
                    Ok((usage, jobs))
                })
                .await
                {
                    Ok(Ok((usage, jobs))) if usage > 0 || jobs > 0 => {
                        log::info!(
                            "[memory] 维护清理：使用明细 {} 条、抽取任务历史 {} 条",
                            usage,
                            jobs
                        );
                    }
                    Ok(Err(e)) => log::warn!("[memory] 维护清理失败: {e}"),
                    Err(e) => log::warn!("[memory] 维护清理线程失败: {e}"),
                    _ => {}
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

fn candidate_visible(candidate: &MemoryCandidate, dir_path: &str) -> bool {
    candidate.dir_path.is_empty() || candidate.dir_path == dir_path
}

#[tauri::command]
pub async fn memory_candidates_list(
    app: AppHandle,
    dir_path: String,
    status: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<MemoryCandidate>, String> {
    let s = store(&app)?;
    let status = status.unwrap_or_else(|| "pending".to_string());
    let limit = limit.unwrap_or(50).clamp(1, 500);
    tauri::async_runtime::spawn_blocking(move || s.list_candidates(&dir_path, &status, limit))
        .await
        .map_err(|e| format!("读取候选记忆失败: {e}"))?
}

#[tauri::command]
pub async fn memory_candidate_reject(
    app: AppHandle,
    dir_path: String,
    id: String,
) -> Result<bool, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let candidate = s
            .get_candidate(&id)?
            .ok_or_else(|| "候选记忆不存在".to_string())?;
        if !candidate_visible(&candidate, &dir_path) {
            return Err("候选记忆不在当前知识库可见域".into());
        }
        if candidate.status != "pending" {
            return Err("该候选记忆已处理".into());
        }
        s.set_candidate_status(&id, "rejected", None)
    })
    .await
    .map_err(|e| format!("忽略候选记忆失败: {e}"))?
}

#[tauri::command]
pub async fn memory_candidate_approve(
    app: AppHandle,
    dir_path: String,
    id: String,
    input: Option<MemoryFormInput>,
) -> Result<MemoryItem, String> {
    let s = store(&app)?;
    let candidate = tauri::async_runtime::spawn_blocking({
        let s = s.clone();
        let id = id.clone();
        move || s.get_candidate(&id)
    })
    .await
    .map_err(|e| format!("读取候选记忆失败: {e}"))??
    .ok_or_else(|| "候选记忆不存在".to_string())?;
    if !candidate_visible(&candidate, &dir_path) {
        return Err("候选记忆不在当前知识库可见域".into());
    }
    if candidate.status != "pending" {
        return Err("该候选记忆已处理".into());
    }
    let mut form = input.unwrap_or_else(|| MemoryFormInput {
        title: candidate.title.clone(),
        body: candidate.body.clone(),
        keywords: candidate.keywords.clone(),
        kind: candidate.kind.clone(),
        scope: candidate.scope.clone(),
        expires_at: None,
        pinned: false,
        confirm_sensitive: false,
    });
    if dir_path.trim().is_empty() && form.scope.trim() == "project" {
        form.scope = "global".to_string();
    }
    let mut normalized = form.validate_and_normalize(&dir_path)?;
    let sensitive = crate::core::memory::sensitive::detect_sensitive_fields(
        &normalized.title,
        &normalized.body,
        &normalized.keywords,
    );
    if !sensitive.is_empty() && !form.confirm_sensitive {
        return Err(format!("SENSITIVE_CONFIRM_REQUIRED:{}", sensitive.join("、")));
    }
    normalized.source_ref = Some(if candidate.source_ref.trim().is_empty() {
        format!("auto-extract:{}#{}", candidate.session_id, candidate.request_id)
    } else {
        candidate.source_ref.clone()
    });
    tauri::async_runtime::spawn_blocking({
        let s = s.clone();
        let dir_path = dir_path.clone();
        move || {
            match s.approve_candidate(&id, &normalized, &dir_path)? {
                CreateMemoryResult::Created(item) => Ok(item),
                CreateMemoryResult::Duplicate(dup) => Err(format!(
                    "已存在完全相同的记忆（id={}）：{}",
                    dup.id, dup.title
                )),
            }
        }
    })
    .await
    .map_err(|e| format!("采纳候选记忆失败: {e}"))?
}

fn suggestion_visible(suggestion: &MemorySuggestion, dir_path: &str) -> bool {
    suggestion.dir_path.is_empty() || suggestion.dir_path == dir_path
}

/// 立即扫描整理建议；dir_path=None 时扫描全部分组（后台任务复用）。
#[tauri::command]
pub async fn memory_consolidation_scan(
    app: AppHandle,
    dir_path: Option<String>,
) -> Result<usize, String> {
    let s = store(&app)?;
    let count = tauri::async_runtime::spawn_blocking(move || {
        s.scan_consolidation_suggestions(dir_path.as_deref())
    })
    .await
    .map_err(|e| format!("扫描整理建议失败: {e}"))??;
    if count > 0 {
        let _ = app.emit("memory:suggestions-changed", serde_json::json!({ "count": count }));
    }
    Ok(count)
}

#[tauri::command]
pub async fn memory_suggestions_list(
    app: AppHandle,
    dir_path: String,
    status: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<MemorySuggestion>, String> {
    let s = store(&app)?;
    let status = status.unwrap_or_else(|| "pending".to_string());
    let limit = limit.unwrap_or(50).clamp(1, 500);
    tauri::async_runtime::spawn_blocking(move || s.list_suggestions(&dir_path, &status, limit))
        .await
        .map_err(|e| format!("读取整理建议失败: {e}"))?
}

#[tauri::command]
pub async fn memory_suggestion_dismiss(
    app: AppHandle,
    dir_path: String,
    id: String,
) -> Result<bool, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let suggestion = s
            .get_suggestion(&id)?
            .ok_or_else(|| "整理建议不存在".to_string())?;
        if !suggestion_visible(&suggestion, &dir_path) {
            return Err("整理建议不在当前知识库可见域".into());
        }
        if suggestion.status != "pending" {
            return Err("该整理建议已处理".into());
        }
        s.set_suggestion_status(&id, "dismissed")
    })
    .await
    .map_err(|e| format!("忽略整理建议失败: {e}"))?
}

/// 应用整理建议：dedupe 删除重复项并保留 keeper；delete 清理过期项；review 需人工处理。
#[tauri::command]
pub async fn memory_suggestion_apply(
    app: AppHandle,
    dir_path: String,
    id: String,
) -> Result<usize, String> {
    let s = store(&app)?;
    tauri::async_runtime::spawn_blocking(move || s.apply_suggestion(&id, &dir_path))
        .await
        .map_err(|e| format!("应用整理建议失败: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_validation_rejects_bad_input() {
        // 空标题
        let bad_title = MemoryFormInput { title: "  ".into(), body: "x".into(), keywords: "".into(), kind: "fact".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(bad_title.validate_and_normalize("/kb/a").is_err());
        // 超长标题
        let long = MemoryFormInput { title: "a".repeat(61), body: "x".into(), keywords: "".into(), kind: "fact".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(long.validate_and_normalize("/kb/a").is_err());
        // 非法 kind
        let bad_kind = MemoryFormInput { title: "t".into(), body: "x".into(), keywords: "".into(), kind: "weird".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(bad_kind.validate_and_normalize("/kb/a").is_err());
        // 非法 scope
        let bad_scope = MemoryFormInput { title: "t".into(), body: "x".into(), keywords: "".into(), kind: "fact".into(), scope: "weird".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(bad_scope.validate_and_normalize("/kb/a").is_err());
        // 过期时间在过去
        let past = MemoryFormInput { title: "t".into(), body: "x".into(), keywords: "".into(), kind: "fact".into(), scope: "project".into(), expires_at: Some(1), pinned: false, confirm_sensitive: false };
        assert!(past.validate_and_normalize("/kb/a").is_err());
        // 关键词过多
        let many = MemoryFormInput { title: "t".into(), body: "x".into(), keywords: "a b c d e f g h i".into(), kind: "fact".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(many.validate_and_normalize("/kb/a").is_err());
        // global 归一化时 dir_path 被清空
        let g = MemoryFormInput { title: "全局偏好".into(), body: "内容".into(), keywords: "".into(), kind: "preference".into(), scope: "global".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        let norm = g.validate_and_normalize("/kb/a").unwrap();
        assert_eq!(norm.scope, "global");
        assert_eq!(norm.dir_path, "");
        // project 保留当前目录
        let p = MemoryFormInput { title: "项目事实".into(), body: "内容".into(), keywords: "".into(), kind: "fact".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        let norm_p = p.validate_and_normalize("/kb/a").unwrap();
        assert_eq!(norm_p.scope, "project");
        assert_eq!(norm_p.dir_path, "/kb/a");
        // 无当前知识库时 project 不可写，避免 project + 空 dir_path 变相全局
        let p_no_dir = MemoryFormInput { title: "项目事实".into(), body: "内容".into(), keywords: "".into(), kind: "fact".into(), scope: "project".into(), expires_at: None, pinned: false, confirm_sensitive: false };
        assert!(p_no_dir.validate_and_normalize("").is_err());
    }

    #[test]
    fn parses_llm_candidate_json_array() {
        let raw = "```json\n[{\"title\":\"回答偏好\",\"body\":\"喜欢先给结论\",\"keywords\":\"回答 风格\",\"kind\":\"preference\",\"scope\":\"global\"}]\n```";
        let out = parse_llm_candidates(raw).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "回答偏好");
        assert_eq!(out[0].kind, "preference");
        assert_eq!(out[0].scope, "global");
        assert!(parse_llm_candidates("没有 JSON").is_err());
    }

    #[test]
    fn auto_extract_candidates_skip_sensitive_and_persist_pending() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_at(dir.path().join("memory.db")).unwrap());
        let candidates = vec![
            crate::core::memory::extract::ExtractedCandidate {
                title: "回答偏好".into(),
                body: "我喜欢用中文回答".into(),
                keywords: "回答".into(),
                kind: "preference".into(),
                scope: "global".into(),
                reason: "规则命中".into(),
            },
            crate::core::memory::extract::ExtractedCandidate {
                title: "密码".into(),
                body: "我的密码是 hunter2".into(),
                keywords: String::new(),
                kind: "fact".into(),
                scope: "project".into(),
                reason: "规则命中".into(),
            },
        ];
        let inserted = insert_extracted_candidates(
            store.clone(),
            "/kb/a".into(),
            "s1".into(),
            "r1".into(),
            "rules".into(),
            candidates,
        )
        .unwrap();
        assert_eq!(inserted, 1, "敏感候选应被跳过");
        let pending = store.list_candidates("/kb/a", "pending", 10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].source_ref, "auto-extract:s1#r1");
        assert_eq!(pending[0].engine, "rules");
    }

    #[test]
    fn auto_extract_without_current_dir_normalizes_project_to_global() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open_at(dir.path().join("memory.db")).unwrap());
        let candidates = vec![crate::core::memory::extract::ExtractedCandidate {
            title: "项目约定".into(),
            body: "以后都用中文回答".into(),
            keywords: "中文".into(),
            kind: "preference".into(),
            scope: "project".into(),
            reason: "规则命中".into(),
        }];
        let inserted = insert_extracted_candidates(
            store.clone(),
            String::new(),
            "s1".into(),
            "r1".into(),
            "rules".into(),
            candidates,
        )
        .unwrap();
        assert_eq!(inserted, 1);
        let pending = store.list_candidates("", "pending", 10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].scope, "global");
        assert_eq!(pending[0].dir_path, "");
    }
}
