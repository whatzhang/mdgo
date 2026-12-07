//! Goal / 有界轮次（P1-9）。
//!
//! Goal 是会话级、可持久化的长期目标；每轮 turn 开始记一次 round，达到
//! `max_rounds` 后 loop 停止并提示。目标本身不调用模型，只提供状态与 cap；
//! workflow 编排在 `workflow.rs`。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Goal {
    pub id: String,
    pub objective: String,
    pub max_rounds: u32,
    pub rounds_used: u32,
    /// active / completed / blocked
    pub status: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RoundState {
    NoGoal,
    Active { remaining: u32 },
    Exhausted,
}

fn goals() -> &'static Mutex<HashMap<String, Goal>> {
    static G: OnceLock<Mutex<HashMap<String, Goal>>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 保守内存上限：最多 256 个会话 goal；90 天未触碰的清理。
const MAX_GOALS: usize = 256;
const GOAL_TTL_SECS: u64 = 90 * 24 * 3600;

fn prune_goals(map: &mut HashMap<String, Goal>) {
    let now = now_secs();
    map.retain(|_, g| now.saturating_sub(g.updated_at) <= GOAL_TTL_SECS);
    while map.len() >= MAX_GOALS {
        if let Some(oldest) = map.values().min_by_key(|g| g.updated_at).map(|g| g.id.clone()) {
            map.retain(|_, g| g.id != oldest);
        } else {
            break;
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 创建/替换当前会话的 goal；上限 clamp 到 1..100。
pub fn create(session_id: &str, objective: &str, max_rounds: u32) -> Goal {
    let goal = Goal {
        id: format!("goal_{}", uuid::Uuid::new_v4()),
        objective: objective.trim().to_string(),
        max_rounds: max_rounds.clamp(1, 100),
        rounds_used: 0,
        status: "active".into(),
        updated_at: now_secs(),
    };
    if let Ok(mut map) = goals().lock() {
        prune_goals(&mut map);
        map.insert(session_id.to_string(), goal.clone());
    }
    goal
}

pub fn get(session_id: &str) -> Option<Goal> {
    goals()
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).cloned())
}

/// turn 开始记一轮；达到 cap 返回 Exhausted（由 loop 停止本 turn）。
pub fn begin_round(session_id: &str) -> RoundState {
    let Ok(mut map) = goals().lock() else {
        return RoundState::NoGoal;
    };
    prune_goals(&mut map);
    let Some(goal) = map.get_mut(session_id) else {
        return RoundState::NoGoal;
    };    if goal.status != "active" {
        return RoundState::NoGoal;
    }
    if goal.rounds_used >= goal.max_rounds {
        goal.status = "blocked".into();
        goal.updated_at = now_secs();
        return RoundState::Exhausted;
    }
    goal.rounds_used += 1;
    goal.updated_at = now_secs();
    RoundState::Active {
        remaining: goal.max_rounds.saturating_sub(goal.rounds_used),
    }
}

pub fn complete(session_id: &str) -> Option<Goal> {
    let mut map = goals().lock().ok()?;
    let goal = map.get_mut(session_id)?;
    goal.status = "completed".into();
    goal.updated_at = now_secs();
    Some(goal.clone())
}

/// 暂停：只影响 active；已暂停/完成/阻塞保持不变。
pub fn pause(session_id: &str) -> Option<Goal> {
    let mut map = goals().lock().ok()?;
    let goal = map.get_mut(session_id)?;
    if goal.status == "active" {
        goal.status = "paused".into();
        goal.updated_at = now_secs();
    }
    Some(goal.clone())
}

/// 继续：paused 恢复 active；blocked 且还有剩余轮次时恢复 active。
pub fn resume(session_id: &str) -> Option<Goal> {
    let mut map = goals().lock().ok()?;
    let goal = map.get_mut(session_id)?;
    if goal.status == "paused"
        || (goal.status == "blocked" && goal.rounds_used < goal.max_rounds)
    {
        goal.status = "active".into();
        goal.updated_at = now_secs();
    }
    Some(goal.clone())
}

/// 编辑目标/轮次上限；若原为 blocked 且新上限仍有余量，则恢复 active。
pub fn update(
    session_id: &str,
    objective: Option<&str>,
    max_rounds: Option<u32>,
) -> Option<Goal> {
    let mut map = goals().lock().ok()?;
    let goal = map.get_mut(session_id)?;
    if let Some(obj) = objective {
        let obj = obj.trim();
        if !obj.is_empty() {
            goal.objective = obj.to_string();
        }
    }
    if let Some(max) = max_rounds {
        goal.max_rounds = max.clamp(1, 100);
    }
    if goal.status == "blocked" && goal.rounds_used < goal.max_rounds {
        goal.status = "active".into();
    }
    goal.updated_at = now_secs();
    Some(goal.clone())
}

#[allow(dead_code)]
pub fn block(session_id: &str, _reason: &str) -> Option<Goal> {
    let mut map = goals().lock().ok()?;
    let goal = map.get_mut(session_id)?;
    goal.status = "blocked".into();
    goal.updated_at = now_secs();
    Some(goal.clone())
}

/// 序列化为会话事件（跨重启恢复）。
pub fn snapshot_json(session_id: &str) -> Option<String> {
    get(session_id).and_then(|g| serde_json::to_string(&g).ok())
}

pub fn restore_json(session_id: &str, json: &str) {
    if let Ok(goal) = serde_json::from_str::<Goal>(json) {
        if let Ok(mut map) = goals().lock() {
            map.insert(session_id.to_string(), goal);
        }
    }
}

pub fn clear(session_id: &str) {
    if let Ok(mut map) = goals().lock() {
        map.remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_round_cap_stops_after_max() {
        let sid = format!("goal-test-{}", std::process::id());
        let g = create(&sid, "完成报告", 2);
        assert_eq!(g.max_rounds, 2);
        assert!(matches!(begin_round(&sid), RoundState::Active { remaining: 1 }));
        assert!(matches!(begin_round(&sid), RoundState::Active { remaining: 0 }));
        assert_eq!(begin_round(&sid), RoundState::Exhausted);
        assert_eq!(get(&sid).unwrap().status, "blocked");
    }

    #[test]
    fn goal_pause_resume_and_update() {
        let sid = format!("goal-pause-{}", std::process::id());
        create(&sid, "old", 2);
        assert_eq!(pause(&sid).unwrap().status, "paused");
        assert_eq!(begin_round(&sid), RoundState::NoGoal);
        assert_eq!(resume(&sid).unwrap().status, "active");
        let g = update(&sid, Some("new"), Some(5)).unwrap();
        assert_eq!(g.objective, "new");
        assert_eq!(g.max_rounds, 5);
        assert!(matches!(begin_round(&sid), RoundState::Active { .. }));
    }

    #[test]
    fn goal_snapshot_restores() {
        let sid = format!("goal-restore-{}", std::process::id());
        create(&sid, "x", 5);
        let json = snapshot_json(&sid).unwrap();
        let sid2 = format!("{sid}-2");
        restore_json(&sid2, &json);
        assert_eq!(get(&sid2).unwrap().objective, "x");
    }
}
