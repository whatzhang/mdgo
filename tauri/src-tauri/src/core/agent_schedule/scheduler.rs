//! 定时 Agent 后台调度循环。
//!
//! 启动于 Tauri setup，不依赖日历 active dir / 当前页面；每 10 秒扫描到期任务，
//! 认领队列（全局并发=1），执行 headless Agent，落库后发送应用内/邮件通知。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::TimeZone;
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;

use super::runner::execute_run;
use super::store::AgentScheduleStore;
use super::{
    now_ms, AgentScheduleRun, AgentScheduleTask,
};
use crate::commands::email::email_send;
use crate::core::email::SendRequest;

const TICK_SECS: u64 = 10;
const SUMMARY_MAIL_MAX_CHARS: usize = 6000;

/// 正在执行的 run → (task_id, 取消令牌)。任务被删除时用于请求中止其运行中的 Agent。
fn running_tokens() -> &'static Mutex<HashMap<String, (String, CancellationToken)>> {
    static TOKENS: OnceLock<Mutex<HashMap<String, (String, CancellationToken)>>> = OnceLock::new();
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取消某任务当前正在执行的运行；排队中的运行由存储层直接标记取消。
/// 实际终态由执行器落库，调用方不应假装已经完成。
pub fn cancel_running_for_task(task_id: &str) -> usize {
    let map = running_tokens().lock().unwrap_or_else(|e| e.into_inner());
    let mut n = 0;
    for (_, (tid, token)) in map.iter() {
        if tid == task_id && !token.is_cancelled() {
            token.cancel();
            n += 1;
        }
    }
    n
}

fn char_truncate(value: &str, max: usize) -> String {
    let n = value.chars().count();
    if n <= max {
        return value.to_string();
    }
    let mut s: String = value.chars().take(max).collect();
    s.push('…');
    s
}

fn format_ms(ms: Option<i64>) -> String {
    ms.and_then(|v| chrono::Local.timestamp_millis_opt(v).single())
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

fn status_label(status: &str) -> &'static str {
    match status {
        "success" => "成功",
        "failed" => "失败",
        "cancelled" => "已取消",
        "interrupted" => "已中断",
        _ => "已结束",
    }
}

fn notification_body(run: &AgentScheduleRun) -> String {
    let content = run
        .result_text
        .as_deref()
        .or(run.result_summary.as_deref())
        .unwrap_or("")
        .trim();
    let mut body = format!(
        "定时 Agent 任务「{}」\n状态：{}\n计划/触发：{}\n完成时间：{}\n耗时：{} ms\n工具调用：{} 次\nToken：输入 {} / 输出 {}\n",
        run.task_title,
        status_label(&run.status),
        format_ms(run.scheduled_for.or(run.started_at)),
        format_ms(run.finished_at),
        run.duration_ms.unwrap_or(0),
        run.tool_calls,
        run.prompt_tokens,
        run.completion_tokens
    );
    if let Some(err) = run.error_message.as_deref().filter(|s| !s.trim().is_empty()) {
        body.push_str(&format!("\n错误：{}\n", char_truncate(err, 800)));
    }
    if !content.is_empty() {
        body.push_str("\n结果：\n");
        body.push_str(&char_truncate(content, SUMMARY_MAIL_MAX_CHARS));
        body.push('\n');
    }
    body
}

async fn send_email_notifications(app: &AppHandle, run: &AgentScheduleRun) {
    let Some(task) = serde_json::from_str::<AgentScheduleTask>(&run.config_snapshot_json).ok() else {
        return;
    };
    if !task.notify_email {
        return;
    }
    let state = app.state::<crate::AppState>();
    let store = app.state::<AgentScheduleStore>().inner().clone();
    let accounts = match state.email_store.accounts() {
        Ok(a) => a,
        Err(e) => {
            log::warn!("[agent_schedule] 读取邮件账号失败: {e}");
            return;
        }
    };
    let Some(account) = accounts.first() else {
        for recipient in &task.email_recipients {
            if let Some(rec) = store
                .insert_notification(&run.id, "email", recipient)
                .ok()
                .flatten()
            {
                let _ = store.finish_notification(
                    &rec.id,
                    "failed",
                    None,
                    Some("未配置邮箱账号"),
                );
            }
        }
        return;
    };
    let account_id = account.id.clone();
    let subject = format!(
        "[mdgo] 定时任务「{}」{}",
        run.task_title,
        status_label(&run.status)
    );
    let body = notification_body(run);
    for recipient in &task.email_recipients {
        let Some(rec) = store
            .insert_notification(&run.id, "email", recipient)
            .ok()
            .flatten()
        else {
            continue;
        };
        let req = SendRequest {
            account_id: account_id.clone(),
            to: recipient.clone(),
            cc: String::new(),
            subject: subject.clone(),
            body: body.clone(),
            body_html: String::new(),
            attachments: Vec::new(),
            operation_id: Some(format!("schedule-notify:{}:{}", run.id, recipient)),
        };
        match email_send(app.state(), req).await {
            Ok(outcome) => {
                let _ = store.finish_notification(
                    &rec.id,
                    "sent",
                    Some(&outcome.message_id),
                    None,
                );
            }
            Err(e) => {
                log::warn!("[agent_schedule] 邮件发送失败 run={} to={}: {e}", run.id, recipient);
                let status = if e.contains("发送结果未知") || e.to_lowercase().contains("unknown") {
                    "unknown"
                } else {
                    "failed"
                };
                let _ = store.finish_notification(&rec.id, status, None, Some(&e));
            }
        }
    }
}

async fn finish_and_notify(app: AppHandle, run: AgentScheduleRun) {
    let store = app.state::<AgentScheduleStore>().inner().clone();
    if let Err(e) = store.finish_run(&run) {
        log::error!("[agent_schedule] 写入运行结果失败 run={}: {e}", run.id);
        return;
    }
    let _ = app.emit(
        "agent_schedule:changed",
        serde_json::json!({
            "task_id": run.task_id,
            "run_id": run.id,
            "status": run.status,
        }),
    );

    let task = serde_json::from_str::<AgentScheduleTask>(&run.config_snapshot_json).ok();
    if task.as_ref().is_some_and(|t| t.notify_in_app) {
        if let Some(rec) = store
            .insert_notification(&run.id, "in_app", "in_app")
            .ok()
            .flatten()
        {
            let payload = serde_json::to_value(&run).unwrap_or_else(|_| serde_json::json!({}));
            let ok = app.emit("agent_schedule:run_finished", payload).is_ok();
            let _ = store.finish_notification(
                &rec.id,
                if ok { "sent" } else { "failed" },
                None,
                if ok { None } else { Some("通知事件发送失败") },
            );
        }
    }
    send_email_notifications(&app, &run).await;
}

/// 启动后台调度循环。
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let store = app.state::<AgentScheduleStore>().inner().clone();
        if let Err(e) = store.recover_interrupted() {
            log::warn!("[agent_schedule] 启动恢复失败: {e}");
        }
        let mut interval = tokio::time::interval(Duration::from_secs(TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now = now_ms();
            match store.collect_due_tasks(now) {
                Ok(n) if n > 0 => {
                    let _ = app.emit("agent_schedule:changed", serde_json::json!({"reason": "due"}));
                }
                Ok(_) => {}
                Err(e) => log::warn!("[agent_schedule] 调度扫描失败: {e}"),
            }
            let claimed = match store.claim_next_queued() {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("[agent_schedule] 认领排队任务失败: {e}");
                    None
                }
            };
            if let Some(run) = claimed {
                let _ = app.emit(
                    "agent_schedule:changed",
                    serde_json::json!({
                        "task_id": run.task_id,
                        "run_id": run.id,
                        "status": "running",
                    }),
                );
                let app2 = app.clone();
                let token = CancellationToken::new();
                {
                    let mut map = running_tokens().lock().unwrap_or_else(|e| e.into_inner());
                    map.insert(run.id.clone(), (run.task_id.clone(), token.clone()));
                }
                tauri::async_runtime::spawn(async move {
                    let run_id = run.id.clone();
                    let finished = execute_run(app2.clone(), run, token).await;
                    finish_and_notify(app2, finished).await;
                    let mut map = running_tokens().lock().unwrap_or_else(|e| e.into_inner());
                    map.remove(&run_id);
                });
            }
        }
    });
}
