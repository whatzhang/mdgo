//! 工具调用审批门:破坏性/不可逆操作在执行前须经用户确认。
//!
//! # 设计(SOLID)
//!
//! - [`ApprovalPolicy`]:判定「是否需要审批」(单一职责,开闭——新规则 = 新实现)
//! - [`ApprovalTransport`]:向用户请求决定的通道抽象(依赖倒置,实现可替换)
//! - [`ApprovalGate`]:组合策略 + 显式会话授权 + 执行前复检(单一职责:编排)
//!
//! 新增需要审批的工具类型 = 实现 [`ApprovalPolicy`] 并注册,无需改动门本身。
//! 审批在 Agent 循环中的拦截由 `core::agent::loop_hooks::ApprovalHook` 承担
//! (对齐 DeepSeek Harness `LoopHook` 范式,替代原 rig `AgentHook`)。
//!
//! # 拒绝原因分类
//!
//! [`DenialCategory`] 让上层(Agent Hook)能按「用户拒绝 / 通道不可用 / 超时」生成
//! 不同的反馈语义,避免模型把审批失败误读为"等待用户文字输入确认"。

pub mod policy;
pub mod preview;
pub mod transport;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

/// 一次需要审批的工具调用
#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub tool: String,
    /// 模型原始参数(JSON 对象)
    pub args: Value,
    /// 给用户看的人类可读摘要(不暴露 old_string 全文等大块内容)
    pub summary: String,
    /// 建议展示给用户的详细说明(如替换规模),可为空
    pub detail: String,
}

/// 拒绝原因类别(供 Hook 生成差异化的模型反馈)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenialCategory {
    /// 用户主动拒绝
    UserRejected,
    /// 审批通道不可用(前端未监听 / 事件发送失败 / 响应通道异常)
    ChannelUnavailable,
    /// 等待用户确认超时,默认拒绝
    Timeout,
    /// 策略级拒绝(P2-19:配置规则直接禁止,不弹窗)
    PolicyDenied,
}

/// 一次审批的拒绝详情
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalDenial {
    pub category: DenialCategory,
    /// 人类可读原因(用户输入或通道错误信息)
    pub reason: String,
}

/// 用户(或通道)给出的审批结果
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalOutcome {
    Approved,
    Denied(ApprovalDenial),
}

impl ApprovalOutcome {
    pub fn is_approved(&self) -> bool {
        matches!(self, ApprovalOutcome::Approved)
    }
}

/// 审批策略:判定某次调用是否需要人类审批(单一职责)。
///
/// 返回 `None` = 放行;`Some(request)` = 需要审批。
pub trait ApprovalPolicy: Send + Sync {
    /// 判定是否需要审批(返回请求则走用户确认通道;None = 放行)
    fn evaluate(&self, tool: &str, args: &Value) -> Option<ApprovalRequest>;

    /// 强制审批（高危/外部/不可逆操作）：任何 allow 规则或自动执行都不能绕过。
    fn mandatory(&self, _tool: &str, _args: &Value) -> Option<ApprovalRequest> {
        None
    }

    /// 策略级放行(P2-19):命中直接放行并短路其余策略(如配置 allow 规则覆盖默认 ask)。
    fn allow(&self, _tool: &str, _args: &Value) -> bool {
        false
    }

    /// 策略级拒绝(P2-19):返回拒绝原因则直接禁止该工具调用(不弹窗)。
    /// 默认不拒绝;配置策略(`ConfigApprovalPolicy`)按规则覆盖。
    fn deny(&self, _tool: &str, _args: &Value) -> Option<String> {
        None
    }
}

/// 审批通道抽象:向用户展示请求并等待决定(依赖倒置)。
///
/// 生产实现走 Tauri IPC(`emit("approval:request")` + 前端 `invoke("approval_respond")`);
/// 测试实现为 mock,无需任何真实通道。超时语义由通道保证:超时视为拒绝(fail-closed)。
#[async_trait]
pub trait ApprovalTransport: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn request_approval(
        &self,
        req: &ApprovalRequest,
        timeout: Duration,
        request_id: &str,
        call_id: &str,
        session_id: &str,
        high_risk: bool,
        allow_session: bool,
    ) -> ApprovalOutcome;
}

/// 审批门:组合多个策略 + 用户显式授予的会话级工具授权。
///
/// 隐式审批缓存已移除；只有用户在确认框明确选择“本会话允许”才会产生会话级授权。
pub struct ApprovalGate {
    /// 策略集合(运行时可通过 [`Self::set_policies`] 热切换,支撑权限模式切换)
    policies: std::sync::Mutex<Vec<Box<dyn ApprovalPolicy>>>,
    transport: Box<dyn ApprovalTransport>,
    /// 默认超时
    timeout: Duration,
    /// 会话级显式授权：(session_id, tool)
    session_grants: Mutex<HashSet<(String, String)>>,
    /// 策略版本：每次模式/规则热切换递增，用于审批通过后的执行前复检
    policy_revision: AtomicU64,
    /// 任务审计出口（可选；测试环境可不注入）
    tasks: std::sync::OnceLock<std::sync::Arc<crate::core::agent::task_store::AgentTaskStore>>,
    /// 交互注册表（可选；用于执行点失效时把已批准交互标记为 Stale）
    interactions: std::sync::OnceLock<std::sync::Arc<crate::core::interaction::InteractionRegistry>>,
}

impl std::fmt::Debug for ApprovalGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalGate")
            .field(
                "policy_count",
                &self.policies.lock().map(|p| p.len()).unwrap_or(0),
            )
            .field("timeout", &self.timeout)
            .field(
                "session_grant_count",
                &self.session_grants.lock().map(|g| g.len()).unwrap_or(0),
            )
            .field("policy_revision", &self.policy_revision.load(Ordering::SeqCst))
            .finish()
    }
}

impl ApprovalGate {
    pub fn new(
        policies: Vec<Box<dyn ApprovalPolicy>>,
        transport: Box<dyn ApprovalTransport>,
        timeout: Duration,
    ) -> Self {
        Self {
            policies: std::sync::Mutex::new(policies),
            transport,
            timeout,
            session_grants: Mutex::new(HashSet::new()),
            policy_revision: AtomicU64::new(1),
            tasks: std::sync::OnceLock::new(),
            interactions: std::sync::OnceLock::new(),
        }
    }

    /// 运行时替换策略集合（权限模式切换：询问 / 只读 / 全放行）。
    pub fn set_policies(&self, policies: Vec<Box<dyn ApprovalPolicy>>) {
        if let Ok(mut guard) = self.policies.lock() {
            *guard = policies;
        }
        self.policy_revision.fetch_add(1, Ordering::SeqCst);
    }

    /// 注入任务审计出口（组装点调用一次；未注入时审计记录为空操作）。
    pub fn set_task_store(&self, tasks: std::sync::Arc<crate::core::agent::task_store::AgentTaskStore>) {
        let _ = self.tasks.set(tasks);
    }

    /// 注入交互注册表（组装点调用一次），用于把执行前失效的已批准交互标记 Stale。
    pub fn set_interaction_registry(
        &self,
        interactions: std::sync::Arc<crate::core::interaction::InteractionRegistry>,
    ) {
        let _ = self.interactions.set(interactions);
    }

    /// 记录授权失效（策略/资源在审批期间变化），供会话审计关联 request_id/call_id。
    pub fn record_invalidation(&self, request_id: &str, call_id: &str, tool: &str, reason: &str) {
        if let Some(interactions) = self.interactions.get() {
            interactions.mark_stale_by_call(request_id, call_id);
        }
        if let Some(tasks) = self.tasks.get() {
            tasks.record_governance(
                request_id,
                "interaction_invalidated",
                serde_json::json!({
                    "call_id": call_id,
                    "tool": tool,
                    "reason": reason,
                }),
            );
        }
    }

    /// 用户显式授予本会话内某工具的低风险编辑授权。
    pub fn grant_session(&self, session_id: &str, tool: &str) {
        if session_id.trim().is_empty() {
            return;
        }
        let mut grants = self.session_grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.insert((session_id.to_string(), tool.to_string()));
    }

    /// 撤销会话级授权。
    pub fn revoke_session(&self, session_id: &str, tool: &str) {
        let mut grants = self.session_grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.remove(&(session_id.to_string(), tool.to_string()));
    }

    /// 会话关闭/删除时撤销该会话的全部工具授权，避免授权残留。
    pub fn revoke_all_session(&self, session_id: &str) {
        let mut grants = self.session_grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.retain(|(sid, _)| sid != session_id);
    }

    /// 是否有会话级授权。
    pub fn has_session_grant(&self, session_id: &str, tool: &str) -> bool {
        if session_id.trim().is_empty() {
            return false;
        }
        let grants = self.session_grants.lock().unwrap_or_else(|e| e.into_inner());
        grants.contains(&(session_id.to_string(), tool.to_string()))
    }

    /// 系统主动发起强制确认（例如工具内部合并出最终敏感记忆内容）。
    ///
    /// 不信任模型传参：run_id / session_id / call_id 由运行上下文提供；
    /// 仍先执行硬性 deny 检查与审批后的版本复检；不允许本会话允许或 allow 规则绕过。
    pub async fn request_system_confirmation(
        &self,
        req: ApprovalRequest,
        request_id: &str,
        call_id: &str,
        session_id: &str,
    ) -> Result<(), ApprovalDenial> {
        let policy_revision = self.policy_revision.load(Ordering::SeqCst);
        if let Some(reason) = self.hard_deny(&req.tool, &req.args) {
            return Err(ApprovalDenial {
                category: DenialCategory::PolicyDenied,
                reason,
            });
        }
        let tool = req.tool.clone();
        let args = req.args.clone();
        self.await_approval(
            req,
            request_id,
            &tool,
            &args,
            call_id,
            session_id,
            true,
            false,
            policy_revision,
        )
        .await
    }

    /// 检查一次工具调用。`Ok(())` = 放行;`Err(denial)` = 拒绝,携带原因类别。
    pub async fn check(
        &self,
        _run_id: &str,
        session_id: &str,
        call_id: &str,
        tool: &str,
        args: &Value,
    ) -> Result<(), ApprovalDenial> {
        let policy_revision = self.policy_revision.load(Ordering::SeqCst);
        // 1. 硬限制最高优先级：deny / 只读拒绝不能被 allow 或自动执行绕过。
        if let Some(reason) = self.hard_deny(tool, args) {
            return Err(ApprovalDenial {
                category: DenialCategory::PolicyDenied,
                reason,
            });
        }

        // 2. Mandatory：邮件发送、MCP、删除等始终需要用户确认，allow 规则不能绕过。
        if let Some(req) = self.first_mandatory(tool, args) {
            return self
                .await_approval(
                    req,
                    _run_id,
                    tool,
                    args,
                    call_id,
                    session_id,
                    true,
                    false,
                    policy_revision,
                )
                .await;
        }

        // 3. 配置 allow 或用户显式授予的本会话工具授权只跳过 Conditional 审批。
        let allowed = self.first_allow(tool, args)
            || (policy::is_session_grantable(tool) && self.has_session_grant(session_id, tool));
        if allowed {
            return Ok(());
        }

        // 4. 普通 Conditional 审批。
        let Some(req) = self.first_evaluate(tool, args) else {
            return Ok(());
        };
        self.await_approval(
            req,
            _run_id,
            tool,
            args,
            call_id,
            session_id,
            false,
            policy::is_session_grantable(tool),
            policy_revision,
        )
        .await
    }

    fn hard_deny(&self, tool: &str, args: &Value) -> Option<String> {
        let guard = self.policies.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find_map(|p| p.deny(tool, args))
    }

    /// 当前权限策略版本。审批类 Hook 在批准时记录此版本，执行点复核时比较；
    /// 模式切换 / 规则重载会递增版本，旧授权随之失效。
    pub fn policy_revision(&self) -> u64 {
        self.policy_revision.load(Ordering::SeqCst)
    }

    /// 执行点复核硬拒绝（read-only / deny 规则）；不重新弹窗，也不走 allow 规则。
    pub fn hard_deny_reason(&self, tool: &str, args: &Value) -> Option<String> {
        self.hard_deny(tool, args)
    }

    fn first_mandatory(&self, tool: &str, args: &Value) -> Option<ApprovalRequest> {
        let guard = self.policies.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find_map(|p| p.mandatory(tool, args))
    }

    fn first_allow(&self, tool: &str, args: &Value) -> bool {
        let guard = self.policies.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().any(|p| p.allow(tool, args))
    }

    fn first_evaluate(&self, tool: &str, args: &Value) -> Option<ApprovalRequest> {
        let guard = self.policies.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find_map(|p| p.evaluate(tool, args))
    }

    #[allow(clippy::too_many_arguments)]
    async fn await_approval(
        &self,
        mut req: ApprovalRequest,
        request_id: &str,
        tool: &str,
        args: &Value,
        call_id: &str,
        session_id: &str,
        high_risk: bool,
        allow_session: bool,
        policy_revision_at_request: u64,
    ) -> Result<(), ApprovalDenial> {
        // 外部邮件：任务内已有未决外发（unknown/running）时，必须在本次审批中
        // 明确告知用户，本次“批准”即作为 D-09 要求的用户显式确认；
        // 未弹审批的无人值守路径不会获得这个确认，MailSendTool 会继续拒绝。
        if tool == "mail_send" {
            if let Some(tasks) = self.tasks.get() {
                if let Some(prior) = tasks.governance_events(request_id).iter().rev().find(|ev| {
                    ev.kind == "external_operation"
                        && ev.payload.get("tool").and_then(|v| v.as_str()) == Some("mail_send")
                        && matches!(
                            ev.payload
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                            "unknown" | "running"
                        )
                }) {
                    let message_id = prior
                        .payload
                        .get("message_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?");
                    req.detail = format!(
                        "{} 注意：本任务此前已有结果未知或未完成的邮件外发（可能已送达，Message-ID: {}）。本次审批通过即表示你已核实并明确确认允许继续外发。",
                        req.detail, message_id
                    );
                }
            }
        }
        let outcome = self
            .transport
            .request_approval(
                &req,
                self.timeout,
                request_id,
                call_id,
                session_id,
                high_risk,
                allow_session,
            )
            .await;
        match outcome {
            ApprovalOutcome::Approved => {
                // 审批等待期间切换了权限模式 / 重载了规则：授权失效，必须重新确认。
                if self.policy_revision.load(Ordering::SeqCst) != policy_revision_at_request {
                    self.record_invalidation(request_id, call_id, tool, "policy_changed");
                    return Err(ApprovalDenial {
                        category: DenialCategory::PolicyDenied,
                        reason: "审批等待期间权限策略已变更，本次授权失效，请重新发起操作".to_string(),
                    });
                }
                // 等待期间策略可能发生变化；执行前重新确认硬拒绝。
                if let Some(reason) = self.hard_deny(tool, args) {
                    self.record_invalidation(request_id, call_id, tool, "policy_changed");
                    return Err(ApprovalDenial {
                        category: DenialCategory::PolicyDenied,
                        reason,
                    });
                }
                Ok(())
            }
            ApprovalOutcome::Denied(denial) => Err(denial),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct AlwaysAskPolicy;

    impl ApprovalPolicy for AlwaysAskPolicy {
        fn evaluate(&self, tool: &str, _args: &Value) -> Option<ApprovalRequest> {
            Some(ApprovalRequest {
                tool: tool.to_string(),
                args: Value::Null,
                summary: format!("需要确认 {tool}"),
                detail: String::new(),
            })
        }
    }

    struct MockTransport {
        /// 共享计数:clone 到 gate 后仍指向同一原子,断言才可信
        calls: Arc<AtomicUsize>,
        outcome: ApprovalOutcome,
    }

    impl Clone for MockTransport {
        fn clone(&self) -> Self {
            Self {
                calls: self.calls.clone(),
                outcome: self.outcome.clone(),
            }
        }
    }

    #[async_trait]
    impl ApprovalTransport for MockTransport {
        async fn request_approval(
            &self,
            _req: &ApprovalRequest,
            _timeout: Duration,
            _request_id: &str,
            _call_id: &str,
            _session_id: &str,
            _high_risk: bool,
            _allow_session: bool,
        ) -> ApprovalOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcome.clone()
        }
    }

    fn args(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn user_denial(reason: &str) -> ApprovalOutcome {
        ApprovalOutcome::Denied(ApprovalDenial {
            category: DenialCategory::UserRejected,
            reason: reason.to_string(),
        })
    }

    #[tokio::test]
    async fn gate_denies_when_transport_denies() {
        let t = MockTransport {
            calls: Arc::new(AtomicUsize::new(0)),
            outcome: user_denial("用户拒绝"),
        };
        let gate = ApprovalGate::new(
            vec![Box::new(AlwaysAskPolicy)],
            Box::new(t),
            Duration::from_secs(5),
        );
        let denial = gate
            .check("run1", "s1", "call1", "delete", &args(r#"{"rel_path":"a.md"}"#))
            .await
            .unwrap_err();
        assert_eq!(denial.category, DenialCategory::UserRejected);
        assert!(denial.reason.contains("用户拒绝"));
    }

    #[tokio::test]
    async fn gate_allows_when_transport_approves() {
        let t = MockTransport {
            calls: Arc::new(AtomicUsize::new(0)),
            outcome: ApprovalOutcome::Approved,
        };
        let gate = ApprovalGate::new(
            vec![Box::new(AlwaysAskPolicy)],
            Box::new(t),
            Duration::from_secs(5),
        );
        assert!(
            gate.check("run1", "s1", "call1", "edit", &args(r#"{"rel_path":"a.md"}"#))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn gate_does_not_implicitly_cache_and_honours_explicit_session_grant() {
        let t = MockTransport {
            calls: Arc::new(AtomicUsize::new(0)),
            outcome: ApprovalOutcome::Approved,
        };
        let gate = ApprovalGate::new(
            vec![Box::new(AlwaysAskPolicy)],
            Box::new(t.clone()),
            Duration::from_secs(5),
        );
        let a = args(r#"{"rel_path":"a.md","old_string":"x","new_string":"y"}"#);
        assert!(gate.check("run1", "s1", "c1", "edit", &a).await.is_ok());
        let b = args(r#"{"new_string":"y","old_string":"x","rel_path":"a.md"}"#);
        assert!(gate.check("run1", "s1", "c2", "edit", &b).await.is_ok());
        // 取消隐式缓存：未显式授予时，同参数再次调用仍会询问。
        assert_eq!(t.calls.load(Ordering::SeqCst), 2);
        gate.grant_session("s1", "edit");
        assert!(gate.check("run1", "s1", "c3", "edit", &a).await.is_ok());
        assert_eq!(t.calls.load(Ordering::SeqCst), 2, "本会话允许应跳过后续普通 edit 审批");
        gate.revoke_session("s1", "edit");
        assert!(gate.check("run1", "s1", "c4", "edit", &a).await.is_ok());
        assert_eq!(t.calls.load(Ordering::SeqCst), 3, "撤销后应重新询问");
    }

    #[tokio::test]
    async fn gate_skips_untracked_tools_when_no_policy_hits() {
        let gate = ApprovalGate::new(
            Vec::new(),
            Box::new(MockTransport {
                calls: Arc::new(AtomicUsize::new(0)),
                outcome: ApprovalOutcome::Approved,
            }),
            Duration::from_secs(5),
        );
        assert!(
            gate.check("run1", "s1", "c1", "read", &args(r#"{"rel_path":"a.md"}"#))
                .await
                .is_ok()
        );
    }

    struct AllowEverything;
    impl ApprovalPolicy for AllowEverything {
        fn evaluate(&self, _tool: &str, _args: &Value) -> Option<ApprovalRequest> {
            None
        }
        fn allow(&self, _tool: &str, _args: &Value) -> bool {
            true
        }
    }

    struct DenyEverything;
    impl ApprovalPolicy for DenyEverything {
        fn evaluate(&self, _tool: &str, _args: &Value) -> Option<ApprovalRequest> {
            None
        }
        fn deny(&self, _tool: &str, _args: &Value) -> Option<String> {
            Some("硬性禁止".to_string())
        }
    }

    struct MandatoryEdit;
    impl ApprovalPolicy for MandatoryEdit {
        fn evaluate(&self, _tool: &str, _args: &Value) -> Option<ApprovalRequest> {
            None
        }
        fn mandatory(&self, tool: &str, _args: &Value) -> Option<ApprovalRequest> {
            Some(ApprovalRequest {
                tool: tool.to_string(),
                args: Value::Null,
                summary: "强制确认".into(),
                detail: String::new(),
            })
        }
    }

    #[tokio::test]
    async fn hard_deny_beats_allow_and_mandatory_beats_allow() {
        // deny 优先于 allow：自动执行也不能绕过硬性拒绝
        let deny_gate = ApprovalGate::new(
            vec![Box::new(AllowEverything), Box::new(DenyEverything)],
            Box::new(MockTransport {
                calls: Arc::new(AtomicUsize::new(0)),
                outcome: ApprovalOutcome::Approved,
            }),
            Duration::from_secs(5),
        );
        let denial = deny_gate
            .check("run1", "s1", "c1", "edit", &args(r#"{"rel_path":"a.md"}"#))
            .await
            .unwrap_err();
        assert_eq!(denial.category, DenialCategory::PolicyDenied);

        // mandatory 优先于 allow：allow-all 模式仍必须走用户确认
        let t = MockTransport {
            calls: Arc::new(AtomicUsize::new(0)),
            outcome: ApprovalOutcome::Approved,
        };
        let mandatory_gate = ApprovalGate::new(
            vec![Box::new(AllowEverything), Box::new(MandatoryEdit)],
            Box::new(t.clone()),
            Duration::from_secs(5),
        );
        assert!(mandatory_gate
            .check("run1", "s1", "c1", "edit", &args(r#"{"rel_path":"a.md"}"#))
            .await
            .is_ok());
        assert_eq!(t.calls.load(Ordering::SeqCst), 1, "mandatory 必须询问一次，不能被 allow 短路");
    }

    struct SlowApprovedTransport;
    #[async_trait]
    impl ApprovalTransport for SlowApprovedTransport {
        async fn request_approval(
            &self,
            _req: &ApprovalRequest,
            _timeout: Duration,
            _request_id: &str,
            _call_id: &str,
            _session_id: &str,
            _high_risk: bool,
            _allow_session: bool,
        ) -> ApprovalOutcome {
            tokio::time::sleep(Duration::from_millis(30)).await;
            ApprovalOutcome::Approved
        }
    }

    #[tokio::test]
    async fn approved_call_is_invalidated_when_policy_changes_while_waiting() {
        let gate = Arc::new(ApprovalGate::new(
            vec![Box::new(AlwaysAskPolicy)],
            Box::new(SlowApprovedTransport),
            Duration::from_secs(5),
        ));
        let waiting = {
            let gate = gate.clone();
            tokio::spawn(async move {
                gate.check("run1", "s1", "c1", "edit", &args(r#"{"rel_path":"a.md"}"#))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        gate.policy_revision.fetch_add(1, Ordering::SeqCst);
        let denial = waiting.await.unwrap().unwrap_err();
        assert_eq!(denial.category, DenialCategory::PolicyDenied);
        assert!(denial.reason.contains("策略已变更"), "reason: {}", denial.reason);
    }
}
