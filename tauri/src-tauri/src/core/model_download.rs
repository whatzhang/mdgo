use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// embedding 模型的进程内下载状态（供设置页实时显示；不是持久配置）。
static EMBEDDING_DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// 当前清单里所有文件的字节数之和（用于设置页进度和磁盘空间预检）。
pub const EMBEDDING_TOTAL_BYTES: u64 = 2_289_582_685;
pub const RERANKER_TOTAL_BYTES: u64 = 1_129_559_171;

pub fn embedding_downloading() -> bool {
    EMBEDDING_DOWNLOADING.load(Ordering::Acquire)
}

struct DownloadingFlagGuard;
impl Drop for DownloadingFlagGuard {
    fn drop(&mut self) {
        EMBEDDING_DOWNLOADING.store(false, Ordering::Release);
    }
}

/// 读取下载临时目录的当前字节数；UI 用它显示进度，失败/未开始返回 0。
/// 不读已完成目录（已完成由缓存就绪标志判断），也不访问缓存以外的路径。
pub fn temporary_download_bytes(name: &str) -> u64 {
    let dir = model_root_dir().join(format!("{name}.download"));
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

// ─── 下载源配置 ───
//
// 模型从 HuggingFace 官方仓库逐文件直链下载，不再依赖自托管
// GitHub/Gitee Release 的 zip 包。按顺序依次尝试以下源：
// 1. ModelScope（国内可达的 HF 仓库镜像，阿里系 CDN，最稳定）
// 2. 中国境内官方镜像：hf-mirror.com（注意：其 LFS 大文件会回源到 AWS CDN）
// 3. HuggingFace 主站（全球）：huggingface.co
// 每个文件先尝试前面的源，全部失败后自动切换到下一个源。

/// HuggingFace 官方主站
pub const HF_ENDPOINT: &str = "https://huggingface.co";
/// HuggingFace 中国境内官方镜像
pub const HF_ENDPOINT_MIRROR: &str = "https://hf-mirror.com";
/// ModelScope 首选源（HF 仓库镜像，URL 模板为 /models/{repo}/resolve/master/{path}）
pub const HF_ENDPOINT_MODELSCOPE: &str = "https://modelscope.cn";

// ─── Embedding 模型（BGE-M3，2026-12-12 由 Qwen3-Embedding-0.6B 切换）───

/// 模型名称（缓存目录名，与仓库目录一致）
pub const MODEL_NAME: &str = "bge-m3";
/// HuggingFace 仓库（Xenova 导出版；24 层 XLM-R，1024 维，原生窗口 8194）
pub const MODEL_REPO: &str = "Xenova/bge-m3";
/// 固定 revision（commit SHA）：避免默认分支漂移导致不同用户拿到不同权重。
/// 镜像（hf-mirror）同样支持 `resolve/{sha}/`；ModelScope 无该 commit 时回退 master。
pub const MODEL_REVISION: &str = "4de13258303883538bd53b696b452bf8099f0858";
/// 文件映射：(仓库内路径, 本地文件名, 受信任 SHA-256)。
///
/// 摘要来自固定的 HuggingFace revision（见 [`MODEL_REVISION`]）。镜像可以在
/// 分支上移动，但只有字节与这些摘要完全一致才会安装；小文件的
/// config/tokenizer 与权重一样是完整性边界，而不是只检查“能解析”。
///
/// 注意：BGE-M3 的 ONNX 权重是**外部数据**形态（`model.onnx` 0.6MB + `model.onnx_data` 2.16GB），
/// 两个文件必须同目录，ORT 会按 `<model>.onnx_data` 约定自动加载。
pub const MODEL_FILES: &[(&str, &str, &str)] = &[
    (
        "config.json",
        "config.json",
        "734a79bf12d388c1467a4e3ab625f45de7f6906cffcfb93a1eca1787504bed95",
    ),
    (
        "tokenizer.json",
        "tokenizer.json",
        "6710678b12670bc442b99edc952c4d996ae309a7020c1fa0096dd245c2faf790",
    ),
    (
        "tokenizer_config.json",
        "tokenizer_config.json",
        "7e4c1cc848840aeccdd763458c18dd525eb0f795c992e00ebe9c28554e7db2d4",
    ),
    (
        "special_tokens_map.json",
        "special_tokens_map.json",
        "8c785abebea9ae3257b61681b4e6fd8365ceafde980c21970d001e834cf10835",
    ),
    (
        "sentencepiece.bpe.model",
        "sentencepiece.bpe.model",
        "cfc8146abe2a0488e9e2a0c56de7952f7c11ab059eca145a0a727afce0db2865",
    ),
    (
        "onnx/model.onnx",
        "model.onnx",
        "5d89a0010dd39aa2cfa8b22bb49f06904c5bbf5877135f877da419480f40cde3",
    ),
    (
        "onnx/model.onnx_data",
        "model.onnx_data",
        "1eebfb28493f67bba03ce0ef64bfdc7fc5a3bd9d7493f818bb1d78cd798416b4",
    ),
];

/// 模型完整性必需文件（与 embedding::ensure_initialized 一致）
const REQUIRED_FILES: [&str; 6] = [
    "model.onnx",
    "model.onnx_data",
    "tokenizer.json",
    "config.json",
    "tokenizer_config.json",
    "special_tokens_map.json",
];

// ─── Reranker 模型（bge-reranker-base，XLM-R cross-encoder，FP32）───

/// Reranker 模型名称（缓存目录名）
pub const RERANKER_MODEL_NAME: &str = "bge-reranker-base";
/// HuggingFace 仓库（Xenova 导出版；XLM-R base，FP32 单文件约 1.06GB）
pub const RERANKER_MODEL_REPO: &str = "Xenova/bge-reranker-base";
/// 固定 revision（commit SHA）：精排分数缓存键也引用它，换权重即失效
pub const RERANKER_MODEL_REVISION: Option<&str> = Some("280bcc27a84e0b898c251e06fddb25171bd9b101");
/// 文件映射：(仓库内路径, 本地文件名, 受信任 SHA-256)。权重放最后，先下载小文件。
///
/// 说明：
/// 打分：`sigmoid([B,1] logits)`，输出极小、可 batch 16。
/// 本地统一命名 `model.onnx`，与 `rerank::ensure_initialized` 的完整性检查一致。
pub const RERANKER_MODEL_FILES: &[(&str, &str, &str)] = &[
    (
        "config.json",
        "config.json",
        "b6575b9d5be20d6747417c8e20c5a0db1636356e0b6d422d7244c628423c4d4c",
    ),
    (
        "tokenizer.json",
        "tokenizer.json",
        "48564c5c7d3fa64d85d95e65414a542385f88b0f128fd8d4163fd7a57f2be05c",
    ),
    (
        "tokenizer_config.json",
        "tokenizer_config.json",
        "a1d6bc8734a6f635dc158508bef000f8e2e5a759c7d92f984b2c86e5ff53425b",
    ),
    (
        "special_tokens_map.json",
        "special_tokens_map.json",
        "d5469a60db23249c7f8945013d78df30b44b6bf686c6bb4740f4223f77b1b535",
    ),
    (
        "onnx/model.onnx",
        "model.onnx",
        "15b9a8c3da82eddf263df571281166e00e9308fe19d077084b642ebfcaf06d2b",
    ),
];

/// Reranker 完整性必需文件（与 search::rerank::ensure_initialized 一致）
const RERANKER_REQUIRED_FILES: [&str; 5] = [
    "model.onnx",
    "tokenizer.json",
    "config.json",
    "tokenizer_config.json",
    "special_tokens_map.json",
];

/// Reranker 模型缓存目录：{root}/bge-reranker-base/
pub fn reranker_cache_dir() -> PathBuf {
    cache_dir_for(&model_root_dir(), RERANKER_MODEL_NAME)
}

/// Reranker 模型是否已完整下载并部署
pub fn is_reranker_cached() -> bool {
    is_model_cached_impl(&reranker_cache_dir(), &RERANKER_REQUIRED_FILES)
}

/// Reranker 后台下载状态（供「模型信息」卡片展示，不参与下载控制）。
static RERANKER_DOWNLOADING: AtomicBool = AtomicBool::new(false);
static RERANKER_DOWNLOAD_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// 读取 reranker 下载状态快照：`(是否正在下载, 最近一次下载失败原因)`。
/// 下载成功后失败原因清空；开始新一轮下载时也会先清空上一次的失败记录。
pub fn reranker_download_status() -> (bool, Option<String>) {
    let downloading = RERANKER_DOWNLOADING.load(Ordering::SeqCst);
    let error = RERANKER_DOWNLOAD_ERROR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (downloading, error)
}

/// 确保 Reranker 模型已下载并部署到本地缓存目录（复用 Embedding 的下载/校验/部署流程）。
///
/// 下载源优先级与 Embedding 模型一致：ModelScope → hf-mirror → HuggingFace。
pub fn ensure_reranker_downloaded() -> Result<PathBuf, String> {
    RERANKER_DOWNLOADING.store(true, Ordering::SeqCst);
    *RERANKER_DOWNLOAD_ERROR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;

    let result = ensure_model_downloaded_impl(
        &reranker_cache_dir(),
        RERANKER_MODEL_NAME,
        RERANKER_MODEL_REPO,
        RERANKER_MODEL_REVISION,
        RERANKER_MODEL_FILES,
        &RERANKER_REQUIRED_FILES,
    );

    *RERANKER_DOWNLOAD_ERROR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = result.as_ref().err().cloned();
    RERANKER_DOWNLOADING.store(false, Ordering::SeqCst);
    result
}

/// 单文件下载整体超时（小文件适用）
const TOTAL_TIMEOUT: Duration = Duration::from_secs(600);
/// 大权重（model.onnx）下载整体超时：1.1GB 在 <1MB/s 的慢网下也能完成，
/// 避免 600s 内读不完导致自动下载反复失败
const TOTAL_TIMEOUT_LARGE: Duration = Duration::from_secs(1800);
/// 建连超时
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// ─── 缓存目录 ───

/// 模型缓存根目录：使用平台“可清理缓存”目录，不放进会被同步/漫游的应用数据目录。
///
/// 可用环境变量 `MDGO_MODEL_CACHE_DIR` 覆盖（测试/离线部署用）。
/// - Windows: `%LOCALAPPDATA%/mdgo/cache/models/`
/// - macOS:   `~/Library/Caches/mdgo/models/`
/// - Linux:   `$XDG_CACHE_HOME/mdgo/models/` 或 `~/.cache/mdgo/models/`
pub fn model_root_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MDGO_MODEL_CACHE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::cache_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("mdgo-cache"))
        .join("mdgo")
        .join("models")
}

/// 旧版 AppData/Roaming 缓存位置，仅用于一次性迁移。
fn legacy_model_root_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA")
            .ok()
            .map(|p| PathBuf::from(p).join("mdgo").join("models"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME").ok().map(|p| {
            PathBuf::from(p)
                .join("Library")
                .join("Application Support")
                .join("mdgo")
                .join("models")
        })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

/// 迁移旧缓存到平台缓存目录；只移动完整缓存，同卷 rename，失败保留原目录不动。
fn migrate_legacy_cache_if_needed(cache_dir: &Path, name: &str, required: &[&str]) {
    // 显式缓存覆盖（测试/便携部署）绝不能借迁移之名移动用户真实的旧缓存。
    if std::env::var("MDGO_MODEL_CACHE_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return;
    }
    if cache_dir.join(".download_ok").exists()
        && required.iter().all(|f| cache_dir.join(f).exists())
    {
        return;
    }
    let Some(legacy_dir) = legacy_model_root_dir().map(|root| root.join(name)) else {
        return;
    };
    if !legacy_dir.join(".download_ok").exists()
        || !required.iter().all(|f| legacy_dir.join(f).exists())
    {
        return;
    }
    if let Some(parent) = cache_dir.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    match std::fs::rename(&legacy_dir, cache_dir) {
        Ok(()) => log::info!(
            "[model_download] 已迁移旧模型缓存: {} → {}",
            legacy_dir.display(),
            cache_dir.display()
        ),
        Err(e) => log::warn!(
            "[model_download] 旧模型缓存迁移失败（原目录保留，稍后重新校验/下载）: {}",
            e
        ),
    }
}

/// 下载前检查目标缓存所在磁盘可用空间（总量 + 512MB 余量）。
fn ensure_cache_disk_space(root: &Path, required_bytes: u64) -> Result<(), String> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let probe = std::fs::canonicalize(root)
        .or_else(|_| std::fs::canonicalize(root.parent().unwrap_or(root)))
        .unwrap_or_else(|_| root.to_path_buf());
    fn comparable(path: &Path) -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            // canonicalize 返回 \\?\C:\...，而 sysinfo 的挂载点是 C:\。
            // 去掉 verbatim 前缀再做包含比较，否则检查会静默找不到磁盘。
            if let Some(rest) = path.to_string_lossy().strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
        path.to_path_buf()
    }
    let probe = comparable(&probe);
    let disk = disks
        .list()
        .iter()
        .filter(|d| probe.starts_with(comparable(d.mount_point())))
        .max_by_key(|d| d.mount_point().as_os_str().len());
    let Some(disk) = disk else {
        return Ok(());
    };
    let available = disk.available_space();
    // 下载阶段临时目录与最终缓存目录会同时存在（copy_tree 完成后才清理临时目录），
    // 因此峰值需要两份模型 + 余量；只按一份检查会在复制尾段 ENOSPC。
    let required = required_bytes
        .saturating_mul(2)
        .saturating_add(512 * 1024 * 1024);
    if available < required {
        return Err(format!(
            "磁盘空间不足：缓存目录 {} 所在磁盘剩余 {:.2} GB，需要约 {:.2} GB（含安全余量）",
            root.display(),
            available as f64 / 1024.0 / 1024.0 / 1024.0,
            required as f64 / 1024.0 / 1024.0 / 1024.0
        ));
    }
    Ok(())
}

/// 指定模型名的缓存目录：{root}/{name}/
fn cache_dir_for(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

/// 模型缓存目录：{root}/bge-small-zh-v1.5/
pub fn model_cache_dir() -> PathBuf {
    cache_dir_for(&model_root_dir(), MODEL_NAME)
}

/// 下载成功并完成完整性校验的标记文件（存在即认为缓存有效，避免半下载状态被误用）
fn ready_marker_for(cache_dir: &Path) -> PathBuf {
    cache_dir.join(".download_ok")
}

/// 指定缓存目录的模型是否已完整下载并部署
fn is_model_cached_impl(cache_dir: &Path, required_files: &[&str]) -> bool {
    if !ready_marker_for(cache_dir).exists() || !cache_dir.join("model.onnx").exists() {
        return false;
    }
    required_files.iter().all(|f| cache_dir.join(f).exists())
}

/// 模型是否已完整下载并部署到缓存目录
pub fn is_model_cached() -> bool {
    is_model_cached_impl(&model_cache_dir(), &REQUIRED_FILES)
}

// ─── 下载 + 校验 + 部署 ───

/// 确保模型已下载并部署到本地缓存目录。
///
/// 流程：逐文件从 HuggingFace 仓库下载（ModelScope → hf-mirror → 主站）→ 校验 config.json →
/// 部署到缓存目录 → 写入就绪标记。
/// 任一环节失败会清理临时产物并返回错误，调用方下次可重试。
pub fn ensure_model_downloaded() -> Result<PathBuf, String> {
    EMBEDDING_DOWNLOADING.store(true, Ordering::Release);
    let _reset = DownloadingFlagGuard;
    ensure_model_downloaded_impl(
        &model_cache_dir(),
        MODEL_NAME,
        MODEL_REPO,
        Some(MODEL_REVISION),
        MODEL_FILES,
        &REQUIRED_FILES,
    )
}

/// 泛化的模型下载/校验/部署流程。
///
/// `revision = Some(sha)` 时 HuggingFace 系镜像走 `resolve/{sha}/`（固定版本），
/// ModelScope 无该 commit 时回退 `resolve/master/`（跨源一致性由 fingerprint 兜底）。
fn ensure_model_downloaded_impl(
    cache_dir: &Path,
    name: &str,
    repo: &str,
    revision: Option<&str>,
    files: &[(&str, &str, &str)],
    required_files: &[&str],
) -> Result<PathBuf, String> {
    if is_model_cached_impl(cache_dir, required_files) {
        return Ok(cache_dir.to_path_buf());
    }

    let root = model_root_dir();
    migrate_legacy_cache_if_needed(cache_dir, name, required_files);
    if is_model_cached_impl(cache_dir, required_files) {
        return Ok(cache_dir.to_path_buf());
    }
    let required_bytes = match name {
        MODEL_NAME => EMBEDDING_TOTAL_BYTES,
        RERANKER_MODEL_NAME => RERANKER_TOTAL_BYTES,
        _ => 0,
    };
    ensure_cache_disk_space(&root, required_bytes)?;
    std::fs::create_dir_all(&root).map_err(|e| format!("创建模型缓存目录失败: {}", e))?;

    let tmp_dir = root.join(format!("{}.download", name));
    if tmp_dir.exists() {
        std::fs::remove_dir_all(&tmp_dir).map_err(|e| format!("清理下载临时目录失败: {}", e))?;
    }
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建下载临时目录失败: {}", e))?;

    // 无论成功失败，函数返回时统一清理临时目录，避免失败路径在磁盘残留大文件
    let _cleanup = TempCleanup::new(vec![tmp_dir.clone()]);

    log::info!(
        "[model_download] 本地未找到模型 {}，开始下载（ModelScope → hf-mirror → HuggingFace）...",
        name
    );

    // ── 1. 逐文件下载并做受信任摘要校验（权重放最后，小文件失败可尽早暴露）──
    const MIN_MODEL_SIZE: u64 = 10 * 1024 * 1024; // 大权重最小 10 MB，防 CDN 错误页
    for (hf_path, local_name, expected_sha256) in files {
        let dest = tmp_dir.join(local_name);
        let is_weight = is_large_weight_file(name, local_name);
        let min_size = if is_weight { MIN_MODEL_SIZE } else { 1 };
        // 大权重放宽整体超时，避免慢网下 600s 读不完而失败
        let timeout = if is_weight {
            TOTAL_TIMEOUT_LARGE
        } else {
            TOTAL_TIMEOUT
        };
        download_with_fallback(repo, revision, hf_path, &dest, expected_sha256, min_size, timeout)
            .map_err(|e| format!("下载 {} 失败: {}", local_name, e))?;
        let actual = sha256_file(&dest).map_err(|e| format!("校验 {} 失败: {}", local_name, e))?;
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "模型文件 {} 的 SHA-256 不匹配：期望 {}，实际 {}；已拒绝安装",
                local_name, expected_sha256, actual
            ));
        }
        log::info!(
            "[model_download] 完整性校验通过: {} sha256={}",
            local_name,
            actual
        );
    }

    // ── 2. 校验 config.json 为合法 JSON（防错误页被当作配置写入）──
    let config_path = tmp_dir.join("config.json");
    let config_raw = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("读取 config.json 失败: {}", e))?;
    if serde_json::from_str::<serde_json::Value>(&config_raw).is_err() {
        return Err("config.json 不是合法 JSON，模型文件可能损坏".to_string());
    }

    // ── 3. 部署到缓存目录（先清空可能存在的半成品）──
    if cache_dir.exists() {
        std::fs::remove_dir_all(cache_dir).map_err(|e| format!("清理模型缓存目录失败: {}", e))?;
    }
    std::fs::create_dir_all(cache_dir).map_err(|e| format!("创建模型缓存目录失败: {}", e))?;
    copy_tree(&tmp_dir, cache_dir)?;

    // ── 4. 完整性检查 + 模型指纹 + 写入就绪标记（逐文件摘要已验证）──
    for file_name in required_files {
        if !cache_dir.join(file_name).exists() {
            return Err(format!("模型缺少必需文件: {}", file_name));
        }
    }
    // 指纹（权重/分词器/配置/量化的哈希）写入缓存目录：缓存键、索引元数据、
    // 基准报告统一引用它，避免"同一 model_id 不同权重"被当成同一模型。
    if let Ok(fp) = compute_model_fingerprint(cache_dir, &FINGERPRINT_FILES) {
        let _ = std::fs::write(cache_dir.join(FINGERPRINT_FILE), fp);
    }
    std::fs::write(ready_marker_for(cache_dir), b"ok")
        .map_err(|e| format!("写入模型就绪标记失败: {}", e))?;

    log::info!(
        "[model_download] 模型下载并部署完成: {}",
        cache_dir.display()
    );
    Ok(cache_dir.to_path_buf())
}

/// 是否为需要按“大权重”处理（10MB 最小体积 + 30 分钟超时）的文件。
///
/// 不能按 `model.` 前缀一刀切：bge-m3 的 ONNX 使用外部数据格式，
/// `model.onnx` 只是约 0.6MB 的图入口，真正的权重在同目录的
/// `model.onnx_data`（约 2.1GB）；误把入口文件当大权重会令正常下载被
/// “文件大小异常”拒绝。reranker 则是单文件 `model.onnx`（约 1GB）。
fn is_large_weight_file(model_name: &str, local_name: &str) -> bool {
    match model_name {
        MODEL_NAME => local_name == "model.onnx_data",
        RERANKER_MODEL_NAME => local_name == "model.onnx",
        _ => local_name.starts_with("model."),
    }
}

// ─── 辅助函数 ───

/// 临时产物清理守卫：Drop 时（函数返回无论成败）自动删除指定路径。
///
/// 同时尝试按目录/按文件删除，忽略删除失败（文件已不存在等）。
struct TempCleanup {
    paths: Vec<PathBuf>,
}

impl TempCleanup {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for TempCleanup {
    fn drop(&mut self) {
        for p in &self.paths {
            let _ = std::fs::remove_dir_all(p);
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 从多个源按顺序下载单个文件：每个源最多尝试 `ATTEMPTS` 次（首次 + 1 次重试），
/// 当前源全部失败后自动切换到下一个源。
///
/// 源顺序：ModelScope → hf-mirror 中国镜像 → HuggingFace 主站。
/// 每次下载失败会记录该地址与原因，最终错误汇总所有失败信息（便于排查网络原因）。
/// min_size: 最小字节数阈值，小于此值视为异常（如 CDN 错误页面）；传 1 表示仅要求非空
/// timeout: 单次请求整体超时（含 body 传输），大权重由调用方传入更宽松的值
fn download_with_fallback(
    repo: &str,
    revision: Option<&str>,
    hf_path: &str,
    dest: &Path,
    expected_sha256: &str,
    min_size: u64,
    timeout: Duration,
) -> Result<String, String> {
    const ATTEMPTS: usize = 2;
    let endpoints = [HF_ENDPOINT_MODELSCOPE, HF_ENDPOINT_MIRROR, HF_ENDPOINT];
    let source_names = ["ModelScope", "hf-mirror", "HuggingFace"];
    let mut errors: Vec<String> = Vec::new();
    for (i, endpoint) in endpoints.iter().enumerate() {
        let url = build_download_url(endpoint, repo, revision, hf_path);
        for attempt in 0..ATTEMPTS {
            match download_file(&url, dest, min_size, timeout) {
                Ok(()) => match sha256_file(dest) {
                    Ok(actual) if actual.eq_ignore_ascii_case(expected_sha256) => {
                        return Ok(source_names[i].to_string());
                    }
                    Ok(actual) => {
                        // 某个可写镜像/分支漂移时不能直接让整个下载永久失败：丢弃该源文件，
                        // 继续尝试下一来源。文件摘要属于安全校验，不在此处放宽。
                        errors.push(format!(
                            "{} (第{}次): SHA-256 不匹配，期望 {}，实际 {}",
                            url,
                            attempt + 1,
                            expected_sha256,
                            actual
                        ));
                        log::warn!(
                            "[model_download] 来源 {} 的文件摘要不匹配，切换备用源: {}",
                            source_names[i],
                            hf_path
                        );
                        let _ = std::fs::remove_file(dest);
                        break;
                    }
                    Err(e) => {
                        errors.push(format!("{} (第{}次): 摘要计算失败: {}", url, attempt + 1, e));
                        let _ = std::fs::remove_file(dest);
                        break;
                    }
                },
                Err(e) => {
                    errors.push(format!("{} (第{}次): {}", url, attempt + 1, e));
                    log::warn!("[model_download] 下载失败 (第{}次): {}", attempt + 1, e);
                }
            }
        }
        if i + 1 < endpoints.len() {
            log::warn!(
                "[model_download] 当前地址下载失败，切换到备用源: {}",
                endpoints[i + 1]
            );
        }
    }
    Err(format!("所有下载地址均失败: {}", errors.join("; ")))
}

/// 构造文件直链：HuggingFace 系用 `/{repo}/resolve/{revision}/{path}`（固定版本），
/// ModelScope 用 `/models/{repo}/resolve/master/{path}`（分支名不同且无 sha 解析）。
fn build_download_url(endpoint: &str, repo: &str, revision: Option<&str>, hf_path: &str) -> String {
    if endpoint == HF_ENDPOINT_MODELSCOPE {
        format!("{}/models/{}/resolve/master/{}", endpoint, repo, hf_path)
    } else {
        let rev = revision.unwrap_or("main");
        format!("{}/{}/resolve/{}/{}", endpoint, repo, rev, hf_path)
    }
}

/// 单次下载文件到本地路径（流式写入，避免大文件占用内存）
/// min_size: 最小字节数阈值，小于此值视为异常响应（如 CDN 错误页面）；传 1 表示仅要求非空
/// timeout: 本次请求整体超时（含 body 传输）
fn download_file(url: &str, dest: &Path, min_size: u64, timeout: Duration) -> Result<(), String> {
    use std::io::{Read, Write};

    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36")
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {}", e))?;

    // ── 断点续传：已有部分文件时带 Range 请求 ──
    // 背景：bge-m3 的 model.onnx_data 有 2.16GB，慢网/代理抖动下极易中途 EOF；
    // 旧实现每次重试都从 0 开始（三个源 × 2 次 = 最多重下 12GB）。
    let mut resume_from = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(url);
    if resume_from > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={}-", resume_from));
    }
    let mut resp = req
        .send()
        .map_err(|e| format!("下载失败 ({}): {}", url, e))?;

    let status = resp.status();
    // 206 = 服务器接受续传；200 = 从头返回（需要截断重写）
    let append = status == reqwest::StatusCode::PARTIAL_CONTENT;
    if !status.is_success() && !append {
        return Err(format!("下载失败: HTTP {} ({})", status, url));
    }
    if !append && resume_from > 0 {
        resume_from = 0;
        let _ = std::fs::remove_file(dest);
    }
    // 服务器声明的最终总大小（206 时在 Content-Range 里，200 时在 Content-Length 里）
    let total_size: Option<u64> = if append {
        resp.headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.trim().parse::<u64>().ok())
    } else {
        resp.content_length()
    };

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .open(dest)
        .map_err(|e| format!("创建文件失败 {}: {}", dest.display(), e))?;

    let mut written = resume_from;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match resp.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                // 保留部分文件：下一次重试/换源可以继续续传（不删！）
                return Err(format!(
                    "读取响应失败（已保留 {} bytes 以便续传）: {}",
                    written, e
                ));
            }
        };
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入文件失败 {}: {}", dest.display(), e))?;
        written += n as u64;
    }
    let _ = file.sync_all();

    if let Some(total) = total_size {
        if written < total {
            return Err(format!(
                "下载不完整（{}/{} bytes，已保留以便续传）: {}",
                written, total, url
            ));
        }
    }

    // 文件大小校验：小于阈值视为异常响应（如 CDN 错误页面）
    if written < min_size {
        let _ = std::fs::remove_file(dest);
        return Err(format!(
            "下载文件大小异常 ({} bytes < {}): 可能是错误响应，URL: {}",
            written, min_size, url
        ));
    }

    log::info!("[model_download] 下载完成: {} ({} bytes)", url, written);
    Ok(())
}

/// 递归复制目录内容（仅文件，保留相对路径）
fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    for entry in walkdir::WalkDir::new(src)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_dir() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| format!("路径错误: {}", e))?;
        let target = dst.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录失败 {}: {}", parent.display(), e))?;
        }
        std::fs::copy(entry.path(), &target)
            .map_err(|e| format!("复制文件失败 {}: {}", entry.path().display(), e))?;
    }
    Ok(())
}

// ─── 模型指纹（缓存键 / 索引元数据 / 基准报告共用）───
//
// 只靠 model_id 字符串无法区分"同名不同权重"（不同镜像/不同量化变体），
// 指纹 = sha256(权重 + 外部权重数据 + tokenizer + config + revision + 精度)，
// 安装时写入 `.model_fingerprint`，运行时直接读取（避免每次启动哈希 2GB 权重）。

/// 指纹缓存文件（安装完成时写入；缺失时惰性重算并回写）
const FINGERPRINT_FILE: &str = ".model_fingerprint";
/// 参与指纹的文件（唯一清单：权重 + 外部权重数据 + 分词 + 配置）。
/// **安装路径与运行时读取必须用同一清单**，否则同一模型会得到两个指纹。
const FINGERPRINT_FILES: [&str; 4] = [
    "model.onnx",
    "model.onnx_data",
    "tokenizer.json",
    "config.json",
];

/// 读取（或惰性计算并缓存）指定模型目录的指纹。
pub fn model_fingerprint(cache_dir: &Path) -> Result<String, String> {
    let cached = cache_dir.join(FINGERPRINT_FILE);
    if let Ok(s) = std::fs::read_to_string(&cached) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return Ok(s);
        }
    }
    let fp = compute_model_fingerprint(cache_dir, &FINGERPRINT_FILES)?;
    let _ = std::fs::write(&cached, &fp);
    Ok(fp)
}

/// 计算指纹：各文件 sha256 → 拼接版本信息 → 再 sha256。
fn compute_model_fingerprint(cache_dir: &Path, files: &[&str]) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::with_capacity(files.len() + 2);
    for f in files {
        let p = cache_dir.join(f);
        parts.push(format!("{}:{}", f, sha256_file(&p)?));
    }
    parts.push(format!("repo:{}", MODEL_REPO));
    parts.push(format!("revision:{}", MODEL_REVISION));
    parts.push("dtype:fp32".to_string());
    let joined = parts.join("\n");
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest;
    hasher.update(joined.as_bytes());
    Ok(hex_lower(&hasher.finalize()))
}

/// 单文件 sha256（流式，1MB 缓冲，避免大权重读入内存）。
fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::Digest;
    use std::io::Read;
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("打开文件失败 {}: {}", path.display(), e))?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("读取文件失败 {}: {}", path.display(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_data_onnx_entry_is_not_treated_as_large_weight() {
        // bge-m3：model.onnx 是 0.6MB 图入口，大权重是外部数据 model.onnx_data。
        assert!(!is_large_weight_file(MODEL_NAME, "model.onnx"));
        assert!(is_large_weight_file(MODEL_NAME, "model.onnx_data"));
        assert!(!is_large_weight_file(MODEL_NAME, "config.json"));
        // reranker：单文件 model.onnx 才是大权重。
        assert!(is_large_weight_file(RERANKER_MODEL_NAME, "model.onnx"));
        assert!(!is_large_weight_file(RERANKER_MODEL_NAME, "config.json"));
    }
}
