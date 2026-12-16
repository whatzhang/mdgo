//! Headless Agent 执行器：定时任务使用，不依赖聊天页面。
//!
//! 复用 `LoopAgent`、工具注册表、技能激活状态与 LLM 适配层；按任务工具清单做
//! 白名单过滤后执行。后台不挂载 IPC 审批 / 用户提问 Hook，因此不会等待弹窗。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tauri::Manager;
use tokio_util::sync::CancellationToken;

use super::{
    effective_scheduled_tools, now_ms, AgentScheduleRun, AgentScheduleSkillRef, AgentScheduleTask,
};
use crate::core::agent::{loop_tools, loop_hooks, KbSearchConfig};
use crate::core::r#loop::{LlmMessage, LlmRole, LoopAgent, LoopConfig, LoopEvent, TurnOutcome};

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

    let llm_cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner()).clone();
    if llm_cfg.endpoint.trim().is_empty() || llm_cfg.model.trim().is_empty() {
        run.status = "failed".into();
        run.finished_at = Some(now_ms());
        run.duration_ms = Some(now_ms().saturating_sub(started));
        run.error_code = Some("llm_not_configured".into());
        run.error_message = Some("LLM 未配置，请在设置中填写端点地址和模型名称".into());
        return run;
    }

    let active_skills = Arc::new(crate::core::skill::activation::ActiveSkillState::new());
    let mut selected_skills: Vec<crate::core::skill::Skill> = Vec::new();
    for AgentScheduleSkillRef { scope, id } in &task.skills {
        if let Some(sc) = crate::core::skill::SkillScope::from_str(scope) {
            if let Some(skill) = state.skill_registry.get(sc, id) {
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

    let allowed = effective_scheduled_tools(&task.tools);
    let whitelist: HashSet<String> = allowed.iter().cloned().collect();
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
        // 工具是否可用由任务工具白名单决定；技能选择只负责预激活/注入正文。
        skill_gating: false,
        skill_bases: skill_bases(&app, &task.dir_path),
        skill_registry: state.skill_registry.clone(),
        search_sink: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        app_handle: app.clone(),
        cancel: Some(cancel.clone()),
        memory_enabled: true,
    };

    let mut full_registry = loop_tools::build_loop_tool_registry(search_config.clone());
    loop_tools::register_skill_tools(
        &mut full_registry,
        search_config.clone(),
        state.skill_registry.clone(),
        active_skills.clone(),
    );
    let registry = loop_tools::filter_registry(&full_registry, &whitelist);

    let mut system = crate::core::agent::load_agent_rules(&app, "rag_agent.md");
    system.push_str(
        "\n\n[定时任务执行模式]\n你正在无人值守地执行一个定时任务，不能向用户提问，也不能依赖 interactive 审批。\
         请直接使用当前授权工具完成任务；最终回复应是一份可以被单独阅读的结果摘要。",
    );

    let catalog = crate::core::skill::context::build_skill_catalog(&state.skill_registry);
    let skill_instructions = crate::core::skill::context::format_skill_instructions(&selected_skills, 12_000);
    let mut turn_context = format!(
        "当前知识库目录：{}\n\n执行模式：定时 Agent 任务（无人值守）。\n\n{}",
        task.dir_path,
        catalog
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
    config.retry_prepare = Some(Arc::new(
        |session: &mut crate::core::r#loop::Session| session.emergency_compact(),
    ));
    let adapter = loop_tools::build_loop_adapter(&llm_cfg);
    let mut agent = LoopAgent::new(adapter, config, run.id.clone());
    agent.set_turn_context(turn_context);
    agent.set_tools(Arc::new(registry));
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
        if cancelled { "cancelled".into() } else { "success".into() }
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
    run
}
