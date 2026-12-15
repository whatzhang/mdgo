use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::core::sync::engine::EngineResult;
use crate::core::sync::remote::{GoogleClient, RemoteClient, WebDavClient};
use crate::core::sync::types::*;

pub mod engine;
pub mod ignore;
pub mod remote;
pub mod store;
pub mod types;

static MANAGER: OnceLock<Arc<SyncManager>> = OnceLock::new();

pub fn manager(app: &AppHandle) -> Arc<SyncManager> {
    MANAGER
        .get_or_init(|| Arc::new(SyncManager::new(app.clone())))
        .clone()
}

/// 单个知识库的同步状态（运行时 + 持久化缓存）。
struct Inner {
    task: Option<SyncTask>,
    index: SyncIndex,
    status: String,
    message: String,
    progress: SyncProgress,
    history: Vec<SyncRun>,
    last_sync_at: i64,
}

/// 某个知识库目录对应的同步上下文。
///
/// 所有数据读写都限定在该库自己的 `.mdgo/mdgo.db`，切换知识库天然隔离。
struct KbSync {
    dir_path: String,
    /// 本地删除回收站目录：`{知识库}/.mdgo/sync`（引擎在其下建 trash）
    base_dir: PathBuf,
    inner: Mutex<Inner>,
    store: Mutex<store::SyncStore>,
    cancel: Arc<AtomicBool>,
    running: AtomicBool,
}

/// 进程级同步管理器：按知识库目录缓存各自的同步上下文，互不串库。
pub struct SyncManager {
    app: AppHandle,
    kbs: Mutex<std::collections::HashMap<String, Arc<KbSync>>>,
    /// 全局只允许一个同步任务同时运行（避免同一时刻大量 IO 与远端冲突）
    running: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
}

impl SyncManager {
    pub fn new(app: AppHandle) -> Self {
        migrate_legacy_sync_storage();
        Self {
            app,
            kbs: Mutex::new(std::collections::HashMap::new()),
            running: AtomicBool::new(false),
            run_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// 获取（或惰性加载）某知识库目录的同步上下文。
    fn kb(&self, dir_path: &str) -> Result<Arc<KbSync>, String> {
        let canonical = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key = canonical.to_string_lossy().to_string();
        let mut map = self.kbs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kb) = map.get(&key) {
            return Ok(kb.clone());
        }
        let store = store::SyncStore::open(&key)?;
        let mut task = store.load_task()?;
        // 历史配置迁移：旧版本 mode 为 merge（双向同步）等值 → 统一迁移为 local（单向同步）
        if let Some(t) = task.as_mut() {
            let normalized = engine::normalize_mode(Some(t.mode.as_str()));
            if normalized != t.mode {
                t.mode = normalized;
                store.save_task(t)?;
            }
        }
        let index = store.load_index()?;
        let history = store.load_history(store::HISTORY_LIMIT)?;
        let last_sync_at = history.first().map(|r| r.finished_at).unwrap_or(0);
        let kb = Arc::new(KbSync {
            dir_path: key.clone(),
            base_dir: canonical.join(".mdgo").join("sync"),
            inner: Mutex::new(Inner {
                task,
                index,
                status: "idle".into(),
                message: String::new(),
                progress: SyncProgress::default(),
                history,
                last_sync_at,
            }),
            store: Mutex::new(store),
            cancel: Arc::new(AtomicBool::new(false)),
            running: AtomicBool::new(false),
        });
        map.insert(key, kb.clone());
        Ok(kb)
    }

    fn snapshot(&self, kb: &KbSync) -> SyncSnapshot {
        let (task, g_status, g_message, g_progress, g_history, g_last, files_synced) = {
            let g = kb.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.task.clone(),
                g.status.clone(),
                g.message.clone(),
                g.progress.clone(),
                g.history.clone(),
                g.last_sync_at,
                g.index.entries.len(),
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
            dir_path: kb.dir_path.clone(),
            task,
            status: g_status,
            message: g_message,
            progress: g_progress,
            history: g_history,
            last_sync_at: g_last,
            files_synced,
            authorized,
        }
    }

    pub fn state(&self, dir_path: &str) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        Ok(self.snapshot(&kb))
    }

    fn publish(&self, kb: &KbSync) {
        let snapshot = self.snapshot(kb);
        let _ = self.app.emit("sync://state", snapshot);
    }

    fn set_status(&self, kb: &KbSync, status: &str, message: &str) {
        if let Ok(mut g) = kb.inner.lock() {
            g.status = status.to_string();
            g.message = message.to_string();
        }
        self.publish(kb);
    }

    fn save_task(kb: &KbSync) -> Result<(), String> {
        let task = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task.clone()
        };
        let store = kb.store.lock().map_err(|e| e.to_string())?;
        match task {
            Some(task) => store.save_task(&task),
            None => store.delete_task(),
        }
    }

    fn save_index(kb: &KbSync) -> Result<(), String> {
        let index = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.index.clone()
        };
        let store = kb.store.lock().map_err(|e| e.to_string())?;
        store.save_index(&index)
    }

    fn save_run(kb: &KbSync, run: &SyncRun) -> Result<(), String> {
        let store = kb.store.lock().map_err(|e| e.to_string())?;
        store.insert_run(run)
    }

    pub async fn create_task(&self, dir_path: &str, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            if g.task.is_some() {
                return Err("当前文档库已有一个同步任务；请先解除现有任务".into());
            }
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
            mode: engine::normalize_mode(input.mode.as_deref()),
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
            let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task = Some(task);
            g.status = "idle".into();
            g.message = "同步任务已创建，等待首次同步".into();
            g.progress = SyncProgress::default();
            g.index = SyncIndex {
                root_path: root,
                entries: Default::default(),
            };
        }
        Self::save_task(&kb)?;
        Self::save_index(&kb)?;
        self.publish(&kb);
        Ok(self.snapshot(&kb))
    }

    pub async fn reconfigure_task(&self, dir_path: &str, input: CreateTaskInput) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        let (task_id, old_provider, old_google_client_id) = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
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
            let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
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
            task.mode = engine::normalize_mode(input.mode.as_deref());
            task.paused = false;
            g.status = "idle".into();
            g.message = "同步设置已保存，等待手动同步".into();
            g.progress = SyncProgress::default();
            g.index = SyncIndex {
                root_path: root,
                entries: Default::default(),
            };
        }
        Self::save_task(&kb)?;
        Self::save_index(&kb)?;
        self.publish(&kb);
        Ok(self.snapshot(&kb))
    }

    pub async fn rebind_task(&self, dir_path: &str, root_path: &str) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        let root = root_path.trim().to_string();
        if root.is_empty() || !Path::new(&root).is_dir() {
            return Err("当前文档库路径无效".into());
        }
        {
            let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
            let Some(task) = g.task.as_mut() else {
                return Err("尚未创建同步任务".into());
            };
            task.root_path = root.clone();
            g.status = "idle".into();
            g.message = "同步任务已重新绑定，等待首次同步".into();
            g.progress = SyncProgress::default();
            g.index = SyncIndex {
                root_path: root,
                entries: Default::default(),
            };
        }
        Self::save_task(&kb)?;
        Self::save_index(&kb)?;
        self.publish(&kb);
        Ok(self.snapshot(&kb))
    }

    pub async fn update_task(&self, dir_path: &str, input: UpdateTaskInput) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        let mut reset_index_root: Option<String> = None;
        {
            let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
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
                let normalized = engine::normalize_mode(Some(v.as_str()));
                if normalized != task.mode {
                    task.mode = normalized;
                    reset_index_root = Some(task.root_path.clone());
                    g.message = "同步方向已切换：已重置同步索引，下次同步只复制不删除".into();
                    g.progress = SyncProgress::default();
                }
            }
        }
        // 切换同步方向：重置索引，避免沿用旧方向的历史记录触发误删除
        if let Some(root) = reset_index_root {
            {
                let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
                g.index = SyncIndex {
                    root_path: root,
                    entries: Default::default(),
                };
            }
            Self::save_index(&kb)?;
        }
        Self::save_task(&kb)?;
        self.publish(&kb);
        Ok(self.snapshot(&kb))
    }

    pub async fn remove_task(&self, dir_path: &str) -> Result<SyncSnapshot, String> {
        let kb = self.kb(dir_path)?;
        if kb.running.load(Ordering::SeqCst) {
            return Err("同步正在运行，请先取消".into());
        }
        let id = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task.as_ref().map(|t| t.id.clone())
        };
        if let Some(id) = id {
            delete_secret(&id, "webdav_password");
            delete_secret(&id, "google_client_secret");
            delete_secret(&id, "google_tokens");
        }
        {
            let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task = None;
            g.status = "idle".into();
            g.message = String::new();
            g.progress = SyncProgress::default();
            g.history.clear();
            g.last_sync_at = 0;
            g.index = SyncIndex {
                root_path: kb.dir_path.clone(),
                entries: Default::default(),
            };
        }
        {
            let store = kb.store.lock().map_err(|e| e.to_string())?;
            store.clear_all()?;
        }
        self.publish(&kb);
        Ok(self.snapshot(&kb))
    }

    pub fn cancel(&self, dir_path: &str) {
        let kb = match self.kb(dir_path) {
            Ok(kb) => kb,
            Err(e) => {
                log::warn!("[云同步] 取消同步失败：{e}");
                return;
            }
        };
        let running = kb.running.load(Ordering::SeqCst);
        kb.cancel.store(true, Ordering::Relaxed);
        log::info!("[云同步] 收到取消请求（{}），运行中={running}", kb.dir_path);
        eprintln!("[云同步] 收到取消请求，运行中={running}");
        if running {
            self.set_status(&kb, "cancelling", "正在取消同步…");
        }
    }

    pub async fn start(self: &Arc<Self>, dir_path: &str) -> Result<(), String> {
        let kb = self.kb(dir_path)?;
        if self.running.swap(true, Ordering::SeqCst) {
            log::warn!("[云同步] 启动被拒绝：同步已在运行");
            return Err("同步已在运行".into());
        }
        kb.cancel.store(false, Ordering::Relaxed);
        kb.running.store(true, Ordering::SeqCst);
        log::info!("[云同步] 收到开始同步请求（{}）", kb.dir_path);
        eprintln!("[云同步] 收到开始同步请求");
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = this.run_once(&kb).await {
                log::error!("[云同步] 同步任务失败：{e}");
                this.finish_error(&kb, &e);
            }
            kb.running.store(false, Ordering::SeqCst);
            this.running.store(false, Ordering::SeqCst);
        });
        Ok(())
    }

    async fn run_once(&self, kb: &Arc<KbSync>) -> Result<(), String> {
        let _guard = self.run_lock.lock().await;
        let (task, mut index) = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            let task = g.task.clone().ok_or_else(|| "尚未创建同步任务".to_string())?;
            (task, g.index.clone())
        };
        if task.paused {
            log::info!("[云同步] 已跳过：同步任务处于暂停状态");
            self.set_status(kb, "paused", "同步已暂停");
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
        self.set_status(kb, "running", "正在连接云端…");
        let started_at = chrono::Utc::now().timestamp();
        let started_instant = std::time::Instant::now();
        let provider = self.build_provider(&task).await?;
        let base = kb.base_dir.clone();
        let cancel = kb.cancel.clone();
        let app = self.app.clone();
        let kb_for_progress = kb.clone();
        let dir_for_progress = kb.dir_path.clone();
        let progress = move |p: &SyncProgress| {
            if let Ok(mut g) = kb_for_progress.inner.lock() {
                g.progress = p.clone();
            }
            let _ = app.emit(
                "sync://progress",
                serde_json::json!({ "dir_path": dir_for_progress, "progress": p }),
            );
        };
        let result = engine::run(&task, &provider, &mut index, &base, cancel, progress).await;
        match result {
            Ok(result) => {
                log::info!(
                    "[云同步] 同步完成：上传={} 下载={} 删除={} 失败={}",
                    result.uploaded,
                    result.downloaded,
                    result.deleted,
                    result.errors.len()
                );
                {
                    let mut g = kb.inner.lock().map_err(|e| e.to_string())?;
                    g.index = index;
                }
                Self::save_index(kb)?;
                self.finish_run(kb, result, started_at, started_instant.elapsed().as_millis() as i64);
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

    fn finish_run(&self, kb: &KbSync, result: EngineResult, started_at: i64, duration_ms: i64) {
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
        run.skipped = result.skipped;
        run.uploaded_files = result.uploaded_files.clone();
        run.downloaded_files = result.downloaded_files.clone();
        run.deleted_files = result.deleted_files.clone();
        run.errors = result.errors.clone();
        run.message = format!(
            "上传 {} · 下载 {} · 删除 {} · 失败 {}",
            result.uploaded,
            result.downloaded,
            result.deleted,
            result.errors.len()
        );
        let message = run.message.clone();
        let run_for_store = run.clone();
        if let Ok(mut g) = kb.inner.lock() {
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
                deleted: result.deleted,
                ..Default::default()
            };
            g.history.insert(0, run);
            g.history.truncate(store::HISTORY_LIMIT);
        }
        if let Err(e) = Self::save_run(kb, &run_for_store) {
            log::error!("[云同步] 保存同步历史失败：{e}");
        }
        self.publish(kb);
    }

    fn finish_error(&self, kb: &KbSync, error: &str) {
        let mut run = engine::new_run("failed");
        run.finished_at = chrono::Utc::now().timestamp();
        run.message = error.to_string();
        run.errors = vec![error.to_string()];
        let run_for_store = run.clone();
        if let Ok(mut g) = kb.inner.lock() {
            g.status = "error".into();
            g.message = error.to_string();
            g.history.insert(0, run);
            g.history.truncate(store::HISTORY_LIMIT);
        }
        if let Err(e) = Self::save_run(kb, &run_for_store) {
            log::error!("[云同步] 保存同步失败记录失败：{e}");
        }
        self.publish(kb);
    }

    pub async fn google_auth(&self, dir_path: &str, task_id: &str) -> Result<(), String> {
        let kb = self.kb(dir_path)?;
        let task = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task.clone().ok_or_else(|| "尚未创建同步任务".to_string())?
        };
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
        if let Ok(mut g) = kb.inner.lock() {
            if let Some(t) = g.task.as_mut() {
                if t.id == task_id && t.account.trim().is_empty() {
                    t.account = "Google 已授权".into();
                }
            }
        }
        let _ = Self::save_task(&kb);
        self.set_status(&kb, "idle", "Google 授权成功，可以开始同步");
        Ok(())
    }
}

// ─────────────────────────── 旧版数据迁移 ───────────────────────────

/// 旧版本把同步数据存在 `%APPDATA%/mdgo/sync/{task,index,history}.json`（全局一份）。
/// 新版按知识库存放在 `{知识库}/.mdgo/mdgo.db`；启动时若发现旧数据，
/// 导入到任务所指知识库后清理旧文件。
fn migrate_legacy_sync_storage() {
    let Some(data_dir) = dirs::data_dir() else {
        return;
    };
    let legacy = data_dir.join("mdgo").join("sync");
    let task_file = legacy.join("task.json");
    let Some(task) = read_json::<SyncTask>(&task_file) else {
        return;
    };
    if task.root_path.trim().is_empty() {
        return;
    }
    if !Path::new(&task.root_path).is_dir() {
        log::warn!(
            "[云同步] 旧版同步数据未迁移：文档库不存在 {}",
            task.root_path
        );
        return;
    }
    let canonical = match crate::core::db::global::sanitize_kb_dir(&task.root_path) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("[云同步] 旧版同步数据未迁移：{e}");
            return;
        }
    };
    let root = canonical.to_string_lossy().to_string();
    let mut store = match store::SyncStore::open(&root) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("[云同步] 旧版同步数据未迁移：{e}");
            return;
        }
    };
    match store.load_task() {
        Ok(Some(_)) => {
            log::info!("[云同步] 知识库已有同步任务，跳过旧版数据迁移");
            return;
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!("[云同步] 旧版同步数据未迁移：{e}");
            return;
        }
    }
    let mut task = task;
    task.mode = engine::normalize_mode(Some(task.mode.as_str()));
    let index = read_json::<SyncIndex>(&legacy.join("index.json")).unwrap_or_default();
    let history = read_json::<Vec<SyncRun>>(&legacy.join("history.json")).unwrap_or_default();
    if let Err(e) = store.import_all(&task, &index, &history) {
        log::warn!("[云同步] 旧版同步数据迁移失败：{e}");
        return;
    }
    for name in ["task.json", "index.json", "history.json", "conflicts.json"] {
        let _ = std::fs::remove_file(legacy.join(name));
    }
    log::info!("[云同步] 已将旧版全局同步数据迁移到知识库：{root}");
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
