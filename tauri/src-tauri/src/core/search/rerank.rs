//! 精排层：本地 Cross-Encoder（**bge-reranker-base**，XLM-R base，FP32）。
//!
//! # 为什么是它
//!
//! 2026-12-12 Phase 0 实测（`retrieval_eval/phase0/*.json`）：
//! - **20 候选 ≈ 430 ms**（≈22 ms/候选）：输出只有 `[B,1]` logits，没有全词表解码；
//! - 在 Qwen3-Embedding 候选上 **MRR +8.7pp / NDCG +5.4pp**；
//! 对比被替换的 Qwen3-Reranker（**420 ms/候选**、全词表 233MB logits 且要拷两份）快约 19×。
//!
//! # 打分语义
//!
//! `sigmoid(logit)` ∈ (0,1) 为相关性分，写入 `SearchHit.score_rerank`；
//! 最终排序分 = `(1-α)·归一化RRF + α·sigmoid`（见 [`LocalBgeReranker::assemble`]）。
//! 两路分数都已在 [0,1]（`rrf_fuse` 按批内最高分归一；sigmoid 天然 0~1），可直接线性加权。
//!
//! # 降级策略
//!
//! 模型缺失 / 推理失败返回 `Err`，调用方回退 RRF 排序（检索永不阻断）。

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use ndarray::Array2;
use tokenizers::{Tokenizer, TruncationDirection, TruncationParams, TruncationStrategy};

use crate::core::db::lance::SearchHit;
use crate::core::db::utils::fnv1a_128;
use crate::core::model_download::{reranker_cache_dir, RERANKER_MODEL_NAME, RERANKER_MODEL_REVISION};

// ─── 精排分数缓存（重复查询 + 相同候选 → 跳过推理）───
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

// ─── 推理后端（统一 ort，见 core::onnx）───

type SessionType = ort::session::Session;

/// 精排器抽象（依赖倒置：检索管线只依赖 trait）。
pub trait Reranker: Send + Sync {
    /// 对候选集重排序：返回按相关性降序且过滤低分后的结果。
    ///
    /// - `min_score`：`sigmoid(logit)` 阈值，低于阈值的结果被丢弃（绝对值语义）
    /// - 失败返回 `Err`（模型缺失/推理失败），调用方应回退 RRF 排序
    fn rerank(
        &self,
        query: &str,
        candidates: &[SearchHit],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String>;
}

// ─── 全局缓存（Session 单例）───

static TOKENIZER_JSON: OnceLock<Vec<u8>> = OnceLock::new();
static MODEL_DIR: OnceLock<String> = OnceLock::new();
static SESSION: crate::core::onnx::idle::IdleSlot<SessionType> =
    crate::core::onnx::idle::IdleSlot::new("reranker");
static PAD_TOKEN_ID: OnceLock<i64> = OnceLock::new();

/// 精排推理批大小：输出只有 `[B,1]`，batch 16 在 8GB 卡上余量充足。
const RERANK_BATCH: usize = 16;

/// 精排输入最大 token（cross-encoder 的 `[CLS] q [SEP] d [SEP]`，**只截 second**，query 保完整）
pub(crate) const RERANK_MAX_SEQ: usize = 512;

/// 形状分桶粒度（与 embedding 侧同理：减少唯一 shape，压低推理期内存尖峰）
const RERANK_SHAPE_BUCKET: usize = 64;

/// 精排会话的显存门槛（MiB）：权重 1.06GB + 激活，低于此值不上 GPU。
const RERANK_MIN_FREE_VRAM_MB: u64 = 1800;

fn get_pad_token_id() -> i64 {
    *PAD_TOKEN_ID.get().unwrap_or(&1)
}

/// 进程级 Tokenizer（构造时即挂上 `only_second` 截断）。
///
/// 早先是 `thread_local!`：`rerank()` 跑在 `spawn_blocking` 线程池里，线程轮换会导致
/// **每次调用都重新解析 16MB 的 tokenizer.json**（debug 构建 ~200-400ms/次），
/// 实测把 10 候选的精排从 ~450ms 拖到 ~780ms。`Tokenizer::encode(&self)` 线程安全，
/// 直接用进程级单例即可。
fn with_tokenizer<F, R>(f: F) -> R
where
    F: FnOnce(&Tokenizer) -> R,
{
    static TOKENIZER: OnceLock<Tokenizer> = OnceLock::new();
    let tok = TOKENIZER.get_or_init(|| {
        let mut tok = Tokenizer::from_bytes(
            TOKENIZER_JSON
                .get()
                .expect("reranker 尚未初始化，请先调用 ensure_initialized"),
        )
        .expect("tokenizer.json 解析失败，请检查模型文件完整性");
        tok.with_truncation(Some(TruncationParams {
            max_length: RERANK_MAX_SEQ,
            strategy: TruncationStrategy::OnlySecond,
            stride: 0,
            direction: TruncationDirection::Right,
        }))
        .expect("设置 reranker 截断参数失败");
        tok
    });
    f(tok)
}

// ─── 初始化 ───

/// 初始化全局缓存：检查模型文件完整性，缓存 tokenizer.json 字节，创建 Session。
/// 幂等安全，重复调用无副作用（双检锁，与 embedding::ensure_initialized 一致）。
pub(crate) fn ensure_initialized(models_dir: &Path) -> Result<(), String> {
    if MODEL_DIR.get().is_some() {
        return Ok(());
    }

    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if MODEL_DIR.get().is_some() {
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
    // XLM-R：pad_token_id 在 config 里；缺失时回退 1（<pad>）
    let pt = config["pad_token_id"]
        .as_i64()
        .unwrap_or_else(|| crate::core::embedding::read_pad_token_id(models_dir, &config));
    let _ = PAD_TOKEN_ID.set(pt);


    let _ = TOKENIZER_JSON.set(tokenizer_raw);
    let _ = MODEL_DIR.set(models_dir.to_string_lossy().to_string());
    crate::core::onnx::idle::register(&SESSION);
    // 首次加载：建会话（空闲卸载后由 `SESSION.acquire` 重建）
    drop(SESSION.acquire(build_reranker_session)?);
    log::info!(
        "[reranker] 初始化完成（{}）, 目录: {}, pad: {}, max_seq: {}",
        reranker_scope(),
        models_dir.display(),
        pt,
        RERANK_MAX_SEQ
    );
    Ok(())
}

/// 建/重建精排会话（空闲卸载后由 `SESSION.acquire` 调用；每次加载都重新做 EP 决策）。
fn build_reranker_session() -> Result<SessionType, String> {
    let dir = MODEL_DIR
        .get()
        .ok_or_else(|| "reranker 未初始化".to_string())?;
    let model_path = Path::new(dir).join("model.onnx");
    crate::core::onnx::build_session(&crate::core::onnx::SessionSpec {
        model_path: &model_path,
        label: "reranker",
        ep: crate::core::onnx::EpPolicy::Auto,
        min_free_vram_mb: RERANK_MIN_FREE_VRAM_MB,
    })
}

// ─── 本地 BGE Cross-Encoder 实现 ───

/// 本地 bge-reranker-base Cross-Encoder 精排器。
///
/// 关闭精排开关时立即卸载会话（释放显存）；空闲卸载仍由后台清理线程负责。
///
/// 返回是否真的卸载了（原本未加载 → false）。下次启用时 `SESSION.acquire` 会自动重建。
pub(crate) fn unload_now() -> bool {
    let was_loaded = SESSION.is_loaded();
    let freed = SESSION.force_unload();
    if was_loaded && !freed {
        log::debug!("[reranker] 卸载请求与并发加载竞争，本次未卸载");
    }
    freed
}

/// 当前进程是否持有已加载的精排会话（供「模型信息」卡片展示状态）。
pub(crate) fn is_loaded() -> bool {
    SESSION.is_loaded()
}

/// 无状态结构体：Session 由进程级 [`SESSION`] 槽管理（惰性加载 + 空闲 20 分钟卸载），实例可廉价共享。
pub struct LocalBgeReranker {
    /// 融合权重 α：`score = (1-α)·归一化RRF + α·sigmoid`（来自 IndexerConfig::rerank_blend）
    pub blend: f32,
}

impl Reranker for LocalBgeReranker {
    fn rerank(
        &self,
        query: &str,
        candidates: &[SearchHit],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // 查缓存——已精排过的 (query, chunk) 直接复用分数，只推理未命中项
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
        // 初始分数数组保留缓存命中分（否则混合批次中缓存项被阈值丢弃）
        let mut scores = scores_from_cache(&cached_scores);
        if need_infer.is_empty() {
            log::debug!("[reranker] 全部 {} 条候选命中缓存，跳过推理", candidates.len());
            return Self::assemble(self.blend, query, candidates, &scores, min_score);
        }

        let models_dir = reranker_cache_dir();
        ensure_initialized(&models_dir)?;

        // ── 1. 构造 pair 并分词：query 完整，passage 只截 second ──
        // passage 前缀拼 doc_name：文件名是文档主题强信号（feature 化，替代手工加分）
        let mut items: Vec<(usize, Vec<i64>, Vec<i64>)> = Vec::with_capacity(need_infer.len());
        for &i in &need_infer {
            let h = &candidates[i];
            let passage = if h.doc_name.is_empty() {
                h.text.clone()
            } else {
                format!("{}\n{}", h.doc_name, h.text)
            };
            let (ids, mask) = with_tokenizer(|tok| -> Result<(Vec<i64>, Vec<i64>), String> {
                let enc = tok
                    .encode((query, passage.as_str()), true)
                    .map_err(|e| format!("pair 分词失败: {}", e))?;
                let ids: Vec<i64> = enc.get_ids().iter().map(|&v| v as i64).collect();
                let mask: Vec<i64> = enc
                    .get_attention_mask()
                    .iter()
                    .map(|&v| v as i64)
                    .collect();
                if ids.is_empty() {
                    return Err("精排输入分词为空".to_string());
                }
                Ok((ids, mask))
            })?;
            items.push((i, ids, mask));
        }

        // ── 2. 按长度降序分组，降低 padding 浪费 ──
        items.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()));

        // ── 3. 批量推理 → sigmoid ──
        // 取用会话：已卸载（空闲超时）则在此重建；guard 持锁到本次精排结束
        let mut session = SESSION.acquire(build_reranker_session)?;
        let declared = crate::core::onnx::feed::input_names(&session);
        let out_names = crate::core::onnx::feed::output_names(&session);

        let mut start = 0usize;
        while start < items.len() {
            let end = (start + RERANK_BATCH).min(items.len());
            let group = &items[start..end];
            let raw_max = group.iter().map(|(_, ids, _)| ids.len()).max().unwrap_or(1);
            let max_len = raw_max.div_ceil(RERANK_SHAPE_BUCKET) * RERANK_SHAPE_BUCKET;
            let bs = group.len();
            let pad_id = get_pad_token_id();

            let mut ids_flat = Vec::with_capacity(bs * max_len);
            let mut mask_flat = Vec::with_capacity(bs * max_len);
            for (_, ids, mask) in group {
                for j in 0..max_len {
                    if j < ids.len() {
                        ids_flat.push(ids[j]);
                        mask_flat.push(mask[j]);
                    } else {
                        ids_flat.push(pad_id);
                        mask_flat.push(0);
                    }
                }
            }

            let input_ids = Array2::from_shape_vec((bs, max_len), ids_flat)
                .map_err(|e| format!("构建 input_ids 失败: {}", e))?;
            let attention_mask = Array2::from_shape_vec((bs, max_len), mask_flat)
                .map_err(|e| format!("构建 attention_mask 失败: {}", e))?;

            // position_ids 仅在被声明时才需要（XLM-R/BERT 不需要），这里传占位
            let position_ids = Array2::<i64>::zeros((bs, max_len));
            let feeds = crate::core::onnx::feed::build(
                &declared,
                crate::core::onnx::feed::BatchTensors {
                    input_ids,
                    attention_mask,
                    position_ids,
                    kv: None,
                },
            )?;
            let outputs = session
                .run(feeds)
                .map_err(|e| format!("ONNX Runtime 推理失败: {}", e))?;
            if outputs.len() == 0 {
                return Err("ONNX Runtime 推理返回空输出".to_string());
            }
            let idx = crate::core::onnx::feed::select_output(&out_names, "logits");
            let logits = outputs[idx]
                .try_extract_array::<f32>()
                .map_err(|e| format!("解析 logits 张量失败: {}", e))?;
            let shape = logits.shape().to_vec();
            if shape.is_empty() || shape[0] != bs {
                return Err(format!(
                    "[reranker] 意外的 logits 形状: {:?}, 期望首维 = {}",
                    shape, bs
                ));
            }
            let is_2d = shape.len() == 2;
            for (gi, (orig, _, _)) in group.iter().enumerate() {
                let raw = if is_2d { logits[[gi, 0]] } else { logits[gi] };
                scores[*orig] = 1.0 / (1.0 + (-raw).exp());
            }
            start = end;
        }

        // ── 4. 写缓存 ──
        for &i in &need_infer {
            cache.put(
                query,
                &candidates[i].doc_name,
                candidates[i].chunk_index,
                &candidates[i].text,
                scores[i],
            );
        }
        Self::assemble(self.blend, query, candidates, &scores, min_score)
    }
}

impl LocalBgeReranker {
    /// 组装结果：阈值过滤 + **归一化后**与 RRF 融合排序（缓存与推理路径共用）。
    ///
    /// 旧实现 `0.65·RRF + 0.35·sigmoid` 跨量纲相加（RRF≈1e-2、sigmoid≈1e-1..1），
    /// 实际等价于纯精排排序，α 没有物理意义。现在先把 RRF 分在**本批候选内** min-max
    /// 归一到 [0,1]，再线性融合；α 才真正表示"两路信号的相对权重"。
    fn assemble(
        blend: f32,
        query: &str,
        candidates: &[SearchHit],
        scores: &[f32],
        min_score: f32,
    ) -> Result<Vec<SearchHit>, String> {
        // α 由 IndexerConfig::rerank_blend 提供（Phase 5 按三套评测集校准）
        let rerank_blend = blend.clamp(0.0, 1.0);

        // RRF 分**已经是 [0,1]**（`rrf_fuse` 已按本批最高分归一），这里直接用，
        // 不能再做一次 min-max —— 二次归一化会把 1.0 vs 0.95 放大成 1.0 vs 0.0，
        // 让 RRF 退化成"纯相对排名"，α 的含义失真。
        let norm = |v: f32| -> f32 { v.clamp(0.0, 1.0) };

        let mut reranked: Vec<(SearchHit, f32)> = candidates
            .iter()
            .cloned()
            .zip(scores.iter())
            // 阈值作用在 sigmoid 上（精排自己的相关性判断），不作用于融合分
            .filter(|(_, s)| **s >= min_score)
            .map(|(mut h, s)| {
                let blended = (1.0 - rerank_blend) * norm(h.score) + rerank_blend * s;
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
            rerank_blend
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

    fn hit(text: &str, chunk_index: u32, score: f32) -> SearchHit {
        SearchHit {
            text: text.to_string(),
            doc_name: "doc.md".to_string(),
            doc_id: None,
            version_id: None,
            chunk_id: None,
            chunk_index,
            score,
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

    /// 缓存命中分不得被清零（混合批次回归）
    #[test]
    fn scores_from_cache_preserves_cached_hits_in_mixed_batch() {
        let cached = vec![Some(0.6), None, Some(0.4)];
        assert_eq!(scores_from_cache(&cached), vec![0.6, 0.0, 0.4]);
    }

    /// assemble：缓存命中项必须存活并通过阈值，且 `score_rerank` 有值；排序由两路加权决定
    #[test]
    fn assemble_keeps_cached_score_candidates() {
        let candidates = vec![
            hit("缓存命中A", 1, 0.02),
            hit("未命中推理成功", 2, 0.01),
            hit("缓存命中B", 3, 0.03),
        ];
        let out = LocalBgeReranker::assemble(0.5, "查询", &candidates, &[0.6, 0.7, 0.4], 0.2).unwrap();
        assert_eq!(out.len(), 3, "缓存命中项不得因分数被清零而丢弃");
        for h in &out {
            assert!(h.score_rerank.is_some(), "精排输出必须写 score_rerank");
        }
        // 融合排序（两路均为 [0,1]，α=0.5）：
        //   A: 0.5·0.02 + 0.5·0.6 = 0.310
        //   B: 0.5·0.01 + 0.5·0.7 = 0.355
        //   C: 0.5·0.03 + 0.5·0.4 = 0.215
        let names: Vec<&str> = out.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(names, vec!["未命中推理成功", "缓存命中A", "缓存命中B"]);

        let out2 = LocalBgeReranker::assemble(0.5, "查询", &candidates, &[0.0, 0.7, 0.0], 0.2).unwrap();
        assert_eq!(out2.len(), 1, "低于阈值的候选被丢弃");
        assert_eq!(out2[0].text, "未命中推理成功");
    }

    /// 阈值边界：等于 min_score 保留，低于丢弃
    #[test]
    fn assemble_threshold_boundary() {
        let candidates = vec![hit("恰好等于阈值", 1, 0.02), hit("低于阈值", 2, 0.01)];
        let out = LocalBgeReranker::assemble(0.5, "q", &candidates, &[0.2, 0.199], 0.2).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "恰好等于阈值");
    }

    /// 归一化融合：RRF 与 sigmoid 都参与排序（同 sigmoid 时高 RRF 者在前）
    #[test]
    fn assemble_blends_normalized_rrf() {
        let candidates = vec![hit("高RRF低精排", 1, 0.030), hit("低RRF高精排", 2, 0.010)];
        // 精排分相同 → 排序必须由归一化后的 RRF 决定（若未归一化，RRF 差异会被淹没）
        let out = LocalBgeReranker::assemble(0.5, "q", &candidates, &[0.5, 0.5], 0.0).unwrap();
        assert_eq!(out[0].text, "高RRF低精排");
        assert_eq!(out[1].text, "低RRF高精排");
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
