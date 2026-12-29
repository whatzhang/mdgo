//! Agent 评测记录查询命令（原 `commands/agent_console.rs` 中与 Agent 控制台无关的
//! 唯一保留能力；目标 / 任务页 / Workflow 控制台命令已移除）。

use tauri::State;

use crate::AppState;

#[derive(Debug, serde::Serialize)]
pub struct EvalRunDto {
    pub session_id: String,
    pub scenario: String,
    pub passed: bool,
    pub detail: String,
    pub created_at: i64,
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
