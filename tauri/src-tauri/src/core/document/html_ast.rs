//! HTML → 语义 AST（Semantic AST）解析器 + 结构化文本提取（v2）。
//!
//! 用 `scraper` 解析 HTML 为 [`DocumentNode`] 树（标题层级 + 块级节点），
//! 与 `ComrakMarkdownParser` 的输出结构约定一致，可直接喂给
//! [`crate::core::document::chunk_engine::SemanticChunkEngine`] 做语义分块。
//!
//! # 文本提取契约（v2 评审修订版）
//!
//! 1. **忠实 DOM 语义**：行内元素边界默认**不补空格**（`hello<strong>world</strong>` →
//!    `helloworld`），只保留文本节点中的显式空白；块级/结构边界产生分隔符。
//! 2. **结构保留**：`<ul>/<ol>` 序列化为带缩进的列表（嵌套层级保留）；`<table>` 序列化为
//!    GFM（表头识别 `<thead>/<th>/scope`，**无表头不虚构分隔行**）；`<br>` → 换行；
//!    `<img alt>` → 保留 alt 文本；`<pre>` 保留换行与缩进。
//! 3. **字符规范化**：不可见字符白名单处理（见 [`super::text_sanitizer`]）；普通文本空白折叠，
//!    `<pre>` 走 Preserve 模式。
//! 4. **排除噪音**：script/style/nav/footer/aside 等，以及 template/canvas/video/audio 等
//!    无正文语义元素；空节点不产节点（避免空块/多余空行）。

use scraper::{ElementRef, Html, Node, Selector};

use super::node::{DocumentNode, NodeMetadata, NodeType};
use super::text_sanitizer::{collapse_whitespace, sanitize_invisible_chars};

/// HTML 提取器版本（参与 `chunk_params_version`；提取/清洗逻辑变化必须递增）。
pub const HTML_EXTRACTOR_VERSION: u32 = 1;

/// HTML 文档级元信息（来自 `<head>`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlMeta {
    /// `<title>` 文本（已清洗；缺失/空白为 None）
    pub title: Option<String>,
}

/// HTML 文档解析器（scraper 实现）。
pub struct HtmlDocumentParser;

/// 空白处理模式（v2 §2.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WhitespaceMode {
    /// 普通文本：连续空白折叠为单空格（含源码换行/缩进）
    Collapse,
    /// 预格式化（pre/code）：保留换行与缩进
    Preserve,
}

impl HtmlDocumentParser {
    /// 解析 HTML 为文档树（Root 始终存在）。
    ///
    /// 生产路径用 [`Self::parse_with_meta`]（需要 `<title>`）；
    /// 本方法保留给测试与仅需树的调用方。
    #[allow(dead_code)]
    pub fn parse(&self, html: &str) -> Result<DocumentNode, String> {
        let (doc, _) = self.parse_with_meta(html)?;
        Ok(doc)
    }

    /// 解析 HTML 为文档树 + 文档级元信息（`<title>`）。
    ///
    /// 结构约定（与 Markdown 解析器一致）：
    /// - Root children 为顶层块
    /// - Heading children 为其下所有子块，直到同级/更高级标题出现
    /// - 容器元素（div/section/article 等）递归展开，标题层级栈生效；
    ///   叶子块（p/pre/table/list/quote/dl）直接挂载
    pub fn parse_with_meta(&self, html: &str) -> Result<(DocumentNode, HtmlMeta), String> {
        if html.trim().is_empty() {
            return Err("HTML 内容为空".to_string());
        }
        let doc = Html::parse_document(html);
        let meta = extract_meta(&doc);
        let mut root = DocumentNode::new(NodeType::Root, "");
        // 标题层级栈：栈顶为当前最近的父标题（新标题挂其 children）；空 = 挂 Root
        let mut heading_stack: Vec<(u8, DocumentNode)> = Vec::new();
        // 只遍历 body（parse_document 保证有 body；无则回退根元素）
        let body = Selector::parse("body")
            .ok()
            .and_then(|sel| doc.select(&sel).next())
            .unwrap_or_else(|| doc.root_element());
        if body.value().name() == "body" {
            // v3 残留修复 R1：body 下的裸文本（`<body>text<h1>..</h1></body>`）同样不得丢失
            walk_container_children(&body, &mut root, &mut heading_stack);
        } else {
            // 回退路径（无 body 的畸形文档）：保持原逐元素遍历行为
            for child in body.child_elements() {
                Self::walk_element(&child, &mut root, &mut heading_stack);
            }
        }
        // 收尾：栈内标题互为父子（后入栈的挂在先入栈者的 children 中，是 clone 副本），
        // 把子标题的完整子树合并进父标题中的对应副本，最后将栈底标题挂 Root。
        for i in (1..heading_stack.len()).rev() {
            let child_level = heading_stack[i].0;
            let child_content = heading_stack[i].1.content.clone();
            let child_children = heading_stack[i].1.children.clone();
            let parent_children = &mut heading_stack[i - 1].1.children;
            if let Some(child_h) = parent_children.iter_mut().find(|c| {
                c.node_type == NodeType::Heading
                    && c.metadata.level == Some(child_level)
                    && c.content == child_content
            }) {
                child_h.children = child_children;
            }
        }
        if let Some((_, bottom)) = heading_stack.first() {
            root.children.push(bottom.clone());
        }
        Ok((root, meta))
    }

    /// 深度优先遍历元素：标题维护层级栈；容器递归、叶子块挂载。
    fn walk_element(
        el: &ElementRef<'_>,
        root: &mut DocumentNode,
        heading_stack: &mut Vec<(u8, DocumentNode)>,
    ) {
        let name = local_name(el);
        // 标题：弹出同级及更深的旧标题后，挂到栈顶父标题（无则挂 Root）再入栈
        if let Some(level) = parse_heading_level(&name) {
            while let Some((lvl, _)) = heading_stack.last() {
                if *lvl >= level {
                    heading_stack.pop();
                } else {
                    break;
                }
            }
            let node = DocumentNode {
                node_type: NodeType::Heading,
                content: inline_text(el, WhitespaceMode::Collapse),
                children: Vec::new(),
                metadata: NodeMetadata {
                    level: Some(level),
                    ..NodeMetadata::default()
                },
            };
            if let Some((_, parent)) = heading_stack.last_mut() {
                parent.children.push(node.clone());
            }
            heading_stack.push((level, node));
            return;
        }
        // D3 噪音排除 + v2 扩展：无正文语义元素不参与索引
        if is_excluded(&name) {
            return;
        }
        match name.as_str() {
            // 预格式化：保留换行与缩进（代码语义）
            "pre" => {
                let text = preserve_text(el);
                if !text.trim().is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::CodeBlock, text));
                }
            }
            // 表格：先结构化（表头识别），再序列化为 GFM。
            // v2 残留修复 R2：`<caption>` 作为 HtmlBlock 前置于表格——节点类型选 HtmlBlock
            // 而非 Paragraph，是因为 `dominant_type` 的优先级里 html 最低：caption 不会
            // 抢占表格块的"主导类型"，从而不改变 `table_headers` 的提取条件。
            "table" => {
                if let Some(caption) = table_caption(el) {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::HtmlBlock, caption));
                }
                let text = serialize_table(&collect_table(el));
                if !text.trim().is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::Table, text));
                }
            }
            // 列表：嵌套层级保留（缩进序列化）
            "ul" | "ol" => {
                let text = serialize_list(el, 0);
                if !text.trim().is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::List, text));
                }
            }
            // 段落：空白折叠 + 行内文本（br/img alt 处理）
            "p" => {
                let text = inline_text(el, WhitespaceMode::Collapse);
                if !text.is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::Paragraph, text));
                }
            }
            // 引用：块级子内容按行拼接
            "blockquote" => {
                let text = flow_text(el);
                if !text.is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::Quote, text));
                }
            }
            // 定义列表：按流式文本（dt/dd 逐行）
            "dl" => {
                let text = flow_text(el);
                if !text.is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::HtmlBlock, text));
                }
            }
            "hr" => push_node(
                root,
                heading_stack,
                DocumentNode::new(NodeType::ThematicBreak, ""),
            ),
            // 容器元素：含块级子元素时递归（标题层级栈生效）；否则作为段落叶子挂载
            // （修复 `<div>hello <a>link</a></div>` 裸文本丢失）。
            // v2 残留修复 R1：混合容器（`<div>前缀<p>段落</p>后缀</div>`）中直接挂在
            // 容器下的裸文本/行内元素不再丢失——按文档顺序缓冲，遇块级子节点先冲刷成
            // 段落，再递归该块；末尾再冲刷剩余缓冲。无块级子元素的容器行为不变。
            "div" | "section" | "article" | "main" | "header" | "figure" | "details"
            | "summary" | "span" | "a" | "strong" | "em" | "b" | "i" | "u" | "small" | "mark"
            | "sub" | "sup" => {
                if has_block_child(el) {
                    walk_container_children(el, root, heading_stack);
                } else {
                    let text = inline_text(el, WhitespaceMode::Collapse);
                    if !text.is_empty() {
                        push_node(
                            root,
                            heading_stack,
                            DocumentNode::new(NodeType::Paragraph, text),
                        );
                    }
                }
            }
            // 其它元素（自定义标签/未知块）：有文本才作为 HtmlBlock 挂载。
            // v2 修复：空内容不再产节点（旧实现会让空 HtmlBlock 进入正文拼接，产生多余空行）。
            _ => {
                let text = inline_text(el, WhitespaceMode::Collapse);
                if !text.is_empty() {
                    push_node(root, heading_stack, DocumentNode::new(NodeType::HtmlBlock, text));
                }
            }
        }
    }
}

// ──────────────────────────── 通用提取工具 ────────────────────────────

/// 元素本地名（小写）。
fn local_name(el: &ElementRef<'_>) -> String {
    el.value().name().to_string()
}

/// 解析标题层级：`h1`~`h6` → 1~6，其余 → None。
fn parse_heading_level(tag: &str) -> Option<u8> {
    let mut chars = tag.chars();
    if chars.next() != Some('h') {
        return None;
    }
    let rest: String = chars.collect();
    match rest.as_str() {
        "1" => Some(1),
        "2" => Some(2),
        "3" => Some(3),
        "4" => Some(4),
        "5" => Some(5),
        "6" => Some(6),
        _ => None,
    }
}

/// 噪音元素：不参与索引正文。
///
/// D3：footer 版权 / aside 侧边栏 / nav 导航为常见噪音源；
/// v2 扩展：template/canvas/video/audio/picture/object/embed/map/area 等
/// 无正文语义元素（旧实现会把空 HtmlBlock 节点带进正文拼接）。
fn is_excluded(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "noscript"
            | "nav"
            | "iframe"
            | "svg"
            | "form"
            | "button"
            | "input"
            | "select"
            | "textarea"
            | "label"
            | "footer"
            | "aside"
            | "template"
            | "canvas"
            | "video"
            | "audio"
            | "picture"
            | "object"
            | "embed"
            | "map"
            | "area"
            | "link"
            | "meta"
            | "head"
            | "title"
    )
}

/// 块级元素判定（用于容器递归 / 流式文本分隔）。
fn is_block_element(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "figure"
            | "details"
            | "summary"
            | "p"
            | "table"
            | "ul"
            | "ol"
            | "pre"
            | "blockquote"
            | "dl"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

/// 是否含块级子元素（决定容器递归还是作为段落叶子）。
fn has_block_child(el: &ElementRef<'_>) -> bool {
    el.children()
        .filter_map(ElementRef::wrap)
        .any(|ce| is_block_element(&local_name(&ce)))
}

/// 把节点挂到当前标题（或 Root）下。
fn push_node(
    root: &mut DocumentNode,
    heading_stack: &mut Vec<(u8, DocumentNode)>,
    node: DocumentNode,
) {
    match heading_stack.last_mut() {
        Some((_, heading)) => heading.children.push(node),
        None => root.children.push(node),
    }
}

/// 混合容器中的行内缓冲 → 段落节点（空白折叠后为空则丢弃）。
///
/// v2 残留修复 R1：保证 `<div>前缀<p>段落</p>后缀</div>` 的裸文本按文档顺序落成段落。
fn flush_inline_paragraph(
    buf: &mut String,
    root: &mut DocumentNode,
    heading_stack: &mut Vec<(u8, DocumentNode)>,
) {
    if buf.is_empty() {
        return;
    }
    let text = collapse_whitespace(&sanitize_invisible_chars(buf));
    buf.clear();
    if !text.is_empty() {
        push_node(
            root,
            heading_stack,
            DocumentNode::new(NodeType::Paragraph, text),
        );
    }
}

/// 遍历容器的子节点：文本/行内元素进缓冲（按文档顺序），遇块级元素先冲刷缓冲再递归。
///
/// 供 `body` 与"含块级子元素的容器"（div/section/article…）共用——两处都必须在
/// 保留块级结构的同时不丢失直接挂在容器下的裸文本。
fn walk_container_children(
    el: &ElementRef<'_>,
    root: &mut DocumentNode,
    heading_stack: &mut Vec<(u8, DocumentNode)>,
) {
    let mut inline_buf = String::new();
    for child in el.children() {
        match child.value() {
            Node::Text(t) => inline_buf.push_str(&t.text),
            Node::Element(_) => {
                let Some(ce) = ElementRef::wrap(child) else {
                    continue;
                };
                let n = local_name(&ce);
                if is_excluded(&n) {
                    // 噪音元素跳过，不打断行内文本流
                    continue;
                }
                if is_block_element(&n) {
                    flush_inline_paragraph(&mut inline_buf, root, heading_stack);
                    HtmlDocumentParser::walk_element(&ce, root, heading_stack);
                } else {
                    collect_inline_text(&ce, &mut inline_buf);
                }
            }
            _ => {}
        }
    }
    flush_inline_paragraph(&mut inline_buf, root, heading_stack);
}

/// 表格标题（`<caption>`）：取直接子元素中的第一个 caption 文本。
fn table_caption(el: &ElementRef<'_>) -> Option<String> {
    for child in el.children() {
        let Some(ce) = ElementRef::wrap(child) else {
            continue;
        };
        if local_name(&ce) == "caption" {
            let text = inline_text(&ce, WhitespaceMode::Collapse);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// 逐文本节点收集行内文本（忠实 DOM：保留显式空白，不补空格）。
///
/// - `br` → `\n`（预格式化语义在 Collapse 阶段折叠为空格）
/// - `img` → 保留 `alt` 文本；无 `alt` 时置"图片边界"标记，仅在**拉丁字母/数字**
///   相邻时补一个空格（避免中文被插空格，见 R1 忠实 DOM 原则）
/// - 内嵌 `ul/ol` → 条目用 `；` 分隔；内嵌 `table` → 按行线性化（`；` 分行、`，` 分列）
/// - 排除元素静默跳过
fn collect_inline_text(el: &ElementRef<'_>, out: &mut String) {
    // 无 alt 图片的边界标记：下一个文本节点若与前一字符同为拉丁字母/数字则补空格
    let mut pending_no_alt_img = false;
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                if pending_no_alt_img {
                    insert_latin_word_boundary(out, &t.text);
                    pending_no_alt_img = false;
                }
                out.push_str(&t.text);
            }
            Node::Element(_) => {
                let Some(ce) = ElementRef::wrap(child) else {
                    continue;
                };
                let n = local_name(&ce);
                match n.as_str() {
                    "br" => {
                        out.push('\n');
                        pending_no_alt_img = false;
                    }
                    "img" => {
                        let alt = ce.attr("alt").map(|a| a.trim()).filter(|a| !a.is_empty());
                        match alt {
                            Some(alt) => {
                                if out
                                    .chars()
                                    .last()
                                    .map(|c| !c.is_whitespace())
                                    .unwrap_or(false)
                                {
                                    out.push(' ');
                                }
                                out.push_str(alt);
                                pending_no_alt_img = false;
                            }
                            // 无 alt（含 alt=""）：占位边界，按相邻字符决定是否补空格
                            None => pending_no_alt_img = true,
                        }
                    }
                    "ul" | "ol" => {
                        pending_no_alt_img = false;
                        collect_inline_list(&ce, out);
                    }
                    "table" => {
                        pending_no_alt_img = false;
                        collect_inline_table(&ce, out);
                    }
                    _ if is_excluded(&n) => {}
                    _ => {
                        pending_no_alt_img = false;
                        collect_inline_text(&ce, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// 无 alt 图片边界修复：仅当"前一字符与后一字符都是拉丁字母/数字"时补一个空格。
///
/// 这样 `before<img>after` → `before after`（避免英文词粘连），而
/// `请点击<img>按钮` 保持 `请点击按钮`（不给中文插空格）。
fn insert_latin_word_boundary(out: &mut String, next: &str) {
    let prev = out.chars().last();
    let first = next.chars().next();
    if let (Some(p), Some(f)) = (prev, first) {
        if p.is_ascii_alphanumeric() && f.is_ascii_alphanumeric() {
            out.push(' ');
        }
    }
}

/// 内联上下文中的嵌套列表：条目以 `；` 分隔（避免拍平后词粘连）。
fn collect_inline_list(el: &ElementRef<'_>, out: &mut String) {
    let mut first = true;
    for li in el.children().filter_map(ElementRef::wrap) {
        if local_name(&li) != "li" {
            continue;
        }
        let mut item = String::new();
        collect_inline_text(&li, &mut item);
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if first {
            if !out.is_empty() && !out_ends_with_separator(out) {
                out.push('；');
            }
        } else {
            out.push('；');
        }
        out.push_str(item);
        first = false;
    }
}

/// 内联上下文中的嵌套表格：按行线性化（行间 `；`、单元格间 `，`），
/// 不使用管道符，避免污染外层单元格的 GFM 结构。
fn collect_inline_table(el: &ElementRef<'_>, out: &mut String) {
    let table = collect_table(el);
    let mut rows: Vec<String> = Vec::new();
    if let Some(headers) = &table.headers {
        if !headers.is_empty() {
            rows.push(headers.join("，"));
        }
    }
    for row in &table.rows {
        if !row.is_empty() {
            rows.push(row.join("，"));
        }
    }
    if rows.is_empty() {
        return;
    }
    if !out.is_empty() && !out_ends_with_separator(out) {
        out.push('；');
    }
    out.push_str(&rows.join("；"));
}

/// 行内缓冲是否已以空白或分隔标点结尾（决定嵌套块前是否补 `；`）。
fn out_ends_with_separator(out: &str) -> bool {
    out.chars()
        .last()
        .map(|c| c.is_whitespace() || c == '；' || c == '，')
        .unwrap_or(true)
}

/// 行内文本 → 规范化（按模式）。
fn inline_text(el: &ElementRef<'_>, mode: WhitespaceMode) -> String {
    let mut raw = String::new();
    collect_inline_text(el, &mut raw);
    let cleaned = sanitize_invisible_chars(&raw);
    match mode {
        WhitespaceMode::Collapse => collapse_whitespace(&cleaned),
        WhitespaceMode::Preserve => cleaned.trim_matches('\n').to_string(),
    }
}

/// 预格式化文本（`<pre>`）：保留换行与缩进，仅剥离首尾换行。
fn preserve_text(el: &ElementRef<'_>) -> String {
    inline_text(el, WhitespaceMode::Preserve)
}

/// 块级流式文本（blockquote/dl）：块级子内容按行拼接，行内文本折叠。
fn flow_text(el: &ElementRef<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                let s = collapse_whitespace(&sanitize_invisible_chars(t));
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            Node::Element(_) => {
                let Some(ce) = ElementRef::wrap(child) else {
                    continue;
                };
                let n = local_name(&ce);
                if is_excluded(&n) {
                    continue;
                }
                let part = match n.as_str() {
                    "pre" => preserve_text(&ce),
                    // 流式上下文的表格：caption 文本前置，避免标题丢失
                    "table" => {
                        let mut s = String::new();
                        if let Some(caption) = table_caption(&ce) {
                            s.push_str(&caption);
                            s.push('\n');
                        }
                        s.push_str(&serialize_table(&collect_table(&ce)));
                        s
                    }
                    "ul" | "ol" => serialize_list(&ce, 0),
                    "blockquote" => flow_text(&ce),
                    _ => inline_text(&ce, WhitespaceMode::Collapse),
                };
                if !part.trim().is_empty() {
                    parts.push(part);
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

// ──────────────────────────── 表格：结构化 → GFM ────────────────────────────

/// 提取阶段的临时表格结构（不进入 `DocumentNode` 公共模型）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct HtmlTable {
    /// 表头列名（`<thead>` / 全 `<th>` 行 / `scope=col` 行；无明确表头为 None）
    headers: Option<Vec<String>>,
    rows: Vec<Vec<String>>,
}

/// 收集表格结构：行归组（`thead` 行优先作为表头）。
fn collect_table(el: &ElementRef<'_>) -> HtmlTable {
    let mut raw_rows: Vec<(bool, Vec<String>)> = Vec::new();
    collect_table_rows(el, &mut raw_rows);

    let mut headers: Option<Vec<String>> = None;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (is_header, cells) in raw_rows {
        if headers.is_none() && is_header {
            headers = Some(cells);
        } else {
            rows.push(cells);
        }
    }
    HtmlTable { headers, rows }
}

fn collect_table_rows(el: &ElementRef<'_>, out: &mut Vec<(bool, Vec<String>)>) {
    for child in el.children() {
        let Some(ce) = ElementRef::wrap(child) else {
            continue;
        };
        match local_name(&ce).as_str() {
            "thead" => collect_rows_in_section(&ce, true, out),
            "tbody" | "tfoot" => collect_rows_in_section(&ce, false, out),
            "tr" => collect_row(&ce, false, out),
            _ => {}
        }
    }
}

fn collect_rows_in_section(sec: &ElementRef<'_>, in_thead: bool, out: &mut Vec<(bool, Vec<String>)>) {
    for child in sec.children() {
        if let Some(tr) = ElementRef::wrap(child) {
            if local_name(&tr) == "tr" {
                collect_row(&tr, in_thead, out);
            }
        }
    }
}

fn collect_row(tr: &ElementRef<'_>, in_thead: bool, out: &mut Vec<(bool, Vec<String>)>) {
    let mut cells: Vec<String> = Vec::new();
    let mut all_th = true;
    let mut scope_col = false;
    for child in tr.children() {
        let Some(ce) = ElementRef::wrap(child) else {
            continue;
        };
        let n = local_name(&ce);
        if n != "th" && n != "td" {
            continue;
        }
        if n != "th" {
            all_th = false;
        }
        if matches!(ce.attr("scope"), Some("col" | "colgroup")) {
            scope_col = true;
        }
        cells.push(cell_text(&ce));
    }
    if cells.is_empty() {
        return;
    }
    // 表头判定：thead 内 / 整行都是 th / 有 scope=col（不把普通数据行误判成表头）
    let is_header = in_thead || all_th || scope_col;
    out.push((is_header, cells));
}

/// 单元格文本：行内提取 → 折叠 → 转义 `|`（GFM 表格结构不被破坏）。
fn cell_text(cell: &ElementRef<'_>) -> String {
    let mut raw = String::new();
    collect_inline_text(cell, &mut raw);
    let collapsed = collapse_whitespace(&sanitize_invisible_chars(&raw));
    collapsed.replace('|', "\\|")
}

/// 表格序列化为 GFM：有表头 → 表头行 + 分隔行；无表头 → 只有数据行（不虚构）。
fn serialize_table(table: &HtmlTable) -> String {
    let cols = table
        .headers
        .as_ref()
        .map(|h| h.len())
        .unwrap_or_else(|| table.rows.iter().map(|r| r.len()).max().unwrap_or(0));
    if cols == 0 {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(headers) = &table.headers {
        lines.push(render_row(headers, cols));
        lines.push(render_separator(cols));
    }
    for row in &table.rows {
        lines.push(render_row(row, cols));
    }
    lines.join("\n")
}

/// 渲染一行 GFM：`| a | b |`（列数对齐、缺列补空）。
fn render_row(cells: &[String], cols: usize) -> String {
    let mut s = String::from("|");
    for i in 0..cols {
        s.push(' ');
        s.push_str(cells.get(i).map(String::as_str).unwrap_or(""));
        s.push_str(" |");
    }
    s
}

/// 渲染分隔行：`| --- | --- |`。
fn render_separator(cols: usize) -> String {
    let mut s = String::from("|");
    for _ in 0..cols {
        s.push_str(" --- |");
    }
    s
}

// ──────────────────────────── 列表：嵌套层级 ────────────────────────────

/// 列表序列化：`- item` + 嵌套缩进（不拍平为一段连续文本）。
fn serialize_list(el: &ElementRef<'_>, depth: usize) -> String {
    let mut out = String::new();
    for li in el.children().filter_map(ElementRef::wrap) {
        if local_name(&li) != "li" {
            continue;
        }
        // li 自身的行内文本（跳过嵌套列表，避免内容重复）
        let mut raw = String::new();
        for child in li.children() {
            match child.value() {
                Node::Text(t) => raw.push_str(&t.text),
                Node::Element(_) => {
                    let Some(ce) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let n = local_name(&ce);
                    if n == "ul" || n == "ol" || is_excluded(&n) {
                        continue;
                    }
                    collect_inline_text(&ce, &mut raw);
                }
                _ => {}
            }
        }
        let text = collapse_whitespace(&sanitize_invisible_chars(&raw));
        if !text.is_empty() {
            out.push_str(&"  ".repeat(depth));
            out.push_str("- ");
            out.push_str(&text);
            out.push('\n');
        }
        // 嵌套列表递归（子列表自身 trim 了尾部换行，这里补回，避免与下一个 li 粘连）
        for child in li.children().filter_map(ElementRef::wrap) {
            let n = local_name(&child);
            if n == "ul" || n == "ol" {
                let nested = serialize_list(&child, depth + 1);
                if !nested.is_empty() {
                    out.push_str(&nested);
                    out.push('\n');
                }
            }
        }
    }
    out.trim_end().to_string()
}

// ──────────────────────────── 元信息 ────────────────────────────

/// 提取 `<title>`（清洗 + 折叠；空白为 None）。
fn extract_meta(doc: &Html) -> HtmlMeta {
    let title = Selector::parse("title")
        .ok()
        .and_then(|sel| doc.select(&sel).next())
        .map(|el| collapse_whitespace(&sanitize_invisible_chars(&el.text().collect::<String>())))
        .filter(|s| !s.is_empty());
    HtmlMeta { title }
}

// ──────────────────────────── 测试 ────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::document::node::NodeType;

    fn parse(html: &str) -> Vec<DocumentNode> {
        HtmlDocumentParser.parse(html).expect("HTML 应可解析").children
    }

    fn first_paragraph(html: &str) -> String {
        parse(html)
            .into_iter()
            .find(|n| n.node_type == NodeType::Paragraph)
            .map(|n| n.content)
            .expect("应产出段落节点")
    }

    /// 标题层级嵌套应与 Markdown 解析器约定一致：h2 是 h1 的 child，段落挂在所属标题下。
    #[test]
    fn heading_nesting_matches_markdown_convention() {
        let parser = HtmlDocumentParser;
        let doc = parser
            .parse("<body><h1>Title</h1><p>intro</p><h2>Sub</h2><p>body</p></body>")
            .unwrap();
        assert_eq!(doc.children.len(), 1, "顶层应只有 h1");
        let h1 = &doc.children[0];
        assert_eq!(h1.node_type, NodeType::Heading);
        assert_eq!(h1.metadata.level, Some(1));
        assert!(
            h1.children.iter().any(|c| c.node_type == NodeType::Paragraph && c.content.contains("intro")),
            "h1 children = {:?}",
            h1.children.iter().map(|c| (c.node_type.as_str().to_string(), c.content.clone())).collect::<Vec<_>>()
        );
        let h2 = h1
            .children
            .iter()
            .find(|c| c.node_type == NodeType::Heading && c.metadata.level == Some(2))
            .expect("h2 应为 h1 的子节点");
        assert!(h2.children.iter().any(|c| c.node_type == NodeType::Paragraph && c.content.contains("body")));
    }

    /// 无块级子元素的容器（如 `<div>hello <a>link</a></div>`）应保留裸文本为段落。
    #[test]
    fn inline_container_preserves_bare_text() {
        let doc = HtmlDocumentParser.parse("<body><div>hello <a>link</a></div></body>").unwrap();
        assert!(doc
            .children
            .iter()
            .any(|c| c.node_type == NodeType::Paragraph
                && c.content.contains("hello")
                && c.content.contains("link")));
    }

    // ── R1：行内边界空格（忠实 DOM，不补空格）──

    #[test]
    fn inline_explicit_space_preserved() {
        assert_eq!(first_paragraph("<p>hello <strong>world</strong></p>"), "hello world");
    }

    #[test]
    fn inline_chinese_glued() {
        assert_eq!(first_paragraph("<p>这是<strong>重要</strong>内容</p>"), "这是重要内容");
    }

    #[test]
    fn inline_english_glued() {
        // HTML 渲染语义：hello<strong>world</strong> → helloworld
        assert_eq!(first_paragraph("<p>hello<strong>world</strong></p>"), "helloworld");
    }

    #[test]
    fn block_boundaries_produce_separate_nodes() {
        let nodes = parse("<p>第一段</p><p>第二段</p>");
        let paragraphs: Vec<_> = nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Paragraph)
            .map(|n| n.content.as_str())
            .collect();
        assert_eq!(paragraphs, vec!["第一段", "第二段"]);
    }

    // ── R2：表格结构化 + GFM 序列化 ──

    #[test]
    fn table_with_thead_serializes_gfm() {
        let nodes = parse("<table><thead><tr><th>列A</th><th>列B</th></tr></thead><tbody><tr><td>值1</td><td>值2</td></tr></tbody></table>");
        let table = nodes
            .iter()
            .find(|n| n.node_type == NodeType::Table)
            .expect("应产出 table 节点");
        assert_eq!(table.content, "| 列A | 列B |\n| --- | --- |\n| 值1 | 值2 |");
    }

    #[test]
    fn table_first_all_th_row_is_header() {
        let nodes = parse("<table><tr><th>列A</th><th>列B</th></tr><tr><td>值1</td><td>值2</td></tr></table>");
        let table = nodes.iter().find(|n| n.node_type == NodeType::Table).unwrap();
        assert_eq!(table.content, "| 列A | 列B |\n| --- | --- |\n| 值1 | 值2 |");
    }

    #[test]
    fn table_without_header_no_fake_separator() {
        let nodes = parse("<table><tr><td>值1</td><td>值2</td></tr><tr><td>值3</td><td>值4</td></tr></table>");
        let table = nodes.iter().find(|n| n.node_type == NodeType::Table).unwrap();
        assert!(!table.content.contains("---"), "无表头不得虚构分隔行: {}", table.content);
        assert_eq!(table.content, "| 值1 | 值2 |\n| 值3 | 值4 |");
    }

    #[test]
    fn table_cell_pipe_escaped() {
        let nodes = parse("<table><tr><th>a|b</th><th>c</th></tr><tr><td>1</td><td>2</td></tr></table>");
        let table = nodes.iter().find(|n| n.node_type == NodeType::Table).unwrap();
        assert!(table.content.contains("a\\|b"), "单元格内管道符必须转义: {}", table.content);
    }

    // ── R2：列表层级保留 ──

    #[test]
    fn list_hierarchy_preserved() {
        let nodes = parse("<ul><li>外层一<ul><li>内层甲</li><li>内层乙</li></ul></li><li>外层二</li></ul>");
        let list = nodes
            .iter()
            .find(|n| n.node_type == NodeType::List)
            .expect("应产出 list 节点");
        assert_eq!(list.content, "- 外层一\n  - 内层甲\n  - 内层乙\n- 外层二");
    }

    // ── R3：预格式化保真 ──

    #[test]
    fn pre_preserves_whitespace() {
        let nodes = parse("<pre>fn main() {\n    println!(\"hi\");\n}</pre>");
        let code = nodes
            .iter()
            .find(|n| n.node_type == NodeType::CodeBlock)
            .expect("应产出 code 节点");
        assert!(code.content.contains("    println!"), "缩进必须保留: {:?}", code.content);
        assert!(code.content.contains('\n'), "换行必须保留");
    }

    #[test]
    fn br_and_img_alt_preserved() {
        let text = first_paragraph("<p>尾部<img alt=\"示意图\"/>后<br/>换行</p>");
        assert!(text.contains("示意图"), "img alt 必须保留: {:?}", text);
        // br 换行在段落 Collapse 模式下折叠为空格（分隔作用保留）
        assert!(text.contains("后 换行") || text.contains("后\n换行"), "br 应产生分隔: {:?}", text);
    }

    // ── R4：不可见字符清理（白名单）──

    #[test]
    fn invisible_chars_removed() {
        let text = first_paragraph("<p>a&#8203;b&nbsp;c&#173;d</p>");
        assert_eq!(text, "ab cd");
        assert!(!text.contains('\u{200B}') && !text.contains('\u{00A0}'));
    }

    #[test]
    fn zwj_preserved() {
        let text = first_paragraph("<p>👨\u{200D}👩\u{200D}👧 家庭</p>");
        assert!(text.contains('\u{200D}'), "ZWJ 必须保留（Emoji 序列语义）: {:?}", text);
    }

    // ── 排除与空节点 ──

    #[test]
    fn excluded_and_empty_nodes_produce_no_chunks() {
        let nodes = parse("<p></p><template><p>x</p></template><canvas>y</canvas><div></div><script>z</script>");
        assert!(
            nodes.is_empty(),
            "空节点/噪音元素不得产节点: {:?}",
            nodes.iter().map(|n| (n.node_type.as_str(), n.content.clone())).collect::<Vec<_>>()
        );
    }

    #[test]
    fn broken_html_no_panic() {
        // 标签不闭合、嵌套异常：html5ever 容错恢复，不得 panic
        let nodes = parse("<p>开头<div>中间<span>结尾");
        let merged: String = nodes.iter().map(|n| n.content.as_str()).collect::<Vec<_>>().join("\n");
        assert!(merged.contains("开头") && merged.contains("中间") && merged.contains("结尾"), "{:?}", merged);
    }

    #[test]
    fn title_meta_extracted() {
        let (_, meta) = HtmlDocumentParser
            .parse_with_meta("<html><head><title> 我的 页面 </title></head><body><p>x</p></body></html>")
            .unwrap();
        assert_eq!(meta.title.as_deref(), Some("我的 页面"));
    }

    #[test]
    fn empty_html_rejected() {
        assert!(HtmlDocumentParser.parse("   ").is_err());
    }

    // ── v3 残留风险修复：混合容器裸文本 / caption / 内嵌复杂块 / 无 alt 图片 ──

    #[test]
    fn mixed_container_bare_text_preserved() {
        let nodes = parse("<div>前缀<p>段落</p>后缀</div>");
        let texts: Vec<&str> = nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Paragraph)
            .map(|n| n.content.as_str())
            .collect();
        assert_eq!(texts, vec!["前缀", "段落", "后缀"], "混合容器裸文本不得丢失且顺序保持");
    }

    #[test]
    fn mixed_container_bare_text_not_glued_across_block() {
        // 裸文本 + 块级 + 裸文本不能合并成一段（否则阅读顺序错乱）
        let nodes = parse("<div>a<p>b</p>c</div>");
        assert_eq!(nodes.iter().filter(|n| n.node_type == NodeType::Paragraph).count(), 3);
    }

    #[test]
    fn body_level_bare_text_preserved() {
        let nodes = parse("<body>裸文本<h1>标题</h1>后续</body>");
        let mut texts: Vec<String> = Vec::new();
        fn collect(nodes: &[DocumentNode], out: &mut Vec<String>) {
            for n in nodes {
                if !n.content.is_empty() {
                    out.push(n.content.clone());
                }
                collect(&n.children, out);
            }
        }
        collect(&nodes, &mut texts);
        assert!(texts.iter().any(|t| t == "裸文本"), "body 层前导裸文本丢失: {:?}", texts);
        assert!(texts.iter().any(|t| t == "后续"), "body 层后续裸文本丢失: {:?}", texts);
    }

    #[test]
    fn table_caption_preserved_before_table() {
        let nodes = parse(
            "<table><caption>销售数据</caption><thead><tr><th>列A</th></tr></thead><tbody><tr><td>1</td></tr></tbody></table>",
        );
        let caption = nodes
            .iter()
            .find(|n| n.content == "销售数据")
            .expect("caption 文本必须保留");
        assert_eq!(caption.node_type, NodeType::HtmlBlock, "caption 用 HtmlBlock（不抢表格主导类型）");
        let table_pos = nodes.iter().position(|n| n.node_type == NodeType::Table).unwrap();
        let caption_pos = nodes.iter().position(|n| n.content == "销售数据").unwrap();
        assert!(caption_pos < table_pos, "caption 应前置");
    }

    #[test]
    fn nested_list_in_cell_separated() {
        let nodes = parse("<table><tr><td><ul><li>甲</li><li>乙</li></ul></td></tr></table>");
        let table = nodes.iter().find(|n| n.node_type == NodeType::Table).unwrap();
        assert!(table.content.contains("甲；乙"), "单元格内嵌套列表条目应分隔: {}", table.content);
    }

    #[test]
    fn nested_table_in_cell_linearized_without_pipes() {
        let nodes = parse(
            "<table><tr><td><table><tr><td>内1</td><td>内2</td></tr></table></td></tr></table>",
        );
        let table = nodes.iter().find(|n| n.node_type == NodeType::Table).unwrap();
        assert!(table.content.contains("内1，内2"), "嵌套表格应线性化: {}", table.content);
        assert!(!table.content.contains("内1 | 内2"), "内嵌表格不得用管道符污染外层单元格");
    }

    #[test]
    fn img_without_alt_repairs_latin_word_boundary() {
        assert_eq!(first_paragraph("<p>before<img src='x.png'>after</p>"), "before after");
    }

    #[test]
    fn img_without_alt_keeps_cjk_glued() {
        assert_eq!(first_paragraph("<p>请点击<img src='x.png'>按钮</p>"), "请点击按钮");
    }

    #[test]
    fn img_with_empty_alt_treated_as_no_alt() {
        assert_eq!(first_paragraph("<p>before<img alt='' src='x.png'>after</p>"), "before after");
    }
}
