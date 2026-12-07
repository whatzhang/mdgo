//! 内联建议交互统计存储（按知识库目录：`{dir}/.mdgo/mdgo.db`）。
//!
//! 落库内容仅限**元数据**（事件类型、时延、文本长度、接受长度、原因类别），
//! 不记录文档正文 / Prefix / Suffix / 建议全文（PRD §9.3 隐私要求）。
//! 表按日聚合查询，供「知识库大屏」面板做图形化展示。

use std::collections::HashMap;

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::core::db::pool::DbPool;

/// 单批最大写入条数（防御异常调用；正常前端一次一条）
const MAX_EVENTS_PER_BATCH: usize = 50;
/// 日序列最多返回最近 60 天
const DAILY_LIMIT: i64 = 60;
/// 时延分位采样上限（避免长历史全表排序）
const LATENCY_SAMPLE_LIMIT: i64 = 5000;

/// Markdown 内联建议（历史数据的默认 surface；顶层统计只认它）
pub const SURFACE_MARKDOWN: &str = "markdown";
/// 思维导图节点补全
pub const SURFACE_MINDMAP: &str = "mindmap";
/// 大纲笔记节点补全
pub const SURFACE_OUTLINE: &str = "outline";
/// 无数据也必须返回零值的 surface 桶（大屏固定展示三块）
const REQUIRED_SURFACES: [&str; 3] = [SURFACE_MARKDOWN, SURFACE_MINDMAP, SURFACE_OUTLINE];

/// 合法事件类型（与前端 `emit(kind)` 一一对应）
pub const KIND_SHOWN: &str = "suggestion_shown";
pub const KIND_ACCEPTED: &str = "suggestion_accepted";
pub const KIND_REJECTED: &str = "suggestion_rejected";
pub const KIND_EXPIRED: &str = "suggestion_expired";
pub const KIND_ERROR: &str = "suggestion_error";

/// 待入库的单条交互事件（服务层独立 DTO，避免反向依赖 commands 层）。
#[derive(Debug, Clone, Default)]
pub struct InlineSuggestEvent {
    pub kind: String,
    pub date: String, // YYYY-MM-DD（本地日期，由前端按本地日历计算）
    /// 埋点来源：markdown | mindmap | outline（空/非法由存储层归一为 markdown）
    pub surface: String,
    /// 补全模式：node_text | child_nodes（Markdown 内联建议为空）
    pub mode: Option<String>,
    pub latency_ms: Option<u64>,
    pub text_length: Option<u32>,
    pub accepted_length: Option<u32>,
    /// `suggestion_accepted` 专用：full / partial
    pub full_or_partial: Option<String>,
    pub reason: Option<String>,
    pub error_category: Option<String>,
}

/// 单日聚合点（camelCase 直出前端图表）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineSuggestDailyPoint {
    pub date: String,
    pub shown: i64,
    pub accepted_full: i64,
    pub accepted_partial: i64,
    pub rejected: i64,
    pub expired: i64,
    pub errors: i64,
}

/// 单个 surface 的聚合统计（大屏「节点补全」卡片数据源）。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineSuggestSurfaceStats {
    pub total_shown: i64,
    pub accepted_full: i64,
    pub accepted_partial: i64,
    pub rejected: i64,
    pub expired: i64,
    pub errors: i64,
    /// 接受率 =（完整接受 + 部分接受）/ 展示数；无展示时为 0
    pub accept_rate: f64,
    pub p50_latency_ms: u64,
    pub p90_latency_ms: u64,
    /// 该 surface 最近 60 天按日聚合（按日期升序）
    pub daily: Vec<InlineSuggestDailyPoint>,
}

/// 知识库大屏用的聚合快照。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineSuggestStats {
    pub total_shown: i64,
    pub accepted_full: i64,
    pub accepted_partial: i64,
    pub rejected: i64,
    pub expired: i64,
    pub errors: i64,
    /// 接受率 =（完整接受 + 部分接受）/ 展示数；无展示时为 0
    pub accept_rate: f64,
    pub p50_latency_ms: u64,
    pub p90_latency_ms: u64,
    pub avg_latency_ms: u64,
    /// 最近 60 天按日聚合（仅 markdown；按日期升序，保持旧字段语义）
    pub daily: Vec<InlineSuggestDailyPoint>,
    /// 按 surface 分桶（键至少包含 markdown/mindmap/outline；无数据也返回零值）
    pub by_surface: HashMap<String, InlineSuggestSurfaceStats>,
    pub last_event_at: Option<i64>,
}

pub struct InlineSuggestStore {
    pool: DbPool,
}

impl InlineSuggestStore {
    pub fn new(db_dir_path: &str) -> Result<Self, String> {
        let db_path = std::path::PathBuf::from(db_dir_path).join("mdgo.db");
        let pool = DbPool::open(db_path)?;
        pool.with_write(Self::init_tables)?;
        Ok(Self { pool })
    }

    fn init_tables(conn: &mut Connection) -> Result<(), String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS inline_suggest_events (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                ts              INTEGER NOT NULL,
                day             TEXT NOT NULL,
                kind            TEXT NOT NULL,
                surface         TEXT NOT NULL DEFAULT 'markdown',
                mode            TEXT,
                latency_ms      INTEGER,
                text_length     INTEGER,
                accepted_length INTEGER,
                full_or_partial TEXT,
                reason          TEXT,
                error_category  TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_inline_suggest_events_ts ON inline_suggest_events(ts);
            CREATE INDEX IF NOT EXISTS idx_inline_suggest_events_day ON inline_suggest_events(day);",
        )
        .map_err(|e| format!("初始化内联建议统计表失败: {}", e))?;
        // 旧库（无 surface/mode 列）幂等迁移：必须先补列，索引才能建立
        Self::migrate_surface_columns(conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_inline_suggest_events_surface
                 ON inline_suggest_events(surface, day);",
        )
        .map_err(|e| format!("初始化内联建议 surface 索引失败: {}", e))
    }

    /// 幂等迁移：`PRAGMA table_info` 检查列，缺则 `ALTER TABLE ... ADD COLUMN`。
    ///
    /// 旧数据自动获得 `surface = 'markdown'`，因此旧库的顶层统计与迁移前完全一致。
    fn migrate_surface_columns(conn: &mut Connection) -> Result<(), String> {
        let columns: Vec<String> = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(inline_suggest_events)")
                .map_err(|e| format!("读取内联建议表结构失败: {}", e))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("读取内联建议表字段失败: {}", e))?;
            let mut columns = Vec::new();
            for r in rows {
                columns.push(r.map_err(|e| format!("读取内联建议表字段失败: {}", e))?);
            }
            columns
        };
        if !columns.iter().any(|c| c == "surface") {
            conn.execute_batch(
                "ALTER TABLE inline_suggest_events
                     ADD COLUMN surface TEXT NOT NULL DEFAULT 'markdown'",
            )
            .map_err(|e| format!("迁移内联建议 surface 列失败: {}", e))?;
        }
        if !columns.iter().any(|c| c == "mode") {
            conn.execute_batch("ALTER TABLE inline_suggest_events ADD COLUMN mode TEXT")
                .map_err(|e| format!("迁移内联建议 mode 列失败: {}", e))?;
        }
        Ok(())
    }

    /// 批量写入（越界/非法事件跳过，不让单条脏数据整批失败）。
    pub fn record(&self, events: &[InlineSuggestEvent]) -> Result<u32, String> {
        if events.is_empty() {
            return Ok(0);
        }
        let events = if events.len() > MAX_EVENTS_PER_BATCH {
            &events[..MAX_EVENTS_PER_BATCH]
        } else {
            events
        };
        let now = unix_millis_now() as i64;
        let mut applied = 0u32;
        self.pool.with_write_txn(|conn| {
            for ev in events {
                let kind = ev.kind.trim();
                if !is_known_kind(kind) {
                    continue;
                }
                let day = ev.date.trim();
                if !is_valid_date(day) {
                    continue; // 日期缺失/非法：跳过（与 usage_store 同策略）
                }
                let full_or_partial = ev
                    .full_or_partial
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| *v == "full" || *v == "partial");
                // surface：空/非法值归一为 markdown（旧数据语义）；mode 空存 NULL
                let surface = normalize_surface(&ev.surface);
                let mode = ev
                    .mode
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(|m| truncate_chars(m, 32));
                conn.execute(
                    "INSERT INTO inline_suggest_events
                        (ts, day, kind, surface, mode, latency_ms, text_length, accepted_length, full_or_partial, reason, error_category)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        now,
                        day,
                        kind,
                        surface,
                        mode,
                        cap_i64(ev.latency_ms, 3_600_000),
                        cap_i64(ev.text_length.map(u64::from), 10_000_000),
                        cap_i64(ev.accepted_length.map(u64::from), 10_000_000),
                        full_or_partial,
                        ev.reason.as_deref().map(|s| truncate_chars(s, 64)),
                        ev.error_category.as_deref().map(|s| truncate_chars(s, 64)),
                    ],
                )
                .map_err(|e| format!("写入内联建议统计失败: {}", e))?;
                applied += 1;
            }
            // 保守保留：1 年 / 最多 10 万条；原始埋点只用于统计，不参与业务回放。
            let cutoff = now - 365 * 86_400 * 1000;
            let _ = conn.execute(
                "DELETE FROM inline_suggest_events WHERE ts < ?1",
                params![cutoff],
            );
            let _ = conn.execute(
                "DELETE FROM inline_suggest_events WHERE id NOT IN (
                    SELECT id FROM inline_suggest_events ORDER BY ts DESC LIMIT 100000
                 )",
                [],
            );
            Ok(())
        })?;
        Ok(applied)
    }

    /// 聚合查询（知识库大屏面板数据源）。
    ///
    /// **向后兼容**：顶层 `total_shown/accepted_*/rejected/expired/errors/daily/时延`
    /// 一律只统计 `surface = 'markdown'`（旧库迁移后旧数据默认 markdown，数值与旧版一致）；
    /// 节点补全的 mindmap/outline 数据只出现在 `by_surface` 中。
    pub fn stats(&self) -> Result<InlineSuggestStats, String> {
        self.pool.with_read(|conn| {
            // ── 顶层：仅 markdown（旧语义）──
            let totals = query_surface_totals(conn, SURFACE_MARKDOWN)?;
            // 一次 GROUP BY surface, day 取全部 surface 的日序列，再各自截最近 60 天
            let daily_by_surface = query_all_surface_daily(conn)?;
            let daily = daily_by_surface
                .get(SURFACE_MARKDOWN)
                .cloned()
                .unwrap_or_default();
            let mut latencies = query_surface_latencies(conn, SURFACE_MARKDOWN)?;
            latencies.sort_unstable();
            let last_event_at: Option<i64> = conn
                .query_row(
                    "SELECT MAX(ts) FROM inline_suggest_events WHERE surface = ?1",
                    params![SURFACE_MARKDOWN],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .unwrap_or(None);

            // ── by_surface：GROUP BY surface 的总量 + 每 surface 的日序列/时延 ──
            let mut surface_totals = query_all_surface_totals(conn)?;
            // 无数据也返回三个固定键的零值（大屏固定展示三块）
            for surface in REQUIRED_SURFACES {
                surface_totals.entry(surface.to_string()).or_default();
            }
            let mut by_surface: HashMap<String, InlineSuggestSurfaceStats> = HashMap::new();
            for (surface, surface_total) in surface_totals {
                let surface_daily = daily_by_surface.get(&surface).cloned().unwrap_or_default();
                let mut surface_latencies = query_surface_latencies(conn, &surface)?;
                surface_latencies.sort_unstable();
                by_surface.insert(
                    surface,
                    InlineSuggestSurfaceStats {
                        total_shown: surface_total.total_shown,
                        accepted_full: surface_total.accepted_full,
                        accepted_partial: surface_total.accepted_partial,
                        rejected: surface_total.rejected,
                        expired: surface_total.expired,
                        errors: surface_total.errors,
                        accept_rate: accept_rate(
                            surface_total.total_shown,
                            surface_total.accepted_full,
                            surface_total.accepted_partial,
                        ),
                        p50_latency_ms: percentile(&surface_latencies, 50),
                        p90_latency_ms: percentile(&surface_latencies, 90),
                        daily: surface_daily,
                    },
                );
            }

            Ok(InlineSuggestStats {
                total_shown: totals.total_shown,
                accepted_full: totals.accepted_full,
                accepted_partial: totals.accepted_partial,
                rejected: totals.rejected,
                expired: totals.expired,
                errors: totals.errors,
                accept_rate: accept_rate(
                    totals.total_shown,
                    totals.accepted_full,
                    totals.accepted_partial,
                ),
                p50_latency_ms: percentile(&latencies, 50),
                p90_latency_ms: percentile(&latencies, 90),
                avg_latency_ms: if latencies.is_empty() {
                    0
                } else {
                    (latencies.iter().sum::<i64>() as f64 / latencies.len() as f64).round() as u64
                },
                daily,
                by_surface,
                last_event_at,
            })
        })
    }
}

/// 单 surface 的原始计数（内部聚合载体）。
#[derive(Debug, Clone, Copy, Default)]
struct SurfaceTotals {
    total_shown: i64,
    accepted_full: i64,
    accepted_partial: i64,
    rejected: i64,
    expired: i64,
    errors: i64,
}

/// 单 surface 总量聚合（`WHERE surface = ?`，SQL 走 surface 索引）。
fn query_surface_totals(conn: &Connection, surface: &str) -> Result<SurfaceTotals, String> {
    conn.query_row(
        "SELECT
            COALESCE(SUM(kind = ?1), 0),
            COALESCE(SUM(kind = ?2 AND full_or_partial = 'full'), 0),
            COALESCE(SUM(kind = ?2 AND full_or_partial = 'partial'), 0),
            COALESCE(SUM(kind = ?3), 0),
            COALESCE(SUM(kind = ?4), 0),
            COALESCE(SUM(kind = ?5), 0)
         FROM inline_suggest_events
         WHERE surface = ?6",
        params![KIND_SHOWN, KIND_ACCEPTED, KIND_REJECTED, KIND_EXPIRED, KIND_ERROR, surface],
        |row| {
            Ok(SurfaceTotals {
                total_shown: row.get(0)?,
                accepted_full: row.get(1)?,
                accepted_partial: row.get(2)?,
                rejected: row.get(3)?,
                expired: row.get(4)?,
                errors: row.get(5)?,
            })
        },
    )
    .map_err(|e| format!("聚合内联建议统计失败: {}", e))
}

/// 全 surface 总量聚合（`GROUP BY surface`）。
fn query_all_surface_totals(
    conn: &Connection,
) -> Result<HashMap<String, SurfaceTotals>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT
                surface,
                COALESCE(SUM(kind = ?1), 0),
                COALESCE(SUM(kind = ?2 AND full_or_partial = 'full'), 0),
                COALESCE(SUM(kind = ?2 AND full_or_partial = 'partial'), 0),
                COALESCE(SUM(kind = ?3), 0),
                COALESCE(SUM(kind = ?4), 0),
                COALESCE(SUM(kind = ?5), 0)
             FROM inline_suggest_events
             GROUP BY surface",
        )
        .map_err(|e| format!("准备 surface 聚合查询失败: {}", e))?;
    let rows = stmt
        .query_map(
            params![KIND_SHOWN, KIND_ACCEPTED, KIND_REJECTED, KIND_EXPIRED, KIND_ERROR],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    SurfaceTotals {
                        total_shown: row.get(1)?,
                        accepted_full: row.get(2)?,
                        accepted_partial: row.get(3)?,
                        rejected: row.get(4)?,
                        expired: row.get(5)?,
                        errors: row.get(6)?,
                    },
                ))
            },
        )
        .map_err(|e| format!("查询 surface 聚合失败: {}", e))?;
    let mut out = HashMap::new();
    for r in rows {
        let (surface, totals) = r.map_err(|e| format!("读取 surface 聚合失败: {}", e))?;
        out.insert(surface, totals);
    }
    Ok(out)
}

/// 全部 surface 的日序列（`GROUP BY surface, day`，各取最近 60 天后反转为升序）。
fn query_all_surface_daily(
    conn: &Connection,
) -> Result<HashMap<String, Vec<InlineSuggestDailyPoint>>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT surface, day,
                COALESCE(SUM(kind = ?1), 0),
                COALESCE(SUM(kind = ?2 AND full_or_partial = 'full'), 0),
                COALESCE(SUM(kind = ?2 AND full_or_partial = 'partial'), 0),
                COALESCE(SUM(kind = ?3), 0),
                COALESCE(SUM(kind = ?4), 0),
                COALESCE(SUM(kind = ?5), 0)
             FROM inline_suggest_events
             GROUP BY surface, day
             ORDER BY surface ASC, day DESC",
        )
        .map_err(|e| format!("准备日统计查询失败: {}", e))?;
    let rows = stmt
        .query_map(
            params![KIND_SHOWN, KIND_ACCEPTED, KIND_REJECTED, KIND_EXPIRED, KIND_ERROR],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    InlineSuggestDailyPoint {
                        date: row.get(1)?,
                        shown: row.get(2)?,
                        accepted_full: row.get(3)?,
                        accepted_partial: row.get(4)?,
                        rejected: row.get(5)?,
                        expired: row.get(6)?,
                        errors: row.get(7)?,
                    },
                ))
            },
        )
        .map_err(|e| format!("查询日统计失败: {}", e))?;
    let mut by_surface: HashMap<String, Vec<InlineSuggestDailyPoint>> = HashMap::new();
    for r in rows {
        let (surface, point) = r.map_err(|e| format!("读取日统计失败: {}", e))?;
        by_surface.entry(surface).or_default().push(point);
    }
    // 每个 surface 只保留最近 60 天（查询按 day DESC），再反转为升序
    for daily in by_surface.values_mut() {
        daily.truncate(DAILY_LIMIT as usize);
        daily.reverse();
    }
    Ok(by_surface)
}

/// 单 surface 的展示时延样本（仅 suggestion_shown，最近 5000 条）。
fn query_surface_latencies(conn: &Connection, surface: &str) -> Result<Vec<i64>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT latency_ms FROM inline_suggest_events
             WHERE kind = ?1 AND surface = ?2 AND latency_ms IS NOT NULL
             ORDER BY ts DESC LIMIT ?3",
        )
        .map_err(|e| format!("准备时延查询失败: {}", e))?;
    let rows = stmt
        .query_map(
            params![KIND_SHOWN, surface, LATENCY_SAMPLE_LIMIT],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|e| format!("查询时延失败: {}", e))?;
    let mut latencies = Vec::new();
    for r in rows {
        latencies.push(r.map_err(|e| format!("读取时延失败: {}", e))?);
    }
    Ok(latencies)
}

/// 接受率（百分比；无展示时为 0）。
fn accept_rate(total_shown: i64, accepted_full: i64, accepted_partial: i64) -> f64 {
    if total_shown > 0 {
        ((accepted_full + accepted_partial) as f64 / total_shown as f64) * 100.0
    } else {
        0.0
    }
}

// ─── 纯函数工具 ───

fn is_known_kind(kind: &str) -> bool {
    matches!(
        kind,
        KIND_SHOWN | KIND_ACCEPTED | KIND_REJECTED | KIND_EXPIRED | KIND_ERROR
    )
}

/// surface 归一：空/非法值回退 markdown（旧数据与旧前端调用方语义）。
fn normalize_surface(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        SURFACE_MINDMAP => SURFACE_MINDMAP,
        SURFACE_OUTLINE => SURFACE_OUTLINE,
        _ => SURFACE_MARKDOWN,
    }
}

/// `YYYY-MM-DD`（只做形状校验；日期语义由前端按本地日历保证，避免时区换算）
fn is_valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn unix_millis_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn cap_i64(v: Option<u64>, max: u64) -> Option<i64> {
    v.map(|x| x.min(max) as i64)
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 最近秩百分位（样本需已升序；p ∈ 1..=100）
fn percentile(sorted: &[i64], p: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((p as usize * sorted.len()).div_ceil(100)).saturating_sub(1);
    let idx = idx.min(sorted.len() - 1);
    sorted[idx] as u64
}

// ─── 测试 ───

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, InlineSuggestStore) {
        let dir = tempfile::tempdir().expect("临时目录");
        let store = InlineSuggestStore::new(&dir.path().to_string_lossy()).expect("打开存储");
        (dir, store)
    }

    fn ev(kind: &str, date: &str) -> InlineSuggestEvent {
        InlineSuggestEvent {
            kind: kind.into(),
            date: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn records_and_aggregates_totals_and_daily() {
        let (_d, s) = store();
        let mut shown = ev(KIND_SHOWN, "2026-12-01");
        shown.latency_ms = Some(120);
        shown.text_length = Some(30);
        let mut shown2 = ev(KIND_SHOWN, "2026-12-02");
        shown2.latency_ms = Some(80);
        let mut full = ev(KIND_ACCEPTED, "2026-12-02");
        full.full_or_partial = Some("full".into());
        full.accepted_length = Some(28);
        let mut partial = ev(KIND_ACCEPTED, "2026-12-02");
        partial.full_or_partial = Some("partial".into());
        partial.accepted_length = Some(6);

        let applied = s
            .record(&[
                shown,
                shown2,
                full,
                partial,
                ev(KIND_REJECTED, "2026-12-02"),
                ev(KIND_EXPIRED, "2026-12-02"),
                ev(KIND_ERROR, "2026-12-01"),
            ])
            .expect("写入");
        assert_eq!(applied, 7);

        let st = s.stats().expect("聚合");
        assert_eq!(st.total_shown, 2);
        assert_eq!(st.accepted_full, 1);
        assert_eq!(st.accepted_partial, 1);
        assert_eq!(st.rejected, 1);
        assert_eq!(st.expired, 1);
        assert_eq!(st.errors, 1);
        // 接受率 = (1+1)/2 = 100%
        assert!((st.accept_rate - 100.0).abs() < 0.01);
        // 日序列升序，两天都在
        assert_eq!(st.daily.len(), 2);
        assert_eq!(st.daily[0].date, "2026-12-01");
        assert_eq!(st.daily[1].date, "2026-12-02");
        assert_eq!(st.daily[1].shown, 1);
        assert_eq!(st.daily[1].accepted_full, 1);
        assert!(st.last_event_at.is_some());
    }

    #[test]
    fn skips_invalid_kind_and_date() {
        let (_d, s) = store();
        let applied = s
            .record(&[
                ev("unknown_kind", "2026-12-01"),
                ev(KIND_SHOWN, "2026/12/01"),
                ev(KIND_SHOWN, "2026-12-01"),
            ])
            .expect("写入");
        assert_eq!(applied, 1);
        assert_eq!(s.stats().expect("聚合").total_shown, 1);
    }

    #[test]
    fn percentiles_and_avg() {
        let sorted = [10i64, 20, 30, 40, 50];
        assert_eq!(percentile(&sorted, 50), 30);
        assert_eq!(percentile(&sorted, 90), 50);
        assert_eq!(percentile(&[], 50), 0);
        assert_eq!(percentile(&[7], 50), 7);
    }

    #[test]
    fn latency_stats_only_use_shown_events() {
        let (_d, s) = store();
        let mut a = ev(KIND_SHOWN, "2026-12-01");
        a.latency_ms = Some(100);
        let mut b = ev(KIND_SHOWN, "2026-12-01");
        b.latency_ms = Some(300);
        // 非展示事件即使带时延也不参与统计
        let mut c = ev(KIND_ACCEPTED, "2026-12-01");
        c.latency_ms = Some(9999);
        c.full_or_partial = Some("full".into());
        s.record(&[a, b, c]).expect("写入");
        let st = s.stats().expect("聚合");
        assert_eq!(st.p50_latency_ms, 100);
        assert_eq!(st.p90_latency_ms, 300);
        assert_eq!(st.avg_latency_ms, 200);
    }

    #[test]
    fn empty_store_returns_zeroes() {
        let (_d, s) = store();
        let st = s.stats().expect("聚合");
        assert_eq!(st.total_shown, 0);
        assert_eq!(st.accept_rate, 0.0);
        assert_eq!(st.p50_latency_ms, 0);
        assert!(st.daily.is_empty());
        assert!(st.last_event_at.is_none());
        // by_surface 固定三键零值（大屏固定展示 markdown/mindmap/outline）
        for key in REQUIRED_SURFACES {
            let bucket = st.by_surface.get(key).expect("固定 surface 键");
            assert_eq!(bucket.total_shown, 0);
            assert_eq!(bucket.accept_rate, 0.0);
            assert!(bucket.daily.is_empty());
        }
    }

    /// 带 surface 的事件（surface 为空串走默认 markdown 归一）。
    fn ev_surface(kind: &str, date: &str, surface: &str) -> InlineSuggestEvent {
        let mut event = ev(kind, date);
        event.surface = surface.to_string();
        event
    }

    #[test]
    fn migration_is_idempotent_and_legacy_rows_are_markdown() {
        use rusqlite::Connection;

        let dir = tempfile::tempdir().expect("临时目录");
        let db_path = dir.path().join("mdgo.db");
        // 构造「旧版本」表结构（无 surface/mode 列）+ 一条旧数据
        {
            let conn = Connection::open(&db_path).expect("打开旧库");
            conn.execute_batch(
                "CREATE TABLE inline_suggest_events (
                    id              INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts              INTEGER NOT NULL,
                    day             TEXT NOT NULL,
                    kind            TEXT NOT NULL,
                    latency_ms      INTEGER,
                    text_length     INTEGER,
                    accepted_length INTEGER,
                    full_or_partial TEXT,
                    reason          TEXT,
                    error_category  TEXT
                );
                INSERT INTO inline_suggest_events (ts, day, kind, latency_ms)
                    VALUES (strftime('%s','now') * 1000, '2026-12-01', 'suggestion_shown', 120);",
            )
            .expect("写入旧库");
        }

        let dir_path = dir.path().to_string_lossy().to_string();
        // 重复 new：迁移必须幂等（第二次看到列已存在则跳过 ALTER）
        let store = InlineSuggestStore::new(&dir_path).expect("首次打开并迁移");
        let store2 = InlineSuggestStore::new(&dir_path).expect("重复打开不报错");

        // 迁移后新列可用，且旧数据默认 surface=markdown
        let conn = Connection::open(&db_path).expect("打开迁移后库");
        let columns: Vec<String> = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(inline_suggest_events)")
                .expect("表结构");
            let rows = stmt.query_map([], |row| row.get::<_, String>(1)).expect("字段");
            rows.map(|r| r.expect("字段值")).collect()
        };
        assert!(columns.iter().any(|c| c == "surface"));
        assert!(columns.iter().any(|c| c == "mode"));

        // 旧数据计入顶层（markdown），新数据写入后同样只进 markdown 顶层
        store2
            .record(&[ev_surface(KIND_SHOWN, "2026-12-02", "markdown")])
            .expect("写入新事件");
        let st = store.stats().expect("聚合");
        assert_eq!(st.total_shown, 2);
        assert_eq!(st.by_surface.get("markdown").expect("markdown 桶").total_shown, 2);
        assert_eq!(st.by_surface.get("mindmap").expect("mindmap 桶").total_shown, 0);
        assert_eq!(st.by_surface.get("outline").expect("outline 桶").total_shown, 0);
        // 旧事件时延参与 markdown 时延统计
        assert_eq!(st.p50_latency_ms, 120);
    }

    #[test]
    fn by_surface_aggregates_are_isolated() {
        let (_d, s) = store();
        let mut markdown_shown = ev_surface(KIND_SHOWN, "2026-12-01", "markdown");
        markdown_shown.latency_ms = Some(50);
        let mut markdown_full = ev_surface(KIND_ACCEPTED, "2026-12-01", "markdown");
        markdown_full.full_or_partial = Some("full".into());

        let mut mindmap_shown = ev_surface(KIND_SHOWN, "2026-12-02", "mindmap");
        mindmap_shown.latency_ms = Some(100);
        let mut mindmap_partial = ev_surface(KIND_ACCEPTED, "2026-12-02", "mindmap");
        mindmap_partial.full_or_partial = Some("partial".into());
        let mut mindmap_rejected = ev_surface(KIND_REJECTED, "2026-12-02", "mindmap");
        mindmap_rejected.mode = Some("child_nodes".into());
        let mindmap_error = ev_surface(KIND_ERROR, "2026-12-02", "mindmap");

        let mut outline_shown = ev_surface(KIND_SHOWN, "2026-12-03", "Outline");
        outline_shown.latency_ms = Some(300);
        let outline_expired = ev_surface(KIND_EXPIRED, "2026-12-03", "outline");

        s.record(&[
            markdown_shown,
            markdown_full,
            mindmap_shown,
            mindmap_partial,
            mindmap_rejected,
            mindmap_error,
            outline_shown,
            outline_expired,
        ])
        .expect("写入");

        let st = s.stats().expect("聚合");
        // 顶层只算 markdown
        assert_eq!(st.total_shown, 1);
        assert_eq!(st.accepted_full, 1);
        assert_eq!(st.accepted_partial, 0);
        assert_eq!(st.rejected, 0);
        assert_eq!(st.expired, 0);
        assert_eq!(st.errors, 0);
        assert_eq!(st.daily.len(), 1);
        assert_eq!(st.daily[0].date, "2026-12-01");
        assert_eq!(st.p50_latency_ms, 50);

        // markdown 桶
        let markdown = st.by_surface.get("markdown").expect("markdown 桶");
        assert_eq!(markdown.total_shown, 1);
        assert_eq!(markdown.accepted_full, 1);
        assert!((markdown.accept_rate - 100.0).abs() < 0.01);

        // mindmap 桶：case 归一、日序列、接受率、时延、errors
        let mindmap = st.by_surface.get("mindmap").expect("mindmap 桶");
        assert_eq!(mindmap.total_shown, 1);
        assert_eq!(mindmap.accepted_full, 0);
        assert_eq!(mindmap.accepted_partial, 1);
        assert_eq!(mindmap.rejected, 1);
        assert_eq!(mindmap.expired, 0);
        assert_eq!(mindmap.errors, 1);
        assert!((mindmap.accept_rate - 100.0).abs() < 0.01);
        assert_eq!(mindmap.p50_latency_ms, 100);
        assert_eq!(mindmap.p90_latency_ms, 100);
        assert_eq!(mindmap.daily.len(), 1);
        assert_eq!(mindmap.daily[0].date, "2026-12-02");
        assert_eq!(mindmap.daily[0].shown, 1);
        assert_eq!(mindmap.daily[0].accepted_partial, 1);

        // outline 桶（surface 大小写归一）
        let outline = st.by_surface.get("outline").expect("outline 桶");
        assert_eq!(outline.total_shown, 1);
        assert_eq!(outline.expired, 1);
        assert_eq!(outline.p50_latency_ms, 300);
        assert_eq!(outline.daily[0].date, "2026-12-03");

        // 不会出现大写 surface 的独立桶
        assert!(!st.by_surface.contains_key("Outline"));
    }

    #[test]
    fn invalid_surface_falls_back_to_markdown() {
        let (_d, s) = store();
        s.record(&[
            ev_surface(KIND_SHOWN, "2026-12-01", "kanban"),
            ev(KIND_SHOWN, "2026-12-01"), // 空 surface（旧调用）
        ])
        .expect("写入");
        let st = s.stats().expect("聚合");
        assert_eq!(st.total_shown, 2);
        assert_eq!(st.by_surface.get("markdown").expect("markdown 桶").total_shown, 2);
        assert!(!st.by_surface.contains_key("kanban"));
    }
}
