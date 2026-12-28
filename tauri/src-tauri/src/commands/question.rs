//! 用户澄清提问（ask_user_question 工具）回传命令。
//!
//! 协议与审批/规划确认同构：工具侧把 oneshot sender 注册进
//! `AppState.user_question_pending` 并 emit `question:request` 事件；
//! 前端在同一模态框收集整组答案后经 `invoke("question_respond", ...)` 回传，
//! 本命令按 question_id 取回 sender 并完成（answers 缺省表示取消/未回答）。

use crate::AppState;
use crate::core::agent::loop_tools::{UserQuestionAnswerBatch, UserQuestionAnswerItem};

/// 回传用户对澄清提问的回答（`question:request` 的配套响应）。
///
/// - `question_id`:工具随 `question:request` 事件下发的请求 ID
/// - `answers`:每题一项的结构化回答；`null`/缺省表示取消或未回答
#[tauri::command]
pub async fn question_respond(
    state: tauri::State<'_, AppState>,
    question_id: String,
    answers: Option<Vec<UserQuestionAnswerItem>>,
) -> Result<(), String> {
    let audit_cancelled = answers.is_none();
    let audit_total = answers.as_ref().map(|a| a.len()).unwrap_or(0);
    let audit_skipped = answers
        .as_ref()
        .map(|a| a.iter().filter(|x| x.skipped).count())
        .unwrap_or(0);
    let reply = answers.map(|answers| UserQuestionAnswerBatch { answers });
    let interaction = state.interactions.get(&question_id);
    let sender = state
        .user_question_pending
        .lock()
        .map_err(|e| format!("提问挂起表锁异常: {}", e))?
        .remove(&question_id);
    match sender {
        Some(tx) => {
            state.interactions.resolve(&question_id);
            if let Some(ix) = interaction {
                let decision = if audit_cancelled {
                    "cancelled"
                } else if audit_total > 0 && audit_skipped == audit_total {
                    "skipped"
                } else {
                    "answered"
                };
                state.agent_tasks.record_governance(
                    &ix.request_id,
                    "interaction_decided",
                    serde_json::json!({
                        "interaction_id": question_id,
                        "kind": "question",
                        "call_id": ix.call_id,
                        "decision": decision,
                        "total": audit_total,
                        "skipped": audit_skipped,
                    }),
                );
                crate::core::interaction::refresh_waiting_on(
                    &state.interactions,
                    &state.agent_tasks,
                    &ix.request_id,
                );
            }
            tx.send(reply)
                .map_err(|_| "提问请求已被处理".to_string())
        }
        None if state.interactions.was_resolved(&question_id) => {
            Err("该提问请求已处理,请勿重复提交".to_string())
        }
        None => Err(format!("未知的提问请求: {}", question_id)),
    }
}
