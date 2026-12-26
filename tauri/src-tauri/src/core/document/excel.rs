//! XLSX/XLSM 的结构化文本抽取（OOXML zip + roxmltree）。
//!
//! 只为检索与只读定位生成“工作表-行列”级别的来源信息；不执行公式、不修改
//! 工作簿。每个非空行生成一个 Excel locator 片段，chunk 归属由 provenance
//! 的文本匹配器决定。复杂公式函数由查看器显示 Excel 保存的缓存结果。

use std::collections::HashMap;
use std::io::{Cursor, Read};

use roxmltree::{Document, Node};

use crate::core::document::loader::SkipReason;
use crate::core::document::provenance::{DocumentLocator, LocatorSpan};

const MAX_WORKBOOK_XML_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SHEET_XML_BYTES: u64 = 96 * 1024 * 1024;
const MAX_SHARED_STRINGS_XML_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SHEET_CELLS: usize = 1_000_000;
const MAX_CELL_TEXT_CHARS: usize = 8_000;

#[derive(Debug, Clone)]
pub struct ExcelOutcome {
    pub text: String,
    pub locator_spans: Vec<LocatorSpan>,
    pub warnings: Vec<String>,
}

#[derive(Default)]
struct TextBuilder {
    text: String,
    spans: Vec<LocatorSpan>,
    cell_count: usize,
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

pub fn extract_xlsx(bytes: &[u8]) -> Result<ExcelOutcome, SkipReason> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(zip_error)?;
    let workbook_xml = read_part(
        &mut zip,
        "xl/workbook.xml",
        MAX_WORKBOOK_XML_BYTES,
    )?;
    let rels_xml = read_optional_part(&mut zip, "xl/_rels/workbook.xml.rels", 8 * 1024 * 1024)?
        .unwrap_or_default();
    let shared_xml = read_optional_part(
        &mut zip,
        "xl/sharedStrings.xml",
        MAX_SHARED_STRINGS_XML_BYTES,
    )?
    .unwrap_or_default();
    let relationships = parse_relationships(&rels_xml);
    let shared = parse_shared_strings(&shared_xml)?;
    let workbook = parse_xml(&workbook_xml, "xl/workbook.xml")?;
    let mut builder = TextBuilder::default();
    let mut warnings = Vec::new();
    let mut seen_sheet = 0usize;

    for sheet in workbook
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "sheet")
    {
        let name = sheet
            .attribute("name")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| SkipReason::Malformed {
                detail: "workbook.xml 的工作表缺少名称".to_string(),
            })?
            .to_string();
        let sheet_id = sheet
            .attribute("sheetId")
            .and_then(|value| value.parse::<u32>().ok());
        let rid = sheet
            .attributes()
            .find(|attr| attr.name() == "id")
            .map(|attr| attr.value())
            .ok_or_else(|| SkipReason::MissingPart {
                part: "workbook.xml 的工作表关系 id".to_string(),
            })?;
        let target = relationships
            .get(rid)
            .ok_or_else(|| SkipReason::MissingPart {
                part: format!("工作表关系 {rid}"),
            })?;
        let sheet_path = resolve_target("xl", target);
        let sheet_xml = read_part(&mut zip, &sheet_path, MAX_SHEET_XML_BYTES)?;
        let sheet_doc = parse_xml(&sheet_xml, &sheet_path)?;

        builder.append(&format!("# 工作表：{name}\n\n"), None);
        let mut rows = 0usize;
        let mut nonempty_rows = 0usize;
        for row in sheet_doc
            .descendants()
            .filter(|node| node.is_element() && node.tag_name().name() == "row")
        {
            rows += 1;
            let row_number = row
                .attribute("r")
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(rows as u32);
            let row_index = row_number.saturating_sub(1);
            let mut next_column = 1u32;
            let mut cells: Vec<(u32, u32, String)> = Vec::new();
            for cell in row
                .children()
                .filter(|node| node.is_element() && node.tag_name().name() == "c")
            {
                let (col, _) = cell
                    .attribute("r")
                    .and_then(parse_cell_ref)
                    .unwrap_or((next_column, row_number));
                next_column = col + 1;
                let text = cell_display_text(cell, &shared).unwrap_or_default();
                let text = text.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if builder.cell_count >= MAX_SHEET_CELLS {
                    return Err(SkipReason::ResourceLimit {
                        limit: format!("XLSX 单元格数超过 {MAX_SHEET_CELLS}"),
                    });
                }
                builder.cell_count += 1;
                cells.push((row_index, col.saturating_sub(1), text));
            }
            if cells.is_empty() {
                continue;
            }
            nonempty_rows += 1;
            let min_col = cells.iter().map(|(_, col, _)| *col).min().unwrap_or(0);
            let max_col = cells.iter().map(|(_, col, _)| *col).max().unwrap_or(0);
            let range = format!(
                "{}{}:{}{}",
                column_name(min_col),
                row_number,
                column_name(max_col),
                row_number
            );
            let line = format!(
                "{} | {}\n",
                range,
                cells
                    .iter()
                    .map(|(_, col, text)| format!("{}{}: {}", column_name(*col), row_number, text))
                    .collect::<Vec<_>>()
                    .join(" | ")
            );
            let locator = DocumentLocator::Excel {
                sheet_id,
                sheet_name: name.clone(),
                range,
                cells: cells
                    .iter()
                    .map(|(r, c, _)| (*r, *c))
                    .collect::<Vec<_>>(),
            };
            builder.append(&line, Some(locator));
        }
        builder.append("\n", None);
        if nonempty_rows == 0 {
            warnings.push(format!("工作表“{name}”没有可用于检索的单元格文本"));
        }
        seen_sheet += 1;
    }
    if seen_sheet == 0 {
        return Err(SkipReason::Malformed {
            detail: "workbook.xml 没有工作表".to_string(),
        });
    }
    Ok(ExcelOutcome {
        text: builder.text,
        locator_spans: builder.spans,
        warnings,
    })
}

fn parse_xml<'a>(xml: &'a str, name: &str) -> Result<Document<'a>, SkipReason> {
    Document::parse(xml).map_err(|error| SkipReason::Malformed {
        detail: format!("{name} 解析失败: {error}"),
    })
}

fn parse_relationships(xml: &str) -> HashMap<String, String> {
    let Ok(doc) = Document::parse(xml) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for relationship in doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "Relationship")
    {
        if relationship.attribute("TargetMode") == Some("External") {
            continue;
        }
        let Some(id) = relationship.attribute("Id") else {
            continue;
        };
        let Some(target) = relationship.attribute("Target") else {
            continue;
        };
        map.insert(id.to_string(), target.to_string());
    }
    map
}

fn parse_shared_strings(xml: &str) -> Result<Vec<String>, SkipReason> {
    if xml.trim().is_empty() {
        return Ok(Vec::new());
    }
    let doc = parse_xml(xml, "xl/sharedStrings.xml")?;
    Ok(doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "si")
        .map(|si| {
            let mut text = String::new();
            collect_string_text(si, &mut text);
            text
        })
        .collect())
}

fn collect_string_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "rPh" | "phoneticPr" => {}
            "t" => {
                if let Some(text) = child.text() {
                    out.push_str(text);
                }
            }
            _ => collect_string_text(child, out),
        }
    }
}

fn cell_display_text(cell: Node<'_, '_>, shared: &[String]) -> Option<String> {
    let cell_type = cell.attribute("t").unwrap_or("");
    let mut value = String::new();
    if let Some(v) = cell
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "v")
        .and_then(|v| v.text())
    {
        value = v.trim().to_string();
    }
    if cell_type == "s" {
        value = value
            .parse::<usize>()
            .ok()
            .and_then(|index| shared.get(index))
            .cloned()
            .unwrap_or_default();
    } else if cell_type == "inlineStr" {
        value.clear();
        if let Some(is) = cell
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "is")
        {
            collect_string_text(is, &mut value);
        }
    } else if cell_type == "b" {
        value = match value.as_str() {
            "1" => "TRUE".to_string(),
            "0" => "FALSE".to_string(),
            _ => value,
        };
    }
    let formula = cell
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "f")
        .and_then(|f| f.text())
        .map(str::trim)
        .filter(|formula| !formula.is_empty());
    let combined = match (value.trim().is_empty(), formula) {
        (false, Some(formula)) => format!("{} [公式: ={}]", value.trim(), formula),
        (false, None) => value.trim().to_string(),
        (true, Some(formula)) => format!("[公式: ={}, 无缓存结果]", formula),
        (true, None) => return None,
    };
    Some(combined.chars().take(MAX_CELL_TEXT_CHARS).collect())
}

fn parse_cell_ref(value: &str) -> Option<(u32, u32)> {
    let letters_end = value
        .char_indices()
        .find(|(_, ch)| ch.is_ascii_digit())
        .map(|(index, _)| index)?;
    let (letters, row) = value.split_at(letters_end);
    let row = row.parse::<u32>().ok().filter(|row| *row > 0)?;
    let mut column = 0u32;
    for ch in letters.chars() {
        if !ch.is_ascii_alphabetic() {
            return None;
        }
        column = column.checked_mul(26)?.checked_add(ch.to_ascii_uppercase() as u32 - 64)?;
    }
    (column > 0).then_some((column, row))
}

fn column_name(mut column: u32) -> String {
    let mut name = Vec::new();
    loop {
        let digit = (column % 26) as u8;
        name.push((b'A' + digit) as char);
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    name.into_iter().rev().collect()
}

fn resolve_target(base: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !target.starts_with('/') {
        parts.extend(base.split('/').filter(|part| !part.is_empty()));
    }
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn read_part(
    zip: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
) -> Result<String, SkipReason> {
    read_optional_part(zip, name, limit)?.ok_or_else(|| SkipReason::MissingPart {
        part: name.to_string(),
    })
}

fn read_optional_part(
    zip: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
) -> Result<Option<String>, SkipReason> {
    let mut entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(zip_error(error)),
    };
    if entry.size() > limit {
        return Err(SkipReason::ResourceLimit {
            limit: format!("{name} 解压后超过 {} MB", limit / 1024 / 1024),
        });
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes).map_err(|error| SkipReason::Malformed {
        detail: format!("{name} 读取失败: {error}"),
    })?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| SkipReason::Malformed {
            detail: format!("{name} 不是 UTF-8 XML"),
        })
}

fn zip_error(error: zip::result::ZipError) -> SkipReason {
    SkipReason::Malformed {
        detail: format!("XLSX 容器不可读: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_xlsx(sheet_xml: &str) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, content) in [
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="明细数据" sheetId="2" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/sharedStrings.xml", "<sst><si><t>名称</t></si><si><t>定位目标</t></si></sst>"),
            ("xl/worksheets/sheet1.xml", sheet_xml),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn extracts_rows_with_sheet_and_range_locators() {
        let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
            <row r="1200"><c r="H1200" t="s"><v>1</v></c><c r="I1200"><f>1+1</f><v>999</v></c></row>
        </sheetData></worksheet>"#;
        let bytes = build_xlsx(sheet);
        let out = extract_xlsx(&bytes).expect("XLSX 应能提取");
        assert!(out.text.contains("H1200: 定位目标"));
        assert!(out.text.contains("=1+1"));
        assert_eq!(out.locator_spans.len(), 2);
        match &out.locator_spans[1].locator {
            DocumentLocator::Excel { sheet_id, sheet_name, range, cells } => {
                assert_eq!(*sheet_id, Some(2));
                assert_eq!(sheet_name, "明细数据");
                assert_eq!(range, "H1200:I1200");
                assert_eq!(cells, &vec![(1199, 7), (1199, 8)]);
            }
            other => panic!("应当是 Excel locator: {other:?}"),
        }
    }
}
