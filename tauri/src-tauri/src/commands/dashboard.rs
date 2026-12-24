//! Dashboard 快捷面板聚合命令（D1）。

use tauri::AppHandle;

use crate::services::dashboard::{self, AgentOverviewSnapshot, DashboardQuickSnapshot};

/// 一次 IPC 返回 Dashboard 左卡片全部数据。
///
#[tauri::command]
pub async fn dashboard_quick_overview(
    app: AppHandle,
    dir_path: String,
    force_refresh: Option<bool>,
    force_creations_refresh: Option<bool>,
) -> Result<DashboardQuickSnapshot, String> {
    dashboard::gather(
        &app,
        &dir_path,
        force_refresh.unwrap_or(false),
        force_creations_refresh.unwrap_or(false),
    )
    .await
}

/// 一次 IPC 返回 Dashboard 右卡片（Agent 总览）全部数据。
#[tauri::command]
pub async fn dashboard_agent_overview(
    app: AppHandle,
    dir_path: String,
) -> Result<AgentOverviewSnapshot, String> {
    dashboard::gather_agent_overview(&app, &dir_path).await
}
