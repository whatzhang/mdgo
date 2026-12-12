use std::sync::{Arc, RwLock};
use serde::Serialize;

/// 索引器配置，定义索引时需要排除的目录和文件黑名单，以及分块/检索参数
#[derive(Clone, Debug, Serialize)]
pub struct IndexerConfig {
    pub dir_blacklist: Vec<String>,
    pub file_blacklist: Vec<String>,
    /// 分块目标规模（**token 数**，P0-2 语义升级：单位从"字符"改为"token"）。
    /// 对应 `ChunkBudget.target_tokens`；最终硬上限由 TokenBudgetValidator 按
    /// 模型窗口裁决（见 `core/db/token_budget.rs`）。
    pub chunk_size: usize,
    /// 相邻 chunk 重叠规模（**token 数**，语义与 chunk_size 同步升级）。
    pub chunk_overlap: usize,
    pub top_k: u32,
    pub min_score: f32,
    /// 向量/BM25 融合权重（0~1，越高越偏向语义向量，越低越偏向关键词）
    pub fusion_alpha: f32,
    /// 送入 LLM 上下文的最大文档数
    pub max_context_docs: usize,
    /// 单文档最多保留并送入上下文的 chunk 数
    pub max_chunks_per_doc: usize,
    /// 每路召回（向量/BM25）的候选池大小（Filter 前置后的检索上限）
    pub candidate_k: u32,
    /// RRF 融合常数 k（Azure / Elasticsearch / Weaviate 通用取值 60）
    pub rrf_k: u32,
    /// 纯向量命中（无 BM25 佐证）的绝对余弦阈值，过滤语义噪声
    pub vec_min_score: f32,
    /// 精排器 sigmoid 相关性阈值，低于此值的候选被丢弃
    pub rerank_min_score: f32,
    /// 精排候选截断：只对 RRF 序前 N 个候选做 cross-encoder 精排。
    ///
    /// cross-encoder 是全链路延迟大头（基准实测占 90%+），N 越小越快但可能
    /// 漏掉 RRF 序靠后的相关文档——基准实测 30 截断 Recall@10 降 13.5pp。
    /// 默认 50 为延迟/精度折中（与原硬编码 `RERANK_MAX_CANDIDATES` 一致），
    /// 配置化以便 `retrieval_eval/sweep_hybrid.ps1` 扫描。
    pub rerank_max_candidates: u32,
    /// 精排与 RRF 的融合权重 α：score = (1-α)·归一化RRF + α·sigmoid（0=纯 RRF，1=纯精排）
    pub rerank_blend: f32,
    /// 自适应候选池缩放：每路召回池 = clamp(intent 基准 × scale) 后与
    /// `candidate_k` 取小、与 `top_k` 取大。intent 基准（Code/Outline 40、
    /// Document 80、General 60）原为硬编码；scale=1.0 即原行为，
    /// 扫描该系数可量化"召回池大小"对 Recall/延迟的影响。
    pub recall_pool_scale: f32,
    /// BM25 词间最低命中比例（minimum_should_match，0.6 = 至少 60% 查询词命中）
    pub bm25_msm_ratio: f32,
    /// 是否启用本地 cross-encoder 精排（模型未就绪时自动降级 RRF 排序）
    pub reranker_enabled: bool,
    /// C2：是否启用证据校验（默认关——开启时回答尾部标注无证据断言，增加一次规则计算）
    #[serde(default)]
    pub evidence_check_enabled: bool,
    /// 是否把**代码文件**纳入索引（默认关）。
    ///
    /// 关闭时只索引文档类文件（Markdown / PDF / Office / 大纲等），代码文件
    /// 既不参与扫描入库，也不参与 watcher 增量（口径见 [`allows_file_with`]）。
    #[serde(default)]
    pub index_code_files: bool,
}

/// 代码文件索引开关的**唯一判定口径**。
///
/// `index_code_enabled = false` 时，注册表里 `caps.is_code == true` 的文件
/// （`source_kind = "code"` 的语言文件 + `yaml/toml/conf` 等配置文件）一律不进索引；
/// 文档、PDF、Office、EPUB、大纲/思维导图等 `is_code == false` 的文件不受影响。
///
/// 未登记格式（`lookup` 返回 `None`）不在此处拦截——它们的拒绝理由由装载侧
/// 的 `Unsupported` 给出，保持"什么没进库、为什么"的可解释性单点。
pub fn allows_file_with(rel_path: &str, index_code_enabled: bool) -> bool {
    if index_code_enabled {
        return true;
    }
    crate::core::document::filekind::lookup(rel_path)
        .map(|k| !k.caps.is_code)
        .unwrap_or(true)
}

impl IndexerConfig {
    /// 该相对路径是否允许进索引（代码文件索引关闭时代码类文件被排除）
    pub fn allows_file(&self, rel_path: &str) -> bool {
        allows_file_with(rel_path, self.index_code_files)
    }

    /// 分块参数版本（P0-4 配置版本化）：任何影响分块输出的参数变化都会改变该值。
    ///
    /// 用途：写入 `IndexMeta.chunk_params_version`；`status()` 比对当前配置，
    /// 不一致时标记 `stale=true`（旧索引与新参数混用会导致检索质量不可预期，
    /// 需提示用户全量重建）。
    ///
    /// **Plan B v2 / Phase 0C 变更**：纳入 `filekind::REGISTRY_VERSION`
    /// （格式注册表语义版本——白名单/分块形态/转换器换代都会改变 chunk 产物）。
    /// 注意这是**全局粒度**；**单个转换器**升级只让对应 `source_kind` 过期
    /// （`KbStatus.stale_kinds`），不会让整库 stale。
    pub fn chunk_params_version(&self) -> String {
        // 🟠 修复（M22）：版本串纳入 embedding 模型窗口与分块身份版本——
        // 换模型（窗口变化）而 chunk_size 不变时旧索引也能被识别为 stale；
        // 分块器/身份哈希版本（CHUNK_IDENTITY_VERSION）变化同样失效。
        // 注意：get_max_seq_len() 在模型未初始化时回退 512，属既有惰性初始化语义。
        // 🟠 修复：旧实现用 `get_max_seq_len()`（模型未初始化时回退 512、初始化后 1024），
        // 同一进程里 status() 前后会得到两个版本串 → 误报 stale。改用与初始化无关的
        // 稳定常量（模型名 + 推理窗口常量）。
        format!(
            "budget-v2:{}:{}:{}:{}:{}:registry-{}:html-extractor-{}",
            crate::core::db::utils::CHUNK_IDENTITY_VERSION,
            crate::core::embedding::get_model_name(),
            crate::core::embedding::INFERENCE_WINDOW,
            self.chunk_size,
            self.chunk_overlap,
            crate::core::document::filekind::REGISTRY_VERSION,
            // v2：HTML 提取/清洗逻辑版本——提取器行为变化必须递增，
            // 让旧索引被判 stale（整库全量重建），避免新旧 chunk 混用。
            crate::core::document::html_ast::HTML_EXTRACTOR_VERSION,
        )
    }
}

/// 默认分块目标（token）——固定值，**不随模型窗口变化**
/// （Qwen3 原生 32k 窗口推导会把默认块推到 32704，必须解耦）。
pub const DEFAULT_CHUNK_TARGET: usize = 448;
/// 默认相邻 chunk 重叠（token）。
pub const DEFAULT_CHUNK_OVERLAP: usize = 56;

impl Default for IndexerConfig {
    fn default() -> Self {
        // 分块默认值**与模型窗口解耦**（Qwen3 原生 32k 窗口若参与推导会把默认块推到
        // 32704 token）：固定 target=448 / overlap=56，硬上限仍由模型推理窗口裁决。
        let budget = crate::core::db::token_budget::ChunkBudget::from_config(
            DEFAULT_CHUNK_TARGET,
            DEFAULT_CHUNK_OVERLAP,
            crate::core::embedding::INFERENCE_WINDOW,
        );
        Self {
            dir_blacklist: Vec::new(),
            file_blacklist: Vec::new(),
            chunk_size: budget.target_tokens,
            chunk_overlap: budget.overlap_tokens,
            top_k: 10,
            min_score: 0.3,
            fusion_alpha: 0.6,
            max_context_docs: 4,
            max_chunks_per_doc: 3,
            candidate_k: 100,
            rrf_k: 60,
            vec_min_score: 0.35,
            // 精排 sigmoid 阈值：0 = 不按精排分丢弃候选（由融合排序决定位置）。
            // 实测 0.15 在技术集更好（MRR +0.6pp）、在通用集更差（-3.3pp），取 0 保持两侧对称。
            rerank_min_score: 0.0,
            // 精排候选截断：10 在扫描中同时优于 20（R@10 0.939 vs 0.872~0.889，延迟低 40%）；
            // 只精排 RRF 序 Top-N，N 之后的候选按 RRF 顺序追加（保召回）。
            rerank_max_candidates: 10,
            // 融合权重 α（修正"RRF 二次归一化"后重扫 0.3/0.5/0.7：0.5 最优，MRR 0.776 / NDCG 0.783）
            rerank_blend: 0.5,
            // 技术子集实测：召回池 ×2（intent 基准 40/40/80/60 → 80/80/160/120，
            // 受 candidate_k=100 约束）带来 Recall@10 +2.5pp、MRR +1.0pp；×3 无进一步收益。
            recall_pool_scale: 2.0,
            bm25_msm_ratio: 0.6,
            // 精排默认**关闭**（2026-12-12 Phase 5 三套评测集实测，见迁移方案 §5.4）：
            //   tech(30q)   R@10 0.856→0.939、MRR 0.736→0.776、zero 3.3%→0%（+8.3pp，值得开）
            //   robust(52q) R@10 0.699→0.795、MRR 0.737→0.741、zero 19.2%→11.5%（+9.6pp，值得开）
            //   general(30q)R@10 0.817→0.733、zero 16.7%→26.7%（-8.4pp，仍伤）
            // 均值 R@10 +3pp，但 zero-hit 均值 12.7% vs 13.2% 持平、延迟 475ms vs 152ms（3×）；
            // 短笔记语料（关键词式查询）Rerank 反而丢召回 → 默认关，设置页可开（文档型知识库建议开）。
            reranker_enabled: false,
            evidence_check_enabled: false,
            index_code_files: false,
        }
    }
}

/// 线程安全的可热更新配置容器
pub struct ConfigStore {
    inner: Arc<RwLock<IndexerConfig>>,
}

impl ConfigStore {
    pub fn new(initial: IndexerConfig) -> Self {
        Self {
            inner: Arc::new(RwLock::new(initial)),
        }
    }

    pub fn update(&self, config: IndexerConfig) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *guard = config;
    }

    pub fn read(&self) -> IndexerConfig {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clone_inner(&self) -> Arc<RwLock<IndexerConfig>> {
        self.inner.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 「代码文件索引」默认关闭：代码/配置文件被排除，文档类文件不受影响。
    #[test]
    fn code_files_are_excluded_when_switch_is_off() {
        // 代码（source_kind = code）
        assert!(!allows_file_with("src/main.rs", false), "rs 应被排除");
        assert!(!allows_file_with("web/app.ts", false), "ts 应被排除");
        // 配置文件（is_code = true，source_kind = data）
        assert!(!allows_file_with("config.yaml", false), "yaml 应被排除");
        assert!(!allows_file_with("Cargo.toml", false), "toml 应被排除");

        // 文档类：不受开关影响
        assert!(allows_file_with("docs/readme.md", false), "markdown 不应受影响");
        assert!(allows_file_with("paper.pdf", false), "pdf 不应受影响");
        assert!(allows_file_with("outline.opml", false), "opml 不应受影响");
        assert!(allows_file_with("Makefile", false), "文件名规则不应受影响");

        // 未登记格式交给装载侧给出 Unsupported，本处不拦截
        assert!(allows_file_with("weird.unknown-ext", false));
    }

    /// 开关打开后，代码文件与文档文件一律放行。
    #[test]
    fn code_files_are_allowed_when_switch_is_on() {
        assert!(allows_file_with("src/main.rs", true));
        assert!(allows_file_with("config.yaml", true));
        assert!(allows_file_with("docs/readme.md", true));
    }

    /// 默认配置必须是「关闭」——需求要求代码文件索引默认关。
    #[test]
    fn default_config_disables_code_indexing() {
        assert!(!IndexerConfig::default().index_code_files);
        assert!(!IndexerConfig::default().allows_file("src/main.rs"));
        assert!(IndexerConfig::default().allows_file("docs/readme.md"));
    }
}
