use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::core::sync::engine::EngineResult;
use crate::core::sync::remote::{GoogleClient, RemoteClient, RemoteProvider, WebDavClient};
use crate::core::sync::types::*;

pub mod engine;
pub mod ignore;
pub mod remote;
pub mod types;

static MANAGER: OnceLock<Arc<SyncManager>> = OnceLock::new();

pub fn manager(app: &AppHandle) -> Arc<SyncManager> {
    MANAGER
        .get_or_init(|| Arc::new(SyncManager::new(app.clone())))
        .clone()
}

struct Inner {
    task: Option<SyncTask>,
    status: String,
    message: String,
    progress: SyncProgress,
    conflicts: Vec<SyncConflict>,
    history: Vec<SyncRun>,
    last_sync_at: i64,
}

pub struct SyncManager {
    app: AppHandle,
    dir: PathBuf,
    inner: Mutex<Inner>,
    index: Mutex<SyncIndex>,
    cancel: Arc<AtomicBool>,
    running: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
}

impl SyncManager {
    pub fn new(app: AppHandle) -> Self {
        let dir = dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("mdgo")
            .join("sync");
        let _ = std::fs::create_dir_all(&dir);
        let task = read_json::<SyncTask>(&dir.join("task.json"));
        let index = read_json::<SyncIndex>(&dir.join("index.json")).unwrap_or_default();
        let history = read_json::<Vec<SyncRun>>(&dir.join("history.json")).unwrap_or_default();
        let conflicts = read_json::<Vec<SyncConflict>>(&dir.join("conflicts.json")).unwrap_or_default();
        Self {
            app,
            dir,
            inner: Mutex::new(Inner {
                task,
                status: "idle".into(),
                message: String::new(),
                progress: SyncProgress::default(),
                conflicts,
                history,
                last_sync_at: 0,
            }),
            index: Mutex::new(index),
            cancel: Arc::new(AtomicBool::new(false)),
            running: AtomicBool::new(false),
            run_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn snapshot(&self) -> SyncSnapshot {
        let (task, g_status, g_message, g_progress, g_conflicts, g_history, g_last) = {
            let g = self.inner.lock().unwrap();
            (
                g.task.clone(),
                g.status.clone(),
                g.message.clone(),
                g.progress.clone(),
                g.conflicts.clone(),
                g.history.clone(),
                g.last_sync_at,
            )
        };
        let authorized = task
            .as_ref()
            .map(|t| {
                if t.provider == "webdav" {
                    get_secret(&t.id, "webdav_password").is_ok()
                } else {
                    get_secret(&t.id, "google_tokens").is_ok()
                }
            })
            .unwrap_or(false);
        SyncSnapshot {
            task,
            status: g_status,
            message: g_message,
            progress: g_progress,
            conflicts: g_conflicts,
            history: g_history,
            last_sync_at: g_last,
            files_synced: self.index.lock().map(|i| i.entries.len()).unwrap_or(0),
            authorized,
        }
    }

    pub fn state(&self) -> SyncSnapshot {
        self.snapshot()
    }

    fn publish(&self) {
        let snapshot = self.snapshot();
        let _ = self.app.emit("sync://state", snapshot);
    }

    fn set_status(&self, status: &str, message: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.status = status.to_string();
            g.message = message.to_string();
        }
        self.publish();
    }

    fn save_task(&self) -> Result<(), String> {
        let task = self.inner.lock().map_err(|e| e.to_string())?.task.clone();
        match task {
            Some(task) => write_json(&self.dir.join("task.json"), &task),
            None => {
                let _ = std::fs::remove_file(self.dir.join("task.json"));
                Ok(())
            }
        }
    }

    fn save_index(&self) -> Result<(), String> {
        let index = self.index.lock().map_err(|e| e.to_string())?.clone();
        write_json(&self.dir.join("index.json"), &index)
    }

    fn save_conflicts(&self) -> Result<(), String> {
        let conflicts = self.inner.lock().map_err(|e| e.to_string())?.conflicts.clone();
        write_json(&self.dir.join("conflicts.json"), &conflicts)
    }

    fn save_history(&self) -> Result<(), String> {
        let history = self.inner.lock().map_err(|e| e.to_string())?.history.clone();
        write_json(&self.dir.join("history.json"), &history)
    }

    pub async fn create_task(&self, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
        if self.inner.lock().map_err(|e| e.to_string())?.task.is_some() {
            return Err("系统只允许一个同步任务；请先解除现有任务".into());
        }
        let root = input.root_path.trim().to_string();
        if root.is_empty() || !Path::new(&root).is_dir() {
            return Err("当前文档库路径无效".into());
        }
        let provider = input.provider.trim().to_lowercase();
        if provider != "webdav" && provider != "google" {
            return Err("不支持的云盘类型".into());
        }
        if input.remote_root.trim().is_empty() {
            return Err("请填写云端目标文件夹".into());
        }
        if input
            .remote_root
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        {
            return Err("云端文件夹路径不合法".into());
        }
        let id = format!("system_{}", uuid::Uuid::new_v4());
        let task = SyncTask {
            id: id.clone(),
            root_path: root.clone(),
            name: input
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    Path::new(&root)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("系统同步任务")
                        .to_string()
                }),
            provider: provider.clone(),
            account: input.account.unwrap_or_default(),
            remote_root: input.remote_root.trim().to_string(),
            webdav_url: input.webdav_url.unwrap_or_default(),
            webdav_username: input.webdav_username.unwrap_or_default(),
            google_client_id: input.google_client_id.unwrap_or_default(),
            ignore_dirs: uniq(input.ignore_dirs),
            ignore_files: uniq(input.ignore_files),
            mode: input.mode.unwrap_or_else(|| "merge".into()),
            paused: false,
            created_at: chrono::Utc::now().timestamp(),
        };
        if provider == "webdav" {
            if task.webdav_url.is_empty() {
                return Err("请填写 WebDAV 地址".into());
            }
            let password = input.webdav_password.unwrap_or_default();
            if password.is_empty() {
                return Err("请填写 WebDAV 密码".into());
            }
            set_secret(&id, "webdav_password", &password)?;
        } else {
            if task.google_client_id.is_empty() {
                return Err("请填写 Google OAuth Client ID".into());
            }
            let secret = input.google_client_secret.unwrap_or_default();
            if secret.is_empty() {
                return Err("请填写 Google OAuth Client Secret".into());
            }
            set_secret(&id, "google_client_secret", &secret)?;
        }
        {
            let mut g = self.inner.lock().map_err(|e| e.to_string())?;
            g.task = Some(task);
            g.status = "idle".into();
            g.message = "同步任务已创建，等待首次同步".into();
            g.conflicts.clear();
            g.progress = SyncProgress::default();
        }
        *self.index.lock().map_err(|e| e.to_string())? = SyncIndex {
            root_path: root,
            entries: Default::default(),
        };
        self.save_task()?;
        self.save_index()?;
        let _ = self.save_conflicts();
        self.publish();
        Ok(self.snapshot())
    }

    pub async fn reconfigure_task(&self, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
        let (task_id, old_provider, old_google_client_id) = {
            let g = self.inner.lock().map_err(|e| e.to_string())?;
            let task = g.task.as_ref().ok_or_else(|| "尚未创建同步任务".to_string())?;
            (task.id.clone(), task.provider.clone(), task.google_client_id.clone())
        };
        let root = input.root_path.trim().to_string();
        if root.is_empty() || !Path::new(&root).is_dir() {
            return Err("当前文档库路径无效".into());
        }
        let provider = input.provider.trim().to_lowercase();
        if provider != "webdav" && provider != "google" {
            return Err("不支持的云盘类型".into());
        }
        if input
            .remote_root
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        {
            return Err("云端文件夹路径不合法".into());
        }
        if provider == "webdav" {
            if input.webdav_url.as_deref().unwrap_or("").is_empty() {
                return Err("请填写 WebDAV 地址".into());
            }
            if let Some(password) = input.webdav_password.as_deref().filter(|p| !p.is_empty()) {
                set_secret(&task_id, "webdav_password", password)?;
            } else {
                get_secret(&task_id, "webdav_password")?;
            }
        } else {
            if input.google_client_id.as_deref().unwrap_or("").is_empty() {
                return Err("请填写 Google OAuth Client ID".into());
            }
            if let Some(secret) = input.google_client_secret.as_deref().filter(|p| !p.is_empty()) {
                set_secret(&task_id, "google_client_secret", secret)?;
            } else {
                get_secret(&task_id, "google_client_secret")?;
            }
            let new_client = input.google_client_id.clone().unwrap_or_default();
            if old_provider != "google" || old_google_client_id != new_client {
                delete_secret(&task_id, "google_tokens");
            }
        }
        {
            let mut g = self.inner.lock().map_err(|e| e.to_string())?;
            let task = g.task.as_mut().ok_or_else(|| "尚未创建同步任务".to_string())?;
            task.root_path = root.clone();
            task.name = input
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| task.name.clone());
            task.provider = provider.clone();
            task.account = input.account.unwrap_or_default();
            task.remote_root = input.remote_root.trim().to_string();
            task.webdav_url = input.webdav_url.unwrap_or_default();
            task.webdav_username = input.webdav_username.unwrap_or_default();
            task.google_client_id = input.google_client_id.unwrap_or_default();
            task.ignore_dirs = uniq(input.ignore_dirs);
            task.ignore_files = uniq(input.ignore_files);
            task.mode = input.mode.unwrap_or_else(|| "merge".into());
            task.paused = false;
            g.status = "idle".into();
            g.message = "同步设置已保存，等待手动同步".into();
            g.progress = SyncProgress::default();
            g.conflicts.clear();
        }
        *self.index.lock().map_err(|e| e.to_string())? = SyncIndex {
            root_path: root,
            entries: Default::default(),
        };
        self.save_task()?;
        self.save_index()?;
        let _ = self.save_conflicts();
        self.publish();
        Ok(self.snapshot())
    }

    pub async fn rebind_task(&self, root_path: &str) -> Result<SyncSnapshot, String> {
        let root = root_path.trim().to_string();
        if root.is_empty() || !Path::new(&root).is_dir() {
            return Err("当前文档库路径无效".into());
        }
        {
            let mut g = self.inner.lock().map_err(|e| e.to_string())?;
            let Some(task) = g.task.as_mut() else {
                return Err("尚未创建同步任务".into());
            };
            task.root_path = root.clone();
            g.status = "idle".into();
            g.message = "同步任务已重新绑定，等待首次同步".into();
            g.conflicts.clear();
            g.progress = SyncProgress::default();
        }
        *self.index.lock().map_err(|e| e.to_string())? = SyncIndex {
            root_path: root,
            entries: Default::default(),
        };
        self.save_task()?;
        self.save_index()?;
        let _ = self.save_conflicts();
        self.publish();
        Ok(self.snapshot())
    }

    pub async fn update_task(&self, input: UpdateTaskInput) -> Result<SyncSnapshot, String> {        {
            let mut g = self.inner.lock().map_err(|e| e.to_string())?;
            let Some(task) = g.task.as_mut() else {
                return Err("尚未创建同步任务".into());
            };
            if let Some(v) = input.ignore_dirs {
                task.ignore_dirs = uniq(v);
            }
            if let Some(v) = input.ignore_files {
                task.ignore_files = uniq(v);
            }
            if let Some(v) = input.paused {
                task.paused = v;
            }
            if let Some(v) = input.mode {
                task.mode = v;
            }
        }
        self.save_task()?;
        self.publish();
        Ok(self.snapshot())
    }

    pub async fn remove_task(&self) -> Result<SyncSnapshot, String> {
        if self.running.load(Ordering::Relaxed) {
            return Err("同步正在运行，请先取消".into());
        }
        let id = self.inner.lock().map_err(|e| e.to_string())?.task.as_ref().map(|t| t.id.clone());
        if let Some(id) = id {
            delete_secret(&id, "webdav_password");
            delete_secret(&id, "google_client_secret");
            delete_secret(&id, "google_tokens");
        }
        if let Ok(mut g) = self.inner.lock() {
            g.task = None;
            g.status = "idle".into();
            g.message = String::new();
            g.progress = SyncProgress::default();
            g.conflicts.clear();
            g.history.clear();
        }
        let _ = std::fs::remove_file(self.dir.join("task.json"));
        let _ = std::fs::remove_file(self.dir.join("index.json"));
        let _ = std::fs::remove_file(self.dir.join("conflicts.json"));
        let _ = self.save_history();
        self.publish();
        Ok(self.snapshot())
    }

    pub fn cancel(&self) {
        let running = self.running.load(Ordering::SeqCst);
        self.cancel.store(true, Ordering::Relaxed);
        log::info!("[云同步] 收到取消请求，运行中={running}");
        eprintln!("[云同步] 收到取消请求，运行中={running}");
        if running {
            self.set_status("cancelling", "正在取消同步…");
        }
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.running.swap(true, Ordering::SeqCst) {
            log::warn!("[云同步] 启动被拒绝：同步已在运行");
            return Err("同步已在运行".into());
        }
        self.cancel.store(false, Ordering::Relaxed);
        log::info!("[云同步] 收到开始同步请求");
        eprintln!("[云同步] 收到开始同步请求");
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = this.run_once().await {
                log::error!("[云同步] 同步任务失败：{e}");
                this.finish_error(&e);
            }
        });
        Ok(())
    }

    async fn run_once(&self) -> Result<(), String> {
        let _guard = self.run_lock.lock().await;
        let task = self
            .inner
            .lock()
            .map_err(|e| e.to_string())?
            .task
            .clone()
            .ok_or_else(|| "尚未创建同步任务".to_string())?;
        if task.paused {
            log::info!("[云同步] 已跳过：同步任务处于暂停状态");
            self.set_status("paused", "同步已暂停");
            self.running.store(false, Ordering::SeqCst);
            return Ok(());
        }
        log::info!(
            "[云同步] 开始同步：云盘={} 本地={} 云端={}",
            task.provider,
            task.root_path,
            task.remote_root
        );
        eprintln!(
            "[云同步] 开始同步：云盘={} 本地={} 云端={}",
            task.provider,
            task.root_path,
            task.remote_root
        );
        self.set_status("running", "正在连接云端…");
        let started_at = chrono::Utc::now().timestamp();
        let started_instant = std::time::Instant::now();
        let provider = self.build_provider(&task).await?;
        let mut index = self.index.lock().map_err(|e| e.to_string())?.clone();
        let base = self.dir.clone();
        let cancel = self.cancel.clone();
        let app = self.app.clone();
        let progress = move |p: &SyncProgress| {
            if let Ok(mut g) = self.inner.lock() {
                g.progress = p.clone();
            }
            let _ = app.emit("sync://progress", p.clone());
        };
        let result = engine::run(&task, &provider, &mut index, &base, cancel, progress).await;
        match result {
            Ok(result) => {
                log::info!(
                    "[云同步] 同步完成：上传={} 下载={} 删除={} 冲突={} 失败={}",
                    result.uploaded,
                    result.downloaded,
                    result.deleted,
                    result.conflicts,
                    result.errors.len()
                );
                *self.index.lock().map_err(|e| e.to_string())? = index;
                self.save_index()?;
                self.finish_run(&task, result, started_at, started_instant.elapsed().as_millis() as i64);
                Ok(())
            }
            Err(e) => {
                log::error!("[云同步] 同步引擎错误：{e}");
                Err(e)
            }
        }
    }

    async fn build_provider(&self, task: &SyncTask) -> Result<RemoteClient, String> {
        if task.provider == "webdav" {
            let password = get_secret(&task.id, "webdav_password")?;
            return Ok(RemoteClient::WebDav(WebDavClient::new(
                &task.webdav_url,
                &task.webdav_username,
                &password,
            )?));
        }
        let secret = get_secret(&task.id, "google_client_secret")?;
        let raw = get_secret(&task.id, "google_tokens")
            .map_err(|_| "Google 尚未授权，请先完成授权".to_string())?;
        let tokens: GoogleTokens =
            serde_json::from_str(&raw).map_err(|e| format!("Google token 无效: {e}"))?;
        Ok(RemoteClient::Google(GoogleClient::new(
            task.google_client_id.clone(),
            secret,
            tokens,
            task.remote_root.clone(),
        )))
    }

    fn finish_run(&self, _task: &SyncTask, result: EngineResult, started_at: i64, duration_ms: i64) {
        let status = if result.cancelled {
            "cancelled"
        } else if result.errors.is_empty() {
            "success"
        } else {
            "partial"
        };
        let mut run = engine::new_run(status);
        run.started_at = started_at;
        run.finished_at = chrono::Utc::now().timestamp();
        run.duration_ms = duration_ms;
        run.uploaded = result.uploaded;
        run.downloaded = result.downloaded;
        run.deleted = result.deleted;
        run.conflicts = result.conflicts;
        run.skipped = result.skipped;
        run.uploaded_files = result.uploaded_files.clone();
        run.downloaded_files = result.downloaded_files.clone();
        run.deleted_files = result.deleted_files.clone();
        run.conflict_files = result.conflict_files.clone();
        run.errors = result.errors.clone();
        run.message = format!(
            "上传 {} · 下载 {} · 删除 {} · 冲突 {} · 失败 {}",
            result.uploaded,
            result.downloaded,
            result.deleted,
            result.conflicts,
            result.errors.len()
        );
        let message = run.message.clone();
        if let Ok(mut g) = self.inner.lock() {
            g.status = if result.cancelled {
                "cancelled"
            } else if result.errors.is_empty() {
                "idle"
            } else {
                "error"
            }
            .into();
            g.message = if result.cancelled { "同步已取消".into() } else { message };
            g.last_sync_at = chrono::Utc::now().timestamp();
            g.progress = SyncProgress {
                phase: "done".into(),
                uploaded: result.uploaded,
                downloaded: result.downloaded,
                conflicts: result.conflicts,
                deleted: result.deleted,
                ..Default::default()
            };
            for conflict in &result.conflict_items {
                g.conflicts.retain(|c| c.rel_path != conflict.rel_path);
            }
            g.conflicts.extend(result.conflict_items.clone());
            g.history.insert(0, run);
            g.history.truncate(50);
        }
        let _ = self.save_history();
        let _ = self.save_conflicts();
        self.running.store(false, Ordering::SeqCst);
        self.publish();
    }

    fn finish_error(&self, error: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.status = "error".into();
            g.message = error.to_string();
            let mut run = engine::new_run("failed");
            run.finished_at = chrono::Utc::now().timestamp();
            run.message = error.to_string();
            run.errors = vec![error.to_string()];
            g.history.insert(0, run);
            g.history.truncate(50);
        }
        let _ = self.save_history();
        let _ = self.save_conflicts();
        self.running.store(false, Ordering::SeqCst);
        self.publish();
    }

    pub async fn resolve_conflict(&self, conflict_id: &str, resolution: &str) -> Result<SyncSnapshot, String> {
        let task = self
            .inner
            .lock()
            .map_err(|e| e.to_string())?
            .task
            .clone()
            .ok_or_else(|| "尚未创建同步任务".to_string())?;
        let conflict = {
            let g = self.inner.lock().map_err(|e| e.to_string())?;
            g.conflicts
                .iter()
                .find(|c| c.id == conflict_id)
                .cloned()
                .ok_or_else(|| "冲突记录不存在".to_string())?
        };
        if resolution == "remote" {
            let target = Path::new(&task.root_path).join(&conflict.rel_path);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
            }
            tokio::fs::copy(&conflict.local_copy, &target)
                .await
                .map_err(|e| format!("恢复远端版本失败: {e}"))?;
            let provider = self.build_provider(&task).await?;
            let uploaded = provider.upload(&conflict.rel_path, &target).await?;
            let bytes = tokio::fs::read(&target).await.map_err(|e| e.to_string())?;
            let hash = {
                use sha2::Digest;
                let mut h = Sha256::new();
                h.update(&bytes);
                let digest = h.finalize();
                digest.iter().map(|b| format!("{b:02x}")).collect::<String>()
            };
            {
                let mut index = self.index.lock().map_err(|e| e.to_string())?;
                index.entries.insert(
                    conflict.rel_path.clone(),
                    IndexEntry {
                        kind: "file".into(),
                        local_hash: hash,
                        local_size: bytes.len() as u64,
                        local_mtime: 0,
                        local_mtime_ns: 0,
                        remote_rev: uploaded.rev,
                        remote_id: uploaded.id,
                        remote_size: uploaded.size,
                    },
                );
            }
            self.save_index()?;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.conflicts.retain(|c| c.id != conflict_id);
            g.message = if resolution == "remote" {
                "已恢复云端版本并解除冲突".into()
            } else {
                "已保留本地版本并解除冲突".into()
            };
        }
        let _ = self.save_conflicts();
        self.publish();
        Ok(self.snapshot())
    }

    pub async fn google_auth(&self, task_id: &str) -> Result<(), String> {        let task = self
            .inner
            .lock()
            .map_err(|e| e.to_string())?
            .task
            .clone()
            .ok_or_else(|| "尚未创建同步任务".to_string())?;
        if task.id != task_id {
            return Err("同步任务不存在".into());
        }
        if task.provider != "google" {
            return Err("当前任务不是 Google Drive".into());
        }
        let client_secret = get_secret(&task.id, "google_client_secret")?;
        let tokens = run_google_oauth(&task.google_client_id, &client_secret).await?;
        let raw = serde_json::to_string(&tokens).map_err(|e| e.to_string())?;
        set_secret(&task.id, "google_tokens", &raw)?;
        if let Ok(mut g) = self.inner.lock() {
            if let Some(t) = g.task.as_mut() {
                if t.account.trim().is_empty() {
                    t.account = "Google 已授权".into();
                }
            }
        }
        let _ = self.save_task();
        self.set_status("idle", "Google 授权成功，可以开始同步");
        Ok(())
    }
}

// ─────────────────────────── OAuth / 存储 ───────────────────────────

async fn run_google_oauth(client_id: &str, client_secret: &str) -> Result<GoogleTokens, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("无法启动本地授权回调: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/");
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize());
    let oauth_state = uuid::Uuid::new_v4().simple().to_string();
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&access_type=offline&prompt=consent&state={}",
        url_encode(client_id),
        url_encode(&redirect),
        url_encode("https://www.googleapis.com/auth/drive.file"),
        url_encode(&challenge),
        url_encode(&oauth_state)
    );
    open::that(&auth_url).map_err(|e| format!("无法打开浏览器: {e}"))?;
    let accept = tokio::time::timeout(std::time::Duration::from_secs(180), listener.accept())
        .await
        .map_err(|_| "Google 授权超时".to_string())?
        .map_err(|e| e.to_string())?;
    let (mut stream, _) = accept;
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    let first = request.lines().next().unwrap_or("");
    let path = first.split_whitespace().nth(1).unwrap_or("");
    let returned_state = path
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("state="))
        .map(percent_decode)
        .unwrap_or_default();
    let code = path
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("code="))
        .map(|v| percent_decode(v))
        .ok_or_else(|| "Google 授权未返回 code".to_string())?;
    if returned_state != oauth_state {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        return Err("Google 授权 state 校验失败".into());
    }
    let body = "<html><body>mdgo 已完成 Google 授权，可以关闭此页面。</body></html>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let client = reqwest::Client::new();
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect.as_str()),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Google token 交换失败 HTTP {}", resp.status()));
    }
    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let access = json.get("access_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let refresh = json.get("refresh_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if access.is_empty() || refresh.is_empty() {
        return Err("Google 未返回完整 token（请确认已启用 offline access）".into());
    }
    Ok(GoogleTokens {
        access_token: access,
        refresh_token: refresh,
        expires_at: chrono::Utc::now().timestamp()
            + json.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600),
    })
}

fn keyring_entry(task_id: &str, kind: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("mdgo-sync", &format!("{task_id}:{kind}")).map_err(|e| e.to_string())
}

fn set_secret(task_id: &str, kind: &str, value: &str) -> Result<(), String> {
    keyring_entry(task_id, kind)?
        .set_password(value)
        .map_err(|e| format!("保存系统凭据失败: {e}"))
}

fn get_secret(task_id: &str, kind: &str) -> Result<String, String> {
    keyring_entry(task_id, kind)?
        .get_password()
        .map_err(|_| "未找到系统凭据，请重新授权".to_string())
}

fn delete_secret(task_id: &str, kind: &str) {
    if let Ok(entry) = keyring_entry(task_id, kind) {
        let _ = entry.delete_credential();
    }
}

fn read_json<T: for<'de> serde::Deserialize<'de>>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first) => {
            if path.exists() {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
                std::fs::rename(&tmp, path).map_err(|e| format!("{first}; {e}"))
            } else {
                Err(first.to_string())
            }
        }
    }
}

fn uniq(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let value = value.trim().to_string();
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn url_encode(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn percent_decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .to_string()
}
