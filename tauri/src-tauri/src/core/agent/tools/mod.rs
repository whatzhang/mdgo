//! Agent 内置工具集：文件读取/编辑/删除、目录列举、Git 状态查询、技能参考读取。
//!
//! 读写协议对齐 Codex / Claude Code：`read` 只读（含技能参考文档），
//! `edit` / `delete` 写操作被严格限制在打开目录内（并排除 `.mdgo` 内部数据）。
//!
//! 所有工具调用都会实时写入 [`ToolCallBus`]，由 commands 层转发为
//! `agent:tool_call` / `agent:tool_result` 事件，前端据此渲染调用轨迹卡片。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::Manager;
use tokio_util::sync::CancellationToken;

use futures_util::StreamExt;

use crate::core::agent::limits::*;
use crate::core::agent::KbSearchConfig;
use crate::core::db::utils::IgnoreMatcher;
use crate::core::subagent::{
    SubagentMode, SubagentSpec, SUBAGENT_SUMMARY_CHARS,
};
use crate::core::SearchHit;
use scraper::{ElementRef, Html, Selector};

mod cache;
pub mod canvas;
mod fs_support;
pub mod text_ops;

/// 单条工具调用事件（`kind = "call"` 或 `kind = "result"`）
#[derive(Debug, Clone, Serialize)]
pub struct ToolCallEvent {
    pub seq: u64,
    pub kind: String,
    pub tool: String,
    /// 工具调用 ID（`call_*`）：call 事件生成，result 事件继承，
    /// 供会话历史回放时与 tool 结果消息的 `tool_call_id` 配对
    pub call_id: String,
    /// 调用时的参数摘要（模型视角）
    pub args_preview: String,
    /// 完整参数 JSON 字符串（模型原始产出，历史回放用）
    pub arguments: String,
    /// 结果是否成功
    pub ok: bool,
    /// 结果摘要（成功为返回规模，失败为错误信息）
    pub summary: String,
    /// 完整结果文本（截断到上限，历史回放用）
    pub result: String,
    /// 关联的 call 事件 seq（result 事件用它找到对应卡片）
    pub call_seq: u64,
    /// 触发该工具调用的技能 ID（格式：scope:skill_id），用于前端显示技能来源
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// 结构化结果（可选）：按工具类型携带结构化数据（如 git_diff 的文件改动数组、
    /// grep/ls 的命中列表），前端据此渲染增强卡片；不影响 result 文本与 LLM 上下文
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<serde_json::Value>,
}

/// 按 `request_id` 记录工具调用轨迹的全局总线。
///
/// 工具闭包在 Rig 流式内部执行，无法直接访问 Tauri 事件发射器，
/// 因此先写入本总线，由 `commands/llm.rs` 的流式循环按请求 drain 并转发。
/// 全局总线跟踪的并发请求桶上限：超过后逐桶淘汰最旧（见 MAX_TRACKED_REQUESTS），
/// 防止异常路径（如子代理被取消）遗留的桶永久占用内存。

pub struct ToolCallBus {
    seq: AtomicU64,
    map: Mutex<HashMap<String, Vec<ToolCallEvent>>>,
}

impl ToolCallBus {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn record_call(
        &self,
        request_id: &str,
        tool: &str,
        call_id: &str,
        args_preview: &str,
        arguments: &str,
        skill_id: Option<&str>,
    ) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.map.lock() {
            // 容量治理：超限时逐桶淘汰（优先淘汰非当前请求的桶，保留本请求轨迹）。
            // 与旧版「清空整个 map」相比，并发子代理/多请求场景不会冲掉主链轨迹卡片。
            while map.len() >= MAX_TRACKED_REQUESTS {
                let victim = map.keys().find(|k| *k != request_id).cloned();
                match victim {
                    Some(k) => {
                        map.remove(&k);
                    }
                    None => break,
                }
            }
            map.entry(request_id.to_string()).or_default().push(ToolCallEvent {
                seq,
                kind: "call".into(),
                tool: tool.into(),
                call_id: call_id.into(),
                args_preview: args_preview.into(),
                arguments: truncate(arguments, MAX_TRACKED_ARGS_CHARS).into(),
                ok: false,
                summary: String::new(),
                result: String::new(),
                call_seq: 0,
                skill_id: skill_id.map(|s| s.to_string()),
                structured: None,
            });
        }
    }

    /// 记录带结构化数据的工具结果（OCP：文本字段与结构化字段并存，互不影响）。
    /// `structured=None` 时等价于普通文本结果（record_tool_result 走此路径）。
    fn record_result_structured(
        &self,
        request_id: &str,
        call_id: &str,
        tool: &str,
        ok: bool,
        summary: &str,
        result: &str,
        structured: Option<serde_json::Value>,
    ) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.map.lock() {
            // 容量治理：逐桶淘汰（与 record_call 一致，不清空整个 map）
            while map.len() >= MAX_TRACKED_REQUESTS {
                let victim = map.keys().find(|k| *k != request_id).cloned();
                match victim {
                    Some(k) => {
                        map.remove(&k);
                    }
                    None => break,
                }
            }
            let events = map.entry(request_id.to_string()).or_default();
            // 首选按真实 call_id 精确配对：并行同名工具完成顺序可能乱序，旧实现按“该工具
            // 第一个尚无 result 的 call”配对，会把两个 read 的结果互换（前端卡片参数/结果错位）。
            // 空 call_id 或找不到对应 call 时，才回退到同名首个未配对 call。
            let exact = if call_id.trim().is_empty() {
                None
            } else {
                events
                    .iter()
                    .find(|e| e.kind == "call" && e.call_id == call_id)
            };
            let call_seq = if let Some(call_event) = exact {
                call_event.seq
            } else {
                let mut referenced: std::collections::HashSet<u64> = events
                    .iter()
                    .filter(|e| e.kind == "result")
                    .map(|e| e.call_seq)
                    .collect();
                events
                    .iter()
                    .find(|e| e.kind == "call" && e.tool == tool && referenced.insert(e.seq))
                    .map(|e| e.seq)
                    .unwrap_or(seq)
            };
            // 从配对的 call 事件继承 skill_id 与 call_id（优先保留调用方真实 call_id）。
            let (skill_id, paired_call_id) = events
                .iter()
                .find(|e| e.seq == call_seq && e.kind == "call")
                .map(|e| (e.skill_id.clone(), e.call_id.clone()))
                .unwrap_or((None, call_id.to_string()));
            let result_call_id = if call_id.trim().is_empty() {
                paired_call_id
            } else {
                call_id.to_string()
            };
            events.push(ToolCallEvent {
                seq,
                kind: "result".into(),
                tool: tool.into(),
                call_id: result_call_id,
                args_preview: String::new(),
                arguments: String::new(),
                ok,
                summary: summary.into(),
                result: result.into(),
                call_seq,
                skill_id,
                structured,
            });
        }
    }

    /// 消费式取出该请求尚未转发的事件，并清理空桶。
    pub fn drain(&self, request_id: &str) -> Vec<ToolCallEvent> {
        let mut out = Vec::new();
        if let Ok(mut map) = self.map.lock() {
            if let Some(events) = map.get_mut(request_id) {
                out = std::mem::take(events);
            }
            if map.get(request_id).map_or(true, |v| v.is_empty()) {
                map.remove(request_id);
            }
        }
        out
    }

    /// 请求结束时清理，防止长会话内存泄漏。
    pub fn clear(&self, request_id: &str) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(request_id);
        }
    }
}

static TOOL_CALL_BUS: OnceLock<ToolCallBus> = OnceLock::new();

pub fn tool_call_bus() -> &'static ToolCallBus {
    TOOL_CALL_BUS.get_or_init(ToolCallBus::new)
}

/// 记录工具调用开始（供命令层转发 `agent:tool_call`）。
///
/// 技能来源 `skill_id` 动态解析：优先取「已激活技能中声明了该工具」的技能，
/// 同时覆盖预激活与 LLM 激活两条路径；无声明时回退到预激活主技能（`cfg.skill_id`）。
/// `args` 为模型原始参数（JSON），完整序列化用于会话历史回放；
/// `call_id` 用模型给出的 `ToolCall.id`（调度器与工具自报共用同一 ID → 可按 ID 去重，
/// 一次调用只产生一对 call/result），结果事件按 `call_seq` 配对继承。
pub fn record_tool_call(
    cfg: &KbSearchConfig,
    call_id: &str,
    tool: &str,
    args_preview: &str,
    args: Option<&serde_json::Value>,
) {
    // P0-7：请求已取消时不再写入总线——取消路径已 clear 请求桶，此处写入只会
    // 重建桶造成内存残留与陈旧轨迹（取消后无人消费这些事件）。
    if cfg.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
        return;
    }
    let skill_id = cfg
        .skill_state
        .active_only()
        .iter()
        .find(|s| s.tools.iter().any(|t| t == tool))
        .map(|s| format!("{}:{}", s.scope.as_str(), s.skill_id))
        .or_else(|| cfg.skill_id.clone());
    let arguments = args
        .map(|a| a.to_string())
        .unwrap_or_default();
    // `call_id` 用模型给出的 `ToolCall.id`：调度器统一上报与工具自报共用同一 ID 后，
    // `BusToolEventSink` 可按 ID 去重（一次调用只产生一对 call/result）。
    tool_call_bus().record_call(
        &cfg.request_id,
        tool,
        call_id,
        args_preview,
        &arguments,
        skill_id.as_deref(),
    );
}

/// 记录工具调用结果（供命令层转发 `agent:tool_result`）。
///
/// `result` 为完整结果文本（成功为工具输出，失败为错误信息），
/// 截断到上限后存入事件，供会话历史回放为 tool 结果消息。
#[allow(dead_code)] // 兼容旧调用入口；新路径统一走 record_tool_result_for_call(call_id)
pub fn record_tool_result(cfg: &KbSearchConfig, tool: &str, ok: bool, summary: &str, result: Option<&str>) {
    record_tool_result_structured(cfg, "", tool, ok, summary, result, None);
}

/// 按 call_id 精确记录工具结果（调度器/工具自报共用真实调用 ID 时使用）。
pub fn record_tool_result_for_call(
    cfg: &KbSearchConfig,
    call_id: &str,
    tool: &str,
    ok: bool,
    summary: &str,
    result: Option<&str>,
) {
    record_tool_result_structured(cfg, call_id, tool, ok, summary, result, None);
}

/// 带结构化结果的记录版本（OCP 扩展：现有调用不受影响）。
///
/// `structured` 为可选的结构化数据（如 git_diff 的文件改动数组、grep/ls 的命中列表），
/// 前端据此渲染增强卡片；`result` 文本仍保留（LLM 上下文与历史回放不受影响）。
pub fn record_tool_result_structured(
    cfg: &KbSearchConfig,
    call_id: &str,
    tool: &str,
    ok: bool,
    summary: &str,
    result: Option<&str>,
    structured: Option<serde_json::Value>,
) {
    // P0-7：请求已取消时不再写回总线（桶已 clear，重建只残留内存与陈旧轨迹），
    // 也不再计入质量计数（取消产生的"失败"不是工具真实失败）。
    if cfg.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
        return;
    }
    const MAX_RESULT_CHARS: usize = 12_000;
    let result = result.map(|r| truncate(r, MAX_RESULT_CHARS)).unwrap_or_default();
    tool_call_bus().record_result_structured(
        &cfg.request_id,
        call_id,
        tool,
        ok,
        summary,
        &result,
        structured,
    );
    // P2-9：质量计数（工具执行成功/失败）
    let q = super::agent_quality();
    if ok {
        q.tool_successes.fetch_add(1, Ordering::Relaxed);
    } else {
        q.tool_failures.fetch_add(1, Ordering::Relaxed);
    }
}

// ─────────────────────────── 文件读取工具 ───────────────────────────

/// 单次读取上限（避免大文件撑爆模型上下文）——见 limits::MAX_FILE_READ_CHARS
/// 目录列举上限——见 limits::MAX_LIST_ITEMS
/// 引用来源片段截断上限——见 limits::MAX_SOURCE_SNIPPET_CHARS

// ─────────────────────────── 重复调用熔断（Loop Guard） ───────────────────────────

/// 并发请求轨迹缓存上限（超限逐桶淘汰最旧，保留当前请求轨迹）
const MAX_TRACKED_REQUESTS: usize = 64;
/// 工具调用参数轨迹的截断上限（防 edit 大 new_string / remember 大 body 撑爆事件负载）
const MAX_TRACKED_ARGS_CHARS: usize = 12_000;

/// 单个 run 的 (工具名, 规范化参数) 连续调用记录，按 run_id 隔离。
struct LoopGuardEntry {
    calls: Vec<(String, String)>,
    updated_at: Instant,
}

static LOOP_GUARD: OnceLock<Mutex<HashMap<String, LoopGuardEntry>>> = OnceLock::new();

fn loop_guard() -> &'static Mutex<HashMap<String, LoopGuardEntry>> {
    LOOP_GUARD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 将工具参数 JSON 规范化（对象键排序后扁平拼接），
/// 避免模型调整键顺序导致的误判。
fn canonical_args(args: &str) -> String {
    fn canon(v: &serde_json::Value) -> String {
        match v {
            serde_json::Value::Object(map) => {
                let mut entries: Vec<(String, String)> = map
                    .iter()
                    .map(|(k, val)| (k.clone(), canon(val)))
                    .collect();
                entries.sort();
                entries
                    .iter()
                    .map(|(k, val)| format!("{k}={val}"))
                    .collect::<Vec<_>>()
                    .join("&")
            }
            _ => v.to_string(),
        }
    }
    match serde_json::from_str(args) {
        Ok(v) => canon(&v),
        Err(_) => args.to_string(),
    }
}

/// run 内防重复调用（Hook 层在工具执行前调用）。
///
/// 检测「连续相同 (工具, 规范化参数)」的已执行次数：同一调用连续出现 ≥2 次后，
/// 第 3 次起返回熔断提示（`None` = 放行）。只统计连续重复，因此
/// `read(A) → edit(A) → read(A)` 这类「改后再读」不会被误判。
pub fn guard_duplicate_call(run_id: &str, tool: &str, args: &str) -> Option<String> {
    let key = canonical_args(args);
    let mut map = loop_guard().lock().unwrap_or_else(|e| e.into_inner());
    // 定期清理过期 run 记录，防止长时间运行内存膨胀
    if map.len() > 64 {
        let cutoff = Instant::now() - Duration::from_secs(60);
        map.retain(|_, e| e.updated_at >= cutoff);
    }
    let entry = map.entry(run_id.to_string()).or_insert_with(|| LoopGuardEntry {
        calls: Vec::new(),
        updated_at: Instant::now(),
    });
    entry.updated_at = Instant::now();

    let mut streak = 0;
    for (t, k) in entry.calls.iter().rev() {
        if t == tool && k == &key {
            streak += 1;
        } else {
            break;
        }
    }
    if streak >= 2 {
        return Some(format!(
            "防重复调用：'{}' 已使用相同参数（{}）连续调用过 {} 次，重复执行只会得到相同结果。请更换参数或改用其他策略（如 read 可指定 offset 分页续读），或基于已有信息直接给出答案，不要再次重复相同调用。",
            tool, key, streak
        ));
    }
    entry.calls.push((tool.to_string(), key));
    None
}

// ─────────────────────────── 文件列表缓存 ───────────────────────────

/// 缓存的文件列表快照（entries 用 Arc 共享，命中/失效不会复制整棵目录树）。
struct FileListSnapshot {
    /// (relative_path, file_size)，已按路径排序，已通过 ignore 过滤
    entries: Arc<Vec<(String, u64)>>,
    /// 构建快照时的黑白名单指纹：黑名单变更后立即失效，避免复用旧过滤结果
    blacklist_fp: u64,
    updated_at: Instant,
}

/// 全局文件列表缓存，按规范化目录路径索引
static FILE_LIST_CACHE: OnceLock<RwLock<HashMap<String, FileListSnapshot>>> = OnceLock::new();

/// 每个知识库根的刷新闸门 + 失效代际。
///
/// 遍历期间仍用互斥锁做单飞；但失效只递增代际并删除快照，不等待在途遍历，
/// 因而不会把大知识库的目录遍历延迟传导到写工具任务上。
struct RootRefreshGate {
    lock: Mutex<()>,
    generation: AtomicU64,
}

fn file_list_refresh_gates() -> &'static Mutex<HashMap<String, Arc<RootRefreshGate>>> {
    static GATES: OnceLock<Mutex<HashMap<String, Arc<RootRefreshGate>>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn file_list_refresh_gate(key: &str) -> Arc<RootRefreshGate> {
    let mut gates = file_list_refresh_gates()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if gates.len() > 64 {
        gates.retain(|_, gate| Arc::strong_count(gate) > 1);
    }
    gates
        .entry(key.to_string())
        .or_insert_with(|| {
            Arc::new(RootRefreshGate {
                lock: Mutex::new(()),
                generation: AtomicU64::new(0),
            })
        })
        .clone()
}

/// 缓存 TTL：30 分钟后自动刷新（watcher 会在文件变更时主动失效，TTL 仅为兜底）
const CACHE_TTL: Duration = Duration::from_secs(30 * 60);

/// 大文件全文装载的并发闸门：避免多路并发读 32MB 文件时把阻塞线程与内存一起打满。
const MAX_CONCURRENT_LARGE_TEXT_LOADS: usize = 2;
const LARGE_TEXT_LOAD_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

struct LargeReadGate {
    active: Mutex<usize>,
    cv: std::sync::Condvar,
}

static LARGE_READ_GATE: OnceLock<LargeReadGate> = OnceLock::new();

struct LargeReadPermit(&'static LargeReadGate);

impl Drop for LargeReadPermit {
    fn drop(&mut self) {
        let mut active = self
            .0
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        self.0.cv.notify_one();
    }
}

fn acquire_large_read_permit(size: u64) -> Option<LargeReadPermit> {
    if size <= LARGE_TEXT_LOAD_THRESHOLD_BYTES {
        return None;
    }
    let gate = LARGE_READ_GATE.get_or_init(|| LargeReadGate {
        active: Mutex::new(0),
        cv: std::sync::Condvar::new(),
    });
    let mut active = gate.active.lock().unwrap_or_else(|e| e.into_inner());
    while *active >= MAX_CONCURRENT_LARGE_TEXT_LOADS {
        active = gate.cv.wait(active).unwrap_or_else(|e| e.into_inner());
    }
    *active += 1;
    Some(LargeReadPermit(gate))
}

/// 获取缓存管理器
fn file_list_cache() -> &'static RwLock<HashMap<String, FileListSnapshot>> {
    FILE_LIST_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 失效指定目录的缓存（供文件监视器 / 写工具在文件变更时调用）。
///
/// 失效不等待在途遍历：递增该目录的失效代际并立即删除快照；遍历结束写回前会校验代际，
/// 代际变化则放弃写回，避免“遍历结束又写回旧快照”。调用线程不会卡在大目录遍历上。
pub fn invalidate_file_list_cache(dir_path: &str) {
    let canonical = std::fs::canonicalize(dir_path)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| dir_path.to_string());
    let Some(cache) = FILE_LIST_CACHE.get() else { return; };
    let gate = file_list_refresh_gate(&canonical);
    gate.generation.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut map) = cache.write() {
        map.remove(&canonical);
    }
}

/// 由黑白名单生成指纹：任何黑名单条目的增删改都会改变指纹，
/// 使缓存快照失效并触发重建，保证 grep/ls 始终按最新黑名单过滤。
fn blacklist_fingerprint(dir_blacklist: &[String], file_blacklist: &[String]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    let mut dirs = dir_blacklist.to_vec();
    dirs.sort();
    let mut files = file_blacklist.to_vec();
    files.sort();
    dirs.hash(&mut h);
    files.hash(&mut h);
    h.finish()
}

/// 获取或刷新文件列表缓存（读锁检查 → 每根单飞刷新 → 写入共享快照）。
///
/// 缓存 key 使用 canonicalized 路径，确保符号链接、大小写变体共享同一份缓存；
/// 快照携带黑白名单指纹，黑名单变更时自动重建，避免复用旧过滤结果。
fn get_or_refresh_cache(
    dir_path: &str,
    dir_blacklist: &[String],
    file_blacklist: &[String],
) -> Result<Arc<Vec<(String, u64)>>, String> {
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问知识库目录: {}", e))?;
    let cache_key = base.to_string_lossy().to_string();
    let fp = blacklist_fingerprint(dir_blacklist, file_blacklist);

    let cache = file_list_cache();

    // 快速路径：读锁检查缓存是否有效（TTL 内且黑名单指纹一致），共享 Arc 不复制条目。
    {
        let map = cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(snapshot) = map.get(&cache_key) {
            if snapshot.updated_at.elapsed() < CACHE_TTL && snapshot.blacklist_fp == fp {
                return Ok(snapshot.entries.clone());
            }
        }
    }

    // 慢路径：同目录单飞。等待者拿到闸门后先重查缓存；首个遍历者不持有全局缓存锁。
    let gate = file_list_refresh_gate(&cache_key);
    let _refresh_guard = gate.lock.lock().unwrap_or_else(|e| e.into_inner());
    {
        let map = cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(snapshot) = map.get(&cache_key) {
            if snapshot.updated_at.elapsed() < CACHE_TTL && snapshot.blacklist_fp == fp {
                return Ok(snapshot.entries.clone());
            }
        }
    }

    let started_generation = gate.generation.load(Ordering::Acquire);
    let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
    let mut entries: Vec<(String, u64)> = Vec::new();
    walk_dir_all(&base, &ignore, &mut entries);
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let entries = Arc::new(entries);

    if let Ok(mut map) = cache.write() {
        if gate.generation.load(Ordering::Acquire) == started_generation {
            map.insert(cache_key, FileListSnapshot {
                entries: entries.clone(),
                blacklist_fp: fp,
                updated_at: Instant::now(),
            });
        }
    }

    Ok(entries)
}

/// 遍历目录收集所有文件（迭代实现，不递归、不跟随符号链接、不静默截断深度）。
///
/// 旧实现用 `path.is_dir()`（跟随符号链接）并截断在 10 层：既可能越过知识库根目录枚举
/// 外部目录，也会让深层文档在 ls/glob 中凭空消失。这里用 `file_type()` 直接拒绝链接，
/// 用显式栈避免深目录导致递归栈溢出。
fn walk_dir_all(base: &Path, ignore: &IgnoreMatcher, out: &mut Vec<(String, u64)>) {
    let mut stack: Vec<PathBuf> = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue; };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else { continue; };
            if file_type.is_symlink() {
                // 不跟随符号链接：目录链接既不遍历；文件链接也不进知识库文件列表。
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if file_type.is_dir() {
                if !ignore.is_kb_dir_allowed(&name, &rel) {
                    continue;
                }
                out.push((format!("{rel}/"), 0));
                stack.push(path);
            } else if file_type.is_file() {
                if !ignore.is_kb_file_allowed(&name, &rel) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    out.push((rel, meta.len()));
                }
            }
        }
    }
}

// ─────────────────────────── 文件列表工具 ───────────────────────────

/// 纯词法路径守卫：绝对路径 / `..` 越界 / `.mdgo` 内部数据在进入文件系统前直接拒绝。
///
/// 读类工具旧实现只在写入侧校验 `.mdgo`，`read` 可顺着相对路径读到应用索引/配置；
/// 这里抽成统一入口，读 / 写 / 复制 / 移动 / 目录管理共享。
fn lexical_path_guard(rel: &str, operation: &str) -> Result<(), String> {
    let rel_path = Path::new(rel);
    if rel.trim().is_empty() {
        return Err("路径为空".into());
    }
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("路径越界：仅允许访问限定目录内的文件".into());
    }
    if rel_path
        .components()
        .any(|c| {
            matches!(c, std::path::Component::Normal(name) if name.eq_ignore_ascii_case(".mdgo"))
        })
    {
        return Err(format!(
            ".mdgo 为应用内部数据目录（配置/技能/索引），不允许{operation}"
        ));
    }
    Ok(())
}

/// Agent 文件工具访问的目标类型（用于选择目录黑名单 / 文件黑名单规则）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KbPathKind {
    File,
    Dir,
}

/// 设置黑名单统一守卫：从根到目标逐级检查目录规则，最后一级按 `kind` 检查文件或目录规则。
///
/// 语义与文件枚举（ls/glob/grep）共用同一个 `IgnoreMatcher`：
/// - 规则按设置顺序生效，后出现的规则覆盖先出现的规则；
/// - `!ABC/` 可以重新放行此前被 `ABC/` 忽略的目录及其下文件；
/// - `.mdgo` 是硬边界：无论规则怎么写、是否使用 `!`，词法与后续 canonical 检查都拒绝；
/// - 父目录被忽略时，即使子路径自身被 `!` 规则命中，也不能穿过被忽略的父目录（与遍历语义一致）。
///
/// 只做路径规则判断，不访问磁盘；调用方在解析真实路径后还应调用
/// [`ensure_kb_resolved_path_allowed`] 防符号链接别名指向被忽略目标。
#[allow(dead_code)] // 保留给不发 KbSearchConfig 的单元测试/独立调用方；生产路径走 cfg.ignore_matcher
pub(crate) fn ensure_kb_rel_path_allowed(
    dir_blacklist: &[String],
    file_blacklist: &[String],
    rel_path: &str,
    kind: KbPathKind,
    operation: &str,
) -> Result<(), String> {
    let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
    ensure_kb_rel_path_allowed_with(&ignore, rel_path, kind, operation)
}

fn ensure_kb_rel_path_allowed_with(
    ignore: &IgnoreMatcher,
    rel_path: &str,
    kind: KbPathKind,
    operation: &str,
) -> Result<(), String> {
    lexical_path_guard(rel_path, operation)?;
    let normalized = rel_path.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let mut prefix = String::new();
    for (i, name) in parts.iter().enumerate() {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(name);
        let is_dir = kind == KbPathKind::Dir || i + 1 < parts.len();
        let allowed = if is_dir {
            ignore.is_kb_dir_allowed(name, &prefix)
        } else {
            ignore.is_kb_file_allowed(name, &prefix)
        };
        if !allowed {
            return Err(format!(
                "{rel_path} 命中{}黑名单/忽略规则，不允许{operation}。\
                 （来自设置中的目录/文件黑名单；如确需放行，请用 ! 反向规则，例如 !ABC/）",
                if is_dir { "目录" } else { "文件" }
            ));
        }
    }
    Ok(())
}

/// 基于当前请求的 `KbSearchConfig` 检查相对路径（词法 + 黑名单）。
pub(crate) fn ensure_kb_path_allowed(
    cfg: &KbSearchConfig,
    rel_path: &str,
    kind: KbPathKind,
    operation: &str,
) -> Result<(), String> {
    ensure_kb_rel_path_allowed_with(&cfg.ignore_matcher, rel_path, kind, operation)
}

/// canonical 后的二次黑名单检查：防止 `allowed/link -> blacklisted` 这类符号链接别名绕过。
pub(crate) fn ensure_kb_resolved_path_allowed(
    cfg: &KbSearchConfig,
    full: &Path,
    base: &Path,
    kind: KbPathKind,
    operation: &str,
) -> Result<(), String> {
    let rel = full
        .strip_prefix(base)
        .map_err(|_| "路径越界：仅允许访问限定目录内的文件".to_string())?;
    if rel.as_os_str().is_empty() {
        return Ok(());
    }
    let rel = rel.to_string_lossy().replace('\\', "/");
    ensure_kb_rel_path_allowed_with(&cfg.ignore_matcher, &rel, kind, operation)
}

/// 读取类工具的统一入口校验：词法黑名单 + 真实路径 canonical（防符号链接别名）+ `.mdgo` 硬边界。
pub(crate) fn ensure_kb_existing_file_readable(
    cfg: &KbSearchConfig,
    rel_path: &str,
    operation: &str,
) -> Result<PathBuf, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, operation)?;
    let full = safe_resolve(&cfg.dir_path, rel_path)?;
    let base = std::fs::canonicalize(&cfg.dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    ensure_not_mdgo(&full, &base, operation)?;
    ensure_kb_resolved_path_allowed(cfg, &full, &base, KbPathKind::File, operation)?;
    Ok(full)
}

/// `safe_resolve` 返回的错误是否属于安全边界拒绝（不应再回退到技能参考目录重试）。
fn is_security_resolve_error(err: &str) -> bool {
    err.contains("路径越界") || err.contains("无法访问目录")
}

/// 解析一个必须在知识库根内的目录（不跟随路径组件中的符号链接）。
fn resolve_kb_dir_no_symlink(dir_path: &str, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    lexical_path_guard(rel, "访问")?;
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    let mut current = base.clone();
    for comp in Path::new(rel).components() {
        let std::path::Component::Normal(name) = comp else { continue; };
        let next = current.join(name);
        match std::fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("路径越界：路径组件 {name:?} 是符号链接，不允许访问"));
            }
            Ok(meta) if meta.is_dir() => current = next,
            Ok(_) => return Err(format!("{rel} 不是目录")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("目录不存在: {rel}"));
            }
            Err(e) => return Err(format!("访问目录失败: {e}")),
        }
    }
    Ok((base, current))
}

/// 将相对路径安全解析到指定根目录内（防路径穿越）。
fn safe_resolve_in(base_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let base = std::fs::canonicalize(base_dir)
        .map_err(|e| format!("无法访问目录: {}", e))?;
    let full = std::fs::canonicalize(base.join(rel))
        .map_err(|e| format!("文件不存在: {}", e))?;
    if !full.starts_with(&base) {
        return Err("路径越界：仅允许访问限定目录内的文件".into());
    }
    Ok(full)
}

/// 将相对路径安全解析到知识库根目录内（防路径穿越）。
fn safe_resolve(dir_path: &str, rel: &str) -> Result<PathBuf, String> {
    safe_resolve_in(Path::new(dir_path), rel)
}

/// 解析「可能不存在」的目标文件路径（write 工具用）：父目录必须存在且 canonicalize
/// 校验在根目录内，文件名在父目录下拼接（允许新建），防路径穿越与目录外写入。
fn safe_resolve_new(dir_path: &str, rel: &str) -> Result<PathBuf, String> {
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问目录: {}", e))?;
    let rel_path = Path::new(rel);
    // 拒绝绝对路径与含 `..` 的路径（防穿越）
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("路径越界：仅允许访问限定目录内的文件".into());
    }
    let parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel_path
        .file_name()
        .ok_or_else(|| "非法文件路径".to_string())?;
    // 父目录必须已存在且位于根目录内（canonicalize 解析符号链接防逃逸）
    let full_parent = std::fs::canonicalize(base.join(parent))
        .map_err(|e| format!("目标目录不存在: {}", e))?;
    if !full_parent.starts_with(&base) {
        return Err("路径越界：仅允许访问限定目录内的文件".into());
    }
    Ok(full_parent.join(file_name))
}

/// `read` 的读取方式（大文档分页 + 精确定位）。
///
/// 三种模式互斥、优先级从高到低：
/// 1. `ranges`：一次读取多个行区间（`[[start,end],…]`，1 起）；
/// 2. `start_line`/`end_line`：按行区间读取；
/// 3. `offset`：字符偏移（**兼容旧调用**，仍然按行渲染并给出下一次的 start_line）。
#[derive(Debug, Clone, Default)]
pub struct ReadSpec {
    pub offset: usize,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub ranges: Vec<(usize, usize)>,
}

/// 读取文件开头若干字符，专用于「引用来源片段」。
///
/// 直接复用已经载入的内容（不再额外 open/read 一次文件），且只取原始正文开头，
/// 因此 UI 里的来源片段仍是文件原文（而不是 `12| 原文` 或大文件横幅）。
fn head_snippet_from_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// 获取或装载共享文本内容：按 canonical 路径 + 指纹缓存，分页读取共享同一份文本与版本。
fn load_cached_text(
    full: &Path,
    meta: &std::fs::Metadata,
) -> Result<Arc<cache::CachedText>, String> {
    let fingerprint = cache::FileFingerprint::from_metadata(meta);
    let key = full.to_string_lossy().to_string();
    if let Some(hit) = cache::tool_text_cache().get(&key, fingerprint) {
        return Ok(hit);
    }
    // 大文件全文装载并发限制：避免多路大文件同时进入内存。
    let _permit = acquire_large_read_permit(meta.len());
    let data = std::fs::read(full).map_err(|e| format!("读取文件失败: {}", e))?;
    let version = cache::content_version(&data);
    // 合法 UTF-8 直接接管 String，避免 from_utf8_lossy().into_owned() 的二次全量拷贝。
    let text = match String::from_utf8(data) {
        Ok(text) => text,
        Err(err) => {
            let bytes = err.into_bytes();
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };
    let (line_starts, total_lines, indexed) =
        cache::line_index_bounded(&text, cache::MAX_LINE_INDEX_LINES);
    let total_chars = text.chars().count();
    let cached = Arc::new(cache::CachedText {
        text: Arc::from(text),
        version: Arc::from(version),
        line_starts: Arc::new(line_starts),
        total_lines,
        total_chars,
        indexed,
    });
    cache::tool_text_cache().put(&key, fingerprint, cached.clone());
    Ok(cached)
}

/// 读取已解析路径的文本内容（目录拒绝、按行分页、带行号）。
///
/// 为什么按行渲染：模型需要用**行号**来定位与后续的行范围编辑；字符 offset 与
/// 行号无法互推，是旧实现里大文件"盲翻页"的根因（见 text_ops 模块文档）。
fn read_text_inner(
    full: &Path,
    display: &str,
    spec: &ReadSpec,
    want_head: bool,
) -> Result<(String, String), String> {
    let meta = std::fs::metadata(full).map_err(|e| format!("读取文件信息失败: {}", e))?;
    if meta.is_dir() {
        return Err(format!("{} 是目录，请改用 ls 查看目录内容", display));
    }
    // **二进制文档守卫**（Plan B v2 / D8 最后一处未修点）：
    // PDF / Office / ODF / RTF / EPUB 是压缩包或 OLE 容器，按 UTF-8 直读只会得到
    // 乱码（大量替换字符），既无信息量又污染模型上下文。明确拒绝并引导到
    // `read_document`——后者经 `DocumentLoader` 转换成 Markdown。
    if let Some(label) = document_converter_label(display) {
        return Err(format!(
            "{display} 是二进制文档（转换器：{label}），不能按文本直读。\
             请改用 read_document 工具读取其文本内容（它会转换成 Markdown）。"
        ));
    }
    if meta.len() > MAX_READ_FILE_BYTES {
        return Err(format!(
            "{display} 超过 read 单文件上限（{}MB，实际 {}MB）。请改用 grep 定位、\
             md_outline/read_section 分节读取，或拆分为多个文件",
            MAX_READ_FILE_BYTES / (1024 * 1024),
            meta.len() / (1024 * 1024)
        ));
    }
    let cached = load_cached_text(full, &meta)?;
    let total_lines = cached.total_lines().max(1);
    let rendered = render_read_impl(
        &cached.text,
        &cached.line_starts,
        total_lines,
        cached.total_chars,
        cached.indexed,
        display,
        spec,
    );
    let result = with_version_footer(rendered, &cached.version);
    let head = if want_head {
        head_snippet_from_text(&cached.text, MAX_SOURCE_SNIPPET_CHARS)
    } else {
        String::new()
    };
    Ok((result, head))
}

#[cfg(test)]
fn read_text(full: &Path, display: &str, spec: &ReadSpec) -> Result<String, String> {
    read_text_inner(full, display, spec, false).map(|(page, _)| page)
}

/// 异步读取入口：把整文件装载/哈希/文本渲染移到阻塞线程，避免占用 Tokio worker。
async fn read_text_owned(
    full: PathBuf,
    display: String,
    spec: ReadSpec,
    want_head: bool,
) -> Result<(String, String), String> {
    tokio::task::spawn_blocking(move || read_text_inner(&full, &display, &spec, want_head))
        .await
        .map_err(|e| format!("读取文本任务异常中止: {e}"))?
}

/// 把纯阻塞的文件系统/哈希/解析工作移出 Tokio worker。
async fn run_blocking_io<T, F>(label: &str, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("{label}任务异常中止: {e}"))?
}

async fn check_file_version_async(
    path: PathBuf,
    expected: String,
    display: String,
) -> Result<(), String> {
    run_blocking_io("版本校验", move || {
        let current = cache::file_version(&path)?;
        cache::check_expected_version(&current, Some(&expected), &display)
    })
    .await
}

/// 给 model 可见的 read 输出追加上下文版本令牌（用于后续条件写入）。
///
/// 令牌固定为 `v1:<sha256>`，与 `write`/`edit` 的 `expected_version` 共用同一格式；
/// 文件被外部编辑器修改后令牌变化，条件写入会 fail-closed 而不是静默覆盖。
fn with_version_footer(mut content: String, version: &str) -> String {
    if !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!("\n[文件版本 {version}]\n"));
    content
}

/// 把文件内容按 [`ReadSpec`] 渲染成带行号的模型可读文本。
fn render_read(text: &str, display: &str, spec: &ReadSpec) -> String {
    let line_starts = cache::line_starts(text);
    let total_lines = line_starts.len().max(1);
    let total_chars = text.chars().count();
    render_read_impl(text, &line_starts, total_lines, total_chars, true, display, spec)
}

/// 读取路径已预计算行索引/统计时的渲染实现（避免每次翻页重新扫描整个文件）。
fn render_read_impl(
    text: &str,
    line_starts: &[usize],
    total_lines: usize,
    total_chars: usize,
    indexed: bool,
    display: &str,
    spec: &ReadSpec,
) -> String {
    let mut out = String::new();
    // 大文件护栏：先告诉模型"这是个大文件、该怎么读"，避免它从第 1 页盲翻到最后一页
    if total_lines > 2000 || total_chars > 200_000 {
        out.push_str(&format!(
            "[{display}：共 {total_lines} 行 / {total_chars} 字符（约 {} KB）。\
             大文件建议先 md_outline 看结构，再用 start_line/end_line 或 grep 定位，不要从头顺序读完]\n\n",
            text.len() / 1024
        ));
    }
    let append_page = |out: &mut String, start: usize, end: usize, budget: usize| -> usize {
        let (page, last) = if indexed {
            text_ops::render_numbered_lines_with_end_indexed(
                text, line_starts, start, end, budget,
            )
        } else {
            // 极端多行文件（拒绝生成超大行索引）回退到逐行扫描，仍正常返回分页内容。
            text_ops::render_numbered_lines_with_end(text, start, end, budget)
        };
        out.push_str(&page);
        last
    };
    // 旧 offset 越界：保持"已达文件末尾"的旧语义（模型据此判断无需继续读）
    if spec.start_line.is_none()
        && spec.ranges.is_empty()
        && total_chars > 0
        && spec.offset >= total_chars
    {
        return format!(
            "[已达文件末尾（共 {total_lines} 行 / {total_chars} 字符），offset={} 超出范围]",
            spec.offset
        );
    }
    if !spec.ranges.is_empty() {
        let mut budget = MAX_FILE_READ_CHARS;
        for (s, e) in &spec.ranges {
            let (s, e) = ((*s).max(1), (*e).max(*s));
            if s > total_lines {
                out.push_str(&format!(
                    "[第 {s} 行超出文件总行数 {total_lines}，已跳过该区间]\n"
                ));
                continue;
            }
            out.push_str(&format!("--- 第 {s}-{e} 行 ---\n"));
            if budget == 0 {
                out.push_str("[本次读取已达输出上限，剩余区间请另发一次 read]\n");
                break;
            }
            let before = out.chars().count();
            append_page(&mut out, s, e.min(total_lines), budget);
            let used = out.chars().count().saturating_sub(before);
            budget = budget.saturating_sub(used);
        }
        return out;
    }
    // 行区间模式；缺 end_line 时读到当前页上限
    if let Some(s) = spec.start_line {
        let s = s.max(1);
        if s > total_lines {
            // 明确报错而不是静默夹到末行：否则模型会把最后一行当成第 N 行继续编辑
            return format!(
                "[start_line={s} 超出文件总行数 {total_lines}（共 {total_chars} 字符）；\
                 省略 start_line 可读首屏，或用 start_line=1 从开头读]"
            );
        }
        let e = spec.end_line.unwrap_or(total_lines).max(s).min(total_lines);
        append_page(&mut out, s, e, MAX_FILE_READ_CHARS);
        out.push_str(&format!(
            "\n[第 {s}-{e} 行（共 {total_lines} 行 / {total_chars} 字符）]\n"
        ));
        return out;
    }
    // 旧 offset（字符）模式：换算成起始行，仍按行分页返回，并在尾部给出下一次 start_line
    let start_line = if spec.offset == 0 {
        1
    } else {
        text.chars()
            .take(spec.offset)
            .filter(|c| *c == '\n')
            .count()
            + 1
    }
    .min(total_lines);
    let end_line = append_page(&mut out, start_line, total_lines, MAX_FILE_READ_CHARS);
    if end_line >= total_lines {
        out.push_str(&format!("\n[已到文件末尾：共 {total_lines} 行 / {total_chars} 字符]\n"));
    } else {
        out.push_str(&format!(
            "\n[已显示第 {start_line}-{end_line} 行（共 {total_lines} 行 / {total_chars} 字符）。\
             续读请用 start_line={}（或 end_line 指定区间；也可先用 md_outline 定位）]\n",
            end_line + 1
        ));
    }
    out
}

// ──────────────────────────── 文档读取（read_document）────────────────────────────

/// 该路径是否为「需要转换才能读成文本」的文档格式；返回转换器名（如 `anydoc`）。
///
/// 判据来自注册表：转换器**不是** `Converter::Plain` 的即需要转换。
/// 返回 `None` 表示文本/代码类（应走 [`read`]）。
fn document_converter_label(rel_path: &str) -> Option<&'static str> {
    use crate::core::document::filekind::Converter;
    let kind = crate::core::document::filekind::lookup(rel_path)?;
    match kind.converter {
        Converter::Plain => None,
        Converter::AnyDoc => Some("anydoc"),
        // Phase 4：epub 走「anydoc 正文 + rbook 目录」的富化通路
        Converter::Epub => Some("epub"),
        Converter::PdfInspector => Some("pdf-inspector"),
        Converter::LegacyPdf => Some("pdf-extract"),
    }
}

/// 跳过原因 → 给模型/用户的下一步建议（让失败可操作，而不只是"读不了"）。
fn skip_remedy(code: &str) -> &'static str {
    match code {
        "needs_ocr" => "该文件是扫描件（图片页），需先用 OCR 生成带文字层的 PDF 后才能检索/读取。",
        "encrypted" => "该文件已加密，请先解除保护后再放入知识库。",
        "too_large" => "该文件超过大小上限，可拆分后重试。",
        "not_utf8" => "该文本文件不是 UTF-8 编码，请转码。",
        "malformed" | "missing_part" => "文件结构已损坏，请用原软件重新另存后再试。",
        "resource_limit" => {
            "该文档触发了安全解析上限（嵌套层级/节点数/解压体积等），可能是异常构造的文件；\
             请确认文件来源，或另存为更简单的格式后重试。"
        }
        "too_small" => "提取到的有效内容过少（接近空文件）。",
        "empty_content" => "转换后没有提取到任何文本（可能整篇都是图片）。",
        "unsupported" => "该格式未登记，无法解析。",
        "io" => "文件读取失败（权限或被占用）。",
        _ => "请检查文件内容是否完整。",
    }
}

/// 经转换缓存装载（与索引侧 `indexer::load_with_cache`、预览侧同口径）。
///
/// 转换逻辑仍只有 `DocumentLoader` 一处；这里只是它前面的一层透明加速。
async fn load_document_cached(
    dir_path: &str,
    full: &Path,
    rel_path: &str,
) -> Result<
    crate::core::document::loader::DocumentSource,
    crate::core::document::loader::SkipReason,
> {
    let dir_path = dir_path.to_string();
    let full = full.to_path_buf();
    let rel_path = rel_path.to_string();
    tokio::task::spawn_blocking(move || {
        use crate::core::document::loader as loader;
        let cache_dir = crate::core::db::utils::get_cache_dir(&dir_path);
        match crate::core::db::conversion_cache::ConversionCache::open_shared(&cache_dir) {
            Ok(cache) => cache.load_or_convert(&full, &rel_path),
            Err(e) => {
                log::debug!("[tools] 转换缓存不可用（回退直接装载）: {e}");
                loader::load_document(&full, &rel_path)
            }
        }
    })
    .await
    .map_err(|e| {
        crate::core::document::loader::SkipReason::Io {
            detail: format!("文档转换任务异常中止: {e}"),
        }
    })?
}

/// 读取「文档」文件（PDF / Word / PowerPoint / Excel / ODF / RTF / EPUB…）的文本内容。
///
/// **与 [`read`] 的分工**：`read` 只适用于文本/代码类文件；对需要转换的二进制文档
/// 它会明确拒绝并引导到这里（旧实现对这些文件做 `from_utf8_lossy`，等于把压缩包的
/// 字节当文本塞进模型上下文）。
///
/// **实现取向**：底层走 `DocumentLoader`（Plan B v2 的唯一入口契约），因此
/// - 与索引/预览看到的**是同一份转换结果**（Office→anydoc，PDF→pdf-inspector）；
/// - 自动命中转换缓存，同一文件重复读取不重复解析；
/// - 失败时给出**可解释原因 + 下一步建议**（需 OCR / 加密 / 损坏 / 超限…），而非一段乱码。
///
/// 输出为 Markdown 正文，前置一行元信息（转换器/来源类型/页数）；分页语义与
/// [`read`] 一致（`offset` 为字符偏移）。
pub async fn read_document(
    cfg: &KbSearchConfig,
    rel_path: &str,
    offset: usize,
) -> Result<String, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, "读取")?;
    let full = safe_resolve(&cfg.dir_path, rel_path)?;
    let base = std::fs::canonicalize(&cfg.dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    ensure_not_mdgo(&full, &base, "读取")?;
    ensure_kb_resolved_path_allowed(cfg, &full, &base, KbPathKind::File, "读取")?;
    let meta = std::fs::metadata(&full).map_err(|e| format!("读取文件信息失败: {}", e))?;
    if meta.is_dir() {
        return Err(format!("{} 是目录，请改用 ls 查看目录内容", rel_path));
    }

    // 只接受注册表认可的「需转换文档」；文本类文件引导回 read（两个工具职责不重叠）
    match crate::core::document::filekind::lookup(rel_path) {
        None => {
            return Err(format!(
                "{} 未登记为可解析文档（格式不在注册表内）。若它是文本/代码文件，请用 read。",
                rel_path
            ));
        }
        Some(_) if document_converter_label(rel_path).is_none() => {
            return Err(format!(
                "{} 是文本类文件（可直接读取），请用 read 工具，无需 read_document。",
                rel_path
            ));
        }
        Some(_) => {}
    }

    let fingerprint = cache::FileFingerprint::from_metadata(&meta);
    let extra = format!("{rel_path}\u{0}{offset}");
    let cache_key = cache::cache_key("doc", &full.to_string_lossy(), &extra);
    if let Some(hit) = cache::tool_result_cache().get(&cache_key, fingerprint) {
        return Ok(hit.content.to_string());
    }

    let src = match load_document_cached(&cfg.dir_path, &full, rel_path).await {
        Ok(s) => s,
        Err(reason) => {
            let code = reason.code();
            return Err(format!(
                "无法解析 {rel_path}（{code}）：{}\n建议：{}",
                reason.message(),
                skip_remedy(code)
            ));
        }
    };

    // 元信息行：让模型知道"这份文本是怎么来的"，也是排查转换问题的线索
    let result = format_document_output(rel_path, &src, offset);
    // 引用来源记录与 read 一致（用转换后的正文片段）
    push_kb_source(cfg, rel_path, &src.text).await;
    // 提示注入防护：与 read 同口径（不可信知识库内容包裹可疑指令）
    let result = crate::core::security::wrap_suspicious(&result);
    cache::tool_result_cache().put(&cache_key, fingerprint, &result, None);
    Ok(result)
}

/// [`read_document`] 的输出拼装：**元信息行 +（可能分页的）Markdown 正文**。
///
/// 抽成纯函数（不依赖 `KbSearchConfig`）的理由：输出格式是**模型可见契约**
/// ——转换器/来源类型/页数/部分索引提示/截断续读指引都必须可被单测钉住，
/// 而单测不该为了验证一段字符串去构造 18 个字段的检索配置。
fn format_document_output(
    rel_path: &str,
    src: &crate::core::document::loader::DocumentSource,
    offset: usize,
) -> String {
    let mut meta_line = format!(
        "[文档] {rel_path} ｜ 转换器={} ｜ 来源类型={} ｜ 形态={}",
        src.converter.label(),
        src.source_kind,
        src.form.as_str()
    );
    if !src.page_spans.is_empty() {
        meta_line.push_str(&format!(" ｜ 页数={}", src.page_spans.len()));
    }
    if let crate::core::document::loader::DocStatus::PartiallyIndexed { skipped_pages } =
        &src.doc_status
    {
        meta_line.push_str(&format!(
            "\n[注意] 该文档有 {} 页无法提取文本（第 {} 页），其余内容如下。",
            skipped_pages.len(),
            skipped_pages
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if !src.warnings.is_empty() {
        meta_line.push_str(&format!("\n[转换提示] {}", src.warnings.join("；")));
    }

    let total = src.text.chars().count();
    let body = if offset >= total {
        format!("[已达文件末尾（正文共 {total} 字符），offset={offset} 超出范围]")
    } else {
        let chunk: String = src
            .text
            .chars()
            .skip(offset)
            .take(MAX_FILE_READ_CHARS)
            .collect();
        if offset + MAX_FILE_READ_CHARS >= total {
            chunk
        } else {
            format!(
                "{chunk}\n\n[内容过长：已显示第 {}~{} 字符（共 {total} 字符）。可再次调用 read_document 并指定 offset={} 读取后续内容]",
                offset + 1,
                offset + chunk.chars().count(),
                offset + MAX_FILE_READ_CHARS
            )
        }
    };
    format!("{meta_line}\n\n{body}")
}

/// 将一次知识库内容读取/搜索命中记录为引用来源（score=0 表示非检索命中，引用列表中排后）。///
/// 供 `read` / `grep` 等「直接读取知识库文件」的工具调用：这些路径此前不产生引用，
/// 导致同一 Agent 回答中引用「有时有、有时无」。命中写入 `search_sink` 后，
/// 在 `rag:done` 发射前由 `merge_search_sink` 与预检索来源合并，保证
/// 凡是用到知识库内容都有引用可查。
async fn push_kb_source(cfg: &KbSearchConfig, doc_name: &str, snippet: &str) {
    let text: String = snippet.chars().take(MAX_SOURCE_SNIPPET_CHARS).collect();
    if text.trim().is_empty() {
        return;
    }
    let hit = SearchHit {
        text,
        doc_name: doc_name.to_string(),
        chunk_index: 0,
        score: 0.0,
        score_vec: 0.0,
        score_bm25: 0.0,
        path_json: None,
        sentence_window: None,
        symbol_name: None,
        symbol_kind: None,
        chunk_type: None,
        tags: None,
        source_kind: None,
        converter: None,
        table_headers: None,
        score_rerank: None,
        query_sources: Vec::new(),
        source: None,
    };
    let mut guard = cfg.search_sink.lock().await;
    guard.push((hit, 0.0));
}

/// 读取知识库（当前打开目录）内文件或当前激活技能的参考文档（渐进式披露 L3）。
///
/// 兼容旧调用：仅按字符 `offset` 分页。需要按行/多区间读取请用 [`read_with`]。
#[allow(dead_code)] // 兼容入口：保留旧签名供其它模块/测试按 offset 读取
pub async fn read(cfg: &KbSearchConfig, rel_path: &str, offset: usize) -> Result<String, String> {
    read_with(
        cfg,
        rel_path,
        ReadSpec {
            offset,
            ..Default::default()
        },
    )
    .await
}

/// 读取文件（支持按行区间 / 多区间；见 [`ReadSpec`]）。
///
/// 解析顺序：
/// 1. 知识库目录内的相对路径（如 `docs/note.md`）
/// 2. 已激活技能的 SKILL.md 完整正文（如 `outline-mindmap/SKILL.md`）——
///    从内存注册表直读（技能启动时已加载进系统，系统内置技能为编译期嵌入，
///    无需落盘；激活正文超预算截断时引导走此路径）
/// 3. 当前激活技能目录下的相对路径（如 `references/flowchart.md`），
///    按激活技能逐一尝试；技能基础目录由 `cfg.skill_bases` 提供，仅限已激活技能
pub async fn read_with(
    cfg: &KbSearchConfig,
    rel_path: &str,
    spec: ReadSpec,
) -> Result<String, String> {
    // 安全边界前移：绝对路径/`..`/`.mdgo` 在进入文件系统或技能回退之前直接拒绝。
    lexical_path_guard(rel_path, "读取")?;
    match safe_resolve(&cfg.dir_path, rel_path) {
        Ok(full) => {
            let base = std::fs::canonicalize(&cfg.dir_path)
                .map_err(|e| format!("无法访问知识库目录: {e}"))?;
            ensure_not_mdgo(&full, &base, "读取")?;
            // canonical 后的黑名单检查：防 `allowed-link -> 黑名单文件` 的符号链接别名绕过。
            ensure_kb_resolved_path_allowed(cfg, &full, &base, KbPathKind::File, "读取")?;
            let (result, snippet) =
                read_text_owned(full, rel_path.to_string(), spec.clone(), true).await?;
            // 读取的是知识库（当前打开目录）内文件 → 记录为引用来源，
            // 使「直接读文件」的回答同样展示引用（与预检索/检索工具来源一致）。
            // 注意 snippet 用**原始文本**：渲染结果带 `123| ` 行号前缀与大文件横幅，
            // 直接当引用片段会把 UI 的来源面板污染成 "1| # 标题"。
            push_kb_source(cfg, rel_path, &snippet).await;
            // 提示注入防护：不可信知识库文件内容原样进模型前包裹可疑指令
            // （与子代理摘要/预检索上下文处理保持一致；无命中时原样返回）
            return Ok(crate::core::security::wrap_suspicious(&result));
        }
        Err(e) => {
            // 路径越界/知识库根不可访问等安全错误不能被技能回退吞掉（否则可能改读技能目录）。
            if is_security_resolve_error(&e) {
                return Err(e);
            }
            // 知识库内未找到：已激活技能 SKILL.md 完整正文走内存注册表直读
            // （技能已随启动加载进系统，系统内置技能为编译期嵌入、不落盘；
            // 命中未激活的已知技能时返回「先 activate_skill」的明确引导）
            if let Some(text) = read_active_skill_md(cfg, rel_path, &spec)? {
                return Ok(text);
            }
            // 兼容 `{skill_id}/references/...` 前缀（模型从 SKILL.md 里的相对
            // Markdown 链接推导路径时常带上前缀）：仅对已激活技能生效，剥掉前缀后
            // 按该技能目录解析。不做这层兼容时，路径会变成
            // `{base}/{skill_id}/{skill_id}/references/...` 而必然失败，
            // 且错误信息不提示正确写法，模型会反复重试（实测连续 8 次）。
            if let Some((skill_id, rest)) = split_skill_prefixed_ref(rel_path) {
                if let Some(skill) = cfg
                    .skill_state
                    .active_only()
                    .iter()
                    .find(|a| a.skill_id == skill_id)
                {
                    for (scope, base) in &cfg.skill_bases {
                        if scope != skill.scope.as_str() {
                            continue;
                        }
                        let dir = Path::new(base).join(&skill.skill_id);
                        if let Ok(full) = safe_resolve_in(&dir, rest) {
                            let (result, _) =
                                read_text_owned(full, rest.to_string(), spec.clone(), false).await?;
                            return Ok(crate::core::security::wrap_suspicious(&result));
                        }
                    }
                    return Err(format!(
                        "技能 '{skill_id}' 已激活，但未找到 '{rest}'。技能参考资料请用相对技能目录的路径：\
                         read path=\"{rest}\"（不要加 `{skill_id}/` 前缀）。"
                    ));
                }
                if cfg.skill_registry.find_enabled(skill_id).is_some() {
                    // 技能已知但本请求未激活：先尝试唯一命中的静态参考文档
                    // （跨请求续问场景，模型常沿用上一轮历史里的 <active_skill>）。
                    if let Some((skill_ref, full)) = find_unique_skill_ref(cfg, rest)? {
                        log::info!(
                            "[read] 技能 '{}' 本请求未激活，但参考文档唯一命中 {}：{}",
                            skill_id,
                            skill_ref,
                            rest
                        );
                        let (result, _) =
                            read_text_owned(full, rest.to_string(), spec.clone(), false).await?;
                        return Ok(crate::core::security::wrap_suspicious(&result));
                    }
                    return Err(format!(
                        "技能 '{skill_id}' 未激活，无法读取其参考文档。请先调用 activate_skill 激活技能，\
                         然后用 read path=\"{rest}\"（不要加技能 ID 前缀）读取。"
                    ));
                }
            }
            if cfg.skill_state.active_only().is_empty() {
                // 无任何已激活（Active）技能：先尝试「唯一命中」的静态参考文档
                // （技能激活是请求级状态，模型续问时常沿用上一轮历史里的
                // <active_skill> 正文而不再 activate_skill；参考文档是随包静态资源，
                // 唯一命中时允许读取，避免整条追问链路反复失败）。
                if let Some((skill_ref, full)) = find_unique_skill_ref(cfg, rel_path)? {
                    log::info!(
                        "[read] 本请求未激活技能，但参考文档唯一命中 {}：{}",
                        skill_ref,
                        rel_path
                    );
                    let (result, _) = read_text_owned(
                        full,
                        rel_path.to_string(),
                        spec.clone(),
                        false,
                    )
                    .await?;
                    return Ok(crate::core::security::wrap_suspicious(&result));
                }
                // 若目标是技能参考路径，明确指出需先激活技能，
                // 避免模型误以为文件不存在而反复尝试（浪费多轮工具调用）
                return Err(skill_ref_hint(rel_path, e));
            }
        }
    }
    let mut last_err = "文件不存在（知识库内与已激活技能的参考目录均未找到）".to_string();
    for skill in cfg.skill_state.active_only() {
        for (scope, base) in &cfg.skill_bases {
            if scope != skill.scope.as_str() {
                continue;
            }
            let dir = Path::new(base).join(&skill.skill_id);
            match safe_resolve_in(&dir, rel_path) {
                Ok(full) => {
                    let (result, _) = read_text_owned(
                        full,
                        rel_path.to_string(),
                        spec.clone(),
                        false,
                    )
                    .await?;
                    return Ok(crate::core::security::wrap_suspicious(&result));
                }
                Err(e) => last_err = e,
            }
        }
    }
    // 已激活技能目录都没有：再尝试唯一命中的其他已启用技能（跨请求续问场景）
    if let Some((skill_ref, full)) = find_unique_skill_ref(cfg, rel_path)? {
        log::info!(
            "[read] 已激活技能未命中，回退到唯一命中的技能参考文档 {}：{}",
            skill_ref,
            rel_path
        );
        let (result, _) = read_text_owned(
            full,
            rel_path.to_string(),
            spec.clone(),
            false,
        )
        .await?;
        return Ok(crate::core::security::wrap_suspicious(&result));
    }
    Err(skill_ref_hint(rel_path, last_err))
}

/// 在当前请求未激活目标技能时，按 `references/...` 在所有**已启用**技能目录里
/// 查找唯一命中（返回 `scope:id` 与绝对路径）。
///
/// 存在的理由：`ActiveSkillState` 是请求级状态，而对话历史会保留上一轮的
/// `<active_skill>` 正文；用户续问时模型经常直接 `read references/timeline.md`
/// 而不再 `activate_skill`，严格按「仅已激活技能可读」会让 L3 参考文档永远读不到。
/// 技能参考文档是随包/随项目分发的静态资源（不涉及用户数据），因此唯一命中时放行；
/// 多个技能同名参考文档时返回歧义错误，要求模型显式激活。
fn find_unique_skill_ref(
    cfg: &KbSearchConfig,
    rel_path: &str,
) -> Result<Option<(String, PathBuf)>, String> {
    if !rel_path.starts_with("references/") {
        return Ok(None);
    }
    let mut hits: Vec<(String, PathBuf)> = Vec::new();
    for skill in cfg.skill_registry.list(None) {
        if !skill.enabled {
            continue;
        }
        let Some((_, base)) = cfg
            .skill_bases
            .iter()
            .find(|(scope, _)| scope == skill.scope.as_str())
        else {
            continue;
        };
        let dir = Path::new(base).join(&skill.id);
        if let Ok(full) = safe_resolve_in(&dir, rel_path) {
            hits.push((format!("{}:{}", skill.scope.as_str(), skill.id), full));
        }
    }
    match hits.len() {
        0 => Ok(None),
        1 => Ok(hits.pop()),
        _ => Err(format!(
            "路径 '{}' 在多个技能中都存在（{}）。请先调用 activate_skill 指定要使用哪个技能，再读取其参考文档。",
            rel_path,
            hits.iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join("、")
        )),
    }
}

/// 识别 `{skill_id}/references/...` 与 `{skill_id}/SKILL.md` 两种带技能 ID 前缀的
/// 技能路径，返回 `(skill_id, 相对技能目录的剩余路径)`。
///
/// 只认这两种形态（不把任意 `a/b` 当技能路径），避免知识库里的普通二级路径
/// （如 `docs/note.md`）被误判成技能引用。
fn split_skill_prefixed_ref(rel_path: &str) -> Option<(&str, &str)> {
    let (id, rest) = rel_path.split_once('/')?;
    if id.is_empty() || rest.is_empty() {
        return None;
    }
    if rest.starts_with("references/") || rest == "SKILL.md" {
        Some((id, rest))
    } else {
        None
    }
}

/// 读取已激活技能的 SKILL.md 完整正文（内存注册表直读，不经过磁盘）。
///
/// 支持 `{skill_id}/SKILL.md` 路径（激活正文超预算截断时的引导路径）：
/// 技能正文随注册表在启动时已加载进系统内存（系统内置技能为编译期
/// `include_str!` 嵌入），此处直接取用完整正文并按 [`read_text`] 相同的
/// offset 分页语义返回，避免模型为获取完整指令而去磁盘上找并不存在的文件。
///
/// 返回 `Ok(None)` 表示该路径不是技能正文路径（或技能未激活），由调用方继续
/// 走磁盘参考文档解析；命中未激活的已知技能时返回带激活引导的错误。
fn read_active_skill_md(
    cfg: &KbSearchConfig,
    rel_path: &str,
    spec: &ReadSpec,
) -> Result<Option<String>, String> {
    let p = Path::new(rel_path);
    let is_skill_md = p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md");
    if !is_skill_md {
        return Ok(None);
    }
    let id = p
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    // 裸 `SKILL.md`（无技能 ID 前缀）：交给磁盘分支（base/{skill_id}/SKILL.md）
    if id.is_empty() {
        return Ok(None);
    }
    for act in cfg.skill_state.active_only() {
        if act.skill_id != id {
            continue;
        }
        let skill = cfg
            .skill_registry
            .get(act.scope, &act.skill_id)
            .or_else(|| cfg.skill_registry.find_enabled(&act.skill_id));
        if let Some(skill) = skill {
            let body = skill.body.trim();
            let full = if body.is_empty() {
                format!(
                    "技能 {}（{} v{}）无正文内容。",
                    skill.name, skill.id, skill.version
                )
            } else {
                format!(
                    "{}（{} v{}）SKILL.md 完整正文（系统内存直读）：\n\n{}",
                    skill.name, skill.id, skill.version, body
                )
            };
            // 与磁盘文件同一套读取语义（行号分页 / 行区间 / 多区间 / 旧 offset），
            // 否则模型对 SKILL.md 传 start_line 会被静默忽略，行为与 read 文档不符。
            return Ok(Some(render_read(&full, rel_path, spec)));
        }
    }
    // 是技能正文路径但该技能未激活：给出明确引导，避免模型误以为文件不存在而反复尝试
    if cfg.skill_registry.find_enabled(&id).is_some() {
        return Err(format!(
            "技能 '{id}' 未激活，无法读取其 SKILL.md。请先调用 activate_skill 激活该技能后重试。"
        ));
    }
    Ok(None)
}

/// 当读取路径指向技能参考文档（`references/` 开头，或 `{skill_id}/references/`）
/// 而解析失败时，在原错误信息后追加可执行的纠正引导。
fn skill_ref_hint(rel_path: &str, base_err: String) -> String {
    if rel_path.starts_with("references/") {
        format!(
            "{}。提示：references/ 开头的路径是技能参考文档；技能激活状态仅在单次请求内有效\
             （对话历史里的 <active_skill> 正文不代表本请求已激活），请先调用 activate_skill \
             激活对应技能后再读取。",
            base_err
        )
    } else if let Some((id, rest)) = split_skill_prefixed_ref(rel_path) {
        format!(
            "{}。提示：带技能 ID 前缀的路径不受支持；技能参考文档请用相对技能目录的路径 `{}`\
             （即 read path=\"{}\"），并确认已调用 activate_skill 激活技能 '{}'。",
            base_err, rest, rest, id
        )
    } else {
        base_err
    }
}

#[allow(dead_code)] // 兼容旧调用入口；工具层已改用 list_files_scoped
pub async fn list_files(cfg: &KbSearchConfig, pattern: &str, max_items: u32) -> Result<String, String> {
    list_files_scoped(cfg, pattern, max_items, None, None).await
}

/// `ls` 完整语义：可选的子树路径与深度。
///
/// - 不传 `path`：保持旧行为（整库递归列表，兼容依赖此语义的模型调用）；传 `depth` 时按
///   相对知识库根的层数过滤。
/// - 传 `path`：**只遍历该子树**（默认深度 1，避免“看一个目录却全库扫描”）；返回的路径仍是
///   相对知识库根路径，可直接喂给 `read` / `grep`。
/// - 两种模式都复用 `IgnoreMatcher` 的黑名单与隐藏文件规则，遍历不跟随符号链接。
pub async fn list_files_scoped(
    cfg: &KbSearchConfig,
    pattern: &str,
    max_items: u32,
    path: Option<&str>,
    depth: Option<usize>,
) -> Result<String, String> {
    let cfg = cfg.clone();
    let pattern = pattern.to_string();
    let path = path.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        list_files_scoped_sync(&cfg, &pattern, max_items, path.as_deref(), depth)
    })
    .await
    .map_err(|e| format!("列目录任务异常中止: {e}"))?
}

fn list_files_scoped_sync(
    cfg: &KbSearchConfig,
    pattern: &str,
    max_items: u32,
    path: Option<&str>,
    depth: Option<usize>,
) -> Result<String, String> {
    let pattern = pattern.trim().to_lowercase();
    let max = (max_items as usize).clamp(1, MAX_LIST_ITEMS);
    let explicit_path = path.map(str::trim).filter(|p| !p.is_empty());
    let root = std::fs::canonicalize(&cfg.dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;

    let (entries, scope_label): (Arc<Vec<(String, u64)>>, Option<String>) =
        if let Some(p) = explicit_path {
            let (_base, start) = resolve_kb_dir_no_symlink(&cfg.dir_path, p)?;
            let max_depth = depth.unwrap_or(1).clamp(1, MAX_LIST_DEPTH);
            let ignore = cfg.ignore_matcher.as_ref();
            let start_rel = normalize_rel_prefix(p);
            // 指定 path 同样必须遵守黑名单/隐藏目录规则，否则 `ls path="mdgo_assets"` 或
            // `ls path=".git"` 会绕过整库列出的过滤（旧 flat 列表不会展示这些目录）。
            let mut prefix = String::new();
            for comp in Path::new(&start_rel).components() {
                let std::path::Component::Normal(name) = comp else { continue; };
                let name = name.to_string_lossy();
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(&name);
                if !ignore.is_kb_dir_allowed(&name, &prefix) {
                    return Err(format!(
                        "目录被黑名单或隐藏规则排除，无法列出：{start_rel}"
                    ));
                }
            }
            let mut found = Vec::new();
            walk_dir_scoped(&start, &start_rel, &ignore, max_depth, &mut found);
            found.sort_by(|a, b| a.0.cmp(&b.0));
            let display = if start_rel.is_empty() { "." } else { start_rel.as_str() };
            (Arc::new(found), Some(format!("目录 {display}（深度 {max_depth}）")))
        } else {
            let cached = get_or_refresh_cache(&cfg.dir_path, &cfg.dir_blacklist, &cfg.file_blacklist)?;
            if let Some(d) = depth {
                let d = d.clamp(1, MAX_LIST_DEPTH);
                let filtered: Vec<(String, u64)> = cached
                    .iter()
                    .filter(|(rel, _)| rel_depth(rel) <= d)
                    .cloned()
                    .collect();
                (Arc::new(filtered), Some(format!("最大深度 {d}")))
            } else {
                (cached, None)
            }
        };

    // 先统计全部匹配数再取展示上限，超限时明确告知剩余数量（避免模型误判目录规模）
    let all_matched: Vec<&(String, u64)> = if pattern.is_empty() {
        entries.iter().collect()
    } else {
        entries
            .iter()
            .filter(|(rel, _)| rel.to_lowercase().contains(&pattern))
            .collect()
    };
    let total = all_matched.len();
    if total == 0 {
        let prefix = scope_label
            .as_deref()
            .map(|s| format!("{s} "))
            .unwrap_or_default();
        return Ok(format!(
            "{prefix}未找到匹配的文件（模式：{}）",
            if pattern.is_empty() { "全部" } else { &pattern }
        ));
    }
    let lines: Vec<String> = all_matched
        .iter()
        .take(max)
        .map(|(rel, size)| format_ls_entry(&root, rel, *size))
        .collect();
    let mut out = match scope_label {
        Some(label) => format!(
            "{label}，共 {total} 项（时间为本地时间）：\n{}",
            lines.join("\n")
        ),
        None => format!(
            "共 {total} 项（时间为本地时间）：\n{}",
            lines.join("\n")
        ),
    };
    if total > max {
        out.push_str(&format!(
            "\n（另有 {} 项未展示，可加过滤条件或提高 max_items）",
            total - max
        ));
    }
    Ok(out)
}

fn normalize_rel_prefix(rel: &str) -> String {
    let normalized = rel
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if normalized == "." { String::new() } else { normalized }
}

/// 读取文件/目录的创建时间（macOS 用 st_birthtime，其余平台优先 std::fs::Metadata::created）。
///
/// `Metadata::created()` 在部分文件系统上不可用（Linux 某些挂载、网络盘等），
/// 此时返回 None，上层展示为“未知”，不使整个 ls 失败。
fn metadata_created_time(meta: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(created) = meta.created() {
            return Some(created);
        }
        use std::os::macos::fs::MetadataExt;
        let secs = meta.st_birthtime();
        let nsec = meta.st_birthtime_nsec();
        if secs > 0 && (0..1_000_000_000).contains(&nsec) {
            if let Some(t) = std::time::UNIX_EPOCH
                .checked_add(std::time::Duration::new(secs as u64, nsec as u32))
            {
                return Some(t);
            }
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        meta.created().ok()
    }
}

fn format_ls_local_time(t: Option<std::time::SystemTime>) -> String {
    use chrono::TimeZone;
    let Some(t) = t else {
        return "未知".to_string();
    };
    let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) else {
        return "未知".to_string();
    };
    match chrono::Local
        .timestamp_opt(d.as_secs() as i64, d.subsec_nanos())
        .single()
    {
        Some(dt) => dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => "未知".to_string(),
    }
}

/// 单条 ls 输出：文件显示大小，目录显示目录标记，两者都带本地创建/修改时间。
///
/// 只为最终展示的上限条数（≤60）做 metadata 读取，不改变文件列表缓存结构。
fn format_ls_entry(root: &Path, rel: &str, size: u64) -> String {
    let entry_path = root.join(rel.trim_end_matches('/'));
    let meta = std::fs::symlink_metadata(&entry_path).ok();
    let created = meta.as_ref().and_then(metadata_created_time);
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let created = format_ls_local_time(created);
    let modified = format_ls_local_time(modified);
    if rel.ends_with('/') {
        format!("{rel}  (目录, 创建={created}, 修改={modified})")
    } else {
        format!("{rel}  ({size} 字节, 创建={created}, 修改={modified})")
    }
}

/// 相对路径的层级数（`a/b.md` → 2，`a/` → 1）。
fn rel_depth(rel: &str) -> usize {
    rel.trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .count()
}

/// 遍历指定子树（相对 `base` 的 start_rel 由调用方规范化），不跟随符号链接。
fn walk_dir_scoped(
    start: &Path,
    start_rel: &str,
    ignore: &IgnoreMatcher,
    max_depth: usize,
    out: &mut Vec<(String, u64)>,
) {
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(start.to_path_buf(), start_rel.to_string(), 1)];
    while let Some((dir, dir_rel, level)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue; };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else { continue; };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = if dir_rel.is_empty() {
                name.clone()
            } else {
                format!("{dir_rel}/{name}")
            };
            let path = entry.path();
            if file_type.is_dir() {
                if !ignore.is_kb_dir_allowed(&name, &rel) {
                    continue;
                }
                out.push((format!("{rel}/"), 0));
                if level < max_depth {
                    stack.push((path, rel, level + 1));
                }
            } else if file_type.is_file() {
                if !ignore.is_kb_file_allowed(&name, &rel) {
                    continue;
                }
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                out.push((rel, size));
            }
        }
    }
}

// ─────────────────────────── 内容搜索工具（grep） ───────────────────────────

/// 单次搜索最多返回的命中文件数——见 limits::MAX_GREP_FILES
/// 单文件最多返回的匹配行数（context=0 时即最大输出行数）——见 limits::MAX_GREP_OUTPUT_CHARS
const MAX_GREP_LINES_PER_FILE: usize = 10;
/// 匹配行最大显示长度（超长截断）
const MAX_GREP_LINE_CHARS: usize = 200;
/// context>0 时单文件最多输出的行数上限（含上下文行，防止输出爆炸）
const MAX_GREP_CONTEXT_OUTPUT_LINES: usize = 40;
/// 参与搜索的文件大小上限（跳过超大文件，避免拖慢工具调用）
const MAX_GREP_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 单次搜索累计扫描字节上限（超出即停止，避免大知识库下串行读全库拖慢模型轮次）
const MAX_GREP_SCAN_BYTES: u64 = 200 * 1024 * 1024;
/// glob 模式单条长度上限（超长视为无效，防滥用）
const MAX_GLOB_PATTERN_CHARS: usize = 128;

/// 解析后的搜索模式：引号包裹 → 精确连续短语；否则多关键词。
#[derive(Debug, Clone)]
struct ParsedPattern {
    /// 精确短语模式（引号包裹）：整体作为连续子串匹配，不拆词
    exact: bool,
    /// 关键词列表（已小写化）
    terms: Vec<String>,
}

/// 解析 pattern：
/// - 首尾均为双引号（长度≥2）→ 精确短语：剥离引号后整体连续匹配（如 `"fn main()"`）
/// - 否则按空白拆分为多个关键词（同时清理残缺的引号字符，提升模型传参鲁棒性）
fn parse_pattern(pattern: &str) -> ParsedPattern {
    let pattern = pattern.trim();
    if pattern.len() >= 2 && pattern.starts_with('"') && pattern.ends_with('"') {
        let inner = pattern[1..pattern.len() - 1].trim();
        if !inner.is_empty() {
            return ParsedPattern {
                exact: true,
                terms: vec![inner.to_lowercase()],
            };
        }
    }
    ParsedPattern {
        exact: false,
        terms: pattern
            .trim_matches('"')
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .collect(),
    }
}

/// 轻量 glob 匹配器：仅服务于单次 grep 的 include/exclude 临时过滤，
/// 不污染全局文件列表缓存（全局黑白名单仍由 IgnoreMatcher 负责）。
struct GlobMatcher {
    patterns: Vec<regex::Regex>,
}

impl GlobMatcher {
    fn new(patterns: &[String]) -> Self {
        let patterns = patterns
            .iter()
            .filter_map(|p| {
                let p = p.trim();
                if p.is_empty() || p.chars().count() > MAX_GLOB_PATTERN_CHARS {
                    return None;
                }
                glob_to_regex(p).and_then(|re| regex::Regex::new(&re).ok())
            })
            .collect();
        Self { patterns }
    }

    fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    fn is_match(&self, rel: &str) -> bool {
        self.patterns.iter().any(|re| re.is_match(rel))
    }
}

/// 将 glob 模式编译为正则：
/// - `*` → `[^/]*`；`?` → `[^/]`；`**` → `.*`；`**/` → `(?:.*/)?`
/// - 含 `/` 或 `/` 开头 → 锚定根目录；不含 `/` → 匹配任意层级下的 basename
/// - 以 `/**` 结尾 → 目录全包含语义（目录本身及其下全部文件）
/// - 无通配符的裸名（如 `src`、`target/`）→ 自动展开为子树语义 `src/**`，
///   与 IgnoreMatcher 的目录规则对齐：既匹配条目本身，也匹配其下全部文件，
///   避免 `include:["src"]` 静默零命中、`exclude:["target"]` 漏排目录树
fn glob_to_regex(pat: &str) -> Option<String> {
    let mut p = pat;
    let dir_all = p.ends_with("/**");
    if dir_all {
        p = &p[..p.len() - 3];
    }
    // 以 `/` 结尾（如 "target/"）→ 目录语义
    let trailing_slash = p.ends_with('/') && p.len() > 1;
    if trailing_slash {
        p = &p[..p.len() - 1];
    }
    if p.is_empty() {
        return None;
    }
    let anchored = p.starts_with('/');
    if anchored {
        p = &p[1..];
    }
    let has_slash = p.contains('/');
    // 裸名（无通配符、无斜杠）或目录写法 → 展开为"条目本身 + 其下全部文件"
    let bare_name = !p.contains('*') && !p.contains('?') && !has_slash;
    let expand_tree = dir_all || trailing_slash || bare_name;

    let mut re = String::new();
    if anchored || has_slash {
        re.push('^');
    } else {
        re.push_str("(?:^|.*/)"); // 无斜杠 → 匹配任意层级下的同名 basename
    }
    let mut chars = p.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        re.push_str("(?:.*/)?");
                    } else {
                        re.push_str(".*");
                    }
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            // 字符类：[abc]、[a-z]、[!abc]（取反）——保留类内容，转义类内特殊字符
            '[' => {
                let mut class = String::from("[");
                if chars.peek() == Some(&'!') {
                    chars.next();
                    class.push('^');
                }
                let mut closed = false;
                for c2 in chars.by_ref() {
                    if c2 == ']' {
                        class.push(']');
                        closed = true;
                        break;
                    }
                    if matches!(c2, '\\' | '^' | ']') {
                        class.push('\\');
                    }
                    class.push(c2);
                }
                if !closed {
                    // 未闭合的 `[` 按字面量处理
                    re.push_str("\\[");
                    continue;
                }
                re.push_str(&class);
            }
            '.' | '+' | '(' | ')' | '{' | '}' | '|' | '^' | '$' | '\\' => {
                re.push('\\');
                re.push(c);
            }
            _ => re.push(c),
        }
    }
    if expand_tree {
        re.push_str("(?:/.*)?");
    }
    re.push('$');
    Some(re)
}

/// 扫描单个文件内容，返回 (文件是否命中, 输出行列表)。
///
/// - 文件级规则：AND 模式要求全部关键词出现在文件中（可不同行）；OR 模式任一关键词出现即命中；
///   精确短语模式要求短语连续出现。
/// - 行级展示：展示包含任一关键词/短语的行；`context>0` 时附带上下文行并用 `>` 标记命中行。
/// - `list_only=true` 只判定命中不生成行输出。
fn scan_content(
    text: &str,
    parsed: &ParsedPattern,
    mode_and: bool,
    context: usize,
    list_only: bool,
) -> (bool, Vec<String>) {
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    // 单次遍历同时完成：小写化、每行是否命中、每个关键词的行命中次数、文件级存在性。
    // 旧实现先 lower 再逐词扫描 lower_lines（AND 模式额外扫两遍），大文件下是数倍 CPU。
    let mut lower_lines: Vec<String> = Vec::with_capacity(n);
    let mut line_hit = vec![false; n];
    let mut term_line_counts = vec![0usize; parsed.terms.len()];
    let mut any_hit = false;
    for (i, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();
        let mut hit = false;
        for (ti, term) in parsed.terms.iter().enumerate() {
            if lower.contains(term.as_str()) {
                term_line_counts[ti] += 1;
                hit = true;
            }
        }
        line_hit[i] = hit;
        any_hit |= hit;
        lower_lines.push(lower);
    }
    if !any_hit {
        return (false, Vec::new());
    }
    // 文件级 AND：全部关键词都出现在文件中（可在不同行）
    if !parsed.exact && mode_and && term_line_counts.iter().any(|c| *c == 0) {
        return (false, Vec::new());
    }
    if list_only {
        return (true, Vec::new());
    }

    // 命中行总数（用于超限提示）
    let total_matched = line_hit.iter().filter(|b| **b).count();
    // 命中行号（最多 MAX_GREP_LINES_PER_FILE 个，与旧行为一致）：
    // AND 多关键词模式优先展示包含"最稀有词"的行，避免稀有词所在行被前面大量
    // 命中行挤掉，导致模型误判文件未含该词（文件级命中本身是正确的）。
    let match_idxs: Vec<usize> = if !parsed.exact && mode_and && parsed.terms.len() > 1 {
        let rare_term = &parsed.terms
            [term_line_counts
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| **c)
                .map(|(i, _)| i)
                .unwrap_or(0)];
        let mut picked: Vec<usize> = Vec::new();
        let mut picked_set = vec![false; n];
        // 第一优先：包含稀有词的行（保持行序）
        for i in 0..n {
            if line_hit[i] && lower_lines[i].contains(rare_term.as_str()) {
                picked.push(i);
                picked_set[i] = true;
            }
        }
        // 补齐其余命中行（保持行序，上限 MAX_GREP_LINES_PER_FILE）
        for i in 0..n {
            if picked.len() >= MAX_GREP_LINES_PER_FILE {
                break;
            }
            if line_hit[i] && !picked_set[i] {
                picked.push(i);
                picked_set[i] = true;
            }
        }
        picked
    } else {
        (0..n)
            .filter(|&i| line_hit[i])
            .take(MAX_GREP_LINES_PER_FILE)
            .collect()
    };
    if match_idxs.is_empty() {
        return (true, Vec::new());
    }

    // 构建输出窗口（context=0 只含命中行；>0 为命中行 ±context）
    let mut include = vec![false; n];
    for &i in &match_idxs {
        if context == 0 {
            include[i] = true;
        } else {
            let lo = i.saturating_sub(context);
            let hi = (i + context + 1).min(n);
            for j in lo..hi {
                include[j] = true;
            }
        }
    }

    let mut out: Vec<String> = Vec::new();
    if context == 0 {
        // 兼容旧输出格式：`  行号: 内容`
        for i in 0..n {
            if include[i] {
                let display: String = lines[i].chars().take(MAX_GREP_LINE_CHARS).collect();
                out.push(format!("  {}: {}", i + 1, display));
            }
        }
        if total_matched > match_idxs.len() {
            out.push(format!(
                "  ... 另有 {} 个匹配行未展示",
                total_matched - match_idxs.len()
            ));
        }
        return (true, out);
    }

    // context>0：`>` 标记命中行，空格前缀为上下文行；非连续区间用 `--` 分隔
    let mut emitted = 0usize;
    let mut prev_included = false;
    for i in 0..n {
        if !include[i] {
            prev_included = false;
            continue;
        }
        if emitted >= MAX_GREP_CONTEXT_OUTPUT_LINES {
            break;
        }
        if !prev_included && !out.is_empty() {
            out.push("  --".to_string());
        }
        let display: String = lines[i].chars().take(MAX_GREP_LINE_CHARS).collect();
        let marker = if line_hit[i] { ">" } else { " " };
        out.push(format!("{} {:>3}: {}", marker, i + 1, display));
        prev_included = true;
        emitted += 1;
    }
    if total_matched > match_idxs.len() {
        out.push(format!(
            "  -- 另有 {} 个匹配行未展示",
            total_matched - match_idxs.len()
        ));
    }
    (true, out)
}

/// 在知识库目录内所有文本文件中搜索关键词（大小写不敏感子串匹配），
/// 返回 `文件路径:行号:匹配行`，供模型先定位再精读（配合 read + offset）。
///
/// 模式：
/// - `pattern` 以空白分隔多个关键词：默认 AND（文件需同时包含全部词，可不同行），
///   `match_mode="or"` 时任一关键词出现即命中
/// - `pattern` 用双引号包裹（如 `"fn main()"`）→ 精确连续短语匹配
/// - `include`/`exclude` 用 glob 限定/排除文件（仅本次搜索生效，不污染全局缓存）
/// - `context_lines` 展示命中行前后上下文；`list_only=true` 仅返回文件名
#[derive(Debug)]
struct GrepCandidateResult {
    rel: String,
    matched: bool,
    lines: Vec<String>,
    skipped: bool,
    doc_binary_skipped: bool,
    cancelled: bool,
}

/// 单文件扫描（在阻塞/rayon 线程执行；每文件进入时检查取消令牌）。
fn scan_grep_candidate(
    dir_path: &str,
    rel: &str,
    parsed: &ParsedPattern,
    mode_and: bool,
    context: usize,
    list_only: bool,
    cancel: Option<&CancellationToken>,
) -> GrepCandidateResult {
    if cancel.is_some_and(|c| c.is_cancelled()) {
        return GrepCandidateResult {
            rel: rel.to_string(),
            matched: false,
            lines: Vec::new(),
            skipped: false,
            doc_binary_skipped: false,
            cancelled: true,
        };
    }
    let full = match safe_resolve(dir_path, rel) {
        Ok(p) => p,
        Err(_) => {
            return GrepCandidateResult {
                rel: rel.to_string(),
                matched: false,
                lines: Vec::new(),
                skipped: true,
                doc_binary_skipped: false,
                cancelled: false,
            }
        }
    };
    let data = match std::fs::read(&full) {
        Ok(d) => d,
        Err(_) => {
            return GrepCandidateResult {
                rel: rel.to_string(),
                matched: false,
                lines: Vec::new(),
                skipped: true,
                doc_binary_skipped: false,
                cancelled: false,
            }
        }
    };
    // 含 NUL 视为二进制；注册表认可的文档（PDF/Office…）单独计数并给出 read_document 指引。
    if data.contains(&0) {
        return GrepCandidateResult {
            rel: rel.to_string(),
            matched: false,
            lines: Vec::new(),
            skipped: false,
            doc_binary_skipped: document_converter_label(rel).is_some(),
            cancelled: false,
        };
    }
    let text = String::from_utf8_lossy(&data);
    let (matched, lines) = scan_content(&text, parsed, mode_and, context, list_only);
    GrepCandidateResult {
        rel: rel.to_string(),
        matched,
        lines,
        skipped: false,
        doc_binary_skipped: false,
        cancelled: false,
    }
}

pub async fn grep_files(
    cfg: &KbSearchConfig,
    pattern: &str,
    max_files: u32,
    include: &[String],
    exclude: &[String],
    context_lines: usize,
    match_mode: &str,
    list_only: bool,
    cancel: Option<&CancellationToken>,
) -> Result<String, String> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("搜索关键词为空，请提供 pattern 参数".to_string());
    }
    // 过短限制仅针对单个 ASCII 字符（如 "a"、"1" 噪声大）；
    // 单个中文字符（如 "图"、"表"）是常见检索词，放行
    if pattern.chars().count() < 2 && pattern.chars().all(|c| c.is_ascii()) {
        return Err("搜索关键词过短（至少 2 个字符），请提供更具体的关键词".to_string());
    }
    let parsed = parse_pattern(pattern);
    if parsed.terms.is_empty() {
        return Err("搜索关键词为空，请提供 pattern 参数".to_string());
    }
    let mode_and = match_mode != "or";
    let context = context_lines.min(GREP_CONTEXT_MAX);
    let limit = (max_files as usize).clamp(1, MAX_GREP_FILES);

    // 缓存读取（冷缓存时为全量目录遍历）、候选过滤与文件匹配均为 CPU/IO 密集
    // 操作，整体移到阻塞线程执行，避免阻塞 tokio 执行线程与 agent 异步循环，
    // 也避免大知识库冷缓存时首次 grep 卡死（遍历无取消机制，绝不能跑在 async 线程上）。
    let dir_path = cfg.dir_path.clone();
    // 目录/文件黑名单（gitignore 风格）按用户配置过滤（与 ls/glob 一致）；
    // `.mdgo` 等系统内置隐藏目录仍由 IgnoreMatcher 内置规则排除
    let dir_blacklist = cfg.dir_blacklist.clone();
    let file_blacklist = cfg.file_blacklist.clone();
    let include_owned = include.to_vec();
    let exclude_owned = exclude.to_vec();
    let parsed_for_search = parsed.clone();
    let cancel_token = cancel.cloned();
    let (hits, truncated, skipped, hit_total, doc_binary_skipped) = tokio::task::spawn_blocking(move || {
        let entries = get_or_refresh_cache(&dir_path, &dir_blacklist, &file_blacklist)?;
        let include_matcher = GlobMatcher::new(&include_owned);
        let exclude_matcher = GlobMatcher::new(&exclude_owned);

        // 候选文件过滤：全局缓存 → 大小上限 → 本次 include/exclude glob（内存过滤，不污染缓存）
        let candidates: Vec<(String, u64)> = entries
            .iter()
            .filter(|(rel, size)| !rel.ends_with('/') && *size <= MAX_GREP_FILE_BYTES)
            .filter(|(rel, _)| include_matcher.is_empty() || include_matcher.is_match(rel))
            .filter(|(rel, _)| !exclude_matcher.is_match(rel))
            .cloned()
            .collect();

        // 确定性扫描预算：先按路径序取前缀（累计大小 ≤ 上限），剩余文件完全不读；
        // 这样并行扫描的“扫了哪些文件”不受线程调度影响，截断语义可复现。
        let mut planned: u64 = 0;
        let mut selected: Vec<(String, u64)> = Vec::with_capacity(candidates.len());
        let mut truncated = false;
        for candidate in candidates {
            if planned.saturating_add(candidate.1) > MAX_GREP_SCAN_BYTES {
                truncated = true;
                break;
            }
            planned = planned.saturating_add(candidate.1);
            selected.push(candidate);
        }

        // 文件级并行（rayon）：每文件独立读取/扫描，结果由 par_iter 的 collect 保持输入顺序，
        // 后续按模型可读的确定性顺序裁取前 N 个命中文件。
        use rayon::prelude::*;
        let results: Vec<GrepCandidateResult> = selected
            .par_iter()
            .map(|(rel, _)| {
                scan_grep_candidate(
                    &dir_path,
                    rel,
                    &parsed_for_search,
                    mode_and,
                    context,
                    list_only,
                    cancel_token.as_ref(),
                )
            })
            .collect();
        if results.iter().any(|r| r.cancelled)
            || cancel_token.as_ref().is_some_and(|c| c.is_cancelled())
        {
            return Err("搜索已取消".to_string());
        }

        let mut hits: Vec<(String, Vec<String>)> = Vec::new();
        let mut hit_total = 0u32;
        let mut skipped = 0u32;
        // 二进制**文档**被跳过的数量（与 `skipped` 分开：原因不同，提示也不同）
        let mut doc_binary_skipped = 0u32;
        for r in results {
            if r.doc_binary_skipped {
                doc_binary_skipped += 1;
                continue;
            }
            if r.skipped {
                skipped += 1;
                continue;
            }
            if !r.matched {
                continue;
            }
            hit_total += 1;
            // 已达展示上限：仅计数不再存储（扫描预算仍限制总耗时），输出时提示剩余数量
            if hits.len() >= limit {
                continue;
            }
            if list_only {
                hits.push((r.rel, Vec::new()));
            } else if !r.lines.is_empty() {
                hits.push((r.rel, r.lines));
            }
        }
        Ok::<_, String>((hits, truncated, skipped, hit_total, doc_binary_skipped))
    })
    .await
    .map_err(|e| format!("搜索文件内容失败: {}", e))??;

    // 读取失败提示：区分"术语不存在"与"文件不可读"，避免误导模型
    let mut skip_note = if skipped > 0 {
        format!("\n（注：{} 个文件读取失败被跳过，结果可能不完整）", skipped)
    } else {
        String::new()
    };
    // 二进制文档提示：它们**没有被搜索**，所以"未找到"不代表"内容不存在"
    if doc_binary_skipped > 0 {
        skip_note.push_str(&format!(
            "\n（注：本次有 {} 个文档文件是二进制格式（PDF/Office 等），grep 无法搜索其内容；\
             若需查看其中内容，请用 read_document 读取该文件）",
            doc_binary_skipped
        ));
    }

    // 将 grep 命中的知识库文件记录为引用来源（模型使用的知识库内容对用户透明），
    // 与 read / 预检索 / kb_search 的来源路径保持一致
    if !list_only {
        for (rel, lines) in &hits {
            if !lines.is_empty() {
                push_kb_source(cfg, rel, &lines.join("\n")).await;
            }
        }
    }

    if hits.is_empty() {
        // 精确短语未命中时剥离引号，避免文案出现嵌套引号（如 未找到包含“"fn main()"”）
        let display_pattern = if parsed.exact { pattern.trim_matches('"') } else { pattern };
        let mut msg = if parsed.terms.len() == 1 {
            format!("未找到包含“{}”的文件。", display_pattern)
        } else if mode_and {
            format!("未找到同时包含“{}”的文件。", parsed.terms.join("”和“"))
        } else {
            format!("未找到包含“{}”任一关键词的文件。", parsed.terms.join("”或“"))
        };
        if truncated {
            msg.push_str(&truncate_hint());
        }
        msg.push_str(&skip_note);
        return Ok(msg);
    }

    // 命中文件数超限时明确告知总数，避免模型误判为只有展示的这些文件
    let mut out = if hit_total > hits.len() as u32 {
        format!(
            "搜索“{}”命中 {} 个文件（仅展示前 {} 个，可加 include/exclude 缩小范围）：\n",
            pattern, hit_total, hits.len()
        )
    } else {
        format!("搜索“{}”命中 {} 个文件：\n", pattern, hits.len())
    };
    // 上限按"字符"统计（与 MAX_GREP_OUTPUT_CHARS 语义一致），避免中文内容提前截断
    let mut chars = out.chars().count();
    let mut output_truncated = false;
    for (rel, lines) in hits {
        if list_only {
            // 仅文件名：直接换行列出
            let item = format!("{rel}\n");
            let item_chars = item.chars().count();
            if chars + item_chars > MAX_GREP_OUTPUT_CHARS {
                output_truncated = true;
                break;
            }
            chars += item_chars;
            out.push_str(&item);
        } else {
            let mut block = format!("\n{rel}\n");
            for line in &lines {
                block.push_str(line);
                block.push('\n');
            }
            let block_chars = block.chars().count();
            if chars + block_chars > MAX_GREP_OUTPUT_CHARS {
                output_truncated = true;
                break;
            }
            chars += block_chars;
            out.push_str(&block);
        }
    }
    if output_truncated {
        out.push_str(&truncate_hint());
    } else if truncated {
        out.push_str(&truncate_hint());
    }
    out.push_str(&skip_note);
    // 提示注入防护：grep 命中的知识库文件内容进模型前包裹可疑指令（与 read 一致）
    Ok(crate::core::security::wrap_suspicious(&out))
}

/// 扫描字节/输出字符截断时的可执行优化建议（引导模型下一步动作）。
fn truncate_hint() -> String {
    "\n⚠️ 搜索已达到单次扫描/输出上限，结果存在截断。\n建议方案：\n1. 使用 include 参数限定文件后缀缩小扫描范围（如 include:[\"*.rs\"]）\n2. 使用更精准的关键词减少匹配范围\n3. 拆分搜索，分多次查询不同目录\n".to_string()
}

/// 构建 grep 工具：在知识库内搜索文件内容。
///
/// 参数与使用策略对齐 Claude Code / GitHub Codex 的 grep 习惯；新增参数全部带默认值，
/// 旧调用（仅 pattern/max_files）行为保持不变。

// ─────────────────────────── Git 状态工具（只读） ───────────────────────────

/// 执行 git 命令（spawn_blocking + 超时 + 错误归一），供 git_diff/git_commit/git_checkout 复用（SRP）。
async fn run_git_tool(dir: &str, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let dir_owned = dir.to_string();
    let args_owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new("git");
            // Windows 隐藏控制台窗口（与 commands/git.rs 的 git_cmd 一致）
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            cmd.arg("-C").arg(&dir_owned).arg("-c").arg("core.quotepath=false");
            cmd.args(&args_owned);
            cmd.output()
        }),
    )
    .await
    .map_err(|_| format!("Git 命令超时（{} 秒）", timeout_secs))?
    .map_err(|e| format!("git 执行任务失败: {}", e))?
    .map_err(|e| format!("git 执行失败（可能未安装 git）: {}", e))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("Git 命令失败: {}", err));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 查询 Git 工作区/暂存区差异（只读）。
///
/// `stat_only=true` 时以 `--numstat` 输出文件级统计，并返回结构化
/// `[{path, additions, deletions}]` 供前端增强卡片渲染。
pub async fn git_diff(
    dir: &str,
    staged: bool,
    stat_only: bool,
) -> Result<(String, Option<serde_json::Value>), String> {
    let mut args: Vec<&str> = Vec::new();
    if stat_only {
        args.push("diff");
        args.push("--numstat");
    } else {
        args.push("diff");
        args.push("--no-color");
    }
    if staged {
        args.push("--cached");
    }
    let text = run_git_tool(dir, &args, 10).await?;
    let mut structured: Option<serde_json::Value> = None;
    if stat_only {
        // numstat 格式：`adds\tdeletes\tpath`（二进制为 `-`）
        let files: Vec<serde_json::Value> = text
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let adds = parts.next().unwrap_or("");
                let dels = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("").trim();
                if path.is_empty() {
                    return None;
                }
                Some(serde_json::json!({
                    "path": path,
                    "additions": adds.parse::<u64>().unwrap_or(0),
                    "deletions": dels.parse::<u64>().unwrap_or(0),
                }))
            })
            .collect();
        if !files.is_empty() {
            structured = Some(serde_json::json!({ "files": files, "staged": staged }));
        }
    }
    let total_chars = text.chars().count();
    let limit = GIT_DIFF_MAX_CHARS;
    if total_chars > limit {
        let cut: String = text.chars().take(limit).collect();
        return Ok((format!("{}（差异过大已截断，共 {} 字符）", cut, total_chars), structured));
    }
    if text.trim().is_empty() {
        return Ok(("工作区无差异。".into(), structured));
    }
    Ok((text, structured))
}

/// 提交暂存区改动（写操作，需用户确认）：`git commit -m <message>`（使用仓库/全局 user 配置）。
pub async fn git_commit(cfg: &KbSearchConfig, message: &str) -> Result<String, String> {
    let dir = cfg.dir_path.as_str();
    let msg = message.trim();
    if msg.is_empty() {
        return Err("commit message 不能为空".into());
    }
    // P0-9：与 edit/write/delete 对齐的 .mdgo 防护——暂存区含 .mdgo 内部数据时拒绝提交，
    // 防止模型经 git_commit 把应用内部状态（配置/技能/索引）写进仓库历史。
    let staged = run_git_tool(
        dir,
        &["diff", "--cached", "--no-renames", "--name-only"],
        10,
    )
    .await?;
    for line in staged.lines() {
        let p = line.trim();
        if p.is_empty() {
            continue;
        }
        if is_mdgo_internal(p) {
            return Err(format!(
                "暂存区包含 .mdgo 内部数据（{}），不允许提交（.mdgo 为应用内部数据目录，配置/技能/索引不应进入 Git 历史）。请先移除 .mdgo 相关暂存再重试。",
                p
            ));
        }
        // 配置的文件/目录黑名单同样不能通过暂存区进入提交（含重命名的两段路径）。
        ensure_kb_path_allowed(cfg, p, KbPathKind::File, "提交").map_err(|e| {
            format!("暂存区包含被目录/文件黑名单隐藏的路径（{p}）：{e}。请先取消相关暂存再重试。")
        })?;
    }
    let text = run_git_tool(dir, &["commit", "-m", msg], 15).await?;
    // Mutation Verification（P0-1）：提交后确认 HEAD 存在且最近提交 subject 与本次一致。
    // 注意 `git log --format=%s` 只输出规范化后的 subject（首行）；msg 可能含多行/尾随
    // 空格，故取 msg 首行 trim 后比对，避免多行 message 误报"验证失败"。
    let head = run_git_tool(dir, &["log", "-1", "--format=%s"], 10)
        .await?
        .trim()
        .to_string();
    let msg_subject = msg.lines().next().unwrap_or("").trim();
    if head.is_empty() {
        return Err("提交验证失败：HEAD 无提交记录，commit 可能未生效，请勿声称已提交".into());
    }
    if head != msg_subject {
        return Err(format!(
            "提交验证失败：HEAD 最近提交 subject（{}）与本次提交（{}）不一致，commit 可能未生效，请勿声称已提交",
            head, msg_subject
        ));
    }
    Ok(format!(
        "{}\n[verified] 已确认 HEAD 提交: {}",
        text.trim(),
        head
    ))
}

/// 恢复工作区文件到 HEAD（写操作，需用户确认）：`git checkout -- <paths>`。
pub async fn git_checkout(cfg: &KbSearchConfig, paths: &[String]) -> Result<String, String> {
    let dir = cfg.dir_path.as_str();
    if paths.is_empty() {
        return Err("paths 不能为空，请指定要恢复的文件".into());
    }
    if paths.len() > 20 {
        return Err("paths 最多 20 个文件".into());
    }
    // P0-9：与 edit/write/delete 对齐的 .mdgo 防护——禁止恢复 .mdgo 内部数据
    // （应用内部状态不应被 git_checkout 覆盖/改动）。
    for p in paths {
        if is_mdgo_internal(p) {
            return Err(format!(
                "{} 为 .mdgo 内部数据（配置/技能/索引），不允许恢复（git_checkout）。请移除 .mdgo 路径后重试。",
                p
            ));
        }
        let is_dir = p.ends_with(['/', '\\'])
            || std::fs::metadata(std::path::Path::new(dir).join(p))
                .map(|m| m.is_dir())
                .unwrap_or(false);
        let kind = if is_dir { KbPathKind::Dir } else { KbPathKind::File };
        ensure_kb_path_allowed(cfg, p, kind, "恢复").map_err(|e| {
            format!("{p} 命中目录/文件黑名单或被禁止访问：{e}。不允许恢复该路径。")
        })?;
    }
    let mut args: Vec<&str> = vec!["checkout", "--"];
    for p in paths {
        args.push(p);
    }
    run_git_tool(dir, &args, 15).await?;
    Ok(format!("已恢复 {} 个文件到 HEAD", paths.len()))
}

// ─────────────────────────── 文件编辑/删除工具（限打开目录） ───────────────────────────

/// 判断相对路径是否指向 `.mdgo` 内部数据（配置/技能/索引，禁止编辑/删除）。
fn is_mdgo_internal(rel: &str) -> bool {
    let norm = rel.trim_start_matches(['/', '\\']);
    norm.eq_ignore_ascii_case(".mdgo")
        || norm.starts_with(".mdgo/")
        || norm.starts_with(".mdgo\\")
}

/// 校验已解析（canonical）路径不在 `.mdgo` 内部数据目录内。
///
/// 在 `safe_resolve` 之后按 canonical 结果的相对组件逐段判断（忽略大小写），
/// 可防 `..` 穿越（如 `a/../.mdgo/config.yaml`）绕过 `is_mdgo_internal` 的字符串前缀检查。
fn ensure_not_mdgo(full: &Path, base: &Path, op: &str) -> Result<(), String> {
    let rel = full
        .strip_prefix(base)
        .map_err(|_| "路径越界：仅允许访问限定目录内的文件".to_string())?;
    if rel
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".mdgo"))
    {
        return Err(format!(
            ".mdgo 为应用内部数据目录（配置/技能/索引），不允许{}",
            op
        ));
    }
    Ok(())
}

/// 原子写文件（委托 [`fs_support::atomic_write_file`]）。
///
/// 旧实现使用固定后缀 `.mdgo-tmp`，并发写同一文件会互相覆盖临时文件；Windows 失败时
/// 删除目标再 rename 还会留下“文件暂时不存在”的窗口。新实现使用唯一临时文件名 +
/// fsync + 原子 rename（详见 fs_support 模块文档）。
fn atomic_write_file(full: &Path, content: &[u8]) -> Result<(), String> {
    fs_support::atomic_write_file(full, content)
}

/// 文件发生写/删/移动后，主动失效该路径的所有派生缓存。
///
/// - read/read_document 结果缓存：按规范化绝对路径精确删除，避免“同 mtime 同大小”ABA；
/// - 目录文件列表快照：当场失效，不等 watcher 延迟去抖；
/// - md 结构工具解析缓存：按根 + 相对路径失效。
fn invalidate_caches_after_mutation(cfg: &KbSearchConfig, full: &Path, rel_path: &str) {
    cache::invalidate_key_for_file(&full.to_string_lossy());
    invalidate_file_list_cache(&cfg.dir_path);
    crate::core::docagent::invalidate_doc_cache(&cfg.dir_path, Some(rel_path));
}

/// 批量写（multi_edit/apply_patch）的事务收尾：文件列表缓存只失效一次，
/// 读取/文本/文档缓存按文件集合批量清一次，避免每文件重复拿闸门和全表扫描。
fn invalidate_caches_after_batch_mutation(cfg: &KbSearchConfig, entries: &[(PathBuf, String)]) {
    let canonical_paths: Vec<String> = entries
        .iter()
        .map(|(full, _)| full.to_string_lossy().to_string())
        .collect();
    cache::invalidate_keys_for_files(&canonical_paths);
    invalidate_file_list_cache(&cfg.dir_path);
    let rels: Vec<String> = entries.iter().map(|(_, rel)| rel.clone()).collect();
    crate::core::docagent::invalidate_doc_cache_many(&cfg.dir_path, &rels);
}

/// 外部文件变更（watcher 发现）时失效只读/解析缓存。文件列表缓存由调用方统一失效。
pub fn invalidate_read_caches_for_path(dir_path: &str, rel_path: &str) {
    let root = std::fs::canonicalize(dir_path).unwrap_or_else(|_| PathBuf::from(dir_path));
    let joined = root.join(rel_path);
    let full = std::fs::canonicalize(&joined).unwrap_or(joined);
    cache::invalidate_key_for_file(&full.to_string_lossy());
    crate::core::docagent::invalidate_doc_cache(dir_path, Some(rel_path));
}

/// Mutation Verification（P0-1）：确认写操作真的落盘。
///
/// 成本策略（不要退化成"只比长度"）：
/// - 恒定一次 `stat` 抓"半截写入"；
/// - 内容全等比较只在 `expected.len() <= 2MB` 时做：编辑类工具本来就有 1MB 上限
///   （`MAX_EDIT_FILE_BYTES`），字节比较是微秒级，比"长度相同但内容错位"的静默失败
///   划算得多；debug 构建无条件比对，便于测试捕获内容级回归。
fn verify_write_fast(full: &Path, expected: &str) -> Result<String, String> {
    /// 超过该体积只做长度校验（避免超大 write 每次多读一遍全量内容）。
    const CONTENT_VERIFY_MAX_BYTES: usize = 2 * 1024 * 1024;
    let expected_len = expected.len();
    let meta = std::fs::metadata(full).map_err(|e| format!("回读验证失败（读取文件信息）: {}", e))?;
    if meta.len() as usize != expected_len {
        return Err(format!(
            "回读验证失败：写入后文件大小 {} 字节 ≠ 预期 {} 字节，操作可能未完全生效，请勿声称成功",
            meta.len(),
            expected_len
        ));
    }
    let verify_content = cfg!(debug_assertions) || expected_len <= CONTENT_VERIFY_MAX_BYTES;
    if verify_content {
        let actual = std::fs::read(full).map_err(|e| format!("回读验证失败（读取内容）: {}", e))?;
        if actual.as_slice() != expected.as_bytes() {
            return Err(
                "回读验证失败：写入后的实际内容与预期不一致（长度相同），操作可能未完全生效，请勿声称成功"
                    .into(),
            );
        }
    }
    Ok("[verified] 已确认写入落盘".to_string())
}

/// Agent 写文件的"最近时刻 + 连续写次数"状态。
///
/// 时钟用**进程内单调时钟**（不是系统墙钟）：墙钟回拨（NTP 校时/手动改表）会让
/// `now - last` 归零，从而把"刚写过"判成永久为真，watcher 就一直不索引了。
static AGENT_WRITE_STATE: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));

/// 连续写的判定窗口：两次写间隔不超过该值算同一批（同一轮编辑）。
const AGENT_WRITE_BURST_WINDOW_MS: u64 = 10_000;

fn mono_epoch() -> std::time::Instant {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

/// 进程启动以来的单调毫秒数（watcher 计算静默窗口时用它，而不是 `SystemTime`）。
pub fn mono_ms() -> u64 {
    mono_epoch().elapsed().as_millis() as u64
}

/// 最近一次 Agent 写文件的单调毫秒时间戳（0 = 从未写过）。
pub fn last_agent_write_ms() -> u64 {
    AGENT_WRITE_STATE
        .lock()
        .map(|g| g.0)
        .unwrap_or_else(|e| e.into_inner().0)
}

/// 当前这批连续编辑包含几次写（1 = 单次编辑）。
pub fn agent_write_burst_count() -> u32 {
    AGENT_WRITE_STATE
        .lock()
        .map(|g| g.1)
        .unwrap_or_else(|e| e.into_inner().1)
}

fn mark_agent_write() {
    let now = mono_ms();
    let mut g = AGENT_WRITE_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 > 0 && now.saturating_sub(g.0) <= AGENT_WRITE_BURST_WINDOW_MS {
        g.1 = g.1.saturating_add(1);
    } else {
        g.1 = 1;
    }
    g.0 = now;
}

/// 通知前端知识库文件已被 Agent 写入：前端据此做**增量**文件树更新
/// （监听 `agent:file-written`，见 css_js/modules/js/ai/agent.js 与 main.html 的
/// `handleAgentFileWritten`）。
///
/// 覆盖 write / edit / multi_edit 三个写文件工具的成功路径。载荷：
/// - `rel_path`：知识库相对路径
/// - `created`：是否新建（false = 覆盖/编辑已有文件，前端无需改树，零成本）
/// - `size` / `mtime`：文件字节数与 unix 秒时间戳（前端增量补 _scanData 用）
///
/// 设计要点：**绝不触发全量扫描/重建**——10 万级知识库下每次写入全量刷新
/// （walkdir 全扫 + 大 IPC 载荷 + DOM 重建）不可接受；新建走增量插入，
/// 编辑/覆盖零成本。
fn notify_file_written(cfg: &KbSearchConfig, rel_path: &str, created: bool) {
    use tauri::Emitter;
    mark_agent_write();
    // 写入后单次 stat 获取元数据（廉价），供前端增量补 _scanData
    let full = safe_resolve(&cfg.dir_path, rel_path).ok();
    let meta = full.and_then(|p| std::fs::metadata(p).ok());
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = cfg.app_handle.emit(
        "agent:file-written",
        serde_json::json!({
            "rel_path": rel_path,
            "created": created,
            "size": size,
            "mtime": mtime,
        }),
    );
}

/// 解析可编辑文本文件的真实路径并完成静态校验（不读正文，供调用方先取文件锁）。
fn resolve_editable_path(
    cfg: &KbSearchConfig,
    rel_path: &str,
    action: &str,
) -> Result<PathBuf, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, action)?;
    let full = safe_resolve(&cfg.dir_path, rel_path)?;
    // canonical 后二次校验 `.mdgo`（防 `..` / 符号链接穿越绕过字符串前缀检查）
    let base = std::fs::canonicalize(&cfg.dir_path).map_err(|e| format!("无法访问目录: {}", e))?;
    ensure_not_mdgo(&full, &base, action)?;
    ensure_kb_resolved_path_allowed(cfg, &full, &base, KbPathKind::File, action)?;
    let meta = std::fs::metadata(&full).map_err(|e| format!("读取文件信息失败: {}", e))?;
    if meta.is_dir() {
        return Err(format!("{} 是目录，仅支持编辑文本文件", rel_path));
    }
    if meta.len() > MAX_EDIT_FILE_BYTES {
        return Err(format!(
            "{} 超过 1MB（{} 字节），请改用其他方式编辑",
            rel_path,
            meta.len()
        ));
    }
    Ok(full)
}

/// 在已经按 canonical 路径加锁后读取可编辑文本。
///
/// 固定使用加锁时的 canonical 路径，不再按原始相对路径重新解析符号链接；并在读取前
/// 复核最终组件未被替换为符号链接、canonical 结果未漂移，避免锁到的目标与实际读到的目标不一致。
/// 返回 `(content, v1:sha256)`。
fn read_editable_at(full: &Path, rel_path: &str) -> Result<(String, String), String> {
    let link_meta = std::fs::symlink_metadata(full)
        .map_err(|e| format!("读取文件信息失败: {}", e))?;
    if link_meta.file_type().is_symlink() {
        return Err(format!(
            "{} 在加锁后变成符号链接，路径已变化；请重新调用 read 后再编辑",
            rel_path
        ));
    }
    if link_meta.is_dir() {
        return Err(format!("{} 是目录，仅支持编辑文本文件", rel_path));
    }
    if link_meta.len() > MAX_EDIT_FILE_BYTES {
        return Err(format!(
            "{} 超过 1MB（{} 字节），请改用其他方式编辑",
            rel_path,
            link_meta.len()
        ));
    }
    match std::fs::canonicalize(full) {
        Ok(canonical) if canonical == full => {}
        _ => {
            return Err(format!(
                "{} 在加锁后解析目标发生变化；请重新调用 read 后再编辑",
                rel_path
            ));
        }
    }
    let data = std::fs::read(&full).map_err(|e| format!("读取文件失败: {}", e))?;
    if data.contains(&0) {
        return Err(format!("{} 是二进制文件，仅支持编辑文本文件", rel_path));
    }
    let version = cache::content_version(&data);
    let content = String::from_utf8(data)
        .map_err(|_| format!("{} 不是有效的 UTF-8 文本文件，拒绝编辑以避免损坏", rel_path))?;
    Ok((content, version))
}

async fn read_editable_at_owned(
    full: PathBuf,
    rel_path: String,
) -> Result<(String, String), String> {
    run_blocking_io("读取文件", move || {
        read_editable_at(&full, &rel_path)
    })
    .await
}

/// 单文件写入的回执（校验结果 + 新内容版本）。
struct WriteCommit {
    verified: String,
    version: String,
}

/// 写文件 + 校验 + 缓存失效 + 前端通知（所有单文件写类工具的统一收尾）。
fn commit_write_sync(
    cfg: &KbSearchConfig,
    full: &Path,
    rel_path: &str,
    content: &str,
) -> Result<WriteCommit, String> {
    atomic_write_file(full, content.as_bytes())?;
    let verified = verify_write_fast(full, content)?;
    let version = cache::content_version(content.as_bytes());
    invalidate_caches_after_mutation(cfg, full, rel_path);
    // 通知前端：覆盖/编辑已有文件 → created=false，前端零成本（仅定位高亮）
    notify_file_written(cfg, rel_path, false);
    Ok(WriteCommit { verified, version })
}

async fn commit_write(
    cfg: &KbSearchConfig,
    full: &Path,
    rel_path: &str,
    content: &str,
) -> Result<WriteCommit, String> {
    let cfg = cfg.clone();
    let full = full.to_path_buf();
    let rel_path = rel_path.to_string();
    let content = content.to_string();
    run_blocking_io("写入文件", move || {
        commit_write_sync(&cfg, &full, &rel_path, &content)
    })
    .await
}

/// 同步执行批量事务：stage → commit → 全量回读校验（失败回滚）→ 批量失效/通知。
///
/// 收尾阶段的验证失败必须回滚已替换的文件；否则模型会看到“写入失败”但磁盘已经多文件变更。
fn commit_write_batch_verified(
    cfg: &KbSearchConfig,
    writes: Vec<(PathBuf, Vec<u8>, Option<Vec<u8>>)>,
    changed: &[(PathBuf, String, String)],
) -> Result<(), String> {
    if writes.is_empty() {
        return Ok(());
    }
    let staged = fs_support::stage_write_batch(&writes)?;
    fs_support::commit_write_batch(staged)?;
    for (full, content, _) in changed {
        if let Err(e) = verify_write_fast(full, content) {
            let rollback: Vec<(PathBuf, Option<Vec<u8>>)> = writes
                .iter()
                .map(|(target, _, original)| (target.clone(), original.clone()))
                .collect();
            let rollback_errors = fs_support::rollback_targets(&rollback);
            let note = if rollback_errors.is_empty() {
                "已回滚本次已提交的文件".to_string()
            } else {
                format!(
                    "回滚已提交文件时出现错误：{}",
                    rollback_errors.join("；")
                )
            };
            return Err(format!(
                "{e}；{note}；操作已失败，请重新读取当前文件状态后再决定是否重试"
            ));
        }
    }
    let entries: Vec<(PathBuf, String)> = changed
        .iter()
        .map(|(full, _, rel)| (full.clone(), rel.clone()))
        .collect();
    invalidate_caches_after_batch_mutation(cfg, &entries);
    for (_, _, rel) in changed {
        notify_file_written(cfg, rel, false);
    }
    Ok(())
}

/// `edit` 的编辑方式（三选一，互斥）：
/// - `start_line`/`end_line`：按行范围整段替换（大文档首选；**不必复制原文**）；
/// - `old_string`：按原文定位替换，允许含有省略锚点（独占一行的 `…`）；
/// - `replace_all`：仅对 old_string 模式生效。
pub struct EditSpec<'a> {
    pub rel_path: &'a str,
    pub old_string: &'a str,
    pub new_string: &'a str,
    pub replace_all: bool,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    /// 可选条件写入令牌（`read` 输出的 `v1:<sha256>`）；不一致时拒绝写入。
    pub expected_version: Option<&'a str>,
}

impl<'a> EditSpec<'a> {
    #[allow(dead_code)] // 便捷构造器：工具层当前直接用结构体字面量
    pub fn by_string(rel_path: &'a str, old_string: &'a str, new_string: &'a str) -> Self {
        Self {
            rel_path,
            old_string,
            new_string,
            replace_all: false,
            start_line: None,
            end_line: None,
            expected_version: None,
        }
    }
}

/// 编辑知识库（当前打开目录）内文本文件（唯一匹配替换，向后兼容入口）。
///
/// 安全边界：路径经 `safe_resolve` 限制在打开目录内，且拒绝 `.mdgo` 内部数据。
#[allow(dead_code)] // 兼容入口：工具层已改用 edit_file_with(EditSpec)
pub async fn edit_file(
    cfg: &KbSearchConfig,
    rel_path: &str,
    old_string: &str,
    new_string: &str,
) -> Result<String, String> {
    edit_file_with(cfg, EditSpec::by_string(rel_path, old_string, new_string)).await
}

/// 按 [`EditSpec`] 编辑文件。
///
/// 匹配顺序：精确 → 归一化（忽略 CRLF/行尾空白）→ 省略锚点分段匹配；
/// 写回保持文件原有换行风格，避免 CRLF 文档被逐次改成混合行尾。
pub async fn edit_file_with(cfg: &KbSearchConfig, spec: EditSpec<'_>) -> Result<String, String> {
    let rel_path = spec.rel_path;
    // 先拿规范化路径的写锁，再读正文；同一文件的所有写工具共用这把锁。
    let resolved = resolve_editable_path(cfg, rel_path, "编辑")?;
    let _guard = fs_support::lock_paths(std::slice::from_ref(&resolved)).await;
    let (content, current_version) =
        read_editable_at_owned(resolved.clone(), rel_path.to_string()).await?;
    cache::check_expected_version(&current_version, spec.expected_version, rel_path)?;

    let (new_content, _changed, mode) = if let Some(start) = spec.start_line {
        if !spec.old_string.is_empty() {
            return Err("start_line 行范围替换与 old_string 互斥，请二选一".into());
        }
        let end = spec.end_line.unwrap_or(start);
        let (c, n) = text_ops::replace_line_range(&content, start, end, spec.new_string)
            .map_err(|e| format!("{rel_path}: {e}"))?;
        (c, n, format!("行范围 {start}-{end}"))
    } else {
        if spec.old_string.is_empty() {
            return Err(
                "old_string 为空：请提供 old_string，或改用 start_line/end_line 行范围替换".into(),
            );
        }
        let (c, n) = text_ops::replace_with_anchors(
            &content,
            spec.old_string,
            spec.new_string,
            spec.replace_all,
        )
        .map_err(|e| format!("{rel_path}: {e}"))?;
        let mode = if spec.replace_all {
            format!("替换全部 {n} 处")
        } else {
            "替换 1 处".to_string()
        };
        (c, n, mode)
    };

    if new_content == content {
        return Ok(format!("{rel_path}: 内容未变化（{mode}），未写入"));
    }
    let receipt = commit_write(cfg, &resolved, rel_path, &new_content).await?;
    Ok(format!(
        "已更新 {rel_path}：{mode}（原 {} 字符 → 新 {} 字符）；{}；新版本 {}",
        content.chars().count(),
        new_content.chars().count(),
        receipt.verified,
        receipt.version
    ))
}


/// 单条批量编辑项。**同一文件可有多条，按数组顺序依次应用到"演化中的内容"上**。
#[derive(Debug, Clone)]
pub struct MultiEditItem {
    pub rel_path: String,
    pub old_string: String,
    pub new_string: String,
    pub replace_all: bool,
}

/// 批量编辑多个文件（旧入口：每项精确唯一替换）。
#[allow(dead_code)] // 兼容入口：工具层已改用 multi_edit_batch(MultiEditItem)
pub async fn multi_edit_files(
    cfg: &KbSearchConfig,
    edits: &[(String, String, String)],
) -> Result<String, String> {
    let items: Vec<MultiEditItem> = edits
        .iter()
        .map(|(rel, old, new)| MultiEditItem {
            rel_path: rel.clone(),
            old_string: old.clone(),
            new_string: new.clone(),
            replace_all: false,
        })
        .collect();
    multi_edit_batch(cfg, &items).await
}

/// 批量编辑：**按文件分组，同一文件的多个编辑顺序应用**（修复旧的丢更新缺陷）。
///
/// 旧实现每个 edit 都基于**原始内容**构造新内容：同一文件出现两次时后一次覆盖前一次，
/// 且回读校验必然失配（文件已被写坏）。现在：
/// 1. 全量校验 + 在内存中顺序应用（任一失败即整体拒绝，不写任何文件）；
/// 2. 每个文件只写一次、只校验一次、只通知一次；
/// 3. 同一文件的第 N 条编辑能看到前 N-1 条的结果（"演化中的内容"语义）。
pub async fn multi_edit_batch(
    cfg: &KbSearchConfig,
    items: &[MultiEditItem],
) -> Result<String, String> {
    if items.is_empty() {
        return Err("edits 不能为空".into());
    }
    if items.len() > MAX_MULTI_EDITS {
        return Err(format!("edits 最多 {} 个", MAX_MULTI_EDITS));
    }
    // 按**规范化绝对路径**分组（保持首次出现顺序）：同一文件的 `a.md` / `./a.md` 等别名
    // 必须合并，否则会以不同组各写一次，前序编辑的结果被覆盖。
    let mut order: Vec<PathBuf> = Vec::new();
    let mut groups: HashMap<PathBuf, Vec<(usize, &MultiEditItem)>> = HashMap::new();
    let mut display: HashMap<PathBuf, String> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        if item.rel_path.trim().is_empty() {
            return Err(format!("第 {} 条 rel_path 为空", i + 1));
        }
        let rel = item.rel_path.trim();
        let full = resolve_editable_path(cfg, rel, "编辑")?;
        if !groups.contains_key(&full) {
            order.push(full.clone());
            display.insert(full.clone(), rel.to_string());
        }
        groups.entry(full).or_default().push((i, item));
    }

    // 一次取齐全部目标文件的锁（内部按路径排序），批量写入期间其它写工具无法插队。
    let _guards = fs_support::lock_paths(&order).await;

    // ── 阶段 1：逐文件读取 + 顺序应用（不写盘）──
    // 同时保留"读盘时的原始内容"，阶段 2 用它判断该文件是否真的变了：
    // 未变化的文件不该被重写（会白触发索引/前端通知），也不该计入"已更新"。
    let mut outputs: Vec<(PathBuf, String, String, usize, String)> = Vec::with_capacity(order.len());
    for full_key in &order {
        let rel = &display[full_key];
        let (mut content, _version) =
            read_editable_at_owned(full_key.clone(), rel.clone()).await?;
        let full = full_key.clone();
        let original = content.clone();
        let mut applied = 0usize;
        for (idx, item) in groups.get(full_key).into_iter().flatten() {
            if item.old_string.is_empty() {
                return Err(format!("第 {} 条（{}）old_string 不能为空", idx + 1, rel));
            }
            let (next, n) = text_ops::replace_with_anchors(
                &content,
                &item.old_string,
                &item.new_string,
                item.replace_all,
            )
            .map_err(|e| format!("第 {} 条（{}）: {}", idx + 1, rel, e))?;
            content = next;
            applied += n;
        }
        outputs.push((full, content, rel.clone(), applied, original));
    }

    // ── 阶段 2：批量事务（先全部落临时文件，再替换；失败回滚）──
    let mut changed_files = 0usize;
    let mut total_applied = 0usize;
    let mut unchanged: Vec<String> = Vec::new();
    let mut changed: Vec<(PathBuf, String, String)> = Vec::new();
    let mut writes: Vec<(PathBuf, Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    for (full, content, rel, applied, original) in &outputs {
        if content == original {
            unchanged.push(rel.clone());
            continue;
        }
        writes.push((
            full.clone(),
            content.as_bytes().to_vec(),
            Some(original.as_bytes().to_vec()),
        ));
        changed.push((full.clone(), content.clone(), rel.clone()));
        changed_files += 1;
        total_applied += *applied;
    }
    if !writes.is_empty() {
        let cfg_owned = cfg.clone();
        run_blocking_io("批量写入", move || {
            commit_write_batch_verified(&cfg_owned, writes, &changed)
        })
        .await?;
    }
    let mut out = format!(
        "已批量更新 {changed_files} 个文件 / {total_applied} 处替换（同文件多编辑按顺序应用）[verified]"
    );
    if !unchanged.is_empty() {
        out.push_str(&format!("；内容未变化而未写入：{}", unchanged.join("、")));
    }
    Ok(out)
}


// ───────────── Markdown 结构工具（大文档：按标题/行区间读写，避免整篇翻页） ─────────────

/// 读取并解析单文件为「章节化文档」（带 mtime 缓存，复用 DocAgent 的解析器）。
fn doc_of(
    cfg: &KbSearchConfig,
    rel_path: &str,
) -> Result<std::sync::Arc<crate::core::docagent::DocFile>, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, "读取")?;
    let full = safe_resolve(&cfg.dir_path, rel_path)?;
    let base = std::fs::canonicalize(&cfg.dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    ensure_not_mdgo(&full, &base, "读取")?;
    ensure_kb_resolved_path_allowed(cfg, &full, &base, KbPathKind::File, "读取")?;
    crate::core::docagent::read_doc(&cfg.dir_path, rel_path)
}

/// 已在锁内固定 canonical 路径的文档解析：不再按原始相对路径跟踪符号链接。
fn doc_of_resolved(
    cfg: &KbSearchConfig,
    full: &Path,
    rel_path: &str,
) -> Result<std::sync::Arc<crate::core::docagent::DocFile>, String> {
    crate::core::docagent::read_doc_at(&cfg.dir_path, rel_path, full)
}

async fn doc_of_async(
    cfg: &KbSearchConfig,
    rel_path: &str,
) -> Result<std::sync::Arc<crate::core::docagent::DocFile>, String> {
    let cfg = cfg.clone();
    let rel_path = rel_path.to_string();
    run_blocking_io("解析文档", move || doc_of(&cfg, &rel_path)).await
}

async fn doc_of_resolved_async(
    cfg: &KbSearchConfig,
    full: &Path,
    rel_path: &str,
) -> Result<std::sync::Arc<crate::core::docagent::DocFile>, String> {
    let cfg = cfg.clone();
    let full = full.to_path_buf();
    let rel_path = rel_path.to_string();
    run_blocking_io("解析文档", move || {
        doc_of_resolved(&cfg, &full, &rel_path)
    })
    .await
}

/// 取某行的标题层级（`## x` → 2）；非标题返回 0。
fn heading_level_at(text: &str, line_no: usize) -> usize {
    atx_heading_level(text.lines().nth(line_no.saturating_sub(1)).unwrap_or(""))
}

/// 按标题文本定位章节（精确 → 大小写不敏感精确 → 唯一包含；歧义时报候选）。
fn find_doc_section<'a>(
    doc: &'a crate::core::docagent::DocFile,
    heading: &str,
) -> Result<&'a crate::core::docagent::DocSection, String> {
    let want = heading.trim().trim_start_matches('#').trim();
    if want.is_empty() {
        return Err("heading 不能为空：请提供章节标题（可先用 md_outline 查看）".into());
    }
    let needle = want.to_lowercase();
    let exact: Vec<&crate::core::docagent::DocSection> = doc
        .sections
        .iter()
        .filter(|s| s.heading.trim().to_lowercase() == needle)
        .collect();
    match exact.len() {
        1 => return Ok(exact[0]),
        n if n > 1 => {
            return Err(format!(
                "标题「{want}」匹配到 {n} 个章节（重名标题），请改用行号（start_line/end_line）"
            ))
        }
        _ => {}
    }
    let fuzzy: Vec<&crate::core::docagent::DocSection> = doc
        .sections
        .iter()
        .filter(|s| s.heading.trim().to_lowercase().contains(&needle))
        .collect();
    match fuzzy.len() {
        1 => Ok(fuzzy[0]),
        0 => Err(format!(
            "未找到标题包含「{want}」的章节，请先调用 md_outline 查看全部标题"
        )),
        n => Err(format!(
            "标题「{want}」模糊匹配到 {n} 个章节：{}；请写更完整的标题",
            fuzzy
                .iter()
                .take(6)
                .map(|s| format!("{}（行 {}）", s.heading, s.line_start))
                .collect::<Vec<_>>()
                .join("、")
        )),
    }
}

/// 大文档只列前若干个标题，避免大纲本身撑爆上下文。
const MD_OUTLINE_MAX_ITEMS: usize = 400;

/// 结构写工具（replace_section / insert_after_heading）的扩展名护栏。
///
/// 章节工具按「行号」写回，只有**文本类 Markdown** 才能安全原地改写；
/// PDF/Office/EPUB 的正文是转换产物，写回会破坏原文件，必须拒绝。
fn ensure_markdown_like(rel_path: &str) -> Result<(), String> {
    let ext = std::path::Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "md" | "markdown" | "mdx" | "txt") {
        Ok(())
    } else {
        Err(format!(
            "{} 不是 Markdown 文本（扩展名 .{}），replace_section/insert_after_heading 仅支持 .md/.markdown/.mdx/.txt",
            rel_path,
            if ext.is_empty() { "?" } else { &ext }
        ))
    }
}

/// 防并发漂移：确认 `line` 行仍然是 `heading` 标题，否则拒绝按旧行号写入。
///
/// 比较前统一去掉首部 BOM / 零宽字符与 `#` 标记：`parse_doc` 会剥离 BOM，而落盘内容
/// 不会——不剥的话，带 BOM 的文档第 1 行标题永远"对不上"，报错还会误导用户
/// （"文件可能被其它操作修改过"）。
fn normalize_heading_text(s: &str) -> String {
    s.trim_start_matches(|c: char| {
        c == '\u{feff}' || c == '\u{200b}' || c == '\u{200c}' || c == '\u{200d}' || c.is_whitespace()
    })
    .trim_start_matches('#')
    .trim()
    .to_lowercase()
}

fn ensure_heading_at(content: &str, line: usize, heading: &str) -> Result<(), String> {
    let actual = normalize_heading_text(content.lines().nth(line.saturating_sub(1)).unwrap_or(""));
    if actual == normalize_heading_text(heading) {
        Ok(())
    } else {
        Err(format!(
            "章节位置已变化：第 {line} 行现在是「{actual}」而不是「{heading}」（文件可能被其它操作修改过），请重新调用 md_outline 后再试"
        ))
    }
}

/// 该行是否为 ATX 标题（`#`~`######` 后跟空格）；返回层级（非标题返回 0）。
fn atx_heading_level(line: &str) -> usize {
    let t = line.trim_start();
    let level = t.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return 0;
    }
    if t.chars().nth(level) == Some(' ') { level } else { 0 }
}

/// 在**磁盘当前内容**上重算章节范围，返回 `(标题行, 末个非空行)`。
///
/// 为什么不直接用 `DocSection.line_end`：它来自带 mtime 缓存的解析结果，而
/// `parse_doc` 的 `line_end` 还包含"下一节之前的空行"。一旦缓存命中旧解析
/// （同毫秒内两次写入等），按旧末行替换会改错范围；同时把尾部空行纳入替换范围
/// 也会在删除章节时吃掉与下一节之间的分隔空行。
fn section_range_in(content: &str, start: usize, total_lines: usize) -> (usize, usize) {
    let mut raw_end = total_lines;
    for (idx, line) in content.lines().enumerate() {
        let lnum = idx + 1;
        if lnum <= start {
            continue;
        }
        if atx_heading_level(line) > 0 {
            raw_end = lnum - 1;
            break;
        }
    }
    let mut last_non_empty = start;
    for (idx, line) in content.lines().enumerate() {
        let lnum = idx + 1;
        if lnum < start || lnum > raw_end {
            continue;
        }
        if !line.trim().is_empty() {
            last_non_empty = lnum;
        }
    }
    (start, last_non_empty.max(start))
}

/// `md_outline`：返回 Markdown 标题树（层级/标题/行区间/字符数）。
///
/// 用途：大文档的"全文地图"。模型先用它定位章节，再用 `read_section` /
/// `replace_section` 精确读写，避免按 8k 字符一页页盲翻。
pub async fn md_outline(cfg: &KbSearchConfig, rel_path: &str) -> Result<String, String> {
    let doc = doc_of_async(cfg, rel_path).await?;
    let mut out = format!(
        "{}：共 {} 行 / {} 字符，{} 个章节\n",
        doc.rel_path,
        doc.total_lines,
        doc.total_chars,
        doc.sections.len()
    );
    if doc.sections.is_empty() {
        out.push_str("（无标题：整篇视为一个章节）\n");
        return Ok(out);
    }
    for (i, s) in doc.sections.iter().enumerate() {
        if i >= MD_OUTLINE_MAX_ITEMS {
            out.push_str(&format!(
                "…（其余 {} 个章节已省略；请用 grep 或行范围读取）\n",
                doc.sections.len() - MD_OUTLINE_MAX_ITEMS
            ));
            break;
        }
        let level = heading_level_at(&doc.full_text, s.line_start).max(1);
        let chars = doc
            .full_text
            .lines()
            .skip(s.line_start.saturating_sub(1))
            .take(s.line_end.saturating_sub(s.line_start) + 1)
            .map(|l| l.chars().count() + 1)
            .sum::<usize>();
        out.push_str(&format!(
            "{}{}  [行 {}-{} / {} 字符]\n",
            "#".repeat(level),
            s.heading,
            s.line_start,
            s.line_end,
            chars
        ));
    }
    // 结构工具同样要把命中的文档登记为引用来源，否则「用 md_outline/read_section 读过
    // 再作答」的回答既没有来源展示，还会被 grounding 守卫判成"未读取任何本地文件"。
    push_kb_source(cfg, rel_path, &doc.full_text).await;
    Ok(out)
}

/// `read_section`：按标题读取章节（带行号），用于替代"从头翻页"。
pub async fn read_section(
    cfg: &KbSearchConfig,
    rel_path: &str,
    heading: &str,
    max_chars: usize,
) -> Result<String, String> {
    let doc = doc_of_async(cfg, rel_path).await?;
    let sec = find_doc_section(&doc, heading)?;
    let budget = max_chars.min(MAX_FILE_READ_CHARS).max(512);
    let mut out = format!(
        "{} › {}（行 {}-{}）\n",
        rel_path, sec.heading, sec.line_start, sec.line_end
    );
    out.push_str(&text_ops::render_numbered_lines(
        &doc.full_text,
        sec.line_start,
        sec.line_end,
        budget,
    ));
    push_kb_source(cfg, rel_path, &sec.text).await;
    Ok(out)
}

/// `replace_section`：用 `content` 整体替换指定章节（**含标题行**）。
///
/// `content` 为空 = 删除该章节。相比 old_string 替换：不需要复制旧正文，
/// 长度与 token 只取决于新内容（大段改写从"读整节 + 复述整节"变成"读大纲 + 写新节"）。
pub async fn replace_section(
    cfg: &KbSearchConfig,
    rel_path: &str,
    heading: &str,
    content: &str,
) -> Result<String, String> {
    ensure_markdown_like(rel_path)?;
    let resolved = resolve_editable_path(cfg, rel_path, "编辑")?;
    let _guard = fs_support::lock_paths(std::slice::from_ref(&resolved)).await;
    let doc = doc_of_resolved_async(cfg, &resolved, rel_path).await?;
    let sec = find_doc_section(&doc, heading)?;
    let start_line = sec.line_start;
    let heading_text = sec.heading.clone();
    let (current, _version) =
        read_editable_at_owned(resolved.clone(), rel_path.to_string()).await?;
    // 防并发漂移：定位用的行号来自（带缓存的）解析结果，落盘前确认该行仍是目标标题
    ensure_heading_at(&current, start_line, &heading_text)?;
    // 以**磁盘当前内容**为基准重算章节末尾（DOC 缓存可能落后于一次并发写入，
    // 且缓存里的 line_end 含尾部空行，直接用它替换会吃掉节间分隔空行）
    let total_lines = current.lines().count().max(1);
    let (start, end) = section_range_in(&current, start_line, total_lines);
    let (next, _) = text_ops::replace_line_range(&current, start, end, content)
        .map_err(|e| format!("{rel_path}: {e}"))?;
    if next == current {
        return Ok(format!("{rel_path}: 章节「{heading}」内容未变化，未写入"));
    }
    let receipt = commit_write(cfg, &resolved, rel_path, &next).await?;
    Ok(format!(
        "已替换章节「{}」（行 {}-{}）：{} 字符 → {} 字符；{}；新版本 {}",
        heading_text,
        start,
        end,
        current.chars().count(),
        next.chars().count(),
        receipt.verified,
        receipt.version
    ))
}

/// `insert_after_heading`：在指定标题行之后插入内容（作为该章节开头）。
pub async fn insert_after_heading(
    cfg: &KbSearchConfig,
    rel_path: &str,
    heading: &str,
    content: &str,
) -> Result<String, String> {
    ensure_markdown_like(rel_path)?;
    let resolved = resolve_editable_path(cfg, rel_path, "编辑")?;
    let _guard = fs_support::lock_paths(std::slice::from_ref(&resolved)).await;
    let doc = doc_of_resolved_async(cfg, &resolved, rel_path).await?;
    let sec = find_doc_section(&doc, heading)?;
    let (current, _version) =
        read_editable_at_owned(resolved.clone(), rel_path.to_string()).await?;
    ensure_heading_at(&current, sec.line_start, &sec.heading)?;
    let (next, n) = text_ops::insert_after_line(&current, sec.line_start, content)
        .map_err(|e| format!("{rel_path}: {e}"))?;
    let receipt = commit_write(cfg, &resolved, rel_path, &next).await?;
    Ok(format!(
        "已在「{}」（行 {}）之后插入 {n} 段内容；{}；新版本 {}",
        sec.heading, sec.line_start, receipt.verified, receipt.version
    ))
}

/// `read_relevant`：按问题**有预算地**读取文档相关章节（复用 DocAgent 的选段策略）。
pub async fn read_relevant(
    cfg: &KbSearchConfig,
    rel_path: &str,
    query: &str,
    budget_tokens: usize,
) -> Result<String, String> {
    let doc = doc_of_async(cfg, rel_path).await?;
    let budget = budget_tokens.clamp(512, 32_000);
    let ctx = crate::core::docagent::build_context(&doc, query, budget);
    let mut out = format!(
        "{}：按问题选段（预算 {budget} tokens，{}）\n\n",
        rel_path,
        if ctx.full { "已全文注入" } else { "超预算，仅注入相关章节" }
    );
    out.push_str(&ctx.prompt_block);
    if !ctx.omitted.is_empty() {
        out.push_str(&format!(
            "\n\n[未注入的章节：{}]",
            ctx.omitted.iter().take(12).cloned().collect::<Vec<_>>().join("、")
        ));
    }
    push_kb_source(cfg, rel_path, &ctx.prompt_block).await;
    Ok(out)
}

/// `apply_patch`：应用标准 unified diff（多文件、多 hunk）。
///
/// 相比逐个 `edit`：一次调用改多处，上下文只需 3 行；`apply_hunks` 内含
/// 归一化定位（CRLF/行尾空白容忍），失败会返回期望位置附近的实际内容。
pub async fn apply_patch(cfg: &KbSearchConfig, patch: &str) -> Result<String, String> {
    if patch.len() > 200_000 {
        return Err("补丁超过 200KB，请拆分为多次 apply_patch".into());
    }
    let files = text_ops::parse_unified_patch(patch)?;
    // 先解析全部目标路径并一次取齐锁（补丁可能同时改多个文件，必须防止交叉并发写）。
    let mut resolved: Vec<PathBuf> = Vec::with_capacity(files.len());
    for fp in &files {
        resolved.push(resolve_editable_path(cfg, &fp.path, "编辑")?);
    }
    let _guards = fs_support::lock_paths(&resolved).await;

    // 阶段 1：全部在内存中应用（同一文件重复出现时按顺序叠加；任一失败即整体拒绝）
    // value = (canonical_full, original, current, display_rel, hunk_count)
    let mut order: Vec<PathBuf> = Vec::new();
    let mut states: HashMap<PathBuf, (PathBuf, String, String, String, usize)> = HashMap::new();
    for (fp, key) in files.iter().zip(resolved.iter()) {
        if !states.contains_key(key) {
            let (original, _version) =
                read_editable_at_owned(key.clone(), fp.path.clone()).await?;
            order.push(key.clone());
            states.insert(
                key.clone(),
                (key.clone(), original.clone(), original, fp.path.clone(), 0),
            );
        }
        let state = states.get_mut(key).expect("刚刚插入");
        let next = text_ops::apply_hunks(&state.2, &fp.hunks)
            .map_err(|e| format!("{}: {e}", fp.path))?;
        state.2 = next;
        state.4 += fp.hunks.len();
    }

    // 阶段 2：批量事务写（先全部落临时文件，再替换；失败回滚）
    let mut changed = 0usize;
    let mut hunks = 0usize;
    let mut writes: Vec<(PathBuf, Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut metadata: Vec<(PathBuf, String, String)> = Vec::new();
    for key in &order {
        let (full, original, current, rel, n) = states.get(key).expect("order 与 states 同步");
        if current == original {
            continue;
        }
        writes.push((
            full.clone(),
            current.as_bytes().to_vec(),
            Some(original.as_bytes().to_vec()),
        ));
        metadata.push((full.clone(), current.clone(), rel.clone()));
        changed += 1;
        hunks += n;
    }
    if !writes.is_empty() {
        let cfg_owned = cfg.clone();
        run_blocking_io("应用补丁", move || {
            commit_write_batch_verified(&cfg_owned, writes, &metadata)
        })
        .await?;
    }
    Ok(format!(
        "已应用补丁：{changed} 个文件 / {hunks} 个 hunk [verified]"
    ))
}

/// 解析“即将创建/覆盖”的目标文件路径，并安全创建缺失的父目录。
///
/// 旧 `write` 先 `create_dir_all(base.join(parent))` 再 canonicalize 校验：如果父路径中
/// 有指向知识库外的符号链接，目录可能已在根外创建（校验随后报错，但副作用已发生）。
/// 这里逐组件检查（拒绝符号链接/非目录），只创建真实目录；目标本身是目录/符号链接也拒绝。
fn resolve_dest_for_create(
    dir_path: &str,
    rel_path: &str,
    action: &str,
) -> Result<PathBuf, String> {
    lexical_path_guard(rel_path, action)?;
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    let rel = Path::new(rel_path);
    let file_name = rel
        .file_name()
        .ok_or_else(|| "非法文件路径（缺少文件名）".to_string())?;
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let mut current = base.clone();
    for comp in parent.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                let next = current.join(part);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(format!(
                            "路径越界：路径组件 {part:?} 是符号链接，不允许访问"
                        ));
                    }
                    Ok(meta) if meta.is_dir() => current = next,
                    Ok(_) => {
                        return Err(format!(
                            "路径组件 {part:?} 不是目录，无法创建 {}",
                            rel_path
                        ));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        match std::fs::create_dir(&next) {
                            Ok(()) => {}
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                                // 并发创建：确认它确实是目录，避免与文件/链接竞争。
                                let meta = std::fs::symlink_metadata(&next)
                                    .map_err(|e| format!("创建目录失败: {e}"))?;
                                if meta.file_type().is_symlink() || !meta.is_dir() {
                                    return Err(format!(
                                        "路径组件 {part:?} 不是目录，无法创建 {}",
                                        rel_path
                                    ));
                                }
                            }
                            Err(err) => return Err(format!("创建目录失败: {err}")),
                        }
                        current = next;
                    }
                    Err(e) => return Err(format!("访问路径失败: {e}")),
                }
            }
            _ => return Err("路径越界：仅允许访问限定目录内的文件".into()),
        }
    }
    let full = current.join(file_name);
    ensure_not_mdgo(&full, &base, action)?;
    match std::fs::symlink_metadata(&full) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{rel_path} 是符号链接，拒绝按文件{}", action));
        }
        Ok(meta) if meta.is_dir() => {
            return Err(format!("{rel_path} 是目录，不能按文件{}", action));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(format!("{rel_path} 不是普通文件，拒绝{}", action));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("读取目标信息失败: {e}")),
    }
    Ok(full)
}

/// 解析并创建目录（逐组件拒绝符号链接/文件，父目录不存在则创建）。
fn resolve_dir_for_create(
    dir_path: &str,
    rel_path: &str,
    action: &str,
) -> Result<(PathBuf, PathBuf, bool), String> {
    lexical_path_guard(rel_path, action)?;
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    let mut current = base.clone();
    let mut created = false;
    for comp in Path::new(rel_path).components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                let next = current.join(part);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(format!(
                            "路径越界：路径组件 {part:?} 是符号链接，不允许访问"
                        ));
                    }
                    Ok(meta) if meta.is_dir() => current = next,
                    Ok(_) => return Err(format!("{rel_path} 不是目录（组件 {part:?} 是文件）")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        match std::fs::create_dir(&next) {
                            Ok(()) => {
                                created = true;
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                                let meta = std::fs::symlink_metadata(&next)
                                    .map_err(|e| format!("访问目录失败: {e}"))?;
                                if meta.file_type().is_symlink() || !meta.is_dir() {
                                    return Err(format!("{rel_path} 不是目录"));
                                }
                            }
                            Err(err) => return Err(format!("创建目录失败: {err}")),
                        }
                        current = next;
                    }
                    Err(e) => return Err(format!("访问目录失败: {e}")),
                }
            }
            _ => return Err("路径越界：仅允许访问知识库目录内的目录".into()),
        }
    }
    ensure_not_mdgo(&current, &base, action)?;
    Ok((base, current, created))
}

/// 解析已存在的普通文件（逐组件拒绝符号链接，避免移动/删除时误操作链接目标）。
fn resolve_existing_file_no_symlink(
    dir_path: &str,
    rel_path: &str,
    action: &str,
) -> Result<(PathBuf, std::fs::Metadata), String> {
    lexical_path_guard(rel_path, action)?;
    let base = std::fs::canonicalize(dir_path)
        .map_err(|e| format!("无法访问知识库目录: {e}"))?;
    let rel = Path::new(rel_path);
    let components: Vec<&std::ffi::OsStr> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let Some((last, parents)) = components.split_last() else {
        return Err("文件路径为空".into());
    };
    let mut current = base.clone();
    for part in parents {
        let next = current.join(part);
        let meta = std::fs::symlink_metadata(&next).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("文件不存在: {rel_path}")
            } else {
                format!("访问路径失败: {e}")
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(format!("路径越界：路径组件 {part:?} 是符号链接，不允许{action}"));
        }
        if !meta.is_dir() {
            return Err(format!("{rel_path} 的路径组件 {part:?} 不是目录"));
        }
        current = next;
    }
    let full = current.join(last);
    let meta = std::fs::symlink_metadata(&full).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("文件不存在: {rel_path}")
        } else {
            format!("读取文件信息失败: {e}")
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(format!("{rel_path} 是符号链接，不支持{action}"));
    }
    if meta.is_dir() {
        return Err(format!("{rel_path} 是目录，不支持按文件{action}"));
    }
    if !meta.is_file() {
        return Err(format!("{rel_path} 不是普通文件，不支持{action}"));
    }
    ensure_not_mdgo(&full, &base, action)?;
    Ok((full, meta))
}

/// 创建新文件或整体覆盖知识库（当前打开目录）内文本文件（对齐主流 Agent 的 write 能力）。
///
/// 安全边界：逐组件拒绝符号链接/越界路径，缺失父目录安全创建，拒绝 `.mdgo` 内部数据；
/// 写入为原子写（唯一临时文件 + fsync + rename）。可选的 `expected_version` 与 `read`
/// 返回的版本令牌对比，不一致直接拒绝（并发覆盖保护）。
///
/// 格式自动处理：目标扩展名为 `.canvas` 时，内容先经 [`super::canvas::validate_canvas_json`]
/// 校验管线（parse → schema/ID/edge/file 校验 → sanitize → 坐标/尺寸合法性校验 → 原样序列化），
/// 校验失败则拒绝写入——**布局由模型负责，本函数只做机器可验证的格式正确性校验，不重排坐标**。
pub async fn write_file(
    cfg: &KbSearchConfig,
    rel_path: &str,
    content: &str,
    expected_version: Option<&str>,
) -> Result<String, String> {
    // 黑名单/隐藏规则与 .mdgo 硬边界优先于任何文件系统副作用。
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, "写入")?;
    // P0-10：1MB 上限按**字节**计（UTF-8 中文 1 字 ≈ 3 字节；按字符数会低估实际体积，
    // 允许写入远超磁盘/内存预期的内容）
    if content.len() > MAX_EDIT_FILE_BYTES as usize {
        return Err(format!(
            "{} 内容超过 1MB（{} 字节），write 单次写入上限为 1MB",
            rel_path,
            content.len()
        ));
    }
    // Canvas 格式自动处理：.canvas 内容先经确定性校验/规整，再落盘
    let effective = if rel_path.ends_with(".canvas") {
        canvas::validate_canvas_json(content, &cfg.dir_path)?
    } else {
        content.to_string()
    };
    // 条件写入的早检发生在任何目录创建之前：目标不存在/令牌格式错时不留下空目录副作用。
    if let Some(expected) = expected_version {
        let _ = cache::normalize_version_token(expected)?;
        match resolve_existing_file_no_symlink(&cfg.dir_path, rel_path, "写入") {
            Ok(_) => {}
            Err(e) if e.starts_with("文件不存在") => {
                return Err(format!(
                    "版本冲突：{rel_path} 不存在，无法满足 expected_version。\
                     如需新建文件请不要传 expected_version"
                ));
            }
            Err(e) => return Err(e),
        }
    }
    // 先完成路径与父目录校验（失败不产生内容副作用），再取该目标的写锁。
    let locked_full = resolve_dest_for_create(&cfg.dir_path, rel_path, "写入")?;
    let _guard = fs_support::lock_paths(std::slice::from_ref(&locked_full)).await;
    // 锁内二次解析，覆盖“取锁前父目录被替换为符号链接”的极端竞争；若解析结果漂移，
    // 说明锁住的不是最终目标，拒绝继续并释放锁，避免锁保护错对象。
    let full = resolve_dest_for_create(&cfg.dir_path, rel_path, "写入")?;
    if full != locked_full {
        return Err(
            "目标路径在加锁时发生变化（父目录可能被替换为符号链接），本次未写入；请重试".into(),
        );
    }
    let cfg_owned = cfg.clone();
    let rel_owned = rel_path.to_string();
    let full_owned = full.clone();
    let expected_owned = expected_version.map(str::to_string);
    let effective_owned = effective;
    let (existed, verified, version, chars) = run_blocking_io("写入文件", move || {
        let existed = std::fs::symlink_metadata(&full_owned).is_ok();
        if let Some(expected) = expected_owned.as_deref() {
            // 先校验令牌格式，再与当前磁盘内容比对；不存在/不匹配都 fail-closed。
            let _ = cache::normalize_version_token(expected)?;
            if !existed {
                return Err(format!(
                    "版本冲突：{rel_owned} 不存在，无法满足 expected_version。\
                     如需新建文件请不要传 expected_version"
                ));
            }
            let current = cache::file_version(&full_owned)?;
            cache::check_expected_version(&current, Some(expected), &rel_owned)?;
        }
        atomic_write_file(&full_owned, effective_owned.as_bytes())?;
        // Mutation Verification（P0-1）：回读确认写入实际生效
        let verified = verify_write_fast(&full_owned, &effective_owned)?;
        let version = cache::content_version(effective_owned.as_bytes());
        invalidate_caches_after_mutation(&cfg_owned, &full_owned, &rel_owned);
        // 通知前端：新建文件 → 增量插入树节点 + 补 _scanData；覆盖已有 → 零成本
        notify_file_written(&cfg_owned, &rel_owned, !existed);
        Ok((existed, verified, version, effective_owned.chars().count()))
    })
    .await?;
    Ok(format!(
        "已{} {}（{} 字符）；{}；新版本 {}",
        if existed { "覆盖写入" } else { "创建" },
        rel_path,
        chars,
        verified,
        version
    ))
}

/// 构建 write 工具：创建新文件或整体覆盖知识库内文本文件。

/// 删除知识库（当前打开目录）内的一个文件（不可恢复）。
///
/// 安全边界：路径逐组件拒绝符号链接（删除链接会误删链指向的真实文件），拒绝 `.mdgo`；
/// 与其它写工具共用路径锁，删除后立即失效文件列表/读取缓存。
pub async fn delete_file(cfg: &KbSearchConfig, rel_path: &str) -> Result<String, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::File, "删除")?;
    let (locked_full, _meta) = resolve_existing_file_no_symlink(&cfg.dir_path, rel_path, "删除")?;
    let _guard = fs_support::lock_paths(std::slice::from_ref(&locked_full)).await;
    let (full, _meta) = resolve_existing_file_no_symlink(&cfg.dir_path, rel_path, "删除")?;
    if full != locked_full {
        return Err(
            "目标路径在加锁时发生变化（可能被符号链接替换），本次未删除；请重试".into(),
        );
    }
    let cfg_owned = cfg.clone();
    let rel_owned = rel_path.to_string();
    run_blocking_io("删除文件", move || {
        std::fs::remove_file(&full).map_err(|e| format!("删除文件失败: {}", e))?;
        // Mutation Verification（P0-1）：回读确认目标已不存在
        if full.exists() {
            return Err(format!(
                "删除验证失败：{} 仍然存在，操作可能未生效，请勿声称已删除",
                rel_owned
            ));
        }
        invalidate_caches_after_mutation(&cfg_owned, &full, &rel_owned);
        Ok(())
    })
    .await?;
    Ok(format!("已删除文件 {} [verified] 回读确认不存在", rel_path))
}

/// 文件移动/复制核心的结果（含通知所需的真实路径与是否新建目标）。
#[derive(Debug)]
struct FileTransferOutcome {
    message: String,
    source: PathBuf,
    dest: PathBuf,
    dest_existed: bool,
    changed: bool,
}

/// 移动/重命名知识库内的一个文件。
///
/// - 源、目标都必须在知识库根内且不接受符号链接路径；目标父目录不存在时安全创建。
/// - `overwrite=false`（默认）遇到已存在目标直接拒绝；`overwrite=true` 时原子替换。
/// - `expected_version` 传入 `read` 返回的版本令牌时，源文件在移动前被外部修改会拒绝。
/// - 同卷内 `rename` 原子完成；跨卷（macOS 外置卷/Windows 挂载点）退化为
///   “流式复制到临时文件 + rename + 删除源”，失败时会明确报错，不会静默成功。
async fn move_file_core_with_ignore(
    dir_path: &str,
    ignore: &IgnoreMatcher,
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<FileTransferOutcome, String> {
    ensure_kb_rel_path_allowed_with(ignore, from, KbPathKind::File, "移动")?;
    ensure_kb_rel_path_allowed_with(ignore, to, KbPathKind::File, "移动")?;
    let (source, _) = resolve_existing_file_no_symlink(dir_path, from, "移动")?;
    // 早检（避免在版本冲突时先创建目标父目录）：锁内还会再校验一次防止竞态。
    if let Some(expected) = expected_version {
        check_file_version_async(source.clone(), expected.to_string(), from.to_string()).await?;
    }
    let dest = resolve_dest_for_create(dir_path, to, "移动")?;
    let _guards = fs_support::lock_paths(&[source.clone(), dest.clone()]).await;
    let locked_source = source;
    let locked_dest = dest;
    let dir_owned = dir_path.to_string();
    let from_owned = from.to_string();
    let to_owned = to.to_string();
    let expected_owned = expected_version.map(str::to_string);
    run_blocking_io("移动文件", move || {
        // 锁内复核源/目标状态；解析结果必须与加锁路径一致，否则锁保护了错误对象。
        let (source, _) =
            resolve_existing_file_no_symlink(&dir_owned, &from_owned, "移动")?;
        let dest = resolve_dest_for_create(&dir_owned, &to_owned, "移动")?;
        if source != locked_source || dest != locked_dest {
            return Err(
                "移动路径在加锁时发生变化（可能被符号链接替换），本次未移动；请重试".into(),
            );
        }
        if fs_support::lock_key(&source) == fs_support::lock_key(&dest) {
            return Ok(FileTransferOutcome {
                message: format!("源与目标是同一文件，未移动：{from_owned}"),
                source,
                dest,
                dest_existed: true,
                changed: false,
            });
        }
        if let Some(expected) = expected_owned.as_deref() {
            let current = cache::file_version(&source)?;
            cache::check_expected_version(&current, Some(expected), &from_owned)?;
        }
        let dest_existed = std::fs::symlink_metadata(&dest).is_ok();
        if dest_existed && !overwrite {
            return Err(format!(
                "目标已存在：{to_owned}。如需替换请显式设置 overwrite=true（会覆盖目标文件，不可撤销）"
            ));
        }
        match std::fs::rename(&source, &dest) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                // 跨卷回退：先校验复制到目标目录临时文件，再原子替换，最后删除源。
                let source_len = std::fs::metadata(&source)
                    .map_err(|err| format!("读取源文件信息失败: {err}"))?
                    .len();
                fs_support::atomic_copy_file_checked(&source, &dest, source_len)?;
                if let Err(remove_err) = std::fs::remove_file(&source) {
                    return Err(format!(
                        "已复制到 {to_owned}，但删除源文件 {from_owned} 失败（两份文件同时存在）: {remove_err}"
                    ));
                }
            }
            Err(e) => {
                return Err(format!(
                    "移动文件失败（{from_owned} -> {to_owned}）: {e}。未修改源文件与目标文件"
                ));
            }
        }
        let message = format!(
            "已移动/重命名：{from_owned} -> {to_owned}（{} 字节{}）",
            std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0),
            if dest_existed { "，已覆盖目标" } else { "" }
        );
        Ok(FileTransferOutcome {
            message,
            source,
            dest,
            dest_existed,
            changed: true,
        })
    })
    .await
}

#[cfg(test)]
async fn move_file_core(
    dir_path: &str,
    dir_blacklist: &[String],
    file_blacklist: &[String],
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<FileTransferOutcome, String> {
    let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
    move_file_core_with_ignore(dir_path, &ignore, from, to, overwrite, expected_version).await
}

/// 移动/重命名入口：核心移动成功后失效源/目标缓存并通知前端。
pub async fn move_file(
    cfg: &KbSearchConfig,
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<String, String> {
    let outcome = move_file_core_with_ignore(
        &cfg.dir_path,
        cfg.ignore_matcher.as_ref(),
        from,
        to,
        overwrite,
        expected_version,
    )
    .await?;
    if outcome.changed {
        let cfg_owned = cfg.clone();
        let source = outcome.source.clone();
        let dest = outcome.dest.clone();
        let from_owned = from.to_string();
        let to_owned = to.to_string();
        let dest_existed = outcome.dest_existed;
        run_blocking_io("移动后续", move || {
            invalidate_caches_after_batch_mutation(
                &cfg_owned,
                &[(source, from_owned), (dest, to_owned.clone())],
            );
            notify_file_written(&cfg_owned, &to_owned, !dest_existed);
            Ok(())
        })
        .await?;
    }
    Ok(outcome.message)
}

/// 复制知识库内的一个文件（支持任意格式，最大 [`MAX_COPY_FILE_BYTES`]，不读入整文件内存）。
///
/// 源/目标路径安全规则与 [`move_file`] 一致；复制期间持有源文件写锁，目标通过唯一临时
/// 文件 + fsync + rename 原子落地。`expected_version` 可防止复制到已被并发修改的内容。
async fn copy_file_core_with_ignore(
    dir_path: &str,
    ignore: &IgnoreMatcher,
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<FileTransferOutcome, String> {
    ensure_kb_rel_path_allowed_with(ignore, from, KbPathKind::File, "复制")?;
    ensure_kb_rel_path_allowed_with(ignore, to, KbPathKind::File, "复制")?;
    let (source, meta) = resolve_existing_file_no_symlink(dir_path, from, "复制")?;
    if meta.len() > MAX_COPY_FILE_BYTES {
        return Err(format!(
            "{} 超过 copy 单文件上限（{}MB），请拆分或改用系统文件管理器",
            from,
            MAX_COPY_FILE_BYTES / (1024 * 1024)
        ));
    }
    // 早检（避免在版本冲突时先创建目标父目录）：锁内还会再校验一次防止竞态。
    if let Some(expected) = expected_version {
        check_file_version_async(source.clone(), expected.to_string(), from.to_string()).await?;
    }
    let dest = resolve_dest_for_create(dir_path, to, "复制")?;
    let _guards = fs_support::lock_paths(&[source.clone(), dest.clone()]).await;
    let locked_source = source;
    let locked_dest = dest;
    let dir_owned = dir_path.to_string();
    let from_owned = from.to_string();
    let to_owned = to.to_string();
    let expected_owned = expected_version.map(str::to_string);
    run_blocking_io("复制文件", move || {
        let (source, meta) =
            resolve_existing_file_no_symlink(&dir_owned, &from_owned, "复制")?;
        let dest = resolve_dest_for_create(&dir_owned, &to_owned, "复制")?;
        if source != locked_source || dest != locked_dest {
            return Err(
                "复制路径在加锁时发生变化（可能被符号链接替换），本次未复制；请重试".into(),
            );
        }
        if fs_support::lock_key(&source) == fs_support::lock_key(&dest) {
            return Ok(FileTransferOutcome {
                message: format!("源与目标是同一文件，未复制：{from_owned}"),
                source,
                dest,
                dest_existed: true,
                changed: false,
            });
        }
        if meta.len() > MAX_COPY_FILE_BYTES {
            return Err(format!(
                "{} 超过 copy 单文件上限（{}MB）",
                from_owned,
                MAX_COPY_FILE_BYTES / (1024 * 1024)
            ));
        }
        if let Some(expected) = expected_owned.as_deref() {
            let current = cache::file_version(&source)?;
            cache::check_expected_version(&current, Some(expected), &from_owned)?;
        }
        let dest_existed = std::fs::symlink_metadata(&dest).is_ok();
        if dest_existed && !overwrite {
            return Err(format!(
                "目标已存在：{to_owned}。如需替换请显式设置 overwrite=true（会覆盖目标文件，不可撤销）"
            ));
        }
        // 临时文件完整复制并校验长度后才 replace；校验失败时旧目标/不存在目标都不会被改动。
        let copied_len = fs_support::atomic_copy_file_checked(&source, &dest, meta.len())?;
        let message = format!(
            "已复制：{from_owned} -> {to_owned}（{copied_len} 字节{}）",
            if dest_existed { "，已覆盖目标" } else { "" }
        );
        Ok(FileTransferOutcome {
            message,
            source,
            dest,
            dest_existed,
            changed: true,
        })
    })
    .await
}

#[cfg(test)]
async fn copy_file_core(
    dir_path: &str,
    dir_blacklist: &[String],
    file_blacklist: &[String],
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<FileTransferOutcome, String> {
    let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
    copy_file_core_with_ignore(dir_path, &ignore, from, to, overwrite, expected_version).await
}

/// 复制入口：核心复制成功后失效目标缓存并通知前端。
pub async fn copy_file(
    cfg: &KbSearchConfig,
    from: &str,
    to: &str,
    overwrite: bool,
    expected_version: Option<&str>,
) -> Result<String, String> {
    let outcome = copy_file_core_with_ignore(
        &cfg.dir_path,
        cfg.ignore_matcher.as_ref(),
        from,
        to,
        overwrite,
        expected_version,
    )
    .await?;
    if outcome.changed {
        let cfg_owned = cfg.clone();
        let dest = outcome.dest.clone();
        let to_owned = to.to_string();
        let dest_existed = outcome.dest_existed;
        run_blocking_io("复制后续", move || {
            invalidate_caches_after_batch_mutation(&cfg_owned, &[(dest, to_owned.clone())]);
            notify_file_written(&cfg_owned, &to_owned, !dest_existed);
            Ok(())
        })
        .await?;
    }
    Ok(outcome.message)
}

/// 在知识库内创建目录（含缺失的父目录；目标已存在且为目录时返回“已存在”）。
pub async fn create_dir(cfg: &KbSearchConfig, rel_path: &str) -> Result<String, String> {
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::Dir, "创建目录")?;
    let cfg_owned = cfg.clone();
    let rel_owned = rel_path.to_string();
    run_blocking_io("创建目录", move || {
        let (base, target, created) =
            resolve_dir_for_create(&cfg_owned.dir_path, &rel_owned, "创建目录")?;
        invalidate_file_list_cache(&cfg_owned.dir_path);
        if created {
            let shown = target
                .strip_prefix(&base)
                .unwrap_or(&target)
                .to_string_lossy()
                .replace('\\', "/");
            Ok(format!("已创建目录：{shown}"))
        } else if target == base {
            Ok("知识库根目录已存在".to_string())
        } else {
            Ok(format!("目录已存在：{rel_owned}"))
        }
    })
    .await
}

/// 删除知识库内的一个**空目录**（拒绝根目录、`.mdgo`、符号链接与非空目录）。
pub async fn remove_empty_dir(cfg: &KbSearchConfig, rel_path: &str) -> Result<String, String> {
    if normalize_rel_prefix(rel_path).is_empty() {
        return Err("不能删除知识库根目录".into());
    }
    ensure_kb_path_allowed(cfg, rel_path, KbPathKind::Dir, "删除目录")?;
    let (base, locked_dir) = resolve_kb_dir_no_symlink(&cfg.dir_path, rel_path)?;
    if locked_dir == base {
        return Err("不能删除知识库根目录".into());
    }
    let _guard = fs_support::lock_paths(std::slice::from_ref(&locked_dir)).await;
    let cfg_owned = cfg.clone();
    let rel_owned = rel_path.to_string();
    run_blocking_io("删除目录", move || {
        let (_base, dir) = resolve_kb_dir_no_symlink(&cfg_owned.dir_path, &rel_owned)?;
        if dir != locked_dir {
            return Err(
                "目标路径在加锁时发生变化（可能被符号链接替换），本次未删除；请重试".into(),
            );
        }
        let mut entries = std::fs::read_dir(&dir).map_err(|e| format!("读取目录失败: {e}"))?;
        if entries.next().is_some() {
            return Err(format!(
                "目录非空：{rel_owned}。请先删除或移动其中内容（本工具不支持递归删除）"
            ));
        }
        std::fs::remove_dir(&dir).map_err(|e| format!("删除目录失败: {e}"))?;
        if dir.exists() {
            return Err(format!(
                "删除验证失败：{rel_owned} 仍然存在，操作可能未生效"
            ));
        }
        invalidate_file_list_cache(&cfg_owned.dir_path);
        Ok(())
    })
    .await?;
    Ok(format!("已删除空目录：{rel_path} [verified] 回读确认不存在"))
}

// ─────────────────────────── 工具构建 ───────────────────────────

/// 统一工具错误包装（P2-8 Error Recovery Protocol）。
///
/// 模型收到的错误消息包含「失败事实 + 恢复引导」：建议修正参数重试或改用其他工具，
/// 并明确「不要声称操作已成功」（与 Mutation Verification 的 [verified] 语义闭环）。
/// 对齐 Anthropic 工具最佳实践（is_error + informative message，让模型换路而非瞎试）。

/// 截断长字符串（用于工具轨迹参数摘要，避免撑爆事件负载）
fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

pub async fn glob_files(
    cfg: &KbSearchConfig,
    pattern: &str,
    max_items: u32,
) -> Result<String, String> {
    let cfg = cfg.clone();
    let pattern = pattern.to_string();
    tokio::task::spawn_blocking(move || glob_files_sync(&cfg, &pattern, max_items))
        .await
        .map_err(|e| format!("glob 任务异常中止: {e}"))?
}

fn glob_files_sync(
    cfg: &KbSearchConfig,
    pattern: &str,
    max_items: u32,
) -> Result<String, String> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("glob 模式不能为空，如 **/*.rs、docs/*.md".to_string());
    }
    // 目录/文件黑名单（gitignore 风格）按用户配置过滤（与 ls/grep 一致；`.mdgo` 等隐藏目录仍由内置规则排除）
    let entries = get_or_refresh_cache(&cfg.dir_path, &cfg.dir_blacklist, &cfg.file_blacklist)?;
    let matcher = GlobMatcher::new(&[pattern.to_string()]);
    let max = (max_items as usize).clamp(1, MAX_LIST_ITEMS);
    let matched: Vec<&(String, u64)> = entries
        .iter()
        // glob 只返回文件；目录条目（以 `/` 结尾）由 glob 目录模式展开为其下文件。
        .filter(|(rel, _)| !rel.ends_with('/') && matcher.is_match(rel))
        .collect();
    let total = matched.len();
    if total == 0 {
        return Ok(format!("未找到匹配 {} 的文件", pattern));
    }
    let shown = matched.iter().take(max);
    let lines: Vec<String> = shown
        .map(|(rel, size)| format!("{rel}  ({} 字节)", size))
        .collect();
    let mut out = format!("共 {} 个文件匹配 {}：\n{}", total, pattern, lines.join("\n"));
    if total > max {
        out.push_str(&format!("\n（另有 {} 个文件未展示，可缩小模式范围）", total - max));
    }
    Ok(out)
}


#[cfg(test)]
mod grep_tests {
    use super::*;

    fn parsed(terms: &[&str]) -> ParsedPattern {
        ParsedPattern {
            exact: false,
            terms: terms.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn parse_pattern_handles_exact_phrase() {
        let p = parse_pattern("\"fn main()\"");
        assert!(p.exact);
        assert_eq!(p.terms, vec!["fn main()".to_string()]);
    }

    #[test]
    fn parse_pattern_splits_keywords() {
        let p = parse_pattern("LRU python");
        assert!(!p.exact);
        assert_eq!(p.terms, vec!["lru".to_string(), "python".to_string()]);
    }

    #[test]
    fn parse_pattern_cleans_stray_quotes() {
        let p = parse_pattern("\"LRU python");
        assert!(!p.exact);
        assert_eq!(p.terms, vec!["lru".to_string(), "python".to_string()]);
    }

    #[test]
    fn scan_and_requires_all_terms_in_file() {
        let text = "# LRU Cache\nclass LRUCache:\n    pass\n";
        let p = parsed(&["lru", "python"]);
        // 文件不包含 python → AND 不命中
        let (hit, _) = scan_content(text, &p, true, 0, false);
        assert!(!hit);

        let text2 = "# LRU cache in Python\nclass LRUCache:\n    pass\n";
        let (hit, lines) = scan_content(text2, &p, true, 0, false);
        assert!(hit);
        // 展示包含任一关键词的行（兼容旧格式 `  行号: 内容`）
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("LRU cache in Python"));
        assert!(lines[1].contains("LRUCache"));
    }

    #[test]
    fn scan_or_matches_any_term() {
        let text = "no match here\n";
        let p = parsed(&["lru", "python"]);
        let (hit, _) = scan_content(text, &p, false, 0, false);
        assert!(!hit);

        let text2 = "just python\n";
        let (hit, _) = scan_content(text2, &p, false, 0, false);
        assert!(hit);
    }

    #[test]
    fn scan_exact_phrase_requires_contiguous() {
        let p = ParsedPattern {
            exact: true,
            terms: vec!["lru cache".to_string()],
        };
        let (hit, _) = scan_content("LRU Cache is here\n", &p, true, 0, false);
        assert!(hit);
        // 单词被分隔 → 不是连续短语
        let (hit, _) = scan_content("LRU 和 Cache 分开\n", &p, true, 0, false);
        assert!(!hit);
    }

    #[test]
    fn scan_context_marks_match_lines() {
        let text = "line1\nline2\nLRU here\nline4\nline5\n";
        let p = parsed(&["lru"]);
        let (hit, lines) = scan_content(text, &p, true, 1, false);
        assert!(hit);
        // 命中行为第 3 行，窗口 = ±1 → 第 2/3/4 行（共 3 行）
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().any(|l| l.starts_with("> ")));
        assert!(lines.iter().any(|l| l.starts_with("  ")));
        assert!(lines.iter().all(|l| l.contains("line") || l.contains("LRU")));
    }

    #[test]
    fn scan_list_only_no_lines() {
        let text = "LRU here\n";
        let p = parsed(&["lru"]);
        let (hit, lines) = scan_content(text, &p, true, 0, true);
        assert!(hit);
        assert!(lines.is_empty());
    }

    #[test]
    fn glob_include_matches_ext() {
        let m = GlobMatcher::new(&["*.rs".to_string(), "*.md".to_string()]);
        assert!(m.is_match("src/main.rs"));
        assert!(m.is_match("README.md"));
        assert!(m.is_match("target/x.rs")); // *.rs 为 basename 匹配，任意层级均命中
        assert!(!m.is_match("src/main.py"));
        assert!(!m.is_match("docs/guide.txt"));
    }

    #[test]
    fn glob_exclude_dir_all() {
        let m = GlobMatcher::new(&["target/**".to_string()]);
        assert!(m.is_match("target/x.rs"));
        assert!(m.is_match("target/sub/y.rs"));
        assert!(!m.is_match("src/main.rs"));
    }

    #[test]
    fn blacklist_fingerprint_changes_with_config() {
        let empty = blacklist_fingerprint(&[], &[]);
        let with_dir = blacklist_fingerprint(&["target/**".to_string()], &[]);
        let with_file = blacklist_fingerprint(&[], &["*.log".to_string()]);
        assert_ne!(empty, with_dir);
        assert_ne!(empty, with_file);
        assert_ne!(with_dir, with_file);

        // 顺序无关：同一集合不同顺序指纹一致
        let a = blacklist_fingerprint(&["b/**".to_string(), "a/**".to_string()], &["x.txt".to_string()]);
        let b = blacklist_fingerprint(&["a/**".to_string(), "b/**".to_string()], &["x.txt".to_string()]);
        assert_eq!(a, b);
    }

    #[test]
    fn glob_double_star_any_depth() {
        let m = GlobMatcher::new(&["**/tests/**".to_string()]);
        assert!(m.is_match("src/tests/foo.rs"));
        assert!(m.is_match("tests/foo.rs"));
        assert!(!m.is_match("src/main.rs"));
    }

    #[test]
    fn glob_bare_dir_name_expands_to_subtree() {
        // include:["src"] 应匹配 src 目录树（裸目录名子树语义，避免静默零命中）
        let m = GlobMatcher::new(&["src".to_string()]);
        assert!(m.is_match("src/main.rs"));
        assert!(m.is_match("src/sub/deep.rs"));
        assert!(!m.is_match("other/main.rs"));
        assert!(!m.is_match("docs/src-note.md")); // 既不在 src 树下也不以 src 结尾

        // exclude:["target"] 应排除 target 目录树
        let m = GlobMatcher::new(&["target".to_string()]);
        assert!(m.is_match("target/debug/app"));
        assert!(m.is_match("target"));
        assert!(!m.is_match("src/main.rs"));
    }

    #[test]
    fn glob_trailing_slash_dir() {
        let m = GlobMatcher::new(&["dist/".to_string()]);
        assert!(m.is_match("dist/bundle.js"));
        assert!(!m.is_match("src/index.js"));
    }

    #[test]
    fn scan_and_prefers_rare_term_line() {
        // term1 占满前 10 行、term2 只出现在第 11 行 → 展示必须包含 term2 所在行
        let mut text = String::new();
        for i in 0..10 {
            text.push_str(&format!("alpha line {}\n", i));
        }
        text.push_str("beta only here\n");
        let p = parsed(&["alpha", "beta"]);
        let (hit, lines) = scan_content(&text, &p, true, 0, false);
        assert!(hit);
        assert!(lines.iter().any(|l| l.contains("beta only here")));
        assert!(lines.iter().any(|l| l.contains("alpha line")));
        // 11 个命中行 > 展示上限 10 → 输出超限提示
        assert!(lines.iter().any(|l| l.contains("另有 1 个匹配行未展示")));
    }

    #[test]
    fn grep_candidate_stops_immediately_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "needle").unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let result = scan_grep_candidate(
            &dir.path().to_string_lossy(),
            "a.md",
            &parsed(&["needle"]),
            true,
            0,
            false,
            Some(&token),
        );
        assert!(result.cancelled);
        assert!(!result.matched);
    }
}
// ─────────────────────────── 网页抓取工具（webfetch，对齐主流 WebFetch） ───────────────────────────

/// 拒绝访问内网/本机地址（SSRF 防护）：localhost、回环、链路本地、私有网段与未指定地址。
fn is_private_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("::1")
        || host == "0.0.0.0"
    {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_unspecified() || v4.is_link_local()
            }
            std::net::IpAddr::V6(v6) => {
                // IPv4-mapped IPv6（如 ::ffff:127.0.0.1）按 IPv4 语义判断，防绕过
                if let Some(v4) = v6.to_ipv4_mapped() {
                    v4.is_loopback() || v4.is_private() || v4.is_unspecified() || v4.is_link_local()
                } else {
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || v6.is_unicast_link_local()
                        || v6.is_unique_local()
                }
            }
        }
    } else {
        false // 域名不做 DNS 解析（避免 DNS 重绑定，域名默认放行）
    }
}

/// 从 HTML 中提取可读正文文本（scraper 结构化提取，跳过 script/style/nav 等）。
fn extract_readable_text(html: &str) -> String {
    let doc = Html::parse_document(html);
    // 优先 article/main，回退 body，再回退根元素
    for sel in ["article", "main", "body"] {
        if let Ok(selector) = Selector::parse(sel) {
            if let Some(el) = doc.select(&selector).next() {
                let mut out = String::new();
                collect_readable(&el, &mut out, 0);
                let t = out.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    doc.root_element()
        .text()
        .collect::<String>()
        .trim()
        .to_string()
}

/// 递归收集块级可读文本：p/h1-h6/li/pre/blockquote 直接输出文本，
/// div/section/table 等容器递归进入；script/style/nav/form 等跳过。
fn collect_readable(el: &ElementRef<'_>, out: &mut String, depth: usize) {
    if depth > 12 {
        return;
    }
    let name: String = el.value().name.local.as_ref().to_string();
    if matches!(
        name.as_str(),
        "script" | "style" | "nav" | "iframe" | "noscript" | "svg" | "form" | "button" | "input"
    ) {
        return;
    }
    let is_leaf_block = matches!(
        name.as_str(),
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "pre" | "blockquote"
    );
    if is_leaf_block {
        let t = el.text().collect::<String>();
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            out.push('\n');
        }
        return;
    }
    for child in el.children() {
        if let Some(ce) = ElementRef::wrap(child) {
            collect_readable(&ce, out, depth + 1);
        }
    }
}

/// 抓取网页并提取正文文本（对齐主流 Agent 的 WebFetch）。
///
/// 安全与护栏：仅 http/https、拒绝内网地址（SSRF）、响应 ≤200KB、10s 超时、
/// 提取文本 ≤50K 字符截断、内容过提示注入防护；标题经 ammonia 消毒。
pub async fn webfetch(url: &str, max_chars: usize) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("URL 解析失败: {}", e))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("仅支持 http/https 协议".into());
    }
    // 禁止自动重定向：手动逐跳校验目标地址（防公网 302 → 内网/云元数据的 SSRF 绕过）
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(WEBFETCH_TIMEOUT_SECS))
        .user_agent("mdgo-agent/1.0")
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("HTTP 客户端构建失败: {}", e))?;
    let mut current = parsed.clone();
    let mut redirects = 0u32;
    let resp = loop {
        // 每跳（含初始 URL）校验 host：IP 直接判断；域名先解析，解析出的任一地址
        // 命中内网/回环即拒绝（防 DNS 重绑定与指向内网的域名绕过 SSRF 防护）
        let host = current
            .host_str()
            .ok_or_else(|| "URL 缺少主机名".to_string())?
            .to_string();
        if is_private_host(&host) {
            return Err("拒绝访问内网/本机地址（SSRF 防护）".into());
        }
        if current.host().is_some() && current.host_str().is_some_and(|h| h.parse::<std::net::IpAddr>().is_err()) {
            // 域名：解析所有地址并校验
            let addr = current
                .socket_addrs(|| None)
                .map_err(|e| format!("域名解析失败: {}", e))?;
            if addr.iter().any(|sa| is_private_host(&sa.ip().to_string())) {
                return Err("拒绝访问解析到内网/本机地址的域名（SSRF 防护）".into());
            }
        }
        // 重定向后复查协议（防 https→http 降级与非 http(s) location）
        if current.scheme() != "http" && current.scheme() != "https" {
            return Err("仅支持 http/https 协议".into());
        }
        let resp = client
            .get(current.clone())
            .send()
            .await
            .map_err(|e| format!("请求失败: {}", e))?;
        if resp.status().is_redirection() {
            redirects += 1;
            if redirects > WEBFETCH_MAX_REDIRECTS {
                return Err("重定向次数过多".into());
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "重定向缺少 Location 头".to_string())?;
            current = current
                .join(loc)
                .map_err(|e| format!("重定向地址解析失败: {}", e))?;
            continue;
        }
        break resp;
    };
    if !resp.status().is_success() {
        return Err(format!("HTTP {} 错误", resp.status()));
    }
    // 流式读取并截断（防恶意服务器无限发送耗尽内存）
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("读取响应失败: {}", e))?;
        body.extend_from_slice(&chunk);
        if body.len() > WEBFETCH_MAX_BODY_BYTES {
            return Err("响应体超过 200KB，拒绝抓取".into());
        }
    }
    let html = String::from_utf8_lossy(&body);
    // 正文提取：readability（去除导航/页脚噪音）→ ammonia 消毒 → htmd 转 Markdown；
    // 任一环节失败回退 scraper 文本提取，保证健壮。
    let html_owned = html.to_string();
    let mut cursor = std::io::Cursor::new(html_owned.as_bytes());
    let (mut text, title) = match readability::extractor::extract(&mut cursor, &parsed) {
        Ok(product) => {
            let clean = ammonia::clean(&product.content);
            let body_text = match htmd::convert(&clean) {
                Ok(md) => md,
                Err(_) => extract_readable_text(&clean),
            };
            let body_text = if body_text.trim().is_empty() {
                extract_readable_text(&html)
            } else {
                body_text
            };
            (body_text, product.title.trim().to_string())
        }
        Err(_) => (extract_readable_text(&html), String::new()),
    };
    // 标题（不可信来源）经 ammonia 消毒后附加（纵深防御）
    if !title.is_empty() {
        let clean_title = ammonia::clean(&title).trim().to_string();
        if !clean_title.is_empty() {
            text = format!("标题：{}\n\n{}", clean_title, text);
        }
    }
    let limit = max_chars.clamp(1000, WEBFETCH_MAX_CHARS);
    let out = if text.chars().count() > limit {
        let cut: String = text.chars().take(limit).collect();
        format!("{}（内容过长已截断，共 {} 字符）", cut, text.chars().count())
    } else {
        text
    };
    Ok(crate::core::security::wrap_suspicious(&out))
}

/// 构建 webfetch 工具：抓取网页正文（只读）。

// ─────────────────────────── 任务清单工具（todo，对齐主流 TodoWrite） ───────────────────────────

/// 任务清单条目（完成状态 + 文本）
#[derive(Clone)]
struct TodoItem {
    done: bool,
    text: String,
}

/// 任务清单存储：按 request_id 隔离（一次 Agent 请求内多轮工具调用共享）。
///
/// 请求级生命周期：`agent_query` 开始时 `reset_todo` 清空；容量上限兜底防泄漏
/// （超限清最旧，与 ToolCallBus 同策略），保证高并发下不膨胀。
static TODO_STORE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<TodoItem>>>,
> = std::sync::OnceLock::new();

/// 单个请求最多缓存的 todo 条目（防止超长清单撑爆上下文）
const MAX_TODO_ITEMS: usize = 50;
/// 并发请求 todo 缓存上限（超限清最旧）
const MAX_TODO_REQUESTS: usize = 128;

fn todo_store() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<TodoItem>>> {
    TODO_STORE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 清空指定请求的任务清单（agent_query 开始时调用，保证请求级隔离）。
#[allow(dead_code)]
pub fn reset_todo(request_id: &str) {
    if let Ok(mut store) = todo_store().lock() {
        store.remove(request_id);
    }
}

/// 会话删除时清理 todo（todo 现按 session_id 存储）。
pub fn clear_session_todo(session_id: &str) {
    if let Ok(mut store) = todo_store().lock() {
        store.remove(session_id);
    }
}

/// 读取会话级 todo 快照（JSON `[[done,text]]`），供会话事件持久化。
pub fn todo_snapshot_json(session_id: &str) -> Option<String> {
    let store = todo_store().lock().ok()?;
    let list = store.get(session_id)?;
    if list.is_empty() {
        return None;
    }
    let arr: Vec<[serde_json::Value; 2]> = list
        .iter()
        .map(|it| [serde_json::Value::Bool(it.done), serde_json::Value::String(it.text.clone())])
        .collect();
    serde_json::to_string(&arr).ok()
}

/// 从会话事件恢复 todo 快照（进程重启/跨轮恢复用）。
pub fn restore_todo_json(session_id: &str, json: &str) {
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let list: Vec<TodoItem> = rows
        .iter()
        .filter_map(|row| {
            let arr = row.as_array()?;
            let done = arr.first()?.as_bool()?;
            let text = arr.get(1)?.as_str()?.to_string();
            Some(TodoItem { done, text })
        })
        .collect();
    if let Ok(mut store) = todo_store().lock() {
        if list.is_empty() {
            store.remove(session_id);
        } else {
            store.insert(session_id.to_string(), list);
        }
    }
}

/// 执行一次任务清单操作，返回更新后的清单文本（模型据此跟踪任务进度）。
pub async fn todo_write(
    cfg: &KbSearchConfig,
    action: &str,
    items: &[String],
) -> Result<String, String> {
    let mut store = todo_store().lock().unwrap_or_else(|e| e.into_inner());
    // 容量上限：新请求进入且已满时淘汰最旧请求的清单（防泄漏）
    if store.len() >= MAX_TODO_REQUESTS && !store.contains_key(&cfg.session_id) {
        if let Some(oldest) = store.keys().next().cloned() {
            store.remove(&oldest);
        }
    }
    let list = store.entry(cfg.session_id.clone()).or_default();
    match action {
        "add" => {
            for it in items {
                let text = it.trim();
                if !text.is_empty() && list.len() < MAX_TODO_ITEMS {
                    list.push(TodoItem { done: false, text: text.to_string() });
                }
            }
        }
        "complete" => {
            if items.is_empty() {
                for it in list.iter_mut() {
                    it.done = true;
                }
            } else {
                for it in list.iter_mut() {
                    if items.iter().any(|t| t.trim() == it.text) {
                        it.done = true;
                    }
                }
            }
        }
        "remove" => {
            if items.is_empty() {
                list.clear();
            } else {
                list.retain(|it| !items.iter().any(|t| t.trim() == it.text));
            }
        }
        "clear" => list.clear(),
        "replace" => {
            list.clear();
            for it in items {
                let text = it.trim();
                if !text.is_empty() && list.len() < MAX_TODO_ITEMS {
                    list.push(TodoItem { done: false, text: text.to_string() });
                }
            }
        }
        _ => {
            return Err(format!(
                "未知 action：{}（支持 add/complete/remove/clear/replace）",
                action
            ));
        }
    }
    if list.is_empty() {
        return Ok("任务清单为空".into());
    }
    let lines: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, it)| format!("{}. [{}] {}", i + 1, if it.done { "x" } else { " " }, it.text))
        .collect();
    Ok(format!("任务清单（{} 项）：\n{}", list.len(), lines.join("\n")))
}

/// 构建 todo_write 工具：模型在长任务执行中维护任务清单（对齐主流 Agent 的 TodoWrite）。

// ─────────────────────────── 用户澄清提问工具（P1-4） ───────────────────────────

/// 构建 ask_user_question 工具：任务信息不足时向用户提出澄清问题（对齐 DSH
/// `ask_user_question` seam）。模型在歧义场景（需求含糊、多选一、缺关键参数）
/// 应主动询问而非猜测。
///
/// 通道与审批/规划确认同构：oneshot 挂起表（`AppState.user_question_pending`）
/// + `question:request` 事件 → 前端弹窗 → `question_respond` IPC 回传。
/// 交互等待不自动超时；父链取消/任务停止视为「未回答」，
/// 返回引导让模型改用已有信息作答或如实说明缺口。

/// 构建 remember 工具：写入一条跨会话长期记忆。
///
/// 记忆随会话持久化（全局用户数据目录），后续请求按关键词检索注入，
/// 沉淀用户偏好、项目约定与已验证结论。

/// 构建 forget 工具：删除一条记忆。

/// 构建 search_memory 工具：按关键词检索相关长期记忆（只读）。

/// 构建 search_bookmarks 工具：检索用户收藏的书签知识资产（只读）。
/// FTS5（title/description/summary/tags/category）∪ 向量补位；排除 ARCHIVED。

/// 构建 get_bookmark 工具：按 id 获取书签详情（只读）。

// ─────────────────────────── 泛化子代理执行（P1-9） ───────────────────────────

/// 公共子代理执行器：从 AppState 组装 LLM 客户端与规约，构造
/// [`SubagentSpec`] 并运行 [`SubagentRunner`]，全量输出入 LRU 存储。
///
/// 返回 `(sub_request_id, outcome)`；deep_research / spawn_subagent /
/// parallel_research 共用（单一职责，避免三处重复组装逻辑）。
/// `pub(crate)`：loop_tools（新内核迁移工具）同样复用。
fn subagent_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 子代理账本写入为旁路可观测性：失败只记录告警，不阻断真实执行。
async fn persist_subagent_snapshot(
    cfg: &KbSearchConfig,
    record: crate::core::subagent::SubagentRecord,
    events: Option<Vec<crate::core::r#loop::PersistedEvent>>,
    finalize: bool,
) {
    let state = cfg.app_handle.state::<crate::AppState>();
    let store = match state.get_chat_store(&cfg.dir_path) {
        Ok(store) => store,
        Err(e) => {
            log::warn!("[subagent] 打开任务账本失败 task={} err={}", record.id, e);
            return;
        }
    };
    let task_id = record.id.clone();
    let result = tokio::task::spawn_blocking(move || {
        if finalize {
            store.finalize_subagent_task(&record, events.as_deref())
        } else {
            store.upsert_subagent_task(&record)
        }
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => log::warn!("[subagent] 任务账本写入失败 task={} err={}", task_id, e),
        Err(e) => log::warn!("[subagent] 任务账本写入线程失败 task={} err={}", task_id, e),
    }
}

pub(crate) async fn run_subagent_impl(
    cfg: &KbSearchConfig,
    task: String,
    mode: SubagentMode,
    max_turns: usize,
) -> Result<(String, crate::core::subagent::SubagentOutcome), String> {
    run_subagent_with_prior(cfg, task, mode, max_turns, None, None, None).await
}

async fn run_subagent_with_prior(
    cfg: &KbSearchConfig,
    task: String,
    mode: SubagentMode,
    max_turns: usize,
    prior_events: Option<Vec<crate::core::r#loop::PersistedEvent>>,
    record_title: Option<String>,
    parent_id: Option<String>,
) -> Result<(String, crate::core::subagent::SubagentOutcome), String> {
    let state = cfg.app_handle.state::<crate::AppState>();
    let llm_cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if llm_cfg.endpoint.trim().is_empty() || llm_cfg.model.trim().is_empty() {
        return Err("LLM 未配置或构建失败".to_string());
    }
    let adapter = crate::core::agent::loop_tools::build_loop_adapter(&llm_cfg);
    let base_rules = crate::core::agent::load_agent_rules(&cfg.app_handle, "rag_agent.md");

    // 独立 request_id：子代理工具轨迹/事件与父链完全隔离
    let sub_request_id = format!("sub-{}", uuid::Uuid::new_v4());
    let mode_label = match mode {
        SubagentMode::ReadOnly => "readonly",
        SubagentMode::Write => "write",
    };
    let scope_dir = crate::core::subagent::normalize_scope_dir(&cfg.dir_path);
    let created_at = subagent_now_secs();
    let title = record_title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| task.clone());
    let spec = SubagentSpec {
        request_id: sub_request_id.clone(),
        task,
        max_turns: max_turns.clamp(1, 30),
        summary_chars: SUBAGENT_SUMMARY_CHARS,
        timeout_secs: 300,
        max_total_tokens: 131_072,
        mode,
    };
    let mut run_cfg = cfg.clone();
    let child_cancel = cfg
        .cancel
        .as_ref()
        .map(|parent| parent.child_token())
        .unwrap_or_else(tokio_util::sync::CancellationToken::new);
    run_cfg.cancel = Some(child_cancel.clone());
    crate::core::subagent::register_cancel(&sub_request_id, child_cancel.clone());
    let running_record = crate::core::subagent::SubagentRecord {
        id: sub_request_id.clone(),
        title: title.clone(),
        task: spec.task.clone(),
        mode: mode_label.to_string(),
        summary: String::new(),
        turns_used: 0,
        status: "running".into(),
        session_id: cfg.session_id.clone(),
        dir_path: scope_dir.clone(),
        parent_id: parent_id.clone(),
        created_at,
        updated_at: created_at,
        finished_at: None,
    };
    crate::core::subagent::remember(running_record.clone());
    persist_subagent_snapshot(cfg, running_record, None, false).await;
    let metrics_started = std::time::Instant::now();
    let outcome = if let Some(prior) = prior_events {
        crate::core::subagent::SubagentRunner::run_continued(
            adapter,
            run_cfg,
            base_rules,
            &spec,
            prior,
        )
        .await
    } else {
        crate::core::subagent::SubagentRunner::run(adapter, run_cfg, base_rules, &spec).await
    };
    crate::core::subagent::unregister_cancel(&sub_request_id);
    let interrupted = crate::core::subagent::get_record(&sub_request_id)
        .map(|r| r.status == "interrupted")
        .unwrap_or(false);
    let final_status = if interrupted {
        "interrupted"
    } else if outcome.failed {
        "failed"
    } else {
        "completed"
    };
    // P1-3：保存事件日志，支持事件级续跑。
    crate::core::subagent::remember_events(&sub_request_id, outcome.events.clone());
    // P1-3：保存可续跑记录（原任务 + 上一轮摘要 + 状态），完整输出仍走 LRU。
    if let Some(usage) = outcome.usage.as_ref() {
        log::info!(
            "[subagent] token 用量 request_id={} prompt={} completion={}",
            sub_request_id,
            usage.prompt_tokens,
            usage.completion_tokens
        );
    }
    let finished_at = subagent_now_secs();
    let final_record = crate::core::subagent::SubagentRecord {
        id: sub_request_id.clone(),
        title: title.clone(),
        task: spec.task.clone(),
        mode: mode_label.to_string(),
        summary: outcome.summary.clone(),
        turns_used: outcome.turns_used,
        status: final_status.into(),
        session_id: cfg.session_id.clone(),
        dir_path: scope_dir,
        parent_id,
        created_at,
        updated_at: finished_at,
        finished_at: Some(finished_at),
    };
    crate::core::subagent::remember(final_record.clone());
    let events_for_db = if outcome.events.is_empty() {
        None
    } else {
        Some(outcome.events.clone())
    };
    persist_subagent_snapshot(cfg, final_record, events_for_db, true).await;
    let duration_ms = metrics_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let (prompt_tokens, completion_tokens) = outcome
        .usage
        .as_ref()
        .map(|u| (u64::from(u.prompt_tokens), u64::from(u.completion_tokens)))
        .unwrap_or((0, 0));
    crate::core::agent::exec_metrics::record_subagent(
        &cfg.dir_path,
        &sub_request_id,
        "general",
        match spec.mode {
            SubagentMode::ReadOnly => "readonly",
            SubagentMode::Write => "write",
        },
        final_status,
        outcome.turns_used,
        Some(duration_ms),
        prompt_tokens,
        completion_tokens,
        &spec.task,
        if final_status == "completed" { None } else { Some(final_status) },
    );

    // 完整输出入存储（LRU 有界：最多保留 16 条，按最近访问淘汰）
    state
        .subagent_results
        .insert(sub_request_id.clone(), outcome.full_output.clone());
    Ok((sub_request_id, outcome))
}

/// 续跑任务在控制台的展示标题：单行化追加指令，避免换行/多空白把列表撑乱。
fn followup_display_title(message: &str) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "续跑".to_string()
    } else {
        format!("续跑 · {collapsed}")
    }
}

/// P1-3：续跑子代理。当前实现把「原任务 + 上一轮摘要」作为新任务上下文，
/// 保留子代理隔离性；完整事件级续跑留给后续内核增强。
pub(crate) async fn followup_subagent_impl(
    cfg: &KbSearchConfig,
    subagent_id: &str,
    message: &str,
    max_turns: usize,
) -> Result<(String, crate::core::subagent::SubagentOutcome), String> {
    let record = crate::core::subagent::get_record_for_scope(
        subagent_id,
        &cfg.session_id,
        &cfg.dir_path,
    )
    .or_else(|| {
        let state = cfg.app_handle.state::<crate::AppState>();
        let store = match state.get_chat_store(&cfg.dir_path) {
            Ok(store) => store,
            Err(e) => {
                log::warn!("[subagent] 续跑加载任务失败(打开账本): {}", e);
                return None;
            }
        };
        match store.get_subagent_task(&cfg.session_id, subagent_id) {
            Ok(Some(record)) => {
                // 数据库按项目打开，这里再校验一次记录自身的作用域，防止导入/复制的库中
                // 同会话 id 的旧任务被当成本项目任务续跑。
                let scope = crate::core::subagent::normalize_scope_dir(&cfg.dir_path);
                if record.session_id == cfg.session_id && record.dir_path == scope {
                    crate::core::subagent::remember(record.clone());
                    Some(record)
                } else {
                    log::warn!(
                        "[subagent] 续跑记录作用域不匹配 task={} record_session={} current_session={} record_dir={} current_dir={}",
                        subagent_id,
                        record.session_id,
                        cfg.session_id,
                        record.dir_path,
                        scope
                    );
                    None
                }
            }
            Ok(None) => None,
            Err(e) => {
                log::warn!("[subagent] 续跑加载任务失败: {}", e);
                None
            }
        }
    })
    .ok_or_else(|| format!("subagent_id 不存在、已过期或不属于当前会话: {subagent_id}"))?;
    if record.status == "interrupted" {
        return Err(format!("子代理 {subagent_id} 已被中断，不能续跑"));
    }
    if record.status == "running" {
        return Err(format!("子代理 {subagent_id} 仍在运行，请等待完成或先中断"));
    }
    let prior_events = crate::core::subagent::get_events(subagent_id).or_else(|| {
        let state = cfg.app_handle.state::<crate::AppState>();
        let store = match state.get_chat_store(&cfg.dir_path) {
            Ok(store) => store,
            Err(e) => {
                log::warn!("[subagent] 续跑加载事件失败(打开账本): {}", e);
                return None;
            }
        };
        match store.load_subagent_events(subagent_id) {
            Ok(Some(events)) => {
                crate::core::subagent::remember_events(subagent_id, events.clone());
                Some(events)
            }
            Ok(None) => None,
            Err(e) => {
                log::warn!(
                    "[subagent] 续跑事件快照损坏，降级为摘要续跑 subagent_id={} err={}",
                    subagent_id,
                    e
                );
                None
            }
        }
    });
    let task = if prior_events.is_some() {
        format!(
            "【继续之前的子代理任务】\n新增指令：{}\n请基于已有上下文继续推进，不要重复已完成的工作。",
            message
        )
    } else {
        format!(
            "【继续之前的子代理任务】\n原任务：{}\n上一轮摘要：{}\n\n新增指令：{}\n请基于已完成部分继续推进，不要重复已完成的工作。",
            record.task, record.summary, message
        )
    };
    let mode = if record.mode == "write" {
        SubagentMode::Write
    } else {
        SubagentMode::ReadOnly
    };
    run_subagent_with_prior(
        cfg,
        task,
        mode,
        max_turns.clamp(1, 30),
        prior_events,
        Some(followup_display_title(message)),
        Some(subagent_id.to_string()),
    )
    .await
}

#[cfg(test)]
mod followup_title_tests {
    use super::followup_display_title;

    #[test]
    fn followup_title_is_single_line_and_never_empty() {
        assert_eq!(
            followup_display_title("补充 2025 年客户案例，并\n核对引用来源。"),
            "续跑 · 补充 2025 年客户案例，并 核对引用来源。"
        );
        assert_eq!(followup_display_title("   "), "续跑", "纯空白指令也要有可展示标题");
        assert_eq!(followup_display_title("继续"), "续跑 · 继续");
    }
}

/// `read_document` / 二进制文档守卫的测试。
///
/// **为什么能在这里做真实转换测试**：`load_document_cached` 只需要一个目录路径，
/// 不需要完整的 `KbSearchConfig`（无 Indexer/无模型）。而 **RTF 是纯文本格式**，
/// 可以直接在测试里手写一个最小合法 RTF —— 于是不必往仓库塞二进制夹具，就能
/// 端到端跑通「二进制/容器类文档 → anydoc → Markdown」这条链路。
#[cfg(test)]
mod document_read_tests {
    use super::*;

    /// 最小合法 RTF（`{\rtf1...}` 控制字 + 正文），anydoc 应解析出 `BODY` 文本
    fn minimal_rtf() -> String {
        format!(
            "{{\\rtf1\\ansi\\deff0{{\\fonttbl{{\\f0 Times New Roman;}}}}\
             \\f0\\fs24 {} \\b BoldPart\\b0  tail.\\par}}",
            "AnyDocConversionProbe ".repeat(3)
        )
    }

    fn write_temp(name: &str, content: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join("mdgo_read_document_tests");
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let p = dir.join(name);
        std::fs::write(&p, content).expect("写临时文件");
        let full = std::fs::canonicalize(&p).expect("canonicalize");
        (dir, full)
    }

    /// 分类判据：哪些扩展名必须走 `read_document`，哪些必须走 `read`。
    /// 这张表就是两个工具的分工契约（漏一个就会出现"read 读到乱码"）。
    #[test]
    fn binary_documents_route_to_read_document_and_text_does_not() {
        for (p, want) in [
            ("a.pdf", "pdf-inspector"),
            ("a.PPTX", "anydoc"),
            ("a.docx", "anydoc"),
            ("a.docm", "anydoc"),
            ("a.doc", "anydoc"),
            ("a.ppt", "anydoc"),
            ("a.xlsx", "anydoc"),
            ("a.xlsb", "anydoc"),
            ("a.odt", "anydoc"),
            ("a.ods", "anydoc"),
            ("a.rtf", "anydoc"),
            // Phase 4：EPUB 走自己的富化通路（anydoc 正文 + rbook 目录 + 图片导出）
            ("a.epub", "epub"),
            ("sub/dir/b.pptx", "anydoc"),
        ] {
            assert_eq!(
                document_converter_label(p),
                Some(want),
                "{p} 应识别为需转换文档（转换器 {want}）"
            );
        }
        // 文本/代码类：直读，不该被引导到 read_document
        for p in [
            "a.md", "a.markdown", "a.txt", "a.json", "a.csv", "a.yaml", "a.rs", "a.ts",
            "a.html", "a.opml", "unknown.xyz",
        ] {
            assert_eq!(document_converter_label(p), None, "{p} 应走 read（直读）");
        }
    }

    /// 每个 `SkipReason::code()` 都必须有可操作建议，不能落到兜底文案
    /// （否则模型只知道"读不了"，不知道下一步做什么）。
    #[test]
    fn skip_remedy_covers_every_skip_code() {
        use crate::core::document::loader::SkipReason;
        let all = vec![
            SkipReason::Unsupported { ext: "xyz".into() },
            SkipReason::NotUtf8,
            SkipReason::NeedsOcr { pages: vec![1], page_count: 3 },
            SkipReason::Encrypted,
            SkipReason::Malformed { detail: "x".into() },
            SkipReason::ResourceLimit { limit: "max_nodes".into() },
            SkipReason::MissingPart { part: "word/document.xml".into() },
            SkipReason::TooLarge { size: 1, limit: 1 },
            SkipReason::TooSmall { size: 1 },
            SkipReason::EmptyContent,
            SkipReason::Io { detail: "x".into() },
        ];
        for r in &all {
            let advice = skip_remedy(r.code());
            assert!(
                !advice.contains("请检查文件内容是否完整"),
                "{} 落到了兜底建议（应为它写专门文案）",
                r.code()
            );
        }
        // needs_ocr 的建议必须点明 OCR（这是用户唯一有效的处置动作）
        assert!(skip_remedy("needs_ocr").contains("OCR"));
    }

    /// **端到端**：`.rtf`（需转换文档）经 `DocumentLoader` → anydoc → Markdown。
    /// 这条断言直接对应用户诉求"用 anydoc 解析成 md 纯文本"。
    #[tokio::test]
    async fn rtf_document_converts_to_markdown_via_anydoc() {
        let (dir, full) = write_temp("probe.rtf", &minimal_rtf());
        let src = load_document_cached(&dir.to_string_lossy(), &full, "probe.rtf")
            .await
            .expect("RTF 应能转换成功");

        assert_eq!(src.converter.id, "anydoc", "Office/RTF 走 anydoc");
        assert_eq!(src.source_kind, "office");
        assert_eq!(src.form, crate::core::document::filekind::DocumentForm::Markdown);
        assert!(
            src.text.contains("AnyDocConversionProbe"),
            "转换后的正文应含原文内容，实际：{:?}",
            src.text.chars().take(120).collect::<String>()
        );
        assert!(src.text.contains("BoldPart"), "粗体文本不应丢失");
        // 乱码判据：RTF 是文本格式，转换结果不该出现替换字符
        assert!(
            !src.text.contains('\u{FFFD}'),
            "转换结果不应含替换字符（说明未被按错误编码解读）"
        );
    }

    /// 输出格式契约：元信息行必须含转换器/来源类型/形态，正文紧随其后。
    /// （元信息是模型判断"这份文本怎么来的"的唯一线索，也是排查转换问题的抓手。）
    #[tokio::test]
    async fn document_output_has_metadata_header_and_body() {
        let (dir, full) = write_temp("fmt.rtf", &minimal_rtf());
        let src = load_document_cached(&dir.to_string_lossy(), &full, "fmt.rtf")
            .await
            .expect("RTF 应能转换");

        let out = format_document_output("fmt.rtf", &src, 0);
        let (head, body) = out.split_once("\n\n").expect("元信息与正文之间应有空行");
        assert!(head.starts_with("[文档] fmt.rtf"), "实际：{head}");
        assert!(head.contains("转换器=anydoc@0.2.4+office-structured1"), "实际：{head}");
        assert!(head.contains("来源类型=office"), "实际：{head}");
        assert!(head.contains("形态=markdown"), "实际：{head}");
        // RTF 无页码 provenance → 不该出现页数
        assert!(!head.contains("页数="), "非分页格式不该有页数，实际：{head}");
        assert!(body.contains("AnyDocConversionProbe"), "正文应含转换后内容");

        // 分页语义与 read 一致：越界 offset 给出明确提示而非空串
        let out2 = format_document_output("fmt.rtf", &src, 999_999);
        assert!(out2.contains("已达文件末尾"), "实际：{out2}");
    }

    /// 上下文注入防护：`read_document` 的结果经 `wrap_suspicious`（与 read 同口径）。
    /// 这里只断言"该函数对正常内容是无损的"，避免误伤正常文档。
    #[tokio::test]
    async fn document_output_survives_injection_wrapper() {
        let (dir, full) = write_temp("inject.rtf", &minimal_rtf());
        let src = load_document_cached(&dir.to_string_lossy(), &full, "inject.rtf")
            .await
            .expect("RTF 应能转换");
        let out = crate::core::security::wrap_suspicious(&format_document_output(
            "inject.rtf", &src, 0,
        ));
        assert!(out.contains("AnyDocConversionProbe"), "正常内容不应被包装破坏");
    }

    /// `read_text` 对二进制文档必须**明确拒绝并引导**，而不是返回 lossy 乱码。
    /// 这是本次修复的核心：旧实现对 `.pptx` 做 `from_utf8_lossy` → 垃圾进上下文。
    #[test]
    fn read_text_refuses_binary_document_with_actionable_hint() {
        let (_dir, full) = write_temp("probe2.rtf", &minimal_rtf());
        let err = read_text(&full, "probe2.rtf", &ReadSpec::default())
            .expect_err("二进制文档不应被 read 直读");
        assert!(
            err.contains("read_document"),
            "错误信息必须指路到 read_document，实际：{err}"
        );
        assert!(err.contains("anydoc"), "应说明用哪个转换器，实际：{err}");
    }

    /// 反向保护：文本类文件仍能用 `read` 正常读取（守卫不能误伤）。
    #[test]
    fn read_text_still_reads_plain_text_files() {
        let (_dir, full) = write_temp("plain.md", "# 标题\n\n普通正文内容，应当可以直读。");
        let out = read_text(&full, "plain.md", &ReadSpec::default()).expect("文本文件应可直读");
        assert!(out.contains("普通正文内容"));
        // 分页语义仍在：offset 超出范围时给出提示
        let out2 = read_text(
            &full,
            "plain.md",
            &ReadSpec {
                offset: 9999,
                ..Default::default()
            },
        )
        .expect("越界 offset 不报错");
        assert!(out2.contains("已达文件末尾"), "实际：{out2}");
    }

    /// 未登记扩展名仍走 lossy 宽容路径（TC-G17 的对应单测）：
    /// `.log` 不在注册表 → `read` 可用（不报"二进制文档"），保持既有行为。
    #[test]
    fn unregistered_extension_is_not_treated_as_document() {
        let (_dir, full) = write_temp("app.log", "line1\nline2\n");
        let out = read_text(&full, "app.log", &ReadSpec::default()).expect("未登记扩展名应可直读");
        assert!(out.contains("line1"));
        assert_eq!(document_converter_label("app.log"), None);
    }
}

// ───────────── 大文档读写：行号渲染 / 章节定位（纯函数单测） ─────────────

#[cfg(test)]
mod big_doc_edit_tests {
    use super::*;

    #[test]
    fn indexed_renderer_output_matches_legacy_renderer() {
        for text in [
            "",
            "a",
            "a\n",
            "a\r\nb\r\n",
            "l1\nl2\nl3\nl4\nl5",
            "\n\n",
            "line\r",
            "长行内容\n第二行\n",
        ] {
            let starts = cache::line_starts(text);
            for (s, e) in [(1usize, 1usize), (1, 100), (2, 4)] {
                for budget in [1usize, 20, 1000] {
                    let legacy =
                        text_ops::render_numbered_lines_with_end(text, s, e, budget);
                    let indexed = text_ops::render_numbered_lines_with_end_indexed(
                        text, &starts, s, e, budget,
                    );
                    assert_eq!(
                        legacy, indexed,
                        "text={text:?} range={s}-{e} budget={budget}"
                    );
                }
            }
        }
    }

    #[test]
    fn render_read_adds_line_numbers_and_eof_hint() {
        let out = render_read("a\nb\nc\n", "x.md", &ReadSpec::default());
        assert!(out.contains("1| a"), "{out}");
        assert!(out.contains("3| c"), "{out}");
        assert!(out.contains("已到文件末尾"), "{out}");
    }

    #[test]
    fn render_read_supports_line_range_and_multi_ranges() {
        let text = "l1\nl2\nl3\nl4\nl5\n";
        let out = render_read(
            text,
            "x.md",
            &ReadSpec {
                start_line: Some(2),
                end_line: Some(3),
                ..Default::default()
            },
        );
        assert!(out.contains("2| l2") && out.contains("3| l3"), "{out}");
        assert!(!out.contains("4| l4"), "区间外不应出现：{out}");

        let out = render_read(
            text,
            "x.md",
            &ReadSpec {
                ranges: vec![(1, 1), (5, 5)],
                ..Default::default()
            },
        );
        assert!(out.contains("第 1-1 行") && out.contains("第 5-5 行"), "{out}");
        assert!(out.contains("1| l1") && out.contains("5| l5"), "{out}");
    }

    #[test]
    fn render_read_warns_large_file_to_use_outline() {
        let text: String = (1..=2500).map(|i| format!("line{i}\n")).collect();
        let out = render_read(&text, "big.md", &ReadSpec::default());
        assert!(out.contains("md_outline"), "大文件应提示先用 md_outline：{out}");
        assert!(out.contains("2500 行") || out.contains("共 2500"), "{out}");
    }

    #[test]
    fn render_read_keeps_legacy_offset_eof_semantics() {
        let out = render_read(
            "abc\n",
            "x.md",
            &ReadSpec {
                offset: 999,
                ..Default::default()
            },
        );
        assert!(out.contains("已达文件末尾"), "{out}");
    }

    /// 构造一个仅用于章节定位的 DocFile（字段均为 pub，无需真实文件）。
    fn doc_with(headings: &[(&str, usize, usize)]) -> crate::core::docagent::DocFile {
        let full_text: String = (1..=20).map(|i| format!("line{i}\n")).collect();
        crate::core::docagent::DocFile {
            rel_path: "doc.md".into(),
            mtime_ms: 0,
            total_lines: 20,
            total_chars: full_text.chars().count(),
            sections: headings
                .iter()
                .enumerate()
                .map(|(i, (h, s, e))| crate::core::docagent::DocSection {
                    id: i,
                    heading: (*h).to_string(),
                    line_start: *s,
                    line_end: *e,
                    text: String::new(),
                })
                .collect(),
            full_text,
            fits_budget: None,
        }
    }

    #[test]
    fn find_doc_section_exact_then_fuzzy_and_reports_ambiguity() {
        let doc = doc_with(&[("安装", 1, 5), ("配置", 6, 10), ("安装说明", 11, 15)]);
        let s = find_doc_section(&doc, "## 安装").expect("去掉 # 前缀后应精确命中");
        assert_eq!(s.line_start, 1);

        let s = find_doc_section(&doc, "配置").expect("精确命中");
        assert_eq!(s.line_start, 6);

        // "安" 同时包含于「安装」与「安装说明」→ 歧义必须报候选，而不是随便挑一个
        let err = find_doc_section(&doc, "安").unwrap_err();
        assert!(err.contains("匹配到") || err.contains("模糊匹配"), "{err}");

        let err = find_doc_section(&doc, "不存在").unwrap_err();
        assert!(err.contains("md_outline"), "未命中应引导看大纲：{err}");
    }

    #[test]
    fn heading_level_counts_atx_hashes() {
        let text = "# a\n### b\n无标题\n####### 7 个井号\n";
        assert_eq!(heading_level_at(text, 1), 1);
        assert_eq!(heading_level_at(text, 2), 3);
        assert_eq!(heading_level_at(text, 3), 0);
        assert_eq!(heading_level_at(text, 4), 0, "超过 6 级不算 ATX 标题");
    }

    /// 回归：模型从 SKILL.md 的相对链接推导出的 `{skill_id}/references/...`
    /// 必须被识别（否则会拼成 `{skill_id}/{skill_id}/references/...` 反复失败）。
    #[test]
    fn split_skill_prefixed_ref_only_accepts_skill_paths() {
        assert_eq!(
            split_skill_prefixed_ref("mermaid/references/timeline.md"),
            Some(("mermaid", "references/timeline.md"))
        );
        assert_eq!(
            split_skill_prefixed_ref("mermaid/SKILL.md"),
            Some(("mermaid", "SKILL.md"))
        );
        // 普通知识库路径不能被误判为技能路径
        assert_eq!(split_skill_prefixed_ref("references/timeline.md"), None);
        assert_eq!(split_skill_prefixed_ref("docs/note.md"), None);
        assert_eq!(split_skill_prefixed_ref("mermaid/other.md"), None);
    }

    /// 带前缀路径失败时，错误信息必须给出可直接照做的正确写法。
    #[test]
    fn skill_ref_hint_explains_prefixed_form() {
        let hint = skill_ref_hint("mermaid/references/timeline.md", "文件不存在".into());
        assert!(hint.contains("references/timeline.md"), "{hint}");
        assert!(hint.contains("不要加") || hint.contains("不受支持"), "{hint}");
        // 无前缀的相对路径仍给「先激活技能」引导
        let hint = skill_ref_hint("references/timeline.md", "文件不存在".into());
        assert!(hint.contains("activate_skill"), "{hint}");
    }
}

#[cfg(test)]
mod file_tool_tests {
    use super::*;

    #[test]
    fn version_footer_is_appended_for_condition_writes() {
        let out = with_version_footer("内容".to_string(), "v1:abc");
        assert!(out.ends_with("[文件版本 v1:abc]\n"), "{out}");
        // 已以换行结束时不额外插入空行间隙错误
        assert!(with_version_footer("内容\n".into(), "v1:abc").contains("[文件版本 v1:abc]"));
    }

    #[test]
    fn dest_resolution_creates_parents_and_rejects_escape_or_mdgo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        let full = resolve_dest_for_create(&root, "nested/deep/new.md", "写入").unwrap();
        assert!(full.ends_with("new.md"), "{}", full.display());
        let parent = full.parent().unwrap();
        assert!(parent.is_dir(), "父目录应被安全创建");
        assert_eq!(
            parent.file_name().unwrap().to_string_lossy(),
            "deep",
            "新文件应落在请求的相对路径下"
        );
        assert!(resolve_dest_for_create(&root, "../escape.md", "写入")
            .unwrap_err()
            .contains("路径越界"));
        assert!(resolve_dest_for_create(&root, ".mdgo/config.yaml", "写入")
            .unwrap_err()
            .contains(".mdgo"));
        // 目标已存在为目录时必须拒绝按文件写入
        std::fs::create_dir(root_dir(&root).join("existing-dir")).unwrap();
        let err = resolve_dest_for_create(&root, "existing-dir", "写入").unwrap_err();
        assert!(err.contains("目录"), "{err}");
    }

    fn root_dir(root: &str) -> PathBuf {
        std::fs::canonicalize(root).unwrap()
    }

    #[test]
    fn directory_creation_is_idempotent_and_empty_dir_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        let (_base, target, created) = resolve_dir_for_create(&root, "docs/sub", "创建目录").unwrap();
        assert!(created, "首次创建应报告新建");
        assert!(target.is_dir());
        let (_base, target2, created2) =
            resolve_dir_for_create(&root, "docs/sub", "创建目录").unwrap();
        assert!(!created2, "已存在目录不应报告新建");
        assert_eq!(target, target2);
        assert!(resolve_dir_for_create(&root, ".mdgo/x", "创建目录")
            .unwrap_err()
            .contains(".mdgo"));
    }

    #[test]
    fn existing_file_resolution_rejects_dirs_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        let base = root_dir(&root);
        std::fs::write(base.join("a.md"), "hello").unwrap();
        std::fs::create_dir(base.join("sub")).unwrap();
        let (full, meta) =
            resolve_existing_file_no_symlink(&root, "a.md", "删除").unwrap();
        assert_eq!(full, base.join("a.md"));
        assert_eq!(meta.len(), 5);
        assert!(resolve_existing_file_no_symlink(&root, "sub", "删除").is_err());
        assert!(resolve_existing_file_no_symlink(&root, "../a.md", "删除")
            .unwrap_err()
            .contains("路径越界"));
        assert!(resolve_existing_file_no_symlink(&root, "missing.md", "删除")
            .unwrap_err()
            .contains("不存在"));
    }

    #[test]
    fn scoped_walk_returns_root_relative_paths_and_honors_depth() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::write(base.join("a.md"), "a").unwrap();
        std::fs::create_dir_all(base.join("sub/deep")).unwrap();
        std::fs::write(base.join("sub/b.md"), "b").unwrap();
        std::fs::write(base.join("sub/deep/c.md"), "c").unwrap();
        let ignore = IgnoreMatcher::new(&[], &[]);

        let mut depth1 = Vec::new();
        walk_dir_scoped(base, "", &ignore, 1, &mut depth1);
        let names1: Vec<&str> = depth1.iter().map(|(p, _)| p.as_str()).collect();
        assert!(names1.contains(&"a.md"));
        assert!(names1.contains(&"sub/"), "目录本身应列出");
        assert!(!names1.contains(&"sub/b.md"), "深度 1 不应进入子目录");

        let mut depth2 = Vec::new();
        walk_dir_scoped(base, "", &ignore, 2, &mut depth2);
        let names2: Vec<&str> = depth2.iter().map(|(p, _)| p.as_str()).collect();
        assert!(names2.contains(&"sub/b.md"));
        assert!(!names2.contains(&"sub/deep/c.md"), "深度 2 不应进入孙目录");
    }

    #[test]
    fn ls_entry_includes_local_created_and_modified_times_for_file_and_dir() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::write(base.join("a.md"), "a").unwrap();
        std::fs::create_dir(base.join("sub")).unwrap();

        let file_line = format_ls_entry(base, "a.md", 1);
        assert!(file_line.contains("a.md  (1 字节"), "{file_line}");
        assert!(file_line.contains("创建="), "{file_line}");
        assert!(file_line.contains("修改="), "{file_line}");
        assert!(!file_line.contains("修改=未知"), "修改时间应可读取：{file_line}");

        let dir_line = format_ls_entry(base, "sub/", 0);
        assert!(dir_line.contains("sub/  (目录"), "{dir_line}");
        assert!(dir_line.contains("创建="), "{dir_line}");
        assert!(dir_line.contains("修改="), "{dir_line}");
        assert!(!dir_line.contains("修改=未知"), "目录修改时间应可读取：{dir_line}");
    }

    #[test]
    fn ls_entry_missing_metadata_degrades_to_unknown_times() {
        let dir = tempfile::tempdir().unwrap();
        let line = format_ls_entry(dir.path(), "gone.md", 0);
        assert!(line.contains("创建=未知"), "{line}");
        assert!(line.contains("修改=未知"), "{line}");
    }

    #[tokio::test]
    async fn move_file_moves_contents_and_refuses_silent_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        std::fs::write(dir.path().join("a.md"), "hello").unwrap();
        let moved = move_file_core(&root, &[], &[], "a.md", "docs/b.md", false, None)
            .await
            .expect("移动应成功");
        assert!(moved.changed);
        assert!(!dir.path().join("a.md").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("docs/b.md")).unwrap(),
            "hello"
        );
        // 目标已存在且未允许覆盖：拒绝，且新目标内容不变
        std::fs::write(dir.path().join("c.md"), "other").unwrap();
        let err = move_file_core(&root, &[], &[], "c.md", "docs/b.md", false, None)
            .await
            .unwrap_err();
        assert!(err.contains("目标已存在"), "{err}");
        assert!(dir.path().join("c.md").exists(), "拒绝时源文件必须保留");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("docs/b.md")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn move_file_expected_version_is_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        std::fs::write(dir.path().join("v.md"), "v1").unwrap();
        let old = cache::content_version(b"v1");
        std::fs::write(dir.path().join("v.md"), "v2").unwrap();
        let err = move_file_core(&root, &[], &[], "v.md", "moved.md", false, Some(&old))
            .await
            .unwrap_err();
        assert!(err.contains("版本冲突"), "{err}");
        assert!(dir.path().join("v.md").exists(), "版本冲突时不得移动");
        assert!(!dir.path().join("moved.md").exists());
        // 新版本可成功
        let current = cache::content_version(b"v2");
        assert!(move_file_core(&root, &[], &[], "v.md", "moved.md", false, Some(&current))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn copy_file_copies_binary_content_and_protects_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        let bytes = [0u8, 1, 2, 255, 10, 13];
        std::fs::write(dir.path().join("doc.bin"), bytes).unwrap();
        let copied = copy_file_core(&root, &[], &[], "doc.bin", "archive/doc-copy.bin", false, None)
            .await
            .expect("复制二进制文件应成功");
        assert!(copied.changed);
        assert_eq!(
            std::fs::read(dir.path().join("archive/doc-copy.bin")).unwrap(),
            bytes
        );
        // 源文件保持不变
        assert_eq!(std::fs::read(dir.path().join("doc.bin")).unwrap(), bytes);
        // 默认不覆盖
        let err = copy_file_core(&root, &[], &[], "doc.bin", "archive/doc-copy.bin", false, None)
            .await
            .unwrap_err();
        assert!(err.contains("目标已存在"), "{err}");
        // overwrite 可按条件覆盖
        let v = cache::content_version(&bytes);
        assert!(copy_file_core(&root, &[], &[], "doc.bin", "archive/doc-copy.bin", true, Some(&v))
            .await
            .is_ok());
        // 同路径复制是无操作
        let same = copy_file_core(&root, &[], &[], "doc.bin", "doc.bin", false, None)
            .await
            .unwrap();
        assert!(!same.changed);
    }

    #[test]
    fn blacklist_guard_blocks_crud_paths_and_honors_negation() {
        let ignored_dirs = vec!["ABC/".to_string()];
        let files = vec!["*.log".to_string(), "!keep.log".to_string()];
        for (path, kind) in [("ABC/x.md", KbPathKind::File), ("ABC", KbPathKind::Dir)] {
            let err = ensure_kb_rel_path_allowed(
                &ignored_dirs,
                &files,
                path,
                kind,
                "读取",
            )
            .expect_err("黑名单目录应被拒绝");
            assert!(err.contains("黑名单"), "{err}");
        }
        assert!(ensure_kb_rel_path_allowed(
            &ignored_dirs,
            &files,
            "ABC/x.md",
            KbPathKind::File,
            "读取"
        )
        .is_err());
        // 文件黑名单：普通 .log 拒绝，被 !keep.log 反向放行的允许
        assert!(ensure_kb_rel_path_allowed(&[], &files, "other.log", KbPathKind::File, "读取").is_err());
        assert!(ensure_kb_rel_path_allowed(&[], &files, "keep.log", KbPathKind::File, "读取").is_ok());
        // 目录黑名单后接 !ABC/：目录及其中文件重新放行
        let allowed_dirs = vec!["ABC/".to_string(), "!ABC/".to_string()];
        assert!(ensure_kb_rel_path_allowed(
            &allowed_dirs,
            &files,
            "ABC/x.md",
            KbPathKind::File,
            "写入"
        )
        .is_ok());
        // 父目录仍被忽略时，不能凭子路径的 ! 规则穿过父目录
        let partially = vec!["ABC/".to_string(), "!ABC/sub/".to_string()];
        assert!(ensure_kb_rel_path_allowed(
            &partially,
            &[],
            "ABC/sub/x.md",
            KbPathKind::File,
            "读取"
        )
        .is_err());
    }

    #[test]
    fn mdgo_is_hard_blocked_for_every_path_kind_even_with_negation() {
        let negated_dirs = vec![".*/".to_string(), "!.mdgo/".to_string(), "!.*/".to_string()];
        let negated_files = vec![".*".to_string(), "!.mdgo".to_string()];
        for (path, kind) in [
            (".mdgo", KbPathKind::Dir),
            (".mdgo/config.yaml", KbPathKind::File),
            ("nested/.MDGO/skills/x.md", KbPathKind::File),
        ] {
            let err = ensure_kb_rel_path_allowed(
                &negated_dirs,
                &negated_files,
                path,
                kind,
                "读取",
            )
            .expect_err(".mdgo 必须硬拒绝");
            assert!(err.contains(".mdgo") || err.contains(".MDGO"), "{err}");
        }
        // 默认隐藏规则 + !.gitignore 反向放行（非 .mdgo）仍可用
        let files = vec![".*".to_string(), "!.gitignore".to_string()];
        assert!(ensure_kb_rel_path_allowed(&[], &files, ".gitignore", KbPathKind::File, "读取").is_ok());
        // 普通隐藏文件仍被默认规则隐藏
        assert!(ensure_kb_rel_path_allowed(&[], &files, ".env", KbPathKind::File, "读取").is_err());
    }

    #[tokio::test]
    async fn move_and_copy_apply_blacklist_and_negation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        std::fs::create_dir_all(dir.path().join("ABC")).unwrap();
        std::fs::write(dir.path().join("ABC/x.md"), "x").unwrap();
        std::fs::write(dir.path().join("root.md"), "r").unwrap();
        let blocked_dirs = vec!["ABC/".to_string()];
        let err = copy_file_core(&root, &blocked_dirs, &[], "ABC/x.md", "copy.md", false, None)
            .await
            .expect_err("黑名单源文件不可复制");
        assert!(err.contains("黑名单"), "{err}");
        assert!(!dir.path().join("copy.md").exists());
        let err = copy_file_core(&root, &blocked_dirs, &[], "root.md", "ABC/copy.md", false, None)
            .await
            .expect_err("黑名单目标目录不可写入");
        assert!(err.contains("黑名单"), "{err}");
        assert!(!dir.path().join("ABC/copy.md").exists());
        let err = move_file_core(&root, &blocked_dirs, &[], "ABC/x.md", "allowed-move.md", false, None)
            .await
            .expect_err("黑名单源目录仍应拒绝移动");
        assert!(err.contains("黑名单"), "{err}");
        // 反向规则 !ABC/ 放行后可以复制
        let allowed_dirs = vec!["ABC/".to_string(), "!ABC/".to_string()];
        let ok = copy_file_core(&root, &allowed_dirs, &[], "ABC/x.md", "allowed.md", false, None)
            .await
            .expect("!ABC/ 应放行复制");
        assert!(ok.changed);
        assert_eq!(std::fs::read_to_string(dir.path().join("allowed.md")).unwrap(), "x");
    }

    #[test]
    fn file_list_cache_is_shared_and_refreshes_after_write_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().to_string();
        std::fs::write(dir.path().join("a.md"), "a").unwrap();
        let first = get_or_refresh_cache(&root, &[], &[]).expect("首次遍历");
        assert!(first.iter().any(|(p, _)| p == "a.md"));
        // 未失效时共享同一快照，不重复遍历/复制
        let second = get_or_refresh_cache(&root, &[], &[]).expect("缓存命中");
        assert!(Arc::ptr_eq(&first, &second));
        std::fs::write(dir.path().join("b.md"), "b").unwrap();
        invalidate_file_list_cache(&root);
        let refreshed = get_or_refresh_cache(&root, &[], &[]).expect("失效后重扫");
        assert!(refreshed.iter().any(|(p, _)| p == "b.md"), "写后失效必须看到新文件");
        invalidate_file_list_cache(&root);
    }

    #[test]
    fn read_text_embeds_version_and_can_be_invalidated_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("v.md");
        std::fs::write(&file, "one").unwrap();
        let out = read_text(&file, "v.md", &ReadSpec::default()).expect("读取应成功");
        let version = cache::content_version(b"one");
        assert!(out.contains(&format!("[文件版本 {version}]")), "{out}");
        // 同长度内容替换（模拟低时间分辨率/ABA）：显式失效路径后必须读到新内容。
        std::fs::write(&file, "two").unwrap();
        cache::invalidate_key_for_file(&file.to_string_lossy());
        let out2 = read_text(&file, "v.md", &ReadSpec::default()).expect("再读应成功");
        assert!(out2.contains("two") && !out2.contains("| one"), "{out2}");
        assert!(out2.contains(&cache::content_version(b"two")));
    }
}

#[cfg(test)]
mod tool_call_bus_tests {
    use super::*;

    #[test]
    fn parallel_same_tool_results_pair_by_call_id_not_arrival_order() {
        let bus = ToolCallBus::new();
        bus.record_call("req", "read", "c1", "a.md", "{}", None);
        bus.record_call("req", "read", "c2", "b.md", "{}", None);
        // 同名工具乱序完成：c2 先回结果，不能配到 c1 的调用卡片上。
        bus.record_result_structured("req", "c2", "read", true, "ok", "result-2", None);
        bus.record_result_structured("req", "c1", "read", true, "ok", "result-1", None);
        let events = bus.drain("req");
        let c1 = events.iter().find(|e| e.kind == "call" && e.call_id == "c1").unwrap();
        let c2 = events.iter().find(|e| e.kind == "call" && e.call_id == "c2").unwrap();
        let r1 = events
            .iter()
            .find(|e| e.kind == "result" && e.result == "result-1")
            .unwrap();
        let r2 = events
            .iter()
            .find(|e| e.kind == "result" && e.result == "result-2")
            .unwrap();
        assert_eq!(r1.call_id, "c1");
        assert_eq!(r1.call_seq, c1.seq, "c1 的结果必须配到 c1 的 call 事件");
        assert_eq!(r2.call_id, "c2");
        assert_eq!(r2.call_seq, c2.seq, "c2 的结果必须配到 c2 的 call 事件");
    }
}
