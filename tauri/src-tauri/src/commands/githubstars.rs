//! GitHub 星标知识库 Tauri 命令族（UI 入口：token/连接/同步/列表/检索/统计/详情/富化/设置）。
//!
//! 边界（PRD §5-5 / §5.2 接口隔离）：
//! - 命令按 sync/list/search/enrich/settings 分组，前端适配器只依赖所需方法；
//! - **token 只进 keyring**（service=`mdgo-github`），命令返回值仅"已连接/登录名/配额 + 掩码"（PRD §9-1）；
//! - 错误类型化返回给前端：[`GithubStarsError`] 携带稳定 `code` + 人读 `message`
//!   （由 core 层 thiserror 的 `GitHubError` 归一映射），前端可按 code 分支处理。
//!
//! 存储/Worker 缓存放本模块静态单例（不侵入 AppState），各知识库目录惰性创建，
//! 与 `AppState::bookmark_store` 同款 `sanitize_kb_dir` 规范化（防穿越 + 同目录多写法命中同一实例）。

use std::sync::{Arc, Mutex, OnceLock};

use futures_util::future::BoxFuture;
use tauri::{AppHandle, Emitter, Manager};

use crate::core::knowledge::githubstars::enrichment::{EnrichmentWorker, GitHubStarSummarizer};
use crate::core::knowledge::githubstars::sync::{
    self, GitHubApi, GitHubError, RestGitHubApi, SyncMode, SyncOptions, SyncOutcome, UserProbe,
};
use crate::core::knowledge::githubstars::{
    GitHubStar, GitHubStarSearchHit, GitHubStarStats, GitHubStarStore, GitHubStarsSettings,
};
use crate::services::llm::BookmarkSummaryOut;

// ─── 类型化命令错误 ───

/// 命令层错误（序列化给前端：稳定 code + 人读 message）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct GithubStarsError {
    pub code: String,
    pub message: String,
}

impl GithubStarsError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for GithubStarsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl From<GitHubError> for GithubStarsError {
    fn from(e: GitHubError) -> Self {
        let code = match &e {
            GitHubError::MissingToken => "missing_token",
            GitHubError::Keyring(_) => "keyring",
            GitHubError::Unauthorized(_) => "unauthorized",
            GitHubError::Forbidden(_) => "forbidden",
            GitHubError::RateLimited { .. } => "rate_limited",
            GitHubError::Http { .. } => "http",
            GitHubError::Network(_) => "network",
            GitHubError::Parse(_) => "parse",
            GitHubError::Data(_) => "data",
        };
        Self::new(code, e.to_string())
    }
}

impl From<String> for GithubStarsError {
    fn from(e: String) -> Self {
        Self::new("internal", e)
    }
}

// ─── 模块级运行时（store 缓存复用 core 单例 + 富化 Worker 单例） ───

struct GithubStarsRuntime {
    /// 富化 Worker（`githubstars_enrich_start` 惰性创建；运行中不重复启动）
    worker: Mutex<Option<Arc<EnrichmentWorker>>>,
}

fn runtime() -> &'static GithubStarsRuntime {
    static RT: OnceLock<GithubStarsRuntime> = OnceLock::new();
    RT.get_or_init(|| GithubStarsRuntime {
        worker: Mutex::new(None),
    })
}

/// 打开（或惰性创建）某知识库目录的 GitHubStarStore（共享 Arc<Mutex>，
/// 与 Agent 只读工具共用 core 层同一缓存实例）。
fn store(dir_path: &str) -> Result<Arc<Mutex<GitHubStarStore>>, GithubStarsError> {
    Ok(crate::core::knowledge::githubstars::store_for_dir(dir_path)?)
}

/// 基于 AppState LLM 配置的「星标摘要提供者」（镜像 lib.rs `AppBookmarkSummarizer`）：
/// 每次调用动态读取 `llm_config`，走 `llm_client_for_role(ModelRole::Summary)`；
/// prompt/结构复用 `summarize_bookmark`（summary/category/tags 一次产出，14 类分类枚举）。
struct AppGithubStarsSummarizer {
    app: AppHandle,
}

impl GitHubStarSummarizer for AppGithubStarsSummarizer {
    fn summarize(
        &self,
        name: String,
        url: String,
        content: String,
    ) -> BoxFuture<'static, Result<Option<BookmarkSummaryOut>, String>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<crate::AppState>();
            // 读取当前配置（clone 后立即释放读写锁，避免 RwLock 守卫跨 await）
            let cfg = {
                let g = state
                    .llm_config
                    .read()
                    .map_err(|e| format!("读取 LLM 配置失败: {}", e))?;
                g.clone()
            };
            if cfg.endpoint.trim().is_empty() || cfg.model.trim().is_empty() {
                return Err("LLM 未配置（请在设置中填写端点与模型）".to_string());
            }
            let client = state
                .llm_client_for_role(&cfg, crate::ModelRole::Summary)
                .await
                .map_err(|e| format!("LLM 客户端不可用: {}", e))?;
            let cancel = tokio_util::sync::CancellationToken::new();
            // content 已由 Worker 经 wrap_untrusted 数据区分隔（提示注入防御）
            client
                .summarize_bookmark(&name, &url, &content, cfg.context_length, cancel)
                .await
        })
    }
}

/// 启动（或复用）富化 Worker：运行中无操作；未运行则注入 LLM 提供者后启动。
fn ensure_worker(app: AppHandle) -> Result<(), GithubStarsError> {
    let mut slot = runtime().worker.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = slot.as_ref() {
        if w.is_running() {
            return Ok(());
        }
    }
    let api: Arc<dyn GitHubApi> = Arc::new(RestGitHubApi::from_keyring()?);
    let summarizer: Arc<dyn GitHubStarSummarizer> = Arc::new(AppGithubStarsSummarizer { app });
    let worker = Arc::new(EnrichmentWorker::new(
        crate::core::knowledge::githubstars::shared_stores().clone(),
        api,
        Some(summarizer),
    ));
    *slot = Some(worker.clone());
    worker.ensure_running();
    Ok(())
}

// ─── 命令 ───

/// token 保存语义（`githubstars_set_token` 参数归一，纯函数可单测）。
pub enum TokenAction {
    /// 设置 token（已 trim）
    Set(String),
    /// 断开连接：清除 keyring
    Disconnect,
}

/// 归一化 `githubstars_set_token` 入参：
/// `None` 或 `Some("")`（含全空白）= 断开连接并清除 keyring；`Some(t)` = 设置。
/// 含空白字符的 token 视为非法（防复制粘贴混入换行）。
pub fn resolve_token_action(token: Option<String>) -> Result<TokenAction, GithubStarsError> {
    match token {
        None => Ok(TokenAction::Disconnect),
        Some(raw) => {
            let t = raw.trim().to_string();
            if t.is_empty() {
                return Ok(TokenAction::Disconnect);
            }
            if t.chars().any(|c| c.is_whitespace()) {
                return Err(GithubStarsError::new(
                    "invalid_token",
                    "token 不应包含空白字符",
                ));
            }
            Ok(TokenAction::Set(t))
        }
    }
}

/// 保存/清除 GitHub token（keyring，service=`mdgo-github`；不落明文文件）。
/// - `token = None` 或空串 = **断开连接**并清除 keyring（PRD §9-5 删除账号关联）；
/// - `token = Some(t)` = 设置。
/// 返回掩码状态（对齐 `web_search.json` 的 `****` 防覆盖模式，PRD §9-1）；
/// 断开时 `connected=false, masked=""`。
#[tauri::command]
pub async fn githubstars_set_token(
    token: Option<String>,
) -> Result<sync::TokenStatus, GithubStarsError> {
    match resolve_token_action(token)? {
        TokenAction::Disconnect => {
            sync::delete_token();
            log::info!("[githubstars] token 已清除（断开连接）");
            Ok(sync::TokenStatus {
                connected: false,
                masked: String::new(),
            })
        }
        TokenAction::Set(t) => {
            sync::set_token(&t)?;
            Ok(sync::TokenStatus {
                connected: true,
                masked: sync::mask_token(&t),
            })
        }
    }
}

/// 连接探测：返回登录名 + OAuth scope + 配额（不含 token 本体）。
#[tauri::command]
pub async fn githubstars_test_connection() -> Result<UserProbe, GithubStarsError> {
    let api = RestGitHubApi::from_keyring()?;
    Ok(api.current_user().await?)
}

/// 当前 token 设置状态（**只读 keyring，不走网络**）：
/// 设置页进入时回显「已设置 + 脱敏 token」，避免每次都显示「未测试」而不知道是否配过。
#[tauri::command]
pub async fn githubstars_token_status() -> Result<sync::TokenStatus, GithubStarsError> {
    match sync::load_token() {
        Ok(t) => Ok(sync::TokenStatus {
            connected: true,
            masked: sync::mask_token(&t),
        }),
        // 未设置属正常状态，不按错误返回（前端据此显示「未设置 Token」）
        Err(GitHubError::MissingToken) => Ok(sync::TokenStatus {
            connected: false,
            masked: String::new(),
        }),
        Err(e) => Err(e.into()),
    }
}

/// 星标同步（默认全量 + unstar 检测；`mode="incremental"` 走 starred_at 游标早停）。
/// 设置 `enrich_on_sync=true` 时同步完成后自动启动富化 Worker。
#[tauri::command]
pub async fn githubstars_sync(
    app: AppHandle,
    dir_path: String,
    mode: Option<String>,
) -> Result<SyncOutcome, GithubStarsError> {
    let activity_key =
        crate::core::knowledge::githubstars::sync_activity_key(&dir_path)
            .map_err(GithubStarsError::from)?;
    let store = store(&dir_path)?;
    let settings = {
        let s = store.lock().map_err(|e| e.to_string())?;
        s.settings_get()
    };
    let api: Arc<dyn GitHubApi> = Arc::new(RestGitHubApi::from_keyring()?);
    let opts = SyncOptions {
        mode: SyncMode::parse(mode.as_deref().or(Some(settings.sync_mode.as_str()))),
        per_page: 100,
        max_pages: 200,
    };
    if !crate::core::knowledge::githubstars::try_begin_sync_activity(&activity_key) {
        return Err(GithubStarsError::new(
            "already_syncing",
            "GitHub Star 正在同步中，请稍候",
        ));
    }
    let _ = app.emit(
        "githubstars://sync-state",
        serde_json::json!({ "dir_path": dir_path.clone(), "syncing": true }),
    );
    let result = sync::sync_store(&store, &api, &opts).await;
    crate::core::knowledge::githubstars::set_sync_activity(&activity_key, false);
    match result {
        Ok(outcome) => {
            if let Ok(s) = store.lock() {
                s.clear_sync_failure();
            }
            crate::services::dashboard::invalidate_github_cache(&dir_path);
            let _ = app.emit(
                "githubstars://sync-state",
                serde_json::json!({ "dir_path": dir_path.clone(), "syncing": false }),
            );
            if settings.enrich_on_sync {
                ensure_worker(app)?;
            }
            Ok(outcome)
        }
        Err(e) => {
            let err = GithubStarsError::from(e);
            if let Ok(s) = store.lock() {
                s.record_sync_failure(&err.message, GitHubStarStore::now_ms());
            }
            crate::services::dashboard::invalidate_github_cache(&dir_path);
            let _ = app.emit(
                "githubstars://sync-state",
                serde_json::json!({
                    "dir_path": dir_path.clone(),
                    "syncing": false,
                    "error": err.message,
                }),
            );
            Err(err)
        }
    }
}

/// 星标列表（category/language/status 过滤 + 排序 + 分页）。
///
/// - `sort` ∈ {starred, name, stars, pushed}（非法值回落 starred）；
/// - `order` ∈ {asc, desc}（缺省 desc）；
/// - `archived` 缺省时**排除归档**（unstar 软删不进卡片列表），
///   `Some(true)` 只看归档，`Some(false)` 显式排除。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn githubstars_list(
    dir_path: String,
    category: Option<String>,
    language: Option<String>,
    status: Option<String>,
    archived: Option<bool>,
    sort: Option<String>,
    order: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<GitHubStar>, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    Ok(guard.list(
        category.as_deref(),
        language.as_deref(),
        status.as_deref(),
        archived.or(Some(false)),
        sort.as_deref(),
        order.as_deref(),
        limit.unwrap_or(50),
        offset.unwrap_or(0),
    )?)
}

/// 星标检索（LIKE ∪ 向量补位；category/language/status 过滤 + 分页）。
#[tauri::command]
pub async fn githubstars_search(
    dir_path: String,
    query: String,
    category: Option<String>,
    language: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<GitHubStarSearchHit>, GithubStarsError> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let s = store(&dir_path)?;
    Ok(crate::core::knowledge::githubstars::search::search_with_vectors(
        &*s,
        &dir_path,
        &q,
        category.as_deref(),
        language.as_deref(),
        status.as_deref(),
        limit.unwrap_or(10).clamp(1, 200),
        offset.unwrap_or(0),
    )
    .await?)
}

/// 星标数量统计（UI 统计卡）。
#[tauri::command]
pub async fn githubstars_stat(dir_path: String) -> Result<GitHubStarStats, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    Ok(guard.stats()?)
}

/// 星标详情。
#[tauri::command]
pub async fn githubstars_get(
    dir_path: String,
    id: String,
) -> Result<Option<GitHubStar>, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    Ok(guard.get(&id)?)
}

/// 「开始富化」按钮：启动（或继续）星标 Enrichment Worker。
/// Worker 已在运行则无操作；空闲超时退出后经此重新启动。
///
/// `ids` 非空时先把这些条目重置为 `pending`（定向重新分析），返回入队条数。
#[tauri::command]
pub async fn githubstars_enrich_start(
    app: AppHandle,
    dir_path: String,
    ids: Option<Vec<String>>,
) -> Result<usize, GithubStarsError> {
    // 确保目标知识库 store 已注册进 Worker 的扫描表
    let store = store(&dir_path)?;
    let mut queued = 0usize;
    if let Some(ids) = ids {
        let s = store.lock().map_err(|e| e.to_string())?;
        for id in ids {
            s.reset_pending(&id)?;
            queued += 1;
        }
    }
    ensure_worker(app)?;
    Ok(queued)
}

/// 读取设置（不含 token；token 状态见 `githubstars_test_connection`）。
///
/// 返回扁平视图：设置字段 + `last_synced_at` + `stats`（UI 设置页一次拿全，
/// 避免再单独调 `githubstars_stat`）。
#[derive(Debug, serde::Serialize)]
pub struct GitHubStarsSettingsView {
    #[serde(flatten)]
    pub settings: GitHubStarsSettings,
    pub last_synced_at: Option<i64>,
    pub stats: crate::core::knowledge::githubstars::GitHubStarStats,
}

#[tauri::command]
pub async fn githubstars_get_settings(
    dir_path: String,
) -> Result<GitHubStarsSettingsView, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    Ok(GitHubStarsSettingsView {
        settings: guard.settings_get(),
        last_synced_at: guard.last_synced_at(),
        stats: guard.stats()?,
    })
}

/// 保存设置（部分更新：JSON 合并进现有设置；**不接受/不存储 token**）。
#[tauri::command]
pub async fn githubstars_save_settings(
    dir_path: String,
    settings: serde_json::Value,
) -> Result<GitHubStarsSettings, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    Ok(guard.settings_patch(&settings)?)
}

/// 手动更新单个星标的分类 / 标签（用户编辑；`None` = 不修改）。
#[tauri::command]
pub async fn githubstars_update_meta(
    dir_path: String,
    id: String,
    category: Option<String>,
    tags: Option<Vec<String>>,
) -> Result<Option<GitHubStar>, GithubStarsError> {
    let s = store(&dir_path)?;
    let guard = s.lock().map_err(|e| e.to_string())?;
    guard.update_meta(&id, category.as_deref(), tags.as_deref())?;
    Ok(guard.get(&id)?)
}

// ─── L3 深度知识化（README 全文分块入库） ───

/// 深度分块大小（字符）与重叠：BGE 512 token 预算下约 3 块可覆盖 1 段上下文。
const DEEP_CHUNK_CHARS: usize = 1600;
const DEEP_CHUNK_OVERLAP: usize = 200;
/// 单仓库深度入库上限（防超大 README 一次性打爆 embedding 成本）。
const DEEP_MAX_CHUNKS: usize = 48;

/// L3 深度知识化结果（UI 展示：完成数 / 知识块数 / 跳过与失败原因）。
#[derive(Debug, Default, serde::Serialize)]
pub struct DeepIngestOutcome {
    pub requested: usize,
    pub done: usize,
    pub chunks: usize,
    /// 无 README 可深化（先做 L2 分析）或内容为空的条目
    pub skipped: Vec<String>,
    /// 读取/向量化/落库失败
    pub failed: Vec<String>,
}

/// 把长文本切分为带重叠的块（字符级，避免截断 UTF-8）。
fn split_deep_chunks(text: &str, size: usize, overlap: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let size = size.max(200);
    let overlap = overlap.min(size / 4);
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < chars.len() && out.len() < DEEP_MAX_CHUNKS {
        let end = (start + size).min(chars.len());
        let chunk: String = chars[start..end].iter().collect();
        if !chunk.trim().is_empty() {
            out.push(chunk);
        }
        if end >= chars.len() {
            break;
        }
        start = end - overlap;
    }
    out
}

/// L3「深度知识化」：把仓库 README 全文分块 → embedding → 覆盖写入该仓库的向量行，
/// 并标记 `knowledge_level=L3`（docs/CHANGELOG/Release Notes 抓取为后续版本扩展）。
///
/// 语义：L2 只有一条「摘要向量」；L3 把 README 拆成多条块向量，Agent 的
/// `search_github_stars` 因此能命中 README 内部段落。重复执行幂等（按 star_id 覆盖）。
#[tauri::command]
pub async fn githubstars_deep_ingest(
    dir_path: String,
    ids: Vec<String>,
) -> Result<DeepIngestOutcome, GithubStarsError> {
    let store = store(&dir_path)?;
    let uri = crate::core::db::utils::get_data_dir(&dir_path);
    let mut out = DeepIngestOutcome {
        requested: ids.len(),
        ..Default::default()
    };

    for id in ids {
        let star = {
            let s = store.lock().map_err(|e| e.to_string())?;
            s.get(&id)?
        };
        let Some(star) = star else {
            out.skipped.push(format!("{}: 仓库不存在", id));
            continue;
        };
        let label = format!("{}/{}", star.owner, star.name);
        let Some(rel) = star.readme_path.clone() else {
            out.skipped
                .push(format!("{}: 暂无 README，请先完成 L2 分析", label));
            continue;
        };
        let path = std::path::Path::new(&dir_path).join(&rel);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                out.failed
                    .push(format!("{}: 读取 README 失败（{}）", label, e));
                continue;
            }
        };
        let chunks = split_deep_chunks(&text, DEEP_CHUNK_CHARS, DEEP_CHUNK_OVERLAP);
        if chunks.is_empty() {
            out.skipped.push(format!("{}: README 内容为空", label));
            continue;
        }

        let batch = chunks.clone();
        let embeddings = match tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = batch.iter().map(|t| t.as_str()).collect();
            crate::core::db::utils::call_embedding(&refs, None)
        })
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                out.failed.push(format!("{}: 向量化失败（{}）", label, e));
                continue;
            }
            Err(e) => {
                out.failed.push(format!("{}: 向量化任务失败（{}）", label, e));
                continue;
            }
        };

        let rows: Vec<(String, String, String, Vec<f32>)> = chunks
            .iter()
            .zip(embeddings.into_iter())
            .enumerate()
            .filter(|(_, (_, emb))| !emb.is_empty())
            .map(|(i, (t, emb))| {
                (
                    format!("{}#deep{}", star.id, i),
                    star.id.clone(),
                    t.clone(),
                    emb,
                )
            })
            .collect();
        if rows.is_empty() {
            out.failed.push(format!("{}: 无可用向量", label));
            continue;
        }
        let row_count = rows.len();
        if let Err(e) = crate::core::knowledge::githubstars::vector::upsert_batch(&uri, rows).await {
            out.failed
                .push(format!("{}: 写入向量库失败（{}）", label, e));
            continue;
        }
        {
            let s = store.lock().map_err(|e| e.to_string())?;
            s.mark_deep_done(&star.id)?;
        }
        out.done += 1;
        out.chunks += row_count;
    }
    log::info!(
        "[githubstars] 深度知识化：请求 {} / 完成 {} / 知识块 {} / 跳过 {} / 失败 {}",
        out.requested,
        out.done,
        out.chunks,
        out.skipped.len(),
        out.failed.len()
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::knowledge::githubstars::{KNOWLEDGE_LEVEL_L1, STATUS_PENDING};

    /// A1：`set_token` 参数归一——None/空串 = 断开连接；Some(t) = 设置；含空白非法。
    #[test]
    fn resolve_token_action_none_or_empty_means_disconnect() {
        assert!(matches!(resolve_token_action(None).unwrap(), TokenAction::Disconnect));
        assert!(matches!(
            resolve_token_action(Some(String::new())).unwrap(),
            TokenAction::Disconnect
        ));
        assert!(matches!(
            resolve_token_action(Some("   ".to_string())).unwrap(),
            TokenAction::Disconnect
        ));
        match resolve_token_action(Some("  ghp_abc123  ".to_string())).unwrap() {
            TokenAction::Set(t) => assert_eq!(t, "ghp_abc123", "trim 后设置"),
            TokenAction::Disconnect => panic!("Some(token) 应为设置语义"),
        }
        assert!(
            resolve_token_action(Some("ghp_abc 123".to_string())).is_err(),
            "token 含空白字符应判非法"
        );
    }

    fn test_star(id: &str, full_name: &str, stars: i64, archived: bool) -> GitHubStar {
        let now = GitHubStarStore::now_ms();
        let (owner, name) = full_name.split_once('/').unwrap();
        GitHubStar {
            id: id.into(),
            node_id: None,
            full_name: full_name.into(),
            owner: owner.into(),
            name: name.into(),
            html_url: format!("https://github.com/{}", full_name),
            description: None,
            topics: None,
            language: Some("Rust".into()),
            stargazers_count: stars,
            forks_count: 0,
            license: None,
            homepage: None,
            owner_avatar: None,
            platform_hints: None,
            starred_at: Some(now),
            pushed_at: Some(now),
            category: None,
            summary: None,
            tags: None,
            embedding_text: None,
            knowledge_level: Some(KNOWLEDGE_LEVEL_L1.into()),
            readme_path: None,
            readme_sha: None,
            status: STATUS_PENDING.into(),
            archived,
            last_error: None,
            revision: 1,
            last_synced_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    /// A2：命令级列表契约——archived 缺省排除归档；sort/order 白名单透传。
    #[tokio::test]
    async fn githubstars_list_default_excludes_archived_and_sorts() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let dir_path = dir.path().to_str().unwrap().to_string();
        {
            let s = store(&dir_path).unwrap();
            let guard = s.lock().unwrap();
            guard.insert(&test_star("gs_a", "b/bravo", 50, false)).unwrap();
            guard.insert(&test_star("gs_b", "a/alpha", 900, false)).unwrap();
            guard.insert(&test_star("gs_c", "c/archived", 9999, true)).unwrap();
        }

        // 缺省 archived → 排除归档（c 不出现）
        let rows = githubstars_list(
            dir_path.clone(), None, None, None, None, Some("stars".into()), Some("desc".into()), None, None,
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 2, "archived 缺省排除");
        assert_eq!(rows[0].id, "gs_b", "sort=stars desc");

        // sort=name asc
        let rows = githubstars_list(
            dir_path.clone(), None, None, None, Some(false), Some("name".into()), Some("asc".into()), None, None,
        )
        .await
        .unwrap();
        assert_eq!(rows[0].full_name, "a/alpha");

        // 非法 sort/order 回落 starred_at desc（白名单）
        let rows = githubstars_list(
            dir_path.clone(), None, None, None, None, Some("bogus".into()), Some("bogus".into()), None, None,
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 2, "非法排序回落默认且不报错");

        // Some(true) → 只看归档
        let rows = githubstars_list(
            dir_path.clone(), None, None, None, Some(true), None, None, None, None,
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "gs_c");
    }
}
