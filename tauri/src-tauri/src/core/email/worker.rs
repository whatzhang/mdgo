//! 常驻邮件同步服务（后台 worker）。
//!
//! - 应用启动即运行，不依赖邮件页面是否可见；
//! - 每账号一个 Actor：同步操作串行、触发合并；
//! - 收件箱 IDLE watcher（不支持时降级轮询），其它文件夹低频增量；
//! - 账号级统一退避 / 认证暂停，所有循环共用。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};

use super::provider::{IdleWait, ImapIdleWatcher, ImapSyncSession};
use super::store::EmailStore;
use super::sync::{self, FolderSyncOutcome};
use super::types::{EmailFolder, MailChangedEvent, MailSyncStateEvent, SyncResult};
use super::ImapSmtpProvider;

const DELTA_STEP_BATCHES: u32 = 6;
const INITIAL_STEP_BATCHES: u32 = 4;
const SLOW_DELTA_INTERVAL: Duration = Duration::from_secs(5 * 60);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(30 * 60);
const TICK_INTERVAL: Duration = Duration::from_secs(60);
const IDLE_WAIT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const INBOX_POLL_INTERVAL: Duration = Duration::from_secs(60);

enum SyncCommand {
    Delta {
        folder_path: Option<String>,
        reply: Option<oneshot::Sender<Result<SyncResult, String>>>,
        manual: bool,
    },
}

#[derive(Clone)]
struct AccountHandle {
    tx: mpsc::Sender<SyncCommand>,
    shutdown: watch::Sender<bool>,
    handles: Arc<StdMutex<Vec<tauri::async_runtime::JoinHandle<()>>>>,
}

pub struct MailSyncService {
    app: AppHandle,
    store: Arc<EmailStore>,
    accounts: StdMutex<HashMap<String, AccountHandle>>,
    work_limiter: Arc<Semaphore>,
}

impl MailSyncService {
    pub fn new(app: AppHandle, store: Arc<EmailStore>) -> Self {
        Self {
            app,
            store,
            accounts: StdMutex::new(HashMap::new()),
            work_limiter: Arc::new(Semaphore::new(4)),
        }
    }

    pub fn start(&self) {
        let accounts = match self.store.accounts() {
            Ok(a) => a,
            Err(e) => {
                log::warn!("[email-sync] 读取账号失败: {}", e);
                return;
            }
        };
        for account in accounts {
            if let Err(e) = self.ensure_account(&account.id) {
                log::warn!("[email-sync] 启动账号 {} 同步失败: {}", account.id, e);
            }
        }
    }

    pub fn ensure_account(&self, account_id: &str) -> Result<(), String> {
        {
            let map = self.accounts.lock().map_err(|e| e.to_string())?;
            if map.contains_key(account_id) {
                return Ok(());
            }
        }
        if self.store.account(account_id)?.is_none() {
            return Err(format!("邮件账号不存在: {}", account_id));
        }
        let (tx, rx) = mpsc::channel::<SyncCommand>(64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handles = Arc::new(StdMutex::new(Vec::new()));
        {
            let mut map = self.accounts.lock().map_err(|e| e.to_string())?;
            if map.contains_key(account_id) {
                return Ok(());
            }
            map.insert(
                account_id.to_string(),
                AccountHandle {
                    tx: tx.clone(),
                    shutdown: shutdown_tx,
                    handles: Arc::clone(&handles),
                },
            );
        }
        let app = self.app.clone();
        let store = self.store.clone();
        let aid = account_id.to_string();
        let worker_handle = tauri::async_runtime::spawn(account_worker(
            app.clone(),
            store.clone(),
            aid.clone(),
            rx,
            shutdown_rx.clone(),
            self.work_limiter.clone(),
        ));
        let watcher_handle = tauri::async_runtime::spawn(idle_watcher(
            app,
            store,
            aid,
            tx,
            shutdown_rx,
        ));
        if let Ok(mut guard) = handles.lock() {
            guard.push(worker_handle);
            guard.push(watcher_handle);
        }
        Ok(())
    }

    pub fn remove_account(&self, account_id: &str) {
        let handle = self
            .accounts
            .lock()
            .ok()
            .and_then(|mut map| map.remove(account_id));
        if let Some(handle) = handle {
            let _ = handle.shutdown.send(true);
            if let Ok(mut guard) = handle.handles.lock() {
                for task in guard.drain(..) {
                    task.abort();
                }
            }
        }
        super::forget_account_operation_lock(account_id);
    }

    pub async fn trigger_delta(
        &self,
        account_id: &str,
        folder_path: Option<String>,
    ) -> Result<(), String> {
        self.ensure_account(account_id)?;
        let tx = {
            let map = self.accounts.lock().map_err(|e| e.to_string())?;
            map.get(account_id)
                .map(|h| h.tx.clone())
                .ok_or_else(|| "邮件同步服务未启动".to_string())?
        };
        tx.send(SyncCommand::Delta {
            folder_path,
            reply: None,
            manual: true,
        })
        .await
        .map_err(|_| "邮件同步服务已停止".to_string())
    }

    pub async fn sync_and_wait(
        &self,
        account_id: &str,
        folder_path: Option<String>,
    ) -> Result<SyncResult, String> {
        self.ensure_account(account_id)?;
        let tx = {
            let map = self.accounts.lock().map_err(|e| e.to_string())?;
            map.get(account_id)
                .map(|h| h.tx.clone())
                .ok_or_else(|| "邮件同步服务未启动".to_string())?
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(SyncCommand::Delta {
            folder_path,
            reply: Some(reply_tx),
            manual: true,
        })
        .await
        .map_err(|_| "邮件同步服务已停止".to_string())?;
        match tokio::time::timeout(Duration::from_secs(90), reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("同步任务已结束但未返回结果".to_string()),
            Err(_) => Err("同步仍在后台进行，完成后会自动刷新邮件列表".to_string()),
        }
    }
}

fn make_provider(store: &EmailStore, account_id: &str) -> Result<ImapSmtpProvider, String> {
    let account = store
        .account(account_id)?
        .ok_or_else(|| format!("邮件账号不存在: {}", account_id))?;
    let password = super::load_password(account_id)?;
    let data_dir = store
        .db_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(ImapSmtpProvider::new(account, password, data_dir))
}

/// 尽力刷新服务器文件夹列表并清理本地已不存在的文件夹（失败不影响主流程）。
async fn refresh_folders_best_effort(store: &EmailStore, account_id: &str, context: &str) {
    match make_provider(store, account_id) {
        Ok(provider) => {
            if let Err(e) = sync::refresh_folders(&provider, account_id, store).await {
                log::warn!("[email-sync] 刷新文件夹列表失败（{}）: {}", context, e);
            }
        }
        Err(e) => log::warn!("[email-sync] 创建 IMAP 客户端失败（{}）: {}", context, e),
    }
}

async fn ensure_connection(
    conn: &mut Option<ImapSyncSession>,
    store: &EmailStore,
    account_id: &str,
) -> Result<(), String> {
    if conn.is_none() {
        *conn = Some(ImapSyncSession::new(make_provider(store, account_id)?));
    }
    Ok(())
}

fn account_snapshot(store: &EmailStore, account_id: &str) -> (bool, u32, i64, String, u32, i64) {
    let folders = store.folders(account_id).unwrap_or_default();
    let mut initial_done = !folders.is_empty();
    let mut last_success = 0i64;
    let mut last_error = String::new();
    let mut failures = 0u32;
    let mut next_retry = 0i64;
    for folder in &folders {
        match store.sync_state(account_id, &folder.path) {
            Ok(Some(state)) => {
                if !state.initial_sync_done {
                    initial_done = false;
                }
                last_success = last_success.max(state.last_success_at);
                if !state.last_error.is_empty() {
                    last_error = state.last_error.clone();
                }
                failures = failures.max(state.consecutive_failures);
                if state.next_retry_at > next_retry {
                    next_retry = state.next_retry_at;
                }
            }
            _ => initial_done = false,
        }
    }
    if let Ok(Some(state)) = store.sync_state(account_id, "") {
        if !state.last_error.is_empty() {
            last_error = state.last_error.clone();
        }
        failures = failures.max(state.consecutive_failures);
        if state.next_retry_at > next_retry {
            next_retry = state.next_retry_at;
        }
    }
    let pending = store.account_pending_sync_count(account_id).unwrap_or(0);
    (initial_done, pending, last_success, last_error, failures, next_retry)
}

fn emit_state(app: &AppHandle, store: &EmailStore, account_id: &str, mode: &str, phase: &str) {
    let (initial_done, pending_queue, last_success_at, last_error, failures, next_retry_at) =
        account_snapshot(store, account_id);
    let _ = app.emit(
        "email://sync-state",
        MailSyncStateEvent {
            account_id: account_id.to_string(),
            mode: mode.to_string(),
            phase: phase.to_string(),
            initial_done,
            pending_queue,
            last_error,
            consecutive_failures: failures,
            next_retry_at,
            last_success_at,
        },
    );
}

fn emit_changed(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    folder: &EmailFolder,
    outcome: &FolderSyncOutcome,
) {
    let initial_done = account_snapshot(store, account_id).0;
    let _ = app.emit(
        "email://changed",
        MailChangedEvent {
            account_id: account_id.to_string(),
            folder_id: Some(folder.id.clone()),
            folder_role: folder.role.clone(),
            added: outcome.indexed + outcome.messages,
            removed: outcome.removed + outcome.purged,
            flags_updated: outcome.flags_updated,
            new_mail_count: outcome.new_mail,
            initial_done,
        },
    );
}

async fn sleep_or_shutdown(duration: Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    if *shutdown.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        changed = shutdown.changed() => changed.is_err() || *shutdown.borrow(),
    }
}

async fn run_initial_step(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    conn: &mut Option<ImapSyncSession>,
    limiter: &Arc<Semaphore>,
) -> Result<(bool, FolderSyncOutcome), String> {
    let _permit = limiter.acquire().await.ok();
    ensure_connection(conn, store, account_id).await?;
    let mut folders = store.folders(account_id)?;
    folders.sort_by_key(|f| super::sync::role_priority(&f.role));
    let mut total = FolderSyncOutcome::default();
    let mut did_any = false;

    'outer: for _ in 0..INITIAL_STEP_BATCHES {
        for folder in &folders {
            let state = store.sync_state(account_id, &folder.path)?;
            let needs_work = match &state {
                Some(s) => !s.initial_sync_done,
                None => true,
            };
            if !needs_work {
                continue;
            }
            let session = conn.as_mut().ok_or_else(|| "IMAP 连接未初始化".to_string())?;
            let outcome = sync::initial_step(session, folder, store, 1).await?;
            let worked = outcome.indexed > 0
                || outcome.messages > 0
                || outcome.queued > 0
                || outcome.purged > 0
                || outcome.failures > 0
                || outcome.more;
            total.merge(&outcome);
            if worked {
                did_any = true;
                emit_changed(app, store, account_id, folder, &outcome);
                break 'outer;
            }
        }
        break;
    }
    let pending = store.has_pending_initial_sync(account_id).unwrap_or(false);
    emit_state(
        app,
        store,
        account_id,
        if pending { "initial" } else { "idle" },
        if pending { "initial_index_or_body" } else { "idle" },
    );
    Ok((did_any, total))
}

fn folders_with_due_queue(store: &EmailStore, account_id: &str) -> Vec<EmailFolder> {
    let mut out = Vec::new();
    if let Ok(folders) = store.folders(account_id) {
        for folder in folders {
            if let Ok(Some(state)) = store.sync_state(account_id, &folder.path) {
                if state.uid_validity != 0
                    && store
                        .sync_queue_count(account_id, &folder.path, state.uid_validity)
                        .unwrap_or(0)
                        > 0
                {
                    out.push(folder);
                }
            }
        }
    }
    out
}

async fn run_delta_for_folders(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    conn: &mut Option<ImapSyncSession>,
    folder_path: Option<String>,
) -> Result<SyncResult, String> {
    ensure_connection(conn, store, account_id).await?;
    let mut folders = store.folders(account_id)?;
    if let Some(path) = folder_path.as_deref() {
        folders.retain(|f| f.path == path);
        if folders.is_empty() {
            return Err("文件夹不存在".to_string());
        }
    }
    folders.sort_by_key(|f| super::sync::role_priority(&f.role));
    let mut result = SyncResult {
        folders: folders.len() as u32,
        messages: 0,
        attachments: 0,
        purged: 0,
        removed: 0,
        flags_updated: 0,
        index_jobs: 0,
    };
    let mut failures: Vec<String> = Vec::new();
    for folder in &folders {
        let session = conn.as_mut().ok_or_else(|| "IMAP 连接未初始化".to_string())?;
        match sync::sync_delta(session, folder, store, DELTA_STEP_BATCHES).await {
            Ok(outcome) => {
                result.messages += outcome.messages;
                result.attachments += outcome.attachments;
                result.purged += outcome.purged;
                result.removed += outcome.removed;
                result.flags_updated += outcome.flags_updated;
                if outcome.indexed > 0
                    || outcome.messages > 0
                    || outcome.removed > 0
                    || outcome.purged > 0
                    || outcome.flags_updated > 0
                    || outcome.queued > 0
                {
                    emit_changed(app, store, account_id, folder, &outcome);
                }
            }
            Err(e) => {
                if sync::is_nonexistent_mailbox(&e) {
                    log::warn!(
                        "[email-sync] 文件夹 {} 在服务器已不存在，刷新文件夹列表并跳过: {}",
                        folder.path,
                        e
                    );
                    refresh_folders_best_effort(store, account_id, "清理失效文件夹").await;
                    continue;
                }
                failures.push(format!("{}: {}", folder.path, e));
                sync::record_failure(store, account_id, &folder.path, &e);
                log::warn!("[email-sync] 同步文件夹 {} 失败: {}", folder.path, e);
                if let Some(session) = conn.as_mut() {
                    session.reset();
                }
            }
        }
    }
    if !folders.is_empty() && failures.len() == folders.len() {
        emit_state(app, store, account_id, "backoff", "delta");
        return Err(format!("同步失败: {}", failures.join("; ")));
    }
    emit_state(app, store, account_id, "idle", "delta");
    Ok(result)
}

fn emit_reconcile(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    folder: &EmailFolder,
    outcome: &FolderSyncOutcome,
) {
    if outcome.removed > 0 || outcome.flags_updated > 0 {
        emit_changed(app, store, account_id, folder, outcome);
    }
}

async fn run_periodic(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    conn: &mut Option<ImapSyncSession>,
    last_slow: &mut Instant,
    last_reconcile: &mut Instant,
    limiter: &Arc<Semaphore>,
) {
    let _permit = limiter.acquire().await.ok();
    let now = Instant::now();
    for folder in folders_with_due_queue(store, account_id) {
        if conn.is_none() {
            if let Err(e) = ensure_connection(conn, store, account_id).await {
                log::warn!("[email-sync] 周期任务连接失败: {}", e);
                return;
            }
        }
        let session = conn.as_mut().unwrap();
        match sync::process_queue(session, &folder, store, Some(&["full"]), 1).await {
            Ok(mut outcome) => {
                if outcome.messages > 0 || outcome.attachments > 0 {
                    // 周期队列这里只处理 Delta 产生的 full 阶段，消息入库即新邮件。
                    outcome.new_mail = outcome.messages;
                    emit_changed(app, store, account_id, &folder, &outcome);
                }
            }
            Err(e) => {
                if sync::is_nonexistent_mailbox(&e) {
                    log::warn!(
                        "[email-sync] 文件夹 {} 在服务器已不存在，刷新文件夹列表: {}",
                        folder.path,
                        e
                    );
                    session.reset();
                    refresh_folders_best_effort(store, account_id, "清理失效文件夹").await;
                    continue;
                }
                log::warn!("[email-sync] 重试队列失败 {}: {}", folder.path, e);
                sync::record_failure(store, account_id, &folder.path, &e);
                let _ = sync::record_account_failure(store, account_id, &e);
                session.reset();
            }
        }
    }

    if now.duration_since(*last_slow) >= SLOW_DELTA_INTERVAL {
        *last_slow = now;
        let mut folders = store.folders(account_id).unwrap_or_default();
        folders.retain(|f| f.role != "inbox");
        folders.sort_by_key(|f| super::sync::role_priority(&f.role));
        for folder in folders {
            if let Ok(Some(state)) = store.sync_state(account_id, &folder.path) {
                if state.next_retry_at > now_unix() {
                    continue;
                }
            }
            if conn.is_none() {
                if ensure_connection(conn, store, account_id).await.is_err() {
                    return;
                }
            }
            let session = conn.as_mut().unwrap();
            match sync::sync_delta(session, &folder, store, 1).await {
                Ok(outcome) => {
                    if outcome.messages > 0
                        || outcome.indexed > 0
                        || outcome.queued > 0
                        || outcome.removed > 0
                    {
                        emit_changed(app, store, account_id, &folder, &outcome);
                    }
                }
                Err(e) => {
                    if sync::is_nonexistent_mailbox(&e) {
                        log::warn!(
                            "[email-sync] 文件夹 {} 在服务器已不存在，刷新文件夹列表: {}",
                            folder.path,
                            e
                        );
                        session.reset();
                        refresh_folders_best_effort(store, account_id, "清理失效文件夹").await;
                        continue;
                    }
                    log::warn!("[email-sync] 低频增量失败 {}: {}", folder.path, e);
                    sync::record_failure(store, account_id, &folder.path, &e);
                    let _ = sync::record_account_failure(store, account_id, &e);
                    session.reset();
                }
            }
        }
        emit_state(app, store, account_id, "idle", "delta_other_folders");
    }

    if now.duration_since(*last_reconcile) >= RECONCILE_INTERVAL {
        *last_reconcile = now;
        if let Ok(provider) = make_provider(store, account_id) {
            if let Err(e) = sync::refresh_folders(&provider, account_id, store).await {
                log::warn!("[email-sync] 刷新文件夹列表失败: {}", e);
            }
            if let Err(e) = sync::drain_pending_flags(&provider, account_id, store).await {
                log::warn!("[email-sync] 推送离线 FLAGS 失败: {}", e);
            }
        }
        let mut folders = store.folders(account_id).unwrap_or_default();
        folders.sort_by_key(|f| super::sync::role_priority(&f.role));
        for folder in folders {
            if conn.is_none() {
                if ensure_connection(conn, store, account_id).await.is_err() {
                    return;
                }
            }
            let session = conn.as_mut().unwrap();
            match sync::reconcile_folder(session, &folder, store, true, true).await {
                Ok(outcome) => emit_reconcile(app, store, account_id, &folder, &outcome),
                Err(e) => {
                    if sync::is_nonexistent_mailbox(&e) {
                        log::warn!(
                            "[email-sync] 文件夹 {} 在服务器已不存在，刷新文件夹列表: {}",
                            folder.path,
                            e
                        );
                        session.reset();
                        refresh_folders_best_effort(store, account_id, "清理失效文件夹").await;
                        continue;
                    }
                    log::warn!("[email-sync] 后台核对失败 {}: {}", folder.path, e);
                    sync::record_failure(store, account_id, &folder.path, &e);
                    let _ = sync::record_account_failure(store, account_id, &e);
                    session.reset();
                }
            }
        }
        emit_state(app, store, account_id, "idle", "reconcile");
    }
}

async fn handle_command(
    app: &AppHandle,
    store: &EmailStore,
    account_id: &str,
    conn: &mut Option<ImapSyncSession>,
    limiter: &Arc<Semaphore>,
    rx: &mut mpsc::Receiver<SyncCommand>,
    cmd: SyncCommand,
) {
    match cmd {
        SyncCommand::Delta {
            folder_path,
            reply,
            manual,
        } => {
            let _permit = limiter.acquire().await.ok();
            let mut all = folder_path.is_none();
            let mut paths: HashSet<String> = folder_path.into_iter().collect();
            let mut replies: Vec<oneshot::Sender<Result<SyncResult, String>>> =
                reply.into_iter().collect();
            let mut manual = manual;
            while let Ok(next) = rx.try_recv() {
                match next {
                    SyncCommand::Delta {
                        folder_path: fp,
                        reply: r,
                        manual: m,
                    } => {
                        manual = manual || m;
                        if fp.is_none() {
                            all = true;
                        } else if let Some(p) = fp {
                            paths.insert(p);
                        }
                        if let Some(r) = r {
                            replies.push(r);
                        }
                    }
                }
            }
            if manual {
                let _ = sync::clear_account_failure(store, account_id);
            }
            // 手动“同步”先刷新文件夹列表：Gmail 的本地化文件夹名会随界面语言变化，
            // 已删除的标签也可能短暂残留；直接按旧缓存 SELECT 会报 [NONEXISTENT]。
            // LIST 成功后 refresh_folders 会 prune 掉服务器已不存在的本地文件夹与同步状态。
            if manual {
                refresh_folders_best_effort(store, account_id, "手动同步前").await;
            }
            emit_state(app, store, account_id, "syncing", "delta");
            let result = if all {
                run_delta_for_folders(app, store, account_id, conn, None).await
            } else if paths.len() == 1 {
                let path = paths.into_iter().next().unwrap();
                run_delta_for_folders(app, store, account_id, conn, Some(path)).await
            } else {
                let mut aggregate = SyncResult {
                    folders: 0,
                    messages: 0,
                    attachments: 0,
                    purged: 0,
                    removed: 0,
                    flags_updated: 0,
                    index_jobs: 0,
                };
                let mut first_err: Option<String> = None;
                let mut succeeded = false;
                for path in paths {
                    match run_delta_for_folders(app, store, account_id, conn, Some(path)).await {
                        Ok(r) => {
                            succeeded = true;
                            aggregate.folders += r.folders;
                            aggregate.messages += r.messages;
                            aggregate.attachments += r.attachments;
                            aggregate.purged += r.purged;
                            aggregate.removed += r.removed;
                            aggregate.flags_updated += r.flags_updated;
                            aggregate.index_jobs += r.index_jobs;
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                if succeeded {
                    Ok(aggregate)
                } else {
                    Err(first_err.unwrap_or_else(|| "同步失败".to_string()))
                }
            };
            if result.is_err() {
                if let Some(session) = conn.as_mut() {
                    session.reset();
                }
                if let Err(e) = &result {
                    let _ = sync::record_account_failure(store, account_id, e);
                }
            } else {
                let _ = sync::clear_account_failure(store, account_id);
            }
            for reply in replies {
                let _ = reply.send(result.clone());
            }
        }
    }
}

enum AccountGate {
    Ready,
    Wait(u64),
    Paused,
}

fn account_gate(store: &EmailStore, account_id: &str) -> AccountGate {
    let now = now_unix();
    match store.sync_state(account_id, "") {
        Ok(Some(state)) => {
            if state.status == "auth_error" && state.next_retry_at == 0 {
                AccountGate::Paused
            } else if state.next_retry_at > now {
                AccountGate::Wait((state.next_retry_at - now) as u64)
            } else {
                AccountGate::Ready
            }
        }
        _ => AccountGate::Ready,
    }
}

async fn account_worker(
    app: AppHandle,
    store: Arc<EmailStore>,
    account_id: String,
    mut rx: mpsc::Receiver<SyncCommand>,
    mut shutdown: watch::Receiver<bool>,
    work_limiter: Arc<Semaphore>,
) {
    let mut conn: Option<ImapSyncSession> = None;
    let mut initialized = false;
    let mut initial_pending = true;
    let mut last_slow = Instant::now();
    let mut last_reconcile = Instant::now();
    emit_state(&app, &store, &account_id, "starting", "initial");

    let mut ticker = tokio::time::interval(TICK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await;

    while !*shutdown.borrow() {
        // 账号级统一退避 / 认证暂停：所有自动路径先过闸门，只有手动触发可唤醒。
        match account_gate(&store, &account_id) {
            AccountGate::Paused => {
                emit_state(&app, &store, &account_id, "auth_error", "auth_paused");
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() { break; }
                    }
                    cmd = rx.recv() => {
                        match cmd {
                            Some(cmd) => {
                                if matches!(&cmd, SyncCommand::Delta { manual: true, .. }) {
                                    handle_command(&app, &store, &account_id, &mut conn, &work_limiter, &mut rx, cmd).await;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
                continue;
            }
            AccountGate::Wait(secs) => {
                emit_state(&app, &store, &account_id, "backoff", "retry_wait");
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() { break; }
                    }
                    cmd = rx.recv() => {
                        match cmd {
                            Some(cmd) => {
                                if matches!(&cmd, SyncCommand::Delta { manual: true, .. }) {
                                    handle_command(&app, &store, &account_id, &mut conn, &work_limiter, &mut rx, cmd).await;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(secs.min(60))) => {}
                }
                continue;
            }
            AccountGate::Ready => {}
        }

        if !initialized {
            let folders = store.folders(&account_id).unwrap_or_default();
            if folders.is_empty() {
                match make_provider(&store, &account_id) {
                    Ok(provider) => match sync::refresh_folders(&provider, &account_id, &store).await {
                        Ok(_) => {
                            initialized = true;
                            emit_state(&app, &store, &account_id, "initial", "initial_index");
                        }
                        Err(e) => {
                            let msg = format!("读取邮箱文件夹失败: {}", e);
                            log::warn!("[email-sync] {}", msg);
                            let _ = sync::record_account_failure(&store, &account_id, &msg);
                            emit_state(
                                &app,
                                &store,
                                &account_id,
                                if sync::is_auth_error(&msg) { "auth_error" } else { "backoff" },
                                "initial",
                            );
                            continue;
                        }
                    },
                    Err(e) => {
                        log::warn!("[email-sync] 初始化账号失败: {}", e);
                        let _ = sync::record_account_failure(&store, &account_id, &e);
                        emit_state(
                            &app,
                            &store,
                            &account_id,
                            if sync::is_auth_error(&e) { "auth_error" } else { "backoff" },
                            "initial",
                        );
                        continue;
                    }
                }
            } else {
                initialized = true;
            }
        }

        if initial_pending {
            match rx.try_recv() {
                Ok(cmd) => {
                    handle_command(&app, &store, &account_id, &mut conn, &work_limiter, &mut rx, cmd).await;
                    continue;
                }
                Err(mpsc::error::TryRecvError::Empty) => {}
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
            if store.account_due_sync_count(&account_id).unwrap_or(0) > 0 {
                run_periodic(
                    &app,
                    &store,
                    &account_id,
                    &mut conn,
                    &mut last_slow,
                    &mut last_reconcile,
                    &work_limiter,
                )
                .await;
                continue;
            }
            emit_state(&app, &store, &account_id, "initial", "initial_index_or_body");
            match run_initial_step(&app, &store, &account_id, &mut conn, &work_limiter).await {
                Ok((did_any, _outcome)) => {
                    if did_any {
                        let _ = sync::clear_account_failure(&store, &account_id);
                    }
                    initial_pending = store
                        .has_pending_initial_sync(&account_id)
                        .unwrap_or(false);
                    if initial_pending && !did_any {
                        let wait = store
                            .account_next_sync_retry_at(&account_id)
                            .ok()
                            .flatten()
                            .map(|t| (t - now_unix()).max(1) as u64)
                            .unwrap_or(3)
                            .min(60);
                        if sleep_or_shutdown(Duration::from_secs(wait), &mut shutdown).await {
                            break;
                        }
                    }
                }
                Err(e) => {
                    if sync::is_nonexistent_mailbox(&e) {
                        log::warn!("[email-sync] 首次全量遇到失效文件夹，刷新后重试: {}", e);
                        refresh_folders_best_effort(&store, &account_id, "清理失效文件夹").await;
                        if let Some(session) = conn.as_mut() {
                            session.reset();
                        }
                        continue;
                    }
                    log::warn!("[email-sync] 首次全量同步失败: {}", e);
                    let folders = store.folders(&account_id).unwrap_or_default();
                    for folder in &folders {
                        let state = store
                            .sync_state(&account_id, &folder.path)
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        if !state.initial_sync_done {
                            sync::record_failure(&store, &account_id, &folder.path, &e);
                        }
                    }
                    if let Some(session) = conn.as_mut() {
                        session.reset();
                    }
                    let _ = sync::record_account_failure(&store, &account_id, &e);
                    emit_state(
                        &app,
                        &store,
                        &account_id,
                        if sync::is_auth_error(&e) { "auth_error" } else { "backoff" },
                        "initial",
                    );
                }
            }
            continue;
        }

        if store.has_pending_initial_sync(&account_id).unwrap_or(false) {
            initial_pending = true;
            continue;
        }

        match rx.try_recv() {
            Ok(cmd) => {
                handle_command(&app, &store, &account_id, &mut conn, &work_limiter, &mut rx, cmd).await;
                continue;
            }
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
        if store.account_due_sync_count(&account_id).unwrap_or(0) > 0 {
            run_periodic(
                &app,
                &store,
                &account_id,
                &mut conn,
                &mut last_slow,
                &mut last_reconcile,
                &work_limiter,
            )
            .await;
            continue;
        }

        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(cmd) => handle_command(&app, &store, &account_id, &mut conn, &work_limiter, &mut rx, cmd).await,
                    None => break,
                }
            }
            _ = ticker.tick() => {
                run_periodic(
                    &app,
                    &store,
                    &account_id,
                    &mut conn,
                    &mut last_slow,
                    &mut last_reconcile,
                    &work_limiter,
                ).await;
            }
        }
    }
    emit_state(&app, &store, &account_id, "stopped", "idle");
    if let Some(mut session) = conn {
        session.reset();
    }
}

fn jitter_secs(base: u64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let span = base / 5;
    if span == 0 {
        base
    } else {
        base.saturating_sub(span) + nanos % (span * 2 + 1)
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn send_delta(tx: &mpsc::Sender<SyncCommand>, folder_path: &str) {
    let _ = tx
        .send(SyncCommand::Delta {
            folder_path: Some(folder_path.to_string()),
            reply: None,
            manual: false,
        })
        .await;
}

async fn idle_watcher(
    app: AppHandle,
    store: Arc<EmailStore>,
    account_id: String,
    tx: mpsc::Sender<SyncCommand>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        if *shutdown.borrow() {
            break;
        }
        match account_gate(&store, &account_id) {
            AccountGate::Paused => {
                emit_state(&app, &store, &account_id, "auth_error", "auth_paused");
                if sleep_or_shutdown(Duration::from_secs(60), &mut shutdown).await {
                    break;
                }
                continue;
            }
            AccountGate::Wait(secs) => {
                emit_state(&app, &store, &account_id, "backoff", "retry_wait");
                if sleep_or_shutdown(Duration::from_secs(secs.min(60)), &mut shutdown).await {
                    break;
                }
                continue;
            }
            AccountGate::Ready => {}
        }
        let inbox = match store.folders(&account_id) {
            Ok(folders) => folders.into_iter().find(|f| f.role == "inbox"),
            Err(_) => None,
        };
        let Some(folder) = inbox else {
            if sleep_or_shutdown(Duration::from_secs(2), &mut shutdown).await {
                break;
            }
            continue;
        };
        let provider = match make_provider(&store, &account_id) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("[email-sync] watcher 读取账号失败: {}", e);
                let _ = sync::record_account_failure(&store, &account_id, &e);
                emit_state(
                    &app,
                    &store,
                    &account_id,
                    if sync::is_auth_error(&e) { "auth_error" } else { "backoff" },
                    "idle_connect",
                );
                continue;
            }
        };
        let mut watcher = ImapIdleWatcher::new(provider, folder.path.clone());
        match watcher.supports_idle().await {
            Ok(true) => {
                let _ = sync::clear_account_failure(&store, &account_id);
                send_delta(&tx, &folder.path).await;
                loop {
                    tokio::select! {
                        biased;
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                return;
                            }
                        }
                        result = watcher.wait_once(IDLE_WAIT_TIMEOUT) => {
                            match result {
                                Ok(IdleWait::Changed) => {
                                    tokio::time::sleep(Duration::from_millis(250)).await;
                                    send_delta(&tx, &folder.path).await;
                                }
                                Ok(IdleWait::Timeout) => {
                                    send_delta(&tx, &folder.path).await;
                                }
                                Err(e) => {
                                    log::warn!("[email-sync] IDLE 连接异常，准备重连: {}", e);
                                    let _ = sync::record_account_failure(&store, &account_id, &e);
                                    emit_state(
                                        &app,
                                        &store,
                                        &account_id,
                                        if sync::is_auth_error(&e) { "auth_error" } else { "backoff" },
                                        "idle_reconnect",
                                    );
                                    watcher.reset();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Ok(false) => {
                watcher.reset();
                loop {
                    match account_gate(&store, &account_id) {
                        AccountGate::Paused => {
                            if sleep_or_shutdown(Duration::from_secs(60), &mut shutdown).await {
                                return;
                            }
                            continue;
                        }
                        AccountGate::Wait(secs) => {
                            if sleep_or_shutdown(Duration::from_secs(secs.min(60)), &mut shutdown).await {
                                return;
                            }
                            continue;
                        }
                        AccountGate::Ready => {}
                    }
                    send_delta(&tx, &folder.path).await;
                    let delay = Duration::from_secs(jitter_secs(INBOX_POLL_INTERVAL.as_secs()));
                    if sleep_or_shutdown(delay, &mut shutdown).await {
                        return;
                    }
                }
            }
            Err(e) => {
                log::warn!("[email-sync] IDLE 能力检测失败: {}", e);
                let _ = sync::record_account_failure(&store, &account_id, &e);
                emit_state(
                    &app,
                    &store,
                    &account_id,
                    if sync::is_auth_error(&e) { "auth_error" } else { "backoff" },
                    "idle_connect",
                );
            }
        }
    }
}
