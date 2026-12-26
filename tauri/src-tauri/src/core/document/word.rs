//! DOCX 的结构化正文读取：zip + roxmltree，不执行 Word 宏、不修改源文件。
//!
//! 产出的文字同时供检索分块和只读查看器使用；每个正文块在文本中的字节范围
//! 对应一个 [`DocumentLocator::Word`]，分块完成后由 provenance 匹配器归因。

use std::io::{Cursor, Read};

use roxmltree::{Document, Node};

use crate::core::document::loader::SkipReason;
use crate::core::document::provenance::{DocumentLocator, LocatorSpan, WordStory};

const MAX_DOCUMENT_XML_BYTES: u64 = 64 * 1024 * 1024;
const MAX_QUOTE_CHARS: usize = 240;

#[derive(Debug, Clone)]
pub struct WordOutcome {
    pub text: String,
    pub locator_spans: Vec<LocatorSpan>,
    pub warnings: Vec<String>,
}

#[derive(Default)]
struct TextBuilder {
    text: String,
    spans: Vec<LocatorSpan>,
}

impl TextBuilder {
    fn append(&mut self, piece: &str, locator: Option<DocumentLocator>) {
        let start = self.text.len();
        self.text.push_str(piece);
        if let Some(locator) = locator {
            self.spans.push(LocatorSpan {
                byte_start: start,
                byte_end: self.text.len(),
                locator,
            });
        }
    }
}

/// 解析 DOCX 正文及页眉、页脚、脚注、尾注。批注不作只读索引/定位。
/// 失败时由 loader 回退 anydoc 文本（无精确 locator）而不是让文件打不开。
pub fn extract_docx(bytes: &[u8]) -> Result<WordOutcome, SkipReason> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(zip_error)?;
    let names = list_part_names(&mut zip);
    let xml = read_part(&mut zip, "word/document.xml", MAX_DOCUMENT_XML_BYTES)?;
    let mut builder = TextBuilder::default();
    let mut warnings = Vec::new();

    {
        let doc = parse_xml(&xml, "word/document.xml")?;
        let body = doc
            .descendants()
            .find(|node| node.is_element() && node.tag_name().name() == "body")
            .ok_or_else(|| SkipReason::MissingPart {
                part: "w:body".to_string(),
            })?;
        let mut blocks = Vec::new();
        collect_blocks(body, &mut blocks);
        // 文本框在正文段落内部；读取段落文本时被跳过，这里作为独立块追加，
        // 避免“可见但搜不到”。如果文本框重复出现在 AlternateContent 的回退分支，
        // 最坏只是增加冗余检索文本，不影响正文定位。
        collect_textbox_blocks(body, &mut blocks);
        append_blocks(
            &mut builder,
            &blocks,
            "word/document.xml",
            &WordStory::Body,
            &mut Vec::new(),
        );
    }

    for (name, story) in extra_story_parts(&names) {
        let xml = match read_part(&mut zip, &name, MAX_DOCUMENT_XML_BYTES) {
            Ok(xml) => xml,
            Err(error) => {
                warnings.push(format!("{name} 读取失败，未纳入索引：{}", error.message()));
                continue;
            }
        };
        let doc = match parse_xml(&xml, &name) {
            Ok(doc) => doc,
            Err(error) => {
                warnings.push(format!("{name} 解析失败，未纳入索引：{}", error.message()));
                continue;
            }
        };
        let root = doc.root_element();
        let mut blocks = Vec::new();
        if matches!(&story, WordStory::Footnote | WordStory::Endnote) {
            for container in root.children().filter(|node| node.is_element()) {
                if matches!(container.tag_name().name(), "footnote" | "endnote") {
                    collect_blocks(container, &mut blocks);
                }
            }
        } else {
            collect_blocks(root, &mut blocks);
            collect_textbox_blocks(root, &mut blocks);
        }
        if blocks.is_empty() {
            continue;
        }
        builder.append("\n\n", None);
        builder.append(&format!("〔{}〕\n\n", story_label(&story)), None);
        append_blocks(
            &mut builder,
            &blocks,
            &name,
            &story,
            &mut Vec::new(),
        );
    }

    Ok(WordOutcome {
        text: builder.text,
        locator_spans: builder.spans,
        warnings,
    })
}

fn append_blocks(
    builder: &mut TextBuilder,
    blocks: &[Node<'_, '_>],
    part: &str,
    story: &WordStory,
    heading_stack: &mut Vec<(u8, String)>,
) {
    for (block_index, block) in blocks.iter().enumerate() {
        let block_index = block_index as u32;
        match block.tag_name().name() {
            "p" => {
                let (raw, style, outline, para_id) = read_paragraph(*block);
                let text = normalize_inline(&raw);
                if text.is_empty() {
                    continue;
                }
                let heading = heading_level(style.as_deref(), outline);
                if let Some(level) = heading {
                    heading_stack.retain(|(existing, _)| *existing < level);
                    heading_stack.push((level, text.clone()));
                }
                let heading_path = current_heading_path(heading_stack);
                let rendered = if let Some(level) = heading {
                    format!("{} {}\n\n", "#".repeat(level as usize), text)
                } else {
                    format!("{text}\n\n")
                };
                let locator = DocumentLocator::Word {
                    part: part.to_string(),
                    story: story.clone(),
                    heading_path,
                    block_path: vec![block_index],
                    para_id,
                    quote: make_quote(&text),
                };
                builder.append(&rendered, Some(locator));
            }
            "tbl" => {
                let rows: Vec<Node> = block
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "tr")
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                let mut first_nonempty = true;
                for (row_index, row) in rows.iter().enumerate() {
                    let cells: Vec<String> = row
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "tc")
                        .map(cell_text)
                        .collect();
                    if cells.iter().all(|cell| cell.trim().is_empty()) {
                        continue;
                    }
                    let quote = make_quote(&cells.join(" | "));
                    let escaped = cells
                        .iter()
                        .map(|cell| cell.replace('|', "\\|"))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let rendered = format!("| {escaped} |\n");
                    let locator = DocumentLocator::Word {
                        part: part.to_string(),
                        story: story.clone(),
                        heading_path: current_heading_path(heading_stack),
                        block_path: vec![block_index, row_index as u32],
                        para_id: None,
                        quote,
                    };
                    builder.append(&rendered, Some(locator));
                    if first_nonempty {
                        let separator = format!(
                            "| {} |\n",
                            cells.iter().map(|_| "---").collect::<Vec<_>>().join(" | ")
                        );
                        builder.append(&separator, None);
                        first_nonempty = false;
                    }
                }
                builder.append("\n", None);
            }
            _ => {}
        }
    }
}

fn parse_xml<'a>(xml: &'a str, name: &str) -> Result<Document<'a>, SkipReason> {
    Document::parse(xml).map_err(|error| SkipReason::Malformed {
        detail: format!("{name} 解析失败: {error}"),
    })
}

fn list_part_names(zip: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Vec<String> {
    (0..zip.len())
        .filter_map(|index| zip.by_index(index).ok().map(|entry| entry.name().to_string()))
        .collect()
}

fn extra_story_parts(names: &[String]) -> Vec<(String, WordStory)> {
    let mut parts: Vec<(String, WordStory)> = names
        .iter()
        .filter_map(|name| {
            if name == "word/footnotes.xml" {
                return Some((name.clone(), WordStory::Footnote));
            }
            if name == "word/endnotes.xml" {
                return Some((name.clone(), WordStory::Endnote));
            }
            if name.starts_with("word/header") && name.ends_with(".xml") {
                return Some((name.clone(), WordStory::Header));
            }
            if name.starts_with("word/footer") && name.ends_with(".xml") {
                return Some((name.clone(), WordStory::Footer));
            }
            None
        })
        .collect();
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    parts
}

fn story_label(story: &WordStory) -> &'static str {
    match story {
        WordStory::Body => "正文",
        WordStory::Header => "页眉",
        WordStory::Footer => "页脚",
        WordStory::Footnote => "脚注",
        WordStory::Endnote => "尾注",
        WordStory::Comment => "批注",
    }
}

fn collect_textbox_blocks<'a, 'input>(
    root: Node<'a, 'input>,
    out: &mut Vec<Node<'a, 'input>>,
) {
    for textbox in root
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "txbxContent")
    {
        collect_blocks(textbox, out);
    }
}

fn collect_blocks<'a, 'input>(node: Node<'a, 'input>, out: &mut Vec<Node<'a, 'input>>) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "p" | "tbl" => out.push(child),
            "sdt" => {
                if let Some(content) = child
                    .children()
                    .find(|n| n.is_element() && n.tag_name().name() == "sdtContent")
                {
                    collect_blocks(content, out);
                }
            }
            _ => {}
        }
    }
}

fn read_paragraph(p: Node<'_, '_>) -> (String, Option<String>, Option<u8>, Option<u32>) {
    let style = child_by_name(p, "pPr")
        .and_then(|ppr| child_by_name(ppr, "pStyle"))
        .and_then(|style| local_attr(style, "val"))
        .map(str::to_string);
    let outline = child_by_name(p, "pPr")
        .and_then(|ppr| child_by_name(ppr, "outlineLvl"))
        .and_then(|node| local_attr(node, "val"))
        .and_then(|value| value.parse::<u8>().ok());
    let para_id = p
        .attributes()
        .find(|attr| attr.name() == "paraId")
        .and_then(|attr| u32::from_str_radix(attr.value(), 16).ok());
    let mut text = String::new();
    collect_text(p, &mut text);
    (text, style, outline, para_id)
}

fn collect_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "pPr" | "rPr" | "tblPr" | "trPr" | "tcPr" | "sectPr" => {}
            "t" => {
                if let Some(text) = child.text() {
                    out.push_str(text);
                }
            }
            "tab" => out.push(' '),
            "br" | "cr" => out.push('\n'),
            // 嵌入对象/文本框/域指令不是正文的普通文本。文本框内段落会被
            // Word 作为独立内容保留；当前只从正文主流程读取，不在此处重复。
            "drawing" | "pict" | "object" | "AlternateContent" | "instrText" | "delText"
            | "fldChar" => {}
            _ => collect_text(child, out),
        }
    }
}

fn cell_text(cell: Node<'_, '_>) -> String {
    let mut text = String::new();
    collect_text(cell, &mut text);
    normalize_inline(&text)
}

fn normalize_inline(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn heading_level(style: Option<&str>, outline: Option<u8>) -> Option<u8> {
    if let Some(style) = style {
        let lower = style.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("heading") {
            if let Ok(level) = rest.trim().parse::<u8>() {
                if (1..=6).contains(&level) {
                    return Some(level);
                }
            }
        }
        if lower == "title" {
            return Some(1);
        }
    }
    outline.and_then(|value| {
        if value < 6 {
            Some(value + 1)
        } else {
            None
        }
    })
}

fn current_heading_path(stack: &[(u8, String)]) -> Vec<String> {
    stack.iter().map(|(_, text)| text.clone()).collect()
}

fn make_quote(text: &str) -> String {
    text.chars().take(MAX_QUOTE_CHARS).collect()
}

fn child_by_name<'a, 'input>(
    node: Node<'a, 'input>,
    name: &str,
) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == name)
}

fn local_attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == name)
        .map(|attr| attr.value())
}

fn read_part(
    zip: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
) -> Result<String, SkipReason> {
    let mut entry = zip.by_name(name).map_err(|_| SkipReason::MissingPart {
        part: name.to_string(),
    })?;
    if entry.size() > limit {
        return Err(SkipReason::ResourceLimit {
            limit: format!("{name} 解压后超过 {} MB", limit / 1024 / 1024),
        });
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes).map_err(|e| SkipReason::Malformed {
        detail: format!("{name} 读取失败: {e}"),
    })?;
    String::from_utf8(bytes).map_err(|_| SkipReason::Malformed {
        detail: format!("{name} 不是 UTF-8 XML"),
    })
}

fn zip_error(error: zip::result::ZipError) -> SkipReason {
    SkipReason::Malformed {
        detail: format!("DOCX 容器不可读: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_headings_paragraphs_and_tables_with_locators() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p w14:paraId="0000002A"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>第一章</w:t></w:r></w:p>
    <w:p><w:r><w:t>第一段正文。</w:t></w:r></w:p>
    <w:tbl>
      <w:tr><w:tc><w:p><w:r><w:t>名称</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>数值</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>甲</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>12</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:p><w:r><w:t>表后段落。</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("word/document.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        use std::io::Write;
        writer.write_all(xml.as_bytes()).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let out = extract_docx(&bytes).expect("DOCX 应能提取");
        assert!(out.text.contains("第一章"));
        assert!(out.text.contains("第一段正文"));
        assert!(out.text.contains("表后段落"));
        assert_eq!(out.locator_spans.len(), 5, "标题+段+两行表+尾段");
        match &out.locator_spans[0].locator {
            DocumentLocator::Word { heading_path, para_id, .. } => {
                assert_eq!(heading_path, &vec!["第一章".to_string()]);
                assert_eq!(*para_id, Some(0x2A));
            }
            other => panic!("应当是 Word locator: {other:?}"),
        }
        let table_row = &out.locator_spans[2].locator;
        match table_row {
            DocumentLocator::Word { block_path, quote, .. } => {
                assert_eq!(block_path.len(), 2);
                assert!(quote.contains("名称"));
            }
            other => panic!("应当是 Word 表格 locator: {other:?}"),
        }
    }

    #[test]
    fn extracts_headers_footnotes_and_textbox_paragraphs() {
        use std::io::Write;
        let document = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>正文第一段。</w:t></w:r></w:p>
    <w:p><w:r><w:drawing><w:txbxContent><w:p><w:r><w:t>文本框中的文字。</w:t></w:r></w:p></w:txbxContent></w:drawing></w:r></w:p>
  </w:body>
</w:document>"#;
        let header = r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>页眉里的文字。</w:t></w:r></w:p></w:hdr>"#;
        let footnotes = r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>脚注里的文字。</w:t></w:r></w:p></w:footnote></w:footnotes>"#;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, xml) in [
            ("word/document.xml", document),
            ("word/header1.xml", header),
            ("word/footnotes.xml", footnotes),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(xml.as_bytes()).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        let out = extract_docx(&bytes).expect("DOCX 应能提取");
        for expected in ["正文第一段", "文本框中的文字", "页眉里的文字", "脚注里的文字"] {
            assert!(out.text.contains(expected), "应提取文字: {expected}");
        }
        let has = |story: WordStory| {
            out.locator_spans.iter().any(|span| match &span.locator {
                DocumentLocator::Word { story: found, .. } => found == &story,
                _ => false,
            })
        };
        assert!(has(WordStory::Body));
        assert!(has(WordStory::Header));
        assert!(has(WordStory::Footnote));
    }
}
