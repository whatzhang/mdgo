//! 事件溯源会话（第一天地基）——对齐 DeepSeek Harness `Session`（`docs/.../architecture-report.md` §4.1）。
//!
//! 会话是**仅追加**的事件日志；LLM 历史由 `derive_history` **派生**（增量缓存），
//! 从不单独存储。不变式：**"模型可见即已记录"**——任何进入模型请求的消息必须来自
//! `derive_history` 的投影，由 loop 运行时保证。
//!
//! 本模块为纯逻辑（可单测）；SQLite `session_events` 持久化在 Phase 3 接入（`commands/llm.rs`
//! 改造时），本层只暴露 `append`/`events`/`derive_history`，不感知存储。

use std::collections::{HashMap, HashSet};

use super::types::{ContentBlock, LlmMessage, LlmRole, TokenUsage, ToolCall};

/// 单条工具结果进入**模型历史**的字符上限（UI/日志仍保留完整结果）。
///
/// 一次 `grep` 最多 60k 字符、`webfetch` 50k、`read_document` 无局部上限；若原样进历史，
/// 两三条就能把上下文撑爆。截断保留首尾（尾部常含结论/错误），中间用标记说明。
pub const MAX_TOOL_RESULT_CHARS: usize = 24_000;

/// 单次请求历史中**所有**工具结果的累计字符预算。
///
/// 超出后从最旧的结果开始清理为占位符（保留 tool_call 配对与 `is_error`），
/// 既保住协议合法性，又让"最近几步"始终完整可见。
pub const MAX_HISTORY_TOOL_RESULT_CHARS: usize = 120_000;

/// 触发"溢出压缩"的**整段历史**字符阈值。
///
/// 与 [`MAX_HISTORY_TOOL_RESULT_CHARS`] 是两个独立旋钮：前者只约束工具结果内容的
/// 保留量，这里约束的是"模型可见上下文总量"（还含用户消息/助手文本/tool_call 参数）。
/// 之前直接复用工具结果预算，调任何一个都会同时改变另一侧行为。
pub const COMPACT_TRIGGER_CHARS: usize = 120_000;

/// 工具结果进入历史时的两级字符预算（由 [`super::budget::ContextBudget`] 换算得到）。
///
/// - `item_chars`：单条结果的上限，超出则做「保头 + 保尾 + 剪枝标记」（可续读，不丢全文语义）；
/// - `total_chars`：历史中所有工具结果的累计上限，超出的旧结果退化为「头部摘要 + 续读提示」。
///
/// `Default` 保持改造前的 24k / 120k 行为，便于测试与旧路径按需回退。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolResultLimits {
    pub item_chars: usize,
    pub total_chars: usize,
}

impl Default for ToolResultLimits {
    fn default() -> Self {
        Self {
            item_chars: MAX_TOOL_RESULT_CHARS,
            total_chars: MAX_HISTORY_TOOL_RESULT_CHARS,
        }
    }
}

/// 超长工具结果的剪枝标记（放在正文最前，模型先知道"这是片段"）。
fn prune_marker(total: usize, kept: usize) -> String {
    format!(
        "（工具结果已按上下文预算剪枝：原 {total} 字符，保留首尾共 {kept} 字符，中间省略；\
         如需更多内容，请用同一工具缩小范围或带 offset 续读）"
    )
}

/// 把超长工具结果剪成「头 4/5 + 尾 1/5 + 标记」。
///
/// 保尾的原因：错误信息/结论/汇总常常在末尾。剪枝是**可逆**的——模型可以再用
/// `read offset` / `grep` 等参数续读，而不是像旧实现那样整条清空。
pub(crate) fn prune_tool_result(content: &str, keep_chars: usize) -> String {
    let total = content.chars().count();
    if keep_chars == 0 || total <= keep_chars {
        return content.to_string();
    }
    let head_len = keep_chars * 4 / 5;
    let tail_len = keep_chars.saturating_sub(head_len).max(1);
    let head: String = content.chars().take(head_len).collect();
    let tail: String = content
        .chars()
        .rev()
        .take(tail_len)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    let kept = head_len + tail_len;
    format!(
        "{}\n{}\n…（中间省略 {} 字符）…\n{}",
        prune_marker(total, kept),
        head,
        total.saturating_sub(kept),
        tail
    )
}

/// 累计预算用尽后的旧结果占位：保留开头一小段，避免模型完全失去线索。
fn pruned_placeholder(content: &str) -> String {
    const HEAD_CHARS: usize = 200;
    let total = content.chars().count();
    let head: String = content.chars().take(HEAD_CHARS).collect();
    format!(
        "（该工具结果已清理（按上下文预算）：原 {total} 字符，仅保留开头 {} 字符；\
         如需完整内容，请用同一工具缩小范围或带 offset 续读）\n{head}",
        head.chars().count()
    )
}

/// turn 结束原因。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TurnEndReason {
    Completed,
    Blocked,
    Aborted,
    Error,
    MaxTokens,
    MaxTurns,
    /// 历史兼容：旧会话事件可能包含 GoalLimit；目标功能已移除，不再产生该值。
    GoalLimit,
    ContentFilter,
    Interrupted,
}

/// 会话事件（持久事实的最小词汇表，对齐 DSH SessionEventMap 子集）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionEvent {
    TurnStart { turn: u32 },
    TurnEnd { turn: u32, reason: TurnEndReason },
    StepStart { turn: u32, step: u32 },
    StepEnd { turn: u32, step: u32 },
    /// 用户/注入上下文消息
    UserMessage { id: String, content: String, source: String },
    /// 组装后的助手消息（含工具调用与用量）
    AssistantMessage {
        content: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<TokenUsage>,
        #[serde(default)]
        interrupted: bool,
    },
    /// 一次工具执行（记录模型发起的调用）
    ToolCall { call_id: String, name: String, arguments: String },
    /// 工具执行结果（`call_id` 与 AssistantMessage.tool_calls 配对）
    ToolResult { call_id: String, content: String, is_error: bool },
    /// 会话级任务清单快照（P1-4：跨轮恢复；内容为 JSON `[[done,text]]`）
    TodoChanged { items_json: String },
    /// 历史兼容：旧会话事件可能包含 goal 快照；目标功能已移除，不再写入，
    /// 仅保留反序列化以兼容既有会话日志。
    GoalChanged { goal_json: String },
    /// 已批准的计划快照（P1-4：随会话恢复；内容为 Plan JSON）
    PlanChanged { plan_json: String },
    /// 压缩摘要（shadowed 为被遮蔽的事件 seq，供回放/统计）
    CompactionSummary { summary: String, shadowed_seqs: Vec<u64> },
    /// 轻量治理审计事件（交互请求/决定/取消；只含摘要与哈希，不进入模型历史）
    Governance { event_json: String },
}

impl SessionEvent {
    /// 事件类型判别（持久化索引/查询用，与变体名一一对应）。
    pub fn type_name(&self) -> &'static str {
        match self {
            SessionEvent::TurnStart { .. } => "turn_start",
            SessionEvent::TurnEnd { .. } => "turn_end",
            SessionEvent::StepStart { .. } => "step_start",
            SessionEvent::StepEnd { .. } => "step_end",
            SessionEvent::UserMessage { .. } => "user_message",
            SessionEvent::AssistantMessage { .. } => "assistant_message",
            SessionEvent::ToolCall { .. } => "tool_call",
            SessionEvent::ToolResult { .. } => "tool_result",
            SessionEvent::TodoChanged { .. } => "todo_changed",
            SessionEvent::GoalChanged { .. } => "goal_changed",
            SessionEvent::PlanChanged { .. } => "plan_changed",
            SessionEvent::CompactionSummary { .. } => "compaction_summary",
            SessionEvent::Governance { .. } => "governance",
        }
    }
}

/// 一条带序号的事件。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PersistedEvent {
    pub seq: u64,
    pub event: SessionEvent,
}

/// 事件溯源会话。
#[derive(Debug, Clone)]
pub struct Session {
    /// 会话 ID
    id: String,
    /// 仅追加日志（seq 单调递增）
    events: Vec<PersistedEvent>,
    /// 派生缓存（`dirty` 时失效）
    derived: Vec<LlmMessage>,
    /// 派生缓存对应的工具结果预算（预算变化也要失效，否则会复用旧口径的结果）
    derived_limits: ToolResultLimits,
    dirty: bool,
    /// 当前 turn/step（供 loop 用）
    current_turn: u32,
    current_step: u32,
}

impl Session {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            events: Vec::new(),
            derived: Vec::new(),
            derived_limits: ToolResultLimits::default(),
            dirty: true,
            current_turn: 0,
            current_step: 0,
        }
    }

    /// 从持久化事件恢复会话（append-only 日志的读路径）。
    ///
    /// 恢复时做一次**语义修复**：补齐崩溃/取消留下的未配对 tool_call、未关闭的
    /// step/turn。修复只追加 synthetic closer，不删除/改写历史，保证 replay 平衡。
    pub fn from_events(id: impl Into<String>, mut events: Vec<PersistedEvent>) -> Self {
        events.sort_by_key(|e| e.seq);

        let mut pending_calls: HashSet<String> = HashSet::new();
        let mut completed_calls: HashSet<String> = HashSet::new();
        let mut step_open = false;
        let mut turn_open = false;
        for e in &events {
            match &e.event {
                SessionEvent::TurnStart { .. } => { turn_open = true; step_open = false; }
                SessionEvent::TurnEnd { .. } => { turn_open = false; step_open = false; }
                SessionEvent::StepStart { .. } => { step_open = true; }
                SessionEvent::StepEnd { .. } => { step_open = false; }
                SessionEvent::AssistantMessage { tool_calls, .. } => {
                    for tc in tool_calls {
                        pending_calls.insert(tc.id.clone());
                    }
                }
                SessionEvent::ToolResult { call_id, .. } => {
                    completed_calls.insert(call_id.clone());
                }
                _ => {}
            }
        }

        let mut next_seq = events.last().map(|e| e.seq + 1).unwrap_or(0);
        for call_id in pending_calls.difference(&completed_calls) {
            events.push(PersistedEvent {
                seq: next_seq,
                event: SessionEvent::ToolResult {
                    call_id: call_id.clone(),
                    content: "（会话恢复：工具执行在进程中断时未完成）".to_string(),
                    is_error: true,
                },
            });
            next_seq += 1;
        }
        if step_open {
            let step = events.iter().rev().find_map(|e| match &e.event {
                SessionEvent::StepStart { step, .. } => Some(*step),
                _ => None,
            }).unwrap_or(0);
            let turn = events.iter().rev().find_map(|e| match &e.event {
                SessionEvent::TurnStart { turn } => Some(*turn),
                _ => None,
            }).unwrap_or(1);
            events.push(PersistedEvent {
                seq: next_seq,
                event: SessionEvent::StepEnd { turn, step },
            });
            next_seq += 1;
        }
        if turn_open {
            let turn = events.iter().rev().find_map(|e| match &e.event {
                SessionEvent::TurnStart { turn } => Some(*turn),
                _ => None,
            }).unwrap_or(1);
            events.push(PersistedEvent {
                seq: next_seq,
                event: SessionEvent::TurnEnd { turn, reason: TurnEndReason::Interrupted },
            });
        }

        let current_turn = events
            .iter()
            .filter(|e| matches!(&e.event, SessionEvent::TurnStart { .. }))
            .count() as u32;
        let current_step = events
            .iter()
            .rev()
            .find_map(|e| match &e.event {
                SessionEvent::StepStart { step, .. } => Some(*step),
                SessionEvent::TurnStart { .. } => Some(0),
                _ => None,
            })
            .unwrap_or(0);
        Self {
            id: id.into(),
            events,
            derived: Vec::new(),
            derived_limits: ToolResultLimits::default(),
            dirty: true,
            current_turn,
            current_step,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// 追加事件，返回其 seq。
    pub fn append(&mut self, ev: SessionEvent) -> u64 {
        let seq = self.events.last().map(|e| e.seq + 1).unwrap_or(0);
        if matches!(&ev, SessionEvent::StepStart { .. }) {
            self.current_step += 1;
        }
        if matches!(&ev, SessionEvent::TurnStart { .. }) {
            self.current_turn += 1;
            self.current_step = 0;
        }
        self.events.push(PersistedEvent { seq, event: ev });
        self.dirty = true;
        seq
    }

    pub fn events(&self) -> &[PersistedEvent] {
        &self.events
    }

    pub fn current_turn(&self) -> u32 {
        self.current_turn
    }

    pub fn current_step(&self) -> u32 {
        self.current_step
    }

    /// 派生模型可见历史（增量缓存；工具调用/结果配对，孤儿被剔除）。
    ///
    /// 配对规则（对齐 OpenAI 协议与 `core::chat_types::group_tool_units`）：
    /// 一个 `call_id` 只有同时出现在 `AssistantMessage.tool_calls` **和** `ToolResult` 事件中
    /// 才视为已配对——未配对的工具调用不重放（assistant 侧剔除）、孤儿 tool 结果不重放
    /// （tool 侧剔除），避免 OpenAI 协议因 tool_call 无配对结果而拒绝请求。
    pub fn derive_history(&mut self) -> Vec<LlmMessage> {
        self.derive_history_with(ToolResultLimits::default())
    }

    /// 派生模型可见历史，并按给定预算剪枝工具结果。
    ///
    /// 与 [`Self::derive_history`] 的唯一区别是工具结果预算：生产路径由
    /// `ContextBudget` 换算（单条 / 累计都是 token 口径），测试与旧路径用默认值。
    pub fn derive_history_with(&mut self, limits: ToolResultLimits) -> Vec<LlmMessage> {
        if !self.dirty && !self.derived.is_empty() && self.derived_limits == limits {
            return self.derived.clone();
        }
        // 0) 压缩遮蔽集（可能有多条 CompactionSummary 叠加）
        let mut shadowed: HashSet<u64> = HashSet::new();
        for ev in &self.events {
            if let SessionEvent::CompactionSummary { shadowed_seqs, .. } = &ev.event {
                shadowed.extend(shadowed_seqs.iter().copied());
            }
        }
        // 1) 工具结果累计预算：从最新往回保留，放不下的旧结果退化为「头部摘要 + 续读提示」
        //    （保留事件本身 → tool_call 配对不受影响，只压缩内容）
        //    单条按 `item_chars` 计入有效大小：超长结果会被保头保尾剪枝，不该按全长占预算。
        let mut kept_results: HashSet<u64> = HashSet::new();
        let mut result_budget = 0usize;
        for ev in self.events.iter().rev() {
            if shadowed.contains(&ev.seq) {
                continue;
            }
            if let SessionEvent::ToolResult { content, .. } = &ev.event {
                let n = content.chars().count().min(limits.item_chars);
                if result_budget + n <= limits.total_chars {
                    kept_results.insert(ev.seq);
                    result_budget += n;
                }
            }
        }
        // 2) 两遍：先收集配对关系（只统计未被遮蔽的事件），再投影。
        let mut has_result: HashMap<&str, ()> = HashMap::new(); // call_id -> 存在结果
        let mut assistant_call: HashMap<&str, ()> = HashMap::new(); // call_id -> 存在 assistant 调用
        for ev in &self.events {
            if shadowed.contains(&ev.seq) {
                continue;
            }
            match &ev.event {
                SessionEvent::AssistantMessage { tool_calls, .. } => {
                    for tc in tool_calls {
                        assistant_call.insert(tc.id.as_str(), ());
                    }
                }
                SessionEvent::ToolResult { call_id, .. } => {
                    has_result.insert(call_id.as_str(), ());
                }
                _ => {}
            }
        }

        let mut out: Vec<LlmMessage> = Vec::new();
        // 压缩摘要统一放在历史**最前面**：它替代的是"最早的一段上下文"，
        // 若按事件顺序追加到末尾，模型会把摘要当成最新的用户指令（且历史首条会变成
        // assistant，协议上也很别扭）。多条摘要按产生顺序合并成一条。
        let summaries: Vec<&str> = self
            .events
            .iter()
            .filter(|e| !shadowed.contains(&e.seq))
            .filter_map(|e| match &e.event {
                SessionEvent::CompactionSummary { summary, .. } => Some(summary.as_str()),
                _ => None,
            })
            .collect();
        if !summaries.is_empty() {
            out.push(LlmMessage::text(
                LlmRole::User,
                format!("[历史摘要（上下文压缩）]{}", summaries.join("\n")),
            ));
        }
        for ev in &self.events {
            if shadowed.contains(&ev.seq) {
                continue;
            }
            match &ev.event {
                SessionEvent::UserMessage { content, .. } => {
                    out.push(LlmMessage::text(LlmRole::User, content.clone()));
                }
                SessionEvent::AssistantMessage { content, tool_calls, .. } => {
                    let mut blocks: Vec<ContentBlock> = Vec::new();
                    if !content.is_empty() {
                        blocks.push(ContentBlock::Text(content.clone()));
                    }
                    // 只保留已配对（有结果）的工具调用
                    let kept: Vec<&ToolCall> =
                        tool_calls.iter().filter(|tc| has_result.contains_key(tc.id.as_str())).collect();
                    for tc in &kept {
                        blocks.push(ContentBlock::ToolCall((*tc).clone()));
                    }
                    // 空消息（无文本且无有效工具调用）不进入历史
                    if !blocks.is_empty() {
                        out.push(LlmMessage { role: LlmRole::Assistant, content: blocks });
                    }
                }
                SessionEvent::ToolResult { call_id, content, is_error } => {
                    // 只重放已配对（有 assistant 调用）的工具结果
                    if assistant_call.contains_key(call_id.as_str()) {
                        let body = if kept_results.contains(&ev.seq) {
                            // 命中累计预算：单条仍超出上限时做「保头 + 保尾 + 标记」
                            if content.chars().count() > limits.item_chars {
                                prune_tool_result(content, limits.item_chars)
                            } else {
                                content.clone()
                            }
                        } else {
                            // 累计预算用尽：保留开头一小段，避免模型完全失去线索
                            pruned_placeholder(content)
                        };
                        out.push(LlmMessage {
                            role: LlmRole::Tool,
                            content: vec![ContentBlock::ToolResult {
                                tool_call_id: call_id.clone(),
                                content: body,
                                is_error: *is_error,
                            }],
                        });
                    }
                }
                // 压缩摘要已在上面统一前置，这里不再重复注入
                SessionEvent::CompactionSummary { .. } => {}
                // turn/step 等非模型可见事件不进入历史
                _ => {}
            }
        }
        self.derived = out.clone();
        self.derived_limits = limits;
        self.dirty = false;
        out
    }

    /// 溢出恢复：把最旧的若干个 **step** 整体遮蔽为一条压缩摘要（确定性，不调用 LLM）。
    ///
    /// 触发阈值与目标沿用 [`COMPACT_TRIGGER_CHARS`]（压到一半），供 loop 的
    /// `request-error` 恢复路径使用。
    pub fn emergency_compact(&mut self) -> bool {
        self.compact_to(COMPACT_TRIGGER_CHARS, COMPACT_TRIGGER_CHARS / 2)
    }

    /// 按"触发阈值 + 目标字符数"遮蔽最旧的 step（确定性，不调用 LLM）。
    ///
    /// 为什么按 step 切：一个 step = 一次 assistant 消息 + 它的全部工具结果；按 step 遮蔽
    /// 才能保证 tool_call 与 tool_result 同进同退（否则会产生协议拒绝的孤儿消息）。
    ///
    /// 用途：
    /// - `emergency_compact`（溢出恢复）：trigger=120k / target=60k；
    /// - loop 的**每 step 压力检查**（先便宜后昂贵）：trigger=历史预算 / target=预算的 60%。
    ///
    /// 返回 `true` 表示发生了压缩。
    pub fn compact_to(&mut self, trigger_chars: usize, target_chars: usize) -> bool {
        // 已遮蔽集合：重复溢出时只统计"仍可见"的内容，避免越压越切
        let mut already: HashSet<u64> = HashSet::new();
        for ev in &self.events {
            if let SessionEvent::CompactionSummary { shadowed_seqs, .. } = &ev.event {
                already.extend(shadowed_seqs.iter().copied());
            }
        }
        let total: usize = self
            .events
            .iter()
            .filter(|e| !already.contains(&e.seq))
            .map(event_chars)
            .sum();
        if total <= trigger_chars {
            return false;
        }
        let target = target_chars.max(1);
        // step 起点索引（保证切分在 step 边界）
        let boundaries: Vec<usize> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e.event, SessionEvent::StepStart { .. }))
            .map(|(i, _)| i)
            .collect();
        if boundaries.len() < 3 {
            return false;
        }
        // 至少保留最后 2 个 step（当前轮的最近上下文）
        let max_cut_steps = boundaries.len() - 2;
        let mut cut_steps = 0usize;
        let mut remaining = total;
        while cut_steps < max_cut_steps && remaining > target {
            let start = boundaries[cut_steps];
            let end = boundaries
                .get(cut_steps + 1)
                .copied()
                .unwrap_or(self.events.len());
            let cut: usize = self.events[start..end]
                .iter()
                .filter(|e| !already.contains(&e.seq))
                .map(event_chars)
                .sum();
            remaining = remaining.saturating_sub(cut);
            cut_steps += 1;
        }
        if cut_steps == 0 {
            return false;
        }
        let cutoff = boundaries[cut_steps];
        let shadowed_seqs: Vec<u64> = self.events[..cutoff]
            .iter()
            .filter(|e| !already.contains(&e.seq))
            // 保留本轮注入的上下文（检索片段/记忆/时间）：它不是"历史废话"，
            // 被遮掉会让模型丢失答案依据（压缩摘要只带用户问题原文，不带检索片段）。
            .filter(|e| {
                !matches!(&e.event, SessionEvent::UserMessage { source, .. } if source == "system_context")
            })
            .map(|e| e.seq)
            .collect();
        if shadowed_seqs.is_empty() {
            return false;
        }
        // 关键：压缩切点按 step 取，而本轮的 UserMessage 排在它自己 step 之前，
        // 所以"当前正在处理的问题"经常正好被切掉。一旦命中，必须把原文写进摘要，
        // 否则模型压缩后就不知道要做什么（实测会把整轮任务丢掉）。
        let shadowed_set: HashSet<u64> = shadowed_seqs.iter().copied().collect();
        let latest_user_seq = self
            .events
            .iter()
            .rev()
            .find(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
            .map(|e| e.seq);
        let latest_user = latest_user_seq
            .filter(|seq| shadowed_set.contains(seq))
            .and_then(|seq| self.events.iter().find(|e| e.seq == seq))
            .and_then(|e| match &e.event {
                SessionEvent::UserMessage { content, .. } => Some(content.as_str()),
                _ => None,
            });
        let summary = build_compact_summary(
            &self.events[..cutoff],
            &already,
            shadowed_seqs.len(),
            latest_user,
        );
        self.append(SessionEvent::CompactionSummary {
            summary,
            shadowed_seqs,
        });
        true
    }

    /// 模型可见事件的总字符数（粗略预算；不追求 tokenizer 精度）。
    #[cfg(test)]
    fn visible_chars(&self) -> usize {
        self.events.iter().map(event_chars).sum()
    }

    /// 历史长度（token 计量用占位，Phase 6 接真实 tokenizer）。
    pub fn derived_chars(&self) -> usize {
        self.derived
            .iter()
            .map(|m| m.plain_text().len())
            .sum::<usize>()
            + self
                .derived
                .iter()
                .flat_map(|m| m.tool_calls())
                .map(|tc| tc.arguments.len() + tc.name.len())
                .sum::<usize>()
    }
}

/// 单条工具结果进入历史前的截断（保留首尾，中间标注省略）。
///
/// UI/日志仍拿到完整结果（截断只发生在写入会话事件时），模型看到的是"首 + 尾 + 说明"，
/// 既保住开头上下文与结尾结论/错误，又不会让一条输出独占上下文。
pub fn truncate_tool_result(content: &str) -> String {
    let n = content.chars().count();
    if n <= MAX_TOOL_RESULT_CHARS {
        return content.to_string();
    }
    let head_len = MAX_TOOL_RESULT_CHARS * 4 / 5;
    let tail_len = MAX_TOOL_RESULT_CHARS - head_len;
    let head: String = content.chars().take(head_len).collect();
    let tail: String = content.chars().skip(n - tail_len).collect();
    format!(
        "{head}\n\n…[工具结果过长已截断：原 {n} 字符，仅保留首 {head_len} + 尾 {tail_len} 字符；如需完整内容请缩小参数范围后重新调用]\n\n{tail}"
    )
}

/// 估算一条事件在模型上下文中占用的字符数（压缩阈值判定用）。
fn event_chars(ev: &PersistedEvent) -> usize {
    match &ev.event {
        SessionEvent::UserMessage { content, .. } => content.chars().count(),
        SessionEvent::AssistantMessage { content, tool_calls, .. } => {
            content.chars().count()
                + tool_calls
                    .iter()
                    .map(|tc| tc.name.chars().count() + tc.arguments.chars().count())
                    .sum::<usize>()
        }
        SessionEvent::ToolCall { name, arguments, .. } => {
            name.chars().count() + arguments.chars().count()
        }
        SessionEvent::ToolResult { content, .. } => content.chars().count(),
        SessionEvent::CompactionSummary { summary, .. } => summary.chars().count(),
        _ => 0,
    }
}

/// 生成确定性压缩摘要（不调用 LLM）：用户请求 + 工具统计 + 涉及文件 + 最近输出。
///
/// 为什么不用 LLM 摘要：溢出重试是**错误恢复路径**，此时再发一次大请求可能再次溢出，
/// 而且压缩必须是同步的（`retry_prepare` 是同步回调）。确定性摘要保证"一定能成功"。
///
/// `latest_user`：被遮蔽区间里"最近一条用户消息"的原文（仅当它确实被遮蔽时传入）。
/// 这是压缩后模型还能继续干活的唯一依据，必须放在摘要最前面。
#[allow(clippy::collapsible_if)] // 保留逐键判断的可读性（`rel_path`/`path`/`file` 三个候选键）
fn build_compact_summary(
    events: &[PersistedEvent],
    already: &HashSet<u64>,
    shadowed: usize,
    latest_user: Option<&str>,
) -> String {
    use std::collections::BTreeMap;
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    let mut files: Vec<String> = Vec::new();
    let mut last_assistant = String::new();
    let mut prev_summaries: Vec<String> = Vec::new();
    for ev in events {
        if already.contains(&ev.seq) {
            continue;
        }
        match &ev.event {
            SessionEvent::ToolCall { name, arguments, .. } => {
                *tools.entry(name.clone()).or_default() += 1;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(arguments) {
                    for key in ["rel_path", "path", "file", "relPath"] {
                        if let Some(p) = v.get(key).and_then(|x| x.as_str()) {
                            if !files.iter().any(|f| f == p) {
                                files.push(p.to_string());
                            }
                        }
                    }
                }
            }
            SessionEvent::AssistantMessage { content, .. } if !content.trim().is_empty() => {
                let chars: Vec<char> = content.chars().collect();
                let start = chars.len().saturating_sub(400);
                last_assistant = chars[start..].iter().collect();
            }
            // 上一次压缩的摘要会被本次遮蔽：把它的内容并进来，避免反复压缩后信息归零
            SessionEvent::CompactionSummary { summary, .. } => prev_summaries.push(summary.clone()),
            _ => {}
        }
    }
    let mut out = format!("已省略 {shadowed} 条较早事件。");
    if let Some(q) = latest_user {
        let q: String = q.chars().take(600).collect();
        out.push_str(&format!("用户当前请求：{}。", q.trim()));
    }
    if !tools.is_empty() {
        let summary = tools
            .iter()
            .map(|(k, v)| format!("{k}×{v}"))
            .collect::<Vec<_>>()
            .join("、");
        out.push_str(&format!("已执行工具：{summary}。"));
    }
    if !files.is_empty() {
        files.truncate(8);
        out.push_str(&format!("涉及文件：{}。", files.join("、")));
    }
    if !last_assistant.trim().is_empty() {
        out.push_str(&format!("最近输出：{}", last_assistant.trim()));
    }
    if !prev_summaries.is_empty() {
        out.push_str(&format!("（更早的压缩摘要：{}）", prev_summaries.join("；")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(content: &str) -> SessionEvent {
        SessionEvent::UserMessage { id: "u".into(), content: content.into(), source: "user".into() }
    }

    fn assistant(content: &str, calls: Vec<(&str, &str)>) -> SessionEvent {
        SessionEvent::AssistantMessage {
            content: content.into(),
            tool_calls: calls
                .into_iter()
                .map(|(id, name)| ToolCall { id: id.into(), name: name.into(), arguments: "{}".into() })
                .collect(),
            usage: None,
            interrupted: false,
        }
    }

    fn tool_result(id: &str, content: &str) -> SessionEvent {
        SessionEvent::ToolResult { call_id: id.into(), content: content.into(), is_error: false }
    }

    #[test]
    fn derives_paired_tool_round_trip() {
        let mut s = Session::new("s1");
        s.append(user("列出文件"));
        s.append(assistant("", vec![("c1", "read")]));
        s.append(tool_result("c1", "file content"));
        s.append(assistant("结果：file content", vec![]));
        let h = s.derive_history();
        assert_eq!(h.len(), 4);
        assert_eq!(h[0].role, LlmRole::User);
        // assistant with tool_call
        assert_eq!(h[1].role, LlmRole::Assistant);
        assert_eq!(h[1].tool_calls().len(), 1);
        assert_eq!(h[1].tool_calls()[0].id, "c1");
        // tool result
        assert_eq!(h[2].role, LlmRole::Tool);
        // final assistant text
        assert_eq!(h[3].plain_text(), "结果：file content");
    }

    #[test]
    fn drops_orphan_tool_result_and_unpaired_tool_call() {
        let mut s = Session::new("s1");
        // assistant 调用 c1，但无结果 → 工具调用被剔除（保留文本）
        s.append(user("q"));
        s.append(assistant("text", vec![("c1", "read")]));
        // 孤立的 tool 结果 c2（无 assistant 调用）→ 剔除
        s.append(tool_result("c2", "orphan"));
        let h = s.derive_history();
        assert_eq!(h.len(), 2); // user + assistant(text only)
        assert_eq!(h[1].tool_calls().len(), 0);
        assert_eq!(h[1].plain_text(), "text");
    }

    #[test]
    fn empty_assistant_skipped() {
        let mut s = Session::new("s1");
        s.append(user("q"));
        s.append(assistant("", vec![]));
        s.append(assistant("final", vec![]));
        let h = s.derive_history();
        assert_eq!(h.len(), 2); // user + final
        assert_eq!(h[1].plain_text(), "final");
    }

    #[test]
    fn seq_monotonic() {
        let mut s = Session::new("s1");
        assert_eq!(s.append(user("a")), 0);
        assert_eq!(s.append(user("b")), 1);
        assert_eq!(s.append(SessionEvent::TurnStart { turn: 1 }), 2);
        assert_eq!(s.events().len(), 3);
    }

    #[test]
    fn truncates_oversized_tool_result_keeping_head_and_tail() {
        let big = format!("HEAD{}TAIL", "x".repeat(MAX_TOOL_RESULT_CHARS + 500));
        let out = truncate_tool_result(&big);
        assert!(out.chars().count() < big.chars().count(), "必须变短");
        assert!(out.starts_with("HEAD"), "保留开头");
        assert!(out.ends_with("TAIL"), "保留结尾");
        assert!(out.contains("工具结果过长已截断"), "必须给出截断说明");
        // 小结果原样返回
        assert_eq!(truncate_tool_result("small"), "small");
    }

    /// 回填历史时，超出累计预算的**最旧**工具结果被清成占位符，最近的保持完整；
    /// 配对关系（assistant tool_call ↔ tool_result）必须不受影响。
    #[test]
    fn derive_history_clears_oldest_tool_results_beyond_budget() {
        let mut s = Session::new("s1");
        s.append(user("q"));
        // 单条 61k 字符 > item 上限（24k），每条按 24k 计入累计预算；
        // 6 条 = 144k > total（120k），因此最旧的必须被清理。
        let big = "y".repeat(MAX_HISTORY_TOOL_RESULT_CHARS / 2 + 1000);
        let ids = ["c1", "c2", "c3", "c4", "c5", "c6"];
        for id in ids.iter() {
            s.append(assistant("", vec![(*id, "read")]));
            s.append(tool_result(id, &big));
        }
        let h = s.derive_history();
        // 6 组配对全部保留在历史里（结构不变）
        assert_eq!(h.iter().filter(|m| m.role == LlmRole::Tool).count(), 6);
        let bodies: Vec<String> = h
            .iter()
            .filter(|m| m.role == LlmRole::Tool)
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert!(bodies[0].contains("已清理"), "最旧的结果应被清理：{}", bodies[0]);
        // 清理不是"清空"：保留开头一小段，模型不至于完全失去线索
        assert!(
            bodies[0].chars().count() <= 600,
            "清理后应只保留头部摘要，实际 {} 字符",
            bodies[0].chars().count()
        );
        assert!(!bodies[5].contains("已清理"), "最新结果不应被清理");
        // 最新一条仍超 item 上限，走"保头保尾"剪枝而不是清理
        assert!(bodies[5].contains("已按上下文预算剪枝"), "最新结果应为剪枝形态");
    }

    /// 取出历史里第一条工具结果的正文（测试辅助）。
    fn tool_body(history: &[LlmMessage]) -> String {
        history
            .iter()
            .filter(|m| m.role == LlmRole::Tool)
            .flat_map(|m| m.content.iter())
            .find_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// 预算剪枝：单条超限 → 保头保尾 + 标记；预算变化会使派生缓存失效。
    #[test]
    fn derive_history_prunes_oversized_result_and_honors_limit_changes() {
        let mut s = Session::new("s1");
        s.append(user("q"));
        s.append(assistant("", vec![("c1", "read")]));
        s.append(tool_result(
            "c1",
            &format!("HEAD1234{}TAIL5678", "m".repeat(4_000)),
        ));

        let tight = ToolResultLimits { item_chars: 1_000, total_chars: 4_000 };
        let text = tool_body(&s.derive_history_with(tight));
        assert!(
            text.starts_with("（工具结果已按上下文预算剪枝"),
            "剪枝标记必须在最前：{text}"
        );
        assert!(text.contains("HEAD1234") && text.contains("TAIL5678"), "头尾都要保留");
        assert!(text.chars().count() < 1_400, "实际 {}", text.chars().count());

        // 预算放宽后必须重新派生（缓存按 limits 失效），不再剪枝
        let text2 = tool_body(&s.derive_history_with(ToolResultLimits::default()));
        assert!(!text2.contains("已按上下文预算剪枝"), "默认预算下 4k 结果无需剪枝");
        assert!(text2.contains("TAIL5678"));
    }

    /// 溢出恢复：按 step 边界遮蔽旧事件，生成一条摘要事件；配对不产生孤儿。
    #[test]
    fn emergency_compact_shadows_old_steps_and_keeps_pairs() {
        let mut s = Session::new("s1");
        s.append(user("开始"));
        let ids: Vec<String> = (0..6).map(|i| format!("c{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            s.append(SessionEvent::StepStart { turn: 1, step: i as u32 + 1 });
            s.append(assistant("", vec![(id.as_str(), "read")]));
            s.append(tool_result(
                id,
                &format!("{}{}", "z".repeat(30_000), i),
            ));
        }
        assert!(s.emergency_compact(), "超出预算应触发压缩");
        let h = s.derive_history();
        // 摘要注入 + 剩余的 step
        assert!(
            h.iter().any(|m| m.plain_text().contains("历史摘要（上下文压缩）")),
            "必须注入压缩摘要"
        );
        // 工具结果与 tool_call 仍然一一配对（无孤儿）
        let calls: usize = h.iter().map(|m| m.tool_calls().len()).sum();
        let results = h.iter().filter(|m| m.role == LlmRole::Tool).count();
        assert_eq!(calls, results, "遮蔽后仍须保持 tool_call/result 配对");
        // 至少保留最后一步
        assert!(h.iter().any(|m| m.role == LlmRole::Tool), "最近结果必须可见");
    }

    /// 回归：压缩后必须还能看到"用户当前要做什么"。
    ///
    /// 压缩切点按 step 取，而本轮的 UserMessage 排在它自己的 step 之前，很容易正好被切掉。
    /// 同时摘要必须出现在历史**首位**，否则历史首条会变成 assistant（协议别扭）、
    /// 且模型会把摘要当成最新的用户指令。
    #[test]
    fn compaction_keeps_user_request_and_puts_summary_first() {
        let mut s = Session::new("s1");
        s.append(SessionEvent::TurnStart { turn: 1 });
        s.append(user("请把《安装指南》第 3 节的部署步骤重写一遍"));
        for i in 0..6 {
            let id = format!("c{i}");
            s.append(SessionEvent::StepStart { turn: 1, step: i + 1 });
            s.append(assistant("读文件", vec![(id.as_str(), "read")]));
            s.append(tool_result(&id, &"q".repeat(30_000)));
        }
        assert!(s.emergency_compact(), "应触发压缩");
        let h = s.derive_history();
        assert_eq!(h.first().map(|m| m.role), Some(LlmRole::User), "首条必须是 user（摘要）");
        assert!(
            h[0].plain_text().contains("部署步骤重写"),
            "摘要里必须保留被遮蔽的用户请求：{}",
            h[0].plain_text()
        );
        assert!(
            h.iter().filter(|m| m.role == LlmRole::User).count() >= 1
                && !h.iter().skip(1).any(|m| m.plain_text().contains("部署步骤重写")),
            "用户请求应只出现在首条摘要里（原事件已被遮蔽）"
        );
    }

    /// 多次压缩不能让更早的摘要信息归零：新摘要要继承旧摘要内容。
    #[test]
    fn repeated_compaction_keeps_previous_summary_text() {
        let mut s = Session::new("s1");
        s.append(user("第一问"));
        for i in 0..4 {
            let id = format!("a{i}");
            s.append(SessionEvent::StepStart { turn: 1, step: i + 1 });
            s.append(assistant("x", vec![(id.as_str(), "read")]));
            s.append(tool_result(&id, &"a".repeat(30_000)));
        }
        assert!(s.emergency_compact());
        let first_summary = s
            .events()
            .iter()
            .find_map(|e| match &e.event {
                SessionEvent::CompactionSummary { summary, .. } => Some(summary.clone()),
                _ => None,
            })
            .expect("应有第一条摘要");
        // 继续追加事件并再次压缩
        for i in 0..4 {
            let id = format!("b{i}");
            s.append(SessionEvent::StepStart { turn: 2, step: i + 1 });
            s.append(assistant("y", vec![(id.as_str(), "read")]));
            s.append(tool_result(&id, &"b".repeat(30_000)));
        }
        assert!(s.emergency_compact(), "第二次也应能压缩");
        let joined: String = s
            .derive_history()
            .iter()
            .map(|m| m.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains(first_summary.trim()) || joined.contains("更早的压缩摘要"),
            "旧摘要信息不应丢失：{joined}"
        );
    }

    #[test]
    fn from_events_repairs_unbalanced_tail() {
        let events = vec![
            PersistedEvent { seq: 0, event: SessionEvent::TurnStart { turn: 1 } },
            PersistedEvent { seq: 1, event: SessionEvent::StepStart { turn: 1, step: 1 } },
            PersistedEvent {
                seq: 2,
                event: SessionEvent::AssistantMessage {
                    content: "calling".into(),
                    tool_calls: vec![ToolCall {
                        id: "c1".into(),
                        name: "read".into(),
                        arguments: "{}".into(),
                    }],
                    usage: None,
                    interrupted: false,
                },
            },
        ];
        let mut s = Session::from_events("crash", events);
        assert!(
            s.events().iter().any(|e| matches!(&e.event, SessionEvent::ToolResult { call_id, .. } if call_id == "c1")),
            "未配对 tool_call 必须补 synthetic result"
        );
        assert!(
            s.events().iter().any(|e| matches!(&e.event, SessionEvent::TurnEnd { reason: TurnEndReason::Interrupted, .. })),
            "崩溃的 turn 必须补 Interrupted closer"
        );
        assert!(!s.derive_history().is_empty());
    }
}
