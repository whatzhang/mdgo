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

use mdgo_lib::bench_api::{call_embedding_query, ensure_model_ready, ConfigStore, Indexer, IndexerConfig};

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
    while let Some(a) = args.next() {
        match a.as_str() {
            "--kb" => kb_dir = args.next(),
            "--queries" => queries_path = args.next(),
            "--expected" => expected_path = args.next(),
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
                    "用法: benchmark --kb <知识库目录> --queries <queries.jsonl> --expected <expected.jsonl> \
                     [--mode hybrid|bm25] [--topk N] [--reindex] [--yes-wipe]\n\
                     \n\
                     --mode hybrid（默认）: 全链路检索（向量+BM25+符号+RRF+精排）\n\
                     --mode bm25        : BM25 单路（不含 dense/符号召回/RRF/精排/过滤器），\n\
                                          且跳过 embedding 模型初始化"
                );
                std::process::exit(0);
            }
            other => return Err(format!("未知参数: {}", other)),
        }
    }
    Ok(Args {
        kb_dir: kb_dir.ok_or("缺少 --kb <知识库目录>")?,
        queries_path: queries_path.ok_or("缺少 --queries <queries.jsonl>")?,
        expected_path: expected_path.ok_or("缺少 --expected <expected.jsonl>")?,
        topk,
        reindex,
        yes_wipe,
        mode,
    })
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
    let indexer = Indexer::new(Arc::new(ConfigStore::new(cfg)));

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

    let queries = load_jsonl::<QueryItem>(&args.queries_path)?;
    let expected: HashMap<String, HashSet<String>> = load_jsonl::<ExpectedItem>(&args.expected_path)?
        .into_iter()
        .map(|e| {
            let docs: HashSet<String> = e.relevant_documents.into_iter().collect();
            (e.query_id, docs)
        })
        .collect();

    if queries.is_empty() {
        return Err("queries 为空".into());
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
        // 按模式选择检索路径：hybrid 走全链路（需查询向量），bm25 走单路（纯文本查询）
        //
        // bm25 模式采集 QueryPath —— strict 命中率是动态 MSM 的核心观测指标
        // （宽松 OR 兜底修复后总 Recall 已饱和，反映不出 msm 效果）。
        // hybrid 无此语义 → None（不计入 strict-hit 分母）。
        let (hits, path) = match args.mode {
            Mode::Hybrid => {
                let query_vec = call_embedding_query(&q.query)
                    .map_err(|e| format!("查询向量生成失败 ({}): {}", q.id, e))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| format!("查询向量为空 ({}): {}", q.id, q.query))?;
                (
                    indexer
                        .hybrid_search(&args.kb_dir, &query_vec, &q.query, args.topk)
                        .await?,
                    None,
                )
            }
            Mode::Bm25 => {
                let (h, p) = indexer
                    .bm25_search_only_detailed(&args.kb_dir, &q.query, args.topk)
                    .await?;
                (h, Some(p))
            }
        };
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

        // A2：分阶段耗时（最近一次检索）
        let timings = indexer.last_retrieval_timings().await;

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
