//! 定时 Agent 任务/运行/通知的 SQLite 存储。
//!
//! 数据库放在应用数据目录，不放进单个知识库的 `.mdgo/mdgo.db`：调度器需要在
//! 用户没有打开任何页面时也能发现全部已启用任务；任务通过 `dir_path` 绑定知识库。

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, params};
use tauri::Manager;

use super::{
    AgentScheduleNotification, AgentScheduleRun, AgentScheduleTask, AgentScheduleTaskCreate,
    AgentScheduleTaskPatch, due_occurrences_ms, next_run_ms, normalize_recipients,
    normalize_skills, now_ms, permission, validate_task_fields,
};

const TASK_COLS: &str = "id, dir_path, name, prompt, cron, skills_json, tools_json, notify_in_app, notify_email, email_recipients_json, enabled, next_run_at, created_at, updated_at, deleted_at, allow_writes";
const RUN_COLS: &str = "id, task_id, dir_path, task_title, scheduled_for, trigger, status, started_at, finished_at, duration_ms, error_code, error_message, result_summary, result_text, tool_trace_json, prompt_tokens, completion_tokens, turns_used, tool_calls, config_snapshot_json, created_at, governance_json";
const MAX_OCCURRENCES_PER_SCAN: usize = 2000;

fn map_err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

#[derive(Clone)]
pub struct AgentScheduleStore {
    conn: Arc<Mutex<Connection>>,
}

impl AgentScheduleStore {
    /// 打开（或创建）应用级任务数据库。
    pub fn open(app: &tauri::AppHandle) -> Result<Self, String> {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("解析应用数据目录失败: {e}"))?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建应用数据目录失败: {e}"))?;
        Self::open_path(dir.join("agent_schedule.db"))
    }

    pub fn open_path(path: impl AsRef<Path>) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("打开定时任务数据库失败: {e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(map_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(map_err)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(map_err)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS agent_schedule_tasks (
                id TEXT PRIMARY KEY,
                dir_path TEXT NOT NULL,
                name TEXT NOT NULL,
                prompt TEXT NOT NULL,
                cron TEXT NOT NULL,
                skills_json TEXT NOT NULL DEFAULT '[]',
                tools_json TEXT NOT NULL DEFAULT '[]',
                notify_in_app INTEGER NOT NULL DEFAULT 1,
                notify_email INTEGER NOT NULL DEFAULT 0,
                email_recipients_json TEXT NOT NULL DEFAULT '[]',
                enabled INTEGER NOT NULL DEFAULT 1,
                next_run_at INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                deleted_at INTEGER,
                allow_writes INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_agent_task_dir ON agent_schedule_tasks(dir_path, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_agent_task_due ON agent_schedule_tasks(enabled, next_run_at);

            CREATE TABLE IF NOT EXISTS agent_schedule_runs (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                dir_path TEXT NOT NULL,
                task_title TEXT NOT NULL,
                scheduled_for INTEGER,
                trigger TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at INTEGER,
                finished_at INTEGER,
                duration_ms INTEGER,
                error_code TEXT,
                error_message TEXT,
                result_summary TEXT,
                result_text TEXT,
                tool_trace_json TEXT NOT NULL DEFAULT '[]',
                prompt_tokens INTEGER NOT NULL DEFAULT 0,
                completion_tokens INTEGER NOT NULL DEFAULT 0,
                turns_used INTEGER NOT NULL DEFAULT 0,
                tool_calls INTEGER NOT NULL DEFAULT 0,
                config_snapshot_json TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                governance_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE INDEX IF NOT EXISTS idx_agent_run_dir ON agent_schedule_runs(dir_path, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_agent_run_task ON agent_schedule_runs(task_id, scheduled_for);
            CREATE UNIQUE INDEX IF NOT EXISTS ux_agent_run_occurrence
                ON agent_schedule_runs(task_id, scheduled_for)
                WHERE scheduled_for IS NOT NULL;

            CREATE TABLE IF NOT EXISTS agent_schedule_notifications (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL,
                channel TEXT NOT NULL,
                target TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL,
                provider_message_id TEXT,
                error TEXT,
                created_at INTEGER NOT NULL,
                sent_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_agent_notification_run ON agent_schedule_notifications(run_id);
            CREATE UNIQUE INDEX IF NOT EXISTS ux_agent_notification_target
                ON agent_schedule_notifications(run_id, channel, target);
            "#,
        )
        .map_err(|e| format!("初始化定时任务数据库失败: {e}"))?;
        // 开发阶段不保留旧任务语义；但已有数据库文件仍需补列，避免直接打开失败。
        let has_allow_writes = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(agent_schedule_tasks)")
                .map_err(|e| format!("检查任务表字段失败: {e}"))?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("读取任务表字段失败: {e}"))?;
            names
                .filter_map(Result::ok)
                .any(|name| name == "allow_writes")
        };
        if !has_allow_writes {
            conn.execute(
                "ALTER TABLE agent_schedule_tasks ADD COLUMN allow_writes INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|e| format!("升级任务表权限字段失败: {e}"))?;
        }
        let has_governance_json = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(agent_schedule_runs)")
                .map_err(|e| format!("检查运行表字段失败: {e}"))?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("读取运行表字段失败: {e}"))?;
            names
                .filter_map(Result::ok)
                .any(|name| name == "governance_json")
        };
        if !has_governance_json {
            conn.execute(
                "ALTER TABLE agent_schedule_runs ADD COLUMN governance_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .map_err(|e| format!("升级运行表治理字段失败: {e}"))?;
        }
        Ok(())
    }

    fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentScheduleTask> {
        let skills_json: String = row.get(5)?;
        let tools_json: String = row.get(6)?;
        let recipients_json: String = row.get(9)?;
        Ok(AgentScheduleTask {
            id: row.get(0)?,
            dir_path: row.get(1)?,
            name: row.get(2)?,
            prompt: row.get(3)?,
            cron: row.get(4)?,
            skills: serde_json::from_str(&skills_json).unwrap_or_default(),
            tools: serde_json::from_str(&tools_json).unwrap_or_default(),
            allow_writes: row.get::<_, i64>(15)? != 0,
            notify_in_app: row.get::<_, i64>(7)? != 0,
            notify_email: row.get::<_, i64>(8)? != 0,
            email_recipients: serde_json::from_str(&recipients_json).unwrap_or_default(),
            enabled: row.get::<_, i64>(10)? != 0,
            next_run_at: row.get(11)?,
            created_at: row.get(12)?,
            updated_at: row.get(13)?,
            deleted_at: row.get(14)?,
        })
    }

    fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentScheduleRun> {
        let trace_json: String = row.get(14)?;
        let config_snapshot_json: String = row.get(19)?;
        let snapshot_task = serde_json::from_str::<AgentScheduleTask>(&config_snapshot_json).ok();
        let selection_mode = snapshot_task
            .as_ref()
            .map(|task| {
                if permission::is_auto_selection(&task.skills, &task.tools) {
                    "auto"
                } else {
                    "custom"
                }
            })
            .unwrap_or_default()
            .to_string();
        let allow_writes = snapshot_task.as_ref().is_some_and(|task| task.allow_writes);
        let governance_json: String = row.get(21)?;
        Ok(AgentScheduleRun {
            id: row.get(0)?,
            task_id: row.get(1)?,
            dir_path: row.get(2)?,
            task_title: row.get(3)?,
            selection_mode,
            allow_writes,
            scheduled_for: row.get(4)?,
            trigger: row.get(5)?,
            status: row.get(6)?,
            started_at: row.get(7)?,
            finished_at: row.get(8)?,
            duration_ms: row.get(9)?,
            error_code: row.get(10)?,
            error_message: row.get(11)?,
            result_summary: row.get(12)?,
            result_text: row.get(13)?,
            tool_trace: serde_json::from_str(&trace_json).unwrap_or_default(),
            governance_events: serde_json::from_str(&governance_json).unwrap_or_default(),
            prompt_tokens: row.get(15)?,
            completion_tokens: row.get(16)?,
            turns_used: row.get(17)?,
            tool_calls: row.get(18)?,
            config_snapshot_json,
            created_at: row.get(20)?,
        })
    }

    fn clean_tools(&self, tools: Vec<String>) -> Result<Vec<String>, String> {
        let selected = tools;
        for t in &selected {
            permission::validate_selected_tool(t)?;
        }
        let mut v = selected;
        v.sort();
        v.dedup();
        Ok(v)
    }

    fn validate_tools_for_task(&self, tools: &[String]) -> Result<(), String> {
        for t in tools {
            permission::validate_selected_tool(t)?;
        }
        Ok(())
    }

    fn insert_run(
        &self,
        conn: &Connection,
        task: &AgentScheduleTask,
        scheduled_for: Option<i64>,
        trigger: &str,
        status: &str,
    ) -> Result<Option<AgentScheduleRun>, String> {
        let now = now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let snapshot =
            serde_json::to_string(task).map_err(|e| format!("序列化任务快照失败: {e}"))?;
        let affected = conn
            .execute(
                "INSERT OR IGNORE INTO agent_schedule_runs
                 (id, task_id, dir_path, task_title, scheduled_for, trigger, status, created_at, config_snapshot_json)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    id,
                    task.id,
                    task.dir_path,
                    task.name,
                    scheduled_for,
                    trigger,
                    status,
                    now,
                    snapshot
                ],
            )
            .map_err(|e| format!("写入运行记录失败: {e}"))?;
        if affected == 0 {
            return Ok(None);
        }
        Ok(Some(AgentScheduleRun {
            id,
            task_id: task.id.clone(),
            dir_path: task.dir_path.clone(),
            task_title: task.name.clone(),
            selection_mode: if permission::is_auto_selection(&task.skills, &task.tools) {
                "auto".into()
            } else {
                "custom".into()
            },
            allow_writes: task.allow_writes,
            scheduled_for,
            trigger: trigger.to_string(),
            status: status.to_string(),
            started_at: None,
            finished_at: None,
            duration_ms: None,
            error_code: None,
            error_message: None,
            result_summary: None,
            result_text: None,
            tool_trace: Vec::new(),
            governance_events: Vec::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            turns_used: 0,
            tool_calls: 0,
            config_snapshot_json: snapshot,
            created_at: now,
        }))
    }

    pub fn list_tasks(&self, dir_path: &str) -> Result<Vec<AgentScheduleTask>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!(
            "SELECT {TASK_COLS} FROM agent_schedule_tasks WHERE dir_path=?1 AND deleted_at IS NULL ORDER BY updated_at DESC, id"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("查询任务失败: {e}"))?;
        let rows = stmt
            .query_map(params![dir_path], Self::row_to_task)
            .map_err(|e| format!("查询任务失败: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取任务失败: {e}"))
    }

    pub fn get_task(&self, task_id: &str) -> Result<Option<AgentScheduleTask>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!(
            "SELECT {TASK_COLS} FROM agent_schedule_tasks WHERE id=?1 AND deleted_at IS NULL"
        );
        conn.query_row(&sql, params![task_id], Self::row_to_task)
            .optional()
            .map_err(|e| format!("读取任务失败: {e}"))
    }

    #[allow(dead_code)]
    pub fn get_task_including_deleted(
        &self,
        task_id: &str,
    ) -> Result<Option<AgentScheduleTask>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!("SELECT {TASK_COLS} FROM agent_schedule_tasks WHERE id=?1");
        conn.query_row(&sql, params![task_id], Self::row_to_task)
            .optional()
            .map_err(|e| format!("读取任务失败: {e}"))
    }

    pub fn create_task(
        &self,
        dir_path: &str,
        input: AgentScheduleTaskCreate,
    ) -> Result<AgentScheduleTask, String> {
        if dir_path.trim().is_empty() {
            return Err("请先打开知识库根目录后再创建定时 Agent 任务".into());
        }
        let name = input.name.trim().to_string();
        let prompt = input.prompt.trim().to_string();
        let cron = input.cron.trim().to_string();
        let skills = normalize_skills(input.skills)?;
        let tools = self.clean_tools(input.tools)?;
        let allow_writes = input.allow_writes;
        let recipients = normalize_recipients(input.email_recipients);
        validate_task_fields(&name, &prompt, &cron, input.notify_email, &recipients)?;
        let now = now_ms();
        let next_run_at = next_run_ms(&cron, now);
        let id = uuid::Uuid::new_v4().to_string();
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        conn.execute(
            "INSERT INTO agent_schedule_tasks
             (id, dir_path, name, prompt, cron, skills_json, tools_json, allow_writes, notify_in_app, notify_email, email_recipients_json, enabled, next_run_at, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,1,?12,?13,?13)",
            params![
                id,
                dir_path,
                name,
                prompt,
                cron,
                serde_json::to_string(&skills).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&tools).unwrap_or_else(|_| "[]".into()),
                i64::from(allow_writes),
                i64::from(input.notify_in_app),
                i64::from(input.notify_email),
                serde_json::to_string(&recipients).unwrap_or_else(|_| "[]".into()),
                next_run_at,
                now
            ],
        )
        .map_err(|e| format!("创建任务失败: {e}"))?;
        Ok(AgentScheduleTask {
            id,
            dir_path: dir_path.to_string(),
            name,
            prompt,
            cron,
            skills,
            tools,
            allow_writes,
            notify_in_app: input.notify_in_app,
            notify_email: input.notify_email,
            email_recipients: recipients,
            enabled: true,
            next_run_at,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn update_task(
        &self,
        task_id: &str,
        patch: AgentScheduleTaskPatch,
    ) -> Result<AgentScheduleTask, String> {
        let now = now_ms();
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let sql = format!(
            "SELECT {TASK_COLS} FROM agent_schedule_tasks WHERE id=?1 AND deleted_at IS NULL"
        );
        let mut task = tx
            .query_row(&sql, params![task_id], Self::row_to_task)
            .optional()
            .map_err(|e| format!("读取任务失败: {e}"))?
            .ok_or_else(|| "任务不存在".to_string())?;
        if let Some(v) = patch.name {
            task.name = v.trim().to_string();
        }
        if let Some(v) = patch.prompt {
            task.prompt = v.trim().to_string();
        }
        let cron_changed = if let Some(v) = patch.cron {
            let c = v.trim().to_string();
            let changed = c != task.cron;
            task.cron = c;
            changed
        } else {
            false
        };
        if let Some(v) = patch.skills {
            task.skills = normalize_skills(v)?;
        }
        if let Some(v) = patch.tools {
            self.validate_tools_for_task(&v)?;
            let mut t = v;
            t.sort();
            t.dedup();
            task.tools = t;
        }
        if let Some(v) = patch.allow_writes {
            task.allow_writes = v;
        }
        if let Some(v) = patch.notify_in_app {
            task.notify_in_app = v;
        }
        if let Some(v) = patch.notify_email {
            task.notify_email = v;
        }
        if let Some(v) = patch.email_recipients {
            task.email_recipients = normalize_recipients(v);
        }
        validate_task_fields(
            &task.name,
            &task.prompt,
            &task.cron,
            task.notify_email,
            &task.email_recipients,
        )?;
        if cron_changed {
            task.next_run_at = if task.enabled {
                next_run_ms(&task.cron, now)
            } else {
                None
            };
        }
        task.updated_at = now;
        // 任务配置变化后，取消尚未开始的旧排队实例；运行中的使用旧快照继续。
        tx.execute(
            "UPDATE agent_schedule_runs SET status='cancelled', finished_at=?1, error_code='config_changed',
             error_message='任务配置已修改，取消未开始的运行'
             WHERE task_id=?2 AND status='queued'",
            params![now, task_id],
        )
        .map_err(|e| format!("取消旧排队任务失败: {e}"))?;
        tx.execute(
            "UPDATE agent_schedule_tasks SET name=?1, prompt=?2, cron=?3, skills_json=?4, tools_json=?5,
             allow_writes=?6, notify_in_app=?7, notify_email=?8, email_recipients_json=?9,
             next_run_at=?10, updated_at=?11
             WHERE id=?12 AND deleted_at IS NULL",
            params![
                task.name,
                task.prompt,
                task.cron,
                serde_json::to_string(&task.skills).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&task.tools).unwrap_or_else(|_| "[]".into()),
                i64::from(task.allow_writes),
                i64::from(task.notify_in_app),
                i64::from(task.notify_email),
                serde_json::to_string(&task.email_recipients).unwrap_or_else(|_| "[]".into()),
                task.next_run_at,
                now,
                task_id
            ],
        )
        .map_err(|e| format!("更新任务失败: {e}"))?;
        tx.commit().map_err(|e| format!("提交任务更新失败: {e}"))?;
        Ok(task)
    }

    pub fn set_enabled(&self, task_id: &str, enabled: bool) -> Result<AgentScheduleTask, String> {
        let now = now_ms();
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let sql = format!(
            "SELECT {TASK_COLS} FROM agent_schedule_tasks WHERE id=?1 AND deleted_at IS NULL"
        );
        let mut task = tx
            .query_row(&sql, params![task_id], Self::row_to_task)
            .optional()
            .map_err(|e| format!("读取任务失败: {e}"))?
            .ok_or_else(|| "任务不存在".to_string())?;
        task.enabled = enabled;
        task.updated_at = now;
        task.next_run_at = if enabled {
            next_run_ms(&task.cron, now)
        } else {
            None
        };
        tx.execute(
            "UPDATE agent_schedule_tasks SET enabled=?1, next_run_at=?2, updated_at=?3 WHERE id=?4",
            params![i64::from(enabled), task.next_run_at, now, task_id],
        )
        .map_err(|e| format!("更新任务启停失败: {e}"))?;
        if !enabled {
            tx.execute(
                "UPDATE agent_schedule_runs SET status='cancelled', finished_at=?1, error_code='task_paused',
                 error_message='任务已暂停，取消未开始的运行'
                 WHERE task_id=?2 AND status='queued'",
                params![now, task_id],
            )
            .map_err(|e| format!("取消失败: {e}"))?;
        }
        tx.commit().map_err(|e| format!("提交启停失败: {e}"))?;
        Ok(task)
    }

    pub fn soft_delete(&self, task_id: &str) -> Result<(), String> {
        let now = now_ms();
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let affected = tx
            .execute(
                "UPDATE agent_schedule_tasks SET deleted_at=?1, enabled=0, next_run_at=NULL, updated_at=?1
                 WHERE id=?2 AND deleted_at IS NULL",
                params![now, task_id],
            )
            .map_err(|e| format!("删除任务失败: {e}"))?;
        if affected == 0 {
            return Err("任务不存在".into());
        }
        tx.execute(
            "UPDATE agent_schedule_runs SET status='cancelled', finished_at=?1, error_code='task_deleted',
             error_message='任务已删除，取消未开始的运行'
             WHERE task_id=?2 AND status='queued'",
            params![now, task_id],
        )
        .map_err(|e| format!("取消排队任务失败: {e}"))?;
        tx.commit().map_err(|e| format!("提交删除失败: {e}"))?;
        Ok(())
    }

    pub fn list_runs(&self, dir_path: &str, limit: usize) -> Result<Vec<AgentScheduleRun>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!(
            "SELECT {RUN_COLS} FROM agent_schedule_runs WHERE dir_path=?1
             ORDER BY COALESCE(started_at, scheduled_for, created_at) DESC, created_at DESC LIMIT ?2"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("查询运行失败: {e}"))?;
        let rows = stmt
            .query_map(
                params![dir_path, limit.clamp(1, 500) as i64],
                Self::row_to_run,
            )
            .map_err(|e| format!("查询运行失败: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取运行失败: {e}"))
    }

    /// Agent 总览：按本地自然日聚合本知识库定时运行的真实 Token 用量（prompt + completion）。
    ///
    /// 时间字段优先 started_at，缺失回退 created_at（排队记录）；`since_ms` 为毫秒时间戳。
    /// 返回 (YYYY-MM-DD, tokens) 升序。定时运行不写入 chat_messages，因此与聊天 Token
    /// 统计叠加不会重复计数。
    pub fn daily_token_usage_since(
        &self,
        dir_path: &str,
        since_ms: i64,
    ) -> Result<Vec<(String, u64)>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let mut stmt = conn
            .prepare(
                "SELECT strftime('%Y-%m-%d', COALESCE(started_at, created_at) / 1000, 'unixepoch', 'localtime') AS day,
                        COALESCE(SUM(prompt_tokens + completion_tokens), 0) AS tokens
                 FROM agent_schedule_runs
                 WHERE dir_path = ?1 AND COALESCE(started_at, created_at) >= ?2
                 GROUP BY day ORDER BY day ASC",
            )
            .map_err(|e| format!("查询定时任务 Token 用量失败: {e}"))?;
        let rows = stmt
            .query_map(params![dir_path, since_ms], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
            })
            .map_err(|e| format!("查询定时任务 Token 用量失败: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取定时任务 Token 用量失败: {e}"))
    }

    pub fn list_runs_for_task(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<AgentScheduleRun>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!(
            "SELECT {RUN_COLS} FROM agent_schedule_runs WHERE task_id=?1
             ORDER BY COALESCE(started_at, scheduled_for, created_at) DESC, created_at DESC LIMIT ?2"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("查询运行失败: {e}"))?;
        let rows = stmt
            .query_map(
                params![task_id, limit.clamp(1, 500) as i64],
                Self::row_to_run,
            )
            .map_err(|e| format!("查询运行失败: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取运行失败: {e}"))
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<AgentScheduleRun>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let sql = format!("SELECT {RUN_COLS} FROM agent_schedule_runs WHERE id=?1");
        conn.query_row(&sql, params![run_id], Self::row_to_run)
            .optional()
            .map_err(|e| format!("读取运行失败: {e}"))
    }

    /// 物理删除一条运行记录及其通知投递记录。
    /// 活动中的运行（queued/running）不允许删除，避免误删正在执行的实例。
    pub fn delete_run(&self, run_id: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let running: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM agent_schedule_runs WHERE id=?1 AND status IN ('queued','running')",
                params![run_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("查询运行状态失败: {e}"))?;
        if running > 0 {
            return Err("运行仍在排队或执行中，不能删除".to_string());
        }
        tx.execute(
            "DELETE FROM agent_schedule_notifications WHERE run_id=?1",
            params![run_id],
        )
        .map_err(|e| format!("删除通知失败: {e}"))?;
        let affected = tx
            .execute(
                "DELETE FROM agent_schedule_runs WHERE id=?1",
                params![run_id],
            )
            .map_err(|e| format!("删除运行记录失败: {e}"))?;
        tx.commit().map_err(|e| format!("提交删除失败: {e}"))?;
        if affected == 0 {
            return Err("运行记录不存在".to_string());
        }
        Ok(())
    }

    pub fn has_active_run(&self, task_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_schedule_runs WHERE task_id=?1 AND status IN ('queued','running')",
                params![task_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("查询活动运行失败: {e}"))?;
        Ok(n > 0)
    }

    pub fn create_queued_run(
        &self,
        task: &AgentScheduleTask,
        scheduled_for: Option<i64>,
        trigger: &str,
    ) -> Result<Option<AgentScheduleRun>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        self.insert_run(&conn, task, scheduled_for, trigger, "queued")
    }

    fn insert_missed_in_tx(
        &self,
        conn: &Connection,
        task: &AgentScheduleTask,
        scheduled_for: i64,
        error: &str,
    ) -> Result<(), String> {
        if let Some(run) = self.insert_run(conn, task, Some(scheduled_for), "missed", "missed")? {
            conn.execute(
                "UPDATE agent_schedule_runs SET finished_at=?1, error_code='missed', error_message=?2 WHERE id=?3",
                params![now_ms(), error, run.id],
            )
            .map_err(|e| format!("写入错过记录失败: {e}"))?;
        }
        Ok(())
    }

    /// 调度器单次 tick：扫描到期任务、生成运行/错过记录、推进下一次触发时间。
    pub fn collect_due_tasks(&self, now: i64) -> Result<usize, String> {
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let sql = format!(
            "SELECT {TASK_COLS} FROM agent_schedule_tasks
             WHERE enabled=1 AND deleted_at IS NULL AND next_run_at IS NOT NULL AND next_run_at <= ?1"
        );
        let tasks: Vec<AgentScheduleTask> = {
            let mut stmt = tx
                .prepare(&sql)
                .map_err(|e| format!("查询到期任务失败: {e}"))?;
            let rows = stmt
                .query_map(params![now], Self::row_to_task)
                .map_err(|e| format!("查询到期任务失败: {e}"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取到期任务失败: {e}"))?
        };
        let mut affected = 0usize;
        for task in tasks {
            affected += 1;
            let start = task.next_run_at.unwrap_or(now);
            let all_occ = due_occurrences_ms(&task.cron, start, now, MAX_OCCURRENCES_PER_SCAN);
            let next = next_run_ms(&task.cron, now);
            tx.execute(
                "UPDATE agent_schedule_tasks SET next_run_at=?1 WHERE id=?2",
                params![next, task.id],
            )
            .map_err(|e| format!("推进任务下次运行失败: {e}"))?;
            let Some(latest) = super::last_occurrence_ms(&task.cron, start, now) else {
                continue;
            };
            let active: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM agent_schedule_runs WHERE task_id=?1 AND status IN ('queued','running')",
                    params![task.id],
                    |r| r.get(0),
                )
                .map_err(|e| format!("查询活动运行失败: {e}"))?;
            if active > 0 {
                // 上一次还没结束：本轮全部记为错过，不排队。
                let mut marked_latest = false;
                for t in &all_occ {
                    if *t == latest {
                        marked_latest = true;
                    }
                    let _ = self.insert_missed_in_tx(&tx, &task, *t, "上一次运行尚未结束");
                }
                if !marked_latest {
                    let _ = self.insert_missed_in_tx(&tx, &task, latest, "上一次运行尚未结束");
                }
                continue;
            }
            let latest_in_all = all_occ.iter().any(|t| *t == latest);
            let within_catchup = now.saturating_sub(latest) <= 24 * 3600 * 1000;
            if within_catchup {
                // 只补最近一次；更早的命中按 missed 记录。
                for t in &all_occ {
                    if *t < latest {
                        let _ = self.insert_missed_in_tx(
                            &tx,
                            &task,
                            *t,
                            "同一轮有多条到期，只补跑最近一次",
                        );
                    }
                }
                let trigger =
                    if all_occ.len() == 1 && latest_in_all && now.saturating_sub(latest) <= 120_000
                    {
                        "schedule"
                    } else {
                        "catch_up"
                    };
                let _ = self.insert_run(&tx, &task, Some(latest), trigger, "queued")?;
            } else {
                // 最近一次已超过 24 小时：全部记为错过，不自动补跑。
                for t in &all_occ {
                    let _ = self.insert_missed_in_tx(&tx, &task, *t, "超过 24 小时未运行");
                }
                if !latest_in_all {
                    let _ = self.insert_missed_in_tx(&tx, &task, latest, "超过 24 小时未运行");
                }
            }
        }
        tx.commit().map_err(|e| format!("提交调度结果失败: {e}"))?;
        Ok(affected)
    }

    /// 认领队列中最早的一条并把状态置为 running。全局并发=1：只要已有 running 就不认领。
    pub fn claim_next_queued(&self) -> Result<Option<AgentScheduleRun>, String> {
        let mut conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        let running: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM agent_schedule_runs WHERE status='running'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("查询运行状态失败: {e}"))?;
        if running > 0 {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {RUN_COLS} FROM agent_schedule_runs WHERE status='queued'
             ORDER BY COALESCE(scheduled_for, created_at), created_at LIMIT 1"
        );
        let run = tx
            .query_row(&sql, [], Self::row_to_run)
            .optional()
            .map_err(|e| format!("读取排队任务失败: {e}"))?;
        let Some(mut run) = run else {
            return Ok(None);
        };
        let now = now_ms();
        let changed = tx
            .execute(
                "UPDATE agent_schedule_runs SET status='running', started_at=?1 WHERE id=?2 AND status='queued'",
                params![now, run.id],
            )
            .map_err(|e| format!("认领任务失败: {e}"))?;
        if changed == 0 {
            return Ok(None);
        }
        run.status = "running".into();
        run.started_at = Some(now);
        tx.commit().map_err(|e| format!("提交认领失败: {e}"))?;
        Ok(Some(run))
    }

    pub fn recover_interrupted(&self) -> Result<(), String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        conn.execute(
            "UPDATE agent_schedule_runs SET status='interrupted', finished_at=?1,
             error_code='interrupted', error_message='应用退出或重启导致运行中断'
             WHERE status='running'",
            params![now],
        )
        .map_err(|e| format!("恢复中断运行失败: {e}"))?;
        // 通知占位行如果仍停在 pending，发送/未发送无法确定（尤其邮件），
        // 恢复为 unknown 而不是继续悬挂或误报 failed；待用户核实后再处理。
        conn.execute(
            "UPDATE agent_schedule_notifications SET status='unknown',
             error='应用退出或重启导致通知投递状态未知，请核实'
             WHERE status='pending'",
            [],
        )
        .map_err(|e| format!("恢复未决通知失败: {e}"))?;
        Ok(())
    }

    pub fn finish_run(&self, run: &AgentScheduleRun) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        conn.execute(
            "UPDATE agent_schedule_runs SET status=?1, finished_at=?2, duration_ms=?3,
             error_code=?4, error_message=?5, result_summary=?6, result_text=?7,
             tool_trace_json=?8, prompt_tokens=?9, completion_tokens=?10, turns_used=?11, tool_calls=?12,
             governance_json=?13
             WHERE id=?14",
            params![
                run.status,
                run.finished_at,
                run.duration_ms,
                run.error_code,
                run.error_message,
                run.result_summary,
                run.result_text,
                serde_json::to_string(&run.tool_trace).unwrap_or_else(|_| "[]".into()),
                run.prompt_tokens,
                run.completion_tokens,
                run.turns_used,
                run.tool_calls,
                serde_json::to_string(&run.governance_events).unwrap_or_else(|_| "[]".into()),
                run.id
            ],
        )
        .map_err(|e| format!("写入运行结果失败: {e}"))?;
        Ok(())
    }

    pub fn insert_notification(
        &self,
        run_id: &str,
        channel: &str,
        target: &str,
    ) -> Result<Option<AgentScheduleNotification>, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_ms();
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let affected = conn
            .execute(
                "INSERT OR IGNORE INTO agent_schedule_notifications
                 (id, run_id, channel, target, status, created_at) VALUES (?1,?2,?3,?4,'pending',?5)",
                params![id, run_id, channel, target, now],
            )
            .map_err(|e| format!("记录通知失败: {e}"))?;
        if affected == 0 {
            return Ok(None);
        }
        Ok(Some(AgentScheduleNotification {
            id,
            run_id: run_id.to_string(),
            channel: channel.to_string(),
            target: target.to_string(),
            status: "pending".into(),
            provider_message_id: None,
            error: None,
            created_at: now,
            sent_at: None,
        }))
    }

    pub fn finish_notification(
        &self,
        id: &str,
        status: &str,
        provider_message_id: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        conn.execute(
            "UPDATE agent_schedule_notifications SET status=?1, sent_at=?2, provider_message_id=?3, error=?4
             WHERE id=?5",
            params![
                status,
                if status == "sent" { Some(now_ms()) } else { None },
                provider_message_id,
                error,
                id
            ],
        )
        .map_err(|e| format!("更新通知状态失败: {e}"))?;
        Ok(())
    }

    pub fn notifications_for_run(
        &self,
        run_id: &str,
    ) -> Result<Vec<AgentScheduleNotification>, String> {
        let conn = self.conn.lock().map_err(|e| format!("任务库锁异常: {e}"))?;
        let mut stmt = conn
            .prepare(
                "SELECT id, run_id, channel, target, status, provider_message_id, error, created_at, sent_at
                 FROM agent_schedule_notifications WHERE run_id=?1 ORDER BY created_at, id",
            )
            .map_err(|e| format!("查询通知失败: {e}"))?;
        let rows = stmt
            .query_map(params![run_id], |r| {
                Ok(AgentScheduleNotification {
                    id: r.get(0)?,
                    run_id: r.get(1)?,
                    channel: r.get(2)?,
                    target: r.get(3)?,
                    status: r.get(4)?,
                    provider_message_id: r.get(5)?,
                    error: r.get(6)?,
                    created_at: r.get(7)?,
                    sent_at: r.get(8)?,
                })
            })
            .map_err(|e| format!("查询通知失败: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取通知失败: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, AgentScheduleStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = AgentScheduleStore::open_path(dir.path().join("test.db")).unwrap();
        (dir, store)
    }

    fn make_input() -> AgentScheduleTaskCreate {
        AgentScheduleTaskCreate {
            name: "测试任务".into(),
            prompt: "汇总".into(),
            cron: "0 9 * * *".into(),
            skills: Vec::new(),
            tools: vec!["read".into()],
            allow_writes: false,
            notify_in_app: true,
            notify_email: false,
            email_recipients: Vec::new(),
        }
    }

    #[test]
    fn create_update_and_disable_task_roundtrip() {
        let (_dir, store) = temp_store();
        let task = store.create_task("G:/kb", make_input()).unwrap();
        assert!(task.next_run_at.is_some());
        let list = store.list_tasks("G:/kb").unwrap();
        assert_eq!(list.len(), 1);
        let patched = store
            .update_task(
                &task.id,
                AgentScheduleTaskPatch {
                    name: Some("改名".into()),
                    cron: Some("0 10 * * *".into()),
                    allow_writes: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(patched.name, "改名");
        assert!(patched.allow_writes);
        let persisted = store.get_task(&task.id).unwrap().unwrap();
        assert!(persisted.allow_writes, "权限开关应随任务持久化");
        assert_eq!(persisted.tools, vec!["read".to_string()]);
        let disabled = store.set_enabled(&task.id, false).unwrap();
        assert!(!disabled.enabled);
        assert!(disabled.next_run_at.is_none());
        let edited_while_paused = store
            .update_task(
                &task.id,
                AgentScheduleTaskPatch {
                    cron: Some("0 11 * * *".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            edited_while_paused.next_run_at.is_none(),
            "暂停任务修改 Cron 后不应设置下次运行"
        );
        store.soft_delete(&task.id).unwrap();
        assert!(store.get_task(&task.id).unwrap().is_none());
        assert!(
            store
                .get_task_including_deleted(&task.id)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn missed_occurrence_and_unique_index_are_recorded_once() {
        let (_dir, store) = temp_store();
        let task = store.create_task("G:/kb", make_input()).unwrap();
        let occ = 1_700_000_000_000i64;
        let run = store
            .create_queued_run(
                &store.get_task_including_deleted(&task.id).unwrap().unwrap(),
                Some(occ),
                "schedule",
            )
            .unwrap();
        assert!(run.is_some());
        let again = store
            .create_queued_run(
                &store.get_task_including_deleted(&task.id).unwrap().unwrap(),
                Some(occ),
                "schedule",
            )
            .unwrap();
        assert!(again.is_none());
    }

    #[test]
    fn rejected_control_plane_and_interactive_tools_cannot_be_saved_in_tasks() {
        let (_dir, store) = temp_store();
        assert!(
            store.create_task("", make_input()).is_err(),
            "空知识库路径应拒绝"
        );
        for banned in ["agent_schedule", "ask_user_question"] {
            let mut input = make_input();
            input.tools = vec![banned.into()];
            let err = store.create_task("G:/kb", input).unwrap_err();
            assert!(
                err.contains("不能") || err.contains("未知"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn empty_selection_stays_empty_and_is_auto_mode() {
        let (_dir, store) = temp_store();
        let mut input = make_input();
        input.skills = Vec::new();
        input.tools = Vec::new();
        let task = store.create_task("G:/kb", input).unwrap();
        assert!(task.skills.is_empty());
        assert!(task.tools.is_empty());
        assert!(!task.allow_writes);
        let persisted = store.get_task(&task.id).unwrap().unwrap();
        assert!(permission::is_auto_selection(&persisted.skills, &persisted.tools));
    }

    #[test]
    fn run_keeps_snapshot_permission_after_task_is_edited() {
        let (_dir, store) = temp_store();
        let mut input = make_input();
        input.skills = Vec::new();
        input.tools = Vec::new();
        input.allow_writes = true;
        let task = store.create_task("G:/kb", input).unwrap();
        let run = store
            .create_queued_run(&task, None, "manual")
            .unwrap()
            .unwrap();
        assert_eq!(run.selection_mode, "auto");
        assert!(run.allow_writes);

        store
            .update_task(
                &task.id,
                AgentScheduleTaskPatch {
                    allow_writes: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        let historical = store.get_run(&run.id).unwrap().unwrap();
        assert_eq!(historical.selection_mode, "auto");
        assert!(historical.allow_writes, "历史运行应保留当时的权限快照");
    }

    #[test]
    fn offline_catch_up_keeps_only_latest_and_records_older_as_missed() {
        use crate::core::agent_schedule::local_naive_to_ms;

        let (_dir, store) = temp_store();
        let task = store.create_task("G:/kb", make_input()).unwrap();
        let ms = |s: &str| {
            local_naive_to_ms(chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap())
                .unwrap()
        };
        let start = ms("2026-08-12T09:00");
        let latest = ms("2026-08-14T09:00");
        let now = ms("2026-08-14T10:00");
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE agent_schedule_tasks SET next_run_at=?1 WHERE id=?2",
                params![start, task.id],
            )
            .unwrap();
        }

        let created = store.collect_due_tasks(now).unwrap();
        assert_eq!(created, 1);
        let runs = store.list_runs("G:/kb", 100).unwrap();
        assert_eq!(runs.len(), 3, "两条 missed + 一条补跑");
        assert_eq!(runs.iter().filter(|r| r.status == "missed").count(), 2);
        let queued = runs.iter().find(|r| r.status == "queued").unwrap();
        assert_eq!(queued.trigger, "catch_up");
        assert_eq!(queued.scheduled_for, Some(latest));
        assert!(
            runs.iter()
                .filter(|r| r.status == "missed")
                .all(|r| r.finished_at.is_some())
        );
    }

    /// 总览 Token 趋势的定时任务部分：只统计指定知识库与时间窗口，prompt+completion 合并，
    /// 避免把别的库或窗口外的运行算进当前 Dashboard。
    #[test]
    fn daily_token_usage_is_scoped_by_dir_and_window() {
        let (_dir, store) = temp_store();
        let task = store.create_task("G:/kb", make_input()).unwrap();
        let occ = 1_700_000_000_000i64;
        let run = store
            .create_queued_run(
                &store.get_task_including_deleted(&task.id).unwrap().unwrap(),
                Some(occ),
                "schedule",
            )
            .unwrap()
            .expect("run");
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE agent_schedule_runs
                 SET started_at=?1, prompt_tokens=100, completion_tokens=20
                 WHERE id=?2",
                params![occ, run.id],
            )
            .unwrap();
        }

        let rows = store.daily_token_usage_since("G:/kb", 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, 120);
        assert!(
            store
                .daily_token_usage_since("G:/other", 0)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .daily_token_usage_since("G:/kb", i64::MAX / 2)
                .unwrap()
                .is_empty()
        );
    }
}
