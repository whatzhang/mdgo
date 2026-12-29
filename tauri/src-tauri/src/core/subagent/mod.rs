//! 子代理：隔离上下文的只读深度调研执行器。
//!
//! 对齐 Reasonix 的 `read_subagent_result` 思想：子代理用独立的 request_id
//! 与独立上下文（独立 ActiveSkillState / 检索命中收集器）执行，只把有界摘要
//! 返回父链，完整输出存入 `AppState.subagent_results` 供
//! `read_subagent_result` 分页按需读取——父链上下文不被调研过程污染，
//! 大范围调研不会撑爆主对话窗口。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::Manager;
use tokio_util::sync::CancellationToken;

use crate::core::agent::KbSearchConfig;
use crate::core::skill::activation::ActiveSkillState;

/// 子代理执行模式（P1-9：写型子代理 + 并行派发）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentMode {
    /// 只读调研：白名单 = 检索 + 读类工具，无写操作、无审批
    ReadOnly,
    /// 写型执行：白名单 = 只读集 + edit/delete，**强制挂载审批门**
    /// （每次写操作仍需用户确认，fail-closed；审批门未启用时回退只读，防无确认写）
    Write,
}

/// 子代理只读工具白名单：检索 + 读类工具。
///
/// 明确不含：
/// - `edit` / `delete`：写操作（只读子代理做调研，天然绕过审批弹窗）
/// - `remember` / `forget`：记忆写操作（子代理不得污染全局记忆）
/// - `activate_skill` / `deactivate_skill`：技能激活（子代理不共享父链技能态）
/// - `pomodoro`：前端交互工具（子代理无人机交互界面）
/// - `deep_research` / `read_subagent_result` / `spawn_subagent` / `parallel_research`：
///   防无限递归嵌套
///
/// 注意：子代理的 system prompt 就是 `rag_agent.md`，其中要求"大文档先 md_outline /
/// 用 read_section 精读"。这些读类工具必须在这里登记，否则子代理会拿到
/// "工具不存在"——指令与工具集对不上。
pub fn read_only_tool_set() -> HashSet<String> {
    [
        "kb_search", "code_lookup", "read", "grep", "ls", "glob", "git_status", "git_diff", "git_log", "git_show", "git_refs", "webfetch",
        "web_search", "search_memory",
        // 大文档结构读：只读，无副作用
        "md_outline", "read_section", "read_relevant", "read_document",
        // 知识资产查询：只读，无副作用（书签/GitHub 星标）
        "search_github_stars", "get_github_star",
        // 邮件只读查询：子代理可以读，但不能发送/写草稿
        "mail_accounts", "mail_list", "mail_search", "mail_get", "mail_related_docs",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// 写型子代理工具白名单：只读集 + edit/delete/write + 结构写工具。
///
/// 写操作经审批门确认；`remember`/`forget` 仍排除（记忆写入仅主链负责，
/// 避免子代理未经用户感知地污染全局记忆）。
pub fn write_tool_set() -> HashSet<String> {
    let mut set = read_only_tool_set();
    set.insert("edit".to_string());
    set.insert("delete".to_string());
    set.insert("write".to_string());
    set.insert("multi_edit".to_string());
    set.insert("git_commit".to_string());
    set.insert("git_checkout".to_string());
    // 结构写工具与 edit 同风险级别，同样走审批门
    set.insert("replace_section".to_string());
    set.insert("insert_after_heading".to_string());
    set.insert("apply_patch".to_string());
    // 知识库文件组织（移动/复制/目录）同样属于写操作，必须走审批门
    set.insert("move".to_string());
    set.insert("copy".to_string());
    set.insert("mkdir".to_string());
    set.insert("rmdir".to_string());
    set
}

// 子代理摘要字符预算见 crate::core::agent::limits（SUBAGENT_SUMMARY_CHARS）
pub use crate::core::agent::limits::SUBAGENT_SUMMARY_CHARS;

/// 子代理执行规格
pub struct SubagentSpec {
    /// 独立 request_id（工具调用轨迹/事件隔离的关键）
    pub request_id: String,
    /// 任务描述（作为子代理的唯一 user 消息）
    pub task: String,
    /// 轮次上限
    pub max_turns: usize,
    /// 返回父链的摘要字符预算
    pub summary_chars: usize,
    /// 墙钟上限（秒）；超时按失败收尾，避免子代理无限挂起
    pub timeout_secs: u64,
    /// token 预算（累计 completion tokens；超限标记失败并提示）
    pub max_total_tokens: u32,
    /// 执行模式：只读调研 / 写型执行（写型强制审批门）
    pub mode: SubagentMode,
}

/// 子代理执行结果
/// 可续跑子代理的轻量记录（P1-3）。
///
/// 完整输出仍在 `AppState.subagent_results`；这里保存续跑所需的原任务、上一轮摘要
/// 与状态，避免把大段输出重复塞进内存。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SubagentRecord {
    pub id: String,
    /// 面向任务页的展示标题（普通任务=task；续跑=“续跑 · 追加指令”）
    pub title: String,
    /// 续跑提示词种子/完整任务描述（内部字段，不直接作为任务页标题）
    pub task: String,
    pub mode: String,
    pub summary: String,
    pub turns_used: u32,
    pub status: String,
    /// 所属会话；空字符串表示无会话上下文
    #[serde(default)]
    pub session_id: String,
    /// 所属知识库规范路径
    #[serde(default)]
    pub dir_path: String,
    /// 续跑来源任务
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
}

static SUBAGENT_RECORDS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, SubagentRecord>>,
> = std::sync::OnceLock::new();

fn records() -> &'static std::sync::Mutex<std::collections::HashMap<String, SubagentRecord>> {
    SUBAGENT_RECORDS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

static SUBAGENT_EVENTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<crate::core::r#loop::PersistedEvent>>>,
> = std::sync::OnceLock::new();

static SUBAGENT_CANCELS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, CancellationToken>>,
> = std::sync::OnceLock::new();

fn cancels() -> &'static std::sync::Mutex<std::collections::HashMap<String, CancellationToken>> {
    SUBAGENT_CANCELS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 注册运行中子代理的取消令牌；控制台“中断”据此真正停止执行。
pub fn register_cancel(id: &str, token: CancellationToken) {
    if let Ok(mut map) = cancels().lock() {
        map.insert(id.to_string(), token);
    }
}

pub fn unregister_cancel(id: &str) {
    if let Ok(mut map) = cancels().lock() {
        map.remove(id);
    }
}

fn event_store(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<crate::core::r#loop::PersistedEvent>>>
{
    SUBAGENT_EVENTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 保存事件日志（与 record 同生命周期；最多 32 条）。
/// 保守上限：单条事件日志 >64MB 不存（续跑自动回退摘要），总内存也受 256MB 约束。
pub fn remember_events(id: &str, events: Vec<crate::core::r#loop::PersistedEvent>) {
    const MAX_EVENT_BYTES: usize = 64 * 1024 * 1024;
    const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
    let size = format!("{events:?}").len();
    if size > MAX_EVENT_BYTES {
        log::warn!(
            "[subagent] 事件日志过大，跳过事件级续跑 id={} approx_bytes={}",
            id,
            size
        );
        return;
    }
    let mut map = event_store().lock().unwrap_or_else(|e| e.into_inner());
    let mut total: usize = map.values().map(|v| format!("{v:?}").len()).sum();
    while (map.len() >= 32 && !map.contains_key(id)) || total.saturating_add(size) > MAX_TOTAL_BYTES {
        if let Some(oldest) = map.keys().next().cloned() {
            if let Some(removed) = map.remove(&oldest) {
                total = total.saturating_sub(format!("{removed:?}").len());
            }
        } else {
            break;
        }
    }
    map.insert(id.to_string(), events);
}

pub fn get_events(id: &str) -> Option<Vec<crate::core::r#loop::PersistedEvent>> {
    event_store().lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

pub const MAX_SUBAGENT_RECORDS: usize = 32;

/// 规范化子代理作用域目录（项目 DB 与内存记录共用同一口径）。
pub fn normalize_scope_dir(dir_path: &str) -> String {
    crate::core::db::global::sanitize_kb_dir(dir_path)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| dir_path.trim().to_string())
}

/// 保存/更新子代理记录（最多 32 条；超限优先淘汰最旧的终态记录，running 不淘汰）。
pub fn remember(record: SubagentRecord) {
    let mut map = records().lock().unwrap_or_else(|e| e.into_inner());
    remember_into(&mut map, record);
}

/// 记录淘汰策略的纯函数部分：独立出来便于单测，不依赖全局注册表。
fn remember_into(
    map: &mut std::collections::HashMap<String, SubagentRecord>,
    record: SubagentRecord,
) {
    if map.len() >= MAX_SUBAGENT_RECORDS && !map.contains_key(&record.id) {
        if let Some(oldest) = map
            .values()
            .filter(|r| r.status != "running")
            .min_by_key(|r| r.updated_at)
            .map(|r| r.id.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(record.id.clone(), record);
}

pub fn get_record(id: &str) -> Option<SubagentRecord> {
    records().lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

#[cfg(test)]
pub fn list_records() -> Vec<SubagentRecord> {
    let mut all: Vec<_> = records()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    all.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    all
}

/// 当前进程内、当前项目与会话匹配的记录（Agent 工具侧运行态视图）。
pub fn list_records_for_scope(session_id: &str, dir_path: &str) -> Vec<SubagentRecord> {
    if session_id.trim().is_empty() {
        return Vec::new();
    }
    let scope = normalize_scope_dir(dir_path);
    let mut all: Vec<_> = records()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|r| r.session_id == session_id && r.dir_path == scope)
        .cloned()
        .collect();
    all.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    all
}

/// 当前进程内的单条记录；返回前校验作用域，避免跨会话拿到同 id（理论上 id 唯一）。
pub fn get_record_for_scope(
    id: &str,
    session_id: &str,
    dir_path: &str,
) -> Option<SubagentRecord> {
    let rec = get_record(id)?;
    let scope = normalize_scope_dir(dir_path);
    if rec.session_id == session_id && rec.dir_path == scope {
        Some(rec)
    } else {
        None
    }
}

/// 会话删除时清理当前进程内的子代理记录、事件与取消令牌。
pub fn forget_session(session_id: &str) {
    let ids: Vec<String> = {
        let map = records().lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .filter(|r| r.session_id == session_id)
            .map(|r| r.id.clone())
            .collect()
    };
    if ids.is_empty() {
        return;
    }
    if let Ok(mut map) = cancels().lock() {
        for id in &ids {
            if let Some(token) = map.remove(id) {
                token.cancel();
            }
        }
    }
    if let Ok(mut map) = records().lock() {
        for id in &ids {
            map.remove(id);
        }
    }
    if let Ok(mut map) = event_store().lock() {
        for id in &ids {
            map.remove(id);
        }
    }
}

/// 标记中断；仅 running 可中断，续跑时拒绝已中断的记录。
pub fn mark_interrupted(id: &str) -> bool {
    let found = {
        let mut map = records().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(record) = map.get_mut(id) {
            if record.status != "running" {
                false
            } else {
                let now = now_secs();
                record.status = "interrupted".into();
                record.updated_at = now;
                record.finished_at = Some(now);
                true
            }
        } else {
            false
        }
    };
    if found {
        if let Ok(map) = cancels().lock() {
            if let Some(token) = map.get(id) {
                token.cancel();
            }
        }
    }
    found
}
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct SubagentOutcome {
    /// 有界摘要（≤ summary_chars，父链直接消费）
    pub summary: String,
    /// 完整输出（存 AppState 供 read_subagent_result 分页读取）
    pub full_output: String,
    /// 流是否失败
    pub failed: bool,
    /// 实际消耗轮次（用于续跑预算）
    pub turns_used: u32,
    /// 累计 token 用量（用于 per-agent 预算）
    pub usage: Option<crate::core::r#loop::TokenUsage>,
    /// 本次子代理的完整事件日志（用于事件级续跑）
    pub events: Vec<crate::core::r#loop::PersistedEvent>,
}

/// RAII 清理：确保子代理结束后（无论正常返回还是被父链取消级联 drop）
/// 都清理工具总线，避免 sub-* request_id 的事件桶残留在全局 ToolCallBus
/// （总线虽有 MAX_TRACKED_REQUESTS=64 容量兜底，及时清理仍更干净）。
struct ToolBusGuard {
    request_id: String,
}

impl ToolBusGuard {
    fn new(request_id: &str) -> Self {
        Self {
            request_id: request_id.to_string(),
        }
    }
}

impl Drop for ToolBusGuard {
    fn drop(&mut self) {
        crate::core::agent::tools::tool_call_bus().clear(&self.request_id);
    }
}

/// 子代理执行器（无状态；单一职责：构造只读 Agent 并跑完一次流式调研）。
pub struct SubagentRunner;

impl SubagentRunner {
    /// 执行一次只读调研子代理（v3：自研 LoopAgent 内核，替代 rig）。
    ///
    /// `adapter` / `search_config` / `base_rules` 由调用方（deep_research 工具闭包）
    /// 从 AppState 组装；本类型不依赖任何命令层代码。
    ///
    /// 取消传播：LoopAgent::turn 内偏置 select! 优先响应取消，工具调度器同样感知
    /// cancel token；父链取消后子代理不会成为孤儿任务。
    pub async fn run(
        adapter: Arc<dyn crate::core::r#loop::LlmAdapter>,
        search_config: KbSearchConfig,
        base_rules: String,
        spec: &SubagentSpec,
    ) -> SubagentOutcome {
        Self::run_inner(adapter, search_config, base_rules, spec, None).await
    }

    /// P1-3：事件级续跑——把上次子代理的完整事件日志装回新 Agent，再追加 followup turn。
    pub async fn run_continued(
        adapter: Arc<dyn crate::core::r#loop::LlmAdapter>,
        search_config: KbSearchConfig,
        base_rules: String,
        spec: &SubagentSpec,
        prior_events: Vec<crate::core::r#loop::PersistedEvent>,
    ) -> SubagentOutcome {
        Self::run_inner(adapter, search_config, base_rules, spec, Some(prior_events)).await
    }

    async fn run_inner(
        adapter: Arc<dyn crate::core::r#loop::LlmAdapter>,
        search_config: KbSearchConfig,
        mut base_rules: String,
        spec: &SubagentSpec,
        prior_events: Option<Vec<crate::core::r#loop::PersistedEvent>>,
    ) -> SubagentOutcome {
        // 独立上下文：新的 request_id、空技能激活态、独立检索命中收集器
        let mut sub_cfg = search_config;
        // 子代理的工具事件用独立 request_id，但审批/交互/审计必须归属父任务与
        // 真实会话，否则“本会话允许”、停止联动、waiting_on 与治理事件都会挂到伪 ID。
        let parent_request_id = sub_cfg.request_id.clone();
        let parent_session_id = sub_cfg.session_id.clone();
        sub_cfg.request_id = spec.request_id.clone();
        sub_cfg.skill_state = Arc::new(ActiveSkillState::new());
        sub_cfg.search_sink = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        sub_cfg.skill_id = None;
        // P0-8：子代理关闭技能软门禁——工具白名单已在注册表层过滤（只读/写型集合），
        // 技能声明类工具（kb_search 等）无需技能激活即可执行；若继承主对话的
        // skill_gating=true，空技能态（allowed_tools()==None）会误判为「未激活」并
        // 返回引导，导致子代理丧失检索能力。
        sub_cfg.skill_gating = false;

        // 按模式选择工具白名单：只读（调研）或写型（编辑/删除，挂审批门）
        let whitelist = match spec.mode {
            SubagentMode::ReadOnly => read_only_tool_set(),
            SubagentMode::Write => write_tool_set(),
        };
        // 写型子代理强制审批门（来自 AppState）；审批门未启用时回退只读白名单，
        // 防止无用户确认的写操作（fail-safe：宁可少做，不可无确认地改文件）。
        let approval_gate: Option<Arc<crate::core::approval::ApprovalGate>> = match spec.mode {
            SubagentMode::Write => {
                let gate = sub_cfg
                    .app_handle
                    .state::<crate::AppState>()
                    .approval_gate
                    .clone();
                if gate.is_none() {
                    log::warn!(
                        "[subagent] 写型子代理但审批门未启用，回退只读白名单 request_id={}",
                        spec.request_id
                    );
                }
                gate
            }
            SubagentMode::ReadOnly => None,
        };
        let effective_whitelist = match spec.mode {
            SubagentMode::ReadOnly => whitelist,
            SubagentMode::Write => {
                if approval_gate.is_some() {
                    whitelist
                } else {
                    read_only_tool_set()
                }
            }
        };

        // 新内核执行：LoopAgent + 迁移工具注册表（按白名单过滤）+ 审批门（写型）+ 事件 sink。
        // 子代理不带技能 Hook（注册表白名单已过滤，对齐 rig 版 narrow_tools=false 语义）。
        let cancel = sub_cfg.cancel.clone().unwrap_or_else(CancellationToken::new);
        let full_registry = crate::core::agent::loop_tools::build_loop_tool_registry(sub_cfg.clone());
        let registry =
            crate::core::agent::loop_tools::filter_registry(&full_registry, &effective_whitelist);
        // 自动继承当前可见长期记忆（top-3/预算；全局开关与 pinned 规则由注入辅助函数统一处理）。
        // memory_enabled 继承父链会话开关，避免会话关闭记忆后子代理仍自动注入。
        if sub_cfg.memory_enabled {
            let memory_state = sub_cfg.app_handle.state::<crate::AppState>();
            let memory_block = crate::commands::llm::memory_injection_block(
                &sub_cfg.app_handle,
                memory_state.inner(),
                &spec.task,
                &sub_cfg.dir_path,
                "subagent",
                &spec.request_id,
                &sub_cfg.session_id,
            )
            .await;
            if !memory_block.is_empty() {
                base_rules.push_str("\n\n");
                base_rules.push_str(&memory_block);
            }
        }
        let config = crate::core::r#loop::LoopConfig::new(spec.max_turns, base_rules);
        let mut agent = crate::core::r#loop::LoopAgent::new(adapter, config, &spec.request_id);
        if let Some(prior) = prior_events {
            agent.replace_session(crate::core::r#loop::Session::from_events(
                &spec.request_id,
                prior,
            ));
        }
        agent.set_tools(Arc::new(registry));
        agent.set_sink(Arc::new(
            crate::core::agent::loop_tools::BusToolEventSink::new(sub_cfg.clone())
                .with_governance_request_id(parent_request_id.clone()),
        ));
        if let Some(gate) = approval_gate {
            agent.add_hook(Arc::new(
                crate::core::agent::loop_hooks::ApprovalHook::new(gate, sub_cfg.dir_path.clone())
                    .with_ledger(
                        Some(parent_request_id.clone()),
                        Some(parent_session_id.clone()),
                    ),
            ));
        }

        log::info!(
            "[subagent] 开始调研 request_id={} task_len={} max_turns={}",
            spec.request_id,
            spec.task.len(),
            spec.max_turns
        );
        let sub_start = std::time::Instant::now();
        crate::core::trace::stage_start(&spec.request_id, "subagent", &format!("task_len={}", spec.task.len()));

        // 注册清理 guard：正常路径 return 前手动 clear 一次（幂等），
        // 被父链取消 drop 时由 Drop 兜底清理。
        let _bus_guard = ToolBusGuard::new(&spec.request_id);

        let mut full = String::new();
        let mut failed = false;
        let timeout = tokio::time::sleep(std::time::Duration::from_secs(spec.timeout_secs.max(1)));
        tokio::pin!(timeout);
        let mut on_event = |ev| {
            if let crate::core::r#loop::LoopEvent::Delta(t) = ev {
                full.push_str(&t);
            }
        };
        let outcome = tokio::select! {
            outcome = agent.turn(
                &spec.request_id,
                crate::core::r#loop::LlmMessage::text(
                    crate::core::r#loop::LlmRole::User,
                    spec.task.clone(),
                ),
                cancel,
                &mut on_event,
            ) => outcome,
            _ = &mut timeout => {
                failed = true;
                log::warn!("[subagent] 超时 request_id={} timeout_secs={}", spec.request_id, spec.timeout_secs);
                crate::core::r#loop::TurnOutcome::Failed {
                    content: full.clone(),
                    usage: None,
                    turns_used: 0,
                    err: crate::core::r#loop::LoopError::Internal(format!(
                        "子代理超时（>{}s）", spec.timeout_secs
                    )),
                }
            }
        };
        let over_token_budget = outcome
            .usage()
            .map(|u| u.completion_tokens > spec.max_total_tokens)
            .unwrap_or(false);
        if over_token_budget {
            failed = true;
            log::warn!(
                "[subagent] token 预算超限 request_id={} used={:?} budget={}",
                spec.request_id,
                outcome.usage().map(|u| u.completion_tokens),
                spec.max_total_tokens
            );
        }
        match &outcome {
            crate::core::r#loop::TurnOutcome::Failed { err, .. } => {
                failed = true;
                log::warn!("[subagent] 调研失败 request_id={} err={}", spec.request_id, err);
            }
            crate::core::r#loop::TurnOutcome::Cancelled { .. } => {
                failed = true;
                log::info!("[subagent] 调研被父链取消 request_id={}", spec.request_id);
            }
            _ => {}
        }

        // 正常路径手动清理（幂等；被取消 drop 时由 ToolBusGuard::drop 兜底）
        crate::core::agent::tools::tool_call_bus().clear(&spec.request_id);

        let summary = if full.trim().is_empty() {
            if failed {
                "调研未能完成（模型调用失败或被取消），请重试或检查 LLM 配置。".to_string()
            } else {
                "(子代理未产生输出)".to_string()
            }
        } else if failed {
            // 部分输出 + 流中断：明确标注，避免与返回头部 failed=true 语义矛盾
            format!(
                "（调研在生成过程中中断，以下为已产出的部分内容）\n\n{}",
                truncate_chars(&full, spec.summary_chars)
            )
        } else {
            truncate_chars(&full, spec.summary_chars)
        };
        // P1-13：子代理输出（可能源自不可信文档）回传父链前做提示注入防护，
        // 命中可疑指令时包裹并提示忽略（不裁剪，可审计）
        let mut summary = crate::core::security::wrap_suspicious(&summary);
        if over_token_budget {
            summary.push_str(&format!(
                "\n\n（子代理 token 预算已超限：{} / {}，结果可能不完整）",
                outcome.usage().map(|u| u.completion_tokens).unwrap_or(0),
                spec.max_total_tokens
            ));
        }
        crate::core::trace::stage_end(
            &spec.request_id,
            "subagent",
            if failed { "error" } else { "ok" },
            sub_start.elapsed().as_millis() as u64,
            &format!("full_chars={} summary_chars={}", full.len(), summary.len()),
        );
        // 子代理 trace 事件不转发前端（主链按主 request_id drain），及时清理防残留；
        // 被父链取消 drop 时由 TraceBus 容量治理（MAX_TRACKED_TRACES）兜底。
        crate::core::trace::trace_bus().clear(&spec.request_id);
        log::info!(
            "[subagent] 调研完成 request_id={} full_chars={} summary_chars={} failed={}",
            spec.request_id,
            full.len(),
            summary.len(),
            failed
        );

        let events = agent.session().events().to_vec();
        SubagentOutcome {
            summary,
            full_output: full,
            failed,
            turns_used: outcome.turns_used(),
            usage: outcome.usage().cloned(),
            events,
        }
    }
}

/// 有界 LRU 结果存储：子代理完整输出按"最近访问"淘汰（最多保留 `max` 条）。
///
/// 用单调递增访问序号实现 LRU（纯内存、无时间依赖、可单测）：
/// - `insert`：写入并记访问序；新 id 且已达上限时淘汰访问序最旧的一条
/// - `get`：读取并刷新访问序
/// - 相比"满则清空"，LRU 保留最近使用的结果，`read_subagent_result` 更不易失效
pub struct LruResultStore {
    map: Mutex<HashMap<String, (u64, String)>>,
    seq: AtomicU64,
    max: usize,
}

impl LruResultStore {
    pub fn new(max: usize) -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(0),
            max,
        }
    }

    /// 写入结果；新 id 且已达上限时淘汰最久未访问的一条。
    pub fn insert(&self, id: String, text: String) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.map.lock() {
            if !map.contains_key(&id) && map.len() >= self.max {
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (s, _))| *s)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
            map.insert(id, (seq, text));
        }
    }

    /// 读取并刷新访问序（LRU 语义）。
    pub fn get(&self, id: &str) -> Option<String> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.map.lock() {
            match map.get_mut(id) {
                Some(entry) => {
                    entry.0 = seq;
                    Some(entry.1.clone())
                }
                None => None,
            }
        } else {
            None
        }
    }

    /// 当前条目数（测试/观测用）。
    pub fn len(&self) -> usize {
        self.map.lock().map(|m| m.len()).unwrap_or(0)
    }
}

/// 按字符数安全截断（不切 UTF-8 边界）。
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n\n…(已截断，完整结果可用 read_subagent_result 分页读取)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_registry_remembers_and_interrupts() {
        let id = format!("sub-test-{}", std::process::id());
        remember(SubagentRecord {
            id: id.clone(),
            title: "调研 X".into(),
            task: "调研 X".into(),
            mode: "readonly".into(),
            summary: "已完成一半".into(),
            turns_used: 3,
            status: "running".into(),
            session_id: String::new(),
            dir_path: String::new(),
            parent_id: None,
            created_at: now_secs(),
            updated_at: now_secs(),
            finished_at: None,
        });
        let got = get_record(&id).expect("记录应存在");
        assert_eq!(got.turns_used, 3);
        assert!(list_records().iter().any(|r| r.id == id));
        assert!(mark_interrupted(&id));
        assert_eq!(get_record(&id).unwrap().status, "interrupted");
        remember_events(
            &id,
            vec![crate::core::r#loop::PersistedEvent {
                seq: 0,
                event: crate::core::r#loop::SessionEvent::TurnStart { turn: 1 },
            }],
        );
        assert_eq!(get_events(&id).unwrap().len(), 1);
    }

    #[test]
    fn interrupt_cancels_running_token() {
        let id = format!("sub-cancel-{}", std::process::id());
        remember(SubagentRecord {
            id: id.clone(),
            title: "running".into(),
            task: "running".into(),
            mode: "readonly".into(),
            summary: String::new(),
            turns_used: 0,
            status: "running".into(),
            session_id: String::new(),
            dir_path: String::new(),
            parent_id: None,
            created_at: now_secs(),
            updated_at: now_secs(),
            finished_at: None,
        });
        let token = CancellationToken::new();
        register_cancel(&id, token.clone());
        assert!(mark_interrupted(&id));
        assert!(token.is_cancelled(), "中断必须取消运行中的子代理");
        assert_eq!(get_record(&id).unwrap().status, "interrupted");
        unregister_cancel(&id);
    }

    #[test]
    fn read_only_tool_set_excludes_writes_and_recursion() {
        let set = read_only_tool_set();
        assert!(set.contains("kb_search"));
        assert!(set.contains("code_lookup"));
        assert!(set.contains("read"));
        assert!(set.contains("grep"));
        assert!(set.contains("ls"));
        assert!(set.contains("git_status"));
        assert!(!set.contains("edit"), "只读子代理不得包含 edit");
        assert!(!set.contains("delete"), "只读子代理不得包含 delete");
        assert!(!set.contains("activate_skill"), "不得包含技能激活");
        assert!(!set.contains("deactivate_skill"), "不得包含技能激活");
        assert!(!set.contains("pomodoro"), "不得包含前端交互工具");
        assert!(!set.contains("deep_research"), "防无限递归");
        assert!(!set.contains("read_subagent_result"), "防无限递归");
        // rag_agent.md 要求大文档走结构工具：只读子代理必须能用（否则指令与工具集冲突）
        assert!(set.contains("md_outline"), "结构读工具必须可用");
        assert!(set.contains("read_section"));
        assert!(set.contains("read_relevant"));
        assert!(!set.contains("replace_section"), "只读子代理不得包含结构写工具");
        assert!(!set.contains("apply_patch"), "只读子代理不得包含补丁工具");
    }

    #[test]
    fn write_tool_set_includes_edits_and_excludes_recursion() {
        let set = write_tool_set();
        // 写型：只读集 + edit/delete/write/multi_edit/git_commit/git_checkout + 结构写工具
        assert!(set.contains("edit"));
        assert!(set.contains("delete"));
        assert!(set.contains("write"));
        assert!(set.contains("multi_edit"));
        assert!(set.contains("git_commit"));
        assert!(set.contains("git_checkout"));
        assert!(set.contains("replace_section"));
        assert!(set.contains("insert_after_heading"));
        assert!(set.contains("apply_patch"));
        assert!(set.contains("read"));
        assert!(set.contains("grep"));
        // 递归子代理与记忆写操作仍排除
        assert!(!set.contains("spawn_subagent"), "防无限递归");
        assert!(!set.contains("parallel_research"), "防无限递归");
        assert!(!set.contains("deep_research"), "防无限递归");
        assert!(!set.contains("read_subagent_result"), "防无限递归");
        assert!(!set.contains("remember"), "记忆写仅主链负责");
        assert!(!set.contains("forget"), "记忆写仅主链负责");
        assert!(!set.contains("update_memory"), "记忆写仅主链负责");
        // 写型 = 只读 ∪ {edit, delete, write, multi_edit, git_commit, git_checkout, 结构写}
        let expected: HashSet<String> = {
            let mut s = read_only_tool_set();
            s.insert("edit".to_string());
            s.insert("delete".to_string());
            s.insert("write".to_string());
            s.insert("multi_edit".to_string());
            s.insert("git_commit".to_string());
            s.insert("git_checkout".to_string());
            s.insert("replace_section".to_string());
            s.insert("insert_after_heading".to_string());
            s.insert("apply_patch".to_string());
            s.insert("move".to_string());
            s.insert("copy".to_string());
            s.insert("mkdir".to_string());
            s.insert("rmdir".to_string());
            s
        };
        assert_eq!(set, expected);
    }

    #[test]
    fn truncate_chars_safe_and_bounded() {
        let s = "你好".repeat(100);
        let t = truncate_chars(&s, 50);
        assert!(t.starts_with("你好"));
        assert!(t.ends_with("…(已截断，完整结果可用 read_subagent_result 分页读取)"));
        // 短文本不截断
        assert_eq!(truncate_chars("abc", 100), "abc");
    }

    #[test]
    fn lru_store_evicts_oldest_and_refreshes_on_get() {
        let s = LruResultStore::new(2);
        s.insert("a".into(), "A".into());
        s.insert("b".into(), "B".into());
        assert_eq!(s.len(), 2);
        // 读取 a 刷新其访问序
        assert_eq!(s.get("a"), Some("A".into()));
        // 插入 c 应淘汰 b（最久未访问）
        s.insert("c".into(), "C".into());
        assert_eq!(s.get("b"), None, "应淘汰最久未访问的 b");
        assert_eq!(s.get("a"), Some("A".into()));
        assert_eq!(s.get("c"), Some("C".into()));
        // 更新已存在 id 不淘汰
        s.insert("a".into(), "A2".into());
        assert_eq!(s.get("a"), Some("A2".into()));
        assert_eq!(s.get("c"), Some("C".into()));
        assert_eq!(s.len(), 2);
    }

    fn test_record(id: &str, session: &str, dir: &str, status: &str, updated_at: u64) -> SubagentRecord {
        SubagentRecord {
            id: id.to_string(),
            title: format!("title-{id}"),
            task: format!("task-{id}"),
            mode: "readonly".into(),
            summary: format!("summary-{id}"),
            turns_used: 1,
            status: status.to_string(),
            session_id: session.to_string(),
            dir_path: dir.to_string(),
            parent_id: None,
            created_at: updated_at,
            updated_at,
            finished_at: if status == "running" { None } else { Some(updated_at) },
        }
    }

    #[test]
    fn scope_queries_filter_by_session_and_project_dir() {
        let dir_a = tempfile::tempdir().expect("tempdir a");
        let dir_b = tempfile::tempdir().expect("tempdir b");
        let raw_a = dir_a.path().to_str().expect("path a");
        let raw_b = dir_b.path().to_str().expect("path b");
        let norm_a = normalize_scope_dir(raw_a);
        let norm_b = normalize_scope_dir(raw_b);
        let sid_a = format!("scope-a-{}", std::process::id());
        let sid_b = format!("scope-b-{}", std::process::id());

        let id_a1 = format!("{sid_a}-1");
        let id_a2 = format!("{sid_a}-2");
        let id_a_other_dir = format!("{sid_a}-other-dir");
        let id_b1 = format!("{sid_b}-1");
        remember(test_record(&id_a1, &sid_a, &norm_a, "completed", 10));
        remember(test_record(&id_a2, &sid_a, &norm_a, "completed", 30));
        remember(test_record(&id_a_other_dir, &sid_a, &norm_b, "completed", 40));
        remember(test_record(&id_b1, &sid_b, &norm_a, "completed", 20));

        let list = list_records_for_scope(&sid_a, raw_a);
        let ids: Vec<&str> = list.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec![id_a2.as_str(), id_a1.as_str()], "只返回会话+项目匹配项且按更新时间倒序");
        assert!(list_records_for_scope("", raw_a).is_empty(), "无会话上下文不返回任务");
        assert!(get_record_for_scope(&id_a1, &sid_a, raw_a).is_some());
        assert!(get_record_for_scope(&id_a1, &sid_b, raw_a).is_none(), "跨会话拒绝");
        assert!(get_record_for_scope(&id_a_other_dir, &sid_a, raw_a).is_none(), "同会话不同项目拒绝");
        assert!(get_record_for_scope(&id_b1, &sid_a, raw_a).is_none(), "不得串会话读取");
        assert!(get_record_for_scope("no-such-id", &sid_a, raw_a).is_none());

        forget_session(&sid_a);
        forget_session(&sid_b);
    }

    #[test]
    fn forget_session_removes_only_its_records_and_events() {
        let sid_a = format!("forget-a-{}", std::process::id());
        let sid_b = format!("forget-b-{}", std::process::id());
        let id_a = format!("{sid_a}-task");
        let id_b = format!("{sid_b}-task");
        remember(test_record(&id_a, &sid_a, "", "completed", 1));
        remember(test_record(&id_b, &sid_b, "", "completed", 2));
        let one = |seq| vec![crate::core::r#loop::PersistedEvent {
            seq,
            event: crate::core::r#loop::SessionEvent::TurnStart { turn: 1 },
        }];
        remember_events(&id_a, one(1));
        remember_events(&id_b, one(2));

        forget_session(&sid_a);
        assert!(get_record(&id_a).is_none(), "删除会话应释放内存记录");
        assert!(get_events(&id_a).is_none(), "删除会话应释放事件快照");
        assert!(get_record(&id_b).is_some(), "其它会话记录不得被误删");
        assert!(get_events(&id_b).is_some(), "其它会话事件不得被误删");
        forget_session(&sid_b);
        assert!(get_record(&id_b).is_none());
        assert!(get_events(&id_b).is_none());
    }

    #[test]
    fn remember_eviction_never_drops_running_records() {
        let mut map = std::collections::HashMap::new();
        for i in 0..MAX_SUBAGENT_RECORDS {
            remember_into(
                &mut map,
                test_record(&format!("run-{i}"), "evict-session", "", "running", i as u64),
            );
        }
        // 全是 running：没有可淘汰项，插入终态记录后暂时多一条。
        remember_into(&mut map, test_record("done-old", "evict-session", "", "completed", 1));
        assert_eq!(map.len(), MAX_SUBAGENT_RECORDS + 1);
        assert!(map.contains_key("done-old"));

        // 再次超限时只淘汰最旧终态记录，不淘汰任何 running。
        remember_into(&mut map, test_record("run-new", "evict-session", "", "running", 999));
        assert!(!map.contains_key("done-old"), "应淘汰最旧的终态记录");
        assert!(map.contains_key("run-new"));
        for i in 0..MAX_SUBAGENT_RECORDS {
            assert!(map.contains_key(&format!("run-{i}")), "running 记录 {i} 不得被淘汰");
        }
        assert_eq!(map.len(), MAX_SUBAGENT_RECORDS + 1);
    }

    #[test]
    fn mark_interrupted_only_accepts_running_records() {
        let sid = format!("interrupt-only-running-{}", std::process::id());
        let done_id = format!("{sid}-done");
        let run_id = format!("{sid}-run");
        remember(test_record(&done_id, &sid, "", "completed", 10));
        remember(test_record(&run_id, &sid, "", "running", 20));

        assert!(!mark_interrupted(&done_id), "终态任务不可被标记中断");
        assert_eq!(get_record(&done_id).unwrap().status, "completed");
        assert!(mark_interrupted(&run_id));
        let interrupted = get_record(&run_id).unwrap();
        assert_eq!(interrupted.status, "interrupted");
        assert!(interrupted.finished_at.is_some());
        assert!(!mark_interrupted(&run_id), "已中断任务再次中断应返回 false");
        forget_session(&sid);
    }
}
