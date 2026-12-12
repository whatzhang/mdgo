//! Retrieval Benchmark（P0-3）：对知识库检索质量与延迟的度量闭环。
//!
//! 用法（在 `tauri/src-tauri` 下）：
//! ```text
//! cargo run --bin benchmark -- --kb <知识库目录> --queries <queries.jsonl> --expected <expected.jsonl> [--topk 20] [--reindex]
//! ```
//!
//! 数据格式（`retrieval_eval/` 有示例）：
//! - queries.jsonl：`{"id": "q1", "query": "..."}`
//! - expected.jsonl：`{"query_id": "q1", "relevant_documents": ["docs/a.md"], "relevant_chunks": []}`
//!
//! 指标（doc 级）：Recall@5/10/20、MRR、NDCG@5/10 + 每查询总延迟。
//! 每次修改 chunk/BM25/RRF/reranker/query planner/metadata 后都应跑一遍，作为回归基线。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use mdgo_lib::bench_api::{
    embed_query, ensure_model_ready, ConfigStore, Indexer, IndexerConfig, RetrievalMode,
    SearchRequest,
};

#[derive(serde::Deserialize)]
struct QueryItem {
    id: String,
    query: String,
    /// 查询意图（jsonl 中存在；0b 分组输出依赖它）。缺失时归入 "unknown"。
    #[serde(default)]
    intent: String,
}

#[derive(serde::Deserialize)]
struct ExpectedItem {
    query_id: String,
    #[serde(default)]
    relevant_documents: Vec<String>,
    /// chunk 级标注（第一版 doc 级指标已够判断方向；chunk 级评测 V2 接入）
    #[serde(default)]
    #[allow(dead_code)]
    relevant_chunks: Vec<String>,
}

struct Args {
    kb_dir: String,
    queries_path: String,
    expected_path: String,
    topk: u32,
    reindex: bool,
    /// 🟠 M25：显式确认清空已有索引/缓存（`--reindex` 会 drop 目标目录 `.mdgo`
    /// 的 LanceDB 表、BM25 索引与 embedding 缓存并全量重建）
    yes_wipe: bool,
    /// 检索模式：`hybrid`（默认，全链路）| `bm25`（BM25 单路，见 Phase 0 方案 §1.1）
    mode: Mode,
    /// 参数覆盖（`--set key=value`，可重复）：纯查询端调参，不触发重建。
    /// 供 `retrieval_eval/sweep_hybrid.ps1` 做 OFAT 扫描。
    overrides: Vec<String>,
    /// 机器可读报告输出路径（JSON；扫描脚本汇总用）。缺省不写。
    json_out: Option<String>,
    /// 分块质量审计模式：只跑 入口→切分，不建索引、不推理、不评测检索。
    audit_chunks: bool,
}

/// 检索模式（Phase 0）：决定 benchmark 调哪条检索路径。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 全链路：向量 + BM25 + 符号路 + RRF + 精排 + finalize
    Hybrid,
    /// BM25 单路：Query → Analyzer → Tantivy → TopK（不含 dense/符号路/RRF/精排/过滤器）
    Bm25,
}

impl Mode {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "hybrid" => Ok(Mode::Hybrid),
            "bm25" => Ok(Mode::Bm25),
            other => Err(format!(
                "--mode 非法值: {}（应为 hybrid | bm25）",
                other
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Mode::Hybrid => "hybrid",
            Mode::Bm25 => "bm25",
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut kb_dir = None;
    let mut queries_path = None;
    let mut expected_path = None;
    let mut topk: u32 = 20;
    let mut reindex = false;
    let mut yes_wipe = false;
    let mut mode = Mode::Hybrid;
    let mut overrides: Vec<String> = Vec::new();
    let mut json_out: Option<String> = None;
    let mut audit_chunks = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--kb" => kb_dir = args.next(),
            "--audit-chunks" => audit_chunks = true,
            "--queries" => queries_path = args.next(),
            "--expected" => expected_path = args.next(),
            "--set" => {
                let raw = args
                    .next()
                    .ok_or("--set 缺少 key=value".to_string())?;
                overrides.push(raw);
            }
            "--json" => {
                json_out = Some(
                    args.next()
                        .ok_or("--json 缺少输出路径".to_string())?,
                );
            }
            "--mode" => {
                let raw = args
                    .next()
                    .ok_or("--mode 缺少参数值（hybrid | bm25）".to_string())?;
                mode = Mode::parse(&raw)?;
            }
            "--topk" => {
                let raw = args
                    .next()
                    .ok_or("--topk 缺少参数值".to_string())?;
                topk = raw
                    .parse()
                    .map_err(|_| format!("--topk 非法值: {}（应为正整数）", raw))?;
            }
            "--reindex" => reindex = true,
            "--yes-wipe" => yes_wipe = true,
            "--help" | "-h" => {
                println!(
                    "用法: benchmark --kb <知识库目录> --queries <queries.jsonl> --expected <expected.jsonl> \n\
                     [--mode hybrid|bm25] [--topk N] [--set key=value]... [--json out.json] [--reindex] [--yes-wipe]\n\
                     [--audit-chunks]（只跑 入口→切分 的分块质量审计，不需要 queries/expected）\n\
                     \n\
                     --mode hybrid（默认）: 全链路检索（向量+BM25+符号+RRF+精排）\n\
                     --mode bm25        : BM25 单路（不含 dense/符号召回/RRF/精排/过滤器），\n\
                                          且跳过 embedding 模型初始化\n\
                     --set key=value    : 覆盖检索参数（可重复，纯查询端，不触发重建），\n\
                                          可用键见下方 apply_override（fusion_alpha/rrf_k/...）\n\
                     --json out.json    : 输出机器可读报告（扫描脚本 sweep_hybrid.ps1 汇总用）"
                );
                std::process::exit(0);
            }
            other => return Err(format!("未知参数: {}", other)),
        }
    }
    Ok(Args {
        kb_dir: kb_dir.ok_or("缺少 --kb <知识库目录>")?,
        queries_path: queries_path.unwrap_or_default(),
        expected_path: expected_path.unwrap_or_default(),
        topk,
        reindex,
        yes_wipe,
        mode,
        overrides,
        json_out,
        audit_chunks,
    })
}

/// 应用 `--set key=value` 覆盖到检索配置（纯查询端参数，不触发索引重建）。
///
/// 只开放**检索链路**可调项；分块/黑名单等索引侧参数不在此列表
/// （改它们必须 `--reindex`，属另一类实验，不与查询端扫描混跑）。
fn apply_override(cfg: &mut IndexerConfig, kv: &str) -> Result<(), String> {
    let (key, val) = kv
        .split_once('=')
        .ok_or_else(|| format!("--set 需要 key=value 形式，收到: {}", kv))?;
    let ratio = |v: &str, key: &str| -> Result<f32, String> {
        let x: f32 = v
            .parse()
            .map_err(|_| format!("--set {} 非法数值: {}", key, v))?;
        if !(0.0..=1.0).contains(&x) {
            return Err(format!("--set {} 需要 0~1 之间的值，收到 {}", key, x));
        }
        Ok(x)
    };
    match key {
        "fusion_alpha" => cfg.fusion_alpha = ratio(val, key)?,
        "vec_min_score" => cfg.vec_min_score = ratio(val, key)?,
        "rerank_min_score" => cfg.rerank_min_score = ratio(val, key)?,
        "bm25_msm_ratio" => cfg.bm25_msm_ratio = ratio(val, key)?,
        "recall_pool_scale" => {
            let x: f32 = val
                .parse()
                .map_err(|_| format!("--set recall_pool_scale 非法数值: {}", val))?;
            if !(0.1..=8.0).contains(&x) {
                return Err(format!("recall_pool_scale 需要 0.1~8.0，收到 {}", x));
            }
            cfg.recall_pool_scale = x;
        }
        "rrf_k" => {
            cfg.rrf_k = val
                .parse()
                .map_err(|_| format!("--set rrf_k 非法整数: {}", val))?;
        }
        "candidate_k" => {
            cfg.candidate_k = val
                .parse()
                .map_err(|_| format!("--set candidate_k 非法整数: {}", val))?;
        }
        "max_chunks_per_doc" => {
            cfg.max_chunks_per_doc = val
                .parse()
                .map_err(|_| format!("--set max_chunks_per_doc 非法整数: {}", val))?;
        }
        "rerank_max_candidates" => {
            cfg.rerank_max_candidates = val
                .parse()
                .map_err(|_| format!("--set rerank_max_candidates 非法整数: {}", val))?;
        }
        "rerank_blend" => {
            let x: f32 = val
                .parse()
                .map_err(|_| format!("--set rerank_blend 非法数值: {}", val))?;
            if !(0.0..=1.0).contains(&x) {
                return Err(format!("rerank_blend 需要 0.0~1.0，收到 {}", x));
            }
            cfg.rerank_blend = x;
        }
        "reranker_enabled" => {
            cfg.reranker_enabled = val
                .parse()
                .map_err(|_| format!("--set reranker_enabled 需要 true/false，收到 {}", val))?;
        }
        other => {
            return Err(format!(
                "未知 --set 参数: {}（可用: fusion_alpha, rrf_k, candidate_k, vec_min_score, \
                 rerank_min_score, rerank_max_candidates, bm25_msm_ratio, recall_pool_scale, \
                 max_chunks_per_doc, reranker_enabled）",
                other
            ));
        }
    }
    Ok(())
}

fn load_jsonl<T: serde::de::DeserializeOwned>(path: &str) -> Result<Vec<T>, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("读取 {} 失败: {}", path, e))?;
    let mut out = Vec::new();
    for (line_no, l) in content.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() {
            continue;
        }
        // 🟠 L32：错误消息带行号（旧实现"解析 {} 第行失败"缺行号）
        out.push(
            serde_json::from_str::<T>(l)
                .map_err(|e| format!("解析 {} 第 {} 行失败: {}", path, line_no + 1, e))?,
        );
    }
    Ok(out)
}

fn dcg(rel: &[f64]) -> f64 {
    rel.iter()
        .enumerate()
        .map(|(i, r)| r / (i as f64 + 2.0).log2())
        .sum()
}

fn ndcg_at_k(relevant: &HashSet<&str>, ranked: &[String], k: usize) -> f64 {
    let k = k.min(ranked.len());
    if k == 0 {
        return 0.0;
    }
    let rel: Vec<f64> = ranked[..k]
        .iter()
        .map(|d| if relevant.contains(d.as_str()) { 1.0 } else { 0.0 })
        .collect();
    let dcg_val = dcg(&rel);
    let ideal: Vec<f64> = (0..k)
        .map(|i| if i < relevant.len().min(k) { 1.0 } else { 0.0 })
        .collect();
    let idcg = dcg(&ideal);
    if idcg > 0.0 {
        dcg_val / idcg
    } else {
        0.0
    }
}

fn recall_at_k(relevant: &HashSet<&str>, ranked: &[String], k: usize) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    let hit = ranked
        .iter()
        .take(k)
        .filter(|d| relevant.contains(d.as_str()))
        .count();
    hit as f64 / relevant.len() as f64
}

fn mrr(relevant: &HashSet<&str>, ranked: &[String]) -> f64 {
    for (i, d) in ranked.iter().enumerate() {
        if relevant.contains(d.as_str()) {
            return 1.0 / (i as f64 + 1.0);
        }
    }
    0.0
}

/// 取查询的 intent 分组键（jsonl 缺失该字段时归入 "unknown"）。
fn intent_of(q: &QueryItem) -> &str {
    if q.intent.is_empty() {
        "unknown"
    } else {
        &q.intent
    }
}

/// 单个 intent 分组的聚合指标（Phase 0 0b：按意图分组输出）。
#[derive(Default)]
struct IntentAgg {
    n: usize,
    recall_sum: f64,
    mrr_sum: f64,
}

impl IntentAgg {
    fn push(&mut self, recall_topk: f64, mrr: f64) {
        self.n += 1;
        self.recall_sum += recall_topk;
        self.mrr_sum += mrr;
    }

    fn recall_avg(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.recall_sum / self.n as f64
        }
    }

    fn mrr_avg(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.mrr_sum / self.n as f64
        }
    }
}

/// 递归统计目录字节数（Phase 0 0c：索引体积基线）。
fn dir_size(path: &std::path::Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    if path.is_file() {
        return path.metadata().map(|m| m.len()).unwrap_or(0);
    }
    walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let args = parse_args()?;

    // benchmark 进程默认没有 logger（lib 只在 tauri 入口装 tracing）→ `log::info/warn`
    // 全部被静默丢弃：批次 RSS、跳过原因、截断告警、精排决策都看不见。
    // 装一个 stdout 简易 logger（Info 级），让索引期观测日志可采集。
    struct StdoutLogger;
    impl log::Log for StdoutLogger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                println!("[{}] {}", record.level(), record.args());
            }
        }
        fn flush(&self) {}
    }
    static LOGGER: StdoutLogger = StdoutLogger;
    let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Info));

    // bm25 单路不需要 embedding 模型：跳过初始化，评测与 embedding 链路解耦
    if args.mode == Mode::Hybrid {
        // 初始化本地 embedding 模型（分块预算/查询向量依赖真实窗口）
        ensure_model_ready()
            .map_err(|e| format!("embedding 模型就绪失败: {}", e))?;
    }

    // ⚠ 评测语料必须包含代码文件：`expected.jsonl` 大量标注指向
    // `tauri/src-tauri/src/core/*.rs`，而 `IndexerConfig::default()` 的
    // `index_code_files = false`（config.rs）会把 209 个 .rs 全部排除——
    // 实测导致 code/exact/entity 三组 Recall 恒为 0（Phase 0 首跑发现）。
    // 基准测的是"索引能力"，不是"默认开关"，故此处显式打开。
    let mut cfg = IndexerConfig::default();
    cfg.index_code_files = true;
    // `--set` 覆盖（查询端调参）：必须在 Indexer 构造前应用（ConfigStore 持有初始值，
    // 检索时按调用读取，热更新也生效）
    for kv in &args.overrides {
        apply_override(&mut cfg, kv)?;
    }
    let effective = format!(
        "fusion_alpha={} rrf_k={} candidate_k={} recall_pool_scale={} vec_min={} rerank_min={} \
         rerank_cap={} msm={} max_chunks_per_doc={} reranker={}",
        cfg.fusion_alpha,
        cfg.rrf_k,
        cfg.candidate_k,
        cfg.recall_pool_scale,
        cfg.vec_min_score,
        cfg.rerank_min_score,
        cfg.rerank_max_candidates,
        cfg.bm25_msm_ratio,
        cfg.max_chunks_per_doc,
        cfg.reranker_enabled
    );
    let indexer = Indexer::new(Arc::new(ConfigStore::new(cfg)));

    println!("[benchmark] 生效参数: {}", effective);

    // 分块质量审计模式：入口 → 切分，不建索引/不推理/不评测检索
    if args.audit_chunks {
        run_chunk_audit(&indexer, &args).await?;
        return Ok(());
    }

    if args.queries_path.is_empty() || args.expected_path.is_empty() {
        return Err("缺少 --queries / --expected（或使用 --audit-chunks 只跑分块审计）".into());
    }

    println!(
        "[benchmark] 检索模式: {}{}",
        args.mode.as_str(),
        if args.mode == Mode::Bm25 {
            "（BM25 单路：不含 dense / 符号召回 / RRF / 精排 / 过滤器）"
        } else {
            ""
        }
    );

    if args.reindex {
        // 🟠 M25：`--reindex` 会清空目标目录 `.mdgo` 的索引与 embedding 缓存并以
        // 默认配置重建——若目录已有索引数据，必须显式 `--yes-wipe` 确认，
        // 且应退出正在运行 App（避免双进程并发写同一 LanceDB/BM25）。
        let mdgo_dir = std::path::Path::new(&args.kb_dir).join(".mdgo");
        if mdgo_dir.exists() && !args.yes_wipe {
            return Err(
                "检测到目标目录已有索引数据（.mdgo/）。--reindex 会清空索引与 embedding 缓存并全量重建，\
                 请先退出正在运行的应用，然后加 --yes-wipe 显式确认"
                    .into(),
            );
        }
        println!("[benchmark] 全量重建索引: {}", args.kb_dir);
        let result = indexer
            .index_all(&args.kb_dir, |pct, msg| {
                if pct % 25 == 0 {
                    println!("[benchmark] 索引进度 {}%: {}", pct, msg);
                }
            })
            .await?;
        println!(
            "[benchmark] 索引完成: {} 文件 / {} chunk（截断 {} 重切 {}）",
            result.file_count, result.chunk_count, result.truncated_chunks, result.resplit_chunks
        );
    }

    let mut queries = load_jsonl::<QueryItem>(&args.queries_path)?;
    let mut expected: HashMap<String, HashSet<String>> = load_jsonl::<ExpectedItem>(&args.expected_path)?
        .into_iter()
        .map(|e| {
            let docs: HashSet<String> = e.relevant_documents.into_iter().collect();
            (e.query_id, docs)
        })
        .collect();

    if queries.is_empty() {
        return Err("queries 为空".into());
    }

    // ── 标注裁剪（默认开启）：一套标注可跑任意语料 ──
    // 语料裁切后，标注里指向"不在本语料"的相关文档会让 Recall 分母虚高
    // （那些文档根本不可能被召回）。剔除缺失文档；剔除后为空的查询整体跳过
    // （不进指标），保证每个语料上的指标自洽。日志明示裁剪量，不静默。
    let corpus_files: HashSet<String> = walkdir::WalkDir::new(&args.kb_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            e.path()
                .strip_prefix(&args.kb_dir)
                .unwrap_or(e.path())
                .to_string_lossy()
                .replace('\\', "/")
        })
        .filter(|s| !s.starts_with(".mdgo/"))
        .collect();
    let mut pruned_missing_docs = 0usize;
    let mut pruned_queries = 0usize;
    expected.retain(|_qid, docs| {
        let before = docs.len();
        docs.retain(|d| corpus_files.contains(d));
        pruned_missing_docs += before - docs.len();
        if docs.is_empty() {
            pruned_queries += 1;
            false
        } else {
            true
        }
    });
    if pruned_missing_docs > 0 || pruned_queries > 0 {
        println!(
            "[benchmark] 标注裁剪: {} 个相关文档不在本语料（已剔除）; {} 条查询因无有效相关文档跳过（不计指标）",
            pruned_missing_docs, pruned_queries
        );
        // 查询列表同步裁剪，避免尾部"缺少标注"误报
        queries.retain(|q| expected.contains_key(&q.id));
    }

    println!(
        "[benchmark] 开始评测: {} 条查询, topk={}",
        queries.len(),
        args.topk
    );

    let mut recalls = [vec![], vec![], vec![]]; // @5 @10 @20
    let mut mrrs = Vec::new();
    let mut ndcgs5 = Vec::new();
    let mut ndcgs10 = Vec::new();
    let mut latencies = Vec::new();
    // 查询向量缓存命中统计（embed_query 出口契约提供）
    let mut cache_hits: u64 = 0;
    let mut cache_misses: u64 = 0;
    let mut missed: Vec<(&str, &str)> = Vec::new(); // (query_id, 缺失标注)
    // Phase 0 指标补全：Zero-hit（top-k 内无任何相关文档）与 intent 分组
    let mut zero_hits = Vec::new(); // (query_id, intent, query) — topk 内零召回的查询
    let mut by_intent: HashMap<String, IntentAgg> = HashMap::new();
    // 1B/Review 归因：strict 命中率 = StrictMsm / (StrictMsm + LooseFallback)
    // 分母排除 SingleTerm（不经 msm 的单 term 查询）
    let mut msm_denominator: Vec<bool> = Vec::new(); // true = StrictMsm
    let mut single_term_count: usize = 0;

    for q in &queries {
        let relevant = match expected.get(&q.id) {
            Some(r) if !r.is_empty() => r,
            Some(_) => {
                missed.push((&q.id, "relevant_documents 为空"));
                continue;
            }
            None => {
                missed.push((&q.id, "expected 缺失"));
                continue;
            }
        };

        let start = Instant::now();
        // 统一走检索门面（SearchRequest → SearchResult）：benchmark 与生产同一入口/出口，
        // 避免"评测代码与生产代码两条链"。
        let query_vec = match args.mode {
            Mode::Hybrid => {
                let qe = embed_query(&q.query)
                    .map_err(|e| format!("查询向量生成失败 ({}): {}", q.id, e))?;
                if qe.from_cache {
                    cache_hits += 1;
                } else {
                    cache_misses += 1;
                }
                Some(qe.vector)
            }
            Mode::Bm25 => None,
        };
        let res = indexer
            .search(SearchRequest {
                dir_path: &args.kb_dir,
                query: &q.query,
                query_vector: query_vec.as_deref(),
                filters: None,
                top_k: args.topk,
                mode: match args.mode {
                    Mode::Hybrid => RetrievalMode::Hybrid,
                    Mode::Bm25 => RetrievalMode::Bm25,
                },
            })
            .await?;
        let hits = res.hits;
        let path = res.bm25_path;
        let latency = start.elapsed();
        latencies.push(latency.as_millis() as f64);
        // strict-hit 分子/分母：只统计**经过 msm 路径**的查询。
        // 单 term 查询（QueryPath::SingleTerm）不经 msm → 排除出分母，
        // 否则会把"不适用"计为"严格命中"而虚高指标（code review 修正）。
        if let Some(p) = path {
            if p.is_msm_path() {
                msm_denominator.push(p.is_strict());
            } else {
                single_term_count += 1;
            }
        }

        // A2：分阶段耗时（由出口统一回传，不再旁路读 indexer）
        let timings = res.timings;

        // doc 级判定（去重，保持顺序）
        let mut seen = HashSet::new();
        let ranked: Vec<String> = hits
            .iter()
            .map(|h| h.doc_name.clone())
            .filter(|d| seen.insert(d.clone()))
            .collect();
        let rel: HashSet<&str> = relevant.iter().map(|s| s.as_str()).collect();

        recalls[0].push(recall_at_k(&rel, &ranked, 5));
        recalls[1].push(recall_at_k(&rel, &ranked, 10));
        let recall_topk = recall_at_k(&rel, &ranked, args.topk as usize);
        recalls[2].push(recall_topk);
        let mrr_v = mrr(&rel, &ranked);
        mrrs.push(mrr_v);
        ndcgs5.push(ndcg_at_k(&rel, &ranked, 5));
        ndcgs10.push(ndcg_at_k(&rel, &ranked, 10));

        // Zero-hit：top-k 内无任何相关文档（方案 §6 指标定义）
        if recall_topk == 0.0 {
            zero_hits.push((
                q.id.as_str(),
                intent_of(q),
                q.query.as_str(),
            ));
        }
        // intent 分组聚合
        by_intent
            .entry(intent_of(q).to_string())
            .or_default()
            .push(recall_topk, mrr_v);

        println!(
            "[benchmark] {} | {:.1}ms | hits={} | recall@10={:.2} | {}",
            q.id,
            latency.as_millis(),
            ranked.len(),
            recalls[1].last().copied().unwrap_or(0.0),
            q.query
        );
        if let Some(t) = timings {
            println!(
                "[benchmark]   → planner={}ms dense={}ms bm25={}ms symbol={}ms rrf={}ms rerank={}ms finalize={}ms",
                t.planner_ms, t.dense_ms, t.bm25_ms, t.symbol_ms, t.rrf_ms, t.rerank_ms, t.finalize_ms
            );
        }
    }

    // 🟠 M24：汇总分母必须用「实际参与评测的查询数」——标注缺失/为空的查询在
    // 上方被 continue、未推值；旧实现用 queries.len() 作分母会把所有均值系统性稀释。
    // latencies 与 recalls 在同一循环迭代内推值，计数一致，统一用 evaluated。
    let evaluated = recalls[0].len();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / evaluated.max(1) as f64;
    println!(
        "\n===== 汇总（{} 条查询，其中 {} 条参与评测，模式={}，doc-level 判定）=====",
        queries.len(),
        evaluated,
        args.mode.as_str()
    );
    println!("Recall@5   : {:.3}", mean(&recalls[0]));
    println!("Recall@10  : {:.3}", mean(&recalls[1]));
    println!("Recall@{}  : {:.3}", args.topk, mean(&recalls[2]));
    println!("MRR        : {:.3}", mean(&mrrs));
    println!("NDCG@5     : {:.3}", mean(&ndcgs5));
    println!("NDCG@10    : {:.3}", mean(&ndcgs10));

    // Phase 0 指标补全：Zero-hit Rate（top-k 内无任何相关文档的查询占比）
    let zero_hit_rate = if evaluated == 0 {
        0.0
    } else {
        zero_hits.len() as f64 / evaluated as f64
    };
    println!(
        "Zero-hit   : {:.3}（{}/{} 条查询在 top-{} 内零召回）",
        zero_hit_rate,
        zero_hits.len(),
        evaluated,
        args.topk
    );

    // 1B 归因核心指标：strict 命中率 = StrictMsm / (StrictMsm + LooseFallback)
    // 分母**排除** SingleTerm（单 term 走 QueryParser、不经 msm）——
    // 否则"不适用"会被计为"严格命中"而虚高（code review 修正的指标准确性 bug）
    if !msm_denominator.is_empty() {
        let strict_n = msm_denominator.iter().filter(|&&s| s).count();
        println!(
            "Strict-hit : {:.3}（{}/{} 条经 msm 路径的查询由严格 msm 直接命中；\
             另 {} 条单 term 查询不经 msm、已排除出分母）",
            strict_n as f64 / msm_denominator.len() as f64,
            strict_n,
            msm_denominator.len(),
            single_term_count
        );
    }

    let avg_lat = latencies.iter().sum::<f64>() / latencies.len().max(1) as f64;
    // 查询向量缓存命中率（embedding 入口出口契约的可量化指标）
    let cache_total = cache_hits + cache_misses;
    let cache_hit_rate = if cache_total == 0 {
        0.0
    } else {
        cache_hits as f64 / cache_total as f64
    };
    println!(
        "QCache     : {:.3}（{}/{} 命中；查询向量进程内缓存）",
        cache_hit_rate, cache_hits, cache_total
    );
    let p95 = {
        let mut l = latencies.clone();
        l.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        l.get((l.len() as f64 * 0.95) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    // bm25 模式下 latency 即纯 BM25 阶段耗时；hybrid 为全链路（含 rerank）
    println!(
        "Latency avg: {:.0}ms / p95: {:.0}ms{}",
        avg_lat,
        p95,
        if args.mode == Mode::Bm25 {
            "（纯 BM25 阶段）"
        } else {
            "（全链路，含 rerank）"
        }
    );

    // Phase 0 0c：索引体积基线（区分 BM25 索引 vs 整个 .mdgo）
    let mdgo_dir = std::path::Path::new(&args.kb_dir).join(".mdgo");
    let bm25_dir = mdgo_dir.join("bm25");
    println!(
        "Index size : BM25={} / .mdgo={}（{}）",
        format_bytes(dir_size(&bm25_dir)),
        format_bytes(dir_size(&mdgo_dir)),
        args.kb_dir
    );

    // Phase 0 0b：按 intent 分组输出（定位 BM25 在哪类查询上弱）
    if !by_intent.is_empty() {
        println!("\n===== 按 intent 分组（top-{}）=====", args.topk);
        println!("{:<12} {:>4} {:>10} {:>8} {:>10}", "intent", "N", "Recall", "MRR", "Zero-hit");
        let mut groups: Vec<(&String, &IntentAgg)> = by_intent.iter().collect();
        groups.sort_by(|a, b| b.1.n.cmp(&a.1.n).then(a.0.cmp(b.0)));
        for (intent, agg) in groups {
            let zh = zero_hits.iter().filter(|(_, i, _)| *i == intent.as_str()).count();
            let zr = if agg.n == 0 {
                0.0
            } else {
                zh as f64 / agg.n as f64
            };
            println!(
                "{:<12} {:>4} {:>10.3} {:>8.3} {:>10.3}",
                intent,
                agg.n,
                agg.recall_avg(),
                agg.mrr_avg(),
                zr
            );
        }
    }

    // Zero-hit 明细（便于直接定位弱项查询）
    if !zero_hits.is_empty() {
        println!("\n[benchmark] 零召回查询明细（{} 条）:", zero_hits.len());
        for (id, intent, query) in &zero_hits {
            println!("  {} [{}] {}", id, intent, query);
        }
    }

    if !missed.is_empty() {
        println!("\n[benchmark] 注意: {} 条查询缺少标注（不计入指标）: {:?}", missed.len(), missed);
    }

    // 机器可读报告（--json）：sweep_hybrid.ps1 逐 case 汇总成 CSV 用
    if let Some(path) = &args.json_out {
        let strict_hit_rate = if msm_denominator.is_empty() {
            None
        } else {
            Some(
                msm_denominator.iter().filter(|&&s| s).count() as f64
                    / msm_denominator.len() as f64,
            )
        };
        let mut per_intent: Vec<JsonIntent> = by_intent
            .iter()
            .map(|(intent, agg)| {
                let zh = zero_hits.iter().filter(|(_, i, _)| *i == intent.as_str()).count();
                JsonIntent {
                    intent: intent.clone(),
                    n: agg.n,
                    recall: agg.recall_avg(),
                    mrr: agg.mrr_avg(),
                    zero_hit_rate: if agg.n == 0 { 0.0 } else { zh as f64 / agg.n as f64 },
                }
            })
            .collect();
        per_intent.sort_by(|a, b| b.n.cmp(&a.n).then(a.intent.cmp(&b.intent)));

        let report = JsonReport {
            mode: args.mode.as_str(),
            kb: args.kb_dir.clone(),
            queries: args.queries_path.clone(),
            topk: args.topk,
            overrides: args.overrides.clone(),
            effective_params: effective.clone(),
            evaluated,
            query_cache_hits: cache_hits,
            query_cache_misses: cache_misses,
            query_cache_hit_rate: cache_hit_rate,
            pruned_missing_docs: pruned_missing_docs as u64,
            pruned_queries: pruned_queries as u64,
            metrics: JsonMetrics {
                recall_at_5: mean(&recalls[0]),
                recall_at_10: mean(&recalls[1]),
                recall_at_topk: mean(&recalls[2]),
                mrr: mean(&mrrs),
                ndcg_at_5: mean(&ndcgs5),
                ndcg_at_10: mean(&ndcgs10),
                zero_hit_rate,
                latency_avg_ms: avg_lat,
                latency_p95_ms: p95,
                strict_hit_rate,
            },
            per_intent,
        };
        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("序列化 JSON 报告失败: {}", e))?;
        std::fs::write(path, json).map_err(|e| format!("写入 JSON 报告 {} 失败: {}", path, e))?;
        println!("[benchmark] JSON 报告: {}", path);
    }
    Ok(())
}

/// `--json` 报告：汇总指标（字段名被 `retrieval_eval/sweep_hybrid.ps1` 依赖，勿改名）
#[derive(serde::Serialize)]
struct JsonReport {
    mode: &'static str,
    kb: String,
    queries: String,
    topk: u32,
    /// 本次运行的 `--set` 覆盖（空 = 全默认基线）
    overrides: Vec<String>,
    /// 生效参数快照（人类可读单行，日志对齐用）
    effective_params: String,
    /// 实际参与评测的查询数（缺标注的已排除）
    evaluated: usize,
    /// 查询向量进程内缓存命中/未命中（embedding 入口出口契约）
    query_cache_hits: u64,
    query_cache_misses: u64,
    query_cache_hit_rate: f64,
    /// 标注裁剪：不在本语料的相关文档数 / 因此跳过的查询数
    pruned_missing_docs: u64,
    pruned_queries: u64,
    metrics: JsonMetrics,
    per_intent: Vec<JsonIntent>,
}

#[derive(serde::Serialize)]
struct JsonMetrics {
    recall_at_5: f64,
    recall_at_10: f64,
    recall_at_topk: f64,
    mrr: f64,
    ndcg_at_5: f64,
    ndcg_at_10: f64,
    zero_hit_rate: f64,
    latency_avg_ms: f64,
    latency_p95_ms: f64,
    /// strict-hit（仅 bm25 模式有值；hybrid 为 null）
    strict_hit_rate: Option<f64>,
}

#[derive(serde::Serialize)]
struct JsonIntent {
    intent: String,
    n: usize,
    recall: f64,
    mrr: f64,
    zero_hit_rate: f64,
}

/// 分块质量审计（`--audit-chunks`）：输出入口→切分段的量化指标与 JSON 报告。
async fn run_chunk_audit(indexer: &Indexer, args: &Args) -> Result<(), String> {
    println!("[benchmark] 分块审计模式: {}", args.kb_dir);
    let r = indexer.audit_chunks(&args.kb_dir).await?;

    println!("\n===== 分块质量审计（入口 → chunk 切分）=====");
    println!("目录          : {}", r.dir);
    println!(
        "文件          : 扫描 {} / 入库 {} / 跳过 {}",
        r.files_scanned, r.files_indexed, r.files_skipped
    );
    println!("chunk 总数    : {}", r.chunks);
    println!(
        "token 分布    : mean={:.1} p50={} p95={} max={}",
        r.tokens_mean, r.tokens_p50, r.tokens_p95, r.tokens_max
    );
    println!(
        "质量告警      : 空块={} 无embedding_text={} 截断={} 重切={}",
        r.empty_chunks, r.no_embedding_text, r.truncated, r.resplit
    );
    let hdr_rate = if r.header_table_chunks > 0 {
        r.table_headers_extracted as f64 / r.header_table_chunks as f64 * 100.0
    } else {
        100.0
    };
    println!(
        "HTML 清洗    : 不可见字符={} 空白异常块={} 表头提取={}/{} ({:.0}%)",
        r.invisible_chars,
        r.whitespace_anomaly_chunks,
        r.table_headers_extracted,
        r.header_table_chunks,
        hdr_rate
    );
    println!("字符覆盖率    : {:.3}（块正文/源文档，overlap 会略 >1）", r.char_coverage);
    if !r.chunk_type_hist.is_empty() {
        println!("chunk 类型    : {:?}", r.chunk_type_hist);
    }
    if !r.skipped_reasons.is_empty() {
        println!("跳过原因      : {:?}", r.skipped_reasons);
    }

    if let Some(path) = &args.json_out {
        let json = serde_json::to_string_pretty(&r)
            .map_err(|e| format!("序列化分块审计报告失败: {}", e))?;
        std::fs::write(path, json).map_err(|e| format!("写入报告 {} 失败: {}", path, e))?;
        println!("[benchmark] 分块审计 JSON 报告: {}", path);
    }
    Ok(())
}

/// 字节数格式化（索引体积输出用）。
fn format_bytes(b: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} B", b)
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}
