//! 业务 Hook 的新内核实现——直接重构 rig `AgentHook` → `core/loop::LoopHook`（"直接重构，不做桥接"）。
//!
//! - [`SkillGateHook`]：工具放行裁决（BASE_TOOLS + 激活技能声明 + allow_extra）+ 重复调用熔断
//!   （对齐 rig `SkillGateHook` 语义；`active_tools` 可见性窄化属 pre_request 职责，Phase 4/5 接入）；
//! - [`ApprovalHook`]：写工具审批门（[`ApprovalGate::check`]，fail-closed + 分类反馈文案
//!   与 rig `approval::hook` 一致，消除模型文本式确认）。
//!
//! 挂载顺序（与 rig 一致）：先技能门禁、后审批——避免对"本就不该调用的工具"弹窗打扰用户。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;

use crate::core::approval::{ApprovalDenial, ApprovalGate, DenialCategory};
use crate::core::r#loop::{HookCtx, LlmMessage, LoopHook, RequestPatch, ToolDecision};
use crate::core::r#loop::{LoopError, RetryAction};
use crate::core::skill::activation::ActiveSkillState;
use crate::core::skill::SkillRegistry;

/// 技能指令 Hook（loop 版 `pre_request`）——直接重构 rig `SkillInstructionHook`：
/// - 每轮注入**已激活技能约束摘要**（P1-5，≤800 字符，防长任务/压缩后技能规范漂移；
///   正文一次性注入由请求入口负责，v3 接入后补齐）；
/// - 窄化本轮模型可见工具（`active_tools`）：BASE_TOOLS ∪ 软门禁可见 ∪ 外部工具 ∪ MCP ∪
///   已激活技能声明工具。
///
/// 预算预警（剩余轮次）由 loop 内建（`assemble_request`），不在此重复。
pub struct SkillInstructionHook {
    pub state: Arc<ActiveSkillState>,
    pub registry: Arc<SkillRegistry>,
    pub mcp_tool_names: Vec<String>,
}

impl SkillInstructionHook {
    fn skill_constraint_summary(&self) -> String {
        const MAX_SUMMARY_CHARS: usize = 800;
        const MAX_DESC_CHARS: usize = 120;
        let mut parts: Vec<String> = Vec::new();
        let mut used = 0usize;
        for a in self.state.active_only() {
            let (name, desc) = match self.registry.get(a.scope, &a.skill_id) {
                Some(skill) => {
                    let mut desc = skill.description.trim().to_string();
                    if desc.chars().count() > MAX_DESC_CHARS {
                        let mut d: String = desc.chars().take(MAX_DESC_CHARS).collect();
                        d.push('…');
                        desc = d;
                    }
                    (skill.name.clone(), desc)
                }
                None => (a.skill_id.clone(), String::new()),
            };
            let block = if desc.is_empty() {
                format!("- {}（{} v{}）：已激活（正文一次性注入，请遵循其规范）", name, a.skill_id, a.version)
            } else {
                format!("- {}（{} v{}）：{}", name, a.skill_id, a.version, desc)
            };
            let block_chars = block.chars().count();
            if used + block_chars > MAX_SUMMARY_CHARS {
                break;
            }
            parts.push(block);
            used += block_chars;
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(
                "[已激活技能（约束摘要每轮常驻；正文仅注入一次，需完整内容可用 read 读取对应技能 SKILL.md，正文已随启动加载进内存、读取不落盘）：\n{}\n]",
                parts.join("\n")
            )
        }
    }
}

#[async_trait]
impl LoopHook for SkillInstructionHook {
    fn pre_request(&self, _ctx: &HookCtx, _messages: &[LlmMessage]) -> RequestPatch {
        let mut patch = RequestPatch::default();
        // 技能约束摘要每轮注入（正文一次性注入由请求入口负责）
        let summary = self.skill_constraint_summary();
        if !summary.is_empty() {
            patch.preamble_override = Some(summary);
        }
        // 可见工具窄化：BASE_TOOLS ∪ 软门禁可见 ∪ 外部工具 ∪ MCP ∪ 已激活技能声明
        let mut visible: Vec<String> =
            crate::core::agent::BASE_TOOLS.iter().map(|s| s.to_string()).collect();
        for t in crate::core::agent::SKILL_GATED_VISIBLE_TOOLS {
            if !visible.iter().any(|v| v == t) {
                visible.push(t.to_string());
            }
        }
        for def in crate::core::agent::external_tools::load_external_tools_or_default() {
            if !visible.iter().any(|v| v == &def.name) {
                visible.push(def.name.clone());
            }
        }
        for n in &self.mcp_tool_names {
            if !visible.iter().any(|v| v == n) {
                visible.push(n.clone());
            }
        }
        if let Some(declared) = self.state.allowed_tools() {
            for t in declared {
                if !visible.iter().any(|v| v == &t) {
                    visible.push(t);
                }
            }
        }
        patch.active_tools = Some(visible);
        patch
    }
}

/// 技能工具白名单 Hook（loop 版）：兜底拦截未授权工具 + 重复调用熔断。
pub struct SkillGateHook {
    /// 始终放行的基础工具名
    pub base_tools: &'static [&'static str],
    /// 当前激活技能状态（allowed_tools 决定技能声明工具是否放行）
    pub state: Arc<ActiveSkillState>,
    /// 额外放行名（外部 HTTP 工具 / MCP 工具）
    pub allow_extra: Arc<HashSet<String>>,
}

#[async_trait]
impl LoopHook for SkillGateHook {
    async fn on_tool_call(
        &self,
        ctx: &HookCtx,
        _call_id: &str,
        name: &str,
        args: &Value,
    ) -> ToolDecision {
        // 防重复调用熔断：同一请求内「连续相同 (工具, 参数)」≥2 次后，第 3 次起跳过引导
        if let Some(warning) =
            crate::core::agent::tools::guard_duplicate_call(&ctx.request_id, name, &args.to_string())
        {
            log::warn!("[loop_guard] 熔断重复工具调用: {}", warning);
            return ToolDecision::Skip(warning);
        }
        if self.base_tools.contains(&name) || self.allow_extra.contains(name) {
            return ToolDecision::Run;
        }
        let declared = self.state.allowed_tools().unwrap_or_default();
        if declared.iter().any(|t| t == name) {
            return ToolDecision::Run;
        }
        ToolDecision::Skip(format!(
            "工具 '{}' 当前不可用（未由任何已激活技能声明）。可先声明该工具的技能，或改用其他工具。",
            name
        ))
    }
}

/// 审批门 Hook（loop 版）：破坏性写操作须经用户确认，fail-closed。
pub struct ApprovalHook {
    pub gate: Arc<ApprovalGate>,
    /// 当前 Agent 的知识库根目录（空则跳过文件版本复检；测试/非文件场景可为空）
    pub dir_path: String,
    /// 路径绑定工具（doc_edit）的真实目标文件；模型参数无法提供路径。
    bound_file: Option<String>,
    /// 子代理归属：审批/等待状态/审计归属父任务，而不是子请求的伪任务。
    ledger_request_id: Option<String>,
    /// 子代理归属的真实会话（会话级授权与交互展示使用）。
    ledger_session_id: Option<String>,
    /// 审批通过时的授权快照，供执行点复核后清理。
    auth_snapshots: Mutex<HashMap<String, AuthSnapshot>>,
}

#[derive(Debug, Clone)]
struct AuthSnapshot {
    tool: String,
    args_hash: String,
    policy_revision: u64,
    files: Vec<(String, String)>,
}

impl ApprovalHook {
    pub fn new(gate: Arc<ApprovalGate>, dir_path: impl Into<String>) -> Self {
        Self {
            gate,
            dir_path: dir_path.into(),
            bound_file: None,
            ledger_request_id: None,
            ledger_session_id: None,
            auth_snapshots: Mutex::new(HashMap::new()),
        }
    }

    /// 为路径绑定工具（如 DocAgent 的 doc_edit）注入真实目标，供审批预览、
    /// 策略摘要与执行前文件指纹复核使用。
    pub fn with_bound_file(mut self, path: Option<String>) -> Self {
        self.bound_file = path.and_then(|p| {
            let p = p.trim().to_string();
            (!p.is_empty()).then_some(p)
        });
        self
    }

    /// 为子代理指定父任务与真实会话：交互等待、会话授权与治理审计都归属父任务，
    /// 但工具事件仍使用子请求 ID，保持事件隔离。
    pub fn with_ledger(
        mut self,
        request_id: Option<String>,
        session_id: Option<String>,
    ) -> Self {
        self.ledger_request_id = request_id.filter(|s| !s.trim().is_empty());
        self.ledger_session_id = session_id.filter(|s| !s.trim().is_empty());
        self
    }

    fn auth_key(ctx: &HookCtx, call_id: &str) -> String {
        format!("{}:{}", ctx.request_id, call_id)
    }

    /// 审批/预览看到的是“授权时的有效参数”：附加可读根目录，并为 doc_edit
    /// 注入真实绑定的相对路径。执行器仍使用模型原始参数。
    fn effective_args(&self, name: &str, args: &Value) -> Value {
        let mut effective = args.clone();
        if let Some(obj) = effective.as_object_mut() {
            if !self.dir_path.trim().is_empty() {
                obj.insert(
                    "_mdgo_dir".to_string(),
                    Value::String(self.dir_path.clone()),
                );
            }
            if name == "doc_edit" {
                if let Some(bound) = &self.bound_file {
                    obj.insert("rel_path".to_string(), Value::String(bound.clone()));
                }
            }
        }
        effective
    }
}

/// 提取本次工具调用会触碰的知识库相对文件路径（仅用于审批等待期间的版本复检）。
fn touched_files(tool: &str, args: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: Option<&str>| {
        if let Some(p) = p {
            let p = p.trim();
            if !p.is_empty() && !out.iter().any(|x| x == p) {
                out.push(p.to_string());
            }
        }
    };
    let s = |k: &str| args.get(k).and_then(|v| v.as_str());
    match tool {
        "write" | "edit" | "delete" | "doc_edit" => {
            add(s("rel_path"));
            add(s("path"));
        }
        "git_checkout" => {
            if let Some(paths) = args.get("paths").and_then(|v| v.as_array()) {
                for p in paths {
                    add(p.as_str());
                }
            }
        }
        "git_commit" => add(Some(".git/index")),
        "mail_save_to_kb" => {
            let target_dir = s("target_dir").unwrap_or("").trim().trim_matches(['/', '\\']);
            let target_dir = if target_dir.is_empty() {
                "邮件沉淀"
            } else {
                target_dir
            };
            let file_name = s("file_name").unwrap_or("").trim();
            if !file_name.is_empty() {
                let name = if file_name.to_ascii_lowercase().ends_with(".md") {
                    file_name.to_string()
                } else {
                    format!("{file_name}.md")
                };
                add(Some(&format!("{target_dir}/{name}")));
            }
        }
        "replace_section" | "insert_after_heading" => add(s("path")),
        "move" | "copy" => {
            add(s("from"));
            add(s("to"));
            add(s("source"));
            add(s("target"));
        }
        "multi_edit" => {
            if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                for e in edits {
                    add(e.get("rel_path").and_then(|v| v.as_str()));
                }
            }
        }
        "apply_patch" => {
            if let Some(patch) = s("patch") {
                for line in patch.lines() {
                    if let Some(rest) = line.strip_prefix("+++ ") {
                        let p = rest.split_whitespace().next().unwrap_or("").trim_start_matches("b/");
                        if !p.is_empty() && p != "/dev/null" {
                            add(Some(p));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// 文件内容摘要（≤4MB 做内容哈希；更大文件退化到大小+修改时间），避免审批期间外部改动被忽略。
fn file_fingerprint(root: &str, rel: &str) -> String {
    if root.trim().is_empty() {
        return String::new();
    }
    let full = std::path::Path::new(root).join(rel);
    let meta = match std::fs::metadata(&full) {
        Ok(m) => m,
        Err(_) => return "missing".to_string(),
    };
    if !meta.is_file() {
        return format!("nonfile:{}", meta.len());
    }
    const HASH_LIMIT: u64 = 4 * 1024 * 1024;
    if meta.len() > HASH_LIMIT {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        return format!("large:{}:{mtime}", meta.len());
    }
    match std::fs::read(&full) {
        Ok(bytes) => {
            let mut hash: u64 = 0xcbf29ce484222325;
            for b in &bytes {
                hash ^= *b as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
            format!("{}:{hash:016x}", bytes.len())
        }
        Err(_) => "unreadable".to_string(),
    }
}

fn snapshot_files(root: &str, files: &[String]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|f| (f.clone(), file_fingerprint(root, f)))
        .collect()
}

/// 对外暴露审批时的目标文件版本快照（交互审计复检用）。
/// 与 ApprovalHook 使用同一份 touched_files/file_fingerprint 逻辑，保证口径一致。
pub(crate) fn resource_versions(tool: &str, args: &Value) -> Vec<(String, String)> {
    let root = args
        .get("_mdgo_dir")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if root.is_empty() {
        return Vec::new();
    }
    let files = touched_files(tool, args);
    snapshot_files(root, &files)
}

#[async_trait]
impl LoopHook for ApprovalHook {
    async fn on_tool_call(
        &self,
        ctx: &HookCtx,
        call_id: &str,
        name: &str,
        args: &Value,
    ) -> ToolDecision {
        // 审批前记录目标文件版本；批准后执行前复检，覆盖“审批期间文件被外部修改”。
        let effective = self.effective_args(name, args);
        let files = touched_files(name, &effective);
        let before = snapshot_files(&self.dir_path, &files);
        let ledger_request_id = self
            .ledger_request_id
            .as_deref()
            .unwrap_or(&ctx.request_id);
        let ledger_session_id = self
            .ledger_session_id
            .as_deref()
            .unwrap_or(&ctx.session_id);
        match self
            .gate
            .check(ledger_request_id, ledger_session_id, call_id, name, &effective)
            .await
        {
            Ok(()) => {
                if !files.is_empty() {
                    let after = snapshot_files(&self.dir_path, &files);
                    if after != before {
                        log::warn!(
                            "[approval] 审批期间文件已变化，取消本次执行: tool={} files={:?}",
                            name, files
                        );
                        self.gate.record_invalidation(
                            ledger_request_id,
                            call_id,
                            name,
                            "resource_changed",
                        );
                        return ToolDecision::Skip(format!(
                            "文件在审批等待期间已被修改，本次 {} 操作已取消（未执行）。请重新读取最新内容，核对后再次发起操作。",
                            name
                        ));
                    }
                    // A 的审批通过后，同一 step 的 B 可能还要等待用户审批；
                    // 保存批准快照，在执行点 before_execute 再次复核。
                    self.auth_snapshots
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(
                            Self::auth_key(ctx, call_id),
                            AuthSnapshot {
                                tool: name.to_string(),
                                args_hash: crate::core::interaction::args_digest(&effective),
                                policy_revision: self.gate.policy_revision(),
                                files: after,
                            },
                        );
                } else {
                    self.auth_snapshots
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(
                            Self::auth_key(ctx, call_id),
                            AuthSnapshot {
                                tool: name.to_string(),
                                args_hash: crate::core::interaction::args_digest(&effective),
                                policy_revision: self.gate.policy_revision(),
                                files: Vec::new(),
                            },
                        );
                }
                ToolDecision::Run
            }
            Err(denial) => {
                log::warn!(
                    "[approval] 工具调用被拒绝: tool={} category={:?} reason={}",
                    name,
                    denial.category,
                    denial.reason
                );
                ToolDecision::Skip(skip_message(name, &denial))
            }
        }
    }

    async fn before_execute(
        &self,
        ctx: &HookCtx,
        call_id: &str,
        name: &str,
        args: &Value,
    ) -> ToolDecision {
        let effective = self.effective_args(name, args);
        let ledger_request_id = self
            .ledger_request_id
            .as_deref()
            .unwrap_or(&ctx.request_id);
        let key = Self::auth_key(ctx, call_id);
        let snapshot = self
            .auth_snapshots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        let Some(snapshot) = snapshot else {
            return ToolDecision::Run;
        };
        let stale_message = |reason: &str| {
            format!(
                "本次 {} 操作的授权在执行前已失效（{}），已取消执行（未写入）。请重新核对目标；本轮不要自动重试，若用户在后续消息中再次明确要求该操作，必须重新调用工具发起新的审批。",
                name, reason
            )
        };
        if snapshot.tool != name
            || snapshot.args_hash != crate::core::interaction::args_digest(&effective)
        {
            self.gate
                .record_invalidation(ledger_request_id, call_id, name, "args_changed");
            return ToolDecision::Skip(stale_message("调用参数发生变化"));
        }
        if snapshot.policy_revision != self.gate.policy_revision() {
            self.gate
                .record_invalidation(ledger_request_id, call_id, name, "policy_changed");
            return ToolDecision::Skip(stale_message("权限策略已变更"));
        }
        if let Some(reason) = self.gate.hard_deny_reason(name, &effective) {
            self.gate
                .record_invalidation(ledger_request_id, call_id, name, "policy_changed");
            return ToolDecision::Skip(stale_message(&reason));
        }
        let files = touched_files(name, &effective);
        if !files.is_empty() {
            let now = snapshot_files(&self.dir_path, &files);
            if now != snapshot.files {
                self.gate
                    .record_invalidation(ledger_request_id, call_id, name, "resource_changed");
                return ToolDecision::Skip(stale_message("目标文件在审批后发生变化"));
            }
        }
        ToolDecision::Run
    }
}

/// 上下文溢出恢复 Hook：溢出时请求 loop「压缩后重试」。
///
/// 真正的压缩动作由 `LoopConfig.retry_prepare` 提供（`Session::emergency_compact`），
/// 这里只负责把 `ContextOverflow` 归类为可重试——避免"溢出即整轮失败"。
pub struct OverflowRetryHook;

#[async_trait]
impl LoopHook for OverflowRetryHook {
    async fn on_request_error(&self, _ctx: &HookCtx, err: &LoopError) -> Option<RetryAction> {
        if err.is_context_overflow() {
            log::info!("[loop] 上下文溢出，压缩会话后重试");
            Some(RetryAction::Retry)
        } else {
            None
        }
    }
}

/// 按拒绝类别生成返回给模型的指令消息（语义与 rig `approval::hook::skip_message` 一致：
/// 消除模型文本式确认——审批由系统弹窗处理，不在对话中进行）。
fn skip_message(tool: &str, denial: &ApprovalDenial) -> String {
    let op = if tool.starts_with("mcp_") {
        format!("工具「{tool}」")
    } else {
        match tool {
            "delete" => "删除文件".to_string(),
            "edit" => "编辑文件".to_string(),
            "move" => "移动/重命名文件".to_string(),
            "copy" => "复制文件".to_string(),
            "mkdir" => "创建目录".to_string(),
            "rmdir" => "删除空目录".to_string(),
            "open-ui" => "打开文件".to_string(),
            _ => tool.to_string(),
        }
    };
    match denial.category {
        DenialCategory::UserRejected => format!(
            "用户拒绝了本次{op}操作({reason})。本轮请勿重试相同操作或换工具绕过;如需继续,请向用户说明理由或提供替代方案。该拒绝只代表当次工具调用;若用户在后续消息中再次明确要求该操作,你必须重新调用工具发起新的审批,不能仅凭历史拒绝记录作答或声称无法执行。",
            op = op,
            reason = denial.reason
        ),
        DenialCategory::ChannelUnavailable => format!(
            "本次{op}操作需要在桌面应用中通过系统确认弹窗完成,但本次确认弹窗暂时不可用,该操作未执行。请如实告知用户:本次未能弹出确认窗口,可稍后重试;不要据此声称系统永久不支持该功能。该结果只代表当次工具调用,若用户在后续消息中再次明确要求该操作,必须重新调用工具发起新的审批。注意:不要请求用户输入'确认'或'取消'等文字,审批由系统弹窗处理,不在对话中进行。",
            op = op
        ),
        DenialCategory::Timeout => format!(
            "本次{op}操作的确认已超时,系统已按拒绝处理。本轮请勿重试相同操作;如需执行,请让用户重新发起请求。该超时只代表当次工具调用,若用户在后续消息中再次明确要求该操作,必须重新调用工具发起新的审批。注意:不要请求用户输入'确认'或'取消'等文字,审批由系统弹窗处理,不在对话中进行。",
            op = op
        ),
        DenialCategory::PolicyDenied => format!(
            "{op}操作已被审批策略禁止,无法执行({reason})。请勿尝试该操作或请求用户确认——这是系统级策略限制,不是用户可解除的审批。请改用其他方式完成任务。",
            op = op,
            reason = denial.reason
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::r#loop::HookCtx;
    use std::time::Duration;

    fn ctx() -> HookCtx {
        HookCtx::new(1, 1, "m", "r1", 10)
    }

    #[tokio::test]
    async fn skill_gate_allows_base_and_extra_skips_undeclared() {
        let state = Arc::new(ActiveSkillState::new());
        let extra: Arc<HashSet<String>> = Arc::new(["mcp_fs".into()].into_iter().collect());
        let hook = SkillGateHook {
            base_tools: &["read", "write"],
            state,
            allow_extra: extra,
        };
        assert_eq!(
            hook.on_tool_call(&ctx(), "c1", "read", &serde_json::json!({})).await,
            ToolDecision::Run
        );
        assert_eq!(
            hook.on_tool_call(&ctx(), "c2", "mcp_fs", &serde_json::json!({})).await,
            ToolDecision::Run
        );
        match hook.on_tool_call(&ctx(), "c3", "kb_search", &serde_json::json!({})).await {
            ToolDecision::Skip(reason) => assert!(reason.contains("不可用")),
            other => panic!("expected Skip, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn approval_hook_denied_returns_skip_feedback() {
        use crate::core::approval::{
            ApprovalOutcome, ApprovalPolicy, ApprovalRequest, ApprovalTransport,
        };

        struct AskAll;
        impl ApprovalPolicy for AskAll {
            fn evaluate(&self, tool: &str, _args: &Value) -> Option<ApprovalRequest> {
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: Value::Null,
                    summary: "确认".into(),
                    detail: String::new(),
                })
            }
        }
        struct DenyTransport;
        #[async_trait]
        impl ApprovalTransport for DenyTransport {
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
                ApprovalOutcome::Denied(ApprovalDenial {
                    category: DenialCategory::UserRejected,
                    reason: "用户点击了拒绝".into(),
                })
            }
        }
        let gate = Arc::new(ApprovalGate::new(
            vec![Box::new(AskAll)],
            Box::new(DenyTransport),
            Duration::from_secs(60),
        ));
        let hook = ApprovalHook::new(gate, String::new());
        match hook
            .on_tool_call(&ctx(), "call-del", "delete", &serde_json::json!({"rel_path": "a.md"}))
            .await
        {
            ToolDecision::Skip(reason) => {
                assert!(reason.contains("用户拒绝了本次删除文件操作"), "reason: {reason}");
                // UserRejected 分支：明确不可重试 + 提供替代方案（与 rig 版文案一致）
                assert!(reason.contains("请勿重试相同操作"), "reason: {reason}");
                assert!(reason.contains("本轮"), "拒绝仅限当前轮次，reason: {reason}");
                assert!(reason.contains("重新调用工具"), "后续用户再次要求时必须重新调用工具，reason: {reason}");
            }
            other => panic!("expected Skip, got {other:?}"),
        }
    }

    #[test]
    fn denial_feedback_is_scoped_to_current_call_and_allows_fresh_approval_later() {
        // 实际复现阶段：上一轮弹窗不可用/拒绝后，用户再次明确要求编辑，
        // 模型却引用历史拒绝/通道不可用结论，未调用 edit。反馈文案必须只约束当次调用，
        // 并明确后续请求需重新调用工具发起新的审批。
        let user_rejected = skip_message(
            "edit",
            &ApprovalDenial {
                category: DenialCategory::UserRejected,
                reason: "用户点击了拒绝".into(),
            },
        );
        assert!(user_rejected.contains("本轮请勿重试相同操作"));
        assert!(user_rejected.contains("后续消息"));
        assert!(user_rejected.contains("重新调用工具"));
        assert!(!user_rejected.contains("永久"));

        let channel = skip_message(
            "edit",
            &ApprovalDenial {
                category: DenialCategory::ChannelUnavailable,
                reason: "前端事件发送失败".into(),
            },
        );
        assert!(channel.contains("本次确认弹窗暂时不可用"));
        assert!(channel.contains("该操作未执行"));
        assert!(channel.contains("后续消息"));
        assert!(channel.contains("重新调用工具"));
        assert!(!channel.contains("当前系统弹窗不可用"));
        assert!(!channel.contains("无法自动执行"));

        let timeout = skip_message(
            "edit",
            &ApprovalDenial {
                category: DenialCategory::Timeout,
                reason: "timeout".into(),
            },
        );
        assert!(timeout.contains("本轮请勿重试相同操作"));
        assert!(timeout.contains("重新调用工具"));

        // 策略级拒绝仍是系统级限制，不引导重试。
        let policy = skip_message(
            "edit",
            &ApprovalDenial {
                category: DenialCategory::PolicyDenied,
                reason: "deny".into(),
            },
        );
        assert!(policy.contains("审批策略禁止"));
        assert!(!policy.contains("重新调用工具"));
    }

    #[test]
    fn skill_instruction_narrows_active_tools_and_empty_summary() {
        use crate::core::skill::SkillRegistry;
        let state = Arc::new(ActiveSkillState::new());
        let hook = SkillInstructionHook {
            state,
            registry: Arc::new(SkillRegistry::new()),
            mcp_tool_names: vec!["mcp_fs".into()],
        };
        let patch = hook.pre_request(&ctx(), &[]);
        // 无激活技能 → 无摘要注入
        assert!(patch.preamble_override.is_none());
        // 可见工具 = BASE_TOOLS ∪ 软门禁 ∪ MCP（无技能声明）
        let visible = patch.active_tools.expect("active_tools 必有值");
        assert!(visible.contains(&"read".to_string()), "BASE_TOOLS 应含 read");
        assert!(visible.contains(&"kb_search".to_string()), "软门禁应含 kb_search");
        assert!(visible.contains(&"mcp_fs".to_string()), "MCP 工具应可见");
        assert!(visible.contains(&"write".to_string()));
    }

    #[tokio::test]
    async fn file_change_during_approval_cancels_execution() {
        use crate::core::approval::{
            ApprovalOutcome, ApprovalPolicy, ApprovalRequest, ApprovalTransport,
        };

        struct AskAll;
        impl ApprovalPolicy for AskAll {
            fn evaluate(&self, tool: &str, _args: &Value) -> Option<ApprovalRequest> {
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: Value::Null,
                    summary: "确认".into(),
                    detail: String::new(),
                })
            }
        }
        struct MutatingTransport {
            path: std::path::PathBuf,
        }
        #[async_trait]
        impl ApprovalTransport for MutatingTransport {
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
                // 模拟审批等待期间外部编辑器改写了目标文件。
                std::fs::write(&self.path, "changed by external editor").unwrap();
                ApprovalOutcome::Approved
            }
        }

        let mut dir = std::env::temp_dir();
        dir.push(format!("mdgo_approval_guard_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.md");
        std::fs::write(&file, "original").unwrap();
        let gate = Arc::new(ApprovalGate::new(
            vec![Box::new(AskAll)],
            Box::new(MutatingTransport { path: file.clone() }),
            Duration::from_secs(60),
        ));
        let hook = ApprovalHook::new(gate, dir.to_string_lossy().to_string());
        let decision = hook
            .on_tool_call(
                &ctx(),
                "call-edit",
                "edit",
                &serde_json::json!({
                    "rel_path": "a.md",
                    "old_string": "original",
                    "new_string": "new"
                }),
            )
            .await;
        match decision {
            ToolDecision::Skip(reason) => assert!(reason.contains("已被修改"), "reason: {reason}"),
            other => panic!("expected Skip, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn before_execute_invalidates_when_file_changes_after_approval() {
        use crate::core::approval::{
            ApprovalOutcome, ApprovalPolicy, ApprovalRequest, ApprovalTransport,
        };
        struct AskAll;
        impl ApprovalPolicy for AskAll {
            fn evaluate(&self, tool: &str, _args: &Value) -> Option<ApprovalRequest> {
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: Value::Null,
                    summary: "确认".into(),
                    detail: String::new(),
                })
            }
        }
        struct Approve;
        #[async_trait]
        impl ApprovalTransport for Approve {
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
                ApprovalOutcome::Approved
            }
        }
        let mut dir = std::env::temp_dir();
        dir.push(format!("mdgo_before_exec_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.md");
        std::fs::write(&file, "original").unwrap();
        let gate = Arc::new(ApprovalGate::new(
            vec![Box::new(AskAll)],
            Box::new(Approve),
            Duration::from_secs(60),
        ));
        let hook = ApprovalHook::new(gate, dir.to_string_lossy().to_string());
        let args = serde_json::json!({
            "rel_path": "a.md",
            "old_string": "original",
            "new_string": "new"
        });
        // 审批通过且文件尚未变化 → 允许执行
        assert_eq!(
            hook.on_tool_call(&ctx(), "call-ok", "edit", &args).await,
            ToolDecision::Run
        );
        assert_eq!(
            hook.before_execute(&ctx(), "call-ok", "edit", &args).await,
            ToolDecision::Run
        );

        // 审批通过后参数被替换 → 执行点复核失效
        assert_eq!(
            hook.on_tool_call(&ctx(), "call-args", "edit", &args).await,
            ToolDecision::Run
        );
        let changed_args = serde_json::json!({
            "rel_path": "a.md",
            "old_string": "original",
            "new_string": "different"
        });
        match hook
            .before_execute(&ctx(), "call-args", "edit", &changed_args)
            .await
        {
            ToolDecision::Skip(reason) => {
                assert!(reason.contains("已失效"), "reason: {reason}");
            }
            other => panic!("expected Skip, got {other:?}"),
        }

        // 审批通过后文件被外部修改 → 执行点复核失效
        assert_eq!(
            hook.on_tool_call(&ctx(), "call-file", "edit", &args).await,
            ToolDecision::Run
        );
        std::fs::write(&file, "changed by other writer").unwrap();
        match hook
            .before_execute(&ctx(), "call-file", "edit", &args)
            .await
        {
            ToolDecision::Skip(reason) => {
                assert!(reason.contains("已失效"), "reason: {reason}");
            }
            other => panic!("expected Skip, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
