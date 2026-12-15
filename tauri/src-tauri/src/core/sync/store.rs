//! 知识库级同步数据存储（`{知识库}/.mdgo/mdgo.db`）。
//!
//! 一个知识库目录对应一个同步任务；任务配置、同步索引与运行历史全部写在该库
//! 自己的 `mdgo.db` 中，切换知识库时天然隔离，不会串库。
//! 密钥（WebDAV 密码 / Google client secret / token）仍保存在系统钥匙串，按 task id 区分。

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};

use super::types::{SyncIndex, SyncRun, SyncTask};

/// 同步历史最多保留的条数（最新在前）。
pub const HISTORY_LIMIT: usize = 50;

/// 建表 DDL（幂等）。表名统一 `sync_` 前缀，与其它知识库级数据共库不同表。
const CREATE_TABLES: &str = r#"
CREATE TABLE IF NOT EXISTS sync_task (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    task_json  TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_index (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    index_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_runs (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id     TEXT NOT NULL UNIQUE,
    started_at INTEGER NOT NULL,
    run_json   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sync_runs_started ON sync_runs (started_at DESC);
"#;

pub struct SyncStore {
    conn: Connection,
}

impl SyncStore {
    /// 打开知识库级统一数据库 `{dir_path}/.mdgo/mdgo.db`。
    pub fn open(dir_path: &str) -> Result<Self, String> {
        let canonical = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let db_path =
            crate::core::db::global::kb_db_path(&canonical.to_string_lossy())?;
        Self::open_for_dir(&canonical.to_string_lossy(), db_path)
    }

    /// 打开指定 DB 文件（测试用）。
    pub fn open_for_dir(_dir_path: &str, db_path: impl Into<PathBuf>) -> Result<Self, String> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建同步数据目录失败: {e}"))?;
        }
        let conn = Connection::open(&db_path).map_err(|e| format!("打开同步数据库失败: {e}"))?;
        crate::core::db::pool::apply_pragmas(&conn)?;
        conn.execute_batch(CREATE_TABLES)
            .map_err(|e| format!("初始化同步数据表失败: {e}"))?;
        Ok(Self { conn })
    }

    pub fn load_task(&self) -> Result<Option<SyncTask>, String> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT task_json FROM sync_task WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| format!("读取同步任务失败: {e}"))?;
        match text {
            Some(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| format!("解析同步任务失败: {e}")),
            None => Ok(None),
        }
    }

    pub fn save_task(&self, task: &SyncTask) -> Result<(), String> {
        save_task_conn(&self.conn, task)
    }

    pub fn delete_task(&self) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM sync_task WHERE id = 1", [])
            .map_err(|e| format!("删除同步任务失败: {e}"))?;
        Ok(())
    }

    pub fn load_index(&self) -> Result<SyncIndex, String> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT index_json FROM sync_index WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| format!("读取同步索引失败: {e}"))?;
        match text {
            Some(text) => serde_json::from_str(&text)
                .map_err(|e| format!("解析同步索引失败: {e}")),
            None => Ok(SyncIndex::default()),
        }
    }

    pub fn save_index(&self, index: &SyncIndex) -> Result<(), String> {
        save_index_conn(&self.conn, index)
    }

    /// 读取最近的历史记录（最新在前）。
    pub fn load_history(&self, limit: usize) -> Result<Vec<SyncRun>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_json FROM sync_runs ORDER BY seq DESC LIMIT ?1")
            .map_err(|e| format!("读取同步历史失败: {e}"))?;
        let rows = stmt
            .query_map(params![limit as i64], |row| row.get::<_, String>(0))
            .map_err(|e| format!("读取同步历史失败: {e}"))?;
        let mut history = Vec::new();
        for row in rows {
            let text = row.map_err(|e| format!("读取同步历史失败: {e}"))?;
            history.push(
                serde_json::from_str::<SyncRun>(&text)
                    .map_err(|e| format!("解析同步历史失败: {e}"))?,
            );
        }
        Ok(history)
    }

    /// 追加一条历史记录（按 `HISTORY_LIMIT` 裁剪最旧记录）。
    pub fn insert_run(&self, run: &SyncRun) -> Result<(), String> {
        insert_run_conn(&self.conn, run)
    }

    /// 清空当前知识库的全部同步数据（任务、索引、历史）。
    pub fn clear_all(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "DELETE FROM sync_task;
                 DELETE FROM sync_index;
                 DELETE FROM sync_runs;",
            )
            .map_err(|e| format!("清空同步数据失败: {e}"))?;
        Ok(())
    }

    /// 原子导入旧版全局同步数据（任务 + 索引 + 历史）。
    /// 用于旧版 `%APPDATA%/mdgo/sync` 数据迁移，避免部分写入导致数据丢失。
    pub fn import_all(
        &mut self,
        task: &SyncTask,
        index: &SyncIndex,
        history: &[SyncRun],
    ) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("开始同步数据迁移事务失败: {e}"))?;
        save_task_conn(&tx, task)?;
        save_index_conn(&tx, index)?;
        // 旧版 history.json 最新在前；按时间正序插入使 seq 递增顺序与时间一致。
        for run in history.iter().rev() {
            insert_run_conn(&tx, run)?;
        }
        tx.commit()
            .map_err(|e| format!("提交同步数据迁移失败: {e}"))
    }
}

fn save_task_conn(conn: &Connection, task: &SyncTask) -> Result<(), String> {
    let json = serde_json::to_string(task).map_err(|e| format!("序列化同步任务失败: {e}"))?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO sync_task (id, task_json, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET task_json = excluded.task_json, updated_at = excluded.updated_at",
        params![json, now],
    )
    .map_err(|e| format!("保存同步任务失败: {e}"))?;
    Ok(())
}

fn save_index_conn(conn: &Connection, index: &SyncIndex) -> Result<(), String> {
    let json = serde_json::to_string(index).map_err(|e| format!("序列化同步索引失败: {e}"))?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO sync_index (id, index_json, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET index_json = excluded.index_json, updated_at = excluded.updated_at",
        params![json, now],
    )
    .map_err(|e| format!("保存同步索引失败: {e}"))?;
    Ok(())
}

fn insert_run_conn(conn: &Connection, run: &SyncRun) -> Result<(), String> {
    let json = serde_json::to_string(run).map_err(|e| format!("序列化同步历史失败: {e}"))?;
    conn.execute(
        "INSERT OR REPLACE INTO sync_runs (run_id, started_at, run_json) VALUES (?1, ?2, ?3)",
        params![run.id, run.started_at, json],
    )
    .map_err(|e| format!("保存同步历史失败: {e}"))?;
    conn.execute(
        "DELETE FROM sync_runs WHERE seq NOT IN (
            SELECT seq FROM sync_runs ORDER BY seq DESC LIMIT ?1
        )",
        params![HISTORY_LIMIT as i64],
    )
    .map_err(|e| format!("裁剪同步历史失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sync::types::IndexEntry;
    use std::collections::HashMap;

    fn temp_store() -> (tempfile::TempDir, SyncStore) {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let db = dir.path().join(".mdgo").join("mdgo.db");
        let store = SyncStore::open_for_dir(dir.path().to_str().unwrap(), db).expect("打开测试库失败");
        (dir, store)
    }

    fn sample_task(root: &str) -> SyncTask {
        SyncTask {
            id: "system_test".into(),
            root_path: root.into(),
            name: "测试任务".into(),
            provider: "webdav".into(),
            account: "demo".into(),
            remote_root: "remote".into(),
            webdav_url: "https://example.com".into(),
            webdav_username: "u".into(),
            google_client_id: String::new(),
            ignore_dirs: vec![".mdgo/".into()],
            ignore_files: vec![],
            mode: "local".into(),
            paused: false,
            created_at: 1,
        }
    }

    fn sample_run(id: &str, started_at: i64) -> SyncRun {
        SyncRun {
            id: id.into(),
            started_at,
            finished_at: started_at + 1,
            duration_ms: 1000,
            status: "success".into(),
            message: "ok".into(),
            uploaded: 1,
            downloaded: 0,
            deleted: 0,
            skipped: 0,
            uploaded_files: vec!["a.md".into()],
            downloaded_files: vec![],
            deleted_files: vec![],
            errors: vec![],
        }
    }

    #[test]
    fn task_index_round_trip() {
        let (dir, store) = temp_store();
        let root = dir.path().to_string_lossy().to_string();
        assert!(store.load_task().unwrap().is_none());

        let task = sample_task(&root);
        store.save_task(&task).unwrap();
        let loaded = store.load_task().unwrap().expect("应能读回任务");
        assert_eq!(loaded.id, "system_test");
        assert_eq!(loaded.provider, "webdav");

        let mut entries = HashMap::new();
        entries.insert(
            "a.md".into(),
            IndexEntry {
                kind: "file".into(),
                local_hash: "h".into(),
                local_size: 3,
                local_mtime: 10,
                local_mtime_ns: 11,
                remote_rev: "r".into(),
                remote_id: "id".into(),
                remote_size: 3,
            },
        );
        store
            .save_index(&SyncIndex {
                root_path: root.clone(),
                entries,
            })
            .unwrap();
        let index = store.load_index().unwrap();
        assert_eq!(index.root_path, root);
        assert_eq!(index.entries.len(), 1);
    }

    #[test]
    fn history_newest_first_and_pruned() {
        let (_dir, store) = temp_store();
        for i in 0..(HISTORY_LIMIT + 5) {
            store.insert_run(&sample_run(&format!("run_{i}"), i as i64)).unwrap();
        }
        let history = store.load_history(HISTORY_LIMIT).unwrap();
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history[0].id, format!("run_{}", HISTORY_LIMIT + 4));
        assert_eq!(history[history.len() - 1].id, "run_5");
    }

    #[test]
    fn import_all_and_clear() {
        let (dir, mut store) = temp_store();
        let root = dir.path().to_string_lossy().to_string();
        let task = sample_task(&root);
        let index = SyncIndex {
            root_path: root.clone(),
            entries: HashMap::new(),
        };
        let history = vec![
            sample_run("newest", 100),
            sample_run("older", 50),
        ];
        store.import_all(&task, &index, &history).unwrap();
        assert!(store.load_task().unwrap().is_some());
        let loaded = store.load_history(HISTORY_LIMIT).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, "newest");
        assert_eq!(loaded[1].id, "older");

        store.clear_all().unwrap();
        assert!(store.load_task().unwrap().is_none());
        assert!(store.load_history(HISTORY_LIMIT).unwrap().is_empty());
        assert!(store.load_index().unwrap().entries.is_empty());
    }
}
