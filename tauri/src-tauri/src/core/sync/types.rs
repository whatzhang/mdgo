use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 同步方向：`local` = 单向同步（本地 → 云端，本地为源）；
/// `remote` = 反向同步（云端 → 本地，云端为源）。
/// 历史配置中的旧值（如 `merge`）在加载时统一迁移为 `local`。
pub const MODE_LOCAL: &str = "local";
pub const MODE_REMOTE: &str = "remote";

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
    /// 同步方向：local | remote（见 [`MODE_LOCAL`] / [`MODE_REMOTE`]）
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
    pub deleted: usize,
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
    pub skipped: usize,
    #[serde(default)]
    pub uploaded_files: Vec<String>,
    #[serde(default)]
    pub downloaded_files: Vec<String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncSnapshot {
    /// 快照所属知识库目录（规范化路径）；前端据此忽略其它知识库的事件
    pub dir_path: String,
    pub task: Option<SyncTask>,
    pub status: String,
    pub message: String,
    pub progress: SyncProgress,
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

/// Google OAuth 授权会话的可查询状态（供向导/设置页展示等待、失败与取消）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleAuthView {
    pub task_id: String,
    /// idle | pending | success | error | cancelled
    pub state: String,
    pub message: String,
    /// 仅 pending 时返回；用于「重新打开授权页面」
    pub auth_url: Option<String>,
}

impl GoogleAuthView {
    pub fn idle(task_id: &str) -> Self {
        Self {
            task_id: task_id.to_string(),
            state: "idle".to_string(),
            message: String::new(),
            auth_url: None,
        }
    }
}

/// 「打开云盘」目标：优先精确跳转到任务根文件夹，无法定位时回退到 Drive 首页。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleDriveLink {
    pub url: String,
    pub exact: bool,
}
