use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::collections::HashMap;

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

#[derive(Clone)]
struct GoogleAuthHandle {
    session_id: String,
    view: Arc<Mutex<GoogleAuthView>>,
    cancel: Arc<tokio::sync::Notify>,
    cancelled: Arc<AtomicBool>,
}

/// 进程级同步管理器：按知识库目录缓存各自的同步上下文，互不串库。
pub struct SyncManager {
    app: AppHandle,
    kbs: Mutex<std::collections::HashMap<String, Arc<KbSync>>>,
    /// 全局只允许一个同步任务同时运行（避免同一时刻大量 IO 与远端冲突）
    running: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
    /// Google OAuth 会话：key = (规范化知识库目录, task_id)
    google_auth: Mutex<HashMap<(String, String), GoogleAuthHandle>>,
    google_auth_start_lock: tokio::sync::Mutex<()>,
}

impl SyncManager {
    pub fn new(app: AppHandle) -> Self {
        migrate_legacy_sync_storage();
        Self {
            app,
            kbs: Mutex::new(std::collections::HashMap::new()),
            running: AtomicBool::new(false),
            run_lock: tokio::sync::Mutex::new(()),
            google_auth: Mutex::new(HashMap::new()),
            google_auth_start_lock: tokio::sync::Mutex::new(()),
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

    pub fn google_auth_state(&self, dir_path: &str, task_id: &str) -> Result<GoogleAuthView, String> {
        let kb = self.kb(dir_path)?;
        let map = self.google_auth.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = map.get(&(kb.dir_path.clone(), task_id.to_string())) {
            return Ok(handle.view.lock().unwrap_or_else(|e| e.into_inner()).clone());
        }
        Ok(GoogleAuthView::idle(task_id))
    }

    pub fn google_auth_cancel(&self, dir_path: &str, task_id: &str) -> Result<GoogleAuthView, String> {
        let kb = self.kb(dir_path)?;
        let key = (kb.dir_path.clone(), task_id.to_string());
        let map = self.google_auth.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = map.get(&key) else {
            return Ok(GoogleAuthView::idle(task_id));
        };
        handle.cancelled.store(true, Ordering::SeqCst);
        handle.cancel.notify_one();
        let mut view = handle.view.lock().unwrap_or_else(|e| e.into_inner());
        if view.state == "pending" {
            view.state = "cancelled".into();
            view.message = "已取消 Google 授权".into();
            view.auth_url = None;
        }
        Ok(view.clone())
    }

    /// 任务被删除/重新配置时，终止并移除该任务的授权会话。
    fn cancel_google_auth_for_task(&self, kb: &KbSync, task_id: &str) {
        let mut map = self.google_auth.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = map.remove(&(kb.dir_path.clone(), task_id.to_string())) {
            handle.cancelled.store(true, Ordering::SeqCst);
            handle.cancel.notify_one();
        }
    }

    /// 只有仍属于当前会话且未取消时才写入 token，避免旧授权结果覆盖新授权。
    fn commit_google_tokens(
        &self,
        kb_dir: &str,
        task_id: &str,
        session_id: &str,
        raw: &str,
    ) -> bool {
        let map = self.google_auth.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = map.get(&(kb_dir.to_string(), task_id.to_string())) else {
            return false;
        };
        if handle.session_id != session_id || handle.cancelled.load(Ordering::SeqCst) {
            return false;
        }
        if set_secret(task_id, "google_tokens", raw).is_err() {
            return false;
        }
        if let Ok(mut view) = handle.view.lock() {
            view.state = "success".into();
            view.message = "Google 授权成功".into();
            view.auth_url = None;
        }
        true
    }

    fn mark_google_account(&self, kb_dir: &str, task_id: &str) {
        let Ok(kb) = self.kb(kb_dir) else {
            return;
        };
        let changed = {
            let mut g = kb.inner.lock().unwrap_or_else(|e| e.into_inner());
            match g.task.as_mut() {
                Some(task)
                    if task.id == task_id
                        && task.provider == "google"
                        && task.account.trim().is_empty() =>
                {
                    task.account = "Google 已授权".into();
                    true
                }
                _ => false,
            }
        };
        if changed {
            let _ = Self::save_task(&kb);
        }
    }

    fn finish_google_auth(
        &self,
        kb_dir: &str,
        task_id: &str,
        session_id: &str,
        state: &str,
        message: &str,
    ) {
        {
            let map = self.google_auth.lock().unwrap_or_else(|e| e.into_inner());
            let Some(handle) = map.get(&(kb_dir.to_string(), task_id.to_string())) else {
                return;
            };
            if handle.session_id != session_id {
                return;
            }
            let mut view = handle.view.lock().unwrap_or_else(|e| e.into_inner());
            // 已取消的会话不能把结果改回 success；成功提交时会话状态已是 success。
            if view.state == "cancelled" && state != "success" {
                return;
            }
            view.state = state.to_string();
            view.message = message.to_string();
            view.auth_url = None;
        }
        if let Ok(kb) = self.kb(kb_dir) {
            if state == "success" {
                let can_mark_idle = if !kb.running.load(Ordering::SeqCst) {
                    let g = kb.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.status == "idle"
                        || (g.status == "error"
                            && Self::is_google_auth_error_message(&g.message))
                } else {
                    false
                };
                if can_mark_idle {
                    self.set_status(&kb, "idle", "Google 授权成功，可以开始同步");
                } else {
                    self.publish(&kb);
                }
            } else {
                self.publish(&kb);
            }
        }
    }

    /// 仅当同步错误确实与 Google 授权/token 相关时，重新授权成功才清理错误状态。
    fn is_google_auth_error_message(message: &str) -> bool {
        let lower = message.to_lowercase();
        lower.contains("google") && (message.contains("授权") || lower.contains("token"))
    }

    /// 启动（或复用）Google OAuth 会话。立即返回授权链接，浏览器由前端打开；
    /// 后台等待本地回调并交换 token，前端通过 `google_auth_state` 轮询结果。
    pub async fn google_auth_start(
        self: &Arc<Self>,
        dir_path: &str,
        task_id: &str,
    ) -> Result<GoogleAuthView, String> {
        let _start_guard = self.google_auth_start_lock.lock().await;
        let kb = self.kb(dir_path)?;
        let task = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            let task = g.task.clone().ok_or_else(|| "尚未创建同步任务".to_string())?;
            if task.id != task_id {
                return Err("同步任务不存在".into());
            }
            if task.provider != "google" {
                return Err("当前任务不是 Google Drive".into());
            }
            task
        };
        let key = (kb.dir_path.clone(), task_id.to_string());
        let existing = self
            .google_auth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(handle) = existing {
            let view = handle.view.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if view.state == "pending" && !handle.cancelled.load(Ordering::SeqCst) {
                return Ok(view);
            }
            handle.cancelled.store(true, Ordering::SeqCst);
            handle.cancel.notify_one();
        }

        let client_id = task.google_client_id.trim().to_string();
        if client_id.is_empty() {
            return Err("请填写 Google OAuth Client ID".into());
        }
        let client_secret = get_secret(&task.id, "google_client_secret")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("无法启动 Google 授权回调端口: {e}"))?;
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
            url_encode(&client_id),
            url_encode(&redirect),
            url_encode("https://www.googleapis.com/auth/drive.file"),
            url_encode(&challenge),
            url_encode(&oauth_state)
        );
        let session_id = uuid::Uuid::new_v4().simple().to_string();
        let view = GoogleAuthView {
            task_id: task_id.to_string(),
            state: "pending".into(),
            message: "等待 Google 授权…".into(),
            auth_url: Some(auth_url),
        };
        let handle = GoogleAuthHandle {
            session_id: session_id.clone(),
            view: Arc::new(Mutex::new(view.clone())),
            cancel: Arc::new(tokio::sync::Notify::new()),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        self.google_auth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, handle.clone());

        let manager = Arc::clone(self);
        let dir_key = kb.dir_path.clone();
        let task_id_owned = task_id.to_string();
        let session_for_task = session_id;
        let cancel = handle.cancel.clone();
        let cancelled = handle.cancelled.clone();
        tauri::async_runtime::spawn(async move {
            let outcome = wait_for_google_oauth(
                listener,
                redirect,
                oauth_state,
                verifier,
                client_id,
                client_secret,
                cancelled.clone(),
                cancel,
            )
            .await;
            let (state, message) = match outcome {
                Ok(tokens) => {
                    if cancelled.load(Ordering::SeqCst) {
                        ("cancelled", "已取消 Google 授权".to_string())
                    } else {
                        match serde_json::to_string(&tokens) {
                            Ok(raw) => {
                                if manager.commit_google_tokens(
                                    &dir_key,
                                    &task_id_owned,
                                    &session_for_task,
                                    &raw,
                                ) {
                                    manager.mark_google_account(&dir_key, &task_id_owned);
                                    ("success", "Google 授权成功".to_string())
                                } else if cancelled.load(Ordering::SeqCst) {
                                    ("cancelled", "已取消 Google 授权".to_string())
                                } else {
                                    (
                                        "error",
                                        "授权会话已失效或保存 Google 凭据失败，请重新授权"
                                            .to_string(),
                                    )
                                }
                            }
                            Err(e) => {
                                ("error", format!("保存 Google 授权信息失败: {e}"))
                            }
                        }
                    }
                }
                Err(e) => {
                    if cancelled.load(Ordering::SeqCst) {
                        ("cancelled", "已取消 Google 授权".to_string())
                    } else {
                        ("error", e)
                    }
                }
            };
            manager.finish_google_auth(
                &dir_key,
                &task_id_owned,
                &session_for_task,
                &state,
                &message,
            );
        });
        Ok(view)
    }

    /// 返回「打开云盘」地址：优先任务云端根文件夹，无法定位时回退 Drive 首页。
    pub async fn google_drive_link(&self, dir_path: &str) -> Result<GoogleDriveLink, String> {
        let kb = self.kb(dir_path)?;
        let task = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            g.task
                .clone()
                .ok_or_else(|| "尚未创建同步任务".to_string())?
        };
        if task.provider != "google" {
            return Err("当前任务不是 Google Drive".into());
        }
        let folder_id = match self.build_provider(&task).await {
            Ok(RemoteClient::Google(client)) => client.existing_root_id().await.ok().flatten(),
            _ => None,
        };
        Ok(match folder_id {
            Some(id) if !id.is_empty() => GoogleDriveLink {
                url: format!("https://drive.google.com/drive/folders/{}", id),
                exact: true,
            },
            _ => GoogleDriveLink {
                url: "https://drive.google.com/drive/my-drive".to_string(),
                exact: false,
            },
        })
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
        if kb.running.load(Ordering::SeqCst) {
            return Err("同步正在运行，请先取消或等待完成后再修改设置".into());
        }
        let (task_id, old_provider, old_google_client_id) = {
            let g = kb.inner.lock().map_err(|e| e.to_string())?;
            let task = g.task.as_ref().ok_or_else(|| "尚未创建同步任务".to_string())?;
            (task.id.clone(), task.provider.clone(), task.google_client_id.clone())
        };
        self.cancel_google_auth_for_task(&kb, &task_id);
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
            if old_provider != "webdav" {
                delete_secret(&task_id, "google_tokens");
                delete_secret(&task_id, "google_client_secret");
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
            if old_provider != "google" {
                delete_secret(&task_id, "webdav_password");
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
            task.webdav_url = if provider == "webdav" { input.webdav_url.unwrap_or_default() } else { String::new() };
            task.webdav_username = if provider == "webdav" { input.webdav_username.unwrap_or_default() } else { String::new() };
            task.google_client_id = if provider == "google" { input.google_client_id.unwrap_or_default() } else { String::new() };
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
                    if kb.running.load(Ordering::SeqCst) {
                        return Err("同步正在运行，请先取消或等待完成后再切换同步方向".into());
                    }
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
            self.cancel_google_auth_for_task(&kb, &id);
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

async fn write_google_callback(stream: &mut tokio::net::TcpStream, success: bool) {
    use tokio::io::AsyncWriteExt;
    let (status, body) = if success {
        (
            "200 OK",
            "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;padding:32px;line-height:1.7\"><h3>mdgo 已完成 Google 授权</h3><p>请返回 mdgo 应用，此页面可以关闭。</p></body></html>",
        )
    } else {
        (
            "400 Bad Request",
            "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;padding:32px;line-height:1.7\"><h3>Google 授权未完成</h3><p>请返回 mdgo 应用查看原因，此页面可以关闭。</p></body></html>",
        )
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

fn query_params(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                percent_decode(&key.replace('+', " ")),
                percent_decode(&value.replace('+', " ")),
            )
        })
        .collect()
}

async fn wait_for_google_oauth(
    listener: tokio::net::TcpListener,
    redirect: String,
    expected_state: String,
    verifier: String,
    client_id: String,
    client_secret: String,
    cancelled: Arc<AtomicBool>,
    cancel: Arc<tokio::sync::Notify>,
) -> Result<GoogleTokens, String> {
    use tokio::io::AsyncReadExt;
    if cancelled.load(Ordering::SeqCst) {
        return Err("已取消 Google 授权".into());
    }
    let accept = tokio::time::timeout(std::time::Duration::from_secs(180), listener.accept());
    tokio::pin!(accept);
    let accepted = tokio::select! {
        _ = cancel.notified() => return Err("已取消 Google 授权".into()),
        result = &mut accept => result
            .map_err(|_| "等待 Google 授权超时（3 分钟）；请确认 OAuth 客户端类型为「桌面应用」，并已在浏览器中完成登录和允许访问".to_string())?
            .map_err(|e| e.to_string())?,
    };
    if cancelled.load(Ordering::SeqCst) {
        return Err("已取消 Google 授权".into());
    }
    let (mut stream, _) = accepted;
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
    let request = String::from_utf8_lossy(&buf[..n]).to_string();
    let first = request.lines().next().unwrap_or("");
    let target = first.split_whitespace().nth(1).unwrap_or("");
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = query_params(query);
    let returned_state = params.get("state").cloned().unwrap_or_default();
    if returned_state != expected_state {
        let _ = write_google_callback(&mut stream, false).await;
        return Err("Google 授权 state 校验失败，请重试".into());
    }
    if let Some(err) = params.get("error") {
        let message = match err.as_str() {
            "access_denied" => "你已取消或拒绝了 Google 授权".to_string(),
            _ => {
                let desc = params
                    .get("error_description")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(err.as_str());
                format!("Google 授权失败: {desc}")
            }
        };
        let _ = write_google_callback(&mut stream, false).await;
        return Err(message);
    }
    let Some(code) = params.get("code").cloned() else {
        let _ = write_google_callback(&mut stream, false).await;
        return Err("Google 授权未返回 code".into());
    };
    if cancelled.load(Ordering::SeqCst) {
        let _ = write_google_callback(&mut stream, false).await;
        return Err("已取消 Google 授权".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect.as_str()),
        ])
        .send()
        .await;
    let resp = match resp {
        Ok(resp) => resp,
        Err(e) => {
            let _ = write_google_callback(&mut stream, false).await;
            return Err(format!("Google token 交换请求失败: {e}"));
        }
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let detail = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_default();
        let message = match detail.as_str() {
            "invalid_client" | "unauthorized_client" => {
                "Google Client ID 或 Client Secret 不正确，请检查后重新填写".to_string()
            }
            "invalid_grant" => "Google 授权已失效或已被取消，请重新授权".to_string(),
            "" => format!("Google token 交换失败 HTTP {status}"),
            other => format!("Google token 交换失败（{other}），请检查 OAuth 客户端配置"),
        };
        let _ = write_google_callback(&mut stream, false).await;
        return Err(message);
    }
    let json: serde_json::Value = match serde_json::from_str(&text) {
        Ok(json) => json,
        Err(e) => {
            let _ = write_google_callback(&mut stream, false).await;
            return Err(format!("解析 Google token 响应失败: {e}"));
        }
    };
    let access = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let refresh = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if access.is_empty() || refresh.is_empty() {
        let _ = write_google_callback(&mut stream, false).await;
        return Err(
            "Google 未返回完整 token，请确认已在 OAuth 同意屏幕配置测试用户后重新授权"
                .to_string(),
        );
    }
    if cancelled.load(Ordering::SeqCst) {
        let _ = write_google_callback(&mut stream, false).await;
        return Err("已取消 Google 授权".into());
    }
    let _ = write_google_callback(&mut stream, true).await;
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

#[cfg(test)]
mod oauth_state_tests {
    use super::*;

    #[test]
    fn query_params_decodes_percent_and_plus() {
        let params = query_params("code=a%2Fb%2Bc&state=abc+def&empty=");
        assert_eq!(params.get("code").map(String::as_str), Some("a/b+c"));
        assert_eq!(params.get("state").map(String::as_str), Some("abc def"));
        assert_eq!(params.get("empty").map(String::as_str), Some(""));
    }

    #[test]
    fn identifies_google_auth_errors_for_status_recovery() {
        assert!(SyncManager::is_google_auth_error_message(
            "Google 授权已过期，请重新授权"
        ));
        assert!(SyncManager::is_google_auth_error_message(
            "Google token 刷新失败 HTTP 401"
        ));
        assert!(!SyncManager::is_google_auth_error_message("网络连接超时"));
    }

    #[tokio::test]
    async fn cancelling_oauth_wait_returns_immediately() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(tokio::sync::Notify::new());
        let notify = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            notify.notify_one();
        });
        let result = wait_for_google_oauth(
            listener,
            "http://127.0.0.1/".into(),
            "state".into(),
            "verifier".into(),
            "client".into(),
            "secret".into(),
            cancelled,
            cancel,
        )
        .await;
        assert!(result.unwrap_err().contains("已取消"));
    }
}
