//! Dashboard 快捷面板聚合命令（D1）。

use tauri::AppHandle;

use crate::services::dashboard::{self, AgentOverviewSnapshot, DashboardQuickSnapshot};

/// 一次 IPC 返回 Dashboard 左卡片全部数据。
///
/// `dir_blacklist` / `file_blacklist` 与 Dashboard 扫描使用同一套全局规则，
/// 由前端传入，保证「最近新增」与目录扫描的忽略范围一致。
#[tauri::command]
pub async fn dashboard_quick_overview(
    app: AppHandle,
    dir_path: String,
    force_refresh: Option<bool>,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
) -> Result<DashboardQuickSnapshot, String> {
    let dir_blacklist = dir_blacklist.unwrap_or_default();
    let file_blacklist = file_blacklist.unwrap_or_default();
    dashboard::gather(
        &app,
        &dir_path,
        force_refresh.unwrap_or(false),
        &dir_blacklist,
        &file_blacklist,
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
