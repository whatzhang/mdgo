//! 检索入口 / 出口门面（V2 收敛第一步）。
//!
//! 目的：所有调用方（Tauri 命令 / Agent 工具 / benchmark）统一构造 [`SearchRequest`]、
//! 统一接收 [`SearchResult`]，避免各入口各自决定 top_k 语义、各自去读分段计时。
//!
//! 当前覆盖两种模式（Hybrid / Bm25）；Dense-only 与 Exact 模式在向量检索层
//! 暴露 `use_exact` 后再扩展（见 docs/Embedding Pipeline V2 §4.2）。

use crate::core::db::lance::SearchHit;
use crate::core::db::bm25::QueryPath;
use crate::core::search::filters::{AppliedSearchFilters, SearchFilters};
use crate::core::types::RetrievalTimings;

/// 检索方式（与"向量是否精确搜索"正交，后续再拆 `VectorSearchMode`）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RetrievalMode {
    /// 全链路：向量 ∥ BM25 ∥ 符号路 → RRF → 精排 → finalize
    Hybrid,
    /// BM25 单路（评测/诊断；不含向量、RRF、精排）
    Bm25,
}

impl RetrievalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RetrievalMode::Hybrid => "hybrid",
            RetrievalMode::Bm25 => "bm25",
        }
    }
}

/// 一次检索请求（入口契约）
pub struct SearchRequest<'a> {
    pub dir_path: &'a str,
    pub query: &'a str,
    /// Hybrid 模式必填（查询向量）；Bm25 模式忽略
    pub query_vector: Option<&'a [f32]>,
    /// 可用过滤器（扩展名/标签/目录前缀/是否尊重意图）；仅 Hybrid 生效
    pub filters: Option<&'a SearchFilters>,
    /// 返回层条数（统一语义；候选层由内部自适应池决定）
    pub top_k: u32,
    pub mode: RetrievalMode,
}

/// 一次检索结果（出口契约）
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    /// 实际生效的过滤条件（仅 Hybrid + 带 filters 时回传，供前端解释）
    pub applied_filters: Option<AppliedSearchFilters>,
    /// 分段计时（Hybrid 有值；Bm25 单路暂无分段）
    pub timings: Option<RetrievalTimings>,
    /// BM25 单路命中路径（Strict-hit 评测用）；Hybrid 为 None
    pub bm25_path: Option<QueryPath>,
}
