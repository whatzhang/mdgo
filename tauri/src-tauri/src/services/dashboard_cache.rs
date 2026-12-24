//! Dashboard 慢数据源的异步 TTL 缓存：
//! - 命中直接返回 `Arc`，不占用 `spawn_blocking`；
//! - 过期（非 force）立即返回旧值，同时只启动一个后台刷新（stale-while-revalidate）；
//! - 同 key 并发 miss/force 共享一次加载（包括失败结果）；
//! - 后台刷新失败后按 5s/10s/20s… 退避，避免轮询制造重试风暴；
//! - 加载期间不持有全局锁，不同 key 互不阻塞。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dashmap::DashMap;

const MAX_ENTRIES: usize = 128;
const BACKGROUND_RETRY_BASE: Duration = Duration::from_secs(5);

struct Stored<V> {
    value: Arc<V>,
    stored_at: Instant,
}

struct Attempt<V> {
    result: Result<Arc<V>, String>,
    finished_at: Instant,
}

struct CacheState<V> {
    stored: Option<Stored<V>>,
    /// 最近一次加载（成功或失败）的结果，供同批等待者共享，避免失败时串行重跑。
    last_attempt: Option<Attempt<V>>,
    background_failures: u32,
    background_backoff_until: Option<Instant>,
}

impl<V> Default for CacheState<V> {
    fn default() -> Self {
        Self {
            stored: None,
            last_attempt: None,
            background_failures: 0,
            background_backoff_until: None,
        }
    }
}

struct CacheEntry<V> {
    state: Mutex<CacheState<V>>,
    /// 串行化同一 key 的实际加载；只在 async 路径持有，不阻塞 Tokio worker。
    gate: tokio::sync::Mutex<()>,
    /// 只允许一个 SWR 后台任务排队；后台完成后清除。
    refresh_queued: AtomicBool,
}

impl<V> CacheEntry<V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(CacheState::default()),
            gate: tokio::sync::Mutex::new(()),
            refresh_queued: AtomicBool::new(false),
        }
    }
}

enum Snapshot<V> {
    Fresh(Arc<V>),
    Stale(Arc<V>),
    Miss,
}

#[derive(Clone, Copy)]
enum LoadMode {
    /// 首次 miss：如果等待期间其他请求已经写入结果，直接复用。
    InitialMiss,
    Force,
    Background,
}

/// 无全局锁的 SWR 缓存。`V` 不需要 Clone（外部缓存值是小 DTO，命中返回 Arc）。
pub struct SwrCache<V> {
    entries: DashMap<String, Arc<CacheEntry<V>>>,
}

impl<V> SwrCache<V> {
    pub fn new() -> Self {
        Self {
            entries: DashMap::new(),
        }
    }

    fn entry_for(&self, key: &str) -> Arc<CacheEntry<V>> {
        if let Some(entry) = self.entries.get(key) {
            return entry.value().clone();
        }
        // 按 key 数封顶，避免长生命周期内打开大量知识库导致 cache 无界增长。
        if self.entries.len() >= MAX_ENTRIES {
            let victim = self
                .entries
                .iter()
                .find(|entry| entry.key().as_str() != key)
                .map(|entry| entry.key().clone());
            if let Some(victim) = victim {
                self.entries.remove(&victim);
            }
        }
        let inserted = self
            .entries
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(CacheEntry::new()));
        Arc::clone(&*inserted)
    }

    fn snapshot(&self, entry: &CacheEntry<V>, ttl: Duration) -> Snapshot<V> {
        let state = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.stored.as_ref() {
            None => Snapshot::Miss,
            Some(stored) if stored.stored_at.elapsed() < ttl => {
                Snapshot::Fresh(stored.value.clone())
            }
            Some(stored) => Snapshot::Stale(stored.value.clone()),
        }
    }

    pub async fn get_or_load<F>(
        &self,
        key: &str,
        ttl: Duration,
        force: bool,
        loader: F,
    ) -> Result<Arc<V>, String>
    where
        V: Send + Sync + 'static,
        F: FnOnce() -> Result<V, String> + Send + 'static,
    {
        let entry = self.entry_for(key);
        if force {
            return entry
                .load(LoadMode::Force, Instant::now(), loader)
                .await;
        }
        match self.snapshot(&entry, ttl) {
            Snapshot::Fresh(value) => Ok(value),
            Snapshot::Stale(value) => {
                let may_refresh = {
                    let state = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                    state
                        .background_backoff_until
                        .map(|until| Instant::now() >= until)
                        .unwrap_or(true)
                };
                let requested_at = Instant::now();
                if may_refresh && !entry.refresh_queued.swap(true, Ordering::AcqRel) {
                    let background = Arc::clone(&entry);
                    tokio::spawn(async move {
                        if let Err(error) = background
                            .load(LoadMode::Background, requested_at, loader)
                            .await
                        {
                            log::warn!("[dashboard] SWR 后台刷新失败: {error}");
                        }
                        background.refresh_queued.store(false, Ordering::Release);
                    });
                }
                Ok(value)
            }
            Snapshot::Miss => {
                entry
                    .load(LoadMode::InitialMiss, Instant::now(), loader)
                    .await
            }
        }
    }
}

impl<V> CacheEntry<V> {
    async fn load<F>(
        &self,
        mode: LoadMode,
        requested_at: Instant,
        loader: F,
    ) -> Result<Arc<V>, String>
    where
        V: Send + Sync + 'static,
        F: FnOnce() -> Result<V, String> + Send + 'static,
    {
        let _gate = self.gate.lock().await;
        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // 该次加载在本调用者到达之后已经完成（成功或失败）：同批等待者共享结果，
            // 包括 Err，避免失败后每个等待者依次重跑 loader。
            if let Some(attempt) = state.last_attempt.as_ref() {
                if attempt.finished_at >= requested_at {
                    return attempt.result.clone();
                }
            }
            if matches!(mode, LoadMode::InitialMiss) {
                if let Some(stored) = state.stored.as_ref() {
                    return Ok(stored.value.clone());
                }
            }
            // Force/Background 只复用不早于点击/调度时刻的已完成结果；更早的旧值必须重载。
            if matches!(mode, LoadMode::Force | LoadMode::Background) {
                if let Some(stored) = state.stored.as_ref() {
                    if stored.stored_at >= requested_at {
                        return Ok(stored.value.clone());
                    }
                }
            }
        }

        let outcome = match tokio::task::spawn_blocking(loader).await {
            Ok(result) => result,
            Err(error) => Err(format!("后台数据加载任务失败: {error}")),
        };
        let finished_at = Instant::now();
        match outcome {
            Ok(value) => {
                let value = Arc::new(value);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.stored = Some(Stored {
                    value: Arc::clone(&value),
                    stored_at: finished_at,
                });
                state.last_attempt = Some(Attempt {
                    result: Ok(Arc::clone(&value)),
                    finished_at,
                });
                state.background_failures = 0;
                state.background_backoff_until = None;
                Ok(value)
            }
            Err(error) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.last_attempt = Some(Attempt {
                    result: Err(error.clone()),
                    finished_at,
                });
                if matches!(mode, LoadMode::Background) {
                    let failures = state.background_failures.saturating_add(1);
                    state.background_failures = failures;
                    let factor = 1u32 << failures.saturating_sub(1).min(6);
                    state.background_backoff_until = Some(
                        finished_at
                            + BACKGROUND_RETRY_BASE.saturating_mul(factor),
                    );
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_misses_share_one_loader() {
        let cache = Arc::new(SwrCache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let calls = Arc::clone(&calls);
                *cache
                    .get_or_load("same", Duration::from_secs(30), false, move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(40));
                        Ok(42)
                    })
                    .await
                    .unwrap()
            }));
        }
        for handle in handles {
            assert_eq!(handle.await.unwrap(), 42);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_failures_share_one_loader() {
        let cache = Arc::new(SwrCache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let calls = Arc::clone(&calls);
                let result: Result<Arc<u32>, String> = cache
                    .get_or_load("fail", Duration::from_secs(30), true, move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(40));
                        Err("boom".to_string())
                    })
                    .await;
                result.err().as_deref().map(str::to_string)
            }));
        }
        for handle in handles {
            assert_eq!(handle.await.unwrap().as_deref(), Some("boom"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_value_returns_immediately_and_refreshes_once() {
        let cache = Arc::new(SwrCache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let first_calls = Arc::clone(&calls);
        let first = cache
            .get_or_load("k", Duration::from_millis(20), false, move || {
                first_calls.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            })
            .await
            .unwrap();
        assert_eq!(*first, 1);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let second_calls = Arc::clone(&calls);
        let stale = cache
            .get_or_load("k", Duration::from_millis(20), false, move || {
                second_calls.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                Ok(2)
            })
            .await
            .unwrap();
        assert_eq!(*stale, 1, "SWR 必须同步返回旧值");

        // 后台刷新完成前再次读取同一 key 也只返回旧值，不启动第二次刷新。
        let third_calls = Arc::clone(&calls);
        let still = cache
            .get_or_load("k", Duration::from_millis(20), false, move || {
                third_calls.fetch_add(1, Ordering::SeqCst);
                Ok(3)
            })
            .await
            .unwrap();
        assert_eq!(*still, 1);

        tokio::time::sleep(Duration::from_millis(90)).await;
        let fresh = cache
            .get_or_load("k", Duration::from_millis(20), false, || {
                panic!("fresh hit must not call loader")
            })
            .await
            .unwrap();
        assert_eq!(*fresh, 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_force_refreshes_coalesce() {
        let cache = Arc::new(SwrCache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        cache
            .get_or_load("k", Duration::from_secs(30), false, || Ok(0))
            .await
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let calls = Arc::clone(&calls);
                *cache
                    .get_or_load("k", Duration::from_secs(30), true, move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(80));
                        Ok(1)
                    })
                    .await
                    .unwrap()
            }));
        }
        for handle in handles {
            assert_eq!(handle.await.unwrap(), 1);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
