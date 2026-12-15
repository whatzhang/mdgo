//! 定时任务的共享操作（IPC 命令与聊天工具共用同一套语义）。

use super::store::AgentScheduleStore;
use super::{AgentScheduleRun, AgentScheduleTask};

pub fn enqueue_manual(store: &AgentScheduleStore, task_id: &str) -> Result<AgentScheduleRun, String> {
    let task = store.get_task(task_id)?.ok_or_else(|| "任务不存在".to_string())?;
    if store.has_active_run(task_id)? {
        return Err("该任务已有排队或运行中的实例，请稍后再试".into());
    }
    store
        .create_queued_run(&task, None, "manual")?
        .ok_or_else(|| "创建运行记录失败".to_string())
}

pub fn retry_run(store: &AgentScheduleStore, run_id: &str) -> Result<AgentScheduleRun, String> {
    let run = store.get_run(run_id)?.ok_or_else(|| "运行记录不存在".to_string())?;
    if !matches!(run.status.as_str(), "failed" | "interrupted") {
        return Err("只允许重试失败或被中断的运行".into());
    }
    let task: AgentScheduleTask = serde_json::from_str(&run.config_snapshot_json)
        .map_err(|e| format!("运行配置快照无效: {e}"))?;
    // 任务被删除后仍可查看历史，但不再允许从历史重试已删除的任务。
    store
        .get_task(&task.id)?
        .ok_or_else(|| "任务已删除，无法重试".to_string())?;
    if store.has_active_run(&task.id)? {
        return Err("该任务已有排队或运行中的实例，请稍后再试".into());
    }
    store
        .create_queued_run(&task, None, "retry")?
        .ok_or_else(|| "创建重试记录失败".to_string())
}
