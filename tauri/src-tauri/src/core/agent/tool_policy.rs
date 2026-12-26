//! 主 Agent 与定时 Agent 共用的工具只读语义。
//!
//! 只读不是简单的“工具名白名单”：
//! - 普通只读/查询工具直接放行；
//! - `schedule` / `agent_schedule` 这类混合工具必须按 action 判断；
//! - 未知工具（包括动态外部工具、MCP 工具）默认拒绝，避免它们绕开只读承诺。
//!
//! 主 Agent 的 `ReadOnlyPolicy` 与定时任务的 `ScheduledReadOnlyHook` 都调用这里，
//! 不允许各自维护一份不同的规则。

use serde_json::Value;

/// 纯读取、查询类工具。写入/发送/控制类工具不应加入此列表。
///
/// 新增工具时如果默认拒绝会让历史只读任务少一个能力，这是有意的安全默认值。
pub const READ_ONLY_TOOLS: &[&str] = &[
    "kb_search",
    "code_lookup",
    "read",
    "read_document",
    "read_tool_output",
    "ls",
    "glob",
    "grep",
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "git_refs",
    "md_outline",
    "read_section",
    "read_relevant",
    "search_memory",
    "read_subagent_result",
    "subagent_list",
    "self_review",
    "ai_usage",
    "raw-parse",
    "search_bookmarks",
    "get_bookmark",
    "search_github_stars",
    "get_github_star",
    "mail_accounts",
    "mail_list",
    "mail_search",
    "mail_get",
    "mail_related_docs",
    // PDF 查看器绑定的只读工具（人工批注/文档 Link 工具已删除）。
    "pdf_get_current_context",
    "pdf_get_page",
    "pdf_search",
    "goal_status",
    // 以下只影响当前 Agent 激活态或向用户提问，不修改用户数据。
    "activate_skill",
    "deactivate_skill",
    "ask_user_question",
];

fn schedule_read_only_action(args: &Value) -> bool {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("list");
    match action {
        "list" | "reminder_list" | "conflicts" | "remind" | "lunar" | "next_available" | "plan"
        | "optimize" | "review" | "today_plan" => true,
        // 不带 start 的 focus 只推荐空闲时段，不创建专注块。
        "focus" => args
            .get("start")
            .and_then(Value::as_str)
            .map(|v| v.trim().is_empty())
            .unwrap_or(true),
        _ => false,
    }
}

fn agent_schedule_read_only_action(args: &Value) -> bool {
    matches!(
        args.get("action").and_then(Value::as_str).unwrap_or(""),
        "list" | "get" | "runs" | "run_detail"
    )
}

/// 工具名是否属于“含只读分支”的工具（`schedule` / `agent_schedule` 为混合工具）。
pub fn is_read_only_tool(tool: &str) -> bool {
    tool == "schedule" || tool == "agent_schedule" || READ_ONLY_TOOLS.contains(&tool)
}

/// 统一只读门禁：给定工具名与参数，返回本次调用是否允许在只读模式下执行。
pub fn is_read_only_call_allowed(tool: &str, args: &Value) -> bool {
    match tool {
        "schedule" => schedule_read_only_action(args),
        "agent_schedule" => agent_schedule_read_only_action(args),
        _ => READ_ONLY_TOOLS.contains(&tool),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schedule_and_agent_schedule_use_action_level_policy() {
        assert!(is_read_only_call_allowed("schedule", &json!({})));
        assert!(is_read_only_call_allowed("schedule", &json!({"action": "today_plan"})));
        assert!(!is_read_only_call_allowed("schedule", &json!({"action": "add"})));
        assert!(!is_read_only_call_allowed(
            "schedule",
            &json!({"action": "focus", "start": "2026-12-25T09:00"})
        ));
        assert!(is_read_only_call_allowed(
            "agent_schedule",
            &json!({"action": "list"})
        ));
        assert!(!is_read_only_call_allowed(
            "agent_schedule",
            &json!({"action": "create"})
        ));
    }

    #[test]
    fn readonly_rejects_writes_network_subagents_external_and_mcp() {
        for tool in [
            "write",
            "delete",
            "workflow_run",
            "goal_create",
            "spawn_subagent",
            "subagent_followup",
            "webfetch",
            "web_search",
            "mcp_server_tool",
            "my_external_tool",
        ] {
            assert!(
                !is_read_only_call_allowed(tool, &json!({})),
                "{tool} 不应通过统一只读门禁"
            );
        }
        assert!(is_read_only_call_allowed("read", &json!({})));
        assert!(is_read_only_call_allowed("subagent_list", &json!({})));
        assert!(is_read_only_call_allowed("ask_user_question", &json!({})));
    }

    #[test]
    fn readonly_allows_pdf_read_tools() {
        for tool in [
            "pdf_get_current_context",
            "pdf_get_page",
            "pdf_search",
        ] {
            assert!(is_read_only_call_allowed(tool, &json!({})), "{tool} 应允许只读");
        }
    }
}
