//! GitHub 星标同步层：`GET /user/starred`（100/页，Link 分页）→ upsert → unstar 软删归档。
//!
//! 设计要点（PRD §5 / §5.2）：
//! - **依赖倒置**：业务逻辑只依赖 [`GitHubApi`] trait，REST 实现为 [`RestGitHubApi`]；
//!   测试注入 mock（见 `tests`），未来 GitLab/Gitee 只加实现、不改调用方（开闭原则）。
//! - **增量**：`If-None-Match`（集合 ETag）304 短路 + `starred_at` 游标早停（增量模式）；
//!   全量模式做 unstar 差集检测 → `archived=1` 软删（重新 star 自动复活）。
//! - **限流感知**：解析 `X-RateLimit-Remaining/Reset` 与 `Retry-After`，指数退避重试
//!   （[`backoff_delay_ms`]），不制造重试风暴。
//! - **token**：keyring（service=`mdgo-github`，key=`token`），不落任何明文文件（PRD §9-1）；
//!   错误类型化（thiserror：[`GitHubError`]），无 panic。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use rusqlite::params;

use super::{GitHubStar, GitHubStarStore, KNOWLEDGE_LEVEL_L1, META_CURSOR_STARRED_AT, META_LAST_SYNCED_AT, META_SYNC_ETAG, STATUS_FAILED, STATUS_PENDING, STATUS_READY};

/// GitHub REST API 基址。
pub const API_BASE: &str = "https://api.github.com";
/// keyring service 名（PRD §9-1）
pub const KEYRING_SERVICE: &str = "mdgo-github";
/// keyring key 名
pub const KEYRING_KEY: &str = "token";
/// 单请求超时（README 抓取 10s 防护沿用书签；分页请求同档）
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// README 响应上限（2MB 防护，PRD §9-3）
pub const MAX_README_BYTES: usize = 2 * 1024 * 1024;
/// 限流退避基数（指数：500ms → 1s → 2s …）
pub const BASE_BACKOFF_MS: u64 = 500;
/// 退避上限
pub const MAX_BACKOFF_MS: u64 = 60_000;
/// 单页最大重试次数
pub const MAX_RETRIES: u32 = 3;

// ─── 类型化错误（thiserror，核心路径无 panic） ───

#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error("未配置 GitHub token，请先在「同步与设置」中保存")]
    MissingToken,
    #[error("系统凭据存储失败: {0}")]
    Keyring(String),
    #[error("GitHub 鉴权失败（401），请检查 token: {0}")]
    Unauthorized(String),
    #[error("GitHub 权限不足（403）: {0}")]
    Forbidden(String),
    #[error("GitHub API 限流，{retry_after_secs:?} 秒后可重试: {message}")]
    RateLimited {
        message: String,
        retry_after_secs: Option<u64>,
        retry_at_ms: Option<i64>,
    },
    #[error("GitHub API 请求失败（HTTP {status}）: {message}")]
    Http { status: u16, message: String },
    #[error("网络错误: {0}")]
    Network(String),
    #[error("响应解析失败: {0}")]
    Parse(String),
    #[error("数据错误: {0}")]
    Data(String),
}

// ─── 数据传输模型 ───

/// 一个星标仓库（GitHub API 归一化结果，存储层入库的输入）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StarredRepo {
    pub id: i64,
    pub node_id: Option<String>,
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub html_url: String,
    pub description: Option<String>,
    pub topics: Vec<String>,
    pub language: Option<String>,
    pub stargazers_count: i64,
    pub forks_count: i64,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub owner_avatar: Option<String>,
    pub is_fork: bool,
    pub default_branch: Option<String>,
    pub upstream_archived: bool,
    pub starred_at: Option<i64>,
    pub pushed_at: Option<i64>,
}

/// 速率配额快照（`X-RateLimit-*` 头）
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
    pub reset_at_ms: Option<i64>,
}

/// 单页星标结果。
pub struct StarredPage {
    pub items: Vec<StarredRepo>,
    pub next_page: Option<u32>,
    pub etag: Option<String>,
    pub rate: Option<RateLimit>,
}

/// 分页请求结果：304（集合无变化）或一页数据。
pub enum StarredPageResult {
    NotModified(Option<RateLimit>),
    Page(StarredPage),
}

/// README 抓取结果（raw 文本 + 源文件名 + 可选 ETag）。
pub struct ReadmeDoc {
    pub content: String,
    /// 源文件名（owner__repo.md，供留存文件命名）
    #[allow(dead_code)] // 供 P1-7 溯源/重建使用
    pub source_name: String,
    /// 响应 ETag（备用变更检测信号）
    #[allow(dead_code)] // 供 P1-7 ETag 增量保鲜使用
    pub etag: Option<String>,
}

/// 连接探测结果（命令返回给前端：登录名 + scope + 配额；不含 token）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UserProbe {
    pub connected: bool,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    /// X-OAuth-Scopes（逗号分隔原文）
    pub scopes: String,
    pub quota_limit: Option<u64>,
    pub quota_remaining: Option<u64>,
    pub quota_reset_at_ms: Option<i64>,
}

// ─── GitHub 接入抽象（依赖倒置：业务只依赖此 trait） ───

/// GitHub 数据源抽象（对象安全；REST/GraphQL/未来 GitLab 各自实现）。
///
/// 返回 `'static` future：实现内部 clone 自身廉价句柄（client/token）进 async block，
/// 与 `BookmarkSummarizer` 同款约定，规避 `async_trait` 依赖。
pub trait GitHubApi: Send + Sync {
    /// 拉取一页 `/user/starred`（`etag` 非空时带 `If-None-Match`）。
    fn starred_page(
        &self,
        page: u32,
        per_page: u32,
        etag: Option<String>,
    ) -> BoxFuture<'static, Result<StarredPageResult, GitHubError>>;

    /// 抓取 README（raw，2MB/10s 上限由实现保证）。
    fn readme(&self, owner: String, repo: String) -> BoxFuture<'static, Result<ReadmeDoc, GitHubError>>;

    /// 当前用户探测（登录名 + scope + 配额）。
    fn current_user(&self) -> BoxFuture<'static, Result<UserProbe, GitHubError>>;
}

/// REST 实现（reqwest 共享 client，`Authorization: Bearer <token>`）。
pub struct RestGitHubApi {
    client: reqwest::Client,
    token: String,
}

impl RestGitHubApi {
    /// 用显式 token 构造（测试/未来多账号）。
    pub fn new(token: String) -> Self {
        Self {
            client: crate::core::http::shared(),
            token,
        }
    }

    /// 从 keyring 读取 token 构造（token 不落明文文件）。
    pub fn from_keyring() -> Result<Self, GitHubError> {
        Ok(Self::new(load_token()?))
    }
}

/// 解析 RFC3339 时间 → 毫秒时间戳。
fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// 拼装 `platform_hints` JSON（跨平台扩展位：fork/默认分支/上游归档）。
fn build_platform_hints(r: &StarredRepo) -> String {
    serde_json::json!({
        "platform": "github",
        "is_fork": r.is_fork,
        "default_branch": r.default_branch,
        "upstream_archived": r.upstream_archived,
    })
    .to_string()
}

/// GitHub repo 段名校验（防路径注入：README URL 由 owner/name 拼接）。
fn valid_repo_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl GitHubApi for RestGitHubApi {
    fn starred_page(
        &self,
        page: u32,
        per_page: u32,
        etag: Option<String>,
    ) -> BoxFuture<'static, Result<StarredPageResult, GitHubError>> {
        let client = self.client.clone();
        let token = self.token.clone();
        Box::pin(async move {
            // star+json 是 vnd.github+json 的超集：多返回 starred_at（增量游标必需），
            // 解析侧兼容两种形状（带 "repo" 包装 / 裸 repo 对象）。
            let url = format!(
                "{}/user/starred?per_page={}&page={}&sort=created&direction=desc",
                API_BASE, per_page, page
            );
            let mut req = client
                .get(&url)
                .header("Accept", "application/vnd.github.star+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("User-Agent", "mdgo-githubstars/1.0")
                .header("Authorization", format!("Bearer {}", token))
                .timeout(REQUEST_TIMEOUT);
            if let Some(etag) = etag {
                req = req.header("If-None-Match", etag);
            }
            let resp = req.send().await.map_err(|e| GitHubError::Network(e.to_string()))?;
            let status = resp.status();
            let rate = rate_from_headers(resp.headers());
            if status.as_u16() == 304 {
                return Ok(StarredPageResult::NotModified(rate));
            }
            if status.as_u16() == 401 {
                return Err(GitHubError::Unauthorized("token 无效或已过期".to_string()));
            }
            if status.as_u16() == 403 || status.as_u16() == 429 {
                if rate.as_ref().map(|r| r.remaining == 0).unwrap_or(false)
                    || status.as_u16() == 429
                {
                    return Err(GitHubError::RateLimited {
                        message: "API 配额耗尽".to_string(),
                        retry_after_secs: retry_after_from_headers(resp.headers()),
                        retry_at_ms: rate.as_ref().and_then(|r| r.reset_at_ms),
                    });
                }
                return Err(GitHubError::Forbidden("无权限访问该接口".to_string()));
            }
            if !status.is_success() {
                return Err(GitHubError::Http {
                    status: status.as_u16(),
                    message: truncate(&resp.text().await.unwrap_or_default(), 200),
                });
            }
            let etag = header_str(resp.headers(), "etag");
            let next_page = header_str(resp.headers(), "link").and_then(|l| parse_next_page(&l));
            let body = resp.text().await.map_err(|e| GitHubError::Network(e.to_string()))?;
            let arr: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| GitHubError::Parse(e.to_string()))?;
            let items_v = arr.as_array().ok_or_else(|| GitHubError::Parse("响应不是 JSON 数组".to_string()))?;
            let mut items = Vec::with_capacity(items_v.len());
            for v in items_v {
                items.push(parse_star_item(v).map_err(GitHubError::Parse)?);
            }
            Ok(StarredPageResult::Page(StarredPage {
                items,
                next_page,
                etag,
                rate,
            }))
        })
    }

    fn readme(&self, owner: String, repo: String) -> BoxFuture<'static, Result<ReadmeDoc, GitHubError>> {
        let client = self.client.clone();
        let token = self.token.clone();
        Box::pin(async move {
            if !valid_repo_segment(&owner) || !valid_repo_segment(&repo) {
                return Err(GitHubError::Data(format!("非法仓库名: {}/{}", owner, repo)));
            }
            let url = format!("{}/repos/{}/{}/readme", API_BASE, owner, repo);
            let resp = client
                .get(&url)
                .header("Accept", "application/vnd.github.raw")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("User-Agent", "mdgo-githubstars/1.0")
                .header("Authorization", format!("Bearer {}", token))
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|e| GitHubError::Network(e.to_string()))?;
            let status = resp.status();
            if status.as_u16() == 404 {
                return Err(GitHubError::Http {
                    status: 404,
                    message: "仓库无 README".to_string(),
                });
            }
            if status.as_u16() == 401 {
                return Err(GitHubError::Unauthorized("token 无效或已过期".to_string()));
            }
            if !status.is_success() {
                return Err(GitHubError::Http {
                    status: status.as_u16(),
                    message: format!("README 抓取失败"),
                });
            }
            // 2MB 上限：Content-Length 预检 + 流式限流（防超大 README）
            if let Some(len) = resp.content_length() {
                if len as usize > MAX_README_BYTES {
                    return Err(GitHubError::Http {
                        status: status.as_u16(),
                        message: format!("README 过大（Content-Length {}）", len),
                    });
                }
            }
            let etag = header_str(resp.headers(), "etag");
            let mut bytes: Vec<u8> = Vec::with_capacity(64 * 1024);
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
                let chunk = chunk.map_err(|e| GitHubError::Network(e.to_string()))?;
                bytes.extend_from_slice(&chunk);
                if bytes.len() > MAX_README_BYTES {
                    return Err(GitHubError::Http {
                        status: status.as_u16(),
                        message: format!("README 过大（>{} bytes）", MAX_README_BYTES),
                    });
                }
            }
            Ok(ReadmeDoc {
                content: String::from_utf8_lossy(&bytes).to_string(),
                source_name: format!("{}__{}.md", owner, repo),
                etag,
            })
        })
    }

    fn current_user(&self) -> BoxFuture<'static, Result<UserProbe, GitHubError>> {
        let client = self.client.clone();
        let token = self.token.clone();
        Box::pin(async move {
            let resp = client
                .get(format!("{}/user", API_BASE))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("User-Agent", "mdgo-githubstars/1.0")
                .header("Authorization", format!("Bearer {}", token))
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|e| GitHubError::Network(e.to_string()))?;
            let status = resp.status();
            if status.as_u16() == 401 {
                return Err(GitHubError::Unauthorized("token 无效或已过期".to_string()));
            }
            if !status.is_success() {
                return Err(GitHubError::Http {
                    status: status.as_u16(),
                    message: "获取用户信息失败".to_string(),
                });
            }
            let rate = rate_from_headers(resp.headers());
            let scopes = header_str(resp.headers(), "x-oauth-scopes").unwrap_or_default();
            let body = resp.text().await.map_err(|e| GitHubError::Network(e.to_string()))?;
            let v: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| GitHubError::Parse(e.to_string()))?;
            let login = v
                .get("login")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            if login.is_empty() {
                return Err(GitHubError::Parse("用户响应缺少 login".to_string()));
            }
            Ok(UserProbe {
                connected: true,
                login,
                name: v.get("name").and_then(|x| x.as_str()).map(String::from),
                avatar_url: v.get("avatar_url").and_then(|x| x.as_str()).map(String::from),
                scopes,
                quota_limit: rate.as_ref().map(|r| r.limit),
                quota_remaining: rate.as_ref().map(|r| r.remaining),
                quota_reset_at_ms: rate.as_ref().and_then(|r| r.reset_at_ms),
            })
        })
    }
}

// ─── 纯函数解析（可单测） ───

/// 解析 `Link` 头取 `rel="next"` 的页码。
pub fn parse_next_page(link: &str) -> Option<u32> {
    for part in link.split(',') {
        let part = part.trim();
        if !part.contains("rel=\"next\"") {
            continue;
        }
        let start = part.find('<')? + 1;
        let end = part.find('>')?;
        let url = &part[start..end];
        let idx = url.find("page=")?;
        let rest = &url[idx + 5..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return num.parse().ok();
    }
    None
}

/// 从响应头解析配额。
fn rate_from_headers(headers: &reqwest::header::HeaderMap) -> Option<RateLimit> {
    let limit = header_str(headers, "x-ratelimit-limit")?.parse::<u64>().ok()?;
    let remaining = header_str(headers, "x-ratelimit-remaining")?.parse::<u64>().ok()?;
    let reset_at_ms = header_str(headers, "x-ratelimit-reset")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|secs| secs * 1000);
    Some(RateLimit {
        limit,
        remaining,
        reset_at_ms,
    })
}

/// `Retry-After` 头（秒）。
fn retry_after_from_headers(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    header_str(headers, "retry-after").and_then(|v| v.parse().ok())
}

fn header_str(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 解析单条星标条目：兼容 `star+json` 包装（`{"starred_at","repo"}`）与裸 repo 对象。
pub fn parse_star_item(v: &serde_json::Value) -> Result<StarredRepo, String> {
    let (repo_v, starred_at) = match v.get("repo") {
        Some(repo) => (
            repo,
            v.get("starred_at")
                .and_then(|t| t.as_str())
                .and_then(parse_rfc3339_ms),
        ),
        None => (v, None),
    };
    let id = repo_v
        .get("id")
        .and_then(|x| x.as_i64())
        .ok_or_else(|| "星标条目缺少 id".to_string())?;
    let full_name = repo_v
        .get("full_name")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "星标条目缺少 full_name".to_string())?
        .to_string();
    let owner = repo_v
        .pointer("/owner/login")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| full_name.split('/').next().unwrap_or_default().to_string());
    let name = repo_v
        .get("name")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            full_name
                .split('/')
                .nth(1)
                .unwrap_or(full_name.as_str())
                .to_string()
        });
    let topics = repo_v
        .get("topics")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let license = repo_v
        .pointer("/license/spdx_id")
        .or_else(|| repo_v.pointer("/license/name"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty() && *s != "NOASSERTION")
        .map(String::from);
    Ok(StarredRepo {
        id,
        node_id: repo_v.get("node_id").and_then(|x| x.as_str()).map(String::from),
        full_name,
        owner,
        name,
        html_url: repo_v
            .get("html_url")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        description: repo_v
            .get("description")
            .and_then(|x| x.as_str())
            .map(String::from),
        topics,
        language: repo_v.get("language").and_then(|x| x.as_str()).map(String::from),
        stargazers_count: repo_v.get("stargazers_count").and_then(|x| x.as_i64()).unwrap_or(0),
        forks_count: repo_v.get("forks_count").and_then(|x| x.as_i64()).unwrap_or(0),
        license,
        homepage: repo_v
            .get("homepage")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        owner_avatar: repo_v
            .pointer("/owner/avatar_url")
            .and_then(|x| x.as_str())
            .map(String::from),
        is_fork: repo_v.get("fork").and_then(|x| x.as_bool()).unwrap_or(false),
        default_branch: repo_v
            .get("default_branch")
            .and_then(|x| x.as_str())
            .map(String::from),
        upstream_archived: repo_v.get("archived").and_then(|x| x.as_bool()).unwrap_or(false),
        starred_at,
        pushed_at: repo_v.get("pushed_at").and_then(|x| x.as_str()).and_then(parse_rfc3339_ms),
    })
}

/// 指数退避延迟（毫秒）：`retry_after` 优先（尊重服务端），否则 500ms·2^n 封顶 60s。
pub fn backoff_delay_ms(attempt: u32, retry_after_secs: Option<u64>) -> u64 {
    if let Some(secs) = retry_after_secs {
        return secs.saturating_mul(1000).clamp(100, MAX_BACKOFF_MS);
    }
    BASE_BACKOFF_MS
        .saturating_mul(1u64 << attempt.min(6))
        .min(MAX_BACKOFF_MS)
}

// ─── keyring token 存取（service=mdgo-github / key=token；不落明文文件） ───

fn keyring_entry() -> Result<keyring::Entry, GitHubError> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_KEY).map_err(|e| GitHubError::Keyring(e.to_string()))
}

/// 保存 token（明文只进系统凭据库）。
pub fn set_token(token: &str) -> Result<(), GitHubError> {
    keyring_entry()?
        .set_password(token)
        .map_err(|e| GitHubError::Keyring(format!("保存 token 失败: {}", e)))
}

/// 读取 token。
pub fn load_token() -> Result<String, GitHubError> {
    match keyring_entry()?.get_password() {
        Ok(t) if !t.trim().is_empty() => Ok(t),
        Ok(_) => Err(GitHubError::MissingToken),
        Err(keyring::Error::NoEntry) => Err(GitHubError::MissingToken),
        Err(e) => Err(GitHubError::Keyring(format!("读取 token 失败: {}", e))),
    }
}

/// 删除 token（断开连接/解除关联时清空，PRD §9-5）。
pub fn delete_token() {
    if let Ok(entry) = keyring_entry() {
        let _ = entry.delete_credential();
    }
}

/// 回显掩码（对齐 `web_search.json` 的 `****` 防覆盖模式，PRD §9-1）。
pub fn mask_token(token: &str) -> String {
    let tail: String = token.chars().rev().take(4).collect::<String>().chars().rev().collect();
    format!("****{}", tail)
}

/// token 保存结果（只回掩码，不回明文）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TokenStatus {
    pub connected: bool,
    pub masked: String,
}

// ─── 同步引擎 ───

/// 同步模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// 全量扫描（分页拉全 + unstar 差集检测归档）
    Full,
    /// 增量（`starred_at` 游标早停；不做 unstar 检测，避免误归档）
    Incremental,
}

impl SyncMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncMode::Full => "full",
            SyncMode::Incremental => "incremental",
        }
    }

    /// 宽松解析：非法/缺省一律回退 full（全量最安全）。
    pub fn parse(s: Option<&str>) -> Self {
        match s.map(|v| v.trim().to_lowercase()).as_deref() {
            Some("incremental") => SyncMode::Incremental,
            _ => SyncMode::Full,
        }
    }
}

/// 同步参数对象（新增过滤器/字段走参数对象化，PRD §5.2 开闭）。
pub struct SyncOptions {
    pub mode: SyncMode,
    pub per_page: u32,
    pub max_pages: u32,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            mode: SyncMode::Full,
            per_page: 100,
            max_pages: 200,
        }
    }
}

/// 同步结果（命令返回给 UI 同步徽标）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SyncOutcome {
    pub mode: String,
    /// 304：星标集合无变化（ETag 短路）
    pub not_modified: bool,
    pub pages: u32,
    pub fetched: usize,
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    /// unstar 检测软删条数
    pub archived: usize,
    pub rate: Option<RateLimit>,
    pub cursor_starred_at: Option<i64>,
    pub last_synced_at: Option<i64>,
}

/// 拉一页（限流/5xx 指数退避重试）。
async fn fetch_page_with_retry(
    api: &Arc<dyn GitHubApi>,
    page: u32,
    per_page: u32,
    etag: Option<String>,
) -> Result<StarredPageResult, GitHubError> {
    let mut attempt = 0u32;
    loop {
        match api.starred_page(page, per_page, etag.clone()).await {
            Err(GitHubError::RateLimited {
                message,
                retry_after_secs,
                retry_at_ms,
            }) if attempt < MAX_RETRIES => {
                let delay = backoff_delay_ms(attempt, retry_after_secs);
                log::warn!(
                    "[githubstars] 限流退避 {}ms（第 {} 次重试，恢复时间 {:?}）: {}",
                    delay,
                    attempt + 1,
                    retry_at_ms,
                    message
                );
                tokio::time::sleep(Duration::from_millis(delay)).await;
                attempt += 1;
            }
            Err(GitHubError::Http { status, message }) if status >= 500 && attempt < MAX_RETRIES => {
                let delay = backoff_delay_ms(attempt, None);
                log::warn!(
                    "[githubstars] 服务端错误退避 {}ms（第 {} 次重试）: HTTP {} {}",
                    delay,
                    attempt + 1,
                    status,
                    message
                );
                tokio::time::sleep(Duration::from_millis(delay)).await;
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// 同步主流程：分页拉取 → upsert → unstar 归档 → 游标/ETag 落库。
///
/// 锁纪律（镜像 bookmark/search.rs）：`GitHubStarStore` 非 Sync，
/// store 锁只在同步段内短暂持有，**不跨 await**。
pub async fn sync_store(
    store: &Arc<std::sync::Mutex<GitHubStarStore>>,
    api: &Arc<dyn GitHubApi>,
    opts: &SyncOptions,
) -> Result<SyncOutcome, GitHubError> {
    let mut outcome = SyncOutcome {
        mode: opts.mode.as_str().to_string(),
        ..Default::default()
    };
    // 读取增量游标与集合 ETag（锁内短操作）
    let (etag, cursor) = {
        let s = store.lock().map_err(|e| GitHubError::Data(e.to_string()))?;
        (
            s.meta_get(META_SYNC_ETAG).map_err(GitHubError::Data)?,
            s.cursor_starred_at(),
        )
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut max_starred: i64 = cursor.unwrap_or(0);
    let mut first_etag: Option<String> = None;
    let mut page: u32 = 1;
    let mut early_stop = false;

    while page <= opts.max_pages {
        let page_etag = if page == 1 { etag.clone() } else { None };
        let result = fetch_page_with_retry(api, page, opts.per_page, page_etag).await?;
        let p = match result {
            StarredPageResult::NotModified(rate) => {
                outcome.not_modified = true;
                outcome.rate = rate;
                let now = GitHubStarStore::now_ms();
                let s = store.lock().map_err(|e| GitHubError::Data(e.to_string()))?;
                s.meta_set(META_LAST_SYNCED_AT, &now.to_string())
                    .map_err(GitHubError::Data)?;
                outcome.last_synced_at = Some(now);
                return Ok(outcome);
            }
            StarredPageResult::Page(p) => p,
        };
        if page == 1 {
            first_etag = p.etag.clone();
        }
        if p.rate.is_some() {
            outcome.rate = p.rate.clone();
        }
        outcome.pages += 1;

        // 批量 upsert（锁内同步段；网络 await 已结束）
        {
            let s = store.lock().map_err(|e| GitHubError::Data(e.to_string()))?;
            for item in &p.items {
                outcome.fetched += 1;
                seen.insert(item.full_name.clone());
                if let Some(ts) = item.starred_at {
                    if ts > max_starred {
                        max_starred = ts;
                    }
                }
                match s.upsert_from_api(item).map_err(GitHubError::Data)? {
                    UpsertKind::Inserted => outcome.inserted += 1,
                    UpsertKind::Updated => outcome.updated += 1,
                    UpsertKind::Unchanged => outcome.unchanged += 1,
                }
            }
        }

        // 增量早停：/user/starred 按 starred_at 降序返回（sort=created&direction=desc），
        // 本页出现早于游标的条目 ⇒ 后续页更旧，停止翻页（P0-2「二次同步只拉增量」）。
        if opts.mode == SyncMode::Incremental {
            if let Some(min_in_page) = p.items.iter().filter_map(|i| i.starred_at).min() {
                if cursor.is_some_and(|c| min_in_page < c) {
                    early_stop = true;
                }
            }
        }

        match p.next_page {
            Some(next) if !early_stop && next > page => page = next,
            _ => break,
        }
    }

    // unstar 检测（仅全量扫完；增量早停不做，避免把没扫到的条目误归档）
    if opts.mode == SyncMode::Full {
        let s = store.lock().map_err(|e| GitHubError::Data(e.to_string()))?;
        outcome.archived = s.archive_missing(&seen).map_err(GitHubError::Data)?;
    }

    // 游标 / ETag / 同步时间落库
    let now = GitHubStarStore::now_ms();
    {
        let s = store.lock().map_err(|e| GitHubError::Data(e.to_string()))?;
        if max_starred > 0 {
            s.meta_set(META_CURSOR_STARRED_AT, &max_starred.to_string())
                .map_err(GitHubError::Data)?;
        }
        if let Some(et) = &first_etag {
            s.meta_set(META_SYNC_ETAG, et).map_err(GitHubError::Data)?;
        }
        s.meta_set(META_LAST_SYNCED_AT, &now.to_string())
            .map_err(GitHubError::Data)?;
    }
    outcome.cursor_starred_at = if max_starred > 0 { Some(max_starred) } else { None };
    outcome.last_synced_at = Some(now);
    log::info!(
        "[githubstars] 同步完成：{} 页 / 新增 {} / 更新 {} / 未变 {} / 归档 {}",
        outcome.pages, outcome.inserted, outcome.updated, outcome.unchanged, outcome.archived
    );
    Ok(outcome)
}

/// upsert 结果分类（供同步统计）。
pub enum UpsertKind {
    Inserted,
    Updated,
    Unchanged,
}

/// 元数据是否变化（决定是否 bump revision / 重置 failed 重试）。
fn star_changed(existing: &GitHubStar, r: &StarredRepo) -> bool {
    let topics_json = serde_json::to_string(&r.topics).ok();
    existing.node_id != r.node_id
        || existing.description.as_deref() != r.description.as_deref()
        || existing.topics != topics_json
        || existing.language.as_deref() != r.language.as_deref()
        || existing.stargazers_count != r.stargazers_count
        || existing.forks_count != r.forks_count
        || existing.license.as_deref() != r.license.as_deref()
        || existing.homepage.as_deref() != r.homepage.as_deref()
        || existing.owner_avatar.as_deref() != r.owner_avatar.as_deref()
        || existing.starred_at != r.starred_at
        || existing.pushed_at != r.pushed_at
}

impl GitHubStarStore {
    /// API 条目 upsert（去重键 `full_name`）：
    /// - 不存在 → 插入（status=pending，knowledge_level=L1）；
    /// - 存在且未变 → 仅刷新 last_synced_at；
    /// - 存在且变化 → 更新元数据 + revision+1；failed 且内容变化 → 重置 pending 重试；
    /// - archived 条目重新出现在星标集合（re-star）→ 自动复活（archived=0）。
    pub fn upsert_from_api(&self, r: &StarredRepo) -> Result<UpsertKind, String> {
        let now = Self::now_ms();
        match self.get_by_full_name(&r.full_name)? {
            None => {
                let row = GitHubStar {
                    id: Self::new_id(),
                    node_id: r.node_id.clone(),
                    full_name: r.full_name.clone(),
                    owner: r.owner.clone(),
                    name: r.name.clone(),
                    html_url: r.html_url.clone(),
                    description: r.description.clone(),
                    topics: serde_json::to_string(&r.topics).ok(),
                    language: r.language.clone(),
                    stargazers_count: r.stargazers_count,
                    forks_count: r.forks_count,
                    license: r.license.clone(),
                    homepage: r.homepage.clone(),
                    owner_avatar: r.owner_avatar.clone(),
                    platform_hints: Some(build_platform_hints(r)),
                    starred_at: r.starred_at,
                    pushed_at: r.pushed_at,
                    category: None,
                    summary: None,
                    tags: None,
                    embedding_text: None,
                    knowledge_level: Some(KNOWLEDGE_LEVEL_L1.to_string()),
                    readme_path: None,
                    readme_sha: None,
                    status: STATUS_PENDING.to_string(),
                    archived: false,
                    last_error: None,
                    revision: 1,
                    last_synced_at: Some(now),
                    created_at: now,
                    updated_at: now,
                };
                self.insert(&row)?;
                Ok(UpsertKind::Inserted)
            }
            Some(existing) => {
                let changed = star_changed(&existing, r);
                if !changed && !existing.archived {
                    self.touch_last_synced(&existing.id)?;
                    return Ok(UpsertKind::Unchanged);
                }
                // 状态推演：failed 且内容变化 → 重置 pending 重试；
                // re-star 复活：未 ready 的归档条目重新入队富化。
                let mut status = existing.status.clone();
                if changed && status == STATUS_FAILED {
                    status = STATUS_PENDING.to_string();
                }
                if existing.archived && status != STATUS_READY {
                    status = STATUS_PENDING.to_string();
                }
                self.conn
                    .execute(
                        "UPDATE github_stars SET node_id=?2, description=?3, topics=?4, language=?5, \
                         stargazers_count=?6, forks_count=?7, license=?8, homepage=?9, owner_avatar=?10, \
                         platform_hints=?11, starred_at=?12, pushed_at=?13, status=?14, archived=0, \
                         revision=?15, last_synced_at=?16, updated_at=?17 WHERE id=?1",
                        params![
                            existing.id,
                            r.node_id,
                            r.description,
                            serde_json::to_string(&r.topics).ok(),
                            r.language,
                            r.stargazers_count,
                            r.forks_count,
                            r.license,
                            r.homepage,
                            r.owner_avatar,
                            build_platform_hints(r),
                            r.starred_at,
                            r.pushed_at,
                            status,
                            existing.revision + 1,
                            now,
                            now
                        ],
                    )
                    .map_err(|e| format!("更新星标仓库失败: {}", e))?;
                Ok(UpsertKind::Updated)
            }
        }
    }

    /// 未变化条目只刷新 last_synced_at（不 bump revision/updated_at，避免无谓写放大）。
    fn touch_last_synced(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET last_synced_at=?2 WHERE id=?1",
                params![id, Self::now_ms()],
            )
            .map_err(|e| format!("刷新同步时间失败: {}", e))?;
        Ok(())
    }

    /// 全部 full_name（unstar 差集检测用）。
    pub fn all_full_names(&self) -> Result<HashSet<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT full_name FROM github_stars")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut set = HashSet::new();
        for r in rows {
            set.insert(r.map_err(|e| e.to_string())?);
        }
        Ok(set)
    }

    /// unstar 检测：本次集合未出现的条目软删归档（`archived=1`，保留数据可复活）。
    pub fn archive_missing(&self, seen: &HashSet<String>) -> Result<usize, String> {
        let missing: Vec<String> = self
            .all_full_names()?
            .into_iter()
            .filter(|n| !seen.contains(n))
            .collect();
        if missing.is_empty() {
            return Ok(0);
        }
        let now = Self::now_ms();
        self.conn
            .execute_batch("BEGIN")
            .map_err(|e| format!("开启归档事务失败: {}", e))?;
        let mut archived = 0usize;
        let mut result = Ok(());
        for name in &missing {
            match self.conn.execute(
                "UPDATE github_stars SET archived=1, updated_at=?2 WHERE full_name=?1 AND archived=0",
                params![name, now],
            ) {
                Ok(n) => archived += n,
                Err(e) => {
                    result = Err(format!("归档星标失败: {}", e));
                    break;
                }
            }
        }
        match result {
            Ok(()) => {
                self.conn
                    .execute_batch("COMMIT")
                    .map_err(|e| format!("提交归档事务失败: {}", e))?;
                if archived > 0 {
                    log::info!("[githubstars] unstar 检测：软删归档 {} 条", archived);
                }
                Ok(archived)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ─── 纯函数测试 ───

    #[test]
    fn parse_next_page_reads_rel_next() {
        let link = "<https://api.github.com/user/starred?page=2>; rel=\"next\", \
                    <https://api.github.com/user/starred?page=9>; rel=\"last\"";
        assert_eq!(parse_next_page(link), Some(2));
        assert_eq!(parse_next_page("<https://x/y?page=7>; rel=\"last\""), None);
        assert_eq!(parse_next_page(""), None);
    }

    #[test]
    fn parse_star_item_supports_wrapped_and_bare_shapes() {
        // star+json 包装形状（含 starred_at）
        let wrapped = serde_json::json!({
            "starred_at": "2024-05-01T12:00:00Z",
            "repo": {
                "id": 1, "node_id": "n1", "full_name": "octocat/hello",
                "name": "hello", "html_url": "https://github.com/octocat/hello",
                "description": "demo", "topics": ["rust"], "language": "Rust",
                "stargazers_count": 5, "forks_count": 1,
                "license": {"spdx_id": "MIT"}, "homepage": "",
                "owner": {"login": "octocat", "avatar_url": "https://a/u.png"},
                "fork": false, "default_branch": "main", "archived": false,
                "pushed_at": "2024-04-01T00:00:00Z"
            }
        });
        let r = parse_star_item(&wrapped).unwrap();
        assert_eq!(r.full_name, "octocat/hello");
        assert_eq!(r.owner, "octocat");
        assert_eq!(r.starred_at, Some(1_714_564_800_000), "2024-05-01T12:00:00Z");
        assert_eq!(r.pushed_at, Some(1_711_929_600_000));
        assert_eq!(r.license.as_deref(), Some("MIT"));
        assert_eq!(r.topics, vec!["rust".to_string()]);
        assert_eq!(r.homepage, None, "空 homepage 归一为 None");

        // 裸 repo 形状（vnd.github+json）
        let bare = serde_json::json!({
            "id": 2, "full_name": "a/b", "name": "b",
            "html_url": "https://github.com/a/b"
        });
        let r2 = parse_star_item(&bare).unwrap();
        assert_eq!(r2.owner, "a", "owner 缺失时从 full_name 推导");
        assert_eq!(r2.starred_at, None);

        // 缺 id → Err
        assert!(parse_star_item(&serde_json::json!({"full_name": "x/y"})).is_err());
    }

    #[test]
    fn backoff_is_exponential_and_respects_retry_after() {
        assert_eq!(backoff_delay_ms(0, None), 500);
        assert_eq!(backoff_delay_ms(1, None), 1000);
        assert_eq!(backoff_delay_ms(2, None), 2000);
        assert_eq!(backoff_delay_ms(30, None), 500 * 64, "指数档位 2^6 后不再放大");
        assert!(backoff_delay_ms(30, None) <= MAX_BACKOFF_MS, "恒不超上限");
        assert_eq!(backoff_delay_ms(0, Some(3)), 3000, "Retry-After 优先");
        assert_eq!(backoff_delay_ms(0, Some(600)), MAX_BACKOFF_MS, "过大的 Retry-After 封顶");
    }

    #[test]
    fn mask_token_hides_body() {
        assert_eq!(mask_token("ghp_abcdefgh"), "****efgh");
        assert_eq!(mask_token("abc"), "****abc");
    }

    // ─── Mock GitHubApi ───

    struct MockApi {
        pages: Arc<std::sync::Mutex<VecDeque<Result<StarredPageResult, GitHubError>>>>,
        calls: Arc<AtomicUsize>,
    }

    impl MockApi {
        fn new(pages: Vec<Result<StarredPageResult, GitHubError>>) -> Self {
            Self {
                pages: Arc::new(std::sync::Mutex::new(pages.into())),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl GitHubApi for MockApi {
        fn starred_page(
            &self,
            _page: u32,
            _per_page: u32,
            _etag: Option<String>,
        ) -> BoxFuture<'static, Result<StarredPageResult, GitHubError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let pages = self.pages.clone();
            Box::pin(async move {
                let mut guard = pages.lock().unwrap_or_else(|e| e.into_inner());
                guard.pop_front().unwrap_or(Err(GitHubError::Data("mock 耗尽".into())))
            })
        }

        fn readme(&self, _owner: String, _repo: String) -> BoxFuture<'static, Result<ReadmeDoc, GitHubError>> {
            Box::pin(async { Err(GitHubError::Data("mock 不支持".into())) })
        }

        fn current_user(&self) -> BoxFuture<'static, Result<UserProbe, GitHubError>> {
            Box::pin(async { Err(GitHubError::Data("mock 不支持".into())) })
        }
    }

    fn repo(full_name: &str, starred_at: Option<i64>) -> StarredRepo {
        let (owner, name) = full_name.split_once('/').unwrap();
        StarredRepo {
            id: (full_name.len() as i64) + 100,
            node_id: Some("node".into()),
            full_name: full_name.into(),
            owner: owner.into(),
            name: name.into(),
            html_url: format!("https://github.com/{}", full_name),
            description: Some("描述".into()),
            topics: vec!["rust".into()],
            language: Some("Rust".into()),
            stargazers_count: 10,
            forks_count: 1,
            license: Some("MIT".into()),
            homepage: None,
            owner_avatar: None,
            is_fork: false,
            default_branch: Some("main".into()),
            upstream_archived: false,
            starred_at,
            pushed_at: Some(1_000),
        }
    }

    fn page(items: Vec<StarredRepo>, next: Option<u32>, etag: Option<&str>) -> Result<StarredPageResult, GitHubError> {
        Ok(StarredPageResult::Page(StarredPage {
            items,
            next_page: next,
            etag: etag.map(String::from),
            rate: None,
        }))
    }

    fn open_temp() -> (tempfile::TempDir, Arc<std::sync::Mutex<GitHubStarStore>>) {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = GitHubStarStore::open_for_dir(
            dir.path().to_str().unwrap(),
            dir.path().join("test.db"),
        )
        .expect("打开测试库失败");
        (dir, Arc::new(std::sync::Mutex::new(store)))
    }

    fn opts(mode: SyncMode) -> SyncOptions {
        SyncOptions {
            mode,
            per_page: 100,
            max_pages: 50,
        }
    }

    /// 分页：两页全部入库，ETag/游标落 meta。
    #[tokio::test]
    async fn sync_paginates_upserts_and_saves_cursor() {
        let (_dir, store) = open_temp();
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            page(vec![repo("a/one", Some(300)), repo("b/two", Some(200))], Some(2), Some("W/\"e1\"")),
            page(vec![repo("c/three", Some(100))], None, None),
        ]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert_eq!(out.pages, 2);
        assert_eq!(out.fetched, 3);
        assert_eq!(out.inserted, 3);
        assert_eq!(out.cursor_starred_at, Some(300));
        {
            let s = store.lock().unwrap();
            assert_eq!(s.stats().unwrap().total, 3);
            assert_eq!(s.meta_get(META_SYNC_ETAG).unwrap().as_deref(), Some("W/\"e1\""));
            assert_eq!(s.cursor_starred_at(), Some(300));
        }
        // 集合无变化：相同数据二次同步 → 0 新增、3 未变
        let api2: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            page(vec![repo("a/one", Some(300)), repo("b/two", Some(200))], Some(2), Some("W/\"e1\"")),
            page(vec![repo("c/three", Some(100))], None, None),
        ]));
        let out2 = sync_store(&store, &api2, &opts(SyncMode::Full)).await.unwrap();
        assert_eq!(out2.inserted, 0);
        assert_eq!(out2.unchanged, 3);
    }

    /// ETag 增量：304 → not_modified 短路，不动数据。
    #[tokio::test]
    async fn sync_etag_not_modified_short_circuits() {
        let (_dir, store) = open_temp();
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![Ok(StarredPageResult::NotModified(None))]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert!(out.not_modified);
        assert_eq!(out.inserted, 0);
        {
            let s = store.lock().unwrap();
            assert_eq!(s.stats().unwrap().total, 0);
            assert!(s.last_synced_at().is_some(), "304 也应刷新同步时间");
        }
    }

    /// unstar 检测：消失条目软删归档；重新 star 自动复活。
    #[tokio::test]
    async fn sync_full_detects_unstar_and_restar() {
        let (_dir, store) = open_temp();
        // 第一轮：A + B
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            page(vec![repo("a/one", Some(300)), repo("b/two", Some(200))], None, None),
        ]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert_eq!(out.inserted, 2);
        assert_eq!(out.archived, 0);

        // 第二轮：只剩 A → B 被软删归档
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            page(vec![repo("a/one", Some(300))], None, None),
        ]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert_eq!(out.archived, 1);
        {
            let s = store.lock().unwrap();
            let b = s.get_by_full_name("b/two").unwrap().unwrap();
            assert!(b.archived, "unstar 条目应软删归档");
            assert_eq!(s.stats().unwrap().archived, 1);
        }

        // 第三轮：B 回到星标集合 → 复活（archived=0）
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            page(vec![repo("a/one", Some(300)), repo("b/two", Some(200))], None, None),
        ]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert!(out.updated >= 1);
        {
            let s = store.lock().unwrap();
            let b = s.get_by_full_name("b/two").unwrap().unwrap();
            assert!(!b.archived, "re-star 应复活");
        }
    }

    /// 增量模式：starred_at 早于游标即停止翻页，且不做 unstar 归档。
    #[tokio::test]
    async fn sync_incremental_stops_at_cursor_without_archiving() {
        let (_dir, store) = open_temp();
        {
            let s = store.lock().unwrap();
            s.meta_set(META_CURSOR_STARRED_AT, "1000").unwrap();
            // 预置一个不在本次增量集合里的旧条目（不应被误归档）
            s.insert(&GitHubStar {
                id: "gs_old".into(),
                node_id: None,
                full_name: "z/old".into(),
                owner: "z".into(),
                name: "old".into(),
                html_url: "https://github.com/z/old".into(),
                description: None,
                topics: None,
                language: None,
                stargazers_count: 0,
                forks_count: 0,
                license: None,
                homepage: None,
                owner_avatar: None,
                platform_hints: None,
                starred_at: Some(500),
                pushed_at: None,
                category: None,
                summary: None,
                tags: None,
                embedding_text: None,
                knowledge_level: None,
                readme_path: None,
                readme_sha: None,
                status: STATUS_READY.into(),
                archived: false,
                last_error: None,
                revision: 1,
                last_synced_at: None,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
        }
        let mock = MockApi::new(vec![
            page(vec![repo("a/new1", Some(3000))], Some(2), None),
            page(vec![repo("a/new2", Some(1500)), repo("a/oldish", Some(500))], Some(3), None),
            page(vec![repo("a/never", Some(100))], None, None),
        ]);
        let calls_before = mock.calls();
        let api: Arc<dyn GitHubApi> = Arc::new(mock);
        let out = sync_store(&store, &api, &opts(SyncMode::Incremental)).await.unwrap();
        assert_eq!(out.pages, 2, "第 2 页出现早于游标的条目后停止");
        assert_eq!(out.inserted, 3, "前两页条目仍入库");
        assert_eq!(out.archived, 0, "增量模式不做 unstar 归档");
        assert_eq!(out.cursor_starred_at, Some(3000), "游标推进到最大 starred_at");
        let s = store.lock().unwrap();
        assert!(s.get_by_full_name("a/never").unwrap().is_none(), "第 3 页不应被拉取");
        assert!(!s.get_by_full_name("z/old").unwrap().unwrap().archived, "旧条目不误归档");
        drop(s);
        assert_eq!(calls_before, 0);
    }

    /// 限流退避：RateLimited 一次后重试成功（不重试风暴）。
    #[tokio::test]
    async fn sync_retries_with_backoff_on_rate_limit() {
        let (_dir, store) = open_temp();
        let api: Arc<dyn GitHubApi> = Arc::new(MockApi::new(vec![
            Err(GitHubError::RateLimited {
                message: "配额耗尽".into(),
                retry_after_secs: Some(0),
                retry_at_ms: None,
            }),
            page(vec![repo("a/one", Some(100))], None, None),
        ]));
        let out = sync_store(&store, &api, &opts(SyncMode::Full)).await.unwrap();
        assert_eq!(out.inserted, 1);
    }

    /// upsert 增量语义：未变 → Unchanged；星数变化 → Updated（revision+1）；
    /// failed + 内容变化 → 重置 pending 重试。
    #[tokio::test]
    async fn upsert_change_detection_and_failed_reset() {
        let (_dir, store) = open_temp();
        let s = store.lock().unwrap();
        let r = repo("a/one", Some(100));
        assert!(matches!(s.upsert_from_api(&r).unwrap(), UpsertKind::Inserted));
        assert!(matches!(s.upsert_from_api(&r).unwrap(), UpsertKind::Unchanged));

        let mut r2 = r.clone();
        r2.stargazers_count = 999;
        assert!(matches!(s.upsert_from_api(&r2).unwrap(), UpsertKind::Updated));
        let got = s.get_by_full_name("a/one").unwrap().unwrap();
        assert_eq!(got.stargazers_count, 999);
        assert_eq!(got.revision, 2);

        // failed 且内容不变 → 保持 failed；内容变化 → 重置 pending
        let id = got.id.clone();
        s.mark_failed(&id, "README 抓取失败").unwrap();
        assert!(matches!(s.upsert_from_api(&r2).unwrap(), UpsertKind::Unchanged));
        assert_eq!(s.get(&id).unwrap().unwrap().status, STATUS_FAILED);
        let mut r3 = r2.clone();
        r3.pushed_at = Some(2_000);
        assert!(matches!(s.upsert_from_api(&r3).unwrap(), UpsertKind::Updated));
        assert_eq!(s.get(&id).unwrap().unwrap().status, STATUS_PENDING, "内容变化应重置 pending 重试");
    }
}
