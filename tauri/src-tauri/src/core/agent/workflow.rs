//! 轻量 workflow 编排（P1-9）。
//!
//! 不是通用 JS 运行时，而是**声明式阶段**：phase 顺序执行，phase 内的 task
//! 并行执行。每个 task 复用现有只读子代理（`run_subagent_impl`），因此审批、
//! 白名单、隔离上下文、工具轨迹全部沿用同一条管线。

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct WorkflowPhase {
    pub name: String,
    pub tasks: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct WorkflowSpec {
    pub name: String,
    pub phases: Vec<WorkflowPhase>,
}

const MAX_PHASES: usize = 5;
const MAX_TASKS_PER_PHASE: usize = 4;

impl WorkflowSpec {
    /// 从模型 JSON 解析并做硬约束（phase/task 上限，空 task 拒绝）。
    pub fn parse(value: &serde_json::Value) -> Result<Self, String> {
        let name = value
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("workflow")
            .trim()
            .to_string();
        let raw_phases = value
            .get("phases")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "phases 必须是非空数组".to_string())?;
        if raw_phases.is_empty() {
            return Err("phases 不能为空".into());
        }
        if raw_phases.len() > MAX_PHASES {
            return Err(format!("phases 最多 {MAX_PHASES} 个"));
        }
        let mut phases = Vec::with_capacity(raw_phases.len());
        for (i, p) in raw_phases.iter().enumerate() {
            let phase_name = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let phase_name = if phase_name.is_empty() {
                format!("phase-{}", i + 1)
            } else {
                phase_name
            };
            let tasks: Vec<String> = p
                .get("tasks")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if tasks.is_empty() {
                return Err(format!("phase {phase_name} 至少需要一个 task"));
            }
            if tasks.len() > MAX_TASKS_PER_PHASE {
                return Err(format!("phase {phase_name} 最多 {MAX_TASKS_PER_PHASE} 个 task"));
            }
            phases.push(WorkflowPhase { name: phase_name, tasks });
        }
        Ok(Self { name, phases })
    }

    pub fn task_count(&self) -> usize {
        self.phases.iter().map(|p| p.tasks.len()).sum()
    }
}

/// 全局权威锁：同一进程内任意时刻只允许一个 Workflow 运行（控制台手动运行与
/// Agent 工具 `workflow_run`、多窗口/刷新后都共用这一份注册表）。
static ACTIVE_WORKFLOW: OnceLock<Mutex<Option<ActiveWorkflowEntry>>> = OnceLock::new();

fn active_registry() -> &'static Mutex<Option<ActiveWorkflowEntry>> {
    ACTIVE_WORKFLOW.get_or_init(|| Mutex::new(None))
}

struct ActiveWorkflowEntry {
    info: ActiveWorkflowInfo,
    token: CancellationToken,
}

/// 当前活跃 Workflow 的只读信息（供运行查询/跨窗口锁定显示）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ActiveWorkflowInfo {
    pub run_id: String,
    pub started_at: u64,
    pub total_tasks: usize,
    /// 来源：console（控制台手动运行）或 agent_tool（模型调用 workflow_run）。
    pub source: String,
}

pub fn active_workflow() -> Option<ActiveWorkflowInfo> {
    active_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|e| e.info.clone())
}

/// 取消指定 run；只有 run_id 与当前活跃运行匹配时才生效。
pub fn cancel_workflow(run_id: &str) -> bool {
    let guard = active_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(entry) if entry.info.run_id == run_id => {
            entry.token.cancel();
            true
        }
        _ => false,
    }
}

/// 全局单活跃 Workflow 租约：获取成功即持有权威锁，Drop 时自动释放并清理注册表。
pub struct WorkflowLease {
    run_id: String,
    token: CancellationToken,
}

impl WorkflowLease {
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

}

impl Drop for WorkflowLease {
    fn drop(&mut self) {
        let mut guard = active_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let same = guard
            .as_ref()
            .map(|e| e.info.run_id == self.run_id)
            .unwrap_or(false);
        if same {
            *guard = None;
        }
    }
}

/// 尝试取得全局唯一 Workflow 运行权。失败时给出当前活跃运行的 run_id 与来源。
pub fn acquire_workflow(
    run_id: &str,
    total_tasks: usize,
    source: &str,
) -> Result<WorkflowLease, String> {
    let mut guard = active_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.as_ref() {
        return Err(format!(
            "已有 Workflow 正在运行（run_id={}，来源={}，开始时间={}）。同一时间只允许一个 Workflow；请等待其完成或先在对应会话中取消。",
            entry.info.run_id, entry.info.source, entry.info.started_at
        ));
    }
    let token = CancellationToken::new();
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    *guard = Some(ActiveWorkflowEntry {
        info: ActiveWorkflowInfo {
            run_id: run_id.to_string(),
            started_at,
            total_tasks,
            source: source.to_string(),
        },
        token: token.clone(),
    });
    Ok(WorkflowLease {
        run_id: run_id.to_string(),
        token,
    })
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    #[test]
    fn single_active_workflow_lease() {
        let lease = acquire_workflow("wf-test-1", 2, "console").expect("首次应取得锁");
        assert!(acquire_workflow("wf-test-2", 1, "agent_tool").is_err());
        assert_eq!(active_workflow().unwrap().run_id, "wf-test-1");
        assert!(cancel_workflow("wf-test-1"));
        assert!(lease.token().is_cancelled());
        assert!(!cancel_workflow("wf-test-2"));
        drop(lease);
        assert!(active_workflow().is_none());
        let lease2 = acquire_workflow("wf-test-2", 1, "agent_tool").expect("释放后可再次获取");
        drop(lease2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_phases_and_rejects_empty() {
        let v = serde_json::json!({
            "name": "调研",
            "phases": [
                {"name": "并行收集", "tasks": ["查 A", "查 B"]},
                {"tasks": ["汇总"]}
            ]
        });
        let spec = WorkflowSpec::parse(&v).unwrap();
        assert_eq!(spec.phases.len(), 2);
        assert_eq!(spec.task_count(), 3);
        assert_eq!(spec.phases[1].name, "phase-2");
        assert!(WorkflowSpec::parse(&serde_json::json!({"phases": []})).is_err());
        assert!(WorkflowSpec::parse(&serde_json::json!({"phases": [{"tasks": []}]})).is_err());
    }
}
