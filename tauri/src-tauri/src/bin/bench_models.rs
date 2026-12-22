//! Phase 0：Embedding 模型对照实验（**完全独立于生产链路**）。
//!
//! 目的：在动主链路之前，用同一批 chunk（直接读现有 LanceDB）+ 同一套标注，
//! 对比 Qwen3-Embedding-0.6B / bge-base-zh-v1.5 / bge-m3 的检索质量、延迟、显存，
//! 以及 bge-reranker-base 的增益与成本。
//!
//! 用法（在 `tauri/src-tauri` 下）：
//! ```text
//! cargo run --features bench --bin bench_models -- \
//!   --kb  G:\gitProject\mdgo\retrieval_eval\tech_subset \
//!   --queries ..\..\retrieval_eval\queries.jsonl \
//!   --expected ..\..\retrieval_eval\expected.jsonl \
//!   --model bge-base --model-dir target\phase0-models\bge-base-zh-v1.5 \
//!   [--rerank-dir %APPDATA%\mdgo\models\bge-reranker-base] [--ep cpu] [--json out.json]
//! ```
//!
//! 说明：
//! - 不做生产链路的 BM25/RRF/finalize，只做**纯向量召回**，因此指标与 `benchmark`
//!   不可直接横向比较（后者是混合链路）；本工具用于**模型之间**横向对比。
//! - 指标定义与 `benchmark.rs` 逐字一致（doc 级 Recall/MRR/NDCG/Zero-hit）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::TryStreamExt;
use lancedb::query::{ExecutableQuery, QueryBase};
use ndarray::{s, Array2, Array4};
use ort::session::Session;
use serde::Deserialize;
use tokenizers::{Tokenizer, TruncationParams, TruncationStrategy};

// ─── CLI ───

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pooling {
    Cls,
    LastToken,
}

struct Args {
    kb: String,
    queries: String,
    expected: String,
    model: String,
    model_dir: PathBuf,
    rerank_dir: Option<PathBuf>,
    ep: String, // gpu | cpu
    batch_override: Option<usize>,
    topk: usize,
    rerank_n: usize,
    limit: Option<usize>,
    json: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut kb = None;
    let mut queries = None;
    let mut expected = None;
    let mut model = None;
    let mut model_dir = None;
    let mut rerank_dir = None;
    let mut ep = "gpu".to_string();
    let mut batch_override: Option<usize> = None;
    let mut topk = 10usize;
    let mut rerank_n = 20usize;
    let mut limit = None;
    let mut json = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut next = |name: &str| it.next().ok_or(format!("{} 缺少参数值", name));
        match a.as_str() {
            "--kb" => kb = Some(next("--kb")?),
            "--queries" => queries = Some(next("--queries")?),
            "--expected" => expected = Some(next("--expected")?),
            "--model" => model = Some(next("--model")?),
            "--model-dir" => model_dir = Some(PathBuf::from(next("--model-dir")?)),
            "--rerank-dir" => rerank_dir = Some(PathBuf::from(next("--rerank-dir")?)),
            "--ep" => ep = next("--ep")?,
            "--batch" => {
                batch_override = Some(next("--batch")?.parse::<usize>().map_err(|e| format!("batch 非法: {e}"))?)
            }
            "--topk" => topk = next("--topk")?.parse().map_err(|e| format!("topk 非法: {e}"))?,
            "--rerank-n" => {
                rerank_n = next("--rerank-n")?.parse().map_err(|e| format!("rerank-n 非法: {e}"))?
            }
            "--limit" => limit = Some(next("--limit")?.parse::<usize>().map_err(|e| format!("limit 非法: {e}"))?),
            "--json" => json = Some(next("--json")?),
            "-h" | "--help" => return Err("help".into()),
            other => return Err(format!("未知参数: {other}")),
        }
    }
    Ok(Args {
        kb: kb.ok_or("缺少 --kb")?,
        queries: queries.ok_or("缺少 --queries")?,
        expected: expected.ok_or("缺少 --expected")?,
        model: model.ok_or("缺少 --model")?,
        model_dir: model_dir.ok_or("缺少 --model-dir")?,
        rerank_dir,
        ep,
        batch_override,
        topk,
        rerank_n: rerank_n.max(topk),
        limit,
        json,
    })
}

// ─── 数据 ───

#[derive(Deserialize)]
struct QueryItem {
    id: String,
    query: String,
    #[serde(default)]
    intent: String,
}

#[derive(Deserialize)]
struct ExpectedItem {
    query_id: String,
    #[serde(default)]
    relevant_documents: Vec<String>,
}

struct ChunkRow {
    doc_name: String,
    #[allow(dead_code)]
    chunk_index: u32,
    text: String,
}

async fn load_chunks(kb: &str) -> Result<Vec<ChunkRow>, String> {
    let uri = Path::new(kb).join(".mdgo").join("lancedb");
    let uri = uri.to_string_lossy().to_string();
    let conn = lancedb::connect(&uri)
        .execute()
        .await
        .map_err(|e| format!("LanceDB 连接失败: {e}"))?;
    let table = conn
        .open_table("vectors")
        .execute()
        .await
        .map_err(|e| format!("打开 vectors 表失败: {e}"))?;
    let batches: Vec<arrow_array::RecordBatch> = table
        .query()
        .select(lancedb::query::Select::columns(&["text", "doc_name", "chunk_index"]))
        .execute()
        .await
        .map_err(|e| format!("扫描 vectors 表失败: {e}"))?
        .try_collect()
        .await
        .map_err(|e| format!("读取 vectors 行失败: {e}"))?;

    let mut out = Vec::new();
    for b in &batches {
        let texts = b
            .column_by_name("text")
            .and_then(|c| c.as_any().downcast_ref::<arrow_array::StringArray>())
            .ok_or("缺少 text 列")?;
        let docs = b
            .column_by_name("doc_name")
            .and_then(|c| c.as_any().downcast_ref::<arrow_array::StringArray>())
            .ok_or("缺少 doc_name 列")?;
        let idxs = b
            .column_by_name("chunk_index")
            .and_then(|c| c.as_any().downcast_ref::<arrow_array::UInt32Array>())
            .ok_or("缺少 chunk_index 列")?;
        for i in 0..b.num_rows() {
            out.push(ChunkRow {
                doc_name: docs.value(i).to_string(),
                chunk_index: idxs.value(i),
                text: texts.value(i).to_string(),
            });
        }
    }
    Ok(out)
}

// ─── Embedding 推理 ───

struct Embedder {
    key: String,
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    window: usize,
    window_effective: usize,
    pooling: Pooling,
    instruction: Option<String>,
    batch: usize,
    kv: Option<(usize, usize)>,
    declared_inputs: Vec<String>,
    dim: usize,
}

impl Embedder {
    fn new(args: &Args) -> Result<Self, String> {
        let (window, window_effective, pooling, instruction, batch) = match args.model.as_str() {
            "qwen3" => (
                1024,
                1024,
                Pooling::LastToken,
                Some(
                    "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery: "
                        .to_string(),
                ),
                16,
            ),
            "bge-base" => (
                512,
                512,
                Pooling::Cls,
                Some("为这个句子生成表示以用于检索相关文章：".to_string()),
                32,
            ),
            "bge-m3" => (8192, 1024, Pooling::Cls, None, 16),
            other => return Err(format!("未知模型: {other}（qwen3 | bge-base | bge-m3）")),
        };

        let cfg_raw = std::fs::read_to_string(args.model_dir.join("config.json"))
            .map_err(|e| format!("读 config.json 失败: {e}"))?;
        let cfg: serde_json::Value =
            serde_json::from_str(&cfg_raw).map_err(|e| format!("解析 config.json 失败: {e}"))?;
        let dim = cfg["hidden_size"].as_u64().ok_or("config.json 缺 hidden_size")? as usize;
        let kv = if args.model == "qwen3" {
            Some((
                cfg["num_key_value_heads"].as_u64().unwrap_or(8) as usize,
                cfg["head_dim"].as_u64().unwrap_or(128) as usize,
            ))
        } else {
            None
        };

        let tok_path = args.model_dir.join("tokenizer.json");
        let tokenizer = Tokenizer::from_file(&tok_path)
            .map_err(|e| format!("加载 tokenizer 失败 ({}): {e}", tok_path.display()))?;

        let batch = args.batch_override.unwrap_or(batch).max(1);
        let session = build_session(&args.model_dir.join("model.onnx"), &args.ep)?;
        let declared_inputs: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();

        println!(
            "[phase0] 模型={} dim={} window={} pooling={:?} batch={} ep={} inputs={:?}",
            args.model,
            dim,
            window,
            pooling,
            batch,
            args.ep,
            declared_inputs
        );

        Ok(Self {
            key: args.model.clone(),
            session: Mutex::new(session),
            tokenizer,
            window,
            window_effective,
            pooling,
            instruction,
            batch,
            kv,
            declared_inputs,
            dim,
        })
    }

    fn embed_docs(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.embed_impl(texts, false)
    }

    fn embed_query(&self, text: &str) -> Result<Vec<f32>, String> {
        let v = self.embed_impl(&[text.to_string()], true)?;
        v.into_iter().next().ok_or_else(|| "查询向量为空".to_string())
    }

    fn embed_impl(&self, texts: &[String], is_query: bool) -> Result<Vec<Vec<f32>>, String> {
        let limit = self.window_effective.min(self.window);
        let instr = if is_query { self.instruction.as_deref() } else { None };
        let mut truncated = 0usize;
        let mut items: Vec<(usize, Vec<i64>, Vec<i64>)> = Vec::with_capacity(texts.len());
        for (i, raw) in texts.iter().enumerate() {
            let text = match instr {
                Some(p) => format!("{p}{raw}"),
                None => raw.clone(),
            };
            let enc = self
                .tokenizer
                .encode(text, true)
                .map_err(|e| format!("分词失败: {e}"))?;
            let mut ids: Vec<i64> = enc.get_ids().iter().map(|&v| v as i64).collect();
            let mut mask: Vec<i64> = enc.get_attention_mask().iter().map(|&v| v as i64).collect();
            if ids.len() > limit {
                truncated += 1;
                ids.truncate(limit);
                mask.truncate(limit);
            }
            if ids.is_empty() {
                return Err("空文本分词结果为空".into());
            }
            items.push((i, ids, mask));
        }
        if truncated > 0 {
            eprintln!(
                "[phase0] 注意：{} / {} 条文本超窗口（{}）被头部截断",
                truncated,
                texts.len(),
                limit
            );
        }

        // 按长度降序 + 分批（批内 padding 到 64 的整数倍，收敛唯一 shape）
        items.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()));
        let mut out: Vec<Vec<f32>> = vec![vec![0.0; self.dim]; texts.len()];
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());

        let mut start = 0usize;
        let mut oom_retries = 0usize;
        while start < items.len() {
            let end = (start + self.batch).min(items.len());
            let group: Vec<(usize, Vec<i64>, Vec<i64>)> = items[start..end].to_vec();
            self.run_group_resilient(&mut session, &group, &mut out, &mut oom_retries)?;
            start = end;
        }
        if oom_retries > 0 {
            eprintln!(
                "[phase0] ⚠ DML OOM 触发二分重试 {} 次（8GB 卡 + 其他程序占显存）",
                oom_retries
            );
        }
        Ok(out)
    }

    /// 组级推理 + 失败二分重试（与生产 `run_group_resilient` 同语义，保证实验能跑完）。
    fn run_group_resilient(
        &self,
        session: &mut Session,
        group: &[(usize, Vec<i64>, Vec<i64>)],
        out: &mut [Vec<f32>],
        retries: &mut usize,
    ) -> Result<(), String> {
        match self.run_group(session, group, out) {
            Ok(()) => Ok(()),
            Err(e) => {
                if group.len() <= 1 {
                    return Err(e);
                }
                *retries += 1;
                eprintln!("[phase0] 批次失败（{} 条），二分重试: {e}", group.len());
                let mid = group.len() / 2;
                self.run_group_resilient(session, &group[..mid], out, retries)?;
                self.run_group_resilient(session, &group[mid..], out, retries)
            }
        }
    }

    fn run_group(
        &self,
        session: &mut Session,
        group: &[(usize, Vec<i64>, Vec<i64>)],
        out: &mut [Vec<f32>],
    ) -> Result<(), String> {
        let raw_max = group.iter().map(|(_, ids, _)| ids.len()).max().unwrap_or(1);
        let max_len = raw_max.div_ceil(64) * 64;
        let bs = group.len();

        let mut ids_flat = Vec::with_capacity(bs * max_len);
        let mut mask_flat = Vec::with_capacity(bs * max_len);
        let mut pos_flat = Vec::with_capacity(bs * max_len);
        for (_, ids, mask) in group {
            let mut running: i64 = -1;
            for j in 0..max_len {
                if j < ids.len() {
                    ids_flat.push(ids[j]);
                    mask_flat.push(mask[j]);
                    if mask[j] > 0 {
                        running += 1;
                    }
                    pos_flat.push(running.max(0));
                } else {
                    ids_flat.push(0);
                    mask_flat.push(0);
                    pos_flat.push(0);
                }
            }
        }
        let input_ids = Array2::from_shape_vec((bs, max_len), ids_flat)
            .map_err(|e| format!("构建 input_ids 失败: {e}"))?;
        let attention_mask = Array2::from_shape_vec((bs, max_len), mask_flat)
            .map_err(|e| format!("构建 attention_mask 失败: {e}"))?;
        let position_ids = Array2::from_shape_vec((bs, max_len), pos_flat)
            .map_err(|e| format!("构建 position_ids 失败: {e}"))?;

        let hidden = run_embed_batch(
            session,
            &self.declared_inputs,
            input_ids,
            attention_mask,
            position_ids,
            self.kv,
        )?;
        let shape = hidden.shape().to_vec();
        if shape.len() != 3 || shape[0] != bs || shape[2] != self.dim {
            return Err(format!("输出形状异常: {shape:?}，期望 [{bs}, ?, {}]", self.dim));
        }
        let seq = shape[1];
        let view = hidden
            .into_shape_with_order((bs, seq, self.dim))
            .map_err(|e| format!("reshape 失败: {e}"))?;
        for (gi, (orig, ids, mask)) in group.iter().enumerate() {
            let token_pos = match self.pooling {
                Pooling::Cls => 0usize,
                Pooling::LastToken => mask
                    .iter()
                    .rposition(|&m| m > 0)
                    .ok_or_else(|| format!("第 {orig} 条 attention_mask 全 0"))?,
            };
            let token_pos = token_pos
                .min(seq.saturating_sub(1))
                .min(ids.len().saturating_sub(1));
            let mut v: Vec<f32> = view.slice(s![gi, token_pos, 0..self.dim]).to_vec();
            let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if !norm.is_finite() || norm <= 0.0 {
                return Err(format!("向量非法（norm={norm}）"));
            }
            for x in &mut v {
                *x /= norm;
            }
            out[*orig] = v;
        }
        Ok(())
    }
}

/// 每个进程只允许一个 ORT Environment（embedding 与 reranker 共用）。
fn ort_env() -> Result<&'static ort::environment::Environment, String> {
    static ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();
    if let Some(e) = ENV.get() {
        return Ok(e);
    }
    let env = ort::init()
        .build()
        .map_err(|e| format!("初始化 ORT 环境失败: {e}"))?;
    let _ = ENV.set(env);
    ENV.get().ok_or_else(|| "ORT 环境初始化失败".to_string())
}

fn build_session(model: &Path, ep: &str) -> Result<Session, String> {
    let env = ort_env()?;
    #[allow(unused_mut)]
    let mut builder =
        Session::builder(env).map_err(|e| format!("创建 session builder 失败: {e}"))?;
    if ep == "gpu" {
        #[cfg(target_os = "windows")]
        {
            builder = builder
                .with_execution_providers([ort::ep::DirectML::default().build()])
                .map_err(|e| format!("设置 DirectML 失败: {e}"))?;
        }
        #[cfg(not(target_os = "windows"))]
        log::warn!("bench_models: 当前平台没有 DirectML，忽略 --ep gpu，使用 CPU");
    }
    builder
        .commit_from_file(model)
        .map_err(|e| format!("加载模型失败 ({}): {e}", model.display()))
}

fn run_embed_batch(
    session: &mut Session,
    declared: &[String],
    input_ids: Array2<i64>,
    attention_mask: Array2<i64>,
    position_ids: Array2<i64>,
    kv: Option<(usize, usize)>,
) -> Result<ndarray::ArrayD<f32>, String> {
    let (bs, seq) = input_ids.dim();
    let mut feeds: Vec<(String, ort::session::SessionInputValue<'static>)> = Vec::new();
    for name in declared {
        let value: ort::session::SessionInputValue<'static> = if name == "input_ids" {
            ort::value::Tensor::<i64>::from_array(input_ids.clone())
                .map_err(|e| format!("input_ids 张量失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "attention_mask" {
            ort::value::Tensor::<i64>::from_array(attention_mask.clone())
                .map_err(|e| format!("attention_mask 张量失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "position_ids" {
            ort::value::Tensor::<i64>::from_array(position_ids.clone())
                .map_err(|e| format!("position_ids 张量失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "token_type_ids" {
            ort::value::Tensor::<i64>::from_array(Array2::<i64>::zeros((bs, seq)))
                .map_err(|e| format!("token_type_ids 张量失败: {e}"))?
                .into_dyn()
                .into()
        } else if name.starts_with("past_key_values.") {
            let (h, d) = kv.ok_or_else(|| "模型声明了 KV cache 但 profile 未提供形状".to_string())?;
            let a = Array4::<f32>::zeros((bs, h, 0, d));
            ort::value::Tensor::<f32>::from_array(a)
                .map_err(|e| format!("kv 张量失败: {e}"))?
                .into_dyn()
                .into()
        } else {
            return Err(format!("未支持的输入: {name}"));
        };
        feeds.push((name.clone(), value));
    }
    // 输出名必须在 run 之前取（run 返回的 SessionOutputs 会独占借用 session）
    let out_names: Vec<String> = session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect();
    let outputs = session.run(feeds).map_err(|e| format!("推理失败: {e}"))?;
    if outputs.len() == 0 {
        return Err("推理返回空输出".into());
    }
    let idx = out_names
        .iter()
        .position(|n| n == "last_hidden_state")
        .unwrap_or(0);
    outputs[idx]
        .try_extract_array::<f32>()
        .map_err(|e| format!("解析输出失败: {e}"))
        .map(|a| a.to_owned())
}

// ─── Reranker ───

struct Reranker {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    batch: usize,
    declared: Vec<String>,
}

impl Reranker {
    fn new(dir: &Path, ep: &str) -> Result<Self, String> {
        let mut tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| format!("加载 reranker tokenizer 失败: {e}"))?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: 512,
                strategy: TruncationStrategy::OnlySecond,
                stride: 0,
                direction: tokenizers::TruncationDirection::Right,
            }))
            .map_err(|e| format!("设置截断策略失败: {e}"))?;
        let session = build_session(&dir.join("model.onnx"), ep)?;
        let declared: Vec<String> = session.inputs().iter().map(|i| i.name().to_string()).collect();
        println!("[phase0] reranker inputs={declared:?}");
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            batch: 16,
            declared,
        })
    }

    /// 返回每对 (query, passage) 的 sigmoid 分。
    fn score(&self, query: &str, passages: &[String]) -> Result<Vec<f32>, String> {
        let mut items: Vec<(usize, Vec<i64>, Vec<i64>)> = Vec::with_capacity(passages.len());
        for (i, p) in passages.iter().enumerate() {
            let enc = self
                .tokenizer
                .encode((query, p.as_str()), true)
                .map_err(|e| format!("pair 分词失败: {e}"))?;
            let ids: Vec<i64> = enc.get_ids().iter().map(|&v| v as i64).collect();
            let mask: Vec<i64> = enc.get_attention_mask().iter().map(|&v| v as i64).collect();
            items.push((i, ids, mask));
        }
        items.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()));
        let mut out = vec![0.0f32; passages.len()];
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let out_names: Vec<String> = session
            .outputs()
            .iter()
            .map(|o| o.name().to_string())
            .collect();
        let mut start = 0usize;
        while start < items.len() {
            let end = (start + self.batch).min(items.len());
            let group = &items[start..end];
            let raw_max = group.iter().map(|(_, ids, _)| ids.len()).max().unwrap_or(1);
            let max_len = raw_max.div_ceil(64) * 64;
            let bs = group.len();
            let mut ids_flat = Vec::with_capacity(bs * max_len);
            let mut mask_flat = Vec::with_capacity(bs * max_len);
            for (_, ids, mask) in group {
                for j in 0..max_len {
                    if j < ids.len() {
                        ids_flat.push(ids[j]);
                        mask_flat.push(mask[j]);
                    } else {
                        ids_flat.push(1); // <pad>（XLM-R pad_id=1）
                        mask_flat.push(0);
                    }
                }
            }
            let input_ids = Array2::from_shape_vec((bs, max_len), ids_flat)
                .map_err(|e| format!("rerank input_ids 失败: {e}"))?;
            let attention_mask = Array2::from_shape_vec((bs, max_len), mask_flat)
                .map_err(|e| format!("rerank mask 失败: {e}"))?;
            let mut feeds: Vec<(String, ort::session::SessionInputValue<'static>)> = Vec::new();
            for name in &self.declared {
                let v: ort::session::SessionInputValue<'static> = if name == "input_ids" {
                    ort::value::Tensor::<i64>::from_array(input_ids.clone())
                        .map_err(|e| format!("tensor 失败: {e}"))?
                        .into_dyn()
                        .into()
                } else if name == "attention_mask" {
                    ort::value::Tensor::<i64>::from_array(attention_mask.clone())
                        .map_err(|e| format!("tensor 失败: {e}"))?
                        .into_dyn()
                        .into()
                } else if name == "token_type_ids" {
                    ort::value::Tensor::<i64>::from_array(Array2::<i64>::zeros((bs, max_len)))
                        .map_err(|e| format!("tensor 失败: {e}"))?
                        .into_dyn()
                        .into()
                } else {
                    return Err(format!("reranker 未支持输入: {name}"));
                };
                feeds.push((name.clone(), v));
            }
            let outputs = session.run(feeds).map_err(|e| format!("rerank 推理失败: {e}"))?;
            if outputs.len() == 0 {
                return Err("rerank 返回空输出".into());
            }
            let idx = out_names.iter().position(|n| n == "logits").unwrap_or(0);
            let logits = outputs[idx]
                .try_extract_array::<f32>()
                .map_err(|e| format!("解析 logits 失败: {e}"))?;
            let shp = logits.shape().to_vec();
            for (gi, (orig, _, _)) in group.iter().enumerate() {
                let raw = if shp.len() == 2 { logits[[gi, 0]] } else { logits[gi] };
                out[*orig] = 1.0 / (1.0 + (-raw).exp());
            }
            start = end;
        }
        Ok(out)
    }
}

// ─── 指标（与 benchmark.rs 逐字一致） ───

fn dcg(rels: &[f64]) -> f64 {
    rels.iter()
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
    let dcg_v = dcg(&rel);
    let ideal: Vec<f64> = (0..k)
        .map(|i| if i < relevant.len().min(k) { 1.0 } else { 0.0 })
        .collect();
    let idcg = dcg(&ideal);
    if idcg > 0.0 { dcg_v / idcg } else { 0.0 }
}

fn recall_at_k(relevant: &HashSet<&str>, ranked: &[String], k: usize) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    let hit = ranked.iter().take(k).filter(|d| relevant.contains(d.as_str())).count();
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

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

// ─── 显存采样 ───

struct VramWatch {
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl VramWatch {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let (s, p) = (stop.clone(), peak.clone());
        let handle = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                if let Ok(out) = std::process::Command::new("nvidia-smi")
                    .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
                    .output()
                {
                    let txt = String::from_utf8_lossy(&out.stdout);
                    if let Ok(v) = txt.trim().parse::<u64>() {
                        p.fetch_max(v, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        Self { stop, peak, handle: Some(handle) }
    }
    fn finish(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.peak.load(Ordering::Relaxed)
    }
}

/// 单次采样：当前整卡已用显存（MiB）；失败返回 0。
fn sample_used() -> u64 {
    std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
        .unwrap_or(0)
}

// ─── main ───

#[tokio::main]
async fn main() {
    // 显式 exit：ORT-DML 的析构在某些失败路径上会挂住（进程残留并占住显存），
    // 这里绕过析构直接退出，保证一次失败不会污染后续实验。
    match run().await {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

async fn run() -> Result<(), String> {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) if e == "help" => {
            println!("bench_models --kb <dir> --queries <jsonl> --expected <jsonl> --model qwen3|bge-base|bge-m3 --model-dir <dir> [--rerank-dir <dir>] [--ep gpu|cpu] [--topk 10] [--rerank-n 20] [--limit N] [--json out.json]");
            return Ok(());
        }
        Err(e) => return Err(e),
    };

    let mut queries: Vec<QueryItem> = Vec::new();
    for line in std::fs::read_to_string(&args.queries).map_err(|e| e.to_string())?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        queries.push(serde_json::from_str(line).map_err(|e| format!("queries 解析失败: {e}"))?);
    }
    let mut expected: HashMap<String, HashSet<String>> = HashMap::new();
    for line in std::fs::read_to_string(&args.expected).map_err(|e| e.to_string())?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let e: ExpectedItem = serde_json::from_str(line).map_err(|x| format!("expected 解析失败: {x}"))?;
        expected.insert(e.query_id, e.relevant_documents.into_iter().collect());
    }

    let mut chunks = load_chunks(&args.kb).await?;
    if let Some(n) = args.limit {
        chunks.truncate(n);
    }
    let corpus_docs: HashSet<String> = chunks.iter().map(|c| c.doc_name.clone()).collect();

    // 标注裁剪（与 benchmark 同口径）：剔除不在本语料的文档
    let mut pruned = 0usize;
    expected.retain(|_, docs| {
        let before = docs.len();
        docs.retain(|d| corpus_docs.contains(d));
        pruned += before - docs.len();
        !docs.is_empty()
    });
    queries.retain(|q| expected.contains_key(&q.id));
    if pruned > 0 {
        println!("[phase0] 标注裁剪: {pruned} 个相关文档不在语料内（已剔除）");
    }

    println!(
        "[phase0] 语料 chunk={} 文档={} 查询={} topk={} rerank_n={}",
        chunks.len(),
        corpus_docs.len(),
        queries.len(),
        args.topk,
        args.rerank_n
    );

    let vram_base = sample_used();
    let vram = VramWatch::start();
    let t_load = Instant::now();
    let embedder = Embedder::new(&args)?;
    let load_ms = t_load.elapsed().as_millis();

    // ── 全量嵌入 ──
    let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
    let t_embed = Instant::now();
    let vectors = embedder.embed_docs(&texts)?;
    let embed_ms = t_embed.elapsed().as_millis();
    println!(
        "[phase0] 嵌入完成: {} 条 / {} ms（{:.1} chunk/s）",
        vectors.len(),
        embed_ms,
        vectors.len() as f64 / (embed_ms as f64 / 1000.0).max(1e-6)
    );

    let reranker = match &args.rerank_dir {
        Some(d) => Some(Reranker::new(d, &args.ep)?),
        None => None,
    };

    // ── 逐查询检索 ──
    let mut emb_ms = Vec::new();
    let mut rr_ms = Vec::new();
    let mut rows: Vec<(String, String, String, f64, f64)> = Vec::new(); // id, intent, lang, recall10_norr, recall10_rr
    let mut m_rr: Vec<f64> = Vec::new();
    let mut q5: Vec<f64> = Vec::new();
    let mut q10: Vec<f64> = Vec::new();
    let mut z_rr: Vec<f64> = Vec::new();
    let mut nd10_rr: Vec<f64> = Vec::new();
    let mut n_base: Vec<f64> = Vec::new();
    let mut r_base: Vec<f64> = Vec::new();
    let mut m_base: Vec<f64> = Vec::new();
    let mut nd10_base: Vec<f64> = Vec::new();

    for q in &queries {
        let relevant = expected.get(&q.id).cloned().unwrap_or_default();
        let rel: HashSet<&str> = relevant.iter().map(|s| s.as_str()).collect();

        let t0 = Instant::now();
        let qv = embedder.embed_query(&q.query)?;
        emb_ms.push(t0.elapsed().as_millis() as f64);

        // 纯向量 top-N（余弦 = 归一化点积）
        let mut scored: Vec<(usize, f32)> = vectors
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v.iter().zip(&qv).map(|(a, b)| a * b).sum::<f32>()))
            .collect();
        scored.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(args.rerank_n.max(args.topk));

        // 基线排序（向量分）：chunk → doc 去重
        let mut seen = HashSet::new();
        let ranked_base: Vec<String> = scored
            .iter()
            .map(|(i, _)| chunks[*i].doc_name.clone())
            .filter(|d| seen.insert(d.clone()))
            .collect();
        let r10b = recall_at_k(&rel, &ranked_base, 10);
        r_base.push(recall_at_k(&rel, &ranked_base, 5));
        n_base.push(r10b);
        m_base.push(mrr(&rel, &ranked_base));
        nd10_base.push(ndcg_at_k(&rel, &ranked_base, 10));

        // 精排排序（可选）
        let r10r = if let Some(rr) = &reranker {
            let passages: Vec<String> = scored
                .iter()
                .map(|(i, _)| {
                    let c = &chunks[*i];
                    format!("{}\n{}", c.doc_name, c.text)
                })
                .collect();
            let t1 = Instant::now();
            let scores = rr.score(&q.query, &passages)?;
            rr_ms.push(t1.elapsed().as_millis() as f64);
            let mut order: Vec<usize> = (0..scored.len()).collect();
            order.sort_by(|&a, &b| scores[b].partial_cmp(&scores[a]).unwrap_or(std::cmp::Ordering::Equal));
            let mut seen = HashSet::new();
            let ranked: Vec<String> = order
                .iter()
                .map(|&k| chunks[scored[k].0].doc_name.clone())
                .filter(|d| seen.insert(d.clone()))
                .collect();
            let r5 = recall_at_k(&rel, &ranked, 5);
            let r10 = recall_at_k(&rel, &ranked, 10);
            q5.push(r5);
            q10.push(r10);
            z_rr.push(recall_at_k(&rel, &ranked, args.topk));
            m_rr.push(mrr(&rel, &ranked));
            nd10_rr.push(ndcg_at_k(&rel, &ranked, 10));
            r10
        } else {
            r10b
        };
        let lang = if has_cjk(&q.query) { "zh" } else { "en" };
        rows.push((q.id.clone(), q.intent.clone(), lang.to_string(), r10b, r10r));
        println!(
            "[phase0] {} [{}/{}] vec@{:.2} rr@{:.2} | {}",
            q.id, q.intent, lang, r10b, r10r, q.query
        );
    }

    let mean = |v: &[f64]| -> f64 {
        if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
    };
    let pct = |v: &mut Vec<f64>, p: usize| -> f64 {
        if v.is_empty() { return 0.0; }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let idx = ((v.len() - 1) as f64 * (p as f64 / 100.0)).round() as usize;
        v[idx]
    };
    let zero_hit = |m: &[f64]| -> f64 {
        if m.is_empty() { 0.0 } else { m.iter().filter(|x| **x == 0.0).count() as f64 / m.len() as f64 }
    };
    let en_r: Vec<f64> = rows.iter().filter(|r| r.2 == "en").map(|r| r.4).collect();
    let zh_r: Vec<f64> = rows.iter().filter(|r| r.2 == "zh").map(|r| r.4).collect();

    let mut emb_sorted = emb_ms.clone();
    let mut rr_sorted = rr_ms.clone();
    let peak = vram.finish();

    let summary = serde_json::json!({
        "model": embedder.key,
        "ep": args.ep,
        "chunks": chunks.len(),
        "docs": corpus_docs.len(),
        "queries": queries.len(),
        "dim": embedder.dim,
        "window": embedder.window,
        "truncate_limit": embedder.window_effective,
        "load_ms": load_ms,
        "embed_ms": embed_ms,
        "chunks_per_sec": (vectors.len() as f64) / (embed_ms as f64 / 1000.0).max(1e-6),
        "vec_only": {
            "recall5": mean(&r_base),
            "recall10": mean(&n_base),
            "mrr": mean(&m_base),
            "ndcg10": mean(&nd10_base),
            "zero_hit": zero_hit(&n_base),
        },
        "with_rerank": {
            "enabled": reranker.is_some(),
            "recall5": mean(&q5),
            "recall10": mean(&q10),
            "mrr": mean(&m_rr),
            "ndcg10": mean(&nd10_rr),
            "zero_hit": zero_hit(&z_rr),
            "en_recall10": mean(&en_r),
            "zh_recall10": mean(&zh_r),
            "rerank_ms_p50": pct(&mut rr_sorted, 50),
            "rerank_ms_p95": pct(&mut rr_sorted, 95),
        },
        "query_embed_ms_p50": pct(&mut emb_sorted, 50),
        "vram_base_mb": vram_base,
        "vram_peak_mb": peak,
        "vram_delta_mb": peak.saturating_sub(vram_base),
    });

    println!("\n================= Phase 0 结果 =================");
    println!(
        "model={} dim={} window={} chunks={} queries={} ep={}",
        embedder.key, embedder.dim, embedder.window, chunks.len(), queries.len(), args.ep
    );
    println!(
        "嵌入: {} ms（{:.1} chunk/s）, 查询嵌入 p50={:.0} ms, 显存 base={} peak={} delta={} MB",
        embed_ms,
        summary["chunks_per_sec"].as_f64().unwrap_or(0.0),
        summary["query_embed_ms_p50"].as_f64().unwrap_or(0.0),
        vram_base,
        peak,
        peak.saturating_sub(vram_base)
    );
    println!(
        "纯向量 : R@5={:.3} R@10={:.3} MRR={:.3} NDCG@10={:.3} Zero-hit={:.1}%",
        mean(&r_base) * 100.0,
        mean(&n_base) * 100.0,
        mean(&m_base) * 100.0,
        mean(&nd10_base) * 100.0,
        zero_hit(&n_base) * 100.0
    );
    if reranker.is_some() {
        println!(
            "加精排 : R@5={:.3} R@10={:.3} MRR={:.3} NDCG@10={:.3} Zero-hit={:.1}% | en@10={:.3} zh@10={:.3} | 精排 p50={:.0}ms p95={:.0}ms",
            mean(&q5) * 100.0,
            mean(&q10) * 100.0,
            mean(&m_rr) * 100.0,
            mean(&nd10_rr) * 100.0,
            zero_hit(&z_rr) * 100.0,
            mean(&en_r) * 100.0,
            mean(&zh_r) * 100.0,
            summary["with_rerank"]["rerank_ms_p50"].as_f64().unwrap_or(0.0),
            summary["with_rerank"]["rerank_ms_p95"].as_f64().unwrap_or(0.0),
        );
    }
    println!("================================================");

    if let Some(path) = &args.json {
        // 单次运行写一个文件；多次运行用不同文件名（见脚本）
        std::fs::write(path, serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?)
            .map_err(|e| format!("写 JSON 失败: {e}"))?;
        println!("[phase0] JSON 已写入 {path}");
    }

    // 打印英文查询明细（R1 风险项）
    if !en_r.is_empty() {
        println!("\n英文查询明细（精排后 R@10）：");
        for r in rows.iter().filter(|r| r.2 == "en") {
            println!("  {} -> vec@{:.2} rr@{:.2}", r.0, r.3, r.4);
        }
    }

    Ok(())
}
