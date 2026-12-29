//! 审批通道的具体实现(依赖倒置的「具体侧」)。
//!
//! 生产通道走 **Tauri IPC**(与 `chat-index-error` 等事件同模式),不再使用 WebSocket 桥:
//! 1. `app.emit("approval:request", payload)` → 前端 `listen("approval:request")` 弹确认框
//! 2. 前端点击后 `invoke("approval_respond", {requestId, approved, reason, allowSession})` 回传
//! 3. 本通道通过共享挂起表(oneshot)等待回传；交互等待不自动超时，异常/取消默认拒绝(fail-closed)
//! 4. 同时把待处理交互登记到 [`InteractionRegistry`]，供任务等待状态、停止清理与页面刷新恢复

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tauri::Emitter;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{
    preview, ApprovalDenial, ApprovalOutcome, ApprovalRequest, ApprovalTransport, DenialCategory,
};
use crate::core::agent::task_store::AgentTaskStore;
use crate::core::interaction::{args_digest, InteractionKind, InteractionRegistry};

/// 审批挂起条目：结果通道 + 供“本会话允许”授权使用的上下文。
pub struct PendingApproval {
    pub sender: oneshot::Sender<ApprovalOutcome>,
    pub session_id: String,
    pub request_id: String,
    pub tool: String,
    pub allow_session: bool,
}

/// 审批挂起表:request_id → 等待中的结果通道。
///
/// 由组装点(lib.rs)创建并共享给本通道与 `approval_respond` command,
/// 单一数据源,避免全局静态状态。
pub type PendingApprovals = Arc<Mutex<HashMap<String, PendingApproval>>>;

/// Tauri IPC 通道:emit 事件请前端确认,经 command 回传结果。
pub struct IpcApprovalTransport {
    app: tauri::AppHandle,
    pending: PendingApprovals,
    interactions: Arc<InteractionRegistry>,
    tasks: Arc<AgentTaskStore>,
}

impl IpcApprovalTransport {
    pub fn new(
        app: tauri::AppHandle,
        pending: PendingApprovals,
        interactions: Arc<InteractionRegistry>,
        tasks: Arc<AgentTaskStore>,
    ) -> Self {
        Self {
            app,
            pending,
            interactions,
            tasks,
        }
    }

    fn remove(&self, request_id: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(request_id);
        }
    }
}

/// RAII 清理：`request_approval` 的 future 若被父链取消而 drop
/// （审批弹窗显示期间用户点"停止"），自动移除挂起条目与待处理交互，避免残留。
struct RemovePendingOnDrop {
    pending: PendingApprovals,
    interactions: Arc<InteractionRegistry>,
    tasks: Arc<AgentTaskStore>,
    id: String,
    request_id: String,
}

impl Drop for RemovePendingOnDrop {
    fn drop(&mut self) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&self.id);
        }
        self.interactions.resolve(&self.id);
        crate::core::interaction::refresh_waiting_on(
            &self.interactions,
            &self.tasks,
            &self.request_id,
        );
    }
}

#[async_trait]
impl ApprovalTransport for IpcApprovalTransport {
    async fn request_approval(
        &self,
        req: &ApprovalRequest,
        timeout: Duration,
        request_id: &str,
        call_id: &str,
        session_id: &str,
        high_risk: bool,
        allow_session: bool,
    ) -> ApprovalOutcome {
        let approval_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel::<ApprovalOutcome>();
        {
            let mut map = match self.pending.lock() {
                Ok(m) => m,
                Err(e) => {
                    return ApprovalOutcome::Denied(ApprovalDenial {
                        category: DenialCategory::ChannelUnavailable,
                        reason: format!("审批挂起表锁异常: {}", e),
                    });
                }
            };
            map.insert(
                approval_id.clone(),
                PendingApproval {
                    sender: tx,
                    session_id: session_id.to_string(),
                    request_id: request_id.to_string(),
                    tool: req.tool.clone(),
                    allow_session,
                },
            );
        }
        let _guard = RemovePendingOnDrop {
            pending: self.pending.clone(),
            interactions: self.interactions.clone(),
            tasks: self.tasks.clone(),
            id: approval_id.clone(),
            request_id: request_id.to_string(),
        };

        // 通过 IPC 事件把审批请求推给前端
        let preview = preview::build(&req.tool, &req.args);
        let preview_hash = preview
            .as_ref()
            .map(crate::core::interaction::args_digest);
        let resource_versions = crate::core::agent::loop_hooks::resource_versions(
            &req.tool,
            &req.args,
        )
        .into_iter()
        .map(|(path, version)| crate::core::interaction::ResourceVersion { path, version })
        .collect::<Vec<_>>();
        let payload = serde_json::json!({
            "request_id": approval_id,
            "tool": req.tool,
            "summary": req.summary,
            "detail": req.detail,
            "call_id": call_id,
            "session_id": session_id,
            "task_request_id": request_id,
            "high_risk": high_risk,
            "allow_session": allow_session,
            "preview": preview,
        });
        let args_hash = args_digest(&req.args);
        self.interactions.register(
            InteractionKind::Approval,
            &approval_id,
            session_id,
            request_id,
            Some(call_id),
            Some(&req.tool),
            high_risk,
            payload.clone(),
            Some(args_hash.clone()),
            preview_hash,
            resource_versions,
        );
        self.tasks.record_governance(
            request_id,
            "interaction_requested",
            serde_json::json!({
                "interaction_id": approval_id,
                "kind": "approval",
                "call_id": call_id,
                "tool": req.tool,
                "args_hash": args_hash,
                "high_risk": high_risk,
            }),
        );
        self.tasks.set_waiting_on(request_id, Some("approval"));
        if let Err(e) = self.app.emit("approval:request", payload) {
            self.remove(&approval_id);
            self.interactions.resolve(&approval_id);
            crate::core::interaction::refresh_waiting_on(
                &self.interactions,
                &self.tasks,
                request_id,
            );
            return ApprovalOutcome::Denied(ApprovalDenial {
                category: DenialCategory::ChannelUnavailable,
                reason: format!("前端事件发送失败: {}", e),
            });
        }

        // 交互等待不自动超时；取消/断开时 future 被 drop，RAII 清理挂起表。
        let _ = timeout;
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => ApprovalOutcome::Denied(ApprovalDenial {
                category: DenialCategory::ChannelUnavailable,
                reason: "前端响应通道异常,默认拒绝".to_string(),
            }),
        };
        self.remove(&approval_id);
        self.interactions.resolve(&approval_id);
        crate::core::interaction::refresh_waiting_on(
            &self.interactions,
            &self.tasks,
            request_id,
        );
        outcome
    }
}
