//! ONNX Runtime 共享层：Environment / Session 构建 / 显存闸门 / 可恢复降级。
//!
//! # 为什么单独一层
//!
//! embedding 与 reranker 原先各自维护一份：
//! - ORT `Environment`（进程内只允许一个，被两处重复实现）；
//! - `DirectML` 优先 + 提交失败回落 CPU（Intel macOS 固定使用 CPU）；
//! - 降级状态（embedding 有"下次恢复"，reranker 没有 → 一次失败永久慢）。
//!
//! 本模块把这四件事收敛为单一实现，语义如下：
//!
//! 1. **一个 Environment**：进程级单例，两个模型共用；
//! 2. **EP 策略**：[`EpPolicy`] 三档（自动/强制 GPU/强制 CPU）；
//! 3. **显存闸门**：`Auto` 下先探测可用显存，低于 `min_free_vram_mb` 就不上 GPU
//!    （避免"提交成功但一跑就 OOM/换页"——WDDM 超卖时后者是静默变慢，最难排查）；
//! 4. **可恢复降级**：[`DowngradeGuard`] 记录"本次会话已降级"，下一次调用前允许重试 GPU，
//!    且带冷却时间，避免每批都重建 session。
//!
//! # 平台
//!
//! - Windows：DirectML GPU，失败回落 CPU；
//! - macOS Apple Silicon：现有 `ort` 后端；
//! - macOS Intel：仅 CPU，动态加载随 Intel 安装包分发的官方 ORT 1.23.2
//!   x86_64 动态库（`load-dynamic` + API 23，不走 ort-sys 的预编译下载）。
//!
//! # 可见性
//!
//! 仅 crate 内使用（`pub(crate)`）：不属于对外 API 面。

pub(crate) mod feed;
pub(crate) mod idle;

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
use std::path::PathBuf;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use ort::environment::Environment;
use ort::session::Session;

/// ONNX Runtime 执行提供者策略（Gpu/Cpu 供评测与显式覆盖使用，生产默认 Auto）。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EpPolicy {
    /// 优先 GPU；可用显存不足或 GPU 提交失败 → CPU（推荐默认）
    Auto,
    /// 强制 GPU（提交失败即报错，不降级）；Intel macOS 固定降级为 CPU
    Gpu,
    /// 强制 CPU（评测/无 GPU 环境）
    Cpu,
}

impl EpPolicy {
    #[allow(dead_code)]
    pub(crate) fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "gpu" => Ok(Self::Gpu),
            "cpu" => Ok(Self::Cpu),
            other => Err(format!(
                "非法 EP 策略 `{other}`（应为 auto | gpu | cpu）"
            )),
        }
    }
}

/// 一次 Session 构建的规格。
pub(crate) struct SessionSpec<'a> {
    pub model_path: &'a Path,
    /// 日志前缀（"embedding" / "reranker"），仅用于可观测性
    pub label: &'a str,
    pub ep: EpPolicy,
    /// 显存闸门：可用显存低于该值时不使用 GPU（0 = 不检查）
    #[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), allow(dead_code))]
    pub min_free_vram_mb: u64,
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
static ORT_DYLIB_PATH: OnceLock<PathBuf> = OnceLock::new();

/// 登记 Intel macOS 随包分发的 ONNX Runtime CPU 动态库路径。
///
/// 由 Tauri `setup` 在首次推理前调用；必须在 [`environment`] 的首次初始化前设置。
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub(crate) fn set_dylib_path(path: PathBuf) {
    let _ = ORT_DYLIB_PATH.set(path);
}

/// 进程级 ORT Environment（每个进程只允许一个）。
pub(crate) fn environment() -> Result<&'static Environment, String> {
    static ENV: OnceLock<Environment> = OnceLock::new();
    if let Some(e) = ENV.get() {
        return Ok(e);
    }
    static INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if ENV.get().is_none() {
        // Intel macOS：官方 x86_64 包只提供 dylib，使用 ort 的动态加载模式，
        // 并锁定到其最后支持的 ORT API 23（ONNX Runtime 1.23.2）的纯 CPU 构建。
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        let env = {
            let path = ORT_DYLIB_PATH
                .get()
                .cloned()
                .or_else(|| {
                    std::env::var_os("ORT_DYLIB_PATH")
                        .filter(|path| !path.is_empty())
                        .map(PathBuf::from)
                })
                .ok_or_else(|| {
                    "Intel macOS 未找到 ONNX Runtime CPU 动态库（libonnxruntime.dylib）：\
                     请安装完整应用包、执行 scripts/fetch-ort-intel-macos.sh，或设置 ORT_DYLIB_PATH"
                        .to_string()
                })?;
            if !path.is_file() {
                return Err(format!(
                    "Intel macOS 的 ONNX Runtime CPU 动态库不存在: {}（请设置 ORT_DYLIB_PATH 或重新安装完整应用）",
                    path.display()
                ));
            }
            ort::init_from(&path)
                .map_err(|e| {
                    format!(
                        "加载 Intel macOS ONNX Runtime CPU 动态库失败（{}）: {e}",
                        path.display()
                    )
                })?
                .build()
                .map_err(|e| format!("初始化 ONNX Runtime 环境失败: {e}"))?
        };
        #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
        let env = ort::init()
            .build()
            .map_err(|e| format!("初始化 ONNX Runtime 环境失败: {e}"))?;
        let _ = ENV.set(env);
    }
    ENV.get()
        .ok_or_else(|| "ONNX Runtime 环境初始化失败".to_string())
}

/// 当前 GPU 可用显存（MiB）。探测失败（无 nvidia-smi / 非 NVIDIA / 超时）返回 `None`。
///
/// 用 `nvidia-smi` 而非 DXGI：无需额外依赖，跨 Windows/macOS（macOS 无该命令 → None）。
/// 只在建 Session 时调用（低频），超时 2s 避免拖住启动。
#[allow(dead_code)]
pub(crate) fn free_vram_mb() -> Option<u64> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"]);
    // Windows：CREATE_NO_WINDOW，避免从 GUI 进程 spawn 控制台程序时闪现黑色终端窗口
    //（与 commands::system 的 apply_no_window 同策略；macOS/Linux 无此问题）
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    // 子进程输出可能阻塞：用线程 + 超时兜底（不引入额外依赖）
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = cmd.output();
        let _ = tx.send(out.ok().map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        }));
    });
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Some(txt)) => txt.parse::<u64>().ok(),
        _ => None,
    }
}

/// 构建 Session：按 [`EpPolicy`] 选择执行提供者，`Auto` 下带显存闸门与 CPU 回落。
pub(crate) fn build_session(spec: &SessionSpec<'_>) -> Result<Session, String> {
    // Intel macOS 只有官方 CPU 版 ORT 动态库；无论调用方请求 Auto 还是 Gpu，
    // 都直接走 CPU，不尝试加载/注册任何 GPU 执行提供者。
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        if spec.ep != EpPolicy::Cpu {
            log::info!(
                "[onnx] {} Intel macOS 仅支持 CPU EP，忽略请求的 {:?}",
                spec.label,
                spec.ep
            );
        }
        return cpu_session(spec.model_path, spec.label);
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        match spec.ep {
            EpPolicy::Cpu => cpu_session(spec.model_path, spec.label),
            EpPolicy::Gpu => gpu_session(spec.model_path, spec.label),
            EpPolicy::Auto => {
                if spec.min_free_vram_mb > 0 {
                    if let Some(free) = free_vram_mb() {
                        if free < spec.min_free_vram_mb {
                            log::warn!(
                                "[onnx] {} 可用显存 {} MiB < 门槛 {} MiB，本次使用 CPU EP",
                                spec.label,
                                free,
                                spec.min_free_vram_mb
                            );
                            return cpu_session(spec.model_path, spec.label);
                        }
                    }
                }
                match gpu_session(spec.model_path, spec.label) {
                    Ok(s) => Ok(s),
                    Err(e) => {
                        log::warn!(
                            "[onnx] {} GPU EP 初始化失败，回落 CPU: {}",
                            spec.label,
                            e
                        );
                        cpu_session(spec.model_path, spec.label)
                    }
                }
            }
        }
    }
}

/// 纯 CPU Session（无执行提供者 = ORT 默认 CPU EP）。
pub(crate) fn cpu_session(model_path: &Path, label: &str) -> Result<Session, String> {
    let session = Session::builder(environment()?)
        .map_err(|e| format!("创建 ONNX Runtime 配置失败（CPU）: {e}"))?
        .commit_from_file(model_path)
        .map_err(|e| format!("加载 ONNX 模型失败（CPU，{}）: {e}", model_path.display()))?;
    log::info!("[onnx] {} 使用 CPU EP: {}", label, model_path.display());
    Ok(session)
}

/// 强制 DirectML 的 Session（Windows）；不支持的平台回落到 CPU。
#[allow(dead_code)]
fn gpu_session(model_path: &Path, label: &str) -> Result<Session, String> {
    #[cfg(not(target_os = "windows"))]
    {
        // 非 Windows：目前没有可用的 GPU EP 分支，保守回落 CPU。
        // Intel macOS 在 build_session 中已直接固定为 CPU，不会走到这里。
        let _ = label;
        return cpu_session(model_path, label);
    }

    #[cfg(target_os = "windows")]
    {
        let mut builder = Session::builder(environment()?)
            .map_err(|e| format!("创建 ONNX Runtime 配置失败: {e}"))?
            .with_execution_providers([ort::ep::DirectML::default().build()])
            .map_err(|e| format!("设置 DirectML GPU 执行提供者失败: {e}"))?;
        let session = builder
            .commit_from_file(model_path)
            .map_err(|e| format!("加载 ONNX 模型失败: {e}"))?;
        log::info!("[onnx] {} 使用 DirectML GPU: {}", label, model_path.display());
        Ok(session)
    }
}

/// 降级守卫：记录"当前是否已降级到 CPU"，并保证**下一次调用会重试 GPU**（带冷却）。
///
/// 语义对齐 embedding 现有的 `CPU_DOWNGRADED` + `restore_gpu_session_if_needed`：
/// 一次 OOM 只影响当次调用，不让整个进程余生跑 CPU；同时冷却窗口内的连续失败
/// 不会反复重建 Session（重建本身就要几百 ms，且在显存紧张时会加剧抖动）。
pub(crate) struct DowngradeGuard {
    /// 上次降级的时间点（0 = 从未降级）；用 Instant 无法放进原子量，这里存 epoch 毫秒
    last_ms: AtomicU64,
    /// 冷却时长：窗口内不重试 GPU
    cooldown: Duration,
}

impl DowngradeGuard {
    pub(crate) const fn new(cooldown: Duration) -> Self {
        Self {
            last_ms: AtomicU64::new(0),
            cooldown,
        }
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// 标记本次降级。
    pub(crate) fn mark(&self) {
        self.last_ms.store(Self::now_ms(), Ordering::Relaxed);
    }

    /// 是否应当尝试恢复 GPU：从未降级 → 不需要；处于冷却期 → 不尝试。
    pub(crate) fn should_retry_gpu(&self) -> bool {
        let last = self.last_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let elapsed_ms = Self::now_ms().saturating_sub(last);
        elapsed_ms >= self.cooldown.as_millis() as u64
    }

    /// 恢复成功：清除标记。
    pub(crate) fn clear(&self) {
        self.last_ms.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ep_policy_parse() {
        assert_eq!(EpPolicy::parse("auto").unwrap(), EpPolicy::Auto);
        assert_eq!(EpPolicy::parse("gpu").unwrap(), EpPolicy::Gpu);
        assert_eq!(EpPolicy::parse("cpu").unwrap(), EpPolicy::Cpu);
        assert!(EpPolicy::parse("tensorrt").is_err());
    }

    #[test]
    fn downgrade_guard_cooldown_and_recovery() {
        let g = DowngradeGuard::new(Duration::from_millis(50));
        // 未降级 → 不需要重试
        assert!(!g.should_retry_gpu());
        g.mark();
        // 冷却期内不重试
        assert!(!g.should_retry_gpu());
        std::thread::sleep(Duration::from_millis(60));
        // 冷却结束 → 应重试
        assert!(g.should_retry_gpu());
        g.clear();
        assert!(!g.should_retry_gpu(), "恢复成功后回到初始状态");
    }

    #[test]
    fn environment_is_singleton() {
        // 同进程两次调用必须拿到同一个地址（OnceLock 语义）
        let a = environment().expect("env");
        let b = environment().expect("env");
        assert!(std::ptr::eq(a, b));
    }
}
