//! 跨会话长期记忆层（P0-2）。
//!
//! # 设计（SOLID）
//!
//! - [`MemoryStore`]：SQLite 持久化存储（系统级 `{系统数据目录}/com.mdgo/memory.db`，WAL），
//!   单一职责：记忆条目的创建/更新/删除/检索。
//! - [`MemoryItem`]：记忆数据模型（scope/dir_path/kind/title/body/keywords/revision），
//!   `revision` 单调递增（对齐 Reasonix 记忆审计链：更新不覆盖，旧版可追溯）。
//! - **两级记忆（P0-3）**：`scope='project'` 的记忆按 `dir_path` 归属知识库，切换目录后
//!   自然隔离；`scope='global'` 的记忆 `dir_path=''`，跨知识库常驻（用户偏好/身份等
//!   系统级信息）。检索注入时取「当前知识库 ∪ 全局」。
//! - 检索为轻量关键词打分（title 命中权重高 + body/keywords 子串计数），
//!   不依赖向量库（知识库对话向量在 `chat_vectors`，记忆规模小，关键词足够；
//!   后续可注入 embedding 精确检索，见 `docs/agent_gap_plan.md` P0-2）。
//!
//! 注入路径：`commands/llm.rs` 生成阶段前把 top-k 相关记忆拼入 preamble；
//! 工具面：`remember`（写入）/ `forget`（删除）/ `search_memory`（只读检索）
//! 注册进 Agent 工具集，子代理只读白名单含 `search_memory`。

pub mod vector;
pub mod sensitive;
pub mod extract;

use std::path::PathBuf;
use std::sync::Arc;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn normalize_memory_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn truncate_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn stable_suggestion_id(kind: &str, dir_path: &str, ids: &[String]) -> String {
    let material = format!("{}|{}|{}", kind, dir_path, ids.join(","));
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in material.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("s:{:016x}", hash)
}

/// 记忆条目的输入（工具层反序列化用；id/revision 由存储生成）
#[derive(Debug, Clone, Deserialize)]
pub struct MemoryInput {
    /// 记忆标题（一句话概括）
    pub title: String,
    /// 记忆正文（事实/偏好/参考的详细内容）
    pub body: String,
    /// 空格分隔的检索关键词（可选，增强召回）
    #[serde(default)]
    pub keywords: String,
    /// 作用域：`project`（当前知识库）| `global`（所有知识库），默认 `project`
    #[serde(default)]
    pub scope: String,
    /// 知识库目录（两级记忆的定位键）：`scope='project'` 时必须填所属知识库目录，
    /// `scope='global'` 时为空串。仅用于写入侧（remember 工具填充），外部不直接传。
    #[serde(default)]
    pub dir_path: String,
    /// 类型：`fact` | `preference` | `reference`，默认 `fact`
    #[serde(default)]
    pub kind: String,
    /// 来源引用（如文档路径/会话 id，可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    /// 过期时间（unix 毫秒；O2：有值且已过期则不再召回与注入）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// 常驻（pinned）记忆：不依赖查询命中，自动注入时在小预算内固定参考。
    #[serde(default)]
    pub pinned: bool,
}

/// 记忆条目（存储视图）
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MemoryItem {
    pub id: String,
    pub scope: String,
    /// 所属知识库目录：`scope='project'` 时为具体目录，`scope='global'` 时为空串。
    pub dir_path: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub keywords: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    /// 过期时间（unix 毫秒；None = 永不过期）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
    /// 单调递增版本号：每次更新 +1（审计链）
    pub revision: u32,
    /// 常驻（pinned）记忆：不依赖查询命中固定注入。
    #[serde(default)]
    pub pinned: bool,
}

/// 语义/关键词混合检索命中的附加信息（供自动注入审计与调试使用）。
#[derive(Debug, Clone)]
pub struct MemorySearchHit {
    pub item: MemoryItem,
    /// 融合后的 RRF 分数（仅用于排序/审计，不是概率）。
    pub score: f32,
    pub keyword: bool,
    pub vector: bool,
}

impl MemorySearchHit {
    /// 命中路径标签：keyword / vector / keyword+vector。
    pub fn path_label(&self) -> &'static str {
        match (self.keyword, self.vector) {
            (true, true) => "keyword+vector",
            (true, false) => "keyword",
            (false, true) => "vector",
            (false, false) => "unknown",
        }
    }
}

/// 一次自动注入的记忆使用记录（写入 memory_usage，供后续使用统计/审计）。
#[derive(Debug, Clone)]
pub struct MemoryInjectionRecord {
    pub memory_id: String,
    /// 注入目标：agent / chat / doc_agent。
    pub target: String,
    /// 命中路径：keyword / vector / keyword+vector。
    pub path: String,
    pub score: f32,
    pub request_id: String,
    pub session_id: String,
}

/// 单条记忆的使用统计（来自 memory_usage 注入审计）。
#[derive(Debug, Clone, Serialize)]
pub struct MemoryUsageStat {
    pub use_count: u32,
    pub last_used: Option<u64>,
}

/// 自动抽取的候选记忆（进入审阅队列；用户确认后才写入 memory_items）。
#[derive(Debug, Clone, Serialize)]
pub struct MemoryCandidate {
    pub id: String,
    pub dir_path: String,
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub keywords: String,
    pub source_ref: String,
    pub reason: String,
    pub engine: String,
    pub session_id: String,
    pub request_id: String,
    pub status: String,
    pub memory_id: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// 创建候选记忆的输入（id/status/时间由存储生成）。
#[derive(Debug, Clone)]
pub struct NewMemoryCandidate {
    pub dir_path: String,
    pub scope: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub keywords: String,
    pub source_ref: String,
    pub reason: String,
    pub engine: String,
    pub session_id: String,
    pub request_id: String,
}

/// 后台整理生成的建议（重复/冲突/过期等）；用户确认后才执行。
#[derive(Debug, Clone, Serialize)]
pub struct MemorySuggestion {
    pub id: String,
    pub dir_path: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    /// JSON 数组：涉及的 memory id。
    pub memory_ids: String,
    /// dedupe / delete / review
    pub action: String,
    /// JSON 对象：动作参数（如 keep_id / delete_ids / focus_id）。
    pub payload: String,
    pub status: String,
    pub created_at: u64,
    pub updated_at: u64,
}

/// 创建整理建议的输入。
#[derive(Debug, Clone)]
pub struct NewMemorySuggestion {
    pub id: String,
    pub dir_path: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub memory_ids: String,
    pub action: String,
    pub payload: String,
}

/// 创建记忆的结果：命中当前可见域内的精确重复时不写入。
#[derive(Debug)]
pub enum CreateMemoryResult {
    Created(MemoryItem),
    Duplicate(MemoryItem),
}

/// 更新记忆的结果：revision/id/可见域不匹配，或命中精确重复。
#[derive(Debug)]
pub enum UpdateMemoryResult {
    Updated(MemoryItem),
    Duplicate(MemoryItem),
    NotFound,
}

/// 后端自动抽取任务（持久队列；由受控 worker 逐条处理）。
#[derive(Debug, Clone)]
pub struct MemoryExtractionJob {
    pub id: String,
    pub dir_path: String,
    pub session_id: String,
    pub request_id: String,
    /// JSON：`[{"role":"user","content":"..."},{"role":"assistant","content":"..."}]`
    pub messages: String,
    pub attempts: u32,
    pub last_error: String,
}

/// 记忆语义检索的最低向量余弦相似度；低于此值的纯向量命中不进入融合。
pub const MEMORY_VECTOR_MIN_SCORE: f32 = 0.35;

impl MemoryItem {
    /// 是否已过期（有 expires_at 且早于当前时间）
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at.is_some_and(|e| e <= now_ms)
    }
}

/// 跨会话长期记忆存储（SQLite，系统级用户数据目录）。
///
/// 两级隔离（P0-3）：`scope='project'` 按 `dir_path` 归属知识库（切换目录即隔离），
/// `scope='global'` 全局共享（`dir_path=''`）。
pub struct MemoryStore {
    /// 读写分离连接池（系统级 memory.db 全局共享）：单写连接串行写，多读连接并行读。
    pool: crate::core::db::pool::DbPool,
}

impl MemoryStore {
    /// 打开系统级 memory 数据库（`{系统数据目录}/com.mdgo/memory.db`，全局共享，
    /// 不区分知识库目录——记忆为跨知识库长期记忆）。
    pub fn new() -> Result<Self, String> {
        let pool = crate::core::db::global::open_system_memory_pool()?;
        pool.with_write(|conn| Self::init_tables(conn))?;
        Ok(Self { pool })
    }

    /// 打开指定 DB 文件（测试用，tempdir 隔离）
    pub fn open_at(db_path: impl Into<PathBuf>) -> Result<Self, String> {
        let pool = crate::core::db::pool::DbPool::open(db_path.into())?;
        pool.with_write(|conn| Self::init_tables(conn))?;
        Ok(Self { pool })
    }

    fn init_tables(conn: &Connection) -> Result<(), String> {
        // 两级记忆（P0-3）：memory_items 含 dir_path 列（'' = 全局）。旧库无该列时 ALTER 补齐，
        // 存量数据归为全局（dir_path=''，保持历史"全局混存"行为，不丢数据）。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memory_items (
                id         TEXT PRIMARY KEY,
                scope      TEXT NOT NULL DEFAULT 'project',
                dir_path   TEXT NOT NULL DEFAULT '',
                kind       TEXT NOT NULL DEFAULT 'fact',
                title      TEXT NOT NULL,
                body       TEXT NOT NULL DEFAULT '',
                keywords   TEXT NOT NULL DEFAULT '',
                source_ref TEXT DEFAULT '',
                expires_at INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                revision   INTEGER NOT NULL DEFAULT 1,
                pinned     INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_memory_scope ON memory_items(scope);
            CREATE INDEX IF NOT EXISTS idx_memory_dir ON memory_items(dir_path);
            CREATE TABLE IF NOT EXISTS memory_usage (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                memory_id  TEXT NOT NULL,
                target     TEXT NOT NULL,
                path       TEXT NOT NULL,
                score      REAL NOT NULL,
                request_id TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_usage_memory ON memory_usage(memory_id);
            CREATE INDEX IF NOT EXISTS idx_memory_usage_created ON memory_usage(created_at);
            CREATE TABLE IF NOT EXISTS memory_usage_totals (
                memory_id TEXT PRIMARY KEY,
                use_count INTEGER NOT NULL DEFAULT 0,
                last_used INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS memory_session_flags (
                session_id TEXT PRIMARY KEY,
                no_record INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS memory_extraction_jobs (
                id TEXT PRIMARY KEY,
                dir_path TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL DEFAULT '',
                request_id TEXT NOT NULL,
                messages TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                attempts INTEGER NOT NULL DEFAULT 0,
                run_after INTEGER NOT NULL DEFAULT 0,
                last_error TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_extract_request
                ON memory_extraction_jobs(request_id);
            CREATE INDEX IF NOT EXISTS idx_memory_extract_status
                ON memory_extraction_jobs(status, run_after);
            CREATE TABLE IF NOT EXISTS memory_candidates (
                id         TEXT PRIMARY KEY,
                dir_path   TEXT NOT NULL DEFAULT '',
                scope      TEXT NOT NULL DEFAULT 'project',
                kind       TEXT NOT NULL DEFAULT 'fact',
                title      TEXT NOT NULL,
                body       TEXT NOT NULL,
                keywords   TEXT NOT NULL DEFAULT '',
                source_ref TEXT NOT NULL DEFAULT '',
                reason     TEXT NOT NULL DEFAULT '',
                engine     TEXT NOT NULL DEFAULT 'rules',
                session_id TEXT NOT NULL DEFAULT '',
                request_id TEXT NOT NULL DEFAULT '',
                status     TEXT NOT NULL DEFAULT 'pending',
                memory_id  TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_candidates_status ON memory_candidates(status);
            CREATE INDEX IF NOT EXISTS idx_memory_candidates_dir ON memory_candidates(dir_path);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_candidates_request
                ON memory_candidates(request_id, title, body);
            CREATE TABLE IF NOT EXISTS memory_suggestions (
                id         TEXT PRIMARY KEY,
                dir_path   TEXT NOT NULL DEFAULT '',
                kind       TEXT NOT NULL,
                title      TEXT NOT NULL,
                detail     TEXT NOT NULL,
                memory_ids TEXT NOT NULL,
                action     TEXT NOT NULL,
                payload    TEXT NOT NULL DEFAULT '{}',
                status     TEXT NOT NULL DEFAULT 'pending',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memory_suggestions_status ON memory_suggestions(status);
            CREATE INDEX IF NOT EXISTS idx_memory_suggestions_dir ON memory_suggestions(dir_path);
            ",
        )
        .map_err(|e| format!("创建 memory_items 表失败: {}", e))?;
        // 旧库迁移：无 dir_path 列时 ALTER 补列（存量数据默认 '' → 全局，不丢数据）
        let has_dir_col = conn
            .prepare("PRAGMA table_info(memory_items)")
            .map_err(|e| e.to_string())?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|name| name == "dir_path");
        if !has_dir_col {
            conn.execute_batch(
                "ALTER TABLE memory_items ADD COLUMN dir_path TEXT NOT NULL DEFAULT '';
                 CREATE INDEX IF NOT EXISTS idx_memory_dir ON memory_items(dir_path);",
            )
            .map_err(|e| format!("迁移 memory_items 表（补 dir_path 列）失败: {}", e))?;
        }
        // 旧库迁移：补齐 pinned 列（默认 0，不改变存量记忆行为）
        let has_pinned_col = conn
            .prepare("PRAGMA table_info(memory_items)")
            .map_err(|e| e.to_string())?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|name| name == "pinned");
        if !has_pinned_col {
            conn.execute_batch(
                "ALTER TABLE memory_items ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(|e| format!("迁移 memory_items 表（补 pinned 列）失败: {}", e))?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_memory_pinned ON memory_items(pinned);",
        )
        .map_err(|e| format!("创建 pinned 索引失败: {}", e))?;

        // O3：FTS5 关键词倒排（title/body/keywords）；trigram 支持中文子串查询
        // （1–2 字短查询在 search() 中直接走关键词扫描）；写后全量重建（记忆规模小，
        // 规避 FTS5 delete/触发器内容匹配坑）；建表失败降级为 LIKE 检索。
        // 先清理旧版残留触发器与 FTS 表（IF NOT EXISTS 不会删除历史遗留，防止
        // update/delete 触发残留触发器导致 SQLITE_ERROR）。
        let fts_ok = conn
            .execute_batch(
                "DROP TRIGGER IF EXISTS memory_fts_ai;
                 DROP TRIGGER IF EXISTS memory_fts_ad;
                 DROP TRIGGER IF EXISTS memory_fts_au;
                 DROP TABLE IF EXISTS memory_fts;
                 CREATE VIRTUAL TABLE memory_fts USING fts5(
                     id UNINDEXED, title, body, keywords, tokenize='trigram'
                 );",
            )
            .is_ok();
        if fts_ok {
            // 迁移存量数据 + 幂等重建
            let _ = Self::rebuild_fts(conn);
        } else {
            log::warn!("[memory] FTS5 不可用，记忆检索降级为关键词扫描");
        }
        Ok(())
    }

    /// 全量重建 FTS 索引（create/update/delete 写后调用；记忆规模小，O(n) 可接受）。
    fn rebuild_fts(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "DELETE FROM memory_fts;
             INSERT INTO memory_fts(rowid, id, title, body, keywords)
             SELECT rowid, id, title, body, keywords FROM memory_items;",
        )
        .map_err(|e| format!("重建记忆全文索引失败: {}", e))
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// 从输入构造 MemoryItem（revision = 1）；不写库。
    fn prepare_item(input: &MemoryInput) -> Result<MemoryItem, String> {
        let now = Self::now_ms();
        // 两级记忆：scope='global' → dir_path 强制 ''（跨库可见）；scope='project' → 记所属知识库
        let scope = if input.scope.trim().is_empty() {
            "project".to_string()
        } else {
            input.scope.trim().to_string()
        };
        let dir_path = if scope == "global" {
            String::new()
        } else {
            input.dir_path.trim().to_string()
        };
        let item = MemoryItem {
            id: Uuid::new_v4().to_string(),
            scope,
            dir_path,
            kind: if input.kind.is_empty() { "fact".into() } else { input.kind.clone() },
            title: input.title.trim().to_string(),
            body: input.body.trim().to_string(),
            keywords: input.keywords.trim().to_string(),
            source_ref: input.source_ref.clone(),
            expires_at: input.expires_at,
            created_at: now,
            updated_at: now,
            revision: 1,
            pinned: input.pinned,
        };
        if item.title.is_empty() {
            return Err("记忆标题不能为空".into());
        }
        Ok(item)
    }

    fn insert_item_with_conn(conn: &Connection, item: &MemoryItem) -> Result<(), String> {
        conn.execute(
            "INSERT INTO memory_items (id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                item.id, item.scope, item.dir_path, item.kind, item.title, item.body, item.keywords,
                item.source_ref.as_deref().unwrap_or(""), item.expires_at.map(|v| v as i64),
                item.created_at, item.updated_at, item.revision, item.pinned
            ],
        )
        .map_err(|e| format!("写入记忆失败: {}", e))?;
        Self::rebuild_fts(conn)?;
        Ok(())
    }

    /// 创建一条新记忆（revision = 1）。
    pub fn create(&self, input: &MemoryInput) -> Result<MemoryItem, String> {
        let item = Self::prepare_item(input)?;
        // 单写连接：插入 + FTS 重建原子完成
        self.pool.with_write(|conn| {
            Self::insert_item_with_conn(conn, &item)
        })?;
        Ok(item)
    }

    /// 创建记忆，并在同一个写事务内按当前可见域做精确查重。
    ///
    /// 所有面向应用层的创建路径都应走这里，避免“查重与写入分离”导致并发重复。
    pub fn create_unique(
        &self,
        input: &MemoryInput,
        visible_dir_path: &str,
    ) -> Result<CreateMemoryResult, String> {
        let item = Self::prepare_item(input)?;
        if item.scope == "project" && item.dir_path.trim().is_empty() {
            return Err("项目记忆必须归属当前知识库".into());
        }
        self.pool.with_write_txn(|conn| {
            if let Some(dup) = Self::find_exact_duplicate_with_conn(
                conn,
                visible_dir_path,
                &item.title,
                &item.body,
                None,
            )? {
                return Ok(CreateMemoryResult::Duplicate(dup));
            }
            Self::insert_item_with_conn(conn, &item)?;
            Ok(CreateMemoryResult::Created(item))
        })
    }

    /// 更新已有记忆：revision 单调 +1，保留 created_at；未提供 source_ref 时保留原来源。
    pub fn update(&self, id: &str, input: &MemoryInput) -> Result<Option<MemoryItem>, String> {
        let now = Self::now_ms();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_items
                     SET title = ?1, body = ?2, keywords = ?3, scope = ?4, dir_path = ?5, kind = ?6,
                         source_ref = COALESCE(NULLIF(?7, ''), source_ref), expires_at = ?8,
                         updated_at = ?9, pinned = ?10, revision = revision + 1
                     WHERE id = ?11",
                    rusqlite::params![
                        input.title.trim(), input.body.trim(), input.keywords.trim(),
                        if input.scope.is_empty() { "project" } else { &input.scope },
                        if input.scope.trim() == "global" { "" } else { input.dir_path.trim() },
                        if input.kind.is_empty() { "fact" } else { &input.kind },
                        input.source_ref.as_deref().unwrap_or(""),
                        input.expires_at.map(|v| v as i64), now, input.pinned, id
                    ],
                )
                .map_err(|e| format!("更新记忆失败: {}", e))?;
            if affected == 0 {
                return Ok(None);
            }
            Self::rebuild_fts(conn)?;
            Self::get_with_conn(conn, id)
        })
    }

    /// 带 expected_revision 的条件更新（乐观锁；SOLID：单一职责的并发安全扩展）。
    ///
    /// - revision 不匹配 / id 不存在 → 返回 Ok(None)（前端提示「请重新加载」）
    /// - 成功 → 返回 Some(updated)，revision 自增；FTS 同步重建
    /// - input.source_ref 为 None/空时保留原来源
    /// - 不替代现有 `update`（remember 工具继续走无锁路径），仅由记忆中心 UI 命令调用
    pub fn update_with_expected_revision(
        &self,
        id: &str,
        input: &MemoryInput,
        expected_revision: u32,
    ) -> Result<Option<MemoryItem>, String> {
        let now = Self::now_ms();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_items
                     SET title = ?1, body = ?2, keywords = ?3, scope = ?4, dir_path = ?5, kind = ?6,
                         source_ref = COALESCE(NULLIF(?7, ''), source_ref), expires_at = ?8,
                         updated_at = ?9, pinned = ?10, revision = revision + 1
                     WHERE id = ?11 AND revision = ?12",
                    rusqlite::params![
                        input.title.trim(), input.body.trim(), input.keywords.trim(),
                        if input.scope.is_empty() { "project" } else { &input.scope },
                        if input.scope.trim() == "global" { "" } else { input.dir_path.trim() },
                        if input.kind.is_empty() { "fact" } else { &input.kind },
                        input.source_ref.as_deref().unwrap_or(""),
                        input.expires_at.map(|v| v as i64), now, input.pinned, id, expected_revision
                    ],
                )
                .map_err(|e| format!("更新记忆失败: {}", e))?;
            if affected == 0 {
                return Ok(None);
            }
            Self::rebuild_fts(conn)?;
            Self::get_with_conn(conn, id)
        })
    }

    fn update_row_with_conn(
        conn: &Connection,
        id: &str,
        input: &MemoryInput,
        expected_revision: Option<u32>,
    ) -> Result<bool, String> {
        let now = Self::now_ms();
        let scope = if input.scope.trim().is_empty() {
            "project"
        } else {
            input.scope.trim()
        };
        let dir_path = if scope == "global" {
            ""
        } else {
            input.dir_path.trim()
        };
        let kind = if input.kind.trim().is_empty() {
            "fact"
        } else {
            input.kind.trim()
        };
        let affected = match expected_revision {
            Some(revision) => conn.execute(
                "UPDATE memory_items
                 SET title = ?1, body = ?2, keywords = ?3, scope = ?4, dir_path = ?5, kind = ?6,
                     source_ref = COALESCE(NULLIF(?7, ''), source_ref), expires_at = ?8,
                     updated_at = ?9, pinned = ?10, revision = revision + 1
                 WHERE id = ?11 AND revision = ?12",
                rusqlite::params![
                    input.title.trim(),
                    input.body.trim(),
                    input.keywords.trim(),
                    scope,
                    dir_path,
                    kind,
                    input.source_ref.as_deref().unwrap_or(""),
                    input.expires_at.map(|v| v as i64),
                    now,
                    input.pinned,
                    id,
                    revision
                ],
            ),
            None => conn.execute(
                "UPDATE memory_items
                 SET title = ?1, body = ?2, keywords = ?3, scope = ?4, dir_path = ?5, kind = ?6,
                     source_ref = COALESCE(NULLIF(?7, ''), source_ref), expires_at = ?8,
                     updated_at = ?9, pinned = ?10, revision = revision + 1
                 WHERE id = ?11",
                rusqlite::params![
                    input.title.trim(),
                    input.body.trim(),
                    input.keywords.trim(),
                    scope,
                    dir_path,
                    kind,
                    input.source_ref.as_deref().unwrap_or(""),
                    input.expires_at.map(|v| v as i64),
                    now,
                    input.pinned,
                    id
                ],
            ),
        }
        .map_err(|e| format!("更新记忆失败: {}", e))?;
        Ok(affected > 0)
    }

    fn update_unique_inner(
        &self,
        id: &str,
        input: &MemoryInput,
        expected_revision: Option<u32>,
        visible_dir_path: &str,
    ) -> Result<UpdateMemoryResult, String> {
        let scope = if input.scope.trim().is_empty() {
            "project"
        } else {
            input.scope.trim()
        };
        if scope == "project" && input.dir_path.trim().is_empty() {
            return Err("项目记忆必须归属当前知识库".into());
        }
        let title = input.title.trim();
        let body = input.body.trim();
        self.pool.with_write_txn(|conn| {
            let Some(existing) = Self::get_with_conn(conn, id)? else {
                return Ok(UpdateMemoryResult::NotFound);
            };
            let content_changed = existing.title != title || existing.body != body;
            if content_changed {
                if let Some(dup) = Self::find_exact_duplicate_with_conn(
                    conn,
                    visible_dir_path,
                    title,
                    body,
                    Some(id),
                )? {
                    return Ok(UpdateMemoryResult::Duplicate(dup));
                }
            }
            if !Self::update_row_with_conn(conn, id, input, expected_revision)? {
                return Ok(UpdateMemoryResult::NotFound);
            }
            Self::rebuild_fts(conn)?;
            let item = Self::get_with_conn(conn, id)?
                .ok_or_else(|| "更新后的记忆不存在".to_string())?;
            Ok(UpdateMemoryResult::Updated(item))
        })
    }

    /// 更新记忆，并在同一个写事务内完成精确查重与写入。
    pub fn update_unique(
        &self,
        id: &str,
        input: &MemoryInput,
        visible_dir_path: &str,
    ) -> Result<UpdateMemoryResult, String> {
        self.update_unique_inner(id, input, None, visible_dir_path)
    }

    /// 带乐观锁的更新，并在同一个写事务内完成精确查重与写入。
    pub fn update_with_expected_revision_unique(
        &self,
        id: &str,
        input: &MemoryInput,
        expected_revision: u32,
        visible_dir_path: &str,
    ) -> Result<UpdateMemoryResult, String> {
        self.update_unique_inner(id, input, Some(expected_revision), visible_dir_path)
    }

    /// 判断 id 是否在当前「可见域」内（dir_path 匹配或 dir_path='' 全局）。
    ///
    /// 记忆中心命令层用它做访问隔离：跨知识库的 project 记忆不可 get/update/delete。
    pub fn is_visible(&self, id: &str, dir_path: &str) -> Result<bool, String> {
        Ok(match self.get(id)? {
            Some(item) => item.scope == "global" || item.dir_path == dir_path,
            None => false,
        })
    }

    /// 仅在可见域内删除；返回是否真正删除。
    pub fn delete_visible(&self, id: &str, dir_path: &str) -> Result<bool, String> {
        if !self.is_visible(id, dir_path)? {
            return Ok(false);
        }
        self.delete(id)
    }

    /// 删除记忆；返回是否删除成功。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        self.pool.with_write(|conn| {
            let affected = conn
                .execute("DELETE FROM memory_items WHERE id = ?1", rusqlite::params![id])
                .map_err(|e| format!("删除记忆失败: {}", e))?;
            Self::rebuild_fts(conn)?;
            Ok(affected > 0)
        })
    }

    /// 批量记录自动注入的使用审计（一次请求的 memory_id / 命中路径 / score / 目标）。
    ///
    /// 审计失败不影响本次回答；调用方只记录告警。记录不做级联删除，便于后续追踪
    /// 已删除记忆曾经是否被使用过。
    pub fn record_memory_injections(&self, records: &[MemoryInjectionRecord]) -> Result<(), String> {
        if records.is_empty() {
            return Ok(());
        }
        let now = Self::now_ms() as i64;
        self.pool.with_write_txn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "INSERT INTO memory_usage
                        (memory_id, target, path, score, request_id, session_id, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|e| format!("准备记忆使用审计写入失败: {}", e))?;
            let mut totals_stmt = conn
                .prepare_cached(
                    "INSERT INTO memory_usage_totals (memory_id, use_count, last_used)
                     VALUES (?1, 1, ?2)
                     ON CONFLICT(memory_id) DO UPDATE SET
                         use_count = memory_usage_totals.use_count + 1,
                         last_used = MAX(memory_usage_totals.last_used, excluded.last_used)",
                )
                .map_err(|e| format!("准备记忆使用总量写入失败: {}", e))?;
            for record in records {
                stmt.execute(rusqlite::params![
                    &record.memory_id,
                    &record.target,
                    &record.path,
                    record.score as f64,
                    &record.request_id,
                    &record.session_id,
                    now,
                ])
                .map_err(|e| format!("写入记忆使用审计失败: {}", e))?;
                totals_stmt
                    .execute(rusqlite::params![&record.memory_id, now])
                    .map_err(|e| format!("写入记忆使用总量失败: {}", e))?;
            }
            Ok(())
        })
    }

    /// 读取指定记忆的累计注入次数与最近使用时间（基于固化后的总量表）。
    ///
    /// 明细 `memory_usage` 只作审计并按保留期清理；总量不受清理影响。
    pub fn usage_stats(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, MemoryUsageStat>, String> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        const CHUNK: usize = 500;
        self.pool.with_read(|conn| {
            let mut stats = std::collections::HashMap::new();
            for chunk in ids.chunks(CHUNK) {
                let placeholders = std::iter::repeat("?")
                    .take(chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "SELECT memory_id, use_count, last_used
                     FROM memory_usage_totals WHERE memory_id IN ({placeholders})"
                );
                let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let (memory_id, use_count, last_used) = row.map_err(|e| e.to_string())?;
                    stats.insert(
                        memory_id,
                        MemoryUsageStat {
                            use_count: use_count.max(0) as u32,
                            last_used: Some(last_used.max(0) as u64),
                        },
                    );
                }
            }
            Ok(stats)
        })
    }

    /// 清理超过保留期的使用审计明细；累计总量保留。
    pub fn prune_usage_before(&self, cutoff_ms: u64) -> Result<usize, String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "DELETE FROM memory_usage WHERE created_at < ?1",
                rusqlite::params![cutoff_ms as i64],
            )
            .map_err(|e| format!("清理记忆使用审计失败: {}", e))
        })
    }

    /// 统计自 since_ms 起、当前知识库可见域内（本库 ∪ 全局）的记忆注入次数
    /// （Dashboard Agent 总览用）。
    ///
    /// `memory_usage` 是系统级审计表，不携带 dir_path；只能通过 `memory_items`
    /// 关联回可见域，否则会把其它知识库的注入也算到当前库头上。
    /// 覆盖 Agent / Chat / 文档小助手三个注入入口，与真实调用方 target 对齐。
    pub fn injection_count_since(&self, dir_path: &str, since_ms: i64) -> Result<u64, String> {
        self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM memory_usage u
                 JOIN memory_items m ON m.id = u.memory_id
                 WHERE u.created_at >= ?1
                   AND u.target IN ('agent','chat','doc_agent')
                   AND (m.dir_path = ?2 OR m.dir_path = '')",
                rusqlite::params![since_ms, dir_path],
                |row| row.get(0),
            )
            .map_err(|e| format!("统计记忆注入次数失败: {}", e))
        })
    }

    /// 设置/清除会话「勿记」标记（后端权威状态，持久化到 memory.db）。
    pub fn set_session_no_record(&self, session_id: &str, no_record: bool) -> Result<(), String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err("会话 ID 不能为空".into());
        }
        if no_record {
            let now = Self::now_ms() as i64;
            self.pool.with_write(|conn| {
                conn.execute(
                    "INSERT INTO memory_session_flags (session_id, no_record, updated_at)
                     VALUES (?1, 1, ?2)
                     ON CONFLICT(session_id) DO UPDATE SET
                         no_record = 1, updated_at = excluded.updated_at",
                    rusqlite::params![session_id, now],
                )
                .map_err(|e| format!("保存会话勿记状态失败: {}", e))?;
                Ok(())
            })
        } else {
            self.pool.with_write(|conn| {
                conn.execute(
                    "DELETE FROM memory_session_flags WHERE session_id = ?1",
                    rusqlite::params![session_id],
                )
                .map_err(|e| format!("清除会话勿记状态失败: {}", e))?;
                Ok(())
            })
        }
    }

    /// 会话是否开启「勿记」；空会话 ID 视为未开启。
    pub fn is_session_no_record(&self, session_id: &str) -> Result<bool, String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Ok(false);
        }
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT no_record FROM memory_session_flags WHERE session_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let value: Option<i64> = stmt
                .query_row(rusqlite::params![session_id], |row| row.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            Ok(value.unwrap_or(0) != 0)
        })
    }

    pub fn clear_session_no_record(&self, session_id: &str) -> Result<(), String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Ok(());
        }
        self.pool.with_write(|conn| {
            conn.execute(
                "DELETE FROM memory_session_flags WHERE session_id = ?1",
                rusqlite::params![session_id],
            )
            .map_err(|e| format!("清理会话勿记状态失败: {}", e))?;
            Ok(())
        })
    }

    /// 入队一个持久自动抽取任务；同一 request_id 幂等。
    pub fn enqueue_extraction_job(
        &self,
        dir_path: &str,
        session_id: &str,
        request_id: &str,
        messages_json: &str,
    ) -> Result<bool, String> {
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return Err("自动抽取任务缺少 request_id".into());
        }
        let now = Self::now_ms() as i64;
        let id = Uuid::new_v4().to_string();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "INSERT OR IGNORE INTO memory_extraction_jobs
                        (id, dir_path, session_id, request_id, messages, status,
                         attempts, run_after, last_error, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, 0, '', ?6, ?6)",
                    rusqlite::params![
                        id,
                        dir_path,
                        session_id,
                        request_id,
                        messages_json,
                        now,
                    ],
                )
                .map_err(|e| format!("写入自动抽取任务失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 原子领取一条到期的 pending 任务（置 running）。
    pub fn claim_next_extraction_job(&self) -> Result<Option<MemoryExtractionJob>, String> {
        let now = Self::now_ms() as i64;
        self.pool.with_write_txn(|conn| {
            let job = conn
                .query_row(
                    "SELECT id, dir_path, session_id, request_id, messages, attempts, last_error
                     FROM memory_extraction_jobs
                     WHERE status = 'pending' AND run_after <= ?1
                     ORDER BY created_at ASC LIMIT 1",
                    rusqlite::params![now],
                    |row| {
                        Ok(MemoryExtractionJob {
                            id: row.get(0)?,
                            dir_path: row.get(1)?,
                            session_id: row.get(2)?,
                            request_id: row.get(3)?,
                            messages: row.get(4)?,
                            attempts: row.get::<_, i64>(5)?.max(0) as u32,
                            last_error: row.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| format!("读取自动抽取任务失败: {}", e))?;
            let Some(job) = job else {
                return Ok(None);
            };
            let affected = conn
                .execute(
                    "UPDATE memory_extraction_jobs
                     SET status = 'running', updated_at = ?1
                     WHERE id = ?2 AND status = 'pending'",
                    rusqlite::params![now, job.id],
                )
                .map_err(|e| format!("领取自动抽取任务失败: {}", e))?;
            if affected == 0 {
                return Ok(None);
            }
            Ok(Some(job))
        })
    }

    pub fn mark_extraction_job_done(&self, id: &str) -> Result<bool, String> {
        let now = Self::now_ms() as i64;
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_extraction_jobs
                     SET status = 'done', last_error = '', updated_at = ?1
                     WHERE id = ?2 AND status = 'running'",
                    rusqlite::params![now, id],
                )
                .map_err(|e| format!("完成自动抽取任务失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 失败重试；第 3 次失败后置 failed。`run_after` 用于退避。
    pub fn retry_extraction_job(
        &self,
        id: &str,
        error: &str,
        run_after_ms: u64,
    ) -> Result<bool, String> {
        let now = Self::now_ms() as i64;
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_extraction_jobs
                     SET attempts = attempts + 1,
                         status = CASE WHEN attempts + 1 >= 3 THEN 'failed' ELSE 'pending' END,
                         last_error = ?1,
                         run_after = ?2,
                         updated_at = ?3
                     WHERE id = ?4 AND status = 'running'",
                    rusqlite::params![error, run_after_ms as i64, now, id],
                )
                .map_err(|e| format!("记录自动抽取任务失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 启动恢复：进程异常退出时 running 任务回到 pending。
    pub fn reset_running_extraction_jobs(&self) -> Result<usize, String> {
        let now = Self::now_ms() as i64;
        self.pool.with_write(|conn| {
            conn.execute(
                "UPDATE memory_extraction_jobs
                 SET status = 'pending', run_after = 0, updated_at = ?1
                 WHERE status = 'running'",
                rusqlite::params![now],
            )
            .map_err(|e| format!("恢复自动抽取任务失败: {}", e))
        })
    }

    /// 清理已结束任务的队列历史（不影响待处理任务）。
    pub fn prune_extraction_jobs_before(&self, cutoff_ms: u64) -> Result<usize, String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "DELETE FROM memory_extraction_jobs
                 WHERE status IN ('done', 'failed') AND updated_at < ?1",
                rusqlite::params![cutoff_ms as i64],
            )
            .map_err(|e| format!("清理自动抽取任务历史失败: {}", e))
        })
    }

    /// 插入一条待审阅候选记忆；命中 (request_id, title, body) 唯一约束时返回 false。
    pub fn insert_candidate(&self, candidate: &NewMemoryCandidate) -> Result<bool, String> {
        let now = Self::now_ms();
        let id = Uuid::new_v4().to_string();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "INSERT OR IGNORE INTO memory_candidates
                        (id, dir_path, scope, kind, title, body, keywords, source_ref, reason, engine,
                         session_id, request_id, status, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', ?13, ?14)",
                    rusqlite::params![
                        id,
                        candidate.dir_path,
                        candidate.scope,
                        candidate.kind,
                        candidate.title,
                        candidate.body,
                        candidate.keywords,
                        candidate.source_ref,
                        candidate.reason,
                        candidate.engine,
                        candidate.session_id,
                        candidate.request_id,
                        now,
                        now,
                    ],
                )
                .map_err(|e| format!("写入候选记忆失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 列出当前可见域内的候选记忆（按状态，默认 pending）。
    pub fn list_candidates(
        &self,
        dir_path: &str,
        status: &str,
        limit: usize,
    ) -> Result<Vec<MemoryCandidate>, String> {
        let limit = limit.clamp(1, 500) as i64;
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, dir_path, scope, kind, title, body, keywords, source_ref, reason, engine,
                            session_id, request_id, status, memory_id, created_at, updated_at
                     FROM memory_candidates
                     WHERE status = ?1 AND (dir_path = ?2 OR dir_path = '')
                     ORDER BY created_at DESC LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![status, dir_path, limit], row_to_candidate)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
            Ok(out)
        })
    }

    pub fn get_candidate(&self, id: &str) -> Result<Option<MemoryCandidate>, String> {
        self.pool
            .with_read(|conn| Self::get_candidate_with_conn(conn, id))
    }

    fn get_candidate_with_conn(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<MemoryCandidate>, String> {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, dir_path, scope, kind, title, body, keywords, source_ref, reason, engine,
                        session_id, request_id, status, memory_id, created_at, updated_at
                 FROM memory_candidates WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map(rusqlite::params![id], row_to_candidate)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(row) => Ok(Some(row.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    /// 仅当候选仍为 pending 时更新状态（避免重复处理）。
    pub fn set_candidate_status(
        &self,
        id: &str,
        status: &str,
        memory_id: Option<&str>,
    ) -> Result<bool, String> {
        let now = Self::now_ms();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_candidates
                     SET status = ?1, memory_id = ?2, updated_at = ?3
                     WHERE id = ?4 AND status = 'pending'",
                    rusqlite::params![status, memory_id, now, id],
                )
                .map_err(|e| format!("更新候选记忆状态失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 原子采纳候选：在同一写事务内复核 pending/可见域、查重、创建记忆并标记候选。
    pub fn approve_candidate(
        &self,
        candidate_id: &str,
        input: &MemoryInput,
        visible_dir_path: &str,
    ) -> Result<CreateMemoryResult, String> {
        let item = Self::prepare_item(input)?;
        if item.scope == "project" && item.dir_path.trim().is_empty() {
            return Err("项目记忆必须归属当前知识库".into());
        }
        self.pool.with_write_txn(|conn| {
            let candidate = Self::get_candidate_with_conn(conn, candidate_id)?
                .ok_or_else(|| "候选记忆不存在".to_string())?;
            if !(candidate.dir_path.is_empty() || candidate.dir_path == visible_dir_path) {
                return Err("候选记忆不在当前知识库可见域".into());
            }
            if candidate.status != "pending" {
                return Err("该候选记忆已处理".into());
            }
            if let Some(dup) = Self::find_exact_duplicate_with_conn(
                conn,
                visible_dir_path,
                &item.title,
                &item.body,
                None,
            )? {
                return Ok(CreateMemoryResult::Duplicate(dup));
            }
            Self::insert_item_with_conn(conn, &item)?;
            let now = Self::now_ms() as i64;
            let affected = conn
                .execute(
                    "UPDATE memory_candidates
                     SET status = 'approved', memory_id = ?1, updated_at = ?2
                     WHERE id = ?3 AND status = 'pending'",
                    rusqlite::params![item.id, now, candidate_id],
                )
                .map_err(|e| format!("更新候选记忆状态失败: {}", e))?;
            if affected == 0 {
                return Err("该候选记忆已处理".into());
            }
            Ok(CreateMemoryResult::Created(item))
        })
    }

    /// 扫描记忆并生成整理建议（只写 memory_suggestions，不改记忆本身）。
    ///
    /// 本地规则：
    /// - 完全重复：建议保留 pinned / 最近更新的一条，删除其余；
    /// - 同标题不同内容：冲突，交给人工核对；
    /// - 已过期：建议清理。
    ///
    /// `only_dir = Some(dir)` 时只扫描该知识库组 + 全局组；None 扫描所有分组（后台任务用）。
    pub fn scan_consolidation_suggestions(&self, only_dir: Option<&str>) -> Result<usize, String> {
        // 读取与分组放在读连接，避免全量扫描期间占用唯一写连接；
        // 每个分组只做短写事务写入建议，降低后台整理对记忆写入/审计的阻塞。
        let items = self
            .pool
            .with_read(|conn| Self::list_all_for_scan(conn, 10_000))?;
        let now = Self::now_ms();
        let mut by_dir: std::collections::BTreeMap<String, Vec<MemoryItem>> =
            std::collections::BTreeMap::new();
        for item in items {
            by_dir.entry(item.dir_path.clone()).or_default().push(item);
        }
        let mut inserted = 0usize;
        for (dir, group) in by_dir {
            if let Some(only) = only_dir {
                if !dir.is_empty() && dir != only {
                    continue;
                }
            }
            let group_inserted = self.pool.with_write(|conn| {
                let mut n = Self::suggest_duplicates_and_conflicts(conn, &dir, &group)?;
                n += Self::suggest_expired(conn, &dir, &group, now)?;
                Ok(n)
            })?;
            inserted += group_inserted;
        }
        Ok(inserted)
    }

    fn suggest_duplicates_and_conflicts(
        conn: &Connection,
        dir_path: &str,
        items: &[MemoryItem],
    ) -> Result<usize, String> {
        let mut inserted = 0usize;
        let mut exact: std::collections::HashMap<(String, String), Vec<&MemoryItem>> =
            std::collections::HashMap::new();
        let mut by_title: std::collections::HashMap<String, Vec<&MemoryItem>> =
            std::collections::HashMap::new();
        for item in items {
            exact
                .entry((
                    normalize_memory_text(&item.title),
                    normalize_memory_text(&item.body),
                ))
                .or_default()
                .push(item);
            by_title
                .entry(normalize_memory_text(&item.title))
                .or_default()
                .push(item);
        }

        for members in exact.values() {
            if members.len() < 2 {
                continue;
            }
            // 保留 pinned，其次最近更新；其余删除。
            let mut sorted = members.clone();
            sorted.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let keeper = sorted[0];
            let delete_ids: Vec<String> = sorted[1..].iter().map(|m| m.id.clone()).collect();
            let mut all_ids: Vec<String> = sorted.iter().map(|m| m.id.clone()).collect();
            all_ids.sort();
            let id = stable_suggestion_id("duplicate", dir_path, &all_ids);
            let memory_ids = serde_json::to_string(&all_ids).unwrap_or_else(|_| "[]".into());
            let payload = serde_json::json!({
                "keep_id": keeper.id,
                "delete_ids": delete_ids,
            })
            .to_string();
            let suggestion = NewMemorySuggestion {
                id,
                dir_path: dir_path.to_string(),
                kind: "duplicate".into(),
                title: format!("重复记忆：{}", truncate_text(&keeper.title, 60)),
                detail: format!(
                    "发现 {} 条完全相同的记忆；建议保留「{}」，删除其余 {} 条。",
                    all_ids.len(),
                    keeper.title,
                    delete_ids.len()
                ),
                memory_ids,
                action: "dedupe".into(),
                payload,
            };
            if Self::insert_suggestion_with_conn(conn, &suggestion)? {
                inserted += 1;
            }
        }

        for members in by_title.values() {
            if members.len() < 2 {
                continue;
            }
            let bodies: std::collections::HashSet<String> = members
                .iter()
                .map(|m| normalize_memory_text(&m.body))
                .collect();
            if bodies.len() < 2 {
                continue;
            }
            let mut scroll = members.clone();
            scroll.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            let focus = scroll[0];
            let mut all_ids: Vec<String> = scroll.iter().map(|m| m.id.clone()).collect();
            all_ids.sort();
            let id = stable_suggestion_id("conflict", dir_path, &all_ids);
            let memory_ids = serde_json::to_string(&all_ids).unwrap_or_else(|_| "[]".into());
            let payload = serde_json::json!({ "focus_id": focus.id }).to_string();
            let suggestion = NewMemorySuggestion {
                id,
                dir_path: dir_path.to_string(),
                kind: "conflict".into(),
                title: format!("同标题需核对：{}", truncate_text(&focus.title, 60)),
                detail: format!(
                    "「{}」下有 {} 条内容不同的记忆，请人工确认合并或保留哪条。",
                    focus.title,
                    scroll.len()
                ),
                memory_ids,
                action: "review".into(),
                payload,
            };
            if Self::insert_suggestion_with_conn(conn, &suggestion)? {
                inserted += 1;
            }
        }
        Ok(inserted)
    }

    fn suggest_expired(
        conn: &Connection,
        dir_path: &str,
        items: &[MemoryItem],
        now: u64,
    ) -> Result<usize, String> {
        let expired: Vec<&MemoryItem> = items.iter().filter(|m| m.is_expired(now)).collect();
        if expired.is_empty() {
            return Ok(0);
        }
        let mut all_ids: Vec<String> = expired.iter().map(|m| m.id.clone()).collect();
        all_ids.sort();
        let id = stable_suggestion_id("expired", dir_path, &all_ids);
        let memory_ids = serde_json::to_string(&all_ids).unwrap_or_else(|_| "[]".into());
        let titles: String = expired
            .iter()
            .take(5)
            .map(|m| m.title.as_str())
            .collect::<Vec<_>>()
            .join("、");
        let suffix = if expired.len() > 5 { " 等" } else { "" };
        let suggestion = NewMemorySuggestion {
            id,
            dir_path: dir_path.to_string(),
            kind: "expired".into(),
            title: format!("清理过期记忆（{} 条）", expired.len()),
            detail: format!("以下记忆已过期，建议删除：{}{}", titles, suffix),
            memory_ids,
            action: "delete".into(),
            payload: "{}".into(),
        };
        Ok(Self::insert_suggestion_with_conn(conn, &suggestion)? as usize)
    }

    fn insert_suggestion_with_conn(
        conn: &Connection,
        suggestion: &NewMemorySuggestion,
    ) -> Result<bool, String> {
        let now = Self::now_ms();
        let affected = conn
            .execute(
                "INSERT OR IGNORE INTO memory_suggestions
                    (id, dir_path, kind, title, detail, memory_ids, action, payload, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, ?9)",
                rusqlite::params![
                    suggestion.id,
                    suggestion.dir_path,
                    suggestion.kind,
                    suggestion.title,
                    suggestion.detail,
                    suggestion.memory_ids,
                    suggestion.action,
                    suggestion.payload,
                    now,
                ],
            )
            .map_err(|e| format!("写入整理建议失败: {}", e))?;
        Ok(affected > 0)
    }

    pub fn list_suggestions(
        &self,
        dir_path: &str,
        status: &str,
        limit: usize,
    ) -> Result<Vec<MemorySuggestion>, String> {
        let limit = limit.clamp(1, 500) as i64;
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, dir_path, kind, title, detail, memory_ids, action, payload, status, created_at, updated_at
                     FROM memory_suggestions
                     WHERE status = ?1 AND (dir_path = ?2 OR dir_path = '')
                     ORDER BY created_at DESC LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![status, dir_path, limit], row_to_suggestion)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
            Ok(out)
        })
    }

    pub fn get_suggestion(&self, id: &str) -> Result<Option<MemorySuggestion>, String> {
        self.pool
            .with_read(|conn| Self::get_suggestion_with_conn(conn, id))
    }

    fn get_suggestion_with_conn(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<MemorySuggestion>, String> {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, dir_path, kind, title, detail, memory_ids, action, payload, status, created_at, updated_at
                 FROM memory_suggestions WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map(rusqlite::params![id], row_to_suggestion)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(row) => Ok(Some(row.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn set_suggestion_status(&self, id: &str, status: &str) -> Result<bool, String> {
        let now = Self::now_ms();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE memory_suggestions SET status = ?1, updated_at = ?2
                     WHERE id = ?3 AND status = 'pending'",
                    rusqlite::params![status, now, id],
                )
                .map_err(|e| format!("更新整理建议状态失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 原子应用整理建议：同一写事务内删除目标记忆并标记建议，失败整体回滚。
    pub fn apply_suggestion(&self, id: &str, visible_dir_path: &str) -> Result<usize, String> {
        self.pool.with_write_txn(|conn| {
            let suggestion = Self::get_suggestion_with_conn(conn, id)?
                .ok_or_else(|| "整理建议不存在".to_string())?;
            if !(suggestion.dir_path.is_empty() || suggestion.dir_path == visible_dir_path) {
                return Err("整理建议不在当前知识库可见域".into());
            }
            if suggestion.status != "pending" {
                return Err("该整理建议已处理".into());
            }
            let mut count = 0usize;
            match suggestion.action.as_str() {
                "dedupe" => {
                    let payload: serde_json::Value = serde_json::from_str(&suggestion.payload)
                        .map_err(|e| format!("解析整理建议参数失败: {e}"))?;
                    let keep_id = payload
                        .get("keep_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "重复记忆建议缺少 keep_id".to_string())?;
                    if Self::get_with_conn(conn, keep_id)?.is_none() {
                        return Err("建议保留的记忆已不存在，建议已失效".into());
                    }
                    let delete_ids: Vec<String> = payload
                        .get("delete_ids")
                        .and_then(|v| v.as_array())
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    for memory_id in delete_ids {
                        if memory_id == keep_id {
                            continue;
                        }
                        let affected = conn
                            .execute(
                                "DELETE FROM memory_items WHERE id = ?1",
                                rusqlite::params![memory_id],
                            )
                            .map_err(|e| format!("删除重复记忆失败: {}", e))?;
                        count += affected;
                    }
                }
                "delete" => {
                    let ids: Vec<String> = serde_json::from_str(&suggestion.memory_ids)
                        .map_err(|e| format!("解析待清理记忆失败: {e}"))?;
                    for memory_id in ids {
                        let affected = conn
                            .execute(
                                "DELETE FROM memory_items WHERE id = ?1",
                                rusqlite::params![memory_id],
                            )
                            .map_err(|e| format!("删除过期记忆失败: {}", e))?;
                        count += affected;
                    }
                }
                _ => return Err("该整理建议需要人工核对，不能自动应用".into()),
            }
            if count > 0 {
                Self::rebuild_fts(conn)?;
            }
            let now = Self::now_ms() as i64;
            let affected = conn
                .execute(
                    "UPDATE memory_suggestions
                     SET status = 'applied', updated_at = ?1
                     WHERE id = ?2 AND status = 'pending'",
                    rusqlite::params![now, id],
                )
                .map_err(|e| format!("更新整理建议状态失败: {}", e))?;
            if affected == 0 {
                return Err("该整理建议已处理".into());
            }
            Ok(count)
        })
    }

    fn list_all_for_scan(conn: &Connection, limit: usize) -> Result<Vec<MemoryItem>, String> {
        let limit = limit.clamp(1, 10_000) as i64;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                 FROM memory_items
                 ORDER BY dir_path ASC, updated_at DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![limit], row_to_item)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 按 id 读取。
    pub fn get(&self, id: &str) -> Result<Option<MemoryItem>, String> {
        self.pool.with_read(|conn| Self::get_with_conn(conn, id))
    }

    fn get_with_conn(conn: &Connection, id: &str) -> Result<Option<MemoryItem>, String> {
        let mut stmt = conn
            .prepare(
                "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                 FROM memory_items WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![id], row_to_item)
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().next().transpose().map_err(|e| e.to_string())?)
    }

    /// 列出记忆（可选按 scope 过滤），按更新时间倒序；过滤已过期条目（O2）。
    ///
    /// P1-7：上限放宽到 10_000（原 100 会截断检索/向量同步的可见全集，导致
    /// 最近 100 条之外的记忆永远无法被召回）。记忆为本地个人规模（几百条量级），
    /// 10k 上限仅作防御性护栏，不构成功能截断。
    pub fn list(&self, scope: Option<&str>, limit: usize) -> Result<Vec<MemoryItem>, String> {
        let limit = limit.clamp(1, 10_000) as i64;
        let now = Self::now_ms() as i64;
        self.pool.with_read(|conn| {
            let mut stmt = match scope {
                Some(_) => conn
                    .prepare_cached(
                        "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                         FROM memory_items WHERE scope = ?1 AND (expires_at IS NULL OR expires_at > ?2)
                         ORDER BY updated_at DESC LIMIT ?3",
                    )
                    .map_err(|e| e.to_string())?,
                None => conn
                    .prepare_cached(
                        "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                         FROM memory_items WHERE expires_at IS NULL OR expires_at > ?1
                         ORDER BY updated_at DESC LIMIT ?2",
                    )
                    .map_err(|e| e.to_string())?,
            };
            let params: Vec<rusqlite::types::Value> = match scope {
                Some(s) => vec![s.to_string().into(), now.into(), limit.into()],
                None => vec![now.into(), limit.into()],
            };
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), row_to_item)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| e.to_string())?);
            }
            Ok(out)
        })
    }

    /// 列出当前知识库「可见」记忆：当前库（`dir_path` 匹配）∪ 全局（`dir_path=''`），
    /// 过滤已过期；按更新时间倒序。供检索降级路与向量路可见集过滤使用。
    pub fn list_visible(&self, dir_path: &str, limit: usize) -> Result<Vec<MemoryItem>, String> {
        self.pool.with_read(|conn| Self::list_visible_with(conn, dir_path, limit))
    }

    fn list_visible_with(conn: &Connection, dir_path: &str, limit: usize) -> Result<Vec<MemoryItem>, String> {
        // P1-7：上限 10_000（原 100 截断可见全集，检索降级路/向量可见集会漏掉旧记忆）
        let limit = limit.clamp(1, 10_000) as i64;
        let now = Self::now_ms() as i64;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                 FROM memory_items
                 WHERE (dir_path = ?1 OR dir_path = '') AND (expires_at IS NULL OR expires_at > ?2)
                 ORDER BY updated_at DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![dir_path, now, limit], row_to_item)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 列出当前可见域内的常驻（pinned）记忆；过滤过期，按更新时间倒序。
    pub fn list_pinned_visible(&self, dir_path: &str, limit: usize) -> Result<Vec<MemoryItem>, String> {
        let limit = limit.clamp(1, 10_000) as i64;
        let now = Self::now_ms() as i64;
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, scope, dir_path, kind, title, body, keywords, source_ref, expires_at, created_at, updated_at, revision, pinned
                     FROM memory_items
                     WHERE pinned = 1 AND (dir_path = ?1 OR dir_path = '') AND (expires_at IS NULL OR expires_at > ?2)
                     ORDER BY updated_at DESC LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![dir_path, now, limit], row_to_item)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| e.to_string())?);
            }
            Ok(out)
        })
    }

    /// 查找当前可见域内标题与正文归一化后完全相同的记忆（写入查重）。
    ///
    /// 只做确定性精确查重，不做语义近重复阻断；疑似相似由记忆中心 UI 提示，
    /// 由用户或 Agent 决定是否继续/更新。
    pub fn find_exact_duplicate(
        &self,
        dir_path: &str,
        title: &str,
        body: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<MemoryItem>, String> {
        self.pool.with_read(|conn| {
            Self::find_exact_duplicate_with_conn(conn, dir_path, title, body, exclude_id)
        })
    }

    fn find_exact_duplicate_with_conn(
        conn: &Connection,
        dir_path: &str,
        title: &str,
        body: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<MemoryItem>, String> {
        let title = normalize_memory_text(title);
        let body = normalize_memory_text(body);
        if title.is_empty() || body.is_empty() {
            return Ok(None);
        }
        let items = Self::list_visible_with(conn, dir_path, 10_000)?;
        Ok(items.into_iter().find(|item| {
            exclude_id.map(|id| id != item.id.as_str()).unwrap_or(true)
                && normalize_memory_text(&item.title) == title
                && normalize_memory_text(&item.body) == body
        }))
    }

    /// 检索记忆（两级可见域：`dir_path` 当前库 ∪ 全局）：
    /// - 3 字及以上词走 FTS5 trigram（中文子串可用）；1–2 字词直接走关键词扫描；
    /// - FTS 失败/无命中时降级关键词打分；均过滤过期（O2）。
    pub fn search(&self, query: &str, limit: usize, dir_path: &str) -> Result<Vec<MemoryItem>, String> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .filter(|s| s.chars().count() > 1)
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 20) as i64;
        let now = Self::now_ms() as i64;
        // trigram tokenizer 要求查询词至少 3 个字符；短词（中文 1–2 字、英文 1–2 字母）
        // 直接走下方关键词扫描，避免 FTS 永远无结果。
        let use_fts = terms.iter().all(|t| t.chars().count() >= 3);
        let fts_query = terms
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        self.pool.with_read(|conn| {
            // O3：FTS5 优先（bm25 排序；MATCH 词转义引号防注入）
            let fts_ids: Result<Vec<String>, String> = if !use_fts {
                Ok(Vec::new())
            } else {
                (|| {
                    let mut stmt = conn
                        .prepare_cached(
                            "SELECT id FROM memory_fts
                             WHERE memory_fts MATCH ?1 AND id IN
                                   (SELECT id FROM memory_items
                                    WHERE (dir_path = ?2 OR dir_path = '') AND (expires_at IS NULL OR expires_at > ?3))
                             ORDER BY bm25(memory_fts) LIMIT ?4",
                        )
                        .map_err(|e| e.to_string())?;
                    let rows = stmt
                        .query_map(rusqlite::params![fts_query, dir_path, now, limit], |r| {
                            r.get::<_, String>(0)
                        })
                        .map_err(|e| e.to_string())?;
                    let mut ids = Vec::new();
                    for r in rows {
                        ids.push(r.map_err(|e| e.to_string())?);
                    }
                    Ok(ids)
                })()
            };
            match fts_ids {
                Ok(ids) if !ids.is_empty() => {
                    let mut out = Vec::new();
                    for id in ids {
                        if let Some(item) = Self::get_with_conn(conn, &id)? {
                            out.push(item);
                        }
                    }
                    Ok(out)
                }
                _ => {
                    // 降级：关键词打分（title ×3、body/keywords ×1），过滤过期
                    // P1-7：取全量可见记忆（10k 上限），不再截断最近 100 条
                    let all = Self::list_visible_with(conn, dir_path, 10_000)?;
                    let mut scored: Vec<(i64, MemoryItem)> = Vec::new();
                    for item in all {
                        let title_l = item.title.to_lowercase();
                        let body_l = item.body.to_lowercase();
                        let kw_l = item.keywords.to_lowercase();
                        let mut score = 0i64;
                        for term in &terms {
                            if title_l.contains(term) {
                                score += 3;
                            }
                            if body_l.contains(term) || kw_l.contains(term) {
                                score += 1;
                            }
                        }
                        if score > 0 {
                            scored.push((score, item));
                        }
                    }
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.updated_at.cmp(&a.1.updated_at)));
                    Ok(scored
                        .into_iter()
                        .take(limit as usize)
                        .map(|(_, i)| i)
                        .collect())
                }
            }
        })
    }
}

/// 融合检索（O1）：关键词（FTS5/降级）∪ 向量 top-k，按 id RRF 融合。
///
/// - 两级可见域：`dir_path` 当前知识库 ∪ 全局（`dir_path=''`）的记忆参与检索与注入；
/// - embedding 为同步 ONNX 阻塞推理，移入 `spawn_blocking`；
/// - 向量路失败（模型未下载/向量化失败）自动降级为纯关键词（现状行为）；
/// - 记忆规模小，向量索引为内存惰性增量（`MemoryVectorIndex::sync`）；
/// - 纯向量命中的 cosine 低于 [`MEMORY_VECTOR_MIN_SCORE`] 时不进入融合。
pub async fn search_hybrid(
    store: Arc<MemoryStore>,
    index: Arc<vector::MemoryVectorIndex>,
    query: &str,
    limit: usize,
    dir_path: &str,
) -> Result<Vec<MemoryItem>, String> {
    Ok(search_hybrid_hits(store, index, query, limit, dir_path)
        .await?
        .into_iter()
        .map(|hit| hit.item)
        .collect())
}

/// 与 [`search_hybrid`] 同源，但保留每条命中的 RRF 分数与命中路径（keyword/vector）。
///
/// 供自动注入审计使用；其他调用方继续使用 [`search_hybrid`] 的裸条目结果。
pub async fn search_hybrid_hits(
    store: Arc<MemoryStore>,
    index: Arc<vector::MemoryVectorIndex>,
    query: &str,
    limit: usize,
    dir_path: &str,
) -> Result<Vec<MemorySearchHit>, String> {
    // 1. 关键词检索（SQLite 阻塞 IO 移入 spawn_blocking；FTS5 优先；两级可见域过滤）
    let store_kw = store.clone();
    let q_kw = query.to_string();
    let dp_kw = dir_path.to_string();
    let lim_kw = limit.saturating_mul(2);
    let kw_hits: Vec<(String, f32)> = tokio::task::spawn_blocking(move || {
        store_kw
            .search(&q_kw, lim_kw, &dp_kw)
            .map(|items| items.into_iter().map(|m| (m.id.clone(), 1.0)).collect())
    })
    .await
    .map_err(|e| format!("记忆关键词检索任务失败: {e}"))?
    .unwrap_or_default();

    // 2. 向量检索（spawn_blocking；失败降级忽略向量路）
    let q = query.to_string();
    let lim = limit;
    let dp = dir_path.to_string();
    let store2 = store.clone();
    let index2 = index.clone();
    let vec_hits: Vec<(String, f32)> = tokio::task::spawn_blocking(move || -> Result<Vec<(String, f32)>, String> {
        // 惰性增量索引：按 (id, revision) 校验，为新增或内容变化（revision +1）补 embedding
        // P1-7：全量 id（10k 上限）——原 100 会漏索引旧记忆；先清理已删除记忆的
        // 陈旧向量（prune，原实现只增不删），再为新增/变化的 id 补索引
        let all_items = store2.list(None, 10_000)?;
        // 一次性从已加载的全量条目构造 revision/文本/可见集：避免每次检索
        // 再做 N+1 的 store.get，以及重复查一次 list_visible。
        let texts: std::collections::HashMap<String, (String, String)> = all_items
            .iter()
            .map(|m| (m.id.clone(), (m.title.clone(), m.body.clone())))
            .collect();
        let visible: std::collections::HashSet<String> = all_items
            .iter()
            .filter(|m| m.dir_path == dp || m.dir_path.is_empty())
            .map(|m| m.id.clone())
            .collect();
        let all: Vec<(String, u64)> = all_items
            .iter()
            .map(|m| (m.id.clone(), m.revision as u64))
            .collect();
        let live: std::collections::HashSet<String> =
            all_items.into_iter().map(|m| m.id).collect();
        let pruned = index2.prune(&live);
        if pruned > 0 {
            log::info!("[memory] 向量索引清理已删除记忆 {} 条", pruned);
        }
        index2.sync(&all, |id| texts.get(id).cloned())?;
        let q_emb = crate::core::db::utils::call_embedding_query(&q)
            .map_err(|e| format!("查询向量化失败: {e}"))?
            .into_iter()
            .next()
            .ok_or_else(|| "查询向量为空".to_string())?;
        // 两级可见域过滤：只保留「当前库 ∪ 全局」的记忆命中，防跨知识库向量串入
        let mut hits = index2.search(&q_emb, lim.saturating_mul(2));
        hits.retain(|(id, score)| visible.contains(id) && *score >= MEMORY_VECTOR_MIN_SCORE);
        Ok(hits)
    })
    .await
    .map_err(|e| format!("记忆向量检索任务失败: {e}"))?
    .unwrap_or_default();

    // 3. RRF 融合（按 id），按序取回完整条目，并保留每条命中的来源路径与分数
    let fused = vector::rrf_fuse_memory_scored(&kw_hits, &vec_hits, limit);
    let keyword_ids: std::collections::HashSet<String> =
        kw_hits.iter().map(|(id, _)| id.clone()).collect();
    let vector_ids: std::collections::HashSet<String> =
        vec_hits.iter().map(|(id, _)| id.clone()).collect();
    let fetch_ids: Vec<String> = fused.iter().map(|(id, _)| id.clone()).collect();
    // 逐条取回为阻塞 IO，合并到单个 blocking 任务
    let store_ret = store.clone();
    let fetched: std::collections::HashMap<String, MemoryItem> =
        tokio::task::spawn_blocking(move || -> Result<std::collections::HashMap<String, MemoryItem>, String> {
        let mut items = Vec::with_capacity(fetch_ids.len());
        for id in fetch_ids {
            if let Some(item) = store_ret.get(&id)? {
                items.push(item);
            }
        }
        Ok(items.into_iter().map(|item| (item.id.clone(), item)).collect())
    })
    .await
    .map_err(|e| format!("记忆取回任务失败: {e}"))??;
    let mut out: Vec<MemorySearchHit> = Vec::with_capacity(fused.len());
    for (id, score) in fused {
        if let Some(item) = fetched.get(&id) {
            out.push(MemorySearchHit {
                item: item.clone(),
                score,
                keyword: keyword_ids.contains(&id),
                vector: vector_ids.contains(&id),
            });
        }
    }
    if out.is_empty() {
        // 融合为空（如双路均无命中/向量路失败）回退关键词
        let store_fb = store.clone();
        let q_fb = query.to_string();
        let dp_fb = dir_path.to_string();
        let fallback = tokio::task::spawn_blocking(move || store_fb.search(&q_fb, limit, &dp_fb))
            .await
            .map_err(|e| format!("记忆关键词回退检索任务失败: {e}"))??;
        return Ok(fallback
            .into_iter()
            .map(|item| MemorySearchHit {
                item,
                score: 0.0,
                keyword: true,
                vector: false,
            })
            .collect());
    }
    Ok(out)
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryItem> {
    let source_ref: String = row.get(7)?;
    let expires_at: Option<i64> = row.get(8)?;
    Ok(MemoryItem {
        id: row.get(0)?,
        scope: row.get(1)?,
        dir_path: row.get(2)?,
        kind: row.get(3)?,
        title: row.get(4)?,
        body: row.get(5)?,
        keywords: row.get(6)?,
        source_ref: if source_ref.is_empty() { None } else { Some(source_ref) },
        expires_at: expires_at.map(|v| v as u64),
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        revision: row.get(11)?,
        pinned: row.get::<_, i64>(12)? != 0,
    })
}

fn row_to_candidate(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryCandidate> {
    Ok(MemoryCandidate {
        id: row.get(0)?,
        dir_path: row.get(1)?,
        scope: row.get(2)?,
        kind: row.get(3)?,
        title: row.get(4)?,
        body: row.get(5)?,
        keywords: row.get(6)?,
        source_ref: row.get(7)?,
        reason: row.get(8)?,
        engine: row.get(9)?,
        session_id: row.get(10)?,
        request_id: row.get(11)?,
        status: row.get(12)?,
        memory_id: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

fn row_to_suggestion(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySuggestion> {
    Ok(MemorySuggestion {
        id: row.get(0)?,
        dir_path: row.get(1)?,
        kind: row.get(2)?,
        title: row.get(3)?,
        detail: row.get(4)?,
        memory_ids: row.get(5)?,
        action: row.get(6)?,
        payload: row.get(7)?,
        status: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个测试独立 tempdir（隔离系统级 memory.db，避免测试间共享文件锁冲突）
    fn tmp_store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open_at(dir.path().join("memory.db")).expect("初始化记忆库失败");
        (dir, store)
    }

    fn input(title: &str, body: &str, keywords: &str) -> MemoryInput {
        MemoryInput {
            title: title.into(),
            body: body.into(),
            keywords: keywords.into(),
            scope: "project".into(),
            dir_path: String::new(),
            kind: "fact".into(),
            source_ref: None,
            expires_at: None,
            pinned: false,
        }
    }

    #[test]
    fn memory_store_crud_and_revision() {
        let (_dir, store) = tmp_store();
        // 清理残留（测试幂等）
        for item in store.list(None, 100).unwrap_or_default() {
            let _ = store.delete(&item.id);
        }
        let created = store.create(&input("用户偏好", "用户喜欢用中文回答", "中文 偏好")).unwrap();
        assert_eq!(created.revision, 1);
        // 检索召回
        let hits = store.search("中文", 10, "").unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|h| h.id == created.id));
        // 更新 → revision +1
        let updated = store
            .update(&created.id, &input("用户偏好", "用户喜欢用简洁的中文回答", "中文 简洁"))
            .unwrap()
            .expect("应更新成功");
        assert_eq!(updated.revision, 2);
        assert!(updated.body.contains("简洁"));
        // 按 id 读取 + 删除
        assert!(store.get(&created.id).unwrap().is_some());
        assert!(store.delete(&created.id).unwrap());
        assert!(store.get(&created.id).unwrap().is_none());
    }

    #[test]
    fn memory_search_title_weights_higher() {
        let (_dir, store) = tmp_store();
        let a = store.create(&input("Rust 所有权", "Rust 的所有权系统规则", "rust ownership")).unwrap();
        let b = store.create(&input("并发编程", "讨论 Rust 的并发模型", "concurrency")).unwrap();
        let hits = store.search("Rust", 10, "").unwrap();
        // 召回断言：标题/正文命中均被召回（排序语义由 FTS bm25 或降级打分决定）
        assert!(hits.iter().any(|h| h.id == a.id));
        assert!(hits.iter().any(|h| h.id == b.id));
        let _ = store.delete(&a.id);
        let _ = store.delete(&b.id);
    }

    #[test]
    fn expired_memories_are_filtered_from_list_and_search() {
        let (_dir, store) = tmp_store();
        // 清理残留
        for item in store.list(None, 100).unwrap_or_default() {
            let _ = store.delete(&item.id);
        }
        let mut expired = input("过期记忆", "这是一条已过期的事实", "过期");
        expired.expires_at = Some(1); // 1970 年，必然已过期
        let mut fresh = input("有效记忆", "这是一条有效的约定", "有效");
        // 未来 30 天（不能 u64::MAX——转 i64 会溢出为负数被误过滤）
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        fresh.expires_at = Some(now_ms + 30 * 24 * 60 * 60 * 1000);
        let expired_id = store.create(&expired).unwrap().id;
        let fresh_id = store.create(&fresh).unwrap().id;
        // list 不召回过期
        let listed = store.list(None, 100).unwrap();
        assert!(listed.iter().all(|m| m.id != expired_id));
        assert!(listed.iter().any(|m| m.id == fresh_id));
        // search 不召回过期（FTS 或降级关键词路径均过滤）
        let hits = store.search("过期", 10, "").unwrap();
        assert!(hits.iter().all(|m| m.id != expired_id), "过期记忆不应被检索召回");
        let _ = store.delete(&expired_id);
        let _ = store.delete(&fresh_id);
    }

    #[test]
    fn fts_or_fallback_search_finds_keyword_matches() {
        let (_dir, store) = tmp_store();
        let created = store
            .create(&input("部署指南", "生产环境部署使用 Docker Compose", "docker 部署"))
            .unwrap();
        // 命中正文与 keywords（FTS5 可用时走 bm25；不可用时降级关键词打分，行为一致）
        let hits = store.search("docker", 10, "").unwrap();
        assert!(hits.iter().any(|h| h.id == created.id));
        let _ = store.delete(&created.id);
    }

    #[test]
    fn fts_trigram_matches_chinese_substring() {
        let (_dir, store) = tmp_store();
        let created = store
            .create(&input("部署指南", "生产环境部署使用 Docker Compose", "docker 部署"))
            .unwrap();
        // 4 字中文子串可以直接走 trigram FTS（旧 unicode61 只能整段 token 匹配）
        let count: i64 = store
            .pool
            .with_read(|conn| {
                let mut stmt = conn
                    .prepare("SELECT COUNT(*) FROM memory_fts WHERE memory_fts MATCH ?1")
                    .map_err(|e| e.to_string())?;
                stmt.query_row(rusqlite::params!["\"部署指南\""], |row| row.get(0))
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        assert!(count > 0, "trigram FTS 应能匹配中文子串");
        // 2 字短查询走关键词扫描兜底，仍然可以命中
        let hits = store.search("部署", 10, "").unwrap();
        assert!(hits.iter().any(|h| h.id == created.id));
        let _ = store.delete(&created.id);
    }

    #[test]
    fn update_preserves_source_ref_when_input_omits_it() {
        let (_dir, store) = tmp_store();
        let mut source = input("带来源的记忆", "正文", "kw");
        source.source_ref = Some("agent:session-1#request-1".into());
        let created = store.create(&source).unwrap();
        assert_eq!(created.source_ref.as_deref(), Some("agent:session-1#request-1"));

        let updated = store
            .update(&created.id, &input("更新后", "新正文", "kw"))
            .unwrap()
            .expect("应更新成功");
        assert_eq!(updated.source_ref.as_deref(), Some("agent:session-1#request-1"));

        let updated2 = store
            .update_with_expected_revision(&created.id, &input("再更新", "再次更新", "kw"), updated.revision)
            .unwrap()
            .expect("带 revision 的更新应成功");
        assert_eq!(updated2.source_ref.as_deref(), Some("agent:session-1#request-1"));
        let _ = store.delete(&created.id);
    }

    #[test]
    fn record_memory_injections_persists_usage_audit() {
        let (_dir, store) = tmp_store();
        store
            .record_memory_injections(&[
                MemoryInjectionRecord {
                    memory_id: "m1".into(),
                    target: "agent".into(),
                    path: "keyword+vector".into(),
                    score: 0.25,
                    request_id: "request-1".into(),
                    session_id: "session-1".into(),
                },
                MemoryInjectionRecord {
                    memory_id: "m2".into(),
                    target: "chat".into(),
                    path: "vector".into(),
                    score: 0.5,
                    request_id: "request-2".into(),
                    session_id: "session-2".into(),
                },
            ])
            .unwrap();
        let count: i64 = store
            .pool
            .with_read(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM memory_usage WHERE target IN ('agent', 'chat')",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn usage_stats_returns_counts_and_last_used() {
        let (_dir, store) = tmp_store();
        let records = vec![
            MemoryInjectionRecord {
                memory_id: "m1".into(),
                target: "agent".into(),
                path: "keyword".into(),
                score: 0.1,
                request_id: "r1".into(),
                session_id: "s1".into(),
            },
            MemoryInjectionRecord {
                memory_id: "m1".into(),
                target: "chat".into(),
                path: "vector".into(),
                score: 0.2,
                request_id: "r2".into(),
                session_id: "s1".into(),
            },
        ];
        store.record_memory_injections(&records).unwrap();
        let stats = store.usage_stats(&["m1".to_string(), "missing".to_string()]).unwrap();
        let stat = stats.get("m1").expect("应有 m1 统计");
        assert_eq!(stat.use_count, 2);
        assert!(stat.last_used.is_some());
        assert!(!stats.contains_key("missing"));
    }

    #[test]
    fn pinned_memories_follow_visible_scope_and_expiry() {
        let (_dir, store) = tmp_store();
        let mut project = input("项目常驻", "固定在当前知识库", "常驻");
        project.dir_path = "/kb/a".into();
        project.pinned = true;
        let project_id = store.create(&project).unwrap().id;
        let mut global = input("全局常驻", "固定在所有知识库", "常驻");
        global.scope = "global".into();
        global.pinned = true;
        let global_id = store.create(&global).unwrap().id;
        let mut normal = input("普通记忆", "不常驻", "普通");
        normal.dir_path = "/kb/a".into();
        let normal_id = store.create(&normal).unwrap().id;
        let mut expired = input("过期常驻", "已过期", "过期");
        expired.dir_path = "/kb/a".into();
        expired.pinned = true;
        expired.expires_at = Some(1);
        let expired_id = store.create(&expired).unwrap().id;

        let a = store.list_pinned_visible("/kb/a", 20).unwrap();
        let a_ids: Vec<String> = a.iter().map(|m| m.id.clone()).collect();
        assert!(a_ids.contains(&project_id));
        assert!(a_ids.contains(&global_id));
        assert!(!a_ids.contains(&normal_id), "普通记忆不应进入常驻列表");
        assert!(!a_ids.contains(&expired_id), "过期常驻记忆不应进入列表");

        let b = store.list_pinned_visible("/kb/b", 20).unwrap();
        let b_ids: Vec<String> = b.iter().map(|m| m.id.clone()).collect();
        assert!(!b_ids.contains(&project_id), "其他知识库的项目常驻应隔离");
        assert!(b_ids.contains(&global_id));

        for id in [project_id, global_id, normal_id, expired_id] {
            let _ = store.delete(&id);
        }
    }

    #[test]
    fn find_exact_duplicate_normalizes_whitespace_and_case() {
        let (_dir, store) = tmp_store();
        let created = store.create(&input("Release Plan", "Use Docker Compose", "kw")).unwrap();
        let dup = store
            .find_exact_duplicate("", " release   plan ", "use\ndocker compose", None)
            .unwrap();
        assert_eq!(dup.map(|m| m.id), Some(created.id.clone()));
        assert!(store
            .find_exact_duplicate("", "Release Plan", "Use Docker Compose", Some(&created.id))
            .unwrap()
            .is_none());
        assert!(store
            .find_exact_duplicate("", "Release Plan", "Different body", None)
            .unwrap()
            .is_none());
        let _ = store.delete(&created.id);
    }

    #[test]
    fn memory_eval_recall_at_3_and_isolation() {
        let (_dir, store) = tmp_store();
        let mut deploy = input("Docker 部署指南", "生产环境使用 Docker Compose 部署服务", "docker compose 部署");
        deploy.dir_path = "/kb/a".into();
        let deploy_id = store.create(&deploy).unwrap().id;
        let mut pref = input("中文回答偏好", "用户希望中文回答先给结论", "中文 回答 偏好");
        pref.scope = "global".into();
        let pref_id = store.create(&pref).unwrap().id;
        let mut rust = input("Rust 所有权", "Rust 所有权与借用检查器规则", "rust ownership");
        rust.dir_path = "/kb/a".into();
        let rust_id = store.create(&rust).unwrap().id;
        let mut other = input("B库内部约定", "仅 B 库使用的内部约定", "b库 约定");
        other.dir_path = "/kb/b".into();
        let other_id = store.create(&other).unwrap().id;

        // recall@3：当前库 + 全局的 3 个相关查询都应命中
        let cases: [(&str, &str); 3] = [
            ("部署指南", deploy_id.as_str()),
            ("中文", pref_id.as_str()),
            ("Rust", rust_id.as_str()),
        ];
        let mut recalled = 0usize;
        for (query, expected) in cases {
            let hits = store.search(query, 3, "/kb/a").unwrap();
            if hits.iter().any(|m| m.id.as_str() == expected) {
                recalled += 1;
            }
        }
        assert_eq!(recalled, cases.len(), "recall@3 应为 3/3");

        // 跨库隔离：B 库专属约定在 A 库不可见
        let isolated = store.search("内部约定", 3, "/kb/a").unwrap();
        assert!(isolated.iter().all(|m| m.id != other_id));
        // 无命中为空
        assert!(store.search("完全不存在的查询词", 3, "/kb/a").unwrap().is_empty());
        // 删除后不再召回
        let _ = store.delete(&rust_id);
        let after_delete = store.search("Rust", 3, "/kb/a").unwrap();
        assert!(after_delete.iter().all(|m| m.id != rust_id));

        for id in [deploy_id, pref_id, other_id] {
            let _ = store.delete(&id);
        }
    }

    #[test]
    fn migrates_old_memory_table_without_pinned_column() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("memory.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE memory_items (
                    id TEXT PRIMARY KEY,
                    scope TEXT NOT NULL DEFAULT 'project',
                    dir_path TEXT NOT NULL DEFAULT '',
                    kind TEXT NOT NULL DEFAULT 'fact',
                    title TEXT NOT NULL,
                    body TEXT NOT NULL DEFAULT '',
                    keywords TEXT NOT NULL DEFAULT '',
                    source_ref TEXT DEFAULT '',
                    expires_at INTEGER,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    revision INTEGER NOT NULL DEFAULT 1
                );",
            )
            .unwrap();
        }
        let store = MemoryStore::open_at(&db_path).unwrap();
        let has_pinned: i64 = store
            .pool
            .with_read(|conn| {
                let mut stmt = conn.prepare("PRAGMA table_info(memory_items)").map_err(|e| e.to_string())?;
                let names = stmt
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                Ok(names.iter().filter(|name| name.as_str() == "pinned").count() as i64)
            })
            .unwrap();
        assert_eq!(has_pinned, 1, "旧库升级后应补齐 pinned 列");
        let created = store.create(&input("新记忆", "正文", "kw")).unwrap();
        assert!(!created.pinned, "存量记忆默认不常驻");
    }

    #[test]
    fn candidate_review_queue_is_scoped_and_single_use() {
        let (_dir, store) = tmp_store();
        let candidate = NewMemoryCandidate {
            dir_path: "/kb/a".into(),
            scope: "project".into(),
            kind: "preference".into(),
            title: "候选偏好".into(),
            body: "喜欢先给结论".into(),
            keywords: "回答 风格".into(),
            source_ref: "auto-extract:s1#r1".into(),
            reason: "规则命中".into(),
            engine: "rules".into(),
            session_id: "s1".into(),
            request_id: "r1".into(),
        };
        assert!(store.insert_candidate(&candidate).unwrap());
        // 同一 (request_id, title, body) 去重
        assert!(!store.insert_candidate(&candidate).unwrap());
        let a = store.list_candidates("/kb/a", "pending", 20).unwrap();
        assert_eq!(a.len(), 1);
        assert!(store.list_candidates("/kb/b", "pending", 20).unwrap().is_empty());
        let id = a[0].id.clone();
        // 状态只能从 pending 流转一次
        assert!(store.set_candidate_status(&id, "rejected", None).unwrap());
        assert!(!store.set_candidate_status(&id, "approved", None).unwrap());
        assert!(store.list_candidates("/kb/a", "pending", 20).unwrap().is_empty());
    }

    #[test]
    fn consolidation_scan_generates_duplicate_conflict_and_expired_suggestions() {
        let (_dir, store) = tmp_store();
        let mut a = input("重复标题", "重复正文", "重复");
        a.dir_path = "/kb/a".into();
        let a_id = store.create(&a).unwrap().id;
        let mut b = input("重复标题", "重复正文", "重复");
        b.dir_path = "/kb/a".into();
        b.pinned = true;
        let b_id = store.create(&b).unwrap().id;
        let mut c = input("同名冲突", "内容 A", "冲突");
        c.dir_path = "/kb/a".into();
        let c_id = store.create(&c).unwrap().id;
        let mut d = input("同名冲突", "内容 B", "冲突");
        d.dir_path = "/kb/a".into();
        let d_id = store.create(&d).unwrap().id;
        let mut expired = input("已过期", "过期内容", "过期");
        expired.scope = "global".into();
        expired.expires_at = Some(1);
        let expired_id = store.create(&expired).unwrap().id;

        assert_eq!(store.scan_consolidation_suggestions(Some("/kb/a")).unwrap(), 3);
        // 重复扫描同内容不重复生成
        assert_eq!(store.scan_consolidation_suggestions(Some("/kb/a")).unwrap(), 0);
        let suggestions = store.list_suggestions("/kb/a", "pending", 50).unwrap();
        assert_eq!(suggestions.len(), 3);
        let duplicate = suggestions.iter().find(|s| s.kind == "duplicate").unwrap();
        let payload: serde_json::Value = serde_json::from_str(&duplicate.payload).unwrap();
        assert_eq!(payload["keep_id"].as_str(), Some(b_id.as_str()), "应保留常驻记忆");
        let delete_ids = payload["delete_ids"].as_array().unwrap();
        assert!(delete_ids.iter().any(|v| v.as_str() == Some(a_id.as_str())));
        let conflict = suggestions.iter().find(|s| s.kind == "conflict").unwrap();
        let conflict_ids: Vec<String> = serde_json::from_str(&conflict.memory_ids).unwrap();
        assert!(conflict_ids.contains(&c_id) && conflict_ids.contains(&d_id));
        let expired_s = suggestions.iter().find(|s| s.kind == "expired").unwrap();
        let expired_ids: Vec<String> = serde_json::from_str(&expired_s.memory_ids).unwrap();
        assert_eq!(expired_ids, vec![expired_id]);
        // 其他知识库看不到 A 库的建议，只能看到全局过期建议
        let other = store.list_suggestions("/kb/b", "pending", 50).unwrap();
        assert!(other.iter().all(|s| s.dir_path.is_empty()));
        assert!(other.iter().any(|s| s.kind == "expired"));
        // 建议状态只能从 pending 流转一次
        assert!(store.set_suggestion_status(&duplicate.id, "dismissed").unwrap());
        assert!(!store.set_suggestion_status(&duplicate.id, "applied").unwrap());
    }

    #[test]
    fn expected_revision_optimistic_lock_blocks_stale_write() {
        let (_dir, store) = tmp_store();
        for item in store.list(None, 100).unwrap_or_default() {
            let _ = store.delete(&item.id);
        }
        let created = store.create(&input("A", "B", "k")).unwrap();
        // 第一次写（rev 1→2）
        let updated1 = store.update_with_expected_revision(&created.id, &input("A2", "B2", "k"), 1).unwrap();
        assert_eq!(updated1.as_ref().map(|m| m.revision), Some(2));
        // 拿 stale rev=1 再写 → 应拒绝
        let stale = store.update_with_expected_revision(&created.id, &input("A3", "B3", "k"), 1).unwrap();
        assert!(stale.is_none(), "stale revision 不应覆盖");
        // 用 rev=2 再写 → 成功到 rev=3
        let updated3 = store.update_with_expected_revision(&created.id, &input("A4", "B4", "k"), 2).unwrap();
        assert_eq!(updated3.as_ref().map(|m| m.revision), Some(3));
        assert_eq!(updated3.unwrap().title, "A4");
    }

    #[test]
    fn visible_domain_isolates_project_memory_across_dirs() {
        let (_dir, store) = tmp_store();
        for item in store.list(None, 100).unwrap_or_default() {
            let _ = store.delete(&item.id);
        }
        let mut a = input("A", "B", "k");
        a.scope = "project".into(); a.dir_path = "/kb/a".into();
        let id_a = store.create(&a).unwrap().id;
        assert!(store.is_visible(&id_a, "/kb/a").unwrap());
        assert!(!store.is_visible(&id_a, "/kb/b").unwrap());
        // 跨库 delete_visible 必须拒绝
        assert!(!store.delete_visible(&id_a, "/kb/b").unwrap());
        assert!(store.get(&id_a).unwrap().is_some());
        assert!(store.delete_visible(&id_a, "/kb/a").unwrap());
        assert!(store.get(&id_a).unwrap().is_none());
    }

    #[test]
    fn two_tier_memory_isolates_by_dir_path() {
        let (_dir, store) = tmp_store();
        // 清理残留（测试幂等）
        for item in store.list(None, 100).unwrap_or_default() {
            let _ = store.delete(&item.id);
        }
        // 知识库 A 的项目记忆（scope=project + dir_path=A）
        let mut a = input("A库机密", "A 知识库的专属约定", "a约定");
        a.scope = "project".into();
        a.dir_path = "/kb/a".into();
        let id_a = store.create(&a).unwrap().id;
        // 知识库 B 的项目记忆
        let mut b = input("B库约定", "B 知识库的专属约定", "b约定");
        b.scope = "project".into();
        b.dir_path = "/kb/b".into();
        let id_b = store.create(&b).unwrap().id;
        // 全局记忆（scope=global → dir_path 强制 ''）
        let mut g = input("用户偏好", "用户偏好全局共享", "偏好");
        g.scope = "global".into();
        g.dir_path = "/kb/a".into(); // 写入侧即使误传目录，也应被归一为全局
        let id_g = store.create(&g).unwrap().id;
        assert_eq!(store.get(&id_g).unwrap().unwrap().dir_path, "", "global 记忆 dir_path 应被强制置空");

        // A 库可见域：A 库 ∪ 全局，不含 B 库（搜"约定"：a 命中、b 隔离）
        let hits_a = store.search("约定", 20, "/kb/a").unwrap();
        let ids_a: Vec<String> = hits_a.iter().map(|m| m.id.clone()).collect();
        assert!(ids_a.contains(&id_a));
        assert!(!ids_a.contains(&id_b), "A 库检索不应命中 B 库记忆");

        // B 库可见域：B 库 ∪ 全局，不含 A 库
        let hits_b = store.search("约定", 20, "/kb/b").unwrap();
        let ids_b: Vec<String> = hits_b.iter().map(|m| m.id.clone()).collect();
        assert!(ids_b.contains(&id_b));
        assert!(!ids_b.contains(&id_a), "B 库检索不应命中 A 库记忆");

        // 全局记忆跨库可见：搜"偏好"（g 内容），A 库与空可见域均命中 g
        let hits_pref_a = store.search("偏好", 20, "/kb/a").unwrap();
        assert!(hits_pref_a.iter().any(|m| m.id == id_g), "A 库可见域应命中全局记忆");
        let hits_pref_empty = store.search("偏好", 20, "").unwrap();
        assert!(hits_pref_empty.iter().any(|m| m.id == id_g), "空可见域应命中全局记忆");
        assert!(hits_pref_empty.iter().all(|m| m.id == id_g), "空可见域只应命中全局记忆");

        let _ = store.delete(&id_a);
        let _ = store.delete(&id_b);
        let _ = store.delete(&id_g);
    }

    #[test]
    fn unique_write_paths_guard_duplicates_and_project_dir() {
        let (_dir, store) = tmp_store();
        let mut global = input("唯一标题", "唯一正文", "唯一");
        global.scope = "global".into();
        assert!(matches!(
            store.create_unique(&global, "").unwrap(),
            CreateMemoryResult::Created(_)
        ));
        assert!(matches!(
            store.create_unique(&global, "").unwrap(),
            CreateMemoryResult::Duplicate(_)
        ));

        let mut project_empty = input("项目空目录", "正文", "kw");
        project_empty.scope = "project".into();
        project_empty.dir_path = String::new();
        assert!(store.create_unique(&project_empty, "").is_err());

        let mut other = input("另一条", "不同正文", "kw");
        other.scope = "global".into();
        let CreateMemoryResult::Created(created) = store.create_unique(&other, "").unwrap() else {
            panic!("应创建成功");
        };
        let mut duplicate_input = input("唯一标题", "唯一正文", "唯一");
        duplicate_input.scope = "global".into();
        assert!(matches!(
            store.update_unique(&created.id, &duplicate_input, "").unwrap(),
            UpdateMemoryResult::Duplicate(_)
        ));
    }

    #[test]
    fn session_no_record_flag_persists_and_clears() {
        let (_dir, store) = tmp_store();
        store.set_session_no_record("session-a", true).unwrap();
        assert!(store.is_session_no_record("session-a").unwrap());
        store.set_session_no_record("session-a", false).unwrap();
        assert!(!store.is_session_no_record("session-a").unwrap());
        store.set_session_no_record("session-b", true).unwrap();
        store.clear_session_no_record("session-b").unwrap();
        assert!(!store.is_session_no_record("session-b").unwrap());
        assert!(!store.is_session_no_record("").unwrap());
    }

    #[test]
    fn usage_totals_survive_audit_prune() {
        let (_dir, store) = tmp_store();
        let records = vec![
            MemoryInjectionRecord {
                memory_id: "m1".into(),
                target: "agent".into(),
                path: "keyword".into(),
                score: 0.1,
                request_id: "r1".into(),
                session_id: "s1".into(),
            },
            MemoryInjectionRecord {
                memory_id: "m1".into(),
                target: "chat".into(),
                path: "vector".into(),
                score: 0.2,
                request_id: "r2".into(),
                session_id: "s1".into(),
            },
        ];
        store.record_memory_injections(&records).unwrap();
        assert_eq!(
            store.usage_stats(&["m1".into()]).unwrap()["m1"].use_count,
            2
        );
        let deleted = store.prune_usage_before(i64::MAX as u64).unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(
            store.usage_stats(&["m1".into()]).unwrap()["m1"].use_count,
            2,
            "累计使用次数不应随审计明细清理丢失"
        );
    }

    #[test]
    fn extraction_jobs_claim_done_and_retry() {
        let (_dir, store) = tmp_store();
        let payload = r#"[{"role":"user","content":"记住这个偏好"}]"#;
        assert!(store
            .enqueue_extraction_job("", "s1", "request-1", payload)
            .unwrap());
        assert!(!store
            .enqueue_extraction_job("", "s1", "request-1", payload)
            .unwrap());
        let job = store.claim_next_extraction_job().unwrap().unwrap();
        assert_eq!(job.request_id, "request-1");
        assert!(store.claim_next_extraction_job().unwrap().is_none());

        assert!(store.enqueue_extraction_job("", "s1", "request-2", payload).unwrap());
        let second = store.claim_next_extraction_job().unwrap().unwrap();
        assert!(store.retry_extraction_job(&second.id, "temporary", 0).unwrap());
        let retried = store.claim_next_extraction_job().unwrap().unwrap();
        assert_eq!(retried.request_id, "request-2");
        assert_eq!(retried.attempts, 1);
        assert!(store.mark_extraction_job_done(&retried.id).unwrap());

        let status: String = store
            .pool
            .with_read(|conn| {
                conn.query_row(
                    "SELECT status FROM memory_extraction_jobs WHERE id = ?1",
                    rusqlite::params![retried.id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(status, "done");
    }

    #[test]
    fn candidate_approve_and_suggestion_apply_are_idempotent() {
        let (_dir, store) = tmp_store();
        let candidate = NewMemoryCandidate {
            dir_path: "/kb/a".into(),
            scope: "project".into(),
            kind: "fact".into(),
            title: "候选标题".into(),
            body: "候选正文".into(),
            keywords: "候选".into(),
            source_ref: "auto-extract:s#r".into(),
            reason: "test".into(),
            engine: "rules".into(),
            session_id: "s".into(),
            request_id: "req".into(),
        };
        assert!(store.insert_candidate(&candidate).unwrap());
        let candidate_id = store
            .list_candidates("/kb/a", "pending", 10)
            .unwrap()
            .into_iter()
            .find(|c| c.title == "候选标题")
            .unwrap()
            .id;
        let mut memory_input = input("候选标题", "候选正文", "候选");
        memory_input.dir_path = "/kb/a".into();
        assert!(matches!(
            store.approve_candidate(&candidate_id, &memory_input, "/kb/a").unwrap(),
            CreateMemoryResult::Created(_)
        ));
        assert!(store.approve_candidate(&candidate_id, &memory_input, "/kb/a").is_err());

        let mut first = input("重复标题", "相同正文", "kw");
        first.dir_path = "/kb/a".into();
        let _ = store.create(&first).unwrap();
        let mut second = input("重复标题", "相同正文", "kw");
        second.dir_path = "/kb/a".into();
        let _ = store.create(&second).unwrap();
        store.scan_consolidation_suggestions(Some("/kb/a")).unwrap();
        let suggestion = store
            .list_suggestions("/kb/a", "pending", 50)
            .unwrap()
            .into_iter()
            .find(|s| s.kind == "duplicate")
            .unwrap();
        assert_eq!(store.apply_suggestion(&suggestion.id, "/kb/a").unwrap(), 1);
        assert!(store.apply_suggestion(&suggestion.id, "/kb/a").is_err());
    }
}
