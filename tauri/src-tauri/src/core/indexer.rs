use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;

use crate::core::chat_types::ChatMessage;
use crate::core::config::ConfigStore;
use crate::core::db::bm25::{Bm25Index, QueryPath};
use crate::core::db::chunk_splitter::ChunkResult;
use crate::core::db::lance::{DocumentChunk, LanceStore, SearchHit};
use crate::core::db::token_budget;
use crate::core::db::utils;
use crate::core::document::filekind;
use crate::core::db::utils::IgnoreMatcher;
use crate::core::pipeline;
use crate::core::search::query_plan::{QueryPlanner, RetrievalIntent, RuleQueryPlanner};
use crate::core::search::rerank::{LocalQwen3Reranker, Reranker};
use crate::core::search::rrf::{rrf_fuse, RrfConfig};
use crate::core::types::{FileTypeCount, IndexMeta, KbIndexResult, KbStatus};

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

/// Watcher 批量索引单批文件数上限：防止整目录拷贝/解压时一次性载入海量 chunk。
const MAX_FILES_PER_BATCH: usize = 100;

/// 当前进程常驻内存（MB），用于全量索引期间的批次 RSS 日志（内存增长归因）。
/// 每次调用新建 `sysinfo::System` 并 refresh（毫秒级），不跨批次持有状态。
fn current_rss_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    // 必须只刷新目标进程：System::new() 不含进程表，不刷新则 process() 返回 None
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid)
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
        .map(|e| format!("LOWER(doc_name) LIKE '%.{}'", e.to_lowercase()))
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
///   `escape_sql_string` 的 `\\` 约定一致；若标签含 SQL 引号，serde_json 已将其
///   JSON 转义为 `\"`，不产生裸引号。
fn tag_like_condition(tag: &str) -> String {
    let json_enc = serde_json::to_string(tag).unwrap_or_else(|_| format!("\"{}\"", tag));
    let lower = json_enc.to_lowercase();
    let mut pattern = String::with_capacity(lower.len() + 8);
    for c in lower.chars() {
        match c {
            '%' | '_' | '\\' => {
                pattern.push('\\');
                pattern.push(c);
            }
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
async fn load_with_cache(
    dir_path: &str,
    abs: &Path,
    rel: &str,
) -> Result<pipeline::DocumentSource, pipeline::SkipReason> {
    let src = match crate::core::db::conversion_cache::ConversionCache::open_shared(&utils::get_cache_dir(dir_path)) {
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
    indexing_lock: Mutex<()>,
    /// 全量索引进行中标记（用于 watcher 路径检查，避免元数据竞态）
    reindex_in_progress: std::sync::atomic::AtomicBool,
    /// A2：最近一次检索的分阶段耗时（benchmark 消费）
    last_timings: Mutex<Option<crate::core::types::RetrievalTimings>>,
}

impl Indexer {
    pub fn new(config_store: Arc<ConfigStore>) -> Self {
        Self {
            config_store,
            lance_cache: Mutex::new(None),
            chat_lance_cache: Mutex::new(None),
            bm25_cache: Mutex::new(std::collections::HashMap::new()),
            indexing_lock: Mutex::new(()),
            reindex_in_progress: std::sync::atomic::AtomicBool::new(false),
            last_timings: Mutex::new(None),
        }
    }

    /// A2：读取最近一次混合检索的分阶段耗时（benchmark / 可观测性）。
    /// 🟠 L24：多查询并发路径（预检索优化器对原始+扩展查询并行跑 hybrid_recall）
    /// 会互相覆盖本值且 finalize 段不补全——benchmark 走单查询 hybrid_search 不受
    /// 影响；可观测性数据在多查询路径以"最后一次写入"为准（已知局限）。
    pub async fn last_retrieval_timings(&self) -> Option<crate::core::types::RetrievalTimings> {
        self.last_timings.lock().await.clone()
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
    async fn invalidate_cache(&self) {
        *self.lance_cache.lock().await = None;
        // 只丢弃「无外部引用」的 BM25 实例：在途任务（watcher 批处理）仍持有的实例
        // 继续有效，且不会被新实例顶替（同一目录始终复用同一实例）。
        // 注意：这里**不能**整体 clear——那会让仍在途的实例变成「缓存外实例」，
        // 下次 get 又会新建一个，重新出现两个实例写同一目录。
        let mut cache = self.bm25_cache.lock().await;
        cache.retain(|_, v| Arc::strong_count(v) > 1);
    }

    /// ─── 全量索引（清空旧数据后重建）───

    pub async fn index_all(
        &self,
        dir_path: &str,
        progress: impl Fn(u8, &str) + Send + Sync,
    ) -> Result<KbIndexResult, String> {
        let _guard = self.indexing_lock.lock().await;
        self.reindex_in_progress
            .store(true, std::sync::atomic::Ordering::Release);
        // 🟠 M14 修复：RAII guard——index_all 的任何提前返回（含 `?` 错误路径）都复位
        // reindex_in_progress，避免「一次失败的全量索引后 watcher 增量被永久跳过」
        // （watcher 在 reindex_in_progress=true 时跳过整批增量事件）。
        let _reindex_guard = ReindexGuard(&self.reindex_in_progress);

        // P0-1：Token Budget 统计窗口开始（截断/重切/embedding 兜底计数）
        pipeline::reset_budget_stats();
        // N3：跳过原因统计窗口开始
        pipeline::reset_skip_stats();
    pipeline::reset_partial_stats();

        // 配置只读一次并**立即释放读锁**：旧实现持有 RwLockReadGuard 跨整个索引
        // （数分钟~数小时 + 多个 await），期间任何 `config_store.update()`（设置页改参数）
        // 都会阻塞到索引结束——长时间持锁是活性隐患，且对内存无益。
        let config = self.config_store.read().clone();
        let base_dir = Path::new(dir_path);
        if !base_dir.exists() {
            return Err(format!("目录不存在: {}", dir_path));
        }

        // ── 单调递增进度辅助（AtomicU8 支持跨线程 &self 内部可变性） ──
        let current_pct = std::sync::atomic::AtomicU8::new(0);
        let set_progress = |pct: u32, msg: String| {
            let pct_u8 = pct.min(100) as u8;
            if pct_u8 > current_pct.load(std::sync::atomic::Ordering::Relaxed) {
                current_pct.store(pct_u8, std::sync::atomic::Ordering::Relaxed);
                progress(pct_u8, &msg);
            }
        };
        let msg = |pct: u32, msg: &str| set_progress(pct, msg.to_string());

        // 代际安全：先把旧代产物**移出**（同卷 rename，O(1)），再重建；
        // 重建失败时由守卫自动回滚（见 IndexGenerationGuard）。
        // 旧代包含：vectors.lance / bm25 / index_meta.json，统一移入
        // `.mdgo/generation_backup/<new_gen>/`，成功后才删除。
        self.invalidate_cache().await;
        let generation_guard = Self::prepare_generation_backup(dir_path)?;

        // 清理旧索引数据 + 使缓存失效
        self.clear_inner(dir_path).await?;
        self.invalidate_cache().await;

        msg(0, "正在扫描目录...");
        let ignore = IgnoreMatcher::new(&config.dir_blacklist, &config.file_blacklist);
        let files = scan_directory(base_dir, &ignore)?;
        // 代码文件索引开关：关闭时只保留文档类文件（进度与计数同口径）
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
            return Err("目录中没有可索引的文件".into());
        }
        msg(2, &format!("已发现 {} 个文件", total));

        // 预创建 LanceDB 表和 BM25 索引
        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await?;
        msg(5, "索引表就绪");

        // ── 落库可见性：index_meta 增量写入（修复"内存飙升但向量没落库"的观测假象）──
        // 旧实现开始时删 meta、只在**全部结束**时写一次 → 整个索引期间仪表盘读到
        // "未索引/0 向量"（向量其实已按批落库）；中途被杀则永远没有 meta。
        // 现在：开始写 building=true → 每批更新计数 → 成功结束 building=false。
        let gen_id = generation_guard.generation().to_string();
        let prev_id = generation_guard.previous_generation().to_string();
        let write_partial_meta = |type_counts: &std::collections::HashMap<&'static str, u32>,
                                  file_count: u32,
                                  chunk_count: u32,
                                  vector_count: u32,
                                  building: bool| {
            let (_skip_total, skip_details) = pipeline::skip_stats();
            let (_partial_total, partial_details) = pipeline::partial_stats();
            let total_type_count = type_counts.values().sum::<u32>().max(1);
            let type_distribution: Vec<FileTypeCount> = type_counts
                .iter()
                .map(|(file_type, count)| FileTypeCount {
                    percentage: (*count as f32 / total_type_count as f32 * 100.0 * 10.0).round()
                        / 10.0,
                    file_type: (*file_type).to_string(),
                    count: *count,
                })
                .collect();
            let meta = IndexMeta {
                file_count,
                chunk_count,
                vector_count,
                indexed_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
                type_distribution,
                chunk_params_version: config.chunk_params_version(),
                model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
                inference_window: crate::core::embedding::INFERENCE_WINDOW,
                generation: gen_id.clone(),
                previous_generation: prev_id.clone(),
                kind_converters: Self::expected_kind_converters(),
                skipped_files: skip_details,
                partial_files: partial_details,
                building,
            };
            save_metadata(&utils::get_data_dir(dir_path), &meta);
        };

        // ── 核心文件处理循环（document_stage → chunk_stage → embedding_stage → index_stage）──
        let batch_limit = batch_chunk_limit();
        let mut batch_chunks: Vec<DocumentChunk> = Vec::with_capacity(batch_limit);
        let mut file_count = 0u32;
        let mut batch_file_count = 0u32;
        let mut total_chunks = 0u32;
        let mut total_vectors = 0u32;
        let mut type_counts: std::collections::HashMap<&'static str, u32> = std::collections::HashMap::new();
        write_partial_meta(&type_counts, 0, 0, 0, true);

        let cfg_chunk_size = config.chunk_size;
        let cfg_chunk_overlap = config.chunk_overlap;
        let html_matcher = html_render_matcher(dir_path);
        for (i, file_path) in files.iter().enumerate() {
            let rel_path = file_path
                .strip_prefix(base_dir)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string()
                .replace('\\', "/");

            // Phase 0B：唯一入口装载（N8）。失败**带原因**记录，不再静默 continue——
            // 这是「为什么这个文件没进库」可解释性的落点。
            let src = match load_with_cache(dir_path, file_path, &rel_path).await {
                Ok(s) => s,
                Err(reason) => {
                    pipeline::record_skip(&rel_path, &reason);
                    log::warn!("[pipeline] 跳过文件 {}: {}", rel_path, reason.message());
                    continue;
                }
            };

            // 分类口径来自注册表（唯一来源）；纯文件名规则（Dockerfile）也能正确归类
            let ft = filekind::category(&rel_path);
            *type_counts.entry(ft).or_insert(0) += 1;
            let doc_chunks = pipeline::chunk_document(&src, cfg_chunk_size, cfg_chunk_overlap, html_matcher.as_ref());
            if doc_chunks.is_empty() {
                continue;
            }

            batch_chunks.extend(doc_chunks);
            file_count += 1;
            batch_file_count += 1;

            // 以文件数为基准计算线性进度 5% → 95%
            let base_pct = 5 + (file_count * 90 / total.max(1));
            msg(
                base_pct.min(94),
                &format!("读取文件 {}/{} (已缓存 {} 个文本块)", file_count, total, batch_chunks.len()),
            );

            // 分批触发 Embedding
            if batch_chunks.len() < batch_limit && i + 1 < total as usize {
                continue;
            }

            // Embedding + 写入
            let embed_start_file = file_count - batch_file_count + 1;
            let embed_base = 5 + ((embed_start_file - 1) * 90 / total.max(1));
            let embed_total_pct = (batch_file_count * 90 / total.max(1)).max(1); // 该批次占的百分点

            let total_chunks_pending = total_chunks + batch_chunks.len() as u32;
            let embed_progress = |done: usize, total_groups: usize, _msg: &str| {
                let pct = embed_base + (done as u32 * embed_total_pct / total_groups.max(1) as u32);
                set_progress(
                    pct.min(94),
                    format!("已完成 {}/{} 文件 ({} 文本块) - 向量化中", file_count, total, total_chunks_pending),
                );
            };

            let vectors = pipeline::embed_chunks(&batch_chunks, Some(&embed_progress), &utils::get_cache_dir(dir_path)).await?;
            // 阶跃定位：分别记录 embed 后与写入后的 RSS（区分增长来自向量化还是落库）
            let rss_after_embed = current_rss_mb();

            set_progress(
                embed_base + embed_total_pct,
                format!("已完成 {}/{} 文件 ({} 文本块) - 写入数据库", file_count, total, total_chunks + batch_chunks.len() as u32),
            );

            pipeline::write_chunks(&store, &bm25, &batch_chunks, &vectors).await?;

            total_chunks += batch_chunks.len() as u32;
            total_vectors += vectors.len() as u32;
            drop(vectors);
            batch_chunks.clear();
            batch_chunks.shrink_to_fit();
            batch_file_count = 0;

            // 每批落库后立即可见：更新 index_meta（building=true）+ 记录批次 RSS。
            // RSS 日志用于定位全量索引期间的内存增长归属（批内瞬态 vs 跨批累积）。
            write_partial_meta(&type_counts, file_count, total_chunks, total_vectors, true);
            log::info!(
                "[indexer] 批次落库: 文件 {}/{} | 累计 {} chunk / {} vec | embed后 RSS {} MB | 写入后 RSS {} MB",
                file_count,
                total,
                total_chunks,
                total_vectors,
                rss_after_embed,
                current_rss_mb()
            );

            set_progress(
                embed_base + embed_total_pct,
                format!("已完成 {}/{} 文件 ({} 文本块)", file_count, total, total_chunks),
            );
        }

        if total_chunks == 0 {
            let _ = self.clear_inner(dir_path).await;
            msg(100, "索引完成（无有效内容）");
            return Err("未能从文件中提取有效内容".into());
        }

        // Lance碎片整理：全量索引做了 N 次 `table.add` → N 个 fragment + N 个 manifest 版本。
        // Lance 官方建议 ~20 次写操作后 optimize（Compact 合并小文件 + Prune 旧版本），
        // 否则 manifest 持续膨胀、后续每次写入都要解析全量版本、检索退化为多小文件扫描。
        // 放在 ensure_vector_index（建 IVF-SQ）之前：先合并数据，再在合并后的表上建索引。
        {
            let t = std::time::Instant::now();
            match store.optimize_all().await {
                Ok(stats) => log::info!(
                    "[indexer] Lance 碎片整理完成（耗时 {}ms）: {:?}",
                    t.elapsed().as_millis(),
                    stats
                ),
                Err(e) => log::warn!(
                    "[indexer] Lance 碎片整理失败（不阻断索引，仅影响后续写入/检索性能）: {}",
                    e
                ),
            }
        }

        // 全部数据写入完成后创建 IVF-SQ 向量索引（消除检索时的全表扫描；失败仅告警）
        if let Err(e) = store.ensure_vector_index().await {
            log::warn!("[indexer] 创建向量索引失败（检索将退化为全表扫描）: {}", e);
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let total_type_count = type_counts.values().sum::<u32>().max(1);
        let type_distribution: Vec<FileTypeCount> = type_counts
            .into_iter()
            .map(|(file_type, count)| FileTypeCount {
                percentage: (count as f32 / total_type_count as f32 * 100.0 * 10.0).round() / 10.0,
                file_type: file_type.to_string(),
                count,
            })
            .collect();

        // N3 / §5.3：诊断汇总（整文件跳过 + 部分索引），**两者分开**
        let (skip_total, skip_details) = pipeline::skip_stats();
        let (partial_total, partial_details) = pipeline::partial_stats();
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

        let meta = IndexMeta {
            file_count,
            chunk_count: total_chunks,
            vector_count: total_vectors,
            indexed_at: now,
            type_distribution,
            chunk_params_version: config.chunk_params_version(),
            model_fingerprint: crate::core::embedding::get_model_fingerprint_cached(),
            inference_window: crate::core::embedding::INFERENCE_WINDOW,
            generation: generation_guard.generation().to_string(),
            previous_generation: generation_guard.previous_generation().to_string(),
            // 全量索引成功结束 → 清除 building 标记（中途失败/被杀则保留 true）
            building: false,
            // Phase 0C：全量重建后，索引中每个 kind 都由当前转换器产出 → 快照即期望值
            kind_converters: Self::expected_kind_converters(),
            // §5.3：全量重建覆盖所有文件 → 本次窗口的诊断即完整快照（无需合并）
            skipped_files: skip_details.clone(),
            partial_files: partial_details.clone(),
        };
        if let Err(e) = std::fs::write(
            &Path::new(&utils::get_data_dir(dir_path)).join("index_meta.json"),
            &serde_json::to_string(&meta).unwrap_or_default(),
        ) {
            log::error!("[indexer] 保存元数据失败: {}", e);
        }

        set_progress(100, "索引完成".to_string());
        // 代际切换点：元数据已落盘、索引已可读 → 提交（删除旧代备份）
        generation_guard.commit();
        self.reindex_in_progress
            .store(false, std::sync::atomic::Ordering::Release);

        // P0-1：统计窗口结束，透传截断/重切计数
        let (truncated_chunks, resplit_chunks) = pipeline::budget_stats();
        if truncated_chunks > 0 {
            log::warn!(
                "[indexer] 全量索引完成，{} 个 chunk 显式降级截断（健康态应为 0），{} 个超限被重切",
                truncated_chunks,
                resplit_chunks
            );
        }
        Ok(KbIndexResult {
            file_count,
            chunk_count: total_chunks,
            vector_count: total_vectors,
            indexed_at: now,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files: skip_details,
            partial_files: partial_details,
        })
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
        // document_stage → chunk_stage → embedding_stage → index_stage
        let src = match load_with_cache(dir_path, Path::new(abs_path), rel_path).await {
            Ok(s) => s,
            Err(reason) => {
                pipeline::record_skip(rel_path, &reason);
                log::debug!("[pipeline] 跳过文件 {}: {}", rel_path, reason.message());
                return Ok(());
            }
        };
        let html_matcher = html_render_matcher(dir_path);
        let cfg = self.config_store.read();
        let doc_chunks = pipeline::chunk_document(&src, cfg.chunk_size, cfg.chunk_overlap, html_matcher.as_ref());
        drop(cfg);
        if doc_chunks.is_empty() {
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
        drop(cfg);
        let html_matcher = html_render_matcher(dir_path);

        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;
        let bm25 = self.get_bm25_index(dir_path).await?;
        let chunk_limit = batch_chunk_limit();

        let mut file_delta = 0i32;
        let mut chunk_delta = 0i32;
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
                let src = match load_with_cache(dir_path, Path::new(abs), rel).await {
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
                    if let Some(k) = filekind::lookup(rel).map(|k| k.caps.source_kind) {
                        if !k.is_empty() {
                            written_kinds.insert(k.to_string());
                        }
                    }
                }
                start = end;
            }
        }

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
        if Path::new(&utils::get_bm25_dir(dir_path)).exists() {
            if let Ok(bm25) = self.get_bm25_index(dir_path).await {
                match bm25.delete_document(rel_path) {
                    Ok(n) => bm25_deleted = n,
                    Err(e) => log::error!("[indexer] 删除 BM25 文档失败 ({}): {}", rel_path, e),
                }
            }
        }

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

        // P0-5：清空索引时同步清空 embedding 缓存（数据/模型变更场景）
        if let Ok(cache) =
            crate::core::db::embedding_cache::EmbeddingCache::open(&utils::get_cache_dir(dir_path))
        {
            if let Err(e) = cache.clear() {
                log::warn!("[indexer] 清空 embedding 缓存失败: {}", e);
            }
        }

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
        })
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
            .map(|(hits, _)| hits)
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
) -> Result<(Vec<SearchHit>, crate::core::search::filters::AppliedSearchFilters), String> {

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
                "[indexer] [混合检索] 类型筛选与查询意图无交集，返回空: query='{}' intent={:?}",
                query,
                plan.intent
            );
            return Ok((Vec::new(), applied));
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
            "[indexer] [混合检索] query='{}' intent={:?} vec_hits={} bm25_hits={} symbol_hits={}",
            query,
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
        *self.last_timings.lock().await = Some(timings);

        Ok((candidates, applied))
    }

    /// **检索入口门面**：所有调用方统一走这里（构造 [`SearchRequest`]，拿 [`SearchResult`]）。
    ///
    /// 当前映射：Hybrid → `hybrid_search`；Bm25 → `bm25_search_only_detailed`。
    /// 出口统一附带分段计时与 BM25 命中路径，调用方不再各自去读 `last_retrieval_timings`。
    pub async fn search(
        &self,
        req: crate::core::search::facade::SearchRequest<'_>,
    ) -> Result<crate::core::search::facade::SearchResult, String> {
        use crate::core::search::facade::{RetrievalMode, SearchResult};

        let (hits, bm25_path, applied_filters) = match req.mode {
            RetrievalMode::Hybrid => {
                let qv = req.query_vector.ok_or_else(|| {
                    "Hybrid 检索需要 query_vector（查询向量由 embedding 入口生成）".to_string()
                })?;
                match req.filters {
                    Some(filters) => {
                        let (hits, applied) = self
                            .hybrid_search_filtered(req.dir_path, qv, req.query, req.top_k, filters)
                            .await?;
                        (hits, None, Some(applied))
                    }
                    None => {
                        let hits = self
                            .hybrid_search(req.dir_path, qv, req.query, req.top_k)
                            .await?;
                        (hits, None, None)
                    }
                }
            }
            RetrievalMode::Bm25 => {
                let (hits, path) = self
                    .bm25_search_only_detailed(req.dir_path, req.query, req.top_k)
                    .await?;
                (hits, Some(path), None)
            }
        };

        let timings = self.last_retrieval_timings().await;
        Ok(SearchResult {
            hits,
            applied_filters,
            timings,
            bm25_path,
        })
    }

    /// 混合检索（五层检索管线：Filter → Multi-Recall → RRF → Rerank → Diversity → Context）。
    ///
    /// 实现 = [`hybrid_recall`]（召回+融合）→ 精排（可选）→ [`finalize_hits`]（聚簇+上下文）。
    /// kb_search 工具与知识库检索沿用本方法（行为不变）；预检索多查询路径改用
    /// hybrid_recall + [`rerank_pool`]（候选池统一精排）+ finalize_hits。
    ///
    /// 旧"文件名/代码符号事后加分（min 1.0）"逻辑已移除：文件名信号由精排
    /// passage 前缀（feature 化）承载，符号信号由符号路 RRF 路由承载，
    /// 避免手工加分破坏分数可比性、污染排序。
    /// 无过滤器的混合检索（保留原签名：Agent `kb_search` 工具与知识库检索沿用它）。
    pub async fn hybrid_search(
        &self,
        dir_path: &str,
        query_vector: &[f32],
        query: &str,
        top_k: u32,
) -> Result<Vec<SearchHit>, String> {
        self.hybrid_search_filtered(dir_path, query_vector, query, top_k, &Default::default())
            .await
            .map(|(hits, _)| hits)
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
) -> Result<(Vec<SearchHit>, crate::core::search::filters::AppliedSearchFilters), String> {
        let search_all_start = std::time::Instant::now();
        let (candidates, applied) = self
            .hybrid_recall_filtered(dir_path, query_vector, query, top_k, filters)
            .await?;

        // ── 5. 双阈值（二）：精排（可选；模型未就绪/推理失败自动降级 RRF 排序）──
        let rerank_start = std::time::Instant::now();
        let config = self.config_store.read();
        let rerank_enabled = config.reranker_enabled;
        let rerank_min_score = config.rerank_min_score;
        let rerank_active = rerank_enabled && crate::core::model_download::is_reranker_cached();
        let results: Vec<SearchHit> = if rerank_active {
            let reranker = LocalQwen3Reranker;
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

        // A2：补全分阶段耗时（rerank/finalize/total）——hybrid_recall 已写入召回各段
        {
            let mut guard = self.last_timings.lock().await;
            if let Some(mut t) = guard.take() {
                t.rerank_ms = rerank_ms;
                t.finalize_ms = finalize_start.elapsed().as_millis() as u64;
                t.total_ms = search_all_start.elapsed().as_millis() as u64;
                *guard = Some(t);
            }
        }
        Ok((out, applied))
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

        let mut best: std::collections::HashMap<(String, u32), (f32, SearchHit)> =
            std::collections::HashMap::new();
        let mut total_pairs = 0usize;
        for (src, qtext) in source_queries {
            let tagged: Vec<SearchHit> = tagged_pool
                .iter()
                .filter(|h| h.query_sources.contains(src))
                .cloned()
                .collect();
            if tagged.is_empty() {
                continue;
            }
            total_pairs += tagged.len();
            let qtext = qtext.clone();
            let reranker = LocalQwen3Reranker;
            match tokio::task::spawn_blocking(move || reranker.rerank(&qtext, &tagged, 0.0)).await {
                Ok(Ok(hits)) => {
                    for h in hits {
                        let key = (h.doc_name.clone(), h.chunk_index);
                        let s = h.score;
                        match best.entry(key) {
                            std::collections::hash_map::Entry::Occupied(mut e) => {
                                if s > e.get().0 {
                                    e.insert((s, h));
                                }
                            }
                            std::collections::hash_map::Entry::Vacant(v) => {
                                v.insert((s, h));
                            }
                        }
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
        let files = scan_directory(base_dir, &ignore)?;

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

        let total = targets.len();
        for (i, (rel, abs)) in targets.iter().enumerate() {
            let src = match load_with_cache(dir_path, abs, rel).await {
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

            let pct = 5 + ((i + 1) * 90 / total.max(1)) as u8;
            progress(
                pct.min(95),
                &format!("按类型重建 {}/{}（{}）", i + 1, total, rel),
            );
        }

        if let Err(e) = store.ensure_vector_index().await {
            log::warn!("[indexer] [按类型重建] 创建向量索引失败（检索退化全表扫描）: {}", e);
        }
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
        let meta = load_metadata(&data_dir).unwrap_or(IndexMeta {
            file_count: 0,
            chunk_count: 0,
            vector_count: 0,
            indexed_at: 0,
            type_distribution: vec![],
            chunk_params_version: String::new(),
            model_fingerprint: String::new(),
            inference_window: 0,
            generation: String::new(),
            previous_generation: String::new(),
            building: false,
            kind_converters: std::collections::BTreeMap::new(),
            skipped_files: vec![],
            partial_files: vec![],
        });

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

        let new_meta = IndexMeta {
            file_count: (meta.file_count as i32 + file_delta).max(0) as u32,
            chunk_count: (meta.chunk_count as i32 + chunk_delta).max(0) as u32,
            vector_count: (meta.vector_count as i32 + vector_delta).max(0) as u32,
            indexed_at: now,
            type_distribution: meta.type_distribution,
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
                    page_start: None,
                    page_end: None,
                    source_spans: None,
                    table_headers: None,
                    doc_title: None,
                    tags: None,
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
            .map_err(|e| format!("Embedding 任务执行失败: query={}, {}", query_string, e))??;
        let query_vec = query_embedding
            .first()
            .ok_or_else(|| format!("查询向量为空: {}", query_string))?;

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
        let files = scan_directory(base_dir, &ignore)?;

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
        let files = scan_directory(base_dir, &ignore)?;
        let total = files.len() as u32;
        if total == 0 {
            return Err("目录中没有可索引的文件".into());
        }
        progress(3, &format!("共有 {} 个文件，正在检查已索引状态...", total));

        // 确保 LanceDB 表存在
        let store = self.get_lance_store(dir_path).await;
        store.create_table().await?;

        // 批量获取已索引文档名（一次查询而非逐文件检查）
        progress(5, &format!("正在检查 {} 个文件的索引状态...", total));
        let existing_docs = store.list_document_names().await.unwrap_or_default();

        let mut unindexed_paths: Vec<(String, String)> = Vec::new();
        for file_path in files.iter() {
            let rel = file_path
                .strip_prefix(base_dir)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string()
                .replace('\\', "/");
            // 代码文件索引开关：关闭时不参与增量扫描
            if !config.allows_file(&rel) {
                continue;
            }
            if existing_docs.contains(&rel) {
                continue;
            }
            let abs = file_path.to_string_lossy().to_string();
            unindexed_paths.push((rel, abs));
        }

        let unindexed_count = unindexed_paths.len() as u32;
        if unindexed_count == 0 {
            progress(100, "所有文件均已索引，无需增量");
            return Ok(KbIndexResult {
                file_count: 0,
                chunk_count: 0,
                vector_count: 0,
                indexed_at: 0,
                truncated_chunks: 0,
                resplit_chunks: 0,
                // 无文件被处理 → 诊断清单不动（保留上次索引的结果，避免"问题凭空消失"）
                skipped_files: vec![],
                partial_files: vec![],
            });
        }
        log::info!("[indexer] [增量索引] 共发现 {} 个未索引文件, 共 {} 个文件", unindexed_count, total);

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

        let total_unindexed = unindexed_paths.len().max(1);
        for (idx, (rel, abs)) in unindexed_paths.iter().enumerate() {
            // Phase 0C：过期类型的新文件本次不增量
            if !stale_kinds.is_empty() {
                let my_kind = filekind::lookup(rel).map(|k| k.caps.source_kind).unwrap_or("");
                if !my_kind.is_empty() && stale_kinds.iter().any(|k| k == my_kind) {
                    continue;
                }
            }
            let src = match load_with_cache(dir_path, Path::new(abs), rel).await {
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
            batch_chunks.clear();
            batch_chunks.shrink_to_fit();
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
            return Ok(KbIndexResult {
                file_count: 0,
                chunk_count: 0,
                vector_count: 0,
                indexed_at: 0,
                truncated_chunks: 0,
                resplit_chunks: 0,
                skipped_files: skip_details,
                partial_files: partial_details,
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
        Ok(KbIndexResult {
            file_count,
            chunk_count: total_new_chunks,
            vector_count: total_new_chunks,
            indexed_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
            truncated_chunks: truncated_chunks as u32,
            resplit_chunks: resplit_chunks as u32,
            skipped_files: skip_details,
            partial_files: partial_details,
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

pub(crate) fn scan_directory(base_dir: &Path, ignore: &IgnoreMatcher) -> Result<Vec<std::path::PathBuf>, String> {
    let mut files = Vec::new();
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
                continue;
            }
        };
        if entry.file_type().is_file() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            let rel_path = entry.path().strip_prefix(base_dir).unwrap_or(entry.path());
            let rel = rel_path.to_string_lossy().replace('\\', "/");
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
    Ok(files)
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
            page_start: None,
            page_end: None,
            source_spans: None,
            table_headers: None,
            tags: None,
            score_rerank: None,
            query_sources: Vec::new(),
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
    pub code_chunks: u32,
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
        let files = scan_directory(base, &ignore)?;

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
            let src = match load_with_cache(dir_path, abs, &rel).await {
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

            let mut tokens: Vec<u32> = Vec::with_capacity(chunks.len());
            let mut file_empty = 0u32;
            let mut file_no_embed = 0u32;
            let mut file_table = 0u32;
            let mut file_code = 0u32;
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
                match c.chunk_type.as_deref() {
                    Some("table") => file_table += 1,
                    Some("code") => file_code += 1,
                    _ => {}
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
                code_chunks: file_code,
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
