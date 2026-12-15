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
use crate::core::{ChatSession, Indexer};
use crate::services::chat::ChatStore;
use crate::AppState;

const GIT_TTL: Duration = Duration::from_secs(10);
const EMAIL_TTL: Duration = Duration::from_secs(10);
const CHAT_TTL: Duration = Duration::from_secs(10);
const GITHUB_TTL: Duration = Duration::from_secs(15);
const CREATIONS_TTL: Duration = Duration::from_secs(20);
const VPN_NODE_TTL: Duration = Duration::from_secs(10);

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
    pub agent: DashboardConversation,
    pub chat: DashboardConversation,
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
pub struct DashboardConversation {
    /// ok | empty | unconfigured | error
    pub state: String,
    pub session: Option<DashboardConversationSession>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DashboardConversationSession {
    pub id: String,
    pub title: String,
    pub updated_at_ms: i64,
    pub user_message_count: u32,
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

impl DashboardConversation {
    fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            state: "error".into(),
            error: Some(truncate_message(&message)),
            ..Default::default()
        }
    }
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
            guard.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(300));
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
    chat: TtlCache<(DashboardConversation, DashboardConversation)>,
    github: TtlCache<GithubBase>,
    creations: TtlCache<Vec<DashboardCreation>>,
    vpn_node: TtlCache<VpnNodeMeta>,
}

fn caches() -> &'static DashboardCaches {
    static CACHE: OnceLock<DashboardCaches> = OnceLock::new();
    CACHE.get_or_init(|| DashboardCaches {
        git: TtlCache::new(),
        email: TtlCache::new(),
        chat: TtlCache::new(),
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

    let (indexer, email_store, chat_store, model_configured, vpn_manager, sync_manager) = {
        let state = app.state::<AppState>();
        let chat_store = state.get_chat_store(&dir);
        let model_configured = {
            let cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner());
            !cfg.endpoint.trim().is_empty() && !cfg.model.trim().is_empty()
        };
        (
            state.indexer.clone(),
            state.email_store.clone(),
            chat_store,
            model_configured,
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

    let dir_for_chat = dir.clone();
    let chat_fut = async move {
        match chat_store {
            Ok(store) => tokio::task::spawn_blocking(move || {
                gather_conversations(store, model_configured, &dir_for_chat, force_refresh)
            })
            .await
            .unwrap_or_else(|e| {
                let msg = format!("会话查询任务执行失败: {}", e);
                (
                    DashboardConversation::error(msg.clone()),
                    DashboardConversation::error(msg),
                )
            }),
            Err(e) => {
                let msg = format!("打开会话数据库失败: {}", e);
                (
                    DashboardConversation::error(msg.clone()),
                    DashboardConversation::error(msg),
                )
            }
        }
    };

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

    let (vpn, index, sync_res, github_res, git_res, email_res, (agent, chat), creations_res) =
        tokio::join!(
            vpn_fut,
            index_fut,
            sync_handle,
            github_handle,
            git_handle,
            email_handle,
            chat_fut,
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
        agent,
        chat,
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

// ─── Agent / Chat 会话 ───

fn gather_conversations(
    store: Arc<ChatStore>,
    model_configured: bool,
    dir_path: &str,
    force_refresh: bool,
) -> (DashboardConversation, DashboardConversation) {
    if !force_refresh {
        if let Some(cached) = caches().chat.get(dir_path, CHAT_TTL) {
            return cached;
        }
    }
    let agent = conversation_from(
        store.latest_session_with_user_count("rag"),
        model_configured,
    );
    let chat = conversation_from(
        store.latest_session_with_user_count("regular"),
        model_configured,
    );
    // 仅在确有历史对话时缓存：空/未配置状态本身读取很轻，若缓存它们，
    // 用户刚保存模型配置或刚开始对话后切回 Dashboard 会短暂显示旧状态。
    if agent.state == "ok" && chat.state == "ok" {
        caches()
            .chat
            .set(dir_path.to_string(), (agent.clone(), chat.clone()));
    }
    (agent, chat)
}

fn conversation_from(
    result: Result<Option<(ChatSession, u32)>, String>,
    model_configured: bool,
) -> DashboardConversation {
    match result {
        Err(e) => DashboardConversation::error(e),
        Ok(Some((session, user_message_count))) => DashboardConversation {
            state: "ok".into(),
            session: Some(DashboardConversationSession {
                id: session.id,
                title: session.title,
                updated_at_ms: session.updated_at as i64,
                user_message_count,
            }),
            error: None,
        },
        Ok(None) => DashboardConversation {
            state: if model_configured {
                "empty".into()
            } else {
                "unconfigured".into()
            },
            ..Default::default()
        },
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
