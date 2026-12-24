//! 邮件本地缓存（SQLite）。
//!
//! 设计原则：
//! - 邮件是知识源，正文与附件元数据缓存到本地，离线可读；
//! - 密码/OAuth token 不落库，只存 keyring；
//! - 所有写入使用事务/幂等 upsert，避免同步中断造成半条数据。

use std::collections::HashSet;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

use rusqlite::{params, Connection, OptionalExtension};

use super::types::{
    EmailAccount, EmailAddress, EmailAttachment, EmailDetail, EmailFolder, EmailSummary,
    PendingFlagOp, SyncQueueItem, SyncState,
};

struct ReadPoolInner {
    idle: Vec<Connection>,
    open: usize,
}

/// 只读连接池：WAL 下与专用写连接并行读取，避免列表/详情/搜索与同步写入互相阻塞。
struct ReadPool {
    path: PathBuf,
    max_conns: usize,
    inner: Mutex<ReadPoolInner>,
    ready: Condvar,
}

struct ReadConn<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl Deref for ReadConn<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("read connection present")
    }
}

impl Drop for ReadConn<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if let Ok(mut inner) = self.pool.inner.lock() {
                inner.idle.push(conn);
                self.pool.ready.notify_one();
            }
        }
    }
}

impl ReadPool {
    fn new(path: PathBuf, max_conns: usize) -> Self {
        Self {
            path,
            max_conns: max_conns.max(1),
            inner: Mutex::new(ReadPoolInner { idle: Vec::new(), open: 0 }),
            ready: Condvar::new(),
        }
    }

    fn acquire(&self) -> Result<ReadConn<'_>, String> {
        let mut inner = self.inner.lock().map_err(|e| e.to_string())?;
        loop {
            if let Some(conn) = inner.idle.pop() {
                return Ok(ReadConn { pool: self, conn: Some(conn) });
            }
            if inner.open < self.max_conns {
                inner.open += 1;
                drop(inner);
                let result = Connection::open(&self.path).and_then(|conn| {
                    conn.execute_batch(
                        "PRAGMA query_only=ON; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;",
                    )?;
                    Ok(conn)
                });
                match result {
                    Ok(conn) => {
                        return Ok(ReadConn { pool: self, conn: Some(conn) });
                    }
                    Err(e) => {
                        let mut inner = self.inner.lock().map_err(|e| e.to_string())?;
                        inner.open = inner.open.saturating_sub(1);
                        self.ready.notify_one();
                        return Err(format!("打开邮件只读连接失败: {}", e));
                    }
                }
            }
            inner = self.ready.wait(inner).map_err(|e| e.to_string())?;
        }
    }
}

pub struct EmailStore {
    conn: Mutex<Connection>,
    read_pool: ReadPool,
    db_path: PathBuf,
    fts: bool,
}

/// Dashboard「最近工具记录」需要的最新收件箱邮件摘要。
#[derive(Debug, Clone)]
pub struct DashboardInboxMessage {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_email: String,
    pub date: i64,
    pub unread: bool,
}

#[derive(Debug, Clone)]
pub enum DashboardInboxMail {
    Unconfigured,
    Empty,
    Message(DashboardInboxMessage),
}

/// 批量落库项（借用已有解析结果，避免复制大正文）。
pub struct MessageBatchItem<'a> {
    pub summary: &'a EmailSummary,
    pub cc: &'a [EmailAddress],
    pub body_text: &'a str,
    pub body_html: &'a str,
    pub attachments: &'a [EmailAttachment],
    pub local_only: bool,
}

impl EmailStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建邮件数据目录失败: {}", e))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("打开邮件数据库失败: {}", e))?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA busy_timeout=5000;
            PRAGMA foreign_keys=ON;

            CREATE TABLE IF NOT EXISTS email_accounts (
                id            TEXT PRIMARY KEY,
                display_name  TEXT NOT NULL,
                email         TEXT NOT NULL,
                imap_host     TEXT NOT NULL,
                imap_port     INTEGER NOT NULL,
                imap_tls      TEXT NOT NULL,
                smtp_host     TEXT NOT NULL,
                smtp_port     INTEGER NOT NULL,
                smtp_tls      TEXT NOT NULL,
                username      TEXT NOT NULL,
                auth_kind     TEXT NOT NULL DEFAULT 'password',
                created_at    INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS email_folders (
                id          TEXT PRIMARY KEY,
                account_id  TEXT NOT NULL,
                path        TEXT NOT NULL,
                name        TEXT NOT NULL,
                role        TEXT NOT NULL,
                unread      INTEGER NOT NULL DEFAULT 0,
                total       INTEGER NOT NULL DEFAULT 0,
                updated_at  INTEGER NOT NULL DEFAULT 0,
                UNIQUE(account_id, path)
            );

            CREATE TABLE IF NOT EXISTS email_messages (
                id              TEXT PRIMARY KEY,
                account_id      TEXT NOT NULL,
                folder_id       TEXT NOT NULL,
                uid             INTEGER NOT NULL,
                message_id      TEXT NOT NULL DEFAULT '',
                subject         TEXT NOT NULL DEFAULT '',
                from_name       TEXT NOT NULL DEFAULT '',
                from_email      TEXT NOT NULL DEFAULT '',
                to_json         TEXT NOT NULL DEFAULT '[]',
                cc_json         TEXT NOT NULL DEFAULT '[]',
                date            INTEGER NOT NULL DEFAULT 0,
                flags           TEXT NOT NULL DEFAULT '',
                snippet         TEXT NOT NULL DEFAULT '',
                body_text       TEXT NOT NULL DEFAULT '',
                body_html       TEXT NOT NULL DEFAULT '',
                has_attachments INTEGER NOT NULL DEFAULT 0,
                -- 彩色标记（red/orange/green/blue/purple），空 = 未标记；仅本地
                marker          TEXT NOT NULL DEFAULT '',
                created_at      INTEGER NOT NULL,
                -- 1 = 本地创建（草稿/已发送副本），没有服务器 UID，不参与 UID 核对
                local_only      INTEGER NOT NULL DEFAULT 0,
                -- 1 = 已成功 APPEND 到服务器（草稿避免重复推送）
                server_pushed   INTEGER NOT NULL DEFAULT 0,
                -- 服务器上对应的真实 UID（0 = 未知）；用于草稿替换/移动回填/彻底删除
                server_uid      INTEGER NOT NULL DEFAULT 0,
                UNIQUE(account_id, folder_id, uid)
            );
            CREATE INDEX IF NOT EXISTS idx_email_msg_folder_date
                ON email_messages(folder_id, date DESC);
            CREATE INDEX IF NOT EXISTS idx_email_msg_account_date
                ON email_messages(account_id, date DESC);
            -- Dashboard 最新收件箱邮件：account/folder 等值 + date/uid 有序，直接索引 seek。
            CREATE INDEX IF NOT EXISTS idx_email_msg_folder_date_uid
                ON email_messages(account_id, folder_id, date DESC, uid DESC);


            CREATE TABLE IF NOT EXISTS email_vectors (
                email_id   TEXT PRIMARY KEY,
                embedding  BLOB NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS email_attachments (
                id          TEXT PRIMARY KEY,
                message_id  TEXT NOT NULL,
                filename    TEXT NOT NULL,
                mime        TEXT NOT NULL,
                size        INTEGER NOT NULL DEFAULT 0,
                path        TEXT NOT NULL DEFAULT '',
                text        TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_email_att_message
                ON email_attachments(message_id);


            CREATE TABLE IF NOT EXISTS email_relations (
                email_id      TEXT NOT NULL,
                doc_path      TEXT NOT NULL,
                relation_type TEXT NOT NULL DEFAULT 'derived_from',
                created_at    INTEGER NOT NULL,
                UNIQUE(email_id, doc_path)
            );
            CREATE INDEX IF NOT EXISTS idx_email_rel_doc
                ON email_relations(doc_path);
            "#,
        )
        .map_err(|e| format!("初始化邮件数据库失败: {}", e))?;
        let _ = conn.execute("ALTER TABLE email_attachments ADD COLUMN text TEXT NOT NULL DEFAULT ''", []);
        let _ = conn.execute(
            "ALTER TABLE email_messages ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE email_messages ADD COLUMN server_pushed INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE email_messages ADD COLUMN server_uid INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE email_messages ADD COLUMN marker TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE email_messages ADD COLUMN body_state TEXT NOT NULL DEFAULT 'ready'",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_email_msg_marker ON email_messages(account_id, marker)",
            [],
        );
        // 历史服务器行回填 server_uid
        let _ = conn.execute(
            "UPDATE email_messages SET server_uid=uid WHERE local_only=0 AND server_uid=0",
            [],
        );
        // 向量化策略：只有用户手动沉淀（存在 email_relations）的邮件才允许入库。
        // 清理历史遗留的"全量自动向量化"数据，并为已沉淀但缺向量的邮件补任务。
        let _ = conn.execute(
            "DELETE FROM email_vectors WHERE email_id NOT IN (SELECT email_id FROM email_relations)",
            [],
        );
        let _ = conn.execute(
            "DELETE FROM email_index_jobs WHERE message_id NOT IN (SELECT email_id FROM email_relations)",
            [],
        );
        let now_ts = chrono::Utc::now().timestamp();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO email_index_jobs
                (message_id, job_type, status, created_at, updated_at)
             SELECT r.email_id, 'embedding', 'pending', ?1, ?1
             FROM email_relations r
             JOIN email_messages m ON m.id = r.email_id
             WHERE NOT EXISTS (SELECT 1 FROM email_vectors v WHERE v.email_id = r.email_id)",
            params![now_ts],
        );
        // 历史迁移：本地写入的草稿/已发送（id 带 :draft: / :sent:）标记为 local_only，
        // 避免被"服务器已删除"核对误删。
        let _ = conn.execute(
            "UPDATE email_messages SET local_only=1
             WHERE local_only=0 AND (id LIKE '%:sent:%' OR id LIKE '%:draft:%')",
            [],
        );
        // 同步检查点 + 持久化索引任务（Iteration 1：可靠性改造）
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS email_sync_state (
                account_id        TEXT NOT NULL,
                folder_path       TEXT NOT NULL,
                uid_validity      INTEGER NOT NULL DEFAULT 0,
                uid_next          INTEGER NOT NULL DEFAULT 0,
                oldest_synced_uid INTEGER NOT NULL DEFAULT 0,
                history_done      INTEGER NOT NULL DEFAULT 0,
                last_sync_at      INTEGER NOT NULL DEFAULT 0,
                last_success_at   INTEGER NOT NULL DEFAULT 0,
                status            TEXT NOT NULL DEFAULT 'idle',
                last_error        TEXT NOT NULL DEFAULT '',
                initial_index_done INTEGER NOT NULL DEFAULT 0,
                initial_sync_done  INTEGER NOT NULL DEFAULT 0,
                initial_high_uid   INTEGER NOT NULL DEFAULT 0,
                last_reconcile_at  INTEGER NOT NULL DEFAULT 0,
                last_flags_at      INTEGER NOT NULL DEFAULT 0,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                next_retry_at      INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (account_id, folder_path)
            );

            CREATE TABLE IF NOT EXISTS email_sync_queue (
                account_id   TEXT NOT NULL,
                folder_path  TEXT NOT NULL,
                uid          INTEGER NOT NULL,
                uid_validity INTEGER NOT NULL,
                stage        TEXT NOT NULL DEFAULT 'full',
                source       TEXT NOT NULL DEFAULT 'delta',
                attempts     INTEGER NOT NULL DEFAULT 0,
                next_retry_at INTEGER NOT NULL DEFAULT 0,
                created_at   INTEGER NOT NULL,
                PRIMARY KEY (account_id, folder_path, uid, uid_validity)
            );

            CREATE INDEX IF NOT EXISTS idx_email_sync_queue_due
                ON email_sync_queue(account_id, folder_path, uid_validity, next_retry_at);

            CREATE TABLE IF NOT EXISTS email_index_jobs (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id    TEXT NOT NULL,
                job_type      TEXT NOT NULL DEFAULT 'embedding',
                status        TEXT NOT NULL DEFAULT 'pending',
                retry_count   INTEGER NOT NULL DEFAULT 0,
                next_retry_at INTEGER NOT NULL DEFAULT 0,
                created_at    INTEGER NOT NULL,
                updated_at    INTEGER NOT NULL,
                UNIQUE(message_id, job_type)
            );
            CREATE INDEX IF NOT EXISTS idx_email_jobs_due
                ON email_index_jobs(status, next_retry_at);

            CREATE TABLE IF NOT EXISTS email_pending_flags (
                message_id  TEXT PRIMARY KEY,
                seen        INTEGER,
                starred     INTEGER,
                retry_count INTEGER NOT NULL DEFAULT 0,
                updated_at  INTEGER NOT NULL
            );
            "#,
        )
        .map_err(|e| format!("初始化邮件同步表失败: {}", e))?;
        // 旧库迁移：补同步状态新列（新库已在上面的 CREATE TABLE 中包含，重复执行安全）。
        for ddl in [
            "ALTER TABLE email_sync_state ADD COLUMN initial_index_done INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN initial_sync_done INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN initial_high_uid INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN last_reconcile_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN last_flags_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN consecutive_failures INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE email_sync_state ADD COLUMN next_retry_at INTEGER NOT NULL DEFAULT 0",
        ] {
            let _ = conn.execute(ddl, []);
        }
        // 旧版只有 history_done；完成过的视为已初始全量完成（旧邮件保持 ready）。
        // 未完成的保持 initial_high_uid=0，由新同步服务按全量索引重新发现剩余 UID。
        let _ = conn.execute(
            "UPDATE email_sync_state
             SET initial_sync_done=1, initial_index_done=1,
                 initial_high_uid=CASE WHEN initial_high_uid=0 THEN uid_next ELSE initial_high_uid END
             WHERE history_done=1 AND initial_sync_done=0",
            [],
        );
        // 进程上次异常退出时残留的 syncing 状态复位（真正进度以队列/检查点为准）。
        let _ = conn.execute(
            "UPDATE email_sync_state SET status='idle' WHERE status='syncing'",
            [],
        );
        // 修复旧版本“HEADER.FIELDS 被 async-imap 解析为空导致全部邮件被误隔离”的遗留数据。
        // 仅执行一次：恢复被误 park 的 UID，并重置对应文件夹的首次同步状态让它重新进入消费。
        let schema_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);
        if schema_version < 2 {
            let _ = conn.execute_batch(
                r#"
                UPDATE email_sync_state
                SET initial_index_done=0, initial_sync_done=0, history_done=0,
                    status='idle', consecutive_failures=0, next_retry_at=0, last_error=''
                WHERE EXISTS (
                    SELECT 1 FROM email_sync_queue q
                    WHERE q.account_id=email_sync_state.account_id
                      AND q.folder_path=email_sync_state.folder_path
                      AND q.stage='failed'
                );
                UPDATE email_sync_queue
                SET stage = CASE
                    WHEN source='delta' THEN 'full'
                    WHEN EXISTS (
                        SELECT 1 FROM email_messages m
                        JOIN email_folders f ON f.id=m.folder_id
                        WHERE f.account_id=email_sync_queue.account_id
                          AND f.path=email_sync_queue.folder_path
                          AND m.uid=email_sync_queue.uid
                    ) THEN 'body'
                    ELSE 'index'
                END,
                attempts=0, next_retry_at=0
                WHERE stage='failed';
                PRAGMA user_version = 2;
                "#,
            );
        }
        let _ = conn.execute(
            "ALTER TABLE email_pending_flags ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let fts = conn
            .execute_batch(
                r#"
                CREATE VIRTUAL TABLE IF NOT EXISTS email_fts USING fts5(
                    subject, from_text, body_text,
                    content='email_messages', content_rowid='rowid'
                );
                CREATE TRIGGER IF NOT EXISTS email_fts_ai AFTER INSERT ON email_messages BEGIN
                    INSERT INTO email_fts(rowid, subject, from_text, body_text)
                    VALUES (new.rowid, new.subject, new.from_email, new.body_text);
                END;
                CREATE TRIGGER IF NOT EXISTS email_fts_au AFTER UPDATE ON email_messages BEGIN
                    INSERT INTO email_fts(email_fts, rowid, subject, from_text, body_text)
                    VALUES ('delete', old.rowid, old.subject, old.from_email, old.body_text);
                    INSERT INTO email_fts(rowid, subject, from_text, body_text)
                    VALUES (new.rowid, new.subject, new.from_email, new.body_text);
                END;
                CREATE TRIGGER IF NOT EXISTS email_fts_ad AFTER DELETE ON email_messages BEGIN
                    INSERT INTO email_fts(email_fts, rowid, subject, from_text, body_text)
                    VALUES ('delete', old.rowid, old.subject, old.from_email, old.body_text);
                END;
                "#,
            )
            .is_ok();
        if fts {
            let _ = conn.execute("INSERT INTO email_fts(email_fts) VALUES ('rebuild')", []);
        }
        Ok(Self {
            conn: Mutex::new(conn),
            read_pool: ReadPool::new(path.to_path_buf(), 4),
            db_path: path.to_path_buf(),
            fts,
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|e| e.to_string())
    }

    fn read(&self) -> Result<ReadConn<'_>, String> {
        self.read_pool.acquire()
    }

    pub fn accounts(&self) -> Result<Vec<EmailAccount>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, display_name, email, imap_host, imap_port, imap_tls,
                        smtp_host, smtp_port, smtp_tls, username, auth_kind
                 FROM email_accounts ORDER BY created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(EmailAccount {
                    id: row.get(0)?,
                    display_name: row.get(1)?,
                    email: row.get(2)?,
                    imap_host: row.get(3)?,
                    imap_port: row.get(4)?,
                    imap_tls: row.get(5)?,
                    smtp_host: row.get(6)?,
                    smtp_port: row.get(7)?,
                    smtp_tls: row.get(8)?,
                    username: row.get(9)?,
                    auth_kind: row.get(10)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn account(&self, id: &str) -> Result<Option<EmailAccount>, String> {
        Ok(self.accounts()?.into_iter().find(|a| a.id == id))
    }

    pub fn add_account(&self, account: &EmailAccount) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO email_accounts
             (id, display_name, email, imap_host, imap_port, imap_tls,
              smtp_host, smtp_port, smtp_tls, username, auth_kind, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                account.id,
                account.display_name,
                account.email,
                account.imap_host,
                account.imap_port,
                account.imap_tls,
                account.smtp_host,
                account.smtp_port,
                account.smtp_tls,
                account.username,
                account.auth_kind,
                chrono::Utc::now().timestamp(),
            ],
        )
        .map_err(|e| format!("保存邮件账号失败: {}", e))?;
        Ok(())
    }

    pub fn remove_account(&self, id: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_attachments WHERE message_id IN (SELECT id FROM email_messages WHERE account_id=?1)", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_vectors WHERE email_id IN (SELECT id FROM email_messages WHERE account_id=?1)", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_index_jobs WHERE message_id IN (SELECT id FROM email_messages WHERE account_id=?1)", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_relations WHERE email_id IN (SELECT id FROM email_messages WHERE account_id=?1)", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_pending_flags WHERE message_id IN (SELECT id FROM email_messages WHERE account_id=?1)", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_messages WHERE account_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_folders WHERE account_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_sync_queue WHERE account_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_sync_state WHERE account_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_accounts WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn upsert_folder(&self, folder: &EmailFolder) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO email_folders (id, account_id, path, name, role, unread, total, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(account_id, path) DO UPDATE SET
               name=excluded.name, role=excluded.role,
               unread=excluded.unread, total=excluded.total, updated_at=excluded.updated_at",
            params![
                folder.id,
                folder.account_id,
                folder.path,
                folder.name,
                folder.role,
                folder.unread,
                folder.total,
                chrono::Utc::now().timestamp(),
            ],
        )
        .map_err(|e| format!("保存邮件文件夹失败: {}", e))?;
        Ok(())
    }

    pub fn folders(&self, account_id: &str) -> Result<Vec<EmailFolder>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, account_id, path, name, role, unread, total
                 FROM email_folders WHERE account_id=?1
                 ORDER BY CASE role
                    WHEN 'inbox' THEN 0 WHEN 'sent' THEN 1 WHEN 'drafts' THEN 2
                    WHEN 'archive' THEN 3 WHEN 'spam' THEN 4 WHEN 'trash' THEN 5 ELSE 6 END,
                    name ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![account_id], |row| {
                Ok(EmailFolder {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    path: row.get(2)?,
                    name: row.get(3)?,
                    role: row.get(4)?,
                    unread: row.get(5)?,
                    total: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn folder(&self, id: &str) -> Result<Option<EmailFolder>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT id, account_id, path, name, role, unread, total FROM email_folders WHERE id=?1",
            params![id],
            |row| {
                Ok(EmailFolder {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    path: row.get(2)?,
                    name: row.get(3)?,
                    role: row.get(4)?,
                    unread: row.get(5)?,
                    total: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 服务器侧已不存在的文件夹：清理本地文件夹、消息、同步状态与队列，避免每轮低频同步反复失败。
    pub fn prune_missing_folders(
        &self,
        account_id: &str,
        keep_paths: &HashSet<String>,
    ) -> Result<u32, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let existing: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, path FROM email_folders WHERE account_id=?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![account_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        let mut removed_folders = 0u32;
        for (folder_id, path) in existing {
            if keep_paths.contains(&path) {
                continue;
            }
            // 服务器文件夹消失时不能连纯本地草稿/已发送副本一起删掉；保留该文件夹，
            // 让用户仍能看到并恢复本地草稿。
            let local_only_count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM email_messages WHERE folder_id=?1 AND local_only=1",
                    params![folder_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if local_only_count > 0 {
                continue;
            }
            for sql in [
                "DELETE FROM email_attachments WHERE message_id IN (SELECT id FROM email_messages WHERE folder_id=?1)",
                "DELETE FROM email_vectors WHERE email_id IN (SELECT id FROM email_messages WHERE folder_id=?1)",
                "DELETE FROM email_index_jobs WHERE message_id IN (SELECT id FROM email_messages WHERE folder_id=?1)",
                "DELETE FROM email_relations WHERE email_id IN (SELECT id FROM email_messages WHERE folder_id=?1)",
                "DELETE FROM email_messages WHERE folder_id=?1",
            ] {
                tx.execute(sql, params![folder_id]).map_err(|e| e.to_string())?;
            }
            tx.execute(
                "DELETE FROM email_sync_queue WHERE account_id=?1 AND folder_path=?2",
                params![account_id, path],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM email_sync_state WHERE account_id=?1 AND folder_path=?2",
                params![account_id, path],
            )
            .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_folders WHERE id=?1", params![folder_id])
                .map_err(|e| e.to_string())?;
            removed_folders += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed_folders)
    }

    /// 写入邮件。
    ///
    /// 两种来源：
    /// - `local_only = false`：服务器同步来的邮件，按 (account, folder, uid) 幂等；
    ///   若本地存在同一 Message-ID 的 local_only 行（草稿已推送/已发送副本），**合并**到该行并回填真实 UID，
    ///   避免"本地副本 + 服务器副本"重复。
    /// - `local_only = true`：本地创建的草稿/已发送副本，uid 传 0 时自动分配高位本地 UID，
    ///   不参与服务器 UID 核对。
    fn upsert_message_in_tx(
        tx: &rusqlite::Transaction<'_>,
        summary: &EmailSummary,
        cc: &[EmailAddress],
        body_text: &str,
        body_html: &str,
        attachments: &[EmailAttachment],
        local_only: bool,
    ) -> Result<(), String> {
        let to_json = serde_json::to_string(&summary.to).unwrap_or_else(|_| "[]".into());
        let cc_json = serde_json::to_string(cc).unwrap_or_else(|_| "[]".into());
        let flags = summary.flags.join(" ");
        let now = chrono::Utc::now().timestamp();

        // 本地行分配一个高位 UID（>= 3e9），与服务器 UID 空间不重叠。
        let mut uid = summary.uid;
        if local_only && uid == 0 {
            let max: Option<i64> = tx
                .query_row(
                    "SELECT MAX(uid) FROM email_messages
                     WHERE account_id=?1 AND folder_id=?2 AND uid >= 3000000000",
                    params![summary.account_id, summary.folder_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            uid = match max {
                Some(v) => (v as u32).saturating_add(1),
                None => 3_000_000_000,
            };
        }

        // 服务器行到达时，优先合并同 Message-ID 的本地行（回填 UID，而不是新增一条）
        let mut merge_into: Option<String> = None;
        if !local_only && !summary.message_id.is_empty() {
            merge_into = tx
                .query_row(
                    "SELECT id FROM email_messages
                     WHERE account_id=?1 AND folder_id=?2 AND message_id=?3 AND local_only=1
                     LIMIT 1",
                    params![summary.account_id, summary.folder_id, summary.message_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
        }

        let target_id = merge_into.clone().unwrap_or_else(|| summary.id.clone());
        if merge_into.is_some() {
            tx.execute(
                "UPDATE email_messages SET
                   uid=?2, message_id=?3, subject=?4, from_name=?5, from_email=?6,
                   to_json=?7, cc_json=?8, date=?9, flags=?10, snippet=?11,
                   body_text=?12, body_html=?13, has_attachments=?14,
                   local_only=0, server_pushed=1, server_uid=?2, body_state='ready'
                 WHERE id=?1",
                params![
                    target_id,
                    uid,
                    summary.message_id,
                    summary.subject,
                    summary.from.name,
                    summary.from.email,
                    to_json,
                    cc_json,
                    summary.date,
                    flags,
                    summary.snippet,
                    body_text,
                    body_html,
                    summary.has_attachments as i32,
                ],
            )
            .map_err(|e| format!("合并邮件失败: {}", e))?;
        } else {
            tx.execute(
                "INSERT INTO email_messages
                 (id, account_id, folder_id, uid, message_id, subject, from_name, from_email,
                  to_json, cc_json, date, flags, snippet, body_text, body_html, has_attachments,
                  marker, body_state,
                  created_at, local_only, server_pushed, server_uid)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'ready',?18,?19,?20,?21)
                 ON CONFLICT(account_id, folder_id, uid) DO UPDATE SET
                   message_id=excluded.message_id, subject=excluded.subject,
                   from_name=excluded.from_name, from_email=excluded.from_email,
                   to_json=excluded.to_json, cc_json=excluded.cc_json, date=excluded.date,
                   flags=excluded.flags, snippet=excluded.snippet, body_text=excluded.body_text,
                   body_html=excluded.body_html, has_attachments=excluded.has_attachments,
                   local_only=excluded.local_only, server_pushed=excluded.server_pushed,
                   server_uid=excluded.server_uid, body_state='ready'",
                params![
                    target_id,
                    summary.account_id,
                    summary.folder_id,
                    uid,
                    summary.message_id,
                    summary.subject,
                    summary.from.name,
                    summary.from.email,
                    to_json,
                    cc_json,
                    summary.date,
                    flags,
                    summary.snippet,
                    body_text,
                    body_html,
                    summary.has_attachments as i32,
                    summary.marker,
                    now,
                    local_only as i32,
                    (!local_only) as i32,
                    if local_only { 0i64 } else { uid as i64 },
                ],
            )
            .map_err(|e| format!("保存邮件失败: {}", e))?;
        }

        tx.execute(
            "DELETE FROM email_attachments WHERE message_id=?1",
            params![target_id],
        )
        .map_err(|e| e.to_string())?;
        for att in attachments {
            tx.execute(
                "INSERT INTO email_attachments (id, message_id, filename, mime, size, path, text)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![att.id, target_id, att.filename, att.mime, att.size, att.path, att.text],
            )
            .map_err(|e| format!("保存附件失败: {}", e))?;
        }
        Ok(())
    }

    pub fn upsert_message(
        &self,
        summary: &EmailSummary,
        cc: &[EmailAddress],
        body_text: &str,
        body_html: &str,
        attachments: &[EmailAttachment],
        local_only: bool,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        Self::upsert_message_in_tx(&tx, summary, cc, body_text, body_html, attachments, local_only)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 一个同步批次的解析结果在同一个 SQLite 事务内落库（大幅减少 fsync/事务开销）。
    pub fn upsert_messages_batch(&self, items: &[MessageBatchItem<'_>]) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        for item in items {
            Self::upsert_message_in_tx(
                &tx,
                item.summary,
                item.cc,
                item.body_text,
                item.body_html,
                item.attachments,
                item.local_only,
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 首次全量索引阶段：只写入摘要字段（主题/发件人/收件人/时间/FLAGS），
    /// 正文标记 `body_state='pending'`，等待后台正文阶段补齐。
    ///
    /// - 已存在同一 UID 且正文已 ready 时只刷新摘要/FLAGS，不覆盖正文；
    /// - 同一文件夹存在同 Message-ID 的 local_only 草稿/已发送时跳过索引行，
    ///   后续正文阶段由 `upsert_message` 合并，避免出现重复草稿。
    /// - 返回是否插入了新的邮件行（已有行更新返回 false）。
    fn upsert_message_index_in_tx(
        tx: &rusqlite::Transaction<'_>,
        summary: &EmailSummary,
    ) -> Result<bool, String> {
        let to_json = serde_json::to_string(&summary.to).unwrap_or_else(|_| "[]".into());
        let flags = summary.flags.join(" ");
        let now = chrono::Utc::now().timestamp();

        if !summary.message_id.trim().is_empty() {
            let local_dup: Option<String> = tx
                .query_row(
                    "SELECT id FROM email_messages
                     WHERE account_id=?1 AND folder_id=?2 AND message_id=?3 AND local_only=1
                     LIMIT 1",
                    params![summary.account_id, summary.folder_id, summary.message_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if local_dup.is_some() {
                return Ok(false);
            }
        }

        let existed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM email_messages
                               WHERE account_id=?1 AND folder_id=?2 AND uid=?3)",
                params![summary.account_id, summary.folder_id, summary.uid],
                |row| Ok(row.get::<_, i32>(0)? != 0),
            )
            .map_err(|e| e.to_string())?;

        tx.execute(
            "INSERT INTO email_messages
              (id, account_id, folder_id, uid, message_id, subject, from_name, from_email,
               to_json, cc_json, date, flags, snippet, body_text, body_html, has_attachments,
               marker, body_state, created_at, local_only, server_pushed, server_uid)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'[]',?10,?11,'','','',0,'','pending',?12,0,1,?4)
             ON CONFLICT(account_id, folder_id, uid) DO UPDATE SET
               message_id=excluded.message_id, subject=excluded.subject,
               from_name=excluded.from_name, from_email=excluded.from_email,
               to_json=excluded.to_json, date=excluded.date, flags=excluded.flags",
            params![
                summary.id,
                summary.account_id,
                summary.folder_id,
                summary.uid,
                summary.message_id,
                summary.subject,
                summary.from.name,
                summary.from.email,
                to_json,
                summary.date,
                flags,
                now,
            ],
        )
        .map_err(|e| format!("保存邮件索引失败: {}", e))?;
        Ok(!existed)
    }

    pub fn upsert_message_index(&self, summary: &EmailSummary) -> Result<bool, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = Self::upsert_message_index_in_tx(&tx, summary)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(inserted)
    }

    /// 索引批次在同一个事务内写入；返回新增的邮件行数。
    pub fn upsert_message_index_batch(&self, summaries: &[EmailSummary]) -> Result<u32, String> {
        if summaries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut inserted = 0u32;
        for summary in summaries {
            if Self::upsert_message_index_in_tx(&tx, summary)? {
                inserted += 1;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(inserted)
    }

    /// Dashboard 专用：一个只读连接内完成当前账号收件箱最新邮件摘要的读取。
    ///
    /// 与原 `accounts().first() → folders().find(inbox) → list_messages(limit=1)`
    /// 选择规则一致；返回状态用于区分“未配置 / 空箱 / 有邮件”。
    pub fn dashboard_latest_inbox(&self) -> Result<DashboardInboxMail, String> {
        let conn = self.read()?;
        let account_id: Option<String> = conn
            .query_row(
                "SELECT id FROM email_accounts ORDER BY created_at ASC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(account_id) = account_id else {
            return Ok(DashboardInboxMail::Unconfigured);
        };
        let folder_id: Option<String> = conn
            .query_row(
                "SELECT id FROM email_folders
                 WHERE account_id=?1 AND role='inbox'
                 ORDER BY name ASC LIMIT 1",
                params![account_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(folder_id) = folder_id else {
            return Ok(DashboardInboxMail::Empty);
        };
        let message = conn
            .query_row(
                "SELECT id, subject, from_name, from_email, date, flags
                 FROM email_messages
                 WHERE account_id=?1 AND folder_id=?2
                 ORDER BY date DESC, uid DESC LIMIT 1",
                params![account_id, folder_id],
                |row| {
                    let flags: String = row.get(5)?;
                    Ok(DashboardInboxMessage {
                        id: row.get(0)?,
                        subject: row.get(1)?,
                        from_name: row.get(2)?,
                        from_email: row.get(3)?,
                        date: row.get(4)?,
                        unread: !flags.contains("\\Seen"),
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(message
            .map(DashboardInboxMail::Message)
            .unwrap_or(DashboardInboxMail::Empty))
    }

    /// 邮件列表。
    ///
    /// - `folder_id` 非空：按文件夹查询；
    /// - `folder_id` 为空且 `marker` 非空：按彩色标记跨文件夹查询（左侧「标记」入口使用）；
    /// - `marker` 同时可作为附加过滤条件。
    pub fn list_messages(&self, query: &super::types::ListQuery) -> Result<Vec<EmailSummary>, String> {
        let conn = self.read()?;
        let limit = query.limit.unwrap_or(50).clamp(1, 200) as i64;
        let offset = query.offset.unwrap_or(0) as i64;
        let marker = query.marker.as_deref().unwrap_or("").trim().to_string();
        let by_marker = query.folder_id.trim().is_empty() && !marker.is_empty();

        let mut sql = String::from(
            "SELECT id, account_id, folder_id, uid, message_id, subject, from_name, from_email,
                    to_json, date, flags, snippet, has_attachments, marker
             FROM email_messages WHERE account_id=?1 AND ",
        );
        if by_marker {
            sql.push_str("marker=?6");
        } else {
            sql.push_str("folder_id=?2 AND (?6='' OR marker=?6)");
        }
        if query.unread_only.unwrap_or(false) {
            sql.push_str(" AND flags NOT LIKE '%Seen%'");
        }
        if query.starred_only.unwrap_or(false) {
            sql.push_str(" AND flags LIKE '%Flagged%'");
        }
        if query.query.as_deref().filter(|q| !q.trim().is_empty()).is_some() {
            sql.push_str(" AND (?3='' OR LOWER(subject) LIKE LOWER(?3) OR LOWER(snippet) LIKE LOWER(?3) OR LOWER(from_email) LIKE LOWER(?3))");
        }
        sql.push_str(" ORDER BY date DESC, uid DESC LIMIT ?4 OFFSET ?5");

        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let like = query
            .query
            .as_deref()
            .filter(|q| !q.trim().is_empty())
            .map(|q| format!("%{}%", q.replace('%', "\\%").replace('_', "\\_")))
            .unwrap_or_default();
        let rows = stmt
            .query_map(
                params![query.account_id, query.folder_id, like, limit, offset, marker],
                |row| {
                    let to_json: String = row.get(8)?;
                    let flags: String = row.get(10)?;
                    let from_name: String = row.get(6)?;
                    let from_email: String = row.get(7)?;
                    Ok(EmailSummary {
                        id: row.get(0)?,
                        account_id: row.get(1)?,
                        folder_id: row.get(2)?,
                        uid: row.get(3)?,
                        message_id: row.get(4)?,
                        subject: row.get(5)?,
                        from: EmailAddress {
                            name: from_name,
                            email: from_email,
                        },
                        to: serde_json::from_str(&to_json).unwrap_or_default(),
                        date: row.get(9)?,
                        unread: !flags.contains("\\Seen"),
                        starred: flags.contains("\\Flagged"),
                        flags: flags.split_whitespace().map(str::to_string).collect(),
                        snippet: row.get(11)?,
                        has_attachments: row.get::<_, i32>(12)? != 0,
                        marker: row.get(13)?,
                    })
                },
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn message(&self, id: &str) -> Result<Option<EmailDetail>, String> {
        let conn = self.read()?;
        let row = conn
            .query_row(
            "SELECT id, account_id, folder_id, uid, message_id, subject, from_name, from_email,
                    to_json, cc_json, date, flags, snippet, body_text, body_html, has_attachments,
                    marker, body_state
             FROM email_messages WHERE id=?1",
                params![id],
                |row| {
                    let to_json: String = row.get(8)?;
                    let cc_json: String = row.get(9)?;
                    let flags: String = row.get(11)?;
                    let from_name: String = row.get(6)?;
                    let from_email: String = row.get(7)?;
                    Ok(EmailDetail {
                        summary: EmailSummary {
                            id: row.get(0)?,
                            account_id: row.get(1)?,
                            folder_id: row.get(2)?,
                            uid: row.get(3)?,
                            message_id: row.get(4)?,
                            subject: row.get(5)?,
                            from: EmailAddress {
                                name: from_name,
                                email: from_email,
                            },
                            to: serde_json::from_str(&to_json).unwrap_or_default(),
                            date: row.get(10)?,
                            unread: !flags.contains("\\Seen"),
                            starred: flags.contains("\\Flagged"),
                            flags: flags.split_whitespace().map(str::to_string).collect(),
                            snippet: row.get(12)?,
                            has_attachments: row.get::<_, i32>(15)? != 0,
                            marker: row.get(16)?,
                        },
                        cc: serde_json::from_str(&cc_json).unwrap_or_default(),
                        body_text: row.get(13)?,
                        body_html: row.get(14)?,
                        attachments: Vec::new(),
                        body_state: row.get(17)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(mut detail) = row else {
            return Ok(None);
        };
        let mut stmt = conn
            .prepare(
                "SELECT id, filename, mime, size, path, text FROM email_attachments WHERE message_id=?1",
            )
            .map_err(|e| e.to_string())?;
        detail.attachments = stmt
            .query_map(params![detail.summary.id], |row| {
                Ok(EmailAttachment {
                    id: row.get(0)?,
                    filename: row.get(1)?,
                    mime: row.get(2)?,
                    size: row.get(3)?,
                    path: row.get(4)?,
                    text: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(Some(detail))
    }

    /// 本地移动到另一文件夹。
    ///
    /// 目标文件夹的 UID 空间与源文件夹不同，**不能沿用源 UID**：
    /// 这里把行标记为 local_only 并分配新的本地高位 UID，等目标文件夹下次同步时
    /// 按 Message-ID 合并并回填真实 UID。目标里已有同 Message-ID 的行时直接合并去重。
    pub fn move_message(&self, id: &str, to_folder_id: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let (account_id, message_id): (String, String) = tx
            .query_row(
                "SELECT account_id, message_id FROM email_messages WHERE id=?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| format!("读取待移动邮件失败: {}", e))?;

        // 只有存在稳定 Message-ID 时才做去重；空字符串会匹配到所有缺 Message-ID 的邮件。
        let dup: Option<String> = if message_id.trim().is_empty() {
            None
        } else {
            tx.query_row(
                "SELECT id FROM email_messages
                 WHERE account_id=?1 AND folder_id=?2 AND message_id=?3 AND id<>?4
                 LIMIT 1",
                params![account_id, to_folder_id, message_id, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
        };

        if dup.is_some() {
            // 目标已有同一封：删除源行即可（保留目标行）
            tx.execute("DELETE FROM email_attachments WHERE message_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_vectors WHERE email_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_index_jobs WHERE message_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_relations WHERE email_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_messages WHERE id=?1", params![id])
                .map_err(|e| e.to_string())?;
        } else {
            let max: Option<i64> = tx
                .query_row(
                    "SELECT MAX(uid) FROM email_messages
                     WHERE account_id=?1 AND folder_id=?2 AND uid >= 3000000000",
                    params![account_id, to_folder_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            let uid = match max {
                Some(v) => (v as u32).saturating_add(1),
                None => 3_000_000_000,
            };
            tx.execute(
                "UPDATE email_messages
                 SET folder_id=?2, uid=?3, local_only=1, server_pushed=0
                 WHERE id=?1",
                params![id, to_folder_id, uid],
            )
            .map_err(|e| format!("移动邮件失败: {}", e))?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 本地删除邮件及其附件记录。
    pub fn delete_message(&self, id: &str) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_attachments WHERE message_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_vectors WHERE email_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_index_jobs WHERE message_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_relations WHERE email_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_messages WHERE id=?1", params![id])
            .map_err(|e| format!("删除邮件失败: {}", e))?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_flags(&self, id: &str, flags: &[String]) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_messages SET flags=?2 WHERE id=?1",
            params![id, flags.join(" ")],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_folder_counts(&self, folder_id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_folders SET
                total=(SELECT COUNT(*) FROM email_messages WHERE folder_id=?1),
                unread=(SELECT COUNT(*) FROM email_messages WHERE folder_id=?1 AND flags NOT LIKE '%Seen%')
             WHERE id=?1",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }



    /// 更新草稿正文与附件（保持同一 draft id，供"续写"使用）。
    pub fn update_draft(
        &self,
        id: &str,
        subject: &str,
        to: &[EmailAddress],
        cc: &[EmailAddress],
        snippet: &str,
        body_text: &str,
        attachments: &[EmailAttachment],
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let to_json = serde_json::to_string(to).unwrap_or_else(|_| "[]".into());
        let cc_json = serde_json::to_string(cc).unwrap_or_else(|_| "[]".into());
        let n = tx
            .execute(
                "UPDATE email_messages SET subject=?2, to_json=?3, cc_json=?4,
                        snippet=?5, body_text=?6, has_attachments=?7
                 WHERE id=?1",
                params![
                    id,
                    subject,
                    to_json,
                    cc_json,
                    snippet,
                    body_text,
                    (!attachments.is_empty()) as i32
                ],
            )
            .map_err(|e| format!("更新草稿失败: {}", e))?;
        if n == 0 {
            return Err("草稿不存在".to_string());
        }
        tx.execute("DELETE FROM email_attachments WHERE message_id=?1", params![id])
            .map_err(|e| e.to_string())?;
        for att in attachments {
            tx.execute(
                "INSERT INTO email_attachments (id, message_id, filename, mime, size, path, text)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![att.id, id, att.filename, att.mime, att.size, att.path, att.text],
            )
            .map_err(|e| format!("保存草稿附件失败: {}", e))?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 清空一个文件夹的全部本地邮件（垃圾箱清空）。
    pub fn delete_all_in_folder(&self, folder_id: &str) -> Result<u32, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let removed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM email_messages WHERE folder_id=?1",
                params![folder_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_attachments WHERE message_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_vectors WHERE email_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_index_jobs WHERE message_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_relations WHERE email_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM email_messages WHERE folder_id=?1", params![folder_id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed as u32)
    }

    /// 读取文件夹同步检查点。
    pub fn sync_state(&self, account_id: &str, folder_path: &str) -> Result<Option<SyncState>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT account_id, folder_path, uid_validity, uid_next, oldest_synced_uid,
                    history_done, last_sync_at, last_success_at, status, last_error,
                    initial_index_done, initial_sync_done, initial_high_uid,
                    last_reconcile_at, last_flags_at, consecutive_failures, next_retry_at
             FROM email_sync_state WHERE account_id=?1 AND folder_path=?2",
            params![account_id, folder_path],
            |row| {
                Ok(SyncState {
                    account_id: row.get(0)?,
                    folder_path: row.get(1)?,
                    uid_validity: row.get(2)?,
                    uid_next: row.get(3)?,
                    oldest_synced_uid: row.get(4)?,
                    history_done: row.get::<_, i32>(5)? != 0,
                    last_sync_at: row.get(6)?,
                    last_success_at: row.get(7)?,
                    status: row.get(8)?,
                    last_error: row.get(9)?,
                    initial_index_done: row.get::<_, i32>(10)? != 0,
                    initial_sync_done: row.get::<_, i32>(11)? != 0,
                    initial_high_uid: row.get(12)?,
                    last_reconcile_at: row.get(13)?,
                    last_flags_at: row.get(14)?,
                    consecutive_failures: row.get::<_, i64>(15)? as u32,
                    next_retry_at: row.get(16)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn upsert_sync_state(&self, state: &SyncState) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO email_sync_state
             (account_id, folder_path, uid_validity, uid_next, oldest_synced_uid,
              history_done, last_sync_at, last_success_at, status, last_error,
              initial_index_done, initial_sync_done, initial_high_uid,
              last_reconcile_at, last_flags_at, consecutive_failures, next_retry_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
             ON CONFLICT(account_id, folder_path) DO UPDATE SET
               uid_validity=excluded.uid_validity, uid_next=excluded.uid_next,
               oldest_synced_uid=excluded.oldest_synced_uid, history_done=excluded.history_done,
               last_sync_at=excluded.last_sync_at, last_success_at=excluded.last_success_at,
               status=excluded.status, last_error=excluded.last_error,
               initial_index_done=excluded.initial_index_done,
               initial_sync_done=excluded.initial_sync_done,
               initial_high_uid=excluded.initial_high_uid,
               last_reconcile_at=excluded.last_reconcile_at,
               last_flags_at=excluded.last_flags_at,
               consecutive_failures=excluded.consecutive_failures,
               next_retry_at=excluded.next_retry_at",
            params![
                state.account_id,
                state.folder_path,
                state.uid_validity,
                state.uid_next,
                state.oldest_synced_uid,
                state.history_done as i32,
                state.last_sync_at,
                state.last_success_at,
                state.status,
                state.last_error,
                state.initial_index_done as i32,
                state.initial_sync_done as i32,
                state.initial_high_uid,
                state.last_reconcile_at,
                state.last_flags_at,
                state.consecutive_failures as i64,
                state.next_retry_at,
            ],
        )
        .map_err(|e| format!("保存同步状态失败: {}", e))?;
        Ok(())
    }

    /// 把待拉取 UID 幂等写入持久化同步队列。
    /// `source`: `initial` | `delta`；`stage`: `index` | `body` | `full`。
    pub fn enqueue_sync_uids(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uids: &[u32],
        stage: &str,
        source: &str,
    ) -> Result<usize, String> {
        if uids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp();
        let mut inserted = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR IGNORE INTO email_sync_queue
                     (account_id, folder_path, uid, uid_validity, stage, source, attempts, next_retry_at, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,0,0,?7)",
                )
                .map_err(|e| e.to_string())?;
            for uid in uids {
                inserted += stmt
                    .execute(params![
                        account_id,
                        folder_path,
                        *uid,
                        uid_validity,
                        stage,
                        source,
                        now
                    ])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(inserted)
    }

    /// 获取到期可执行的队列项（优先级：新增完整邮件 > 首次索引 > 首次正文；同阶段新 UID 优先）。
    pub fn due_sync_queue(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        limit: u32,
    ) -> Result<Vec<SyncQueueItem>, String> {
        let conn = self.read()?;
        let now = chrono::Utc::now().timestamp();
        let mut stmt = conn
            .prepare(
                "SELECT uid, stage, source, attempts
                 FROM email_sync_queue
                 WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND next_retry_at<=?4
                   AND stage IN ('full','index','body')
                 ORDER BY CASE stage WHEN 'full' THEN 0 WHEN 'index' THEN 1 WHEN 'body' THEN 2 ELSE 3 END,
                          CASE source WHEN 'delta' THEN 0 ELSE 1 END,
                          uid DESC
                 LIMIT ?5",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![account_id, folder_path, uid_validity, now, limit],
                |row| {
                    Ok(SyncQueueItem {
                        uid: row.get(0)?,
                        stage: row.get(1)?,
                        source: row.get(2)?,
                        attempts: row.get::<_, i64>(3)? as u32,
                    })
                },
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// 索引成功后把队列项推进到正文阶段（正文补齐用）。
    pub fn advance_sync_queue_stage(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uid: u32,
        stage: &str,
    ) -> Result<bool, String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE email_sync_queue
                 SET stage=?5, attempts=0, next_retry_at=0
                 WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND uid=?4",
                params![account_id, folder_path, uid_validity, uid, stage],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// 单个 UID 拉取/解析失败：保留队列项并安排退避重试，不影响其它邮件。
    pub fn fail_sync_queue_item(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uid: u32,
        stage: &str,
        attempts: u32,
        next_retry_at: i64,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_sync_queue
             SET attempts=?6, next_retry_at=?7
             WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND uid=?4 AND stage=?5",
            params![account_id, folder_path, uid_validity, uid, stage, attempts as i64, next_retry_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 达到最大重试次数的毒丸 UID：移出活跃队列（保留记录，不再阻塞首轮完成/持续重试）。
    pub fn park_sync_queue_item(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uid: u32,
        stage: &str,
        attempts: u32,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_sync_queue
             SET stage='failed', attempts=?6, next_retry_at=0
             WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND uid=?4 AND stage=?5",
            params![account_id, folder_path, uid_validity, uid, stage, attempts as i64],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 某一批 UID 的网络拉取失败时，把它们延后重试（防止网络失败后的空转热循环）。
    pub fn defer_sync_queue_items(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uids: &[u32],
        next_retry_at: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE email_sync_queue SET next_retry_at=?5
                     WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND uid=?4
                       AND stage IN ('full','index','body')",
                )
                .map_err(|e| e.to_string())?;
            for uid in uids {
                stmt.execute(params![account_id, folder_path, uid_validity, uid, next_retry_at])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 文件夹 SELECT/SEARCH 失败时，延后该文件夹全部到期队列项。
    pub fn defer_due_sync_queue(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        next_retry_at: i64,
    ) -> Result<usize, String> {
        let conn = self.lock()?;
        let now = chrono::Utc::now().timestamp();
        conn.execute(
            "UPDATE email_sync_queue SET next_retry_at=?5
             WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND next_retry_at<=?4
               AND stage IN ('full','index','body')",
            params![account_id, folder_path, uid_validity, now, next_retry_at],
        )
        .map_err(|e| e.to_string())
    }

    /// 完成一批 UID：从队列删除（仅在邮件已成功落库后调用）。
    pub fn complete_sync_queue_items(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        uids: &[u32],
    ) -> Result<usize, String> {
        if uids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut removed = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "DELETE FROM email_sync_queue
                     WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND uid=?4",
                )
                .map_err(|e| e.to_string())?;
            for uid in uids {
                removed += stmt
                    .execute(params![account_id, folder_path, uid_validity, uid])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed)
    }

    pub fn clear_sync_queue(&self, account_id: &str, folder_path: &str) -> Result<usize, String> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM email_sync_queue WHERE account_id=?1 AND folder_path=?2",
            params![account_id, folder_path],
        )
        .map_err(|e| e.to_string())
    }

    pub fn sync_queue_count(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
    ) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_sync_queue
             WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3
               AND stage IN ('full','index','body')",
            params![account_id, folder_path, uid_validity],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn sync_queue_stage_count(
        &self,
        account_id: &str,
        folder_path: &str,
        uid_validity: u32,
        stage: &str,
    ) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_sync_queue
             WHERE account_id=?1 AND folder_path=?2 AND uid_validity=?3 AND stage=?4",
            params![account_id, folder_path, uid_validity, stage],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn account_pending_sync_count(&self, account_id: &str) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_sync_queue
             WHERE account_id=?1 AND stage IN ('full','index','body')",
            params![account_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn account_due_sync_count(&self, account_id: &str) -> Result<u32, String> {
        let conn = self.read()?;
        let now = chrono::Utc::now().timestamp();
        conn.query_row(
            "SELECT COUNT(*) FROM email_sync_queue
             WHERE account_id=?1 AND next_retry_at<=?2 AND stage='full'",
            params![account_id, now],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    /// 下一次需要唤醒后台同步的时间（用于毒丸/失败退避时精确 sleep，避免 3s 轮询）。
    pub fn account_next_sync_retry_at(&self, account_id: &str) -> Result<Option<i64>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT MIN(next_retry_at) FROM email_sync_queue
             WHERE account_id=?1 AND next_retry_at>0 AND stage IN ('full','index','body')",
            params![account_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn sync_queue_failed_count(&self, account_id: &str) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_sync_queue WHERE account_id=?1 AND stage='failed'",
            params![account_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn has_pending_initial_sync(&self, account_id: &str) -> Result<bool, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM email_folders f
                LEFT JOIN email_sync_state s
                  ON s.account_id=f.account_id AND s.folder_path=f.path
                WHERE f.account_id=?1
                  AND (s.account_id IS NULL OR s.initial_sync_done=0 OR s.initial_high_uid=0)
             )",
            params![account_id],
            |row| Ok(row.get::<_, i32>(0)? != 0),
        )
        .map_err(|e| e.to_string())
    }

    /// 本地已缓存的邮件数量（用于和服务器 EXISTS 对比，判断是否需要核对删除）。
    pub fn folder_message_count(&self, folder_id: &str) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_messages WHERE folder_id=?1 AND local_only=0",
            params![folder_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    /// 本地已缓存的 UID 集合。
    pub fn folder_uids(&self, folder_id: &str) -> Result<Vec<u32>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare("SELECT uid FROM email_messages WHERE folder_id=?1 AND local_only=0 ORDER BY uid ASC")
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![folder_id], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// UIDVALIDITY 变化时清理该文件夹的**服务器邮件**缓存。
    ///
    /// 注意：本地创建的草稿 / 已发送副本（local_only=1）没有服务器 UID，必须保留，
    /// 否则服务器重建文件夹会连带清掉用户尚未发送的草稿。
    pub fn purge_folder_messages(&self, folder_id: &str) -> Result<u32, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let removed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM email_messages WHERE folder_id=?1 AND local_only=0",
                params![folder_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_attachments WHERE message_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_vectors WHERE email_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_index_jobs WHERE message_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_relations WHERE email_id IN
                 (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_messages WHERE folder_id=?1 AND local_only=0",
            params![folder_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed as u32)
    }

    /// UIDVALIDITY 变化时原子重置：清服务器邮件映射 + 待拉取队列 + 同步状态；
    /// 本地草稿/已发送副本（local_only）保留。部署层应在新全量成功前决定是否展示旧缓存。
    pub fn reset_folder_for_uidvalidity(
        &self,
        account_id: &str,
        folder_path: &str,
        folder_id: &str,
    ) -> Result<u32, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let removed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM email_messages WHERE folder_id=?1 AND local_only=0",
                params![folder_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        for sql in [
            "DELETE FROM email_attachments WHERE message_id IN (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            "DELETE FROM email_vectors WHERE email_id IN (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            "DELETE FROM email_index_jobs WHERE message_id IN (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            "DELETE FROM email_relations WHERE email_id IN (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            "DELETE FROM email_pending_flags WHERE message_id IN (SELECT id FROM email_messages WHERE folder_id=?1 AND local_only=0)",
            "DELETE FROM email_messages WHERE folder_id=?1 AND local_only=0",
        ] {
            tx.execute(sql, params![folder_id]).map_err(|e| e.to_string())?;
        }
        tx.execute(
            "DELETE FROM email_sync_queue WHERE account_id=?1 AND folder_path=?2",
            params![account_id, folder_path],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM email_sync_state WHERE account_id=?1 AND folder_path=?2",
            params![account_id, folder_path],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed as u32)
    }

    /// 删除服务器上已不存在的本地邮件（EXPUNGE 核对）。
    pub fn delete_messages_by_uids(&self, folder_id: &str, uids: &[u32]) -> Result<u32, String> {
        if uids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut removed = 0u32;
        for uid in uids {
            let id: Option<String> = tx
                .query_row(
                    "SELECT id FROM email_messages WHERE folder_id=?1 AND uid=?2",
                    params![folder_id, uid],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some(id) = id else { continue };
            tx.execute("DELETE FROM email_attachments WHERE message_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_vectors WHERE email_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_index_jobs WHERE message_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_relations WHERE email_id=?1", params![id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM email_messages WHERE id=?1", params![id])
                .map_err(|e| e.to_string())?;
            removed += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(removed)
    }

    /// 按 (folder, uid) 更新 FLAGS（服务器状态合并）。
    pub fn upsert_flags_by_uid(&self, folder_id: &str, uid: u32, flags: &[String]) -> Result<bool, String> {
        let conn = self.lock()?;
        let new_flags = flags.join(" ");
        let old: Option<String> = conn
            .query_row(
                "SELECT flags FROM email_messages WHERE folder_id=?1 AND uid=?2",
                params![folder_id, uid],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if old.as_deref() == Some(new_flags.as_str()) {
            return Ok(false);
        }
        conn.execute(
            "UPDATE email_messages SET flags=?3 WHERE folder_id=?1 AND uid=?2",
            params![folder_id, uid, new_flags],
        )
        .map_err(|e| e.to_string())?;
        Ok(true)
    }

    pub fn message_id_by_uid(&self, folder_id: &str, uid: u32) -> Result<Option<String>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT id FROM email_messages WHERE folder_id=?1 AND uid=?2",
            params![folder_id, uid],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// 取出到期的索引任务（含正文，供 embedding 使用）。
    pub fn due_index_jobs(&self, limit: u32) -> Result<Vec<(i64, String, String, u32)>, String> {
        let conn = self.read()?;
        let now = chrono::Utc::now().timestamp();
        let mut stmt = conn
            .prepare(
                "SELECT j.id, j.message_id,
                        m.subject || ' ' || m.snippet || ' ' || substr(m.body_text, 1, 2000),
                        j.retry_count
                 FROM email_index_jobs j
                 JOIN email_messages m ON m.id = j.message_id
                 WHERE j.status IN ('pending','failed') AND j.next_retry_at <= ?1
                 ORDER BY j.id ASC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![now, limit.clamp(1, 200) as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u32>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
    }

    pub fn mark_index_job(&self, job_id: i64, status: &str, retry: u32, next_retry_at: i64) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_index_jobs SET status=?2, retry_count=?3, next_retry_at=?4, updated_at=?5 WHERE id=?1",
            params![job_id, status, retry, next_retry_at, chrono::Utc::now().timestamp()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 应用重启后把遗留的 running 任务重新置为 pending，避免任务永久卡住。
    pub fn reset_running_index_jobs(&self) -> Result<u32, String> {
        let conn = self.lock()?;
        let n = conn
            .execute(
                "UPDATE email_index_jobs SET status='pending', updated_at=?1 WHERE status='running'",
                params![chrono::Utc::now().timestamp()],
            )
            .map_err(|e| e.to_string())?;
        Ok(n as u32)
    }

    pub fn pending_index_job_count(&self) -> Result<u32, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT COUNT(*) FROM email_index_jobs WHERE status IN ('pending','failed')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    }

    /// 服务器上的真实 UID（0 表示未知）。
    pub fn server_uid(&self, id: &str) -> Result<Option<u32>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT server_uid FROM email_messages WHERE id=?1",
            params![id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map(|v| v.map(|v| v.max(0) as u32).filter(|v| *v > 0))
        .map_err(|e| e.to_string())
    }

    /// 记录服务器 UID：同时视为"已同步"（可用于移动回填、草稿替换、已发送归档）。
    pub fn set_server_uid(&self, id: &str, uid: u32) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_messages
             SET server_uid=?2, uid=?2, local_only=0, server_pushed=1
             WHERE id=?1",
            params![id, uid],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 草稿是否已成功 APPEND 到服务器。
    pub fn is_server_pushed(&self, id: &str) -> Result<bool, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT server_pushed FROM email_messages WHERE id=?1",
            params![id],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map(|v| v.map(|v| v != 0).unwrap_or(false))
        .map_err(|e| e.to_string())
    }

    pub fn mark_server_pushed(&self, id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_messages SET server_pushed=1 WHERE id=?1",
            params![id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 该邮件是否为本地创建（草稿/已发送副本，没有服务器 UID）。
    pub fn is_local_only(&self, id: &str) -> Result<bool, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT local_only FROM email_messages WHERE id=?1",
            params![id],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map(|v| v.map(|v| v != 0).unwrap_or(false))
        .map_err(|e| e.to_string())
    }

    /// 待同步 FLAGS 失败一次 +1，返回新的重试次数。
    pub fn bump_flag_retry(&self, message_id: &str) -> Result<u32, String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_pending_flags SET retry_count = retry_count + 1 WHERE message_id=?1",
            params![message_id],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT retry_count FROM email_pending_flags WHERE message_id=?1",
            params![message_id],
            |row| row.get(0),
        )
        .optional()
        .map(|v| v.unwrap_or(0))
        .map_err(|e| e.to_string())
    }

    /// 记录离线期间未提交到服务器的 FLAGS 变更（冲突合并用）。
    pub fn enqueue_flag_op(
        &self,
        message_id: &str,
        seen: Option<bool>,
        starred: Option<bool>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        let now = chrono::Utc::now().timestamp();
        // 合并：同一封邮件多次操作时保留最新值，未涉及的字段沿用旧值。
        conn.execute(
            "INSERT INTO email_pending_flags (message_id, seen, starred, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(message_id) DO UPDATE SET
               seen = COALESCE(excluded.seen, email_pending_flags.seen),
               starred = COALESCE(excluded.starred, email_pending_flags.starred),
               updated_at = excluded.updated_at",
            params![
                message_id,
                seen.map(|v| v as i32),
                starred.map(|v| v as i32),
                now
            ],
        )
        .map_err(|e| format!("记录待同步状态失败: {}", e))?;
        Ok(())
    }

    pub fn clear_flag_op(&self, message_id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM email_pending_flags WHERE message_id=?1",
            params![message_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 取出待推送的 FLAGS 变更（关联出 folder path 与 uid 供 IMAP 使用）。
    pub fn pending_flag_ops(&self, account_id: &str) -> Result<Vec<PendingFlagOp>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare(
                "SELECT p.message_id, m.account_id, f.path, m.uid, p.seen, p.starred, p.retry_count
                 FROM email_pending_flags p
                 JOIN email_messages m ON m.id = p.message_id
                 JOIN email_folders f ON f.id = m.folder_id
                 WHERE m.account_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![account_id], |row| {
            Ok(PendingFlagOp {
                message_id: row.get(0)?,
                account_id: row.get(1)?,
                folder_path: row.get(2)?,
                uid: row.get(3)?,
                seen: row.get::<_, Option<i32>>(4)?.map(|v| v != 0),
                starred: row.get::<_, Option<i32>>(5)?.map(|v| v != 0),
                retry_count: row.get::<_, u32>(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
    }

    /// 设置彩色标记（仅本地，不同步 IMAP）。
    pub fn set_marker(&self, id: &str, marker: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE email_messages SET marker=?2 WHERE id=?1",
            params![id, marker],
        )
        .map_err(|e| format!("设置标记失败: {}", e))?;
        Ok(())
    }

    /// 统计某账号各标记颜色的邮件数（左侧「标记」入口用）。
    pub fn marker_counts(&self, account_id: &str) -> Result<Vec<(String, u32)>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare(
                "SELECT marker, COUNT(*) FROM email_messages
                 WHERE account_id=?1 AND marker<>''
                 GROUP BY marker",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![account_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
    }

    pub fn fts_available(&self) -> bool { self.fts }

    pub fn upsert_embedding(&self, email_id: &str, vector: &[f32]) -> Result<(), String> {
        let blob: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO email_vectors (email_id, embedding, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(email_id) DO UPDATE SET embedding=excluded.embedding, updated_at=excluded.updated_at",
            params![email_id, blob, chrono::Utc::now().timestamp()],
        )
        .map_err(|e| format!("保存邮件向量失败: {}", e))?;
        Ok(())
    }

    pub fn load_embeddings(&self) -> Result<Vec<(String, Vec<f32>)>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare("SELECT email_id, embedding FROM email_vectors")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let blob: Vec<u8> = row.get(1)?;
                let vector = blob
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                Ok((id, vector))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn search_fts(&self, query: &str, limit: u32) -> Result<Vec<EmailSummary>, String> {
        if !self.fts {
            return self.search_all(query, limit);
        }
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|t| t.replace('"', ""))
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{}\"", t))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let expr = terms.join(" OR ");
        let ids: Vec<String> = {
            let conn = self.read()?;
            let mut stmt = conn
                .prepare(
                    "SELECT m.id FROM email_fts f JOIN email_messages m ON m.rowid=f.rowid
                     WHERE email_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            stmt.query_map(params![expr, limit.clamp(1, 100) as i64], |row| row.get(0))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let mut out = Vec::new();
        for id in ids {
            if let Some(detail) = self.message(&id)? {
                out.push(detail.summary);
            }
        }
        Ok(out)
    }

    /// 建立"邮件 → 知识文档"关系。
    ///
    /// 这是向量化的**唯一触发点**：只有用户手动沉淀（生成文档）才会调用它，
    /// 从而为这封邮件建立 embedding 任务；同步/轮询/发送都不会入队。
    pub fn add_relation(&self, email_id: &str, doc_path: &str) -> Result<(), String> {
        let conn = self.lock()?;
        let now = chrono::Utc::now().timestamp();
        conn.execute(
            "INSERT OR IGNORE INTO email_relations (email_id, doc_path, relation_type, created_at)
             VALUES (?1, ?2, 'derived_from', ?3)",
            params![email_id, doc_path, now],
        )
        .map_err(|e| format!("保存邮件关联失败: {}", e))?;
        // 只有还没有向量的邮件才建任务（重复沉淀不重复入队）
        conn.execute(
            "INSERT OR IGNORE INTO email_index_jobs
                (message_id, job_type, status, created_at, updated_at)
             SELECT ?1, 'embedding', 'pending', ?2, ?2
             WHERE NOT EXISTS (SELECT 1 FROM email_vectors v WHERE v.email_id = ?1)",
            params![email_id, now],
        )
        .map_err(|e| format!("建立邮件索引任务失败: {}", e))?;
        Ok(())
    }

    /// 取某个邮件的待执行索引任务（沉淀后立即处理用）。
    pub fn due_job_for(&self, message_id: &str) -> Result<Option<(i64, String, u32)>, String> {
        let conn = self.read()?;
        conn.query_row(
            "SELECT j.id, m.subject || ' ' || m.snippet || ' ' || substr(m.body_text, 1, 2000),
                    j.retry_count
             FROM email_index_jobs j
             JOIN email_messages m ON m.id = j.message_id
             WHERE j.message_id = ?1 AND j.status IN ('pending','failed')",
            params![message_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, u32>(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn related_docs(&self, email_id: &str) -> Result<Vec<String>, String> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare("SELECT doc_path FROM email_relations WHERE email_id=?1 ORDER BY created_at DESC")
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![email_id], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn emails_for_doc(&self, doc_path: &str) -> Result<Vec<String>, String> {
        let conn = self.read()?;
        let alt = doc_path.replace('/', "\\");
        let mut stmt = conn
            .prepare("SELECT email_id FROM email_relations WHERE doc_path=?1 OR doc_path=?2 ORDER BY created_at DESC")
            .map_err(|e| e.to_string())?;
        stmt.query_map(params![doc_path, alt], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn search_all(&self, query: &str, limit: u32) -> Result<Vec<EmailSummary>, String> {
        let conn = self.read()?;
        let like = format!("%{}%", query.trim().replace('%', "\\%").replace('_', "\\_"));
        let limit = limit.clamp(1, 100) as i64;
        let mut stmt = conn
            .prepare(
                "SELECT id, account_id, folder_id, uid, message_id, subject, from_name, from_email,
                        to_json, date, flags, snippet, has_attachments, marker
                 FROM email_messages
                 WHERE subject LIKE ?1 ESCAPE '\\'
                    OR snippet LIKE ?1 ESCAPE '\\'
                    OR body_text LIKE ?1 ESCAPE '\\'
                    OR from_email LIKE ?1 ESCAPE '\\'
                    OR EXISTS (SELECT 1 FROM email_attachments a WHERE a.message_id=email_messages.id AND a.text LIKE ?1 ESCAPE '\\')
                 ORDER BY date DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![like, limit], |row| {
                let to_json: String = row.get(8)?;
                let flags: String = row.get(10)?;
                let from_name: String = row.get(6)?;
                let from_email: String = row.get(7)?;
                Ok(EmailSummary {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    folder_id: row.get(2)?,
                    uid: row.get(3)?,
                    message_id: row.get(4)?,
                    subject: row.get(5)?,
                    from: EmailAddress { name: from_name, email: from_email },
                    to: serde_json::from_str(&to_json).unwrap_or_default(),
                    date: row.get(9)?,
                    unread: !flags.contains("\\Seen"),
                    starred: flags.contains("\\Flagged"),
                    flags: flags.split_whitespace().map(str::to_string).collect(),
                    snippet: row.get(11)?,
                    has_attachments: row.get::<_, i32>(12)? != 0,
                    marker: row.get(13)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn insert_sent(
        &self,
        message: &EmailSummary,
        cc: &[EmailAddress],
        body_text: &str,
        body_html: &str,
    ) -> Result<(), String> {
        self.upsert_message(message, cc, body_text, body_html, &[], true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::email::types::{EmailAddress, EmailSummary, ListQuery};

    fn account() -> EmailAccount {
        EmailAccount {
            id: "acc-1".into(),
            display_name: "Work".into(),
            email: "me@example.com".into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            imap_tls: "ssl".into(),
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            smtp_tls: "ssl".into(),
            username: "me@example.com".into(),
            auth_kind: "password".into(),
        }
    }

    #[test]
    fn store_roundtrip_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        assert_eq!(store.accounts().unwrap().len(), 1);

        let folder = EmailFolder {
            id: "acc-1:INBOX".into(),
            account_id: "acc-1".into(),
            path: "INBOX".into(),
            name: "INBOX".into(),
            role: "inbox".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();

        let summary = EmailSummary {
            id: "acc-1:acc-1:INBOX:7".into(),
            account_id: "acc-1".into(),
            folder_id: folder.id.clone(),
            uid: 7,
            message_id: "<m7@example.com>".into(),
            subject: "Hello".into(),
            from: EmailAddress { name: "Alice".into(), email: "alice@example.com".into() },
            to: vec![EmailAddress { name: "Me".into(), email: "me@example.com".into() }],
            date: 1_700_000_000,
            flags: vec![r"\Seen".into()],
            snippet: "hi".into(),
            has_attachments: false,
            unread: false,
            starred: false,
            marker: String::new(),
        };
        let att = EmailAttachment {
            id: "att-1".into(),
            filename: "notes.md".into(),
            mime: "text/markdown".into(),
            size: 10,
            path: "/tmp/notes.md".into(),
            text: "attachment-only-token".into(),
        };
        store.upsert_message(&summary, &[], "hi", "<p>hi</p>", &[att], false).unwrap();
        store.update_folder_counts(&folder.id).unwrap();

        let list = store.list_messages(&ListQuery {
            account_id: "acc-1".into(),
            folder_id: folder.id.clone(),
            limit: Some(20),
            offset: Some(0),
            unread_only: Some(false),
            starred_only: Some(false),
            query: None,
            marker: None,
        }).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subject, "Hello");

        store.set_flags(&summary.id, &[r"\Seen".into(), r"\Flagged".into()]).unwrap();
        let detail = store.message(&summary.id).unwrap().unwrap();
        assert!(detail.summary.starred);
        assert!(!detail.summary.unread);

        store.add_relation(&summary.id, "邮件沉淀/hello.md").unwrap();
        assert_eq!(store.related_docs(&summary.id).unwrap().len(), 1);
        assert_eq!(store.emails_for_doc("邮件沉淀/hello.md").unwrap().len(), 1);
        assert_eq!(store.search_all("Hello", 10).unwrap().len(), 1);
        if store.fts_available() {
            assert_eq!(store.search_fts("Hello", 10).unwrap().len(), 1);
        }
        assert_eq!(store.search_all("attachment-only-token", 10).unwrap().len(), 1);
        assert_eq!(store.message(&summary.id).unwrap().unwrap().attachments.len(), 1);
    }

    #[test]
    fn dashboard_latest_inbox_distinguishes_states_and_picks_latest() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        assert!(matches!(
            store.dashboard_latest_inbox().unwrap(),
            DashboardInboxMail::Unconfigured
        ));
        store.add_account(&account()).unwrap();
        assert!(matches!(
            store.dashboard_latest_inbox().unwrap(),
            DashboardInboxMail::Empty
        ));
        let folder = EmailFolder {
            id: "acc-1:INBOX".into(),
            account_id: "acc-1".into(),
            path: "INBOX".into(),
            name: "INBOX".into(),
            role: "inbox".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();
        assert!(matches!(
            store.dashboard_latest_inbox().unwrap(),
            DashboardInboxMail::Empty
        ));

        let make = |id: &str, uid: u32, date: i64, subject: &str, flags: Vec<String>| EmailSummary {
            id: id.into(),
            account_id: "acc-1".into(),
            folder_id: folder.id.clone(),
            uid,
            message_id: format!("<{id}@example.com>"),
            subject: subject.into(),
            from: EmailAddress { name: "Alice".into(), email: "alice@example.com".into() },
            to: vec![],
            date,
            flags,
            snippet: String::new(),
            has_attachments: false,
            unread: true,
            starred: false,
            marker: String::new(),
        };
        let old = make("old", 1, 100, "Old", vec![r"\Seen".into()]);
        let newer = make("newer", 2, 200, "Newer", vec![]);
        store.upsert_message(&old, &[], "", "", &[], false).unwrap();
        store.upsert_message(&newer, &[], "", "", &[], false).unwrap();
        match store.dashboard_latest_inbox().unwrap() {
            DashboardInboxMail::Message(message) => {
                assert_eq!(message.id, "newer");
                assert_eq!(message.subject, "Newer");
                assert_eq!(message.from_name, "Alice");
                assert_eq!(message.date, 200);
                assert!(message.unread);
            }
            other => panic!("应返回最新邮件，实际为 {other:?}"),
        }
    }

    #[test]
    fn sync_state_and_outbox_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        let folder = EmailFolder {
            id: "acc-1:INBOX".into(),
            account_id: "acc-1".into(),
            path: "INBOX".into(),
            name: "INBOX".into(),
            role: "inbox".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();

        // 同步检查点默认不存在，写入后可读回
        assert!(store.sync_state("acc-1", "INBOX").unwrap().is_none());
        let state = SyncState {
            account_id: "acc-1".into(),
            folder_path: "INBOX".into(),
            uid_validity: 1234,
            uid_next: 500,
            oldest_synced_uid: 100,
            history_done: false,
            last_sync_at: 1,
            last_success_at: 2,
            status: "idle".into(),
            last_error: String::new(),
            ..Default::default()
        };
        store.upsert_sync_state(&state).unwrap();
        let got = store.sync_state("acc-1", "INBOX").unwrap().unwrap();
        assert_eq!(got.uid_validity, 1234);
        assert_eq!(got.uid_next, 500);
        assert!(!got.history_done);

        // 邮件 + 待同步 FLAGS + 索引任务
        let summary = EmailSummary {
            id: "acc-1:acc-1:INBOX:7".into(),
            account_id: "acc-1".into(),
            folder_id: folder.id.clone(),
            uid: 7,
            message_id: "<m7@example.com>".into(),
            subject: "Hello".into(),
            from: EmailAddress { name: "Alice".into(), email: "alice@example.com".into() },
            to: vec![],
            date: 1_700_000_000,
            flags: vec![r"\Seen".into()],
            snippet: "hi".into(),
            has_attachments: false,
            unread: false,
            starred: false,
            marker: String::new(),
        };
        store.upsert_message(&summary, &[], "hi", "", &[], false).unwrap();
        assert_eq!(store.folder_uids(&folder.id).unwrap(), vec![7]);
        assert_eq!(store.folder_message_count(&folder.id).unwrap(), 1);

        store.enqueue_flag_op(&summary.id, Some(false), None).unwrap();
        let ops = store.pending_flag_ops("acc-1").unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].uid, 7);
        assert_eq!(ops[0].seen, Some(false));
        // 合并语义：后一次只改 starred，seen 保留
        store.enqueue_flag_op(&summary.id, None, Some(true)).unwrap();
        let ops = store.pending_flag_ops("acc-1").unwrap();
        assert_eq!(ops[0].seen, Some(false));
        assert_eq!(ops[0].starred, Some(true));
        store.clear_flag_op(&summary.id).unwrap();
        assert!(store.pending_flag_ops("acc-1").unwrap().is_empty());

        // 索引任务：只有 add_relation（用户沉淀）才入队
        assert_eq!(store.pending_index_job_count().unwrap(), 0);
        store.add_relation(&summary.id, "邮件沉淀/hello.md").unwrap();
        assert_eq!(store.pending_index_job_count().unwrap(), 1);
        let jobs = store.due_index_jobs(10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].1, summary.id);
        store.mark_index_job(jobs[0].0, "done", 0, 0).unwrap();
        assert_eq!(store.pending_index_job_count().unwrap(), 0);

        // 服务器删除核对：按 uid 删除本地并清理关联数据
        let removed = store.delete_messages_by_uids(&folder.id, &[7]).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(store.folder_message_count(&folder.id).unwrap(), 0);

        // UIDVALIDITY 变化：整夹清空
        store.upsert_message(&summary, &[], "hi", "", &[], false).unwrap();
        assert_eq!(store.purge_folder_messages(&folder.id).unwrap(), 1);
        assert_eq!(store.folder_message_count(&folder.id).unwrap(), 0);
    }

    #[test]
    fn draft_update_and_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        let folder = EmailFolder {
            id: "acc-1:Drafts".into(),
            account_id: "acc-1".into(),
            path: "Drafts".into(),
            name: "Drafts".into(),
            role: "drafts".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();

        let summary = EmailSummary {
            id: "acc-1:draft:1".into(),
            account_id: "acc-1".into(),
            folder_id: folder.id.clone(),
            uid: 1,
            message_id: "acc-1:draft:1".into(),
            subject: "初稿".into(),
            from: EmailAddress { name: "Me".into(), email: "me@example.com".into() },
            to: vec![],
            date: 1_700_000_000,
            flags: vec![r"\Seen".into()],
            snippet: "hello".into(),
            has_attachments: false,
            unread: false,
            starred: false,
            marker: String::new(),
        };
        store.upsert_message(&summary, &[], "hello", "", &[], false).unwrap();

        let att = EmailAttachment {
            id: "acc-1:draft:1:0".into(),
            filename: "a.txt".into(),
            mime: "text/plain".into(),
            size: 3,
            path: "/tmp/a.txt".into(),
            text: "abc".into(),
        };
        store
            .update_draft(
                &summary.id,
                "更新后的草稿",
                &[EmailAddress { name: "Bob".into(), email: "bob@example.com".into() }],
                &[EmailAddress { name: "Cc".into(), email: "cc@example.com".into() }],
                "new body",
                "new body",
                std::slice::from_ref(&att),
            )
            .unwrap();

        let detail = store.message(&summary.id).unwrap().unwrap();
        assert_eq!(detail.summary.subject, "更新后的草稿");
        assert_eq!(detail.summary.to.len(), 1);
        assert_eq!(detail.summary.to[0].email, "bob@example.com");
        assert_eq!(detail.cc.len(), 1);
        assert_eq!(detail.body_text, "new body");
        assert!(detail.summary.has_attachments);
        assert_eq!(detail.attachments.len(), 1);
        // 草稿 id / 文件夹不变（续写不会产生重复草稿）
        assert_eq!(detail.summary.folder_id, folder.id);
        assert_eq!(detail.summary.uid, 1);

        // 清空文件夹
        assert_eq!(store.delete_all_in_folder(&folder.id).unwrap(), 1);
        assert_eq!(store.folder_message_count(&folder.id).unwrap(), 0);
    }

    fn synced_summary(
        id: &str,
        folder_id: &str,
        uid: u32,
        message_id: &str,
    ) -> EmailSummary {
        EmailSummary {
            id: id.into(),
            account_id: "acc-1".into(),
            folder_id: folder_id.into(),
            uid,
            message_id: message_id.into(),
            subject: "s".into(),
            from: EmailAddress { name: "A".into(), email: "a@example.com".into() },
            to: vec![],
            date: 1_700_000_000,
            flags: vec![],
            snippet: "s".into(),
            has_attachments: false,
            unread: true,
            starred: false,
            marker: String::new(),
        }
    }

    fn local_summary(id: &str, folder_id: &str, message_id: &str) -> EmailSummary {
        let mut s = synced_summary(id, folder_id, 0, message_id);
        s.subject = "draft".into();
        s
    }

    #[test]
    fn local_only_rows_excluded_and_move_reassigns_uid() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        for (id, path, role) in [
            ("acc-1:INBOX", "INBOX", "inbox"),
            ("acc-1:Archive", "Archive", "archive"),
        ] {
            store
                .upsert_folder(&EmailFolder {
                    id: id.into(),
                    account_id: "acc-1".into(),
                    path: path.into(),
                    name: path.into(),
                    role: role.into(),
                    unread: 0,
                    total: 0,
                })
                .unwrap();
        }

        // 服务器行 + 本地行
        store
            .upsert_message(
                &synced_summary("s1", "acc-1:INBOX", 5, "<m5@x>"),
                &[],
                "body",
                "",
                &[],
                false,
            )
            .unwrap();
        store
            .upsert_message(
                &local_summary("d1", "acc-1:INBOX", "<d1@mdgo.local>"),
                &[],
                "draft",
                "",
                &[],
                true,
            )
            .unwrap();

        // 本地行不进入服务器 UID 核对
        assert_eq!(store.folder_uids("acc-1:INBOX").unwrap(), vec![5]);
        assert_eq!(store.folder_message_count("acc-1:INBOX").unwrap(), 1);
        assert!(store.is_local_only("d1").unwrap());
        assert!(!store.is_local_only("s1").unwrap());
        // 本地行没有服务器 UID；服务器行有
        assert_eq!(store.server_uid("d1").unwrap(), None);
        assert_eq!(store.server_uid("s1").unwrap(), Some(5));

        // 移动：不沿用源 UID，改为本地高位 UID
        store.move_message("s1", "acc-1:Archive").unwrap();
        let moved = store.message("s1").unwrap().unwrap();
        assert_eq!(moved.summary.folder_id, "acc-1:Archive");
        assert!(moved.summary.uid >= 3_000_000_000, "移动后应分配本地 UID");
        assert!(store.is_local_only("s1").unwrap());

        // 目标文件夹同步到同一封（同 Message-ID）→ 合并回填真实 UID，不产生重复
        store
            .upsert_message(
                &synced_summary("srv-9", "acc-1:Archive", 9, "<m5@x>"),
                &[],
                "body",
                "",
                &[],
                false,
            )
            .unwrap();
        let merged = store.message("s1").unwrap().unwrap();
        assert_eq!(merged.summary.uid, 9);
        assert!(!store.is_local_only("s1").unwrap());
        assert_eq!(store.server_uid("s1").unwrap(), Some(9));
        assert_eq!(store.folder_message_count("acc-1:Archive").unwrap(), 1);

        // set_server_uid：移动/草稿替换后回填真实 UID，同时脱离 local_only
        store
            .upsert_message(
                &local_summary("d2", "acc-1:INBOX", "<d2@mdgo.local>"),
                &[],
                "draft",
                "",
                &[],
                true,
            )
            .unwrap();
        assert_eq!(store.server_uid("d2").unwrap(), None);
        store.set_server_uid("d2", 77).unwrap();
        assert_eq!(store.server_uid("d2").unwrap(), Some(77));
        assert!(!store.is_local_only("d2").unwrap());
        assert!(store.folder_uids("acc-1:INBOX").unwrap().contains(&77));
    }

    #[test]
    fn move_without_message_id_does_not_dedupe() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        for (id, path, role) in [
            ("acc-1:INBOX", "INBOX", "inbox"),
            ("acc-1:Archive", "Archive", "archive"),
        ] {
            store
                .upsert_folder(&EmailFolder {
                    id: id.into(),
                    account_id: "acc-1".into(),
                    path: path.into(),
                    name: path.into(),
                    role: role.into(),
                    unread: 0,
                    total: 0,
                })
                .unwrap();
        }
        // 两封都没有 Message-ID，但属于不同邮件：移动不能把源行当成重复删掉
        store
            .upsert_message(
                &synced_summary("a", "acc-1:INBOX", 1, ""),
                &[],
                "a",
                "",
                &[],
                false,
            )
            .unwrap();
        store
            .upsert_message(
                &synced_summary("b", "acc-1:Archive", 2, ""),
                &[],
                "b",
                "",
                &[],
                false,
            )
            .unwrap();
        store.move_message("a", "acc-1:Archive").unwrap();
        assert!(store.message("a").unwrap().is_some(), "源邮件必须保留");
        assert!(store.message("b").unwrap().is_some(), "目标邮件必须保留");
    }

    #[test]
    fn purge_keeps_local_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        store
            .upsert_folder(&EmailFolder {
                id: "acc-1:Drafts".into(),
                account_id: "acc-1".into(),
                path: "Drafts".into(),
                name: "Drafts".into(),
                role: "drafts".into(),
                unread: 0,
                total: 0,
            })
            .unwrap();
        store
            .upsert_message(
                &synced_summary("srv", "acc-1:Drafts", 3, "<s@x>"),
                &[],
                "server draft",
                "",
                &[],
                false,
            )
            .unwrap();
        store
            .upsert_message(
                &local_summary("local", "acc-1:Drafts", "<l@mdgo.local>"),
                &[],
                "local draft",
                "",
                &[],
                true,
            )
            .unwrap();

        // UIDVALIDITY 变化只清服务器行；本地未发送草稿必须保留
        assert_eq!(store.purge_folder_messages("acc-1:Drafts").unwrap(), 1);
        assert!(store.message("srv").unwrap().is_none());
        assert!(store.message("local").unwrap().is_some(), "本地草稿不能被清掉");
    }

    #[test]
    fn marker_set_count_and_filter() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        store
            .upsert_folder(&EmailFolder {
                id: "acc-1:INBOX".into(),
                account_id: "acc-1".into(),
                path: "INBOX".into(),
                name: "INBOX".into(),
                role: "inbox".into(),
                unread: 0,
                total: 0,
            })
            .unwrap();
        for (id, uid, marker) in [("m1", 1u32, "red"), ("m2", 2, "blue"), ("m3", 3, "")] {
            let mut summary = synced_summary(id, "acc-1:INBOX", uid, &format!("<{}@x>", id));
            summary.marker = marker.to_string();
            store
                .upsert_message(&summary, &[], "body", "", &[], false)
                .unwrap();
        }

        let mut counts = store.marker_counts("acc-1").unwrap();
        counts.sort();
        assert_eq!(counts, vec![("blue".to_string(), 1), ("red".to_string(), 1)]);

        // 按标记跨文件夹查询
        let list = store
            .list_messages(&ListQuery {
                account_id: "acc-1".into(),
                folder_id: String::new(),
                limit: Some(20),
                offset: Some(0),
                unread_only: None,
                starred_only: None,
                query: None,
                marker: Some("red".into()),
            })
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "m1");

        // 清除标记后计数减少
        store.set_marker("m1", "").unwrap();
        assert_eq!(store.marker_counts("acc-1").unwrap(), vec![("blue".to_string(), 1)]);
    }

    #[test]
    fn flag_retry_counter_is_bumped_and_capped_by_caller() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        store
            .upsert_folder(&EmailFolder {
                id: "acc-1:INBOX".into(),
                account_id: "acc-1".into(),
                path: "INBOX".into(),
                name: "INBOX".into(),
                role: "inbox".into(),
                unread: 0,
                total: 0,
            })
            .unwrap();
        store
            .upsert_message(
                &synced_summary("s1", "acc-1:INBOX", 5, "<m5@x>"),
                &[],
                "body",
                "",
                &[],
                false,
            )
            .unwrap();
        store.enqueue_flag_op("s1", Some(true), None).unwrap();
        assert_eq!(store.bump_flag_retry("s1").unwrap(), 1);
        assert_eq!(store.bump_flag_retry("s1").unwrap(), 2);
        let ops = store.pending_flag_ops("acc-1").unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].retry_count, 2);
        assert_eq!(ops[0].seen, Some(true));
    }

    #[test]
    fn sync_queue_stages_and_index_body_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        let folder = EmailFolder {
            id: "acc-1:INBOX".into(),
            account_id: "acc-1".into(),
            path: "INBOX".into(),
            name: "INBOX".into(),
            role: "inbox".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();

        // 入队幂等
        assert_eq!(
            store
                .enqueue_sync_uids("acc-1", "INBOX", 77, &[10, 11], "index", "initial")
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .enqueue_sync_uids("acc-1", "INBOX", 77, &[10, 11], "index", "initial")
                .unwrap(),
            0
        );
        let due = store.due_sync_queue("acc-1", "INBOX", 77, 10).unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].uid, 11, "同阶段新 UID 优先");
        assert_eq!(due[0].stage, "index");

        // 索引阶段只写摘要并标记正文 pending；重复索引不覆盖已有正文。
        let summary = synced_summary("acc-1:acc-1:INBOX:10", &folder.id, 10, "<m10@x>");
        assert!(store.upsert_message_index(&summary).unwrap());
        assert!(!store.upsert_message_index(&summary).unwrap());
        let detail = store.message(&summary.id).unwrap().unwrap();
        assert_eq!(detail.body_state, "pending");
        assert_eq!(detail.body_text, "");

        store.upsert_message(&summary, &[], "full body", "<p>full</p>", &[], false).unwrap();
        assert_eq!(store.message(&summary.id).unwrap().unwrap().body_state, "ready");
        // 重新索引只刷新摘要，不覆盖已补齐的正文。
        store.upsert_message_index(&summary).unwrap();
        let detail = store.message(&summary.id).unwrap().unwrap();
        assert_eq!(detail.body_text, "full body");
        assert_eq!(detail.body_state, "ready");

        // 索引完成推进到正文；失败项按退避时间延后、不阻塞其它队列项。
        store
            .advance_sync_queue_stage("acc-1", "INBOX", 77, 10, "body")
            .unwrap();
        assert_eq!(store.sync_queue_stage_count("acc-1", "INBOX", 77, "index").unwrap(), 1);
        assert_eq!(store.sync_queue_stage_count("acc-1", "INBOX", 77, "body").unwrap(), 1);
        store
            .fail_sync_queue_item("acc-1", "INBOX", 77, 10, "body", 0, 4_000_000_000)
            .unwrap();
        let due_now = store.due_sync_queue("acc-1", "INBOX", 77, 10).unwrap();
        assert!(due_now.iter().all(|item| item.uid != 10));

        store
            .complete_sync_queue_items("acc-1", "INBOX", 77, &[11, 10])
            .unwrap();
        assert_eq!(store.sync_queue_count("acc-1", "INBOX", 77).unwrap(), 0);

        // 新 UID 的 full 阶段优先级高于首次全量的 index/body。
        store
            .enqueue_sync_uids("acc-1", "INBOX", 77, &[20], "full", "delta")
            .unwrap();
        store
            .enqueue_sync_uids("acc-1", "INBOX", 77, &[21], "index", "initial")
            .unwrap();
        let due = store.due_sync_queue("acc-1", "INBOX", 77, 10).unwrap();
        assert_eq!(due[0].uid, 20);
        assert_eq!(due[0].stage, "full");
    }

    #[test]
    fn sync_queue_park_defer_and_prune_folders() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        store.add_account(&account()).unwrap();
        let folder = EmailFolder {
            id: "acc-1:INBOX".into(),
            account_id: "acc-1".into(),
            path: "INBOX".into(),
            name: "INBOX".into(),
            role: "inbox".into(),
            unread: 0,
            total: 0,
        };
        store.upsert_folder(&folder).unwrap();
        store
            .enqueue_sync_uids("acc-1", "INBOX", 9, &[1, 2], "full", "delta")
            .unwrap();
        assert_eq!(store.account_due_sync_count("acc-1").unwrap(), 2);
        store
            .defer_sync_queue_items("acc-1", "INBOX", 9, &[1], 4_000_000_000)
            .unwrap();
        assert_eq!(store.account_due_sync_count("acc-1").unwrap(), 1);
        assert_eq!(
            store.account_next_sync_retry_at("acc-1").unwrap(),
            Some(4_000_000_000)
        );
        store
            .park_sync_queue_item("acc-1", "INBOX", 9, 2, "full", 5)
            .unwrap();
        assert_eq!(store.sync_queue_count("acc-1", "INBOX", 9).unwrap(), 1);
        assert_eq!(store.sync_queue_failed_count("acc-1").unwrap(), 1);
        assert_eq!(store.account_due_sync_count("acc-1").unwrap(), 0);

        // 服务器删除文件夹时清理本地 folder/状态/队列，不再反复失败。
        store.upsert_folder(&EmailFolder {
            id: "acc-1:Old".into(),
            account_id: "acc-1".into(),
            path: "Old".into(),
            name: "Old".into(),
            role: "custom".into(),
            unread: 0,
            total: 0,
        }).unwrap();
        let keep: HashSet<String> = ["INBOX".to_string()].into_iter().collect();
        assert_eq!(store.prune_missing_folders("acc-1", &keep).unwrap(), 1);
        assert_eq!(store.folders("acc-1").unwrap().len(), 1);
    }

    #[test]
    fn legacy_parked_queue_is_recovered_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("email.db");
        {
            let store = EmailStore::open(&db).unwrap();
            store.add_account(&account()).unwrap();
            let folder = EmailFolder {
                id: "acc-1:INBOX".into(),
                account_id: "acc-1".into(),
                path: "INBOX".into(),
                name: "INBOX".into(),
                role: "inbox".into(),
                unread: 0,
                total: 0,
            };
            store.upsert_folder(&folder).unwrap();
            store
                .enqueue_sync_uids("acc-1", "INBOX", 5, &[1501601385], "index", "initial")
                .unwrap();
            store
                .park_sync_queue_item("acc-1", "INBOX", 5, 1501601385, "index", 5)
                .unwrap();
            let mut state = store.sync_state("acc-1", "INBOX").unwrap().unwrap_or_default();
            state.account_id = "acc-1".into();
            state.folder_path = "INBOX".into();
            state.uid_validity = 5;
            state.initial_high_uid = 1501601386;
            state.initial_index_done = true;
            state.initial_sync_done = true;
            store.upsert_sync_state(&state).unwrap();
            // 模拟旧版本数据库（升级前 user_version=0）
            store
                .lock()
                .unwrap()
                .execute_batch("PRAGMA user_version=0")
                .unwrap();
        }
        let store = EmailStore::open(&db).unwrap();
        let due = store.due_sync_queue("acc-1", "INBOX", 5, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].uid, 1501601385);
        assert_eq!(due[0].stage, "index");
        assert_eq!(due[0].attempts, 0);
        let state = store.sync_state("acc-1", "INBOX").unwrap().unwrap();
        assert!(!state.initial_sync_done);
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}
