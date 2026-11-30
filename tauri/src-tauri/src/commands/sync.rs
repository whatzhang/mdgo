use tauri::AppHandle;

use crate::core::sync::types::{CreateTaskInput, SyncSnapshot, UpdateTaskInput};
use crate::core::sync::manager;

#[tauri::command]
pub async fn sync_get_state(app: AppHandle) -> Result<SyncSnapshot, String> {
    Ok(manager(&app).state())
}

#[tauri::command]
pub async fn sync_create_task(app: AppHandle, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
    manager(&app).create_task(input).await
}

#[tauri::command]
pub async fn sync_rebind_task(app: AppHandle, root_path: String) -> Result<SyncSnapshot, String> {
    manager(&app).rebind_task(&root_path).await
}

#[tauri::command]
pub async fn sync_reconfigure_task(app: AppHandle, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
    manager(&app).reconfigure_task(input).await
}

#[tauri::command]
pub async fn sync_update_task(app: AppHandle, input: UpdateTaskInput) -> Result<SyncSnapshot, String> {
    manager(&app).update_task(input).await
}

#[tauri::command]
pub async fn sync_remove_task(app: AppHandle) -> Result<SyncSnapshot, String> {
    manager(&app).remove_task().await
}

#[tauri::command]
pub async fn sync_start(app: AppHandle) -> Result<(), String> {
    log::info!("[云同步] 命令：开始同步");
    eprintln!("[云同步] 命令：开始同步");
    manager(&app).start().await
}

#[tauri::command]
pub async fn sync_cancel(app: AppHandle) -> Result<(), String> {
    manager(&app).cancel();
    Ok(())
}

#[tauri::command]
pub async fn sync_google_auth(app: AppHandle, task_id: String) -> Result<(), String> {
    manager(&app).google_auth(&task_id).await
}

#[tauri::command]
pub async fn sync_resolve_conflict(
    app: AppHandle,
    conflict_id: String,
    resolution: String,
) -> Result<SyncSnapshot, String> {
    manager(&app).resolve_conflict(&conflict_id, &resolution).await
}
