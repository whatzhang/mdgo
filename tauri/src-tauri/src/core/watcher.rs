use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, oneshot};

use crate::core::agent::tools::invalidate_file_list_cache;
use crate::core::db::utils;
use crate::core::indexer::Indexer;
use crate::core::skill::{SkillRegistry, SkillStore};

/// 文件变更事件（带时间戳，用于防抖排序）
struct FileEvent {
    rel_path: String,
    is_remove: bool,
    /// 目录事件（新建/删除目录）仅通知前端刷新，不参与索引
    is_dir: bool,
    /// 同一 notify Rename 事件中的旧相对路径（仅在 new path 事件上携带）
    rename_from: Option<String>,
    timestamp: Instant,
}

/// 判断 notify 错误是否为良性：被监听路径或其子目录被删除/移动时，
/// 平台 watcher 会报 "路径不存在"（用户正常操作，非应用故障），应忽略。
fn is_benign_notify_error(e: &notify::Error) -> bool {
    match &e.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(err) => err.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// 防抖循环内部控制消息
enum DebounceCmd {
    /// 清空 pending 事件表（index_all 完成后调用，避免处理过期事件）
    ClearPending,
}

/// Skill 目录变更事件（带时间戳，用于防抖排序）
#[derive(Debug)]
struct SkillDirEvent {
    timestamp: Instant,
}

/// Skill 防抖静默期
const SKILL_DEBOUNCE_DELAY: Duration = Duration::from_millis(800);

/// 文件监听服务（带防抖合并 + 暂停机制 + Skill 热更新监控）
///
/// 设计要点：
/// 1. 单一 watcher 实例，整个应用生命周期内只启动一次
/// 2. 防抖合并：同一文件在 800ms 内的多次事件只触发最后一次处理
/// 3. 原生通知线程 → mpsc Channel → Tokio 异步处理（避免 tokio::spawn panic）
/// 4. 支持运行时暂停/恢复（index_all 期间暂停增量处理，避免竞态）
/// 5. 支持运行时停止/重启
/// 6. notify watcher 存入结构体，restart 时正确 drop 旧实例
/// 7. resume 时自动清空暂停期间收集的过期事件（index_all 已全量重建）
/// 8. 内置 Skill 目录监控（SKILL.md 变更 → 注册表重建 + 前端通知）
pub struct WatcherService {
    indexer: Arc<Indexer>,
    /// notify watcher 实例（存入结构体避免 mem::forget 泄漏）
    notify_watcher: Mutex<Option<RecommendedWatcher>>,
    /// 事件通道发送端（notify 原生线程 → debounce actor）
    event_tx: Mutex<Option<mpsc::UnboundedSender<FileEvent>>>,
    /// 控制通道发送端（用于清空 pending 等命令）
    cmd_tx: Mutex<Option<mpsc::UnboundedSender<DebounceCmd>>>,
    /// 停止信号
    stop_tx: Mutex<Option<oneshot::Sender<()>>>,
    /// 防抖循环的 JoinHandle（重启时用于确保旧任务退出）
    debounce_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// 暂停信号（true = 暂停增量处理，index_all 期间使用）
    paused: Arc<AtomicBool>,
    /// 索引开关（true = 对文件变更执行增量索引；false = 仅监听并失效缓存，不索引）
    indexing_enabled: Arc<AtomicBool>,
    /// 当前监听目录
    watch_dir: Mutex<Option<String>>,
    /// 当前是否活跃
    running: AtomicBool,
    /// 增量索引错误回调（用于通知前端）
    on_error: Mutex<Arc<dyn Fn(&str) + Send + Sync>>,
    /// 增量索引成功回调（通知前端刷新面板，携带发生变更的文件相对路径列表）
    on_changed: Mutex<Arc<dyn Fn(&[String]) + Send + Sync>>,

    // ── Skill 监控 ──
    /// Skill 注册表（通过 set_skill_registry 注入）
    skill_registry: Mutex<Option<Arc<SkillRegistry>>>,
    /// Skill 目录的 notify watcher 实例（存入结构体，避免函数返回即 drop 导致监听失效）
    skill_notify_watcher: Mutex<Option<RecommendedWatcher>>,
    /// Skill 事件通道发送端（notify 原生线程 → skill debounce loop）
    skill_event_tx: Mutex<Option<mpsc::UnboundedSender<SkillDirEvent>>>,
    /// Skill 停止信号
    skill_stop_tx: Mutex<Option<oneshot::Sender<()>>>,
    /// Skill 防抖任务句柄
    skill_debounce_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Skill 当前监听目录（用于注册表重建上下文）
    skill_cur_dir: RwLock<Option<String>>,
    /// Skill 是否活跃
    skill_running: AtomicBool,
    /// Skill 变更通知回调（前端刷新 `skill:changed`）
    on_skill_changed: Mutex<Arc<dyn Fn() + Send + Sync>>,
}

impl WatcherService {
    pub fn new(
        indexer: Arc<Indexer>,
        on_error: Arc<dyn Fn(&str) + Send + Sync>,
        on_changed: Arc<dyn Fn(&[String]) + Send + Sync>,
    ) -> Self {
        Self {
            indexer,
            notify_watcher: Mutex::new(None),
            event_tx: Mutex::new(None),
            cmd_tx: Mutex::new(None),
            stop_tx: Mutex::new(None),
            debounce_handle: Mutex::new(None),
            paused: Arc::new(AtomicBool::new(false)),
            indexing_enabled: Arc::new(AtomicBool::new(false)),
            watch_dir: Mutex::new(None),
            running: AtomicBool::new(false),
            on_error: Mutex::new(on_error),
            on_changed: Mutex::new(on_changed),
            skill_registry: Mutex::new(None),
            skill_notify_watcher: Mutex::new(None),
            skill_event_tx: Mutex::new(None),
            skill_stop_tx: Mutex::new(None),
            skill_debounce_handle: Mutex::new(None),
            skill_cur_dir: RwLock::new(None),
            skill_running: AtomicBool::new(false),
            on_skill_changed: Mutex::new(Arc::new(|| {})),
        }
    }

    /// 当前正在监听的目录（watcher 未启动时为 None）
    pub fn get_watch_dir(&self) -> Option<String> {
        self.watch_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 注入 Skill 注册表（构造后由 AppState 调用）
    pub fn set_skill_registry(&self, registry: Arc<SkillRegistry>) {
        *self.skill_registry.lock().unwrap_or_else(|e| e.into_inner()) = Some(registry);
    }

    /// 替换 Skill 变更回调（AppHandle 可用后注入 Tauri 事件）
    pub fn set_on_skill_changed(&self, on_skill_changed: Arc<dyn Fn() + Send + Sync>) {
        *self.on_skill_changed.lock().unwrap_or_else(|e| e.into_inner()) = on_skill_changed;
    }

    /// 启动文件监听
    ///
    /// Idempotent：如已启动且在监听同一目录，直接返回 Ok。
    /// 若目录变化则重新启动。
    pub fn start(&self, dir_path: &str, dir_blacklist: &[String], file_blacklist: &[String]) -> Result<(), String> {
        if self.running.load(Ordering::Acquire) {
            let current_dir = self.watch_dir.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref d) = *current_dir {
                if d == dir_path {
                    return Ok(());
                }
            }
            self.stop_inner();
        }

        // 切换目录时索引开关默认关闭，需要用户手动开启
        self.indexing_enabled.store(false, Ordering::Release);

        let ignore = crate::core::db::utils::IgnoreMatcher::new(dir_blacklist, file_blacklist);
        let watch_dir = dir_path.to_string();
        let path = Path::new(&watch_dir).to_path_buf();
        if !path.exists() || !path.is_dir() {
            return Err(format!("目录不存在: {}", dir_path));
        }

        // 创建事件通道
        let (tx, rx) = mpsc::unbounded_channel::<FileEvent>();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<DebounceCmd>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let indexer = self.indexer.clone();
        let paused = self.paused.clone();

        // ── notify 事件处理器（在 notify 原生线程中执行）──
        let notify_tx = tx.clone();
        let event_handler = move |event: Result<notify::Event, notify::Error>| {
            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    if is_benign_notify_error(&e) {
                        log::info!("[watcher] 索引文件监听路径已删除/移动（良性，忽略）: {}", e);
                    } else {
                        log::error!("[watcher] 索引文件监听错误: {}", e);
                    }
                    return;
                }
            };

            let is_modify = matches!(
                event.kind,
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
            );
            if !is_modify {
                return;
            }

            let is_remove = matches!(event.kind, EventKind::Remove(_));
            let is_rename_event = matches!(
                event.kind,
                EventKind::Modify(notify::event::ModifyKind::Name(_))
            );

            for event_path in &event.paths {
                let abs_path = event_path.to_string_lossy().to_string();
                let mut rename_from_abs: Option<String> = None;
                if is_rename_event && event.paths.len() >= 2 {
                    // notify 的 rename 同时给出旧/新路径；只发新路径事件并附带旧路径，
                    // 旧路径不再作为独立 Remove 事件（否则会误判为真实删除）。
                    if !event_path.exists() {
                        continue;
                    }
                    if let Some(old_path) = event
                        .paths
                        .iter()
                        .find(|p| *p != event_path && !p.exists())
                    {
                        rename_from_abs = Some(old_path.to_string_lossy().to_string());
                    }
                }

                // 目录事件判断：
                // - 新建/删除目录按事件变体（Create/Remove 的 Folder）
                // - 目录重命名（Modify Name 的新路径，仍存在且为目录）
                let is_dir = matches!(
                    event.kind,
                    EventKind::Create(notify::event::CreateKind::Folder)
                        | EventKind::Remove(notify::event::RemoveKind::Folder)
                ) || (matches!(
                    event.kind,
                    EventKind::Modify(notify::event::ModifyKind::Name(_))
                ) && event_path.is_dir());

                // 排除 .mdgo 数据目录与垃圾箱目录（垃圾桶内文件不索引、不监听）
                if abs_path.contains(".mdgo")
                    || abs_path
                        .split(['\\', '/'])
                        .any(|c| c == utils::TRASH_DIR_NAME)
                {
                    continue;
                }

                let rel = match abs_path.strip_prefix(&watch_dir) {
                    Some(s) => {
                        let s = s.trim_start_matches('\\').trim_start_matches('/');
                        if s.is_empty() { continue; }
                        s.replace('\\', "/")
                    }
                    None => continue,
                };

                // 黑白名单：走与 Agent/索引相同的整路径判定（祖先目录逐级检查），
                // 防止“父目录被忽略但文件被 ! 放行”的事件穿透 watcher。
                if !ignore.allows_path(&rel, is_dir) {
                    continue;
                }
                let rename_from = rename_from_abs.and_then(|old_abs| {
                    let old_rel = old_abs.strip_prefix(&watch_dir)?.replace('\\', "/");
                    if old_rel.contains(".mdgo") || !ignore.allows_path(&old_rel, false) {
                        None
                    } else {
                        Some(old_rel)
                    }
                });

                let _ = notify_tx.send(FileEvent {
                    rel_path: rel,
                    is_remove,
                    is_dir,
                    rename_from,
                    timestamp: Instant::now(),
                });
            }
        };

        // 创建 notify watcher
        let mut notify_watcher = notify::recommended_watcher(event_handler)
            .map_err(|e| format!("创建索引文件监听器失败: {}", e))?;

        notify_watcher
            .watch(&path, RecursiveMode::Recursive)
            .map_err(|e| format!("索引开始监听目录失败: {}", e))?;

        // ── 后台防抖任务 ──
        let debounce_indexer = indexer.clone();
        let debounce_dir = dir_path.to_string();
        let debounce_on_error = self.on_error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let debounce_on_changed = self.on_changed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let debounce_indexing_enabled = self.indexing_enabled.clone();
        let handle = tokio::spawn(async move {
            run_debounce_loop(rx, cmd_rx, stop_rx, debounce_indexer, &debounce_dir, paused, debounce_indexing_enabled, debounce_on_error, debounce_on_changed).await;
        });
        *self.debounce_handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);

        // 保存状态（先 drop 旧的 notify watcher）
        *self.notify_watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(notify_watcher);
        *self.event_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        *self.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(cmd_tx);
        *self.stop_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop_tx);
        *self.watch_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir_path.to_string());
        self.running.store(true, Ordering::Release);

        // 启动后失效文件列表缓存，确保下次 ls 拿到最新数据
        invalidate_file_list_cache(dir_path);

        // ── 同步启动 Skill 监控 ──
        self.ensure_skill_watching(dir_path);

        log::info!("[watcher] 索引文件监听已启动: {}", dir_path);
        Ok(())
    }

    /// 停止文件监听（释放 OS 资源，含 Skill 监控）
    pub fn stop(&self) {
        self.stop_inner();
    }

    fn stop_inner(&self) {
        // drop notify watcher（释放 OS 监听句柄）
        *self.notify_watcher.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // 通知防抖循环退出
        if let Some(tx) = self.stop_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(());
        }

        // 等待防抖任务优雅退出，5 秒超时后强制中止
        if let Some(handle) = self.debounce_handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if !handle.is_finished() {
                    handle.abort();
                    log::warn!("[watcher] 防抖任务超时，强制中止");
                }
            });
        }

        // 清空通道
        *self.event_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.watch_dir.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.running.store(false, Ordering::Release);

        // ── 同步停止 Skill 监控 ──
        self.stop_skill_inner();

        log::info!("[watcher] 索引文件监听已停止");
    }

    /// 暂停增量处理（index_all 期间调用，避免并发写 DB）
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        log::info!("[watcher] 索引增量处理已暂停");
    }

    /// 恢复增量处理（index_all 完成后调用）
    /// 同时清空暂停期间收集的过期事件（index_all 已全量重建，无需重复处理）
    ///
    /// 注意：先发送 ClearPending 再设置 paused=false，避免 tick 在清空前
    /// 误处理暂停期间收集的过期事件。
    pub fn resume(&self) {
        // 先清空 pending 事件，再恢复处理
        if let Some(ref cmd_tx) = *self.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = cmd_tx.send(DebounceCmd::ClearPending);
        }
        self.paused.store(false, Ordering::Release);
        log::info!("[watcher] 增量处理已恢复（已清空过期事件）");
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 替换错误回调（用于在 AppHandle 可用后注入 Tauri 事件）
    pub fn set_on_error(&self, on_error: Arc<dyn Fn(&str) + Send + Sync>) {
        *self.on_error.lock().unwrap_or_else(|e| e.into_inner()) = on_error;
    }

    /// 替换变更通知回调（用于在 AppHandle 可用后注入 Tauri 事件）
    pub fn set_on_changed(&self, on_changed: Arc<dyn Fn(&[String]) + Send + Sync>) {
        *self.on_changed.lock().unwrap_or_else(|e| e.into_inner()) = on_changed;
    }

    /// 设置索引开关（true = 对文件变更执行增量索引；false = 仅监听并失效缓存）
    ///
    /// 即使索引关闭，watcher 仍持续运行并失效文件列表缓存，保证 ls 数据新鲜。
    pub fn set_indexing_enabled(&self, enabled: bool) {
        self.indexing_enabled.store(enabled, Ordering::Release);
        log::info!("[watcher] 索引开关: {}", if enabled { "ON" } else { "OFF" });
    }

    /// 获取当前索引开关状态
    pub fn is_indexing_enabled(&self) -> bool {
        self.indexing_enabled.load(Ordering::Acquire)
    }

    // ─────────────── Skill 监控 ───────────────

    /// 确保 Skill 目录监控已启动（幂等）。
    ///
    /// 监控目标：
    /// - 系统内置 Skill 目录（运行时读盘后与全局/项目一致，支持热更新）
    /// - 用户全局 Skill 目录（始终）
    /// - 用户项目 Skill 目录（存在时；不存在则监听 `.mdgo` 父目录，创建技能时会触发）
    pub fn ensure_skill_watching(&self, dir_path: &str) {
        {
            let mut cur = self.skill_cur_dir.write().unwrap_or_else(|e| e.into_inner());
            if cur.as_deref() == Some(dir_path) && self.skill_running.load(Ordering::Acquire) {
                return;
            }
            *cur = Some(dir_path.to_string());
        }

        self.stop_skill_inner();

        let registry = match self.skill_registry.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(r) => r,
            None => {
                log::info!("[watcher] Skill 注册表未注入，跳过 Skill 监控");
                return;
            }
        };

        let mut watch_paths: Vec<std::path::PathBuf> = Vec::new();
        // 系统内置技能目录（运行时读盘，SKILL.md 变更同样触发注册表重建）
        let system_dir = registry.system_dir();
        if system_dir.is_dir() {
            watch_paths.push(system_dir);
        }
        let global_dir = SkillStore::global_skills_dir();
        if global_dir.is_dir() {
            watch_paths.push(global_dir);
        }
        let project_dir = SkillStore::project_skills_dir(dir_path);
        if project_dir.is_dir() {
            watch_paths.push(project_dir);
        } else if let Some(parent) = project_dir.parent() {
            if parent.is_dir() {
                watch_paths.push(parent.to_path_buf());
            }
        }

        if watch_paths.is_empty() {
            log::info!("[watcher] 无 Skill 目录可监听，跳过启动");
            return;
        }

        let (tx, rx) = mpsc::unbounded_channel::<SkillDirEvent>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        // ── notify 事件处理器（原生线程）──
        let notify_tx = tx.clone();
        let event_handler = move |event: Result<notify::Event, notify::Error>| {
            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    if is_benign_notify_error(&e) {
                        log::info!("[watcher] Skill 监听路径已删除/移动（良性，忽略）: {}", e);
                    } else {
                        log::error!("[watcher] Skill 监听错误: {}", e);
                    }
                    return;
                }
            };
            let is_relevant = matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            );
            if !is_relevant {
                return;
            }
            // 只关心 SKILL.md 文件事件
            let has_skill_md = event
                .paths
                .iter()
                .any(|p| p.file_name().map(|n| n == "SKILL.md").unwrap_or(false));
            if has_skill_md {
                let _ = notify_tx.send(SkillDirEvent {
                    timestamp: Instant::now(),
                });
            }
        };

        let mut notify_watcher = match notify::recommended_watcher(event_handler) {
            Ok(w) => w,
            Err(e) => {
                log::error!("[watcher] 创建 Skill 监听器失败: {}", e);
                return;
            }
        };
        for path in &watch_paths {
            if let Err(e) = notify_watcher.watch(path, RecursiveMode::Recursive) {
                log::error!("[watcher] Skill 监听目录失败 ({}): {}", path.display(), e);
            }
        }

        // ── Skill 防抖任务 ──
        let dir = dir_path.to_string();
        let on_skill_changed = self.on_skill_changed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let handle = tokio::spawn(async move {
            run_skill_debounce_loop(rx, stop_rx, registry, dir, on_skill_changed).await;
        });

        // 保存 watcher 实例（先 drop 旧实例，避免 mem::forget 泄漏与重复监听）
        *self.skill_notify_watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(notify_watcher);
        *self.skill_event_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        *self.skill_stop_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop_tx);
        *self.skill_debounce_handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        self.skill_running.store(true, Ordering::Release);

        log::info!(
            "[watcher] Skill 目录监听已启动: {:?}",
            watch_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
        );
    }

    fn stop_skill_inner(&self) {
        // 先 drop notify watcher（释放 OS 监听句柄，停止事件产生）
        *self.skill_notify_watcher.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(tx) = self.skill_stop_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.skill_debounce_handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if !handle.is_finished() {
                    handle.abort();
                }
            });
        }
        *self.skill_event_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.skill_running.store(false, Ordering::Release);
        log::info!("[watcher] Skill 目录监听已停止");
    }
}

/// Agent **连续编辑**时的静默窗口（毫秒）。
///
/// 一次大文档改写通常由多次 `edit` 组成（每次都是一次落盘）。若每次都走
/// 「2s 防抖 → 整篇重解析/重分块/重嵌入」，整轮编辑期间 CPU 会持续被打满；
/// 等编辑停止后再索引一次，结果相同、开销只付一次。
const AGENT_INDEX_QUIET_BURST_MS: u64 = 8_000;

/// 单次 Agent 写入的静默窗口（毫秒）。
///
/// 为什么单次也要窗口、但不能太长：窗口必须 >= 防抖期（2s）才不会立刻索引，
/// 但旧实现统一用 8s，导致"Agent 写完一次 → 8 秒内 kb_search 仍命中旧索引"。
/// 单次写用 2.5s（防抖后立刻索引），只有连续写（≥2 次）才升级到 8s 抑制。
const AGENT_INDEX_QUIET_SINGLE_MS: u64 = 2_500;

/// 是否应因「Agent 正在连续编辑」而暂缓 watcher 索引（纯函数，便于单测）。
///
/// `now < last`（时钟异常/基准不一致）时**不抑制**：宁可多索引一次，也不能让
/// 索引永久停摆（fail-open）。
fn defer_for_agent_write(now_ms: u64, last_agent_write_ms: u64, quiet_ms: u64) -> bool {
    last_agent_write_ms > 0
        && now_ms >= last_agent_write_ms
        && now_ms - last_agent_write_ms < quiet_ms
}

/// 按当前批次大小选择静默窗口（单次写短窗口，连续写长窗口）。
fn agent_index_quiet_ms(burst: u32) -> u64 {
    if burst >= 2 {
        AGENT_INDEX_QUIET_BURST_MS
    } else {
        AGENT_INDEX_QUIET_SINGLE_MS
    }
}

#[cfg(test)]
mod agent_write_tests {
    use super::*;

    /// 连续编辑期间（静默窗口内）暂缓索引；窗口外/从未写过则正常处理。
    #[test]
    fn agent_write_quiet_window_defers_indexing() {
        let quiet = 8_000u64;
        assert!(!defer_for_agent_write(10_000, 0, quiet), "从未写过 → 不抑制");
        assert!(defer_for_agent_write(10_000, 9_500, quiet), "刚写过 → 抑制");
        assert!(defer_for_agent_write(10_000, 2_001, quiet), "窗口边界内 → 抑制");
        assert!(!defer_for_agent_write(10_000, 2_000, quiet), "恰好 8s → 不再抑制");
        assert!(!defer_for_agent_write(10_000, 1_000, quiet), "早已超过窗口 → 不抑制");
        // 墙钟回拨（now < last）不应被当成"刚写过"而无限抑制
        assert!(!defer_for_agent_write(1_000, 50_000, quiet), "时钟回拨 → 不能永久抑制");
    }

    /// 单次写用短窗口（写完尽快可检索），连续写才升级为长窗口（省 CPU）。
    #[test]
    fn quiet_window_depends_on_burst_size() {
        assert_eq!(agent_index_quiet_ms(0), AGENT_INDEX_QUIET_SINGLE_MS);
        assert_eq!(agent_index_quiet_ms(1), AGENT_INDEX_QUIET_SINGLE_MS);
        assert_eq!(agent_index_quiet_ms(2), AGENT_INDEX_QUIET_BURST_MS);
        assert_eq!(agent_index_quiet_ms(9), AGENT_INDEX_QUIET_BURST_MS);
        assert!(
            AGENT_INDEX_QUIET_SINGLE_MS < AGENT_INDEX_QUIET_BURST_MS,
            "单次窗口必须更短，否则又回到「写一次停 8 秒」的老问题"
        );
    }
}

/// 防抖处理主循环
///
/// 策略：
/// - 同一文件在防抖窗口（2 秒）内收到多个事件时，只保留最后一次（带时间戳排序）
/// - 每 500ms 检查一次 pending 表，达到静默期的事件进入处理
/// - Modify/Remove 冲突（同路径）按最新时间戳优先
/// - 处理期：删除事件逐个处理（无 Embedding 开销）；修改事件合并为一批
///   调用 `index_files_batch`（一次 Embedding 推理覆盖整批，替代逐文件独立推理）
/// - 暂停期间事件继续收集但延迟处理，恢复时收到 ClearPending 命令清空过期事件
/// - 通过 stop_rx 实现优雅退出
async fn run_debounce_loop(
    mut rx: mpsc::UnboundedReceiver<FileEvent>,
    mut cmd_rx: mpsc::UnboundedReceiver<DebounceCmd>,
    mut stop_rx: oneshot::Receiver<()>,
    indexer: Arc<Indexer>,
    dir_path: &str,
    paused: Arc<AtomicBool>,
    indexing_enabled: Arc<AtomicBool>,
    on_error: Arc<dyn Fn(&str) + Send + Sync>,
    on_changed: Arc<dyn Fn(&[String]) + Send + Sync>,
) {
    let dir_path = dir_path.to_string();
    let debounce_delay = Duration::from_millis(2000);
    let check_interval = Duration::from_millis(500);
    // 突发抑制（A2）：目录拷贝/解压期间事件持续到达，若仍按静默期逐个处理，
    // 会每 ~2s 触发一次批量 embedding，与拷贝形成 CPU 竞争。
    // 策略：距上一条事件不足 burst_quiet 视为"仍在突发"，暂缓整批处理；
    // 突发持续时间超过 burst_max_wait 时强制处理（防饿死）。
    let burst_quiet = Duration::from_millis(1500);
    let burst_max_wait = Duration::from_secs(60);

    // 待处理事件表：rel_path → (最后一次时间戳, 是否为 Remove, 是否为目录, rename 来源)
    let mut pending: HashMap<String, (Instant, bool, bool, Option<String>)> = HashMap::new();
    // 最近一条事件到达时间 / 当前突发起始时间
    let mut last_event_at: Option<Instant> = None;
    let mut burst_since: Option<Instant> = None;

    loop {
        let tick = tokio::time::sleep(check_interval);
        tokio::pin!(tick);

        tokio::select! {
            Some(event) = rx.recv() => {
                let now = Instant::now();
                // 距上一条事件超过 burst_quiet → 上一轮突发已平息，本轮视为新突发
                if last_event_at.map_or(true, |t| now.duration_since(t) >= burst_quiet) {
                    burst_since = Some(now);
                }
                last_event_at = Some(now);
                match pending.get(&event.rel_path) {
                    Some((existing_time, _, _, _)) if *existing_time > event.timestamp => {
                        // 旧事件，保留现有的
                    }
                    _ => {
                        pending.insert(
                            event.rel_path,
                            (event.timestamp, event.is_remove, event.is_dir, event.rename_from),
                        );
                    }
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    DebounceCmd::ClearPending => {
                        let cleared = pending.len();
                        pending.clear();
                        log::info!("[watcher] 清空 {} 条过期事件（index_all 已全量重建）", cleared);
                        // index_all 期间文件可能已变更，失效缓存确保下次 ls 拿到最新数据
                        invalidate_file_list_cache(&dir_path);
                    }
                }
            }
            _ = &mut tick => {
                // 暂停期间只收集事件，不处理
                if paused.load(Ordering::Acquire) {
                    continue;
                }

                let now = Instant::now();
                // 突发抑制：事件仍在密集到达 → 暂缓处理（等待拷贝/解压结束）
                if let (Some(start), Some(last)) = (burst_since, last_event_at) {
                    if now.duration_since(start) < burst_max_wait
                        && now.duration_since(last) < burst_quiet
                    {
                        continue;
                    }
                }

                // Agent 连续编辑抑制：一次大文档改写会连续落盘多次，逐次整篇重索引没有意义
                // （每次都要重解析/重分块/重嵌入），等编辑停下来（静默窗口）再统一索引一次。
                // 窗口长度按"这批编辑有几次写"取：单次写 2.5s（写完尽快可检索），
                // 连续写才用 8s；时钟用单调毫秒，系统墙钟回拨不会让抑制永久生效。
                if !pending.is_empty() {
                    let quiet = agent_index_quiet_ms(
                        crate::core::agent::tools::agent_write_burst_count(),
                    );
                    if defer_for_agent_write(
                        crate::core::agent::tools::mono_ms(),
                        crate::core::agent::tools::last_agent_write_ms(),
                        quiet,
                    ) {
                        continue;
                    }
                }

                // 定时检查：找出已达到静默期的事件
                let mut to_process: Vec<(String, bool, bool, Option<String>)> = Vec::new();

                pending.retain(|path, (time, is_remove, is_dir, rename_from)| {
                    if now.duration_since(*time) >= debounce_delay {
                        to_process.push((path.clone(), *is_remove, *is_dir, rename_from.clone()));
                        false
                    } else {
                        true
                    }
                });

                if to_process.is_empty() {
                    continue;
                }

                // 拆分删除事件、修改事件与目录事件（目录仅通知前端刷新，不参与索引）
                let mut removes: Vec<String> = Vec::new();
                let mut modifies: Vec<(String, String)> = Vec::new();
                let mut dir_changes: Vec<String> = Vec::new();
                for (path, is_remove, is_dir, _) in &to_process {
                    if *is_dir {
                        dir_changes.push(path.clone());
                        continue;
                    }
                    let abs_path = format!("{}/{}", dir_path, path);
                    if *is_remove || !Path::new(&abs_path).exists() {
                        removes.push(path.clone());
                    } else {
                        modifies.push((path.clone(), abs_path));
                    }
                }

                // 同一 notify Rename 事件：旧/新路径哈希一致才认作重命名，保留 doc_id；
                // 复制/另存不携带 rename_from，不会误合并为新旧同一文档。
                let mut rename_pairs: Vec<(String, String)> = Vec::new();
                let mut renamed_sources: std::collections::HashSet<String> = std::collections::HashSet::new();
                let mut renamed_targets: std::collections::HashSet<String> = std::collections::HashSet::new();
                for (path, is_remove, is_dir, rename_from) in &to_process {
                    if *is_dir || *is_remove {
                        continue;
                    }
                    let Some(old) = rename_from.as_ref() else { continue; };
                    let abs_path = format!("{}/{}", dir_path, path);
                    let Ok((new_hash, _)) = utils::hash_file_sha256(Path::new(&abs_path)) else {
                        removes.push(old.clone());
                        continue;
                    };
                    let old_hash = crate::core::pdfkb::current_file_hash_for_path(&dir_path, old);
                    if old_hash.as_deref() != Some(new_hash.as_str()) {
                        removes.push(old.clone());
                        continue;
                    }
                    match crate::core::pdfkb::rename_document_path(&dir_path, old, path) {
                        Ok(Some(_doc_id)) => {
                            rename_pairs.push((old.clone(), path.clone()));
                            renamed_sources.insert(old.clone());
                            renamed_targets.insert(path.clone());
                        }
                        Ok(None) => removes.push(old.clone()),
                        Err(e) => {
                            log::warn!("[watcher] 重命名保留 doc_id 失败 ({} -> {}): {}", old, path, e);
                            removes.push(old.clone());
                        }
                    }
                }
                if !rename_pairs.is_empty() {
                    removes.retain(|p| !renamed_sources.contains(p));
                    modifies.retain(|(p, _)| !renamed_targets.contains(p));
                }
                // 平台兼容兜底：部分平台把 rename 拆成 From/To 两个独立事件（没有配对信息）。
                // 同一防抖批次中，旧路径删除 + 新路径出现且内容哈希一致，也视为重命名保留 doc_id。
                if !removes.is_empty() && !modifies.is_empty() {
                    let old_candidates = removes.clone();
                    for old in old_candidates {
                        let Some(old_hash) = crate::core::pdfkb::current_file_hash_for_path(&dir_path, &old) else {
                            continue;
                        };
                        let matched_idx = modifies.iter().position(|(_, abs_path)| {
                            utils::hash_file_sha256(Path::new(abs_path))
                                .map(|(hash, _)| hash == old_hash)
                                .unwrap_or(false)
                        });
                        let Some(idx) = matched_idx else { continue; };
                        let (new_path, _) = modifies[idx].clone();
                        match crate::core::pdfkb::rename_document_path(&dir_path, &old, &new_path) {
                            Ok(Some(_doc_id)) => {
                                rename_pairs.push((old.clone(), new_path.clone()));
                                removes.retain(|p| p != &old);
                                modifies.remove(idx);
                            }
                            Ok(None) | Err(_) => { /* 保持常规删除/新增路径 */ }
                        }
                    }
                }

                // 外部编辑可能绕过 Agent 写路径：watcher 看到变更后同步失效只读/文档解析缓存，
                // 避免“磁盘已变、read/read_section 仍返回旧内容”（文件列表缓存在本轮末尾统一失效）。
                for (path, _, _, _) in &to_process {
                    crate::core::agent::tools::invalidate_read_caches_for_path(&dir_path, path);
                }

                // 全量索引进行中：本轮增量事件**重新排队**（不是丢弃）。
                //
                // 旧实现直接跳过：索引期间被修改的文件如果已被全量扫描过，它的新内容
                // 就永远不会入库（直到用户下次再改它）——"改一次没生效"的隐蔽 bug。
                // 重新入队并刷新时间戳，等全量结束后再走防抖处理，行为与"晚到的事件"一致。
                if indexer.is_reindex_in_progress() {
                    log::info!(
                        "[watcher] 全量索引进行中，{} 条增量事件延后处理",
                        to_process.len()
                    );
                    let now2 = std::time::Instant::now();
                    for (path, is_remove, is_dir, rename_from) in to_process {
                        pending.insert(path, (now2, is_remove, is_dir, rename_from));
                    }
                    continue;
                } else {
                    // 收集本次实际发生变更的相对路径（含目录事件），防抖合并后统一通知前端刷新
                    let mut changed_paths: Vec<String> = dir_changes;
                    for (old, new) in &rename_pairs {
                        // 即使索引开关关闭，也要通知文件树刷新旧/新两个路径。
                        changed_paths.push(old.clone());
                        changed_paths.push(new.clone());
                    }
                    if indexing_enabled.load(Ordering::Acquire) {
                        // 重命名：清掉旧路径的索引行，新路径走常规批量索引；
                        // pdfkb 路径已在上方切到同一 doc_id。
                        for (old, new) in &rename_pairs {
                            log::info!("[watcher] 处理重命名: {} -> {}", old, new);
                            if let Err(e) = indexer.remove_file(&dir_path, old).await {
                                log::error!("[watcher] 重命名旧索引清理失败 ({} -> {}): {}", old, new, e);
                                on_error(&format!("重命名旧索引清理失败 ({}): {}", old, e));
                            }
                            let abs_path = format!("{}/{}", dir_path, new);
                            if Path::new(&abs_path).exists() {
                                modifies.push((new.clone(), abs_path));
                            }
                        }
                        // 删除事件逐个处理（无 Embedding 开销）
                        for path in &removes {
                            log::info!("[watcher] 处理删除: {}", path);
                            if let Err(e) = indexer.remove_file(&dir_path, path).await {
                                log::error!("[watcher] 删除处理失败 ({}): {}", path, e);
                                on_error(&format!("增量删除失败 ({}): {}", path, e));
                            } else {
                                changed_paths.push(path.clone());
                            }
                        }
                        // 修改事件批量索引（单批 Embedding）
                        if !modifies.is_empty() {
                            log::info!("[watcher] 批量索引 {} 个文件", modifies.len());
                            if let Err(e) = indexer.index_files_batch(&dir_path, &modifies).await {
                                log::error!(
                                    "[watcher] 批量索引失败 ({} 个文件): {}",
                                    modifies.len(),
                                    e
                                );
                                on_error(&format!("增量索引失败: {}", e));
                            } else {
                                changed_paths.extend(modifies.iter().map(|(p, _)| p.clone()));
                            }
                        }
                    } else {
                        // 索引开关关闭：仅监听不索引，仍上报本次变更路径供前端刷新文件列表
                        changed_paths.extend(
                            to_process
                                .iter()
                                .filter(|(_, _, is_dir, _)| !is_dir)
                            .map(|(p, _, _, _)| p.clone()),
                        );
                    }
                    // 只有实际删除/移出（已排除 rename 配对）才把文档来源置为 unavailable。
                    for path in &removes {
                        if let Err(e) = crate::core::pdfkb::mark_path_unavailable(&dir_path, path) {
                            log::warn!("[watcher] 标记文档不可用失败 ({}): {}", path, e);
                        }
                    }
                    if !changed_paths.is_empty() {
                        on_changed(&changed_paths);
                    }
                }

                // 有文件变更时失效文件列表缓存（无论索引开关是否打开）
                invalidate_file_list_cache(&dir_path);
            }
            _ = &mut stop_rx => {
                log::info!("[watcher] 防抖循环收到停止信号，退出");
                // 停止时丢弃未处理事件（避免在关闭时还做 IO）
                return;
            }
        }
    }
}

/// Skill 防抖主循环：800ms 静默期后触发一次注册表重建 + 通知回调
async fn run_skill_debounce_loop(
    mut rx: mpsc::UnboundedReceiver<SkillDirEvent>,
    mut stop_rx: oneshot::Receiver<()>,
    registry: Arc<SkillRegistry>,
    dir_path: String,
    on_changed: Arc<dyn Fn() + Send + Sync>,
) {
    let mut pending: Option<Instant> = None;

    loop {
        // 等待下一个事件或停止信号
        tokio::select! {
            Some(event) = rx.recv() => {
                pending = Some(match pending {
                    Some(prev) if prev > event.timestamp => prev,
                    _ => event.timestamp,
                });
            }
            _ = &mut stop_rx => {
                log::info!("[watcher] Skill 防抖循环收到停止信号，退出");
                return;
            }
        }

        // 事件到达后，等待 800ms 静默期（期间新事件刷新计时）
        loop {
            let silent = match pending {
                Some(t) => t + SKILL_DEBOUNCE_DELAY,
                None => break,
            };
            let now = Instant::now();
            if now >= silent {
                break;
            }
            let wait = silent.saturating_duration_since(now);
            tokio::select! {
                Some(event) = rx.recv() => {
                    pending = Some(if let Some(prev) = pending {
                        if prev > event.timestamp { prev } else { event.timestamp }
                    } else { event.timestamp });
                }
                _ = &mut stop_rx => {
                    log::info!("[watcher] Skill 防抖循环收到停止信号，退出");
                    return;
                }
                _ = tokio::time::sleep(wait) => {}
            }
        }

        pending = None;
        log::info!("[watcher] 检测到 Skill 目录变更，重建注册表");
        match registry.reload(&dir_path) {
            Ok(_) => on_changed(),
            Err(e) => log::error!("[watcher] Skill 注册表重建失败: {}", e),
        }
    }
}
