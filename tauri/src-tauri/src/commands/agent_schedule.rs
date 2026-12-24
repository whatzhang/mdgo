//! 定时 Agent 任务 IPC 命令（薄壳：参数校验/编解码 → 共享领域服务）。

use std::collections::HashSet;

use tauri::{AppHandle, Emitter, Manager, State};

use crate::core::agent_schedule::ops;
use crate::core::agent_schedule::store::AgentScheduleStore;
use crate::core::agent_schedule::{
    AgentScheduleNotification, AgentScheduleRun, AgentScheduleTask, AgentScheduleTaskCreate,
    AgentScheduleTaskPatch,
};

fn emit_changed(app: &AppHandle, task_id: Option<&str>, run_id: Option<&str>) {
    let _ = app.emit(
        "agent_schedule:changed",
        serde_json::json!({ "task_id": task_id, "run_id": run_id }),
    );
}

#[tauri::command]
pub async fn agent_schedule_allowed_tools(
    app: AppHandle,
    dir_path: String,
) -> Vec<crate::core::skill::AllowedToolInfo> {
    let mut seen = HashSet::new();
    let mut tools = Vec::new();
    let mut push = |key: String, label: String| {
        if seen.insert(key.clone()) {
            tools.push(crate::core::skill::AllowedToolInfo { key, label });
        }
    };
    for item in crate::core::skill::allowed_tools_info() {
        if !crate::core::agent_schedule::BANNED_SCHEDULED_TOOLS.contains(&item.key.as_str()) {
            push(item.key, item.label);
        }
    }
    for def in crate::core::agent::external_tools::load_external_tools_or_default() {
        push(def.name.clone(), format!("外部工具 · {}", def.name));
    }
    let state = app.state::<crate::AppState>();
    state.mcp.set_root(&dir_path).await;
    for info in state.mcp.list().await {
        if info.status != crate::core::mcp::STATUS_CONNECTED {
            continue;
        }
        if let Some(detail) = state.mcp.get(&info.name).await {
            for def in detail.tools {
                let key = crate::core::agent::loop_tools::mcp_tool_name(&info.name, &def.name);
                push(key, format!("MCP · {} / {}", info.name, def.name));
            }
        }
    }
    tools
}

/// 只读模式下仍可用的工具 key（schedule 为混合工具，由运行期按 action 裁决）。
#[tauri::command]
pub async fn agent_schedule_readonly_tools() -> Vec<String> {
    crate::core::skill::ALLOWED_TOOLS
        .iter()
        .filter(|tool| !crate::core::agent_schedule::BANNED_SCHEDULED_TOOLS.contains(tool))
        .filter(|tool| crate::core::agent_schedule::permission::is_read_only_capable(tool))
        .map(|tool| (*tool).to_string())
        .collect()
}

#[tauri::command]
pub async fn agent_schedule_list_tasks(
    store: State<'_, AgentScheduleStore>,
    dir_path: String,
) -> Result<Vec<AgentScheduleTask>, String> {
    store.list_tasks(&dir_path)
}

#[tauri::command]
pub async fn agent_schedule_get_task(
    store: State<'_, AgentScheduleStore>,
    task_id: String,
) -> Result<AgentScheduleTask, String> {
    store.get_task(&task_id)?.ok_or_else(|| "任务不存在".to_string())
}

#[tauri::command]
pub async fn agent_schedule_create_task(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    dir_path: String,
    input: AgentScheduleTaskCreate,
) -> Result<AgentScheduleTask, String> {
    let task = store.create_task(&dir_path, input)?;
    emit_changed(&app, Some(&task.id), None);
    Ok(task)
}

#[tauri::command]
pub async fn agent_schedule_update_task(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    task_id: String,
    input: AgentScheduleTaskPatch,
) -> Result<AgentScheduleTask, String> {
    let task = store.update_task(&task_id, input)?;
    emit_changed(&app, Some(&task.id), None);
    Ok(task)
}

#[tauri::command]
pub async fn agent_schedule_delete_task(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    task_id: String,
) -> Result<(), String> {
    crate::core::agent_schedule::scheduler::cancel_running_for_task(&task_id);
    store.soft_delete(&task_id)?;
    emit_changed(&app, Some(&task_id), None);
    Ok(())
}

#[tauri::command]
pub async fn agent_schedule_set_enabled(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    task_id: String,
    enabled: bool,
) -> Result<AgentScheduleTask, String> {
    let task = store.set_enabled(&task_id, enabled)?;
    emit_changed(&app, Some(&task_id), None);
    Ok(task)
}

#[tauri::command]
pub async fn agent_schedule_run_now(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    task_id: String,
) -> Result<AgentScheduleRun, String> {
    let run = ops::enqueue_manual(&store, &task_id)?;
    emit_changed(&app, Some(&task_id), Some(&run.id));
    Ok(run)
}

#[tauri::command]
pub async fn agent_schedule_retry_run(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    run_id: String,
) -> Result<AgentScheduleRun, String> {
    let run = ops::retry_run(&store, &run_id)?;
    emit_changed(&app, Some(&run.task_id), Some(&run.id));
    Ok(run)
}

#[tauri::command]
pub async fn agent_schedule_list_runs(
    store: State<'_, AgentScheduleStore>,
    dir_path: String,
    limit: Option<u32>,
) -> Result<Vec<AgentScheduleRun>, String> {
    store.list_runs(&dir_path, limit.unwrap_or(200) as usize)
}

#[tauri::command]
pub async fn agent_schedule_get_run(
    store: State<'_, AgentScheduleStore>,
    run_id: String,
) -> Result<AgentScheduleRun, String> {
    store.get_run(&run_id)?.ok_or_else(|| "运行记录不存在".to_string())
}

#[tauri::command]
pub async fn agent_schedule_delete_run(
    app: AppHandle,
    store: State<'_, AgentScheduleStore>,
    run_id: String,
) -> Result<(), String> {
    // 先查出 task_id，便于变更事件把列表刷新到对应任务
    let task_id = store
        .get_run(&run_id)?
        .ok_or_else(|| "运行记录不存在".to_string())?
        .task_id;
    store.delete_run(&run_id)?;
    emit_changed(&app, Some(&task_id), Some(&run_id));
    Ok(())
}

#[tauri::command]
pub async fn agent_schedule_run_notifications(
    store: State<'_, AgentScheduleStore>,
    run_id: String,
) -> Result<Vec<AgentScheduleNotification>, String> {
    store.notifications_for_run(&run_id)
}
