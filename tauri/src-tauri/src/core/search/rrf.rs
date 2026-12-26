//! 多路召回融合：Reciprocal Rank Fusion（RRF）。
//!
//! # 为什么用 RRF 而非线性加权
//! 向量余弦分数（0~1 窄带）与 BM25 归一化分数（最高分恒 1.0、长尾极陡）**物理意义不可比**，
//! 直接 `alpha*vec + (1-alpha)*bm25` 会让某一路异常分数压制另一路，且对语料分布敏感。
//! RRF 只依赖**排名**（`score = w/(k+rank)`），对分数尺度完全鲁棒——
//! Azure AI Search / Elasticsearch / Weaviate 混合检索均默认采用 RRF(k=60)。
//!
//! # 扩展：加权 RRF
//! 保留现有 `fusion_alpha` 配置作为**每路权重偏置**（`weight_vec = alpha`，
//! `weight_bm25 = 1-alpha`），既兼容现有配置语义（代码查询偏 BM25），
//! 又避免线性加权在原理层面的不可比问题。

use std::collections::HashMap;

use crate::core::db::lance::SearchHit;
use crate::core::document::provenance::SourceInfo;

/// RRF 融合配置。
#[derive(Debug, Clone)]
pub struct RrfConfig {
    /// RRF 常数 k（生产默认 60：Elasticsearch / Azure / Weaviate 通用取值）
    pub k: u32,
    /// 向量路权重（= 现有 fusion_alpha 语义：越高越偏语义）
    pub weight_vec: f32,
    /// BM25 路权重（= 1 - fusion_alpha）
    pub weight_bm25: f32,
    /// 符号路权重（代码查询专用，固定权重）
    pub weight_symbol: f32,
}

impl Default for RrfConfig {
    fn default() -> Self {
        Self {
            k: 60,
            weight_vec: 0.6,
            weight_bm25: 0.4,
            weight_symbol: 1.0,
        }
    }
}

/// 融合中间条目（按 doc_name + chunk_index 合并各路贡献）。
#[derive(Default)]
struct Entry {
    rrf_score: f32,
    score_vec: f32,
    score_bm25: f32,
    text: String,
    path_json: Option<String>,
    sentence_window: Option<String>,
    symbol_name: Option<String>,
    symbol_kind: Option<String>,
    chunk_type: Option<String>,
    /// 🟠 M9：文档标签（JSON 数组字符串），供融合后内存标签过滤
    tags: Option<String>,
    /// Phase 0C：来源粒度键（向量路提供；BM25/符号路 schema 未存 → 以向量路为准）
    source_kind: Option<String>,
    /// Phase 0C：转换器身份 `id@version`
    converter: Option<String>,
    /// §4.7 / R3：表格表头列名（向量路提供）
    table_headers: Option<String>,
    /// 索引期出处；多路命中时必须来自同一 chunk，冲突则宁可不带。
    source: Option<SourceInfo>,
    source_conflict: bool,
}

/// 将单路 hits 的排名贡献累加到融合表。
///
/// 同路内同一 key 出现多次（理论不会，防御处理）取首次（rank 更优）贡献。
fn accumulate(
    map: &mut HashMap<(String, u32), Entry>,
    hits: Vec<SearchHit>,
    weight: f32,
    k: u32,
    field: FuseField,
) {
    for (rank, hit) in hits.into_iter().enumerate() {
        let key = (hit.doc_name.clone(), hit.chunk_index);
        let incoming_source = hit.source.clone();
        let entry = map.entry(key).or_default();
        entry.rrf_score += weight / (k as f32 + (rank as u32 + 1) as f32);
        match field {
            FuseField::Vec => {
                entry.score_vec = entry.score_vec.max(hit.score_vec.max(hit.score));
                entry.text = hit.text.clone();
                entry.path_json = entry.path_json.clone().or(hit.path_json);
                entry.sentence_window = entry.sentence_window.clone().or(hit.sentence_window);
                if entry.symbol_name.is_none() {
                    entry.symbol_name = hit.symbol_name;
                    entry.symbol_kind = hit.symbol_kind;
                }
                entry.chunk_type = entry.chunk_type.clone().or(hit.chunk_type);
                entry.tags = entry.tags.clone().or(hit.tags);
                entry.source_kind = entry.source_kind.clone().or(hit.source_kind);
                entry.converter = entry.converter.clone().or(hit.converter);
                entry.table_headers = entry.table_headers.clone().or(hit.table_headers);
            }
            FuseField::Bm25 => {
                entry.score_bm25 = entry.score_bm25.max(hit.score_bm25.max(hit.score));
                if entry.text.is_empty() {
                    entry.text = hit.text.clone();
                }
                if entry.symbol_name.is_none() {
                    entry.symbol_name = hit.symbol_name;
                    entry.symbol_kind = hit.symbol_kind;
                }
                if entry.path_json.is_none() {
                    entry.path_json = hit.path_json;
                }
                if entry.sentence_window.is_none() {
                    entry.sentence_window = hit.sentence_window;
                }
                if entry.chunk_type.is_none() {
                    entry.chunk_type = hit.chunk_type;
                }
                if entry.tags.is_none() {
                    entry.tags = hit.tags;
                }
                if entry.source_kind.is_none() {
                    entry.source_kind = hit.source_kind;
                }
                if entry.converter.is_none() {
                    entry.converter = hit.converter;
                }
                if entry.table_headers.is_none() {
                    entry.table_headers = hit.table_headers;
                }
            }
            // 符号路：携带符号证据（symbol_name/symbol_kind）供下游保留与展示；
            // 文本/路径等元数据仅当其他路尚未填充时补充（向量路文本为基准，
            // 避免覆盖向量路的更完整文本）。
            FuseField::Symbol => {
                if entry.text.is_empty() {
                    entry.text = hit.text.clone();
                }
                if entry.path_json.is_none() {
                    entry.path_json = hit.path_json;
                }
                if entry.sentence_window.is_none() {
                    entry.sentence_window = hit.sentence_window;
                }
                if entry.chunk_type.is_none() {
                    entry.chunk_type = hit.chunk_type;
                }
                if entry.symbol_name.is_none() {
                    entry.symbol_name = hit.symbol_name;
                    entry.symbol_kind = hit.symbol_kind;
                }
                if entry.tags.is_none() {
                    entry.tags = hit.tags;
                }
                if entry.source_kind.is_none() {
                    entry.source_kind = hit.source_kind;
                }
                if entry.converter.is_none() {
                    entry.converter = hit.converter;
                }
                if entry.table_headers.is_none() {
                    entry.table_headers = hit.table_headers;
                }
            }
        }
        if !entry.source_conflict {
            match (&entry.source, incoming_source) {
                (None, incoming) => entry.source = incoming,
                (Some(existing), Some(incoming)) if existing != &incoming => {
                    // 同一路径/序号却给出来源不同的出处，说明上游索引不一致；
                    // 宁可丢失出处，也不把两个位置拼成一个“精确引用”。
                    entry.source = None;
                    entry.source_conflict = true;
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum FuseField {
    Vec,
    Bm25,
    Symbol,
}

/// 三路 RRF 融合（向量 / BM25 / 代码符号），返回按融合分数降序的结果。
///
/// - 双路/三路命中的文档获得叠加贡献 → 自然奖励"多路共识"
/// - 单路命中的低质量文档仅获单路贡献 → 排名靠后，被精排/阈值过滤
/// - 结果 `score` 归一化到 [0,1]（除以本批最高分），供无精排阶段的排序与阈值使用；
///   精排阶段会以 `score_rerank` 覆盖最终分
pub fn rrf_fuse(
    vec_hits: Vec<SearchHit>,
    bm25_hits: Vec<SearchHit>,
    symbol_hits: Vec<SearchHit>,
    cfg: &RrfConfig,
) -> Vec<SearchHit> {
    let k = cfg.k.max(1);
    let mut map: HashMap<(String, u32), Entry> = HashMap::new();

    let sym_count = symbol_hits.len();
    accumulate(&mut map, vec_hits, cfg.weight_vec, k, FuseField::Vec);
    accumulate(&mut map, bm25_hits, cfg.weight_bm25, k, FuseField::Bm25);
    if !symbol_hits.is_empty() {
        accumulate(&mut map, symbol_hits, cfg.weight_symbol, k, FuseField::Symbol);
    }

    let mut entries: Vec<(String, u32, Entry)> = map
        .drain()
        .map(|((doc_name, chunk_index), e)| (doc_name, chunk_index, e))
        .collect();

    entries.sort_by(|a, b| {
        b.2.rrf_score
            .partial_cmp(&a.2.rrf_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let max_score = entries
        .first()
        .map(|(_, _, e)| e.rrf_score)
        .unwrap_or(0.0);
    let norm = if max_score > 0.0 { 1.0 / max_score } else { 0.0 };

    log::info!(
        "[rrf] 融合完成: candidates={} 符号路命中={} max_rrf={:.4}",
        entries.len(),
        sym_count,
        max_score
    );

    entries
        .into_iter()
        .map(|(doc_name, chunk_index, e)| SearchHit {
            text: e.text,
            doc_name,
            chunk_index,
            score: (e.rrf_score * norm).clamp(0.0, 1.0),
            score_vec: e.score_vec.clamp(0.0, 1.0),
            score_bm25: e.score_bm25.clamp(0.0, 1.0),
            path_json: e.path_json,
            sentence_window: e.sentence_window,
            symbol_name: e.symbol_name,
            symbol_kind: e.symbol_kind,
            chunk_type: e.chunk_type,
            tags: e.tags,
            source_kind: e.source_kind,
            converter: e.converter,
            table_headers: e.table_headers,
            score_rerank: None,
            query_sources: Vec::new(),
            source: e.source,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(doc: &str, chunk_index: u32, score: f32, page: Option<u32>) -> SearchHit {
        SearchHit {
            text: "text".to_string(),
            doc_name: doc.to_string(),
            chunk_index,
            score,
            score_vec: score,
            score_bm25: score,
            path_json: None,
            sentence_window: None,
            symbol_name: None,
            symbol_kind: None,
            chunk_type: None,
            source_kind: Some("pdf".to_string()),
            converter: Some("pdf-inspector@1.19.0".to_string()),
            table_headers: None,
            tags: None,
            score_rerank: None,
            query_sources: Vec::new(),
            source: page.map(|page| SourceInfo {
                doc_id: Some("doc-1".to_string()),
                source_hash: Some("hash-1".to_string()),
                page: Some(page),
                locator: None,
            }),
        }
    }

    #[test]
    fn rrf_keeps_source_for_single_path_and_merged_hits() {
        let vec_hits = vec![hit("report.pdf", 0, 0.9, Some(4))];
        let bm25_hits = vec![hit("report.pdf", 0, 0.8, Some(4))];
        let out = rrf_fuse(vec_hits, bm25_hits, Vec::new(), &RrfConfig::default());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source.as_ref().and_then(|s| s.page), Some(4));

        let bm25_only = vec![hit("report.pdf", 1, 0.8, Some(7))];
        let out = rrf_fuse(Vec::new(), bm25_only, Vec::new(), &RrfConfig::default());
        assert_eq!(out[0].source.as_ref().and_then(|s| s.page), Some(7));
    }

    #[test]
    fn rrf_drops_conflicting_provenance_instead_of_mixing_it() {
        let vec_hits = vec![hit("report.pdf", 0, 0.9, Some(4))];
        let bm25_hits = vec![hit("report.pdf", 0, 0.8, Some(9))];
        let out = rrf_fuse(vec_hits, bm25_hits, Vec::new(), &RrfConfig::default());
        assert!(out[0].source.is_none());
    }
}
