//! 轻量 workflow 编排（P1-9）。
//!
//! 不是通用 JS 运行时，而是**声明式阶段**：phase 顺序执行，phase 内的 task
//! 并行执行。每个 task 复用现有只读子代理（`run_subagent_impl`），因此审批、
//! 白名单、隔离上下文、工具轨迹全部沿用同一条管线。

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
