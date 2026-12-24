//! Agent 执行指标 IPC：Function Tool / 子 Agent 的近 N 天汇总。
//!
//! 写入侧在 `core::agent::exec_metrics`（内存队列 + 单写线程批量事务）；
//! 读取前先触发一次有界 flush，保证刚完成的工具调用能在刷新后立即看到。

use std::time::Duration;

use crate::core::agent::exec_metrics;

#[tauri::command]
pub async fn tool_metrics_summary(
    dir_path: String,
    days: Option<u32>,
) -> Result<exec_metrics::ToolMetricsSummary, String> {
    let days = days.unwrap_or(7).clamp(1, 90);
    tokio::task::spawn_blocking(move || {
        exec_metrics::flush_blocking(Duration::from_millis(800));
        exec_metrics::tool_metrics_summary(&dir_path, days)
    })
    .await
    .map_err(|e| format!("工具指标汇总任务失败: {e}"))?
}

#[tauri::command]
pub async fn subagent_metrics_summary(
    dir_path: String,
    days: Option<u32>,
) -> Result<exec_metrics::SubagentMetricsSummary, String> {
    let days = days.unwrap_or(7).clamp(1, 90);
    tokio::task::spawn_blocking(move || {
        exec_metrics::flush_blocking(Duration::from_millis(800));
        exec_metrics::subagent_metrics_summary(&dir_path, days)
    })
    .await
    .map_err(|e| format!("子 Agent 指标汇总任务失败: {e}"))?
}
