//! 索引时的轻量出处信息。
//!
//! 这里不保存历史文件，也不做“改文后重新定位”。只记录当时建立索引的
//! 文档身份、文件内容哈希和 PDF 页码，供点击引用时做一次廉价的
//! “文件还是不是原来那一份”校验。

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::core::db::lance::DocumentChunk;
use crate::core::document::loader::DocumentSource;

/// 随 chunk / 检索结果 / 聊天来源传递的出处快照。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SourceInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    /// 建立这条索引时，源文件真实字节的 SHA-256。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    /// PDF 的 1-based 页码；非 PDF 或无法可靠归因时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
}

impl SourceInfo {
    pub fn has_page(&self) -> bool {
        self.page.is_some()
    }
}

/// 给最终分块补上出处。调用点必须在 token budget 重切完成之后，
/// 否则验证器把一块重切成多块时会复制出错误的页码。
pub fn attach_source_info(chunks: &mut [DocumentChunk], src: &DocumentSource) {
    let Some(source_hash) = src
        .source_hash
        .as_deref()
        .filter(|value| !value.is_empty())
    else {
        return;
    };

    let pdf_pages = if src.page_spans.is_empty() {
        None
    } else {
        Some(PdfPageMatcher::from_source(src))
    };

    for chunk in chunks {
        let page = pdf_pages
            .as_ref()
            .and_then(|matcher| matcher.page_for_text(&chunk.text));
        chunk.source = Some(SourceInfo {
            doc_id: src.doc_id.clone(),
            source_hash: Some(source_hash.to_string()),
            page,
        });
    }
}

/// 只用于把最终 chunk 文本归到一页；不保存字符偏移，不把页码当永久身份。
struct PdfPageMatcher {
    pages: Vec<(u32, String)>,
    /// 短窗口哈希 → 出现页列表。页内逐字符取窗口，查询侧再做同一哈希；
    /// 这样每个 chunk 不需要拿所有窗口去扫描整份文档。
    gram_pages: HashMap<u64, Vec<u32>>,
}

impl PdfPageMatcher {
    fn from_source(src: &DocumentSource) -> Self {
        let mut pages = Vec::new();
        for span in &src.page_spans {
            let Some(text) = src.text.get(span.byte_start..span.byte_end) else {
                continue;
            };
            let normalized = normalize_for_match(text);
            if !normalized.is_empty() {
                pages.push((span.page, normalized));
            }
        }
        pages.sort_by_key(|(page, _)| *page);
        const GRAM_CHARS: usize = 16;
        let mut gram_pages = HashMap::new();
        for (page, normalized) in &pages {
            let boundaries: Vec<usize> = normalized.char_indices().map(|(i, _)| i).collect();
            if boundaries.len() < GRAM_CHARS {
                continue;
            }
            for i in 0..=boundaries.len() - GRAM_CHARS {
                let end = boundaries
                    .get(i + GRAM_CHARS)
                    .copied()
                    .unwrap_or(normalized.len());
                let pages_for_gram: &mut Vec<u32> = gram_pages
                    .entry(hash_text(&normalized[boundaries[i]..end]))
                    .or_default();
                if pages_for_gram.last() != Some(page) {
                    pages_for_gram.push(*page);
                }
            }
        }
        Self { pages, gram_pages }
    }

    fn page_for_text(&self, text: &str) -> Option<u32> {
        let query = normalize_for_match(text);
        if query.is_empty() || self.pages.is_empty() {
            return None;
        }

        let candidates = match_candidates(text, &query);
        let mut counts: HashMap<u32, u32> = HashMap::new();
        for window in &candidates {
            let key = hash_text(window);
            if let Some(pages) = self.gram_pages.get(&key) {
                for page in pages {
                    *counts.entry(*page).or_insert(0) += 1;
                }
            }
        }

        let by_gram = counts
            .into_iter()
            .max_by(|(page_a, count_a), (page_b, count_b)| {
                // 命中数多者优先；同分时页码小者（靠前）优先。
                count_a.cmp(count_b).then_with(|| page_b.cmp(page_a))
            })
            .map(|(page, _)| page);
        if by_gram.is_some() {
            return by_gram;
        }
        // 极短片段/极短页的兜底：用包含完整行或完整片段的候选逐页查找。
        let mut fallback_counts: HashMap<u32, u32> = HashMap::new();
        for candidate in &candidates {
            if candidate.chars().count() < 4 {
                continue;
            }
            for (page, page_text) in &self.pages {
                if page_text.contains(candidate) {
                    *fallback_counts.entry(*page).or_insert(0) += 1;
                }
            }
        }
        fallback_counts
            .into_iter()
            .max_by(|(page_a, count_a), (page_b, count_b)| {
                count_a.cmp(count_b).then_with(|| page_b.cmp(page_a))
            })
            .map(|(page, _)| page)
    }
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn match_candidates(original: &str, normalized: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    // 分块器可能给 chunk 加了原文没有的标题。按行再取候选，能避免
    // 这个合成前缀把后面短正文的匹配窗口“带偏”。
    for line in original.lines() {
        let line = normalize_for_match(line);
        if line.chars().count() >= 8 {
            candidates.extend(match_windows(&line));
        }
    }
    candidates.extend(match_windows(normalized));
    candidates.sort();
    candidates.dedup();
    candidates
}

/// 生成用于跨页匹配的短窗口。前缀里的合成标题（分块器添加）通常不会命中，
/// 后面的正文仍能命中其真实页。
fn match_windows(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    const WINDOW_CHARS: usize = 24;
    const STEP_CHARS: usize = 12;

    if chars.len() <= WINDOW_CHARS {
        return vec![chars.iter().collect()];
    }

    let mut windows = Vec::new();
    let mut start = 0usize;
    while start + WINDOW_CHARS <= chars.len() {
        windows.push(chars[start..start + WINDOW_CHARS].iter().collect());
        start += STEP_CHARS;
    }
    windows
}

fn normalize_for_match(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::document::loader::PageSpan;

    fn source(text: &str, spans: Vec<(u32, usize, usize)>) -> DocumentSource {
        let mut src = DocumentSource::for_test("demo.pdf", text);
        src.source_hash = Some("source-hash".to_string());
        src.doc_id = Some("doc-demo".to_string());
        src.page_spans = spans
            .into_iter()
            .map(|(page, byte_start, byte_end)| PageSpan {
                page,
                byte_start,
                byte_end,
            })
            .collect();
        src
    }

    #[test]
    fn finds_single_page_by_text() {
        let text = "第一页介绍知识库。\n第二页介绍全文检索。";
        let second_start = text.find("第二页").unwrap();
        let src = source(text, vec![(1, 0, second_start), (2, second_start, text.len())]);
        let matcher = PdfPageMatcher::from_source(&src);
        assert_eq!(matcher.page_for_text("第二页介绍全文检索"), Some(2));
        assert_eq!(matcher.page_for_text("这一句并不在原文里"), None);
    }

    #[test]
    fn handles_chunk_spanning_pages_and_synthetic_prefix() {
        let text = "第一页 AAA 共同内容 BBB。\n第二页 CCC 更多正文内容。";
        let second_start = text.find("第二页").unwrap();
        let src = source(text, vec![(1, 0, second_start), (2, second_start, text.len())]);
        let matcher = PdfPageMatcher::from_source(&src);
        assert!(matcher
            .page_for_text("这是分块器添加的标题\n第二页 CCC 更多正文内容")
            .is_some());
        assert!(matches!(
            matcher.page_for_text("第一页 AAA 共同内容 BBB。\n第二页 CCC 更多正文内容。"),
            Some(1 | 2)
        ));
    }

    #[test]
    fn attaches_source_info_after_chunking() {
        let text = "第一页介绍知识库。\n第二页介绍全文检索。";
        let second_start = text.find("第二页").unwrap();
        let src = source(text, vec![(1, 0, second_start), (2, second_start, text.len())]);
        let mut chunks = crate::core::db::utils::build_document_chunks(
            &src,
            &[crate::core::db::chunk_splitter::ChunkResult::plain(
                "第二页介绍全文检索".to_string(),
            )],
        );
        attach_source_info(&mut chunks, &src);
        let info = chunks[0].source.as_ref().unwrap();
        assert_eq!(info.doc_id.as_deref(), Some("doc-demo"));
        assert_eq!(info.source_hash.as_deref(), Some("source-hash"));
        assert_eq!(info.page, Some(2));
    }

    #[test]
    fn repeated_page_text_does_not_force_first_page() {
        let common = "共同说明文字用于模拟重复页眉".repeat(6);
        let extra = "第二页独有的后文用于补充说明。";
        let p1 = common.clone();
        let p2 = format!("{common}{extra}");
        let text = format!("{p1}\n{p2}");
        let p2_start = p1.len() + 1;
        let src = source(&text, vec![(1, 0, p1.len()), (2, p2_start, text.len())]);
        let matcher = PdfPageMatcher::from_source(&src);
        assert_eq!(matcher.page_for_text(&p2), Some(2));
    }

    #[test]
    fn real_pdf_fixture_chunks_get_pdf_pages() {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let mut src = crate::core::pipeline::load_document(&fixture, "fixture.pdf").unwrap();
        src.doc_id = Some("doc-fixture".to_string());
        let chunks = crate::core::pipeline::chunk_document(&src, 448, 56, None);
        assert!(!chunks.is_empty());
        let with_page = chunks
            .iter()
            .filter(|chunk| chunk.source.as_ref().and_then(|info| info.page).is_some())
            .count();
        assert!(with_page > 0, "真实 PDF 至少应有一部分 chunk 归到页");
        assert!(chunks.iter().all(|chunk| {
            chunk.source.as_ref().and_then(|info| info.source_hash.as_deref())
                == src.source_hash.as_deref()
        }));
    }
}
