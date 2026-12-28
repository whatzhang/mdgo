//! 统一待处理交互查询与取消适配。
//!
//! 审批 / 计划 / 提问保留各自原有 respond 命令与挂起表（兼容旧协议），
//! 本模块负责跨类型的只读列表和按任务取消。

use crate::AppState;
use crate::core::interaction::PendingInteraction;

/// 列出当前进程内仍待处理的交互（页面刷新 / 重连后恢复模态框与待处理通知）。
#[tauri::command]
pub fn interaction_list_pending(state: tauri::State<'_, AppState>) -> Vec<PendingInteraction> {
    state.interactions.list_pending()
}

/// 取消某任务的全部待处理交互（供 `kb_cancel_task` 调用）。
///
/// 同时从三类挂起表移除 sender（drop 后等待方立即得到通道关闭），
/// 并清理任务 waiting_on 子状态。返回被取消的交互数量。
pub fn cancel_pending_for_request(state: &AppState, request_id: &str) -> usize {
    let entries: Vec<PendingInteraction> = state
        .interactions
        .list_pending()
        .into_iter()
        .filter(|e| e.request_id == request_id)
        .collect();
    let ids = state.interactions.cancel_by_request(request_id);
    if ids.is_empty() {
        state.agent_tasks.clear_waiting_on(request_id);
        return 0;
    }
    for id in &ids {
        if let Ok(mut map) = state.approval_pending.lock() {
            map.remove(id);
        }
        if let Ok(mut map) = state.plan_pending.lock() {
            map.remove(id);
        }
        if let Ok(mut map) = state.user_question_pending.lock() {
            map.remove(id);
        }
    }
    for entry in &entries {
        state.agent_tasks.record_governance(
            request_id,
            "interaction_cancelled",
            serde_json::json!({
                "interaction_id": entry.id,
                "kind": entry.kind.as_str(),
                "tool": entry.tool_name,
                "reason": "task_cancelled_or_stopped",
            }),
        );
    }
    state.agent_tasks.clear_waiting_on(request_id);
    ids.len()
}
