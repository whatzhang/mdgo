//! Thin Tauri adapter for the backend-owned view snapshot.
//!
//! No scanning, sorting, filtering or aggregation logic lives here: these
//! commands only translate IPC parameters and delegate to `core::scan_view`.

use tauri::State;

use crate::core::scan_view::{
    DashboardStatsDto, DirTreeDto, FileMetaDto, FilePageDto, FileQuery, FileSearchHitDto,
    RootStatusDto, TreeChildDto, TreeChildrenDto, TreeSubtreeDto,
};
use crate::AppState;

#[tauri::command]
pub async fn scan_ensure_root(
    state: State<'_, AppState>,
    root_path: String,
    force: Option<bool>,
) -> Result<RootStatusDto, String> {
    state
        .scan_service
        .ensure(&root_path, force.unwrap_or(false))
        .await
}

#[tauri::command]
pub fn scan_set_visibility_rules(
    state: State<'_, AppState>,
    root_path: String,
    dir_blacklist: Vec<String>,
    file_blacklist: Vec<String>,
) -> Result<(), String> {
    state
        .scan_service
        .set_visibility_rules(&root_path, &dir_blacklist, &file_blacklist)
}

#[tauri::command]
pub fn scan_reset_active(state: State<'_, AppState>) {
    state.scan_service.reset_active();
}

#[tauri::command]
pub fn scan_status(
    state: State<'_, AppState>,
    root_path: String,
) -> Result<RootStatusDto, String> {
    state.scan_service.status(&root_path)
}

#[tauri::command]
pub fn scan_tree_children(
    state: State<'_, AppState>,
    root_path: String,
    dir_path: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<TreeChildrenDto, String> {
    state.scan_service.tree_children(
        &root_path,
        dir_path.as_deref(),
        offset,
        limit,
    )
}

#[tauri::command]
pub fn scan_tree_subtree(
    state: State<'_, AppState>,
    root_path: String,
    dir_path: Option<String>,
    max_depth: Option<usize>,
) -> Result<TreeSubtreeDto, String> {
    state
        .scan_service
        .tree_subtree(&root_path, dir_path.as_deref(), max_depth)
}

#[tauri::command]
pub fn scan_directory_tree(
    state: State<'_, AppState>,
    root_path: String,
) -> Result<DirTreeDto, String> {
    state.scan_service.directory_tree(&root_path)
}

#[tauri::command]
pub fn scan_query_files(
    state: State<'_, AppState>,
    root_path: String,
    query: FileQuery,
) -> Result<FilePageDto, String> {
    state.scan_service.query_files(&root_path, &query)
}

#[tauri::command]
pub fn scan_search_files(
    state: State<'_, AppState>,
    root_path: String,
    keyword: String,
    limit: Option<usize>,
) -> Result<Vec<FileSearchHitDto>, String> {
    state.scan_service.search_files(&root_path, &keyword, limit)
}

#[tauri::command]
pub fn scan_file_metas(
    state: State<'_, AppState>,
    root_path: String,
    paths: Vec<String>,
) -> Result<Vec<FileMetaDto>, String> {
    state.scan_service.file_metas(&root_path, &paths)
}

#[tauri::command]
pub fn scan_pick_random_file(
    state: State<'_, AppState>,
    root_path: String,
    dir_path: Option<String>,
    extensions: Option<Vec<String>>,
    exclude_dirs: Option<Vec<String>>,
    seed: Option<u64>,
) -> Result<Option<TreeChildDto>, String> {
    state.scan_service.pick_random_file(
        &root_path,
        dir_path.as_deref(),
        extensions.as_deref(),
        exclude_dirs.as_deref(),
        seed.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
        }),
    )
}

#[tauri::command]
pub fn scan_dashboard_stats(
    state: State<'_, AppState>,
    root_path: String,
) -> Result<DashboardStatsDto, String> {
    state.scan_service.dashboard_stats(&root_path)
}

#[tauri::command]
pub fn scan_mtime_date_counts(
    state: State<'_, AppState>,
    root_path: String,
) -> Result<std::collections::BTreeMap<String, u64>, String> {
    state.scan_service.mtime_date_counts(&root_path)
}
