//! HTML 文本字符规范化（v2 §2.4 白名单策略）。
//!
//! 与 `html_ast` 的结构化提取解耦的**纯字符层**工具：
//! - [`sanitize_invisible_chars`]：按 Unicode 语义逐字符处理（不是"不可见字符大扫除"）；
//! - [`collapse_whitespace`]：普通文本的空白折叠（连续空白 → 单空格、去首尾）；
//! - [`count_invisible_chars`]：审计指标（量化"不可见字符残留"）。
//!
//! 设计约束（评审 R4）：
//! - **删除**：ZWSP(U+200B)、SHY(U+00AD)、WORD JOINER(U+2060)、BOM(U+FEFF)、
//!   不可见运算符 U+2061–U+2064、方向隔离符 U+2066–U+2069（正文无渲染语义）；
//! - **转普通空格**：NBSP(U+00A0)、NNBSP(U+202F)、全角空格(U+3000)；
//! - **默认保留**：ZWNJ(U+200C)、ZWJ(U+200D)（阿拉伯/印度文字与 Emoji 序列有语义）、
//!   LRM(U+200E)、RLM(U+200F)（方向控制，单独策略）。
//!
//! 该函数跨格式安全（只动"确定无检索价值"的格式字符），未来可被其它格式复用；
//! 本轮仅 HTML 提取路径接入（`html_clean` 不接线）。

/// 需要删除的不可见字符（正文无意义、会隔断 BM25 词项/污染向量）。
fn is_deletable_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'            // ZERO WIDTH SPACE
            | '\u{00AD}'      // SOFT HYPHEN
            | '\u{2060}'      // WORD JOINER
            | '\u{FEFF}'      // ZERO WIDTH NO-BREAK SPACE (BOM)
            | '\u{2061}'..='\u{2064}' // FUNCTION APPLICATION / INVISIBLE TIMES / SEPARATOR / PLUS
            | '\u{2066}'..='\u{2069}' // LEFT-TO-RIGHT ISOLATE … POP DIRECTIONAL ISOLATE
    )
}

/// 需要转普通空格的"类空格"字符。
fn is_space_like(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{202F}' | '\u{3000}' // NBSP / NNBSP / 全角空格
    )
}

/// 不可见字符白名单处理。
///
/// - 删除 [`is_deletable_invisible`] 列表；
/// - 将 [`is_space_like`] 列表转为 ASCII 空格；
/// - 其余字符（含 ZWNJ/ZWJ/LRM/RLM）原样保留。
pub fn sanitize_invisible_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if is_deletable_invisible(c) {
            continue;
        }
        if is_space_like(c) {
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

/// 空白折叠（Collapse 模式）：连续空白 → 单空格，去掉首尾空白。
///
/// 只用于**普通文本**节点；`<pre>` / 代码块走 Preserve 模式不调用本函数。
pub fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    for c in input.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
    }
    out
}

/// 统计不可见字符数量（审计用；健康态为 0）。
///
/// 统计口径 = 删除列表 + 类空格列表（即"需要被规范化"的字符），
/// 不包含 ZWNJ/ZWJ/LRM/RLM（它们被有意保留）。
pub fn count_invisible_chars(input: &str) -> usize {
    input
        .chars()
        .filter(|c| is_deletable_invisible(*c) || is_space_like(*c))
        .count()
}

/// 判定段落类文本是否存在"源码缩进残留"（v2 审计指标）。
///
/// 口径：除首行（可能是标题前缀）外，任何以空格开头、且**不是列表项**
/// （`- ` 开头，`serialize_list` 的结构化缩进）的行都算残留。
/// 该口径只对普通文本有意义——`<pre>`/代码块与表格行的缩进是结构性的，调用方
/// 需先按 `chunk_type` 排除（`code` / `table` / `list`）。
pub fn has_source_indent_residue(text: &str) -> bool {
    text.lines()
        .skip(1)
        .any(|line| line.starts_with(' ') && !line.trim_start().starts_with("- "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_zero_width_and_bom() {
        assert_eq!(sanitize_invisible_chars("a\u{200B}b\u{FEFF}c"), "abc");
        assert_eq!(sanitize_invisible_chars("x\u{00AD}y\u{2060}z"), "xyz");
        assert_eq!(sanitize_invisible_chars("p\u{2061}q\u{2069}r"), "pqr");
    }

    #[test]
    fn converts_nbsp_family_to_space() {
        assert_eq!(sanitize_invisible_chars("a\u{00A0}b"), "a b");
        assert_eq!(sanitize_invisible_chars("a\u{202F}b"), "a b");
        assert_eq!(sanitize_invisible_chars("a\u{3000}b"), "a b");
    }

    #[test]
    fn preserves_zwj_zwnj_lrm_rlm() {
        // 阿拉伯/印度文字/Emoji 序列依赖 ZWJ/ZWNJ；方向控制符默认保留
        for c in ['\u{200C}', '\u{200D}', '\u{200E}', '\u{200F}'] {
            assert_eq!(sanitize_invisible_chars(&format!("a{}b", c)), format!("a{}b", c));
        }
    }

    #[test]
    fn collapse_whitespace_normalizes_runs() {
        assert_eq!(collapse_whitespace("  a \n\n\t b  c  "), "a b c");
        assert_eq!(collapse_whitespace(""), "");
        assert_eq!(collapse_whitespace("   "), "");
        // 中文内部空格保留（只折叠，不删除有意义词间空格）
        assert_eq!(collapse_whitespace("中文 内容"), "中文 内容");
    }

    #[test]
    fn count_invisible_matches_sanitize_scope() {
        let s = "a\u{200B}\u{00A0}b\u{200C}c";
        // 200B(删) + 00A0(转空格) = 2；200C 保留不计
        assert_eq!(count_invisible_chars(s), 2);
        assert_eq!(count_invisible_chars("普通文本"), 0);
    }

    #[test]
    fn source_indent_residue_detection() {
        // 首行是标题前缀，不参与判定
        assert!(!has_source_indent_residue("# 标题\n正文内容"));
        // 段落内源码缩进残留
        assert!(has_source_indent_residue("标题\n 缩进的正文"));
        // 列表项的结构化缩进不算异常
        assert!(!has_source_indent_residue("- 外层\n  - 内层甲\n    - 第三层"));
        assert!(!has_source_indent_residue("单行文本"));
    }
}
