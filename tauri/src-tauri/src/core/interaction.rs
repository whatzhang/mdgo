//! 轻量交互注册表：统一记录审批 / 计划评审 / 澄清提问的待处理元数据。
//!
//! 设计边界（SOLID）：
//! - 本模块只负责任务与交互的**元数据生命周期**（注册、查询、按请求取消），
//!   不直接持有结果通道；结果通道仍由审批 / 计划 / 提问各自的挂起表承载，
//!   避免把三种异构的 oneshot 结果塞进一个大枚举。
//! - 解析（resolve）仍走既有命令，保持旧 IPC 协议兼容；本注册表仅保证
//!   “一个交互只存在一次、可按 task 取消、可列出待处理供页面刷新恢复”。
//! - 不引入独立数据库或事件溯源：进程退出即清空，不重放副作用。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::core::agent::task_store::AgentTaskStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    Approval,
    PlanReview,
    Question,
}

impl InteractionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            InteractionKind::Approval => "approval",
            InteractionKind::PlanReview => "plan_review",
            InteractionKind::Question => "question",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingInteraction {
    pub id: String,
    pub kind: InteractionKind,
    pub session_id: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub high_risk: bool,
    /// 原始事件负载（前端恢复模态框所需字段）
    pub payload: Value,
    /// 参数摘要（只存哈希/摘要，不复制敏感正文）
    pub args_hash: Option<String>,
    /// 审批预览摘要（用于复检用户实际看到的内容）
    pub preview_hash: Option<String>,
    /// 审批时的目标文件版本指纹（路径 → 版本摘要），用于独立复检资源是否变化
    pub resource_versions: Vec<ResourceVersion>,
    pub status: InteractionStatus,
    pub policy_revision: u64,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResourceVersion {
    pub path: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionStatus {
    Pending,
    Resolved,
    Cancelled,
    Stale,
}

/// 已结算交互的完整元数据（有界保留，用于重复提交判断与审计复检）。
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedInteraction {
    pub id: String,
    pub kind: InteractionKind,
    pub session_id: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub status: InteractionStatus,
    /// approved / rejected / denied / revise / answered / skipped / cancelled / stale / resolved
    pub decision: String,
    pub resolved_at: u64,
    pub args_hash: Option<String>,
    pub preview_hash: Option<String>,
    pub policy_revision: u64,
    pub resource_versions: Vec<ResourceVersion>,
}

struct RegistryState {
    entries: HashMap<String, PendingInteraction>,
    order: Vec<String>,
    policy_revision: u64,
    /// 最近已结算的交互元数据（有界；用于重复提交返回“已处理”而非“未知”）
    resolved: HashMap<String, ResolvedInteraction>,
    resolved_order: VecDeque<String>,
}

pub struct InteractionRegistry {
    inner: Mutex<RegistryState>,
}

impl Default for InteractionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 轻量参数摘要（FNV-1a 64bit；仅用于关联/审计，不用于安全签名）。
pub fn args_digest(args: &Value) -> String {
    let text = serde_json::to_string(args).unwrap_or_default();
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// 稳定 128-bit FNV-1a 摘要（32 hex），用于邮件 operation_id / Message-ID 等需要
/// 低碰撞概率、跨重试复用的标识；不用于安全签名或权限判断。
pub fn stable_id_digest(text: &str) -> String {
    let mut h1: u64 = 0x6c62272e07bb0142;
    let mut h2: u64 = 0x517cc1b727220a95;
    for b in text.as_bytes() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= *b as u64;
        h2 = h2.wrapping_mul(0x9e3779b185ebca87);
    }
    format!("{h1:016x}{h2:016x}")
}

impl InteractionRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryState {
                entries: HashMap::new(),
                order: Vec::new(),
                policy_revision: 1,
                resolved: HashMap::new(),
                resolved_order: VecDeque::new(),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &self,
        kind: InteractionKind,
        id: &str,
        session_id: &str,
        request_id: &str,
        call_id: Option<&str>,
        tool_name: Option<&str>,
        high_risk: bool,
        payload: Value,
        args_hash: Option<String>,
        preview_hash: Option<String>,
        resource_versions: Vec<ResourceVersion>,
    ) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = PendingInteraction {
            id: id.to_string(),
            kind,
            session_id: session_id.to_string(),
            request_id: request_id.to_string(),
            call_id: call_id.map(str::to_string),
            tool_name: tool_name.map(str::to_string),
            high_risk,
            payload,
            args_hash,
            preview_hash,
            resource_versions,
            status: InteractionStatus::Pending,
            policy_revision: state.policy_revision,
            created_at: now_ms(),
        };
        if !state.entries.contains_key(id) {
            state.order.push(id.to_string());
        }
        state.entries.insert(id.to_string(), entry);
    }

    /// 交互已决定/已取消：只移除待处理项；重复调用幂等。
    pub fn resolve(&self, id: &str) -> bool {
        self.resolve_with(id, "resolved")
    }

    /// 结算交互并记录决定（approved/rejected/revise/answered/cancelled/stale 等）。
    pub fn resolve_with(&self, id: &str, decision: &str) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.remove(id) {
            state.order.retain(|x| x != id);
            Self::mark_resolved(&mut state, &entry, decision);
            true
        } else {
            false
        }
    }

    fn mark_resolved(state: &mut RegistryState, entry: &PendingInteraction, decision: &str) {
        const RESOLVED_CAP: usize = 256;
        let status = match decision {
            "cancelled" => InteractionStatus::Cancelled,
            "stale" => InteractionStatus::Stale,
            _ => InteractionStatus::Resolved,
        };
        let id = entry.id.clone();
        if state.resolved.contains_key(&id) {
            state.resolved_order.retain(|x| x != &id);
        } else if state.resolved.len() >= RESOLVED_CAP {
            if let Some(old) = state.resolved_order.pop_front() {
                state.resolved.remove(&old);
            }
        }
        state.resolved_order.push_back(id.clone());
        state.resolved.insert(
            id.clone(),
            ResolvedInteraction {
                id,
                kind: entry.kind,
                session_id: entry.session_id.clone(),
                request_id: entry.request_id.clone(),
                call_id: entry.call_id.clone(),
                tool_name: entry.tool_name.clone(),
                status,
                decision: decision.to_string(),
                resolved_at: now_ms(),
                args_hash: entry.args_hash.clone(),
                preview_hash: entry.preview_hash.clone(),
                policy_revision: entry.policy_revision,
                resource_versions: entry.resource_versions.clone(),
            },
        );
    }

    /// 该交互 id 是否已经结算过（用于重复提交的明确提示）。
    pub fn was_resolved(&self, id: &str) -> bool {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.resolved.contains_key(id)
    }

    /// 查询交互当前状态（待处理 / 已处理 / 已取消 / 已失效）；未知返回 None。
    pub fn status(&self, id: &str) -> Option<InteractionStatus> {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.entries.contains_key(id) {
            Some(InteractionStatus::Pending)
        } else {
            state.resolved.get(id).map(|r| r.status)
        }
    }

    /// 查询已结算交互的完整记录（含 decision / resolved_at / 摘要与资源版本）。
    pub fn resolved_record(&self, id: &str) -> Option<ResolvedInteraction> {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.resolved.get(id).cloned()
    }

    /// 已批准但执行前失效的交互标记为 Stale（保留原始决定与资源元数据）。
    pub fn mark_stale(&self, id: &str) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(record) = state.resolved.get_mut(id) {
            record.status = InteractionStatus::Stale;
            record.decision = "stale".to_string();
            true
        } else {
            false
        }
    }

    /// 按任务与工具调用定位最近一条已批准交互并标记 Stale（执行点复检失效时调用）。
    pub fn mark_stale_by_call(&self, request_id: &str, call_id: &str) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let found = state.resolved_order.iter().rev().find(|id| {
            state
                .resolved
                .get(*id)
                .map(|r| {
                    r.request_id == request_id
                        && r.call_id.as_deref() == Some(call_id)
                        && r.status == InteractionStatus::Resolved
                })
                .unwrap_or(false)
        });
        if let Some(id) = found.cloned() {
            if let Some(record) = state.resolved.get_mut(&id) {
                record.status = InteractionStatus::Stale;
                record.decision = "stale".to_string();
            }
            true
        } else {
            false
        }
    }

    /// 按任务取消全部待处理交互，返回被取消的交互 id（供上层清理各自挂起表）。
    pub fn cancel_by_request(&self, request_id: &str) -> Vec<String> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = state
            .order
            .iter()
            .filter(|id| {
                state
                    .entries
                    .get(*id)
                    .map(|e| e.request_id == request_id)
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        for id in &ids {
            if let Some(entry) = state.entries.remove(id) {
                Self::mark_resolved(&mut state, &entry, "cancelled");
            }
        }
        state.order.retain(|id| !ids.contains(id));
        ids
    }

    /// 待处理交互列表（按注册顺序，便于前端队列展示与刷新恢复）。
    pub fn list_pending(&self) -> Vec<PendingInteraction> {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .order
            .iter()
            .filter_map(|id| state.entries.get(id).cloned())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<PendingInteraction> {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.get(id).cloned()
    }

    pub fn has_pending_for_request(&self, request_id: &str) -> bool {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .values()
            .any(|e| e.request_id == request_id)
    }

    /// 权限策略版本：模式切换 / 规则重载时递增，用于授权失效判断。
    pub fn bump_policy_revision(&self) -> u64 {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.policy_revision = state.policy_revision.saturating_add(1);
        state.policy_revision
    }

    pub fn policy_revision(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .policy_revision
    }
}

/// 根据注册表中仍待处理的交互刷新任务 `waiting_on` 子状态。
/// 只有确实没有待处理项时才清空；多交互并发时显示最近注册的那一个。
pub fn refresh_waiting_on(
    interactions: &InteractionRegistry,
    tasks: &AgentTaskStore,
    request_id: &str,
) {
    let waiting = interactions
        .list_pending()
        .into_iter()
        .rev()
        .find(|e| e.request_id == request_id)
        .map(|e| e.kind.as_str().to_string());
    match waiting {
        Some(kind) => tasks.set_waiting_on(request_id, Some(kind.as_str())),
        None => tasks.clear_waiting_on(request_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn register_list_resolve_and_cancel_by_request() {
        let reg = InteractionRegistry::new();
        reg.register(
            InteractionKind::Approval,
            "a1",
            "s1",
            "r1",
            Some("c1"),
            Some("edit"),
            false,
            json!({"summary": "x"}),
            Some(args_digest(&json!({"rel_path": "a.md"}))),
            Some("preview-hash".to_string()),
            vec![ResourceVersion {
                path: "a.md".to_string(),
                version: "v1".to_string(),
            }],
        );
        reg.register(
            InteractionKind::Question,
            "q1",
            "s1",
            "r1",
            Some("c2"),
            Some("ask_user_question"),
            false,
            json!({"questions": []}),
            None,
            None,
            Vec::new(),
        );
        reg.register(
            InteractionKind::PlanReview,
            "p1",
            "s1",
            "r2",
            None,
            None,
            false,
            json!({}),
            Some(args_digest(&json!({"rel_path": "a.md"}))),
            Some("preview-hash".to_string()),
            vec![ResourceVersion {
                path: "a.md".to_string(),
                version: "v1".to_string(),
            }],
        );
        assert_eq!(reg.list_pending().len(), 3);
        // 同 id 重复注册不产生重复条目
        reg.register(
            InteractionKind::Approval,
            "a1",
            "s1",
            "r1",
            Some("c1"),
            Some("edit"),
            false,
            json!({}),
            Some(args_digest(&json!({"rel_path": "a.md"}))),
            Some("preview-hash".to_string()),
            vec![ResourceVersion {
                path: "a.md".to_string(),
                version: "v1".to_string(),
            }],
        );
        assert_eq!(reg.list_pending().len(), 3);
        let cancelled = reg.cancel_by_request("r1");
        assert_eq!(cancelled.len(), 2);
        assert!(!reg.has_pending_for_request("r1"));
        assert!(reg.has_pending_for_request("r2"));
        assert!(reg.resolve("p1"));
        assert!(!reg.resolve("p1"), "重复解析应幂等");
        assert!(reg.was_resolved("p1"));
        assert!(reg.was_resolved("a1"));
        assert!(reg.list_pending().is_empty());
        // R-21：结算后保留状态、决定、时间与审批元数据
        assert_eq!(reg.status("p1"), Some(InteractionStatus::Resolved));
        let p_rec = reg.resolved_record("p1").unwrap();
        assert_eq!(p_rec.decision, "resolved");
        assert!(p_rec.resolved_at > 0);
        assert!(reg.status("a1") == Some(InteractionStatus::Cancelled));
        let a_rec = reg.resolved_record("a1").unwrap();
        assert_eq!(a_rec.decision, "cancelled");
        assert_eq!(a_rec.preview_hash.as_deref(), Some("preview-hash"));
        assert_eq!(a_rec.resource_versions[0].path, "a.md");
        assert_eq!(a_rec.resource_versions[0].version, "v1");
        assert_eq!(reg.status("unknown"), None);
    }

    #[test]
    fn record_decision_and_stale_status() {
        let reg = InteractionRegistry::new();
        reg.register(
            InteractionKind::Approval,
            "a2",
            "s1",
            "r1",
            Some("c1"),
            Some("edit"),
            false,
            json!({}),
            None,
            None,
            Vec::new(),
        );
        assert_eq!(reg.status("a2"), Some(InteractionStatus::Pending));
        assert!(reg.resolve_with("a2", "approved"));
        let rec = reg.resolved_record("a2").unwrap();
        assert_eq!(rec.decision, "approved");
        assert_eq!(rec.status, InteractionStatus::Resolved);
        assert!(reg.mark_stale("a2"));
        let rec = reg.resolved_record("a2").unwrap();
        assert_eq!(rec.decision, "stale");
        assert_eq!(rec.status, InteractionStatus::Stale);
    }

    #[test]
    fn policy_revision_only_increases() {
        let reg = InteractionRegistry::new();
        let start = reg.policy_revision();
        assert_eq!(reg.bump_policy_revision(), start + 1);
        assert_eq!(reg.policy_revision(), start + 1);
    }
}
