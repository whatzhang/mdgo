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

/// Word 中能够承载正文的 part/story 分类。当前结构化提取覆盖正文；
/// 其他 story 经 anydoc 兜底时不会伪造此定位。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WordStory {
    Body,
    Header,
    Footer,
    Footnote,
    Endnote,
    Comment,
}

/// 索引期生成、同一文件版本内有效的结构位置。
///
/// 这些位置只在整份文件 SHA-256 相同的条件下使用；文件变化后不重锚。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocumentLocator {
    Word {
        part: String,
        story: WordStory,
        heading_path: Vec<String>,
        /// 正文块路径：段落 `[block]`；表格行 `[table_block, row]`。
        block_path: Vec<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        para_id: Option<u32>,
        quote: String,
    },
    Excel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sheet_id: Option<u32>,
        sheet_name: String,
        /// A1 区域（无 `$`，如 `B7:D15`）；由本次实际贡献的单元格矩形得到。
        range: String,
        /// 实际贡献内容的零基行列。
        cells: Vec<(u32, u32)>,
    },
}

impl DocumentLocator {
    /// 用于来源聚合的稳定键；仅供同一次检索结果去重，不作为跨版本身份。
    pub fn group_key(&self) -> String {
        match self {
            DocumentLocator::Word {
                part,
                story,
                heading_path,
                block_path,
                para_id,
                quote,
            } => format!(
                "word:{}:{:?}:{}:{}:{}:{}",
                part,
                story,
                heading_path.join("\u{1f}"),
                block_path
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join("."),
                para_id.map(|v| v.to_string()).unwrap_or_default(),
                quote
            ),
            DocumentLocator::Excel {
                sheet_id,
                sheet_name,
                range,
                ..
            } => format!(
                "excel:{}:{}:{}",
                sheet_id.map(|v| v.to_string()).unwrap_or_default(),
                sheet_name,
                range
            ),
        }
    }
}

/// `DocumentSource.text` 中的一段与对应结构定位。字节范围是在拼接正文时
/// 直接记录的，供分块完成后用文本窗口归因；不把定位当作永久身份。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocatorSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub locator: DocumentLocator,
}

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
    /// Word/Excel 等文档的结构定位；无法可靠归因或旧记录为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<DocumentLocator>,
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
    let locators = if src.locator_spans.is_empty() {
        None
    } else {
        Some(LocatorMatcher::from_source(src))
    };

    for chunk in chunks {
        let page = pdf_pages
            .as_ref()
            .and_then(|matcher| matcher.page_for_text(&chunk.text));
        let locator = locators
            .as_ref()
            .and_then(|matcher| matcher.locator_for_text(&chunk.text));
        chunk.source = Some(SourceInfo {
            doc_id: src.doc_id.clone(),
            source_hash: Some(source_hash.to_string()),
            page,
            locator,
        });
    }
}

/// 把 chunk 文本归到 `DocumentSource.locator_spans` 中最匹配的一段。
/// 与 PDF 的页匹配同一思路：短窗口哈希 + 候选兜底，不把多段拼成一个定位。
struct LocatorMatcher {
    spans: Vec<LocatorSpan>,
    normalized_spans: Vec<String>,
    gram_spans: HashMap<u64, Vec<usize>>,
}

impl LocatorMatcher {
    fn from_source(src: &DocumentSource) -> Self {
        let mut spans = Vec::new();
        let mut normalized_spans = Vec::new();
        let mut gram_spans: HashMap<u64, Vec<usize>> = HashMap::new();
        for span in &src.locator_spans {
            let Some(text) = src.text.get(span.byte_start..span.byte_end) else {
                continue;
            };
            let normalized = normalize_for_match(text);
            if normalized.is_empty() {
                continue;
            }
            let index = spans.len();
            spans.push(span.clone());
            normalized_spans.push(normalized.clone());
            let boundaries: Vec<usize> = normalized.char_indices().map(|(i, _)| i).collect();
            // 与 `match_windows` 的 24 字符查询窗口保持一致，否则哈希快路
            // 永远不命中，所有请求都会退化成 spans × candidates 的线性扫描。
            const GRAM_CHARS: usize = 24;
            if boundaries.len() < GRAM_CHARS {
                continue;
            }
            for i in 0..=boundaries.len() - GRAM_CHARS {
                let end = boundaries
                    .get(i + GRAM_CHARS)
                    .copied()
                    .unwrap_or(normalized.len());
                let list = gram_spans
                    .entry(hash_text(&normalized[boundaries[i]..end]))
                    .or_default();
                if list.last() != Some(&index) {
                    list.push(index);
                }
            }
        }
        Self {
            spans,
            normalized_spans,
            gram_spans,
        }
    }

    fn locator_for_text(&self, text: &str) -> Option<DocumentLocator> {
        let query = normalize_for_match(text);
        if query.is_empty() || self.spans.is_empty() {
            return None;
        }
        let candidates = match_candidates(text, &query);
        let mut counts: HashMap<usize, u32> = HashMap::new();
        for window in &candidates {
            if let Some(indices) = self.gram_spans.get(&hash_text(window)) {
                for index in indices {
                    *counts.entry(*index).or_insert(0) += 1;
                }
            }
        }
        if let Some((index, _)) = counts.into_iter().max_by(|(a, count_a), (b, count_b)| {
            count_a.cmp(count_b).then_with(|| b.cmp(a))
        }) {
            return self.spans.get(index).map(|span| span.locator.clone());
        }
        // 极短片段/极短块：按完整候选包含关系扫描。最靠前的块优先，避免
        // 同名标题被总是归到最后一个。
        let mut fallback_counts: HashMap<usize, u32> = HashMap::new();
        for candidate in &candidates {
            if candidate.chars().count() < 4 {
                continue;
            }
            for (index, span_text) in self.normalized_spans.iter().enumerate() {
                if span_text.contains(candidate) {
                    *fallback_counts.entry(index).or_insert(0) += 1;
                }
            }
        }
        fallback_counts
            .into_iter()
            .max_by(|(a, count_a), (b, count_b)| {
                count_a.cmp(count_b).then_with(|| b.cmp(a))
            })
            .and_then(|(index, _)| self.spans.get(index).map(|span| span.locator.clone()))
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
            const GRAM_CHARS: usize = 24;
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

    #[test]
    fn attaches_word_and_excel_locators_without_mixing_positions() {
        let text = "# 第一章 销售\n\n## 明细\n\n| 名称 | 数值 |\n| --- | --- |\n| 甲 | 12 |\n";
        let mut src = DocumentSource::for_test("demo.docx", text);
        src.source_hash = Some("office-hash".to_string());
        let word_locator = DocumentLocator::Word {
            part: "word/document.xml".to_string(),
            story: WordStory::Body,
            heading_path: vec!["第一章 销售".to_string(), "明细".to_string()],
            block_path: vec![2, 1],
            para_id: None,
            quote: "甲 | 12".to_string(),
        };
        let row_start = text.find("| 甲 | 12 |").unwrap();
        src.locator_spans.push(LocatorSpan {
            byte_start: row_start,
            byte_end: text.len(),
            locator: word_locator.clone(),
        });
        let mut chunks = crate::core::db::utils::build_document_chunks(
            &src,
            &[
                crate::core::db::chunk_splitter::ChunkResult::plain(
                    "第一章 销售\n\n## 明细".to_string(),
                ),
                crate::core::db::chunk_splitter::ChunkResult::plain(
                    "| 甲 | 12 |".to_string(),
                ),
            ],
        );
        attach_source_info(&mut chunks, &src);
        assert_eq!(
            chunks[1].source.as_ref().and_then(|info| info.locator.as_ref()),
            Some(&word_locator)
        );
        assert!(chunks[0].source.as_ref().and_then(|info| info.locator.as_ref()).is_none());

        let excel = DocumentLocator::Excel {
            sheet_id: Some(2),
            sheet_name: "销售总览".to_string(),
            range: "A4:H4".to_string(),
            cells: vec![(3, 0), (3, 1)],
        };
        let key = excel.group_key();
        assert!(key.starts_with("excel:2:销售总览:A4:H4"));
    }

    #[test]
    fn office_fixture_chunks_get_structured_locators() {
        let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/office");
        let xlsx = base.join("poc-workbook.xlsx");
        if !xlsx.exists() {
            return;
        }
        let src = crate::core::document::loader::load_document(&xlsx, "poc-workbook.xlsx")
            .expect("XLSX fixture 应可装载");
        assert_eq!(src.converter, crate::core::document::loader::ConverterInfo::ANYDOC);
        assert!(!src.locator_spans.is_empty(), "Excel 应有结构定位区间");
        let uppercase = crate::core::document::loader::load_document(&xlsx, "POC-WORKBOOK.XLSX")
            .expect("大写扩展名也应走同一条转换路径");
        assert!(!uppercase.locator_spans.is_empty(), "大写扩展名也必须生成 locator");
        let chunks = crate::core::pipeline::chunk_document(&src, 448, 56, None);
        let target = chunks
            .iter()
            .find(|chunk| chunk.text.contains("定位目标"))
            .expect("分块应包含目标单元格文本");
        match target.source.as_ref().and_then(|info| info.locator.as_ref()) {
            Some(DocumentLocator::Excel { sheet_name, range, .. }) => {
                assert_eq!(sheet_name, "明细数据");
                assert!(range.contains("1200"), "定位应在 H1200 所在行: {range}");
            }
            other => panic!("目标 chunk 应带 Excel locator: {other:?}"),
        }

        let docx = base.join("poc-workbook.docx");
        let src = crate::core::document::loader::load_document(&docx, "poc-workbook.docx")
            .expect("DOCX fixture 应可装载");
        assert!(!src.locator_spans.is_empty(), "Word 应有结构定位区间");
        let chunks = crate::core::pipeline::chunk_document(&src, 448, 56, None);
        assert!(chunks.iter().any(|chunk| {
            matches!(
                chunk.source.as_ref().and_then(|info| info.locator.as_ref()),
                Some(DocumentLocator::Word { heading_path, .. })
                    if heading_path.iter().any(|heading| heading.contains("第一章"))
            )
        }), "Word 正文 chunk 应能归到具体段落（小文档整篇一块时归到首个结构块）");
    }
}
