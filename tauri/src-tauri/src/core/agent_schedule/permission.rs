//! 定时任务的选择方式与执行权限。
//!
//! - 选择方式由手动勾选决定：技能、工具都为空 = 自动路由；否则 = 自定义并集。
//! - 执行权限独立于选择方式：只读 / 完整权限。
//!
//! 只读会真正限制执行：
//! 只读判断统一复用 `core::agent::tool_policy`（主 Agent 的 `ReadOnlyPolicy`
//! 也使用同一份规则）：混合工具按 action、未知动态工具默认拒绝。

use serde_json::Value;

use super::BANNED_SCHEDULED_TOOLS;
use crate::core::skill::ALLOWED_TOOLS;

pub use crate::core::agent::tool_policy::{
    is_read_only_call_allowed, is_read_only_tool as is_read_only_capable,
};

/// 技能与工具都没勾选时走主页面的自动技能路由；只要有任一手动选择就是自定义。
pub fn is_auto_selection(skills: &[super::AgentScheduleSkillRef], tools: &[String]) -> bool {
    skills.is_empty() && tools.is_empty()
}

/// 可选工具入口：内置工具、配置中的外部工具、当前可连接的 MCP 工具。
///
/// MCP 工具名是动态的，保存时无法向数据库证明它此刻仍在线；接受 `mcp_` 前缀，
/// 运行时再由注册表白名单过滤掉不存在的工具。
fn is_selectable_tool(tool: &str) -> bool {
    if tool.is_empty() || tool.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    ALLOWED_TOOLS.contains(&tool)
        || (tool.starts_with("mcp_") && tool.len() > 4)
        || crate::core::agent::external_tools::load_external_tools_or_default()
            .iter()
            .any(|def| def.name == tool)
}

/// 定时任务可选工具的共同边界：可用工具且排除后台不可用工具。
pub fn is_scheduled_tool_allowed(tool: &str) -> bool {
    is_selectable_tool(tool) && !BANNED_SCHEDULED_TOOLS.contains(&tool)
}

/// 校验用户在自定义工具列表中手选的工具。
pub fn validate_selected_tool(tool: &str) -> Result<(), String> {
    if !is_selectable_tool(tool) {
        return Err(format!("未知工具: {tool}"));
    }
    if BANNED_SCHEDULED_TOOLS.contains(&tool) {
        return Err(format!("该工具不能在定时任务中使用: {tool}"));
    }
    Ok(())
}

/// 从当前实际注册的全部工具中计算自动模式候选集。
pub fn filter_auto_registry_tools<I>(names: I, allow_writes: bool) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut out: Vec<String> = names
        .into_iter()
        .filter(|tool| !BANNED_SCHEDULED_TOOLS.contains(&tool.as_str()))
        .filter(|tool| allow_writes || is_read_only_capable(tool))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 归一化自定义模式的候选 union：校验边界、按权限裁剪、去重排序。
pub fn normalize_tool_union<I>(tools: I, allow_writes: bool) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut out: Vec<String> = tools
        .into_iter()
        .filter(|tool| is_scheduled_tool_allowed(tool))
        .filter(|tool| allow_writes || is_read_only_capable(tool))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 定时任务只读模式的第二道闸：即使某个混合工具（典型为 schedule）已注册/已激活，
/// 也只放行其中不会改变状态的 action。第一道闸是注册表裁剪。
pub struct ScheduledReadOnlyHook;

#[async_trait::async_trait]
impl crate::core::r#loop::LoopHook for ScheduledReadOnlyHook {
    async fn on_tool_call(
        &self,
        _ctx: &crate::core::r#loop::HookCtx,
        _call_id: &str,
        name: &str,
        args: &Value,
    ) -> crate::core::r#loop::ToolDecision {
        if is_read_only_call_allowed(name, args) {
            return crate::core::r#loop::ToolDecision::Run;
        }
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(|v| format!("（action={v}）"))
            .unwrap_or_default();
        crate::core::r#loop::ToolDecision::Skip(format!(
            "当前定时任务处于只读模式，已拒绝工具 `{name}` 的非读取动作{action}。\
             如需写入、删除、发送或联网检索，请在任务设置中打开「允许工具写入与外发」。"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent::tool_policy::READ_ONLY_TOOLS;
    use crate::core::agent_schedule::AgentScheduleSkillRef;
    use crate::core::r#loop::{HookCtx, LoopHook, ToolDecision};
    use serde_json::json;

    fn skill() -> AgentScheduleSkillRef {
        AgentScheduleSkillRef {
            scope: "system".into(),
            id: "schedule".into(),
        }
    }

    #[test]
    fn empty_manual_selection_is_auto_but_any_choice_is_custom() {
        assert!(is_auto_selection(&[], &[]));
        assert!(!is_auto_selection(&[skill()], &[]));
        assert!(!is_auto_selection(&[], &["schedule".into()]));
        assert!(!is_auto_selection(&[skill()], &["read".into()]));
    }

    #[test]
    fn readonly_allows_schedule_queries_and_rejects_schedule_writes() {
        for action in [
            "list",
            "today_plan",
            "review",
            "conflicts",
            "next_available",
            "plan",
        ] {
            assert!(
                is_read_only_call_allowed("schedule", &json!({ "action": action })),
                "{action} 应属于只读查询"
            );
        }
        assert!(is_read_only_call_allowed("schedule", &json!({})));
        assert!(is_read_only_call_allowed(
            "schedule",
            &json!({ "action": "focus" })
        ));
        assert!(!is_read_only_call_allowed(
            "schedule",
            &json!({ "action": "focus", "start": "2026-12-25T09:00" })
        ));
        for action in [
            "add",
            "update",
            "remove",
            "reminder_add",
            "reminder_update",
            "reminder_remove",
        ] {
            assert!(
                !is_read_only_call_allowed("schedule", &json!({ "action": action })),
                "{action} 不应通过只读门禁"
            );
        }
    }

    #[test]
    fn readonly_registry_excludes_writes_network_and_control_tools() {
        let mut names: Vec<String> = ALLOWED_TOOLS.iter().map(|s| (*s).to_string()).collect();
        names.push("mcp_demo_read".to_string());
        let ro = filter_auto_registry_tools(names.clone(), false);
        assert!(ro.contains(&"schedule".to_string()));
        assert!(ro.contains(&"read".to_string()));
        assert!(!ro.contains(&"write".to_string()));
        assert!(!ro.contains(&"mail_send".to_string()));
        assert!(!ro.contains(&"webfetch".to_string()));
        assert!(!ro.contains(&"spawn_subagent".to_string()));
        assert!(!ro.contains(&"agent_schedule".to_string()));
        assert!(!ro.contains(&"ask_user_question".to_string()));
        assert!(!ro.contains(&"mcp_demo_read".to_string()));

        let full = filter_auto_registry_tools(names, true);
        assert!(full.contains(&"write".to_string()));
        assert!(full.contains(&"mail_send".to_string()));
        assert!(full.contains(&"deep_research".to_string()));
        assert!(full.contains(&"spawn_subagent".to_string()));
        assert!(full.contains(&"mcp_demo_read".to_string()));
        assert!(!full.contains(&"agent_schedule".to_string()));
        assert!(!full.contains(&"ask_user_question".to_string()));
    }

    #[test]
    fn readonly_allowlist_only_contains_scheduled_tools() {
        assert!(
            READ_ONLY_TOOLS
                .iter()
                .all(|tool| ALLOWED_TOOLS.contains(tool)),
            "READ_ONLY_TOOLS 不应包含定时任务白名单外的工具"
        );
    }

    #[test]
    fn custom_union_filters_unknown_banned_and_writes_in_readonly() {
        let ro = normalize_tool_union(
            [
                "read".to_string(),
                "schedule".to_string(),
                "write".to_string(),
                "nope".to_string(),
                "agent_schedule".to_string(),
            ],
            false,
        );
        assert_eq!(ro, vec!["read".to_string(), "schedule".to_string()]);
        let full = normalize_tool_union(["write".to_string(), "write".to_string()], true);
        assert_eq!(full, vec!["write".to_string()]);
    }

    #[test]
    fn custom_union_accepts_unified_dynamic_and_base_tools() {
        assert!(is_scheduled_tool_allowed("deep_research"));
        assert!(is_scheduled_tool_allowed("spawn_subagent"));
        assert!(is_scheduled_tool_allowed("mcp_demo_echo"));
        assert!(!is_scheduled_tool_allowed("not_a_real_tool"));
        let full = normalize_tool_union(
            [
                "deep_research".to_string(),
                "spawn_subagent".to_string(),
                "mcp_demo_echo".to_string(),
            ],
            true,
        );
        assert_eq!(
            full,
            vec![
                "deep_research".to_string(),
                "mcp_demo_echo".to_string(),
                "spawn_subagent".to_string()
            ]
        );
        let readonly = normalize_tool_union(
            [
                "deep_research".to_string(),
                "mcp_demo_echo".to_string(),
                "read".to_string(),
            ],
            false,
        );
        assert_eq!(readonly, vec!["read".to_string()]);
    }

    #[tokio::test]
    async fn readonly_hook_allows_schedule_read_but_blocks_write_action() {
        let hook = ScheduledReadOnlyHook;
        let ctx = HookCtx::new(1, 1, "mock", "run", 10);
        let read = hook
            .on_tool_call(&ctx, "c1", "schedule", &json!({"action": "today_plan"}))
            .await;
        let write = hook
            .on_tool_call(&ctx, "c2", "schedule", &json!({"action": "add"}))
            .await;
        assert!(matches!(read, ToolDecision::Run));
        assert!(matches!(write, ToolDecision::Skip(_)));
    }
}
