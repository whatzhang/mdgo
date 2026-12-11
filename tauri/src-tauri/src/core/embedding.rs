use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use ndarray::{Array2, s};
use rayon::prelude::*;

// ─── 推理后端（仅支持平台：Windows / macOS Apple Silicon）───
//
// 支持平台统一使用 ort crate，通过原生 ONNX Runtime + GPU 加速
// （Windows: DirectML / macOS ARM: CoreML）。
// Intel Mac 与 Linux 的 tract-onnx 后端已移除（平台收敛，见
// docs/Embedding Pipeline V2-Qwen3原生重构设计.md）。

type SessionType = ort::session::Session;

/// 从 config.json 加载的实际 hidden_size，初始化为 512 作为安全默认值
static HIDDEN_SIZE: OnceLock<usize> = OnceLock::new();
/// 从 config.json 读取 hidden_size，未初始化时返回 512
fn get_hidden_size() -> usize {
    *HIDDEN_SIZE.get().unwrap_or(&512)
}
/// 从 config.json 加载的实际 max_position_embeddings，初始化为 512 作为安全默认值
static MAX_SEQ_LEN: OnceLock<usize> = OnceLock::new();
/// 从 config.json 读取 max_position_embeddings，未初始化时返回 512
pub(crate) fn get_max_seq_len() -> usize {
    *MAX_SEQ_LEN.get().unwrap_or(&512)
}

// ─── 截断可观测性（P0-1：消灭静默截断）───
//
// 分块层（TokenBudgetValidator）负责消灭"常见超限"；embedding 层保留截断作为
// 最后兜底（原子块超限等），但每次截断都会计数并告警，绝不静默。
// 索引流程在窗口内 reset/read（indexer::index_all / index_unindexed），
// 统计进入 KbIndexResult.truncated_chunks 供 UI 展示。

/// 进程内累计被截断的文本条数（embedding 层兜底计数）
static EMBED_TRUNCATED: AtomicU64 = AtomicU64::new(0);
/// 🟠 L6 修复：基线快照（reset 时记录，读取返回窗口内增量）——watcher 增量路径
/// 也在累计全局计数，硬清零会让 index_all 窗口混入窗口外数据。
static EMBED_TRUNCATED_BASE: AtomicU64 = AtomicU64::new(0);

/// 重置截断计数基线（索引窗口开始时调用）
pub(crate) fn reset_embedding_truncated_count() {
    EMBED_TRUNCATED_BASE.store(EMBED_TRUNCATED.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// 读取窗口内截断计数（当前值 − 基线）
pub(crate) fn embedding_truncated_count() -> u64 {
    EMBED_TRUNCATED
        .load(Ordering::Relaxed)
        .saturating_sub(EMBED_TRUNCATED_BASE.load(Ordering::Relaxed))
}
/// 输出的向量维度，等于模型的 hidden_size
pub fn get_embedding_dimension() -> usize {
    get_hidden_size()
}

/// 模型显示名称（从 MODEL_DIR 目录名提取，如 qwen3-embedding-0.6b）
pub fn get_model_name() -> String {
    MODEL_DIR
        .get()
        .and_then(|d| std::path::Path::new(d).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("qwen3-embedding-0.6b")
        .to_string()
}

/// embedding 配置版本：pooling / 归一化 / 查询指令模板的组合版本。
/// 任何一项变化都必须让缓存键失效（与 `model_fingerprint` 一起构成完整身份）。
pub const EMBCFG_VERSION: &str = "qwen3-lasttoken-l2-instr-v1";

/// 进程内模型指纹缓存（首次初始化时由 `MODEL_DIR` 计算，避免每个缓存键都读盘）
static MODEL_FINGERPRINT: OnceLock<String> = OnceLock::new();

/// 当前模型指纹（未初始化时返回 `"uninitialized"`，仅影响缓存命中率不影响正确性）。
pub fn get_model_fingerprint_cached() -> String {
    MODEL_FINGERPRINT
        .get()
        .cloned()
        .or_else(|| {
            MODEL_DIR
                .get()
                .map(|d| get_model_fingerprint(std::path::Path::new(d)))
        })
        .unwrap_or_else(|| "uninitialized".to_string())
}

/// 从 config.json 加载的 pad_token_id，初始化为 0 作为安全默认值
static PAD_TOKEN_ID: OnceLock<i64> = OnceLock::new();
/// 从 config.json 读取 pad_token_id，未初始化时返回 0
fn get_pad_token_id() -> i64 {
    *PAD_TOKEN_ID.get().unwrap_or(&0)
}

/// KV cache 形状参数（Qwen3 导出物含 `past_key_values.*` 输入，需喂零长度张量）。
/// `num_key_value_heads` 默认 8，`head_dim` 默认 128（Qwen3-0.6B）。
static KV_HEADS: OnceLock<usize> = OnceLock::new();
static KV_HEAD_DIM: OnceLock<usize> = OnceLock::new();
fn kv_heads() -> usize {
    *KV_HEADS.get().unwrap_or(&8)
}
fn kv_head_dim() -> usize {
    *KV_HEAD_DIM.get().unwrap_or(&128)
}

/// 每个推理批次的文本数（长度相近的文本分在一组）
///
/// 0.6B FP32 + DirectML 下 batch128 会在 MultiHeadAttention 上 OOM
/// （`8007000E`，长序列注意力工作区放不下），因此降到 16；
/// 仍有 `run_group_resilient` 兜底：失败时二分重试，单条仍失败才向上报错。
const BATCH_SIZE: usize = 16;

/// 形状分桶（shape bucketing）：组内 `max_len` 向上取整到该粒度。
///
/// 全量索引期间内存尖峰的主因之一是**唯一 shape 过多**：每个新 (batch, seq)
/// 组合都要走一次推理引擎的算子/图准备与缓冲池扩容（ORT-DML 尤甚），
/// 峰值可达稳态的 2 倍（实测 docs 语料：批后稳态 4.1GB vs 推理期尖峰 8.2GB）。
/// 分桶把几百个唯一 shape 收敛到个位数，代价是每组多补 ≤63 个 pad 列
/// （attention 对 pad 列有 mask 屏蔽，语义无损；实测 padding 浪费 <8%）。
const SHAPE_BUCKET: usize = 64;

/// 运行期**自适应批上限**（DML OOM 防御），**按序列长度分档**。
///
/// 实测：DML readback heap 在长序列批上会 `8007000E`（内存不足），失败后二分重试
/// 虽能完成，但**每个新批次都从 BATCH_SIZE 重新触发 OOM+二分**，是全量索引变慢的主因。
/// 这里把二分得到的安全值按档位持久化：一旦某档尺寸失败，后续同档批次直接用更小的上限。
///
/// 2026-12-11 重构（两点）：
/// 1. **分档**：注意力工作区 ≈ batch × seq²，短 chunk（代码/行内注释，≤256 token）
///    用 64 条一批才能喂满 GPU，而长序列仍保守用 16；旧实现一刀切 16，短块占比高的
///    语料 GPU 利用率显著偏低。
/// 2. **可回档**：旧实现只降不升，一次 OOM 就让整个进程余生都用小批（吞吐永久损失）。
///    现在某档连续成功 `CAP_RECOVER_AFTER` 组后 +1，逐步试探回到该档初始上限。
const TIER_UPPER_BOUNDS: [usize; 3] = [256, 512, usize::MAX];
/// 初始批上限（保守取值：输出张量 ≈ batch×seq×1024×4B，且注意力工作区 ≈ batch×seq²）
///
/// - 档 0（≤256 token）：32 条（输出 ≈33MB，与旧的 16×448 同量级）
/// - 档 1（≤512 token）：16 条（与改造前一致，不冒进）
/// - 档 2（>512）：16 条（长序列注意力最贵，维持原值）
const TIER_INITIAL_CAPS: [usize; 3] = [32, BATCH_SIZE, BATCH_SIZE];
static TIER_CAPS: [AtomicUsize; 3] = [
    AtomicUsize::new(TIER_INITIAL_CAPS[0]),
    AtomicUsize::new(TIER_INITIAL_CAPS[1]),
    AtomicUsize::new(TIER_INITIAL_CAPS[2]),
];
static TIER_OK_STREAKS: [AtomicUsize; 3] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
/// 某档连续成功多少组后尝试 +1 批（`CAP_RECOVER_AFTER` 越大越保守）
const CAP_RECOVER_AFTER: usize = 8;

/// 序列长度 → 档位（0: ≤256，1: ≤512，2: 更长）
fn tier_of(seq_len: usize) -> usize {
    TIER_UPPER_BOUNDS
        .iter()
        .position(|&bound| seq_len <= bound)
        .unwrap_or(2)
}

/// 某档当前批上限（至少 1）
fn tier_cap(tier: usize) -> usize {
    TIER_CAPS[tier]
        .load(Ordering::Relaxed)
        .max(1)
}

/// 记录一次成功：连续成功达到阈值后把该档上限 +1（不越过初始上限）
fn on_group_success(tier: usize) {
    let streak = TIER_OK_STREAKS[tier].fetch_add(1, Ordering::Relaxed) + 1;
    if streak < CAP_RECOVER_AFTER {
        return;
    }
    TIER_OK_STREAKS[tier].store(0, Ordering::Relaxed);
    let cur = tier_cap(tier);
    let initial = TIER_INITIAL_CAPS[tier];
    if cur < initial {
        TIER_CAPS[tier].store(cur + 1, Ordering::Relaxed);
        log::info!(
            "[ort_embedding] 档 {} 连续成功，批上限回档 {} → {}",
            tier,
            cur,
            cur + 1
        );
    }
}

/// 记录一次失败：该档上限减半（至少 1），并清零连续成功计数
fn on_group_failure(tier: usize, failed_len: usize) {
    TIER_OK_STREAKS[tier].store(0, Ordering::Relaxed);
    let cur = tier_cap(tier);
    if failed_len >= cur {
        let new_cap = (cur / 2).max(1);
        if new_cap < cur {
            TIER_CAPS[tier].store(new_cap, Ordering::Relaxed);
            log::warn!(
                "[ort_embedding] 档 {} 批推理失败（{} 条），批上限 {} → {}（后续同档沿用）",
                tier,
                failed_len,
                cur,
                new_cap
            );
        }
    }
}

/// 是否处于"因 GPU OOM 降级到 CPU EP"的状态（进程级，但**只影响当次调用**：
/// 下次 `call_embedding_parallel` 会尝试重建 GPU session 并恢复）。
static CPU_DOWNGRADED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 一条待推理样本：(原始下标, input_ids, attention_mask, 有效 token 数)
type Item = (usize, Vec<i64>, Vec<i64>, usize);

/// 推理窗口（token 数）：模型原生窗口 32768，但 0.6B 在长序列上的成本陡增，
/// 且实际 chunk 远小于 1k。**分块 hard cap 与截断兜底都以本值为准**，
/// 原生 32k 窗口只作为文档事实记录，永不参与分块与截断计算。
/// （512/1024/2048 三档由基准实验定型，见 docs/Embedding Pipeline V2）
pub(crate) const INFERENCE_WINDOW: usize = 1024;

/// 填充方向（显式约定，禁止 tokenizer 侧与后处理侧各自假设）：
/// 本项目批量推理**在右侧补 pad**；last-token pooling 通过 attention_mask
/// 从右向左查找最后一个非零位置，因此**不使用 `sum(mask)-1`**（左填充下会取错）。
const PADDING_SIDE_RIGHT: bool = true;

// ─── 全局缓存 ───

/// 首次初始化时缓存 tokenizer.json 原始字节（每线程按需解析）
static TOKENIZER_JSON: OnceLock<Vec<u8>> = OnceLock::new();
/// 模型文件目录（用于编译时找 model.onnx）
static MODEL_DIR: OnceLock<String> = OnceLock::new();
/// 全局 Session（Mutex 封装以支持 &mut self 的 run 调用，线程安全）
///
/// ort 的 `run(&'s mut self)` 需要可变引用，因此通过 Mutex 序列化访问。
/// GPU 批处理本身提供足够的加速，Mutex 争用极小。
static GLOBAL_SESSION: OnceLock<Mutex<SessionType>> = OnceLock::new();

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
                TOKENIZER_JSON.get().expect("模型尚未初始化，请先调用 ensure_initialized"),
            )
            .expect("tokenizer.json 解析失败，请检查模型文件完整性")
        });
        f(tok)
    })
}

/// 用本地 tokenizer 精确计数（与推理同口径 `encode(text, true)`），**不构建偏移表**。
///
/// 为什么单独开一个入口：`tokenize_with_offsets` 为了给分块器提供 token→字符边界，
/// 会额外构建 `byte_to_char` 稠密数组（O(bytes) 内存 + O(bytes) 填充）。而
/// `TokenCounter::count` 只需要 token 数——全量索引里每 chunk 会被计数 2~4 次
/// （分块器整节/逐块、TokenBudgetValidator），用偏移版本等于凭空多扫几遍内存。
///
/// 模型未初始化 / tokenizer 解析失败 → `None`（调用方降级字符预算）。
pub fn count_tokens(text: &str) -> Option<usize> {
    if text.is_empty() {
        return Some(0);
    }
    if TOKENIZER_JSON.get().is_none() {
        return None;
    }
    with_tokenizer(|tok| tok.encode(text, true).ok().map(|enc| enc.get_ids().len()))
}

/// 用本地 embedding 模型的 tokenizer（WordPiece，BGE 系）估算文本 token 数（P1-2）。
///
/// 非 LLM 原生 tokenizer，但对中文/混合文本的估算精度远高于字符折算
/// （原 `chars/2`：中文 1 token/1.5 字符、英文 1 token/4 字符的粗糙折中）；
/// 用于对话历史压缩预算门（`core::context::TokenizerBackedEstimator`）。
/// 模型未初始化 / tokenizer 解析失败时返回 `None`，调用方回退近似估算。
///
/// 注意：此处用 `encode(text, false)`（**不含 special tokens**），与
/// [`count_tokens`]（推理同口径，含 special）刻意不同——上下文预算是"内容 token"，
/// 不应把每条文本的 [CLS]/[SEP] 计入。
pub fn estimate_tokens(text: &str) -> Option<usize> {
    if text.is_empty() {
        return Some(0);
    }
    if TOKENIZER_JSON.get().is_none() {
        return None;
    }
    with_tokenizer(|tok| tok.encode(text, false).ok().map(|enc| enc.len()))
}

/// 与 embedding 推理**同口径**的 tokenize（含 special tokens，对齐 `call_embedding_parallel`
/// 内的 `encode(text, true)`），返回 `(token 数, 字符偏移边界)`。
///
/// 字符偏移边界：`boundaries[i]` = 第 i 个 token 起始的**字符**偏移（0-based），
/// `boundaries[n]` = 文本总字符数（末尾哨兵）。token i 覆盖字符区间
/// `[boundaries[i], boundaries[i+1])`。special token（如 [CLS]/[SEP]）偏移为 0 或末尾，
/// 可能产生空区间，切分时自然跳过。
///
/// 模型未初始化时返回 `None`（调用方降级为字符估算）。
pub fn tokenize_with_offsets(text: &str) -> Option<(usize, Vec<usize>)> {
    if TOKENIZER_JSON.get().is_none() {
        return None;
    }
    with_tokenizer(|tok| {
        let enc = tok.encode(text, true).ok()?;
        let n = enc.get_ids().len();
        let total_chars = text.chars().count();
        // 字节偏移 → 字符偏移映射表（一次性构建；token 边界只落在字符边界上）
        let mut byte_to_char = vec![0usize; text.len() + 1];
        let mut ci = 0usize;
        for (i, c) in text.char_indices() {
            let w = c.len_utf8();
            for k in 0..w {
                byte_to_char[i + k] = ci;
            }
            ci += 1;
        }
        byte_to_char[text.len()] = total_chars;
        let mut boundaries = Vec::with_capacity(n + 1);
        // 防御：保证边界单调不减（特殊 token 的 offset 可能异常/零宽/重复——
        // 一旦回退会破坏下游窗口切分，如 text_split 的 byte 区间切片越界）
        let mut prev = 0usize;
        for (s, _e) in enc.get_offsets() {
            let v = byte_to_char[*s.min(&text.len())];
            let v = v.max(prev);
            boundaries.push(v);
            prev = v;
        }
        boundaries.push(total_chars.max(prev));
        Some((n, boundaries))
    })
}

// ─── ONNX Session 创建 ───

/// 全局 ONNX Runtime Environment（rc.14+ 要求 Session::builder(&Environment)；
/// 每个进程只允许一个 Environment，embedding 与 rerank 共用）。
static ORT_ENV: OnceLock<ort::environment::Environment> = OnceLock::new();

pub(crate) fn ort_environment() -> Result<&'static ort::environment::Environment, String> {
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .build()
        .map_err(|e| format!("初始化 ONNX Runtime 环境失败: {}", e))?;
    let _ = ORT_ENV.set(env);
    ORT_ENV
        .get()
        .ok_or_else(|| "ONNX Runtime 环境初始化失败".to_string())
}

/// 创建原生 ONNX Runtime Session（Windows / macOS Apple Silicon GPU 后端）。
fn create_session(model_path: &Path) -> Result<SessionType, String> {
    let mut builder = ort::session::Session::builder(ort_environment()?)
        .map_err(|e| format!("创建 ONNX Runtime 配置失败: {}", e))?;

    // Windows：DirectML GPU 加速
    #[cfg(target_os = "windows")]
    {
        builder = builder
            .with_execution_providers([ort::ep::DirectML::default().build()])
            .map_err(|e| format!("设置 DirectML GPU 执行提供者失败: {}", e))?;
        log::info!("[ort_embedding] 启用 windows embedding 模型驱动");
    }

    // macOS Apple Silicon（M 系列）：CoreML GPU 加速
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        builder = builder
            .with_execution_providers([ort::ep::CoreML::default().build()])
            .map_err(|e| format!("设置 CoreML GPU 执行提供者失败: {}", e))?;
        log::info!("[ort_embedding] 启用 macos embedding 模型驱动");
    }

    let session = builder
        .commit_from_file(model_path)
        .map_err(|e| format!("加载 ONNX 模型失败: {}", e))?;

    log::info!("[ort_embedding] embedding session 创建成功, 模型路径: {}", model_path.display());
    Ok(session)
}

// ─── 批量推理 ───

/// 对一批填充后的张量执行原生 ONNX Runtime 推理（**按名字绑定输入**），
/// 并**就地**做 last-token pooling + L2 归一化。
///
/// 为什么不能按位置传参：Qwen3 导出物的第三个输入可能是 `position_ids` 而不是
/// `token_type_ids`，按位置传会静默喂错张量。这里读取 `session.inputs()` 的声明名，
/// 逐个构造对应张量，未知输入直接报错（加载期已做契约校验，此处是二道防线）。
///
/// # 内存（P0 性能修复，2026-12-11）
///
/// 旧实现返回 `hidden.to_owned()`：把整块 `(batch, seq, hidden)` 输出张量
/// （16×448×1024×4B ≈ **29MB/组**）完整拷一份，而后续只用每行的一个 last-token 向量
/// （16×1024×4B = 64KB）。十万 chunk 量级等于数百 GB 无谓拷贝，并抬高每组峰值 RSS。
/// 现改为**借用 ORT 输出视图**直接切片，只拷需要的行；输入张量也从 `clone()` 改为
/// 移动所有权（`feeds` 用完即弃）。
fn run_batch(
    session: &mut SessionType,
    input_ids: Array2<i64>,
    attention_mask: Array2<i64>,
    position_ids: Array2<i64>,
    masks: &[Vec<i64>],
    valid_counts: &[usize],
) -> Result<Vec<Vec<f32>>, String> {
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
                .map_err(|e| format!("创建输入张量 input_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "attention_mask" {
            ort::value::Tensor::<i64>::from_array(attention_mask.clone())
                .map_err(|e| format!("创建输入张量 attention_mask 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "position_ids" {
            ort::value::Tensor::<i64>::from_array(position_ids.clone())
                .map_err(|e| format!("创建输入张量 position_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name == "token_type_ids" {
            ort::value::Tensor::<i64>::from_array(Array2::<i64>::zeros((batch, seq_len)))
                .map_err(|e| format!("创建输入张量 token_type_ids 失败: {}", e))?
                .into_dyn()
                .into()
        } else if name.starts_with("past_key_values.") {
            // Qwen3 ONNX 导出物带 KV cache 输入：喂**零长度**历史（past_len = 0），
            // 不参与注意力；用长度 1 会污染上下文，必须为 0。
            let kv = ndarray::Array4::<f32>::zeros((batch, kv_heads(), 0, kv_head_dim()));
            ort::value::Tensor::<f32>::from_array(kv)
                .map_err(|e| format!("创建 KV cache 张量 {} 失败: {}", name, e))?
                .into_dyn()
                .into()
        } else {
            return Err(format!(
                "ONNX 模型含未支持的输入 `{}`（支持 input_ids/attention_mask/position_ids/token_type_ids/past_key_values.*）",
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

    log::trace!(
        "[ort_embedding] 推理输出: {:?}（batch={}, seq={}）",
        out_names,
        batch,
        seq_len
    );

    // 按名字取 last_hidden_state（若不存在则退回首个输出）
    let output = match out_names.iter().position(|n| n == "last_hidden_state") {
        Some(idx) => &outputs[idx],
        None => &outputs[0],
    };
    let hidden = output
        .try_extract_array::<f32>()
        .map_err(|e| format!("解析输出张量失败: {}", e))?;

    // 就地池化：只拷 last-token 那一行（不再 to_owned 整块 hidden）
    post_process_batch(hidden, batch, masks, valid_counts)
}

/// 初始化全局缓存：检查模型文件完整性，缓存 tokenizer.json 字节，创建 Session。
/// 幂等安全，重复调用无副作用。
///
/// 并发安全：多个线程（如多路并行检索）同时首次调用时，通过双检锁保证
/// 只执行一次完整初始化，其余调用等待后复用已缓存的 Session。
pub(crate) fn ensure_initialized(models_dir: &Path) -> Result<(), String> {
    // 快速路径（无锁）：已初始化直接返回，避免每次调用抢锁
    if GLOBAL_SESSION.get().is_some() && MODEL_DIR.get().is_some() {
        return Ok(());
    }

    // 慢路径（加锁）：并发首次调用时仅首个线程完整初始化
    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 双检锁：获取锁后可能已被其他线程初始化，直接复用
    if GLOBAL_SESSION.get().is_some() && MODEL_DIR.get().is_some() {
        return Ok(());
    }

    if let Some(cached) = MODEL_DIR.get() {
        if cached != &models_dir.to_string_lossy().as_ref() {
            log::warn!(
                "[ort_embedding] 忽略不同的模型目录请求: 已缓存 '{}', 请求 '{}'",
                cached,
                models_dir.display()
            );
        }
        return Ok(());
    }

    for (name, p) in [
        ("model.onnx", models_dir.join("model.onnx")),
        // Qwen3 ONNX 权重是外部数据形态：model.onnx + model.onnx_data 必须同目录
        ("model.onnx_data", models_dir.join("model.onnx_data")),
        ("tokenizer.json", models_dir.join("tokenizer.json")),
        ("config.json", models_dir.join("config.json")),
        ("tokenizer_config.json", models_dir.join("tokenizer_config.json")),
        ("special_tokens_map.json", models_dir.join("special_tokens_map.json")),
    ] {
        if !p.exists() {
            return Err(format!("模型文件缺失: {} ({})", name, p.display()));
        }
    }

    let tokenizer_raw =
        std::fs::read(models_dir.join("tokenizer.json"))
            .map_err(|e| format!("读取 tokenizer.json 失败: {}", e))?;

    // 从 config.json 读取 hidden_size（Qwen3-Embedding-0.6B = 1024）
    let config_raw =
        std::fs::read_to_string(models_dir.join("config.json"))
            .map_err(|e| format!("读取 config.json 失败: {}", e))?;
    let config: serde_json::Value =
        serde_json::from_str(&config_raw)
            .map_err(|e| format!("解析 config.json 失败: {}", e))?;
    let hs = config["hidden_size"].as_u64().unwrap_or(0) as usize;
    if hs == 0 {
        return Err("config.json 缺少 hidden_size，模型不可用".to_string());
    }
    let _ = HIDDEN_SIZE.set(hs);

    // 原生窗口（Qwen3 = 32768）→ 钳到推理窗口；32k 不进入分块/截断逻辑
    let native_window = config["max_position_embeddings"].as_u64().unwrap_or(0) as usize;
    let ms = if native_window > 0 {
        native_window.min(INFERENCE_WINDOW)
    } else {
        INFERENCE_WINDOW
    };
    let _ = MAX_SEQ_LEN.set(ms);

    // pad_token：config.json 可能没有（Qwen3 就没有），优先读 tokenizer_config.json
    let pt = read_pad_token_id(models_dir, &config);
    let _ = PAD_TOKEN_ID.set(pt);

    // KV cache 形状（past_key_values.* 输入的零长度张量需要）
    let _ = KV_HEADS.set(config["num_key_value_heads"].as_u64().unwrap_or(8) as usize);
    let _ = KV_HEAD_DIM.set(config["head_dim"].as_u64().unwrap_or(128) as usize);

    let model_path = models_dir.join("model.onnx");
    let session = create_session(&model_path)?;

    // 加载期契约校验：输入/输出不符合适配器预期时立即失败，不等首次检索
    validate_model_contract(&session, hs)?;

    let model_dir_str = models_dir.to_string_lossy().to_string();

    // OnceLock::set 仅首次成功，后续静默失败，保证幂等
    let _ = TOKENIZER_JSON.set(tokenizer_raw);
    let _ = MODEL_DIR.set(model_dir_str.clone());
    let _ = GLOBAL_SESSION.set(Mutex::new(session));
    // 指纹在模型文件已就绪后计算（安装时已写过 .model_fingerprint，直接读缓存文件）
    let _ = MODEL_FINGERPRINT.set(get_model_fingerprint(models_dir));

    log::info!("[ort_embedding] 初始化完成, 模型目录: {}, hidden_size: {}, max_position_embeddings: {}, pad_token_id: {}", model_dir_str, hs, ms, pt);
    Ok(())
}

/// pad_token_id 解析：config.json 优先，其次 tokenizer_config.json 的 pad_token 字符串
/// （Qwen3 的 config.json 没有 pad_token_id，pad_token 是 `<|endoftext|>`）。
pub(crate) fn read_pad_token_id(models_dir: &Path, config: &serde_json::Value) -> i64 {
    if let Some(v) = config["pad_token_id"].as_i64() {
        return v;
    }
    if let Ok(raw) = std::fs::read_to_string(models_dir.join("tokenizer_config.json")) {
        if let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(pad) = cfg["pad_token"].as_str() {
                if let Ok(bytes) = std::fs::read(models_dir.join("tokenizer.json")) {
                    if let Ok(tok) = tokenizers::Tokenizer::from_bytes(bytes) {
                        if let Some(id) = tok.token_to_id(pad) {
                            return id as i64;
                        }
                    }
                }
            }
        }
    }
    // 兜底：Qwen 词表 id 0 = "!"，与 attention_mask=0 的 pad 位等价（不参与注意力）
    0
}

/// 加载期契约校验：输入/输出形态不符合适配器预期时**立即失败**，
/// 不把问题留到第一次真实检索（列名按 ONNX 实际声明，不靠架构推测）。
fn validate_model_contract(session: &SessionType, expected_dim: usize) -> Result<(), String> {
    const SUPPORTED_INPUTS: [&str; 4] =
        ["input_ids", "attention_mask", "position_ids", "token_type_ids"];

    let inputs: Vec<String> = session
        .inputs()
        .iter()
        .map(|i| i.name().to_string())
        .collect();
    let outputs: Vec<String> = session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect();

    if !inputs.iter().any(|n| n == "input_ids") {
        return Err(format!(
            "ONNX 契约不符：缺少 input_ids 输入（实际输入: {:?}）",
            inputs
        ));
    }
    if !inputs.iter().any(|n| n == "attention_mask") {
        return Err(format!(
            "ONNX 契约不符：缺少 attention_mask 输入（实际输入: {:?}）",
            inputs
        ));
    }
    if let Some(unknown) = inputs.iter().find(|n| {
        !SUPPORTED_INPUTS.contains(&n.as_str()) && !n.starts_with("past_key_values.")
    }) {
        return Err(format!(
            "ONNX 契约不符：含未支持输入 `{}`（支持: {:?} + past_key_values.*）",
            unknown, SUPPORTED_INPUTS
        ));
    }
    if outputs.is_empty() {
        return Err("ONNX 契约不符：模型没有输出".to_string());
    }

    log::info!(
        "[ort_embedding] ONNX 契约校验通过: inputs={:?} outputs={:?} padding_side={} expected_dim={}",
        inputs,
        outputs,
        if PADDING_SIDE_RIGHT { "right" } else { "left" },
        expected_dim
    );
    Ok(())
}

/// 当前 embedding 模型的指纹（缓存键 / 索引元数据 / 基准报告共用）。
///
/// 失败时返回 `"unknown"`（不阻断检索，但会让缓存键保守隔离）。
pub fn get_model_fingerprint(models_dir: &Path) -> String {
    crate::core::model_download::model_fingerprint(models_dir)
        .unwrap_or_else(|e| {
            log::warn!("[ort_embedding] 计算模型指纹失败（降级 unknown）: {}", e);
            "unknown".to_string()
        })
}

// ─── Last-token Pooling + L2 Normalize ───

/// 对一组 ONNX 推理结果做 **last-token pooling + L2 归一化**。
///
/// last-token = 按 attention_mask 从右向左找最后一个非零位（**不是** `sum(mask)-1`，
/// 后者只在右填充时成立）。形状不匹配/全 pad/NaN 一律返回 `Err`，绝不写入零向量。
fn post_process_batch(
    hidden: ndarray::ArrayViewD<'_, f32>,
    batch_size: usize,
    masks: &[Vec<i64>],
    valid_counts: &[usize],
) -> Result<Vec<Vec<f32>>, String> {
    let shape = hidden.shape();
    if shape.len() != 3 {
        return Err(format!(
            "[ort_embedding] 意外的输出形状: {:?}, 期望 3D", shape
        ));
    }
    let actual_batch = shape[0];
    let seq_len = shape[1];
    let actual_hidden = shape[2];
    let hidden_size = get_hidden_size();

    if actual_batch != batch_size || actual_hidden != hidden_size {
        return Err(format!(
            "[ort_embedding] 输出形状不匹配: {:?}, 期望 ({}, ?, {})",
            shape, batch_size, hidden_size
        ));
    }

    // hidden 是 3D 视图，reshape 为 (batch, seq_len, hidden_size)
    let hidden_3d = hidden
        .into_shape_with_order((batch_size, seq_len, hidden_size))
        .expect("hidden 形状应匹配 (batch_size, seq_len, hidden_size)");

    let mut all_embeddings = Vec::with_capacity(batch_size);

    for i in 0..batch_size {
        if valid_counts[i] == 0 {
            // 防御：整条文本未产生任何有效 token（如纯空白），
            // 显式报错而非写入全零向量，避免零向量入库污染检索结果
            return Err(format!(
                "[embedding] 第 {} 条文本未生成有效 token（可能为空白内容）",
                i + 1
            ));
        }

        // last-token pooling：从右向左找最后一个 mask>0 的位置取向量。
        // ⚠ 禁止用 `sum(mask)-1`：它只在右填充时等于最后有效位置，左填充会取错。
        let last_valid = (0..masks[i].len())
            .rev()
            .find(|&j| masks[i][j] > 0)
            .ok_or_else(|| {
                format!(
                    "[embedding] 第 {} 条文本 attention_mask 全为 0，无法做 last-token pooling",
                    i + 1
                )
            })?;
        let last_valid = last_valid.min(seq_len.saturating_sub(1));

        let mut embedding: Vec<f32> = hidden_3d
            .slice(s![i, last_valid, 0..hidden_size])
            .to_vec();

        // L2 normalize
        let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm <= 0.0 {
            return Err(format!(
                "[embedding] 第 {} 条文本产生非法向量（模长={}），拒绝写入",
                i + 1,
                norm
            ));
        }
        for v in &mut embedding {
            *v /= norm;
        }
        if embedding.iter().any(|v| !v.is_finite()) {
            return Err(format!(
                "[embedding] 第 {} 条文本向量含 NaN/Inf，拒绝写入",
                i + 1
            ));
        }

        all_embeddings.push(embedding);
    }

    Ok(all_embeddings)
}

// ─── 模型窗口对齐 ───

// P0-1：分块预算单一来源已迁移至 `core::db::token_budget::ChunkBudget`
// （`config.rs` 默认值改由其生成）。以下两个函数保留为便捷委托，
// 供未来 P0-2 按语言自适应等场景调用；当前无调用方。
//
// 推荐的目标分块 token 数（ChunkBudget.target_tokens；512 窗口 → 448）。
#[allow(dead_code)]
pub fn recommended_chunk_size() -> usize {
    crate::core::db::token_budget::ChunkBudget::from_model_window(get_max_seq_len()).target_tokens
}

/// 推荐的相邻 chunk 重叠 token 数（ChunkBudget.overlap_tokens；512 窗口 → 56）。
#[allow(dead_code)]
pub fn recommended_chunk_overlap() -> usize {
    crate::core::db::token_budget::ChunkBudget::from_model_window(get_max_seq_len()).overlap_tokens
}

// ─── 公开 API ───

/// 对一批文本生成向量（动态 padding + 长度分组批量推理）。
///
/// # 算法
/// 1. 分词所有文本 → 获取实际 token 长度
/// 2. 按长度降序排序 → 每 BATCH_SIZE 条分一组
/// 3. 各组依次推理（原生 ONNX Runtime：Windows DirectML / macOS CoreML）
/// 4. 恢复原始输入顺序返回
///
/// # 性能
/// - Windows / Apple Silicon 使用 GPU 加速（DirectML / CoreML）
/// - 分组降低 padding 浪费
/// - 动态形状免除每批重编译的开销
///
/// progress 回调：`(已完成组数, 总组数, "状态消息")`
pub fn call_embedding_parallel(
    texts: &[&str],
    models_dir: &Path,
    progress: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> Result<Vec<Vec<f32>>, String> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }

    // ── 1. 初始化（文件检查 + tokenizer 缓存 + Session 创建）──
    ensure_initialized(models_dir)?;

    let session_mutex = GLOBAL_SESSION
        .get()
        .ok_or_else(|| "ONNX Runtime 未初始化，请先调用 ensure_initialized".to_string())?;

    // ── 2. 并行分词 ──
    // 元组：(原始下标, input_ids, attention_mask, 有效 token 数)。
    // token_type_ids 不再收集：Qwen3 没有该输入；若模型声明了它，run_batch 会填零。
    let mut items: Vec<Item> = Vec::with_capacity(texts.len());

    // 使用 rayon 并行分词，每个线程使用自己的 thread_local tokenizer
    // P0-1：截断可观测——🟠 M20 修复：每批用**局部计数**统计本批截断条数，
    // 收齐后再一次性累加进全局（旧实现是 rayon 闭包内直接 fetch_add 全局 +
    // 快照差分，对话与文档索引并发调用时两批的增量互相污染，truncated_chunks 虚高）。
    let tokenized: Vec<Result<(usize, Vec<i64>, Vec<i64>, usize, bool), String>> = texts
        .par_iter()
        .enumerate()
        .map(|(idx, text)| {
            let (ids, mask, truncated) = with_tokenizer(|tok| -> Result<_, String> {
                let enc = tok
                    .encode(*text, true)
                    .map_err(|e| format!("分词失败: {}", e))?;
                let ids: Vec<i64> = enc.get_ids().iter().map(|&id| id as i64).collect();
                let mask: Vec<i64> = enc
                    .get_attention_mask()
                    .iter()
                    .map(|&m| m as i64)
                    .collect();

                // P0-1：截断必须可观测——超限先标记（分块层 TokenBudgetValidator
                // 应已消灭常见超限；此处仅兜底原子块等无法重切场景）。
                let max_len = get_max_seq_len();
                let truncated = ids.len() > max_len;
                // 截断至模型支持的最大长度
                let truncated_len = ids.len().min(max_len);
                let ids = ids[..truncated_len].to_vec();
                let mask = mask[..truncated_len].to_vec();
                Ok((ids, mask, truncated))
            })?;

            let valid_count = mask.iter().filter(|&&m| m > 0).count();
            Ok((idx, ids, mask, valid_count, truncated))
        })
        .collect();

    // 收集结果（局部统计本批截断数，避免并发批次互相污染）
    let mut batch_truncated = 0usize;
    for r in tokenized {
        let (idx, ids, mask, valid_count, truncated) = r?;
        if truncated {
            batch_truncated += 1;
        }
        items.push((idx, ids, mask, valid_count));
    }
    if batch_truncated > 0 {
        EMBED_TRUNCATED.fetch_add(batch_truncated as u64, Ordering::Relaxed);
    }

    // P0-1：本批存在截断 → 显式告警（每批一次，避免逐条刷屏）
    if batch_truncated > 0 {
        log::warn!(
            "[ort_embedding] 本批 {} 条文本超模型窗口（max_seq_len={}）被截断，尾部语义丢失；\
             请检查分块参数（TokenBudgetValidator 应已拦截常规超限）",
            batch_truncated,
            get_max_seq_len()
        );
    }

    // ── 3. 按长度降序排序 + 按档分组 ──
    // 排序后长度单调递减 → 档位只会从高到低切换；每组建成分档同质的组，
    // 组内 max_len 由首条（最长）决定，因此批上限取该档当前值。
    items.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()));
    let groups: Vec<Vec<Item>> = {
        let mut groups: Vec<Vec<Item>> = Vec::new();
        let mut cur: Vec<Item> = Vec::new();
        let mut cur_tier = usize::MAX;
        for item in items {
            let t = tier_of(item.1.len());
            let cap = tier_cap(t);
            if !cur.is_empty() && (t != cur_tier || cur.len() >= cap) {
                groups.push(std::mem::take(&mut cur));
            }
            if cur.is_empty() {
                cur_tier = t;
            }
            cur.push(item);
        }
        if !cur.is_empty() {
            groups.push(cur);
        }
        groups
    };

    let total_groups = groups.len();

    // 分词完成，报告进度
    if let Some(p) = progress.as_ref() {
        if total_groups > 0 {
            p(0, total_groups, &format!("分词完成，共 {} 组", total_groups));
        }
    }

    // ── 4. 获取 Session（持有 MutexGuard 以支持 &mut self 的 run 调用）──
    let mut session = session_mutex
        .lock()
        .unwrap_or_else(|e| {
            log::warn!("[ort_embedding] ORT session mutex 锁获取失败，已恢复（session 可能处于不一致状态）");
            e.into_inner()
        });

    // 上次调用若因 OOM 降级到 CPU EP：本次索引开始时尝试重建 GPU session 恢复
    // （降级只影响当次调用，不再让整个进程余生都跑 CPU）。
    restore_gpu_session_if_needed(&mut session);

    let mut results = vec![vec![0.0f32; get_embedding_dimension()]; texts.len()];

    // ── 5. 批量推理（ORT 需要 &mut self，各组串行执行；
    //       失败先整体降级 CPU EP，再二分重试）──
    let mut cpu_fallback = false;
    for (gi, group) in groups.iter().enumerate() {
        if let Some(p) = progress.as_ref() {
            p(gi + 1, total_groups, &format!("向量化中 {}/{}", gi + 1, total_groups));
        }
        let tier = tier_of(group.first().map(|it| it.1.len()).unwrap_or(0));
        match run_group_resilient(group, tier, &mut session, &mut results) {
            Ok(()) => on_group_success(tier),
            Err(e) => {
                if cpu_fallback {
                    return Err(e);
                }
                log::warn!(
                    "[ort_embedding] 第 {}/{} 组推理失败，尝试降级 CPU EP 后重试: {}",
                    gi + 1,
                    total_groups,
                    e
                );
                switch_to_cpu_session(&mut session)?;
                cpu_fallback = true;
                run_group_resilient(group, tier, &mut session, &mut results)?;
                on_group_success(tier);
            }
        }
    }

    Ok(results)
}

/// 组级推理 + **失败二分重试**：大 batch 在 DirectML/长序列下可能 OOM，
/// 拆半重试能把"整库索引失败"降级为"多跑几批"，单条仍失败才向上传播。
fn run_group_resilient(
    group: &[Item],
    tier: usize,
    session: &mut SessionType,
    results: &mut [Vec<f32>],
) -> Result<(), String> {
    match process_one_group(group, session) {
        Ok(embeddings) => {
            for (orig_idx, emb) in embeddings {
                results[orig_idx] = emb;
            }
            Ok(())
        }
        Err(e) => {
            if group.len() <= 1 {
                return Err(e);
            }
            // 记住安全上限：该档满尺寸组失败 → 后续同档批次直接用更小的 cap，
            // 避免每批都从初始上限重新触发 OOM + 二分（实测索引变慢主因）
            on_group_failure(tier, group.len());
            let mid = group.len() / 2;
            log::warn!(
                "[ort_embedding] 批次推理失败（{} 条，档 {}），二分重试：{} | 错误: {}",
                group.len(),
                tier,
                mid,
                e
            );
            run_group_resilient(&group[..mid], tier, session, results)?;
            run_group_resilient(&group[mid..], tier, session, results)
        }
    }
}

/// 创建纯 CPU Session（DirectML/CoreML 在运行期 OOM 时降级用）。
fn create_cpu_session(model_path: &Path) -> Result<SessionType, String> {
    ort::session::Session::builder(ort_environment()?)
        .map_err(|e| format!("创建 ONNX Runtime 配置失败（CPU）: {}", e))?
        .commit_from_file(model_path)
        .map_err(|e| format!("加载 ONNX 模型失败（CPU）: {}", e))
}

/// 运行期降级：把全局 Session 换成 CPU EP（**仅本次调用有效**）。
///
/// GPU EP 的 OOM（如 DirectML `8007000E`）不是"模型坏了"，重试同一 EP 只会重复失败；
/// 换成 CPU 能保证本次索引跑完（慢一些），避免整库重建被一批拖死。
/// 旧实现会把这个 CPU session 永久留在 `GLOBAL_SESSION` 里——后续所有索引/检索都
/// 走 CPU，表现为"某次之后全量索引突然慢数倍"。现在置 `CPU_DOWNGRADED` 标记，
/// 下次调用入口会尝试重建 GPU session 恢复。
fn switch_to_cpu_session(session: &mut SessionType) -> Result<(), String> {
    let dir = MODEL_DIR
        .get()
        .ok_or_else(|| "模型未初始化，无法切换 CPU".to_string())?;
    let model_path = Path::new(dir).join("model.onnx");
    let cpu = create_cpu_session(&model_path)?;
    *session = cpu;
    CPU_DOWNGRADED.store(true, Ordering::Relaxed);
    log::warn!("[ort_embedding] 已切换到 CPU EP（本次调用剩余批次走 CPU，下次调用会尝试恢复 GPU）");
    Ok(())
}

/// 若上次调用因 OOM 降级过 CPU EP，这里尝试重建 GPU session 恢复。
///
/// 失败（模型文件损坏/驱动不可用）时保留当前 CPU session 并继续告警——不阻断索引。
fn restore_gpu_session_if_needed(session: &mut SessionType) {
    if !CPU_DOWNGRADED.load(Ordering::Relaxed) {
        return;
    }
    let Some(dir) = MODEL_DIR.get() else {
        return;
    };
    let model_path = Path::new(dir).join("model.onnx");
    match create_session(&model_path) {
        Ok(gpu) => {
            *session = gpu;
            CPU_DOWNGRADED.store(false, Ordering::Relaxed);
            log::info!("[ort_embedding] 已恢复 GPU EP（上次 OOM 降级仅影响上一次调用）");
        }
        Err(e) => {
            log::warn!(
                "[ort_embedding] 恢复 GPU EP 失败，继续使用 CPU EP: {}",
                e
            );
        }
    }
}

/// 处理一个 group（需要 &mut SessionType）
fn process_one_group(
    group: &[(usize, Vec<i64>, Vec<i64>, usize)],
    session: &mut SessionType,
) -> Result<Vec<(usize, Vec<f32>)>, String> {
    let group_size = group.len();
    let raw_max_len = group
        .iter()
        .map(|(_, ids, ..)| ids.len())
        .max()
        .unwrap_or(1);
    // 形状分桶：向上取整到 SHAPE_BUCKET 的倍数，减少唯一 shape 数（见 SHAPE_BUCKET 注释）
    let max_len = raw_max_len.div_ceil(SHAPE_BUCKET) * SHAPE_BUCKET;

    // 构建 batched 张量
    let mut ids_flat = Vec::with_capacity(group_size * max_len);
    let mut mask_flat = Vec::with_capacity(group_size * max_len);
    let mut pos_flat = Vec::with_capacity(group_size * max_len);

    for (_, ids, mask, _) in group.iter() {
        // position_ids = cumsum(mask) - 1（clamp ≥ 0）：对左/右填充都正确，
        // 不像 `0..seq_len` 那样在左填充时把 pad 区算进真实位置。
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
                let pad_id = get_pad_token_id();
                ids_flat.push(pad_id);
                mask_flat.push(0i64);
                // pad 区位置给 0（被 attention_mask 屏蔽，不参与注意力）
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

    // 池化参数先备好：run_batch 直接在 ORT 输出视图上做 last-token 切片，
    // 不再返回整块 hidden（省 29MB/组拷贝 + 峰值 RSS）
    let group_masks: Vec<Vec<i64>> = group.iter().map(|(_, _, mask, _)| mask.clone()).collect();
    let valid_counts: Vec<usize> = group.iter().map(|(_, _, _, vc)| *vc).collect();
    let embeddings = run_batch(
        session,
        input_ids,
        attention_mask,
        position_ids,
        &group_masks,
        &valid_counts,
    )?;

    // 按 (orig_idx, 向量) 配对并**移动**向量（不再 clone 一次）
    let result: Vec<(usize, Vec<f32>)> = group
        .iter()
        .zip(embeddings.into_iter())
        .map(|((orig_idx, ..), emb)| (*orig_idx, emb))
        .collect();
    Ok(result)
}

// ─── 统一入口 / 出口（EmbeddingService 契约）───

/// 文档端批量 embedding 的出口：向量 + 批次统计。
///
/// 目的：调用方（知识库 / 会话 / 书签 / 星标 / 邮件 / 记忆）统一拿这个结构，
/// 不再各自去读全局截断计数或维度；后续计时/命中统计也挂在这里。
pub struct EmbeddedBatch {
    pub vectors: Vec<Vec<f32>>,
    pub dimension: usize,
    /// 本批次因超模型窗口被截断的条数（窗口内增量）
    pub truncated: u64,
}

/// 文档端 embedding 统一入口（无查询指令）。
pub fn embed_documents(
    texts: &[&str],
    models_dir: &Path,
    progress: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> Result<EmbeddedBatch, String> {
    if texts.is_empty() {
        return Ok(EmbeddedBatch {
            vectors: Vec::new(),
            dimension: get_embedding_dimension(),
            truncated: 0,
        });
    }
    let before = embedding_truncated_count();
    let vectors = call_embedding_parallel(texts, models_dir, progress)?;
    let truncated = embedding_truncated_count().saturating_sub(before);
    Ok(EmbeddedBatch {
        vectors,
        dimension: get_embedding_dimension(),
        truncated,
    })
}

// ── 兼容旧接口（单线程）───

#[allow(dead_code)]
pub struct LocalEmbedding;

#[allow(dead_code)]
impl LocalEmbedding {
    pub fn new(models_dir: &Path) -> Result<Self, String> {
        ensure_initialized(models_dir)?;
        Ok(Self)
    }

    pub fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let models_dir = MODEL_DIR
            .get()
            .ok_or("模型未初始化，请先调用 new")?;
        let model_path = Path::new(models_dir);
        call_embedding_parallel(texts, model_path, None)
    }
}
