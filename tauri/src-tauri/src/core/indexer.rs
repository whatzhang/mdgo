use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use tokio::sync::Mutex;

use crate::core::chat_types::ChatMessage;
use crate::core::config::{ConfigStore, IndexerConfig};
use crate::core::db::bm25::{Bm25Index, QueryPath};
use crate::core::db::chunk_splitter::ChunkResult;
use crate::core::db::lance::{DocumentChunk, LanceStore, SearchHit};
use crate::core::db::token_budget;
use crate::core::db::utils;
use crate::core::document::filekind;
use crate::core::db::utils::IgnoreMatcher;
use crate::core::pipeline;
use crate::core::search::query_plan::{QueryPlanner, RetrievalIntent, RuleQueryPlanner};
use crate::core::search::rerank::{LocalBgeReranker, Reranker};
use crate::core::search::rrf::{rrf_fuse, RrfConfig};
use crate::core::types::{
    FileEntry, FileManifest, FileTypeCount, IndexMeta, IndexTimings, IndexTypeKindStat,
    IndexTypeStats, KbIndexResult, KbStatus, FILE_MANIFEST_VERSION,
};

// 格式白名单已收敛到 `core::document::filekind`（D7）：本文件不再持有 KB_SUPPORTED_EXTS，
// 一致性与"新增格式"都只在注册表一处发生。

/// B3：检索期上下文扩展的最大字符数（sentence_window 上限；整节召回防撑爆 LLM 上下文）。
/// 与 agent 侧 MAX_CONTEXT_CHARS（12_000）保持在同一量级，扩展文本过大时截断。
const MAX_WINDOW_CHARS: usize = 6_000;

/// B2b：精排候选截断上限已配置化为 `IndexerConfig::rerank_max_candidates`（默认 50）。
/// 历史依据：30 截断 Recall@10 降 13.5pp（RRF 30 名外相关文档丢失），50 为延迟/精度折中；
/// 默认值与基准扫描入口见 `config.rs` 与 `retrieval_eval/sweep_hybrid.ps1`。

/// 动态批次上限：按机器内存调整（64/128/256），低内存机器用小批次避免峰值内存过高。
/// 仅执行一次探测，进程生命周期内保持不变。
fn batch_chunk_limit() -> usize {
    static BATCH_LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BATCH_LIMIT.get_or_init(|| {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let total_mb = sys.total_memory() / (1024 * 1024);
        if total_mb >= 16 * 1024 {
            256
        } else if total_mb >= 8 * 1024 {
            128
        } else {
            64
        }
    })
}

/// 生产阶段单文件的处理结果（供流水线组装 `FileEntry` 与批次）。
struct PreparedFile {
    rel: String,
    file_type: &'static str,
    /// `None` = 装载失败（已 `record_skip` 记账，`skip_code` 为失败原因码）；
    /// `Some(vec![])` = 可读但无可索引内容
    chunks: Option<Vec<DocumentChunk>>,
    /// 装载失败的原因码（`SkipReason::code()`）；成功时为空串
    skip_code: &'static str,
}

/// 生产阶段单文件：装载（转换缓存优先）→ 分类 → 分块。
///
/// 抽成独立函数是为了让它能在**专用 rayon 池**里并行执行（PDF/Office 转换各自
/// 独立，串行会让 GPU 在推理阶段空等 CPU）。
fn prepare_file_for_batch(
    dir_path: &str,
    abs: &Path,
    chunk_size: usize,
    chunk_overlap: usize,
    html: Option<&IgnoreMatcher>,
) -> PreparedFile {
    let base = Path::new(dir_path);
    let rel = abs
        .strip_prefix(base)
        .unwrap_or(abs)
        .to_string_lossy()
        .to_string()
        .replace('\\', "/");
    let file_type = filekind::category(&rel);
    // Phase 0B：唯一入口装载（N8）。失败带原因记录，不再静默 continue
    let src = match load_with_cache(dir_path, abs, &rel) {
        Ok(s) => s,
        Err(reason) => {
            let code = reason.code();
            pipeline::record_skip(&rel, &reason);
            log::warn!("[pipeline] 跳过文件 {}: {}", rel, reason.message());
            return PreparedFile {
                rel,
                file_type,
                chunks: None,
                skip_code: code,
            };
        }
    };
    let chunks = pipeline::chunk_document(&src, chunk_size, chunk_overlap, html);
    PreparedFile {
        rel,
        file_type,
        chunks: Some(chunks),
        skip_code: "",
    }
}

/// 生产阶段并行度：转换/分块是 CPU 密集型，按内存与核数收敛到 1~4。
///
/// 为什么不直接用 `rayon` 全局池：embedding 的分词也走全局池（`par_iter`），
/// 两边抢线程会让"CPU 预取"与"CPU 分词"互相饿死；这里给生产者建**专用池**。
fn prepare_parallelism() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let total_mb = sys.total_memory() / (1024 * 1024);
        let cpu = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        if total_mb >= 16 * 1024 {
            cpu.min(4)
        } else {
            cpu.min(2)
        }
        .max(1)
    })
}

/// 全量索引单批 chunk 的**字节预算**（与 chunk 数上限共同约束峰值内存）。
///
/// 旧实现只看 chunk 数：一个超大文件 `extend` 后可能一次塞进几千个 chunk（几十 MB），
/// 与流水线的 3~4 个在途批次叠加后内存尖峰不可控。
const BATCH_BYTE_BUDGET: usize = 8 * 1024 * 1024;

/// 单 chunk 占用的字节估算（正文 + 向量化文本），用于批字节预算。
fn chunk_bytes(c: &DocumentChunk) -> usize {
    c.text.len() + c.embedding_text.as_deref().map_or(0, str::len)
}

/// 流水线批次（生产 → 推理 → 写库）。
///
/// `docs` 是**文档级批次**的关键：同一文件的 chunk 永远落在同一批里
/// （对账模式"先删后写"依赖这一点——跨批拆开会导致后一批把前一批刚写入的行删掉）。
struct WorkBatch {
    chunks: Vec<DocumentChunk>,
    /// 本批覆盖的文档 rel_path（对账模式用于批量删除旧行；强制重建时为空/忽略）
    docs: Vec<String>,
}

/// 流水线批次：推理 → 写库
struct EmbedBatch {
    chunks: Vec<DocumentChunk>,
    vectors: Vec<Vec<f32>>,
    docs: Vec<String>,
}

/// 三段落库流水线的输入（全量重建与对账式全量共用）。
struct PipelineCtx {
    dir_path: String,
    /// 待处理文件（全量 = 全部；对账 = 变化/新增子集）
    files: Vec<std::path::PathBuf>,
    /// rel_path → (内容哈希, 字节大小)：生产线程据此填 `FileEntry`，避免二次读盘
    hashes: BTreeMap<String, (String, u64)>,
    chunk_size: usize,
    chunk_overlap: usize,
    html_matcher: Option<IgnoreMatcher>,
    cache_dir: String,
    batch_limit: usize,
    /// true = 每批写库前先按 doc_name 删除旧行（对账模式）
    delete_docs_per_batch: bool,
    progress_base: u32,
    progress_span: u32,
    emitter: ProgressEmitter,
    /// 已读取（分块完成）文件数：写库侧要它来更新 index_meta / 进度
    files_read: Arc<AtomicU32>,
    /// 运行期类型分布（不含 skipped）——让 building 期间的仪表盘仍有类型图。
    /// `type_counts_seeded = true` 表示调用方已按**全库**预铺分布（对账只处理
    /// 变化文件，生产者再累加会把瞬时分布算重）→ 生产者不再累加。
    type_counts: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>>,
    type_counts_seeded: bool,
    /// 每批落库后回调（files_read, chunks, vectors），用于增量写 index_meta
    batch_sink: Option<Arc<dyn Fn(u32, u32, u32) + Send + Sync>>,
}

/// 流水线输出
struct PipelineReport {
    /// 每个被处理文件（含 load 失败/空内容）的清单条目
    entries: Vec<(String, FileEntry)>,
    chunk_count: u32,
    vector_count: u32,
    prepare_ms: u64,
    embed_ms: u64,
    write_ms: u64,
}

/// 后台收尾任务（Lance 碎片整理 + IVF 向量索引）是否正在运行。
///
/// 与 `IndexMeta.building` 刻意区分：此时索引**已写完且可检索**，后台只做"让检索更快"
/// 的整理；`KbStatus.maintaining` 直接读它。
static MAINTENANCE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 跨线程进度发射器（全量索引的三段流水线共用）。
///
/// - `bump`：**推进百分比**并发送（只有比当前更大才发，天然单调）；
/// - `note`：只更新文案、不动百分比，并按最小间隔节流——避免"每个文件/每组"都发
///   一次 Tauri IPC 事件（旧实现 `msg()` 每文件都 `format!` 一次，靠百分比去重兜底）。
#[derive(Clone)]
struct ProgressEmitter {
    cb: Arc<dyn Fn(u8, &str) + Send + Sync>,
    current: Arc<AtomicU8>,
    start: std::time::Instant,
    last_note_ms: Arc<AtomicU64>,
}

impl ProgressEmitter {
    fn new(progress: impl Fn(u8, &str) + Send + Sync + 'static) -> Self {
        Self {
            cb: Arc::new(progress),
            current: Arc::new(AtomicU8::new(0)),
            start: std::time::Instant::now(),
            last_note_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    fn bump(&self, pct: u32, msg: impl AsRef<str>) {
        let p = pct.min(100) as u8;
        if p > self.current.load(Ordering::Relaxed) {
            self.current.store(p, Ordering::Relaxed);
            (self.cb)(p, msg.as_ref());
        }
    }

    fn note(&self, msg: impl AsRef<str>, min_interval_ms: u64) {
        let now = self.start.elapsed().as_millis() as u64;
        let last = self.last_note_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < min_interval_ms {
            return;
        }
        if self
            .last_note_ms
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let p = self.current.load(Ordering::Relaxed);
        (self.cb)(p, msg.as_ref());
    }
}

/// Watcher 批量索引单批文件数上限：防止整目录拷贝/解压时一次性载入海量 chunk。
const MAX_FILES_PER_BATCH: usize = 100;

/// 当前进程常驻内存（MB），用于全量索引期间的批次 RSS 日志（内存增长归因）。
///
/// P2 小优化：复用同一个 `sysinfo::System` 实例——旧实现每批都 `System::new()` +
/// 重建进程表，几百个批次会白白重复探测（毫秒级 × 批次数）。
fn current_rss_mb() -> u64 {
    static SYS: std::sync::OnceLock<std::sync::Mutex<sysinfo::System>> =
        std::sync::OnceLock::new();
    let sys = SYS.get_or_init(|| std::sync::Mutex::new(sysinfo::System::new()));
    let mut guard = sys.lock().unwrap_or_else(|e| e.into_inner());
    let pid = sysinfo::Pid::from_u32(std::process::id());
    // 必须只刷新目标进程：System::new() 不含进程表，不刷新则 process() 返回 None
    guard.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    guard
        .process(pid)
        .map(|p| p.memory() / (1024 * 1024))
        .unwrap_or(0)
}

/// 规范化路径字符串：统一 `/` 分隔符、去除 Windows verbatim（`\\?\`）前缀、
/// Windows 下大小写不敏感（转小写）、去除尾部 `/`。
fn norm_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    s = s.trim_start_matches("//?/").to_string();
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    s.trim_end_matches('/').to_string()
}

/// 判断 `child` 是否位于 `base` 之内（或等于 base），规范化比较。
///
/// 处理 Windows 下 canonicalize 返回的 `\\?\` verbatim 前缀与用户传入普通路径的差异，
/// 以及大小写不敏感的文件系统。
fn path_is_within(base: &str, child: &str) -> bool {
    let b = norm_path(base);
    let c = norm_path(child);
    c == b || c.starts_with(&format!("{}/", b))
}

/// 计算 `child` 相对 `base` 的相对路径（`/` 分隔），不在 base 内则返回 None。
fn relative_to(base: &str, child: &str) -> Option<String> {
    let b = norm_path(base);
    let c = norm_path(child);
    c.strip_prefix(&b)
        .map(|r| r.trim_start_matches('/').to_string())
}

/// 判断是否为大纲类文档（OPML/FreeMind）。
///
/// 层级去重仅适用于这类「父节点聚合子节点文本」的格式；
/// Markdown 的语义分块内容互斥（父子节正文不重复），
/// 若对其做路径前缀去重会误删合法父节 chunk，因此必须按文件类型守卫。
fn is_outline_doc(doc_name: &str) -> bool {
    let lower = doc_name.to_lowercase();
    lower.ends_with(".opml") || lower.ends_with(".mm")
}

/// 扩展名白名单过滤（`Vec<String>` 形态，供分面下推的用户过滤器使用）。
///
/// 候选池规模为 top_k 级别，内存过滤成本可忽略，且不依赖
/// LanceDB/Tantivy 的过滤器语法，避免版本兼容问题。
fn filter_hits_by_exts(hits: Vec<SearchHit>, exts: &[String]) -> Vec<SearchHit> {
    if exts.is_empty() {
        return hits;
    }
    let suffixes: Vec<String> = exts
        .iter()
        .map(|e| format!(".{}", e.to_lowercase()))
        .collect();
    hits.into_iter()
        .filter(|h| {
            let name = h.doc_name.to_lowercase();
            suffixes.iter().any(|s| name.ends_with(s))
        })
        .collect()
}

/// 目录前缀过滤（内存侧，兼容 `\` 与 `/` 两种分隔符）。
fn filter_hits_by_dir(hits: Vec<SearchHit>, dir_prefix: Option<&str>) -> Vec<SearchHit> {
    let Some(prefix) = dir_prefix else {
        return hits;
    };
    hits.into_iter()
        .filter(|h| {
            let normalized = h.doc_name.replace('\\', "/");
            // 必须带路径边界，否则 `notes/sub` 会误匹配 `notes/subway/...`
            normalized == prefix || normalized.starts_with(&format!("{}/", prefix))
        })
        .collect()
}

/// 扩展名白名单的 SQL 条件（`Vec<String>` 形态，与 [`filter_hits_by_exts`] 同语义）。
fn ext_filter_sql_owned(exts: &[String]) -> String {
    let clauses: Vec<String> = exts
        .iter()
        // 与 dir_prefix 同口径转义：扩展名来自用户 filter，含引号/通配符时不能拼坏 SQL
        .map(|e| format!("LOWER(doc_name) LIKE '%.{}' ESCAPE '\'", escape_like(&e.to_lowercase())))
        .collect();
    format!("({})", clauses.join(" OR "))
}

/// 目录前缀的 SQL 条件：同时覆盖 `/` 与 `\` 两种分隔符（Windows 索引写盘用 `\`）。
fn dir_prefix_sql(prefix: &str) -> String {
    let escaped = escape_like(prefix);
    let slash = format!("LOWER(doc_name) LIKE '{}/%' ESCAPE '\\'", escaped);
    let backslash = format!("LOWER(doc_name) LIKE '{}\\\\%' ESCAPE '\\'", escaped);
    format!("({} OR {})", slash, backslash)
}

/// LIKE 通配符转义（`%` / `_` / `\`），与 `ESCAPE '\'` 配套。
fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for c in raw.to_lowercase().chars() {
        match c {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\'' => out.push_str("''"),
            _ => out.push(c),
        }
    }
    out
}

/// 意图的可读标识（回传前端解释生效范围）。
fn intent_label(intent: crate::core::search::query_plan::RetrievalIntent) -> &'static str {
    use crate::core::search::query_plan::RetrievalIntent;
    match intent {
        RetrievalIntent::Code => "code",
        RetrievalIntent::Document => "document",
        RetrievalIntent::Outline => "outline",
        RetrievalIntent::General => "general",
    }
}

/// 构造 tags 列（JSON 数组字符串，如 `["redis","运维"]`）的 LIKE 过滤条件（M10）。
///
/// - **JSON 元素精确匹配**：模式锚定 JSON 引号（`%"tag"%`），`tag:web` 不会误命中
///   "webdev" 等子串；
/// - **大小写不敏感**：`LOWER(tags)` 与小写模式，`tag:redis` 可命中 frontmatter 的 `Redis`；
/// - **通配符转义**：`%`/`_`/`\` 前缀 `\` 并声明 `ESCAPE '\'`，标签含下划线（如
///   `rag_notes`）不再被当作通配符；
/// - 注：假设 DataFusion 字符串字面量按标准 SQL 处理（反斜杠为字面字符），与
///   `escape_sql_string` 的 `\\` 约定一致；双引号由 serde_json 转为 `\"`，
///   **单引号必须自行转成 `''`**（Review 2026-12-12 修复：含 `'` 的标签此前会拼坏 SQL）。
fn tag_like_condition(tag: &str) -> String {
    let json_enc = serde_json::to_string(tag).unwrap_or_else(|_| format!("\"{}\"", tag));
    let lower = json_enc.to_lowercase();
    let mut pattern = String::with_capacity(lower.len() + 8);
    for c in lower.chars() {
        match c {
            // LIKE 通配符转义（与 ESCAPE '\' 配套）
            '%' | '_' | '\\' => {
                pattern.push('\\');
                pattern.push(c);
            }
            // SQL 字面量转义：标签可能含单引号（如 o'reilly），不转义会导致整条 SQL 语法错误
            '\'' => pattern.push_str("''"),
            _ => pattern.push(c),
        }
    }
    format!("LOWER(tags) LIKE '%{}%' ESCAPE '\\'", pattern)
}

/// 🟠 M14：`index_all` 的 RAII 复位守卫——无论成功、`?` 错误还是 panic 路径，
/// drop 时都把 `reindex_in_progress` 复位为 false（否则一次失败的全量索引会让
/// watcher 增量路径被永久跳过，直到重启或下次成功 index_all）。
struct ReindexGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for ReindexGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}


/// 🟠 M11：精排失败回退时的阈值过滤——与 `hybrid_recall` 步骤 4 的 THRESHOLD-4 条件
/// 一致，但**不加 `rerank_active` 放行项**（精排已失败 = 未精排语义）：无 BM25/符号
/// 佐证且原始余弦低于 `vec_min_score` 的纯向量噪声必须被过滤，避免直通 finalize。
fn apply_threshold_filter(hits: Vec<SearchHit>, vec_min_score: f32) -> Vec<SearchHit> {
    hits.into_iter()
        .filter(|h| {
            h.score_bm25 > 0.0 || h.symbol_name.is_some() || h.score_vec >= vec_min_score
        })
        .collect()
}

/// 计算向量/BM25 融合权重 α（0~1，越高越偏向语义向量）。
///
/// 在配置的基准权重上按**查询意图**微调（Dynamic Alpha）：
/// - 代码查询：标识符/符号适合 BM25 精确匹配 → 压低向量权重（BM25 偏重）
/// - 文档/大纲查询：概念语义为主 → 略提高向量权重
///
/// 再按查询长度微调：短查询依赖关键词精确匹配 → 降低向量权重；
/// 长查询语义丰富 → 略提高向量权重。
///
/// 对 CJK 中文做了显式感知：中文按字符数而非"词"计数（中文无空格分词），
/// 避免整句中文被计为 1 个 token 导致所有中文查询都落入"短查询"分支。
fn compute_alpha(query: &str, base_alpha: f32, intent: RetrievalIntent) -> f32 {
    let intent_delta = match intent {
        // 代码查询偏 BM25：符号/标识符匹配更可靠（配合符号注入与 Field Boost）
        RetrievalIntent::Code => -0.2,
        // 概念/文档查询偏语义向量
        RetrievalIntent::Document => 0.1,
        RetrievalIntent::Outline => 0.05,
        RetrievalIntent::General => 0.0,
    };
    let base = (base_alpha + intent_delta).clamp(0.3, 0.95);

    let ascii_words = query
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty() && t.chars().any(|c| c.is_ascii()))
        .count();
    let cjk_chars = query
        .chars()
        .filter(|c| !c.is_ascii() && c.is_alphabetic())
        .count();
    // 短查询：≤2 个 ASCII 词且中文 ≤6 字；长查询：≥5 个 ASCII 词或中文 ≥14 字
    let is_short = ascii_words <= 2 && cjk_chars <= 6;
    let is_long = ascii_words >= 5 || cjk_chars >= 14;
    if is_short {
        (base - 0.2).clamp(0.2, 1.0)
    } else if is_long {
        (base + 0.1).min(0.95)
    } else {
        base
    }
}

/// 根据相对路径分类为 "Markdown" / "代码" / "数据" / "其他"
///
/// 分类口径来自 `filekind` 注册表（**唯一来源**，D7）。保留薄封装供测试与日志使用。
#[allow(dead_code)]
fn classify_ext(ext: &str) -> &'static str {
    filekind::category_of_ext(ext)
}

/// 纯函数：由「注册表期望值」与「索引快照」求过期 kind 集合（Phase 0C）。
///
/// 语义（方案 §5.5）：
/// - 快照里**没有**的 kind → 不算过期（这类文件从未被索引）；
/// - 快照值与期望值相同 → 不过期；
/// - 不同 → 过期（该类型需重建）；
/// - 结果排序去重，保证确定性（前端展示与日志可比对）。
fn stale_kinds_from_snapshot(
    expected: &std::collections::BTreeMap<String, String>,
    snapshot: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut out: Vec<String> = expected
        .iter()
        .filter_map(|(kind, want)| match snapshot.get(kind) {
            Some(have) if have == want => None,
            Some(_) => Some(kind.clone()),
            None => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 库内文档名是否属于「代码文件」（关闭代码文件索引时按此口径清理）。
///
/// 与 [crate::core::config::allows_file_with] 使用同一注册表能力位，避免两套口径漂移。
fn is_code_doc_name(rel: &str) -> bool {
    filekind::lookup(rel)
        .map(|k| k.caps.is_code)
        .unwrap_or(false)
}

/// 从相对路径列表提取去重的 `source_kind` 集合
fn source_kinds_of_paths(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for rel in paths {
        if let Some(k) = filekind::lookup(rel) {
            let kind = k.caps.source_kind.to_string();
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
    }
    out
}

/// **Phase 3**：转换缓存优先装载（缓存不可用时静默回退到直接装载）。
///
/// 只对**需要转换**的来源生效（PDF / Office / 过渡期 pdf-extract，见
/// `conversion_cache::load_or_convert`）；纯文本直读不缓存。
/// 缓存读写失败一律不影响索引正确性——它只是 `DocumentLoader` 前面的一层透明加速，
/// **转换逻辑仍只有 loader 一处**（唯一入口契约不破）。
/// **同步函数（2026-12-11）**：函数体内本就没有 `.await`（缓存与 loader 都是同步的），
/// 之前声明成 `async` 只是为了调用点形式统一；全量索引改造为多线程流水线后，
/// 生产线程需要直接调用它，故去掉 `async`（语义零变化）。
fn load_with_cache(
    dir_path: &str,
    abs: &Path,
    rel: &str,
) -> Result<pipeline::DocumentSource, pipeline::SkipReason> {
    let mut src = match crate::core::db::conversion_cache::ConversionCache::open_shared(&utils::get_cache_dir(dir_path)) {
        Ok(cache) => cache.load_or_convert(abs, rel),
        Err(e) => {
            log::debug!("[indexer] 转换缓存不可用（回退直接装载）: {}", e);
            pipeline::load_document(abs, rel)
        }
    }?;

    // Plan B v2 §5.3：**部分索引**（文件进了库，但有页被跳过）必须单独可见，
    // 不能与"整个文件没进库"混为一谈。装载是唯一能拿到 `DocStatus` 的地方，
    // 而本条路径是所有索引入口的公共装载点，故在此处记账（一处覆盖全部入口）。
    if let crate::core::document::loader::DocStatus::PartiallyIndexed { skipped_pages } =
        &src.doc_status
    {
        pipeline::record_partial(rel, skipped_pages, src.page_spans.len() as u32, &src);
    }
    // 索引与源文件登记共用同一份已解析快照。后续点击引用时，source_hash
    // 对应的就是这批 chunk 真正解析过的字节。
    if let Some(source_hash) = src.source_hash.as_deref() {
        let file_size = std::fs::metadata(abs).map(|meta| meta.len()).unwrap_or(0);
        let page_count = src
            .page_count
            .or_else(|| src.page_spans.iter().map(|span| span.page).max());
        let doc = crate::core::pdfkb::ensure_document_for_index(
            dir_path,
            rel,
            source_hash,
            file_size,
            &src.text,
            page_count,
        )
        .map_err(|e| pipeline::SkipReason::Io {
            detail: format!("登记索引文档失败: {e}"),
        })?;
        src.doc_id = Some(doc.doc_id);
    }
    Ok(src)
}

/// 按路径合并诊断清单（Plan B v2 §5.3）。
///
/// 语义：`processed` 中的每个路径先**从两个清单移除**（该文件的旧诊断已因重新处理而过时），
/// 再按本次结果加回——跳过的进 `skipped`，部分索引的进 `partial`，完全正常的两个都不进。
/// 未处理路径的记录**原样保留**。
///
/// 为什么必须合并而不是整体替换：增量索引（watcher 单文件事件）只处理极少文件，
/// 若整体替换，一次增量就会把全量索引得到的诊断清空 —— 用户看到"问题消失了"，
/// 而实际上那些文件从未被重新处理过。
///
/// 上限与采集侧一致（`SKIP_DETAIL_LIMIT`）：清单是给人看的，不该随库规模无界增长。
fn merge_diagnostics(
    mut skipped: Vec<crate::core::pipeline::SkippedFile>,
    mut partial: Vec<crate::core::pipeline::PartialFile>,
    processed: &[String],
    run_skipped: &[crate::core::pipeline::SkippedFile],
    run_partial: &[crate::core::pipeline::PartialFile],
) -> (
    Vec<crate::core::pipeline::SkippedFile>,
    Vec<crate::core::pipeline::PartialFile>,
) {
    if processed.is_empty() && run_skipped.is_empty() && run_partial.is_empty() {
        return (skipped, partial); // 纯删除/无诊断路径：不动清单
    }
    use std::collections::HashSet;
    let touched: HashSet<&str> = processed.iter().map(|s| s.as_str()).collect();
    skipped.retain(|s| !touched.contains(s.rel_path.as_str()));
    partial.retain(|p| !touched.contains(p.rel_path.as_str()));
    // 只接收**本次处理过**的路径的诊断：增量路径的统计窗口不保证与本次处理范围一致
    // （`reset_skip_stats` 只在全量/按类型/增量索引开始时调用，watcher 批次不受其约束），
    // 不过滤会把上个窗口的旧诊断重复计入。
    for s in run_skipped {
        if !touched.contains(s.rel_path.as_str()) {
            continue;
        }
        if skipped.len() >= crate::core::pipeline::SKIP_DETAIL_LIMIT {
            break;
        }
        skipped.push(s.clone());
    }
    for p in run_partial {
        if !touched.contains(p.rel_path.as_str()) {
            continue;
        }
        if partial.len() >= crate::core::pipeline::SKIP_DETAIL_LIMIT {
            break;
        }
        partial.push(p.clone());
    }
    (skipped, partial)
}

/// 检查 parent_json 是否是 child_json 的**严格路径前缀**。
///
/// path_json 序列化为 JSON 字符串数组（如 `["A","B"]`），使用 JSON 反序列化
/// 确保正确性，避免因元素内包含逗号导致的字符串截断误判。
fn is_path_prefix(parent_json: &str, child_json: &str) -> bool {
    if parent_json == child_json {
        return false;
    }
    let parent: Vec<String> = match serde_json::from_str(parent_json) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let child: Vec<String> = match serde_json::from_str(child_json) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if parent.len() >= child.len() {
        return false;
    }
    parent.iter().zip(child.iter()).all(|(p, c)| p == c)
}

/// 比较已解析的路径数组：`parent` 是否为 `child` 的**严格前缀**。
///
/// 与 [`is_path_prefix`] 语义一致，但接收已反序列化的数组，
/// 供批量去重在预解析后使用（避免 O(n²) 内重复 JSON 解析）。
fn is_path_prefix_vec(parent: &[String], child: &[String]) -> bool {
    parent.len() < child.len() && parent.iter().zip(child.iter()).all(|(p, c)| p == c)
}

/// 知识库索引引擎（纯逻辑，不依赖 Tauri）
///
/// 职责：
/// - 全量索引（`index_all`）
/// - 单文件增量索引（`index_file`/`remove_file`）
/// - 对话会话索引（`index_chat_session`/`remove_chat_session`/`search_chat_sessions`）
/// - 搜索/状态查询
///
/// 设计要点：
/// - 使用本地 bge-small-zh-v1.5 模型（维度由 config.json 决定），无 API 依赖
/// - 缓存 LanceStore / Bm25Index 实例（Arc 共享），避免增量操作反复重建连接
/// - 文档索引与对话索引分离（不同 table / 目录），互不污染
/// - `indexing_lock` 防止并发 index_all 调用导致数据损坏
/// - 增量操作实时更新元数据文件
pub struct Indexer {
    config_store: Arc<ConfigStore>,
    /// 文档 LanceStore 缓存（table_name = "vectors"）
    lance_cache: Mutex<Option<(String, Arc<LanceStore>)>>,
    /// 对话 LanceStore 缓存（table_name = "chat_vectors"）
    chat_lance_cache: Mutex<Option<(String, Arc<LanceStore>)>>,
    /// 文档 BM25 缓存（按目录缓存，目录 = bm25）
    ///
    /// 必须以 **目录为 key 保留实例**：BM25 内部持有长驻 Index/Writer（单实例才能
    /// 保证单一 `.managed.json` 视图）。旧实现用单槽缓存，知识库切换时旧实例仍可能
    /// 被后台任务持有，切回来就会新建第二个实例 → 两套 writer 写同一目录。
    bm25_cache: Mutex<std::collections::HashMap<String, Arc<Bm25Index>>>,
    /// 全量索引互斥锁（**所有**索引写操作共用：全量/增量/按类型重建/watcher 批处理/单文件删除）
    ///
    /// 用 `Arc<Mutex>` 而非裸 `Mutex`：收尾后台任务（Lance 整理 + IVF）需要
    /// **与索引写入串行**（否则 Windows 上后台整理占着 `vectors.lance` 的句柄会让
    /// 下一次重建的"移出旧代"rename 失败），而 `spawn_maintenance` 只能拿到 `&self`。
    indexing_lock: Arc<Mutex<()>>,
    /// 全量索引进行中标记（用于 watcher 路径检查，避免元数据竞态）
    reindex_in_progress: std::sync::atomic::AtomicBool,
}

impl Indexer {
    pub fn new(config_store: Arc<ConfigStore>) -> Self {
        Self {
            config_store,
            lance_cache: Mutex::new(None),
            chat_lance_cache: Mutex::new(None),
            bm25_cache: Mutex::new(std::collections::HashMap::new()),
            indexing_lock: Arc::new(Mutex::new(())),
            reindex_in_progress: std::sync::atomic::AtomicBool::new(false),
        }
    }


    /// 检测是否有全量索引正在执行（watcher 路径跳过 index_file 用）
    pub fn is_reindex_in_progress(&self) -> bool {
        self.reindex_in_progress
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 获取或创建缓存的 LanceStore（Arc 共享，复用内部连接缓存）
    async fn get_lance_store(&self, dir_path: &str) -> Arc<LanceStore> {
        let mut cache = self.lance_cache.lock().await;
        if let Some((ref cached_dir, ref store)) = *cache {
            if cached_dir == dir_path {
                return Arc::clone(store);
            }
        }
        let data_dir = utils::get_data_dir(dir_path);
        let store = Arc::new(LanceStore::new(&data_dir, "vectors"));
        *cache = Some((dir_path.to_string(), Arc::clone(&store)));
        store
    }

    /// 获取或创建缓存的文档 Bm25Index（目录 = bm25）
    ///
    /// 按目录保留实例（不再单槽替换）：同一知识库任意时刻只有一个 `Arc<Bm25Index>`，
    /// 从根上避免「两个实例各自持有 writer / ManagedDirectory」的并发写。
    /// 缓存超过上限时只淘汰「无外部引用」（`Arc::strong_count == 1`）的实例，
    /// 在途任务持有的实例不会被提前丢弃。
    async fn get_bm25_index(&self, dir_path: &str) -> Result<Arc<Bm25Index>, String> {
        const MAX_CACHED_INDICES: usize = 4;
        let mut cache = self.bm25_cache.lock().await;
        if let Some(index) = cache.get(dir_path) {
            return Ok(Arc::clone(index));
        }
        let bm25_dir = utils::get_bm25_dir(dir_path);
        let index = if Path::new(&bm25_dir).exists() {
            match Bm25Index::open(&bm25_dir) {
                Ok(i) => Arc::new(i),
                Err(e) => {
                    // 索引目录损坏/被外部占用时，「重建」比「整个索引流程失败」更有用：
                    // 数据仍可从源文件重新灌入（`index_all` 会全量重写）。
                    log::warn!(
                        "[indexer] 打开 BM25 索引失败，删除后重建: {} ({})",
                        bm25_dir,
                        e
                    );
                    std::fs::remove_dir_all(&bm25_dir).map_err(|e2| {
                        format!("重建 BM25 索引失败（无法删除旧目录）: {} / 原错误: {}", e2, e)
                    })?;
                    Arc::new(Bm25Index::create(&bm25_dir)?)
                }
            }
        } else {
            Arc::new(Bm25Index::create(&bm25_dir)?)
        };
        cache.insert(dir_path.to_string(), Arc::clone(&index));
        if cache.len() > MAX_CACHED_INDICES {
            cache.retain(|k, v| k == dir_path || Arc::strong_count(v) > 1);
        }
        Ok(index)
    }

    /// 获取或创建缓存的对话 LanceStore（table_name = "chat_vectors"）
    async fn get_chat_lance_store(&self, dir_path: &str) -> Arc<LanceStore> {
        let mut cache = self.chat_lance_cache.lock().await;
        if let Some((ref cached_dir, ref store)) = *cache {
            if cached_dir == dir_path {
                return Arc::clone(store);
            }
        }
        let data_dir = utils::get_data_dir(dir_path);
        let store = Arc::new(LanceStore::new(&data_dir, "chat_vectors"));
        *cache = Some((dir_path.to_string(), Arc::clone(&store)));
        store
    }

    /// 使文档缓存失效（clear 或 index_all 后调用）
    ///
    /// 全量/增量索引结束后调用：释放 LanceDB 连接句柄与 BM25 writer/reader，
    /// 避免这些内部缓冲区长期驻留导致 RSS 只升不降。下次检索/写入会自动重建。
    async fn invalidate_cache(&self) {
        *self.lance_cache.lock().await = None;
        // 只丢弃「无外部引用」的 BM25 实例：在途任务（watcher 批处理）仍持有的实例
        // 继续有效，且不会被新实例顶替（同一目录始终复用同一实例）。
        // 注意：这里**不能**整体 clear——那会让仍在途的实例变成「缓存外实例」，
        // 下次 get 又会新建一个，重新出现两个实例写同一目录。
        let mut cache = self.bm25_cache.lock().await;
        cache.retain(|_, v| Arc::strong_count(v) > 1);
        // 主动把留在缓存里的 BM25 writer 释放掉（关键修复：writer 持有 MB 级索引缓冲区）
        for v in cache.values() {
            v.reset_writer();
            v.invalidate_reader();
        }
    }

    /// ─── 全量索引（对账式优先；身份变化时强制重建）───
    ///
    /// 两条路径：
    /// - **对账式全量**（默认）：扫描 + 流式 SHA-256 → 与 `file_manifest.json` 对账 →
    ///   未变化文件整条跳过（不转换 / 不分块 / 不嵌入 / 不写库），变化文件按 doc 级
    ///   **先删后写**，磁盘已删除文件同步清行；
    /// - **强制重建**（身份变化时兜底）：分块参数 / 模型指纹 / 推理窗口 / 转换器快照 /
    ///   清单代际任一不匹配（或上次未完成）→ 走原来的"移旧代 → 清表 → 全量写入"。
    ///
    /// 两条路径共用三段流水线 [`Self::run_doc_pipeline`]（生产 / 推理 / 写库重叠），
    /// 收尾（Lance 整理 + IVF）仍在后台执行。
    pub async fn index_all(
        &self,
        dir_path: &str,
        progress: impl Fn(u8, &str) + Send + Sync + 'static,
    ) -> Result<KbIndexResult, String> {
        let t_total = std::time::Instant::now();
        let _guard = self.indexing_lock.lock().await;
        self.reindex_in_progress.store(true, Ordering::Release);
        // 🟠 M14：RAII guard——任何提前返回都复位 reindex_in_progress
        let _reindex_guard = ReindexGuard(&self.reindex_in_progress);

        pipeline::reset_budget_stats();
        pipeline::reset_skip_stats();
        pipeline::reset_partial_stats();

        let config = self.config_store.read().clone();
        let base_dir = Path::new(dir_path);
        if !base_dir.exists() {
            return Err(format!("目录不存在: {}", dir_path));
        }
        let emitter = ProgressEmitter::new(progress);

        // 模型身份参与对账判定：先完成模型初始化，避免指纹还是 "uninitialized" 而误判
        {
            let model_dir = utils::get_model_dir()?;
            tokio::task::spawn_blocking(move || {
                crate::core::embedding::ensure_initialized(model_dir)
            })
            .await
            .map_err(|e| format!("模型初始化任务失败: {}", e))??;
        }

        // ── 扫描（O(files)）──
        emitter.bump(0, "正在扫描目录...");
        let t_scan = std::time::Instant::now();
        let ignore = IgnoreMatcher::new(&config.dir_blacklist, &config.file_blacklist);
        let (files, scan_complete) = scan_directory(base_dir, &ignore)?;
        let files: Vec<std::path::PathBuf> = files
            .into_iter()
            .filter(|p| {
                let rel = p
                    .strip_prefix(base_dir)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .to_string()
                    .replace('\\', "/");
                config.allows_file(&rel)
            })
            .collect();
        let total = files.len() as u32;
        if total == 0 {
            // 目录为空（或全部被黑白名单过滤）：库里旧行必须清掉，否则检索会返回
            // "磁盘上已不存在的内容"。旧实现只报错不清库 → 用户清空笔记目录后仍能搜到旧文档。
            let _ = self.clear_inner(dir_path).await;
            emitter.bump(100, "目录为空，已清空索引");
            return Err("目录中没有可索引的文件（已清空旧索引）".into());
        }
        emitter.bump(1, format!("已发现 {} 个文件，正在校验内容...", total));

        // ── 流式哈希（并行读盘 + SHA-256）：对账的唯一依据 ──
        let hashes = Self::hash_all_files(base_dir.to_path_buf(), files.clone(), emitter.clone()).await;
        let scan_ms = t_scan.elapsed().as_millis() as u64;

        // ── 身份判定：能不能"按内容对账" ──
        let data_dir = utils::get_data_dir(dir_path);
        let meta = load_metadata(&data_dir);
        let manifest = load_file_manifest(dir_path);
        let store = self.get_lance_store(dir_path).await;
        let table_exists = store.open_table().await.is_ok();
        let cfg_version = config.chunk_params_version();
        let fingerprint = crate::core::embedding::get_model_fingerprint_cached();
        let expected = Self::expected_kind_converters();
        let mut blockers = match (meta.as_ref(), manifest.as_ref()) {
            (Some(meta), Some(manifest)) => reconcile_blockers(
                meta,
                manifest,
                &cfg_version,
                &fingerprint,
                &expected,
                table_exists,
                true,
            ),
            _ => vec!["文件清单缺失或格式不符"],
        };
        // 安全网：哈希阶段**整体失败**（哈希任务 panic / join 失败）会得到空 map——
        // 若放行，`diff_file_manifest` 会把清单里所有文件判成"已删除"而把整库清掉。
        // 此时强制走重建（与"清单缺失"同级），绝不对账。
        if hashes.is_empty() && total > 0 {
            blockers.push("文件内容哈希失败");
        }
        let strict = !blockers.is_empty();
        if strict {
            log::warn!("[indexer] 强制重建（对账不可用）: {:?}", blockers);
        } else {
            log::info!(
                "[indexer] 对账式全量：身份校验通过（{} 个文件待比对）",
                total
            );
        }
        emitter.bump(
            8,
            format!(
                "校验完成：{}",
                if strict {
                    "强制重建".to_string()
                } else {
                    let (reused, changed, removed) =
                        diff_file_manifest(&manifest.as_ref().unwrap().files, &hashes);
                    format!(
                        "复用 {} / 重建 {} / 删除 {}",
                        reused.len(),
                        changed.len(),
                        removed.len()
                    )
                }
            ),
        );

        if strict {
            self.index_all_strict(
                dir_path,
                &config,
                files,
                hashes,
                store,
                emitter,
                scan_ms,
                t_total,
            )
            .await
        } else {
            self.index_all_reconcile(
                dir_path,
                &config,
                meta.unwrap(),
                manifest.unwrap(),
                files,
                hashes,
                store,
                emitter,
                scan_ms,
                scan_complete,
                t_total,
            )
            .await
        }
    }

    /// 强制重建：移走旧代 → 清表 → 全量写入 → 新代提交。
    #[allow(clippy::too_many_arguments)]
    async fn index_all_strict(
        &self,
        dir_path: &str,
        config: &crate::core::config::IndexerConfig,
        files: Vec<std::path::PathBuf>,
        hashes: BTreeMap<String, (String, u64)>,
        store: Arc<LanceStore>,
        emitter: ProgressEmitter,
        scan_ms: u64,
        t_total: std::time::Instant,
    ) -> Result<KbIndexResult, String> {
        self.invalidate_cache().await;
        // 代际安全：旧代产物（含文件清单）先移出，失败由 guard 回滚
        let generation_guard = Self::prepare_generation_backup(dir_path)?;
        self.clear_inner(dir_path).await?;
        self.invalidate_cache().await;

        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await?;

        let gen_id = generation_guard.generation().to_string();
        let prev_id = generation_guard.previous_generation().to_string();
        let files_read = Arc::new(AtomicU32::new(0));
        let type_counts: Arc<std::sync::Mutex<BTreeMap<String, u32>>> =
            Arc::new(std::sync::Mutex::new(BTreeMap::new()));

        write_index_meta_building(dir_path, config, &gen_id, &prev_id, &type_counts, 0, 0, 0);

        // 每批落库后刷新 building 元数据（可见性：仪表盘能实时看到已写入计数）
        let sink = {
            let dir_path = dir_path.to_string();
            let config = config.clone();
            let gen_id = gen_id.clone();
            let prev_id = prev_id.clone();
            let type_counts = Arc::clone(&type_counts);
            Arc::new(
                move |file_count: u32, chunk_count: u32, vector_count: u32| {
                    write_index_meta_building(
                        &dir_path,
                        &config,
                        &gen_id,
                        &prev_id,
                        &type_counts,
                        file_count,
                        chunk_count,
                        vector_count,
                    );
                },
            ) as Arc<dyn Fn(u32, u32, u32) + Send + Sync>
        };

        let report = Self::run_doc_pipeline(
            Arc::clone(&store),
            Arc::clone(&bm25),
            PipelineCtx {
                dir_path: dir_path.to_string(),
                files,
                hashes,
                chunk_size: config.chunk_size,
                chunk_overlap: config.chunk_overlap,
                html_matcher: html_render_matcher(dir_path),
                cache_dir: utils::get_cache_dir(dir_path),
                batch_limit: batch_chunk_limit(),
                delete_docs_per_batch: false,
                progress_base: 8,
                progress_span: 82,
                emitter: emitter.clone(),
                files_read: Arc::clone(&files_read),
                type_counts: Arc::clone(&type_counts),
                type_counts_seeded: false,
                batch_sink: Some(sink),
            },
        )
        .await?;

        if report.chunk_count == 0 {
            let _ = self.clear_inner(dir_path).await;
            emitter.bump(100, "索引完成（无有效内容）");
            return Err("未能从文件中提取有效内容".into());
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // 清单：严格重建 = 本次处理覆盖所有文件
        let mut manifest = FileManifest {
            version: FILE_MANIFEST_VERSION,
            generation: gen_id.clone(),
            chunk_params_version: config.chunk_params_version(),
            model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
            inference_window: crate::core::embedding::INFERENCE_WINDOW,
            kind_converters: Self::expected_kind_converters(),
            files: BTreeMap::new(),
        };
        for (rel, entry) in &report.entries {
            manifest.files.insert(rel.clone(), entry.clone());
        }
        let (file_count, chunk_count, type_distribution) = manifest_totals(&manifest.files);

        let (skip_total, skip_details) = pipeline::skip_stats();
        let (partial_total, partial_details) = pipeline::partial_stats();
        log_diagnostics(skip_total, &skip_details, partial_total, &partial_details);

        let meta = build_index_meta(
            config,
            &gen_id,
            &prev_id,
            file_count,
            chunk_count,
            now,
            type_distribution,
            false,
            skip_details.clone(),
            partial_details.clone(),
        );

        save_file_manifest(dir_path, &manifest);
        save_metadata(&utils::get_data_dir(dir_path), &meta);

        emitter.bump(100, "索引完成");
        generation_guard.commit();
        self.reindex_in_progress.store(false, Ordering::Release);
        Self::spawn_maintenance(
            Arc::clone(&store),
            Arc::clone(&self.indexing_lock),
            dir_path.to_string(),
            gen_id.clone(),
        );

        let (truncated_chunks, resplit_chunks) = pipeline::budget_stats();
        let timings = IndexTimings {
            scan_ms,
            prepare_ms: report.prepare_ms,
            embed_ms: report.embed_ms,
            write_ms: report.write_ms,
            optimize_ms: 0,
            ivf_ms: 0,
            total_ms: t_total.elapsed().as_millis() as u64,
            chunks: chunk_count,
        };
        log_index_timings(file_count, chunk_count, &timings);
        Ok(KbIndexResult {
            file_count,
            chunk_count,
            vector_count: report.vector_count,
            indexed_at: now,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files: skip_details,
            partial_files: partial_details,
            timings,
            reused_files: 0,
            rebuilt_files: file_count,
            removed_files: 0,
        })
    }

    /// 对账式全量：只重建"变化/新增"文件，删除"磁盘已不存在"文件。
    #[allow(clippy::too_many_arguments)]
    async fn index_all_reconcile(
        &self,
        dir_path: &str,
        config: &crate::core::config::IndexerConfig,
        meta: IndexMeta,
        manifest: FileManifest,
        files: Vec<std::path::PathBuf>,
        hashes: BTreeMap<String, (String, u64)>,
        store: Arc<LanceStore>,
        emitter: ProgressEmitter,
        scan_ms: u64,
        scan_complete: bool,
        t_total: std::time::Instant,
    ) -> Result<KbIndexResult, String> {
        let base_dir = Path::new(dir_path);
        let (unchanged, changed, removed_raw) = diff_file_manifest(&manifest.files, &hashes);

        // ── 删除判定的安全门 ──
        // `removed` = 清单里有、扫描里没有的文件。它有两种成因：
        //   ① 文件真的从磁盘删了 → 应清理索引行；
        //   ② 扫描本身漏了（walkdir 访问异常：网络盘抖动/权限/被占用）→ 绝不能清理。
        // `scan_complete` 由 `scan_directory` 报告：只要遍历出过错，本次就**推迟所有
        // 删除**（下一次完整扫描再判），宁可多留几行，不可误删数据。
        // 反之扫描完整时，"清单有而扫描无"只剩一种解释——文件已删除或被过滤规则排除，
        // 两种都应当清行（被过滤的本就不该留在库里，与强制重建的口径一致）。
        let removed: Vec<String> = if scan_complete {
            removed_raw
        } else {
            if !removed_raw.is_empty() {
                log::warn!(
                    "[indexer] 扫描不完整（目录访问异常）→ 本次推迟 {} 个疑似删除文件的清理，下次完整扫描再处理",
                    removed_raw.len()
                );
            }
            Vec::new()
        };

        let changed_set: std::collections::HashSet<&str> =
            changed.iter().map(String::as_str).collect();
        let to_process: Vec<std::path::PathBuf> = files
            .into_iter()
            .filter(|p| {
                let rel = p
                    .strip_prefix(base_dir)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .to_string()
                    .replace('\\', "/");
                changed_set.contains(rel.as_str())
            })
            .collect();

        // ── 无变化：秒级返回（只刷新审计时间戳）──
        if changed.is_empty() && removed.is_empty() {
            let (file_count, chunk_count, type_distribution) = manifest_totals(&manifest.files);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let generation = meta.generation.clone();
            let meta = build_index_meta(
                config,
                &meta.generation,
                &meta.previous_generation,
                file_count,
                chunk_count,
                now,
                type_distribution,
                false,
                meta.skipped_files.clone(),
                meta.partial_files.clone(),
            );
            save_metadata(&utils::get_data_dir(dir_path), &meta);
            emitter.bump(100, "索引已是最新（无需重建）");
            self.reindex_in_progress.store(false, Ordering::Release);
            // 即便本次没改动也跑一次后台整理：上一轮可能因代际冲突/失败被跳过，
            // 这里补上（整理任务自身会校验 building 状态，无副作用）。
            Self::spawn_maintenance(
                Arc::clone(&store),
                Arc::clone(&self.indexing_lock),
                dir_path.to_string(),
                generation,
            );
            log::info!(
                "[indexer] 对账式全量：无变化（复用 {} 个文件），耗时 {}ms",
                unchanged.len(),
                scan_ms
            );
            return Ok(KbIndexResult {
                file_count,
                chunk_count,
                vector_count: chunk_count,
                indexed_at: now,
                truncated_chunks: 0,
                resplit_chunks: 0,
                skipped_files: meta.skipped_files,
                partial_files: meta.partial_files,
                timings: IndexTimings {
                    scan_ms,
                    total_ms: t_total.elapsed().as_millis() as u64,
                    chunks: 0,
                    ..Default::default()
                },
                reused_files: unchanged.len() as u32,
                rebuilt_files: 0,
                removed_files: 0,
            });
        }

        emitter.bump(
            10,
            format!(
                "对账完成：复用 {} / 重建 {} / 删除 {}",
                unchanged.len(),
                changed.len(),
                removed.len()
            ),
        );

        let bm25 = self.get_bm25_index(dir_path).await?;
        let mut write_ms = 0u64;

        // ── 删除磁盘上已不存在的文件（一次谓词 / 一次 commit）──
        if !removed.is_empty() {
            let t = std::time::Instant::now();
            store
                .delete_documents_batch(&removed)
                .await
                .map_err(|e| format!("对账删除已移除文件失败: {}", e))?;
            bm25.delete_documents_batch(&removed)
                .map_err(|e| format!("对账删除已移除文件（BM25）失败: {}", e))?;
            write_ms += t.elapsed().as_millis() as u64;
        }

        let files_read = Arc::new(AtomicU32::new(0));
        let type_counts: Arc<std::sync::Mutex<BTreeMap<String, u32>>> =
            Arc::new(std::sync::Mutex::new(BTreeMap::new()));
        // 预铺**全库**类型分布：对账只处理变化文件，若让生产者从 0 累加，
        // building 期间仪表盘只会看到"本次变化文件的类型"（严重失真）。
        // 预铺后生产者不再累加（type_counts_seeded=true），最终 meta 以清单合并为准。
        if let Ok(mut map) = type_counts.lock() {
            for entry in manifest.files.values() {
                if !entry.skipped {
                    *map.entry(entry.file_type.clone()).or_insert(0) += 1;
                }
            }
        }
        // building 期间先用旧计数占位（对账的"库级计数"要等清单合并后才准确）
        write_index_meta_building(
            dir_path,
            config,
            &meta.generation,
            &meta.previous_generation,
            &type_counts,
            meta.file_count,
            meta.chunk_count,
            meta.vector_count,
        );

        let sink = {
            let dir_path = dir_path.to_string();
            let config = config.clone();
            let gen_id = meta.generation.clone();
            let prev_id = meta.previous_generation.clone();
            let type_counts = Arc::clone(&type_counts);
            // 对账中途无法知道合并后的库级总数：沿用旧计数占位（building=true 已足够表达状态）
            let base_file_count = meta.file_count;
            let base_chunk_count = meta.chunk_count;
            let base_vector_count = meta.vector_count;
            Arc::new(move |_file_count: u32, _chunk_count: u32, _vector_count: u32| {
                write_index_meta_building(
                    &dir_path,
                    &config,
                    &gen_id,
                    &prev_id,
                    &type_counts,
                    base_file_count,
                    base_chunk_count,
                    base_vector_count,
                );
            }) as Arc<dyn Fn(u32, u32, u32) + Send + Sync>
        };

        let report = Self::run_doc_pipeline(
            Arc::clone(&store),
            Arc::clone(&bm25),
            PipelineCtx {
                dir_path: dir_path.to_string(),
                files: to_process,
                hashes,
                chunk_size: config.chunk_size,
                chunk_overlap: config.chunk_overlap,
                html_matcher: html_render_matcher(dir_path),
                cache_dir: utils::get_cache_dir(dir_path),
                batch_limit: batch_chunk_limit(),
                delete_docs_per_batch: true,
                progress_base: 12,
                progress_span: 78,
                emitter: emitter.clone(),
                files_read: Arc::clone(&files_read),
                type_counts: Arc::clone(&type_counts),
                type_counts_seeded: true,
                batch_sink: Some(sink),
            },
        )
        .await?;
        write_ms += report.write_ms;

        // ── 变化后变成"0 chunk"的文件：旧行必须删除，否则清单与实际数据会漂移 ──
        let zero_docs: Vec<String> = report
            .entries
            .iter()
            .filter(|(rel, entry)| {
                entry.chunks == 0
                    && manifest
                        .files
                        .get(rel)
                        .map(|old| old.chunks > 0)
                        .unwrap_or(false)
            })
            .map(|(rel, _)| rel.clone())
            .collect();
        if !zero_docs.is_empty() {
            let t = std::time::Instant::now();
            store
                .delete_documents_batch(&zero_docs)
                .await
                .map_err(|e| format!("对账删除空内容文件旧行失败: {}", e))?;
            bm25.delete_documents_batch(&zero_docs)
                .map_err(|e| format!("对账删除空内容文件旧行（BM25）失败: {}", e))?;
            write_ms += t.elapsed().as_millis() as u64;
        }

        // ── 合并清单：旧条目 - 已删除 + 本次处理结果 ──
        let mut new_files = manifest.files.clone();
        for rel in &removed {
            new_files.remove(rel);
        }
        for (rel, entry) in &report.entries {
            new_files.insert(rel.clone(), entry.clone());
        }
        let new_manifest = FileManifest {
            version: FILE_MANIFEST_VERSION,
            generation: meta.generation.clone(),
            chunk_params_version: config.chunk_params_version(),
            model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
            inference_window: crate::core::embedding::INFERENCE_WINDOW,
            kind_converters: Self::expected_kind_converters(),
            files: new_files,
        };
        let (file_count, chunk_count, type_distribution) = manifest_totals(&new_manifest.files);

        // ── 诊断清单：删掉已移除文件的记录，合并本次处理的记录 ──
        let removed_set: std::collections::HashSet<&str> =
            removed.iter().map(String::as_str).collect();
        let base_skipped: Vec<_> = meta
            .skipped_files
            .into_iter()
            .filter(|s| !removed_set.contains(s.rel_path.as_str()))
            .collect();
        let base_partial: Vec<_> = meta
            .partial_files
            .into_iter()
            .filter(|p| !removed_set.contains(p.rel_path.as_str()))
            .collect();
        let processed: Vec<String> = report.entries.iter().map(|(rel, _)| rel.clone()).collect();
        let (_skip_total, run_skipped) = pipeline::skip_stats();
        let (_partial_total, run_partial) = pipeline::partial_stats();
        let (skipped_files, partial_files) =
            merge_diagnostics(base_skipped, base_partial, &processed, &run_skipped, &run_partial);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let new_meta = build_index_meta(
            config,
            &meta.generation,
            &meta.previous_generation,
            file_count,
            chunk_count,
            now,
            type_distribution,
            false,
            skipped_files.clone(),
            partial_files.clone(),
        );
        save_file_manifest(dir_path, &new_manifest);
        save_metadata(&utils::get_data_dir(dir_path), &new_meta);

        emitter.bump(100, "索引完成");
        self.reindex_in_progress.store(false, Ordering::Release);
        Self::spawn_maintenance(
            Arc::clone(&store),
            Arc::clone(&self.indexing_lock),
            dir_path.to_string(),
            meta.generation.clone(),
        );

        let (truncated_chunks, resplit_chunks) = pipeline::budget_stats();
        let rebuilt = report
            .entries
            .iter()
            .filter(|(_, entry)| entry.chunks > 0)
            .count() as u32;
        let timings = IndexTimings {
            scan_ms,
            prepare_ms: report.prepare_ms,
            embed_ms: report.embed_ms,
            write_ms,
            optimize_ms: 0,
            ivf_ms: 0,
            total_ms: t_total.elapsed().as_millis() as u64,
            chunks: report.chunk_count,
        };
        log_index_timings(rebuilt, report.chunk_count, &timings);
        log::info!(
            "[indexer] 对账式全量完成：复用 {} / 重建 {} / 删除 {}（本次写入 {} chunk / {} vec，库内共 {} chunk）",
            unchanged.len(),
            rebuilt,
            removed.len(),
            report.chunk_count,
            report.vector_count,
            chunk_count
        );
        Ok(KbIndexResult {
            file_count,
            chunk_count,
            vector_count: chunk_count,
            indexed_at: now,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files,
            partial_files,
            timings,
            reused_files: unchanged.len() as u32,
            rebuilt_files: rebuilt,
            removed_files: removed.len() as u32,
        })
    }

    /// **并行流式哈希**：rel_path → (SHA-256, 字节数)。
    ///
    /// 读盘是 IO 密集、哈希是 CPU 密集，`rayon` 并行能显著缩短对账前置阶段；
    /// 单个文件失败（不存在/无权限）只记 warn + 空哈希（对账时按"需处理"处理，
    /// 随后装载阶段会产出带原因的 skipped 条目）。
    async fn hash_all_files(
        base: std::path::PathBuf,
        files: Vec<std::path::PathBuf>,
        emitter: ProgressEmitter,
    ) -> BTreeMap<String, (String, u64)> {
        let total = files.len().max(1);
        let emitter = emitter.clone();
        let result = tokio::task::spawn_blocking(move || {
            let counter = std::sync::atomic::AtomicUsize::new(0);
            let scanned: Vec<(String, (String, u64))> = files
                .par_iter()
                .map(|path| {
                    let rel = path
                        .strip_prefix(&base)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .to_string()
                        .replace('\\', "/");
                    let hashed = match utils::hash_file_sha256(path) {
                        Ok(v) => v,
                        Err(e) => {
                            log::warn!("[indexer] 文件哈希失败（按需处理）: {}", e);
                            (String::new(), 0)
                        }
                    };
                    let done = counter.fetch_add(1, Ordering::Relaxed) + 1;
                    if done % 200 == 0 || done == total {
                        let pct = 1 + (done as u32 * 7 / total as u32);
                        emitter.bump(pct.min(8), format!("校验文件内容 {}/{}", done, total));
                    }
                    (rel, hashed)
                })
                .collect();
            scanned
        })
        .await;
        match result {
            Ok(scanned) => scanned.into_iter().collect(),
            Err(e) => {
                log::warn!("[indexer] 文件哈希任务失败（按需处理）: {}", e);
                BTreeMap::new()
            }
        }
    }

    /// 三段流水线：生产（转换 + 分块，专用 rayon 池并行）→ 推理（GPU 线程）→ 写库（主任务）。
    ///
    /// `ctx.delete_docs_per_batch` 决定写库前是否按 `doc_name` 先删旧行（对账模式）。
    /// 批次按**文件边界**切分：同一文件的 chunk 永不跨批，先删后写因此是安全的。
    async fn run_doc_pipeline(
        store: Arc<LanceStore>,
        bm25: Arc<Bm25Index>,
        ctx: PipelineCtx,
    ) -> Result<PipelineReport, String> {
        let PipelineCtx {
            dir_path,
            files,
            hashes,
            chunk_size,
            chunk_overlap,
            html_matcher,
            cache_dir,
            batch_limit,
            delete_docs_per_batch,
            progress_base,
            progress_span,
            emitter,
            files_read,
            type_counts,
            type_counts_seeded,
            batch_sink,
        } = ctx;

        let total = files.len() as u32;
        // A（生产→推理）：有界 sync_channel，满 2 批阻塞生产者形成背压
        let (batch_tx, batch_rx) = std::sync::mpsc::sync_channel::<WorkBatch>(2);
        // B（推理→写库）：容量 1，写库与下一批推理重叠
        let (embed_tx, mut embed_rx) = tokio::sync::mpsc::channel::<EmbedBatch>(1);
        let rt = tokio::runtime::Handle::current();

        // ── 生产者：转换（缓存）→ 分块 → 逐文件条目 ──
        let producer_emitter = emitter.clone();
        let producer_files_read = Arc::clone(&files_read);
        let producer_type_counts = Arc::clone(&type_counts);
        let producer = std::thread::spawn(move || -> Result<(Vec<(String, FileEntry)>, u64), String> {
            let t0 = std::time::Instant::now();
            let mut entries: Vec<(String, FileEntry)> = Vec::with_capacity(files.len());
            let mut batch: Vec<DocumentChunk> = Vec::with_capacity(batch_limit);
            let mut batch_docs: Vec<String> = Vec::new();
            let mut batch_bytes = 0usize;

            /// 冲刷当前批（整文件集合；发送失败说明推理线程已退出）
            fn flush(
                tx: &std::sync::mpsc::SyncSender<WorkBatch>,
                batch: &mut Vec<DocumentChunk>,
                docs: &mut Vec<String>,
                bytes: &mut usize,
            ) -> Result<(), String> {
                if batch.is_empty() {
                    return Ok(());
                }
                let chunks = std::mem::take(batch);
                let docs = std::mem::take(docs);
                *bytes = 0;
                tx.send(WorkBatch { chunks, docs })
                    .map_err(|_| "推理线程已退出（内部通道关闭），索引中止".to_string())
            }

            let window = prepare_parallelism();
            let prep_pool = rayon::ThreadPoolBuilder::new()
                .num_threads(window)
                .thread_name(|i| format!("mdgo-prep-{}", i))
                .build()
                .ok();

            for (wi, window_files) in files.chunks(window).enumerate() {
                let prepared: Vec<PreparedFile> = match prep_pool.as_ref() {
                    Some(pool) => pool.install(|| {
                        window_files
                            .par_iter()
                            .map(|p| {
                                prepare_file_for_batch(
                                    &dir_path,
                                    p,
                                    chunk_size,
                                    chunk_overlap,
                                    html_matcher.as_ref(),
                                )
                            })
                            .collect()
                    }),
                    None => window_files
                        .iter()
                        .map(|p| {
                            prepare_file_for_batch(
                                &dir_path,
                                p,
                                chunk_size,
                                chunk_overlap,
                                html_matcher.as_ref(),
                            )
                        })
                        .collect(),
                };

                for prepared_file in prepared {
                    let (hash, size) = hashes
                        .get(&prepared_file.rel)
                        .cloned()
                        .unwrap_or_default();
                    let skipped = prepared_file.chunks.is_none();
                    let skip_code = prepared_file.skip_code;
                    let doc_chunks = prepared_file.chunks.unwrap_or_default();
                    let entry = FileEntry {
                        hash,
                        size,
                        chunks: doc_chunks.len() as u32,
                        file_type: prepared_file.file_type.to_string(),
                        skipped,
                        skip_code: skip_code.to_string(),
                    };
                    entries.push((prepared_file.rel.clone(), entry));
                    if !skipped && !type_counts_seeded {
                        if let Ok(mut map) = producer_type_counts.lock() {
                            *map.entry(prepared_file.file_type.to_string()).or_insert(0) += 1;
                        }
                    }
                    if doc_chunks.is_empty() {
                        continue;
                    }
                    producer_files_read.fetch_add(1, Ordering::Relaxed);

                    // 先判"加进来会不会超"：批次永远以**完整文件**为最小单位
                    if !batch.is_empty()
                        && (batch.len() + doc_chunks.len() > batch_limit
                            || batch_bytes >= BATCH_BYTE_BUDGET)
                    {
                        flush(&batch_tx, &mut batch, &mut batch_docs, &mut batch_bytes)?;
                    }
                    for c in doc_chunks {
                        batch_bytes += chunk_bytes(&c);
                        batch.push(c);
                    }
                    batch_docs.push(prepared_file.rel);
                    if batch.len() >= batch_limit || batch_bytes >= BATCH_BYTE_BUDGET {
                        flush(&batch_tx, &mut batch, &mut batch_docs, &mut batch_bytes)?;
                    }
                }

                let processed = ((wi + 1) * window).min(total as usize);
                let pct = progress_base
                    + (processed as u32 * progress_span / total.max(1));
                producer_emitter.bump(
                    pct,
                    format!("读取文件 {}/{}（本批 {} 文本块）", processed, total, batch.len()),
                );
            }

            flush(&batch_tx, &mut batch, &mut batch_docs, &mut batch_bytes)?;
            drop(batch_tx); // 关闭通道 → 推理线程正常收尾
            Ok((entries, t0.elapsed().as_millis() as u64))
        });

        // ── 推理线程：分词（rayon 并行）+ GPU 推理（独占全局 session）──
        let embedder_emitter = emitter.clone();
        let embedder_cache_dir = cache_dir;
        let embedder = std::thread::spawn(move || -> Result<u64, String> {
            let mut embed_ms = 0u64;
            while let Ok(batch) = batch_rx.recv() {
                let WorkBatch { chunks, docs } = batch;
                let pe = embedder_emitter.clone();
                let cb = move |done: usize, total_groups: usize, msg: &str| {
                    pe.note(format!("{}（{}/{} 组）", msg, done, total_groups), 150);
                };
                let t = std::time::Instant::now();
                let vectors = rt.block_on(pipeline::embed_chunks(
                    &chunks,
                    Some(&cb),
                    &embedder_cache_dir,
                ))?;
                embed_ms += t.elapsed().as_millis() as u64;
                if rt
                    .block_on(embed_tx.send(EmbedBatch {
                        chunks,
                        vectors,
                        docs,
                    }))
                    .is_err()
                {
                    return Err("写库侧已退出（内部通道关闭），索引中止".to_string());
                }
            }
            Ok(embed_ms)
        });

        // ── 写库（主任务）：对账模式先按 doc 删旧行，再追加新行 ──
        let mut total_chunks = 0u32;
        let mut total_vectors = 0u32;
        let mut write_ms = 0u64;
        let mut writer_err: Option<String> = None;
        while let Some(batch) = embed_rx.recv().await {
            let t = std::time::Instant::now();
            if delete_docs_per_batch && !batch.docs.is_empty() {
                if let Err(e) = store.delete_documents_batch(&batch.docs).await {
                    writer_err = Some(e);
                    break;
                }
                if let Err(e) = bm25.delete_documents_batch(&batch.docs) {
                    writer_err = Some(e);
                    break;
                }
            }
            if let Err(e) =
                pipeline::write_chunks(&store, &bm25, &batch.chunks, &batch.vectors).await
            {
                writer_err = Some(e);
                break;
            }
            write_ms += t.elapsed().as_millis() as u64;
            total_chunks += batch.chunks.len() as u32;
            total_vectors += batch.vectors.len() as u32;
            log::info!(
                "[indexer] 批次落库: {} chunk / {} vec | 写库后 RSS {} MB",
                batch.chunks.len(),
                batch.vectors.len(),
                current_rss_mb()
            );
            if let Some(sink) = &batch_sink {
                sink(
                    files_read.load(Ordering::Relaxed),
                    total_chunks,
                    total_vectors,
                );
            }
            emitter.note(
                format!(
                    "已写入 {} 文本块（{}/{} 文件）",
                    total_chunks,
                    files_read.load(Ordering::Relaxed),
                    total
                ),
                200,
            );
        }
        drop(embed_rx);

        let (producer_join, embedder_join) =
            tokio::task::spawn_blocking(move || (producer.join(), embedder.join()))
                .await
                .map_err(|e| format!("索引工作线程 join 失败: {}", e))?;

        // 错误优先级：推理线程 → 写库 → 生产线程（前者失败会连带关闭下游通道）
        let embed_ms = match embedder_join {
            Ok(Ok(ms)) => ms,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("推理线程异常退出（panic）".to_string()),
        };
        if let Some(e) = writer_err {
            return Err(e);
        }
        let (entries, prepare_ms) = match producer_join {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("生产线程异常退出（panic）".to_string()),
        };

        Ok(PipelineReport {
            entries,
            chunk_count: total_chunks,
            vector_count: total_vectors,
            prepare_ms,
            embed_ms,
            write_ms,
        })
    }

    /// 收尾后台任务：**先建 IVF 向量索引，再 Lance 碎片整理**。
    ///
    /// 为什么后台化：这两步不影响"能不能检索"（数据已全部落库、元数据已落盘），
    /// 但耗时可达分钟级（大库 kmeans / compaction），同步执行会让用户看到
    /// "卡在 99%"。现在索引写完即返回 100%，后台整理只影响检索延迟。
    ///
    /// 为什么**先建索引**：全量重建后到 IVF 就绪前，每次检索都是全表暴力扫描
    /// （大库上单查几百 ms ~ 数秒）。旧顺序（先 compaction）把这个"可检索但慢"
    /// 的窗口拉长到整段整理时间；反序后索引 134ms 就绪（实测 2588 chunk），
    /// compaction 紧随其后，`OptimizeAction::All` 会自行优化/重映射索引，不会失效。
    ///
    /// 安全约束：
    /// - 先拿 `indexing_lock`（与**所有**索引写入串行）：既避免后台整理与新索引
    ///   同时改库，也避免 Windows 上"旧代 rename"被后台句柄挡住；
    /// - 拿到锁后校验 `building=false`（见 [`Self::maintenance_still_valid`]）。
    ///
    /// 为什么**不**按"代际相等"判定：任务可能在等锁期间被后续全量索引推进代际。
    /// 若按代际相等，等锁的旧任务会放弃、而新任务又因 `MAINTENANCE_ACTIVE` 被跳过
    /// → **最新一代永远没人整理**（IVF 缺失、检索退化全表扫描）。任务持有的
    /// `store` 是按目录打开的，拿到锁时操作的必然是"当前这一代"的表，只要它
    /// `building=false`（完整写完），整理它就是正确的。
    fn spawn_maintenance(
        store: Arc<LanceStore>,
        index_lock: Arc<Mutex<()>>,
        dir_path: String,
        generation: String,
    ) {
        if MAINTENANCE_ACTIVE.swap(true, Ordering::SeqCst) {
            log::info!("[indexer] 已有后台整理任务在运行，跳过本次");
            return;
        }
        tokio::spawn(async move {
            // 无论正常结束还是被取消/panic，都必须复位 maintaining 标记
            struct FlagGuard;
            impl Drop for FlagGuard {
                fn drop(&mut self) {
                    MAINTENANCE_ACTIVE.store(false, Ordering::SeqCst);
                }
            }
            let _flag = FlagGuard;

            let t0 = std::time::Instant::now();
            let _write_guard = index_lock.lock().await;
            if !Self::maintenance_still_valid(&dir_path, &generation) {
                log::info!("[indexer] 索引仍在写入或元数据缺失，放弃后台整理");
                return;
            }
            // ① **先建向量索引**：全量重建后到 IVF 就绪前，每次检索都是全表暴力扫描
            //    （大库上一查就是几百 ms ~ 数秒）。先建索引把"可检索但慢"的窗口压到最短；
            //    compaction 放在后面，`OptimizeAction::All` 自身会优化/重映射索引，不会让它失效。
            match store.ensure_vector_index().await {
                Ok(()) => log::info!(
                    "[indexer][后台] 向量索引就绪（{}ms）",
                    t0.elapsed().as_millis()
                ),
                Err(e) => {
                    log::warn!("[indexer][后台] 向量索引构建失败（检索退化为全表扫描）: {}", e)
                }
            }

            if !Self::maintenance_still_valid(&dir_path, &generation) {
                log::info!("[indexer] 索引状态已变化，跳过后台碎片整理");
                return;
            }
            // ② 再碎片整理：合并小 fragment + 清理旧 manifest 版本（写入侧已不需要它）
            match store.optimize_all().await {
                Ok(stats) => log::info!(
                    "[indexer][后台] Lance 碎片整理完成（后台总耗时 {}ms）: {:?}",
                    t0.elapsed().as_millis(),
                    stats
                ),
                Err(e) => log::warn!("[indexer][后台] Lance 碎片整理失败（不阻断）: {}", e),
            }
        });
    }

    /// 后台整理前置校验：元数据存在且**不在 building 状态**（= 有一份完整写完的索引）。
    ///
    /// `generation` 只用于日志（记录代际是否在等待期间推进过）——**不参与判定**，
    /// 理由见 [`Self::spawn_maintenance`] 的文档。
    fn maintenance_still_valid(dir_path: &str, generation: &str) -> bool {
        match load_metadata(&utils::get_data_dir(dir_path)) {
            Some(m) => {
                if m.building {
                    return false;
                }
                if m.generation != generation {
                    log::info!(
                        "[indexer] 索引代际已在等待期间推进（{} → {}），后台整理将作用于最新一代",
                        generation,
                        m.generation
                    );
                }
                true
            }
            None => false,
        }
    }

    /// ─── 单文件索引（增量）───

    /// P0-4 版本守卫（🟠 M13 修复）：索引元数据缺失或分块参数版本与当前配置不一致时
    /// 返回 `true`，调用方（增量写入路径）应跳过本次写入并提示全量重建，
    /// 避免「新参数分块写入旧参数索引」导致新旧粒度混库。
    ///
    /// 空版本（旧索引）同样视为不匹配（M21 语义：分块口径已从字符升级为 token，
    /// 旧索引必须重建后才能增量）。
    ///
    /// **Phase 0C**：这是**全局粒度**守卫（分块器/注册表语义级变化）。单个转换器
    /// 升级由 [`Self::mismatched_kinds`] 按 `source_kind` 判定，**不应**拦住其它类型的增量。
    fn params_version_mismatch(&self, dir_path: &str) -> bool {
        let Some(meta) = load_metadata(&utils::get_data_dir(dir_path)) else {
            return false; // 无索引记录（首次全量/首次增量场景）不做守卫
        };
        let cfg_version = self.config_store.read().chunk_params_version();
        if meta.chunk_params_version.is_empty() || meta.chunk_params_version != cfg_version {
            log::warn!(
                "[indexer] 分块参数已变更（索引={} 当前={}），跳过增量写入，请全量重建索引",
                meta.chunk_params_version,
                cfg_version
            );
            return true;
        }
        // 模型身份守卫：同一 model_id 但权重/导出/窗口变化时，旧向量不可与新向量混库。
        // `uninitialized` 表示本进程尚未完成模型初始化，不做比较（避免误报）。
        let fp = crate::core::embedding::get_model_fingerprint_cached();
        if fp != "uninitialized" && !meta.model_fingerprint.is_empty() && meta.model_fingerprint != fp {
            log::warn!(
                "[indexer] embedding 模型指纹已变更（索引={} 当前={}），跳过增量写入，请全量重建索引",
                meta.model_fingerprint,
                fp
            );
            return true;
        }
        if meta.inference_window != 0
            && meta.inference_window != crate::core::embedding::INFERENCE_WINDOW
        {
            log::warn!(
                "[indexer] 推理窗口已变更（索引={} 当前={}），跳过增量写入，请全量重建索引",
                meta.inference_window,
                crate::core::embedding::INFERENCE_WINDOW
            );
            return true;
        }
        false
    }

    /// **Phase 0C**：哪些 `source_kind` 的转换器与注册表**期望值**不一致。
    ///
    /// 这是"按文件类型失效"（方案 §5.5 / 裁决 R2）的核心：
    /// - 升级 pdf-inspector → 只有 `["pdf"]`，Word/Excel 的增量索引**照常工作**；
    /// - 旧索引（`kind_converters` 为空且 `source_kind` 列为 NULL）→ 返回**全部**期望 kind，
    ///   即"首次升级需一次全量重建"。
    ///
    /// 判定依据优先用 `IndexMeta.kind_converters` 快照（避免全表扫）；快照缺失时
    /// 由 `status()` 侧回退到 LanceDB 实际列扫描（见 `status`）。
    fn expected_kind_converters() -> std::collections::BTreeMap<String, String> {
        let reg = filekind::registry();
        let mut out = std::collections::BTreeMap::new();
        for k in reg.kinds() {
            let kind = k.caps.source_kind;
            let label = match k.converter {
                filekind::Converter::Plain => {
                    crate::core::document::loader::ConverterInfo::NATIVE.label()
                }
                filekind::Converter::LegacyPdf => {
                    crate::core::document::loader::ConverterInfo::PDF_EXTRACT.label()
                }
                filekind::Converter::PdfInspector => {
                    crate::core::document::loader::ConverterInfo::PDF_INSPECTOR.label()
                }
                filekind::Converter::AnyDoc => {
                    crate::core::document::loader::ConverterInfo::ANYDOC.label()
                }
                // Phase 4：EPUB 独立失效粒度键（source_kind = "epub"）→
                // 富化实现变化只让 epub 判为过期，Office 增量索引照常工作
                filekind::Converter::Epub => {
                    crate::core::document::loader::ConverterInfo::EPUB.label()
                }
            };
            out.insert(kind.to_string(), label);
        }
        out
    }

    /// 与注册表期望不一致的 `source_kind` 集合（Phase 0C）
    fn mismatched_kinds(&self, dir_path: &str) -> Vec<String> {
        let Some(meta) = load_metadata(&utils::get_data_dir(dir_path)) else {
            return Vec::new(); // 无索引记录 → 不守卫
        };
        if meta.chunk_params_version.is_empty() {
            // 旧索引：连分块身份都不可信 → 全量重建（不在此处逐 kind 判定）
            return Vec::new();
        }
        let expected = Self::expected_kind_converters();
        if meta.kind_converters.is_empty() {
            // 0C 之前建立的索引没有 kind 快照 → 全部 kind 视为过期（需一次全量重建）
            log::warn!("[indexer] 索引缺少 kind_converters 快照（0C 之前的旧索引）→ 全部类型过期");
            return expected.keys().cloned().collect();
        }
        let out = stale_kinds_from_snapshot(&expected, &meta.kind_converters);
        for kind in &out {
            log::info!(
                "[indexer] 类型 {} 转换器已变更（索引={:?} 当前={:?}）→ 该类型需重建",
                kind,
                meta.kind_converters.get(kind),
                expected.get(kind)
            );
        }
        out
    }

    pub async fn index_file(&self, dir_path: &str, rel_path: &str, abs_path: &str) -> Result<(), String> {
        // 统一写入门：与全量/批量/watcher 的写操作互斥（避免两个写入队列同时改库）
        let _gate = self.indexing_lock.lock().await;
        // D3：watcher 增量路径必须与全量扫描同口径（filekind 白名单）。旧实现无过滤，导致
        // ① 增量入库的非白名单格式在全量重建后静默消失；② 二进制文件被反复 UTF-8 读取刷警告。
        if !filekind::is_indexable(rel_path) {
            return Ok(());
        }
        // 黑名单兜底（含「文档索引排除」）：watcher 启动时固定的过滤规则可能滞后，
        // 入库前按 ConfigStore 最新配置再过滤一次（与 scan_directory 同口径）。
        {
            let cfg = self.config_store.read();
            let ignore = IgnoreMatcher::new(&cfg.dir_blacklist, &cfg.file_blacklist);
            // 与 Agent 文件工具一致：逐级检查祖先目录；避免“目录黑名单 + 文件 ! 放行”
            // 让增量路径越过被忽略的父目录。
            if !ignore.allows_path(rel_path, false) {
                return Ok(());
            }
        }
        // 代码文件索引开关：关闭时代码文件不入库（watcher 单文件路径同样适用）
        if !self.config_store.read().allows_file(rel_path) {
            return Ok(());
        }
        // 🟠 M13：分块参数版本不一致 → 跳过 watcher 单文件增量（防止新旧参数混库）
        if self.params_version_mismatch(dir_path) {
            return Ok(());
        }
        // Phase 0C：仅当**本文件所属类型**过期时跳过（升级 pdf-inspector 不应拦住
        // Word/Markdown 的增量索引）
        let my_kind = filekind::lookup(rel_path).map(|k| k.caps.source_kind).unwrap_or("");
        if !my_kind.is_empty() && self.mismatched_kinds(dir_path).iter().any(|k| k == my_kind) {
            log::debug!("[indexer] 类型 {} 需重建，跳过单文件增量: {}", my_kind, rel_path);
            return Ok(());
        }
        // 哈希必须在**装载之前**算（hash-before-load）：写完再算会把"处理期间被改动"
        // 的新内容哈希记进清单，而库里是旧行 → 下次对账误判"未变化"而跳过（见 entry_from_pre）。
        let pre_hash = utils::hash_file_sha256(Path::new(abs_path)).ok();
        // document_stage → chunk_stage → embedding_stage → index_stage
        let src = match load_with_cache(dir_path, Path::new(abs_path), rel_path) {
            Ok(s) => s,
            Err(reason) => {
                pipeline::record_skip(rel_path, &reason);
                log::debug!("[pipeline] 跳过文件 {}: {}", rel_path, reason.message());
                // 注意：这里**不动**文件清单与旧行——转换失败可能是临时的（文件被占用、
                // 盘符抖动）。保留旧哈希会让下一次全量对账发现"哈希已变"→ 重试该文件，
                // 从而自愈；把条目改成 skipped 反而会永久跳过它。
                return Ok(());
            }
        };
        let html_matcher = html_render_matcher(dir_path);
        let cfg = self.config_store.read();
        let doc_chunks = pipeline::chunk_document(&src, cfg.chunk_size, cfg.chunk_overlap, html_matcher.as_ref());
        drop(cfg);
        if doc_chunks.is_empty() {
            // 文件变空（或内容被清洗后不可索引）：旧行必须删除，否则库里残留
            // "磁盘上已不存在的内容"；清单同步记录 0 chunk，下一次对账不会重复处理。
            let store = self.get_lance_store(dir_path).await;
            let old_chunks = if store.open_table().await.is_ok() {
                let old = self.count_document_chunks(&store, rel_path).await;
                let _ = store.delete_document(rel_path).await;
                old
            } else {
                0
            };
            if let Ok(bm25) = self.get_bm25_index(dir_path).await {
                let _ = bm25.delete_document(rel_path);
            }
            let entry = entry_from_pre(rel_path, pre_hash.as_ref(), 0, false);
            upsert_manifest_entries(dir_path, &[(rel_path.to_string(), entry)]);
            if old_chunks > 0 {
                self.update_metadata_delta(
                    dir_path,
                    -1,
                    -(old_chunks as i32),
                    -(old_chunks as i32),
                    &[],
                )
                .await;
            }
            return Ok(());
        }

        let vectors = pipeline::embed_chunks(&doc_chunks, None, &utils::get_cache_dir(dir_path)).await?;

        // ── LanceDB：确保表存在，先删后写（统一入口 replace_document_chunks，A1）──
        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await.ok();

        // 统计旧 chunk 数，用于元数据差值计算（避免每次 index 后 chunk_count 累积增长）
        let old_chunks = self
            .replace_document_chunks(&store, bm25.as_deref(), rel_path, &doc_chunks, &vectors)
            .await?;

        let new_count = doc_chunks.len() as i32;
        let old_count = old_chunks as i32;
        let chunk_delta = new_count - old_count;
        let vector_delta = new_count - old_count; // 每个 chunk 生成一个向量
        let file_delta = if old_chunks == 0 { 1 } else { 0 };
        log::info!("[indexer] 更新元数据,new_count: {}, old_count: {}, file_delta: {}, chunk_delta: {}, vector_delta: {}", new_count, old_count, file_delta, chunk_delta, vector_delta);

        // Phase 0C：刷新本文件类型的转换器快照
        let touched = vec![filekind::lookup(rel_path)
            .map(|k| k.caps.source_kind.to_string())
            .unwrap_or_default()];
        // §5.3：单文件路径同样合并诊断（该文件若仍跳过/部分索引，记录被刷新；
        // 若已修复，则从清单中移除）
        let (_, skip_details) = pipeline::skip_stats();
        let (_, partial_details) = pipeline::partial_stats();
        let processed_paths = vec![rel_path.to_string()];
        self.update_metadata_delta_with_diag(
            dir_path,
            file_delta,
            chunk_delta,
            vector_delta,
            &touched,
            &processed_paths,
            &skip_details,
            &partial_details,
        )
        .await;
        // 文件清单：写入成功后更新（写在数据之后 → 崩溃时清单偏旧 → 下次对账重做，安全）
        let entry = entry_from_pre(rel_path, pre_hash.as_ref(), doc_chunks.len() as u32, false);
        upsert_manifest_entries(dir_path, &[(rel_path.to_string(), entry)]);
        Ok(())
    }

    /// ─── 批量文件索引（Watcher 防抖合并后调用）───
    ///
    /// 与 `index_file` 单文件独立 Embedding 不同，本方法将同一批待处理文件
    /// 统一做 `chunk_stage` + 单次 `embedding_stage`（写放大从"每文件一次推理"
    /// 降为"每批一次推理"），再逐文件 先删后写（LanceDB + BM25）。
    ///
    /// 内存治理（三级 batch，防止大目录拷贝/解压时一次性载入海量 chunk）：
    /// 1. 文件级：每批至多 [MAX_FILES_PER_BATCH] 个文件
    /// 2. chunk 级：embedding 前按 [batch_chunk_limit]（64/128/256）再拆分
    /// 3. 推理级：embedding 内部按 BATCH_SIZE 分批执行
    pub async fn index_files_batch(
        &self,
        dir_path: &str,
        files: &[(String, String)],
    ) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }
        // 统一写入门：watcher 批处理与手动索引（全量/增量/按类型重建）互斥。
        // 旧实现只在命令层 pause watcher，但**已在执行中的批处理不会被打断**，
        // 与手动索引并发写 Lance/BM25。
        let _gate = self.indexing_lock.lock().await;
        // 🟠 M13：分块参数版本不一致 → 跳过 watcher 批量增量（防止新旧参数混库）
        if self.params_version_mismatch(dir_path) {
            return Ok(());
        }
        // Phase 0C：按类型失效——**每批只算一次**，避免逐文件读元数据
        let stale_kinds = self.mismatched_kinds(dir_path);
        if !stale_kinds.is_empty() {
            log::info!("[indexer] 以下类型转换器已变更，将跳过其增量写入: {:?}", stale_kinds);
        }

        let cfg = self.config_store.read();
        let chunk_size = cfg.chunk_size;
        let chunk_overlap = cfg.chunk_overlap;
        let index_code_files = cfg.index_code_files;
        // 目录/文件黑名单（含「文档索引排除」）：watcher 的事件过滤在启动时固定，
        // 配置更新后不会重建 → 入库前按 ConfigStore 最新配置再过滤一次（与
        // scan_directory 同口径），保证被排除目录的文件变更不会被 watcher 重新写回索引。
        let ignore = IgnoreMatcher::new(&cfg.dir_blacklist, &cfg.file_blacklist);
        drop(cfg);
        let html_matcher = html_render_matcher(dir_path);

        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await?;
        let chunk_limit = batch_chunk_limit();

        let mut file_delta = 0i32;
        let mut chunk_delta = 0i32;
        // 文件清单更新批次（写入成功后统一 upsert）
        let mut manifest_updates: Vec<(String, FileEntry)> = Vec::new();
        // 每个文件**装载前**算好的内容哈希（hash-before-load，见 entry_from_pre）
        let mut pre_map: HashMap<String, Option<(String, u64)>> = HashMap::new();
        // Phase 0C：本批**实际成功写入**的 source_kind。只能用它刷新快照——用"收到的文件"
        // 会引入最坏的一类不一致（见下方 `touched` 处注释）。
        let mut written_kinds: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

        // ── 文件级分批：控制单批内存峰值 ──
        for files_chunk in files.chunks(MAX_FILES_PER_BATCH) {
            // ── chunk_stage：逐文件分块，保留文件分组用于先删后写 ──
            let mut groups: Vec<(String, Vec<DocumentChunk>)> = Vec::new();
            for (rel, abs) in files_chunk {
                // D3：与全量扫描同口径，避免"增量入库 → 全量重建后消失"的不对称
                if !filekind::is_indexable(rel) {
                    continue;
                }
                // 黑名单兜底（含「文档索引排除」）：与 scan_directory 同口径
                if !ignore.allows_path(rel, false) {
                    continue;
                }
                // 代码文件索引开关：关闭时代码文件不进批量增量
                if !crate::core::config::allows_file_with(rel, index_code_files) {
                    continue;
                }
                // Phase 0C：仅跳过「本文件所属类型已过期」的文件
                if !stale_kinds.is_empty() {
                    let my_kind = filekind::lookup(rel).map(|k| k.caps.source_kind).unwrap_or("");
                    if !my_kind.is_empty() && stale_kinds.iter().any(|k| k == my_kind) {
                        continue;
                    }
                }
                // 哈希必须在装载之前算（hash-before-load，理由见 entry_from_pre）
                pre_map.insert(
                    rel.clone(),
                    utils::hash_file_sha256(Path::new(abs)).ok(),
                );
                let src = match load_with_cache(dir_path, Path::new(abs), rel) {
                    Ok(s) => s,
                    Err(reason) => {
                        pipeline::record_skip(rel, &reason);
                        continue;
                    }
                };
                let doc_chunks =
                    pipeline::chunk_document(&src, chunk_size, chunk_overlap, html_matcher.as_ref());
                if doc_chunks.is_empty() {
                    continue;
                }
                groups.push((rel.clone(), doc_chunks));
            }
            if groups.is_empty() {
                continue;
            }

            // ── chunk 级分批：embedding + 写库按 chunk_limit 拆分 ──
            let total_groups = groups.len();
            let mut start = 0usize;
            while start < total_groups {
                let mut end = start;
                let mut count = 0usize;
                while end < total_groups {
                    let n = groups[end].1.len();
                    if end > start && count + n > chunk_limit {
                        break;
                    }
                    count += n;
                    end += 1;
                }

                // ── 单文件 chunk 数超过 chunk_limit：分片嵌入 + 写入 ──
                // 旧数据只删一次，再逐片写入，避免整体载入内存峰值过高（B4）
                if end == start + 1 && count > chunk_limit {
                    let (rel, chunks) = &groups[start];
                    let old_chunks = self.count_document_chunks(&store, rel).await;
                    if let Err(e) = store.delete_document(rel).await {
                        log::warn!("[indexer] 批量索引删除旧 LanceDB 数据失败 ({}): {}", rel, e);
                    }
                    for slice in chunks.chunks(chunk_limit) {
                        let vectors = pipeline::embed_chunks(slice, None, &utils::get_cache_dir(dir_path)).await?;
                        store.add_chunks(slice, &vectors).await.map_err(|e| {
                            log::error!("[indexer] 批量索引写入 LanceDB 失败 ({}): {}", rel, e);
                            e
                        })?;
                    }
                    // BM25：整篇一次替换（不是每片一次 commit）
                    if let Err(e) = bm25.replace_documents(rel, chunks) {
                        log::error!("[indexer] 批量索引写入 BM25 失败 ({}): {}", rel, e);
                        // 回滚 Lance：让该文件回到「未索引」，下次增量可自愈
                        let _ = store.delete_document(rel).await;
                        return Err(e);
                    }
                    chunk_delta += chunks.len() as i32 - old_chunks as i32;
                    if old_chunks == 0 {
                        file_delta += 1;
                    }
                    let entry = entry_from_pre(
                        rel,
                        pre_map.get(rel).and_then(|o| o.as_ref()),
                        chunks.len() as u32,
                        false,
                    );
                    manifest_updates.push((rel.clone(), entry));
                    if let Some(k) = filekind::lookup(rel).map(|k| k.caps.source_kind) {
                        if !k.is_empty() {
                            written_kinds.insert(k.to_string());
                        }
                    }
                    start = end;
                    continue;
                }

                // ── embedding_stage：本子批一次性向量化 ──
                let batch_chunks: Vec<DocumentChunk> = groups[start..end]
                    .iter()
                    .flat_map(|(_, chunks)| chunks.iter().cloned())
                    .collect();
                let vectors = pipeline::embed_chunks(&batch_chunks, None, &utils::get_cache_dir(dir_path)).await?;

                // ── index_stage：Lance 逐文件先删后写；BM25 本子批**合并为 1 次提交** ──
                //
                // 旧实现每文件 2 次 BM25 commit（delete + add）→ 一批 50 个文件 = 100 次
                // commit/merge，Windows 上文件锁竞争被放大。现在整批只 1 次 commit。
                let mut bm25_items: Vec<(String, Vec<DocumentChunk>)> = Vec::new();
                let mut written: Vec<(String, usize, usize)> = Vec::new(); // (rel, new, old)
                let mut offset = 0usize;
                for (rel, doc_chunks) in &groups[start..end] {
                    let n = doc_chunks.len();
                    let vs = &vectors[offset..offset + n];
                    offset += n;

                    match self.sync_lance_chunks(&store, rel, doc_chunks, vs).await {
                        Ok((old_chunks, changed)) => {
                            written.push((rel.clone(), n, old_chunks));
                            // chunk 完全没变时不重写 BM25（省一次 commit）
                            if changed {
                                bm25_items.push((rel.clone(), doc_chunks.clone()));
                            }
                        }
                        Err(e) => {
                            log::error!("[indexer] 批量索引写入 LanceDB 失败 ({}): {}", rel, e);
                            continue;
                        }
                    }
                }
                if !bm25_items.is_empty() {
                    if let Err(e) = bm25.replace_documents_batch(&bm25_items) {
                        // 回滚本子批的 Lance 写入：文件回到「未索引」，下次增量重建，
                        // 避免 Lance 有数据而 BM25 缺失的永久不一致
                        log::error!("[indexer] 批量索引写入 BM25 失败（回滚本批 Lance 数据）: {}", e);
                        for (rel, _) in &bm25_items {
                            let _ = store.delete_document(rel).await;
                        }
                        return Err(e);
                    }
                }
                for (rel, n, old_chunks) in &written {
                    chunk_delta += *n as i32 - *old_chunks as i32;
                    if *old_chunks == 0 {
                        file_delta += 1;
                    }
                    let entry = entry_from_pre(
                        rel,
                        pre_map.get(rel).and_then(|o| o.as_ref()),
                        *n as u32,
                        false,
                    );
                    manifest_updates.push((rel.clone(), entry));
                    if let Some(k) = filekind::lookup(rel).map(|k| k.caps.source_kind) {
                        if !k.is_empty() {
                            written_kinds.insert(k.to_string());
                        }
                    }
                }
                start = end;
            }
        }

        // 文件清单：本批成功写入的条目统一 upsert（写数据之后 → 崩溃时清单偏旧，安全）
        upsert_manifest_entries(dir_path, &manifest_updates);
        // Phase 0C：把**本批实际写入**的 source_kind 快照刷新为当前转换器。
        //
        // ⚠ 不能用"本批收到的所有文件"的 kind（`source_kinds_of(files)`）：其中包含
        // 「因该类型已过期而被上面守卫 `continue` 掉」的文件。若把它们也刷成"当前转换器"，
        // 就会出现最坏的一类不一致——升级 pdf-inspector 后 watcher 只要收到**一个** PDF 事件，
        // 快照即被刷成 "pdf-inspector@1.19.0" → `stale_kinds` 变空 → 用户不再被提示重建，
        // 而库里该类型的 chunk 仍是旧转换器产物（正是按类型失效要防的"新旧混库"）。
        // 转换失败的文件同理不计入（否则它们的旧 chunk 残留却显示为最新）。
        let touched: Vec<String> = written_kinds.into_iter().collect();
        // §5.3：本批处理过的路径（用于按路径合并诊断清单）
        let processed: Vec<String> = files.iter().map(|(rel, _)| rel.clone()).collect();
        let (_, skip_details) = pipeline::skip_stats();
        let (_, partial_details) = pipeline::partial_stats();
        self.update_metadata_delta_with_diag(
            dir_path,
            file_delta,
            chunk_delta,
            chunk_delta,
            &touched,
            &processed,
            &skip_details,
            &partial_details,
        )
        .await;
        Ok(())
    }

    /// ─── 单文件删除（增量）───

    pub async fn remove_file(&self, dir_path: &str, rel_path: &str) -> Result<(), String> {
        // 统一写入门：删除与批量/全量写入互斥，避免同一目录并发写
        let _gate = self.indexing_lock.lock().await;
        let store = self.get_lance_store(dir_path).await;
        let mut deleted_chunks = 0u32;
        let mut bm25_deleted = 0usize;

        if store.open_table().await.is_ok() {
            deleted_chunks = self.count_document_chunks(&store, rel_path).await;
            if store.delete_document(rel_path).await.is_err() {
                log::error!("[indexer] 删除 LanceDB 文档失败: {}", rel_path);
            }
        }

        // 仅在 BM25 索引目录已存在时清理，避免为从未索引的文件创建空索引目录
        if Path::new(&utils::get_bm25_dir(dir_path)).exists() {            if let Ok(bm25) = self.get_bm25_index(dir_path).await {
                match bm25.delete_document(rel_path) {
                    Ok(n) => bm25_deleted = n,
                    Err(e) => log::error!("[indexer] 删除 BM25 文档失败 ({}): {}", rel_path, e),
                }
            }
        }

        // 文件清单：删除成功后移除条目（先删数据、后改清单 → 崩溃时清单偏旧，安全）
        remove_manifest_entries(dir_path, std::slice::from_ref(&rel_path.to_string()));

        // 仅当确实删除到数据时才更新元数据，避免未索引文件导致 file_count 虚减
        if deleted_chunks > 0 || bm25_deleted > 0 {
            let chunk_delta = -(deleted_chunks.max(bm25_deleted as u32) as i32);
            log::info!("[indexer] 更新元数据,删除 chunk 数: {}, BM25 删除 chunk 数: {}, chunk_delta: {}", deleted_chunks, bm25_deleted, chunk_delta);
            self.update_metadata_delta(dir_path, -1, chunk_delta, chunk_delta, &[]).await;
        } else {
            log::warn!("[indexer] 文件无索引数据，跳过元数据更新: {}", rel_path);
        }

        Ok(())
    }

    /// 关闭「代码文件索引」时，清理索引里**已有**的代码文档。
    ///
    /// 只针对库里已有记录的文件（不重新扫盘），文档类文件完全不受影响；
    /// 返回实际移除的文档数。逐个走 `remove_file`（其内部取写入门），
    /// 因此与 watcher 批量写、手动全量/增量天然串行。
    pub async fn remove_code_documents(&self, dir_path: &str) -> Result<u32, String> {
        let store = self.get_lance_store(dir_path).await;
        let names = match store.list_document_names().await {
            Ok(n) => n,
            Err(e) => {
                log::warn!("[indexer] 读取已索引文档列表失败，跳过代码文档清理: {}", e);
                return Ok(0);
            }
        };
        let mut code_docs: Vec<String> = names
            .into_iter()
            .filter(|rel| is_code_doc_name(rel))
            .collect();
        if code_docs.is_empty() {
            return Ok(0);
        }
        code_docs.sort();
        let mut removed = 0u32;
        for rel in code_docs {
            match self.remove_file(dir_path, &rel).await {
                Ok(()) => removed += 1,
                Err(e) => log::warn!("[indexer] 清理代码文档失败 {}: {}", rel, e),
            }
        }
        if removed > 0 {
            self.invalidate_cache().await;
            log::info!("[indexer] 代码文件索引已关闭，清理代码文档 {} 个", removed);
        }
        Ok(removed)
    }

    /// 收集源文件/目录下需要清理索引的相对路径列表（磁盘删除前调用，目录可遍历）
    ///
    /// 单文件返回自身；目录递归收集其下所有已索引文件（跳过 .mdgo 数据目录）。
    /// 路径比较与相对路径计算均做规范化处理（统一分隔符、去除 Windows verbatim 前缀、大小写不敏感）。
    pub async fn collect_remove_targets(
        &self,
        dir_path: &str,
        abs_path: &str,
    ) -> Result<Vec<String>, String> {
        if !path_is_within(dir_path, abs_path) {
            return Err(format!("路径不在知识库目录内: {}", abs_path));
        }
        let target = Path::new(abs_path);
        let mut rels: Vec<String> = Vec::new();
        if target.is_dir() {
            for entry in walkdir::WalkDir::new(target)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| !(e.file_type().is_dir() && (e.file_name() == ".mdgo" || e.file_name() == utils::TRASH_DIR_NAME)))
            {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        log::warn!("[indexer] 收集待清理文件时跳过无法访问的路径: {}", e);
                        continue;
                    }
                };
                if entry.file_type().is_file() {
                    if let Some(rel) = relative_to(dir_path, &entry.path().to_string_lossy()) {
                        rels.push(rel);
                    }
                }
            }
        } else if let Some(rel) = relative_to(dir_path, abs_path) {
            rels.push(rel);
        }
        Ok(rels)
    }

    // ─── 清除全部索引 ───

    pub async fn clear(&self, dir_path: &str) -> Result<(), String> {
        // 统一写入门：避免「清理索引」与在途的全量/增量/watcher 写入并发
        let _gate = self.indexing_lock.lock().await;
        self.clear_inner(dir_path).await
    }

    async fn clear_inner(&self, dir_path: &str) -> Result<(), String> {
        let data_dir = utils::get_data_dir(dir_path);

        // 仅清理文档相关数据（"vectors" 表），不碰 "chat_vectors" 表
        let store = self.get_lance_store(dir_path).await;
        if store.open_table().await.is_ok() {
            store.drop_table_only().await?;
        }

        // 元数据先删：若后续 BM25 清理失败而中止，状态应显示「未索引」而不是
        // 旧计数（旧计数 + 空表会误导用户以为索引还在）。
        let meta_path = Path::new(&data_dir).join("index_meta.json");
        let _ = std::fs::remove_file(&meta_path);

        // 使用缓存的 BM25 实例执行 clear（clear 内部会 invalidate reader 并等待 merge 收敛）
        //
        // **必须传播错误**：旧实现 `let _ = bm25.clear();` 吞掉失败，残留旧索引会被
        // 后续 add 叠加 → 同一文件重复入库（全量重建后检索结果重复）。
        if let Ok(bm25) = self.get_bm25_index(dir_path).await {
            bm25.clear().map_err(|e| {
                format!("清空 BM25 索引失败（全量重建已中止，避免新旧数据叠加）: {}", e)
            })?;
        }

        // 清掉文件清单：清单描述"库里有哪些文件 / 各自哈希与 chunk 数"，数据清空后
        // 必须一起清（否则下一次全量会拿"旧清单 + 新内容"做对账）。严格重建路径已在
        // prepare_generation_backup 里把它移走，这里的删除是幂等的。
        let _ = std::fs::remove_file(utils::get_manifest_path(dir_path));

        // **不清理 embedding 缓存（2026-12-11 决策）**：
        // 旧实现每次全量重建都 `EmbeddingCache::clear()`，把「内容寻址缓存」在重建
        // 场景下彻底废掉——用户第二次点「全量索引」（内容其实没变）仍会重推理整库，
        // 这是全量索引用时过长的最大单点原因。
        // 缓存键 = `model|dimension|embcfg|指纹|内容哈希`，换模型/换分块参数 → 键变化
        // → 自然 miss；同一内容复用同模型旧向量是安全的。磁盘回收/诊断由显式清理入口负责。

        self.invalidate_cache().await;

        log::info!("[indexer] 清除全部索引完成: {}", dir_path);
        Ok(())
    }

    /**
     * 查询知识库索引状态
     * 
     * @param dir_path 知识库目录路径
     * @returns 知识库索引状态
     */
    pub async fn status(&self, dir_path: &str) -> Result<KbStatus, String> {
        let data_dir = utils::get_data_dir(dir_path);
        let store = self.get_lance_store(dir_path).await;
        let table_exists = store.open_table().await.is_ok();
        let meta = load_metadata(&data_dir);

        let (status, vector_count) = if table_exists {
            if let Some(ref m) = meta {
                ("indexed".into(), m.vector_count)
            } else {
                ("unknown".into(), 0)
            }
        } else {
            ("unknown".into(), 0)
        };

        // P0-4：配置版本化——分块参数已变更但索引未重建 → stale=true（前端提示重建）。
        // 🟠 修复（M21）：旧索引（版本字段为空串）视为 stale——本批次把分块口径从
        // 字符升级为 token 且重写了分块算法，旧索引必须提示重建（与 types.rs 注释一致）。
        let cfg_version = self.config_store.read().chunk_params_version();
        let params_stale = meta
            .as_ref()
            .map(|m| {
                m.chunk_params_version.is_empty() || m.chunk_params_version != cfg_version
            })
            .unwrap_or(false);

        // Phase 0C：**按类型失效**（方案 §5.5）。分块参数级变化是全局的（stale=true）；
        // 单个转换器升级只影响对应 kind，不再把整库判为过期。
        // 快照缺失时（0C 之前建立的索引）回退到 LanceDB 实际列扫描。
        let mut stale_kinds = self.mismatched_kinds(dir_path);
        if stale_kinds.is_empty() && meta.is_some() {
            match store.kind_converter_pairs().await {
                Ok(pairs) if !pairs.is_empty() => {
                    let expected = Self::expected_kind_converters();
                    for (kind, have) in &pairs {
                        if let Some(want) = expected.get(kind) {
                            if want != have {
                                stale_kinds.push(kind.clone());
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => log::debug!("[indexer] 读取 kind/converter 失败（跳过按类型判定）: {}", e),
            }
        }
        stale_kinds.sort();
        stale_kinds.dedup();
        let stale = params_stale || !stale_kinds.is_empty();

        Ok(KbStatus {
            file_count: meta.as_ref().map(|m| m.file_count).unwrap_or(0),
            chunk_count: meta.as_ref().map(|m| m.chunk_count).unwrap_or(0),
            vector_count,
            indexed_at: meta.as_ref().map(|m| m.indexed_at).unwrap_or(0),
            status,
            stale,
            stale_kinds,
            // §5.3 / §7.2 F9：诊断从持久化的元数据读出 → 仪表盘**任何时候**都能回答
            // "哪个文件没进库 / 哪些页被跳过"，而不是只在索引当次的返回值里可见
            skipped_files: meta.as_ref().map(|m| m.skipped_files.clone()).unwrap_or_default(),
            partial_files: meta.as_ref().map(|m| m.partial_files.clone()).unwrap_or_default(),
            // 落库可见性：持久化 building（全量未完成）∪ 进程内实时 reindex 标记。
            // 修复：旧实现索引期间 meta 不存在 → 仪表盘显示"未索引/0 向量"，
            // 而向量其实已按批落库（用户感知为"内存飙升但没落库"）。
            building: meta.as_ref().map(|m| m.building).unwrap_or(false)
                || self
                    .reindex_in_progress
                    .load(std::sync::atomic::Ordering::Relaxed),
            // 收尾后台任务（Lance 整理 + IVF）：索引已可检索，UI 只提示"整理中"
            maintaining: MAINTENANCE_ACTIVE.load(Ordering::Relaxed),
            last_error: meta.as_ref().map(|m| m.last_error.clone()).unwrap_or_default(),
            last_error_at: meta.as_ref().map(|m| m.last_error_at).unwrap_or(0),
            last_attempt_at: meta.as_ref().map(|m| m.last_attempt_at).unwrap_or(0),
        })
    }

    /// 记录一次索引失败（供命令层在索引返回 Err 时调用）。
    ///
    /// 失败后清除 building 标记并持久化最近失败原因/时间，仪表盘可据此显示异常态；
    /// 下一次成功索引写入元数据时会清空该错误。
    pub fn record_index_failure(&self, dir_path: &str, error: &str) {
        let data_dir = utils::get_data_dir(dir_path);
        let mut meta = load_metadata(&data_dir).unwrap_or_default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let error = error.trim();
        let mut message: String = error.chars().take(500).collect();
        if error.chars().count() > 500 {
            message.push('…');
        }
        meta.building = false;
        meta.last_error = message;
        meta.last_error_at = now;
        meta.last_attempt_at = now;
        save_metadata(&data_dir, &meta);
    }

    /// 清除索引失败记录（用于只走增量更新、不会重建完整 IndexMeta 的成功命令路径）。
    pub fn clear_index_failure(&self, dir_path: &str) {
        let data_dir = utils::get_data_dir(dir_path);
        let Some(mut meta) = load_metadata(&data_dir) else {
            return;
        };
        if meta.last_error.is_empty() && meta.last_error_at == 0 {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        meta.last_error.clear();
        meta.last_error_at = 0;
        meta.last_attempt_at = now;
        save_metadata(&data_dir, &meta);
    }

    /// 混合检索管线的"召回 + 融合"阶段（P1-B 预检索优化器拆分）。
    ///
    /// 与 [`hybrid_search`] 的区别：仅执行 查询理解 → Filter 前置 → 多路召回 →
    /// RRF 融合 → 向量噪声过滤，**不含精排、多样性聚簇与上下文窗口**。
    /// 供预检索多查询路径使用：多查询候选合并为候选池后统一精排
    /// （[`rerank_pool`]），再经 [`finalize_hits`] 收尾。
    /// 无过滤器的召回（保留原签名：预检索多查询路径与既有调用方行为不变）。
    pub async fn hybrid_recall(
        &self,
        dir_path: &str,
        query_vector: &[f32],
        query: &str,
        top_k: u32,
) -> Result<Vec<SearchHit>, String> {
        self.hybrid_recall_filtered(dir_path, query_vector, query, top_k, &Default::default())
            .await
            .map(|(hits, _, _)| hits)
    }

    /// 带过滤器的召回（[`hybrid_recall`] 的完整形态）。
    ///
    /// `filters` 归一化后进入：LanceDB `only_if` 预过滤、BM25/符号路内存过滤，
    /// 以及 RRF 融合后的兜底过滤。返回 `(候选池, 实际生效的过滤条件)`，
    /// 后者供命令层回传前端解释「为什么这批结果被限定」。
    pub async fn hybrid_recall_filtered(
        &self,
        dir_path: &str,
        query_vector: &[f32],
        query: &str,
        top_k: u32,
        filters: &crate::core::search::filters::SearchFilters,
) -> Result<
        (
            Vec<SearchHit>,
            crate::core::search::filters::AppliedSearchFilters,
            crate::core::types::RetrievalTimings,
        ),
        String,
    > {

        let store = self.get_lance_store(dir_path).await;
        let config = self.config_store.read();
        let mut timings = crate::core::types::RetrievalTimings::default();

        // ── 0. 查询理解（SRP：RuleQueryPlanner 只负责把查询结构化为执行计划）──
        let planner_start = std::time::Instant::now();
        let mut plan = RuleQueryPlanner.plan(query);
        // 用户显式过滤器：先归一化，再与查询意图合成"实际生效"的约束。
        // `respect_intent=false` = 用户明确按类型筛选 → 放弃意图的扩展名收窄（
        // 否则"意图=代码 + 类型=文档"的并集为空，用户会看到假性"没有结果"）。
        let filters = filters.normalized();
        if !filters.respect_intent {
            plan.intent = RetrievalIntent::General;
            plan.allowed_exts = None;
            plan.symbols.clear();
        }
        let plan_exts: Option<Vec<String>> = plan
            .allowed_exts
            .map(|exts| exts.iter().map(|e| e.to_lowercase()).collect());
        let effective_exts: Option<Vec<String>> = match (plan_exts, filters.exts.is_empty()) {
            (Some(mut pe), false) => {
                pe.retain(|e| filters.exts.iter().any(|f| f == e));
                Some(pe)
            }
            (Some(pe), true) => Some(pe),
            (None, false) => Some(filters.exts.clone()),
            (None, true) => None,
        };
        let mut effective_tags: Vec<String> = plan.tags.clone();
        effective_tags.extend(filters.tags.iter().cloned());
        effective_tags.sort_by_key(|t| t.to_lowercase());
        effective_tags.dedup_by_key(|t| t.to_lowercase());
        let applied = crate::core::search::filters::AppliedSearchFilters {
            intent: intent_label(plan.intent).to_string(),
            exts: effective_exts.clone().unwrap_or_default(),
            tags: effective_tags.clone(),
            dir_prefix: filters.dir_prefix.clone(),
            intent_applied: plan.allowed_exts.is_some() && filters.respect_intent,
            filters_applied: !filters.is_empty(),
        };
        if matches!(&effective_exts, Some(v) if v.is_empty()) {
            // 意图白名单与用户类型筛选无交集：直接返回空（带着 meta 让前端解释原因）。
            log::info!(
                "[indexer] [混合检索] 类型筛选与查询意图无交集，返回空: query_chars={} intent={:?}",
                query.chars().count(),
                plan.intent
            );
            let mut t = crate::core::types::RetrievalTimings::default();
            t.planner_ms = planner_start.elapsed().as_millis() as u64;
            return Ok((Vec::new(), applied, t));
        }

        timings.planner_ms = planner_start.elapsed().as_millis() as u64;

        // ── 1. Filter 前置（P0 架构修复）──
        // 向量路在 LanceDB 查询层用 only_if SQL 预过滤；BM25 路（tantivy 无 SQL 级
        // 过滤）在 msm 严格检索之后做内存过滤（召回损失有界）。
        let mut filter_clauses: Vec<String> = Vec::new();
        if let Some(exts) = &effective_exts {
            if !exts.is_empty() {
                filter_clauses.push(ext_filter_sql_owned(exts));
            }
        }
        if let Some(dir) = &filters.dir_prefix {
            filter_clauses.push(dir_prefix_sql(dir));
        }
        let mut filter_sql: Option<String> = if filter_clauses.is_empty() {
            None
        } else {
            Some(filter_clauses.join(" AND "))
        };
        // A3/C1：显式标签过滤（`tag:rag` / `标签:redis`）下推到 LanceDB only_if。
        // 🟠 M10 修复：JSON 元素精确匹配（tags 列为 JSON 数组字符串，`%"tag"%` 锚定
        // 引号，`tag:web` 不再误命中 "webdev"）；LOWER 规避 DataFusion LIKE 大小写
        // 敏感（`tag:redis` 可命中 "Redis"）；转义 LIKE 通配符（% _ \）并声明
        // ESCAPE '\'；多标签按 AND 语义合并（M9 部分修复）。
        if !effective_tags.is_empty() {
            let tag_conds: Vec<String> = effective_tags.iter().map(|t| tag_like_condition(t)).collect();
            let tag_sql = tag_conds.join(" AND ");
            filter_sql = Some(match filter_sql {
                Some(prev) => format!("({}) AND ({})", prev, tag_sql),
                None => tag_sql,
            });
            log::info!("[indexer] [混合检索] 标签过滤下推: tags={:?}", effective_tags);
        }
        // B2：自适应候选池（按意图收窄；尊重用户收紧的配置；不小于 top_k）
        // recall_pool_scale（默认 1.0 = 原硬编码行为）统一缩放各意图基准，
        // 供基准扫描量化"召回池大小"对 Recall/延迟的影响。
        let adaptive_k = {
            let base: u32 = match plan.intent {
                RetrievalIntent::Code => 40,
                RetrievalIntent::Outline => 40,
                RetrievalIntent::Document => 80,
                RetrievalIntent::General => 60,
            };
            let scale = config.recall_pool_scale.clamp(0.1, 8.0);
            ((base as f32 * scale).round() as u32).min(config.candidate_k)
        };
        let vec_k = adaptive_k.max(top_k);
        let bm25_k = adaptive_k.max(top_k);

        // ── 2. Multi-Recall：向量 + BM25 并行（互不依赖，并行摊薄磁盘/CPU 延迟）──
        // A2：计时放在 future 内部（tokio::join 之后测 elapsed 会把两路合并，
        // dense/bm25 分段计时失真——基准实测 bm25_ms 恒为 0）
        let bm25_index = self.get_bm25_index(dir_path).await;
        let vec_future = async {
            let start = std::time::Instant::now();
            let r = match &filter_sql {
                Some(sql) => store.search_vectors_with_filter(query_vector, vec_k, sql).await,
                None => store.search_vectors(query_vector, vec_k).await,
            };
            (r, start.elapsed().as_millis() as u64)
        };
        let msm_ratio = config.bm25_msm_ratio;
        let bm25_future = async {
            let start = std::time::Instant::now();
            let idx = match bm25_index {
                Ok(idx) => idx,
                Err(e) => {
                    log::warn!("[indexer] [混合检索] 获取 BM25 索引失败, error: {}", e);
                    return (Vec::new(), start.elapsed().as_millis() as u64);
                }
            };
            let idx = Arc::clone(&idx);
            let q = query.to_string();
            let hits = match tokio::task::spawn_blocking(move || idx.search_with_plan(&q, bm25_k, msm_ratio)).await {
                Ok(Ok(hits)) => hits,
                Ok(Err(e)) => {
                    log::warn!("[indexer] [混合检索] BM25 检索失败，本次查询退化为纯向量, error: {}", e);
                    Vec::new()
                }
                Err(e) => {
                    log::warn!("[indexer] [混合检索] BM25 检索任务执行失败, error: {}", e);
                    Vec::new()
                }
            };
            (hits, start.elapsed().as_millis() as u64)
        };
        let ((vec_res, dense_ms), (bm25_res, bm25_ms)) = tokio::join!(vec_future, bm25_future);
        timings.dense_ms = dense_ms;
        timings.bm25_ms = bm25_ms;
        let vec_hits = match vec_res {
            Ok(hits) => hits,
            Err(e) => {
                log::warn!("[indexer] [混合检索] 向量检索失败，本次查询退化为纯 BM25, error: {}", e);
                Vec::new()
            }
        };
        let mut bm25_hits = bm25_res;

        // BM25 路内存过滤（Filter 前置的 BM25 侧实现）
        if let Some(exts) = &effective_exts {
            bm25_hits = filter_hits_by_exts(bm25_hits, exts);
        }
        if filters.dir_prefix.is_some() {
            bm25_hits = filter_hits_by_dir(bm25_hits, filters.dir_prefix.as_deref());
        }

        // 符号路召回（Code 意图）：符号名精确/前缀匹配，独立于向量/BM25。
        // 多符号并行召回（join_all），符号路命中在步骤 4 通过 symbol_name 佐证放行。
        let symbol_start = std::time::Instant::now();
        let mut symbol_hits: Vec<SearchHit> = Vec::new();
        if plan.intent == RetrievalIntent::Code && !plan.symbols.is_empty() {
            let tasks: Vec<_> = plan
                .symbols
                .iter()
                .take(3)
                .map(|symbol| {
                    let store = Arc::clone(&store);
                    let symbol = symbol.clone();
                    async move { store.search_symbols(&symbol, 5).await }
                })
                .collect();
            for res in futures::future::join_all(tasks).await {
                match res {
                    Ok(hits) => symbol_hits.extend(hits),
                    Err(e) => log::warn!("[indexer] [混合检索] 代码符号检索失败（忽略）: {}", e),
                }
            }
            // 符号路扩展名过滤（与 BM25 路一致：仅保留意图白名单内的文件类型）
            if let Some(exts) = &effective_exts {
                symbol_hits = filter_hits_by_exts(symbol_hits, exts);
            }
            if filters.dir_prefix.is_some() {
                symbol_hits = filter_hits_by_dir(symbol_hits, filters.dir_prefix.as_deref());
            }
        }
        timings.symbol_ms = symbol_start.elapsed().as_millis() as u64;
        log::info!(
            "[indexer] [混合检索] query_chars={} intent={:?} vec_hits={} bm25_hits={} symbol_hits={}",
            query.chars().count(),
            plan.intent,
            vec_hits.len(),
            bm25_hits.len(),
            symbol_hits.len()
        );

        // ── 3. RRF 融合（SRP：rank-based 加权融合；alpha 保留为每路权重偏置）──
        let rrf_start = std::time::Instant::now();
        let alpha = compute_alpha(query, config.fusion_alpha, plan.intent);
        let rrf_cfg = RrfConfig {
            k: config.rrf_k.max(1),
            weight_vec: alpha,
            weight_bm25: 1.0 - alpha,
            weight_symbol: 1.0,
        };
        let fused = rrf_fuse(vec_hits, bm25_hits, symbol_hits, &rrf_cfg);
        timings.rrf_ms = rrf_start.elapsed().as_millis() as u64;
        log::info!("[indexer] [混合检索] RRF 融合完成: alpha={:.2} candidates={}", alpha, fused.len());

        // 🟠 M9 修复：标签过滤对**全部三路**生效——向量路已由 only_if SQL 下推
        // （M10），但 BM25/符号路无法 SQL 下推，此处对融合结果统一内存过滤：
        // tags 字段为 JSON 数组字符串（frontmatter tags+aliases），按 AND 语义
        // （与向量路 only_if 一致）、大小写不敏感匹配。
        let mut fused = fused;
        if !effective_tags.is_empty() {
            let tag_filter_before = fused.len();
            fused.retain(|h| {
                let tags: Vec<String> = h
                    .tags
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                effective_tags
                    .iter()
                    .all(|t| tags.iter().any(|tag| tag.eq_ignore_ascii_case(t)))
            });
            if fused.len() != tag_filter_before {
                log::info!(
                    "[indexer] [混合检索] 融合后标签内存过滤: {} → {}（tags={:?}）",
                    tag_filter_before,
                    fused.len(),
                    effective_tags
                );
            }
        }

        // 目录前缀兜底过滤：符号路可能绕过 SQL 预过滤，这里统一收口（幂等）。
        if filters.dir_prefix.is_some() {
            fused = filter_hits_by_dir(fused, filters.dir_prefix.as_deref());
        }

        // ── 4. 双阈值（一）：纯向量噪声过滤 ──
        // 无 BM25/符号佐证（仅向量召回）且原始余弦低于绝对阈值 → 语义噪声，丢弃。
        // 符号路命中（symbol_name 非空）保留：代码符号精确匹配正是符号路的存在意义，
        // 若与向量/BM25 同 key 融合则 rrf 已叠加其贡献，纯符号命中必须放行。
        // 精排启用且模型就绪时：向量候选交由精排 sigmoid 阈值（rerank_min_score）裁决，
        // 此处不提前砍——避免余弦低但 cross-encoder 判定高度相关的候选被误杀（阈值协调）。
        let rerank_enabled = config.reranker_enabled;
        let rerank_active = rerank_enabled && crate::core::model_download::is_reranker_cached();
        let pre_filter_len = fused.len();
        let candidates: Vec<SearchHit> = fused
            .into_iter()
            .filter(|h| {
                h.score_bm25 > 0.0
                    || h.symbol_name.is_some()
                    || rerank_active
                    || h.score_vec >= config.vec_min_score
            })
            .collect();
        log::info!(
            "[indexer] [混合检索] 向量阈值过滤(vec_min_score={}, rerank_active={}): {} → {}",
            config.vec_min_score,
            rerank_active,
            pre_filter_len,
            candidates.len()
        );

        // A2：写入召回+融合阶段耗时（hybrid_search 调用后补全 rerank/finalize/total）
        // 耗时随返回值返回（不再写进程内共享槽：并发多查询会互相覆盖）
        Ok((candidates, applied, timings))
    }

    /// **检索入口门面**：所有调用方统一走这里（构造 [`SearchRequest`]，拿 [`SearchResult`]）。
    ///
    /// 当前映射：Hybrid → `hybrid_search_filtered`（过滤器缺省时传默认值）；Bm25 → `bm25_search_only_detailed`。
    /// 出口统一附带分段计时与 BM25 命中路径，调用方不再各自去读 `last_retrieval_timings`。
    pub async fn search(
        &self,
        req: crate::core::search::facade::SearchRequest<'_>,
    ) -> Result<crate::core::search::facade::SearchResult, String> {
        use crate::core::search::facade::{RetrievalMode, SearchResult};

        let (hits, bm25_path, applied_filters, timings) = match req.mode {
            RetrievalMode::Hybrid => {
                let qv = req.query_vector.ok_or_else(|| {
                    "Hybrid 检索需要 query_vector（查询向量由 embedding 入口生成）".to_string()
                })?;
                // 无过滤器时也要走同一入口：这样分段耗时随返回值一起拿到，
                // 不再依赖进程内共享槽（并发多查询会互相覆盖）。
                let default_filters;
                let filters = match req.filters {
                    Some(f) => f,
                    None => {
                        default_filters = crate::core::search::filters::SearchFilters::default();
                        &default_filters
                    }
                };
                let (hits, applied, timings) = self
                    .hybrid_search_filtered(req.dir_path, qv, req.query, req.top_k, filters)
                    .await?;
                // 调用方没传过滤器时保持 `applied_filters=None`（与旧语义一致）
                let applied_filters = req.filters.map(|_| applied);
                (hits, None, applied_filters, Some(timings))
            }
            RetrievalMode::Bm25 => {
                let (hits, path) = self
                    .bm25_search_only_detailed(req.dir_path, req.query, req.top_k)
                    .await?;
                (hits, Some(path), None, None)
            }
        };
        Ok(SearchResult {
            hits,
            applied_filters,
            timings,
            bm25_path,
        })
    }

    /// BM25 单路检索（评测/诊断专用）。
    ///
    /// # 测量边界（Phase 0 方案 §1.1）
    ///
    /// ```text
    /// Query → Query Analyzer → Tantivy Query Builder → Tantivy Search → Top K
    /// ```
    ///
    /// - **包含**：`search_with_plan` 的全部分词、msm、字段 boost、宽松 OR 兜底；
    ///   以及 BM25 自身的 `symbol_name` / `file_path` **字段**（它们是 BM25 字段，
    ///   不因名称带 "Symbol" 就算独立符号召回）
    /// - **不包含**：Dense 向量检索、LanceDB 独立 `search_symbols` 符号路、
    ///   RRF 融合、Reranker、`finalize_hits`、exts/dir/tags 过滤器
    ///   （后四者在 `hybrid_recall_filtered` 中后置施加）
    ///
    /// 与 `hybrid_recall_filtered` 的 BM25 分支**共用同一 `search_with_plan` 实现**，
    /// 因此单路基线与混合链路中的 BM25 行为可直接归因对比。
    ///
    /// msm 比例读当前 config，与混合路一致。
    ///
    /// 返回 `(hits, path)`：`path` 标明结果来自 `SingleTerm`（不经 msm）/
    /// `StrictMsm`（严格 msm 直接命中）/ `LooseFallback`（宽松 OR 兜底）。
    /// **strict 命中率 = StrictMsm / (StrictMsm + LooseFallback)**（分母排除 SingleTerm）
    /// 是动态 MSM 的核心观测指标——兜底修复后总 Recall 已饱和，无法再反映 msm 效果，
    /// 详见 `Bm25Index::search_with_plan_detailed` 文档。
    pub async fn bm25_search_only_detailed(
        &self,
        dir_path: &str,
        query: &str,
        top_k: u32,
    ) -> Result<(Vec<SearchHit>, QueryPath), String> {
        let msm_ratio = self.config_store.read().bm25_msm_ratio;
        let idx = self.get_bm25_index(dir_path).await?;
        let idx = Arc::clone(&idx);
        let q = query.to_string();
        // 与混合路一致：tantivy 检索是阻塞 CPU 工作，移出 async 线程
        tokio::task::spawn_blocking(move || idx.search_with_plan_detailed(&q, top_k, msm_ratio))
            .await
            .map_err(|e| format!("BM25 检索任务失败: {}", e))?
    }

    /// BM25 单路检索（评测/诊断专用），忽略结果来源标记。
    pub async fn bm25_search_only(
        &self,
        dir_path: &str,
        query: &str,
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        self.bm25_search_only_detailed(dir_path, query, top_k)
            .await
            .map(|(hits, _)| hits)
    }

    /// 带过滤器的混合检索：过滤器在召回阶段生效（分面下推），并回传生效条件。
    pub async fn hybrid_search_filtered(
        &self,
        dir_path: &str,
        query_vector: &[f32],
        query: &str,
        top_k: u32,
        filters: &crate::core::search::filters::SearchFilters,
) -> Result<
        (
            Vec<SearchHit>,
            crate::core::search::filters::AppliedSearchFilters,
            crate::core::types::RetrievalTimings,
        ),
        String,
    > {
        let search_all_start = std::time::Instant::now();
        let (candidates, applied, mut timings) = self
            .hybrid_recall_filtered(dir_path, query_vector, query, top_k, filters)
            .await?;

        // ── 5. 双阈值（二）：精排（可选；模型未就绪/推理失败自动降级 RRF 排序）──
        let rerank_start = std::time::Instant::now();
        let config = self.config_store.read();
        let rerank_enabled = config.reranker_enabled;
        let rerank_min_score = config.rerank_min_score;
        let rerank_active = rerank_enabled && crate::core::model_download::is_reranker_cached();
        let results: Vec<SearchHit> = if rerank_active {
            let reranker = LocalBgeReranker { blend: config.rerank_blend };
            let q = query.to_string();
            // B2b：精排候选截断——cross-encoder 是延迟大头（基准实测占全链路 90%+，
            // CPU 上每候选 ~150-300ms）。只对 RRF 序 Top-N 精排：Recall 由多路召回保证，
            // 精排只负责把真正相关的排到前面（相关文档在 RRF 前 30 的比例远超阈值）。
            let rerank_all = candidates;
            let rerank_cap = config.rerank_max_candidates.max(1) as usize;
            let rerank_count = rerank_all.len().min(rerank_cap);
            // 🟠 L23：只克隆 Top-N（旧实现 clone 整个候选池再 take，浪费）
            let cands: Vec<SearchHit> = rerank_all
                .iter()
                .take(rerank_cap)
                .cloned()
                .collect();
            match tokio::task::spawn_blocking(move || {
                reranker.rerank(&q, &cands, rerank_min_score)
            })
            .await
            {
                Ok(Ok(hits)) => {
                    // 🔴 修复：精排只重排 Top-N，**N 之外的候选必须按 RRF 顺序追加**。
                    // 旧实现只把 top-N 送回 finalize，top_k>N 时召回天花板被钉死在 N
                    // （技术子集实测：cap=10 时 Recall@10 0.831→0.764）。
                    // 🔴 修复（Review 2026-12-12）：精排只判 Top-N，**N 之后的尾候选必须补回向量噪声阈值**。
                    // 旧实现把 tail 原样追加，而 `hybrid_recall` 在 rerank_active 时已旁路 `vec_min_score`
                    // （"交给精滤 sigmoid 裁决"的假设只对 Top-N 成立）→ 低相似度纯向量噪声会从尾巴
                    // 直通 finalize，精排反而让结果变脏。这里对 tail 复用与"未精排"相同的阈值过滤。
                    // 🔴 Review 2026-12-12：精排只判 Top-N，尾候选未经 cross-encoder 判断。
                    // 实测三种策略（tech/general/robust 三集）：
                    //   不滤       0.939 / 0.733 / 0.795（均值 0.822，文档语料更优）
                    //   tail×0.6   0.889 / 0.817 / 0.756（均值 0.821，笔记语料更优）
                    //   tail×1.0   0.872 / 0.817 / 0.763（均值 0.817）
                    // → 均值等价，但精排的启用场景是"文档型知识库"，故保留**不滤**（覆盖率优先），
                    //   并记录该取舍（迁移方案 §5.6）。
                    let tail: Vec<SearchHit> = rerank_all.iter().skip(rerank_cap).cloned().collect();
                    if log::log_enabled!(log::Level::Debug) {
                        let detail: Vec<String> = hits
                            .iter()
                            .map(|h| format!("{}: {:.3}", h.doc_name, h.score))
                            .collect();
                        log::info!(
                            "[indexer] [混合检索] 精排完成: {} → {} 通过阈值({}), 追加尾候选 {}, 分数:\n{:?}",
                            rerank_count,
                            hits.len(),
                            rerank_min_score,
                            tail.len(),
                            detail
                        );
                    }
                    let mut merged = hits;
                    merged.extend(tail);
                    merged
                }
                Ok(Err(e)) => {
                    log::warn!("[indexer] [混合检索] 精排失败，回退 RRF 排序: {}", e);
                    // 🟠 M11 修复：精排激活时 hybrid_recall 已旁路 vec_min_score 阈值
                    // （交由精排 sigmoid 裁决）；精排失败回退时该过滤必须补上，
                    // 否则纯向量噪声（无 BM25/符号佐证、cosine < vec_min_score）直通
                    // finalize 与最终结果（行为与「未启用精排」不对称）。
                    apply_threshold_filter(rerank_all, config.vec_min_score)
                }
                Err(e) => {
                    log::warn!("[indexer] [混合检索] 精排任务执行失败，回退 RRF 排序: {}", e);
                    apply_threshold_filter(rerank_all, config.vec_min_score)
                }
            }
        } else {
            if rerank_enabled {
                // 模型未缓存：后台触发一次下载（失败自动重试），本次回退 RRF（检索永不阻断）
                trigger_reranker_download_background();
                log::info!("[indexer] [混合检索] reranker 模型未就绪，本次回退 RRF 排序");
            }
            candidates
        };
        let rerank_ms = rerank_start.elapsed().as_millis() as u64;

        // ── 6. 收尾（finalize_hits：聚簇 + 上下文扩展）──
        let finalize_start = std::time::Instant::now();
        let out = self.finalize_hits(dir_path, query, results, top_k).await?;

        // 补全分阶段耗时（rerank/finalize/total）——召回各段已由 hybrid_recall_filtered 填好
        timings.rerank_ms = rerank_ms;
        timings.finalize_ms = finalize_start.elapsed().as_millis() as u64;
        timings.total_ms = search_all_start.elapsed().as_millis() as u64;

        Ok((out, applied, timings))
    }
    /// 混合检索管线的"收尾"阶段（P1-B 拆分）：多样性聚簇 + 上下文窗口填充。
    ///
    /// 输入为精排后（或回退 RRF 序）的命中，执行 OPML 层级去重、文件聚簇
    /// （每文档 chunk 上限）、top_k 截断与相邻 chunk 上下文合并（sentence_window）。
    pub async fn finalize_hits(
        &self,
        dir_path: &str,
        query: &str,
        results: Vec<SearchHit>,
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        let store = self.get_lance_store(dir_path).await;
        let config = self.config_store.read();

        // ── 6. Diversity：OPML 层级去重 + 文件聚簇（每文档 chunk 上限）──
        let mut deduped = Self::dedup_opml_hierarchy(results);
        // D5：文件概览 chunk（symbol_kind="file"）轻微降权——与正文 chunk 同时命中时
        // 概览（符号清单/imports 摘要）不应排前面；单独命中时仍保留（按文件名/用途搜索的价值）
        for h in deduped.iter_mut() {
            if h.symbol_kind.as_deref() == Some("file") {
                h.score *= 0.85;
            }
        }
        log::info!("[indexer] [混合检索] OPML 层级去重: candidates={}", deduped.len());

        let max_per_doc = config.max_chunks_per_doc.max(1) as usize;
        let mut per_doc: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let clustered: Vec<SearchHit> = deduped
            .into_iter()
            .filter(|h| {
                let count = per_doc.entry(h.doc_name.clone()).or_insert(0);
                if *count >= max_per_doc {
                    false
                } else {
                    *count += 1;
                    true
                }
            })
            .collect();
        log::info!("[indexer] [混合检索] 文件聚簇(max_chunks_per_doc={}) → {}", max_per_doc, clustered.len());

        // B4：轻量 MMR——同节（同 doc + 同 path_json）重复 chunk 的多样性惩罚。
        // 文件聚簇解决"同文档太多"，本节惩罚解决"同章节相邻 chunk 刷屏"：
        // 同节第二个及之后的命中降权（λ≈0.2 近似），由 take(top_k) 自然淘汰重复信息。
        // 注意：path_json 为 None 的文档（代码/纯文本，无标题层级）不做同节惩罚——
        // 它们同 doc 的多个 chunk 是正常的多函数/多段内容，不应互相降权。
        let mut section_seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut mmr_scored: Vec<SearchHit> = Vec::with_capacity(clustered.len());
        for mut h in clustered {
            if let Some(pj) = h.path_json.clone() {
                let key = (h.doc_name.clone(), pj);
                if section_seen.contains(&key) {
                    h.score *= 0.8;
                } else {
                    section_seen.insert(key);
                }
            }
            mmr_scored.push(h);
        }
        mmr_scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut result: Vec<SearchHit> = mmr_scored.into_iter().take(top_k as usize).collect();

        // ── 7. Context（Post-Retrieval Context Window）：相邻 chunk 语义合并 ──
        // 为每个 top_k 结果的相邻 chunks 做上下文合并，填充 sentence_window。
        // 适用于 Markdown（按文档顺序）、OPML/FreeMind（DFS 顺序）所有文档类型。
        //
        // 性能：按 doc_name 分组，同文档的多个命中 chunk 合并为**一次**区间查询
        // （区间并集），全部文档查询用 join_all **并行**执行——把"N 次串行全表扫描"
        // 降为"唯一文档数 次并行单文档查询"，且单文档查询已由 fetch_chunks_between
        // 的 only_if(doc_name=...) 预过滤缩小扫描范围。
        if !result.is_empty() {
            let ctx_window = Self::compute_context_window(query);
            let mut groups: std::collections::HashMap<String, Vec<(usize, u32)>> =
                std::collections::HashMap::new();
            for (i, hit) in result.iter().enumerate() {
                groups
                    .entry(hit.doc_name.clone())
                    .or_default()
                    .push((i, hit.chunk_index));
            }
            let tasks: Vec<_> = groups
                .into_iter()
                .map(|(doc, entries)| {
                    let store = Arc::clone(&store);
                    let start = entries
                        .iter()
                        .map(|(_, ci)| ci.saturating_sub(ctx_window))
                        .min()
                        .unwrap_or(0);
                    let end = entries
                        .iter()
                        .map(|(_, ci)| ci.saturating_add(ctx_window))
                        .max()
                        .unwrap_or(0);
                    async move {
                        let chunks = store.fetch_chunks_between(&doc, start, end).await;
                        (doc, entries, chunks)
                    }
                })
                .collect();
            for (doc, entries, chunks_res) in futures::future::join_all(tasks).await {
                let chunks = match chunks_res {
                    Ok(c) => c,
                    Err(e) => {
                        log::warn!("[indexer] [混合检索] 上下文扩展查询失败({}): {}", doc, e);
                        continue;
                    }
                };
                for (result_idx, center) in entries {
                    // 提取该命中 chunk 的 ±window 子窗口（区间并集查询结果的子集）
                    let sub: Vec<(u32, String, Option<String>)> = chunks
                        .iter()
                        .filter(|(idx, _, _)| {
                            *idx >= center.saturating_sub(ctx_window) && *idx <= center.saturating_add(ctx_window)
                        })
                        .cloned()
                        .collect();
                    if sub.len() <= 1 {
                        continue; // 无扩展内容则保持原样
                    }
                    let hit = &mut result[result_idx];
                    let mut merged = String::new();
                    // 🟠 L22：累计字符计数（旧实现每轮 `merged.chars().count()` 全量
                    // 重扫，大节文本下 O(n²)）
                    let mut merged_chars = 0usize;
                    let mut has_parent = false;
                    for (idx, text, path_json) in &sub {
                        // OPML/FreeMind: 检测 path_json 是否为父节点（当前 chunk 路径的前缀）
                        if *idx != hit.chunk_index
                            && !has_parent
                            && path_json.is_some()
                            && hit.path_json.is_some()
                        {
                            if is_path_prefix(
                                path_json.as_deref().unwrap(),
                                hit.path_json.as_deref().unwrap(),
                            ) {
                                has_parent = true;
                            }
                        }
                        if merged.is_empty() {
                            merged.push_str(text);
                            merged_chars = text.chars().count();
                        } else {
                            merged.push('\n');
                            merged.push_str(text);
                            merged_chars += 1 + text.chars().count();
                        }
                        // B3：限制最大扩展字符数（整节召回会拉入多 chunk；
                        // 上限防 LLM 上下文被扩展文本撑爆，超出即截断）
                        if merged_chars >= MAX_WINDOW_CHARS {
                            break;
                        }
                    }
                    // 仅当有实质扩展内容时才设置 sentence_window
                    if merged.len() > hit.text.len() + 10 {
                        hit.sentence_window = Some(merged);
                    }
                }
            }
            log::info!("[indexer] [混合检索] 注入上下文扩展: candidates={}， ctx_window={}", result.len(), ctx_window);
        }

        Ok(result)
    }

    /// 候选池统一精排（P1-B 预检索优化器）：多查询召回合并后的候选，按**来源查询**
    /// 分别精排取 max。
    ///
    /// cross-encoder 精排必须携带查询（`Reranker::rerank(query, candidates, min_score)`），
    /// 不存在"对候选池单次精排"的调用形态；本方法等价实现：
    /// - **池级去重**：多查询可能命中同一 (doc, chunk)，先按 doc+chunk 去重
    ///   （保留最高分 + 合并来源查询），跨查询重复 chunk 只参与其来源查询组的推理
    /// - 每个候选按其命中的来源查询分组，分别精排取 sigmoid 分最大值（证据叠加）
    /// - 统一按 `min_score`（sigmoid 域）阈值过滤，跨来源分数可比
    ///
    /// 精排不可用/失败时返回去重后的候选池（保持 RRF 序，`score_rerank=None`，
    /// 聚合按 RRF 域阈值）。无来源标注（`query_sources` 为空）的候选原样保留。
    /// `source_queries`：来源查询文本（Original / Expanded(n) → 查询文本）。
    pub async fn rerank_pool(
        &self,
        pool: Vec<SearchHit>,
        source_queries: &std::collections::HashMap<crate::core::db::lance::QuerySource, String>,
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String> {
        if pool.is_empty() {
            return Ok(pool);
        }

        // ── 0. 池级去重（保留最高分 + 合并来源查询）──
        let mut seen: std::collections::HashMap<(String, u32), SearchHit> =
            std::collections::HashMap::new();
        for h in pool {
            let key = (h.doc_name.clone(), h.chunk_index);
            match seen.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    let cur = e.get_mut();
                    if h.score > cur.score {
                        let mut merged = cur.query_sources.clone();
                        for s in &h.query_sources {
                            if !merged.contains(s) {
                                merged.push(*s);
                            }
                        }
                        let mut better = h;
                        better.query_sources = merged;
                        *cur = better;
                    } else {
                        for s in &h.query_sources {
                            if !cur.query_sources.contains(s) {
                                cur.query_sources.push(*s);
                            }
                        }
                    }
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(h);
                }
            }
        }
        let pool: Vec<SearchHit> = seen.into_values().collect();

        let config = self.config_store.read();
        let rerank_active =
            config.reranker_enabled && crate::core::model_download::is_reranker_cached();
        if !rerank_active {
            // 降级：保持 RRF 序（无 score_rerank，聚合按 RRF 域阈值裁决）
            return Ok(pool);
        }

        // 🟠 M16：候选池精排上限——cross-encoder 本地推理是延迟大头（CPU 每候选
        // ~150-300ms），多查询路径（原始+扩展 ≤5 路 × 每路 40-80 条）全量精排可达
        // 分钟级延迟；只对 RRF 序 Top-N **打标候选**精排（Recall 由多路召回保证，
        // 精排只负责排序；上限取 100，高于单查询路径的 50 以覆盖多查询合并）。
        const RERANK_POOL_MAX_CANDIDATES: usize = 100;
        // 无来源标注的候选原样保留（不参与精排，防丢失）——🟠 M17：保持 RRF 域
        // 排序，**不与 sigmoid 域分数混排**（两域物理意义不同，跨域比较无意义）。
        let mut out_untagged: Vec<SearchHit> = pool
            .iter()
            .filter(|h| h.query_sources.is_empty())
            .cloned()
            .collect();
        out_untagged.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut tagged_pool: Vec<SearchHit> = pool
            .iter()
            .filter(|h| !h.query_sources.is_empty())
            .cloned()
            .collect();
        tagged_pool.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        tagged_pool.truncate(RERANK_POOL_MAX_CANDIDATES);

        // 每个候选**只精排一次**：按其来源查询里"优先级最高"的那条分组
        // （Original 优先，其次 Expanded(n) 升序）。
        //
        // 旧实现按来源逐路精排：同一个 chunk 被 3 条查询命中就被送进模型 3 次，
        // 多查询路径下 pairs 可达 pool 的 2~3 倍（实测 100 候选 → 150~200 对）。
        // 现在 pairs ≤ pool，且不再需要"按来源取 max 分"的合并逻辑。
        let mut by_query: std::collections::BTreeMap<String, Vec<SearchHit>> =
            std::collections::BTreeMap::new();
        for h in &tagged_pool {
            let qtext = h
                .query_sources
                .iter()
                .filter_map(|s| {
                    source_queries.get(s).map(|q| {
                        let prio = match s {
                            crate::core::db::lance::QuerySource::Original => 0u16,
                            crate::core::db::lance::QuerySource::Expanded(n) => 1 + *n as u16,
                        };
                        (prio, q)
                    })
                })
                .min_by_key(|(p, _)| *p)
                .map(|(_, q)| q.clone());
            if let Some(q) = qtext {
                by_query.entry(q).or_default().push(h.clone());
            }
        }

        let mut best: std::collections::HashMap<(String, u32), (f32, SearchHit)> =
            std::collections::HashMap::new();
        let mut total_pairs = 0usize;
        for (qtext, tagged) in by_query {
            total_pairs += tagged.len();
            let reranker = LocalBgeReranker { blend: config.rerank_blend };
            match tokio::task::spawn_blocking(move || reranker.rerank(&qtext, &tagged, 0.0)).await {
                Ok(Ok(hits)) => {
                    for h in hits {
                        let key = (h.doc_name.clone(), h.chunk_index);
                        best.insert(key, (h.score, h));
                    }
                }
                Ok(Err(e)) => {
                    log::warn!("[indexer] [混合检索] 候选池精排失败，回退 RRF 排序: {}", e);
                    return Ok(pool);
                }
                Err(e) => {
                    log::warn!("[indexer] [混合检索] 候选池精排任务执行失败，回退 RRF 排序: {}", e);
                    return Ok(pool);
                }
            }
        }

        // 🟠 M17：sigmoid 域（精排通过阈值）单独排序，RRF 域（未标注）在前保持原序，
        // 两域不再混排；下游 aggregate_hits 按分数域契约各自裁决。
        let mut reranked: Vec<SearchHit> = best
            .into_values()
            .filter(|(s, _)| *s >= min_score)
            .map(|(_, h)| h)
            .collect();
        reranked.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        reranked.extend(out_untagged);

        log::info!(
            "[indexer] [混合检索] 候选池精排: pool={} pairs={} 通过阈值({})={}",
            tagged_pool.len(),
            total_pairs,
            min_score,
            reranked.len()
        );
        Ok(reranked)
    }

    /// OPML 层级去重：同一大纲文档中具有路径前缀关系的 chunk 保留最深节点。
    ///
    /// 使用掩码方式：若 A 的路径是 B 路径的严格前缀，则 A 为冗余父节点（注意
    /// 子节点分数可能高于父节点，此时父节点作为前缀同样应被移除）。
    /// 仅对大纲类文档（OPML/FreeMind）执行：Markdown 语义分块父子节内容互斥，
    /// 去重会误删合法父节 chunk，因此必须按文件类型守卫。
    fn dedup_opml_hierarchy(hits: Vec<SearchHit>) -> Vec<SearchHit> {
        if hits.len() <= 1 {
            return hits;
        }
        let mut groups: std::collections::HashMap<String, Vec<SearchHit>> = std::collections::HashMap::new();
        for hit in hits {
            groups.entry(hit.doc_name.clone()).or_default().push(hit);
        }
        let mut deduped: Vec<SearchHit> = Vec::new();
        for (doc_name, hits) in groups {
            let n = hits.len();
            if n <= 1 || !is_outline_doc(&doc_name) {
                deduped.extend(hits);
                continue;
            }
            // 预解析 path_json：O(n) 一次反序列化，消除 O(n²) 对比较中的重复 JSON 解析
            let paths: Vec<Option<Vec<String>>> = hits
                .iter()
                .map(|h| {
                    h.path_json
                        .as_deref()
                        .and_then(|p| serde_json::from_str(p).ok())
                })
                .collect();
            let mut keep_mask = vec![true; n];
            for i in 0..n {
                if !keep_mask[i] {
                    continue;
                }
                let hp = match &paths[i] {
                    Some(p) => p,
                    None => continue, // 无路径信息的不参与去重
                };
                for j in 0..n {
                    if i == j || !keep_mask[j] {
                        continue;
                    }
                    let op = match &paths[j] {
                        Some(p) => p,
                        None => continue,
                    };
                    // 如果 i 的路径是 j 路径的严格前缀（预解析后切片比较，无重复 JSON 解析）
                    // → i 是父节点，冗余
                    if is_path_prefix_vec(hp, op) {
                        keep_mask[i] = false;
                        break;
                    }
                }
            }
            for (i, hit) in hits.into_iter().enumerate() {
                if keep_mask[i] {
                    deduped.push(hit);
                }
            }
        }
        // 去重后重新按 score 排序
        deduped.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        deduped
    }


    /// 按代码符号名检索（精确/前缀匹配 `symbol_name`），用于 Agent 的 `code_lookup` 工具
    /// 与代码查询的符号命中注入。见 [`crate::core::db::lance::LanceStore::search_symbols`]。
    pub async fn search_symbols(
        &self,
        dir_path: &str,
        symbol: &str,
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        let store = self.get_lance_store(dir_path).await;
        store.search_symbols(symbol, top_k).await
    }

    /// 根据查询长度动态计算上下文扩展窗口大小。
    ///
    /// - 短查询（≤3 词）：需要较大上下文定位 → 窗口 3（±3 chunks）
    /// - 中查询（4-10 词）：窗口 2
    /// - 长查询（>10 词）：查询已经够具体 → 窗口 1
    fn compute_context_window(query: &str) -> u32 {
        let word_count = query.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '"')
            .filter(|t| !t.is_empty())
            .count();
        if word_count <= 3 {
            3
        } else if word_count <= 10 {
            2
        } else {
            1
        }
    }

    /// ─── Phase 0C：只重建指定 `source_kind`（"只重建受影响类型"）───
    ///
    /// 场景：升级单个转换器（如 pdf-inspector 1.19 → 1.20）后，只有该类型的 chunk
    /// 语义过期。本方法重跑这些文件并**原地替换**（`replace_document_chunks` 先删后写），
    /// 其它类型完全不动——相比全量重建省掉"读+分块+写"以外的全部工作，
    /// 且转换缓存（Phase 3）与 embedding 缓存照常命中。
    ///
    /// 与 `index_unindexed` 的关键区别：**不跳过已索引文件**（目的就是重写它们）。
    pub async fn reindex_kinds(
        &self,
        dir_path: &str,
        kinds: &[String],
        progress: impl Fn(u8, &str) + Send + Sync,
    ) -> Result<KbIndexResult, String> {
        if kinds.is_empty() {
            return Err("kinds 不能为空（只重建受影响类型时至少要给出一个类型）".into());
        }
        let _guard = self.indexing_lock.lock().await;
        let _reindex_guard = ReindexGuard(&self.reindex_in_progress);
        self.reindex_in_progress
            .store(true, std::sync::atomic::Ordering::Release);
        // 与全量/增量同口径的全局守卫：分块参数版本不一致时必须先全量重建。
        // 否则会在旧分块口径的库里**混入**新粒度的 chunk（新旧参数混库），
        // 也对旧 schema 表直接写新列 batch（旧表五列不存在，写入中途才失败）。
        if self.params_version_mismatch(dir_path) {
            return Err(
                "分块参数已变更：请先执行一次「全量重建」，再使用按类型重建".to_string(),
            );
        }
        pipeline::reset_budget_stats();
        pipeline::reset_skip_stats();
    pipeline::reset_partial_stats();

        let config = self.config_store.read();
        let base_dir = Path::new(dir_path);
        if !base_dir.exists() {
            return Err(format!("目录不存在: {}", dir_path));
        }
        let ignore = IgnoreMatcher::new(&config.dir_blacklist, &config.file_blacklist);
        let files = scan_directory(base_dir, &ignore)?.0;

        // 目标文件：注册表 kind ∈ kinds
        let mut targets: Vec<(String, std::path::PathBuf)> = Vec::new();
        for p in files.iter() {
            let rel = p
                .strip_prefix(base_dir)
                .unwrap_or(p)
                .to_string_lossy()
                .to_string()
                .replace('\\', "/");
            if let Some(k) = filekind::lookup(&rel) {
                // 代码文件索引关闭时，不重建代码文件（避免重建又把代码写回库）
                if !config.allows_file(&rel) {
                    continue;
                }
                if kinds.iter().any(|want| want == k.caps.source_kind) {
                    targets.push((rel, p.clone()));
                }
            }
        }
        progress(
            5,
            &format!("待重建 {} 个文件（类型 {:?}）", targets.len(), kinds),
        );
        if targets.is_empty() {
            return Ok(KbIndexResult {
                file_count: 0,
                chunk_count: 0,
                vector_count: 0,
                indexed_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
                truncated_chunks: 0,
                resplit_chunks: 0,
                // 没有目标文件 → 本次没有任何文件被处理，诊断清单不动（由增量路径维护）
                skipped_files: vec![],
                partial_files: vec![],
                timings: IndexTimings::default(),
            reused_files: 0,
            rebuilt_files: 0,
            removed_files: 0,
            });
        }

        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await?;
        let html_matcher = html_render_matcher(dir_path);

        let mut file_delta = 0i32;
        let mut chunk_delta = 0i32;
        let mut file_count = 0u32;
        let mut total_chunks = 0u32;
        let mut total_vectors = 0u32;
        let mut manifest_updates: Vec<(String, FileEntry)> = Vec::new();

        let total = targets.len();
        for (i, (rel, abs)) in targets.iter().enumerate() {
            // 哈希在装载之前算（hash-before-load，理由见 entry_from_pre）
            let pre_hash = utils::hash_file_sha256(abs).ok();
            let src = match load_with_cache(dir_path, abs, rel) {
                Ok(s) => s,
                Err(reason) => {
                    pipeline::record_skip(rel, &reason);
                    log::warn!("[indexer] [按类型重建] 跳过 {}: {}", rel, reason.message());
                    continue;
                }
            };
            let doc_chunks =
                pipeline::chunk_document(&src, config.chunk_size, config.chunk_overlap, html_matcher.as_ref());
            if doc_chunks.is_empty() {
                continue;
            }
            let vectors =
                pipeline::embed_chunks(&doc_chunks, None, &utils::get_cache_dir(dir_path)).await?;
            let old_chunks = self
                .replace_document_chunks(&store, Some(&bm25), rel, &doc_chunks, &vectors)
                .await?;

            chunk_delta += doc_chunks.len() as i32 - old_chunks as i32;
            if old_chunks == 0 {
                file_delta += 1;
            }
            file_count += 1;
            total_chunks += doc_chunks.len() as u32;
            total_vectors += vectors.len() as u32;
            let entry = entry_from_pre(rel, pre_hash.as_ref(), doc_chunks.len() as u32, false);
            manifest_updates.push((rel.clone(), entry));

            let pct = 5 + ((i + 1) * 90 / total.max(1)) as u8;
            progress(
                pct.min(95),
                &format!("按类型重建 {}/{}（{}）", i + 1, total, rel),
            );
        }

        if let Err(e) = store.ensure_vector_index().await {
            log::warn!("[indexer] [按类型重建] 创建向量索引失败（检索退化全表扫描）: {}", e);
        }
        // 文件清单：按类型重建会改写这些文件的 chunk，条目必须同步刷新
        upsert_manifest_entries(dir_path, &manifest_updates);
        // touched = kinds：这些类型的转换器快照刷新为当前值
        // §5.3：按类型重建处理过 `targets` 全部路径 → 用其合并诊断清单
        let processed: Vec<String> = targets.iter().map(|(rel, _)| rel.clone()).collect();
        let (_, skip_details) = pipeline::skip_stats();
        let (_, partial_details) = pipeline::partial_stats();
        self.update_metadata_delta_with_diag(
            dir_path,
            file_delta,
            chunk_delta,
            chunk_delta,
            kinds,
            &processed,
            &skip_details,
            &partial_details,
        )
        .await;
        self.invalidate_cache().await;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let (truncated_chunks, resplit_chunks) = pipeline::budget_stats();
        let (skip_total, skip_details) = pipeline::skip_stats();
        let (partial_total, partial_details) = pipeline::partial_stats();
        progress(100, "按类型重建完成");
        log::info!(
            "[indexer] [按类型重建] kinds={:?} 文件={} chunk={} 未入库文件={} 部分入库={}",
            kinds,
            file_count,
            total_chunks,
            skip_total,
            partial_total
        );
        Ok(KbIndexResult {
            file_count,
            chunk_count: total_chunks,
            vector_count: total_vectors,
            indexed_at: now,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files: skip_details,
            partial_files: partial_details,
            timings: IndexTimings::default(),
            reused_files: 0,
            rebuilt_files: 0,
            removed_files: 0,
        })
    }

    // ─── 元数据增量更新 ───
    /// 增量更新元数据（file_delta: 新增文件数, chunk_delta: 新增块数, vector_delta 正=新增 负=删除）
    /// 总是更新 indexed_at 到当前时间，确保增量操作后状态查询返回最新时间戳
    ///
    /// **Phase 0C**：`touched_kinds` 为本批实际写入的 `source_kind` 集合，
    /// 用于把 `kind_converters` 快照刷新为"当前转换器"——否则新写入的 PDF 仍会被
    /// 记为旧转换器，导致 `stale_kinds` 永远报过期。传空切片表示"不改快照"
    /// （纯删除路径）。
    ///
    /// **Plan B v2 §5.3**：`processed_paths` + 两次统计快照用于**按路径合并**诊断清单。
    /// 语义：本次处理过的每个文件，先从两个清单里移除，再按本次结果重新加回
    /// （跳过的进 `skipped_files`、部分索引的进 `partial_files`、正常的都不进）。
    /// 未在本次处理范围内的文件**保留原记录**——否则一次增量索引就会把全量索引
    /// 得到的诊断信息整片清掉（用户会以为问题"自愈"了）。
    async fn update_metadata_delta(
        &self,
        dir_path: &str,
        file_delta: i32,
        chunk_delta: i32,
        vector_delta: i32,
        touched_kinds: &[String],
    ) {
        self.update_metadata_delta_with_diag(
            dir_path,
            file_delta,
            chunk_delta,
            vector_delta,
            touched_kinds,
            &[],
            &[],
            &[],
        )
        .await
    }

    /// 带诊断合并的元数据增量更新（见 [`Self::update_metadata_delta`] 的字段说明）
    #[allow(clippy::too_many_arguments)]
    async fn update_metadata_delta_with_diag(
        &self,
        dir_path: &str,
        file_delta: i32,
        chunk_delta: i32,
        vector_delta: i32,
        touched_kinds: &[String],
        processed_paths: &[String],
        run_skipped: &[crate::core::pipeline::SkippedFile],
        run_partial: &[crate::core::pipeline::PartialFile],
    ) {
        let data_dir = utils::get_data_dir(dir_path);
        let meta = load_metadata(&data_dir).unwrap_or_default();
        let last_error = meta.last_error.clone();
        let last_error_at = meta.last_error_at;

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // Phase 0C：刷新被写入类型的转换器快照
        let mut kind_converters = meta.kind_converters;
        if !touched_kinds.is_empty() {
            let expected = Self::expected_kind_converters();
            for kind in touched_kinds {
                if let Some(label) = expected.get(kind) {
                    kind_converters.insert(kind.clone(), label.clone());
                }
            }
        }

        // §5.3：按路径合并诊断（本次处理过的先移除，再按本次结果加回）
        let (skipped_files, partial_files) = merge_diagnostics(
            meta.skipped_files,
            meta.partial_files,
            processed_paths,
            run_skipped,
            run_partial,
        );

        // 类型分布：**从文件清单重算**。
        //
        // 旧实现直接沿用 `meta.type_distribution`，增量新增/删除/改类型后仪表盘类型图
        // 永远停在"上一次全量"的状态（Review 2026-12-12 I-2）。
        // 清单在调用本函数前已由 `upsert_manifest_entries` / `remove_manifest_entries`
        // 落盘，因此这里重算与库内真实内容一致；清单缺失时退回旧值（不阻塞写入）。
        let type_distribution = refresh_type_distribution(dir_path, meta.type_distribution);

        let new_meta = IndexMeta {
            file_count: (meta.file_count as i32 + file_delta).max(0) as u32,
            chunk_count: (meta.chunk_count as i32 + chunk_delta).max(0) as u32,
            vector_count: (meta.vector_count as i32 + vector_delta).max(0) as u32,
            indexed_at: now,
            type_distribution,
            // 增量路径保留既有版本：若分块参数已变更，status() 仍会标 stale
            chunk_params_version: meta.chunk_params_version,
            model_fingerprint: meta.model_fingerprint,
            inference_window: meta.inference_window,
            generation: meta.generation,
            previous_generation: meta.previous_generation,
            // 增量路径保留全量未完成标记：全量被中断后，增量补写不等于"全量完成"，
            // 仪表盘应继续提示"上次全量未完成"，直到下一次成功全量把它清掉。
            building: meta.building,
            kind_converters,
            // §5.3：按路径合并后的诊断清单
            skipped_files,
            partial_files,
            last_error,
            last_error_at,
            last_attempt_at: now,
        };
        save_metadata(&data_dir, &new_meta);
    }

    /// ─── 先删后写统一入口（LanceDB + BM25）───
    ///
    /// 删除 `rel_path` 的旧 chunk 并写入新数据，返回旧 chunk 数（供元数据差值计算）。
    ///
    /// 分层（便于批量路径复用）：
    /// - [`Self::sync_lance_chunks`]：只写 LanceDB（按 chunk id 差集增量写）
    /// - [`Self::replace_document_chunks`]：LanceDB + 单文档 BM25 整篇替换
    /// - 批量路径（`index_files_batch`）用 Lance 写入 + [`Bm25Index::replace_documents_batch`]
    ///   把一批文件合成 **1 次** BM25 commit。
    async fn replace_document_chunks(
        &self,
        store: &LanceStore,
        bm25: Option<&Bm25Index>,
        rel_path: &str,
        doc_chunks: &[DocumentChunk],
        vectors: &[Vec<f32>],
    ) -> Result<usize, String> {
        let old = self.sync_lance_chunks(store, rel_path, doc_chunks, vectors).await?;
        // changed == false 表示 chunk 完全没变：BM25 不需要重写（省一次 commit）
        if old.1 {
            if let Some(bm25) = bm25 {
                // 整篇替换（delete + add + 一次 commit），幂等且无「删完未加」空窗
                if let Err(e) = bm25.replace_documents(rel_path, doc_chunks) {
                    log::error!("[indexer] 写入 BM25 失败 ({}): {}", rel_path, e);
                    // 回滚 Lance：让该文件回到「未索引」，下次增量重建，
                    // 避免「Lance 有新内容、BM25 还是旧内容」的永久不一致
                    if let Err(e2) = store.delete_document(rel_path).await {
                        log::warn!("[indexer] 回滚 LanceDB 失败 ({}): {}", rel_path, e2);
                    }
                    return Err(e);
                }
            }
        }
        Ok(old.0)
    }

    /// 只同步 LanceDB（按 chunk id 差集增量写），返回 `(旧 chunk 数, 是否发生变化)`。
    ///
    /// 失败处理：`list_chunk_ids` 读失败时**不能**当成"该文档没有块"——那样会把
    /// 全部块重新 add 一遍，旧行仍在 → 同一文档出现重复 chunk（检索结果重复、
    /// 分数失真）。此时回退到"整篇删除 + 重写"的自愈路径。
    async fn sync_lance_chunks(
        &self,
        store: &LanceStore,
        rel_path: &str,
        doc_chunks: &[DocumentChunk],
        vectors: &[Vec<f32>],
    ) -> Result<(usize, bool), String> {
        let existing = match store.list_chunk_ids(rel_path).await {
            Ok(ids) => ids,
            Err(e) => {
                log::warn!(
                    "[indexer] 读取旧 chunk id 失败，回退整篇重写 ({}): {}",
                    rel_path,
                    e
                );
                return self.rewrite_lance_chunks(store, rel_path, doc_chunks, vectors).await;
            }
        };
        let new_ids: std::collections::HashSet<&String> =
            doc_chunks.iter().map(|c| &c.id).collect();
        let to_delete: Vec<String> = existing
            .iter()
            .filter(|id| !new_ids.contains(id))
            .cloned()
            .collect();
        let mut to_add: Vec<&DocumentChunk> = Vec::new();
        let mut to_add_vecs: Vec<Vec<f32>> = Vec::new();
        for (chunk, vec) in doc_chunks.iter().zip(vectors.iter()) {
            if !existing.contains(&chunk.id) {
                to_add.push(chunk);
                to_add_vecs.push(vec.clone());
            }
        }
        // 防御：块与向量必须一一对应。前面的 `zip` 会静默截断，让 `add_chunks`
        // 看不到长度不一致（它会以为两边都短了），结果是"悄悄少写块"。
        if vectors.len() != doc_chunks.len() {
            log::warn!(
                "[indexer] chunks({}) 与 vectors({}) 数量不一致，回退整篇重写 ({})",
                doc_chunks.len(),
                vectors.len(),
                rel_path
            );
            return self.rewrite_lance_chunks(store, rel_path, doc_chunks, vectors).await;
        }
        if to_add.is_empty() && to_delete.is_empty() {
            return Ok((existing.len(), false));
        }

        if let Err(e) = store.delete_chunks_by_ids(&to_delete).await {
            log::warn!("[indexer] 增量删除旧 chunk 失败 ({}): {}", rel_path, e);
        }
        if !to_add.is_empty() {
            let owned: Vec<DocumentChunk> = to_add.into_iter().cloned().collect();
            store.add_chunks(&owned, &to_add_vecs).await.map_err(|e| {
                log::error!("[indexer] 写入 LanceDB 失败 ({}): {}", rel_path, e);
                e
            })?;
        }
        Ok((existing.len(), true))
    }

    /// 整篇重写 LanceDB（先删该文档全部行，再写新行）。
    async fn rewrite_lance_chunks(
        &self,
        store: &LanceStore,
        rel_path: &str,
        doc_chunks: &[DocumentChunk],
        vectors: &[Vec<f32>],
    ) -> Result<(usize, bool), String> {
        let old = self.count_document_chunks(store, rel_path).await;
        if let Err(e) = store.delete_document(rel_path).await {
            log::warn!("[indexer] 删除旧 LanceDB 数据失败 ({}): {}", rel_path, e);
        }
        store.add_chunks(doc_chunks, vectors).await.map_err(|e| {
            log::error!("[indexer] 写入 LanceDB 失败 ({}): {}", rel_path, e);
            e
        })?;
        Ok((old as usize, true))
    }

    /// 统计某个 doc_name 下的 chunk 数量
    ///
    /// 流式迭代计数，避免 try_collect 全量加载到内存。
    async fn count_document_chunks(&self, store: &LanceStore, doc_name: &str) -> u32 {
        let table = match store.open_table().await {
            Ok(t) => t,
            Err(_) => return 0,
        };
        use lancedb::query::{ExecutableQuery, QueryBase};
        use futures::TryStreamExt;
        let escaped = crate::core::db::lance::escape_sql_string(doc_name);
        let result = table
            .query()
            .only_if(&format!("doc_name = '{}'", escaped))
            .execute()
            .await;
        match result {
            Ok(stream) => {
                let mut count = 0u32;
                let _ = stream.try_for_each(|batch| {
                    count += batch.num_rows() as u32;
                    futures::future::ready(Ok(()))
                }).await;
                count
            }
            Err(_) => 0,
        }
    }

    // ─── 对话会话索引（chat_vectors，与文档索引分离；增量追加，无 BM25）───

    /// 增量索引会话消息到对话向量库。
    ///
    /// - 单条消息作为一个 chunk
    /// - `doc_name` = `session_id`（便于按会话删除）
    /// - `chunk_index` = 消息在会话中的全局序号（= `start_from + offset`，保持稳定）
    /// - `text` = `[role] content`（包含角色前缀，提升检索语义）
    /// - `messages` = 未索引的增量消息（调用方已按 `start_from` 拉取）；`start_from` =
    ///   已索引消息条数，仅用于计算全局序号，写入时不删除已有数据
    pub async fn index_chat_session(
        &self,
        dir_path: &str,
        session_id: &str,
        messages: &[ChatMessage],
        start_from: usize,
    ) -> Result<(), String> {
        // 无新增消息 → 跳过（幂等，避免无意义的 embedding）
        if messages.is_empty() {
            return Ok(());
        }

        // 构建新增消息的 DocumentChunk（单条消息 = 一个 chunk）
        let chunks: Vec<DocumentChunk> = messages
            .iter()
            .enumerate()
            .map(|(offset, msg)| {
                let i = start_from + offset; // 全局序号，保证 chunk_index 与消息一一对应
                DocumentChunk {
                    id: format!("chat:{}:{}", session_id, i),
                    doc_name: session_id.to_string(),
                    chunk_index: i as u32,
                    text: format!("[{}] {}", msg.role, msg.content),
                    path_depth: None,
                    path_json: None,
                    sentence_window: None,
                    symbol_name: None,
                    symbol_kind: None,
                    embedding_text: None,
                    chunk_type: None,
                    // 会话历史是独立来源（独立的 chat_vectors 表），不属于注册表里的文件类型；
                    // 标为 "chat" 以免被按类型失效逻辑误判为某个文件 kind
                    source_kind: Some("chat".to_string()),
                    converter: Some("native@1".to_string()),
                    table_headers: None,
                    doc_title: None,
                    tags: None,
                    source: None,
                }
            })
            .collect();

        // P0-1：对话消息为原子单元（1 消息 = 1 chunk，chunk_index 与消息游标一一对应），
        // 不做重切；超限仅计数告警（显式降级——长消息截断不再是静默行为）
        {
            let cfg = self.config_store.read();
            let validator = token_budget::TokenBudgetValidator::new(
                token_budget::budget_from_config(cfg.chunk_size, cfg.chunk_overlap),
                token_budget::global_token_counter(),
            );
            drop(cfg);
            let plain_chunks: Vec<ChunkResult> = chunks
                .iter()
                .map(|c| ChunkResult::plain(c.text.clone()))
                .collect();
            let (_, report) = validator.count_only(plain_chunks);
            if report.truncated_count > 0 {
                log::warn!(
                    "[indexer] [对话增量索引] {} 条消息超模型窗口将被截断（显式降级）；建议调大 chunk_size 或缩短长消息",
                    report.truncated_count
                );
            }
        }

        // 生成 embedding（批量，1 次调用，放入 spawn_blocking 避免阻塞 Tokio）
        let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
        let vectors = tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
            utils::call_embedding(&refs, None)
        })
        .await
        .map_err(|e| format!("Embedding 任务执行失败: chunk_count={}, {}", chunks.len(), e))??;

        // 增量写入 LanceDB（chat_vectors 表）：只追加新增消息，不删除已有数据。
        //
        // 与 index_all / index_unindexed 共用 indexing_lock 串行化：Lance 的 writer
        // 基于目录锁，并发写同一索引目录会失败。聊天索引是低频操作，串行等待代价可忽略。
        {
            let _guard = self.indexing_lock.lock().await;
            let store = self.get_chat_lance_store(dir_path).await;
            // 换模型后旧 chat_vectors 维度不兼容：可重建表 → 自动按当前模型重建，
            // 避免对话索引永久写失败（消息本体在 SQLite，不丢数据）。
            store.ensure_table_for_current_model().await?;
            store.add_chunks(&chunks, &vectors).await?;
        }

        log::info!(
            "[indexer] [对话增量索引] 会话ID={}， 增量索引（新增 {} 条，游标 {} → {}）",
            session_id,
            chunks.len(),
            start_from,
            messages.len()
        );
        Ok(())
    }

    /// 从对话索引中删除指定会话的所有消息
    pub async fn remove_chat_session(&self, dir_path: &str, session_id: &str) -> Result<(), String> {
        // 与 index_chat_session / index_all 共用 indexing_lock 串行化，
        // 避免并发 writer 目录锁冲突
        let _guard = self.indexing_lock.lock().await;

        let store = self.get_chat_lance_store(dir_path).await;
        if store.open_table().await.is_ok() {
            if let Err(e) = store.delete_document(session_id).await {
                log::error!("[indexer] 删除对话向量失败 ({}): {}", session_id, e);
            }
        }

        Ok(())
    }

    /// 向量检索对话：仅向量召回（BM25 已移除）。
    ///
    /// 返回 `(session_id, score, matched_text)` 列表，调用方根据 session_id
    /// 去 SQLite 查会话元信息组装最终结果。
    ///
    /// 与文档搜索（`hybrid_search`）完全隔离，只查 `chat_vectors`。
    pub async fn search_chat_sessions(
        &self,
        dir_path: &str,
        query: &str,
        top_k: u32,
    ) -> Result<Vec<(String, f32, String)>, String> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        // 1. 生成查询向量（1 次 ONNX 推理，放入 spawn_blocking 避免阻塞 Tokio）
        let query_string = query.to_string();
        let query_string_clone = query_string.clone();
        let query_embedding = tokio::task::spawn_blocking(move || utils::call_embedding_query(&query_string_clone))
            .await
            .map_err(|e| format!("Embedding 任务执行失败: query_chars={}, {}", query_string.chars().count(), e))??;
        let query_vec = query_embedding
            .first()
            .ok_or_else(|| format!("查询向量为空: query_chars={}", query_string.chars().count()))?;

        // 2. 向量检索（chat_vectors 表）
        let store = self.get_chat_lance_store(dir_path).await;
        let vec_k = (top_k * 2).max(10);
        let vec_hits = store.search_vectors(query_vec, vec_k).await.unwrap_or_default();
        log::info!("[indexer] [对话向量检索] 完成，共 {} 个命中项，top_k={}", vec_hits.len(), top_k);

        // 3. 转换为 (session_id, score, matched_text)
        let results = vec_hits
            .into_iter()
            .take(top_k as usize)
            .map(|hit| (hit.doc_name, hit.score, hit.text))
            .collect();

        Ok(results)
    }

    // ─── Watcher 启动同步 ───

    /// 文件监听启动时执行一致性检查：对比当前文件修改时间与上次索引时间戳，
    /// 自动索引新增或修改过的文件，确保索引与文件系统一致。
    ///
    /// 返回同步的文件数量。
    pub async fn sync_on_start(&self, dir_path: &str) -> Result<u32, String> {
        let data_dir = utils::get_data_dir(dir_path);
        let meta = load_metadata(&data_dir);
        let indexed_at = meta.as_ref().map(|m| m.indexed_at).unwrap_or(0);

        if indexed_at == 0 {
            log::info!("[indexer] [启动同步] 无索引记录，跳过启动同步（由 index_all 全量处理）");
            return Ok(0);
        }

        // P0-4：分块参数已变更 → 跳过增量同步（避免新旧参数混库），提示全量重建。
        // 🟠 修复（M21）：空版本（旧索引）同样视为已变更——必须全量重建而非混参增量。
        if let Some(m) = meta.as_ref() {
            let cfg_version = self.config_store.read().chunk_params_version();
            if m.chunk_params_version.is_empty() || m.chunk_params_version != cfg_version {
                log::warn!(
                    "[indexer] [启动同步] 分块参数已变更（索引={} 当前={}），跳过增量同步，请全量重建索引",
                    m.chunk_params_version,
                    cfg_version
                );
                return Ok(0);
            }
        }

        let base_dir = Path::new(dir_path);
        if !base_dir.exists() {
            return Err(format!("[indexer] [启动同步] 目录不存在: {}", dir_path));
        }

        let config = self.config_store.read();
        let ignore = IgnoreMatcher::new(&config.dir_blacklist, &config.file_blacklist);
        let files = scan_directory(base_dir, &ignore)?.0;

        let indexed_time = UNIX_EPOCH + std::time::Duration::from_millis(indexed_at);
        let mut synced_count = 0u32;

        for file_path in &files {
            let metadata = match std::fs::metadata(file_path) {
                Ok(m) => m,
                Err(_) => continue,
            };

            let modified = match metadata.modified() {
                Ok(t) => t,
                Err(_) => continue,
            };

            // 给予 1 秒缓冲区（避免文件系统时间精度导致的误判）
            if modified <= indexed_time + std::time::Duration::from_secs(1) {
                continue;
            }

            let rel_path = file_path
                .strip_prefix(base_dir)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string()
                .replace('\\', "/");

            if let Err(e) = self.index_file(dir_path, &rel_path, &file_path.to_string_lossy()).await {
                log::warn!("[indexer] [启动同步] 文件 {} error: {}", rel_path, e);
                continue;
            }
            synced_count += 1;
            log::info!("[indexer] [启动同步] 索引修改文件成功 rel_path={}，synced_count={}", rel_path, synced_count);
        }

        log::info!("[indexer] [启动同步] 共同步 {} 个文件", synced_count);
        Ok(synced_count)
    }

    /// ─── 增量索引（仅索引未在 LanceDB 中的文件，批量化 Embedding）───
    ///
    /// 与 index_all 的区别：
    /// - 不清理已有索引（不调用 clear_inner）
    /// - 检查文件是否已存在 LanceDB 中，已存在的跳过
    /// - 所有未索引文件的 chunk 合并为一批进行 Embedding（避免 N 次推理调用）
    /// - 适用于向已有索引的知识库添加新文件后，快速增量补索引
    pub async fn index_unindexed(
        &self,
        dir_path: &str,
        progress: impl Fn(u8, &str) + Send + Sync,
    ) -> Result<KbIndexResult, String> {
        let _guard = self.indexing_lock.lock().await;
        // 手动增量同样置位 reindex 标记：watcher 即便在 pause 之前已进入 tick，
        // 也会在下一轮看到标记而跳过；配合写入门保证串行。
        let _reindex_guard = ReindexGuard(&self.reindex_in_progress);
        self.reindex_in_progress
            .store(true, std::sync::atomic::Ordering::Release);

        // 🟠 M13：分块参数版本不一致 → 拒绝手动增量（返回错误信息提示全量重建）
        if self.params_version_mismatch(dir_path) {
            return Err(
                "分块参数已变更（索引版本与当前配置不一致），请先全量重建索引（kb_index 全量索引）后再执行增量索引"
                    .into(),
            );
        }

        // P0-1：Token Budget 统计窗口开始
        pipeline::reset_budget_stats();
        // N3：跳过原因统计窗口开始
        pipeline::reset_skip_stats();
        pipeline::reset_partial_stats();

        // Phase 0C：按类型失效——过期类型的新文件本次不增量（等该类型重建）
        let stale_kinds = self.mismatched_kinds(dir_path);
        if !stale_kinds.is_empty() {
            log::info!(
                "[indexer] [增量索引] 以下类型转换器已变更，其文件本次不增量: {:?}",
                stale_kinds
            );
        }

        let config = self.config_store.read();
        let base_dir = Path::new(dir_path);
        if !base_dir.exists() {
            return Err(format!("目录不存在: {}", dir_path));
        }

        progress(0, "正在扫描目录...");
        let ignore = IgnoreMatcher::new(&config.dir_blacklist, &config.file_blacklist);
        let (files, scan_complete) = scan_directory(base_dir, &ignore)?;

        // ── 对账源：manifest（权威清单）而非 LanceDB doc_name（有 limit 截断风险）──
        let manifest = load_file_manifest(dir_path);

        // ── 预先过滤：把代码开关 + stale_kinds 都在"算 unindexed 集合"前就做完，
        //    避免进度条 total 虚高（与全量 index_all 的过滤口径一致）──
        let mut on_disk: Vec<(String, String, bool)> = Vec::new(); // (rel, abs, allows_file)
        for file_path in files.iter() {
            let rel = file_path
                .strip_prefix(base_dir)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string()
                .replace('\\', "/");
            if !filekind::is_indexable(&rel) {
                continue;
            }
            let allows = config.allows_file(&rel);
            let abs = file_path.to_string_lossy().to_string();
            on_disk.push((rel, abs, allows));
        }
        let total = on_disk.len() as u32;
        if total == 0 {
            return Err("目录中没有可索引的文件".into());
        }
        progress(3, &format!("共有 {} 个文件，正在对账已索引状态...", total));

        // 确保 LanceDB 表存在
        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;

        // ── 计算需要写入的新文件 / 需要删除的已不允许文件 ──
        // 决策点1: 代码开关关闭时，manifest 里已有的代码条目 → 只要 hash 不变就**保留**（用户关闭开关不代表要删数据）
        // 决策点5: manifest 里有但磁盘已不存在 → 删除 LanceDB + BM25 + manifest 条目
        let manifest_files: std::collections::BTreeMap<String, FileEntry> =
            manifest.as_ref().map(|m| m.files.clone()).unwrap_or_default();

        let mut unindexed_paths: Vec<(String, String)> = Vec::new();
        let mut removed_docs: Vec<String> = Vec::new(); // 磁盘已删除 / 已不允许且需清理
        let mut on_disk_rels: std::collections::HashSet<String> = std::collections::HashSet::new();

        for (rel, abs, allows) in &on_disk {
            on_disk_rels.insert(rel.clone());
            match manifest_files.get(rel) {
                Some(_entry) => {
                    // 已在 manifest 里：
                    //   - 如果允许索引 → 保留（manifest 里有，说明已索引）
                    //   - 如果不再允许索引（代码开关关闭）→ 决策点1: 保留 LanceDB 行，不主动删
                    //     （hash 没变化时不删；hash 变了说明用户改了代码但开关关着 → 下次开开关时再增量）
                    if !allows {
                        // 代码开关关了但文件还在 → 不处理（不新增、不删除）
                        continue;
                    }
                    // 允许索引且已在 manifest → 已索引，跳过
                }
                None => {
                    // 不在 manifest 里：
                    //   - 允许索引 → 需要增量索引
                    //   - 不允许索引（代码开关关闭）→ 跳过（不进库）
                    if !allows {
                        continue;
                    }
                    // stale_kinds 过滤（决策点4：进度条数字真实）
                    if !stale_kinds.is_empty() {
                        let my_kind = filekind::lookup(rel).map(|k| k.caps.source_kind).unwrap_or("");
                        if !my_kind.is_empty() && stale_kinds.iter().any(|k| k == my_kind) {
                            continue;
                        }
                    }
                    unindexed_paths.push((rel.clone(), abs.clone()));
                }
            }
        }

        // 决策点5：manifest 里有但磁盘已不存在的 doc → 清理 LanceDB + BM25 + manifest
        if scan_complete {
            for rel in manifest_files.keys() {
                if !on_disk_rels.contains(rel) {
                    removed_docs.push(rel.clone());
                }
            }
        } else {
            log::warn!(
                "[indexer] [增量索引] 扫描不完整，本次推迟 {} 个疑似删除文件的清理",
                manifest_files.len().saturating_sub(on_disk_rels.len())
            );
        }

        let unindexed_count = unindexed_paths.len() as u32;
        let removed_count = removed_docs.len() as u32;

        // 先清理被删除的文档（不与新文件写入冲突）
        if removed_count > 0 {
            progress(5, &format!("正在清理 {} 个已删除文档...", removed_count));
            let bm25 = self.get_bm25_index(dir_path).await?;
            store.delete_documents_batch(&removed_docs).await?;
            bm25.delete_documents_batch(&removed_docs)?;
            remove_manifest_entries(dir_path, &removed_docs);
            log::info!("[indexer] [增量索引] 清理磁盘已删除文档 {} 个", removed_count);
        }

        if unindexed_count == 0 && removed_count == 0 {
            progress(100, "所有文件均已索引，无需增量");
            // 即便本次没处理文件也释放一次缓存（避免多次点"增量"不做事但缓存累积）
            self.invalidate_cache().await;
            return Ok(KbIndexResult {
                file_count: 0,
                chunk_count: 0,
                vector_count: 0,
                indexed_at: 0,
                truncated_chunks: 0,
                resplit_chunks: 0,
                skipped_files: vec![],
                partial_files: vec![],
                timings: IndexTimings::default(),
                reused_files: 0,
                rebuilt_files: 0,
                removed_files: removed_count,
            });
        }
        if unindexed_count > 0 {
            log::info!(
                "[indexer] [增量索引] 共发现 {} 个未索引文件, 清理 {} 个已删除, 总磁盘 {} 个",
                unindexed_count, removed_count, total
            );
        }

        // 流式分批：读一批 → 分块 → 向量化 → 写库 → 释放。
        //
        // 旧实现把所有未索引文件的 chunk/向量全部放进内存再写，首次增量为几千
        // 文件时内存峰值不可控（几 GB）。这里与 `index_all` 同构，把峰值限制在
        // 一个 chunk 批次内。
        progress(15, &format!("正在读取 {} 个未索引文件...", unindexed_count));
        let cfg = self.config_store.read();
        let html_matcher = html_render_matcher(dir_path);
        let batch_limit = batch_chunk_limit();
        let bm25 = self.get_bm25_index(dir_path).await?;

        let mut processed_paths: Vec<String> = Vec::new(); // 实际参与写入的文件（元数据/诊断口径）
        let mut total_new_chunks: u32 = 0;
        let mut file_count: u32 = 0;
        let mut batch_chunks: Vec<DocumentChunk> = Vec::with_capacity(batch_limit);
        let mut batch_paths: Vec<String> = Vec::new(); // 当前批含哪些文件
        // 当前批每个文件的 chunk 数（清单条目需要逐文件计数；旧实现只累加总数）
        let mut batch_entries: Vec<(String, u32)> = Vec::new();
        let mut manifest_updates: Vec<(String, FileEntry)> = Vec::new();
        // 每个文件**装载前**算好的内容哈希（hash-before-load，见 entry_from_pre）
        let mut pre_map: HashMap<String, Option<(String, u64)>> = HashMap::new();

        let total_unindexed = unindexed_paths.len().max(1);
        for (idx, (rel, abs)) in unindexed_paths.iter().enumerate() {
            // Phase 0C：过期类型的新文件本次不增量
            if !stale_kinds.is_empty() {
                let my_kind = filekind::lookup(rel).map(|k| k.caps.source_kind).unwrap_or("");
                if !my_kind.is_empty() && stale_kinds.iter().any(|k| k == my_kind) {
                    continue;
                }
            }
            // 哈希在装载之前算（hash-before-load，理由见 entry_from_pre）
            pre_map.insert(rel.clone(), utils::hash_file_sha256(Path::new(abs)).ok());
            let src = match load_with_cache(dir_path, Path::new(abs), rel) {
                Ok(s) => s,
                Err(reason) => {
                    pipeline::record_skip(rel, &reason);
                    log::warn!("[pipeline] 跳过未索引文件 {}: {}", rel, reason.message());
                    continue;
                }
            };
            let doc_chunks = pipeline::chunk_document(&src, cfg.chunk_size, cfg.chunk_overlap, html_matcher.as_ref());
            if doc_chunks.is_empty() {
                continue;
            }
            total_new_chunks += doc_chunks.len() as u32;
            file_count += 1;
            batch_entries.push((rel.clone(), doc_chunks.len() as u32));
            batch_chunks.extend(doc_chunks);
            batch_paths.push(rel.clone());

            let read_pct = 15 + ((idx + 1) * 5 / total_unindexed) as u8;
            progress(
                read_pct.min(19),
                &format!("读取文件 {}/{} (累积 {} 个文本块)", idx + 1, unindexed_paths.len(), total_new_chunks),
            );

            // 未达批次上限且不是最后一个文件：继续攒批
            // （`idx + 1 < len` 否则最后一个文件会永远滞留在 batch 里不被写入）
            if batch_chunks.len() < batch_limit && idx + 1 < unindexed_paths.len() {
                continue;
            }

            // 本批：向量化 + 一次写入（Lance 批量追加 + BM25 一次 commit）
            progress(
                20 + ((idx + 1) * 40 / total_unindexed) as u8,
                &format!("正在向量化并写入 {}/{} 文件...", idx + 1, unindexed_paths.len()),
            );
            let vectors = pipeline::embed_chunks(
                &batch_chunks,
                None,
                &utils::get_cache_dir(dir_path),
            )
            .await?;
            if let Err(e) = pipeline::write_chunks(&store, &bm25, &batch_chunks, &vectors).await {
                log::error!("[indexer] [增量索引] 写入数据库失败: {}", e);
                // 回滚本批 Lance：文件回到「未索引」，下次增量会重建（避免 BM25 缺失）
                for rel in &batch_paths {
                    let _ = store.delete_document(rel).await;
                }
                return Err(e);
            }
            // 只把真正写入的文件计入元数据（读取失败的已在上面 continue）
            processed_paths.extend(batch_paths.drain(..));
            for (rel, chunks) in batch_entries.drain(..) {
                let entry = entry_from_pre(&rel, pre_map.get(&rel).and_then(|o| o.as_ref()), chunks, false);
                manifest_updates.push((rel, entry));
            }
            batch_chunks.clear();
            progress(
                (62 + ((idx + 1) * 33 / total_unindexed)) as u8,
                &format!("已写入 {}/{} 文件", idx + 1, unindexed_paths.len()),
            );
        }
        drop(cfg);

        // 全部文件都被跳过（读取失败/空内容/类型过期）
        if file_count == 0 {
            progress(100, "增量索引完成（无有效内容）");
            let (_, skip_details) = pipeline::skip_stats();
            let (_, partial_details) = pipeline::partial_stats();
            self.invalidate_cache().await;
            return Ok(KbIndexResult {
                file_count: 0,
                chunk_count: 0,
                vector_count: 0,
                indexed_at: 0,
                truncated_chunks: 0,
                resplit_chunks: 0,
                skipped_files: skip_details,
                partial_files: partial_details,
                timings: IndexTimings::default(),
            reused_files: 0,
            rebuilt_files: 0,
            removed_files: removed_count,
            });
        }

        // 批量更新元数据
        // Phase 0C：刷新本次实际写入类型的转换器快照
        let touched_kinds = source_kinds_of_paths(&processed_paths);
        // §5.3：按路径合并诊断（本次处理过的文件刷新记录；未处理的保留）
        // 注意用 `unindexed_paths` 而非实际写入列表：读取失败/空内容的文件也要进
        // `skipped_files`（"为什么没进库"的可解释性）。
        let processed_all: Vec<String> =
            unindexed_paths.iter().map(|(rel, _)| rel.clone()).collect();
        let (_, skip_details) = pipeline::skip_stats();
        let (_, partial_details) = pipeline::partial_stats();
        self.update_metadata_delta_with_diag(
            dir_path,
            file_count as i32,
            total_new_chunks as i32,
            total_new_chunks as i32,
            &touched_kinds,
            &processed_all,
            &skip_details,
            &partial_details,
        )
        .await;
        // 文件清单：本批成功写入的条目统一 upsert
        upsert_manifest_entries(dir_path, &manifest_updates);

        progress(100, &format!("增量索引完成: {} 文件, {} 文本块", file_count, total_new_chunks));
        log::info!("[indexer] [增量索引] 共索引 {} 个文件, {} 个文本块, {} 个向量", file_count, total_new_chunks, total_new_chunks);

        // P0-1：统计窗口结束，透传截断/重切计数
        let (truncated_chunks, resplit_chunks) = pipeline::budget_stats();
        if truncated_chunks > 0 {
            log::warn!(
                "[indexer] [增量索引] {} 个 chunk 显式降级截断（健康态应为 0），{} 个超限被重切",
                truncated_chunks,
                resplit_chunks
            );
        }
        // 索引结束后释放 BM25 writer/reader 缓冲区与 LanceDB 连接，避免 RSS 只升不降
        self.invalidate_cache().await;
        // 索引完成后触发后台整理（IVF + 碎片），与全量路径对齐
        let meta_gen = load_metadata(&utils::get_data_dir(dir_path))
            .map(|m| m.generation)
            .unwrap_or_default();
        Self::spawn_maintenance(
            Arc::clone(&store),
            Arc::clone(&self.indexing_lock),
            dir_path.to_string(),
            meta_gen,
        );
        Ok(KbIndexResult {
            file_count,
            chunk_count: total_new_chunks,
            vector_count: total_new_chunks,
            indexed_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files: skip_details,
            partial_files: partial_details,
            timings: IndexTimings::default(),
            reused_files: 0,
            rebuilt_files: file_count,
            removed_files: removed_count,
        })
    }
}

// ─── 辅助函数 ───

/// 扫描目录，返回符合扩展名和过滤规则的绝对路径列表
/// 从 `{dir}/.mdgo/setting.json` 读取「HTML 渲染目录」（`htmlCodeShowBlacklist`，
/// gitignore 格式，与目录/文件黑名单一致）并构建目录匹配器。
///
/// 语义（对齐前端设置说明）：该配置路径内的 HTML 作为文档渲染/分块，
/// 其他目录的 HTML 默认按代码处理。未配置或解析失败返回 `None`
/// （分块层保持现状：全部 HTML 按文档分块）。
fn html_render_matcher(dir_path: &str) -> Option<IgnoreMatcher> {
    let setting_path = Path::new(dir_path).join(".mdgo").join("setting.json");
    let text = std::fs::read_to_string(setting_path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let patterns: Vec<String> = json
        .get("htmlCodeShowBlacklist")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if patterns.is_empty() {
        return None;
    }
    Some(IgnoreMatcher::new(&patterns, &[]))
}

/// 扫描可索引文件。
///
/// 返回 `(文件列表, 扫描是否完整)`：
/// - `scan_complete = false` 表示遍历过程中有目录/文件访问失败（walkdir Err），
///   此时列表**可能漏掉文件**——对账式全量据此**推迟删除判定**，否则一次瞬时的
///   目录访问失败（网络盘抖动/权限/被占用）会把"看不见的文件"当成"已删除"而清掉索引。
pub(crate) fn scan_directory(
    base_dir: &Path,
    ignore: &IgnoreMatcher,
) -> Result<(Vec<std::path::PathBuf>, bool), String> {
    let mut files = Vec::new();
    let mut scan_errors = 0u32;
    let walker = walkdir::WalkDir::new(base_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            if e.file_type().is_dir() {
                let name = e.file_name().to_string_lossy();
                if name == ".mdgo" || name == utils::TRASH_DIR_NAME {
                    return false;
                }
                let rel_path = e.path().strip_prefix(base_dir).unwrap_or(e.path());
                let rel = rel_path.to_string_lossy().replace('\\', "/");
                return ignore.is_kb_dir_allowed(&name, &rel);
            }
            true
        });

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                log::warn!("[scan_directory] 跳过无法访问的目录: {}", e);
                scan_errors += 1;
                continue;
            }
        };
        if entry.file_type().is_file() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            let rel_path = entry.path().strip_prefix(base_dir).unwrap_or(entry.path());
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            // 祖先目录已由上面的 filter_entry 逐级过滤；这里只需文件级规则（减少每个文件
            // 重复做祖先路径 regex 匹配的热路径成本）。增量入口另有 allows_path 防御。
            if !ignore.is_kb_file_allowed(&file_name, &rel) {
                continue;
            }
            // D2/D7：先文件名（Dockerfile/Makefile 无扩展名）后扩展名，口径来自注册表。
            // 旧实现只查 `Path::extension()`，使 Makefile 之类永不命中。
            if filekind::is_indexable(&rel) {
                files.push(entry.path().to_path_buf());
            }
        }
    }
    log::info!("[scan_directory] 共发现 {} 个文件", files.len());
    Ok((files, scan_errors == 0))
}

/// 保存索引元数据到 {data_dir}/index_meta.json
///
/// 原子写（同目录临时文件 + rename）：直接 `fs::write` 在写入中途失败/断电时
/// 会留下半截 JSON，`load_metadata` 解析失败 → 状态异常、甚至触发误重建。
/// Windows 上 rename 可能被扫描/同步盘短暂占用，按退避重试。
fn save_metadata(data_dir: &str, meta: &IndexMeta) {
    let dir = Path::new(data_dir);
    if let Err(e) = std::fs::create_dir_all(dir) {
        log::error!("[indexer] 创建元数据目录失败 ({}): {}", dir.display(), e);
        return;
    }
    let json = match serde_json::to_string(meta) {
        Ok(j) => j,
        Err(e) => {
            log::error!("[indexer] 序列化元数据失败: {}", e);
            return;
        }
    };
    let path = dir.join("index_meta.json");
    let tmp = dir.join("index_meta.json.tmp");
    if let Err(e) = std::fs::write(&tmp, &json) {
        log::error!("[indexer] 写入元数据临时文件失败 ({}): {}", tmp.display(), e);
        return;
    }
    for attempt in 0..5u32 {
        match std::fs::rename(&tmp, &path) {
            Ok(()) => return,
            Err(e) => {
                if attempt == 4 {
                    let _ = std::fs::remove_file(&tmp);
                    log::error!("[indexer] 保存元数据失败 ({}): {}", path.display(), e);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50 * (1 << attempt)));
            }
        }
    }
}

fn load_metadata(data_dir: &str) -> Option<IndexMeta> {
    let path = Path::new(data_dir).join("index_meta.json");
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

// ─── 文件清单（对账式全量的元数据）───

/// 清单「读-改-写」的进程内串行锁。
///
/// 需要它是因为 watcher 批量路径与手动索引路径都会更新清单，而更新是
/// load → mutate → save 的复合操作：没有锁时两个线程可能各自读到旧版本、
/// 各自写回，丢掉对方的新增/删除条目。
static MANIFEST_UPDATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 读取文件清单（不存在/解析失败 → None，调用方回退到强制重建）。
fn load_file_manifest(dir_path: &str) -> Option<FileManifest> {
    let content = std::fs::read_to_string(utils::get_manifest_path(dir_path)).ok()?;
    serde_json::from_str(&content).ok()
}

/// 原子写文件清单（同目录 tmp + rename + 退避重试，与 `save_metadata` 同范式）。
fn save_file_manifest(dir_path: &str, manifest: &FileManifest) {
    let path = Path::new(&utils::get_manifest_path(dir_path)).to_path_buf();
    let Some(dir) = path.parent() else { return };
    if let Err(e) = std::fs::create_dir_all(dir) {
        log::error!("[indexer] 创建清单目录失败 ({}): {}", dir.display(), e);
        return;
    }
    let json = match serde_json::to_string(manifest) {
        Ok(j) => j,
        Err(e) => {
            log::error!("[indexer] 序列化文件清单失败: {}", e);
            return;
        }
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &json) {
        log::error!("[indexer] 写入清单临时文件失败 ({}): {}", tmp.display(), e);
        return;
    }
    for attempt in 0..5u32 {
        match std::fs::rename(&tmp, &path) {
            Ok(()) => return,
            Err(e) => {
                if attempt == 4 {
                    let _ = std::fs::remove_file(&tmp);
                    log::error!("[indexer] 保存文件清单失败 ({}): {}", path.display(), e);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50 * (1 << attempt)));
            }
        }
    }
}

/// 读-改-写清单。清单不存在 / 版本不符时**不创建**（等下一次全量重建生成）。
fn mutate_file_manifest(dir_path: &str, f: impl FnOnce(&mut FileManifest)) {
    let _guard = MANIFEST_UPDATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(mut manifest) = load_file_manifest(dir_path) else {
        return;
    };
    if manifest.version != FILE_MANIFEST_VERSION || manifest.generation.is_empty() {
        return;
    }
    f(&mut manifest);
    save_file_manifest(dir_path, &manifest);
}

/// 增量写入路径：把若干文件的条目写回清单（覆盖同 rel 的旧条目）。
fn upsert_manifest_entries(dir_path: &str, entries: &[(String, FileEntry)]) {
    if entries.is_empty() {
        return;
    }
    mutate_file_manifest(dir_path, |m| {
        for (rel, entry) in entries {
            m.files.insert(rel.clone(), entry.clone());
        }
    });
}

/// 增量删除路径：把若干文件从清单里移除。
fn remove_manifest_entries(dir_path: &str, rels: &[String]) {
    if rels.is_empty() {
        return;
    }
    mutate_file_manifest(dir_path, |m| {
        for rel in rels {
            m.files.remove(rel);
        }
    });
}

/// **对账式全量的准入判定**：返回阻断原因列表（空 = 允许对账）。
///
/// 这是"跳过未变化文件"的正确性边界——任何影响"同一内容是否仍然产出一致向量/
/// 一致 chunk"的输入发生变化，都必须落到强制重建，否则会跳过本该重建的文件。
fn reconcile_blockers(
    meta: &IndexMeta,
    manifest: &FileManifest,
    cfg_version: &str,
    model_fingerprint: &str,
    expected_converters: &std::collections::BTreeMap<String, String>,
    table_exists: bool,
    manifest_full: bool,
) -> Vec<&'static str> {
    let mut blockers = Vec::new();
    if !manifest_full {
        blockers.push("文件清单缺失或格式不符");
    }
    if meta.building {
        blockers.push("上次全量未完成");
    }
    if !table_exists {
        blockers.push("LanceDB 表不存在");
    }
    if meta.chunk_params_version.is_empty() || meta.chunk_params_version != cfg_version {
        blockers.push("分块参数已变更");
    }
    if model_fingerprint.is_empty()
        || model_fingerprint == "uninitialized"
        || meta.model_fingerprint != model_fingerprint
    {
        blockers.push("embedding 模型指纹已变更");
    }
    if meta.inference_window != crate::core::embedding::INFERENCE_WINDOW {
        blockers.push("推理窗口已变更");
    }
    if &meta.kind_converters != expected_converters {
        blockers.push("转换器快照已变更");
    }
    if manifest.version != FILE_MANIFEST_VERSION
        || manifest.generation.is_empty()
        || manifest.generation != meta.generation
        || manifest.chunk_params_version != meta.chunk_params_version
        || manifest.model_fingerprint != meta.model_fingerprint
        || manifest.inference_window != meta.inference_window
        || manifest.kind_converters != meta.kind_converters
    {
        blockers.push("文件清单与索引身份不一致");
    }
    blockers
}

/// 用**预先算好**的内容哈希构造清单条目。
///
/// ⚠ 必须传入"装载**之前**"算出的哈希（hash-before-load），不能写完再算：
/// 若文件在 load→write 期间被改动，写完再算会把**新内容的哈希**记进清单，而库里
/// 存的是**旧内容的行** → 下一次全量对账看到"哈希一致"就跳过，旧行永久滞留。
/// 预先算则相反：记的是处理前的哈希，之后任何改动都会让下一次对账判为"需重建"。
///
/// 哈希失败 → 记空哈希（对账时按"需处理"重跑，保守安全）。
fn entry_from_pre(
    rel: &str,
    pre: Option<&(String, u64)>,
    chunks: u32,
    skipped: bool,
) -> FileEntry {
    let (hash, size) = pre.cloned().unwrap_or_default();
    FileEntry {
        hash,
        size,
        chunks,
        file_type: filekind::category(rel).to_string(),
        skipped,
        // 成功写入的条目没有失败原因（本函数当前只用于非 skipped 场景）
        skip_code: String::new(),
    }
}

/// **对账差异**（纯函数，可单测）：返回 `(未变化, 需处理, 已删除)`。
///
/// - 未变化：清单里有同 rel、**内容哈希相同**，且**不是可重试的失败条目**
///   （之前 skipped 且原因是 `io`/未知 → 必须重试：一次瞬时的文件锁定不该让
///   文件永远缺在索引里；`encrypted`/`needs_ocr` 等确定性失败则信任结论，
///   不在每次全量里重复跑昂贵的转换）
/// - 需处理：新增、哈希不同、或可重试的失败条目（含清单缺失该 rel）
/// - 已删除：清单里有、但本次扫描没有的文件
fn diff_file_manifest(
    old: &std::collections::BTreeMap<String, FileEntry>,
    scanned: &std::collections::BTreeMap<String, (String, u64)>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    fn retryable_skip(entry: &FileEntry) -> bool {
        entry.skipped && (entry.skip_code.is_empty() || entry.skip_code == "io")
    }
    let mut unchanged = Vec::new();
    let mut changed = Vec::new();
    for (rel, (hash, _)) in scanned {
        match old.get(rel) {
            Some(entry)
                if !hash.is_empty() && entry.hash == *hash && !retryable_skip(entry) =>
            {
                unchanged.push(rel.clone())
            }
            _ => changed.push(rel.clone()),
        }
    }
    let mut removed: Vec<String> = old
        .keys()
        .filter(|rel| !scanned.contains_key(*rel))
        .cloned()
        .collect();
    unchanged.sort();
    changed.sort();
    removed.sort();
    (unchanged, changed, removed)
}

/// 从文件清单统计库级计数与类型分布。
///
/// - `file_count`：**真正入库**的文件（`!skipped && chunks > 0`，与旧语义一致）
/// - `chunk_count`：所有条目 chunk 数之和
/// - 类型分布：仅统计 `!skipped` 的文件（转换失败的文件不该出现在类型图里）
fn manifest_totals(files: &BTreeMap<String, FileEntry>) -> (u32, u32, Vec<FileTypeCount>) {
    let mut file_count = 0u32;
    let mut chunk_count = 0u32;
    let mut types: BTreeMap<String, u32> = BTreeMap::new();
    for entry in files.values() {
        chunk_count = chunk_count.saturating_add(entry.chunks);
        if entry.skipped {
            continue;
        }
        *types.entry(entry.file_type.clone()).or_insert(0) += 1;
        if entry.chunks > 0 {
            file_count += 1;
        }
    }
    let total = types.values().sum::<u32>().max(1);
    let distribution = types
        .into_iter()
        .map(|(file_type, count)| FileTypeCount {
            percentage: (count as f32 / total as f32 * 100.0 * 10.0).round() / 10.0,
            file_type,
            count,
        })
        .collect();
    (file_count, chunk_count, distribution)
}

/// 按底层 `source_kind` 汇总文件数与切片数（「核心数据类型」面板数据源）。
///
/// 口径与 `IndexMeta.file_count` / `IndexMeta.chunk_count` 对齐：只统计真正入库、
/// 且至少写入 1 个切片的文件（`!skipped && chunks > 0`）。`source_kind` 通过当前
/// `filekind` 注册表从相对路径解析，和索引管线的版本失效粒度键保持同一来源。
fn aggregate_index_type_stats(files: &BTreeMap<String, FileEntry>) -> IndexTypeStats {
    let mut grouped: BTreeMap<&'static str, (u32, u32)> = BTreeMap::new();
    let mut total_files = 0u32;
    let mut total_chunks = 0u32;
    for (rel, entry) in files {
        if entry.skipped || entry.chunks == 0 {
            continue;
        }
        let kind = filekind::lookup(rel)
            .map(|k| k.caps.source_kind)
            .unwrap_or("other");
        let bucket = grouped.entry(kind).or_insert((0, 0));
        bucket.0 = bucket.0.saturating_add(1);
        bucket.1 = bucket.1.saturating_add(entry.chunks);
        total_files = total_files.saturating_add(1);
        total_chunks = total_chunks.saturating_add(entry.chunks);
    }
    let mut kinds: Vec<IndexTypeKindStat> = grouped
        .into_iter()
        .map(|(source_kind, (file_count, chunk_count))| IndexTypeKindStat {
            source_kind: source_kind.to_string(),
            file_count,
            chunk_count,
            file_percentage: if total_files > 0 {
                (file_count as f32 / total_files as f32 * 1000.0).round() / 10.0
            } else {
                0.0
            },
            chunk_percentage: if total_chunks > 0 {
                (chunk_count as f32 / total_chunks as f32 * 1000.0).round() / 10.0
            } else {
                0.0
            },
        })
        .collect();
    kinds.sort_by(|a, b| {
        b.file_count
            .cmp(&a.file_count)
            .then_with(|| b.chunk_count.cmp(&a.chunk_count))
            .then_with(|| a.source_kind.cmp(&b.source_kind))
    });
    IndexTypeStats {
        total_files,
        total_chunks,
        kinds,
    }
}

/// 读取清单并按底层索引类型汇总；清单缺失/损坏时返回 `None`（调用方显示空态）。
pub fn source_kind_stats(dir_path: &str) -> Option<IndexTypeStats> {
    load_file_manifest(dir_path).map(|m| aggregate_index_type_stats(&m.files))
}

/// 增量写入后的类型分布：**从文件清单重算**（清单缺失时退回 fallback）。
///
/// 调用点约定：清单（`file_manifest.json`）已由 `upsert_manifest_entries` /
/// `remove_manifest_entries` 落盘，因此重算结果与库内真实内容一致。
/// 旧实现沿用 `meta.type_distribution`，导致增量新增/删除/改类型后仪表盘类型图不刷新。
fn refresh_type_distribution(dir_path: &str, fallback: Vec<FileTypeCount>) -> Vec<FileTypeCount> {
    match load_file_manifest(dir_path) {
        Some(m) => manifest_totals(&m.files).2,
        None => fallback,
    }
}

/// 组装 `IndexMeta`（全量索引两条路径共用，避免字段漂移）。
#[allow(clippy::too_many_arguments)]
fn build_index_meta(
    config: &IndexerConfig,
    generation: &str,
    previous_generation: &str,
    file_count: u32,
    chunk_count: u32,
    indexed_at: u64,
    type_distribution: Vec<FileTypeCount>,
    building: bool,
    skipped_files: Vec<pipeline::SkippedFile>,
    partial_files: Vec<pipeline::PartialFile>,
) -> IndexMeta {
    IndexMeta {
        file_count,
        chunk_count,
        vector_count: chunk_count,
        indexed_at,
        type_distribution,
        chunk_params_version: config.chunk_params_version(),
        model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
        inference_window: crate::core::embedding::INFERENCE_WINDOW,
        generation: generation.to_string(),
        previous_generation: previous_generation.to_string(),
        building,
        kind_converters: Indexer::expected_kind_converters(),
        skipped_files,
        partial_files,
        last_error: String::new(),
        last_error_at: 0,
        last_attempt_at: indexed_at,
    }
}

/// building 期间的元数据写入（每批刷新；`file_count/chunk/vector` 由调用方给）。
fn write_index_meta_building(
    dir_path: &str,
    config: &IndexerConfig,
    generation: &str,
    previous_generation: &str,
    type_counts: &Arc<std::sync::Mutex<BTreeMap<String, u32>>>,
    file_count: u32,
    chunk_count: u32,
    vector_count: u32,
) {
    let (_skip_total, skip_details) = pipeline::skip_stats();
    let (_partial_total, partial_details) = pipeline::partial_stats();
    let map = type_counts.lock().unwrap_or_else(|e| e.into_inner());
    let total = map.values().sum::<u32>().max(1);
    let type_distribution: Vec<FileTypeCount> = map
        .iter()
        .map(|(file_type, count)| FileTypeCount {
            percentage: (*count as f32 / total as f32 * 100.0 * 10.0).round() / 10.0,
            file_type: file_type.clone(),
            count: *count,
        })
        .collect();
    drop(map);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let meta = IndexMeta {
        file_count,
        chunk_count,
        vector_count,
        indexed_at: now,
        type_distribution,
        chunk_params_version: config.chunk_params_version(),
        model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
        inference_window: crate::core::embedding::INFERENCE_WINDOW,
        generation: generation.to_string(),
        previous_generation: previous_generation.to_string(),
        building: true,
        kind_converters: Indexer::expected_kind_converters(),
        skipped_files: skip_details,
        partial_files: partial_details,
        last_error: String::new(),
        last_error_at: 0,
        last_attempt_at: now,
    };
    save_metadata(&utils::get_data_dir(dir_path), &meta);
}

/// 诊断汇总日志（跳过 / 部分索引分开）。
fn log_diagnostics(
    skip_total: u32,
    skip_details: &[pipeline::SkippedFile],
    partial_total: u32,
    partial_details: &[pipeline::PartialFile],
) {
    if skip_total > 0 {
        log::warn!(
            "[indexer] 全量索引完成，{} 个文件未入库（详情 {} 条）：{}",
            skip_total,
            skip_details.len(),
            skip_details
                .iter()
                .map(|s| format!("{} [{}]", s.rel_path, s.code))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    if partial_total > 0 {
        log::warn!(
            "[indexer] 全量索引完成，{} 个文件**部分入库**（有页被跳过，详情 {} 条）：{}",
            partial_total,
            partial_details.len(),
            partial_details
                .iter()
                .map(|p| format!("{} [页 {:?}]", p.rel_path, p.skipped_pages))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
}

/// 分段耗时日志（三段重叠，sum 会大于 total）。
fn log_index_timings(file_count: u32, chunk_count: u32, timings: &IndexTimings) {
    log::info!(
        "[indexer] 全量索引完成: {} 文件 / {} chunk | 分段耗时 scan={}ms prepare={}ms \
         embed={}ms write={}ms total={}ms（三段重叠，故 sum > total）",
        file_count,
        chunk_count,
        timings.scan_ms,
        timings.prepare_ms,
        timings.embed_ms,
        timings.write_ms,
        timings.total_ms
    );
}

// ─── 对账判定的纯函数单测（不依赖模型/LanceDB）───
#[cfg(test)]
mod reconcile_tests {
    use super::*;

    fn entry(hash: &str, chunks: u32, skipped: bool) -> FileEntry {
        FileEntry {
            hash: hash.to_string(),
            size: 0,
            chunks,
            file_type: "Markdown".to_string(),
            skipped,
            skip_code: String::new(),
        }
    }

    fn skipped_entry(hash: &str, skip_code: &str) -> FileEntry {
        FileEntry {
            hash: hash.to_string(),
            size: 0,
            chunks: 0,
            file_type: "Markdown".to_string(),
            skipped: true,
            skip_code: skip_code.to_string(),
        }
    }

    fn meta() -> IndexMeta {
        IndexMeta {
            file_count: 0,
            chunk_count: 0,
            vector_count: 0,
            indexed_at: 0,
            type_distribution: vec![],
            chunk_params_version: "cfg-v1".into(),
            model_fingerprint: "fp-1".into(),
            inference_window: crate::core::embedding::INFERENCE_WINDOW,
            generation: "gen-1".into(),
            previous_generation: String::new(),
            building: false,
            kind_converters: BTreeMap::new(),
            skipped_files: vec![],
            partial_files: vec![],
            last_error: String::new(),
            last_error_at: 0,
            last_attempt_at: 0,
        }
    }

    fn manifest() -> FileManifest {
        FileManifest {
            version: FILE_MANIFEST_VERSION,
            generation: "gen-1".into(),
            chunk_params_version: "cfg-v1".into(),
            model_fingerprint: "fp-1".into(),
            inference_window: crate::core::embedding::INFERENCE_WINDOW,
            kind_converters: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }

    /// 增量路径的类型分布必须**跟着清单走**（Review 2026-12-12 I-2）。
    /// 旧实现沿用 `meta.type_distribution` → 新增/删除文件后仪表盘类型图永不刷新。
    #[test]
    fn type_distribution_refreshes_from_manifest() {
        let root = std::env::temp_dir().join(format!("mdgo-typedist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("建临时目录");
        let dir = root.to_string_lossy().to_string();

        // 初始：a.md（正常）+ b.md（转换失败被跳过）+ c.pdf（正常）
        let mut m = manifest();
        m.files.insert("a.md".into(), entry("h1", 3, false));
        m.files.insert("b.md".into(), skipped_entry("h2", "empty"));
        let mut pdf = entry("h3", 5, false);
        pdf.file_type = "PDF".to_string();
        m.files.insert("c.pdf".into(), pdf);
        save_file_manifest(&dir, &m);

        // 兜底值故意给"空"：若函数仍沿用 fallback，会立刻断言失败
        let dist = refresh_type_distribution(&dir, Vec::new());
        let md = dist.iter().find(|d| d.file_type == "Markdown").map(|d| d.count);
        let pdf = dist.iter().find(|d| d.file_type == "PDF").map(|d| d.count);
        assert_eq!(md, Some(1), "被跳过的 b.md 不计入分布: {:?}", dist);
        assert_eq!(pdf, Some(1), "c.pdf 必须计入: {:?}", dist);

        // 模拟 watcher 删除 a.md 后的清单更新 → 分布里不应再有 Markdown
        m.files.remove("a.md");
        save_file_manifest(&dir, &m);
        let dist2 = refresh_type_distribution(&dir, Vec::new());
        assert!(
            dist2.iter().all(|d| d.file_type != "Markdown"),
            "删除最后一个 Markdown 后分布应刷新: {:?}",
            dist2
        );
        assert_eq!(dist2.iter().find(|d| d.file_type == "PDF").map(|d| d.count), Some(1));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 清单缺失（首次增量/被删）时退回旧值，不阻塞写入、不产生空分布
    #[test]
    fn type_distribution_falls_back_when_manifest_missing() {
        let root = std::env::temp_dir().join(format!("mdgo-typedist-miss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("建临时目录");
        let fallback = vec![FileTypeCount {
            file_type: "Markdown".to_string(),
            count: 2,
            percentage: 100.0,
        }];
        let got = refresh_type_distribution(&root.to_string_lossy(), fallback);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].file_type, "Markdown");
        assert_eq!(got[0].count, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_kind_stats_group_core_index_types_from_manifest() {
        let mut m = manifest();
        for (rel, chunks) in [
            ("notes/a.md", 4),
            ("paper/b.pdf", 7),
            ("deck/c.pptx", 2),
            ("book/d.epub", 3),
            ("src/e.rs", 5),
            ("data/f.csv", 1),
            ("notes/g.txt", 2),
        ] {
            m.files.insert(rel.to_string(), entry(rel, chunks, false));
        }
        // 被跳过 / 没有切片的文件不进入“已索引数据”口径。
        m.files.insert("skip/h.md".into(), skipped_entry("h", "empty"));
        m.files.insert("empty/i.md".into(), entry("i", 0, false));

        let stats = aggregate_index_type_stats(&m.files);
        assert_eq!(stats.total_files, 7);
        assert_eq!(stats.total_chunks, 24);
        assert_eq!(stats.kinds.len(), 7);
        for (kind, expected_chunks) in [
            ("markdown", 4u32),
            ("pdf", 7),
            ("office", 2),
            ("epub", 3),
            ("code", 5),
            ("data", 1),
            ("text", 2),
        ] {
            let row = stats
                .kinds
                .iter()
                .find(|k| k.source_kind == kind)
                .unwrap_or_else(|| panic!("缺少 source_kind={kind}: {:?}", stats.kinds));
            assert_eq!(row.file_count, 1, "{kind} 文件数");
            assert_eq!(row.chunk_count, expected_chunks, "{kind} 切片数");
        }
        let file_pct_sum: f32 = stats.kinds.iter().map(|k| k.file_percentage).sum();
        let chunk_pct_sum: f32 = stats.kinds.iter().map(|k| k.chunk_percentage).sum();
        assert!((file_pct_sum - 100.0).abs() < 0.2, "文件占比: {file_pct_sum}");
        assert!((chunk_pct_sum - 100.0).abs() < 0.2, "切片占比: {chunk_pct_sum}");
    }

    /// 对账差异：未变化 / 变化或新增 / 已删除
    #[test]
    fn diff_detects_unchanged_changed_new_and_removed() {
        let mut old = BTreeMap::new();
        old.insert("a.md".to_string(), entry("h1", 3, false));
        old.insert("gone.md".to_string(), entry("h3", 1, false));
        // 确定性失败（加密）：信任结论、按未变化处理，不在每次全量里重复转换
        old.insert("locked.pdf".to_string(), skipped_entry("h6", "encrypted"));

        let mut scanned = BTreeMap::new();
        scanned.insert("a.md".to_string(), ("h1".to_string(), 10));
        scanned.insert("new.md".to_string(), ("h4".to_string(), 7));
        scanned.insert("changed.md".to_string(), ("h5".to_string(), 8));
        scanned.insert("locked.pdf".to_string(), ("h6".to_string(), 9));

        let (unchanged, changed, removed) = diff_file_manifest(&old, &scanned);
        assert_eq!(unchanged, vec!["a.md", "locked.pdf"]);
        assert_eq!(changed, vec!["changed.md", "new.md"]);
        assert_eq!(removed, vec!["gone.md"]);
    }

    /// **可重试失败必须重试**：`io`（文件被占用/盘符抖动）与未知原因的 skipped
    /// 条目即使哈希未变也要重新处理——否则一次瞬时锁定会让文件永远缺在索引里。
    #[test]
    fn diff_retries_transient_skips_but_trusts_deterministic_ones() {
        let mut old = BTreeMap::new();
        old.insert("io.md".to_string(), skipped_entry("h1", "io"));
        old.insert("legacy.md".to_string(), skipped_entry("h2", "")); // 旧版无原因码
        old.insert("enc.pdf".to_string(), skipped_entry("h3", "encrypted"));
        old.insert("ocr.pdf".to_string(), skipped_entry("h4", "needs_ocr"));

        let mut scanned = BTreeMap::new();
        for rel in ["io.md", "legacy.md", "enc.pdf", "ocr.pdf"] {
            let h = match rel {
                "io.md" => "h1",
                "legacy.md" => "h2",
                "enc.pdf" => "h3",
                _ => "h4",
            };
            scanned.insert(rel.to_string(), (h.to_string(), 1));
        }

        let (unchanged, changed, _removed) = diff_file_manifest(&old, &scanned);
        assert_eq!(
            changed,
            vec!["io.md", "legacy.md"],
            "io 与未知原因的失败条目必须重试"
        );
        assert_eq!(
            unchanged,
            vec!["enc.pdf", "ocr.pdf"],
            "加密/OCR 等确定性失败应信任结论"
        );
    }

    /// 哈希失败（空哈希）→ 即使清单有该文件也必须重做，不能"碰巧跳过"
    #[test]
    fn diff_treats_hash_failure_as_changed() {
        let mut old = BTreeMap::new();
        old.insert("a.md".to_string(), entry("", 2, false));
        let mut scanned = BTreeMap::new();
        scanned.insert("a.md".to_string(), (String::new(), 0));
        let (unchanged, changed, _removed) = diff_file_manifest(&old, &scanned);
        assert!(unchanged.is_empty());
        assert_eq!(changed, vec!["a.md"]);
    }

    /// 清单合计：file_count 只算真正入库的文件；类型分布排除 skipped
    #[test]
    fn manifest_totals_counts_only_indexed_files() {
        let mut files = BTreeMap::new();
        files.insert("a.md".into(), entry("h1", 3, false));
        files.insert("b.md".into(), entry("h2", 0, false)); // 可读但空内容
        files.insert("c.pdf".into(), entry("h3", 0, true)); // 转换失败
        let (file_count, chunk_count, distribution) = manifest_totals(&files);
        assert_eq!(file_count, 1);
        assert_eq!(chunk_count, 3);
        assert_eq!(distribution.len(), 1);
        assert_eq!(distribution[0].file_type, "Markdown");
        assert_eq!(distribution[0].count, 2, "空内容文件仍计入类型分布");
    }

    /// 身份一致 → 允许对账
    #[test]
    fn blockers_empty_for_consistent_identity() {
        let blockers = reconcile_blockers(
            &meta(),
            &manifest(),
            "cfg-v1",
            "fp-1",
            &BTreeMap::new(),
            true,
            true,
        );
        assert!(blockers.is_empty(), "应允许对账: {:?}", blockers);
    }

    /// 任一身份项变化 → 必须强制重建（逐项断言，防止未来漏检某一条）
    #[test]
    fn blockers_cover_every_identity_change() {
        let expected = BTreeMap::new();
        // 分块参数
        let mut m = meta();
        m.chunk_params_version = "cfg-v2".into();
        assert!(!reconcile_blockers(&m, &manifest(), "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 模型指纹
        assert!(!reconcile_blockers(&meta(), &manifest(), "cfg-v1", "fp-2", &expected, true, true).is_empty());
        // 推理窗口
        let mut m = meta();
        m.inference_window = 512;
        assert!(!reconcile_blockers(&m, &manifest(), "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 转换器快照
        let mut m = meta();
        m.kind_converters.insert("pdf".into(), "old".into());
        assert!(!reconcile_blockers(&m, &manifest(), "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 上次未完成
        let mut m = meta();
        m.building = true;
        assert!(!reconcile_blockers(&m, &manifest(), "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 表不存在
        assert!(!reconcile_blockers(&meta(), &manifest(), "cfg-v1", "fp-1", &expected, false, true).is_empty());
        // 清单缺失
        assert!(!reconcile_blockers(&meta(), &manifest(), "cfg-v1", "fp-1", &expected, true, false).is_empty());
        // 清单代际不一致
        let mut mf = manifest();
        mf.generation = "gen-2".into();
        assert!(!reconcile_blockers(&meta(), &mf, "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 清单格式版本不一致
        let mut mf = manifest();
        mf.version = FILE_MANIFEST_VERSION + 1;
        assert!(!reconcile_blockers(&meta(), &mf, "cfg-v1", "fp-1", &expected, true, true).is_empty());
        // 模型未初始化
        assert!(!reconcile_blockers(&meta(), &manifest(), "cfg-v1", "uninitialized", &expected, true, true).is_empty());
    }
}


/// 触发 reranker 模型后台下载（进程内幂等，失败自动重试）。
///
/// 不阻塞检索：下载完成前精排降级为 RRF 排序；下载完成后后续检索自动启用精排。
/// 下载源优先级与 Embedding 模型一致（ModelScope → hf-mirror → HuggingFace），
/// 见 [`crate::core::model_download::ensure_reranker_downloaded`]。
fn trigger_reranker_download_background() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    // 下载进行中或已成功 → 跳过（避免并发重复下载/重复 spawn）
    static IN_FLIGHT_OR_DONE: AtomicBool = AtomicBool::new(false);
    // 最近一次失败时刻（UNIX 秒），用于失败防抖重试
    static LAST_FAIL_AT: AtomicU64 = AtomicU64::new(0);

    // 下载失败后的重试间隔（秒）：避免失败后每次检索都触发下载风暴
    const RETRY_INTERVAL_SECS: u64 = 120;

    if IN_FLIGHT_OR_DONE.load(Ordering::Relaxed) {
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let last_fail = LAST_FAIL_AT.load(Ordering::Relaxed);
    if last_fail != 0 && now.saturating_sub(last_fail) < RETRY_INTERVAL_SECS {
        return;
    }
    if IN_FLIGHT_OR_DONE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return; // 并发窗口内已由其他线程触发
    }

    std::thread::spawn(move || {
        match crate::core::model_download::ensure_reranker_downloaded() {
            Ok(dir) => {
                // 成功：保持 IN_FLIGHT_OR_DONE=true，进程内不再重试
                log::info!("[indexer] reranker 模型后台下载完成: {}", dir.display());
            }
            Err(e) => {
                // 失败：重置标志并记录时间戳，后续检索按防抖间隔自动重试
                log::warn!(
                    "[indexer] reranker 模型后台下载失败（{}s 后自动重试）: {}",
                    RETRY_INTERVAL_SECS,
                    e
                );
                IN_FLIGHT_OR_DONE.store(false, Ordering::Release);
                LAST_FAIL_AT.store(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                    Ordering::Release,
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── 代码文件索引开关：清理口径 ───

    /// 关闭「代码文件索引」时清理的是**库内代码文档**：
    /// 代码 / 配置文件命中，文档、PDF 等不得误删。
    #[test]
    fn code_doc_name_matches_only_code_files() {
        assert!(is_code_doc_name("src/main.rs"));
        assert!(is_code_doc_name("web/app.ts"));
        assert!(is_code_doc_name("config.yaml"));
        assert!(is_code_doc_name("Cargo.toml"));
        assert!(!is_code_doc_name("docs/readme.md"));
        assert!(!is_code_doc_name("paper.pdf"));
        assert!(!is_code_doc_name("outline.opml"));
        assert!(!is_code_doc_name("Makefile"));
        // 未登记格式不入清理名单（它们本就不该在库里）
        assert!(!is_code_doc_name("weird.unknown-ext"));
    }

    // ─── Plan B v2 §5.3：诊断清单的按路径合并 ───

    /// **向后兼容**：升级前写入的 `index_meta.json` 没有 `skipped_files`/`partial_files`
    /// 两个键。若反序列化失败，`load_metadata` 会返回 `None` → 整个索引被当成"未索引"，
    /// 用户会被迫重建全库。这两个字段必须靠 `#[serde(default)]` 容忍缺失。
    #[test]
    fn index_meta_without_diagnostics_fields_still_loads() {
        let dir = std::env::temp_dir().join("mdgo_meta_compat");
        std::fs::create_dir_all(&dir).expect("建临时目录");
        // 严格模拟旧版本写出的 JSON（只有旧字段）
        let legacy = r#"{
            "file_count": 12,
            "chunk_count": 340,
            "vector_count": 340,
            "indexed_at": 1700000000000,
            "type_distribution": [],
            "chunk_params_version": "budget-v2:x",
            "kind_converters": {"pdf": "pdf-inspector@1.19.0"}
        }"#;
        std::fs::write(dir.join("index_meta.json"), legacy).expect("写旧元数据");

        let meta = load_metadata(&dir.to_string_lossy())
            .expect("旧 index_meta.json 必须仍能反序列化（否则会触发全库重建）");
        assert_eq!(meta.file_count, 12);
        assert_eq!(meta.kind_converters.get("pdf").map(String::as_str), Some("pdf-inspector@1.19.0"));
        assert!(meta.skipped_files.is_empty(), "缺失字段应回落为空清单");
        assert!(meta.partial_files.is_empty(), "缺失字段应回落为空清单");

        // 写入后再读回：新字段必须完整往返
        let with_diag = IndexMeta {
            skipped_files: vec![crate::core::pipeline::SkippedFile {
                rel_path: "scan.pdf".into(),
                code: "needs_ocr".into(),
                reason: "扫描件".into(),
                pages: vec![1, 2, 3],
            }],
            partial_files: vec![crate::core::pipeline::PartialFile {
                rel_path: "mixed.pdf".into(),
                skipped_pages: vec![4],
                page_count: 6,
                diagnostics: vec![],
            }],
            ..meta
        };
        save_metadata(&dir.to_string_lossy(), &with_diag);
        let back = load_metadata(&dir.to_string_lossy()).expect("读回");
        assert_eq!(back.skipped_files.len(), 1);
        assert_eq!(back.skipped_files[0].rel_path, "scan.pdf");
        assert_eq!(back.skipped_files[0].pages, vec![1, 2, 3]);
        assert_eq!(back.partial_files.len(), 1);
        assert_eq!(back.partial_files[0].skipped_pages, vec![4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 诊断清单必须**按路径合并**：增量索引只处理个别文件时，绝不能清掉其它文件的
    /// 历史诊断——否则用户看到"问题凭空消失了"，而实际上那些文件从未被重新处理。
    #[test]
    fn diagnostics_merge_preserves_untouched_and_refreshes_processed() {
        use crate::core::pipeline::{PartialFile, SkippedFile};
        let sk = |p: &str| SkippedFile {
            rel_path: p.to_string(),
            code: "needs_ocr".to_string(),
            reason: "扫描件".to_string(),
            pages: vec![1, 2],
        };
        let pf = |p: &str, pages: Vec<u32>| PartialFile {
            rel_path: p.to_string(),
            skipped_pages: pages,
            page_count: 5,
            diagnostics: vec![],
        };

        // 初始：a/b 整文件跳过，c 部分索引
        let (s0, p0) = merge_diagnostics(
            vec![sk("a.md"), sk("b.pdf")],
            vec![pf("c.pdf", vec![2])],
            &[],
            &[],
            &[],
        );
        assert_eq!(s0.len(), 2);
        assert_eq!(p0.len(), 1, "无参数调用不得清空清单");

        // 增量只处理 a.md（且已修复）→ 只移除 a，b/c 原样保留
        let (s1, p1) = merge_diagnostics(s0, p0, &["a.md".to_string()], &[], &[]);
        assert_eq!(
            s1.iter().map(|x| x.rel_path.as_str()).collect::<Vec<_>>(),
            vec!["b.pdf"],
            "已修复的文件必须从跳过清单移除"
        );
        assert_eq!(p1.len(), 1, "未处理文件的诊断必须保留");

        // 增量处理 d.pdf 且它需要 OCR → 追加进去
        let (s2, _) = merge_diagnostics(s1, p1.clone(), &["d.pdf".to_string()], &[sk("d.pdf")], &[]);
        assert_eq!(s2.len(), 2, "新出现的跳过文件必须计入");
        assert!(s2.iter().any(|x| x.rel_path == "d.pdf"));

        // 部分索引已修复 → 从 partial 移除
        let (_, p2) = merge_diagnostics(s2.clone(), p1, &["c.pdf".to_string()], &[], &[]);
        assert!(p2.is_empty(), "修复后的文件必须从 partial 清单移除");

        // 未在本次处理范围内的 run_* 条目被忽略（防止统计窗口串味）
        let (s3, _) = merge_diagnostics(
            s2,
            p2,
            &["e.pdf".to_string()],
            &[sk("zzz.pdf")],
            &[pf("zzz.pdf", vec![1])],
        );
        assert!(
            !s3.iter().any(|x| x.rel_path == "zzz.pdf"),
            "未处理路径的诊断不得写入"
        );
    }

    /// 部分索引与整文件跳过**必须分开**（§5.3）：同一份输入里两者不互相覆盖
    #[test]
    fn skipped_and_partial_are_kept_separate() {
        use crate::core::pipeline::{PartialFile, SkippedFile};
        let skipped = vec![SkippedFile {
            rel_path: "scan.pdf".to_string(),
            code: "needs_ocr".to_string(),
            reason: "全篇扫描件".to_string(),
            pages: vec![1, 2, 3],
        }];
        let partial = vec![PartialFile {
            rel_path: "mixed.pdf".to_string(),
            skipped_pages: vec![4],
            page_count: 6,
            diagnostics: vec![],
        }];
        let (s, p) = merge_diagnostics(
            vec![],
            vec![],
            &["scan.pdf".to_string(), "mixed.pdf".to_string()],
            &skipped,
            &partial,
        );
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].rel_path, "scan.pdf");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].rel_path, "mixed.pdf");
        assert_eq!(p[0].skipped_pages, vec![4], "部分索引必须保留被跳过的页号");
        assert_eq!(p[0].page_count, 6);
    }

    // ─── Phase 0C：按类型失效（方案 §5.5）───

    fn map(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// 只升级 pdf 转换器 → 只有 pdf 过期（Word/Excel/Markdown 不受牵连）
    #[test]
    fn stale_kinds_isolates_single_converter_upgrade() {
        let expected = map(&[
            ("pdf", "pdf-inspector@1.20"),
            ("office", "anydoc@0.2.4"),
            ("markdown", "native@1"),
            ("code", "native@1"),
        ]);
        let snapshot = map(&[
            ("pdf", "pdf-inspector@1.19.0"),
            ("office", "anydoc@0.2.4"),
            ("markdown", "native@1"),
            ("code", "native@1"),
        ]);
        let stale = stale_kinds_from_snapshot(&expected, &snapshot);
        assert_eq!(stale, vec!["pdf"], "仅 pdf 应过期，实际 {:?}", stale);
    }

    /// 交换任意单个 kind 都会精确命中该 kind
    #[test]
    fn stale_kinds_reports_each_changed_kind() {
        let expected = map(&[("pdf", "p@2"), ("office", "a@2"), ("code", "n@1")]);
        let snapshot = map(&[("pdf", "p@1"), ("office", "a@2"), ("code", "n@1")]);
        assert_eq!(stale_kinds_from_snapshot(&expected, &snapshot), vec!["pdf"]);

        let snapshot2 = map(&[("pdf", "p@2"), ("office", "a@1"), ("code", "n@1")]);
        assert_eq!(stale_kinds_from_snapshot(&expected, &snapshot2), vec!["office"]);

        let snapshot3 = map(&[("pdf", "p@1"), ("office", "a@1"), ("code", "n@1")]);
        assert_eq!(
            stale_kinds_from_snapshot(&expected, &snapshot3),
            vec!["office", "pdf"],
            "应排序且全部报出"
        );
    }

    /// 从未索引过的 kind 不算过期（避免"没这份数据却提示重建"）
    #[test]
    fn stale_kinds_ignores_kinds_absent_from_snapshot() {
        let expected = map(&[("pdf", "p@2"), ("office", "a@2")]);
        let snapshot = map(&[("pdf", "p@2")]);
        assert!(
            stale_kinds_from_snapshot(&expected, &snapshot).is_empty(),
            "快照中缺失的 kind 不应报过期"
        );
    }

    /// 注册表期望值本身覆盖所有已登记 kind（防止新增格式漏配转换器标签）
    #[test]
    fn expected_kind_converters_cover_registry() {
        let expected = Indexer::expected_kind_converters();
        for k in filekind::registry().kinds() {
            assert!(
                expected.contains_key(k.caps.source_kind),
                "kind {} 缺少期望转换器标签",
                k.caps.source_kind
            );
        }
        // Phase 1：pdf 走 pdf-inspector
        assert_eq!(
            expected.get("pdf").map(|s| s.as_str()),
            Some("pdf-inspector@1.19.0")
        );
        assert_eq!(expected.get("markdown").map(|s| s.as_str()), Some("native@1"));
    }

    /// 🟠 M10：标签过滤条件构造——JSON 元素精确匹配 + 大小写不敏感 + 通配符转义
    #[test]
    fn tag_like_condition_json_element_exact_match() {
        // 普通标签：锚定 JSON 引号，`tag:web` 不误命中 "webdev"
        let sql = tag_like_condition("web");
        assert_eq!(sql, "LOWER(tags) LIKE '%\"web\"%' ESCAPE '\\'");
        assert!(!sql.contains("webdev"), "子串不得裸匹配");

        // 大小写不敏感：tag:redis 可命中 frontmatter 的 "Redis"
        let sql2 = tag_like_condition("Redis");
        assert!(sql2.contains("redis"), "模式应小写化");
        assert!(sql2.contains("LOWER(tags)"), "列应 LOWER");
    }

    #[test]
    fn tag_like_condition_escapes_wildcards() {
        // 下划线标签（如 rag_notes）不得被当作 LIKE 通配符
        let sql = tag_like_condition("rag_notes");
        assert!(sql.contains("%\"rag\\_notes\"%"), "下划线应转义: {}", sql);

        // 百分号标签
        let sql2 = tag_like_condition("50%off");
        assert!(sql2.contains("%\"50\\%off\"%"), "百分号应转义: {}", sql2);
    }

    /// Review 2026-12-12：标签含单引号时不得拼坏 SQL（`''` 为标准 SQL 字面量转义）
    #[test]
    fn tag_like_condition_escapes_single_quote() {
        let sql = tag_like_condition("o'reilly");
        assert!(sql.contains("o''reilly"), "单引号应转义为两个: {}", sql);
        assert!(!sql.contains("'o'reilly'"), "不得出现裸引号拼接: {}", sql);
    }

    /// Review 2026-12-12：扩展名过滤同样要转义（用户 filter 可能含引号/通配符）
    #[test]
    fn ext_filter_sql_escapes_values() {
        let sql = ext_filter_sql_owned(&["md".to_string(), "o'brien".to_string()]);
        assert!(sql.contains("LIKE '%.md' ESCAPE"), "普通扩展名保持原样: {}", sql);
        assert!(sql.contains("o''brien"), "单引号应转义: {}", sql);
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn hit(doc: &str) -> SearchHit {
        SearchHit {
            text: String::new(),
            doc_name: doc.to_string(),
            chunk_index: 0,
            score: 0.0,
            score_vec: 0.0,
            score_bm25: 0.0,
            path_json: None,
            sentence_window: None,
            symbol_name: None,
            symbol_kind: None,
            chunk_type: None,
            source_kind: None,
            converter: None,
            table_headers: None,
            tags: None,
            score_rerank: None,
            query_sources: Vec::new(),
            source: None,
        }
    }

    #[test]
    fn dir_filter_matches_both_separators() {
        let hits = vec![hit("notes/sub/a.md"), hit("notes\\sub\\b.md"), hit("notes/other/c.md")];
        let kept = filter_hits_by_dir(hits, Some("notes/sub"));
        assert_eq!(kept.len(), 2, "正/反斜杠都应命中");
        assert!(kept.iter().all(|h| h.doc_name.to_lowercase().contains("sub")));
    }

    #[test]
    fn dir_prefix_sql_escapes_wildcards_and_is_case_insensitive() {
        let sql = dir_prefix_sql("Notes/100%_x");
        assert!(sql.contains("LOWER(doc_name)"), "应大小写归一: {}", sql);
        assert!(sql.contains("\\%"), "百分号必须转义: {}", sql);
        assert!(sql.contains("\\_"), "下划线必须转义: {}", sql);
        assert!(sql.contains("ESCAPE"), "必须声明 ESCAPE: {}", sql);
        assert!(sql.contains("/%"), "应覆盖正斜杠分隔符: {}", sql);
    }

    #[test]
    fn ext_filter_sql_groups_or_clauses() {
        let sql = ext_filter_sql_owned(&["md".into(), "RS".into()]);
        assert!(sql.starts_with("(") && sql.ends_with(")"), "{}", sql);
        assert!(sql.contains("LIKE '%.md'"));
        assert!(sql.contains("LIKE '%.rs'"), "扩展名应小写: {}", sql);
        assert!(sql.contains(" OR "));
    }

    #[test]
    fn escape_like_escapes_backslash_and_quote() {
        let out = escape_like("a\\b'c%d_e");
        assert_eq!(out, "a\\\\b''c\\%d\\_e");
    }
}

// ─── 分块质量审计（流水线入口 → chunk 切分的量化）───
//
// 目标：换模型/chunk 参数前先量化"入口到切分"这一段的产出是否健康：
// 块数、token 分布、空块、缺 embedding_text、表格/代码块占比、字符覆盖率、
// 截断/重切次数、跳过原因。只读：不建表、不写库、不推理。

/// 单文件分块审计结果
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChunkAuditFile {
    pub rel_path: String,
    pub source_kind: String,
    pub chunks: u32,
    pub tokens_min: u32,
    pub tokens_max: u32,
    pub tokens_mean: f64,
    pub empty_chunks: u32,
    /// 无 `embedding_text`（直接拿 `text` 送嵌）的块数
    pub no_embedding_text: u32,
    pub table_chunks: u32,
    /// 文本中含 GFM 分隔行（即确有表头行）的表格块数——表头提取率的分母
    pub header_table_chunks: u32,
    /// 表格块中成功提取表头 metadata 的数量（v2：有表头表格应 100% 命中）
    pub table_headers_extracted: u32,
    pub code_chunks: u32,
    /// 不可见字符残留总数（仅统计 HTML 来源；v2：健康态 0）
    pub invisible_chars: u64,
    /// 段落类 chunk 中"源码缩进残留"的异常块数（仅统计 HTML 来源；v2：健康态 0）
    pub whitespace_anomaly_chunks: u32,
    /// 块正文总字符 / 源文档字符（overlap 会让它略 >1）
    pub char_coverage: f64,
}

/// 分块审计汇总（`benchmark --audit-chunks` / `--json` 输出）
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChunkAuditReport {
    pub dir: String,
    pub files_scanned: u32,
    pub files_indexed: u32,
    pub files_skipped: u32,
    pub chunks: u32,
    pub tokens_p50: u32,
    pub tokens_p95: u32,
    pub tokens_max: u32,
    pub tokens_mean: f64,
    pub empty_chunks: u32,
    pub no_embedding_text: u32,
    pub truncated: u64,
    pub resplit: u64,
    pub char_coverage: f64,
    /// 有表头表格块数（表头提取率分母）
    pub header_table_chunks: u32,
    /// 有表头表格中表头提取成功数（v2 §5.2）
    pub table_headers_extracted: u32,
    /// 不可见字符残留总数（仅 HTML 来源；v2 健康态 0）
    pub invisible_chars: u64,
    /// 段落类 chunk 空白异常块数（仅 HTML 来源；v2 健康态 0）
    pub whitespace_anomaly_chunks: u32,
    pub chunk_type_hist: std::collections::BTreeMap<String, u32>,
    pub skipped_reasons: std::collections::BTreeMap<String, u32>,
    pub files: Vec<ChunkAuditFile>,
}

impl Indexer {
    /// 入口 → chunk 切分的质量审计（只读：不建表、不写库、不推理）。
    pub async fn audit_chunks(&self, dir_path: &str) -> Result<ChunkAuditReport, String> {
        // token 计数依赖真实 tokenizer（与 embedding 同口径）→ 需初始化 embedding 模块
        let model_dir = crate::core::db::utils::ensure_model_ready()
            .map_err(|e| format!("embedding 模型就绪失败: {}", e))?;
        // 初始化含 Session 创建/指纹计算（可能秒级 IO），必须移出 async worker
        tokio::task::spawn_blocking(move || {
            crate::core::embedding::ensure_initialized(model_dir)
        })
        .await
        .map_err(|e| format!("embedding 初始化任务失败: {}", e))?
        .map_err(|e| format!("embedding 模型初始化失败: {}", e))?;

        let cfg = self.config_store.read();
        let ignore = utils::IgnoreMatcher::new(&cfg.dir_blacklist, &cfg.file_blacklist);
        let base = std::path::Path::new(dir_path);
        let files = scan_directory(base, &ignore)?.0;

        pipeline::reset_skip_stats();
        pipeline::reset_budget_stats();

        let counter = crate::core::document::token_budget::global_token_counter();
        let html_matcher = html_render_matcher(dir_path);

        let mut per_file: Vec<ChunkAuditFile> = Vec::new();
        let mut all_tokens: Vec<u32> = Vec::new();
        let mut chunk_type_hist: std::collections::BTreeMap<String, u32> =
            std::collections::BTreeMap::new();
        let mut total_chunks = 0u32;
        let mut empty_chunks = 0u32;
        let mut no_embedding_text = 0u32;
        let mut total_header_tables = 0u32;
        let mut total_table_hdr = 0u32;
        let mut total_invisible = 0u64;
        let mut total_ws_anomaly = 0u32;
        let mut coverage_sum = 0f64;
        let mut coverage_files = 0u32;
        let mut load_failures: u32 = 0;

        for abs in &files {
            let rel = abs
                .strip_prefix(base)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if rel.is_empty() {
                continue;
            }
            if !crate::core::config::allows_file_with(&rel, cfg.index_code_files) {
                continue;
            }
            if !filekind::is_indexable(&rel) {
                continue;
            }
            let src = match load_with_cache(dir_path, abs, &rel) {
                Ok(s) => s,
                Err(e) => {
                    // 入口拒绝（空白/损坏/不支持）必须可见：计入 skipped 而不是静默丢弃
                    load_failures += 1;
                    log::debug!("[audit] 装载失败 {}: {:?}", rel, e);
                    pipeline::record_skip(&rel, &e);
                    continue;
                }
            };

            let chunks = pipeline::chunk_document(
                &src,
                cfg.chunk_size,
                cfg.chunk_overlap,
                html_matcher.as_ref(),
            );
            // v2：HTML 清洗指标只统计 HTML 来源（Markdown 用户内容里的 ZWSP / 代码缩进
            // 不属于本指标口径，避免在代码/纯文本 KB 上产生假阳性）。
            let is_html_src = src.form == crate::core::document::filekind::DocumentForm::Html;

            let mut tokens: Vec<u32> = Vec::with_capacity(chunks.len());
            let mut file_empty = 0u32;
            let mut file_no_embed = 0u32;
            let mut file_table = 0u32;
            let mut file_header_tables = 0u32;
            let mut file_table_hdr = 0u32;
            let mut file_code = 0u32;
            let mut file_invisible = 0u64;
            let mut file_ws_anomaly = 0u32;
            let mut file_chars = 0usize;

            for c in &chunks {
                let embed_input = c.embedding_text.as_deref().unwrap_or(&c.text);
                let n = counter.count(embed_input).ok_or_else(|| {
                    format!("token 计数失败（tokenizer 不可用）: {} chunk#{}", rel, c.chunk_index)
                })? as u32;
                tokens.push(n);
                all_tokens.push(n);
                if c.text.trim().is_empty() {
                    file_empty += 1;
                }
                if c.embedding_text.is_none() {
                    file_no_embed += 1;
                }
                if c.chunk_type.as_deref() == Some("table") {
                    file_table += 1;
                    // 分母只算"文本里确有表头行（含 GFM 分隔行）"的表格：
                    // 无表头表格不虚构表头，不应稀释提取率。
                    if c.text
                        .lines()
                        .any(crate::core::document::chunk_engine::is_gfm_separator_row)
                    {
                        file_header_tables += 1;
                    }
                    if c.table_headers.is_some() {
                        file_table_hdr += 1;
                    }
                }
                if c.chunk_type.as_deref() == Some("code") {
                    file_code += 1;
                }
                if is_html_src {
                    // v2 量化：不可见字符残留（健康态 0）
                    file_invisible += crate::core::document::text_sanitizer::count_invisible_chars(
                        &c.text,
                    ) as u64;
                    // v2 量化：段落类 chunk 的"源码缩进残留"（列表/代码/表格缩进是结构性的，不计）
                    if matches!(
                        c.chunk_type.as_deref(),
                        Some("paragraph" | "section" | "heading" | "html" | "root")
                    ) && crate::core::document::text_sanitizer::has_source_indent_residue(&c.text)
                    {
                        file_ws_anomaly += 1;
                    }
                }
                if let Some(t) = c.chunk_type.as_deref() {
                    *chunk_type_hist.entry(t.to_string()).or_insert(0) += 1;
                }
                file_chars += c.text.chars().count();
            }

            let src_chars = src.text.chars().count().max(1);
            let file_coverage = file_chars as f64 / src_chars as f64;
            coverage_sum += file_coverage;
            coverage_files += 1;

            total_chunks += chunks.len() as u32;
            empty_chunks += file_empty;
            no_embedding_text += file_no_embed;
            total_header_tables += file_header_tables;
            total_table_hdr += file_table_hdr;
            total_invisible += file_invisible;
            total_ws_anomaly += file_ws_anomaly;

            per_file.push(ChunkAuditFile {
                rel_path: rel.clone(),
                source_kind: src.source_kind.to_string(),
                chunks: chunks.len() as u32,
                tokens_min: tokens.iter().copied().min().unwrap_or(0),
                tokens_max: tokens.iter().copied().max().unwrap_or(0),
                tokens_mean: mean_u32(&tokens),
                empty_chunks: file_empty,
                no_embedding_text: file_no_embed,
                table_chunks: file_table,
                header_table_chunks: file_header_tables,
                table_headers_extracted: file_table_hdr,
                code_chunks: file_code,
                invisible_chars: file_invisible,
                whitespace_anomaly_chunks: file_ws_anomaly,
                char_coverage: file_coverage,
            });
        }

        all_tokens.sort_unstable();
        let (truncated, resplit) = pipeline::budget_stats();
        let (_, skipped) = pipeline::skip_stats();
        let mut skipped_reasons: std::collections::BTreeMap<String, u32> =
            std::collections::BTreeMap::new();
        for s in &skipped {
            *skipped_reasons.entry(format!("{:?}", s.reason)).or_insert(0) += 1;
        }

        Ok(ChunkAuditReport {
            dir: dir_path.to_string(),
            files_scanned: files.len() as u32,
            files_indexed: per_file.len() as u32,
            files_skipped: skipped.len().max(load_failures as usize) as u32,
            chunks: total_chunks,
            tokens_p50: percentile(&all_tokens, 50.0),
            tokens_p95: percentile(&all_tokens, 95.0),
            tokens_max: all_tokens.last().copied().unwrap_or(0),
            tokens_mean: mean_u32(&all_tokens),
            empty_chunks,
            no_embedding_text,
            truncated,
            resplit,
            char_coverage: if coverage_files == 0 {
                0.0
            } else {
                coverage_sum / coverage_files as f64
            },
            table_headers_extracted: total_table_hdr,
            header_table_chunks: total_header_tables,
            invisible_chars: total_invisible,
            whitespace_anomaly_chunks: total_ws_anomaly,
            chunk_type_hist,
            skipped_reasons,
            files: per_file,
        })
    }
}

fn mean_u32(v: &[u32]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64
}

/// 最近秩百分位（输入需已排序）
fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ─── 索引代际安全（重建窗口内旧代可回滚）───
//
// 语义：全量重建开始前，把旧代产物（vectors.lance / bm25 / index_meta.json）
// 同卷 rename 到 `.mdgo/generation_backup/<new_gen>/`；新代构建 + 元数据落盘成功后
// 才删除备份。中途任何 `?` 提前返回都会触发 Drop 回滚，旧索引原样恢复。
// 限制：这不是"新旧代长期共存 + 指针切换"，而是"重建窗口内可回滚"；
// 长期双代会占用双倍磁盘，桌面场景按需再评估。

struct IndexGenerationGuard {
    backup_root: std::path::PathBuf,
    moved: Vec<(std::path::PathBuf, std::path::PathBuf)>,
    generation: String,
    previous_generation: String,
    committed: bool,
}

impl IndexGenerationGuard {
    fn generation(&self) -> &str {
        &self.generation
    }
    fn previous_generation(&self) -> &str {
        &self.previous_generation
    }

    fn commit(mut self) {
        self.committed = true;
        match std::fs::remove_dir_all(&self.backup_root) {
            Ok(()) => log::info!(
                "[indexer] 代际提交：新代 {} 已生效，已清理旧代备份 {}",
                self.generation,
                self.backup_root.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!(
                "[indexer] 清理旧代备份失败（可手动删除 {}）: {}",
                self.backup_root.display(),
                e
            ),
        }
    }
}

impl Drop for IndexGenerationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        log::warn!(
            "[indexer] 重建未完成，回滚到旧代索引（{} 项产物）",
            self.moved.len()
        );
        for (orig, backup) in self.moved.iter().rev() {
            if orig.exists() {
                let _ = std::fs::remove_dir_all(orig)
                    .or_else(|_| std::fs::remove_file(orig));
            }
            if let Err(e) = std::fs::rename(backup, orig) {
                log::error!(
                    "[indexer] 回滚失败 {} → {}: {}",
                    backup.display(),
                    orig.display(),
                    e
                );
            }
        }
        let _ = std::fs::remove_dir_all(&self.backup_root);
    }
}

impl Indexer {
    /// 重建前移出旧代产物（同步 IO；调用前需先 `invalidate_cache` 释放句柄）。
    ///
    /// 路径口径与仓库一致：`utils::get_data_dir` 返回的是 **lancedb 目录**
    /// （`{kb}/.mdgo/lancedb`），`utils::get_bm25_dir` 返回 `{kb}/.mdgo/bm25`。
    fn prepare_generation_backup(dir_path: &str) -> Result<IndexGenerationGuard, String> {
        let lance_dir = utils::get_data_dir(dir_path);
        let mdgo_root = utils::get_cache_dir(dir_path);
        let prev = load_metadata(&lance_dir)
            .map(|m| m.generation)
            .unwrap_or_default();
        let generation_id = format!(
            "{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let backup_root = std::path::Path::new(&mdgo_root)
            .join("generation_backup")
            .join(&generation_id);
        std::fs::create_dir_all(&backup_root)
            .map_err(|e| format!("创建代际备份目录失败: {}", e))?;

        let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        for (label, path) in [
            (
                "vectors.lance",
                std::path::Path::new(&lance_dir).join("vectors.lance"),
            ),
            (
                "index_meta.json",
                std::path::Path::new(&lance_dir).join("index_meta.json"),
            ),
            ("bm25", std::path::PathBuf::from(utils::get_bm25_dir(dir_path))),
            (
                "file_manifest.json",
                std::path::Path::new(&lance_dir).join("file_manifest.json"),
            ),
        ] {
            if !path.exists() {
                continue;
            }
            let dst = backup_root.join(label);
            std::fs::rename(&path, &dst).map_err(|e| {
                format!(
                    "移出旧代 {} 失败（可能被其他进程占用，请先退出应用）: {}",
                    label, e
                )
            })?;
            moved.push((path, dst));
        }

        log::info!(
            "[indexer] 代际准备: gen={}, prev={}, 移出旧代产物 {} 项",
            generation_id,
            if prev.is_empty() { "<none>" } else { &prev },
            moved.len()
        );
        Ok(IndexGenerationGuard {
            backup_root,
            moved,
            generation: generation_id,
            previous_generation: prev,
            committed: false,
        })
    }
}

/// 代际守卫回归：prepare 把旧代移出，Drop（未 commit）必须原样回滚。
#[cfg(test)]
#[test]
fn generation_backup_rolls_back_on_drop() {
    let root = std::env::temp_dir().join(format!("mdgo-gen-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // 路径口径：.mdgo/lancedb（vectors + meta）与 .mdgo/bm25
    let lance = root.join(".mdgo").join("lancedb");
    std::fs::create_dir_all(lance.join("vectors.lance")).unwrap();
    std::fs::create_dir_all(root.join(".mdgo").join("bm25")).unwrap();
    std::fs::write(
        lance.join("index_meta.json"),
        "{\"file_count\":0,\"chunk_count\":0,\"vector_count\":0,\"indexed_at\":0,\"generation\":\"old\"}",
    )
    .unwrap();

    let guard = Indexer::prepare_generation_backup(root.to_str().unwrap()).unwrap();
    assert!(!lance.join("vectors.lance").exists(), "旧代应被移出");
    assert!(!root.join(".mdgo").join("bm25").exists(), "旧代 bm25 应被移出");
    assert_eq!(guard.previous_generation(), "old");

    drop(guard); // 未 commit → 回滚
    assert!(lance.join("vectors.lance").exists(), "回滚应恢复 vectors.lance");
    assert!(root.join(".mdgo").join("bm25").exists(), "回滚应恢复 bm25");
    assert!(lance.join("index_meta.json").exists(), "回滚应恢复 index_meta.json");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
mod index_failure_tests {
    use super::*;

    #[test]
    fn failure_meta_can_be_recorded_and_cleared() {
        let dir = std::env::temp_dir().join(format!(
            "mdgo-index-failure-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let path = dir.to_string_lossy().to_string();
        let indexer = Indexer::new(Arc::new(ConfigStore::new(IndexerConfig::default())));

        indexer.record_index_failure(&path, "embedding failed");
        let data_dir = utils::get_data_dir(&path);
        let meta = load_metadata(&data_dir).expect("应写入失败元数据");
        assert_eq!(meta.last_error, "embedding failed");
        assert!(meta.last_error_at > 0);
        assert!(meta.last_attempt_at > 0);
        assert!(!meta.building, "失败后不应继续标记 building");

        indexer.clear_index_failure(&path);
        let meta = load_metadata(&data_dir).expect("应读回已清错的元数据");
        assert!(meta.last_error.is_empty());
        assert_eq!(meta.last_error_at, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod p0_source_snapshot_tests {
    use super::*;

    #[test]
    fn indexed_pdf_chunks_carry_registered_identity_hash_and_page() {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().to_string();
        let abs = dir.path().join("fixture.pdf");
        std::fs::copy(&fixture, &abs).expect("copy fixture");
        let src = load_with_cache(&root, &abs, "fixture.pdf").expect("load with cache");
        let doc_id = src.doc_id.clone().expect("doc_id should be registered");
        let source_hash = src.source_hash.clone().expect("source hash");
        assert_eq!(source_hash.len(), 64);
        let chunks = pipeline::chunk_document(&src, 448, 56, None);
        assert!(chunks
            .iter()
            .filter_map(|chunk| chunk.source.as_ref())
            .any(|source| {
                source.doc_id.as_deref() == Some(doc_id.as_str())
                    && source.source_hash.as_deref() == Some(source_hash.as_str())
                    && source.page.is_some()
            }));
    }
}
