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
    // R-20：按注册的问题定义校验整组答案（选项范围/单选数量/未知或重复 id/空答案），
    // 校验失败不结算交互，用户可在模态框内修正后重新提交。
    if let (Some(batch), Some(ix)) = (&reply, &interaction) {
        if let Some(questions) = ix.payload.get("questions").and_then(|v| v.as_array()) {
            if !questions.is_empty() {
                crate::core::agent::loop_tools::validate_question_answers(questions, batch)?;
            }
        }
    }
    // 与 approval_respond 相同：先结算注册表，再取发送通道，消除并发重复提交
    // 在“移除 sender”与“resolve”之间被误报为未知的窗口。
    let resolved_decision = if audit_cancelled {
        "cancelled"
    } else if audit_total > 0 && audit_skipped == audit_total {
        "skipped"
    } else {
        "answered"
    };
    state
        .interactions
        .resolve_with(&question_id, resolved_decision);
    let sender = state
        .user_question_pending
        .lock()
        .map_err(|e| format!("提问挂起表锁异常: {}", e))?
        .remove(&question_id);
    match sender {
        Some(tx) => {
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
