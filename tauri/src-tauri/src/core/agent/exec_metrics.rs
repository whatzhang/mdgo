//! Function Tool 与子 Agent 执行指标（本地 SQLite 持久化）。
//!
//! 写入路径是高频、同步的 sink 回调，因此这里采用「内存队列 + 单写线程批量事务」：
//! - `record_tool` / `record_subagent` 只做一次内存入队，不阻塞调用方；
//! - 后台线程每 200ms 或累计 512 条后按目录分组，用一个事务批量写入 `.mdgo/mdgo.db`；
//! - 事务使用 `BEGIN IMMEDIATE`，依赖 WAL + busy_timeout；失败时保留批次并自动重试；
//! - 极端情况下队列有上限，超出时丢弃最旧指标并告警，绝不反过来阻塞 Agent 主流程。
//!
//! 只记录元数据（工具名/成败/耗时/错误码/子 Agent 轮次与 Token），不记录工具参数或结果正文。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Duration as ChronoDuration, Local, TimeZone};
use rusqlite::Connection;
use serde::Serialize;

const FLUSH_INTERVAL: Duration = Duration::from_millis(200);
const MAX_BATCH_ROWS: usize = 512;
/// 极端 DB 故障时的内存保护上限：从最旧开始丢弃，避免拖垮宿主进程。
const MAX_PENDING_ROWS: usize = 20_000;
const RETENTION_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const CLEANUP_INTERVAL_MS: i64 = 60 * 60 * 1000;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ───────────────────────────── 写入队列 ─────────────────────────────

#[derive(Debug)]
struct ToolMetricRow {
    dir_path: String,
    request_id: String,
    call_id: String,
    tool_name: String,
    ok: bool,
    error_code: Option<String>,
    duration_ms: Option<u64>,
    skill_id: Option<String>,
    created_at: i64,
}

#[derive(Debug)]
struct SubagentMetricRow {
    dir_path: String,
    subagent_id: String,
    kind: String,
    mode: String,
    status: String,
    turns_used: u32,
    duration_ms: Option<u64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    task_excerpt: Option<String>,
    error_code: Option<String>,
    created_at: i64,
}

#[derive(Debug)]
enum MetricCmd {
    Tool(Box<ToolMetricRow>),
    Subagent(Box<SubagentMetricRow>),
    Flush(SyncSender<bool>),
}

struct MetricsQueue {
    tx: Mutex<Sender<MetricCmd>>,
}

fn queue() -> Option<&'static MetricsQueue> {
    static QUEUE: OnceLock<Option<MetricsQueue>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<MetricCmd>();
            match std::thread::Builder::new()
                .name("mdgo-agent-metrics".to_string())
                .spawn(move || metrics_worker(rx))
            {
                Ok(_) => Some(MetricsQueue { tx: Mutex::new(tx) }),
                Err(e) => {
                    log::error!("[agent-metrics] 启动指标写入线程失败: {e}");
                    None
                }
            }
        })
        .as_ref()
}

fn enqueue(cmd: MetricCmd) -> bool {
    let Some(q) = queue() else { return false; };
    let guard = q.tx.lock().unwrap_or_else(|e| e.into_inner());
    match guard.send(cmd) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("[agent-metrics] 指标队列已关闭，本条指标丢弃: {e}");
            false
        }
    }
}

/// 立即刷新当前已入队的指标。最多等待 `timeout`，返回是否确认落盘成功。
/// 供退出收尾与面板刷新前调用；真正的写入失败不会影响 Agent 执行。
pub fn flush_blocking(timeout: Duration) -> bool {
    let Some(q) = queue() else { return true; };
    let (ack_tx, ack_rx) = mpsc::sync_channel::<bool>(1);
    {
        let guard = q.tx.lock().unwrap_or_else(|e| e.into_inner());
        if guard.send(MetricCmd::Flush(ack_tx)).is_err() {
            return false;
        }
    }
    matches!(ack_rx.recv_timeout(timeout), Ok(true))
}

/// 记录一次真实 Function Tool 执行（由调度器 `run_one` 在结束时调用）。
#[allow(clippy::too_many_arguments)]
pub fn record_tool(
    dir_path: &str,
    request_id: &str,
    call_id: &str,
    tool_name: &str,
    ok: bool,
    duration_ms: u64,
    error_code: Option<&str>,
    skill_id: Option<&str>,
) {
    enqueue(MetricCmd::Tool(Box::new(ToolMetricRow {
        dir_path: dir_path.to_string(),
        request_id: request_id.to_string(),
        call_id: call_id.to_string(),
        tool_name: tool_name.to_string(),
        ok,
        error_code: error_code.map(str::to_string),
        duration_ms: Some(duration_ms),
        skill_id: skill_id.map(str::to_string),
        created_at: now_ms(),
    })));
}

/// 记录一次子 Agent 执行（通用 SubagentRunner 或文档 DocAgent）。
#[allow(clippy::too_many_arguments)]
pub fn record_subagent(
    dir_path: &str,
    subagent_id: &str,
    kind: &str,
    mode: &str,
    status: &str,
    turns_used: u32,
    duration_ms: Option<u64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    task: &str,
    error_code: Option<&str>,
) {
    let excerpt: String = task.chars().take(120).collect::<String>().replace(['\n', '\r'], " ");
    enqueue(MetricCmd::Subagent(Box::new(SubagentMetricRow {
        dir_path: dir_path.to_string(),
        subagent_id: subagent_id.to_string(),
        kind: kind.to_string(),
        mode: mode.to_string(),
        status: status.to_string(),
        turns_used,
        duration_ms,
        prompt_tokens,
        completion_tokens,
        task_excerpt: if excerpt.is_empty() { None } else { Some(excerpt) },
        error_code: error_code.map(str::to_string),
        created_at: now_ms(),
    })));
}

fn metrics_db_path(dir_path: &str) -> PathBuf {
    Path::new(dir_path).join(".mdgo").join("mdgo.db")
}

fn open_writer_connection(dir_path: &str) -> Result<Connection, String> {
    let path = metrics_db_path(dir_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建指标数据库目录失败: {e}"))?;
    }
    let conn = Connection::open(&path).map_err(|e| format!("打开指标数据库失败: {e}"))?;
    crate::core::db::pool::apply_pragmas(&conn)
        .map_err(|e| format!("初始化指标数据库连接失败: {e}"))?;
    // 新表直接由统一 DDL 创建；同时兼容旧库第一次写入的升级路径。
    crate::core::db::schema::init_all(&conn)
        .map_err(|e| format!("初始化指标表失败: {e}"))?;
    Ok(conn)
}

fn write_group(conn: &mut Connection, cmds: &[MetricCmd]) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("开始指标事务失败: {e}"))?;
    {
        let mut tool_stmt = tx
            .prepare_cached(
                "INSERT INTO tool_exec_metrics
                 (request_id, call_id, tool_name, ok, error_code, duration_ms, skill_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(|e| format!("准备工具指标写入失败: {e}"))?;
        let mut sub_stmt = tx
            .prepare_cached(
                "INSERT INTO subagent_exec_metrics
                 (subagent_id, kind, mode, status, turns_used, duration_ms, prompt_tokens,
                  completion_tokens, task_excerpt, error_code, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(|e| format!("准备子 Agent 指标写入失败: {e}"))?;
        for cmd in cmds {
            match cmd {
                MetricCmd::Tool(row) => {
                    tool_stmt
                        .execute(rusqlite::params![
                            row.request_id,
                            row.call_id,
                            row.tool_name,
                            if row.ok { 1 } else { 0 },
                            row.error_code,
                            row.duration_ms.map(|v| v as i64),
                            row.skill_id,
                            row.created_at,
                        ])
                        .map_err(|e| format!("写入工具指标失败: {e}"))?;
                }
                MetricCmd::Subagent(row) => {
                    sub_stmt
                        .execute(rusqlite::params![
                            row.subagent_id,
                            row.kind,
                            row.mode,
                            row.status,
                            row.turns_used as i64,
                            row.duration_ms.map(|v| v as i64),
                            row.prompt_tokens as i64,
                            row.completion_tokens as i64,
                            row.task_excerpt,
                            row.error_code,
                            row.created_at,
                        ])
                        .map_err(|e| format!("写入子 Agent 指标失败: {e}"))?;
                }
                MetricCmd::Flush(_) => {}
            }
        }
    }
    tx.commit()
        .map_err(|e| format!("提交指标事务失败: {e}"))
}

fn flush_pending(
    batch: &mut VecDeque<MetricCmd>,
    conns: &mut HashMap<String, Connection>,
    cleanup_last: &mut HashMap<String, i64>,
) -> bool {
    if batch.is_empty() {
        return true;
    }
    let items = std::mem::take(batch);
    let mut groups: HashMap<String, Vec<MetricCmd>> = HashMap::new();
    for cmd in items {
        match cmd {
            MetricCmd::Tool(row) => {
                groups.entry(row.dir_path.clone()).or_default().push(MetricCmd::Tool(row));
            }
            MetricCmd::Subagent(row) => {
                groups.entry(row.dir_path.clone()).or_default().push(MetricCmd::Subagent(row));
            }
            MetricCmd::Flush(ack) => {
                let _ = ack.send(true);
            }
        }
    }

    let mut all_ok = true;
    for (dir, cmds) in groups {
        if !conns.contains_key(&dir) {
            match open_writer_connection(&dir) {
                Ok(conn) => {
                    conns.insert(dir.clone(), conn);
                }
                Err(e) => {
                    log::warn!("[agent-metrics] 打开指标库失败（将重试）dir={dir}: {e}");
                    batch.extend(cmds);
                    all_ok = false;
                    continue;
                }
            }
        }
        let conn = conns.get_mut(&dir).expect("刚插入的连接必然存在");
        match write_group(conn, &cmds) {
            Ok(()) => {
                let now = now_ms();
                let due = cleanup_last
                    .get(&dir)
                    .map_or(true, |last| now.saturating_sub(*last) >= CLEANUP_INTERVAL_MS);
                if due {
                    let cutoff = now.saturating_sub(RETENTION_MS);
                    let r1 = conn.execute(
                        "DELETE FROM tool_exec_metrics WHERE created_at < ?1",
                        rusqlite::params![cutoff],
                    );
                    let r2 = conn.execute(
                        "DELETE FROM subagent_exec_metrics WHERE created_at < ?1",
                        rusqlite::params![cutoff],
                    );
                    if let Err(e) = r1.and(r2) {
                        log::warn!("[agent-metrics] 清理过期指标失败 dir={dir}: {e}");
                    } else {
                        cleanup_last.insert(dir.clone(), now);
                    }
                }
            }
            Err(e) => {
                log::warn!("[agent-metrics] 批量写入失败（保留 {} 条并稍后重试）dir={dir}: {e}", cmds.len());
                batch.extend(cmds);
                all_ok = false;
            }
        }
    }
    all_ok
}

fn metrics_worker(rx: Receiver<MetricCmd>) {
    let mut conns: HashMap<String, Connection> = HashMap::new();
    let mut cleanup_last: HashMap<String, i64> = HashMap::new();
    let mut batch: VecDeque<MetricCmd> = VecDeque::new();

    loop {
        let cmd = if batch.is_empty() {
            match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(FLUSH_INTERVAL) {
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => {
                    flush_pending(&mut batch, &mut conns, &mut cleanup_last);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    flush_pending(&mut batch, &mut conns, &mut cleanup_last);
                    break;
                }
            }
        };

        match cmd {
            MetricCmd::Flush(ack) => {
                let ok = flush_pending(&mut batch, &mut conns, &mut cleanup_last);
                let _ = ack.send(ok);
            }
            other => {
                batch.push_back(other);
                if batch.len() >= MAX_BATCH_ROWS {
                    flush_pending(&mut batch, &mut conns, &mut cleanup_last);
                }
            }
        }

        if batch.len() > MAX_PENDING_ROWS {
            let drop_n = batch.len() - MAX_PENDING_ROWS;
            batch.drain(..drop_n);
            log::warn!("[agent-metrics] 指标队列积压超过上限，丢弃最旧 {drop_n} 条（不阻塞业务）");
        }
    }

    // 退出前尽最大努力把剩余缓冲写出；失败时保留在内存等待进程回收，不影响主流程。
    flush_pending(&mut batch, &mut conns, &mut cleanup_last);
}

// ───────────────────────────── 汇总查询 ─────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ToolMetricItem {
    pub tool: String,
    pub calls: u64,
    pub success_count: u64,
    pub failure_count: u64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
    pub p95_duration_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolDailyPoint {
    pub date: String,
    pub total: u64,
    pub success: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorCount {
    pub code: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolMetricsSummary {
    pub days: u32,
    pub total_calls: u64,
    pub success_count: u64,
    pub failure_count: u64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
    pub p95_duration_ms: f64,
    pub distinct_tools: u64,
    pub tools: Vec<ToolMetricItem>,
    pub daily: Vec<ToolDailyPoint>,
    pub error_breakdown: Vec<ErrorCount>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubagentModeSummary {
    pub mode: String,
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubagentDailyPoint {
    pub date: String,
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubagentRecentItem {
    pub id: String,
    pub task_excerpt: String,
    pub mode: String,
    pub status: String,
    pub turns_used: u32,
    pub duration_ms: Option<u64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubagentMetricsSummary {
    pub days: u32,
    pub total_runs: u64,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
    pub success_rate: f64,
    pub avg_duration_ms: f64,
    pub avg_turns: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub modes: Vec<SubagentModeSummary>,
    pub daily: Vec<SubagentDailyPoint>,
    pub recent: Vec<SubagentRecentItem>,
}

fn local_day_window(days: u32) -> (i64, Vec<String>) {
    let days = days.max(1);
    let today = Local::now().date_naive();
    let start_date = today - ChronoDuration::days(days.saturating_sub(1) as i64);
    let start_naive = start_date
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 恒为合法时间");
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

fn percentile(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = ((values.len() as f64) * p).ceil() as usize;
    let idx = rank.saturating_sub(1).min(values.len() - 1);
    values[idx]
}

fn mean_duration(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn open_reader(dir_path: &str) -> Result<Option<Connection>, String> {
    let path = metrics_db_path(dir_path);
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open(&path).map_err(|e| format!("打开指标数据库失败: {e}"))?;
    crate::core::db::pool::apply_pragmas(&conn)
        .map_err(|e| format!("初始化指标读取连接失败: {e}"))?;
    // 正常情况下写入线程已建表；仅首次读空库时补一次 DDL，避免每次刷新都拿写锁。
    let has_tables: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tool_exec_metrics')
                    AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='subagent_exec_metrics')",
            [],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .unwrap_or(false);
    if !has_tables {
        crate::core::db::schema::init_all(&conn)
            .map_err(|e| format!("初始化指标表失败: {e}"))?;
    }
    Ok(Some(conn))
}

/// 近 N 天 Function Tool 汇总。只读；无数据库/无记录时返回全 0 + 空天序列。
pub fn tool_metrics_summary(dir_path: &str, days: u32) -> Result<ToolMetricsSummary, String> {
    let days = days.clamp(1, 90);
    let (since_ms, dates) = local_day_window(days);
    let Some(conn) = open_reader(dir_path)? else {
        return Ok(empty_tool_summary(days, &dates));
    };

    #[derive(Default)]
    struct Acc {
        calls: u64,
        success: u64,
        durations: Vec<f64>,
    }

    let mut total = 0u64;
    let mut success_count = 0u64;
    let mut all_durations: Vec<f64> = Vec::new();
    let mut per_tool: HashMap<String, Acc> = HashMap::new();
    let mut error_counts: HashMap<String, u64> = HashMap::new();
    let mut daily: HashMap<String, (u64, u64)> = HashMap::new();

    let mut stmt = conn
        .prepare(
            "SELECT tool_name, ok, COALESCE(error_code, ''), COALESCE(duration_ms, -1),
                    COALESCE(strftime('%Y-%m-%d', created_at / 1000, 'unixepoch', 'localtime'), '')
             FROM tool_exec_metrics
             WHERE created_at >= ?1",
        )
        .map_err(|e| format!("查询工具指标失败: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params![since_ms], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? != 0,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| format!("查询工具指标失败: {e}"))?;

    for row in rows {
        let (tool, ok, error_code, duration, day) =
            row.map_err(|e| format!("读取工具指标失败: {e}"))?;
        total += 1;
        if ok {
            success_count += 1;
        }
        let dur = if duration >= 0 {
            let d = duration as f64;
            all_durations.push(d);
            Some(d)
        } else {
            None
        };
        let acc = per_tool.entry(tool).or_default();
        acc.calls += 1;
        if ok {
            acc.success += 1;
        }
        if let Some(d) = dur {
            acc.durations.push(d);
        }
        if !ok && !error_code.is_empty() {
            *error_counts.entry(error_code).or_insert(0) += 1;
        }
        let e = daily.entry(day).or_insert((0, 0));
        if ok {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
    }

    let mut tools: Vec<ToolMetricItem> = per_tool
        .into_iter()
        .map(|(tool, mut acc)| {
            acc.durations.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let p95 = percentile(&mut acc.durations, 0.95);
            ToolMetricItem {
                tool,
                calls: acc.calls,
                success_count: acc.success,
                failure_count: acc.calls.saturating_sub(acc.success),
                success_rate: if acc.calls > 0 { acc.success as f64 / acc.calls as f64 } else { 0.0 },
                avg_duration_ms: mean_duration(&acc.durations),
                p95_duration_ms: p95,
            }
        })
        .collect();
    tools.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.tool.cmp(&b.tool)));

    let overall_p95 = percentile(&mut all_durations, 0.95);
    let mut error_breakdown: Vec<ErrorCount> = error_counts
        .into_iter()
        .map(|(code, count)| ErrorCount { code, count })
        .collect();
    error_breakdown.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.code.cmp(&b.code)));

    let daily_series = dates
        .iter()
        .map(|date| {
            let (s, f) = daily.get(date).copied().unwrap_or((0, 0));
            ToolDailyPoint { date: date.clone(), total: s + f, success: s, failed: f }
        })
        .collect();

    Ok(ToolMetricsSummary {
        days,
        total_calls: total,
        success_count,
        failure_count: total.saturating_sub(success_count),
        success_rate: if total > 0 { success_count as f64 / total as f64 } else { 0.0 },
        avg_duration_ms: mean_duration(&all_durations),
        p95_duration_ms: overall_p95,
        distinct_tools: tools.len() as u64,
        tools,
        daily: daily_series,
        error_breakdown,
    })
}

fn empty_tool_summary(days: u32, dates: &[String]) -> ToolMetricsSummary {
    ToolMetricsSummary {
        days,
        total_calls: 0,
        success_count: 0,
        failure_count: 0,
        success_rate: 0.0,
        avg_duration_ms: 0.0,
        p95_duration_ms: 0.0,
        distinct_tools: 0,
        tools: Vec::new(),
        daily: dates
            .iter()
            .map(|d| ToolDailyPoint { date: d.clone(), total: 0, success: 0, failed: 0 })
            .collect(),
        error_breakdown: Vec::new(),
    }
}

/// 近 N 天子 Agent 汇总（含通用 SubagentRunner 与文档 DocAgent）。
pub fn subagent_metrics_summary(dir_path: &str, days: u32) -> Result<SubagentMetricsSummary, String> {
    let days = days.clamp(1, 90);
    let (since_ms, dates) = local_day_window(days);
    let Some(conn) = open_reader(dir_path)? else {
        return Ok(empty_subagent_summary(days, &dates));
    };

    #[derive(Default)]
    struct ModeAcc {
        total: u64,
        completed: u64,
        failed: u64,
        interrupted: u64,
        duration_sum: f64,
        duration_count: u64,
    }

    let mut total = 0u64;
    let mut completed = 0u64;
    let mut failed = 0u64;
    let mut interrupted = 0u64;
    let mut turns_sum = 0u64;
    let mut duration_sum = 0f64;
    let mut duration_count = 0u64;
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut modes: HashMap<String, ModeAcc> = HashMap::new();
    let mut daily: HashMap<String, (u64, u64, u64, u64)> = HashMap::new();
    let mut all_recent: Vec<SubagentRecentItem> = Vec::new();

    let mut stmt = conn
        .prepare(
            "SELECT subagent_id, mode, status, turns_used, COALESCE(duration_ms, -1),
                    COALESCE(prompt_tokens, 0), COALESCE(completion_tokens, 0),
                    COALESCE(task_excerpt, ''), created_at,
                    COALESCE(strftime('%Y-%m-%d', created_at / 1000, 'unixepoch', 'localtime'), '')
             FROM subagent_exec_metrics
             WHERE created_at >= ?1",
        )
        .map_err(|e| format!("查询子 Agent 指标失败: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params![since_ms], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
            ))
        })
        .map_err(|e| format!("查询子 Agent 指标失败: {e}"))?;

    for row in rows {
        let (id, mode, status, turns, duration, pt, ct, task, created_at, day) =
            row.map_err(|e| format!("读取子 Agent 指标失败: {e}"))?;
        total += 1;
        turns_sum += turns.max(0) as u64;
        prompt_tokens += pt.max(0) as u64;
        completion_tokens += ct.max(0) as u64;
        let dur = if duration >= 0 { Some(duration as u64) } else { None };
        if let Some(d) = dur {
            duration_sum += d as f64;
            duration_count += 1;
        }

        let acc = modes.entry(mode.clone()).or_default();
        acc.total += 1;
        let day_acc = daily.entry(day).or_insert((0, 0, 0, 0));
        day_acc.0 += 1;
        match status.as_str() {
            "completed" => {
                completed += 1;
                acc.completed += 1;
                day_acc.1 += 1;
            }
            "failed" => {
                failed += 1;
                acc.failed += 1;
                day_acc.2 += 1;
            }
            "interrupted" => {
                interrupted += 1;
                acc.interrupted += 1;
                day_acc.3 += 1;
            }
            _ => {}
        }
        if let Some(d) = dur {
            acc.duration_sum += d as f64;
            acc.duration_count += 1;
        }
        all_recent.push(SubagentRecentItem {
            id,
            task_excerpt: task,
            mode,
            status,
            turns_used: turns.max(0) as u32,
            duration_ms: dur,
            created_at,
        });
    }

    let mut mode_list: Vec<SubagentModeSummary> = modes
        .into_iter()
        .map(|(mode, acc)| SubagentModeSummary {
            mode,
            total: acc.total,
            completed: acc.completed,
            failed: acc.failed,
            interrupted: acc.interrupted,
            success_rate: if acc.total > 0 { acc.completed as f64 / acc.total as f64 } else { 0.0 },
            avg_duration_ms: if acc.duration_count > 0 {
                acc.duration_sum / acc.duration_count as f64
            } else {
                0.0
            },
        })
        .collect();
    mode_list.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.mode.cmp(&b.mode)));

    all_recent.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    all_recent.truncate(20);

    let daily_series = dates
        .iter()
        .map(|date| {
            let (t, c, f, i) = daily.get(date).copied().unwrap_or((0, 0, 0, 0));
            SubagentDailyPoint {
                date: date.clone(),
                total: t,
                completed: c,
                failed: f,
                interrupted: i,
            }
        })
        .collect();

    Ok(SubagentMetricsSummary {
        days,
        total_runs: total,
        completed,
        failed,
        interrupted,
        success_rate: if total > 0 { completed as f64 / total as f64 } else { 0.0 },
        avg_duration_ms: if duration_count > 0 { duration_sum / duration_count as f64 } else { 0.0 },
        avg_turns: if total > 0 { turns_sum as f64 / total as f64 } else { 0.0 },
        prompt_tokens,
        completion_tokens,
        modes: mode_list,
        daily: daily_series,
        recent: all_recent,
    })
}

fn empty_subagent_summary(days: u32, dates: &[String]) -> SubagentMetricsSummary {
    SubagentMetricsSummary {
        days,
        total_runs: 0,
        completed: 0,
        failed: 0,
        interrupted: 0,
        success_rate: 0.0,
        avg_duration_ms: 0.0,
        avg_turns: 0.0,
        prompt_tokens: 0,
        completion_tokens: 0,
        modes: Vec::new(),
        daily: dates
            .iter()
            .map(|d| SubagentDailyPoint {
                date: d.clone(),
                total: 0,
                completed: 0,
                failed: 0,
                interrupted: 0,
            })
            .collect(),
        recent: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_nearest_rank() {
        let mut v: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        assert_eq!(percentile(&mut v, 0.95), 95.0);
        assert_eq!(percentile(&mut [10.0], 0.95), 10.0);
        assert_eq!(percentile(&mut [], 0.95), 0.0);
    }

    #[test]
    fn empty_summary_keeps_day_series() {
        let (_, dates) = local_day_window(7);
        let s = empty_tool_summary(7, &dates);
        assert_eq!(s.daily.len(), 7);
        assert_eq!(s.total_calls, 0);
        let ss = empty_subagent_summary(7, &dates);
        assert_eq!(ss.daily.len(), 7);
    }

    #[test]
    fn flush_and_summarize_metrics() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().to_string();
        record_tool(&dir, "req-1", "call-1", "read", true, 12, None, None);
        record_tool(&dir, "req-1", "call-2", "read", false, 4, Some("timeout"), None);
        record_tool(&dir, "req-2", "call-3", "grep", true, 20, None, None);
        record_subagent(
            &dir, "sub-1", "general", "readonly", "completed", 4, Some(1200), 100, 40, "task 1", None,
        );
        record_subagent(
            &dir, "doc-1", "doc", "doc", "completed", 2, Some(800), 50, 20, "文档精读", None,
        );
        assert!(flush_blocking(Duration::from_secs(5)), "metrics flush should succeed");

        let summary = tool_metrics_summary(&dir, 7).unwrap();
        assert_eq!(summary.total_calls, 3);
        assert_eq!(summary.success_count, 2);
        assert_eq!(summary.failure_count, 1);
        let read = summary.tools.iter().find(|t| t.tool == "read").unwrap();
        assert_eq!(read.calls, 2);
        assert_eq!(read.avg_duration_ms, 8.0);
        assert_eq!(summary.error_breakdown[0].code, "timeout");

        let sub = subagent_metrics_summary(&dir, 7).unwrap();
        assert_eq!(sub.total_runs, 2);
        assert_eq!(sub.completed, 2);
        assert_eq!(sub.avg_turns, 3.0);
        assert_eq!(sub.prompt_tokens, 150);
        assert_eq!(sub.modes.iter().find(|m| m.mode == "readonly").unwrap().total, 1);
        assert_eq!(sub.modes.iter().find(|m| m.mode == "doc").unwrap().total, 1);
    }

    #[test]
    fn concurrent_writers_do_not_lose_rows() {
        const THREADS: usize = 8;
        const PER_THREAD: usize = 100;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().to_string();
        let mut handles = Vec::new();
        for t in 0..THREADS {
            let dir = dir.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..PER_THREAD {
                    record_tool(
                        &dir,
                        "req-concurrent",
                        &format!("call-{t}-{i}"),
                        "read",
                        true,
                        2,
                        None,
                        None,
                    );
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(flush_blocking(Duration::from_secs(10)), "metrics flush should succeed");
        let summary = tool_metrics_summary(&dir, 7).unwrap();
        assert_eq!(summary.total_calls, (THREADS * PER_THREAD) as u64);
        assert_eq!(summary.success_count, (THREADS * PER_THREAD) as u64);
    }
}
