//! 内联建议交互统计存储（按知识库目录：`{dir}/.mdgo/mdgo.db`）。
//!
//! 落库内容仅限**元数据**（事件类型、时延、文本长度、接受长度、原因类别），
//! 不记录文档正文 / Prefix / Suffix / 建议全文（PRD §9.3 隐私要求）。
//! 表按日聚合查询，供「知识库大屏」面板做图形化展示。

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::core::db::pool::DbPool;

/// 单批最大写入条数（防御异常调用；正常前端一次一条）
const MAX_EVENTS_PER_BATCH: usize = 50;
/// 日序列最多返回最近 60 天
const DAILY_LIMIT: i64 = 60;
/// 时延分位采样上限（避免长历史全表排序）
const LATENCY_SAMPLE_LIMIT: i64 = 5000;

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
    /// 最近 60 天按日聚合（按日期升序）
    pub daily: Vec<InlineSuggestDailyPoint>,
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
        .map_err(|e| format!("初始化内联建议统计表失败: {}", e))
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
                conn.execute(
                    "INSERT INTO inline_suggest_events
                        (ts, day, kind, latency_ms, text_length, accepted_length, full_or_partial, reason, error_category)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        now,
                        day,
                        kind,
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
            Ok(())
        })?;
        Ok(applied)
    }

    /// 聚合查询（知识库大屏面板数据源）。
    pub fn stats(&self) -> Result<InlineSuggestStats, String> {
        self.pool.with_read(|conn| {
            let (total_shown, accepted_full, accepted_partial, rejected, expired, errors): (
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
            ) = conn
                .query_row(
                    "SELECT
                        COALESCE(SUM(kind = ?1), 0),
                        COALESCE(SUM(kind = ?2 AND full_or_partial = 'full'), 0),
                        COALESCE(SUM(kind = ?2 AND full_or_partial = 'partial'), 0),
                        COALESCE(SUM(kind = ?3), 0),
                        COALESCE(SUM(kind = ?4), 0),
                        COALESCE(SUM(kind = ?5), 0)
                     FROM inline_suggest_events",
                    params![KIND_SHOWN, KIND_ACCEPTED, KIND_REJECTED, KIND_EXPIRED, KIND_ERROR],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .map_err(|e| format!("聚合内联建议统计失败: {}", e))?;

            // 日序列：倒序取最近 60 天，再反转为升序
            let mut daily = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT day,
                            COALESCE(SUM(kind = ?1), 0),
                            COALESCE(SUM(kind = ?2 AND full_or_partial = 'full'), 0),
                            COALESCE(SUM(kind = ?2 AND full_or_partial = 'partial'), 0),
                            COALESCE(SUM(kind = ?3), 0),
                            COALESCE(SUM(kind = ?4), 0),
                            COALESCE(SUM(kind = ?5), 0)
                         FROM inline_suggest_events
                         GROUP BY day
                         ORDER BY day DESC
                         LIMIT ?6",
                    )
                    .map_err(|e| format!("准备日统计查询失败: {}", e))?;
                let rows = stmt
                    .query_map(
                        params![KIND_SHOWN, KIND_ACCEPTED, KIND_REJECTED, KIND_EXPIRED, KIND_ERROR, DAILY_LIMIT],
                        |row| {
                            Ok(InlineSuggestDailyPoint {
                                date: row.get(0)?,
                                shown: row.get(1)?,
                                accepted_full: row.get(2)?,
                                accepted_partial: row.get(3)?,
                                rejected: row.get(4)?,
                                expired: row.get(5)?,
                                errors: row.get(6)?,
                            })
                        },
                    )
                    .map_err(|e| format!("查询日统计失败: {}", e))?;
                for r in rows {
                    daily.push(r.map_err(|e| format!("读取日统计失败: {}", e))?);
                }
            }
            daily.reverse();

            // 时延样本（仅展示事件），最近 5000 条
            let mut latencies: Vec<i64> = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT latency_ms FROM inline_suggest_events
                         WHERE kind = ?1 AND latency_ms IS NOT NULL
                         ORDER BY ts DESC LIMIT ?2",
                    )
                    .map_err(|e| format!("准备时延查询失败: {}", e))?;
                let rows = stmt
                    .query_map(params![KIND_SHOWN, LATENCY_SAMPLE_LIMIT], |row| row.get::<_, i64>(0))
                    .map_err(|e| format!("查询时延失败: {}", e))?;
                for r in rows {
                    latencies.push(r.map_err(|e| format!("读取时延失败: {}", e))?);
                }
            }
            latencies.sort_unstable();

            let last_event_at: Option<i64> = conn
                .query_row("SELECT MAX(ts) FROM inline_suggest_events", [], |row| {
                    row.get::<_, Option<i64>>(0)
                })
                .unwrap_or(None);

            let accept_rate = if total_shown > 0 {
                ((accepted_full + accepted_partial) as f64 / total_shown as f64) * 100.0
            } else {
                0.0
            };

            Ok(InlineSuggestStats {
                total_shown,
                accepted_full,
                accepted_partial,
                rejected,
                expired,
                errors,
                accept_rate,
                p50_latency_ms: percentile(&latencies, 50),
                p90_latency_ms: percentile(&latencies, 90),
                avg_latency_ms: if latencies.is_empty() {
                    0
                } else {
                    (latencies.iter().sum::<i64>() as f64 / latencies.len() as f64).round() as u64
                },
                daily,
                last_event_at,
            })
        })
    }
}

// ─── 纯函数工具 ───

fn is_known_kind(kind: &str) -> bool {
    matches!(
        kind,
        KIND_SHOWN | KIND_ACCEPTED | KIND_REJECTED | KIND_EXPIRED | KIND_ERROR
    )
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
    }
}
