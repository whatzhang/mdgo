//! 规划确认命令：前端对 `plan:request` 的用户决定回传。
//!
//! 协议与审批通道（approval_respond）同构：后端挂起表（`AppState.plan_pending`）
//! 持有 oneshot sender，前端经 `invoke("plan_respond", ...)` 回传决定。

use crate::core::agent::planner::PlanDecision;
use crate::AppState;

/// 回传用户对任务计划的决定（`plan:request` 的配套响应）。
///
/// 从 `AppState.plan_pending` 取对应 oneshot sender 回传；未知 `plan_id`
/// （已超时/已被处理）返回错误，前端可忽略。
#[tauri::command]
pub async fn plan_respond(
    state: tauri::State<'_, AppState>,
    plan_id: String,
    approved: bool,
    reason: Option<String>,
    action: Option<String>,
    feedback: Option<String>,
) -> Result<(), String> {
    let decision = match action.as_deref() {
        Some("revise") => {
            let fb = feedback
                .or(reason)
                .unwrap_or_default()
                .trim()
                .to_string();
            if fb.is_empty() {
                return Err("修改意见不能为空".to_string());
            }
            PlanDecision::Revise(fb)
        }
        _ if approved => PlanDecision::Approved,
        _ => PlanDecision::Denied(reason.unwrap_or_else(|| "用户未批准计划".to_string())),
    };
    let audit = match &decision {
        PlanDecision::Approved => serde_json::json!({"decision": "approved"}),
        PlanDecision::Revise(fb) => {
            serde_json::json!({"decision": "revise", "feedback": fb.chars().take(200).collect::<String>()})
        }
        PlanDecision::Denied(r) => {
            serde_json::json!({"decision": "denied", "feedback": r.chars().take(200).collect::<String>()})
        }
    };
    let interaction = state.interactions.get(&plan_id);
    // 先结算注册表再取 sender；与 approval/question 统一，避免并发重复提交
    // 在移除 sender 与 resolve 之间返回“未知请求”。
    state
        .interactions
        .resolve_with(&plan_id, audit["decision"].as_str().unwrap_or("resolved"));
    let sender = state
        .plan_pending
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&plan_id);
    match sender {
        Some(tx) => {
            if let Some(ix) = interaction {
                state.agent_tasks.record_governance(
                    &ix.request_id,
                    "interaction_decided",
                    serde_json::json!({
                        "interaction_id": plan_id,
                        "kind": "plan_review",
                        "decision": audit["decision"],
                        "feedback": audit.get("feedback").and_then(|v| v.as_str()),
                    }),
                );
                crate::core::interaction::refresh_waiting_on(
                    &state.interactions,
                    &state.agent_tasks,
                    &ix.request_id,
                );
            }
            tx.send(decision)
                .map_err(|_| "规划请求已被处理".to_string())
        }
        None if state.interactions.was_resolved(&plan_id) => {
            Err("该规划请求已处理,请勿重复提交".to_string())
        }
        None => Err(format!("未知的规划请求: {}", plan_id)),
    }
}
