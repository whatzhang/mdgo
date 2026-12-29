//! 定时 Agent 任务领域模型与公共规则。
//!
//! 与 `core::schedule`（普通日程/提醒）分开：这里管的是「周期性执行一段 Agent
//! 指令」的任务定义、运行历史、通知投递与后台调度。任务的时间语义使用本地
//! Cron，调度器在应用进程存活期间独立运行，不依赖日历页面。

pub mod ops;
pub mod permission;
pub mod runner;
pub mod scheduler;
pub mod store;

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};

use crate::core::schedule::rules;

/// 记录时间统一用 UTC 毫秒。
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 将本地 naive 时间转成 UTC 毫秒（DST 歧义时沿用项目既有 `.single()` 口径）。
pub fn local_naive_to_ms(dt: chrono::NaiveDateTime) -> Option<i64> {
    Local
        .from_local_datetime(&dt)
        .single()
        .map(|d| d.timestamp_millis())
}

/// UTC 毫秒转成本地 naive 时间。
pub fn ms_to_local_naive(ms: i64) -> Option<chrono::NaiveDateTime> {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.naive_local())
}

/// 任务下一次触发时间（UTC 毫秒）。
pub fn next_run_ms(cron: &str, after_ms: i64) -> Option<i64> {
    let after = ms_to_local_naive(after_ms)?;
    let next = rules::next_cron_after(cron, after)?;
    local_naive_to_ms(next)
}

/// 在 `[after_ms, now_ms]` 之间（含端点）的 Cron 命中，最多 `limit` 条。
pub fn due_occurrences_ms(cron: &str, after_ms: i64, now_ms: i64, limit: usize) -> Vec<i64> {
    let Some(from) = ms_to_local_naive(after_ms) else {
        return Vec::new();
    };
    let Some(to) = ms_to_local_naive(now_ms) else {
        return Vec::new();
    };
    rules::cron_occurrences_between(cron, from, to, limit)
        .into_iter()
        .filter_map(local_naive_to_ms)
        .collect()
}

/// 任务在 `[after_ms, now_ms]` 内真正的最后一次命中。用于补跑选择，避免高频 Cron
/// 被区间前端的 limit 截断后误把很早的一次当作“最近一次”。
pub fn last_occurrence_ms(cron: &str, after_ms: i64, now_ms: i64) -> Option<i64> {
    let after = ms_to_local_naive(after_ms)?;
    let now = ms_to_local_naive(now_ms)?;
    rules::previous_cron_before(cron, now, after).and_then(local_naive_to_ms)
}

fn default_true() -> bool {
    true
}

/// 任务里保存的技能引用（作用域 + id）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentScheduleSkillRef {
    pub scope: String,
    pub id: String,
}

/// 任务定义（持久化视图）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentScheduleTask {
    pub id: String,
    pub dir_path: String,
    pub name: String,
    pub prompt: String,
    pub cron: String,
    #[serde(default)]
    pub skills: Vec<AgentScheduleSkillRef>,
    #[serde(default)]
    pub tools: Vec<String>,
    /// 是否允许产生副作用的操作。false = 只读；true = 在授权范围内完整权限。
    #[serde(default)]
    pub allow_writes: bool,
    #[serde(default = "default_true")]
    pub notify_in_app: bool,
    #[serde(default)]
    pub notify_email: bool,
    #[serde(default)]
    pub email_recipients: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub next_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub deleted_at: Option<i64>,
}

/// 创建任务输入（IPC / 聊天工具共用）。
#[derive(Debug, Clone, Deserialize)]
pub struct AgentScheduleTaskCreate {
    pub name: String,
    pub prompt: String,
    pub cron: String,
    #[serde(default)]
    pub skills: Vec<AgentScheduleSkillRef>,
    /// 手动勾选的工具。与 skills 同时为空 = 自动模式；任一非空 = 自定义并集。
    #[serde(default)]
    pub tools: Vec<String>,
    /// 是否允许产生副作用的操作。默认 false = 只读。
    #[serde(default)]
    pub allow_writes: bool,
    #[serde(default = "default_true")]
    pub notify_in_app: bool,
    #[serde(default)]
    pub notify_email: bool,
    #[serde(default)]
    pub email_recipients: Vec<String>,
}

/// 修改任务输入（字段全部可选，未传保留原值）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentScheduleTaskPatch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub cron: Option<String>,
    pub skills: Option<Vec<AgentScheduleSkillRef>>,
    pub tools: Option<Vec<String>>,
    pub allow_writes: Option<bool>,
    pub notify_in_app: Option<bool>,
    pub notify_email: Option<bool>,
    pub email_recipients: Option<Vec<String>>,
}

/// 一次运行记录（持久化视图）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentScheduleRun {
    pub id: String,
    pub task_id: String,
    pub dir_path: String,
    pub task_title: String,
    /// 本次运行快照的选择方式：auto / custom。
    #[serde(default)]
    pub selection_mode: String,
    /// 本次运行快照是否允许写入/外发（与任务当前配置无关）。
    #[serde(default)]
    pub allow_writes: bool,
    pub scheduled_for: Option<i64>,
    pub trigger: String,
    pub status: String,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub result_summary: Option<String>,
    pub result_text: Option<String>,
    #[serde(default)]
    pub tool_trace: Vec<serde_json::Value>,
    /// 本次 headless 运行的外部操作/审批治理审计（mail_send 幂等、结果未知等）。
    #[serde(default)]
    pub governance_events: Vec<serde_json::Value>,
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
    #[serde(default)]
    pub turns_used: i64,
    #[serde(default)]
    pub tool_calls: i64,
    /// 运行时的任务/工具/通知配置快照。后端执行器使用，不向前端返回。
    #[serde(skip_serializing)]
    pub config_snapshot_json: String,
    pub created_at: i64,
}

/// 通知投递记录（应用内/邮件）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentScheduleNotification {
    pub id: String,
    pub run_id: String,
    pub channel: String,
    pub target: String,
    pub status: String,
    pub provider_message_id: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub sent_at: Option<i64>,
}

/// 后台不可用的工具：
/// - `agent_schedule`：禁止任务在运行中递归创建/修改定时任务（Q2 明确禁止）；
/// - `ask_user_question`：无人值守无法等待用户回复，调用只会悬挂。
pub const BANNED_SCHEDULED_TOOLS: &[&str] = &["agent_schedule", "ask_user_question"];

/// 基础字段校验（名称、指令、Cron、通知收件人）。
pub fn validate_task_fields(
    name: &str,
    prompt: &str,
    cron: &str,
    notify_email: bool,
    email_recipients: &[String],
) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("任务名称不能为空".into());
    }
    if prompt.trim().is_empty() {
        return Err("Agent 指令不能为空".into());
    }
    let now = Local::now().naive_local();
    if rules::next_cron_after(cron, now).is_none() {
        return Err(format!("Cron 表达式无效或没有未来触发时间: {}", cron));
    }
    if notify_email {
        let mut any = false;
        for raw in email_recipients {
            let a = raw.trim();
            if a.is_empty() {
                continue;
            }
            any = true;
            if !looks_like_email(a) {
                return Err(format!("邮件收件人格式无效: {}", a));
            }
        }
        if !any {
            return Err("勾选邮件发送时至少需要一个收件人邮箱".into());
        }
    }
    Ok(())
}

/// 轻量邮箱格式校验（阻止明显空串/无 @/空白；真实投递仍由 SMTP 校验）。
pub fn looks_like_email(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.chars().any(char::is_whitespace) {
        return false;
    }
    let mut parts = v.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && domain.contains('.')
}

/// 校验 / 规范化技能引用。
pub fn normalize_skills(
    skills: Vec<AgentScheduleSkillRef>,
) -> Result<Vec<AgentScheduleSkillRef>, String> {
    let mut out = Vec::new();
    for s in skills {
        if s.id.trim().is_empty() {
            return Err("技能 id 不能为空".into());
        }
        if !matches!(s.scope.as_str(), "system" | "global" | "project") {
            return Err(format!("技能作用域非法: {}", s.scope));
        }
        let r = AgentScheduleSkillRef {
            scope: s.scope,
            id: s.id.trim().to_string(),
        };
        if !out.contains(&r) {
            out.push(r);
        }
    }
    Ok(out)
}

/// 规范化收件人：拆分逗号/分号、去空、去重。
pub fn normalize_recipients(recipients: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in recipients {
        for part in raw.split([';', '，', ',']) {
            let v = part.trim();
            if !v.is_empty() && !out.iter().any(|x: &String| x == v) {
                out.push(v.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_run_skips_to_future_and_occurrences_cover_missed() {
        let base =
            chrono::NaiveDateTime::parse_from_str("2026-08-13T10:05", "%Y-%m-%dT%H:%M").unwrap();
        let after = local_naive_to_ms(base).unwrap();
        let next = next_run_ms("0 9 * * *", after).unwrap();
        let next_local = ms_to_local_naive(next).unwrap();
        assert_eq!(
            next_local.format("%Y-%m-%d %H:%M").to_string(),
            "2026-08-14 09:00"
        );

        let occ = due_occurrences_ms(
            "0 9 * * *",
            local_naive_to_ms(
                chrono::NaiveDateTime::parse_from_str("2026-08-12T09:00", "%Y-%m-%dT%H:%M")
                    .unwrap(),
            )
            .unwrap(),
            after,
            10,
        );
        assert_eq!(occ.len(), 2, "8/12 与 8/13 两次命中");
    }

    #[test]
    fn auto_tools_exclude_runaway_control_plane_and_email_validation() {
        let tools = permission::filter_auto_registry_tools(
            crate::core::skill::ALLOWED_TOOLS
                .iter()
                .map(|s| (*s).to_string()),
            true,
        );
        assert!(!tools.iter().any(|t| t == "agent_schedule"));
        assert!(!tools.iter().any(|t| t == "ask_user_question"));
        assert!(tools.contains(&"read".to_string()));
        assert!(looks_like_email("a@example.com"));
        assert!(!looks_like_email("a@localhost"));
        assert!(!looks_like_email("not-an-email"));
        assert!(validate_task_fields("x", "p", "0 9 * * *", true, &[]).is_err());
        assert!(validate_task_fields("x", "p", "0 9 * * *", true, &["a@b.com".into()]).is_ok());
    }

    #[test]
    fn last_occurrence_is_not_truncated_for_high_frequency_cron() {
        let start =
            chrono::NaiveDateTime::parse_from_str("2026-08-13T10:00", "%Y-%m-%dT%H:%M").unwrap();
        let now = chrono::NaiveDateTime::parse_from_str("2026-08-13T13:05:30", "%Y-%m-%dT%H:%M:%S")
            .unwrap();
        let latest = last_occurrence_ms(
            "* * * * *",
            local_naive_to_ms(start).unwrap(),
            local_naive_to_ms(now).unwrap(),
        )
        .unwrap();
        let local = ms_to_local_naive(latest).unwrap();
        assert_eq!(
            local.format("%Y-%m-%d %H:%M").to_string(),
            "2026-08-13 13:05"
        );
    }
}
