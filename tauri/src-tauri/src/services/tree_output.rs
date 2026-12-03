//! 节点补全输出清洗（纯函数，无 IO/模型依赖）。
//!
//! 目标：把模型原始输出变成**可直接写入树节点标题**的安全文本：
//! - `node_text`：单行化 → 去列表/标题前缀 → 去 Markdown 行内符号 → 拒绝代码/URL/HTML/
//!   控制字符 → 与当前已输入文本尾部去重 → 按句读边界截断。
//! - `child_nodes`：先按单独一行 `<MDGO_SEP>` 切分多候选，再逐条走上述清洗，
//!   并与当前节点/父链/兄弟/子节点标题去重，最后按候选数截断。
//!
//! 全部候选被丢弃不是错误：返回空候选，由服务层按「无建议」处理。

use std::sync::OnceLock;

use regex::Regex;

use crate::commands::tree_completion::TreeNodeCompletionRequest;

/// 多候选分隔行（与 Prompt 侧一致）。
pub const CANDIDATE_SEPARATOR: &str = "<MDGO_SEP>";
/// 与当前已输入文本尾部精确重叠的最大去重长度（字符）。
const MAX_TAIL_OVERLAP: usize = 120;

/// 输出清洗结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeNodeProcessed {
    /// 清洗后的候选（已按候选数截断）
    pub candidates: Vec<String>,
    /// 有内容但全部被清洗规则丢弃
    pub rejected: bool,
    /// 原始输出为空 / 清洗后没有可保留内容
    pub empty: bool,
}

/// 按模式清洗模型原始输出（纯函数）。
///
/// `mode` 由调用方校验；未知取值按 `node_text` 处理，保证纯函数不 panic。
/// `candidate_count` 仅为 `child_nodes` 生效（服务层已 clamp 1..=3，这里再做一次防御）。
pub fn process(
    mode: &str,
    raw: &str,
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
    candidate_count: u32,
) -> TreeNodeProcessed {
    match mode.trim() {
        "child_nodes" => process_child_nodes(raw, request, max_chars, candidate_count),
        _ => process_node_text(raw, request, max_chars),
    }
}

// ─── node_text ───

/// 单节点续写：只产出一个候选。
fn process_node_text(
    raw: &str,
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
) -> TreeNodeProcessed {
    if raw.trim().is_empty() {
        return TreeNodeProcessed { candidates: Vec::new(), rejected: false, empty: true };
    }
    let cleaned = match clean_text(raw) {
        Cleaned::Rejected => {
            return TreeNodeProcessed { candidates: Vec::new(), rejected: true, empty: false };
        }
        Cleaned::Empty => {
            return TreeNodeProcessed { candidates: Vec::new(), rejected: false, empty: true };
        }
        Cleaned::Text(text) => text,
    };

    // 光标前已有的文字不得在续写里重复出现：剥掉候选头部与 node_text 尾部的最长重叠。
    let text = strip_tail_overlap(&request.node_text, &cleaned);
    // 节点标题必须单行且不超过长度上限；优先在句读边界收口。
    let text = truncate_at_boundary(&text, max_chars).trim().to_string();
    if text.is_empty() {
        return TreeNodeProcessed { candidates: Vec::new(), rejected: true, empty: false };
    }
    TreeNodeProcessed { candidates: vec![text], rejected: false, empty: false }
}

// ─── child_nodes ───

/// 子节点候选：切分 → 逐条清洗 → 去重 → 截断。
fn process_child_nodes(
    raw: &str,
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
    candidate_count: u32,
) -> TreeNodeProcessed {
    if raw.trim().is_empty() {
        return TreeNodeProcessed { candidates: Vec::new(), rejected: false, empty: true };
    }

    // 统一换行后再按「单独一行 <MDGO_SEP>」切分（容忍 CRLF）。
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut candidates: Vec<String> = Vec::new();
    // 是否出现过可清洗出文本的片段（即使随后因重复被丢弃，也算「有内容」）
    let mut had_content = false;
    // 是否至少有一条候选命中拒绝规则（代码/URL/HTML/控制字符）
    let mut had_rejected = false;
    for segment in separator_re().split(&normalized) {
        match clean_text(segment) {
            Cleaned::Text(text) => {
                had_content = true;
                // 子节点标题同样受长度上限约束（与 node_text 同一套句读边界规则）
                let text = truncate_at_boundary(&text, max_chars).trim().to_string();
                if text.is_empty() || is_duplicate_of_context(&text, request) {
                    continue;
                }
                candidates.push(text);
            }
            // 被拒绝规则丢弃的候选：继续看其它候选（部分有效即可用）
            Cleaned::Rejected => had_rejected = true,
            Cleaned::Empty => {}
        }
    }

    let limit = candidate_count.clamp(1, 3) as usize;
    candidates.truncate(limit);
    if candidates.is_empty() {
        // 有片段被清洗出来但全被去重/截断丢弃 → rejected；全部为空/空白 → empty。
        let discarded = had_content || had_rejected;
        return TreeNodeProcessed {
            candidates,
            rejected: discarded,
            empty: !discarded,
        };
    }
    TreeNodeProcessed { candidates, rejected: false, empty: false }
}

// ─── 清洗原语 ───

/// 单条候选的清洗结果（用于区分「空」与「被拒绝」）。
enum Cleaned {
    Text(String),
    Rejected,
    Empty,
}

/// 单条候选清洗：trim → 单行化 → 拒绝规则 → 去前缀 → 去 Markdown 行内符号。
fn clean_text(raw: &str) -> Cleaned {
    let text = raw.trim();
    if text.is_empty() {
        return Cleaned::Empty;
    }
    let single_line = single_line_re().replace_all(text, " ").into_owned();
    let single_line = single_line.trim();
    if single_line.is_empty() {
        return Cleaned::Empty;
    }
    // 拒绝规则必须在对符号的「删除」之前执行：`<img>` / `[x](https://…)` 去掉括号后
    // 就再也认不出来了。
    if is_rejected(single_line) {
        return Cleaned::Rejected;
    }
    let stripped = prefix_re().replace(single_line, "").into_owned();
    let stripped = inline_md_re().replace_all(&stripped, "").into_owned();
    // 删除符号可能留下连续空格，收口为单个空格
    let stripped = multi_space_re().replace_all(&stripped, " ").into_owned();
    let stripped = stripped.trim();
    if stripped.is_empty() {
        Cleaned::Empty
    } else {
        Cleaned::Text(stripped.to_string())
    }
}

/// 拒绝：代码围栏、URL、HTML 标签、控制字符。
fn is_rejected(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("```")
        || text.contains("~~~")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("<img")
        || lower.contains("<script")
        || text.chars().any(char::is_control)
}

/// 与当前节点文本尾部做最长精确重叠剥离（最多 [`MAX_TAIL_OVERLAP`] 字符）。
fn strip_tail_overlap(node_text: &str, candidate: &str) -> String {
    let prefix: Vec<char> = node_text.trim().chars().collect();
    let candidate_chars: Vec<char> = candidate.chars().collect();
    let max = MAX_TAIL_OVERLAP.min(prefix.len()).min(candidate_chars.len());
    for k in (1..=max).rev() {
        if prefix[prefix.len() - k..] == candidate_chars[..k] {
            return candidate_chars[k..].iter().collect();
        }
    }
    candidate.to_string()
}

/// 超长截断：优先落在句读/空白边界，找不到边界则硬截。
fn truncate_at_boundary(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let mut cut = None;
    for (i, ch) in chars[..limit].iter().enumerate() {
        if matches!(
            ch,
            '。' | '！' | '？' | '!' | '?' | '.' | '；' | ';' | '，' | ',' | ' '
        ) {
            cut = Some(i + 1);
        }
    }
    match cut {
        Some(n) => chars[..n].iter().collect(),
        // 边界可能恰好是行首/行尾空白：交给调用方 trim
        None => chars[..limit].iter().collect(),
    }
}

/// 与当前节点文本 / 父链 / 兄弟 / 已有子节点标题做完全相等或归一化相等去重。
fn is_duplicate_of_context(candidate: &str, request: &TreeNodeCompletionRequest) -> bool {
    let candidate_trimmed = candidate.trim();
    let candidate_norm = normalize(candidate_trimmed);
    if candidate_norm.is_empty() {
        return true;
    }
    let node_text = request.node_text.trim();
    if !node_text.is_empty() && same_title(candidate_trimmed, &candidate_norm, node_text) {
        return true;
    }
    request
        .node_path
        .iter()
        .chain(request.siblings.iter())
        .chain(request.children.iter())
        .any(|existing| same_title(candidate_trimmed, &candidate_norm, existing))
}

/// 完全相等或归一化（trim + 小写）相等。
fn same_title(candidate: &str, candidate_norm: &str, existing: &str) -> bool {
    let existing = existing.trim();
    if existing.is_empty() {
        return false;
    }
    candidate == existing || normalize(existing) == candidate_norm
}

/// 归一化：去首尾空白 + 小写（用于标题去重，不做语言相关处理）。
fn normalize(text: &str) -> String {
    text.trim().to_lowercase()
}

// ─── 正则（OnceLock 缓存） ───

/// 单行化：换行（含 CRLF）与制表符折叠为空格（制表符属于控制字符，必须先归一，
/// 否则会被拒绝规则误杀）。
fn single_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\r\n\t]+").expect("换行正则合法"))
}

/// 去前缀：有序号（`1.`/`1)`/`1、`）、列表符（`-`/`*`/`+`）、Markdown 标题（`#`..`######`）。
fn prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(\d+[.)、]\s*|[-*+]\s+|#{1,6}\s+)").expect("前缀正则合法")
    })
}

/// 去 Markdown 行内符号：反引号、加粗/斜体/删除线标记、链接/图片括号、尖括号（保留文本）。
fn inline_md_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[`*~\[\]()<>]").expect("行内符号正则合法"))
}

/// 连续空格收口。
fn multi_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r" {2,}").expect("空格正则合法"))
}

/// 候选分隔行：单独一行 `<MDGO_SEP>`（允许行首/行尾空白；multiline）。
fn separator_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pattern = format!(r"(?m)^\s*{}\s*$", regex::escape(CANDIDATE_SEPARATOR));
        Regex::new(&pattern).expect("分隔行正则合法")
    })
}

// ─── 单测 ───

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造最小请求（默认：思维导图、节点续写、无上下文）。
    fn request() -> TreeNodeCompletionRequest {
        TreeNodeCompletionRequest {
            request_id: "r1".to_string(),
            surface: "mindmap".to_string(),
            mode: "node_text".to_string(),
            editor_id: "mm:doc".to_string(),
            document_id: "d1".to_string(),
            tree_revision: 1,
            node_id: "n1".to_string(),
            node_text: String::new(),
            node_depth: 1,
            node_path: vec![],
            siblings: vec![],
            children: vec![],
            note: None,
            tree_size: 3,
            language: None,
            style_preference: None,
            max_suggestion_length: None,
            candidate_count: None,
        }
    }

    fn run_node_text(raw: &str, req: &TreeNodeCompletionRequest, max_chars: usize) -> TreeNodeProcessed {
        process("node_text", raw, req, max_chars, 1)
    }

    // ── 单行化 / 去前缀 / 去符号 ──

    #[test]
    fn single_lines_and_strips_prefixes() {
        let req = request();
        let out = run_node_text("第一行\n第二行\r\n第三行", &req, 50);
        assert_eq!(out.candidates, vec!["第一行 第二行 第三行"]);

        assert_eq!(
            run_node_text("1. 编号标题", &req, 50).candidates,
            vec!["编号标题"]
        );
        assert_eq!(
            run_node_text("3、顿号编号", &req, 50).candidates,
            vec!["顿号编号"]
        );
        assert_eq!(
            run_node_text("- 列表项", &req, 50).candidates,
            vec!["列表项"]
        );
        assert_eq!(
            run_node_text("## 标题", &req, 50).candidates,
            vec!["标题"]
        );
    }

    #[test]
    fn strips_inline_markdown_but_keeps_text() {
        let req = request();
        let out = run_node_text("**加粗** 与 `代码` 与 ~~删除~~", &req, 50);
        assert_eq!(out.candidates, vec!["加粗 与 代码 与 删除"]);

        let out = run_node_text("[链接文本](说明)", &req, 50);
        assert_eq!(out.candidates, vec!["链接文本说明"]);

        let out = run_node_text("<标签>内容", &req, 50);
        assert_eq!(out.candidates, vec!["标签内容"]);
    }

    // ── 拒绝规则 ──

    #[test]
    fn rejects_code_url_html_and_control_chars() {
        let req = request();
        for raw in [
            "```rust\nfn main() {}\n```",
            "~~~\ncode\n~~~",
            "访问 https://example.com",
            "http://a.b",
            "<img src=\"x.png\">",
            "<script>alert(1)</script>",
            "abc\u{7}def",
        ] {
            let out = run_node_text(raw, &req, 50);
            assert!(out.candidates.is_empty(), "应拒绝: {raw:?}");
            assert!(out.rejected, "应标记 rejected: {raw:?}");
            assert!(!out.empty, "拒绝不等于空: {raw:?}");
        }
    }

    // ── 长度截断 ──

    #[test]
    fn truncates_at_chinese_and_english_boundaries() {
        let req = request();
        // 中文句号
        assert_eq!(
            run_node_text("这是第一句。这是第二句。", &req, 10).candidates,
            vec!["这是第一句。"]
        );
        // 中文逗号/分号
        assert_eq!(
            run_node_text("第一部分，第二部分", &req, 6).candidates,
            vec!["第一部分，"]
        );
        assert_eq!(
            run_node_text("第一部分；第二部分", &req, 6).candidates,
            vec!["第一部分；"]
        );
        // 英文句点/空格
        assert_eq!(
            run_node_text("Hello world. Next one", &req, 13).candidates,
            vec!["Hello world."]
        );
        // 无边界 → 硬截
        assert_eq!(
            run_node_text("无边界超长文本内容", &req, 4).candidates,
            vec!["无边界超"]
        );
    }

    // ── 与已输入文本尾部去重 ──

    #[test]
    fn strips_tail_overlap_with_node_text() {
        let mut req = request();
        req.node_text = "项目计划".to_string();
        assert_eq!(
            run_node_text("项目计划书", &req, 50).candidates,
            vec!["书"]
        );
        // 完全重复 → 空（按被丢弃处理）
        let out = run_node_text("项目计划", &req, 50);
        assert!(out.candidates.is_empty());
        assert!(out.rejected);
    }

    #[test]
    fn overlap_capped_at_120_chars() {
        let common = "字".repeat(150);
        let mut req = request();
        req.node_text = format!("前缀{common}");
        let out = run_node_text(&format!("{common}尾部"), &req, 200);
        // 最多剥掉 120 字，剩余 30 字 + 尾部
        assert_eq!(out.candidates, vec![format!("{}尾部", "字".repeat(30))]);
    }

    // ── 子节点：切分 / 去重 / 截断 ──

    #[test]
    fn child_nodes_split_and_truncate_by_candidate_count() {
        let req = request();
        let raw = "候选一\n<MDGO_SEP>\n候选二\n<MDGO_SEP>\n候选三";
        let out = process("child_nodes", raw, &req, 30, 2);
        assert_eq!(out.candidates, vec!["候选一", "候选二"]);
        assert!(!out.rejected && !out.empty);

        let out = process("child_nodes", raw, &req, 30, 3);
        assert_eq!(out.candidates.len(), 3);

        // 行内出现分隔文本不切分
        let out = process("child_nodes", "提及 <MDGO_SEP> 但一行", &req, 30, 3);
        assert_eq!(out.candidates, vec!["提及 MDGO_SEP 但一行"]);
    }

    #[test]
    fn child_nodes_drop_context_duplicates() {
        let mut req = request();
        req.node_text = "当前节点".to_string();
        req.node_path = vec!["父节点".to_string()];
        req.siblings = vec!["兄弟节点".to_string()];
        req.children = vec!["已有子节点".to_string()];

        let raw = "当前节点\n<MDGO_SEP>\n父节点\n<MDGO_SEP>\n兄弟节点\n<MDGO_SEP>\n已有子节点\n<MDGO_SEP>\n  兄弟节点  \n<MDGO_SEP>\n全新候选";
        let out = process("child_nodes", raw, &req, 30, 3);
        assert_eq!(out.candidates, vec!["全新候选"]);
    }

    #[test]
    fn child_nodes_all_duplicates_marked_rejected() {
        let mut req = request();
        req.siblings = vec!["目标".to_string()];
        let out = process("child_nodes", "目标\n<MDGO_SEP>\n目标", &req, 30, 3);
        assert!(out.candidates.is_empty());
        assert!(out.rejected);
        assert!(!out.empty);
    }

    // ── 空 / 全拒绝 ──

    #[test]
    fn tabs_are_normalized_not_rejected() {
        let req = request();
        let out = run_node_text("一级\t二级", &req, 50);
        assert_eq!(out.candidates, vec!["一级 二级"]);
        assert!(!out.rejected && !out.empty);

        let out = process("child_nodes", "候选一\n\t<MDGO_SEP>\n候选二", &req, 30, 2);
        assert_eq!(out.candidates, vec!["候选一", "候选二"]);
    }

    #[test]
    fn empty_output_is_empty_not_rejected() {
        let req = request();
        for raw in ["", "   ", "\n\n"] {
            let out = run_node_text(raw, &req, 30);
            assert!(out.candidates.is_empty());
            assert!(out.empty);
            assert!(!out.rejected);
        }
    }

    #[test]
    fn all_child_candidates_rejected_marks_rejected() {
        let req = request();
        let raw = "https://example.com\n<MDGO_SEP>\n```\ncode\n```";
        let out = process("child_nodes", raw, &req, 30, 3);
        assert!(out.candidates.is_empty());
        assert!(out.rejected);
        assert!(!out.empty);
    }

    #[test]
    fn partial_rejection_keeps_valid_candidates() {
        let req = request();
        let raw = "有效候选\n<MDGO_SEP>\nhttps://example.com\n<MDGO_SEP>\n另一个有效";
        let out = process("child_nodes", raw, &req, 30, 3);
        assert_eq!(out.candidates, vec!["有效候选", "另一个有效"]);
        assert!(!out.rejected && !out.empty);
    }
}
