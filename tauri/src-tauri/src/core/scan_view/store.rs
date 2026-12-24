//! Active in-memory snapshot, single-flight building and the real-time
//! filesystem watcher for the currently open knowledge base only.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
    Arc, Mutex as StdMutex, RwLock,
};
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tokio::sync::mpsc;

use super::creations::{read_kanban_header, LatestCreation};
use super::model::{now_ms, ApplyOutcome, RootIndex};
use super::analytics::{self, DashboardStatsDto};
use super::query::{
    self, DirTreeDto, FileMetaDto, FilePageDto, FileQuery, FileSearchHitDto, RootStatusDto,
    TreeChildDto, TreeChildrenDto, TreeSubtreeDto,
};
use super::scanner;
use super::visibility::ViewVisibilityPolicy;

pub type ChangeCallback = Arc<dyn Fn(ScanChangeEvent) + Send + Sync>;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanChangeEvent {
    pub root_path: String,
    pub generation: u64,
    pub full_resync: bool,
    /// Bounded list of changed relative paths. May be empty when
    /// `full_resync` is true.
    pub changed_paths: Vec<String>,
}


fn apply_ops(
    index: &mut RootIndex,
    ops: &[(String, bool, bool)],
    visibility: &ViewVisibilityPolicy,
) -> (bool, Vec<String>, bool, bool) {
    let mut any_changed = false;
    let mut changed_paths = Vec::new();
    let mut silent_changed = false;
    for (path, upsert, structural) in ops {
        let outcome = if *upsert {
            index.apply_upsert(path, visibility)
        } else {
            index.apply_remove(path)
        };
        log::debug!(
            "[scan_view] apply_op path={} upsert={} structural={} outcome={:?}",
            path, upsert, structural, outcome
        );
        match outcome {
            ApplyOutcome::Changed => {
                any_changed = true;
                if *structural {
                    changed_paths.push(path.clone());
                } else {
                    silent_changed = true;
                }
            }
            ApplyOutcome::Unchanged => {}
            ApplyOutcome::NeedsResync => return (any_changed, changed_paths, silent_changed, true),
        }
    }
    (any_changed, changed_paths, silent_changed, false)
}

struct RootSlot {
    index: Option<RootIndex>,
    state: String,
    error: Option<String>,
    needs_resync: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FsEventKind {
    /// File/folder created externally: structural change, refresh UI tree.
    UpsertStructural,
    /// Content/metadata modification: update snapshot silently, no UI tree refresh.
    UpsertSilent,
    Remove,
    /// Rename or watcher overflow/unknown event: full rebuild required.
    Resync,
}

#[derive(Debug)]
struct FsEvent {
    path: String,
    kind: FsEventKind,
}

fn send_fs_event(tx: &mpsc::Sender<FsEvent>, overflow: &AtomicBool, event: FsEvent) {
    if tx.try_send(event).is_err() {
        overflow.store(true, AtomicOrdering::Release);
    }
}

struct RootScanState {
    key: String,
    root_path: PathBuf,
    data: RwLock<RootSlot>,
    /// Serializes initial build, forced rebuild and watcher patches for this
    /// root only. Other roots are completely independent.
    mutation: tokio::sync::Mutex<()>,
    watcher: StdMutex<Option<RecommendedWatcher>>,
    worker: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    active: AtomicBool,
    worker_epoch: AtomicU64,
    visibility: StdMutex<ViewVisibilityPolicy>,
    watcher_start: tokio::sync::Mutex<()>,
    /// 串行化懒分类（读看板文件头），避免同一候选在并发查询中被重复读取。
    creations_gate: tokio::sync::Mutex<()>,
}

impl RootScanState {
    fn new(key: String, root_path: PathBuf) -> Self {
        Self {
            key,
            root_path,
            data: RwLock::new(RootSlot {
                index: None,
                state: "idle".to_string(),
                error: None,
                needs_resync: false,
            }),
            mutation: tokio::sync::Mutex::new(()),
            watcher: StdMutex::new(None),
            worker: StdMutex::new(None),
            active: AtomicBool::new(true),
            worker_epoch: AtomicU64::new(0),
            visibility: StdMutex::new(ViewVisibilityPolicy::new()),
            watcher_start: tokio::sync::Mutex::new(()),
            creations_gate: tokio::sync::Mutex::new(()),
        }
    }

    fn stop_background(&self) {
        self.active.store(false, AtomicOrdering::Release);
        self.stop_watcher_only();
    }

    fn stop_watcher_only(&self) {
        if let Ok(mut watcher) = self.watcher.lock() {
            *watcher = None;
        }
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(handle) = worker.take() {
                handle.abort();
            }
        }
        self.worker_epoch.fetch_add(1, AtomicOrdering::AcqRel);
    }
}

pub struct ScanService {
    /// Only the currently open knowledge base is watched and kept in memory.
    /// Switching roots stops the previous watcher and drops its snapshot.
    active: StdMutex<Option<Arc<RootScanState>>>,
    on_change: StdMutex<Option<ChangeCallback>>,
}

impl ScanService {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            active: StdMutex::new(None),
            on_change: StdMutex::new(None),
        })
    }

    pub fn set_on_change(&self, callback: ChangeCallback) {
        if let Ok(mut slot) = self.on_change.lock() {
            *slot = Some(callback);
        }
    }

    /// Stop the active root watcher and drop its in-memory snapshot. Used when
    /// the user switches knowledge bases: the old library must no longer be
    /// observed or retained in memory.
    pub fn reset_active(&self) {
        log::debug!("[scan_view] reset_active 请求");
        if let Ok(mut guard) = self.active.lock() {
            if let Some(state) = guard.take() {
                state.stop_background();
                log::info!("[scan_view] 主动重置活动根目录监听: {}", state.key);
            } else {
                log::debug!("[scan_view] reset_active: 当前没有活动根目录");
            }
        }
    }

    pub fn set_visibility_rules(
        self: &Arc<Self>,
        root_path: &str,
        dir_rules: &[String],
        file_rules: &[String],
    ) -> Result<(), String> {
        log::debug!(
            "[scan_view] set_visibility_rules root={} dir_rules={} file_rules={}",
            root_path, dir_rules.len(), file_rules.len()
        );
        let canon = fs::canonicalize(root_path)
            .map_err(|e| format!("知识库根目录不存在或不可访问: {} ({})", root_path, e))?;
        let key = Self::canonical_key(&canon);
        let state = {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = guard.as_ref() {
                if state.key != key {
                    log::debug!(
                        "[scan_view] set_visibility_rules 忽略过期根请求: request={} active={}",
                        key, state.key
                    );
                    return Err("当前活动知识库不是该根目录".to_string());
                }
                state.clone()
            } else {
                let state = Arc::new(RootScanState::new(key, canon));
                *guard = Some(state.clone());
                state
            }
        };
        let policy = ViewVisibilityPolicy::from_rules(dir_rules, file_rules);
        if let Ok(mut guard) = state.visibility.lock() {
            *guard = policy;
        }
        if let Ok(mut slot) = state.data.write() {
            slot.needs_resync = true;
        }
        log::debug!("[scan_view] 可见性规则已应用 root={}，标记 needs_resync=true", state.key);
        Ok(())
    }

    fn emit_state_change(&self, state: &Arc<RootScanState>, event: ScanChangeEvent) {
        if state.active.load(AtomicOrdering::Acquire) {
            self.emit_change(event);
        }
    }

    fn emit_change(&self, event: ScanChangeEvent) {
        let callback = self
            .on_change
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(callback) = callback {
            callback(event);
        }
    }

    fn canonical_key(root_path: &Path) -> String {
        root_path.to_string_lossy().to_string()
    }

    fn get_or_create_state(
        self: &Arc<Self>,
        canon: &Path,
    ) -> Arc<RootScanState> {
        let key = Self::canonical_key(canon);
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_ref() {
            if state.key == key {
                log::debug!("[scan_view] 复用活动根快照 state={}", state.key);
                return state.clone();
            }
            state.stop_background();
            log::info!("[scan_view] 切换知识库，停止旧根目录监听: {}", state.key);
            log::debug!("[scan_view] 切换活动根: {} -> {}", state.key, key);
        }
        let state = Arc::new(RootScanState::new(key.clone(), canon.to_path_buf()));
        *guard = Some(state.clone());
        log::debug!("[scan_view] 创建新活动根快照 state={}", state.key);
        state
    }

    fn lookup_state(&self, root_path: &str) -> Option<Arc<RootScanState>> {
        let state = self
            .active
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned())?;
        if state.key == root_path {
            return Some(state);
        }
        let canon = fs::canonicalize(root_path).ok()?;
        let key = Self::canonical_key(&canon);
        (state.key == key).then_some(state)
    }

    /// Ensure a snapshot exists for `root_path`. Concurrent callers share one
    /// scan; a forced refresh that arrives while/just after another refresh
    /// completed is coalesced by comparing the observed generation.
    pub async fn ensure(
        self: &Arc<Self>,
        root_path: &str,
        force: bool,
    ) -> Result<RootStatusDto, String> {
        log::debug!(
            "[scan_view] ensure 入口 root={} force={}",
            root_path, force
        );
        let canon = fs::canonicalize(root_path)
            .map_err(|e| format!("知识库根目录不存在或不可访问: {} ({})", root_path, e))?;
        if !canon.is_dir() {
            return Err(format!("知识库根路径不是目录: {}", root_path));
        }
        let state = self.get_or_create_state(&canon);
        self.ensure_state(state, force).await
    }

    /// 只读/刷新已经存在的当前活动根；绝不创建新根或切换 active root。
    ///
    /// Dashboard 的快捷面板读路径使用它，避免切库后滞后的旧库请求把全局
    /// ScanService 活动根切回旧库。浅比较由 `lookup_state` 完成，切换竞态由
    /// `ensure_state` 内的 `state.active` 检查兜底。
    pub async fn ensure_if_active(
        self: &Arc<Self>,
        root_path: &str,
        force: bool,
    ) -> Result<RootStatusDto, String> {
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "当前活动知识库快照不存在，请先完成 Dashboard 扫描".to_string())?;
        self.ensure_state(state, force).await
    }

    async fn ensure_state(
        self: &Arc<Self>,
        state: Arc<RootScanState>,
        force: bool,
    ) -> Result<RootStatusDto, String> {
        self.start_watcher_if_needed(&state).await;
        let _guard = state.mutation.lock().await;
        if !state.active.load(AtomicOrdering::Acquire) {
            log::debug!("[scan_view] ensure 放弃：state 已非活动根 root={}", state.key);
            return Err("知识库已切换或刷新已取消".to_string());
        }
        if force {
            // Force refresh is also the recovery path when the OS watcher has
            // silently stopped (e.g. Windows ReadDirectoryChangesW overflow).
            // Recreate it so future incremental updates resume.
            state.stop_watcher_only();
            self.start_watcher_if_needed(&state).await;
            log::debug!("[scan_view] force=true：已请求重建 Watcher root={}", state.key);
            if !state.active.load(AtomicOrdering::Acquire) {
                return Err("知识库已切换或刷新已取消".to_string());
            }
        }
        {
            let Ok(slot) = state.data.read() else {
                return Err("快照状态锁异常".into());
            };
            if let Some(index) = slot.index.as_ref() {
                if !slot.needs_resync && !force {
                    log::debug!(
                        "[scan_view] ensure 复用已有快照 root={} generation={} state={} files={}",
                        state.key, index.generation, slot.state, index.stats().total_files
                    );
                    return Ok(RootStatusDto::from_index(index, &slot.state));
                }
            }
        }
        log::debug!(
            "[scan_view] ensure 触发重建 root={} force={} needs_resync={}",
            state.key,
            force,
            state.data.read().map(|slot| slot.needs_resync).unwrap_or(true)
        );
        if let Ok(mut slot) = state.data.write() {
            slot.state = "building".to_string();
            slot.error = None;
        }
        self.rebuild_locked(&state, force).await?;
        if !state.active.load(AtomicOrdering::Acquire) {
            return Err("知识库已切换或刷新已取消".to_string());
        }
        let slot = state
            .data
            .read()
            .map_err(|_| "快照状态锁异常".to_string())?;
        index_status_from_slot(&slot)
    }

    async fn rebuild_locked(
        self: &Arc<Self>,
        state: &Arc<RootScanState>,
        reset_kanban_results: bool,
    ) -> Result<u64, String> {
        // 分类读取与快照重建互斥：保证重建前抓取的 previous_kanban 已包含所有已完成
        // 的分类，也让 force 重建不会允许重建前的在途结果回写到新快照。
        let _creations_guard = state.creations_gate.lock().await;
        let next_generation = state
            .data
            .read()
            .ok()
            .and_then(|slot| slot.index.as_ref().map(|index| index.generation))
            .unwrap_or(0)
            .wrapping_add(1);
        // 显式 force（顶部刷新按钮）丢弃看板分类结果，下一查询按当前快照重新读文件头；
        // watcher 重建沿用同一文件版本的分类，避免无谓重读全部 Markdown。
        let previous_kanban = if reset_kanban_results {
            None
        } else {
            state
                .data
                .read()
                .ok()
                .and_then(|slot| slot.index.as_ref().map(|index| index.kanban_results_snapshot()))
        };
        log::debug!(
            "[scan_view] rebuild 开始 root={} generation={}",
            state.key, next_generation
        );
        let root = state.root_path.clone();
        let visibility = state
            .visibility
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| ViewVisibilityPolicy::new());
        let result = match tokio::task::spawn_blocking(move || {
            scanner::scan_root(&root, next_generation, &visibility)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => {
                let message = format!("扫描任务执行失败: {}", error);
                if let Ok(mut slot) = state.data.write() {
                    slot.state = if slot.index.is_some() {
                        "degraded".to_string()
                    } else {
                        "error".to_string()
                    };
                    slot.error = Some(message.clone());
                    slot.needs_resync = true;
                }
                log::debug!("[scan_view] rebuild panic/cancel root={}: {}", state.key, message);
                return Err(message);
            }
        };

        match result {
            Ok(mut index) => {
                if let Some(previous) = previous_kanban.as_ref() {
                    index.carry_kanban_results_from(previous);
                }
                let generation = index.generation;
                let files = index.stats().total_files;
                let folders = index.stats().total_folders;
                let bytes = index.stats().total_size_bytes;
                if let Ok(mut slot) = state.data.write() {
                    slot.index = Some(index);
                    slot.state = "ready".to_string();
                    slot.error = None;
                    slot.needs_resync = false;
                }
                log::debug!(
                    "[scan_view] rebuild 成功 root={} generation={} files={} folders={} bytes={}",
                    state.key, generation, files, folders, bytes
                );
                Ok(generation)
            }
            Err(error) => {
                log::debug!("[scan_view] rebuild 失败 root={}: {}", state.key, error);
                if let Ok(mut slot) = state.data.write() {
                    slot.state = if slot.index.is_some() {
                        "degraded".to_string()
                    } else {
                        "error".to_string()
                    };
                    slot.error = Some(error.clone());
                    slot.needs_resync = true;
                }
                Err(error)
            }
        }
    }

    async fn start_watcher_if_needed(self: &Arc<Self>, state: &Arc<RootScanState>) {
        let _start_guard = state.watcher_start.lock().await;
        if !state.active.load(AtomicOrdering::Acquire) {
            log::debug!("[scan_view] watcher 跳过：state 已非活动根 {}", state.key);
            return;
        }
        if state
            .worker
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
        {
            log::debug!("[scan_view] watcher 已存在，跳过启动 root={}", state.key);
            return;
        }
        log::debug!("[scan_view] 准备创建 Watcher root={}", state.key);
        let root = state.root_path.clone();
        let (tx, mut rx) = mpsc::channel::<FsEvent>(4096);
        let overflow = Arc::new(AtomicBool::new(false));
        let overflow_cb = Arc::clone(&overflow);
        let root_for_cb = root.clone();
        let root_norm = {
            let s = root_for_cb.to_string_lossy().replace('\\', "/");
            let s = s.strip_prefix("//?/").unwrap_or(&s);
            s.trim_end_matches('/').to_string()
        };
        let event_handler = move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else {
                send_fs_event(&tx, &overflow_cb, FsEvent {
                    path: String::new(),
                    kind: FsEventKind::Resync,
                });
                return;
            };
            let unknown_event = matches!(&event.kind, EventKind::Any | EventKind::Other);
            if unknown_event {
                send_fs_event(&tx, &overflow_cb, FsEvent {
                    path: String::new(),
                    kind: FsEventKind::Resync,
                });
                return;
            }
            let kind = match &event.kind {
                EventKind::Remove(_) => FsEventKind::Remove,
                EventKind::Create(_) => FsEventKind::UpsertStructural,
                EventKind::Modify(notify::event::ModifyKind::Name(_)) => FsEventKind::Resync,
                EventKind::Modify(notify::event::ModifyKind::Data(_))
                | EventKind::Modify(notify::event::ModifyKind::Metadata(_))
                | EventKind::Modify(notify::event::ModifyKind::Any)
                | EventKind::Modify(notify::event::ModifyKind::Other) => FsEventKind::UpsertSilent,
                EventKind::Access(_) => return,
                _ => FsEventKind::UpsertSilent,
            };
            let mut sent = 0usize;
            let mut had_in_root = false;
            for abs_path in &event.paths {
                let abs_norm = abs_path.to_string_lossy().replace('\\', "/");
                let abs_norm = abs_norm.strip_prefix("//?/").unwrap_or(&abs_norm);
                let rel = if cfg!(windows) {
                    let root_lower = root_norm.to_lowercase();
                    let abs_lower = abs_norm.to_lowercase();
                    if abs_lower == root_lower {
                        String::new()
                    } else if abs_lower.starts_with(&(root_lower.clone() + "/")) {
                        abs_norm[root_norm.len() + 1..].to_string()
                    } else {
                        continue;
                    }
                } else if let Some(rest) = abs_norm.strip_prefix(&(root_norm.clone() + "/")) {
                    rest.to_string()
                } else {
                    continue;
                };
                let rel = rel.trim_matches('/').to_string();
                if !rel.is_empty() {
                    had_in_root = true;
                }
                if rel.is_empty()
                    || rel
                        .split('/')
                        .any(|part| part.eq_ignore_ascii_case(".mdgo"))
                {
                    continue;
                }
                send_fs_event(&tx, &overflow_cb, FsEvent {
                    path: rel,
                    kind,
                });
                sent += 1;
            }
            if sent == 0 && !had_in_root && kind == FsEventKind::Resync {
                send_fs_event(&tx, &overflow_cb, FsEvent {
                    path: String::new(),
                    kind: FsEventKind::Resync,
                });
            }
        };
        let mut watcher = match notify::recommended_watcher(event_handler) {
            Ok(w) => w,
            Err(error) => {
                log::error!("[scan_view] 创建 watcher 失败 ({}): {}", root.display(), error);
                return;
            }
        };
        if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
            log::error!("[scan_view] 监听根目录失败 ({}): {}", root.display(), error);
            log::debug!("[scan_view] Watcher 启动失败，保留现有快照，等待 force refresh 重试 root={}", state.key);
            return;
        }
        log::debug!("[scan_view] Watcher 已开始监听 root={}", state.key);
        if let Ok(mut slot) = state.watcher.lock() {
            *slot = Some(watcher);
        }
        if !state.active.load(AtomicOrdering::Acquire) {
            if let Ok(mut slot) = state.watcher.lock() {
                *slot = None;
            }
            return;
        }

        let service = Arc::clone(self);
        let task_state = Arc::clone(state);
        let overflow_worker = Arc::clone(&overflow);
        let worker_epoch = state.worker_epoch.fetch_add(1, AtomicOrdering::AcqRel) + 1;
        log::debug!(
            "[scan_view] watcher worker 启动 root={} epoch={}",
            state.key, worker_epoch
        );
        let handle = tokio::spawn(async move {
            loop {
                let Some(first) = rx.recv().await else {
                    break;
                };
                let mut events = vec![first];
                let deadline = tokio::time::Instant::now() + Duration::from_millis(120);
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match tokio::time::timeout(deadline - now, rx.recv()).await {
                        Ok(Some(event)) => {
                            events.push(event);
                            if events.len() >= 4096 {
                                events.push(FsEvent {
                                    path: String::new(),
                                    kind: FsEventKind::Resync,
                                });
                                break;
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                if overflow_worker.swap(false, AtomicOrdering::AcqRel) {
                    log::debug!(
                        "[scan_view] watcher 事件队列溢出，追加 hard Resync root={}",
                        task_state.key
                    );
                    events.push(FsEvent {
                        path: String::new(),
                        kind: FsEventKind::Resync,
                    });
                }
                if !task_state.active.load(AtomicOrdering::Acquire) {
                    log::debug!("[scan_view] watcher worker 检测到非活动根，退出 root={}", task_state.key);
                    break;
                }
                if let Err(error) = service.apply_batch(&task_state, events).await {
                    log::warn!(
                        "[scan_view] 应用文件变更失败 ({}): {}",
                        task_state.root_path.display(),
                        error
                    );
                }
            }
            if let Ok(mut worker) = task_state.worker.lock() {
                if task_state.worker_epoch.load(AtomicOrdering::Acquire) == worker_epoch {
                    *worker = None;
                }
            }
            log::debug!(
                "[scan_view] watcher worker 退出 root={} epoch={}",
                task_state.key, worker_epoch
            );
        });
        if let Ok(mut slot) = state.worker.lock() {
            *slot = Some(handle);
        }
        log::debug!(
            "[scan_view] watcher 启动完成 root={} epoch={}",
            state.key, worker_epoch
        );
    }

    async fn apply_batch(
        self: &Arc<Self>,
        state: &Arc<RootScanState>,
        events: Vec<FsEvent>,
    ) -> Result<(), String> {
        let batch_summary: Vec<String> = events
            .iter()
            .take(20)
            .map(|event| format!("{:?}:{}", event.kind, event.path))
            .collect();
        log::debug!(
            "[scan_view] apply_batch 入口 root={} events={} first={:?}",
            state.key, events.len(), batch_summary
        );
        let _guard = state.mutation.lock().await;
        if !state.active.load(AtomicOrdering::Acquire) {
            log::debug!("[scan_view] apply_batch 跳过：state 非活动根 root={}", state.key);
            return Ok(());
        }
        let pending_full_resync = state
            .data
            .read()
            .map(|slot| slot.needs_resync)
            .unwrap_or(true);
        if pending_full_resync {
            log::debug!("[scan_view] apply_batch 因 needs_resync 先重建 root={}", state.key);
            let generation = self.rebuild_locked(state, false).await?;
            self.emit_state_change(state, ScanChangeEvent {
                root_path: state.key.clone(),
                generation,
                full_resync: true,
                changed_paths: Vec::new(),
            });
            log::debug!(
                "[scan_view] apply_batch needs_resync 重建后发送 fullResync root={} generation={}",
                state.key, generation
            );
            return Ok(());
        }
        let visibility = state
            .visibility
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| ViewVisibilityPolicy::new());
        let mut resync_paths: Vec<String> = Vec::new();
        let mut resync = false;
        let mut hard_resync = false;
        let mut non_resync_events: Vec<FsEvent> = Vec::new();
        for event in events {
            if event.kind == FsEventKind::Resync {
                if event.path.is_empty() {
                    hard_resync = true;
                } else {
                    resync_paths.push(event.path);
                }
            } else {
                non_resync_events.push(event);
            }
        }
        log::debug!(
            "[scan_view] apply_batch 分类 root={} hard_resync={} rename_paths={} non_resync={}",
            state.key, hard_resync, resync_paths.len(), non_resync_events.len()
        );
        let mut ops: Vec<(String, bool, bool)> = Vec::new();
        // `notify` reports an atomic save (write temp + rename over target) as a
        // rename event. Distinguish it from a real tree rename:
        // - only hidden/temp paths changed -> ignore;
        // - exactly one visible path that already exists as a tracked file ->
        //   content replacement, apply silently;
        // - a visible file old+new pair -> remove old + upsert new;
        // - directory/ambiguous renames -> structural full rebuild.
        if hard_resync {
            log::debug!("[scan_view] apply_batch 收到 hard_resync(root级/队列溢出)，走全量重建 root={}", state.key);
            resync = true;
            resync_paths.clear();
        } else if !resync_paths.is_empty() {
            resync_paths.sort();
            resync_paths.dedup();
            let mut visible_paths = Vec::new();
            let mut tracked_visible = Vec::new();
            if let Ok(slot) = state.data.read() {
                if let Some(index) = slot.index.as_ref() {
                    for path in &resync_paths {
                        if visibility.allows(path, false) {
                            visible_paths.push(path.clone());
                            if index.file_id(path).is_some() {
                                tracked_visible.push(path.clone());
                            }
                        }
                    }
                }
            }
            if visible_paths.is_empty() {
                log::debug!("[scan_view] apply_batch 仅隐藏/临时路径 rename，忽略该 rename root={}", state.key);
                // A hidden/temporary-only rename is not an observable tree
                // change, but other events in this same batch must still apply.
            } else if visible_paths.len() == 1
                && tracked_visible.len() == 1
                && state.root_path.join(&visible_paths[0]).is_file()
            {
                log::debug!(
                    "[scan_view] apply_batch 判定为原子保存/内容替换，仅 silent upsert path={}",
                    visible_paths[0]
                );
                ops.push((visible_paths.remove(0), true, false));
            } else if visible_paths.len() == 2
                && tracked_visible.len() == 1
                && !state.root_path.join(&tracked_visible[0]).exists()
            {
                // A visible file rename reported as old+new paths can be applied
                // incrementally as remove old + upsert new. Directory renames and
                // ambiguous rename modes still use the safe full rebuild.
                let old_path = tracked_visible[0].clone();
                let new_path = visible_paths
                    .iter()
                    .find(|path| **path != old_path)
                    .cloned()
                    .unwrap_or_default();
                if !new_path.is_empty()
                    && state.root_path.join(&new_path).is_file()
                    && !state.root_path.join(&old_path).is_dir()
                {
                    log::debug!(
                        "[scan_view] apply_batch 判定为文件 rename 增量: {} -> {}",
                        old_path, new_path
                    );
                    ops.push((old_path, false, true));
                    ops.push((new_path, true, true));
                } else {
                    log::debug!("[scan_view] apply_batch rename 无法增量判定，回退全量重建 root={}", state.key);
                    resync = true;
                    resync_paths = visible_paths;
                }
            } else {
                log::debug!(
                    "[scan_view] apply_batch rename 涉及目录/多路径/覆盖，回退全量重建 root={} visible={:?}",
                    state.key, visible_paths
                );
                resync = true;
                resync_paths = visible_paths;
            }
        }
        let mut op_index: HashMap<String, usize> = HashMap::new();
        if !resync {
            for event in &non_resync_events {
                if event.path.is_empty() {
                    log::debug!("[scan_view] apply_batch 收到空路径非 Resync 事件，升级为重建 root={}", state.key);
                    resync = true;
                    break;
                }
                let (upsert, structural) = match event.kind {
                    FsEventKind::UpsertStructural => (true, true),
                    FsEventKind::UpsertSilent => (true, false),
                    FsEventKind::Remove => {
                        // A remove event may be applied after the path was
                        // recreated. Re-stat at apply time (idempotent).
                        (state.root_path.join(&event.path).exists(), true)
                    }
                    FsEventKind::Resync => {
                        resync = true;
                        break;
                    }
                };
                let path = event.path.clone();
                if let Some(&idx) = op_index.get(&path) {
                    ops[idx].1 = upsert;
                    ops[idx].2 |= structural;
                } else {
                    op_index.insert(path.clone(), ops.len());
                    ops.push((path, upsert, structural));
                }
            }
        }
        if resync {
            log::debug!(
                "[scan_view] apply_batch 开始全量重建 root={} hard_resync={} paths={}",
                state.key, hard_resync, resync_paths.len()
            );
            let generation = self.rebuild_locked(state, false).await?;
            // A full rebuild also consumes non-resync events from the same
            // batch. Include their structural paths so the UI reconciles every
            // affected directory (not only the rename paths).
            if !hard_resync {
                for event in &non_resync_events {
                    if matches!(
                        event.kind,
                        FsEventKind::UpsertStructural | FsEventKind::Remove
                    ) && visibility.allows(&event.path, false)
                    {
                        resync_paths.push(event.path.clone());
                    }
                }
            }
            resync_paths.sort();
            resync_paths.dedup();
            if resync_paths.len() > 200 {
                // A truncated list can no longer locate every affected UI
                // directory; ask the frontend for a full visible reconcile.
                resync_paths.clear();
            }
            let changed_count = resync_paths.len();
            self.emit_state_change(state, ScanChangeEvent {
                root_path: state.key.clone(),
                generation,
                full_resync: true,
                changed_paths: resync_paths,
            });
            log::debug!(
                "[scan_view] apply_batch 全量重建完成并发送 fullResync root={} generation={} changed_paths={}",
                state.key, generation, changed_count
            );
            return Ok(());
        }

        let mut changed_paths = Vec::new();
        let needs_resync: bool;
        let mut new_generation = None;
        // Multi-event and structural batches are applied to a candidate copy
        // and committed atomically. A single silent content/mtime update is
        // the hot path and can safely be applied in place (the model only
        // mutates after all fallible lookups for that path succeed).
        let use_candidate = ops.len() > 1 || ops.iter().any(|(_, _, structural)| *structural);
        log::debug!(
            "[scan_view] apply_batch 增量应用 root={} ops={} use_candidate={} structural={}",
            state.key,
            ops.len(),
            use_candidate,
            ops.iter().any(|(_, _, structural)| *structural)
        );
        {
            let mut slot = state
                .data
                .write()
                .map_err(|_| "快照状态锁异常".to_string())?;
            if use_candidate {
                if let Some(index) = slot.index.as_ref() {
                    let mut candidate = index.clone();
                    let (any, changed, silent, needs) = apply_ops(&mut candidate, &ops, &visibility);
                    changed_paths = changed;
                    let _ = silent;
                    needs_resync = needs;
                    if !needs_resync && any {
                        let generation = candidate.generation.wrapping_add(1);
                        candidate.generation = generation;
                        candidate.scan_time_ms = now_ms();
                        slot.index = Some(candidate);
                        slot.state = "ready".to_string();
                        new_generation = Some(generation);
                    }
                } else {
                    needs_resync = true;
                }
            } else if let Some(index) = slot.index.as_mut() {
                let (any, changed, silent, needs) = apply_ops(index, &ops, &visibility);
                changed_paths = changed;
                let _ = silent;
                needs_resync = needs;
                if !needs_resync && any {
                    let generation = index.generation.wrapping_add(1);
                    index.generation = generation;
                    index.scan_time_ms = now_ms();
                    slot.state = "ready".to_string();
                    new_generation = Some(generation);
                }
            } else {
                needs_resync = true;
            }
            if needs_resync || slot.index.is_none() {
                slot.needs_resync = true;
            }
        }
        if needs_resync {
            log::debug!(
                "[scan_view] apply_batch 增量应用返回 NeedsResync，回退全量重建 root={}",
                state.key
            );
            let generation = self.rebuild_locked(state, false).await?;
            self.emit_state_change(state, ScanChangeEvent {
                root_path: state.key.clone(),
                generation,
                full_resync: true,
                changed_paths: Vec::new(),
            });
            log::debug!(
                "[scan_view] apply_batch NeedsResync 重建完成 root={} generation={}",
                state.key, generation
            );
            return Ok(());
        }
        if let Some(generation) = new_generation {
            if changed_paths.is_empty() {
                log::debug!(
                    "[scan_view] apply_batch 仅内容/mtime 变化，快照静默更新且不发送 UI 事件 root={} generation={}",
                    state.key, generation
                );
                // Content-only modifications keep the snapshot fresh but never
                // trigger a left tree re-render.
                return Ok(());
            }
            changed_paths.sort();
            changed_paths.dedup();
            if changed_paths.len() > 200 {
                log::debug!(
                    "[scan_view] apply_batch 变更路径超过200，改发全量对账 root={} generation={}",
                    state.key, generation
                );
                changed_paths.clear();
                self.emit_state_change(state, ScanChangeEvent {
                    root_path: state.key.clone(),
                    generation,
                    full_resync: true,
                    changed_paths,
                });
                return Ok(());
            }
            self.emit_state_change(state, ScanChangeEvent {
                root_path: state.key.clone(),
                generation,
                full_resync: false,
                changed_paths,
            });
            log::debug!(
                "[scan_view] apply_batch 增量提交完成并发送 UI 事件 root={} generation={}",
                state.key, generation
            );
        } else {
            log::debug!("[scan_view] apply_batch 无可见快照变化 root={}", state.key);
        }
        Ok(())
    }

    pub fn tree_children(
        &self,
        root_path: &str,
        dir_path: Option<&str>,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<TreeChildrenDto, String> {
        log::debug!(
            "[scan_view] tree_children root={} dir={:?} offset={:?} limit={:?}",
            root_path, dir_path, offset, limit
        );
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        query::tree_children(index, dir_path, offset, limit)
    }

    pub fn query_files(&self, root_path: &str, query: &FileQuery) -> Result<FilePageDto, String> {
        log::debug!(
            "[scan_view] query_files root={} sort={:?} keyword={:?} dir={:?} offset={:?} limit={:?}",
            root_path, query.sort_by, query.keyword, query.dir_path, query.offset, query.limit
        );
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        query::query_files(index, query)
    }

    pub fn search_files(
        &self,
        root_path: &str,
        keyword: &str,
        limit: Option<usize>,
    ) -> Result<Vec<FileSearchHitDto>, String> {
        log::debug!(
            "[scan_view] search_files root={} keyword={:?} limit={:?}",
            root_path, keyword, limit
        );
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        Ok(query::search_files(index, keyword, limit))
    }

    pub fn file_metas(
        &self,
        root_path: &str,
        paths: &[String],
    ) -> Result<Vec<FileMetaDto>, String> {
        log::debug!(
            "[scan_view] file_metas root={} count={}",
            root_path, paths.len()
        );
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        Ok(query::file_metas(index, paths))
    }

    pub fn tree_subtree(
        &self,
        root_path: &str,
        dir_path: Option<&str>,
        max_depth: Option<usize>,
    ) -> Result<TreeSubtreeDto, String> {
        log::debug!(
            "[scan_view] tree_subtree root={} dir={:?} max_depth={:?}",
            root_path, dir_path, max_depth
        );
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        query::tree_subtree(index, dir_path, max_depth)
    }

    pub fn directory_tree(&self, root_path: &str) -> Result<DirTreeDto, String> {
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        query::directory_tree(index)
    }

    pub fn pick_random_file(
        &self,
        root_path: &str,
        dir_path: Option<&str>,
        extensions: Option<&[String]>,
        exclude_dirs: Option<&[String]>,
        seed: u64,
    ) -> Result<Option<TreeChildDto>, String> {
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        query::pick_random_file(index, dir_path, extensions, exclude_dirs, seed)
    }

    pub fn status(&self, root_path: &str) -> Result<RootStatusDto, String> {
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        index_status_from_slot(&slot)
    }

    pub fn snapshot_generation(&self, root_path: &str) -> Option<u64> {
        let state = self.lookup_state(root_path)?;
        let slot = state.data.read().ok()?;
        slot.index.as_ref().map(|i| i.generation)
    }

    pub fn dashboard_stats(&self, root_path: &str) -> Result<DashboardStatsDto, String> {
        log::debug!("[scan_view] dashboard_stats root={}", root_path);
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        Ok(analytics::dashboard_stats(index))
    }

    pub fn mtime_date_counts(
        &self,
        root_path: &str,
    ) -> Result<std::collections::BTreeMap<String, u64>, String> {
        log::debug!("[scan_view] mtime_date_counts root={}", root_path);
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let slot = state.data.read().map_err(|_| "快照状态锁异常".to_string())?;
        let index = slot
            .index
            .as_ref()
            .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
        Ok(analytics::mtime_date_counts(index))
    }

    /// Dashboard「最新类型文档」查询。
    ///
    /// 五类扩展名结果直接来自 RootIndex 增量索引；只有顶部待分类 Markdown 可能改变
    /// “最新看板”时才读取文件头。所有查询串行通过每根的 creations_gate，保证同一
    /// 文件版本在一次快照内最多读取一次（force 重建会清空结果并重新分类）。
    pub async fn latest_creations(
        &self,
        root_path: &str,
    ) -> Result<Vec<LatestCreation>, String> {
        let state = self
            .lookup_state(root_path)
            .ok_or_else(|| "快照服务未找到该根目录，请先调用 scan_ensure_root".to_string())?;
        let _classification_guard = state.creations_gate.lock().await;
        loop {
            let candidate = {
                let mut slot = state.data.write().map_err(|_| "快照状态锁异常".to_string())?;
                if slot.index.is_none() {
                    return Err(slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()));
                }
                let index = slot.index.as_mut().expect("snapshot checked above");
                let Some(candidate) = index.next_kanban_candidate() else {
                    return Ok(index.latest_creations());
                };
                if let Some(verdict) = index.cached_kanban_verdict(&candidate) {
                    let _ = index.apply_kanban_verdict(&candidate, verdict);
                    continue;
                }
                candidate
            };
            let abs_path = state.root_path.join(&candidate.rel_path);
            let kanban = tokio::task::spawn_blocking(move || read_kanban_header(&abs_path))
                .await
                .map_err(|error| format!("看板分类任务失败: {error}"))?;
            let mut slot = state.data.write().map_err(|_| "快照状态锁异常".to_string())?;
            let Some(index) = slot.index.as_mut() else {
                continue;
            };
            // 若读文件期间 watcher 已更新快照，旧候选不在待分类集合里，apply 会返回
            // false；下一轮按新快照重新判断，不会用旧结果污染新版本。
            let _ = index.apply_kanban_verdict(&candidate, kanban);
        }
    }
}

fn index_status_from_slot(slot: &RootSlot) -> Result<RootStatusDto, String> {
    let index = slot
        .index
        .as_ref()
        .ok_or_else(|| slot.error.clone().unwrap_or_else(|| "快照尚未构建".into()))?;
    Ok(RootStatusDto::from_index(index, &slot.state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ensure_builds_memory_snapshot_and_queries_work() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.md"), "hello").unwrap();
        let service = ScanService::new();
        let root = dir.path().to_string_lossy().to_string();
        let status = service.ensure(&root, false).await.unwrap();
        assert_eq!(status.total_files, 1);
        assert!(!dir.path().join(".mdgo").exists());
        let children = service
            .tree_children(&status.root_path, None, None, None)
            .unwrap();
        assert_eq!(children.items.len(), 1);
        assert_eq!(children.items[0].name, "hello.md");
        let page = service
            .query_files(
                &status.root_path,
                &FileQuery {
                    keyword: Some("hello".to_string()),
                    ..FileQuery::default()
                },
            )
            .unwrap();
        assert_eq!(page.total, 1);
        let stats = service.dashboard_stats(&status.root_path).unwrap();
        assert_eq!(stats.folder_tree.file_num, 1);
        assert_eq!(stats.folder_tree.size, 5);
        let second = service.ensure(&root, false).await.unwrap();
        assert_eq!(second.generation, status.generation);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn latest_creations_uses_snapshot_projection_and_classifies_kanban() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (name, body) in [
            ("a.mmd", "graph TD\n"),
            ("b.excalidraw", "{}"),
            ("c.canvas", "{}"),
            ("d.mm", "{}"),
            ("e.opml", "<opml/>"),
        ] {
            std::fs::write(root.join(name), body).unwrap();
        }
        std::fs::write(root.join("note.md"), "---\ntitle: plain\n---\n").unwrap();
        std::fs::write(root.join("board.md"), "---\nkanban-plugin: basic\n---\n").unwrap();

        let service = ScanService::new();
        let root_str = root.to_string_lossy().to_string();
        let status = service.ensure(&root_str, false).await.unwrap();
        assert_eq!(status.total_files, 7);
        let items = service.latest_creations(&root_str).await.unwrap();
        assert_eq!(
            items.iter().map(|item| item.kind).collect::<Vec<_>>(),
            vec!["chart", "whiteboard", "canvas", "mindmap", "outline", "kanban"]
        );
        assert_eq!(items[5].name, "board.md");

        // 再次查询不应再读文件头；再次 force 重建后也能得到一致结果。
        let again = service.latest_creations(&root_str).await.unwrap();
        assert_eq!(again, items);
        service.ensure(&root_str, true).await.unwrap();
        let after_refresh = service.latest_creations(&root_str).await.unwrap();
        assert_eq!(after_refresh, items);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ensure_if_active_never_switches_active_root() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("a.mmd"), "graph TD\n").unwrap();
        std::fs::write(b.path().join("b.mmd"), "graph TD\n").unwrap();
        let a_root = a.path().to_string_lossy().to_string();
        let b_root = b.path().to_string_lossy().to_string();
        let service = ScanService::new();
        service.ensure(&a_root, false).await.unwrap();
        assert!(service.ensure_if_active(&b_root, false).await.is_err());
        // A 仍是活动根：状态可读且最新文档仍来自 A。
        assert!(service.status(&a_root).is_ok());
        assert!(service.status(&b_root).is_err());
        let latest = service.latest_creations(&b_root).await;
        assert!(latest.is_err());
        assert_eq!(service.latest_creations(&a_root).await.unwrap()[0].name, "a.mmd");
    }
}
