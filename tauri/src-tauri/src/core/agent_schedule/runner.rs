//! Headless Agent 执行器：定时任务使用，不依赖聊天页面。
//!
//! 复用 `LoopAgent`、工具注册表、技能激活状态与 LLM 适配层；按任务工具清单做
//! 白名单过滤后执行。后台不挂载 IPC 审批 / 用户提问 Hook，因此不会等待弹窗。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tauri::Manager;
use tokio_util::sync::CancellationToken;

use super::{AgentScheduleRun, AgentScheduleSkillRef, AgentScheduleTask, now_ms, permission};
use crate::core::agent::{KbSearchConfig, loop_hooks, loop_tools};
use crate::core::r#loop::{
    LlmMessage, LlmRole, LoopAgent, LoopConfig, LoopEvent, ToolRegistry, TurnOutcome,
};

const SUMMARY_MAX_CHARS: usize = 500;
const RESULT_MAX_CHARS: usize = 64 * 1024;
const RUN_TIMEOUT_SECS: u64 = 600;

fn truncate_chars(value: &str, max: usize) -> String {
    let count = value.chars().count();
    if count <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push_str("…");
    out
}

fn summarize(value: &str) -> String {
    let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&compact, SUMMARY_MAX_CHARS)
}

fn skill_bases(app: &tauri::AppHandle, dir_path: &str) -> Vec<(String, String)> {
    vec![
        (
            "system".to_string(),
            crate::core::skill::SkillStore::resolve_system_skills_dir(app)
                .to_string_lossy()
                .to_string(),
        ),
        (
            "global".to_string(),
            crate::core::skill::SkillStore::global_skills_dir()
                .to_string_lossy()
                .to_string(),
        ),
        (
            "project".to_string(),
            crate::core::skill::SkillStore::project_skills_dir(dir_path)
                .to_string_lossy()
                .to_string(),
        ),
    ]
}

/// 执行一条已认领的运行。返回的 run 已填入终态字段；由调度器落库并发送通知。
pub async fn execute_run(
    app: tauri::AppHandle,
    mut run: AgentScheduleRun,
    cancel: CancellationToken,
) -> AgentScheduleRun {
    let started = now_ms();
    let state = app.state::<crate::AppState>();
    let task: AgentScheduleTask = match serde_json::from_str(&run.config_snapshot_json) {
        Ok(t) => t,
        Err(e) => {
            run.status = "failed".into();
            run.finished_at = Some(now_ms());
            run.duration_ms = Some(now_ms().saturating_sub(started));
            run.error_code = Some("invalid_snapshot".into());
            run.error_message = Some(format!("任务配置快照无效: {e}"));
            return run;
        }
    };

    let llm_cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if llm_cfg.endpoint.trim().is_empty() || llm_cfg.model.trim().is_empty() {
        run.status = "failed".into();
        run.finished_at = Some(now_ms());
        run.duration_ms = Some(now_ms().saturating_sub(started));
        run.error_code = Some("llm_not_configured".into());
        run.error_message = Some("LLM 未配置，请在设置中填写端点地址和模型名称".into());
        return run;
    }

    let auto_mode = permission::is_auto_selection(&task.skills, &task.tools);
    // 不得调用全局 SkillRegistry::ensure_loaded：那会把主 Agent 当前知识库的注册表
    // 中途换成 task.dir_path 的技能。每次运行使用独立快照，互不干扰。
    let skill_registry = {
        let base = state.skill_registry.clone();
        let dir_path = task.dir_path.clone();
        let system_dir = state.skill_registry.system_dir();
        let snapshot = tokio::task::spawn_blocking(move || base.isolated_snapshot(&dir_path)).await;
        match snapshot {
            Ok(Ok(snapshot)) => Arc::new(snapshot),
            Ok(Err(e)) => {
                log::warn!("[agent_schedule] 构建技能快照失败 run={}: {e}", run.id);
                let empty = crate::core::skill::SkillRegistry::new();
                empty.set_system_dir(system_dir);
                Arc::new(empty)
            }
            Err(e) => {
                log::warn!("[agent_schedule] 技能快照任务失败 run={}: {e}", run.id);
                let empty = crate::core::skill::SkillRegistry::new();
                empty.set_system_dir(system_dir);
                Arc::new(empty)
            }
        }
    };
    let active_skills = Arc::new(crate::core::skill::activation::ActiveSkillState::new());
    let mut selected_skills: Vec<crate::core::skill::Skill> = Vec::new();
    if auto_mode {
        // 与主 Agent 同一套：触发词/手动前缀先预激活，模型还可继续 activate_skill。
        match crate::core::skill::context::resolve_preactivated(
            &task.prompt,
            &skill_registry,
            &[],
            &active_skills,
        ) {
            Ok(Some(resolved)) => selected_skills = resolved.skills,
            Ok(None) => {}
            Err(e) => log::warn!("[agent_schedule] 自动技能路由失败 run={}: {e}", run.id),
        }
    } else {
        // 自定义模式：只预激活手选技能；工具由「手选工具 ∪ 手选技能声明」决定。
        for AgentScheduleSkillRef { scope, id } in &task.skills {
            if let Some(sc) = crate::core::skill::SkillScope::from_str(scope) {
                if let Some(skill) = skill_registry.get(sc, id) {
                    if skill.enabled {
                        active_skills.activate(
                            &skill,
                            crate::core::skill::activation::SkillLifetime::Turn,
                            crate::core::skill::activation::ActivationSource::Attached,
                            true,
                        );
                        selected_skills.push(skill);
                    }
                }
            }
        }
    }

    let indexer_cfg = state.config_store.read();
    let dir_blacklist = indexer_cfg.dir_blacklist.clone();
    let file_blacklist = indexer_cfg.file_blacklist.clone();
    let ignore_matcher = Arc::new(crate::core::db::utils::IgnoreMatcher::new(
        &dir_blacklist,
        &file_blacklist,
    ));
    let search_config = KbSearchConfig {
        dir_path: task.dir_path.clone(),
        dir_blacklist,
        file_blacklist,
        ignore_matcher,
        indexer: state.indexer.clone(),
        default_top_k: indexer_cfg.top_k,
        request_id: run.id.clone(),
        session_id: run.id.clone(),
        min_score: indexer_cfg.min_score,
        rerank_min_score: indexer_cfg.rerank_min_score,
        max_context_docs: indexer_cfg.max_context_docs,
        max_chunks_per_doc: indexer_cfg.max_chunks_per_doc,
        skill_id: selected_skills
            .first()
            .map(|s| format!("{}:{}", s.scope.as_str(), s.id)),
        skill_state: active_skills.clone(),
        // 自动模式复用主页面的技能门禁；自定义模式是显式授权并集，不需要再激活解锁。
        skill_gating: auto_mode,
        skill_bases: skill_bases(&app, &task.dir_path),
        skill_registry: skill_registry.clone(),
        search_sink: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        app_handle: app.clone(),
        cancel: Some(cancel.clone()),
        memory_enabled: true,
        allow_interactive_approval: false,
        scheduled_allow_writes: task.allow_writes,
    };

    let mut full_registry = loop_tools::build_loop_tool_registry(search_config.clone());
    loop_tools::register_skill_tools(
        &mut full_registry,
        search_config.clone(),
        skill_registry.clone(),
        active_skills.clone(),
    );
    // MCP 的“已连接”状态绑定当前知识库根目录。只有任务目录与 MCP 根目录一致时才使用
    // 当前连接；否则不注册，避免 A 知识库的 MCP 工具被 B 知识库的后台任务调用。
    let mcp_dir_matches = state
        .mcp
        .current_dir()
        .await
        .is_some_and(|dir| dir == std::path::Path::new(&task.dir_path));
    let mcp_tool_names = if mcp_dir_matches {
        loop_tools::register_mcp_tools(&mut full_registry, search_config.clone()).await
    } else {
        Vec::new()
    };
    let mut extra_tool_names: Vec<String> =
        crate::core::agent::external_tools::load_external_tools_or_default()
            .into_iter()
            .map(|def| def.name)
            .collect();
    extra_tool_names.extend(mcp_tool_names.iter().cloned());
    let allow_extra: Arc<HashSet<String>> =
        Arc::new(extra_tool_names.iter().cloned().collect());

    let whitelist: HashSet<String> = if auto_mode {
        // 自动模式以“本次真实注册表”为全集：内置工具、workflow/goal/子代理、外部工具、
        // MCP 均由主 Agent 同一份注册表提供；只读再按统一策略裁剪，banned 始终剔除。
        permission::filter_auto_registry_tools(full_registry.names(), task.allow_writes)
            .into_iter()
            .collect()
    } else {
        let mut union = task.tools.clone();
        for skill in &selected_skills {
            union.extend(skill.tools.iter().cloned());
        }
        permission::normalize_tool_union(union, task.allow_writes)
            .into_iter()
            .collect()
    };
    let registry = loop_tools::filter_registry(&full_registry, &whitelist);

    let mut system = crate::core::agent::load_agent_rules(&app, "rag_agent.md");
    system.push_str(
        "\n\n[定时任务执行模式]\n你正在无人值守地执行一个定时任务，不能向用户提问，也不能依赖 interactive 审批。\
         请直接使用当前授权工具完成任务；最终回复应是一份可以被单独阅读的结果摘要。",
    );
    if auto_mode {
        system.push_str(
            "\n当前为自动技能路由模式：没有手动勾选技能或工具。请根据技能目录判断并调用 activate_skill；\
             基础工具、已连接的外部/MCP 工具可用，其余技能工具只在激活对应技能后可用，不要绕过技能门禁。",
        );
    } else {
        system.push_str(
            "\n当前为自定义模式：只可使用任务显式授权的工具（手选工具与手选技能声明工具的并集），\
             不要尝试调用未授权的技能或工具。",
        );
    }
    if task.allow_writes {
        system.push_str(
            "\n当前为完整权限：在授权范围内允许写入、删除、发送等操作；后台不会再次弹窗确认，请仅在任务明确需要时执行。",
        );
    } else {
        system.push_str(
            "\n当前为只读模式：只允许读取与查询，禁止任何写入、删除、发送、修改记忆或子代理调用。",
        );
    }

    let catalog = crate::core::skill::context::build_skill_catalog(&skill_registry);
    let skill_instructions =
        crate::core::skill::context::format_skill_instructions(&selected_skills, 12_000);
    let mut turn_context = format!(
        "当前知识库目录：{}\n\n执行模式：定时 Agent 任务（无人值守）。\n\n{}",
        task.dir_path, catalog
    );
    if !skill_instructions.trim().is_empty() {
        turn_context.push_str("\n\n[本任务预激活技能]\n");
        turn_context.push_str(&skill_instructions);
    }
    // 定时任务同样自动继承当前可见记忆（全局开关、预算与审计由注入辅助函数统一处理）。
    let memory_block = crate::commands::llm::memory_injection_block(
        &app,
        state.inner(),
        &task.prompt,
        &task.dir_path,
        "scheduled",
        &run.id,
        &run.id,
    )
    .await;
    if !memory_block.is_empty() {
        turn_context.push_str("\n\n");
        turn_context.push_str(&memory_block);
    }

    let mut config = LoopConfig::new(crate::core::agent::DEFAULT_MAX_TURNS, system);
    config.max_tokens = llm_cfg.max_tokens;
    config.retry_prepare = Some(Arc::new(|session: &mut crate::core::r#loop::Session| {
        session.emergency_compact()
    }));
    let adapter = loop_tools::build_loop_adapter(&llm_cfg);
    let mut agent = LoopAgent::new(adapter, config, run.id.clone());
    agent.set_turn_context(turn_context);
    agent.set_tools(Arc::new(registry));
    if auto_mode {
        // 复用主页面的技能门禁 + 技能摘要/可见性 Hook，但注册表只保留定时任务可用工具。
        agent.add_hook(Arc::new(loop_hooks::SkillGateHook {
            base_tools: crate::core::agent::BASE_TOOLS,
            state: active_skills.clone(),
            allow_extra: allow_extra.clone(),
        }));
        agent.add_hook(Arc::new(loop_hooks::SkillInstructionHook {
            state: active_skills.clone(),
            registry: skill_registry.clone(),
            mcp_tool_names: mcp_tool_names.clone(),
        }));
    }
    if !task.allow_writes {
        // schedule 同时含查询和写入；注册表裁剪只能挡住纯写入工具，这里是动作级兜底。
        agent.add_hook(Arc::new(permission::ScheduledReadOnlyHook));
    }
    agent.add_hook(Arc::new(loop_hooks::OverflowRetryHook));

    let mut tool_trace: Vec<serde_json::Value> = Vec::new();
    let mut complete = false;
    let mut cancelled = false;
    let mut error_message: Option<String> = None;
    let mut outcome_usage: Option<crate::core::r#loop::TokenUsage> = None;
    let mut turns_used = 0u32;
    let content_result = tokio::time::timeout(
        Duration::from_secs(RUN_TIMEOUT_SECS),
        agent.turn(
            &run.id,
            LlmMessage::text(LlmRole::User, task.prompt.clone()),
            cancel.clone(),
            &mut |ev| match ev {
                LoopEvent::ToolResult { call, result } => {
                    tool_trace.push(serde_json::json!({
                        "tool": call.name,
                        "args_preview": truncate_chars(&call.arguments, 400),
                        "ok": !result.is_error,
                        "summary": truncate_chars(&result.content, 1000),
                    }));
                }
                _ => {}
            },
        ),
    )
    .await;

    let content = match content_result {
        Err(_) => {
            cancel.cancel();
            error_message = Some(format!("运行超过最大时长（{RUN_TIMEOUT_SECS} 秒），已中止"));
            String::new()
        }
        Ok(outcome) => {
            outcome_usage = outcome.usage().cloned();
            turns_used = outcome.turns_used();
            match outcome {
                TurnOutcome::Completed { content, .. } => {
                    complete = true;
                    content
                }
                TurnOutcome::Cancelled { content, .. } => {
                    cancelled = true;
                    content
                }
                TurnOutcome::MaxTurns { content, .. } => {
                    error_message = Some("达到模型轮次上限，任务未完整结束".into());
                    content
                }
                TurnOutcome::GoalLimit { content, .. } => {
                    error_message = Some("达到目标轮次上限，任务未完整结束".into());
                    content
                }
                TurnOutcome::Failed { content, err, .. } => {
                    error_message = Some(err.to_string());
                    content
                }
            }
        }
    };

    let now = now_ms();
    // 任务被删除时调度器会取消令牌；即使模型调用恰好已经返回 Completed，
    // 也以取消为终态，避免“已删除任务仍显示成功”。
    if cancel.is_cancelled() && error_message.is_none() {
        cancelled = true;
    }
    run.status = if complete {
        if cancelled {
            "cancelled".into()
        } else {
            "success".into()
        }
    } else if cancelled {
        "cancelled".into()
    } else {
        "failed".into()
    };
    run.finished_at = Some(now);
    run.duration_ms = Some(now.saturating_sub(started));
    run.result_text = if content.trim().is_empty() {
        error_message.clone()
    } else {
        Some(truncate_chars(&content, RESULT_MAX_CHARS))
    };
    run.result_summary = if content.trim().is_empty() {
        error_message.as_deref().map(summarize)
    } else {
        Some(summarize(&content))
    };
    run.error_message = error_message;
    if run.status != "success" && run.error_code.is_none() {
        run.error_code = Some(if run.status == "cancelled" {
            "cancelled".into()
        } else {
            "agent_failed".into()
        });
    }
    if let Some(u) = outcome_usage {
        run.prompt_tokens = i64::from(u.prompt_tokens);
        run.completion_tokens = i64::from(u.completion_tokens);
    }
    run.turns_used = i64::from(turns_used);
    run.tool_calls = tool_trace.len() as i64;
    run.tool_trace = tool_trace;
    // 定时运行没有可见 AgentTaskStore 快照，但 MailSendTool 等仍通过治理账本
    // 记录幂等/外发事件；运行结束时把账本带回 run 记录并清理内存条目。
    run.governance_events = state
        .agent_tasks
        .governance_events(&run.id)
        .into_iter()
        .filter_map(|ev| serde_json::to_value(ev).ok())
        .collect();
    state.agent_tasks.remove(&run.id);
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_route_preactivates_schedule_for_calendar_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let registry = crate::core::skill::SkillRegistry::new();
        registry
            .ensure_loaded(&dir.path().to_string_lossy())
            .unwrap();
        let active = Arc::new(crate::core::skill::activation::ActiveSkillState::new());
        let resolved = crate::core::skill::context::resolve_preactivated(
            "汇总今天的所有日程任务",
            &registry,
            &[],
            &active,
        )
        .unwrap()
        .expect("日程触发词应自动激活技能");
        assert!(resolved.skills.iter().any(|skill| skill.id == "schedule"));
        assert!(active
            .allowed_tools()
            .unwrap_or_default()
            .iter()
            .any(|tool| tool == "schedule"));
    }
}
