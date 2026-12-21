//! 文档内附件引用的纯解析层。
//!
//! 这里不访问文件系统、不计算统计，只把 Markdown/HTML/文本解析成“候选引用”：
//! 原始写法、解析到 `mdgo_assets/...` 相对路径、引用类型、行号。
//! 是否失效、引用计数、去重和统计由扫描器负责。

use std::collections::HashMap;
use percent_encoding::percent_decode_str;
use regex::Regex;

const ASSETS_PREFIX: &str = "mdgo_assets/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReference {
    pub raw: String,
    /// 相对知识库根目录、以 `mdgo_assets/` 开头的规范化路径。
    pub target: String,
    pub ref_type: String,
    pub line: u32,
    /// 是否由“文档位置漂移兜底”产生（原始写法相对当前文档目录解析不到 mdgo_assets/）。
    /// 为 true 时表示：目标文件实际存在，但原始写法是按“旧位置”写的相对路径。
    pub path_moved: bool,
}

pub trait ReferenceParser: Send + Sync {
    fn parse(&self, content: &str, doc_rel_path: &str) -> Vec<ParsedReference>;
}

/// .opml / .mm 大纲笔记 / 思维导图：从 `_local_images` / `_mubu_images` / `_images` /
/// `images` 属性中提取图片路径（相对路径或 base64 data URI；data URI 会被丢弃）。
pub struct OutlineReferenceParser {
    image_attr: Regex,
}

impl Default for OutlineReferenceParser {
    fn default() -> Self {
        Self::new()
    }
}

impl OutlineReferenceParser {
    pub fn new() -> Self {
        Self {
            // 抓取 outline/node 节点上的 _local_images / _mubu_images / _images / images 属性。
            // 属性值是 XML 转义后的内容，可能被 encodeURIComponent 过。
            image_attr: Regex::new(
                r#"(?is)\b(_local_images|_mubu_images|_images|images)\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
            )
            .expect("outline image attr regex"),
        }
    }
}

impl ReferenceParser for OutlineReferenceParser {
    fn parse(&self, content: &str, doc_rel_path: &str) -> Vec<ParsedReference> {
        let index = LineIndex::new(content);
        let mut out = Vec::new();
        for cap in self.image_attr.captures_iter(content) {
            let Some(full) = cap.get(0) else { continue };
            let attr_name = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw = cap.get(2).or_else(|| cap.get(3)).map(|m| m.as_str()).unwrap_or("");
            // 把 XML 实体反转回字面量：&quot; &#39; &amp; &lt; &gt;
            let decoded_xml: String = raw
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            // 前端在写入时会 encodeURIComponent 一次，先尝试 percent-decode。
            let decoded_pct = percent_decode_str(&decoded_xml)
                .decode_utf8()
                .map(|s| s.into_owned())
                .unwrap_or(decoded_xml.clone());
            // mubu 内部 URI（document_image/...）不是磁盘路径，跳过。
            if decoded_pct.starts_with("document_image/") {
                continue;
            }
            // 真实格式：encodeURIComponent(JSON 数组) = [{uri:"../../../../mdgo_assets/...",...}, ...]
            let uris = extract_uris_from_json(&decoded_pct);
            if !uris.is_empty() {
                for uri in &uris {
                    push_outline_ref(&mut out, doc_rel_path, uri, index.line_at(full.start()), attr_name);
                }
                continue;
            }
            // 兜底：纯路径，逗号/分号分隔。
            for piece in decoded_pct.split([',', ';']).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if piece.starts_with("data:") || piece.starts_with("document_image/") {
                    continue;
                }
                push_outline_ref(&mut out, doc_rel_path, piece, index.line_at(full.start()), attr_name);
            }
        }
        out
    }
}

fn push_outline_ref(
    out: &mut Vec<ParsedReference>,
    doc_rel_path: &str,
    uri: &str,
    line: u32,
    _attr_name: &str,
) {
    if uri.starts_with("data:") || uri.starts_with("document_image/") {
        return;
    }
    if let Some((target, moved)) = resolve_asset_target_ex(uri, doc_rel_path) {
        out.push(ParsedReference {
            raw: uri.to_string(),
            target,
            ref_type: "大纲图片".to_string(),
            line,
            path_moved: moved,
        });
    }
}

/// 从 JSON 数组（含 `[{uri: "..."}]`）中提取所有 `uri` 字段。
fn extract_uris_from_json(s: &str) -> Vec<String> {
    let s = s.trim();
    if !s.starts_with('[') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        // 匹配 "uri"（开引号 + uri + 闭引号）
        if bytes[i] == b'"' && &bytes[i + 1..i + 4] == b"uri" && bytes[i + 4] == b'"' {
            let mut j = i + 5;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r') { j += 1; }
            if j >= bytes.len() || bytes[j] != b':' { i += 1; continue; }
            j += 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r') { j += 1; }
            if j >= bytes.len() || bytes[j] != b'"' { i += 1; continue; }
            j += 1;
            let mut val = String::new();
            while j < bytes.len() {
                let ch = bytes[j] as char;
                if ch == '"' { break; }
                if ch == '\\' && j + 1 < bytes.len() {
                    let esc = bytes[j + 1] as char;
                    let mapped = match esc {
                        '"' => '"',
                        '\\' => '\\',
                        '/' => '/',
                        'n' => '\n',
                        't' => '\t',
                        _ => esc,
                    };
                    val.push(mapped);
                    j += 2;
                } else {
                    val.push(ch);
                    j += 1;
                }
            }
            if !val.is_empty() { out.push(val); }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

pub struct MarkdownHtmlReferenceParser {
    md_inline: Regex,
    md_ref_def: Regex,
    md_ref_use: Regex,
    html_ref: Regex,
}

impl Default for MarkdownHtmlReferenceParser {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkdownHtmlReferenceParser {
    pub fn new() -> Self {
        Self {
            md_inline: Regex::new(
                r#"(?m)(!?)\[[^\]\r\n]*\]\(\s*(<[^>\r\n]+>|[^\s)\r\n]+)(?:\s+(?:"[^"\r\n]*"|'[^'\r\n]*'))?\s*\)"#,
            )
            .expect("md inline reference regex"),
            md_ref_def: Regex::new(r#"(?m)^ {0,3}\[([^\]\r\n]+)\]:\s*<?([^\s>]+)>?"#)
                .expect("md reference definition regex"),
            md_ref_use: Regex::new(r#"(?m)(!?)\[[^\]\r\n]*\]\[([^\]\r\n]+)\]"#)
                .expect("md reference use regex"),
            html_ref: Regex::new(
                r#"(?is)<(img|source|video|audio|embed|object|a|link)\b[^>]*?\b(src|href|data|poster)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
            )
            .expect("html reference regex"),
        }
    }

    fn parse_markdown_like(
        &self,
        content: &str,
        doc_rel_path: &str,
        code_ranges: &[(usize, usize)],
        out: &mut Vec<ParsedReference>,
    ) {
        let index = LineIndex::new(content);

        // 先收集引用式链接定义，但不把定义行本身当作一次引用。
        // label -> (原始目标, 定义所在行)。引用式链接的修复应改定义行，而不是使用处。
        let mut definitions: HashMap<String, (String, u32)> = HashMap::new();
        for cap in self.md_ref_def.captures_iter(content) {
            let Some(full) = cap.get(0) else { continue };
            if pos_in_ranges(full.start(), code_ranges) {
                continue;
            }
            let Some(label) = cap.get(1) else { continue };
            let Some(target) = cap.get(2) else { continue };
            definitions
                .entry(label.as_str().trim().to_ascii_lowercase())
                .or_insert_with(|| (target.as_str().to_string(), index.line_at(full.start())));
        }

        for cap in self.md_inline.captures_iter(content) {
            let Some(full) = cap.get(0) else { continue };
            if pos_in_ranges(full.start(), code_ranges) {
                continue;
            }
            let Some(url) = cap.get(2) else { continue };
            let is_image = cap.get(1).map(|m| m.as_str() == "!").unwrap_or(false);
            if let Some((target, moved)) = resolve_asset_target_ex(url.as_str(), doc_rel_path) {
                out.push(ParsedReference {
                    raw: url.as_str().to_string(),
                    target,
                    ref_type: if is_image { "Markdown 图片" } else { "Markdown 链接" }.to_string(),
                    line: index.line_at(full.start()),
                    path_moved: moved,
                });
            }
        }

        for cap in self.md_ref_use.captures_iter(content) {
            let Some(full) = cap.get(0) else { continue };
            if pos_in_ranges(full.start(), code_ranges) {
                continue;
            }
            let Some(label) = cap.get(2) else { continue };
            let Some((raw, definition_line)) = definitions.get(&label.as_str().trim().to_ascii_lowercase()) else {
                continue;
            };
            let is_image = cap.get(1).map(|m| m.as_str() == "!").unwrap_or(false);
            if let Some((target, moved)) = resolve_asset_target_ex(raw, doc_rel_path) {
                out.push(ParsedReference {
                    raw: raw.clone(),
                    target,
                    ref_type: if is_image { "Markdown 图片" } else { "Markdown 链接" }.to_string(),
                    line: *definition_line,
                    path_moved: moved,
                });
            }
        }
    }

    fn parse_html(
        &self,
        content: &str,
        doc_rel_path: &str,
        code_ranges: &[(usize, usize)],
        out: &mut Vec<ParsedReference>,
    ) {
        let index = LineIndex::new(content);
        for cap in self.html_ref.captures_iter(content) {
            let Some(full) = cap.get(0) else { continue };
            if pos_in_ranges(full.start(), code_ranges) {
                continue;
            }
            let tag = cap.get(1).map(|m| m.as_str().to_ascii_lowercase()).unwrap_or_default();
            let raw = cap
                .get(3)
                .or_else(|| cap.get(4))
                .or_else(|| cap.get(5))
                .map(|m| m.as_str())
                .unwrap_or("");
            if let Some((target, moved)) = resolve_asset_target_ex(raw, doc_rel_path) {
                let ref_type = match tag.as_str() {
                    "img" => "HTML <img>",
                    "a" => "HTML <a>",
                    "link" => "HTML <link>",
                    _ => "HTML 资源引用",
                };
                out.push(ParsedReference {
                    raw: raw.to_string(),
                    target,
                    ref_type: ref_type.to_string(),
                    line: index.line_at(full.start()),
                    path_moved: moved,
                });
            }
        }
    }
}

/* ------------------- Markdown 代码区域（避免把示例当真实引用） ------------------- */

/// 只有 Markdown 系文档才有「围栏代码块 / 行内代码」语法。
pub(crate) fn has_markdown_code_semantics(doc_rel: &str) -> bool {
    let l = doc_rel.to_ascii_lowercase();
    l.ends_with(".md") || l.ends_with(".markdown") || l.ends_with(".mdown") || l.ends_with(".mdx")
}

pub(crate) fn pos_in_ranges(pos: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(start, end)| pos >= start && pos < end)
}

fn byte_run(bytes: &[u8], start: usize, ch: u8) -> usize {
    let mut n = 0;
    while start + n < bytes.len() && bytes[start + n] == ch {
        n += 1;
    }
    n
}

/// 行首最多 3 个空格后是 >=3 个 ` 或 ~ → (围栏字符, 长度, 围栏后起始字节)
fn fence_prefix(line: &str) -> Option<(u8, usize, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] == b' ' && i < 3 {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let ch = bytes[i];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = byte_run(bytes, i, ch);
    if len < 3 {
        return None;
    }
    Some((ch, len, i + len))
}

fn fence_open_at(line: &str) -> Option<(u8, usize)> {
    let (ch, len, after) = fence_prefix(line)?;
    // CommonMark：反引号围栏的 info string 不能含有反引号
    if ch == b'`' && line[after..].contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_fence_close(line: &str, ch: u8, min_len: usize) -> bool {
    let Some((c, len, after)) = fence_prefix(line) else { return false; };
    if c != ch || len < min_len {
        return false;
    }
    line[after..].chars().all(|c| c == ' ' || c == '\t')
}

/// 计算 Markdown 的代码区域字节范围：围栏代码块 + 行内代码 span。
/// 这些区域里的 `![alt](...)` 只是示例文本，不应计入真实引用（也避免误报失效引用/路径变更）。
pub(crate) fn markdown_code_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let bytes = content.as_bytes();
    // 1) 围栏代码块（未闭合的围栏按 CommonMark 延伸到文末）
    let mut pos = 0usize;
    let mut fence_open: Option<(u8, usize, usize)> = None;
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = content[pos..].find('\n').map(|p| pos + p).unwrap_or(bytes.len());
        let raw_line = &content[line_start..line_end];
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((ch, len, start)) = fence_open {
            if is_fence_close(line, ch, len) {
                ranges.push((start, line_end));
                fence_open = None;
            }
        } else if let Some((ch, len)) = fence_open_at(line) {
            fence_open = Some((ch, len, line_start));
        }
        pos = if line_end < bytes.len() { line_end + 1 } else { bytes.len() };
    }
    if let Some((_, _, start)) = fence_open {
        ranges.push((start, content.len()));
    }
    // 2) 行内代码 span：n 个反引号与后续恰好 n 个反引号配对（只在围栏之外）
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(&(_, end)) = ranges.iter().find(|&&(s, e)| i >= s && i < e) {
            i = end;
            continue;
        }
        if bytes[i] == b'`' {
            let run = byte_run(bytes, i, b'`');
            let mut j = i + run;
            let mut closed: Option<usize> = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let n = byte_run(bytes, j, b'`');
                    if n == run {
                        closed = Some(j);
                        break;
                    }
                    j += n;
                } else {
                    j += 1;
                }
            }
            if let Some(close) = closed {
                ranges.push((i, close + run));
                i = close + run;
                continue;
            }
            i += run;
            continue;
        }
        i += 1;
    }
    ranges.sort_by_key(|r| r.0);
    ranges
}

impl ReferenceParser for MarkdownHtmlReferenceParser {
    fn parse(&self, content: &str, doc_rel_path: &str) -> Vec<ParsedReference> {
        let mut out = Vec::new();
        let lower = doc_rel_path.to_ascii_lowercase();
        let no_code: &[(usize, usize)] = &[];
        if lower.ends_with(".html") || lower.ends_with(".htm") {
            self.parse_html(content, doc_rel_path, no_code, &mut out);
        } else {
            let code_ranges: Vec<(usize, usize)> = if has_markdown_code_semantics(&lower) {
                markdown_code_ranges(content)
            } else {
                Vec::new()
            };
            self.parse_markdown_like(content, doc_rel_path, &code_ranges, &mut out);
            // Markdown 正文中允许直接写 HTML（常见于 <img> / <video>）；同样纳入引用分析，
            // 避免只解析 Markdown 语法造成漏判。
            if lower.ends_with(".md") || lower.ends_with(".markdown") {
                self.parse_html(content, doc_rel_path, &code_ranges, &mut out);
            }
        }
        out
    }
}

/// 把文档中的原始 URL 解析为知识库根的 `mdgo_assets/...` 路径。
/// 指向外部、其它目录或不能安全归约的路径返回 `None`。
pub fn resolve_asset_target(raw_url: &str, doc_rel_path: &str) -> Option<String> {
    resolve_asset_target_ex(raw_url, doc_rel_path).map(|(t, _)| t)
}

/// 返回 (规范化目标, 是否“路径漂移兜底”命中)。
/// 第一返回值与 [`resolve_asset_target`] 一致；第二返回值用于告诉扫描器“
/// 这个引用是按字面量尾巴兜底出来的”。
pub fn resolve_asset_target_ex(raw_url: &str, doc_rel_path: &str) -> Option<(String, bool)> {
    let raw = strip_url_decoration(raw_url)?;
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    // 只处理本地资源；http(s)/data/mailto 等在第一个 `/` 之前包含 `:`。
    if let Some(colon) = raw.find(':') {
        let before = &raw[..colon];
        if before.len() > 1 && !before.contains('/') && !before.contains('\\') {
            return None;
        }
    }

    let without_fragment = raw
        .split(['#', '?'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if without_fragment.is_empty() {
        return None;
    }
    let decoded = decode_url(&without_fragment)?;
    let normalized_raw = decoded.replace('\\', "/");

    // 与渲染端 buildLocalImgSrc 的解析保持一致：
    //   - 以 `/` 开头 → 相对知识库根目录；
    //   - 其余（包括 `mdgo_assets/...`、`./mdgo_assets/...`、`../mdgo_assets/...`）
    //     一律相对当前文档所在目录解析。
    // 旧逻辑把 `mdgo_assets/...` 与 `./mdgo_assets/...` 当成知识库根路径，结果子目录
    // 文档里这类实际渲染不出来的写法会被误判为有效引用（扫描结果与预览不一致）。
    let joined = if normalized_raw.starts_with('/') {
        normalized_raw.trim_start_matches('/').to_string()
    } else {
        join_relative(doc_rel_path, normalized_raw.as_str())
    };

    let resolved = normalize_relative(&joined);
    match &resolved {
        Some(r) if r.starts_with(ASSETS_PREFIX) && r.len() > ASSETS_PREFIX.len() => {
            return Some((r.clone(), false));
        }
        _ => {}
    }
    // 兜底：原始写法以 "../" 开头、字面量尾部含 mdgo_assets/... 时，
    // 说明这是“文档移动后相对路径漂移”的候选引用——按字面量归到 mdgo_assets/ 下。
    // 扫描器会进一步判断该文件实际是否存在；存在 = 路径变更，不存在 = 失效引用。
    let tail = decoded.trim_start_matches('/');
    if let Some(idx) = tail.find(ASSETS_PREFIX) {
        let candidate = &tail[idx..];
        if !candidate.split('/').any(|p| p == "..") && candidate.len() > ASSETS_PREFIX.len() {
            return Some((candidate.to_string(), true));
        }
    }
    None
}

fn strip_url_decoration(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with('<') {
        if let Some(end) = s.rfind('>') {
            s = &s[1..end];
        }
    }
    Some(s.trim_matches(|c| c == '"' || c == '\'' || c == ' '))
}

fn decode_url(raw: &str) -> Option<String> {
    percent_decode_str(raw).decode_utf8().ok().map(|s| s.into_owned())
}

fn join_relative(doc_rel_path: &str, raw: &str) -> String {
    let trimmed = doc_rel_path.replace('\\', "/");
    let parent = trimmed.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    if parent.is_empty() {
        raw.to_string()
    } else if raw.is_empty() {
        parent.to_string()
    } else {
        format!("{parent}/{raw}")
    }
}

/// POSIX 风格归约：`.` 忽略、`..` 出栈；越过根目录则返回 None。
fn normalize_relative(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

struct LineIndex<'a> {
    bytes: &'a [u8],
    newlines: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let newlines = bytes
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (*b == b'\n').then_some(i))
            .collect();
        Self { bytes, newlines }
    }

    fn line_at(&self, byte_offset: usize) -> u32 {
        let clamped = byte_offset.min(self.bytes.len());
        (self.newlines.partition_point(|&p| p < clamped) + 1) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_images_links_and_root_paths_are_parsed() {
        let parser = MarkdownHtmlReferenceParser::new();
        let content = "# Title\n\n![架构](../mdgo_assets/diagrams/架构.png)\n\
[报告](mdgo_assets/report.pdf)\n\
[外部](https://example.com/mdgo_assets/x.png)\n\
![编码](../mdgo_assets/%E5%9B%BE%20%E7%89%87.png?raw=1#top)\n";
        let refs = parser.parse(content, "01-产品/总览.md");
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].target, "mdgo_assets/diagrams/架构.png");
        assert_eq!(refs[0].ref_type, "Markdown 图片");
        assert_eq!(refs[0].line, 3);
        assert_eq!(refs[1].target, "mdgo_assets/report.pdf");
        assert_eq!(refs[1].ref_type, "Markdown 链接");
        // 子目录文档里直接写 `mdgo_assets/...` 并不是知识库根路径（渲染端按文档目录解析），
        // 这里应被标记为“路径漂移”候选，而不是普通有效引用。
        assert!(refs[1].path_moved);
        assert_eq!(refs[2].target, "mdgo_assets/图 片.png");
        assert_eq!(refs[2].line, 6);
    }

    #[test]
    fn reference_style_links_are_counted_by_usage_not_definition() {
        let parser = MarkdownHtmlReferenceParser::new();
        let content = "[logo]: ../mdgo_assets/logo.svg\n\n![Logo][logo]\n\n[again][LOGO]\n";
        let refs = parser.parse(content, "docs/brand.md");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].target, "mdgo_assets/logo.svg");
        // 引用式链接的定位行指向定义，保存时修改的也是这一行。
        assert_eq!(refs[0].line, 1);
        assert_eq!(refs[1].line, 1);
    }

    #[test]
    fn html_attributes_are_extracted_with_tag_types() {
        let parser = MarkdownHtmlReferenceParser::new();
        let content = "<p>intro</p>\n<img src=\"../mdgo_assets/a.png\">\n<a href='../mdgo_assets/guide.pdf'>guide</a>\n<script src=\"../mdgo_assets/app.js\"></script>\n";
        let refs = parser.parse(content, "site/page.html");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].ref_type, "HTML <img>");
        assert_eq!(refs[1].ref_type, "HTML <a>");
        assert_eq!(refs[1].line, 3);
    }

    #[test]
    fn raw_html_images_inside_markdown_are_also_counted() {
        let parser = MarkdownHtmlReferenceParser::new();
        let content = "# Notes\n<img src=\"mdgo_assets/diagram.png\" alt=\"diagram\">\n";
        let refs = parser.parse(content, "docs/notes.md");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].target, "mdgo_assets/diagram.png");
        assert_eq!(refs[0].ref_type, "HTML <img>");
    }

    #[test]
    fn traversal_outside_assets_is_rejected() {
        assert_eq!(resolve_asset_target("../../secrets.png", "docs/a.md"), None);
        assert_eq!(resolve_asset_target("../mdgo_assets/../hidden.png", "docs/a.md"), None);
        assert_eq!(resolve_asset_target("mdgo_assets/图.png", "docs/a.md").as_deref(), Some("mdgo_assets/图.png"));
    }

    #[test]
    fn line_index_handles_multiline_offsets() {
        let text = "a\nbb\nccc\n";
        let idx = LineIndex::new(text);
        let off = text.find("ccc").unwrap();
        assert_eq!(idx.line_at(off), 3);
        assert_eq!(idx.line_at(0), 1);
    }

    #[test]
    fn outline_local_images_are_extracted_with_multi_separator() {
        let parser = OutlineReferenceParser::new();
        let content = r#"<outline text="根"><outline text="节点A" _local_images="mdgo_assets%2Fimages%2Fa.png,mdgo_assets%2Fimages%2Fb.svg"><outline text="子节点"/></outline></outline>"#;
        let refs = parser.parse(content, "docs/outline.opml");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].target, "mdgo_assets/images/a.png");
        assert_eq!(refs[0].ref_type, "大纲图片");
        assert_eq!(refs[1].target, "mdgo_assets/images/b.svg");
    }

    #[test]
    fn outline_data_uri_is_skipped_and_relative_path_resolved() {
        let parser = OutlineReferenceParser::new();
        let content = r#"<outline _local_images="data:image/png;base64,AAAA;../mdgo_assets/logo.svg"/>"#;
        let refs = parser.parse(content, "docs/sub/op.opml");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].target, "mdgo_assets/logo.svg");
    }

    #[test]
    fn deep_relative_path_to_mdgo_assets_is_captured_for_moved_doc() {
        let target = resolve_asset_target("../../../mdgo_assets/images/photo.png", "md/a/b/c/guide.md");
        assert_eq!(target.as_deref(), Some("mdgo_assets/images/photo.png"));
    }

    #[test]
    fn opml_local_images_json_array_is_parsed_as_references() {
        // 用户提供的真实样本（encodeURIComponent 后的 _local_images）：
        let encoded = "%5B%7B%22id%22%3A%20%22JX9tcEvqox%22%2C%20%22oh%22%3A%20802%2C%20%22ow%22%3A%20780%2C%20%22uri%22%3A%20%22../../../../mdgo_assets/media/eedec226-2e8b-4712-a135-e0a9e877ea46-9645325.jpg%22%7D%5D";
        let content = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<opml version="2.0"><head><title>kubectl</title></head><body>
<outline text="API"><outline text="以代理模式运行 kubectl"><outline text="kubectl proxy --port=8080">
<outline _local_images="{encoded}" _mubu_images="%5B%7B%22uri%22%3A%22document_image%2Feedec226-2e8b-4712-a135-e0a9e877ea46-9645325.jpg%22%7D%5D" text=""/>
</outline></outline></outline></body></opml>"#
        );
        let parser = OutlineReferenceParser::new();
        let refs = parser.parse(&content, "notes/ops/kubectl.opml");
        assert_eq!(refs.len(), 1, "refs={:?}", refs);
        assert_eq!(refs[0].ref_type, "大纲图片");
        assert_eq!(refs[0].target, "mdgo_assets/media/eedec226-2e8b-4712-a135-e0a9e877ea46-9645325.jpg");
        assert!(refs[0].path_moved, "4 层 ../ 从 notes/ops/ 指向 mdgo_assets/ 应判为路径漂移");
    }

    #[test]
    fn mdgo_assets_prefix_follows_document_directory_like_renderer() {
        let parser = MarkdownHtmlReferenceParser::new();
        // 子目录文档中 `mdgo_assets/...`、`./mdgo_assets/...` 与渲染端 buildLocalImgSrc 一致：
        // 按当前文档目录解析 → 指向 <docdir>/mdgo_assets/... → 归为路径漂移候选。
        let refs = parser.parse(
            "![x](mdgo_assets/a.png)\n![y](./mdgo_assets/a.png)\n",
            "日记/2026-12-21.md",
        );
        assert_eq!(refs.len(), 2);
        assert!(refs.iter().all(|r| r.target == "mdgo_assets/a.png"));
        assert!(refs.iter().all(|r| r.path_moved));
        // 根目录文档写 `mdgo_assets/...` 则是正确路径
        let root_refs = parser.parse("![x](mdgo_assets/a.png)\n", "note.md");
        assert_eq!(root_refs.len(), 1);
        assert_eq!(root_refs[0].target, "mdgo_assets/a.png");
        assert!(!root_refs[0].path_moved);
    }

    #[test]
    fn fenced_and_inline_code_blocks_are_not_counted_as_references() {
        let parser = MarkdownHtmlReferenceParser::new();
        let content = "![real](../mdgo_assets/a.png)\n\n```md\n![demo](../mdgo_assets/b.png)\n<img src=\"../mdgo_assets/c.png\">\n```\n\nInline `![x](../mdgo_assets/d.png)` text\n\n~~~\n![t](../mdgo_assets/e.png)\n~~~\n";
        let refs = parser.parse(content, "docs/guide.md");
        assert_eq!(refs.len(), 1, "{:?}", refs);
        assert_eq!(refs[0].target, "mdgo_assets/a.png");
        // 未闭合围栏按 CommonMark 延伸到文末 → 后面的也不能再算引用
        let unclosed = parser.parse(
            "![ok](../mdgo_assets/a.png)\n\n```\n![no](../mdgo_assets/b.png)\n",
            "docs/g.md",
        );
        assert_eq!(unclosed.len(), 1, "{:?}", unclosed);
        assert_eq!(unclosed[0].target, "mdgo_assets/a.png");
        // 多反引号行内代码同样跳过
        let multi = parser.parse("``![x](../mdgo_assets/a.png)``\n", "docs/g.md");
        assert!(multi.is_empty(), "{:?}", multi);
    }
}
