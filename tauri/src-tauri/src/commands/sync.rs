use tauri::AppHandle;

use crate::core::sync::types::{
    CreateTaskInput, GoogleAuthView, GoogleDriveLink, SyncSnapshot, UpdateTaskInput,
};
use crate::core::sync::manager;

#[tauri::command]
pub async fn sync_get_state(app: AppHandle, dir_path: String) -> Result<SyncSnapshot, String> {
    manager(&app).state(&dir_path)
}

#[tauri::command]
pub async fn sync_create_task(
    app: AppHandle,
    dir_path: String,
    input: CreateTaskInput,
) -> Result<SyncSnapshot, String> {
    manager(&app).create_task(&dir_path, input).await
}

#[tauri::command]
pub async fn sync_rebind_task(
    app: AppHandle,
    dir_path: String,
    root_path: String,
) -> Result<SyncSnapshot, String> {
    manager(&app).rebind_task(&dir_path, &root_path).await
}

#[tauri::command]
pub async fn sync_reconfigure_task(
    app: AppHandle,
    dir_path: String,
    input: CreateTaskInput,
) -> Result<SyncSnapshot, String> {
    manager(&app).reconfigure_task(&dir_path, input).await
}

#[tauri::command]
pub async fn sync_update_task(
    app: AppHandle,
    dir_path: String,
    input: UpdateTaskInput,
) -> Result<SyncSnapshot, String> {
    manager(&app).update_task(&dir_path, input).await
}

#[tauri::command]
pub async fn sync_remove_task(app: AppHandle, dir_path: String) -> Result<SyncSnapshot, String> {
    manager(&app).remove_task(&dir_path).await
}

#[tauri::command]
pub async fn sync_start(app: AppHandle, dir_path: String) -> Result<(), String> {
    log::info!("[云同步] 命令：开始同步（{dir_path}）");
    eprintln!("[云同步] 命令：开始同步");
    manager(&app).start(&dir_path).await
}

#[tauri::command]
pub async fn sync_cancel(app: AppHandle, dir_path: String) -> Result<(), String> {
    manager(&app).cancel(&dir_path);
    Ok(())
}

#[tauri::command]
pub async fn sync_google_auth_start(
    app: AppHandle,
    dir_path: String,
    task_id: String,
) -> Result<GoogleAuthView, String> {
    manager(&app).google_auth_start(&dir_path, &task_id).await
}

#[tauri::command]
pub fn sync_google_auth_state(
    app: AppHandle,
    dir_path: String,
    task_id: String,
) -> Result<GoogleAuthView, String> {
    manager(&app).google_auth_state(&dir_path, &task_id)
}

#[tauri::command]
pub fn sync_google_auth_cancel(
    app: AppHandle,
    dir_path: String,
    task_id: String,
) -> Result<GoogleAuthView, String> {
    manager(&app).google_auth_cancel(&dir_path, &task_id)
}

#[tauri::command]
pub async fn sync_google_drive_link(
    app: AppHandle,
    dir_path: String,
) -> Result<GoogleDriveLink, String> {
    manager(&app).google_drive_link(&dir_path).await
}
