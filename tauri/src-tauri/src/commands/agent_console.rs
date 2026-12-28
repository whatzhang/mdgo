//! Agent console commands (P1-3/P1-7/P1-9/P1-10 frontend bridge).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde::Serialize;
use tauri::Emitter;
use tauri::State;

use crate::AppState;

static WORKFLOW_CANCELS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, tokio_util::sync::CancellationToken>>,
> = std::sync::OnceLock::new();

fn workflow_cancels(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, tokio_util::sync::CancellationToken>>
{
    WORKFLOW_CANCELS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[derive(Debug, Serialize)]
pub struct EvalRunDto {
    pub session_id: String,
    pub scenario: String,
    pub passed: bool,
    pub detail: String,
    pub created_at: i64,
}

/// 控制台任务列表的稳定 DTO：不暴露内部提示词、目录等字段。
#[derive(Debug, Clone, Serialize)]
pub struct SubagentTaskView {
    pub id: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub turns_used: u32,
    pub summary: String,
    pub updated_at: u64,
}

/// Workflow 单个任务的终态。控制台据此恢复最终状态，不依赖进度事件是否全部送达。
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowTaskResult {
    pub phase_index: usize,
    pub task_index: usize,
    /// completed / failed / cancelled / pending
    pub status: String,
    pub summary: String,
    pub subagent_id: Option<String>,
}

/// Workflow 运行的终态结果：invoke 返回值本身就是终态权威，事件仅用于实时进度。
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowRunResult {
    pub run_id: String,
    pub output: String,
    pub cancelled: bool,
    pub failed_tasks: usize,
    pub total_tasks: usize,
    pub tasks: Vec<WorkflowTaskResult>,
}

impl SubagentTaskView {
    fn from_record(record: &crate::core::subagent::SubagentRecord) -> Self {
        Self {
            id: record.id.clone(),
            parent_id: record.parent_id.clone(),
            title: record.title.clone(),
            mode: record.mode.clone(),
            status: record.status.clone(),
            turns_used: record.turns_used,
            summary: record.summary.clone(),
            updated_at: record.updated_at,
        }
    }
}

#[tauri::command]
pub fn goal_get(session_id: String) -> Option<crate::core::agent::goal::Goal> {
    crate::core::agent::goal::get(&session_id)
}

#[tauri::command]
pub fn goal_create(
    state: State<'_, AppState>,
    session_id: String,
    objective: String,
    max_rounds: Option<u32>,
    dir_path: Option<String>,
) -> crate::core::agent::goal::Goal {
    let goal = crate::core::agent::goal::create(&session_id, &objective, max_rounds.unwrap_or(10));
    persist_goal(&state, dir_path.as_deref(), &session_id);
    goal
}

#[tauri::command]
pub fn goal_complete(
    state: State<'_, AppState>,
    session_id: String,
    dir_path: Option<String>,
) -> Option<crate::core::agent::goal::Goal> {
    let goal = crate::core::agent::goal::complete(&session_id);
    persist_goal(&state, dir_path.as_deref(), &session_id);
    goal
}

#[tauri::command]
pub fn goal_pause(
    state: State<'_, AppState>,
    session_id: String,
    dir_path: Option<String>,
) -> Option<crate::core::agent::goal::Goal> {
    let goal = crate::core::agent::goal::pause(&session_id);
    persist_goal(&state, dir_path.as_deref(), &session_id);
    goal
}

#[tauri::command]
pub fn goal_resume(
    state: State<'_, AppState>,
    session_id: String,
    dir_path: Option<String>,
) -> Option<crate::core::agent::goal::Goal> {
    let goal = crate::core::agent::goal::resume(&session_id);
    persist_goal(&state, dir_path.as_deref(), &session_id);
    goal
}

#[tauri::command]
pub fn goal_update(
    state: State<'_, AppState>,
    session_id: String,
    objective: Option<String>,
    max_rounds: Option<u32>,
    dir_path: Option<String>,
) -> Option<crate::core::agent::goal::Goal> {
    let goal = crate::core::agent::goal::update(
        &session_id,
        objective.as_deref(),
        max_rounds,
    );
    persist_goal(&state, dir_path.as_deref(), &session_id);
    goal
}

fn persist_goal(state: &AppState, dir_path: Option<&str>, session_id: &str) {
    let (Some(dir), Some(json)) = (dir_path, crate::core::agent::goal::snapshot_json(session_id))
    else {
        return;
    };
    let Ok(store) = state.get_chat_store(dir) else {
        return;
    };
    let event = crate::core::r#loop::SessionEvent::GoalChanged { goal_json: json };
    if let Err(e) = store.append_session_events(session_id, &[(0, &event)]) {
        log::warn!("[goal] 持久化 goal 快照失败 session={} err={}", session_id, e);
    }
}

/// 当前会话 todo 快照（P1-4）；JSON `[[done,text]]`，无则 null。
#[tauri::command]
pub fn todo_get(session_id: String) -> Option<String> {
    crate::core::agent::tools::todo_snapshot_json(&session_id)
}

/// 读取会话最近一次已批准计划（P1-4），供控制台查看/说明“本轮沿用的是哪份计划”。
#[tauri::command]
pub fn plan_get(
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
) -> Result<Option<serde_json::Value>, String> {
    let store = state.get_chat_store(&dir_path)?;
    let events = store.load_session_events(&session_id)?;
    let latest = events.iter().rev().find_map(|(_, e)| match e {
        crate::core::r#loop::SessionEvent::PlanChanged { plan_json } => Some(plan_json.clone()),
        _ => None,
    });
    Ok(latest.and_then(|json| serde_json::from_str(&json).ok()))
}

const SUBAGENT_TASK_VIEW_LIMIT: usize = 200;

/// 当前项目 + 当前会话的子代理任务：持久化账本 + 当前进程内存合并（内存更新鲜）。
#[tauri::command]
pub async fn subagent_list(
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
) -> Result<Vec<SubagentTaskView>, String> {
    if session_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let store = state.get_chat_store(&dir_path)?;
    let sid_for_db = session_id.clone();
    let db_rows = tokio::task::spawn_blocking(move || {
        store.list_subagent_tasks(&sid_for_db, SUBAGENT_TASK_VIEW_LIMIT)
    })
    .await
    .map_err(|e| format!("子代理任务查询任务失败: {}", e))??;

    let mut merged: HashMap<String, SubagentTaskView> = HashMap::new();
    for record in db_rows {
        merged.insert(record.id.clone(), SubagentTaskView::from_record(&record));
    }
    for record in crate::core::subagent::list_records_for_scope(&session_id, &dir_path) {
        merged.insert(record.id.clone(), SubagentTaskView::from_record(&record));
    }
    let mut items: Vec<SubagentTaskView> = merged.into_values().collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
    items.truncate(SUBAGENT_TASK_VIEW_LIMIT);
    Ok(items)
}

/// 仅允许中断当前项目/当前会话中处于 running 的任务；跨作用域操作无效。
#[tauri::command]
pub fn subagent_interrupt(
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
    subagent_id: String,
) -> Result<bool, String> {
    let Some(record) = crate::core::subagent::get_record_for_scope(
        &subagent_id,
        &session_id,
        &dir_path,
    ) else {
        return Ok(false);
    };
    if record.status != "running" {
        return Ok(false);
    }
    if !crate::core::subagent::mark_interrupted(&subagent_id) {
        return Ok(false);
    }
    // 立即持久化中断态，轮询时不依赖最终收尾事件是否及时到达；失败不回滚真实取消。
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(store) = state.get_chat_store(&dir_path) {
        if let Err(e) = store.mark_subagent_task_interrupted(&subagent_id, now) {
            log::warn!(
                "[agent-console] 持久化子代理中断态失败 id={} err={}",
                subagent_id,
                e
            );
        }
    }
    Ok(true)
}

/// 从控制台续跑子代理（P1-3）；复用与 Agent 工具相同的只读子代理管线。
#[tauri::command]
pub async fn subagent_followup(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
    subagent_id: String,
    message: String,
    max_turns: Option<usize>,
) -> Result<String, String> {
    let cfg = build_console_config(&app, &state, dir_path, session_id);
    let (new_id, outcome) = crate::core::agent::tools::followup_subagent_impl(
        &cfg,
        &subagent_id,
        &message,
        max_turns.unwrap_or(12),
    )
    .await?;
    Ok(format!(
        "子代理续跑完成(new_subagent_id={new_id}, failed={})\n\n{}",
        outcome.failed, outcome.summary
    ))
}

/// 控制台 Workflow 严格校验：拒绝任何空 task，避免下标错位。
fn validate_console_workflow_spec(spec: &serde_json::Value) -> Result<(), String> {
    let phases = spec
        .get("phases")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "phases 必须是非空数组".to_string())?;
    if phases.is_empty() {
        return Err("phases 不能为空".into());
    }
    if phases.len() > 5 {
        return Err("phases 最多 5 个".into());
    }
    for (pi, phase) in phases.iter().enumerate() {
        let tasks = phase
            .get("tasks")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("阶段 {} 的 tasks 必须是数组", pi + 1))?;
        if tasks.is_empty() {
            return Err(format!("阶段 {} 至少需要一个任务", pi + 1));
        }
        if tasks.len() > 4 {
            return Err(format!("阶段 {} 最多 4 个任务", pi + 1));
        }
        for (ti, task) in tasks.iter().enumerate() {
            if !task.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false) {
                return Err(format!("阶段 {} 的第 {} 个任务不能为空", pi + 1, ti + 1));
            }
        }
    }
    Ok(())
}

/// 控制台手动运行 workflow（P1-9）；与模型工具 `workflow_run` 共用同一实现。
#[tauri::command]
pub async fn workflow_run_console(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
    spec: serde_json::Value,
    run_id: Option<String>,
) -> Result<WorkflowRunResult, String> {
    // 控制台命令严格拒绝空白任务：此前 WorkflowSpec::parse 会静默过滤空 task，
    // 导致前端按原始下标回填进度时错位。Agent 工具仍使用 parse 的宽容语义。
    validate_console_workflow_spec(&spec)?;
    let parsed = crate::core::agent::workflow::WorkflowSpec::parse(&spec)?;
    let run_id = run_id.unwrap_or_else(|| format!("wf-{}", uuid::Uuid::new_v4()));
    let cfg = build_console_config(&app, &state, dir_path, session_id);
    let cancel = tokio_util::sync::CancellationToken::new();
    {
        let mut map = workflow_cancels()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.insert(run_id.clone(), cancel.clone());
    }

    let phase_count = parsed.phases.len();
    let total_tasks = parsed.task_count();
    let completed_counter = Arc::new(AtomicUsize::new(0));
    let failed_counter = Arc::new(AtomicUsize::new(0));
    let mut out = format!("workflow 完成：{}（{} phases）\n", parsed.name, phase_count);
    let mut task_results: HashMap<(usize, usize), WorkflowTaskResult> = HashMap::new();

    for (phase_index, phase) in parsed.phases.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let _ = app.emit(
            "workflow:progress",
            serde_json::json!({
                "run_id": run_id,
                "status": "phase_started",
                "phase_index": phase_index,
                "phase_count": phase_count,
                "phase_name": phase.name,
                "total_tasks": total_tasks,
                "completed_tasks": completed_counter.load(Ordering::Relaxed),
                "failed_tasks": failed_counter.load(Ordering::Relaxed),
            }),
        );

        let mut futs = Vec::new();
        for (task_index, task) in phase.tasks.iter().enumerate() {
            let app_task = app.clone();
            let run_id_task = run_id.clone();
            let cfg_task = cfg.clone();
            let token_task = cancel.clone();
            let completed_task_counter = Arc::clone(&completed_counter);
            let failed_task_counter = Arc::clone(&failed_counter);
            let task_text = task.clone();
            let phase_name = phase.name.clone();
            let _ = app.emit(
                "workflow:progress",
                serde_json::json!({
                    "run_id": run_id,
                    "status": "task_running",
                    "phase_index": phase_index,
                    "phase_count": phase_count,
                    "phase_name": phase_name,
                    "task_index": task_index,
                    "task": task_text,
                    "completed_tasks": completed_counter.load(Ordering::Relaxed),
                    "failed_tasks": failed_counter.load(Ordering::Relaxed),
                }),
            );
            futs.push(async move {
                let mut run_cfg = cfg_task;
                run_cfg.cancel = Some(token_task);
                let result = crate::core::agent::tools::run_subagent_impl(
                    &run_cfg,
                    task_text.clone(),
                    crate::core::subagent::SubagentMode::ReadOnly,
                    12,
                )
                .await;
                let summary = match &result {
                    Ok((_, o)) => o.summary.clone(),
                    Err(e) => e.clone(),
                };
                let failed = match &result {
                    Ok((_, o)) => o.failed,
                    Err(_) => true,
                };
                completed_task_counter.fetch_add(1, Ordering::Relaxed);
                if failed {
                    failed_task_counter.fetch_add(1, Ordering::Relaxed);
                }
                let status = if failed { "task_failed" } else { "task_completed" };
                let _ = app_task.emit(
                    "workflow:progress",
                    serde_json::json!({
                        "run_id": run_id_task,
                        "status": status,
                        "phase_index": phase_index,
                        "phase_count": phase_count,
                        "phase_name": phase_name,
                        "task_index": task_index,
                        "task": task_text,
                        "summary": summary,
                        "subagent_id": result.as_ref().ok().map(|(id, _)| id.clone()),
                        "completed_tasks": completed_task_counter.load(Ordering::Relaxed),
                        "failed_tasks": failed_task_counter.load(Ordering::Relaxed),
                    }),
                );
                (task_text, result)
            });
        }

        let results = futures::future::join_all(futs).await;
        out.push_str(&format!("\n## phase: {}\n", phase.name));
        for (task_index, (task, result)) in results.into_iter().enumerate() {
            let (status, summary, subagent_id) = match &result {
                Ok((id, outcome)) => (
                    if outcome.failed { "failed" } else { "completed" }.to_string(),
                    outcome.summary.clone(),
                    Some(id.clone()),
                ),
                Err(e) => ("failed".to_string(), e.clone(), None),
            };
            task_results.insert(
                (phase_index, task_index),
                WorkflowTaskResult {
                    phase_index,
                    task_index,
                    status,
                    summary,
                    subagent_id,
                },
            );
            match result {
                Ok((id, outcome)) => {
                    out.push_str(&format!(
                        "- task={} subagent_id={} failed={}\n  {}\n",
                        task,
                        id,
                        outcome.failed,
                        outcome.summary.replace('\n', "\n  ")
                    ));
                }
                Err(e) => {
                    out.push_str(&format!("- task={} 失败: {e}\n", task));
                }
            }
        }
        let _ = app.emit(
            "workflow:progress",
            serde_json::json!({
                "run_id": run_id,
                "status": "phase_completed",
                "phase_index": phase_index,
                "phase_count": phase_count,
                "phase_name": phase.name,
                "completed_tasks": completed_counter.load(Ordering::Relaxed),
                "failed_tasks": failed_counter.load(Ordering::Relaxed),
            }),
        );
    }

    let cancelled = cancel.is_cancelled();
    if cancelled {
        out.push_str("\n[workflow 已取消]\n");
    }
    // 未被执行的阶段/任务明确返回 cancelled（取消）或 pending（异常中断时由前端按失败收敛）。
    let mut tasks = Vec::with_capacity(total_tasks);
    for (phase_index, phase) in parsed.phases.iter().enumerate() {
        for task_index in 0..phase.tasks.len() {
            if let Some(done) = task_results.remove(&(phase_index, task_index)) {
                tasks.push(done);
            } else {
                tasks.push(WorkflowTaskResult {
                    phase_index,
                    task_index,
                    status: if cancelled { "cancelled" } else { "pending" }.to_string(),
                    summary: String::new(),
                    subagent_id: None,
                });
            }
        }
    }
    let failed_tasks = tasks.iter().filter(|t| t.status == "failed").count();
    let _ = app.emit(
        "workflow:done",
        serde_json::json!({
            "run_id": run_id,
            "output": out,
            "cancelled": cancelled,
            "failed_tasks": failed_tasks,
        }),
    );
    if let Ok(mut map) = workflow_cancels().lock() {
        map.remove(&run_id);
    }
    Ok(WorkflowRunResult {
        run_id,
        output: out,
        cancelled,
        failed_tasks,
        total_tasks,
        tasks,
    })
}

#[tauri::command]
pub fn workflow_cancel(run_id: String) -> bool {
    let Some(token) = workflow_cancels()
        .lock()
        .ok()
        .and_then(|map| map.get(&run_id).cloned())
    else {
        return false;
    };
    token.cancel();
    true
}

fn build_console_config(
    app: &tauri::AppHandle,
    state: &AppState,
    dir_path: String,
    session_id: String,
) -> crate::core::agent::KbSearchConfig {
    let indexer_cfg = state.config_store.read();
    let dir_blacklist = indexer_cfg.dir_blacklist.clone();
    let file_blacklist = indexer_cfg.file_blacklist.clone();
    let ignore_matcher = std::sync::Arc::new(crate::core::db::utils::IgnoreMatcher::new(
        &dir_blacklist,
        &file_blacklist,
    ));
    crate::core::agent::KbSearchConfig {
        dir_path,
        dir_blacklist,
        file_blacklist,
        ignore_matcher,
        indexer: state.indexer.clone(),
        default_top_k: 10,
        request_id: format!("sub-follow-{}", uuid::Uuid::new_v4()),
        session_id,
        min_score: 0.3,
        rerank_min_score: 0.2,
        max_context_docs: 4,
        max_chunks_per_doc: 3,
        skill_id: None,
        skill_state: std::sync::Arc::new(
            crate::core::skill::activation::ActiveSkillState::new(),
        ),
        skill_gating: false,
        skill_bases: Vec::new(),
        skill_registry: state.skill_registry.clone(),
        search_sink: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        app_handle: app.clone(),
        cancel: None,
        memory_enabled: true,
    }
}

#[tauri::command]
pub fn agent_eval_history(
    state: State<'_, AppState>,
    dir_path: String,
    limit: Option<usize>,
) -> Result<Vec<EvalRunDto>, String> {
    let store = state.get_chat_store(&dir_path)?;
    let rows = store.recent_eval_outcomes(limit.unwrap_or(50).clamp(1, 500))?;
    Ok(rows
        .into_iter()
        .map(|(session_id, scenario, passed, detail, created_at)| EvalRunDto {
            session_id,
            scenario,
            passed,
            detail,
            created_at,
        })
        .collect())
}

#[cfg(test)]
mod workflow_spec_validation_tests {
    use super::validate_console_workflow_spec;
    use serde_json::json;

    fn valid_spec() -> serde_json::Value {
        json!({
            "name": "资料调研",
            "phases": [
                { "name": "并行收集", "tasks": ["收集背景", "收集风险"] },
                { "name": "汇总", "tasks": ["输出结论"] }
            ]
        })
    }

    #[test]
    fn accepts_valid_spec_at_exact_limits() {
        let spec = json!({
            "name": "边界",
            "phases": (0..5).map(|p| json!({
                "name": format!("阶段 {}", p + 1),
                "tasks": (0..4).map(|t| json!(format!("任务 {}:{}", p, t))).collect::<Vec<_>>()
            })).collect::<Vec<_>>()
        });
        assert!(validate_console_workflow_spec(&spec).is_ok());
        assert!(validate_console_workflow_spec(&valid_spec()).is_ok());
    }

    #[test]
    fn rejects_missing_empty_or_too_many_phases() {
        assert!(validate_console_workflow_spec(&json!({ "name": "x" })).is_err());
        assert!(validate_console_workflow_spec(&json!({ "phases": "not-array" })).is_err());
        assert!(validate_console_workflow_spec(&json!({ "phases": [] })).is_err());
        let six = json!({
            "phases": (0..6).map(|p| json!({ "name": format!("p{p}"), "tasks": ["任务"] })).collect::<Vec<_>>()
        });
        assert!(validate_console_workflow_spec(&six).is_err(), "超过 5 个阶段必须拒绝");
    }

    #[test]
    fn rejects_empty_whitespace_and_non_string_tasks_instead_of_filtering() {
        // 这些任务会被 WorkflowSpec::parse 静默过滤；控制台命令必须在解析前拒绝，避免下标错位。
        for bad in [json!(""), json!("   "), json!(123), json!(null), json!({"text": "x"})] {
            let spec = json!({ "name": "x", "phases": [{ "name": "p1", "tasks": ["合法任务", bad] }] });
            assert!(validate_console_workflow_spec(&spec).is_err(), "非法任务必须拒绝: {bad}");
        }
        let no_tasks = json!({ "name": "x", "phases": [{ "name": "p1", "tasks": [] }] });
        assert!(validate_console_workflow_spec(&no_tasks).is_err());
        let too_many = json!({
            "name": "x",
            "phases": [{ "name": "p1", "tasks": ["a", "b", "c", "d", "e"] }]
        });
        assert!(validate_console_workflow_spec(&too_many).is_err(), "每阶段最多 4 个任务");
        let bad_tasks_shape = json!({ "name": "x", "phases": [{ "name": "p1", "tasks": "任务" }] });
        assert!(validate_console_workflow_spec(&bad_tasks_shape).is_err());
    }
}
