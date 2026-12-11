//! 精排层：Qwen3-Reranker-0.6B（decoder-only，ChatML 判定式打分）。
//!
//! # 决策
//! 精排模型定为 **Qwen3-Reranker-0.6B**（不回退 bge）。该仓库只提供 INT8 导出
//! （`model_quantized.onnx`），输出全词表 logits；本实现按官方判定式取
//! `sigmoid(logit_yes − logit_no)`，并针对成本做两件事：
//! - 输入上限 [`RERANK_MAX_SEQ`]（**保留尾部**，判定位置在尾部）；
//! - 候选上限由 `IndexerConfig::rerank_max_candidates` 控制（默认 20）。
//!
//! # 降级策略
//! 模型缺失 / 推理失败返回 `Err`，调用方回退 RRF 排序（检索永不阻断）。

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use ndarray::Array2;

use crate::core::db::lance::SearchHit;
use crate::core::db::utils::fnv1a_128;
use crate::core::model_download::{
    reranker_cache_dir, RERANKER_MODEL_NAME, RERANKER_MODEL_REVISION,
};

// ─── B5：精排分数缓存（重复查询 + 相同候选 → 跳过推理）───
//
// 键 = fnv1a_128(精排模型身份 + query + doc_name:chunk_index + 正文哈希)。
// 含模型身份：换精排模型后旧 sigmoid 分不会被复用（否则排序错乱且无报错）。
// 容量 [`RERANK_CACHE_CAPACITY`]，FIFO 淘汰。

const RERANK_CACHE_CAPACITY: usize = 2048;

/// 精排模型身份（名字 + revision），用于缓存键隔离
fn reranker_scope() -> &'static str {
    static SCOPE: OnceLock<String> = OnceLock::new();
    SCOPE.get_or_init(|| {
        format!(
            "{}|{}",
            RERANKER_MODEL_NAME,
            RERANKER_MODEL_REVISION.unwrap_or("main")
        )
    })
}

struct RerankCacheInner {
    map: HashMap<u128, f32>,
    order: VecDeque<u128>,
}

pub struct RerankScoreCache {
    inner: Mutex<RerankCacheInner>,
}

impl RerankScoreCache {
    fn new() -> Self {
        Self {
            inner: Mutex::new(RerankCacheInner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    fn key(query: &str, doc_name: &str, chunk_index: u32, text: &str) -> u128 {
        let text_hash = fnv1a_128(text.as_bytes());
        fnv1a_128(
            format!(
                "{}\n{}\n{}:{}\n{:x}",
                reranker_scope(),
                query,
                doc_name,
                chunk_index,
                text_hash
            )
            .as_bytes(),
        )
    }

    fn get(&self, query: &str, doc_name: &str, chunk_index: u32, text: &str) -> Option<f32> {
        let key = Self::key(query, doc_name, chunk_index, text);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .get(&key)
            .copied()
    }

    fn put(&self, query: &str, doc_name: &str, chunk_index: u32, text: &str, score: f32) {
        let key = Self::key(query, doc_name, chunk_index, text);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.map.contains_key(&key) {
            return;
        }
        inner.map.insert(key, score);
        inner.order.push_back(key);
        while inner.order.len() > RERANK_CACHE_CAPACITY {
            if let Some(oldest) = inner.order.pop_front() {
                inner.map.remove(&oldest);
            }
        }
    }
}

fn global_rerank_cache() -> &'static RerankScoreCache {
    static CACHE: OnceLock<RerankScoreCache> = OnceLock::new();
    CACHE.get_or_init(RerankScoreCache::new)
}

// ─── 推理后端（仅支持平台，统一 ort）───

type SessionType = ort::session::Session;

/// 精排器抽象（依赖倒置：检索管线只依赖 trait）。
pub trait Reranker: Send + Sync {
    /// 对候选集重排序：返回按相关性降序且过滤低分后的结果。
    ///
    /// - `min_score`：P(yes) 阈值，低于阈值的结果被丢弃（绝对值语义）
    /// - 失败返回 `Err`（模型缺失/推理失败），调用方应回退 RRF 排序
    fn rerank(
        &self,
        query: &str,
        candidates: &[SearchHit],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String>;
}

// ─── 全局缓存（Session 单例，与 embedding.rs 模式一致）───

static TOKENIZER_JSON: OnceLock<Vec<u8>> = OnceLock::new();
static MODEL_DIR: OnceLock<String> = OnceLock::new();
static GLOBAL_SESSION: OnceLock<Mutex<SessionType>> = OnceLock::new();
/// 原生窗口（仅日志；实际截断用 [`RERANK_MAX_SEQ`]）
static MAX_SEQ_LEN: OnceLock<usize> = OnceLock::new();
/// pad_token_id（config.json 缺失时读 tokenizer_config.json）
static PAD_TOKEN_ID: OnceLock<i64> = OnceLock::new();
/// KV cache 形状（Qwen3 导出物含 past_key_values.* 输入）
static KV_HEADS: OnceLock<usize> = OnceLock::new();
static KV_HEAD_DIM: OnceLock<usize> = OnceLock::new();
/// "yes" / "no" 词表 id（初始化后惰性解析并缓存）
static YES_NO_IDS: OnceLock<Result<(usize, usize), String>> = OnceLock::new();

/// 精排推理批大小：输出 `[batch, seq, vocab]` logits（vocab≈151k），
/// 单样本 seq=384 时约 230MB → **必须小批**。
const RERANK_BATCH: usize = 1;

/// 精排输入最大 token（**保留尾部**：判定位置在尾部；embedding 侧相反保留头部）
const RERANK_MAX_SEQ: usize = 384;

/// 形状分桶粒度（与 embedding 侧同理：减少唯一 shape，压低推理期内存尖峰）
const RERANK_SHAPE_BUCKET: usize = 64;

/// 精排任务指令（与 embedding 查询指令独立演进）
const RERANK_TASK: &str =
    "Given a web search query, retrieve relevant passages that answer the query";

fn kv_heads() -> usize {
    *KV_HEADS.get().unwrap_or(&8)
}
fn kv_head_dim() -> usize {
    *KV_HEAD_DIM.get().unwrap_or(&128)
}

fn get_pad_token_id() -> i64 {
    *PAD_TOKEN_ID.get().unwrap_or(&1)
}

/// 线程级 Tokenizer 缓存
fn with_tokenizer<F, R>(f: F) -> R
where
    F: FnOnce(&tokenizers::Tokenizer) -> R,
{
    thread_local! {
        static TOKENIZER: OnceLock<tokenizers::Tokenizer> = OnceLock::new();
    }
    TOKENIZER.with(|cache| {
        let tok = cache.get_or_init(|| {
            tokenizers::Tokenizer::from_bytes(
                TOKENIZER_JSON.get().expect("reranker 尚未初始化，请先调用 ensure_initialized"),
            )
            .expect("tokenizer.json 解析失败，请检查模型文件完整性")
        });
        f(tok)
    })
}

/// 构造 Qwen3-Reranker 的 ChatML 判定输入（官方模板）。
fn build_rerank_prompt(query: &str, doc: &str) -> String {
    format!(
        "<|im_start|>system\nJudge whether the Document meets the requirements based on the Query \
         and the Instruct provided. Note that the answer can only be \"yes\" or \"no\".<|im_end|>\n\
         <|im_start|>user\n<Instruct>: {}\n<Query>: {}\n<Document>: {}<|im_end|>\n\
         <|im_start|>assistant\n",
        RERANK_TASK, query, doc
    )
}

/// "yes" / "no" 在 Qwen 词表中的 id（惰性解析；缺失即明确报错）
fn yes_no_token_ids() -> Result<(usize, usize), String> {
    YES_NO_IDS
        .get_or_init(|| {
            with_tokenizer(|tok| {
                let yes = tok
                    .token_to_id("yes")
                    .ok_or_else(|| "Qwen3-Reranker 词表缺少 `yes` token".to_string())?;
                let no = tok
                    .token_to_id("no")
                    .ok_or_else(|| "Qwen3-Reranker 词表缺少 `no` token".to_string())?;
                Ok((yes as usize, no as usize))
            })
        })
        .clone()
}

// ─── ONNX Session 创建（Broker：GPU 优先 → CPU 回退）───

fn create_session(model_path: &Path) -> Result<SessionType, String> {
    let mut builder = ort::session::Session::builder(crate::core::embedding::ort_environment()?)
        .map_err(|e| format!("创建 ONNX Runtime 配置失败: {}", e))?;

    #[cfg(target_os = "windows")]
    {
        builder = builder
            .with_execution_providers([ort::ep::DirectML::default().build()])
            .map_err(|e| format!("设置 DirectML GPU 执行提供者失败: {}", e))?;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        builder = builder
            .with_execution_providers([ort::ep::CoreML::default().build()])
            .map_err(|e| format!("设置 CoreML GPU 执行提供者失败: {}", e))?;
    }

    match builder.commit_from_file(model_path) {
        Ok(session) => {
            log::info!("[reranker] 启用 GPU 推理（DirectML/CoreML），session 创建成功");
            Ok(session)
        }
        Err(gpu_err) => {
            log::warn!("[reranker] GPU 执行提供者初始化失败，回退 CPU: {}", gpu_err);
            ort::session::Session::builder(crate::core::embedding::ort_environment()?)
                .map_err(|e| format!("创建 ONNX Runtime 配置失败（CPU 回退）: {}", e))?
                .commit_from_file(model_path)
                .map_err(|e| format!("加载 ONNX 模型失败（CPU 回退后仍失败）: {}", e))
        }
    }
}

// ─── 批量推理（按名绑定输入，输出 logits）───

/// 执行一次推理，返回 logits：`[batch, seq, vocab]`（全词表导出）
/// 或 `[batch, vocab]`（仅末位导出；便于将来换 `num_logits_to_keep=1` 的图）。
fn run_batch(
    session: &mut SessionType,
    input_ids: Array2<i64>,
    attention_mask: Array2<i64>,
    position_ids: Array2<i64>,
) -> Result<ndarray::ArrayD<f32>, String> {
    let (batch, seq_len) = input_ids.dim();
    let declared: Vec<String> = session
        .inputs()
        .iter()
        .map(|i| i.name().to_string())
        .collect();
    // 输出名必须在 run 之前取：run 返回的 SessionOutputs 会独占借用 session
    let out_names: Vec<String> = session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect();

    let mut feeds: Vec<(String, ort::session::SessionInputValue<'static>)> =
        Vec::with_capacity(declared.len());
    for name in &declared {
        let value: ort::session::SessionInputValue<'static> = if name == "input_ids" {
            ort::value::Tensor::<i64>::from_array(input_ids.clone())
                .map_err(|e| format!("创建 input_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "attention_mask" {
            ort::value::Tensor::<i64>::from_array(attention_mask.clone())
                .map_err(|e| format!("创建 attention_mask 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "position_ids" {
            ort::value::Tensor::<i64>::from_array(position_ids.clone())
                .map_err(|e| format!("创建 position_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "token_type_ids" {
            ort::value::Tensor::<i64>::from_array(Array2::<i64>::zeros((batch, seq_len)))
                .map_err(|e| format!("创建 token_type_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name.starts_with("past_key_values.") {
            // KV cache 喂零长度（不参与注意力）；长度 1 会污染上下文
            let kv = ndarray::Array4::<f32>::zeros((batch, kv_heads(), 0, kv_head_dim()));
            ort::value::Tensor::<f32>::from_array(kv)
                .map_err(|e| format!("创建 KV cache 张量 {} 失败: {}", name, e))?
                .into_dyn()
                .into()
        } else {
            return Err(format!(
                "[reranker] ONNX 含未支持输入 `{}`（支持 input_ids/attention_mask/position_ids/token_type_ids/past_key_values.*）",
                name
            ));
        };
        feeds.push((name.clone(), value));
    }

    let outputs = session
        .run(feeds)
        .map_err(|e| format!("ONNX Runtime 推理失败: {}", e))?;
    if outputs.len() == 0 {
        return Err("ONNX Runtime 推理返回空输出".to_string());
    }

    let output = match out_names.iter().position(|n| n == "logits") {
        Some(idx) => &outputs[idx],
        None => &outputs[0],
    };
    output
        .try_extract_array::<f32>()
        .map_err(|e| format!("解析 logits 张量失败: {}", e))
        .map(|a| a.to_owned())
}

// ─── 初始化 ───

/// 初始化全局缓存：检查模型文件完整性，缓存 tokenizer.json 字节，创建 Session。
/// 幂等安全，重复调用无副作用（双检锁，与 embedding::ensure_initialized 一致）。
pub(crate) fn ensure_initialized(models_dir: &Path) -> Result<(), String> {
    if GLOBAL_SESSION.get().is_some() && MODEL_DIR.get().is_some() {
        return Ok(());
    }

    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if GLOBAL_SESSION.get().is_some() && MODEL_DIR.get().is_some() {
        return Ok(());
    }

    for (name, p) in [
        ("model.onnx", models_dir.join("model.onnx")),
        ("tokenizer.json", models_dir.join("tokenizer.json")),
        ("config.json", models_dir.join("config.json")),
    ] {
        if !p.exists() {
            return Err(format!("reranker 模型文件缺失: {} ({})", name, p.display()));
        }
    }

    let tokenizer_raw = std::fs::read(models_dir.join("tokenizer.json"))
        .map_err(|e| format!("读取 tokenizer.json 失败: {}", e))?;

    let config_raw = std::fs::read_to_string(models_dir.join("config.json"))
        .map_err(|e| format!("读取 config.json 失败: {}", e))?;
    let config: serde_json::Value =
        serde_json::from_str(&config_raw).map_err(|e| format!("解析 config.json 失败: {}", e))?;
    let ms = config["max_position_embeddings"].as_u64().unwrap_or(40960) as usize;
    let _ = MAX_SEQ_LEN.set(ms);
    // pad_token：Qwen3 config 没有 pad_token_id → 读 tokenizer_config
    let pt = crate::core::embedding::read_pad_token_id(models_dir, &config);
    let _ = PAD_TOKEN_ID.set(pt);
    let _ = KV_HEADS.set(config["num_key_value_heads"].as_u64().unwrap_or(8) as usize);
    let _ = KV_HEAD_DIM.set(config["head_dim"].as_u64().unwrap_or(128) as usize);

    let session = create_session(&models_dir.join("model.onnx"))?;

    let _ = TOKENIZER_JSON.set(tokenizer_raw);
    let _ = MODEL_DIR.set(models_dir.to_string_lossy().to_string());
    let _ = GLOBAL_SESSION.set(Mutex::new(session));

    // yes/no 词表位置是打分前提，初始化时显式校验一次（fail-fast）
    let _ = yes_no_token_ids()?;
    log::info!(
        "[reranker] 初始化完成（{}）, 目录: {}, 原生窗口: {}, pad: {}, kv_heads: {}, head_dim: {}",
        reranker_scope(),
        models_dir.display(),
        ms,
        pt,
        kv_heads(),
        kv_head_dim()
    );
    Ok(())
}

// ─── 本地 Qwen3-Reranker 实现 ───

/// 本地 Qwen3-Reranker-0.6B 精排器（ChatML 判定式打分）。
///
/// 无状态结构体：Session 为全局单例（`GLOBAL_SESSION`），实例可廉价共享。
pub struct LocalQwen3Reranker;

impl Reranker for LocalQwen3Reranker {
    fn rerank(
        &self,
        query: &str,
        candidates: &[SearchHit],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // B5：查缓存——已精排过的 (query, chunk) 直接复用分数，只推理未命中项
        let cache = global_rerank_cache();
        let cached_scores: Vec<Option<f32>> = candidates
            .iter()
            .map(|h| cache.get(query, &h.doc_name, h.chunk_index, &h.text))
            .collect();
        let need_infer: Vec<usize> = cached_scores
            .iter()
            .enumerate()
            .filter_map(|(i, s)| if s.is_none() { Some(i) } else { None })
            .collect();
        // 🔴 修复：初始分数数组必须保留缓存命中分（否则混合批次中缓存项被阈值丢弃）
        let mut scores = scores_from_cache(&cached_scores);
        if need_infer.is_empty() {
            log::debug!("[reranker] 全部 {} 条候选命中缓存，跳过推理", candidates.len());
            return Self::assemble(query, candidates, &scores, min_score);
        }

        let models_dir = reranker_cache_dir();
        ensure_initialized(&models_dir)?;

        let session_mutex = GLOBAL_SESSION
            .get()
            .ok_or_else(|| "reranker 未初始化".to_string())?;

        // ── 1. 构造 ChatML 输入并分词（保留尾部）──
        let prompts: Vec<(usize, String)> = need_infer
            .iter()
            .map(|&i| {
                let h = &candidates[i];
                let passage = if h.doc_name.is_empty() {
                    h.text.clone()
                } else {
                    format!("{}\n{}", h.doc_name, h.text)
                };
                (i, build_rerank_prompt(query, &passage))
            })
            .collect();

        let mut items: Vec<(usize, Vec<i64>, Vec<i64>)> = Vec::with_capacity(prompts.len());
        for (idx, prompt) in &prompts {
            let (ids, mask) = with_tokenizer(|tok| -> Result<(Vec<i64>, Vec<i64>), String> {
                // ChatML 标记已包含在文本里 → 关闭自动 special tokens
                let enc = tok
                    .encode(prompt.as_str(), false)
                    .map_err(|e| format!("分词失败: {}", e))?;
                let mut ids: Vec<i64> = enc.get_ids().iter().map(|&id| id as i64).collect();
                let mut mask: Vec<i64> = enc
                    .get_attention_mask()
                    .iter()
                    .map(|&m| m as i64)
                    .collect();
                if ids.len() > RERANK_MAX_SEQ {
                    let cut = ids.len() - RERANK_MAX_SEQ;
                    ids.drain(0..cut);
                    mask.drain(0..cut);
                }
                if ids.is_empty() {
                    return Err("精排输入分词为空".to_string());
                }
                Ok((ids, mask))
            })?;
            items.push((*idx, ids, mask));
        }

        // ── 2. 分组（长度相近的一组，降低 padding 浪费）──
        items.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()));
        let groups: Vec<&[(usize, Vec<i64>, Vec<i64>)]> = items.chunks(RERANK_BATCH).collect();

        // ── 3. 获取 Session + yes/no id ──
        let mut session = session_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let (yes_id, no_id) = yes_no_token_ids()?;

        // ── 4. 批量推理 → P(yes) ──
        for group in groups {
            let group_size = group.len();
            let raw_max_len = group
                .iter()
                .map(|(_, ids, _)| ids.len())
                .max()
                .unwrap_or(1);
            // 形状分桶：向上取整，减少唯一 shape（见 RERANK_SHAPE_BUCKET 注释）
            let max_len = raw_max_len.div_ceil(RERANK_SHAPE_BUCKET) * RERANK_SHAPE_BUCKET;
            let pad_id = get_pad_token_id();

            let mut ids_flat = Vec::with_capacity(group_size * max_len);
            let mut mask_flat = Vec::with_capacity(group_size * max_len);
            let mut pos_flat = Vec::with_capacity(group_size * max_len);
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
                        ids_flat.push(pad_id);
                        mask_flat.push(0i64);
                        pos_flat.push(0i64);
                    }
                }
            }

            let input_ids = Array2::from_shape_vec((group_size, max_len), ids_flat)
                .map_err(|e| format!("构建 input_ids 失败: {}", e))?;
            let attention_mask = Array2::from_shape_vec((group_size, max_len), mask_flat)
                .map_err(|e| format!("构建 attention_mask 失败: {}", e))?;
            let position_ids = Array2::from_shape_vec((group_size, max_len), pos_flat)
                .map_err(|e| format!("构建 position_ids 失败: {}", e))?;

            let logits = run_batch(&mut session, input_ids, attention_mask, position_ids)?;
            let shape = logits.shape().to_vec();

            // 支持两种导出：3D 全词表 [b, seq, vocab] 与 2D 仅末位 [b, vocab]
            let (vocab, last_dim_is_vocab) = match shape.len() {
                3 if shape[0] == group_size => (shape[2], false),
                2 if shape[0] == group_size => (shape[1], true),
                _ => {
                    return Err(format!(
                        "[reranker] 意外的 logits 形状: {:?}, 期望 ({}, seq, vocab) 或 ({}, vocab)",
                        shape, group_size, group_size
                    ));
                }
            };
            // 越界检查必须在索引之前（先索引会 panic）
            if yes_id >= vocab || no_id >= vocab {
                return Err(format!(
                    "[reranker] yes/no token id 超出词表: yes={} no={} vocab={}（导出物与 tokenizer 不匹配）",
                    yes_id, no_id, vocab
                ));
            }

            for (gi, (orig_idx, ids, _)) in group.iter().enumerate() {
                let (yes, no) = if last_dim_is_vocab {
                    (logits[[gi, yes_id]], logits[[gi, no_id]])
                } else {
                    let last = ids.len().saturating_sub(1).min(shape[1].saturating_sub(1));
                    (logits[[gi, last, yes_id]], logits[[gi, last, no_id]])
                };
                // P(yes) = sigmoid(logit_yes - logit_no)
                scores[*orig_idx] = 1.0 / (1.0 + (-(yes - no)).exp());
            }
        }

        // ── 5. 写缓存 + 过滤低分 + 按分数降序 ──
        for &i in &need_infer {
            cache.put(
                query,
                &candidates[i].doc_name,
                candidates[i].chunk_index,
                &candidates[i].text,
                scores[i],
            );
        }
        Self::assemble(query, candidates, &scores, min_score)
    }
}

impl LocalQwen3Reranker {
    /// 组装结果：阈值过滤后**与 RRF 分数融合**再排序（缓存与推理路径共用）。
    ///
    /// 为什么融合而不是纯替换：实测纯精排排序会把 RRF 已经排对的关键词命中挤出 top-10
    /// （技术子集 Recall@10 0.831→0.764）。融合保留两路信号：
    /// `score = (1-α)·RRF + α·P(yes)`。
    fn assemble(
        query: &str,
        candidates: &[SearchHit],
        scores: &[f32],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String> {
        /// 精排融合权重（0=纯 RRF；1=纯精排）。
        /// 0.35：技术子集实测在"召回不降"与"排序不劣"之间的折中（0.5 时 MRR 掉 8pp）。
        const RERANK_BLEND: f32 = 0.35;

        let mut reranked: Vec<(SearchHit, f32)> = candidates
            .iter()
            .cloned()
            .zip(scores.iter())
            // 阈值作用在 P(yes) 上（精排自己的相关性判断），不作用于融合分
            .filter(|(_, s)| **s >= min_score)
            .map(|(mut h, s)| {
                let rrf = h.score;
                let blended = (1.0 - RERANK_BLEND) * rrf + RERANK_BLEND * s;
                h.score = blended;
                h.score_rerank = Some(*s);
                (h, blended)
            })
            .collect();
        reranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        log::info!(
            "[reranker] query='{}' candidates={} 通过阈值({})={}（融合α={}）",
            query,
            candidates.len(),
            min_score,
            reranked.len(),
            RERANK_BLEND
        );

        Ok(reranked.into_iter().map(|(h, _)| h).collect())
    }
}

/// 由缓存命中分数构建初始分数数组：命中位取缓存分，未命中位为 0.0（由推理回填）。
fn scores_from_cache(cached_scores: &[Option<f32>]) -> Vec<f32> {
    let mut scores = vec![0.0f32; cached_scores.len()];
    for (i, s) in cached_scores.iter().enumerate() {
        if let Some(v) = s {
            scores[i] = *v;
        }
    }
    scores
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(text: &str, chunk_index: u32) -> SearchHit {
        SearchHit {
            text: text.to_string(),
            doc_name: "doc.md".to_string(),
            chunk_index,
            score: 0.0,
            score_vec: 0.0,
            score_bm25: 0.0,
            path_json: None,
            sentence_window: None,
            symbol_name: None,
            symbol_kind: None,
            chunk_type: None,
            tags: None,
            source_kind: None,
            converter: None,
            page_start: None,
            page_end: None,
            source_spans: None,
            table_headers: None,
            score_rerank: None,
            query_sources: Vec::new(),
        }
    }

    /// 🔴-2 回归：混合批次中缓存命中项分数必须保留。
    #[test]
    fn scores_from_cache_preserves_cached_hits_in_mixed_batch() {
        let cached = vec![Some(0.6), None, Some(0.4)];
        let scores = scores_from_cache(&cached);
        assert_eq!(scores, vec![0.6, 0.0, 0.4], "缓存命中分不得被清零");
    }

    /// 🔴-2 回归：assemble 用合并后的分数过滤——缓存命中项必须存活且排前。
    #[test]
    fn assemble_keeps_cached_score_candidates() {
        let candidates = vec![
            hit("缓存命中A", 1),
            hit("未命中推理成功", 2),
            hit("缓存命中B", 3),
        ];
        let scores = vec![0.6, 0.7, 0.4];
        let out = LocalQwen3Reranker::assemble("查询", &candidates, &scores, 0.2).unwrap();
        let names: Vec<&str> = out.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(names, vec!["未命中推理成功", "缓存命中A", "缓存命中B"], "按分数降序");
        for h in &out {
            assert!(h.score_rerank.is_some(), "精排输出必须写 score_rerank");
        }

        let scores_zeroed = vec![0.0, 0.7, 0.0];
        let out2 = LocalQwen3Reranker::assemble("查询", &candidates, &scores_zeroed, 0.2).unwrap();
        assert_eq!(out2.len(), 1, "缓存分被清零时命中项会被阈值丢弃（修复前缺陷）");
        assert_eq!(out2[0].text, "未命中推理成功");
    }

    /// 阈值边界：等于 min_score 的候选保留，低于的丢弃
    #[test]
    fn assemble_threshold_boundary() {
        let candidates = vec![hit("恰好等于阈值", 1), hit("低于阈值", 2)];
        let out = LocalQwen3Reranker::assemble("q", &candidates, &[0.2, 0.199], 0.2).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "恰好等于阈值");
    }

    /// 缓存键随模型身份与正文变化隔离
    #[test]
    fn cache_key_is_model_scoped() {
        let k1 = RerankScoreCache::key("q", "doc.md", 1, "正文");
        let k2 = RerankScoreCache::key("q", "doc.md", 1, "正文");
        assert_eq!(k1, k2, "同输入同模型必须稳定");
        assert_ne!(
            RerankScoreCache::key("q", "doc.md", 1, "正文2"),
            k1,
            "正文变化必须换键"
        );
    }
}
