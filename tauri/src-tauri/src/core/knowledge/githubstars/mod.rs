//! GitHub 星标知识资产实体层（mdgo 第二个非文件 Knowledge Asset，镜像 `bookmark/` 范式）。
//!
//! 数据只依赖**一张 SQLite 表** `github_stars`（知识库级 `.mdgo/mdgo.db`，per-library）
//! + 一张轻量 KV 表 `githubstars_meta`（同步游标/ETag/设置，避免任何明文配置文件）：
//! - 无独立任务队列表：后台 Worker 直接按 `status='pending'` 认领驱动流水线；
//! - 无 FTS 倒排表：检索用 LIKE 直扫 `github_stars`（检索目的：名称/摘要/分类/标签）；
//! - 向量存 LanceDB `github_star_vectors` 独立表（见 `vector.rs`），与 SQLite 解耦。
//!
//! 状态为简单三态（非状态机，沿用书签语义）：
//! - `pending`：已入库（同步/重新富化），等待后台处理（抓 README → LLM 总结 → embedding）
//! - `ready`：处理完成（README + 总结 + 向量均成功），`knowledge_level='L2'`
//! - `failed`：README 抓取失败或 LLM 总结失败，**终态**，不再入向量库；
//!   仅当同步检测到仓库元数据变化时才重置回 `pending` 重试。
//!
//! 知识化分级（PRD §2）：`L1` 元数据摘要（同步即达）/ `L2` README 知识化（富化成功）/
//! `L3` 深度文档（P2，暂未实现）。
//!
//! 边界：GitHub Star 是 Knowledge Asset，不是管理对象；Agent 只负责理解和查询；
//! token 存 keyring（service=`mdgo-github`），**不落任何明文文件**（PRD §9-1）。

pub mod enrichment;
pub mod search;
pub mod sync;
pub mod vector;

use rusqlite::{params, Connection};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

// ─── 状态（简单三态，沿用书签语义） ───
pub const STATUS_PENDING: &str = "pending"; // 已入库，等待后台富化
pub const STATUS_READY: &str = "ready";     // README+总结+向量全部完成
pub const STATUS_FAILED: &str = "failed";   // README 抓取或总结失败（终态）

// ─── 知识化分级（PRD §2 三级知识化） ───
pub const KNOWLEDGE_LEVEL_L1: &str = "L1"; // 元数据摘要（同步即达）
pub const KNOWLEDGE_LEVEL_L2: &str = "L2"; // README 知识化（富化成功）
/// L3 深度文档（README 全文分块入库；docs/CHANGELOG/Release Notes 为后续扩展）
pub const KNOWLEDGE_LEVEL_L3: &str = "L3";

/// 同步游标 meta key：上次同步见到的最大 `starred_at`（毫秒），增量同步早停判据。
pub const META_CURSOR_STARRED_AT: &str = "cursor_starred_at";
/// `/user/starred` 集合 ETag（`If-None-Match` 增量判据，304 = 星标集合无变化）。
pub const META_SYNC_ETAG: &str = "sync_etag";
/// 上次成功同步时间（毫秒）。
pub const META_LAST_SYNCED_AT: &str = "last_synced_at";
/// 设置 JSON meta key（`GitHubStarsSettings` 序列化，含非敏感偏好）。
pub const META_SETTINGS: &str = "settings";
/// 最近一次同步失败原因（成功时清空）。
pub const META_LAST_SYNC_ERROR: &str = "last_sync_error";
/// 最近一次同步失败时间（毫秒）。
pub const META_LAST_SYNC_FAILED_AT: &str = "last_sync_failed_at";

// ─── 数据模型 ───

/// 星标仓库实体（与表结构一一对应，供命令层/工具层序列化）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitHubStar {
    pub id: String,
    pub node_id: Option<String>,
    /// 去重键：`owner/name`（UNIQUE）
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub html_url: String,
    pub description: Option<String>,
    /// topics JSON 数组字符串
    pub topics: Option<String>,
    pub language: Option<String>,
    pub stargazers_count: i64,
    pub forks_count: i64,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub owner_avatar: Option<String>,
    /// 平台提示 JSON（fork/default_branch/上游归档等跨平台扩展位）
    pub platform_hints: Option<String>,
    pub starred_at: Option<i64>,
    pub pushed_at: Option<i64>,
    pub category: Option<String>,
    pub summary: Option<String>,
    /// tags JSON 数组字符串
    pub tags: Option<String>,
    pub embedding_text: Option<String>,
    /// L1/L2/L3（知识化深度）
    pub knowledge_level: Option<String>,
    /// README 本地留存路径（相对知识库目录，`.mdgo/githubstars/readmes/...`）
    pub readme_path: Option<String>,
    /// README 内容哈希（SHA-256 hex，变更检测）
    pub readme_sha: Option<String>,
    /// pending/ready/failed
    pub status: String,
    /// unstar 软删归档标记（PRD §5：unstar 条目软删归档）
    pub archived: bool,
    pub last_error: Option<String>,
    pub revision: i64,
    pub last_synced_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 检索命中（窄接口：名称 + 摘要 + 分类 + 标签 + 语言 + 状态；PRD §5.2 接口隔离）
#[derive(Debug, Clone, serde::Serialize)]
pub struct GitHubStarSearchHit {
    pub id: String,
    pub full_name: String,
    pub html_url: String,
    pub description: Option<String>,
    pub summary: Option<String>,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub language: Option<String>,
    pub stargazers_count: i64,
    pub status: String,
    pub archived: bool,
}

/// 星标数量统计（UI 统计卡）
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GitHubStarStats {
    pub total: i64,
    pub ready: i64,
    pub pending: i64,
    pub failed: i64,
    pub archived: i64,
}

/// 功能设置（存 `githubstars_meta` KV，**不含 token**——token 只在 keyring）。
///
/// `#[serde(default)]`：旧版本 settings.json 缺字段（或前端只提交部分字段）时
/// 按默认值补齐，不因缺字段整份反序列化失败——此前前端开关「保存后不生效」即由
/// 「camelCase 键 + 缺字段」双重不匹配导致。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GitHubStarsSettings {
    /// 同步完成后自动启动富化 Worker
    pub enrich_on_sync: bool,
    /// 同步模式：full（全量+unstar 检测）/ incremental（游标早停）
    pub sync_mode: String,
    /// 单轮富化认领批大小
    pub enrich_batch_size: usize,
    /// README 抓取响应上限（字节，2MB 防护，PRD §9-3）
    pub readme_max_bytes: usize,
    /// 抓取/请求超时（秒）
    pub fetch_timeout_secs: u64,
    /// 知识化 L1 元数据摘要（同步即达；恒开，保留字段供 UI 展示）
    pub level_l1: bool,
    /// 知识化 L2 README（富化抓取 README + 摘要 + 向量）
    pub level_l2: bool,
    /// 知识化 L3 深度文档（README 全文分块入库；docs/CHANGELOG 后续扩展）
    pub level_l3: bool,
}

impl Default for GitHubStarsSettings {
    fn default() -> Self {
        Self {
            enrich_on_sync: true,
            sync_mode: "full".to_string(),
            enrich_batch_size: 32,
            readme_max_bytes: 2 * 1024 * 1024,
            fetch_timeout_secs: 10,
            level_l1: true,
            level_l2: true,
            level_l3: false,
        }
    }
}

/// GitHubStarStore：单连接（WAL），命令层以 `Arc<Mutex<GitHubStarStore>>` 共享
/// （与 BookmarkStore 同库不同表：`{dir}/.mdgo/mdgo.db`）。
pub struct GitHubStarStore {
    conn: Connection,
    dir_path: String,
}

impl GitHubStarStore {
    /// 打开知识库级数据库（`{dir}/.mdgo/mdgo.db`），初始化 github_stars 表。
    pub fn open_for_dir(dir_path: &str, db_path: impl Into<std::path::PathBuf>) -> Result<Self, String> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建星标数据目录失败: {}", e))?;
        }
        let conn = Connection::open(&db_path).map_err(|e| format!("打开星标数据库失败: {}", e))?;
        crate::core::db::pool::apply_pragmas(&conn)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn,
            dir_path: dir_path.to_string(),
        })
    }

    /// 幂等建表（PRD §8.1：`github_stars` 字段 + 索引 status/category/language/starred_at/archived；
    /// 另建 `githubstars_meta` KV 表存同步游标/设置）。
    fn init_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS github_stars (
                id               TEXT PRIMARY KEY,
                node_id          TEXT,
                full_name        TEXT NOT NULL UNIQUE,
                owner            TEXT NOT NULL,
                name             TEXT NOT NULL,
                html_url         TEXT NOT NULL,
                description      TEXT,
                topics           TEXT,
                language         TEXT,
                stargazers_count INTEGER NOT NULL DEFAULT 0,
                forks_count      INTEGER NOT NULL DEFAULT 0,
                license          TEXT,
                homepage         TEXT,
                owner_avatar     TEXT,
                platform_hints   TEXT,
                starred_at       INTEGER,
                pushed_at        INTEGER,
                category         TEXT,
                summary          TEXT,
                tags             TEXT,
                embedding_text   TEXT,
                knowledge_level  TEXT,
                readme_path      TEXT,
                readme_sha       TEXT,
                status           TEXT NOT NULL DEFAULT 'pending',
                archived         INTEGER NOT NULL DEFAULT 0,
                last_error       TEXT,
                revision         INTEGER NOT NULL DEFAULT 1,
                last_synced_at   INTEGER,
                created_at       INTEGER NOT NULL,
                updated_at       INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_github_stars_status ON github_stars(status);
            CREATE INDEX IF NOT EXISTS idx_github_stars_category ON github_stars(category);
            CREATE INDEX IF NOT EXISTS idx_github_stars_language ON github_stars(language);
            CREATE INDEX IF NOT EXISTS idx_github_stars_starred_at ON github_stars(starred_at);
            CREATE INDEX IF NOT EXISTS idx_github_stars_archived ON github_stars(archived);
            CREATE TABLE IF NOT EXISTS githubstars_meta (
                key   TEXT PRIMARY KEY,
                value TEXT
            );
            ",
        )
        .map_err(|e| format!("初始化星标数据表失败: {}", e))
    }

    /// 当前实例绑定的知识库目录
    pub fn dir_path(&self) -> &str {
        &self.dir_path
    }

    /// SELECT 列清单（与 `row_to_star` 的列序一致）
    const COLS: &'static str = "id,node_id,full_name,owner,name,html_url,description,topics,language,\
        stargazers_count,forks_count,license,homepage,owner_avatar,platform_hints,starred_at,pushed_at,\
        category,summary,tags,embedding_text,knowledge_level,readme_path,readme_sha,status,archived,\
        last_error,revision,last_synced_at,created_at,updated_at";

    /// 行 → GitHubStar
    fn row_to_star(row: &rusqlite::Row<'_>) -> rusqlite::Result<GitHubStar> {
        Ok(GitHubStar {
            id: row.get(0)?,
            node_id: row.get(1)?,
            full_name: row.get(2)?,
            owner: row.get(3)?,
            name: row.get(4)?,
            html_url: row.get(5)?,
            description: row.get(6)?,
            topics: row.get(7)?,
            language: row.get(8)?,
            stargazers_count: row.get(9)?,
            forks_count: row.get(10)?,
            license: row.get(11)?,
            homepage: row.get(12)?,
            owner_avatar: row.get(13)?,
            platform_hints: row.get(14)?,
            starred_at: row.get(15)?,
            pushed_at: row.get(16)?,
            category: row.get(17)?,
            summary: row.get(18)?,
            tags: row.get(19)?,
            embedding_text: row.get(20)?,
            knowledge_level: row.get(21)?,
            readme_path: row.get(22)?,
            readme_sha: row.get(23)?,
            status: row.get(24)?,
            archived: row.get::<_, i64>(25)? != 0,
            last_error: row.get(26)?,
            revision: row.get(27)?,
            last_synced_at: row.get(28)?,
            created_at: row.get(29)?,
            updated_at: row.get(30)?,
        })
    }

    /// 当前毫秒时间戳
    pub fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// 生成新 id（gs_<毫秒>_<随机后缀>）
    pub fn new_id() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("gs_{}_{}", Self::now_ms(), nanos % 1_000_000)
    }

    // ─── 基础 CRUD ───

    /// 插入单条（重复主键/重复 full_name 返回 Err）
    pub fn insert(&self, s: &GitHubStar) -> Result<(), String> {
        self.conn
            .execute(
                &format!(
                    "INSERT INTO github_stars ({COLS}) VALUES \
                     (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31)",
                    COLS = Self::COLS
                ),
                params![
                    s.id, s.node_id, s.full_name, s.owner, s.name, s.html_url, s.description,
                    s.topics, s.language, s.stargazers_count, s.forks_count, s.license, s.homepage,
                    s.owner_avatar, s.platform_hints, s.starred_at, s.pushed_at, s.category, s.summary,
                    s.tags, s.embedding_text, s.knowledge_level, s.readme_path, s.readme_sha, s.status,
                    i64::from(s.archived), s.last_error, s.revision, s.last_synced_at, s.created_at, s.updated_at
                ],
            )
            .map_err(|e| format!("插入星标仓库失败: {}", e))?;
        Ok(())
    }

    /// 按 id 查询
    pub fn get(&self, id: &str) -> Result<Option<GitHubStar>, String> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {COLS} FROM github_stars WHERE id=?1", COLS = Self::COLS))
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], Self::row_to_star)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    /// 按 full_name 查询（幂等去重键 `owner/name`）
    pub fn get_by_full_name(&self, full_name: &str) -> Result<Option<GitHubStar>, String> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT {COLS} FROM github_stars WHERE full_name=?1 LIMIT 1",
                COLS = Self::COLS
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([full_name], Self::row_to_star)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    /// 认领一批待富化条目（`status='pending'`，按入库时间序；单 Worker 串行 tick）。
    pub fn claim_pending(&self, limit: usize) -> Result<Vec<GitHubStar>, String> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT {COLS} FROM github_stars WHERE status=?1 ORDER BY created_at LIMIT ?2",
                COLS = Self::COLS
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![STATUS_PENDING, limit as i64], Self::row_to_star)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// LLM 总结成功：写入 summary/category/tags（tags 为 JSON 数组字符串）。
    pub fn update_summary(
        &self,
        id: &str,
        summary: Option<String>,
        category: Option<String>,
        tags: Option<String>,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET summary=?2, category=?3, tags=?4, updated_at=?5 WHERE id=?1",
                params![id, summary, category, tags, Self::now_ms()],
            )
            .map_err(|e| format!("保存摘要失败: {}", e))?;
        Ok(())
    }

    /// embedding 推理前：写入实际送入模型的 embedding_text（与向量库内容保持一致）。
    pub fn update_embedding_text(&self, id: &str, text: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET embedding_text=?2, updated_at=?3 WHERE id=?1",
                params![id, text, Self::now_ms()],
            )
            .map_err(|e| format!("保存 embedding 文本失败: {}", e))?;
        Ok(())
    }

    /// README 抓取成功：记录本地留存路径（相对知识库目录）与内容哈希（变更检测）。
    pub fn set_readme(&self, id: &str, readme_path: &str, readme_sha: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET readme_path=?2, readme_sha=?3, updated_at=?4 WHERE id=?1",
                params![id, readme_path, readme_sha, Self::now_ms()],
            )
            .map_err(|e| format!("保存 README 信息失败: {}", e))?;
        Ok(())
    }

    /// 富化完成：status → ready，`knowledge_level='L2'`（README 级知识化），清空错误。
    pub fn mark_ready(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET status=?2, knowledge_level=?3, last_error=NULL, updated_at=?4 WHERE id=?1",
                params![id, STATUS_READY, KNOWLEDGE_LEVEL_L2, Self::now_ms()],
            )
            .map_err(|e| format!("更新星标状态失败: {}", e))?;
        Ok(())
    }

    /// 深度知识化完成（L3）：status → ready，`knowledge_level='L3'`。
    /// 用于 README 全文分块入库后标记（L3 目前不改变 summary/向量实体，只提升等级）。
    pub fn mark_deep_done(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET status=?2, knowledge_level=?3, last_error=NULL, updated_at=?4 WHERE id=?1",
                params![id, STATUS_READY, KNOWLEDGE_LEVEL_L3, Self::now_ms()],
            )
            .map_err(|e| format!("更新深度知识化状态失败: {}", e))?;
        Ok(())
    }

    /// 单条重置为 pending（供「重新分析 / 定向富化」按 id 重新入队）。
    pub fn reset_pending(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET status=?2, last_error=NULL, updated_at=?3 WHERE id=?1",
                params![id, STATUS_PENDING, Self::now_ms()],
            )
            .map_err(|e| format!("重置星标状态失败: {}", e))?;
        Ok(())
    }

    /// 手动编辑分类 / 标签（`None` = 不修改；`Some` = 覆盖值）。
    /// tags 以 JSON 数组字符串落库，与 AI 富化产物同格式。
    pub fn update_meta(
        &self,
        id: &str,
        category: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<(), String> {
        let tags_json = match tags {
            Some(list) => Some(
                serde_json::to_string(list).map_err(|e| format!("序列化标签失败: {}", e))?,
            ),
            None => None,
        };
        self.conn
            .execute(
                "UPDATE github_stars SET category=COALESCE(?2, category), \
                 tags=COALESCE(?3, tags), updated_at=?4 WHERE id=?1",
                params![id, category, tags_json, Self::now_ms()],
            )
            .map_err(|e| format!("保存分类/标签失败: {}", e))?;
        Ok(())
    }

    /// 富化失败（终态）：status → failed，错误写入 last_error 供 UI 定位失败步骤。
    pub fn mark_failed(&self, id: &str, error: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE github_stars SET status=?2, last_error=?3, updated_at=?4 WHERE id=?1",
                params![id, STATUS_FAILED, error, Self::now_ms()],
            )
            .map_err(|e| format!("更新星标状态失败: {}", e))?;
        Ok(())
    }

    // ─── 列表 / 统计 ───

    /// 列表（可选过滤 + 排序 + 分页；`archived=None` 不过滤归档，Some(true/false) 精确过滤）。
    /// 排序列/方向走白名单（[`resolve_sort_column`] / [`resolve_sort_order`]），非法值回落默认。
    #[allow(clippy::too_many_arguments)]
    pub fn list(
        &self,
        category: Option<&str>,
        language: Option<&str>,
        status: Option<&str>,
        archived: Option<bool>,
        sort: Option<&str>,
        order: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<GitHubStar>, String> {
        let mut sql = format!("SELECT {COLS} FROM github_stars WHERE 1=1", COLS = Self::COLS);
        // 全部使用无名占位符 `?`（rusqlite 顺序绑定）
        let mut vals: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(c) = category {
            if !c.is_empty() {
                sql.push_str(" AND category = ?");
                vals.push(Box::new(c.to_string()));
            }
        }
        if let Some(l) = language {
            if !l.is_empty() {
                sql.push_str(" AND language = ?");
                vals.push(Box::new(l.to_string()));
            }
        }
        if let Some(s) = status {
            if !s.is_empty() {
                sql.push_str(" AND status = ?");
                vals.push(Box::new(s.to_string()));
            }
        }
        if let Some(a) = archived {
            sql.push_str(" AND archived = ?");
            vals.push(Box::new(i64::from(a)));
        }
        // 排序列/方向均为白名单常量（非用户输入拼接），无注入面
        let sort_col = resolve_sort_column(sort);
        let sort_dir = resolve_sort_order(order);
        sql.push_str(&format!(" ORDER BY {} {} LIMIT ? OFFSET ?", sort_col, sort_dir));
        vals.push(Box::new(limit.min(500) as i64));
        vals.push(Box::new(offset as i64));

        let mut stmt = self
            .conn
            .prepare_cached(&sql)
            .map_err(|e| format!("查询星标列表失败: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter().map(|v| v.as_ref())), Self::row_to_star)
            .map_err(|e| format!("查询星标列表失败: {}", e))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 数量统计（UI 统计卡）
    pub fn stats(&self) -> Result<GitHubStarStats, String> {
        let s = self
            .conn
            .query_row(
                "SELECT
                    COUNT(*) AS total,
                    SUM(CASE WHEN status='ready' THEN 1 ELSE 0 END) AS ready,
                    SUM(CASE WHEN status='pending' THEN 1 ELSE 0 END) AS pending,
                    SUM(CASE WHEN status='failed' THEN 1 ELSE 0 END) AS failed,
                    SUM(CASE WHEN archived=1 THEN 1 ELSE 0 END) AS archived
                 FROM github_stars",
                [],
                |r| {
                    Ok(GitHubStarStats {
                        total: r.get(0).unwrap_or(0),
                        ready: r.get(1).unwrap_or(0),
                        pending: r.get(2).unwrap_or(0),
                        failed: r.get(3).unwrap_or(0),
                        archived: r.get(4).unwrap_or(0),
                    })
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(s)
    }

    // ─── meta KV（同步游标 / 设置） ───

    /// 读 meta 值（不存在返回 None）
    pub fn meta_get(&self, key: &str) -> Result<Option<String>, String> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT value FROM githubstars_meta WHERE key=?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([key], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(v) => Ok(Some(v.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    /// 写 meta 值（upsert）
    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO githubstars_meta (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )
            .map_err(|e| format!("保存星标元数据失败: {}", e))?;
        Ok(())
    }

    /// 读取设置（缺省/损坏一律回退默认值，不阻塞主流程）
    pub fn settings_get(&self) -> GitHubStarsSettings {
        self.meta_get(META_SETTINGS)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// 保存设置（JSON 序列化入 meta；**不含 token**）
    pub fn settings_save(&self, settings: &GitHubStarsSettings) -> Result<(), String> {
        let json = serde_json::to_string(settings).map_err(|e| format!("序列化设置失败: {}", e))?;
        self.meta_set(META_SETTINGS, &json)
    }

    /// 部分更新设置：把 `patch` 合并进当前设置 JSON 后整体保存。
    ///
    /// 前端开关只提交变化的键（如 `{"level_l3": true}`），合并语义保证其余字段不被
    /// 默认值覆盖；未知键忽略（serde 默认行为），旧版遗留键（如 `auto_sync`）也不会
    /// 导致反序列化失败。
    pub fn settings_patch(&self, patch: &serde_json::Value) -> Result<GitHubStarsSettings, String> {
        let mut current = self
            .meta_get(META_SETTINGS)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if let (Some(dst), Some(src)) = (current.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let merged: GitHubStarsSettings = serde_json::from_value(current)
            .map_err(|e| format!("设置字段非法: {}", e))?;
        self.settings_save(&merged)?;
        Ok(merged)
    }

    /// 同步游标：上次同步见到的最大 `starred_at`（毫秒）
    pub fn cursor_starred_at(&self) -> Option<i64> {
        self.meta_get(META_CURSOR_STARRED_AT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
    }

    /// 上次成功同步时间（毫秒）
    #[allow(dead_code)] // 供 UI 同步徽标/测试使用
    pub fn last_synced_at(&self) -> Option<i64> {
        self.meta_get(META_LAST_SYNCED_AT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
    }

    /// 最近一次同步失败原因（空串返回 None）。
    pub fn last_sync_error(&self) -> Option<String> {
        self.meta_get(META_LAST_SYNC_ERROR)
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// 最近一次同步失败时间（毫秒）。
    pub fn last_sync_failed_at(&self) -> Option<i64> {
        self.meta_get(META_LAST_SYNC_FAILED_AT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
    }

    /// 记录最近一次同步失败（截断错误文案，避免过长的网络输出写入 meta）。
    pub fn record_sync_failure(&self, error: &str, at_ms: i64) {
        let msg: String = error.trim().chars().take(500).collect();
        let _ = self.meta_set(META_LAST_SYNC_ERROR, &msg);
        let _ = self.meta_set(META_LAST_SYNC_FAILED_AT, &at_ms.to_string());
    }

    /// 清除最近一次同步失败记录。
    pub fn clear_sync_failure(&self) {
        let _ = self.meta_set(META_LAST_SYNC_ERROR, "");
        let _ = self.meta_set(META_LAST_SYNC_FAILED_AT, "0");
    }
}

/// 排序列白名单（PRD 卡片列表排序）：`sort` ∈ {starred, name, stars, pushed}
/// → 星标时间/名称/星数/最近提交列；非法值回落 `starred_at`（白名单常量拼接，无注入面）。
pub fn resolve_sort_column(sort: Option<&str>) -> &'static str {
    match sort.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("starred") => "starred_at",
        Some("name") => "name",
        Some("stars") => "stargazers_count",
        Some("pushed") => "pushed_at",
        _ => "starred_at",
    }
}

/// 排序方向白名单：`asc` 显式升序，其余（含缺省）一律 desc。
pub fn resolve_sort_order(order: Option<&str>) -> &'static str {
    match order.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("asc") => "ASC",
        _ => "DESC",
    }
}

// ─── 共享 store 缓存（命令层与 Agent 只读工具共用同一实例，避免同库多连接） ───

/// 共享 store 句柄（`Arc<Mutex>`，锁不跨 await）。
pub type SharedStarStore = std::sync::Arc<std::sync::Mutex<GitHubStarStore>>;
/// 共享 store 缓存（key = 规范化知识库目录）。
pub type SharedStarStores =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, SharedStarStore>>>;

/// 进程级 store 缓存单例（惰性初始化）。
pub fn shared_stores() -> &'static SharedStarStores {
    static STORES: std::sync::OnceLock<SharedStarStores> = std::sync::OnceLock::new();
    STORES.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())))
}

/// 正在同步的知识库目录集合（运行时状态，不持久化）。
fn syncing_dirs() -> &'static Mutex<HashSet<String>> {
    static DIRS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    DIRS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 同步活动状态的键（规范化知识库目录）。
pub fn sync_activity_key(dir_path: &str) -> Result<String, String> {
    let canonical = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    Ok(canonical.to_string_lossy().to_string())
}

pub fn set_sync_activity(key: &str, syncing: bool) {
    let mut set = syncing_dirs().lock().unwrap_or_else(|e| e.into_inner());
    if syncing {
        set.insert(key.to_string());
    } else {
        set.remove(key);
    }
}

/// 尝试开始一次同步：若该库已有同步在运行则返回 false（避免并发重复同步）。
pub fn try_begin_sync_activity(key: &str) -> bool {
    let mut set = syncing_dirs().lock().unwrap_or_else(|e| e.into_inner());
    set.insert(key.to_string())
}

pub fn is_sync_activity(key: &str) -> bool {
    syncing_dirs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(key)
}

/// 获取（或惰性创建）某知识库目录的 GitHubStarStore（`{dir}/.mdgo/mdgo.db`）。
/// dir_path 先规范化（防穿越 + 同目录多写法命中同一缓存实例）。
pub fn store_for_dir(dir_path: &str) -> Result<SharedStarStore, String> {
    let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    let key_str = key.to_string_lossy().to_string();
    let mut map = shared_stores().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(store) = map.get(&key_str) {
        return Ok(store.clone());
    }
    let db_path = crate::core::db::global::kb_db_path(&key_str)?;
    let store: SharedStarStore = std::sync::Arc::new(std::sync::Mutex::new(GitHubStarStore::open_for_dir(
        &key_str, db_path,
    )?));
    map.insert(key_str, store.clone());
    Ok(store)
}

/// LIKE 通配符转义（`%`/`_`/`\`），配合 `ESCAPE '\'` 使用，防用户输入放大匹配范围。
pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_temp() -> (tempfile::TempDir, GitHubStarStore) {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = GitHubStarStore::open_for_dir(
            dir.path().to_str().unwrap(),
            dir.path().join("test.db"),
        )
        .expect("打开测试库失败");
        (dir, store)
    }

    fn star(full_name: &str) -> GitHubStar {
        let now = GitHubStarStore::now_ms();
        let (owner, name) = full_name.split_once('/').unwrap();
        GitHubStar {
            id: GitHubStarStore::new_id(),
            node_id: Some("MDEwOlJlcG8x".into()),
            full_name: full_name.into(),
            owner: owner.into(),
            name: name.into(),
            html_url: format!("https://github.com/{}", full_name),
            description: Some("示例仓库".into()),
            topics: Some("[\"rust\",\"tauri\"]".into()),
            language: Some("Rust".into()),
            stargazers_count: 10,
            forks_count: 2,
            license: Some("MIT".into()),
            homepage: None,
            owner_avatar: Some("https://avatars.example/u.png".into()),
            platform_hints: Some("{\"platform\":\"github\"}".into()),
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
            archived: false,
            last_error: None,
            revision: 1,
            last_synced_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    /// DDL：表 + 五个索引 + meta 表都应幂等创建。
    #[test]
    fn ddl_creates_table_indexes_and_meta() {
        let (_dir, store) = open_temp();
        let names: Vec<String> = {
            let mut stmt = store
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type IN ('table','index')")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.filter_map(|r| r.ok()).collect()
        };
        assert!(names.contains(&"github_stars".to_string()), "github_stars 表: {:?}", names);
        assert!(names.contains(&"githubstars_meta".to_string()), "githubstars_meta 表: {:?}", names);
        for idx in [
            "idx_github_stars_status",
            "idx_github_stars_category",
            "idx_github_stars_language",
            "idx_github_stars_starred_at",
            "idx_github_stars_archived",
        ] {
            assert!(names.contains(&idx.to_string()), "缺少索引 {}: {:?}", idx, names);
        }
    }

    #[test]
    fn insert_get_roundtrip_and_full_name_unique() {
        let (_dir, store) = open_temp();
        let s = star("octocat/hello-world");
        store.insert(&s).unwrap();
        let got = store.get(&s.id).unwrap().expect("存在");
        assert_eq!(got.full_name, "octocat/hello-world");
        assert_eq!(got.status, STATUS_PENDING);
        assert_eq!(got.knowledge_level.as_deref(), Some(KNOWLEDGE_LEVEL_L1));
        assert_eq!(got.topics.as_deref(), Some("[\"rust\",\"tauri\"]"));
        // full_name UNIQUE：不同 id、相同 full_name → Err
        let mut dup = star("octocat/hello-world");
        dup.id = "gs_dup".into();
        assert!(store.insert(&dup).is_err(), "full_name 应唯一");
        // get_by_full_name 命中
        assert!(store.get_by_full_name("octocat/hello-world").unwrap().is_some());
        assert!(store.get_by_full_name("nope/nope").unwrap().is_none());
    }

    #[test]
    fn claim_pending_only_claims_pending_and_mark_transitions() {
        let (_dir, store) = open_temp();
        let mut a = star("a/one");
        a.id = "gs_a".into();
        let mut b = star("b/two");
        b.id = "gs_b".into();
        b.status = STATUS_READY.into();
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();

        let jobs = store.claim_pending(10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "gs_a");

        // ready：status → ready + knowledge_level → L2
        store.mark_ready("gs_a").unwrap();
        let got = store.get("gs_a").unwrap().unwrap();
        assert_eq!(got.status, STATUS_READY);
        assert_eq!(got.knowledge_level.as_deref(), Some(KNOWLEDGE_LEVEL_L2));
        // failed 终态带 last_error
        store.mark_failed("gs_b", "README 抓取失败: HTTP 404").unwrap();
        let got = store.get("gs_b").unwrap().unwrap();
        assert_eq!(got.status, STATUS_FAILED);
        assert_eq!(got.last_error.as_deref(), Some("README 抓取失败: HTTP 404"));
    }

    #[test]
    fn list_filters_and_paginates() {
        let (_dir, store) = open_temp();
        let mut a = star("a/one");
        a.id = "gs_a".into();
        a.language = Some("Rust".into());
        a.category = Some("工具软件".into());
        a.starred_at = Some(100);
        let mut b = star("b/two");
        b.id = "gs_b".into();
        b.language = Some("Python".into());
        b.category = Some("计算机与AI".into());
        b.starred_at = Some(200);
        b.archived = true;
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();

        // 默认 starred_at DESC
        let all = store.list(None, None, None, None, None, None, 10, 0).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "gs_b", "starred_at 倒序");
        // language 过滤
        assert_eq!(store.list(None, Some("Rust"), None, None, None, None, 10, 0).unwrap().len(), 1);
        // category 过滤
        assert_eq!(store.list(Some("工具软件"), None, None, None, None, None, 10, 0).unwrap().len(), 1);
        // archived 过滤
        assert_eq!(store.list(None, None, None, Some(false), None, None, 10, 0).unwrap().len(), 1);
        assert_eq!(store.list(None, None, None, Some(true), None, None, 10, 0).unwrap().len(), 1);
        // 分页
        assert_eq!(store.list(None, None, None, None, None, None, 1, 1).unwrap().len(), 1);
        assert_eq!(store.list(None, None, None, None, None, None, 1, 1).unwrap()[0].id, "gs_a");
    }

    /// 排序白名单：sort/starred,name,stars,pushed + order asc/desc；非法值回落默认。
    #[test]
    fn list_sort_whitelist_and_order() {
        let (_dir, store) = open_temp();
        let mut a = star("b/bravo");
        a.id = "gs_a".into();
        a.stargazers_count = 50;
        a.starred_at = Some(100);
        a.pushed_at = Some(300);
        let mut b = star("a/alpha");
        b.id = "gs_b".into();
        b.stargazers_count = 900;
        b.starred_at = Some(200);
        b.pushed_at = Some(100);
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();

        // sort=starred（默认）desc → b(200) 在前
        let v = store.list(None, None, None, None, Some("starred"), None, 10, 0).unwrap();
        assert_eq!(v[0].id, "gs_b");
        // sort=starred asc → a(100) 在前
        let v = store.list(None, None, None, None, Some("starred"), Some("asc"), 10, 0).unwrap();
        assert_eq!(v[0].id, "gs_a");
        // sort=name asc → a/alpha 在前
        let v = store.list(None, None, None, None, Some("name"), Some("asc"), 10, 0).unwrap();
        assert_eq!(v[0].full_name, "a/alpha");
        // sort=stars desc → b(900) 在前
        let v = store.list(None, None, None, None, Some("stars"), Some("desc"), 10, 0).unwrap();
        assert_eq!(v[0].id, "gs_b");
        // sort=pushed desc → a(300) 在前
        let v = store.list(None, None, None, None, Some("pushed"), None, 10, 0).unwrap();
        assert_eq!(v[0].id, "gs_a");
        // 非法 sort/order 回落 starred_at DESC（白名单校验）
        let v = store.list(None, None, None, None, Some("'; DROP TABLE github_stars; --"), Some("sideways"), 10, 0).unwrap();
        assert_eq!(v[0].id, "gs_b", "非法排序回落默认 starred_at DESC");
        // 大小写不敏感
        let v = store.list(None, None, None, None, Some("NAME"), Some("ASC"), 10, 0).unwrap();
        assert_eq!(v[0].full_name, "a/alpha");
    }

    /// 排序白名单映射（纯函数）：非法值一律回落，方向默认 desc。
    #[test]
    fn sort_whitelist_mapping() {
        assert_eq!(resolve_sort_column(Some("starred")), "starred_at");
        assert_eq!(resolve_sort_column(Some("name")), "name");
        assert_eq!(resolve_sort_column(Some("stars")), "stargazers_count");
        assert_eq!(resolve_sort_column(Some("pushed")), "pushed_at");
        assert_eq!(resolve_sort_column(Some("STARS")), "stargazers_count", "大小写不敏感");
        assert_eq!(resolve_sort_column(Some("topics")), "starred_at", "白名单外回落");
        assert_eq!(resolve_sort_column(Some("owner; DROP TABLE")), "starred_at", "注入串回落");
        assert_eq!(resolve_sort_column(None), "starred_at", "缺省回落");
        assert_eq!(resolve_sort_order(Some("asc")), "ASC");
        assert_eq!(resolve_sort_order(Some("ASC")), "ASC");
        assert_eq!(resolve_sort_order(Some("desc")), "DESC");
        assert_eq!(resolve_sort_order(Some("up")), "DESC", "白名单外回落 desc");
        assert_eq!(resolve_sort_order(None), "DESC", "缺省 desc");
    }

    #[test]
    fn meta_and_settings_roundtrip() {
        let (_dir, store) = open_temp();
        assert!(store.meta_get(META_SYNC_ETAG).unwrap().is_none());
        store.meta_set(META_SYNC_ETAG, "W/\"abc\"").unwrap();
        store.meta_set(META_SYNC_ETAG, "W/\"def\"").unwrap();
        assert_eq!(store.meta_get(META_SYNC_ETAG).unwrap().as_deref(), Some("W/\"def\""));

        // 设置缺省
        let s = store.settings_get();
        assert_eq!(s.sync_mode, "full");
        assert!(s.enrich_on_sync);
        // 保存后可读回
        let mut s2 = store.settings_get();
        s2.sync_mode = "incremental".into();
        s2.enrich_batch_size = 8;
        store.settings_save(&s2).unwrap();
        let got = store.settings_get();
        assert_eq!(got.sync_mode, "incremental");
        assert_eq!(got.enrich_batch_size, 8);
        // 游标 / 上次同步时间
        assert!(store.cursor_starred_at().is_none());
        store.meta_set(META_CURSOR_STARRED_AT, "1700000000000").unwrap();
        assert_eq!(store.cursor_starred_at(), Some(1_700_000_000_000));
    }

    #[test]
    fn settings_patch_merges_partial_updates() {
        let (_dir, store) = open_temp();
        // 只提交一个键：其余字段保持默认，不被整体重置
        let merged = store
            .settings_patch(&serde_json::json!({ "level_l3": true }))
            .unwrap();
        assert!(merged.level_l3, "level_l3 应被打开");
        assert!(merged.level_l2, "未提交的 level_l2 应保持默认 true");
        assert_eq!(merged.sync_mode, "full", "未提交的 sync_mode 应保持默认");
        // 再提交一个键：上一次的修改仍在
        let merged = store
            .settings_patch(&serde_json::json!({ "sync_mode": "incremental" }))
            .unwrap();
        assert_eq!(merged.sync_mode, "incremental");
        assert!(merged.level_l3, "先前保存的 level_l3 不应丢失");
    }

    #[test]
    fn update_meta_and_deep_done_roundtrip() {
        let (_dir, store) = open_temp();
        let now = GitHubStarStore::now_ms();
        let star = GitHubStar {
            id: "gs_t1".into(),
            node_id: None,
            full_name: "o/n".into(),
            owner: "o".into(),
            name: "n".into(),
            html_url: "https://github.com/o/n".into(),
            description: None,
            topics: None,
            language: None,
            stargazers_count: 1,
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
            readme_path: Some(".mdgo/githubstars/readmes/o__n.md".into()),
            readme_sha: None,
            status: STATUS_PENDING.into(),
            archived: false,
            last_error: None,
            revision: 1,
            last_synced_at: None,
            created_at: now,
            updated_at: now,
        };
        store.insert(&star).unwrap();
        store
            .update_meta("gs_t1", Some("数据库"), Some(&["sql".into(), "embedded".into()]))
            .unwrap();
        let got = store.get("gs_t1").unwrap().unwrap();
        assert_eq!(got.category.as_deref(), Some("数据库"));
        assert_eq!(got.tags.as_deref(), Some("[\"sql\",\"embedded\"]"));

        // 回归：列表接口（主页刷新走的就是 list）必须同样带回用户标签
        let listed = store
            .list(None, None, None, Some(false), None, None, 10, 0)
            .unwrap();
        let row = listed
            .iter()
            .find(|r| r.id == "gs_t1")
            .expect("list 应包含刚更新的星标");
        assert_eq!(row.category.as_deref(), Some("数据库"));
        assert_eq!(row.tags.as_deref(), Some("[\"sql\",\"embedded\"]"));

        store.mark_deep_done("gs_t1").unwrap();
        let got = store.get("gs_t1").unwrap().unwrap();
        assert_eq!(got.knowledge_level.as_deref(), Some(KNOWLEDGE_LEVEL_L3));
        assert_eq!(got.status, STATUS_READY);
    }

    #[test]
    fn escape_like_escapes_wildcards() {
        assert_eq!(escape_like("100%_x"), "100\\%\\_x");
        assert_eq!(escape_like("a\\b"), "a\\\\b");
    }
}
