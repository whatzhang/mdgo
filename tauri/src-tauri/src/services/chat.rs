use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use rusqlite::{Connection, OptionalExtension};
use uuid::Uuid;

use crate::core::db::pool::DbPool;
use crate::core::r#loop::PersistedEvent;
use crate::core::subagent::SubagentRecord;
use crate::core::{ChatMessage, ChatMessageSource, ChatSession, ChatSessionSearchResult};

fn source_from_json(raw: Option<String>) -> Option<crate::core::document::provenance::SourceInfo> {
    raw.filter(|value| !value.trim().is_empty())
        .and_then(|value| serde_json::from_str(&value).ok())
}

/// ── O4 测量：SQLite 写路径统计 ──
/// 原子计数 + 按操作类型的累计耗时，每 50 次写 dump 一次日志，
/// 用于评估「会话写入批量化」是否值得实施（writes_per_agent_request / p95 延迟）。
#[derive(Default, Clone, Copy)]
struct OpStat {
    count: u64,
    total_ms: u64,
}

struct WriteStats {
    map: Mutex<HashMap<&'static str, OpStat>>,
}

static WRITE_STATS: LazyLock<WriteStats> = LazyLock::new(|| WriteStats {
    map: Mutex::new(HashMap::new()),
});

/// 记录一次写操作耗时；每 50 次写 dump 全量统计。
fn record_write(op: &'static str, dur: Duration) {
    let ms = dur.as_millis() as u64;
    if let Ok(mut map) = WRITE_STATS.map.lock() {
        let s = map.entry(op).or_default();
        s.count += 1;
        s.total_ms += ms;
        let total: u64 = map.values().map(|s| s.count).sum();
        if total % 10 == 0 {
            log::info!("[storage] chat SQLite 写统计（累计 {} 次写）:", total);
            for (op, s) in map.iter() {
                log::info!(
                    "  {}: count={} total_ms={} avg={:.2}ms",
                    op,
                    s.count,
                    s.total_ms,
                    s.total_ms as f64 / s.count.max(1) as f64
                );
            }
        }
    }
}

/// RAII 写计时器：函数退出（含错误 return）时自动记录。
struct WriteTimer(&'static str, Instant);

impl Drop for WriteTimer {
    fn drop(&mut self) {
        record_write(self.0, self.1.elapsed());
    }
}

/// 每类对话（regular / rag）最多保留的非收藏会话数量
const MAX_SESSIONS_PER_TYPE: i64 = 100;
/// 保守策略：会话是用户数据，过期会话由用户手动删除；不在后台自动淘汰。
const AUTO_PRUNE_SESSIONS: bool = false;
/// 评测结果是派生观测数据：保留 2 年 / 最多 5 万行。
const EVAL_RETENTION_DAYS: i64 = 730;
const EVAL_MAX_ROWS: i64 = 50_000;
/// 子代理任务账本：按会话保留的终态任务上限（running 不参与淘汰）。
const MAX_SUBAGENT_TASKS_PER_SESSION: i64 = 200;
/// 单任务续跑事件快照上限：原始 JSON / gzip 后大小。
const SUBAGENT_EVENT_RAW_CAP: usize = 8 * 1024 * 1024;
const SUBAGENT_EVENT_GZIP_CAP: usize = 2 * 1024 * 1024;
/// 单会话事件快照压缩总量上限；超限时只把最旧终态任务的快照降级为摘要续跑。
const SUBAGENT_EVENT_SESSION_CAP: i64 = 32 * 1024 * 1024;

// ─── 存储服务 ───

pub struct ChatStore {
    /// 读写分离连接池：单写连接（串行写）+ 多读连接（并行读），统一 PRAGMA 与周期维护。
    pool: DbPool,
}

impl ChatStore {
    // ═══════════════ 统计（AI 用量聚合，供 stats_ai_usage 命令） ═══════════════

    /// 按天统计对话消息数与 token 用量，自 ts_ms（毫秒时间戳）起。
    /// 返回 (日期 YYYY-MM-DD, 消息数, token 总量)，按日期升序。
    ///
    /// ⚠️ 日期使用 `localtime`：与前端日历热力图（本地时区）对齐，避免 UTC 偏移
    /// 导致当天凌晨的使用被归到前一天。
    pub fn daily_messages_since(&self, ts_ms: i64) -> Result<Vec<(String, u32, u64)>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT strftime('%Y-%m-%d', created_at / 1000, 'unixepoch', 'localtime') as day,
                            COUNT(*) as cnt,
                            -- 有真实 token_count 用真实值；旧记录为 0 时按正文长度估算兜底
                            COALESCE(SUM(
                                CASE WHEN token_count > 0 THEN token_count
                                     WHEN role = 'assistant' THEN CAST(length(content) / 2 AS INTEGER)
                                     ELSE 0 END
                            ), 0) as tk
                     FROM chat_messages WHERE created_at >= ?1
                     GROUP BY day ORDER BY day ASC",
                )
                .map_err(|e| format!("对话消息统计查询失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![ts_ms], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?, row.get::<_, u64>(2)?))
                })
                .map_err(|e| format!("对话消息统计查询失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取对话消息统计失败: {}", e))?;
            Ok(rows)
        })
    }

    /// 会话数（自 ts_ms 起创建）。
    pub fn session_count_since(&self, ts_ms: i64) -> Result<u64, String> {
        self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM chat_sessions WHERE created_at >= ?1",
                rusqlite::params![ts_ms],
                |row| row.get(0),
            )
            .map_err(|e| format!("会话数查询失败: {}", e))
        })
    }

    /// 创建新的 ChatStore，自动创建数据库目录和表
    pub fn new(db_dir_path: &str) -> Result<Self, String> {
        let db_path = Self::get_db_path(db_dir_path);
        let pool = DbPool::open(PathBuf::from(db_path))?;
        // 建表/迁移走唯一写连接，避免与并发读写竞争
        pool.with_write(|conn| Self::init_tables(conn))?;
        Ok(Self { pool })
    }

    fn get_db_path(db_dir_path: &str) -> String {
        PathBuf::from(db_dir_path)
            .join("mdgo.db")
            .to_string_lossy()
            .to_string()
    }

    fn init_tables(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS chat_sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                favorite INTEGER NOT NULL DEFAULT 0,
                message_count INTEGER NOT NULL DEFAULT 0,
                token_usage INTEGER NOT NULL DEFAULT 0,
                type TEXT NOT NULL DEFAULT 'regular',
                file_key TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS chat_messages (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                token_count INTEGER DEFAULT 0,
                created_at INTEGER NOT NULL,
                tool_calls TEXT DEFAULT '',
                FOREIGN KEY (session_id) REFERENCES chat_sessions(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS chat_message_sources (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                doc_name TEXT NOT NULL,
                score REAL NOT NULL DEFAULT 0,
                snippet TEXT NOT NULL DEFAULT '',
                path_json TEXT DEFAULT '',
                source_json TEXT DEFAULT '',
                FOREIGN KEY (message_id) REFERENCES chat_messages(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS chat_config (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            -- v3 事件溯源会话日志（append-only；seq 单调，按 (session_id, seq) 幂等覆盖）
            CREATE TABLE IF NOT EXISTS session_events (
                session_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                event_type TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, seq)
            );
            CREATE INDEX IF NOT EXISTS idx_session_events_session ON session_events(session_id);

            -- Agent 评测报告（P1-10：内部 Rust 执行器落库，供质量趋势查询）
            CREATE TABLE IF NOT EXISTS agent_eval_runs (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                scenario TEXT NOT NULL,
                passed INTEGER NOT NULL,
                detail TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_agent_eval_runs_created ON agent_eval_runs(created_at);

            -- 子代理任务账本（Agent 控制台）：按项目库天然隔离，session_id 再限定会话。
            -- 只保存元数据/摘要与有界续跑事件快照；完整输出仍在内存 LRU，不落库。
            CREATE TABLE IF NOT EXISTS agent_subagent_tasks (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                dir_path TEXT NOT NULL,
                parent_id TEXT,
                title TEXT NOT NULL,
                task_prompt TEXT NOT NULL,
                mode TEXT NOT NULL,
                status TEXT NOT NULL,
                summary TEXT NOT NULL DEFAULT '',
                turns_used INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                finished_at INTEGER,
                continuation_mode TEXT NOT NULL DEFAULT 'summary'
            );
            CREATE INDEX IF NOT EXISTS idx_agent_subagent_tasks_scope
                ON agent_subagent_tasks(session_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_agent_subagent_tasks_status
                ON agent_subagent_tasks(session_id, status);

            CREATE TABLE IF NOT EXISTS agent_subagent_events (
                subagent_id TEXT PRIMARY KEY,
                encoding TEXT NOT NULL,
                payload BLOB NOT NULL,
                raw_bytes INTEGER NOT NULL,
                gzip_bytes INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );

            -- 消息按会话查询（增量索引、幂等筛查、消息读取）高频执行，必须走索引避免全表扫描
            CREATE INDEX IF NOT EXISTS idx_chat_messages_session ON chat_messages(session_id);
            ",
        )
        .map_err(|e| format!("建表失败: {}", e))?;

        // 进程重启后，上一次遗留的 running 子代理任务不可能继续运行：统一收敛为中断。
        // 外部行为：任务页明确显示“已中断”，且沿用既有规则不可续跑；不会伪装成功/失败。
        let now_secs = (unix_timestamp_now() / 1000) as i64;
        let _ = conn.execute(
            "UPDATE agent_subagent_tasks
                SET status = 'interrupted', finished_at = COALESCE(finished_at, ?1)
              WHERE status = 'running'",
            rusqlite::params![now_secs],
        );

        // 清理历史遗留的孤儿派生数据（旧版本删除会话时未清 session_events/agent_eval_runs）。
        // 只删“会话已不存在”的行，不动任何现存会话内容；用 chat_config 标记只做一次，避免每次启动全表扫描。
        let orphan_cleaned: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM chat_config WHERE key = 'orphan_cleanup_v1'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if orphan_cleaned == 0 {
            let _ = conn.execute(
                "DELETE FROM session_events WHERE session_id NOT IN (SELECT id FROM chat_sessions)",
                [],
            );
            let _ = conn.execute(
                "DELETE FROM agent_eval_runs WHERE session_id NOT IN (SELECT id FROM chat_sessions)",
                [],
            );
            let _ = conn.execute(
                "INSERT OR IGNORE INTO chat_config (key, value) VALUES ('orphan_cleanup_v1', '1')",
                [],
            );
        }
        // 启动时也执行一次评测 TTL，避免只有再次评测才清理。
        let eval_cutoff = unix_timestamp_now()
            .saturating_sub((EVAL_RETENTION_DAYS * 86_400) as u64 * 1000);
        let _ = conn.execute(
            "DELETE FROM agent_eval_runs WHERE created_at < ?1",
            rusqlite::params![eval_cutoff],
        );
        let _ = conn.execute(
            "DELETE FROM agent_eval_runs WHERE id NOT IN (
                SELECT id FROM agent_eval_runs ORDER BY created_at DESC LIMIT ?1
             )",
            rusqlite::params![EVAL_MAX_ROWS],
        );

        // 兼容旧表：添加 path_json 列（如果不存在）
        let has_path_json: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_message_sources') WHERE name='path_json'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        // 兼容旧表：索引期出处快照（JSON）。旧行保持空字符串，读侧得到 None。
        let has_source_json: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_message_sources') WHERE name='source_json'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_source_json {
            conn.execute_batch("ALTER TABLE chat_message_sources ADD COLUMN source_json TEXT DEFAULT ''")
                .map_err(|e| format!("add source_json column failed: {}", e))?;
        }
        if !has_path_json {
            conn.execute_batch("ALTER TABLE chat_message_sources ADD COLUMN path_json TEXT DEFAULT ''")
                .map_err(|e| format!("添加 path_json 列失败: {}", e))?;
        }
        // 兼容旧表：添加 tool_calls 列（如果不存在）
        let has_tool_calls: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_messages') WHERE name='tool_calls'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_tool_calls {
            conn.execute_batch("ALTER TABLE chat_messages ADD COLUMN tool_calls TEXT DEFAULT ''")
                .map_err(|e| format!("添加 tool_calls 列失败: {}", e))?;
        }

        // 兼容旧表：添加 thinking 列（推理过程，持久化历史回放；缺失时 ALTER 补）
        let has_thinking: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_messages') WHERE name='thinking'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_thinking {
            conn.execute_batch("ALTER TABLE chat_messages ADD COLUMN thinking TEXT DEFAULT ''")
                .map_err(|e| format!("添加 thinking 列失败: {}", e))?;
        }

        // 兼容旧表：添加 compaction_state 列（如果不存在，P0-5 压缩检查点落库）
        let has_compaction: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_sessions') WHERE name='compaction_state'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_compaction {
            conn.execute_batch("ALTER TABLE chat_sessions ADD COLUMN compaction_state TEXT DEFAULT ''")
                .map_err(|e| format!("添加 compaction_state 列失败: {}", e))?;
        }

        // 兼容旧表：添加 parent_id/branch_point 列（P1-11 会话分支）
        let has_parent: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_sessions') WHERE name='parent_id'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_parent {
            conn.execute_batch(
                "ALTER TABLE chat_sessions ADD COLUMN parent_id TEXT DEFAULT '';
                 ALTER TABLE chat_sessions ADD COLUMN branch_point INTEGER DEFAULT 0",
            )
            .map_err(|e| format!("添加会话分支列失败: {}", e))?;
        }

        // 兼容旧表：添加 file_key 列（DocAgent：会话按文件聚类）
        let has_file_key: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('chat_sessions') WHERE name='file_key'")
            .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has_file_key {
            conn.execute_batch("ALTER TABLE chat_sessions ADD COLUMN file_key TEXT DEFAULT ''")
                .map_err(|e| format!("添加 file_key 列失败: {}", e))?;
        }

        // 迁移旧数据：将秒级时间戳转换为毫秒级（一次性）
        conn.execute_batch(
            "
            UPDATE chat_sessions SET created_at = created_at * 1000 WHERE created_at > 0 AND created_at < 100000000000;
            UPDATE chat_sessions SET updated_at = updated_at * 1000 WHERE updated_at > 0 AND updated_at < 100000000000;
            UPDATE chat_messages SET created_at = created_at * 1000 WHERE created_at > 0 AND created_at < 100000000000;
            ",
        )
        .map_err(|e| format!("时间戳迁移失败: {}", e))?;

        Ok(())
    }

    /// 创建新会话。
    ///
    /// 每类对话（regular / rag）最多保留 100 条非收藏会话。
    /// 超出时自动删除最早 updated_at 的非收藏会话（及其消息，CASCADE）。
    /// 返回 (新会话, 被删除的旧会话 ID 列表)。
    pub fn create_session(&self, title: &str, session_type: &str) -> Result<(ChatSession, Vec<String>), String> {
        let now = unix_timestamp_now();
        let id = Uuid::new_v4().to_string();
        let month_group = unix_timestamp_to_year_month(now);

        // 单写事务（IMMEDIATE：WAL 下避免 DEFERRED 读快照升级失败的 SQLITE_BUSY_SNAPSHOT）
        self.pool.with_write_txn(|conn| {
            let insert_result = conn.execute(
                "INSERT INTO chat_sessions (id, title, created_at, updated_at, favorite, message_count, token_usage, type) VALUES (?1, ?2, ?3, ?4, 0, 0, 0, ?5)",
                rusqlite::params![id, title, now, now, session_type],
            );

            if let Err(e) = insert_result {
                return Err(format!("创建会话失败: {}", e));
            }

            // 统计同类型非收藏会话数量
            let count: i64 = if AUTO_PRUNE_SESSIONS {
                conn.query_row(
                    "SELECT COUNT(*) FROM chat_sessions WHERE type = ?1 AND favorite = 0",
                    rusqlite::params![session_type],
                    |row| row.get(0),
                )
                .map_err(|e| format!("统计会话数失败: {}", e))?
            } else {
                0
            };

            // 超出上限时删除最旧的（按 updated_at ASC 排序）
            let mut deleted_ids: Vec<String> = Vec::new();
            if AUTO_PRUNE_SESSIONS && count > MAX_SESSIONS_PER_TYPE {
                let excess = count - MAX_SESSIONS_PER_TYPE;

                let mut stmt = conn
                    .prepare_cached("SELECT id FROM chat_sessions WHERE type = ?1 AND favorite = 0 ORDER BY updated_at ASC, id ASC LIMIT ?2")
                    .map_err(|e| format!("查询待删除会话失败: {}", e))?;
                let ids: Vec<String> = stmt
                    .query_map(rusqlite::params![session_type, excess], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(|e| format!("查询待删除会话失败: {}", e))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("查询待删除会话失败: {}", e))?;

                if !ids.is_empty() {
                    // 再执行 DELETE
                    let placeholders: Vec<String> = ids.iter().enumerate().map(|(i, _)| format!("?{}", i + 1)).collect();
                    let sql = format!("DELETE FROM chat_sessions WHERE id IN ({})", placeholders.join(","));
                    let params: Vec<&dyn rusqlite::types::ToSql> = ids.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
                    if let Err(e) = conn.execute(&sql, params.as_slice()) {
                        return Err(format!("清理旧会话失败: {}", e));
                    }
                    deleted_ids = ids;
                }
            }

            Ok((ChatSession {
                id,
                title: title.to_string(),
                created_at: now,
                updated_at: now,
                favorite: false,
                message_count: 0,
                token_usage: 0,
                month_group,
                r#type: session_type.to_string(),
            }, deleted_ids))
        })
    }

    /// 删除会话及其所有消息（CASCADE），同时清理 chat_config 中相关条目
    pub fn delete_session(&self, id: &str) -> Result<(), String> {
        // 单写事务（IMMEDIATE）
        self.pool.with_write_txn(|conn| {
            let affected = conn
                .execute("DELETE FROM chat_sessions WHERE id = ?1", rusqlite::params![id])
                .map_err(|e| format!("删除会话失败: {}", e))?;
            if affected == 0 {
                return Err("会话不存在".to_string());
            }

            // 会话删除必须清理所有派生数据：事件日志、评测结果。
            //（chat_messages / sources / chat_session_skills 由外键 CASCADE 清理）
            conn.execute(
                "DELETE FROM session_events WHERE session_id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理会话事件失败: {}", e))?;
            conn.execute(
                "DELETE FROM agent_eval_runs WHERE session_id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理会话评测结果失败: {}", e))?;
            // 子代理任务账本同属会话派生数据：事件快照先删，再删任务；避免遗留可被误读的任务。
            conn.execute(
                "DELETE FROM agent_subagent_events WHERE subagent_id IN (
                    SELECT id FROM agent_subagent_tasks WHERE session_id = ?1
                 )",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理会话子代理事件失败: {}", e))?;
            conn.execute(
                "DELETE FROM agent_subagent_tasks WHERE session_id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理会话子代理任务失败: {}", e))?;

            // 清理 chat_config 中该会话的索引计数条目
            let indexed_key = format!("indexed_msg_count_{}", id);
            conn.execute("DELETE FROM chat_config WHERE key = ?1", rusqlite::params![indexed_key])
                .map_err(|e| format!("清理索引入数失败: {}", e))?;

            // 如果被删除的会话是 last_session，也一并清理
            // 先读出当前 last_session 值
            let last_val: Result<String, _> = conn.query_row(
                "SELECT value FROM chat_config WHERE key = 'last_session'",
                [],
                |row| row.get(0),
            );
            if let Ok(val) = last_val {
                if val.contains(id) {
                    conn.execute("DELETE FROM chat_config WHERE key = 'last_session'", [])
                        .ok();
                }
            }
            Ok(())
        })
    }

    /// 重命名会话
    pub fn rename_session(&self, id: &str, title: &str) -> Result<(), String> {
        let now = unix_timestamp_now();
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE chat_sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
                    rusqlite::params![title, now, id],
                )
                .map_err(|e| format!("重命名会话失败: {}", e))?;
            if affected == 0 {
                return Err("会话不存在".to_string());
            }
            Ok(())
        })
    }

    /// 切换收藏状态，返回新状态
    pub fn toggle_favorite(&self, id: &str) -> Result<bool, String> {
        self.pool.with_write(|conn| {
            let affected = conn
                .execute(
                    "UPDATE chat_sessions SET favorite = CASE WHEN favorite = 0 THEN 1 ELSE 0 END WHERE id = ?1",
                    rusqlite::params![id],
                )
                .map_err(|e| format!("切换收藏失败: {}", e))?;
            if affected == 0 {
                return Err("会话不存在".to_string());
            }

            // 查询切换后的收藏状态
            let new_fav: i32 = conn
                .query_row(
                    "SELECT favorite FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("查询收藏状态失败: {}", e))?;
            Ok(new_fav != 0)
        })
    }

    /// 获取所有会话的总数
    pub fn get_session_count(&self) -> u32 {
        self.pool
            .with_read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM chat_sessions", [], |row| row.get(0))
                    .map_err(|e| e.to_string())
            })
            .unwrap_or(0)
    }

    /// 获取指定类型的会话总数
    pub fn get_session_count_by_type(&self, session_type: &str) -> u32 {
        self.pool
            .with_read(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM chat_sessions WHERE type = ?1",
                    rusqlite::params![session_type],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap_or(0)
    }

    /// 获取所有会话的消息总数（仅统计用户发送的消息）
    pub fn get_message_count(&self) -> u32 {
        self.pool
            .with_read(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM chat_messages WHERE role = 'user'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap_or(0)
    }

    /// 仪表盘 Agent 总览：会话总数与本月新增会话数（单次读取，失败可上报）。
    ///
    /// `month_start_ms` 为本地自然月第一天的毫秒时间戳，与 `created_at` 同口径。
    pub fn session_overview_counts(&self, month_start_ms: i64) -> Result<(u32, u32), String> {
        self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN created_at >= ?1 THEN 1 ELSE 0 END), 0)
                 FROM chat_sessions",
                rusqlite::params![month_start_ms],
                |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)),
            )
            .map_err(|e| format!("会话统计查询失败: {}", e))
        })
    }

    /// 仪表盘 Agent 总览：消息总数（全部角色）与用户提问数（`role='user'`）。
    ///
    /// 与 `get_message_count()` 的「仅用户消息」口径区分开，前端分别用于
    /// “消息”主数值与“用户提问”副文案。
    pub fn message_overview_counts(&self) -> Result<(u32, u32), String> {
        self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN role = 'user' THEN 1 ELSE 0 END), 0)
                 FROM chat_messages",
                [],
                |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)),
            )
            .map_err(|e| format!("消息统计查询失败: {}", e))
        })
    }

    /// 获取指定类型的会话消息总数（含 user + assistant 所有角色消息）。
    ///
    /// **注意**：此方法使用 `chat_sessions.message_count` 列的 SUM，包含所有消息，
    /// 与 `get_message_count()`（仅统计 `role = 'user'`）口径不同。
    pub fn get_message_count_by_type(&self, session_type: &str) -> u32 {
        self.pool
            .with_read(|conn| {
                conn.query_row(
                    "SELECT COALESCE(SUM(message_count), 0) FROM chat_sessions WHERE type = ?1",
                    rusqlite::params![session_type],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap_or(0)
    }

    /// 记录会话的「所属文件」（DocAgent 会话按文件聚类用）。
    pub fn set_session_file_key(&self, session_id: &str, file_key: &str) -> Result<(), String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET file_key = ?2 WHERE id = ?1",
                rusqlite::params![session_id, file_key],
            )
            .map_err(|e| format!("更新会话 file_key 失败: {}", e))?;
            Ok(())
        })
    }

    /// 按「文件」列出会话（type 通常 'doc'，file_key 为知识库内相对路径）。
    pub fn list_sessions_by_file(
        &self,
        session_type: &str,
        file_key: &str,
    ) -> Result<Vec<ChatSession>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type
                     FROM chat_sessions WHERE type = ?1 AND file_key = ?2 ORDER BY updated_at DESC",
                )
                .map_err(|e| format!("查询文件会话失败: {}", e))?;

            let sessions = stmt
                .query_map(rusqlite::params![session_type, file_key], |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let created_at: u64 = row.get(2)?;
                    let updated_at: u64 = row.get(3)?;
                    let favorite: i32 = row.get(4)?;
                    let message_count: u32 = row.get(5)?;
                    let token_usage: u32 = row.get(6)?;
                    let r#type: String = row.get(7)?;
                    Ok(ChatSession {
                        id,
                        title,
                        created_at,
                        updated_at,
                        favorite: favorite != 0,
                        message_count,
                        token_usage,
                        month_group: unix_timestamp_to_year_month(created_at),
                        r#type,
                    })
                })
                .map_err(|e| format!("查询文件会话失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取文件会话失败: {}", e))?;
            Ok(sessions)
        })
    }

    /// 按 updated_at DESC 排序返回所有会话
    pub fn list_sessions(&self) -> Result<Vec<ChatSession>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type FROM chat_sessions ORDER BY updated_at DESC",
                )
                .map_err(|e| format!("查询会话列表失败: {}", e))?;

            let sessions = stmt
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let created_at: u64 = row.get(2)?;
                    let updated_at: u64 = row.get(3)?;
                    let favorite: i32 = row.get(4)?;
                    let message_count: u32 = row.get(5)?;
                    let token_usage: u32 = row.get(6)?;
                    let r#type: String = row.get(7)?;

                    Ok(ChatSession {
                        id,
                        title,
                        created_at,
                        updated_at,
                        favorite: favorite != 0,
                        message_count,
                        token_usage,
                        month_group: unix_timestamp_to_year_month(created_at),
                        r#type,
                    })
                })
                .map_err(|e| format!("查询会话列表失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取会话列表失败: {}", e))?;

            Ok(sessions)
        })
    }

    /// 仪表盘快捷面板：取指定类型最近一条有消息的会话，并返回用户消息数（对话轮次口径）。
    ///
    /// `message_count > 0` 过滤自动创建但从未发言的空会话；`role='user'` 的计数避免
    /// 把工具消息算进“轮对话”。
    pub fn latest_session_with_user_count(
        &self,
        session_type: &str,
    ) -> Result<Option<(ChatSession, u32)>, String> {
        self.pool.with_read(|conn| {
            let session = conn
                .query_row(
                    "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type
                     FROM chat_sessions
                     WHERE type = ?1 AND message_count > 0
                     ORDER BY updated_at DESC, id DESC LIMIT 1",
                    rusqlite::params![session_type],
                    |row| {
                        let created_at: u64 = row.get(2)?;
                        let updated_at: u64 = row.get(3)?;
                        let favorite: i32 = row.get(4)?;
                        let message_count: u32 = row.get(5)?;
                        let token_usage: u32 = row.get(6)?;
                        Ok(ChatSession {
                            id: row.get(0)?,
                            title: row.get(1)?,
                            created_at,
                            updated_at,
                            favorite: favorite != 0,
                            message_count,
                            token_usage,
                            month_group: unix_timestamp_to_year_month(created_at),
                            r#type: row.get(7)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| format!("查询最近会话失败: {}", e))?;
            let Some(session) = session else {
                return Ok(None);
            };
            let user_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM chat_messages WHERE session_id=?1 AND role='user'",
                    rusqlite::params![session.id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("统计用户消息失败: {}", e))?;
            Ok(Some((session, user_count.max(0) as u32)))
        })
    }

    /// 按 created_at ASC（同毫秒按 rowid 插入序破平）返回会话全部消息
    pub fn get_session_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, session_id, role, content, token_count, created_at, tool_calls, thinking FROM chat_messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
                )
                .map_err(|e| format!("查询消息失败: {}", e))?;

            let messages = stmt
                .query_map(rusqlite::params![session_id], |row| {
                    let id: String = row.get(0)?;
                    let session_id: String = row.get(1)?;
                    let role: String = row.get(2)?;
                    let content: String = row.get(3)?;
                    let token_count: i32 = row.get(4)?;
                    let created_at: u64 = row.get(5)?;
                    let tool_calls: Option<String> = row.get(6)?;
                    let thinking: Option<String> = row.get(7)?;

                    Ok(ChatMessage {
                        id,
                        session_id,
                        role,
                        content,
                        token_count,
                        created_at,
                        tool_calls: tool_calls.filter(|s| !s.trim().is_empty()),
                        thinking: thinking.filter(|s| !s.trim().is_empty()),
                    })
                })
                .map_err(|e| format!("查询消息失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取消息失败: {}", e))?;

            Ok(messages)
        })
    }

    /// 按全局序号起点返回会话消息（增量索引用：只拉 `start_from` 之后的未索引部分）。
    ///
    /// 序号 = `ORDER BY created_at ASC, rowid ASC` 的数组下标，与索引侧 `chunk_index` 定义一致。
    pub fn get_session_messages_from(
        &self,
        session_id: &str,
        start_from: usize,
    ) -> Result<Vec<ChatMessage>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, session_id, role, content, token_count, created_at, tool_calls, thinking FROM chat_messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC LIMIT -1 OFFSET ?2",
                )
                .map_err(|e| format!("查询消息失败: {}", e))?;

            let messages = stmt
                .query_map(rusqlite::params![session_id, start_from as i64], |row| {
                    let id: String = row.get(0)?;
                    let session_id: String = row.get(1)?;
                    let role: String = row.get(2)?;
                    let content: String = row.get(3)?;
                    let token_count: i32 = row.get(4)?;
                    let created_at: u64 = row.get(5)?;
                    let tool_calls: Option<String> = row.get(6)?;
                    let thinking: Option<String> = row.get(7)?;

                    Ok(ChatMessage {
                        id,
                        session_id,
                        role,
                        content,
                        token_count,
                        created_at,
                        tool_calls: tool_calls.filter(|s| !s.trim().is_empty()),
                        thinking: thinking.filter(|s| !s.trim().is_empty()),
                    })
                })
                .map_err(|e| format!("查询消息失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取消息失败: {}", e))?;

            Ok(messages)
        })
    }

    /// 保存消息，同时更新会话的 message_count、token_usage、updated_at
    pub fn save_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        token_count: i32,
        tool_calls: Option<&str>,
        thinking: Option<&str>,
    ) -> Result<ChatMessage, String> {
        let _w = WriteTimer("save_message", Instant::now());
        let now = unix_timestamp_now();
        let id = Uuid::new_v4().to_string();

        // 单写事务（IMMEDIATE）：幂等筛查 + 插入 + 会话统计原子完成，串行写连接上执行
        self.pool.with_write_txn(|conn| {
            // 幂等筛查：用户消息重复提交（双击发送/网络重试）时，若该会话最后一条消息
            // 与本次提交同 role 同 content，直接返回已存在消息，避免重复入库与重复索引。
            // 仅针对 user 消息：assistant 消息由流式保存路径自身去重；AI 回复后用户重发
            // 相同内容（此时最后一条是 assistant）不受影响。
            if role == "user" {
                let last = conn.query_row(
                    "SELECT id, session_id, role, content, token_count, created_at, tool_calls, thinking FROM chat_messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid DESC LIMIT 1",
                    rusqlite::params![session_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i32>(4)?,
                            row.get::<_, u64>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, Option<String>>(7)?,
                        ))
                    },
                );
                if let Ok((last_id, last_sid, last_role, last_content, last_tokens, last_created, last_tools, last_thinking)) = last {
                    if last_role == role && last_content == content {
                        return Ok(ChatMessage {
                            id: last_id,
                            session_id: last_sid,
                            role: last_role,
                            content: last_content,
                            token_count: last_tokens,
                            created_at: last_created,
                            tool_calls: last_tools.filter(|s| !s.trim().is_empty()),
                            thinking: last_thinking.filter(|s| !s.trim().is_empty()),
                        });
                    }
                }
            }

            // 验证会话存在
            let session_exists: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get::<_, i32>(0),
                )
                .map(|count| count > 0)
                .map_err(|e| format!("验证会话失败: {}", e))?;

            if !session_exists {
                return Err("会话不存在".to_string());
            }

            // 插入消息
            conn.execute(
                "INSERT INTO chat_messages (id, session_id, role, content, token_count, created_at, tool_calls, thinking) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![id, session_id, role, content, token_count, now, tool_calls.unwrap_or(""), thinking.unwrap_or("")],
            )
            .map_err(|e| format!("保存消息失败: {}", e))?;

            // 更新会话统计
            conn.execute(
                "UPDATE chat_sessions SET message_count = message_count + 1, token_usage = token_usage + ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![token_count.max(0) as u32, now, session_id],
            )
            .map_err(|e| format!("更新会话统计失败: {}", e))?;

            Ok(ChatMessage {
                id,
                session_id: session_id.to_string(),
                role: role.to_string(),
                content: content.to_string(),
                token_count,
                created_at: now,
                tool_calls: tool_calls.map(|s| s.to_string()),
                thinking: thinking.map(|s| s.to_string()),
            })
        })
    }

    /// 从源会话的指定消息序号处派生分支会话（P1-11）。
    ///
    /// 复制源会话前 `message_seq` 条消息到新会话（含 tool_calls 与引用来源，
    /// source 重映射到新 message id），新会话 `parent_id=源会话 id`、
    /// `branch_point=message_seq`；分支点之后的消息不复制——用户从该点改写
    /// 重发，对齐 Pi `/fork` 语义。
    pub fn fork_session(
        &self,
        source_session_id: &str,
        message_seq: usize,
        title: &str,
    ) -> Result<ChatSession, String> {
        use std::collections::HashMap;
        let _w = WriteTimer("fork_session", Instant::now());

        let now = unix_timestamp_now();
        let new_id = Uuid::new_v4().to_string();

        // 单写事务（IMMEDIATE）
        self.pool.with_write_txn(|conn| {
            // 源会话类型（分支继承类型）
            let source_type: String = conn
                .query_row(
                    "SELECT type FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![source_session_id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("读取源会话失败: {}", e))?;

            // 新建分支会话（parent_id/branch_point 记录来源）
            conn.execute(
                "INSERT INTO chat_sessions (id, title, created_at, updated_at, favorite, message_count, token_usage, type, parent_id, branch_point)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, 0, ?6, ?7, ?8)",
                rusqlite::params![
                    new_id, title, now, now, message_seq as i64, source_type, source_session_id,
                    message_seq as i64
                ],
            )
            .map_err(|e| format!("创建分支会话失败: {}", e))?;

            // 复制源会话前 message_seq 条消息（id 重生成，保留其余字段）
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, role, content, token_count, created_at, tool_calls
                     FROM chat_messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC LIMIT ?2",
                )
                .map_err(|e| format!("查询源消息失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![source_session_id, message_seq as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i32>(3)?,
                        row.get::<_, u64>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(|e| format!("查询源消息失败: {}", e))?;

            let mut id_map: HashMap<String, String> = HashMap::new();
            let mut count: i64 = 0;
            for row in rows {
                let (old_id, role, content, token_count, created_at, tool_calls) =
                    row.map_err(|e| e.to_string())?;
                let new_msg_id = Uuid::new_v4().to_string();
                conn.execute(
                    "INSERT INTO chat_messages (id, session_id, role, content, token_count, created_at, tool_calls)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![new_msg_id, new_id, role, content, token_count, created_at, tool_calls],
                )
                .map_err(|e| format!("复制消息失败: {}", e))?;
                id_map.insert(old_id, new_msg_id);
                count += 1;
            }

            // 复制引用来源（chat_message_sources 按旧 message_id 重映射到新消息）
            for (old_msg_id, new_msg_id) in &id_map {
                let mut src_stmt = conn
                    .prepare_cached(
                        "SELECT doc_name, score, snippet, path_json, source_json
                         FROM chat_message_sources WHERE message_id = ?1",
                    )
                    .map_err(|e| format!("查询引用来源失败: {}", e))?;
                let sources = src_stmt
                    .query_map(rusqlite::params![old_msg_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, f32>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                        ))
                    })
                    .map_err(|e| format!("查询引用来源失败: {}", e))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                for (doc_name, score, snippet, path_json, source_json) in sources {
                    conn.execute(
                        "INSERT INTO chat_message_sources (id, message_id, doc_name, score, snippet, path_json, source_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        rusqlite::params![
                            Uuid::new_v4().to_string(),
                            new_msg_id,
                            doc_name,
                            score,
                            snippet,
                            path_json.unwrap_or_default(),
                            source_json.unwrap_or_default()
                        ],
                    )
                    .map_err(|e| format!("复制引用来源失败: {}", e))?;
                }
            }

            conn.execute(
                "UPDATE chat_sessions SET message_count = ?1 WHERE id = ?2",
                rusqlite::params![count, new_id],
            )
            .map_err(|e| format!("更新分支会话统计失败: {}", e))?;

            Ok(ChatSession {
                id: new_id,
                title: title.to_string(),
                created_at: now,
                updated_at: now,
                favorite: false,
                message_count: count as u32,
                token_usage: 0,
                month_group: unix_timestamp_to_year_month(now),
                r#type: source_type,
            })
        })
    }

    /// 读取会话的上下文压缩检查点 JSON（P0-5）。
    ///
    /// 返回 `Ok(None)` 表示尚无检查点（首次压缩或旧数据）。
    pub fn get_compaction_state(&self, session_id: &str) -> Result<Option<String>, String> {
        self.pool.with_read(|conn| {
            let raw: String = conn
                .query_row(
                    "SELECT compaction_state FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("读取压缩检查点失败: {}", e))?;
            if raw.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(raw))
            }
        })
    }

    /// 写入会话的上下文压缩检查点 JSON（P0-5）。
    pub fn set_compaction_state(&self, session_id: &str, state_json: &str) -> Result<(), String> {
        let _w = WriteTimer("set_compaction_state", Instant::now());
        self.pool.with_write(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET compaction_state = ?1 WHERE id = ?2",
                rusqlite::params![state_json, session_id],
            )
            .map_err(|e| format!("写入压缩检查点失败: {}", e))?;
            Ok(())
        })
    }

    /// 覆盖会话事件日志（v3 事件溯源写路径；按会话全量替换，单事务原子）。
    ///
    /// `events` 为 `(seq, &SessionEvent)` 对；`payload` 序列化完整事件（无损 JSON），
    /// `event_type` 为判别名（`SessionEvent::type_name`）供索引/查询。
    ///
    /// 语义说明（B4 修复）：**全量删除后插入**而非按 seq REPLACE——前端按上下文预算
    /// 裁剪历史后重发，若按 seq 增量 REPLACE 会残留上一版窗口的高 seq 旧事件，造成
    /// 日志混杂；全量替换保证事件日志 = 本次请求实际发送/产生的窗口（裁剪历史 + 新轮）。
    /// 读路径（回放）与前端裁剪契约冲突，暂以 legacy chat_messages 为 UI 数据源，
    /// 事件日志作为「本请求窗口审计 + 未来迁移数据」，见 B4 决策注释。
    pub fn upsert_session_events(
        &self,
        session_id: &str,
        events: &[(u64, &crate::core::r#loop::SessionEvent)],
    ) -> Result<(), String> {
        let now = unix_timestamp_now();
        self.pool.with_write_txn(|conn| {
            conn.execute("DELETE FROM session_events WHERE session_id = ?1", rusqlite::params![session_id])
                .map_err(|e| format!("清理旧会话事件失败: {}", e))?;
            if events.is_empty() {
                return Ok(());
            }
            let mut stmt = conn
                .prepare(
                    "INSERT INTO session_events (session_id, seq, event_type, payload, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| format!("准备会话事件写入失败: {}", e))?;
            for (seq, ev) in events {
                let payload =
                    serde_json::to_string(ev).map_err(|e| format!("序列化会话事件失败: {}", e))?;
                stmt.execute(rusqlite::params![
                    session_id,
                    seq,
                    ev.type_name(),
                    payload,
                    now
                ])
                .map_err(|e| format!("写入会话事件失败: {}", e))?;
            }
            Ok(())
        })
    }

    /// 追加会话事件（append-only）：只写比库内最大 seq 更新的事件，绝不删除历史。
    /// 这是 v3 事件日志的正式写路径；`upsert_session_events` 仅保留给旧数据迁移/测试。
    pub fn append_session_events(
        &self,
        session_id: &str,
        events: &[(u64, &crate::core::r#loop::SessionEvent)],
    ) -> Result<(), String> {
        if events.is_empty() {
            return Ok(());
        }
        let now = unix_timestamp_now();
        self.pool.with_write_txn(|conn| {
            let max_seq: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), -1) FROM session_events WHERE session_id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("读取会话事件最大 seq 失败: {}", e))?;
            let mut stmt = conn
                .prepare(
                    "INSERT OR IGNORE INTO session_events (session_id, seq, event_type, payload, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| format!("准备会话事件追加失败: {}", e))?;
            for (seq, ev) in events {
                if (*seq as i64) <= max_seq {
                    continue;
                }
                let payload =
                    serde_json::to_string(ev).map_err(|e| format!("序列化会话事件失败: {}", e))?;
                stmt.execute(rusqlite::params![
                    session_id,
                    seq,
                    ev.type_name(),
                    payload,
                    now
                ])
                .map_err(|e| format!("追加会话事件失败: {}", e))?;
            }
            Ok(())
        })
    }

    /// 保存一条 Agent 评测结果（P1-10；失败不应影响主流程，调用方可忽略错误）。
    pub fn save_eval_outcome(
        &self,
        session_id: &str,
        scenario: &str,
        passed: bool,
        detail: &str,
    ) -> Result<(), String> {
        let now = unix_timestamp_now();
        let id = Uuid::new_v4().to_string();
        self.pool.with_write_txn(|conn| {
            conn.execute(
                "INSERT INTO agent_eval_runs (id, session_id, scenario, passed, detail, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, session_id, scenario, passed as i32, detail, now],
            )
            .map_err(|e| format!("写入评测结果失败: {}", e))?;
            // 保守 TTL：2 年 / 5 万行，避免评测历史无限增长。
            let cutoff = now.saturating_sub((EVAL_RETENTION_DAYS * 86_400) as u64 * 1000) as i64;
            let _ = conn.execute(
                "DELETE FROM agent_eval_runs WHERE created_at < ?1",
                rusqlite::params![cutoff],
            );
            let _ = conn.execute(
                "DELETE FROM agent_eval_runs WHERE id NOT IN (
                    SELECT id FROM agent_eval_runs ORDER BY created_at DESC LIMIT ?1
                 )",
                rusqlite::params![EVAL_MAX_ROWS],
            );
            Ok(())
        })
    }

    /// 最近的评测结果（时间倒序）。
    pub fn recent_eval_outcomes(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String, bool, String, i64)>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, scenario, passed, detail, created_at
                     FROM agent_eval_runs ORDER BY created_at DESC LIMIT ?1",
                )
                .map_err(|e| format!("准备评测查询失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![limit as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)? != 0,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| format!("查询评测结果失败: {}", e))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取评测结果失败: {}", e))
        })
    }

    // ─── 子代理任务账本（Agent 控制台） ──────────────────────────────

    fn map_subagent_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SubagentRecord> {
        Ok(SubagentRecord {
            id: row.get(0)?,
            title: row.get(1)?,
            task: row.get(2)?,
            mode: row.get(3)?,
            summary: row.get(4)?,
            turns_used: row.get::<_, i64>(5)?.max(0) as u32,
            status: row.get(6)?,
            session_id: row.get(7)?,
            dir_path: row.get(8)?,
            parent_id: row.get(9)?,
            created_at: row.get::<_, i64>(10)?.max(0) as u64,
            updated_at: row.get::<_, i64>(11)?.max(0) as u64,
            finished_at: row.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64),
        })
    }

    fn session_exists(conn: &Connection, session_id: &str) -> Result<bool, String> {
        let exists: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id = ?1)",
                rusqlite::params![session_id],
                |row| row.get(0),
            )
            .map_err(|e| format!("检查会话存在失败: {}", e))?;
        Ok(exists != 0)
    }

    fn write_subagent_task(conn: &Connection, record: &SubagentRecord) -> Result<(), String> {
        conn.execute(
            "INSERT INTO agent_subagent_tasks
                (id, session_id, dir_path, parent_id, title, task_prompt, mode, status,
                 summary, turns_used, created_at, updated_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET
                session_id = excluded.session_id,
                dir_path = excluded.dir_path,
                parent_id = excluded.parent_id,
                title = excluded.title,
                task_prompt = excluded.task_prompt,
                mode = excluded.mode,
                status = excluded.status,
                summary = excluded.summary,
                turns_used = excluded.turns_used,
                updated_at = excluded.updated_at,
                finished_at = excluded.finished_at",
            rusqlite::params![
                record.id,
                record.session_id,
                record.dir_path,
                record.parent_id,
                record.title,
                record.task,
                record.mode,
                record.status,
                record.summary,
                record.turns_used as i64,
                record.created_at as i64,
                record.updated_at as i64,
                record.finished_at.map(|v| v as i64),
            ],
        )
        .map_err(|e| format!("写入子代理任务失败: {}", e))?;
        Ok(())
    }

    fn prune_subagent_tasks(conn: &Connection, session_id: &str) -> Result<(), String> {
        let ids: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id FROM agent_subagent_tasks
                      WHERE session_id = ?1 AND status != 'running'
                      ORDER BY updated_at DESC, id DESC",
                )
                .map_err(|e| format!("准备子代理任务保留查询失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![session_id], |row| row.get::<_, String>(0))
                .map_err(|e| format!("查询子代理任务保留失败: {}", e))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取子代理任务保留失败: {}", e))?
        };
        for id in ids
            .into_iter()
            .skip(MAX_SUBAGENT_TASKS_PER_SESSION as usize)
        {
            conn.execute(
                "DELETE FROM agent_subagent_events WHERE subagent_id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理过期子代理事件失败: {}", e))?;
            conn.execute(
                "DELETE FROM agent_subagent_tasks WHERE id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("清理过期子代理任务失败: {}", e))?;
        }
        Ok(())
    }

    fn encode_subagent_events(
        events: &[PersistedEvent],
    ) -> Result<(Vec<u8>, usize, usize), String> {
        let raw = serde_json::to_vec(events)
            .map_err(|e| format!("序列化子代理事件失败: {}", e))?;
        if raw.len() > SUBAGENT_EVENT_RAW_CAP {
            return Err(format!(
                "子代理事件原始体积 {} 超过上限 {}",
                raw.len(),
                SUBAGENT_EVENT_RAW_CAP
            ));
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&raw)
            .map_err(|e| format!("压缩子代理事件失败: {}", e))?;
        let payload = encoder
            .finish()
            .map_err(|e| format!("完成子代理事件压缩失败: {}", e))?;
        if payload.len() > SUBAGENT_EVENT_GZIP_CAP {
            return Err(format!(
                "子代理事件压缩体积 {} 超过上限 {}",
                payload.len(),
                SUBAGENT_EVENT_GZIP_CAP
            ));
        }
        let gzip_len = payload.len();
        Ok((payload, raw.len(), gzip_len))
    }

    fn decode_subagent_events(
        encoding: &str,
        payload: &[u8],
    ) -> Result<Vec<PersistedEvent>, String> {
        if encoding != "gzip+json" {
            return Err(format!("不支持的子代理事件编码: {}", encoding));
        }
        let mut decoder = GzDecoder::new(payload);
        let mut raw = Vec::new();
        decoder
            .by_ref()
            .take((SUBAGENT_EVENT_RAW_CAP + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|e| format!("解压子代理事件失败: {}", e))?;
        if raw.len() > SUBAGENT_EVENT_RAW_CAP {
            return Err("子代理事件解压后超过安全上限".to_string());
        }
        serde_json::from_slice(&raw)
            .map_err(|e| format!("反序列化子代理事件失败: {}", e))
    }

    fn trim_subagent_event_budget(conn: &Connection, session_id: &str) -> Result<(), String> {
        let mut total: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(e.gzip_bytes), 0)
                   FROM agent_subagent_events e
                   JOIN agent_subagent_tasks t ON t.id = e.subagent_id
                  WHERE t.session_id = ?1",
                rusqlite::params![session_id],
                |row| row.get(0),
            )
            .map_err(|e| format!("统计子代理事件体积失败: {}", e))?;
        if total <= SUBAGENT_EVENT_SESSION_CAP {
            return Ok(());
        }
        let candidates: Vec<(String, i64)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT e.subagent_id, e.gzip_bytes
                       FROM agent_subagent_events e
                       JOIN agent_subagent_tasks t ON t.id = e.subagent_id
                      WHERE t.session_id = ?1 AND t.status != 'running'
                      ORDER BY t.updated_at ASC, e.subagent_id ASC",
                )
                .map_err(|e| format!("准备子代理事件预算查询失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![session_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|e| format!("查询子代理事件预算失败: {}", e))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取子代理事件预算失败: {}", e))?
        };
        for (id, bytes) in candidates {
            if total <= SUBAGENT_EVENT_SESSION_CAP {
                break;
            }
            conn.execute(
                "DELETE FROM agent_subagent_events WHERE subagent_id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("淘汰子代理事件快照失败: {}", e))?;
            conn.execute(
                "UPDATE agent_subagent_tasks SET continuation_mode = 'summary' WHERE id = ?1",
                rusqlite::params![id],
            )
            .map_err(|e| format!("降级子代理续跑模式失败: {}", e))?;
            total -= bytes.max(0);
        }
        Ok(())
    }

    /// 写入/更新一条 running 任务快照（开始执行时调用；收尾写入走 finalize）。
    pub fn upsert_subagent_task(&self, record: &SubagentRecord) -> Result<(), String> {
        if record.session_id.trim().is_empty() {
            return Ok(());
        }
        self.pool.with_write_txn(|conn| {
            if !Self::session_exists(conn, &record.session_id)? {
                return Ok(());
            }
            Self::write_subagent_task(conn, record)?;
            Self::prune_subagent_tasks(conn, &record.session_id)?;
            Ok(())
        })
    }

    /// 收尾事务：任务终态 + 可选事件快照 + 保留/预算裁剪一起提交，避免半写状态。
    pub fn finalize_subagent_task(
        &self,
        record: &SubagentRecord,
        events: Option<&[PersistedEvent]>,
    ) -> Result<(), String> {
        if record.session_id.trim().is_empty() {
            return Ok(());
        }
        let encoded = events.and_then(|evs| match Self::encode_subagent_events(evs) {
            Ok((payload, raw, gzip)) => Some((payload, raw, gzip)),
            Err(e) => {
                log::warn!(
                    "[subagent] 事件快照不落库，续跑降级为摘要 task={} err={}",
                    record.id,
                    e
                );
                None
            }
        });
        let now = (unix_timestamp_now() / 1000) as i64;
        self.pool.with_write_txn(|conn| {
            if !Self::session_exists(conn, &record.session_id)? {
                return Ok(());
            }
            Self::write_subagent_task(conn, record)?;
            let continuation_mode = if let Some((payload, raw, gzip)) = encoded.as_ref() {
                conn.execute(
                    "INSERT INTO agent_subagent_events
                        (subagent_id, encoding, payload, raw_bytes, gzip_bytes, created_at)
                     VALUES (?1, 'gzip+json', ?2, ?3, ?4, ?5)
                     ON CONFLICT(subagent_id) DO UPDATE SET
                        encoding = excluded.encoding,
                        payload = excluded.payload,
                        raw_bytes = excluded.raw_bytes,
                        gzip_bytes = excluded.gzip_bytes,
                        created_at = excluded.created_at",
                    rusqlite::params![record.id, payload, *raw as i64, *gzip as i64, now],
                )
                .map_err(|e| format!("写入子代理续跑事件失败: {}", e))?;
                "events"
            } else {
                conn.execute(
                    "DELETE FROM agent_subagent_events WHERE subagent_id = ?1",
                    rusqlite::params![record.id],
                )
                .map_err(|e| format!("清理子代理续跑事件失败: {}", e))?;
                "summary"
            };
            conn.execute(
                "UPDATE agent_subagent_tasks SET continuation_mode = ?1 WHERE id = ?2",
                rusqlite::params![continuation_mode, record.id],
            )
            .map_err(|e| format!("更新子代理续跑模式失败: {}", e))?;
            Self::trim_subagent_event_budget(conn, &record.session_id)?;
            Self::prune_subagent_tasks(conn, &record.session_id)?;
            Ok(())
        })
    }

    pub fn mark_subagent_task_interrupted(&self, id: &str, now_secs: u64) -> Result<bool, String> {
        self.pool.with_write_txn(|conn| {
            let affected = conn
                .execute(
                    "UPDATE agent_subagent_tasks
                        SET status = 'interrupted',
                            updated_at = ?1,
                            finished_at = COALESCE(finished_at, ?1)
                      WHERE id = ?2 AND status = 'running'",
                    rusqlite::params![now_secs as i64, id],
                )
                .map_err(|e| format!("更新子代理中断状态失败: {}", e))?;
            Ok(affected > 0)
        })
    }

    /// 控制台任务页：按会话读取持久化任务（不含完整输出）。
    pub fn list_subagent_tasks(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<SubagentRecord>, String> {
        let limit = limit.clamp(1, MAX_SUBAGENT_TASKS_PER_SESSION as usize) as i64;
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, title, task_prompt, mode, summary, turns_used, status,
                            session_id, dir_path, parent_id, created_at, updated_at, finished_at
                       FROM agent_subagent_tasks
                      WHERE session_id = ?1
                      ORDER BY updated_at DESC, id DESC
                      LIMIT ?2",
                )
                .map_err(|e| format!("准备子代理任务列表查询失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![session_id, limit], |row| {
                    Self::map_subagent_row(row)
                })
                .map_err(|e| format!("查询子代理任务列表失败: {}", e))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取子代理任务列表失败: {}", e))
        })
    }

    pub fn get_subagent_task(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Option<SubagentRecord>, String> {
        self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT id, title, task_prompt, mode, summary, turns_used, status,
                        session_id, dir_path, parent_id, created_at, updated_at, finished_at
                   FROM agent_subagent_tasks
                  WHERE session_id = ?1 AND id = ?2",
                rusqlite::params![session_id, id],
                Self::map_subagent_row,
            )
            .optional()
            .map_err(|e| format!("读取子代理任务失败: {}", e))
        })
    }

    /// 读取续跑事件快照；缺失/损坏时调用方降级为摘要续跑。
    pub fn load_subagent_events(&self, id: &str) -> Result<Option<Vec<PersistedEvent>>, String> {
        let row: Option<(String, Vec<u8>)> = self.pool.with_read(|conn| {
            conn.query_row(
                "SELECT encoding, payload FROM agent_subagent_events WHERE subagent_id = ?1",
                rusqlite::params![id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(|e| format!("读取子代理事件快照失败: {}", e))
        })?;
        match row {
            Some((encoding, payload)) => Self::decode_subagent_events(&encoding, &payload).map(Some),
            None => Ok(None),
        }
    }

    /// 读取会话事件日志（按 seq 升序；无记录返回空）。
    pub fn load_session_events(
        &self,
        session_id: &str,
    ) -> Result<Vec<(u64, crate::core::r#loop::SessionEvent)>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, payload FROM session_events WHERE session_id = ?1 ORDER BY seq ASC",
                )
                .map_err(|e| format!("准备会话事件读取失败: {}", e))?;
            let rows = stmt
                .query_map(rusqlite::params![session_id], |row| {
                    Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| format!("读取会话事件失败: {}", e))?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, payload) = row.map_err(|e| format!("读取会话事件行失败: {}", e))?;
                let ev = serde_json::from_str(&payload)
                    .map_err(|e| format!("反序列化会话事件失败: {}", e))?;
                out.push((seq, ev));
            }
            Ok(out)
        })
    }

    /// 仅读取该会话最近一条 “计划已变更” 事件（R-26：控制台轮询不再全量加载事件日志）。
    pub fn latest_plan_json(&self, session_id: &str) -> Result<Option<String>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT payload FROM session_events
                     WHERE session_id = ?1 AND event_type = 'plan_changed'
                     ORDER BY seq DESC LIMIT 1",
                )
                .map_err(|e| format!("准备最新计划读取失败: {}", e))?;
            let mut rows = stmt
                .query(rusqlite::params![session_id])
                .map_err(|e| format!("读取最新计划失败: {}", e))?;
            match rows
                .next()
                .map_err(|e| format!("读取最新计划行失败: {}", e))?
            {
                Some(row) => {
                    let payload: String = row
                        .get(0)
                        .map_err(|e| format!("读取最新计划负载失败: {}", e))?;
                    let ev: crate::core::r#loop::SessionEvent = serde_json::from_str(&payload)
                        .map_err(|e| format!("反序列化最新计划事件失败: {}", e))?;
                    Ok(match ev {
                        crate::core::r#loop::SessionEvent::PlanChanged { plan_json } => {
                            Some(plan_json)
                        }
                        _ => None,
                    })
                }
                None => Ok(None),
            }
        })
    }

    /// 清空会话事件日志（B4：chat_session_clear_messages 配套；防残留旧轮次事件）。
    pub fn clear_session_events(&self, session_id: &str) -> Result<(), String> {
        self.pool.with_write_txn(|conn| {
            conn.execute(
                "DELETE FROM session_events WHERE session_id = ?1",
                rusqlite::params![session_id],
            )
            .map_err(|e| format!("清理会话事件失败: {}", e))?;
            Ok(())
        })
    }

    /// 清空会话的所有消息，重置 message_count 和 token_usage
    pub fn clear_session_messages(&self, session_id: &str) -> Result<(), String> {
        let _w = WriteTimer("clear_session_messages", Instant::now());
        let now = unix_timestamp_now();

        // 单写事务（IMMEDIATE）
        self.pool.with_write_txn(|conn| {
            conn.execute(
                "DELETE FROM chat_messages WHERE session_id = ?1",
                rusqlite::params![session_id],
            )
            .map_err(|e| format!("清空消息失败: {}", e))?;

            conn.execute(
                "UPDATE chat_sessions SET message_count = 0, token_usage = 0, updated_at = ?1 WHERE id = ?2",
                rusqlite::params![now, session_id],
            )
            .map_err(|e| format!("重置会话统计失败: {}", e))?;

            // 同步重置已索引入数，避免 chat_session_index_current 去重判断永久不匹配
            let indexed_key = format!("indexed_msg_count_{}", session_id);
            conn.execute(
                "DELETE FROM chat_config WHERE key = ?1",
                rusqlite::params![indexed_key],
            )
            .map_err(|e| format!("重置已索引入数失败: {}", e))?;

            Ok(())
        })?;

        log::info!("[chat_store] 清空会话 {} 的消息", session_id);
        Ok(())
    }

    /// 删除指定消息（本轮对话删除）：删除 chat_messages 与引用来源，
    /// 回退会话统计（message_count / token_usage），并重置增量索引游标
    /// （下次 chat_session_index_current 对该会话全量重建，保证索引一致）。
    pub fn delete_messages(&self, session_id: &str, ids: &[String]) -> Result<(), String> {
        let _w = WriteTimer("delete_messages", Instant::now());
        if ids.is_empty() {
            return Ok(());
        }
        let now = unix_timestamp_now();

        // 单写事务（IMMEDIATE）
        let deleted = self.pool.with_write_txn(|conn| {
            let placeholders: Vec<&str> = ids.iter().map(|_| "?").collect();
            let ph = placeholders.join(",");
            // 参数构造 helper：prefix 为固定前置参数（如 session_id），再拼接 ids；
            // 返回 owned Vec（Box<dyn ToSql> 实现 ToSql），由 params_from_iter 消费。
            let build_params = |prefix: &[&str]| {
                let mut params: Vec<Box<dyn rusqlite::ToSql>> = prefix.iter().map(|p| Box::new(p.to_string()) as Box<dyn rusqlite::ToSql>).collect();
                for id in ids {
                    params.push(Box::new(id.clone()));
                }
                params
            };

            // 1. 被删消息的 token 总和（用于回退 token_usage；重复 id 由 IN 去重自然处理）
            let removed_tokens: i64 = conn
                .query_row(
                    &format!(
                        "SELECT COALESCE(SUM(token_count), 0) FROM chat_messages WHERE session_id = ?1 AND id IN ({})",
                        ph
                    ),
                    rusqlite::params_from_iter(build_params(&[session_id])),
                    |row| row.get(0),
                )
                .map_err(|e| format!("查询被删消息 token 失败: {}", e))?;

            // 2. 删除消息的引用来源（无需 session 过滤，message_id 全局唯一）
            conn.execute(
                &format!("DELETE FROM chat_message_sources WHERE message_id IN ({})", ph),
                rusqlite::params_from_iter(ids.iter().map(|s| s.as_str())),
            )
            .map_err(|e| format!("删除引用来源失败: {}", e))?;

            // 3. 删除消息
            let deleted: usize = conn
                .execute(
                    &format!(
                        "DELETE FROM chat_messages WHERE session_id = ?1 AND id IN ({})",
                        ph
                    ),
                    rusqlite::params_from_iter(build_params(&[session_id])),
                )
                .map_err(|e| format!("删除消息失败: {}", e))?;

            if deleted == 0 {
                return Ok(0);
            }

            // 4. 回退会话统计（删除数含重复 id 时按实际删除行数为准）
            conn.execute(
                "UPDATE chat_sessions SET message_count = MAX(0, message_count - ?1), token_usage = MAX(0, token_usage - ?2), updated_at = ?3 WHERE id = ?4",
                rusqlite::params![deleted as i64, removed_tokens.max(0), now, session_id],
            )
            .map_err(|e| format!("回退会话统计失败: {}", e))?;

            // 5. 重置增量索引游标（删除后全量重建，避免索引计数与实际消息数失配）
            let indexed_key = format!("indexed_msg_count_{}", session_id);
            conn.execute(
                "DELETE FROM chat_config WHERE key = ?1",
                rusqlite::params![indexed_key],
            )
            .map_err(|e| format!("重置已索引入数失败: {}", e))?;

            Ok(deleted)
        })?;
        log::info!("[chat_store] 删除会话 {} 的 {} 条消息", session_id, deleted);
        Ok(())
    }

    /// 保存消息的引用来源（Agent 模式）
    /// 先删除该 message_id 下已有的 sources，再插入新的，保证幂等。
    pub fn save_message_sources(
        &self,
        message_id: &str,
        sources: &[ChatMessageSource],
    ) -> Result<(), String> {
        let _w = WriteTimer("save_message_sources", Instant::now());

        // 单写事务（IMMEDIATE）：先删后插，保证幂等
        self.pool.with_write_txn(|conn| {
            // 先删除已有 sources（保证幂等，避免重复调用产生脏数据）
            conn.execute(
                "DELETE FROM chat_message_sources WHERE message_id = ?1",
                rusqlite::params![message_id],
            )
            .map_err(|e| format!("清理旧引用来源失败: {}", e))?;

            for src in sources {
                let source_json = src
                    .source
                    .as_ref()
                    .and_then(|source| serde_json::to_string(source).ok())
                    .unwrap_or_default();
                conn.execute(
                    "INSERT INTO chat_message_sources (id, message_id, doc_name, score, snippet, path_json, source_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![src.id, message_id, src.doc_name, src.score, src.snippet, src.path_json.as_deref().unwrap_or(""), source_json],
                )
                .map_err(|e| format!("保存引用来源失败: {}", e))?;
            }
            Ok(())
        })
    }

    /// 获取指定消息的所有引用来源
    pub fn get_message_sources(&self, message_id: &str) -> Result<Vec<ChatMessageSource>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, message_id, doc_name, score, snippet, path_json, source_json FROM chat_message_sources WHERE message_id = ?1 ORDER BY score DESC",
                )
                .map_err(|e| format!("查询引用来源失败: {}", e))?;

            let sources = stmt
                .query_map(rusqlite::params![message_id], |row| {
                    let id: String = row.get(0)?;
                    let message_id: String = row.get(1)?;
                    let doc_name: String = row.get(2)?;
                    let score: f32 = row.get(3)?;
                    let snippet: String = row.get(4)?;
                    let path_json: String = row.get(5)?;
                    let source_json: Option<String> = row.get(6)?;

                    Ok(ChatMessageSource {
                        id,
                        message_id,
                        doc_name,
                        score,
                        snippet,
                        path_json: if path_json.is_empty() { None } else { Some(path_json) },
                        source: source_from_json(source_json),
                    })
                })
                .map_err(|e| format!("查询引用来源失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取引用来源失败: {}", e))?;

            Ok(sources)
        })
    }

    /// 批量获取多条消息的引用来源，按 message_id 分组
    pub fn get_messages_sources(&self, message_ids: &[String]) -> Result<std::collections::HashMap<String, Vec<ChatMessageSource>>, String> {
        if message_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        // 构建占位符
        let placeholders: Vec<String> = message_ids.iter().enumerate().map(|(i, _)| format!("?{}", i + 1)).collect();
        let sql = format!(
            "SELECT id, message_id, doc_name, score, snippet, path_json, source_json FROM chat_message_sources WHERE message_id IN ({}) ORDER BY score DESC",
            placeholders.join(",")
        );

        self.pool.with_read(|conn| {
            // 动态 IN 子句随参数个数变化，SQL 文本逐条不同，无缓存复用价值（prepare_cached 会无限累积），用 prepare
            let mut stmt = conn.prepare(&sql).map_err(|e| format!("查询引用来源失败: {}", e))?;

            let params: Vec<&dyn rusqlite::types::ToSql> = message_ids.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();

            let mut result: std::collections::HashMap<String, Vec<ChatMessageSource>> = std::collections::HashMap::new();

            let rows = stmt
                .query_map(params.as_slice(), |row| {
                    let id: String = row.get(0)?;
                    let message_id: String = row.get(1)?;
                    let doc_name: String = row.get(2)?;
                    let score: f32 = row.get(3)?;
                    let snippet: String = row.get(4)?;
                    let path_json: String = row.get(5)?;
                    let source_json: Option<String> = row.get(6)?;
                    Ok(ChatMessageSource {
                        id,
                        message_id,
                        doc_name,
                        score,
                        snippet,
                        path_json: if path_json.is_empty() { None } else { Some(path_json) },
                        source: source_from_json(source_json),
                    })
                })
                .map_err(|e| format!("查询引用来源失败: {}", e))?;

            let sources = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取引用来源失败: {}", e))?;

            for src in sources {
                result.entry(src.message_id.clone()).or_default().push(src);
            }

            Ok(result)
        })
    }

    /// 混合搜索会话。
    ///
    /// **新架构**：向量检索由 `Indexer::search_chat_sessions` 完成
    /// （查询预索引的 `chat_vectors`，只需 1 次 query embedding）。
    /// 本方法负责 SQL LIKE 文本匹配 + 根据 Indexer 返回的 session_id 组装最终结果。
    ///
    /// - `indexer_hits`: Indexer 向量检索返回的 `(session_id, score, matched_text)` 列表
    /// 会话树（P1-5）：返回所有会话的 parent/branch 关系与消息数。
    pub fn session_tree(&self) -> Result<Vec<crate::core::SessionTreeNode>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, title, COALESCE(parent_id, ''), COALESCE(branch_point, 0),
                            updated_at, message_count
                     FROM chat_sessions ORDER BY updated_at DESC",
                )
                .map_err(|e| format!("准备会话树查询失败: {}", e))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(crate::core::SessionTreeNode {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        parent_id: row.get(2)?,
                        branch_point: row.get::<_, i64>(3)? as u32,
                        updated_at: row.get(4)?,
                        message_count: row.get(5)?,
                        branch_summary: String::new(),
                    })
                })
                .map_err(|e| format!("查询会话树失败: {}", e))?;
            let mut nodes = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取会话树失败: {}", e))?;
            let mut msg_stmt = conn
                .prepare(
                    "SELECT substr(content, 1, 240) FROM chat_messages
                     WHERE session_id = ?1
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 1 OFFSET ?2",
                )
                .map_err(|e| format!("准备分支摘要查询失败: {}", e))?;
            for node in &mut nodes {
                let offset = node.branch_point.saturating_sub(1) as i64;
                node.branch_summary = msg_stmt
                    .query_row(rusqlite::params![node.id, offset], |row| row.get(0))
                    .unwrap_or_default();
            }
            Ok(nodes)
        })
    }

    /// 搜索会话（关键词 LIKE + Indexer 向量命中混合）。
    pub fn search_sessions(
        &self,
        query_text: &str,
        indexer_hits: &[(String, f32, String)],
    ) -> Result<Vec<ChatSessionSearchResult>, String> {
        if query_text.trim().is_empty() && indexer_hits.is_empty() {
            return Ok(Vec::new());
        }

        self.pool.with_read(|conn| {
            // 1. SQL LIKE 模糊查询（标题 + 消息内容），获取文本匹配的 session_id 集合
            let mut like_session_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut like_snippets: std::collections::HashMap<String, String> = std::collections::HashMap::new();

            if !query_text.trim().is_empty() {
                // 标题匹配
                let like_pattern = format!("%{}%", query_text.replace('%', "\\%").replace('_', "\\_"));
                let mut title_stmt = conn
                    .prepare_cached("SELECT id, title FROM chat_sessions WHERE LOWER(title) LIKE LOWER(?1) ESCAPE '\\'")
                    .map_err(|e| format!("查询会话标题失败: {}", e))?;
                let title_rows = title_stmt
                    .query_map(rusqlite::params![like_pattern], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|e| format!("查询会话标题失败: {}", e))?;
                for row in title_rows {
                    if let Ok((id, title)) = row {
                        like_session_ids.insert(id.clone());
                        like_snippets.insert(id, format!("[标题] {}", title));
                    }
                }

                // 消息内容匹配
                let mut msg_stmt = conn
                    .prepare_cached("SELECT DISTINCT session_id, content FROM chat_messages WHERE LOWER(content) LIKE LOWER(?1) ESCAPE '\\'")
                    .map_err(|e| format!("查询消息失败: {}", e))?;
                let msg_rows = msg_stmt
                    .query_map(rusqlite::params![like_pattern], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|e| format!("查询消息失败: {}", e))?;
                for row in msg_rows {
                    if let Ok((sid, content)) = row {
                        like_session_ids.insert(sid.clone());
                        let snippet = if content.len() > 100 {
                            let char_end = content.char_indices().take(100).last()
                                .map(|(i, c)| i + c.len_utf8())
                                .unwrap_or(content.len());
                            format!("{}...", &content[..char_end])
                        } else {
                            content
                        };
                        like_snippets.entry(sid).or_insert(snippet);
                    }
                }
            }

            // 2. 合并候选 session_id（LIKE 命中 + Indexer 命中）
            let mut candidate_ids: std::collections::HashSet<String> = like_session_ids.clone();
            for (sid, _, _) in indexer_hits {
                candidate_ids.insert(sid.clone());
            }

            if candidate_ids.is_empty() {
                return Ok(Vec::new());
            }

            // 3. 批量查询候选会话元信息
            let candidate_vec: Vec<String> = candidate_ids.into_iter().collect();
            let placeholders: Vec<String> = candidate_vec
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", i + 1))
                .collect();
            let sql = format!(
                "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type FROM chat_sessions WHERE id IN ({})",
                placeholders.join(",")
            );
            let params: Vec<&dyn rusqlite::types::ToSql> = candidate_vec
                .iter()
                .map(|s| s as &dyn rusqlite::types::ToSql)
                .collect();

            let mut stmt = conn.prepare(&sql).map_err(|e| format!("查询会话失败: {}", e))?;
            let sessions: Vec<ChatSession> = stmt
                .query_map(params.as_slice(), |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let created_at: u64 = row.get(2)?;
                    let updated_at: u64 = row.get(3)?;
                    let favorite: i32 = row.get(4)?;
                    let message_count: u32 = row.get(5)?;
                    let token_usage: u32 = row.get(6)?;
                    let r#type: String = row.get(7)?;
                    Ok(ChatSession {
                        id,
                        title,
                        created_at,
                        updated_at,
                        favorite: favorite != 0,
                        message_count,
                        token_usage,
                        month_group: unix_timestamp_to_year_month(created_at),
                        r#type,
                    })
                })
                .map_err(|e| format!("查询会话失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取会话失败: {}", e))?;

            let session_map: std::collections::HashMap<String, ChatSession> = sessions
                .into_iter()
                .map(|s| (s.id.clone(), s))
                .collect();

            // 4. 组装结果：LIKE 命中给基础分 0.05，Indexer 命中保留其 RRF score，取 max
            let indexer_score_map: std::collections::HashMap<String, (f32, String)> = indexer_hits
                .iter()
                .cloned()
                .map(|(sid, score, text)| (sid, (score, text)))
                .collect();

            let mut results: Vec<ChatSessionSearchResult> = Vec::new();
            for (sid, session) in &session_map {
                let like_hit = like_session_ids.contains(sid);
                let indexer_hit = indexer_score_map.get(sid);

                if !like_hit && indexer_hit.is_none() {
                    continue;
                }

                let (score, matched_content) = if let Some((idx_score, idx_text)) = indexer_hit {
                    // Indexer 命中：使用 RRF score，matched_text 用索引返回的内容
                    let idx_score = *idx_score;
                    let final_score = if like_hit { idx_score.max(0.05) } else { idx_score };
                    let content = like_snippets.get(sid).cloned().unwrap_or_else(|| idx_text.clone());
                    (final_score, content)
                } else {
                    // 仅 LIKE 命中：给基础分 0.05
                    let content = like_snippets.get(sid).cloned().unwrap_or_default();
                    (0.05, content)
                };

                results.push(ChatSessionSearchResult {
                    session: session.clone(),
                    score,
                    matched_content,
                });
            }

            // 按 score 降序排列（f32 无法直接 Ord，通过 partial_cmp 降序）
            results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));

            Ok(results)
        })
    }

    /// 根据 ID 获取单个会话
    pub fn get_session(&self, session_id: &str) -> Result<Option<ChatSession>, String> {
        self.pool.with_read(|conn| {
            let result = conn.query_row(
                "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type FROM chat_sessions WHERE id = ?1",
                rusqlite::params![session_id],
                |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let created_at: u64 = row.get(2)?;
                    let updated_at: u64 = row.get(3)?;
                    let favorite: i32 = row.get(4)?;
                    let message_count: u32 = row.get(5)?;
                    let token_usage: u32 = row.get(6)?;
                    let r#type: String = row.get(7)?;
                    Ok(ChatSession {
                        id,
                        title,
                        created_at,
                        updated_at,
                        favorite: favorite != 0,
                        message_count,
                        token_usage,
                        month_group: unix_timestamp_to_year_month(created_at),
                        r#type,
                    })
                },
            );
            match result {
                Ok(session) => Ok(Some(session)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(format!("查询会话失败: {}", e)),
            }
        })
    }

    /// 获取指定类型最近更新的会话（按 updated_at DESC），用于新建会话时索引上一个会话
    pub fn get_last_session_by_type(&self, session_type: &str) -> Result<Option<ChatSession>, String> {
        self.pool.with_read(|conn| {
            let result = conn.query_row(
                "SELECT id, title, created_at, updated_at, favorite, message_count, token_usage, type FROM chat_sessions WHERE type = ?1 ORDER BY updated_at DESC LIMIT 1",
                rusqlite::params![session_type],
                |row| {
                    let id: String = row.get(0)?;
                    let title: String = row.get(1)?;
                    let created_at: u64 = row.get(2)?;
                    let updated_at: u64 = row.get(3)?;
                    let favorite: i32 = row.get(4)?;
                    let message_count: u32 = row.get(5)?;
                    let token_usage: u32 = row.get(6)?;
                    let r#type: String = row.get(7)?;
                    Ok(ChatSession {
                        id,
                        title,
                        created_at,
                        updated_at,
                        favorite: favorite != 0,
                        message_count,
                        token_usage,
                        month_group: unix_timestamp_to_year_month(created_at),
                        r#type,
                    })
                },
            );
            match result {
                Ok(session) => Ok(Some(session)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(format!("查询会话失败: {}", e)),
            }
        })
    }

    /// 更新会话标题
    pub fn update_session_title(&self, id: &str, title: &str) -> Result<(), String> {
        // update_session_title 与 rename_session 语义相同
        self.rename_session(id, title)
    }

    /// 记录最后打开的会话（覆盖写入）
    pub fn set_last_session(&self, session_id: &str, mode: &str) -> Result<(), String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO chat_config (key, value) VALUES ('last_session', ?1)",
                rusqlite::params![serde_json::json!({"sessionId": session_id, "mode": mode}).to_string()],
            )
            .map_err(|e| format!("记录最后会话失败: {}", e))?;
            Ok(())
        })
    }

    /// 获取最后打开的会话，返回 (session_id, mode)
    pub fn get_last_session(&self) -> Result<Option<(String, String)>, String> {
        self.pool.with_read(|conn| {
            let result: Result<String, _> = conn.query_row(
                "SELECT value FROM chat_config WHERE key = 'last_session'",
                [],
                |row| row.get(0),
            );
            match result {
                Ok(json_str) => {
                    let val: serde_json::Value = serde_json::from_str(&json_str)
                        .map_err(|e| format!("解析最后会话数据失败: {}", e))?;
                    let session_id = val["sessionId"].as_str().unwrap_or("").to_string();
                    let mode = val["mode"].as_str().unwrap_or("normal").to_string();
                    if session_id.is_empty() {
                        Ok(None)
                    } else {
                        Ok(Some((session_id, mode)))
                    }
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(format!("查询最后会话失败: {}", e)),
            }
        })
    }

    /// 获取该会话已索引的消息条数（从 chat_config 读取，用于去重）
    pub fn get_indexed_message_count(&self, session_id: &str) -> Result<u32, String> {
        let key = format!("indexed_msg_count_{}", session_id);
        self.pool.with_read(|conn| {
            let result: Result<String, _> = conn.query_row(
                "SELECT value FROM chat_config WHERE key = ?1",
                rusqlite::params![key],
                |row| row.get(0),
            );
            match result {
                Ok(v) => v.parse::<u32>().map_err(|e| format!("解析已索引消息数失败: {}", e)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(0),
                Err(e) => Err(format!("查询已索引消息数失败: {}", e)),
            }
        })
    }

    /// 记录该会话已索引的消息条数（用于去重）
    pub fn set_indexed_message_count(&self, session_id: &str, count: u32) -> Result<(), String> {
        let key = format!("indexed_msg_count_{}", session_id);
        self.pool.with_write(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO chat_config (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, count.to_string()],
            )
            .map_err(|e| format!("记录已索引消息数失败: {}", e))?;
            Ok(())
        })
    }

    /// 获取会话索引进度：返回 `(已索引消息数, 实际消息数)`。
    ///
    /// 单次 DB 访问完成（增量索引的追平循环每轮调用一次），实际消息数读取的是
    /// `chat_sessions.message_count`（而非入参快照），保证索引期间新到达的消息
    /// 能被追平循环感知。游标键不存在（从未索引 / 已清空）按 0 处理。
    pub fn get_index_progress(&self, session_id: &str) -> Result<(u32, u32), String> {
        self.pool.with_read(|conn| {
            let total: u32 = conn
                .query_row(
                    "SELECT message_count FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("查询会话消息数失败: {}", e))?;

            let key = format!("indexed_msg_count_{}", session_id);
            let indexed: u32 = match conn.query_row(
                "SELECT value FROM chat_config WHERE key = ?1",
                rusqlite::params![key],
                |row| row.get::<_, String>(0),
            ) {
                Ok(v) => v
                    .parse::<u32>()
                    .map_err(|e| format!("解析已索引消息数失败: {}", e))?,
                Err(rusqlite::Error::QueryReturnedNoRows) => 0,
                Err(e) => return Err(format!("查询已索引消息数失败: {}", e)),
            };

            Ok((indexed, total))
        })
    }

    /// 校验会话消息区间 `[start_from, start_from + expected_ids.len())` 与调用方
    /// 拉取时的快照完全一致（按与增量索引完全相同的排序比对消息 id）。
    ///
    /// 用于索引提交前的乐观并发校验：索引执行期间会话可能被并发删除/清空/替换
    /// （前端"离开会话触发索引后立即删除/清空"是常见操作，embedding 耗时窗口
    /// 足以重叠）。若区间消息已变更，本次写入的向量将成孤儿/错误召回，应回滚。
    /// 会话已被删除时返回 `Ok(false)`。
    pub fn verify_chat_messages_unmodified(
        &self,
        session_id: &str,
        start_from: usize,
        expected_ids: &[String],
    ) -> Result<bool, String> {
        self.pool.with_read(|conn| {
            let session_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM chat_sessions WHERE id = ?1",
                    rusqlite::params![session_id],
                    |row| row.get(0),
                )
                .map_err(|e| format!("校验会话存在性失败: {}", e))?;
            if session_exists == 0 {
                return Ok(false);
            }

            if expected_ids.is_empty() {
                return Ok(true);
            }

            let mut stmt = conn
                .prepare_cached(
                    "SELECT id FROM chat_messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC LIMIT ?2 OFFSET ?3",
                )
                .map_err(|e| format!("校验消息失败: {}", e))?;
            let actual_ids: Vec<String> = stmt
                .query_map(
                    rusqlite::params![session_id, expected_ids.len() as i64, start_from as i64],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|e| format!("校验消息失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取校验消息失败: {}", e))?;

            Ok(actual_ids == expected_ids)
        })
    }

    /// 会话挂载技能（保存快照到 DB；mode: warm=自动准备 / active=立即生效）
    pub fn attach_skill(
        &self,
        session_id: &str,
        scope: &str,
        skill_id: &str,
        version: u32,
        mode: &str,
    ) -> Result<(), String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO chat_session_skills (session_id, scope, skill_id, version, mount_mode)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![session_id, scope, skill_id, version, mode],
            )
            .map_err(|e| format!("挂载技能失败: {}", e))?;
            Ok(())
        })
    }

    /// 切换会话挂载技能的模式（warm=自动准备 / active=立即生效）
    pub fn set_mount_mode(
        &self,
        session_id: &str,
        scope: &str,
        skill_id: &str,
        mode: &str,
    ) -> Result<(), String> {
        self.pool.with_write(|conn| {
            let changed = conn
                .execute(
                    "UPDATE chat_session_skills SET mount_mode = ?1
                     WHERE session_id = ?2 AND scope = ?3 AND skill_id = ?4",
                    rusqlite::params![mode, session_id, scope, skill_id],
                )
                .map_err(|e| format!("切换挂载模式失败: {}", e))?;
            if changed == 0 {
                return Err(format!(
                    "技能未挂载: {}:{}（先挂载再切换模式）",
                    scope, skill_id
                ));
            }
            Ok(())
        })
    }

    /// 会话卸载技能
    pub fn detach_skill(
        &self,
        session_id: &str,
        scope: &str,
        skill_id: &str,
    ) -> Result<(), String> {
        self.pool.with_write(|conn| {
            conn.execute(
                "DELETE FROM chat_session_skills WHERE session_id = ?1 AND scope = ?2 AND skill_id = ?3",
                rusqlite::params![session_id, scope, skill_id],
            )
            .map_err(|e| format!("卸载技能失败: {}", e))?;
            Ok(())
        })
    }

    /// 获取会话挂载的技能列表（scope, skill_id, version, mount_mode）
    pub fn get_attached_skills(
        &self,
        session_id: &str,
    ) -> Result<Vec<(String, String, u32, String)>, String> {
        self.pool.with_read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT scope, skill_id, version, mount_mode FROM chat_session_skills WHERE session_id = ?1",
                )
                .map_err(|e| format!("查询挂载技能失败: {}", e))?;

            let attached: Vec<(String, String, u32, String)> = stmt
                .query_map(rusqlite::params![session_id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get::<_, i64>(2)? as u32,
                        row.get(3)?,
                    ))
                })
                .map_err(|e| format!("查询挂载技能失败: {}", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("查询挂载技能失败: {}", e))?;

            Ok(attached)
        })
    }
}

// ─── 工具函数 ───

/// 获取当前 Unix 时间戳（毫秒）
fn unix_timestamp_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 将 Unix 时间戳（秒）转换为 "YYYY-MM" 格式的月份分组字符串
fn unix_timestamp_to_year_month(ts: u64) -> String {
    // 兼容毫秒和秒级时间戳
    let ts_i: i64 = if ts > 100_000_000_000 { (ts / 1000) as i64 } else { ts as i64 };
    let mut days = ts_i / 86400;
    let mut year = 1970i32;

    loop {
        let days_in_year = if is_leap_year(year) { 366 } else { 365 };
        if days < days_in_year {
            break;
        }
        days -= days_in_year;
        year += 1;
        // 安全保护：防止无限循环
        if year > 3000 {
            break;
        }
    }

    let month_days = if is_leap_year(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    let mut month = 1u32;
    for &md in &month_days {
        if days < md {
            break;
        }
        days -= md;
        month += 1;
    }

    format!("{:04}-{:02}", year, month)
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(test)]
mod session_events_tests {
    use super::*;
    use crate::core::r#loop::{Session, SessionEvent};

    fn store() -> (ChatStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = ChatStore::new(dir.path().to_str().unwrap()).expect("ChatStore::new");
        (s, dir)
    }

    fn sample_events() -> Vec<(u64, SessionEvent)> {
        vec![
            (0, SessionEvent::TurnStart { turn: 1 }),
            (
                1,
                SessionEvent::UserMessage {
                    id: "u1".into(),
                    content: "你好".into(),
                    source: "chat".into(),
                },
            ),
            (
                2,
                SessionEvent::AssistantMessage {
                    content: "你好！".into(),
                    tool_calls: vec![],
                    usage: None,
                    interrupted: false,
                },
            ),
            (3, SessionEvent::TurnEnd { turn: 1, reason: crate::core::r#loop::TurnEndReason::Completed }),
        ]
    }

    #[test]
    fn upsert_and_load_round_trip() {
        let (s, _dir) = store();
        let events = sample_events();
        let refs: Vec<(u64, &SessionEvent)> = events.iter().map(|(seq, ev)| (*seq, ev)).collect();
        s.upsert_session_events("sess-1", &refs).expect("upsert");

        let loaded = s.load_session_events("sess-1").expect("load");
        assert_eq!(loaded.len(), 4);
        // seq 升序 + 内容一致
        assert_eq!(loaded[0], (0, events[0].1.clone()));
        assert_eq!(loaded[3].0, 3);
        assert!(matches!(&loaded[3].1, SessionEvent::TurnEnd { .. }));
    }

    #[test]
    fn message_source_snapshot_survives_round_trip() {
        let (s, _dir) = store();
        let (session, _) = s.create_session("来源回环", "regular").expect("create session");
        let message = s
            .save_message(&session.id, "assistant", "answer", 0, None, None)
            .expect("save message");
        let source = ChatMessageSource {
            id: "source-1".to_string(),
            message_id: message.id.clone(),
            doc_name: "report.pdf".to_string(),
            score: 0.8,
            snippet: "cited text".to_string(),
            path_json: None,
            source: Some(crate::core::document::provenance::SourceInfo {
                doc_id: Some("doc-report".to_string()),
                source_hash: Some("abcdef".to_string()),
                page: Some(4),
                locator: None,
            }),
        };
        s.save_message_sources(&message.id, &[source]).expect("save sources");

        let loaded = s.get_message_sources(&message.id).expect("load sources");
        assert_eq!(loaded.len(), 1);
        let info = loaded[0].source.as_ref().expect("source snapshot");
        assert_eq!(info.doc_id.as_deref(), Some("doc-report"));
        assert_eq!(info.source_hash.as_deref(), Some("abcdef"));
        assert_eq!(info.page, Some(4));

        let many = s
            .get_messages_sources(&[message.id.clone()])
            .expect("load messages sources");
        assert_eq!(many[&message.id][0].source.as_ref().and_then(|s| s.page), Some(4));
    }

    #[test]
    fn legacy_message_sources_table_gets_source_json_column() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("mdgo.db");
        {
            let conn = Connection::open(&db_path).expect("open legacy db");
            conn.execute_batch(
                "CREATE TABLE chat_message_sources (
                    id TEXT PRIMARY KEY,
                    message_id TEXT NOT NULL,
                    doc_name TEXT NOT NULL,
                    score REAL NOT NULL DEFAULT 0,
                    snippet TEXT NOT NULL DEFAULT '',
                    path_json TEXT DEFAULT ''
                );",
            )
            .expect("create legacy table");
        }
        let store = ChatStore::new(dir.path().to_str().unwrap()).expect("migrate chat db");
        drop(store);
        let conn = Connection::open(&db_path).expect("reopen");
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('chat_message_sources') WHERE name='source_json'",
                [],
                |row| row.get(0),
            )
            .expect("inspect columns");
        assert_eq!(count, 1);
    }

    #[test]
    fn upsert_is_idempotent_by_seq() {
        let (s, _dir) = store();
        let events = sample_events();
        let refs: Vec<(u64, &SessionEvent)> = events.iter().map(|(seq, ev)| (*seq, ev)).collect();
        // 写两次 → 行数不变（(session_id, seq) 主键幂等）
        s.upsert_session_events("sess-2", &refs).expect("upsert-1");
        s.upsert_session_events("sess-2", &refs).expect("upsert-2");
        let loaded = s.load_session_events("sess-2").expect("load");
        assert_eq!(loaded.len(), 4);
    }

    #[test]
    fn different_sessions_isolated() {
        let (s, _dir) = store();
        let events = sample_events();
        let refs: Vec<(u64, &SessionEvent)> = events.iter().map(|(seq, ev)| (*seq, ev)).collect();
        s.upsert_session_events("sess-a", &refs).expect("upsert-a");
        s.upsert_session_events("sess-b", &refs).expect("upsert-b");
        assert_eq!(s.load_session_events("sess-a").expect("a").len(), 4);
        assert_eq!(s.load_session_events("sess-b").expect("b").len(), 4);
        assert!(s.load_session_events("sess-none").expect("none").is_empty());
    }

    #[test]
    fn session_to_persist_pairs_match_events() {
        // Session::events() 的 (seq, event) 对可直接交给 upsert_session_events
        let mut session = Session::new("sess-3");
        session.append(SessionEvent::TurnStart { turn: 1 });
        session.append(SessionEvent::UserMessage { id: "u".into(), content: "q".into(), source: "chat".into() });
        let refs: Vec<(u64, &SessionEvent)> = session.events().iter().map(|e| (e.seq, &e.event)).collect();
        let (s, _dir) = store();
        s.upsert_session_events("sess-3", &refs).expect("upsert");
        let loaded = s.load_session_events("sess-3").expect("load");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].1.type_name(), "turn_start");
        assert_eq!(loaded[1].1.type_name(), "user_message");
    }

    #[test]
    fn session_tree_reports_branch_summary() {
        let (s, _dir) = store();
        let (session, _) = s.create_session("t", "regular").expect("create");
        s.save_message(&session.id, "user", "first question", 0, None, None).expect("m1");
        s.save_message(&session.id, "assistant", "first answer", 0, None, None).expect("m2");
        let tree = s.session_tree().expect("tree");
        let node = tree.iter().find(|n| n.id == session.id).expect("node");
        assert_eq!(node.branch_summary, "first question");
    }

    #[test]
    fn delete_session_clears_events_and_eval_runs() {
        let (s, _dir) = store();
        let (session, _deleted) = s.create_session("t", "regular").expect("create");
        let events = sample_events();
        let refs: Vec<(u64, &SessionEvent)> = events.iter().map(|(seq, ev)| (*seq, ev)).collect();
        s.append_session_events(&session.id, &refs).expect("append");
        s.save_eval_outcome(&session.id, "multi_tool_task", true, "ok")
            .expect("eval");
        s.delete_session(&session.id).expect("delete");
        assert!(s.load_session_events(&session.id).expect("load").is_empty());
        assert!(s.recent_eval_outcomes(10).expect("eval list").is_empty());
    }
}

#[cfg(test)]
mod subagent_task_tests {
    use super::*;
    use crate::core::r#loop::{PersistedEvent, SessionEvent};

    fn store() -> (ChatStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ChatStore::new(dir.path().to_str().expect("temp path")).expect("ChatStore::new");
        (store, dir)
    }

    fn sample_events() -> Vec<PersistedEvent> {
        vec![
            PersistedEvent { seq: 0, event: SessionEvent::TurnStart { turn: 1 } },
            PersistedEvent {
                seq: 1,
                event: SessionEvent::UserMessage {
                    id: "u1".into(),
                    content: "继续整理路线图".into(),
                    source: "chat".into(),
                },
            },
        ]
    }

    fn record(id: &str, session_id: &str, status: &str, updated_at: u64) -> SubagentRecord {
        SubagentRecord {
            id: id.to_string(),
            title: format!("title-{id}"),
            task: format!("task-{id}"),
            mode: "readonly".into(),
            summary: format!("summary-{id}"),
            turns_used: 1,
            status: status.to_string(),
            session_id: session_id.to_string(),
            dir_path: "G:/project".into(),
            parent_id: None,
            created_at: updated_at,
            updated_at,
            finished_at: if status == "running" { None } else { Some(updated_at) },
        }
    }

    fn scalar(s: &ChatStore, sql: &str, param: &str) -> i64 {
        s.pool
            .with_read(|conn| {
                conn.query_row(sql, rusqlite::params![param], |row| row.get::<_, i64>(0))
                    .map_err(|e| format!("查询失败: {e}"))
            })
            .expect("scalar query")
    }

    #[test]
    fn ledger_round_trip_scopes_by_session_and_gzips_events() {
        let (s, _dir) = store();
        let (session_a, _) = s.create_session("账本 A", "regular").expect("create a");
        let (session_b, _) = s.create_session("账本 B", "regular").expect("create b");
        let mut rec = record("task-1", &session_a.id, "running", 100);
        s.upsert_subagent_task(&rec).expect("upsert running");
        let running = s.get_subagent_task(&session_a.id, "task-1").expect("get").expect("present");
        assert_eq!(running.status, "running");
        assert_eq!(running.title, "title-task-1");
        assert_eq!(running.task, "task-task-1");

        rec.status = "completed".into();
        rec.summary = "完成摘要".into();
        rec.turns_used = 3;
        rec.updated_at = 200;
        rec.finished_at = Some(200);
        rec.parent_id = Some("parent-task".into());
        let events = sample_events();
        s.finalize_subagent_task(&rec, Some(&events)).expect("finalize");

        let got = s.get_subagent_task(&session_a.id, "task-1").expect("get").expect("present");
        assert_eq!(got.status, "completed");
        assert_eq!(got.summary, "完成摘要");
        assert_eq!(got.turns_used, 3);
        assert_eq!(got.parent_id.as_deref(), Some("parent-task"));
        assert_eq!(got.finished_at, Some(200));
        assert_eq!(got.task, "task-task-1");
        assert_eq!(got.dir_path, "G:/project");
        let loaded = s.load_subagent_events("task-1").expect("load events").expect("events present");
        assert_eq!(loaded, events, "事件快照 gzip 保存后应无损恢复");
        assert_eq!(
            scalar(&s, "SELECT COUNT(*) FROM agent_subagent_events WHERE subagent_id = ?1", "task-1"),
            1
        );
        assert_eq!(
            s.pool.with_read(|conn| {
                conn.query_row(
                    "SELECT encoding FROM agent_subagent_events WHERE subagent_id = ?1",
                    rusqlite::params!["task-1"], |row| row.get::<_, String>(0),
                ).map_err(|e| e.to_string())
            }).expect("encoding"),
            "gzip+json"
        );
        assert_eq!(
            s.pool.with_read(|conn| {
                conn.query_row(
                    "SELECT continuation_mode FROM agent_subagent_tasks WHERE id = ?1",
                    rusqlite::params!["task-1"], |row| row.get::<_, String>(0),
                ).map_err(|e| e.to_string())
            }).expect("mode"),
            "events"
        );

        // 会话隔离：另一个会话看不到任何任务/事件。
        assert!(s.list_subagent_tasks(&session_b.id, 10).expect("list b").is_empty());
        assert!(s.get_subagent_task(&session_b.id, "task-1").expect("get b").is_none());

        // 无事件重收尾：清掉旧快照并降级为摘要续跑。
        s.finalize_subagent_task(&rec, None).expect("finalize summary");
        assert!(s.load_subagent_events("task-1").expect("load events").is_none());
        assert_eq!(
            s.pool.with_read(|conn| {
                conn.query_row(
                    "SELECT continuation_mode FROM agent_subagent_tasks WHERE id = ?1",
                    rusqlite::params!["task-1"], |row| row.get::<_, String>(0),
                ).map_err(|e| e.to_string())
            }).expect("mode after summary"),
            "summary"
        );
        let after = s.get_subagent_task(&session_a.id, "task-1").expect("get").expect("present");
        assert_eq!(after.status, "completed");
    }

    #[test]
    fn ledger_ignores_missing_session_and_session_delete_clears_tasks_events() {
        let (s, _dir) = store();
        let orphan = record("orphan", "missing-session", "completed", 10);
        s.upsert_subagent_task(&orphan).expect("upsert orphan");
        s.finalize_subagent_task(&orphan, Some(&sample_events())).expect("finalize orphan");
        assert_eq!(scalar(&s, "SELECT COUNT(*) FROM agent_subagent_tasks WHERE id = ?1", "orphan"), 0);
        assert_eq!(scalar(&s, "SELECT COUNT(*) FROM agent_subagent_events WHERE subagent_id = ?1", "orphan"), 0);

        let (session_a, _) = s.create_session("待删除", "regular").expect("create a");
        let (session_b, _) = s.create_session("保留", "regular").expect("create b");
        let task_a = record("task-a", &session_a.id, "completed", 30);
        let task_b = record("task-b", &session_b.id, "completed", 31);
        s.finalize_subagent_task(&task_a, Some(&sample_events())).expect("finalize a");
        s.finalize_subagent_task(&task_b, Some(&sample_events())).expect("finalize b");

        s.delete_session(&session_a.id).expect("delete session a");
        assert!(s.list_subagent_tasks(&session_a.id, 10).expect("list a").is_empty());
        assert!(s.get_subagent_task(&session_a.id, "task-a").expect("get a").is_none());
        assert!(s.load_subagent_events("task-a").expect("events a").is_none());
        assert!(s.get_subagent_task(&session_b.id, "task-b").expect("get b").is_some());
        assert!(s.load_subagent_events("task-b").expect("events b").is_some());

        // 会话删除后，即使运行中的收尾晚到，也不能把任务/事件写回来。
        s.upsert_subagent_task(&task_a).expect("late upsert");
        s.finalize_subagent_task(&task_a, Some(&sample_events())).expect("late finalize");
        assert!(s.list_subagent_tasks(&session_a.id, 10).expect("list a after").is_empty());
        assert_eq!(scalar(&s, "SELECT COUNT(*) FROM agent_subagent_events WHERE subagent_id = ?1", "task-a"), 0);
    }

    #[test]
    fn reopen_marks_leftover_running_tasks_interrupted() {
        let (s, dir) = store();
        let (session, _) = s.create_session("重启", "regular").expect("create");
        let running = record("task-running", &session.id, "running", 500);
        s.upsert_subagent_task(&running).expect("upsert running");
        assert_eq!(
            s.get_subagent_task(&session.id, "task-running").expect("get").expect("present").status,
            "running"
        );
        drop(s);

        let reopened = ChatStore::new(dir.path().to_str().expect("temp path")).expect("reopen");
        let recovered = reopened
            .get_subagent_task(&session.id, "task-running")
            .expect("get after reopen")
            .expect("present after reopen");
        assert_eq!(recovered.status, "interrupted", "应用重启后遗留 running 必须收敛为已中断");
        assert!(recovered.finished_at.is_some(), "重启收敛应补充结束时间");
        assert_eq!(recovered.title, "title-task-running");
    }

    #[test]
    fn terminal_retention_keeps_running_and_prunes_old_events() {
        let (s, _dir) = store();
        let (session, _) = s.create_session("保留上限", "regular").expect("create");

        let old = record("old-0", &session.id, "completed", 1);
        s.finalize_subagent_task(&old, Some(&sample_events())).expect("finalize old");
        for i in 1..=205u64 {
            let rec = record(&format!("t-{i:03}"), &session.id, "completed", i + 10);
            s.upsert_subagent_task(&rec).expect("upsert terminal");
        }
        let terminal = scalar(
            &s,
            "SELECT COUNT(*) FROM agent_subagent_tasks WHERE session_id = ?1 AND status != 'running'",
            &session.id,
        );
        assert_eq!(terminal, MAX_SUBAGENT_TASKS_PER_SESSION, "单会话终态任务最多保留 200 条");
        assert!(s.get_subagent_task(&session.id, "old-0").expect("get old").is_none());
        assert!(s.load_subagent_events("old-0").expect("events old").is_none(), "淘汰任务应同时清理事件快照");
        assert!(s.get_subagent_task(&session.id, "t-005").expect("get t5").is_none());
        assert!(s.get_subagent_task(&session.id, "t-006").expect("get t6").is_some());

        // running 即使时间戳最旧也不能被终态保留策略淘汰。
        let running = record("run-old", &session.id, "running", 0);
        s.upsert_subagent_task(&running).expect("upsert running");
        let extra = record("t-extra", &session.id, "completed", 10_000);
        s.upsert_subagent_task(&extra).expect("upsert extra terminal");
        let terminal_after = scalar(
            &s,
            "SELECT COUNT(*) FROM agent_subagent_tasks WHERE session_id = ?1 AND status != 'running'",
            &session.id,
        );
        assert_eq!(terminal_after, MAX_SUBAGENT_TASKS_PER_SESSION);
        assert!(s.get_subagent_task(&session.id, "run-old").expect("get running").is_some(), "running 不得被保留策略淘汰");
        assert!(s.get_subagent_task(&session.id, "t-006").expect("get t6 after").is_none(), "应继续淘汰最旧终态");
        let total = scalar(&s, "SELECT COUNT(*) FROM agent_subagent_tasks WHERE session_id = ?1", &session.id);
        assert_eq!(total, MAX_SUBAGENT_TASKS_PER_SESSION + 1, "终态 200 条 + running 1 条");
    }

    #[test]
    fn persisted_interrupt_only_transitions_running_tasks() {
        let (s, _dir) = store();
        let (session, _) = s.create_session("中断持久化", "regular").expect("create");
        let running = record("task-run", &session.id, "running", 100);
        s.upsert_subagent_task(&running).expect("upsert running");
        assert!(s.mark_subagent_task_interrupted("task-run", 777).expect("interrupt running"));
        let interrupted = s.get_subagent_task(&session.id, "task-run").expect("get").expect("present");
        assert_eq!(interrupted.status, "interrupted");
        assert_eq!(interrupted.updated_at, 777);
        assert_eq!(interrupted.finished_at, Some(777));
        assert!(!s.mark_subagent_task_interrupted("task-run", 888).expect("second interrupt"), "已中断任务再次中断应返回 false");
        assert!(!s.mark_subagent_task_interrupted("missing", 888).expect("missing interrupt"));

        let completed = record("task-done", &session.id, "completed", 900);
        s.upsert_subagent_task(&completed).expect("upsert completed");
        assert!(!s.mark_subagent_task_interrupted("task-done", 999).expect("interrupt completed"));
        assert_eq!(
            s.get_subagent_task(&session.id, "task-done").expect("get done").expect("present").status,
            "completed"
        );
    }
}

#[cfg(test)]
mod dashboard_overview_tests {
    use super::*;

    /// 仪表盘总览复用这两个统计方法：消息总数含全部角色，用户提问只算 role='user'；
    /// 会话本月新增按传入的月首毫秒阈值计算。口径一旦变化，本测试先失败。
    #[test]
    fn overview_counts_separate_message_roles_and_month_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = ChatStore::new(dir.path().to_str().unwrap()).expect("ChatStore::new");
        let (session, _deleted) = s.create_session("t", "regular").expect("create");
        s.save_message(&session.id, "user", "question", 0, None, None)
            .expect("save user");
        s.save_message(&session.id, "assistant", "answer", 42, None, None)
            .expect("save assistant");

        assert_eq!(s.message_overview_counts().expect("message counts"), (2, 1));
        // 旧口径（仅用户消息）保持不变，避免影响既有调用方。
        assert_eq!(s.get_message_count(), 1);

        let (total, added) = s.session_overview_counts(0).expect("session counts");
        assert_eq!((total, added), (1, 1));
        let (total_future, added_future) = s
            .session_overview_counts(i64::MAX / 2)
            .expect("session counts future");
        assert_eq!((total_future, added_future), (1, 0));
    }
}
