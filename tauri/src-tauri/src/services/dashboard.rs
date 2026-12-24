//! Dashboard 快捷面板聚合服务。
//!
//! 设计目标（D1）：
//! - 前端只发一次 IPC，拿到各卡片的完整快照；
//! - 阻塞型数据源（Git 子进程 / SQLite / keyring）在阻塞线程并行执行，异步数据源并发等待；
//!   每个 section 独立捕获错误，不拖垮整个面板；
//! - 状态类数据实时读取；Git / 邮件用单飞 + stale-while-revalidate 的 TTL 缓存，
//!   GitHub 设置统计仍用普通短 TTL 缓存；最新类型文档直接读取 ScanService 的增量派生索引；
//! - 不返回 token / 密码等敏感明文。
//!
//! 当前快照不包含“全局搜索最近记录”（D2：前端 localStorage 按库维护）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use crate::core::email::store::DashboardInboxMail;
use crate::core::email::EmailStore;
use crate::core::git::{CancelFlag, GitError, GitReadService, LogQuery};
use crate::core::knowledge::githubstars;
use crate::core::scan_view::ScanService;
use crate::core::sync::types::SyncSnapshot;
use crate::core::sync::SyncManager;
use crate::core::vpn::{types::ProxyGroup, VpnManager};
use crate::core::Indexer;
use crate::AppState;

use super::dashboard_cache::SwrCache;

// 慢数据源统一 30 分钟缓存：过期后切到 Dashboard 自动重采并回写；
// 用户也可点面板「快捷操作」行右侧的刷新按钮（force_refresh）立即重采。
// 实时分区（VPN 状态与当前节点 / 索引状态 / 同步状态）不走缓存，仍每次现读。
const SNAPSHOT_TTL: Duration = Duration::from_secs(30 * 60);
const GIT_TTL: Duration = SNAPSHOT_TTL;
const EMAIL_TTL: Duration = SNAPSHOT_TTL;
const GITHUB_TTL: Duration = SNAPSHOT_TTL;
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

#[derive(Clone, Default)]
struct GithubBase {
    last_synced_at_ms: Option<i64>,
    last_failed_at_ms: Option<i64>,
    last_error: Option<String>,
    total: i64,
}

struct DashboardCaches {
    git: SwrCache<DashboardGit>,
    email: SwrCache<DashboardEmail>,
    github: TtlCache<GithubBase>,
}

fn caches() -> &'static DashboardCaches {
    static CACHE: OnceLock<DashboardCaches> = OnceLock::new();
    CACHE.get_or_init(|| DashboardCaches {
        git: SwrCache::new(),
        email: SwrCache::new(),
        github: TtlCache::new(),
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
///
pub async fn gather(
    app: &AppHandle,
    dir_path: &str,
    force_refresh: bool,
    force_creations_refresh: bool,
) -> Result<DashboardQuickSnapshot, String> {
    let canonical = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    let dir = canonical.to_string_lossy().to_string();

    let (indexer, email_store, vpn_manager, sync_manager, scan_service) = {
        let state = app.state::<AppState>();
        (
            state.indexer.clone(),
            state.email_store.clone(),
            app.state::<Arc<VpnManager>>().inner().clone(),
            crate::core::sync::manager(app),
            state.scan_service.clone(),
        )
    };

    let vpn_fut = gather_vpn(vpn_manager);
    let dir_for_index = dir.clone();
    let index_fut = async move { gather_index(indexer, &dir_for_index).await };

    let dir_for_sync = dir.clone();
    let sync_handle =
        tokio::task::spawn_blocking(move || gather_sync(sync_manager, &dir_for_sync));

    let dir_for_github = dir.clone();
    let github_handle =
        tokio::task::spawn_blocking(move || gather_github(&dir_for_github, force_refresh));

    let git_fut = gather_git(dir.clone(), force_refresh);
    let email_fut = gather_email(email_store, force_refresh);
    let creations_fut = gather_creations(scan_service, dir.clone(), force_creations_refresh);

    let (vpn, index, sync_res, github_res, git_res, email_res, creations_res) =
        tokio::join!(
            vpn_fut,
            index_fut,
            sync_handle,
            github_handle,
            git_fut,
            email_fut,
            creations_fut
        );

    let sync = sync_res.unwrap_or_else(|e| DashboardSync::error(format!("同步查询任务失败: {}", e)));
    let github_stars = github_res
        .unwrap_or_else(|e| DashboardGithubStars::error(format!("GitHub Star 查询任务失败: {}", e)));
    let git = git_res.unwrap_or_else(|e| DashboardGit::error(e));
    let email = email_res.unwrap_or_else(|e| DashboardEmail::error(e));
    let creations = creations_res.unwrap_or_else(|e| DashboardCreations {
        items: Vec::new(),
        error: Some(truncate_message(&e)),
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

async fn gather_vpn(manager: Arc<VpnManager>) -> DashboardVpn {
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
        load_vpn_node(&manager).await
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

/// 选出 VPN 页面正在展示的「当前节点」所在策略组。
///
/// 必须与 `vpn.js` 的 `vpnCurrentGroup()` 一致：先忽略内核自带的 GLOBAL 策略组，
/// 再找 `now` 是该组成员的第一个组。GLOBAL 也是 Selector，按名称排序后通常排在
/// 最前；若把它算进来，快捷面板会一直显示 GLOBAL 的 now，而用户实际切换的是
/// VPN 页面里另一个策略组的节点，刷新多少次都不会变。
fn pick_current_proxy_group(groups: &[ProxyGroup]) -> Option<&ProxyGroup> {
    let mut fallback = None;
    for group in groups
        .iter()
        .filter(|group| !group.name.trim().eq_ignore_ascii_case("GLOBAL"))
    {
        if fallback.is_none() {
            fallback = Some(group);
        }
        if group.nodes.iter().any(|node| node.name == group.now) {
            return Some(group);
        }
    }
    fallback
}

async fn load_vpn_node(manager: &VpnManager) -> (Option<String>, Option<u64>) {
    // 当前节点是高频变化的状态，不做 TTL 缓存：选中节点后快捷面板应立即反映，
    // 不能依赖用户点“强制刷新”或等 30 分钟缓存过期。GLOBAL 组的 now 只反映
    // GLOBAL 自身的选择，不代表 VPN 页面中用户切换的节点，因此同样要忽略。
    match manager.proxies().await {
        Ok(groups) => {
            let Some(group) = pick_current_proxy_group(&groups) else {
                return (None, None);
            };
            if group.now.trim().is_empty() {
                return (None, None);
            }
            let delay = group
                .nodes
                .iter()
                .find(|node| node.name == group.now)
                .and_then(|node| node.delay);
            (Some(group.now.clone()), delay)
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

async fn gather_git(dir_path: String, force_refresh: bool) -> Result<DashboardGit, String> {
    let cache_key = dir_path.clone();
    let cached = caches()
        .git
        .get_or_load(&cache_key, GIT_TTL, force_refresh, move || {
            let dto = fetch_git(&dir_path);
            if dto.state == "error" {
                Err(dto.error.unwrap_or_else(|| "Git 查询失败".to_string()))
            } else {
                Ok(dto)
            }
        })
        .await?;
    Ok((*cached).clone())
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
            // 不再为了取当前分支枚举全部 branches/remotes/tags；用单条
            // symbolic-ref 获取，避免装饰字符串以逗号切分时误解析含逗号的合法分支名。
            let branch = service.current_branch(dir_path, &cancel).ok().flatten();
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

async fn gather_email(store: Arc<EmailStore>, force_refresh: bool) -> Result<DashboardEmail, String> {
    let cached = caches()
        .email
        .get_or_load("global", EMAIL_TTL, force_refresh, move || {
            let dto = fetch_email(&store);
            if dto.state == "error" {
                Err(dto.error.unwrap_or_else(|| "邮件查询失败".to_string()))
            } else {
                Ok(dto)
            }
        })
        .await?;
    Ok((*cached).clone())
}

fn fetch_email(store: &EmailStore) -> DashboardEmail {
    match store.dashboard_latest_inbox() {
        Ok(DashboardInboxMail::Unconfigured) => DashboardEmail {
            state: "unconfigured".into(),
            ..Default::default()
        },
        Ok(DashboardInboxMail::Empty) => DashboardEmail {
            state: "empty".into(),
            ..Default::default()
        },
        Ok(DashboardInboxMail::Message(msg)) => DashboardEmail {
            state: "ok".into(),
            message: Some(DashboardEmailMessage {
                id: msg.id,
                subject: msg.subject,
                from_name: msg.from_name,
                from_email: msg.from_email,
                date_ms: msg.date.saturating_mul(1000),
                unread: msg.unread,
            }),
            error: None,
        },
        Err(e) => DashboardEmail::error(e),
    }
}

// ─── 最近新增 ───

/// Dashboard 最新类型文档：直接读取 ScanService 的增量派生索引。
/// 不再做第二遍 WalkDir；看板 Markdown 的懒分类由 ScanService 负责。
async fn gather_creations(
    scan_service: Arc<ScanService>,
    dir_path: String,
    force_refresh: bool,
) -> Result<DashboardCreations, String> {
    // 只操作当前活动根：滞后旧库请求不能切换全局 ScanService。快捷面板自身刷新
    // 通过 force_creations_refresh 重建一次快照；顶部刷新按钮已经在外层做过 force。
    scan_service.ensure_if_active(&dir_path, force_refresh).await?;
    let items = scan_service.latest_creations(&dir_path).await?;
    Ok(DashboardCreations {
        items: items
            .into_iter()
            .map(|item| DashboardCreation {
                kind: item.kind.to_string(),
                name: item.name,
                path: item.path,
                mtime_ms: item.mtime_ms,
            })
            .collect(),
        error: None,
    })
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

    fn proxy_group(name: &str, now: &str, node_names: &[&str]) -> ProxyGroup {
        ProxyGroup {
            name: name.into(),
            kind: "Selector".into(),
            now: now.into(),
            nodes: node_names
                .iter()
                .map(|node| crate::core::vpn::types::ProxyNode {
                    name: (*node).into(),
                    kind: "Direct".into(),
                    delay: None,
                    delay_state: "untested".into(),
                    tested_at: None,
                })
                .collect(),
        }
    }

    #[test]
    fn vpn_current_node_ignores_global_group() {
        // Tauri 侧 /proxies 排序后 GLOBAL 通常排在第一位，但它不是用户实际
        // 在 VPN 页面里切换的策略组；快捷面板应取 GLOBAL 之后的第一组。
        let groups = vec![
            proxy_group("GLOBAL", "线路B", &["线路A", "线路B"]),
            proxy_group("Ghelper", "线路A", &["线路A", "线路B"]),
        ];
        let chosen = pick_current_proxy_group(&groups).expect("must pick non-GLOBAL group");
        assert_eq!(chosen.name, "Ghelper");
        assert_eq!(chosen.now, "线路A");
    }

    #[test]
    fn vpn_current_node_falls_back_to_first_non_global_group() {
        let groups = vec![
            proxy_group("GLOBAL", "线路B", &["线路B"]),
            proxy_group("节点选择", "线路A", &["线路C"]),
            proxy_group("自动选择", "线路D", &["线路C"]),
        ];
        let chosen = pick_current_proxy_group(&groups).expect("must keep VPN page fallback");
        assert_eq!(chosen.name, "节点选择");
        assert_eq!(chosen.now, "线路A");
    }

    #[test]
    fn vpn_current_node_ignores_groups_when_only_global_exists() {
        let groups = vec![proxy_group("GLOBAL", "线路B", &["线路B"])];
        assert!(pick_current_proxy_group(&groups).is_none());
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
