//! Agent console commands (P1-3/P1-7/P1-9/P1-10 frontend bridge).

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

#[tauri::command]
pub fn subagent_list() -> Vec<crate::core::subagent::SubagentRecord> {
    crate::core::subagent::list_records()
}

#[tauri::command]
pub fn subagent_interrupt(subagent_id: String) -> bool {
    crate::core::subagent::mark_interrupted(&subagent_id)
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

/// 控制台手动运行 workflow（P1-9）；与模型工具 `workflow_run` 共用同一实现。
#[tauri::command]
pub async fn workflow_run_console(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
    spec: serde_json::Value,
    run_id: Option<String>,
) -> Result<String, String> {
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
    let mut completed_tasks = 0usize;
    let mut failed_tasks = 0usize;
    let mut out = format!("workflow 完成：{}（{} phases）\n", parsed.name, phase_count);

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
                "completed_tasks": completed_tasks,
                "failed_tasks": failed_tasks,
            }),
        );

        let mut futs = Vec::new();
        for (task_index, task) in phase.tasks.iter().enumerate() {
            let app_task = app.clone();
            let run_id_task = run_id.clone();
            let cfg_task = cfg.clone();
            let token_task = cancel.clone();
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
                    "completed_tasks": completed_tasks,
                    "failed_tasks": failed_tasks,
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
                        "completed_tasks": completed_tasks,
                        "failed_tasks": failed_tasks,
                    }),
                );
                (task_text, result)
            });
        }

        let results = futures::future::join_all(futs).await;
        out.push_str(&format!("\n## phase: {}\n", phase.name));
        for (task, result) in results {
            completed_tasks += 1;
            match result {
                Ok((id, outcome)) => {
                    if outcome.failed {
                        failed_tasks += 1;
                    }
                    out.push_str(&format!(
                        "- task={} subagent_id={} failed={}\n  {}\n",
                        task,
                        id,
                        outcome.failed,
                        outcome.summary.replace('\n', "\n  ")
                    ));
                }
                Err(e) => {
                    failed_tasks += 1;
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
                "completed_tasks": completed_tasks,
                "failed_tasks": failed_tasks,
            }),
        );
    }

    let cancelled = cancel.is_cancelled();
    if cancelled {
        out.push_str("\n[workflow 已取消]\n");
    }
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
    Ok(out)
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
