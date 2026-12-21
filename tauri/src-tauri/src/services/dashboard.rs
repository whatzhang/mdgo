//! Dashboard 快捷面板聚合服务。
//!
//! 设计目标（D1）：
//! - 前端只发一次 IPC，拿到各卡片的完整快照；
//! - 阻塞型数据源（Git 子进程 / SQLite / 文件扫描 / keyring）在阻塞线程并行执行，
//!   异步数据源并发等待；每个 section 独立捕获错误，不拖垮整个面板；
//! - 状态类数据实时读取；Git / 邮件 / 会话 / GitHub 设置统计 / 最近新增做短 TTL 缓存；
//! - 不返回 token / 密码等敏感明文。
//!
//! 当前快照不包含“全局搜索最近记录”（D2：前端 localStorage 按库维护）。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use walkdir::WalkDir;

use crate::core::db::utils::IgnoreMatcher;
use crate::core::email::{EmailStore, ListQuery};
use crate::core::git::{CancelFlag, GitError, GitReadService, LogQuery, RefKind, RefsQuery};
use crate::core::knowledge::githubstars;
use crate::core::sync::types::SyncSnapshot;
use crate::core::sync::SyncManager;
use crate::core::vpn::VpnManager;
use crate::core::Indexer;
use crate::AppState;

// 慢数据源统一 30 分钟缓存：过期后切到 Dashboard 自动重采并回写；
// 用户也可点面板「快捷操作」行右侧的刷新按钮（force_refresh）立即重采。
// 实时分区（VPN 状态 / 索引状态 / 同步状态）不走缓存，仍每次现读。
const SNAPSHOT_TTL: Duration = Duration::from_secs(30 * 60);
const GIT_TTL: Duration = SNAPSHOT_TTL;
const EMAIL_TTL: Duration = SNAPSHOT_TTL;
const GITHUB_TTL: Duration = SNAPSHOT_TTL;
const CREATIONS_TTL: Duration = SNAPSHOT_TTL;
const VPN_NODE_TTL: Duration = SNAPSHOT_TTL;

const CREATION_MAX_DEPTH: usize = 20;
const KANBAN_HEADER_BYTES: usize = 8192;
const ERROR_MAX_CHARS: usize = 500;

// ─── DTO ───

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardQuickSnapshot {
    pub dir_path: String,
    pub generated_at: i64,
    pub vpn: DashboardVpn,
    pub index: DashboardIndex,
    pub sync: DashboardSync,
    pub github_stars: DashboardGithubStars,
    pub git: DashboardGit,
    pub email: DashboardEmail,
    pub creations: DashboardCreations,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardVpn {
    /// connected | degraded | connecting | disconnected | error
    pub state: String,
    pub node: Option<String>,
    pub delay_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardIndex {
    /// ready | unindexed | indexing | maintaining | stale | error
    pub state: String,
    pub indexed_at_ms: i64,
    pub file_count: u32,
    pub chunk_count: u32,
    pub stale: bool,
    pub stale_kinds: Vec<String>,
    /// 仅作为 kb-progress 事件到达前的占位；前端会在事件中写入实时进度
    pub percent: Option<u8>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub last_error_at_ms: i64,
    pub last_attempt_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardSync {
    /// unconfigured | unbound | unauthorized | never | syncing | cancelling |
    /// paused | failed | cancelled | synced | error
    pub state: String,
    pub last_sync_at_ms: i64,
    pub files_synced: usize,
    pub percent: Option<u8>,
    pub current: Option<String>,
    pub message: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardGithubStars {
    /// unconfigured | never | syncing | failed | synced | error
    pub state: String,
    pub last_synced_at_ms: Option<i64>,
    pub last_failed_at_ms: Option<i64>,
    pub total: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardGit {
    /// ok | not_repo | unborn | error
    pub state: String,
    pub oid: Option<String>,
    pub subject: Option<String>,
    pub committed_at_ms: Option<i64>,
    pub branch: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardEmail {
    /// ok | empty | unconfigured | error
    pub state: String,
    pub message: Option<DashboardEmailMessage>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardEmailMessage {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_email: String,
    pub date_ms: i64,
    pub unread: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardCreations {
    pub items: Vec<DashboardCreation>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardCreation {
    /// chart | whiteboard | canvas | mindmap | outline | kanban
    pub kind: String,
    pub name: String,
    pub path: String,
    pub mtime_ms: i64,
}

impl DashboardGit {
    fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            state: "error".into(),
            error: Some(truncate_message(&message)),
            ..Default::default()
        }
    }
}

impl DashboardGithubStars {
    fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            state: "error".into(),
            error: Some(truncate_message(&message)),
            ..Default::default()
        }
    }
}

impl DashboardEmail {
    fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            state: "error".into(),
            error: Some(truncate_message(&message)),
            ..Default::default()
        }
    }
}

impl DashboardSync {
    fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            state: "error".into(),
            error: Some(truncate_message(&message)),
            ..Default::default()
        }
    }
}

// ─── 缓存 ───

struct TtlCache<T> {
    map: Mutex<HashMap<String, (Instant, T)>>,
}

impl<T> TtlCache<T> {
    fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: &str, ttl: Duration) -> Option<T>
    where
        T: Clone,
    {
        let guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let (at, value) = guard.get(key)?;
        if at.elapsed() <= ttl {
            Some(value.clone())
        } else {
            None
        }
    }

    fn set(&self, key: String, value: T) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 128 {
            // 保留仍可能命中 TTL 的条目，避免高并发下把 30 分钟内的有效缓存误删
            guard.retain(|_, (at, _)| at.elapsed() < SNAPSHOT_TTL);
        }
        guard.insert(key, (Instant::now(), value));
    }

    fn invalidate(&self, key: &str) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

#[derive(Clone)]
struct VpnNodeMeta {
    node: String,
    delay_ms: Option<u64>,
}

#[derive(Clone, Default)]
struct GithubBase {
    last_synced_at_ms: Option<i64>,
    last_failed_at_ms: Option<i64>,
    last_error: Option<String>,
    total: i64,
}

struct DashboardCaches {
    git: TtlCache<DashboardGit>,
    email: TtlCache<DashboardEmail>,
    github: TtlCache<GithubBase>,
    creations: TtlCache<Vec<DashboardCreation>>,
    vpn_node: TtlCache<VpnNodeMeta>,
}

fn caches() -> &'static DashboardCaches {
    static CACHE: OnceLock<DashboardCaches> = OnceLock::new();
    CACHE.get_or_init(|| DashboardCaches {
        git: TtlCache::new(),
        email: TtlCache::new(),
        github: TtlCache::new(),
        creations: TtlCache::new(),
        vpn_node: TtlCache::new(),
    })
}

/// GitHub Star 同步完成后由命令层调用，避免紧接着读取到同步前缓存。
pub fn invalidate_github_cache(dir_path: &str) {
    if let Ok(key) = githubstars::sync_activity_key(dir_path) {
        caches().github.invalidate(&key);
    }
}

// ─── 聚合入口 ───

/// 聚合 Dashboard 左卡片数据。单个数据源失败会写入对应 section 的 error，不影响其它 section。
pub async fn gather(
    app: &AppHandle,
    dir_path: &str,
    force_refresh: bool,
    dir_blacklist: &[String],
    file_blacklist: &[String],
) -> Result<DashboardQuickSnapshot, String> {
    let canonical = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    let dir = canonical.to_string_lossy().to_string();

    let (indexer, email_store, vpn_manager, sync_manager) = {
        let state = app.state::<AppState>();
        (
            state.indexer.clone(),
            state.email_store.clone(),
            app.state::<Arc<VpnManager>>().inner().clone(),
            crate::core::sync::manager(app),
        )
    };

    let vpn_fut = gather_vpn(vpn_manager, force_refresh);
    let dir_for_index = dir.clone();
    let index_fut = async move { gather_index(indexer, &dir_for_index).await };

    let dir_for_sync = dir.clone();
    let sync_handle =
        tokio::task::spawn_blocking(move || gather_sync(sync_manager, &dir_for_sync));

    let dir_for_github = dir.clone();
    let github_handle =
        tokio::task::spawn_blocking(move || gather_github(&dir_for_github, force_refresh));

    let dir_for_git = dir.clone();
    let git_handle = tokio::task::spawn_blocking(move || gather_git(&dir_for_git, force_refresh));

    let email_handle =
        tokio::task::spawn_blocking(move || gather_email(email_store, force_refresh));

    let dir_for_creations = dir.clone();
    let dir_blacklist = dir_blacklist.to_vec();
    let file_blacklist = file_blacklist.to_vec();
    let creations_handle = tokio::task::spawn_blocking(move || {
        gather_creations(
            &dir_for_creations,
            &dir_blacklist,
            &file_blacklist,
            force_refresh,
        )
    });

    let (vpn, index, sync_res, github_res, git_res, email_res, creations_res) =
        tokio::join!(
            vpn_fut,
            index_fut,
            sync_handle,
            github_handle,
            git_handle,
            email_handle,
            creations_handle
        );

    let sync = sync_res.unwrap_or_else(|e| DashboardSync::error(format!("同步查询任务失败: {}", e)));
    let github_stars = github_res
        .unwrap_or_else(|e| DashboardGithubStars::error(format!("GitHub Star 查询任务失败: {}", e)));
    let git = git_res.unwrap_or_else(|e| DashboardGit::error(format!("Git 查询任务失败: {}", e)));
    let email = email_res.unwrap_or_else(|e| DashboardEmail::error(format!("邮件查询任务失败: {}", e)));
    let creations = creations_res.unwrap_or_else(|e| DashboardCreations {
        items: Vec::new(),
        error: Some(format!("最近新增扫描任务失败: {}", e)),
    });

    Ok(DashboardQuickSnapshot {
        dir_path: dir_path.trim().to_string(),
        generated_at: now_ms(),
        vpn,
        index,
        sync,
        github_stars,
        git,
        email,
        creations,
    })
}

// ─── VPN ───

async fn gather_vpn(manager: Arc<VpnManager>, force_refresh: bool) -> DashboardVpn {
    let vpn = manager.state();
    let connection = vpn.connection.state.as_str();
    let core_state = vpn.core.state.as_str();
    let proxy_state = vpn.system_proxy.state.as_str();
    let state = if core_state == "error" || proxy_state == "error" {
        "error"
    } else if connection == "connected" {
        "connected"
    } else if connection == "degraded" {
        "degraded"
    } else if connection == "connecting"
        || matches!(core_state, "starting" | "stopping")
        || matches!(proxy_state, "enabling" | "restoring")
    {
        "connecting"
    } else {
        "disconnected"
    };

    let mut error = None;
    if state == "error" {
        let messages: Vec<String> = [
            vpn.core.message.trim(),
            vpn.system_proxy.message.trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
        error = Some(if messages.is_empty() {
            "VPN 连接异常".to_string()
        } else {
            messages.join("；")
        });
    } else if state == "degraded" {
        let reasons = if !vpn.connection.reasons.is_empty() {
            vpn.connection.reasons.join("；")
        } else {
            vpn.diag
                .as_ref()
                .map(|d| d.conclusion.trim().to_string())
                .unwrap_or_default()
        };
        if !reasons.is_empty() {
            error = Some(reasons);
        }
    }

    let (node, delay_ms) = if matches!(state, "connected" | "degraded") {
        load_vpn_node(&manager, force_refresh).await
    } else {
        (None, None)
    };

    DashboardVpn {
        state: state.to_string(),
        node,
        delay_ms,
        error,
    }
}

async fn load_vpn_node(manager: &VpnManager, force_refresh: bool) -> (Option<String>, Option<u64>) {
    if !force_refresh {
        if let Some(cached) = caches().vpn_node.get("global", VPN_NODE_TTL) {
            return (Some(cached.node), cached.delay_ms);
        }
    }
    match manager.proxies().await {
        Ok(groups) => {
            let chosen = groups
                .iter()
                .find(|g| g.nodes.iter().any(|n| n.name == g.now))
                .or_else(|| groups.first());
            let Some(group) = chosen else {
                return (None, None);
            };
            if group.now.trim().is_empty() {
                return (None, None);
            }
            let delay = group
                .nodes
                .iter()
                .find(|n| n.name == group.now)
                .and_then(|n| n.delay);
            let node = group.now.clone();
            caches().vpn_node.set(
                "global".into(),
                VpnNodeMeta {
                    node: node.clone(),
                    delay_ms: delay,
                },
            );
            (Some(node), delay)
        }
        Err(e) => {
            log::debug!("[dashboard] 读取 VPN 节点失败: {}", e);
            (None, None)
        }
    }
}

// ─── 知识库索引 ───

async fn gather_index(indexer: Arc<Indexer>, dir_path: &str) -> DashboardIndex {
    match indexer.status(dir_path).await {
        Ok(status) => {
            let state = if status.building {
                "indexing"
            } else if !status.last_error.is_empty() {
                "error"
            } else if status.maintaining {
                "maintaining"
            } else if status.stale {
                "stale"
            } else if status.status == "indexed" && status.indexed_at > 0 {
                "ready"
            } else {
                "unindexed"
            };
            let error = if status.last_error.trim().is_empty() {
                None
            } else {
                Some(truncate_message(&status.last_error))
            };
            DashboardIndex {
                state: state.to_string(),
                indexed_at_ms: status.indexed_at as i64,
                file_count: status.file_count,
                chunk_count: status.chunk_count,
                stale: status.stale,
                stale_kinds: status.stale_kinds,
                percent: None,
                message: None,
                error,
                last_error_at_ms: status.last_error_at as i64,
                last_attempt_at_ms: status.last_attempt_at as i64,
            }
        }
        Err(e) => DashboardIndex {
            state: "error".into(),
            error: Some(truncate_message(&e)),
            ..Default::default()
        },
    }
}

// ─── 云同步 ───

fn gather_sync(manager: Arc<SyncManager>, dir_path: &str) -> DashboardSync {
    match manager.state(dir_path) {
        Ok(snapshot) => snapshot_to_dashboard(snapshot, dir_path),
        Err(e) => DashboardSync::error(e),
    }
}

fn snapshot_to_dashboard(snapshot: SyncSnapshot, dir_path: &str) -> DashboardSync {
    let latest_run = snapshot.history.first();
    let latest_run_status = latest_run.map(|r| r.status.as_str()).unwrap_or("");
    let task = snapshot.task.as_ref();
    let last_success_at = snapshot
        .history
        .iter()
        .find(|r| r.status == "success")
        .map(|r| r.finished_at)
        .unwrap_or(snapshot.last_sync_at);
    let last_sync_at_ms = if last_success_at > 0 {
        last_success_at.saturating_mul(1000)
    } else {
        0
    };

    let state = if task.is_none() {
        "unconfigured"
    } else if !same_kb_root(&task.expect("task").root_path, dir_path) {
        "unbound"
    } else if snapshot.status == "cancelling" {
        "cancelling"
    } else if snapshot.status == "running" {
        "syncing"
    } else if task.expect("task").paused {
        "paused"
    } else if !snapshot.authorized {
        "unauthorized"
    } else if snapshot.status == "error" || matches!(latest_run_status, "failed" | "partial") {
        "failed"
    } else if snapshot.status == "cancelled" || latest_run_status == "cancelled" {
        "cancelled"
    } else if last_sync_at_ms == 0 && snapshot.history.is_empty() {
        "never"
    } else {
        "synced"
    };

    let error = if state == "failed" {
        if !snapshot.message.trim().is_empty() {
            Some(truncate_message(&snapshot.message))
        } else if let Some(run) = latest_run {
            if !run.message.trim().is_empty() {
                Some(truncate_message(&run.message))
            } else {
                run.errors
                    .first()
                    .map(|e| truncate_message(e))
                    .filter(|e| !e.is_empty())
            }
        } else {
            None
        }
    } else {
        None
    };

    let (percent, current) = if snapshot.progress.total > 0 {
        let pct = ((snapshot.progress.done as u64 * 100) / snapshot.progress.total as u64).min(100)
            as u8;
        let current = if snapshot.progress.current.trim().is_empty() {
            None
        } else {
            Some(snapshot.progress.current.clone())
        };
        (Some(pct), current)
    } else {
        (None, None)
    };

    let message = if snapshot.message.trim().is_empty() {
        None
    } else {
        Some(truncate_message(&snapshot.message))
    };

    DashboardSync {
        state: state.to_string(),
        last_sync_at_ms,
        files_synced: snapshot.files_synced,
        percent,
        current,
        message,
        error,
    }
}

fn same_kb_root(a: &str, b: &str) -> bool {
    let normalize = |s: &str| {
        s.replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    };
    let a_norm = normalize(a);
    let b_norm = normalize(b);
    if a_norm.is_empty() || b_norm.is_empty() {
        return false;
    }
    match (
        crate::core::db::global::sanitize_kb_dir(a),
        crate::core::db::global::sanitize_kb_dir(b),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => a_norm.eq_ignore_ascii_case(&b_norm),
    }
}

// ─── GitHub Star ───

fn gather_github(dir_path: &str, force_refresh: bool) -> DashboardGithubStars {
    let activity_key = match githubstars::sync_activity_key(dir_path) {
        Ok(key) => key,
        Err(e) => return DashboardGithubStars::error(e),
    };
    let syncing = githubstars::is_sync_activity(&activity_key);

    match githubstars::sync::load_token() {
        Ok(_) => {}
        Err(githubstars::sync::GitHubError::MissingToken) => {
            return DashboardGithubStars {
                state: "unconfigured".into(),
                ..Default::default()
            };
        }
        Err(e) => return DashboardGithubStars::error(e.to_string()),
    }

    let base = if !force_refresh {
        caches().github.get(&activity_key, GITHUB_TTL)
    } else {
        None
    };
    let base = match base {
        Some(base) => base,
        None => match fetch_github_base(dir_path) {
            Ok(base) => {
                caches().github.set(activity_key.clone(), base.clone());
                base
            }
            Err(e) => return DashboardGithubStars::error(e),
        },
    };

    let state = if syncing {
        "syncing"
    } else if base.last_error.is_some() {
        "failed"
    } else if base.last_synced_at_ms.unwrap_or(0) > 0 {
        "synced"
    } else {
        "never"
    };

    DashboardGithubStars {
        state: state.to_string(),
        last_synced_at_ms: base.last_synced_at_ms,
        last_failed_at_ms: base.last_failed_at_ms,
        total: base.total,
        error: base.last_error,
    }
}

fn fetch_github_base(dir_path: &str) -> Result<GithubBase, String> {
    let store = githubstars::store_for_dir(dir_path)?;
    let guard = store
        .lock()
        .map_err(|e| format!("锁定 GitHub Star 存储失败: {}", e))?;
    let stats = guard.stats()?;
    Ok(GithubBase {
        last_synced_at_ms: guard.last_synced_at(),
        last_failed_at_ms: guard.last_sync_failed_at().filter(|v| *v > 0),
        last_error: guard.last_sync_error(),
        total: stats.total,
    })
}

// ─── Git ───

fn gather_git(dir_path: &str, force_refresh: bool) -> DashboardGit {
    if !force_refresh {
        if let Some(cached) = caches().git.get(dir_path, GIT_TTL) {
            return cached;
        }
    }
    let dto = fetch_git(dir_path);
    if dto.state != "error" {
        caches().git.set(dir_path.to_string(), dto.clone());
    }
    dto
}

fn fetch_git(dir_path: &str) -> DashboardGit {
    let service = GitReadService::new();
    let cancel = CancelFlag::new();
    let query = LogQuery {
        limit: 1,
        strict: false,
        ..Default::default()
    };
    match service.log(dir_path, &query, &cancel) {
        Ok(log) => {
            let branch = service
                .refs(
                    dir_path,
                    &RefsQuery {
                        kind: RefKind::Branches,
                        max: 1,
                    },
                    &cancel,
                )
                .ok()
                .and_then(|refs| refs.current_branch);
            if log.unborn || log.commits.is_empty() {
                return DashboardGit {
                    state: "unborn".into(),
                    branch,
                    ..Default::default()
                };
            }
            let commit = &log.commits[0];
            DashboardGit {
                state: "ok".into(),
                oid: Some(commit.oid.clone()),
                subject: Some(commit.subject.clone()),
                committed_at_ms: Some(commit.author_timestamp.saturating_mul(1000) as i64),
                branch,
                error: None,
            }
        }
        Err(GitError::NotARepo) => DashboardGit {
            state: "not_repo".into(),
            ..Default::default()
        },
        Err(GitError::UnbornHead) => DashboardGit {
            state: "unborn".into(),
            ..Default::default()
        },
        Err(e) => DashboardGit::error(e.to_user_message()),
    }
}

// ─── 邮件 ───

fn gather_email(store: Arc<EmailStore>, force_refresh: bool) -> DashboardEmail {
    if !force_refresh {
        if let Some(cached) = caches().email.get("global", EMAIL_TTL) {
            return cached;
        }
    }
    let dto = fetch_email(&store);
    if dto.state == "ok" {
        caches().email.set("global".into(), dto.clone());
    }
    dto
}

fn fetch_email(store: &EmailStore) -> DashboardEmail {
    let accounts = match store.accounts() {
        Ok(accounts) => accounts,
        Err(e) => return DashboardEmail::error(e),
    };
    let Some(account) = accounts.first() else {
        return DashboardEmail {
            state: "unconfigured".into(),
            ..Default::default()
        };
    };
    let folders = match store.folders(&account.id) {
        Ok(folders) => folders,
        Err(e) => return DashboardEmail::error(e),
    };
    let Some(inbox) = folders.iter().find(|f| f.role == "inbox") else {
        return DashboardEmail {
            state: "empty".into(),
            ..Default::default()
        };
    };
    let messages = match store.list_messages(&ListQuery {
        account_id: account.id.clone(),
        folder_id: inbox.id.clone(),
        limit: Some(1),
        offset: Some(0),
        unread_only: None,
        starred_only: None,
        query: None,
        marker: None,
    }) {
        Ok(messages) => messages,
        Err(e) => return DashboardEmail::error(e),
    };
    let Some(msg) = messages.into_iter().next() else {
        return DashboardEmail {
            state: "empty".into(),
            ..Default::default()
        };
    };
    DashboardEmail {
        state: "ok".into(),
        message: Some(DashboardEmailMessage {
            id: msg.id,
            subject: msg.subject,
            from_name: msg.from.name,
            from_email: msg.from.email,
            date_ms: msg.date.saturating_mul(1000),
            unread: msg.unread,
        }),
        error: None,
    }
}

// ─── 最近新增 ───

#[derive(Clone)]
struct LatestFile {
    mtime_ms: i64,
    name: String,
    path: String,
}

#[derive(Clone)]
struct KanbanCacheEntry {
    mtime_ms: i64,
    size: u64,
    kanban: bool,
}

fn kanban_cache() -> &'static Mutex<HashMap<String, KanbanCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, KanbanCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn gather_creations(
    dir_path: &str,
    dir_blacklist: &[String],
    file_blacklist: &[String],
    force_refresh: bool,
) -> DashboardCreations {
    let cache_key = format!(
        "{}|{}|{}",
        dir_path,
        dir_blacklist.join("\u{1f}"),
        file_blacklist.join("\u{1f}")
    );
    if !force_refresh {
        if let Some(items) = caches().creations.get(&cache_key, CREATIONS_TTL) {
            return DashboardCreations {
                items,
                error: None,
            };
        }
    }
    match scan_creations(dir_path, dir_blacklist, file_blacklist) {
        Ok(items) => {
            caches().creations.set(cache_key, items.clone());
            DashboardCreations {
                items,
                error: None,
            }
        }
        Err(e) => DashboardCreations {
            items: Vec::new(),
            error: Some(truncate_message(&e)),
        },
    }
}

fn scan_creations(
    dir_path: &str,
    dir_blacklist: &[String],
    file_blacklist: &[String],
) -> Result<Vec<DashboardCreation>, String> {
    let root = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
    let filter_root = root.clone();
    let mut latest: HashMap<&'static str, LatestFile> = HashMap::new();
    let mut markdown_candidates: Vec<(i64, u64, String, String, PathBuf)> = Vec::new();

    let walker = WalkDir::new(&root)
        .follow_links(false)
        .max_depth(CREATION_MAX_DEPTH)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let rel = match e.path().strip_prefix(&filter_root) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => return true,
            };
            if e.file_type().is_dir() {
                !ignore.should_skip_dir(&rel)
            } else {
                !ignore.should_skip_file(&rel)
            }
        });

    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                log::warn!("[dashboard] 最近新增扫描跳过条目: {}", e);
                continue;
            }
        };
        if entry.depth() == 0 || !entry.file_type().is_file() {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let rel = match entry.path().strip_prefix(&root) {
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if rel.is_empty() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let ext = entry
            .path()
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mtime_ms = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        match ext.as_str() {
            "mmd" => update_latest(&mut latest, "chart", mtime_ms, &name, &rel),
            "excalidraw" => update_latest(&mut latest, "whiteboard", mtime_ms, &name, &rel),
            "canvas" => update_latest(&mut latest, "canvas", mtime_ms, &name, &rel),
            "mm" => update_latest(&mut latest, "mindmap", mtime_ms, &name, &rel),
            "opml" => update_latest(&mut latest, "outline", mtime_ms, &name, &rel),
            "md" => {
                markdown_candidates.push((
                    mtime_ms,
                    metadata.len(),
                    rel.clone(),
                    name,
                    entry.path().to_path_buf(),
                ));
            }
            _ => {}
        }
    }

    markdown_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    let mut kanban: Option<LatestFile> = None;
    for (mtime_ms, size, rel, name, full_path) in markdown_candidates {
        if md_is_kanban(&full_path, mtime_ms, size) {
            kanban = Some(LatestFile {
                mtime_ms,
                name,
                path: rel,
            });
            break;
        }
    }

    const TYPE_ORDER: [&str; 6] = [
        "chart",
        "whiteboard",
        "canvas",
        "mindmap",
        "outline",
        "kanban",
    ];
    let mut items = Vec::new();
    for kind in TYPE_ORDER {
        let file = if kind == "kanban" {
            kanban.as_ref()
        } else {
            latest.get(kind)
        };
        if let Some(file) = file {
            items.push(DashboardCreation {
                kind: kind.to_string(),
                name: file.name.clone(),
                path: file.path.clone(),
                mtime_ms: file.mtime_ms,
            });
        }
    }
    Ok(items)
}

fn update_latest(
    latest: &mut HashMap<&'static str, LatestFile>,
    kind: &'static str,
    mtime_ms: i64,
    name: &str,
    rel: &str,
) {
    let replace = match latest.get(kind) {
        None => true,
        Some(current) => {
            mtime_ms > current.mtime_ms
                || (mtime_ms == current.mtime_ms && rel < current.path.as_str())
        }
    };
    if replace {
        latest.insert(
            kind,
            LatestFile {
                mtime_ms,
                name: name.to_string(),
                path: rel.to_string(),
            },
        );
    }
}

fn md_is_kanban(path: &Path, mtime_ms: i64, size: u64) -> bool {
    let key = path.to_string_lossy().to_string();
    {
        let guard = kanban_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(&key) {
            if entry.mtime_ms == mtime_ms && entry.size == size {
                return entry.kanban;
            }
        }
    }
    let kanban = read_kanban_header(path);
    let mut guard = kanban_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(
        key,
        KanbanCacheEntry {
            mtime_ms,
            size,
            kanban,
        },
    );
    kanban
}

fn read_kanban_header(path: &Path) -> bool {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut buf = vec![0u8; KANBAN_HEADER_BYTES];
    let read = match file.read(&mut buf) {
        Ok(read) => read,
        Err(_) => return false,
    };
    let text = String::from_utf8_lossy(&buf[..read]);
    is_kanban_text(&text)
}

/// 与前端 `isObsidianKanban` 对齐：frontmatter 起始行 `---` 且包含 `kanban-plugin:`，再以 `---` 结束。
fn is_kanban_text(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return false;
    };
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return false;
    }
    let mut header = String::new();
    for line in lines {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            return header
                .lines()
                .any(|line| line.trim_start().starts_with("kanban-plugin:"));
        }
        header.push_str(line);
    }
    false
}

// ─── 工具函数 ───

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// ─── Agent 总览（右卡片 #dashboard-info-right） ───

/// Token 趋势窗口：含今天在内的最近 7 个自然日。
const AGENT_TOKEN_TREND_DAYS: usize = 7;
/// 记忆注入统计窗口（近 30 天）。
const AGENT_MEMORY_INJECT_DAYS: i64 = 30;

/// 一次 IPC 返回 Dashboard 右卡片（Agent 总览）全部数据。
#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentOverviewSnapshot {
    pub dir_path: String,
    pub generated_at: i64,
    pub model: AgentModelInfo,
    pub kpi: AgentKpi,
    pub token_series: Vec<AgentTokenDay>,
    pub assets: AgentAssets,
    pub recent_sessions: Vec<AgentRecentSession>,
    pub recent_runs: Vec<AgentRecentRun>,
    pub active_tasks: Vec<AgentActiveTask>,
    /// 非致命分区错误：单个数据源失败时仍返回其余板块，前端可提示“部分数据暂不可用”。
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentModelInfo {
    pub configured: bool,
    /// 完整 endpoint 仅用于前端匹配模型接入层名称，不应直接展示（URL 过长会撑破头部）。
    pub endpoint: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentKpi {
    /// 全部会话数（含 Agent / Chat / 文档小助手）。
    pub session_count: u32,
    /// 本月新建会话数（本地自然月）。
    pub session_added_this_month: u32,
    /// 全部角色的消息总数。
    pub message_count: u32,
    /// 用户提问数（role='user'）。
    pub user_message_count: u32,
    /// 近 7 个自然日（含今天）的 Token 合计。
    pub token_total: u64,
    /// 未删除的定时任务数。
    pub scheduled_task_count: u32,
    pub scheduled_enabled_count: u32,
    pub scheduled_paused_count: u32,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentTokenDay {
    /// 本地日期 YYYY-MM-DD。
    pub date: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentAssets {
    /// 当前知识库可见记忆数（本库 ∪ 全局）。
    pub memory: usize,
    /// 近 30 天当前库可见记忆的注入次数。
    pub memory_injected_30d: u64,
    /// 已启用 Skill 数（系统 / 全局 / 项目合并后的当前可见集合）。
    pub skill_enabled: usize,
    /// 已连接 MCP Server 数。
    pub mcp_servers: usize,
    /// 已连接 MCP Server 提供的工具总数。
    pub mcp_tools: usize,
    /// Prompt 模板数（项目 + 全局可见）。
    pub prompt_templates: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentRecentSession {
    /// rag | regular
    pub r#type: String,
    pub id: String,
    pub title: String,
    pub updated_at_ms: i64,
    pub user_message_count: u32,
    /// 会话累计 token（与 chat_sessions.token_usage 同口径）。
    pub token_usage: u32,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentRecentRun {
    pub id: String,
    pub task_title: String,
    pub status: String,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub tool_calls: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentActiveTask {
    pub request_id: String,
    /// rag | chat | doc
    pub mode: String,
    pub status_message: String,
    pub created_at_ms: u64,
}

/// 本地时区「今天」及之前 days-1 天：返回第一天零点毫秒时间戳与升序 YYYY-MM-DD 列表。
fn agent_local_day_series(days: usize) -> (i64, Vec<String>) {
    use chrono::{Duration as ChronoDuration, Local, TimeZone};
    let days = days.max(1);
    let today = Local::now().date_naive();
    let start_date = today - ChronoDuration::days(days.saturating_sub(1) as i64);
    let start_naive = start_date.and_hms_opt(0, 0, 0).expect("00:00:00 恒为合法时间");
    // DST 切换日的零点在极少数时区可能不存在，退回按 UTC 解释同一 wall-clock 时间。
    let start_ms = Local
        .from_local_datetime(&start_naive)
        .earliest()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| start_naive.and_utc().timestamp_millis());
    let dates = (0..days)
        .map(|i| {
            (start_date + ChronoDuration::days(i as i64))
                .format("%Y-%m-%d")
                .to_string()
        })
        .collect();
    (start_ms, dates)
}

/// 本地自然月第一天的零点毫秒时间戳。
fn agent_local_month_start_ms() -> i64 {
    use chrono::{Datelike, Local, TimeZone};
    let now = Local::now();
    let first = chrono::NaiveDate::from_ymd_opt(now.year(), now.month(), 1)
        .unwrap_or_else(|| now.date_naive());
    let naive = first.and_hms_opt(0, 0, 0).expect("00:00:00 恒为合法时间");
    // 与 day_series 相同：极少数 DST 时区没有本地零点时按同一 wall-clock 的 UTC 解释兜底。
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| naive.and_utc().timestamp_millis())
}

/// 聚合右卡片（Agent 总览）数据。各 section 独立采集、独立容错。
pub async fn gather_agent_overview(
    app: &AppHandle,
    dir_path: &str,
) -> Result<AgentOverviewSnapshot, String> {
    let requested_dir = dir_path.trim().to_string();
    let canonical = crate::core::db::global::sanitize_kb_dir(&requested_dir)?;
    let canonical_dir = canonical.to_string_lossy().to_string();

    // 共享句柄：先读一份配置快照，再并行采集各分区。
    let (
        chat_store_result,
        model_cfg,
        memory_store,
        skill_registry,
        mcp_registry,
        agent_tasks,
        schedule_store,
    ) = {
        let state = app.state::<AppState>();
        let chat_store_result = state
            .get_chat_store(&canonical_dir)
            .map_err(|e| format!("打开会话数据库失败: {e}"));
        let model_cfg = {
            let cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner());
            let endpoint = cfg.endpoint.trim().to_string();
            let model = cfg.model.trim().to_string();
            AgentModelInfo {
                configured: !endpoint.is_empty() && !model.is_empty(),
                endpoint: if endpoint.is_empty() {
                    None
                } else {
                    Some(endpoint)
                },
                model: if model.is_empty() {
                    None
                } else {
                    Some(model)
                },
            }
        };
        (
            chat_store_result,
            model_cfg,
            state.memory_store.clone(),
            state.skill_registry.clone(),
            state.mcp.clone(),
            state.agent_tasks.clone(),
            app.try_state::<crate::core::agent_schedule::store::AgentScheduleStore>()
                .map(|s| s.inner().clone()),
        )
    };

    // Token 趋势窗口只计算一次：聊天与定时任务的按日聚合共用同一组本地日期。
    let (series_start_ms, series_dates) = agent_local_day_series(AGENT_TOKEN_TREND_DAYS);

    // 1) 会话 / 消息 / Token 趋势 / 最近会话
    let chat_handle = tokio::task::spawn_blocking(
        move || -> Result<(AgentKpi, Vec<AgentTokenDay>, Vec<AgentRecentSession>, Vec<String>), String> {
            let store = chat_store_result?;
            let mut warnings: Vec<String> = Vec::new();

            let (session_count, session_added_this_month) = store
                .session_overview_counts(agent_local_month_start_ms())
                .map_err(|e| format!("会话统计: {e}"))?;
            let (message_count, user_message_count) = store
                .message_overview_counts()
                .map_err(|e| format!("消息统计: {e}"))?;

            // 零填充最近 7 个自然日：没有消息的日子也保留为 0，避免折线图少点、日期不等距。
            let rows = store
                .daily_messages_since(series_start_ms)
                .map_err(|e| format!("Token 统计: {e}"))?;
            let by_day: HashMap<&str, u64> =
                rows.iter().map(|(date, _cnt, tk)| (date.as_str(), *tk)).collect();
            let token_series: Vec<AgentTokenDay> = series_dates
                .into_iter()
                .map(|date| {
                    let tokens = by_day.get(date.as_str()).copied().unwrap_or(0);
                    AgentTokenDay { date, tokens }
                })
                .collect();
            let token_total = token_series.iter().map(|d| d.tokens).sum();

            // 最近会话：Agent(RAG) 与 Chat 各取最近一条，再按更新时间倒序；
            // 只取 rag 会漏掉普通 Chat，与设计稿的“最近会话（Agent / Chat 各一条）”不符。
            let mut recent_sessions: Vec<AgentRecentSession> = Vec::new();
            for session_type in ["rag", "regular"] {
                match store.latest_session_with_user_count(session_type) {
                    Ok(Some((s, user_count))) => recent_sessions.push(AgentRecentSession {
                        r#type: session_type.to_string(),
                        id: s.id,
                        title: s.title,
                        updated_at_ms: s.updated_at as i64,
                        user_message_count: user_count,
                        token_usage: s.token_usage,
                    }),
                    Ok(None) => {}
                    Err(e) => warnings.push(format!("最近会话读取失败（{session_type}）: {e}")),
                }
            }
            recent_sessions.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.id.cmp(&b.id))
            });

            let kpi = AgentKpi {
                session_count,
                session_added_this_month,
                message_count,
                user_message_count,
                token_total,
                ..Default::default()
            };
            Ok((kpi, token_series, recent_sessions, warnings))
        },
    );

    // 2) memory：当前库可见记忆数 + 近 30 天本库可见记忆注入次数
    // memory_items.dir_path 由 memory_create 写入的是前端传入的原始目录字符串；
    // 这里必须用 requested_dir（Windows 下 canonical 会带 \\?\ 前缀）才能命中。
    let mem_dir = requested_dir.clone();
    let mem_handle = tokio::task::spawn_blocking(move || -> (usize, u64, Vec<String>) {
        let mut warnings = Vec::new();
        let memory_count = match memory_store.list_visible(&mem_dir, 10_000) {
            Ok(items) => items.len(),
            Err(e) => {
                warnings.push(format!("记忆读取失败: {e}"));
                0
            }
        };
        let since_ms = now_ms() - AGENT_MEMORY_INJECT_DAYS * 24 * 3600 * 1000;
        let injected = match memory_store.injection_count_since(&mem_dir, since_ms) {
            Ok(n) => n,
            Err(e) => {
                warnings.push(format!("记忆注入统计失败: {e}"));
                0
            }
        };
        (memory_count, injected, warnings)
    });

    // 3) skill：先按当前知识库确保注册表已加载，再统计已启用数。
    // 注册表是进程级单例，未 ensure_loaded 时读到的是上一个知识库的数据。
    let skill_dir = requested_dir.clone();
    let skill_handle = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        skill_registry.ensure_loaded(&skill_dir)?;
        Ok(skill_registry
            .list(None)
            .into_iter()
            .filter(|s| s.enabled)
            .count())
    });

    // 4) MCP：先让注册表对应当前知识库，再读取已连接 Server 与其工具数。
    let mcp_dir = requested_dir.clone();
    let mcp_handle = async move {
        mcp_registry.set_root(&mcp_dir).await;
        let infos = mcp_registry.list().await;
        let connected = infos.iter().filter(|i| i.status == "connected").count();
        let tools: usize = infos
            .iter()
            .filter(|i| i.status == "connected")
            .map(|i| i.tool_count)
            .sum();
        (connected, tools)
    };

    // 5) prompt：project 可见数 + global 可见数（global PromptStore 含系统内置种子）
    let prompt_dir = canonical_dir.clone();
    let prompt_app = app.clone();
    let prompt_handle = tokio::task::spawn_blocking(move || -> (usize, Vec<String>) {
        let mut warnings = Vec::new();
        let mut total = 0usize;
        let state = prompt_app.state::<AppState>();
        match state.prompt_store_for(&prompt_dir) {
            Ok(store) => match store.list_visible() {
                Ok(items) => total += items.len(),
                Err(e) => warnings.push(format!("项目 Prompt 读取失败: {e}")),
            },
            Err(e) => warnings.push(format!("项目 Prompt 读取失败: {e}")),
        }
        match state.global_prompt_store(&prompt_app) {
            Ok(store) => match store.list_visible() {
                Ok(items) => total += items.len(),
                Err(e) => warnings.push(format!("全局 Prompt 读取失败: {e}")),
            },
            Err(e) => warnings.push(format!("全局 Prompt 读取失败: {e}")),
        }
        (total, warnings)
    });

    // 6) 定时任务：AgentScheduleStore 的 dir_path 来自前端 currentRootPath（原始写法），
    // 不能用 canonical 去查，否则 Windows 下会恒为 0 个任务 / 0 条运行记录。
    // 兼容历史上已按 canonical 写入的行：原始目录查不到时回退一次 canonical。
    let sched_raw = requested_dir.clone();
    let sched_canonical = canonical_dir.clone();
    let sched_handle = tokio::task::spawn_blocking(
        move || -> (u32, u32, u32, Vec<AgentRecentRun>, Vec<(String, u64)>, Vec<String>) {
            let mut warnings = Vec::new();
            let Some(store) = schedule_store else {
                return (0, 0, 0, Vec::new(), Vec::new(), warnings);
            };
            // 同时覆盖原始写法与 canonical 写法，合并去重，避免混写时漏数据。
            let dirs: Vec<&str> = if sched_raw == sched_canonical {
                vec![sched_raw.as_str()]
            } else {
                vec![sched_raw.as_str(), sched_canonical.as_str()]
            };

            let mut tasks = Vec::new();
            let mut seen_task_ids = std::collections::HashSet::new();
            for dir in &dirs {
                match store.list_tasks(dir) {
                    Ok(list) => {
                        for task in list {
                            if seen_task_ids.insert(task.id.clone()) {
                                tasks.push(task);
                            }
                        }
                    }
                    Err(e) => warnings.push(format!("定时任务读取失败: {e}")),
                }
            }

            // “最近定时任务”只展示最新一条：两个目录写法各取 1 条，合并排序后再截断到 1 条。
            let mut runs_by_id = HashMap::new();
            for dir in &dirs {
                match store.list_runs(dir, 1) {
                    Ok(list) => {
                        for run in list {
                            runs_by_id.entry(run.id.clone()).or_insert(run);
                        }
                    }
                    Err(e) => warnings.push(format!("定时运行记录读取失败: {e}")),
                }
            }
            let mut runs: Vec<_> = runs_by_id.into_values().collect();
            runs.sort_by(|a, b| {
                let ta = a
                    .started_at
                    .or(a.scheduled_for)
                    .unwrap_or(a.created_at);
                let tb = b
                    .started_at
                    .or(b.scheduled_for)
                    .unwrap_or(b.created_at);
                tb.cmp(&ta).then_with(|| b.created_at.cmp(&a.created_at))
            });
            runs.truncate(1);

            let total = tasks.len() as u32;
            let enabled = tasks.iter().filter(|t| t.enabled).count() as u32;
            let paused = total.saturating_sub(enabled);
            let recent_runs = runs
                .into_iter()
                .map(|r| AgentRecentRun {
                    id: r.id,
                    task_title: r.task_title,
                    status: r.status,
                    started_at_ms: r.started_at,
                    finished_at_ms: r.finished_at,
                    duration_ms: r.duration_ms,
                    tool_calls: r.tool_calls,
                    prompt_tokens: r.prompt_tokens,
                    completion_tokens: r.completion_tokens,
                    error_message: r.error_message,
                })
                .collect();

            // 定时运行的真实 Token 用量只在 agent_schedule_runs 里（不写入 chat_messages），
            // 必须叠加到趋势里，否则“近 7 天 Token”只统计了对话、遗漏了定时任务。
            let mut tokens_by_day: HashMap<String, u64> = HashMap::new();
            for dir in &dirs {
                match store.daily_token_usage_since(dir, series_start_ms) {
                    Ok(rows) => {
                        for (date, tokens) in rows {
                            let entry = tokens_by_day.entry(date).or_insert(0);
                            *entry = entry.saturating_add(tokens);
                        }
                    }
                    Err(e) => warnings.push(format!("定时任务 Token 统计失败: {e}")),
                }
            }
            let token_days: Vec<(String, u64)> = tokens_by_day.into_iter().collect();
            (total, enabled, paused, recent_runs, token_days, warnings)
        },
    );

    // 7) 当前活跃 Agent 任务（rag/chat/doc 流式中）
    // agent_tasks 里的 dir_path 同样来自 invoke 入参原始写法；用 same_kb_root 归一比较。
    let active_dir = requested_dir.clone();
    let active_handle = tokio::task::spawn_blocking(move || -> Vec<AgentActiveTask> {
        let mut tasks: Vec<AgentActiveTask> = agent_tasks
            .list()
            .into_iter()
            .filter(|t| {
                t.status == crate::core::agent::task_store::AgentTaskStatus::Running
                    && same_kb_root(&t.dir_path, &active_dir)
            })
            .map(|t| AgentActiveTask {
                request_id: t.request_id,
                mode: t.mode,
                status_message: t.status_message,
                created_at_ms: t.created_at,
            })
            .collect();
        tasks.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        tasks
    });

    // 汇总各分区；任何单分区失败都转成 warning，不拖垮整个面板。
    let mut warnings: Vec<String> = Vec::new();

    let (mut kpi, mut token_series, recent_sessions) = match chat_handle.await {
        Ok(Ok((kpi, series, sessions, mut w))) => {
            warnings.append(&mut w);
            (kpi, series, sessions)
        }
        Ok(Err(e)) => {
            warnings.push(format!("会话数据读取失败: {e}"));
            (AgentKpi::default(), Vec::new(), Vec::new())
        }
        Err(e) => {
            warnings.push(format!("会话数据任务异常: {e}"));
            (AgentKpi::default(), Vec::new(), Vec::new())
        }
    };

    let (memory_count, mem_injected) = match mem_handle.await {
        Ok((count, injected, mut w)) => {
            warnings.append(&mut w);
            (count, injected)
        }
        Err(e) => {
            warnings.push(format!("记忆数据任务异常: {e}"));
            (0, 0)
        }
    };

    let skill_count = match skill_handle.await {
        Ok(Ok(count)) => count,
        Ok(Err(e)) => {
            warnings.push(format!("Skill 读取失败: {e}"));
            0
        }
        Err(e) => {
            warnings.push(format!("Skill 任务异常: {e}"));
            0
        }
    };

    let (mcp_connected, mcp_tools) = mcp_handle.await;

    let prompt_count = match prompt_handle.await {
        Ok((count, mut w)) => {
            warnings.append(&mut w);
            count
        }
        Err(e) => {
            warnings.push(format!("Prompt 数据任务异常: {e}"));
            0
        }
    };

    let (task_total, task_enabled, task_paused, recent_runs, task_token_days) = match sched_handle.await {
        Ok((total, enabled, paused, runs, token_days, mut w)) => {
            warnings.append(&mut w);
            (total, enabled, paused, runs, token_days)
        }
        Err(e) => {
            warnings.push(format!("定时任务数据任务异常: {e}"));
            (0, 0, 0, Vec::new(), Vec::new())
        }
    };

    // 把定时任务的 Token 用量并入同一组本地日期；聊天与定时任务不重复入库，直接相加。
    if !task_token_days.is_empty() {
        let scheduled_by_day: HashMap<&str, u64> = task_token_days
            .iter()
            .map(|(date, tokens)| (date.as_str(), *tokens))
            .collect();
        for day in token_series.iter_mut() {
            if let Some(extra) = scheduled_by_day.get(day.date.as_str()) {
                day.tokens = day.tokens.saturating_add(*extra);
            }
        }
        kpi.token_total = token_series.iter().map(|d| d.tokens).sum();
    }

    let active_tasks = match active_handle.await {
        Ok(tasks) => tasks,
        Err(e) => {
            warnings.push(format!("活跃任务读取失败: {e}"));
            Vec::new()
        }
    };

    kpi.scheduled_task_count = task_total;
    kpi.scheduled_enabled_count = task_enabled;
    kpi.scheduled_paused_count = task_paused;

    let assets = AgentAssets {
        memory: memory_count,
        memory_injected_30d: mem_injected,
        skill_enabled: skill_count,
        mcp_servers: mcp_connected,
        mcp_tools,
        prompt_templates: prompt_count,
    };

    Ok(AgentOverviewSnapshot {
        dir_path: requested_dir,
        generated_at: now_ms(),
        model: model_cfg,
        kpi,
        token_series,
        assets,
        recent_sessions,
        recent_runs,
        active_tasks,
        warnings,
    })
}


fn truncate_message(message: &str) -> String {
    let trimmed = message.trim();
    let mut out: String = trimmed.chars().take(ERROR_MAX_CHARS).collect();
    if trimmed.chars().count() > ERROR_MAX_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kanban_header_detection_matches_frontmatter() {
        assert!(is_kanban_text("---\nkanban-plugin: basic\n---\nbody"));
        assert!(is_kanban_text("---\r\nkanban-plugin: board\r\n---\r\n"));
        assert!(!is_kanban_text("---\ntitle: demo\n---\nkanban-plugin: x"));
        assert!(!is_kanban_text("body\n---\nkanban-plugin: x\n---\n"));
        assert!(!is_kanban_text("---\nkanban-plugin: x\n"));
    }

    #[test]
    fn ttl_cache_respects_ttl_and_invalidation() {
        let cache: TtlCache<u32> = TtlCache::new();
        cache.set("a".into(), 1);
        assert_eq!(cache.get("a", Duration::from_secs(30)), Some(1));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(cache.get("a", Duration::from_millis(1)), None);
        cache.invalidate("a");
        assert_eq!(cache.get("a", Duration::from_secs(30)), None);
        cache.set("b".into(), 2);
        cache.invalidate("b");
        assert_eq!(cache.get("b", Duration::from_secs(30)), None);
    }

    #[test]
    fn scan_creations_picks_latest_of_each_type() {
        let dir = std::env::temp_dir().join(format!(
            "mdgo-dashboard-creations-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        std::fs::write(dir.join("a.mmd"), "graph TD\n").expect("写图表");
        std::fs::write(dir.join("b.excalidraw"), "{}").expect("写白板");
        std::fs::write(dir.join("c.canvas"), "{}").expect("写画板");
        std::fs::write(dir.join("d.mm"), "{}").expect("写导图");
        std::fs::write(dir.join("e.opml"), "<opml/>").expect("写大纲");
        std::fs::write(dir.join("board.md"), "---\nkanban-plugin: basic\n---\n").expect("写看板");
        std::fs::write(dir.join("note.md"), "---\ntitle: plain\n---\n").expect("写普通笔记");
        let items = scan_creations(&dir.to_string_lossy(), &[], &[]).expect("扫描成功");
        let kinds: Vec<&str> = items.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["chart", "whiteboard", "canvas", "mindmap", "outline", "kanban"]
        );
        assert!(items.iter().any(|i| i.name == "board.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod agent_overview_tests {
    use super::*;

    /// 折线图的 7 天窗口必须连续、升序、以今天结尾；否则前端会少点或日期错位。
    #[test]
    fn local_day_series_is_contiguous_and_ends_today() {
        let (start_ms, dates) = agent_local_day_series(AGENT_TOKEN_TREND_DAYS);
        assert_eq!(dates.len(), 7);
        let today = chrono::Local::now().date_naive();
        assert_eq!(dates.last().unwrap(), &today.format("%Y-%m-%d").to_string());
        let first = chrono::NaiveDate::parse_from_str(&dates[0], "%Y-%m-%d").expect("date");
        assert_eq!((today - first).num_days(), 6);
        for pair in dates.windows(2) {
            let a = chrono::NaiveDate::parse_from_str(&pair[0], "%Y-%m-%d").expect("date");
            let b = chrono::NaiveDate::parse_from_str(&pair[1], "%Y-%m-%d").expect("date");
            assert_eq!((b - a).num_days(), 1);
        }
        assert!(start_ms > 0);
    }
}
