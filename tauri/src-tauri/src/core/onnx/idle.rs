//! 空闲卸载的模型会话槽（embedding / reranker 共用）。
//!
//! # 为什么需要
//!
//! 两个模型的 Session 原来是 `OnceLock<Mutex<Session>>`：**一旦加载就常驻到进程退出**。
//! 实测代价（bge-m3 FP32 2.16GB 权重 + DML 工作区）在 8GB 卡上非常可观，而用户可能
//! 几十分钟才检索一次。这里改成"按需加载 + 空闲超时卸载"：
//!
//! - 取用时若无会话 → 调 `build` 建会话（建的过程中持锁，避免并发重复建）；
//! - 后台清理线程周期性调用 [`IdleSlot::unload_if_idle`]，空闲超过阈值就 `drop` 会话，
//!   DirectML/CPU 的显存随之释放；
//! - 下次取用自动重建（代价是几百 ms~1s 的加载 + 首推预热）。
//!
//! # 并发正确性
//!
//! 取用返回 [`IdleGuard`]：它**持有槽的 Mutex**直到推理结束，因此清理线程不可能在
//! 推理途中卸载（会先阻塞在锁上）；`Drop` 时刷新"最近使用时间"，保证"刚用完的会话"
//! 不会被立刻判定为空闲。
//!
//! # 可调参数（环境变量，便于本地验证）
//!
//! - `MDGO_MODEL_IDLE_SECS`：空闲阈值，默认 1200（20 分钟）
//! - `MDGO_MODEL_REAP_SECS`：清理线程周期，默认 60 秒

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 默认空闲阈值：20 分钟。
pub(crate) const DEFAULT_IDLE_SECS: u64 = 20 * 60;
/// 默认清理周期：60 秒（单次检查只是几纳秒的原子读 + 可能的一次加锁）。
pub(crate) const DEFAULT_REAP_SECS: u64 = 60;

fn env_secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 可被后台清理线程回收的槽（类型擦除用）。
pub(crate) trait Reapable: Send + Sync {
    /// 空闲超时则卸载；返回是否真的卸载了。
    fn unload_if_idle(&self) -> bool;
}

/// 带空闲卸载的会话槽。
pub(crate) struct IdleSlot<T> {
    label: &'static str,
    idle: Duration,
    /// 惰性加载的会话；`None` = 已卸载/尚未加载
    session: Mutex<Option<T>>,
    /// 最近一次取用/归还的时间（epoch ms，0 = 从未使用）
    last_used_ms: AtomicU64,
}

impl<T> IdleSlot<T> {
    /// 生产用构造：空闲阈值取 `MDGO_MODEL_IDLE_SECS`（默认 20 分钟）。
    pub(crate) const fn new(label: &'static str) -> Self {
        Self {
            label,
            idle: Duration::from_secs(DEFAULT_IDLE_SECS),
            session: Mutex::new(None),
            last_used_ms: AtomicU64::new(0),
        }
    }

    /// 测试用构造：显式阈值（不读环境变量，避免并行测试互相干扰）。
    #[cfg(test)]
    pub(crate) const fn with_timeout(label: &'static str, idle: Duration) -> Self {
        Self {
            label,
            idle,
            session: Mutex::new(None),
            last_used_ms: AtomicU64::new(0),
        }
    }

    /// 生效的空闲阈值：环境变量 > 构造值。
    fn effective_idle(&self) -> Duration {
        match std::env::var("MDGO_MODEL_IDLE_SECS") {
            Ok(v) if !v.trim().is_empty() => match v.trim().parse::<u64>() {
                Ok(secs) if secs > 0 => Duration::from_secs(secs),
                _ => self.idle,
            },
            _ => self.idle,
        }
    }

    fn touch(&self) {
        self.last_used_ms.store(now_ms(), Ordering::Relaxed);
    }

    /// 是否已加载（诊断/测试用）。
    pub(crate) fn is_loaded(&self) -> bool {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// 取用会话：无会话时调用 `build` 加载；返回的 guard 持有锁到释放为止。
    ///
    /// 加载失败会把错误原样返回（调用方决定降级还是上抛），槽保持"未加载"状态，
    /// 下次取用会重试。
    pub(crate) fn acquire<F>(&self, build: F) -> Result<IdleGuard<'_, T>, String>
    where
        F: FnOnce() -> Result<T, String>,
    {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let t0 = Instant::now();
            let loaded = build()?;
            *guard = Some(loaded);
            log::info!(
                "[onnx] {} 会话已加载（{}ms）",
                self.label,
                t0.elapsed().as_millis()
            );
        }
        self.touch();
        Ok(IdleGuard {
            slot: self,
            guard,
        })
    }

    /// 强制卸载（不管空闲多久）；返回是否真的卸载了。用于"关闭开关即释放"。
    pub(crate) fn force_unload(&self) -> bool {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return false;
        }
        *guard = None;
        log::info!("[onnx] {} 会话已手动卸载（释放显存）", self.label);
        true
    }
}

impl<T: Send> Reapable for IdleSlot<T> {
    fn unload_if_idle(&self) -> bool {
        // 先加锁：若此刻有推理在跑，这里会阻塞，直到它结束（不会误杀在途会话）
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return false;
        }
        let last = self.last_used_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false; // 刚加载还没走完 touch（理论不可达）
        }
        let idle_for = now_ms().saturating_sub(last);
        let limit = self.effective_idle().as_millis() as u64;
        if idle_for < limit {
            return false;
        }
        *guard = None;
        log::info!(
            "[onnx] {} 会话空闲 {}s（阈值 {}s），已卸载并释放显存",
            self.label,
            idle_for / 1000,
            limit / 1000
        );
        true
    }
}

/// 取用期间持有的守卫：`Deref` 到会话，`Drop` 时刷新最近使用时间。
pub(crate) struct IdleGuard<'a, T> {
    slot: &'a IdleSlot<T>,
    guard: MutexGuard<'a, Option<T>>,
}

impl<T> Deref for IdleGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.guard
            .as_ref()
            .expect("会话在持有 guard 期间被卸载（不应发生：卸载需要同一把锁）")
    }
}

impl<T> DerefMut for IdleGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.guard
            .as_mut()
            .expect("会话在持有 guard 期间被卸载（不应发生：卸载需要同一把锁）")
    }
}

impl<T> Drop for IdleGuard<'_, T> {
    fn drop(&mut self) {
        // 在释放锁之前刷新时间戳：保证"刚用完"不会被下一轮清理当成空闲
        self.slot.touch();
    }
}

// ─── 全局注册表 + 清理线程 ───

static SLOTS: Mutex<Vec<&'static dyn Reapable>> = Mutex::new(Vec::new());
static REAPER_STARTED: AtomicBool = AtomicBool::new(false);

/// 注册一个槽（幂等：同一地址只注册一次）。在模块首次初始化时调用。
pub(crate) fn register(slot: &'static dyn Reapable) {
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let ptr = slot as *const dyn Reapable as *const ();
    if slots
        .iter()
        .any(|s| (*s as *const dyn Reapable as *const ()) == ptr)
    {
        return;
    }
    slots.push(slot);
    drop(slots);
    // 注册即确保清理线程在跑：任何加载了模型的进程（含 benchmark）都能获得空闲卸载能力
    spawn_reaper();
}

/// 立即对所有已注册槽执行一次空闲检查（测试用；生产走后台线程）。
#[cfg(test)]
pub(crate) fn reap_all_once() {
    let slots: Vec<&'static dyn Reapable> = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for slot in slots {
        slot.unload_if_idle();
    }
}

/// 启动后台清理线程（幂等）。周期取 `MDGO_MODEL_REAP_SECS`（默认 60s）。
pub(crate) fn spawn_reaper() {
    if REAPER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let interval = Duration::from_secs(env_secs("MDGO_MODEL_REAP_SECS", DEFAULT_REAP_SECS).max(1));
    let spawned = std::thread::Builder::new()
        .name("mdgo-model-reaper".to_string())
        .spawn(move || loop {
            std::thread::sleep(interval);
            // 快照一份，避免持有注册表锁去卸载（卸载会拿各槽自己的锁）
            let slots: Vec<&'static dyn Reapable> = SLOTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for slot in slots {
                slot.unload_if_idle();
            }
        });
    match spawned {
        Ok(_) => log::info!(
            "[onnx] 模型空闲清理线程已启动（周期 {}s，空闲阈值 {}s）",
            interval.as_secs(),
            env_secs("MDGO_MODEL_IDLE_SECS", DEFAULT_IDLE_SECS)
        ),
        Err(e) => {
            REAPER_STARTED.store(false, Ordering::SeqCst);
            log::warn!("[onnx] 启动模型空闲清理线程失败（模型将常驻）: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// 取用会加载一次；再次取用复用（不重复 build）
    #[test]
    fn acquire_loads_once() {
        let slot: IdleSlot<u32> = IdleSlot::with_timeout("test-once", Duration::from_secs(3600));
        let builds = AtomicUsize::new(0);
        let build = || {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(42u32)
        };
        assert_eq!(*slot.acquire(build).unwrap(), 42);
        assert_eq!(*slot.acquire(build).unwrap(), 42);
        assert_eq!(builds.load(Ordering::SeqCst), 1, "会话应复用");
        assert!(slot.is_loaded());
    }

    /// 空闲超时 → 卸载；下次取用自动重建
    #[test]
    fn idle_unloads_and_reloads() {
        let slot: IdleSlot<u32> = IdleSlot::with_timeout("test-idle", Duration::from_millis(0));
        let builds = AtomicUsize::new(0);
        let build = || {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(7u32)
        };
        assert_eq!(*slot.acquire(build).unwrap(), 7);
        assert!(slot.is_loaded());
        // 阈值 0 → 任何时刻都算空闲
        assert!(slot.unload_if_idle(), "空闲超时应卸载");
        assert!(!slot.is_loaded());
        assert!(!slot.unload_if_idle(), "已卸载时再调用应返回 false");
        // 再次取用 → 重建
        assert_eq!(*slot.acquire(build).unwrap(), 7);
        assert_eq!(builds.load(Ordering::SeqCst), 2, "卸载后必须重建");
    }

    /// 未超时 → 不卸载（阈值 1 小时）
    #[test]
    fn not_idle_keeps_session() {
        let slot: IdleSlot<u32> = IdleSlot::with_timeout("test-keep", Duration::from_secs(3600));
        drop(slot.acquire(|| Ok(1u32)).expect("加载"));
        assert!(!slot.unload_if_idle(), "刚用过不应卸载");
        assert!(slot.is_loaded());
    }

    /// 强行卸载（关闭开关场景）无视时间阈值
    #[test]
    fn force_unload_ignores_timeout() {
        let slot: IdleSlot<u32> = IdleSlot::with_timeout("test-force", Duration::from_secs(3600));
        drop(slot.acquire(|| Ok(1u32)).expect("加载"));
        assert!(slot.force_unload());
        assert!(!slot.is_loaded());
        assert!(!slot.force_unload(), "重复卸载返回 false");
    }

    /// 注册表 + 一次清理：空闲槽被卸载，忙碌槽保留（覆盖 reaper 的迭代逻辑）
    #[test]
    fn reaper_reaps_only_idle_slots() {
        let idle: &'static IdleSlot<u32> =
            Box::leak(Box::new(IdleSlot::with_timeout("test-reap-idle", Duration::from_millis(0))));
        let busy: &'static IdleSlot<u32> =
            Box::leak(Box::new(IdleSlot::with_timeout("test-reap-busy", Duration::from_secs(3600))));
        register(idle);
        register(busy);
        drop(idle.acquire(|| Ok(1u32)).expect("加载"));
        drop(busy.acquire(|| Ok(2u32)).expect("加载"));
        reap_all_once();
        assert!(!idle.is_loaded(), "空闲槽应被清理线程卸载");
        assert!(busy.is_loaded(), "未超时的槽必须保留");
    }

    /// 端到端机制：后台线程按周期清理 → 卸载后取用自动重建（模拟 20 分钟空闲卸载）
    #[test]
    fn background_reaper_unloads_then_acquire_reloads() {
        let slot: &'static IdleSlot<u32> =
            Box::leak(Box::new(IdleSlot::with_timeout("test-bg", Duration::from_millis(10))));
        register(slot);
        let builds = AtomicUsize::new(0);
        let b = || {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(9u32)
        };
        assert_eq!(*slot.acquire(b).expect("首次加载"), 9);
        // 等过空闲阈值，再模拟一次清理线程的 tick
        std::thread::sleep(Duration::from_millis(30));
        reap_all_once();
        assert!(!slot.is_loaded(), "后台清理应卸载空闲会话");
        // 再次使用 → 自动重建
        assert_eq!(*slot.acquire(b).expect("重建"), 9);
        assert_eq!(builds.load(Ordering::SeqCst), 2, "卸载后必须重建一次");
    }

    /// 加载失败不污染槽：下次取用会重试
    #[test]
    fn failed_build_keeps_slot_empty() {
        let slot: IdleSlot<u32> = IdleSlot::with_timeout("test-fail", Duration::from_secs(3600));
        let err = match slot.acquire(|| Err::<u32, _>("boom".to_string())) {
            Ok(_) => panic!("构建失败时必须返回 Err"),
            Err(e) => e,
        };
        assert_eq!(err, "boom");
        assert!(!slot.is_loaded());
        assert_eq!(*slot.acquire(|| Ok(5u32)).unwrap(), 5);
    }
}
