//! 聊天 Agent 工具：`agent_schedule`（定时 Agent 任务管理）与 `ai_usage`（只读用量查询）。
//!
//! `agent_schedule` 只在 `scheduled-agent` Skill 激活后可见（由技能门禁控制），
//! 写操作在聊天侧沿用现有审批模式；后台定时执行器中不会暴露此工具。

use async_trait::async_trait;
use chrono::TimeZone;
use serde_json::{Value, json};
use tauri::{Emitter, Manager};

use crate::core::agent_schedule::ops;
use crate::core::agent_schedule::store::AgentScheduleStore;
use crate::core::agent_schedule::{
    AgentScheduleRun, AgentScheduleSkillRef, AgentScheduleTask, AgentScheduleTaskCreate,
    AgentScheduleTaskPatch,
};
use crate::core::r#loop::{Tool, ToolError, ToolRunContext, ToolSpec};

fn trim_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_skills(args: &Value) -> Result<Vec<AgentScheduleSkillRef>, ToolError> {
    let Some(v) = args.get("skills") else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value::<Vec<AgentScheduleSkillRef>>(v.clone())
        .map_err(|e| ToolError::InvalidArgs(format!("skills 参数格式无效: {e}")))
}

fn parse_string_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, ToolError> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(Some(Vec::new()));
    }
    if let Some(s) = v.as_str() {
        return Ok(Some(vec![s.to_string()]));
    }
    let arr = v
        .as_array()
        .ok_or_else(|| ToolError::InvalidArgs(format!("{key} 应为字符串数组")))?;
    let mut out = Vec::new();
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs(format!("{key} 数组元素应为字符串")))?;
        for part in s.split([';', '，', ',']) {
            let v = part.trim();
            if !v.is_empty() {
                out.push(v.to_string());
            }
        }
    }
    Ok(Some(out))
}

fn task_value(task: &AgentScheduleTask) -> Value {
    let mut v = serde_json::to_value(task).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "next_run_local".into(),
            task.next_run_at
                .and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single())
                .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    v
}

fn run_value(run: &AgentScheduleRun) -> Value {
    let mut v = serde_json::to_value(run).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        for (key, ms) in [
            ("scheduled_for_local", run.scheduled_for),
            ("finished_at_local", run.finished_at),
        ] {
            obj.insert(
                key.into(),
                ms.and_then(|m| chrono::Local.timestamp_millis_opt(m).single())
                    .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
        }
    }
    v
}

pub struct AgentScheduleTool {
    cfg: crate::core::agent::KbSearchConfig,
}

impl AgentScheduleTool {
    pub fn new(cfg: crate::core::agent::KbSearchConfig) -> Self {
        Self { cfg }
    }

    fn store(&self) -> AgentScheduleStore {
        self.cfg
            .app_handle
            .state::<AgentScheduleStore>()
            .inner()
            .clone()
    }

    fn ensure_task_in_dir(
        &self,
        store: &AgentScheduleStore,
        task_id: &str,
    ) -> Result<AgentScheduleTask, ToolError> {
        let task = store
            .get_task(task_id)
            .map_err(ToolError::Failed)?
            .ok_or_else(|| ToolError::Failed("任务不存在".into()))?;
        if task.dir_path != self.cfg.dir_path {
            return Err(ToolError::Failed("该任务不属于当前知识库".into()));
        }
        Ok(task)
    }

    fn ensure_run_in_dir(
        &self,
        store: &AgentScheduleStore,
        run_id: &str,
    ) -> Result<AgentScheduleRun, ToolError> {
        let run = store
            .get_run(run_id)
            .map_err(ToolError::Failed)?
            .ok_or_else(|| ToolError::Failed("运行记录不存在".into()))?;
        if run.dir_path != self.cfg.dir_path {
            return Err(ToolError::Failed("该运行记录不属于当前知识库".into()));
        }
        Ok(run)
    }
}

#[async_trait]
impl Tool for AgentScheduleTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            let mut spec = ToolSpec::new(
                "agent_schedule",
                "创建和管理当前知识库的「定时 Agent 任务」：list/get/create/update/remove/set_enabled/run_now/runs/run_detail/retry。\
                 定时任务会在后台按 Cron 周期执行 Agent 指令，并同步到日历；聊天中创建的定时任务与任务页创建的完全一致。\
                 技能和工具都省略/为空时是自动模式（复用主 Agent 技能路由）；任一非空是自定义模式，授权工具 = 手选工具 ∪ 手选技能声明的工具。\
                 allow_writes 默认 false（只读）；需要写入/删除/发送时必须显式设为 true。\
                 当前知识库由会话自动确定，不能传 dir_path/路径。\
                 删除、修改、暂停、立即执行等写操作可能弹出审批，以当前权限模式为准；不要伪造创建结果，一切以工具返回为准。",
                json!({
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["list", "get", "create", "update", "remove", "set_enabled", "run_now", "runs", "run_detail", "retry"],
                            "description": "要执行的操作"
                        },
                        "task_id": { "type": "string", "description": "任务 ID" },
                        "run_id": { "type": "string", "description": "运行记录 ID" },
                        "name": { "type": "string", "description": "任务名称" },
                        "prompt": { "type": "string", "description": "定时执行的 Agent 指令" },
                        "cron": { "type": "string", "description": "5 字段 Cron 表达式，如 0 9 * * 1-5" },
                        "skills": {
                            "type": "array",
                            "description": "要预激活的技能；每项 {scope,id}",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "scope": { "type": "string", "enum": ["system", "global", "project"] },
                                    "id": { "type": "string" }
                                },
                                "required": ["scope", "id"]
                            }
                        },
                        "tools": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "手选工具 key。与 skills 同时省略/为空 = 自动模式；任一非空 = 自定义模式，最终授权为手选工具与手选技能声明工具的并集"
                        },
                        "allow_writes": {
                            "type": "boolean",
                            "description": "是否允许写入、删除、发送等副作用；默认 false（只读）。只有用户明确要求完整权限时才传 true"
                        },
                        "notify_in_app": { "type": "boolean", "description": "完成后是否显示消息提示" },
                        "notify_email": { "type": "boolean", "description": "完成后是否发送邮件" },
                        "email_recipients": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "邮件发送收件人邮箱；notify_email=true 时必填"
                        },
                        "enabled": { "type": "boolean", "description": "set_enabled 的目标状态" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "runs 返回条数上限" }
                    },
                    "required": ["action"]
                }),
            );
            spec.concurrency_safe = false;
            spec
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolRunContext<'_>) -> Result<Value, ToolError> {
        let action = trim_arg(&args, "action").unwrap_or_default();
        let store = self.store();
        ctx.sink
            .on_call(ctx.call_id, "agent_schedule", &action, &args);
        let result: Result<Value, ToolError> = async {
            match action.as_str() {
                "list" => {
                    let tasks = store
                        .list_tasks(&self.cfg.dir_path)
                        .map_err(ToolError::Failed)?;
                    Ok(json!({
                        "knowledge_base": self.cfg.dir_path,
                        "tasks": tasks.iter().map(task_value).collect::<Vec<_>>()
                    }))
                }
                "get" => {
                    let id = trim_arg(&args, "task_id")
                        .ok_or_else(|| ToolError::InvalidArgs("get 需要 task_id".into()))?;
                    let task = self.ensure_task_in_dir(&store, &id)?;
                    let runs = store
                        .list_runs_for_task(&id, 10)
                        .map_err(ToolError::Failed)?;
                    let recent: Vec<Value> = runs.iter().map(run_value).collect();
                    Ok(json!({ "task": task_value(&task), "recent_runs": recent }))
                }
                "create" => {
                    let name = trim_arg(&args, "name")
                        .ok_or_else(|| ToolError::InvalidArgs("create 需要 name".into()))?;
                    let prompt = trim_arg(&args, "prompt")
                        .ok_or_else(|| ToolError::InvalidArgs("create 需要 prompt".into()))?;
                    let cron = trim_arg(&args, "cron")
                        .ok_or_else(|| ToolError::InvalidArgs("create 需要 cron".into()))?;
                    let skills = parse_skills(&args)?;
                    let tools = parse_string_list(&args, "tools")?;
                    let email_recipients =
                        parse_string_list(&args, "email_recipients")?.unwrap_or_default();
                    let input = AgentScheduleTaskCreate {
                        name,
                        prompt,
                        cron,
                        skills,
                        tools: tools.unwrap_or_default(),
                        allow_writes: args
                            .get("allow_writes")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        notify_in_app: args
                            .get("notify_in_app")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true),
                        notify_email: args
                            .get("notify_email")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        email_recipients,
                    };
                    let task = store
                        .create_task(&self.cfg.dir_path, input)
                        .map_err(ToolError::Failed)?;
                    let _ = self
                        .cfg
                        .app_handle
                        .emit("agent_schedule:changed", json!({"task_id": task.id}));
                    Ok(json!({ "created": task_value(&task) }))
                }
                "update" => {
                    let id = trim_arg(&args, "task_id")
                        .ok_or_else(|| ToolError::InvalidArgs("update 需要 task_id".into()))?;
                    let _ = self.ensure_task_in_dir(&store, &id)?;
                    let patch = AgentScheduleTaskPatch {
                        name: trim_arg(&args, "name"),
                        prompt: trim_arg(&args, "prompt"),
                        cron: trim_arg(&args, "cron"),
                        skills: args
                            .get("skills")
                            .map(|_| parse_skills(&args))
                            .transpose()?,
                        tools: parse_string_list(&args, "tools")?,
                        allow_writes: args.get("allow_writes").and_then(|v| v.as_bool()),
                        notify_in_app: args.get("notify_in_app").and_then(|v| v.as_bool()),
                        notify_email: args.get("notify_email").and_then(|v| v.as_bool()),
                        email_recipients: parse_string_list(&args, "email_recipients")?,
                    };
                    if patch.name.is_none()
                        && patch.prompt.is_none()
                        && patch.cron.is_none()
                        && patch.skills.is_none()
                        && patch.tools.is_none()
                        && patch.allow_writes.is_none()
                        && patch.notify_in_app.is_none()
                        && patch.notify_email.is_none()
                        && patch.email_recipients.is_none()
                    {
                        return Err(ToolError::InvalidArgs(
                            "update 至少需要一个要修改的字段".into(),
                        ));
                    }
                    let task = store.update_task(&id, patch).map_err(ToolError::Failed)?;
                    let _ = self
                        .cfg
                        .app_handle
                        .emit("agent_schedule:changed", json!({"task_id": task.id}));
                    Ok(json!({ "updated": task_value(&task) }))
                }
                "remove" => {
                    let id = trim_arg(&args, "task_id")
                        .ok_or_else(|| ToolError::InvalidArgs("remove 需要 task_id".into()))?;
                    let _ = self.ensure_task_in_dir(&store, &id)?;
                    crate::core::agent_schedule::scheduler::cancel_running_for_task(&id);
                    store.soft_delete(&id).map_err(ToolError::Failed)?;
                    let _ = self
                        .cfg
                        .app_handle
                        .emit("agent_schedule:changed", json!({"task_id": id}));
                    Ok(json!({ "removed": id }))
                }
                "set_enabled" => {
                    let id = trim_arg(&args, "task_id")
                        .ok_or_else(|| ToolError::InvalidArgs("set_enabled 需要 task_id".into()))?;
                    let enabled =
                        args.get("enabled")
                            .and_then(|v| v.as_bool())
                            .ok_or_else(|| {
                                ToolError::InvalidArgs("set_enabled 需要 enabled 布尔值".into())
                            })?;
                    let _ = self.ensure_task_in_dir(&store, &id)?;
                    let task = store.set_enabled(&id, enabled).map_err(ToolError::Failed)?;
                    let _ = self
                        .cfg
                        .app_handle
                        .emit("agent_schedule:changed", json!({"task_id": task.id}));
                    Ok(json!({ "task": task_value(&task) }))
                }
                "run_now" => {
                    let id = trim_arg(&args, "task_id")
                        .ok_or_else(|| ToolError::InvalidArgs("run_now 需要 task_id".into()))?;
                    let _ = self.ensure_task_in_dir(&store, &id)?;
                    let run = ops::enqueue_manual(&store, &id).map_err(ToolError::Failed)?;
                    let _ = self.cfg.app_handle.emit(
                        "agent_schedule:changed",
                        json!({"task_id": id, "run_id": run.id, "status": "queued"}),
                    );
                    Ok(json!({ "queued": run_value(&run) }))
                }
                "runs" => {
                    let limit = args
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(20)
                        .clamp(1, 100) as usize;
                    let filter_task = trim_arg(&args, "task_id");
                    let runs = if let Some(id) = filter_task {
                        let _ = self.ensure_task_in_dir(&store, &id)?;
                        store
                            .list_runs_for_task(&id, limit)
                            .map_err(ToolError::Failed)?
                    } else {
                        store
                            .list_runs(&self.cfg.dir_path, limit)
                            .map_err(ToolError::Failed)?
                    };
                    let out: Vec<Value> = runs.iter().map(run_value).collect();
                    Ok(json!({ "runs": out }))
                }
                "run_detail" => {
                    let id = trim_arg(&args, "run_id")
                        .ok_or_else(|| ToolError::InvalidArgs("run_detail 需要 run_id".into()))?;
                    let run = self.ensure_run_in_dir(&store, &id)?;
                    Ok(json!({ "run": run_value(&run) }))
                }
                "retry" => {
                    let id = trim_arg(&args, "run_id")
                        .ok_or_else(|| ToolError::InvalidArgs("retry 需要 run_id".into()))?;
                    let _ = self.ensure_run_in_dir(&store, &id)?;
                    let run = ops::retry_run(&store, &id).map_err(ToolError::Failed)?;
                    let _ = self.cfg.app_handle.emit(
                        "agent_schedule:changed",
                        json!({"task_id": run.task_id, "run_id": run.id, "status": "queued"}),
                    );
                    Ok(json!({ "queued": run_value(&run) }))
                }
                other => Err(ToolError::InvalidArgs(format!("未知 action: {other}"))),
            }
        }
        .await;

        match &result {
            Ok(v) => {
                let text = serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".into());
                ctx.sink
                    .on_result(ctx.call_id, "agent_schedule", true, &action, Some(&text));
            }
            Err(e) => {
                let msg = e.to_string();
                ctx.sink
                    .on_result(ctx.call_id, "agent_schedule", false, &msg, Some(&msg));
            }
        }
        result
    }
}

/// 只读 AI 使用统计 / usage 查询工具。
pub struct AiUsageTool {
    cfg: crate::core::agent::KbSearchConfig,
}

impl AiUsageTool {
    pub fn new(cfg: crate::core::agent::KbSearchConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Tool for AiUsageTool {
    fn spec(&self) -> &ToolSpec {
        static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| {
            let mut spec = ToolSpec::new(
                "ai_usage",
                "只读查询当前知识库最近 N 天的 AI 使用统计（AI 调用/消息/会话/Token）与 usage 事件汇总。用于定时生成活跃度/用量报告；不返回原始提示词和完整日志正文。",
                json!({
                    "type": "object",
                    "properties": {
                        "days": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 365,
                            "description": "统计最近 N 天，默认 7，最大 365"
                        }
                    }
                }),
            );
            spec.concurrency_safe = true;
            spec
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolRunContext<'_>) -> Result<Value, ToolError> {
        let days = args
            .get("days")
            .and_then(|v| v.as_u64())
            .unwrap_or(7)
            .clamp(1, 365) as u32;
        ctx.sink
            .on_call(ctx.call_id, "ai_usage", &format!("days={days}"), &args);
        let dir_path = self.cfg.dir_path.clone();
        let state = self.cfg.app_handle.state::<crate::AppState>();
        let ai = crate::commands::stats::stats_ai_usage(state, dir_path.clone(), Some(days))
            .await
            .map_err(|e| ToolError::Failed(format!("查询 AI 使用统计失败: {e}")))?;
        let today = chrono::Local::now().date_naive();
        let from = (today - chrono::Duration::days(i64::from(days) - 1))
            .format("%Y-%m-%d")
            .to_string();
        let to = today.format("%Y-%m-%d").to_string();
        let state2 = self.cfg.app_handle.state::<crate::AppState>();
        let usage = crate::commands::usage::usage_summary(
            state2,
            dir_path,
            from.clone(),
            to.clone(),
            None,
            None,
        )
        .await
        .map_err(|e| ToolError::Failed(format!("查询 usage 汇总失败: {e}")))?;
        let value = json!({
            "days": days,
            "from": from,
            "to": to,
            "ai_usage": ai,
            "usage_summary": usage
        });
        let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
        ctx.sink
            .on_result(ctx.call_id, "ai_usage", true, "ok", Some(&text));
        Ok(Value::String(text))
    }
}
