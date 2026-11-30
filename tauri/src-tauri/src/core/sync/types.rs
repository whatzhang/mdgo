use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 单个系统同步任务。一个文档库只允许存在一个。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTask {
    pub id: String,
    pub root_path: String,
    #[serde(default)]
    pub name: String,
    pub provider: String,
    pub account: String,
    pub remote_root: String,
    pub webdav_url: String,
    pub webdav_username: String,
    pub google_client_id: String,
    pub ignore_dirs: Vec<String>,
    pub ignore_files: Vec<String>,
    pub mode: String,
    pub paused: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SyncProgress {
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub current: String,
    pub uploaded: usize,
    pub downloaded: usize,
    pub conflicts: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConflict {
    pub id: String,
    pub rel_path: String,
    pub local_copy: String,
    pub remote_rev: String,
    pub created_at: i64,
    pub resolved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SyncRun {
    pub id: String,
    pub started_at: i64,
    pub finished_at: i64,
    #[serde(default)]
    pub duration_ms: i64,
    pub status: String,
    pub message: String,
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted: usize,
    pub conflicts: usize,
    pub skipped: usize,
    #[serde(default)]
    pub uploaded_files: Vec<String>,
    #[serde(default)]
    pub downloaded_files: Vec<String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub conflict_files: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncSnapshot {
    pub task: Option<SyncTask>,
    pub status: String,
    pub message: String,
    pub progress: SyncProgress,
    pub conflicts: Vec<SyncConflict>,
    pub history: Vec<SyncRun>,
    pub last_sync_at: i64,
    pub files_synced: usize,
    pub authorized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    pub kind: String, // file | dir
    pub local_hash: String,
    pub local_size: u64,
    pub local_mtime: i64,
    #[serde(default)]
    pub local_mtime_ns: u64,
    pub remote_rev: String,
    pub remote_id: String,
    pub remote_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SyncIndex {
    pub root_path: String,
    pub entries: HashMap<String, IndexEntry>,
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub rel_path: String,
    pub kind: String,
    pub size: u64,
    pub rev: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct LocalEntry {
    pub rel_path: String,
    pub kind: String,
    pub size: u64,
    pub mtime: i64,
    pub mtime_ns: u64,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTaskInput {
    pub root_path: String,
    pub name: Option<String>,
    pub provider: String,
    pub account: Option<String>,
    pub remote_root: String,
    pub webdav_url: Option<String>,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub ignore_dirs: Vec<String>,
    pub ignore_files: Vec<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateTaskInput {
    pub ignore_dirs: Option<Vec<String>>,
    pub ignore_files: Option<Vec<String>>,
    pub paused: Option<bool>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}
