//! 节点补全 Prompt 构建（纯函数，无 IO/模型依赖）。
//!
//! 两种模式：
//! - `node_text`：在当前节点已输入内容之后续写**同一行**节点标题（用于编辑态灰字）；
//! - `child_nodes`：为当前节点生成若干**子节点标题候选**（多候选用单独一行
//!   `<MDGO_SEP>` 分隔，便于输出层切分）。
//!
//! 所有上下文均来自前端已裁剪的节点快照（父链/兄弟/子节点/备注），不发送整棵树；
//! 空路径/空列表统一渲染为「（无）」，避免模型把空字段误读为真实内容。

use crate::commands::tree_completion::TreeNodeCompletionRequest;

/// 多候选分隔行（与 [`crate::services::tree_output`] 的切分规则保持一致）。
pub const CANDIDATE_SEPARATOR: &str = "<MDGO_SEP>";

/// 空上下文占位符（路径/列表/备注为空时使用）。
const EMPTY_PLACEHOLDER: &str = "（无）";

/// 构建 `(system, user)` Prompt。
///
/// `mode` 由调用方校验（node_text | child_nodes）；未知取值按 `node_text` 处理，
/// 保证纯函数不 panic。
pub fn build(
    mode: &str,
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
) -> (String, String) {
    match mode.trim() {
        "child_nodes" => build_child_nodes_prompt(request, max_chars),
        _ => build_node_text_prompt(request, max_chars),
    }
}

/// 节点文本续写：system 规则 + user 树上下文。
fn build_node_text_prompt(
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
) -> (String, String) {
    let system = format!(
        "你是思维导图/大纲笔记的节点文本续写助手。根据树结构与当前节点已输入内容，生成可直接追加到光标后的节点标题续写文本（单行、简短）。\n规则：\n1. 只输出续写文本本身，不要解释、引号、Markdown；\n2. 不重复当前已输入内容，不重复父节点/兄弟节点标题；\n3. 保持层级语义与粒度，不越级、不跑题；\n4. 保持树内容的语言、术语与语气；\n5. 不编造数据/来源/结论，上下文不足返回空；\n6. 长度不超过 {} 字。",
        max_chars
    );

    let user = format!(
        "编辑界面：{}\n当前层级：第 {} 层\n父节点链：{}\n同级节点：{}\n子节点：{}\n当前已输入：{}\n备注：{}\n语言：{}\n写作风格：{}\n\n请只输出应追加在当前节点文本后的续写内容。",
        surface_label(&request.surface),
        request.node_depth,
        join_path(&request.node_path),
        join_list(&request.siblings),
        join_list(&request.children),
        non_empty_or_placeholder(&request.node_text),
        note_or_placeholder(request.note.as_deref()),
        language_label(request.language.as_deref()),
        style_label(request.style_preference.as_deref()),
    );
    (system, user)
}

/// 子节点候选：system 规则 + user 树上下文（含候选数与分隔说明）。
fn build_child_nodes_prompt(
    request: &TreeNodeCompletionRequest,
    max_chars: usize,
) -> (String, String) {
    let candidate_count = candidate_count(request);
    let system = format!(
        "你是思维导图/大纲笔记的节点文本续写助手。根据树结构与当前节点内容，生成适合作为当前节点子节点的标题候选。\n规则：\n1. 生成 {} 个同级子节点标题候选，用单独一行 {} 分隔；\n2. 每个候选单行显示，长度不超过 {} 字；\n3. 候选之间语义差异化、粒度一致，保持层级语义；\n4. 不重复父节点/已有兄弟节点/已有子节点标题；\n5. 只输出候选标题本身，不要解释、引号、Markdown、编号、项目符号、代码、链接或图片；\n6. 保持树内容的语言、术语与语气；\n7. 不编造数据/来源/结论，上下文不足返回空。",
        candidate_count, CANDIDATE_SEPARATOR, max_chars
    );

    let user = format!(
        "编辑界面：{}\n当前节点文本：{}\n当前层级：第 {} 层\n父节点链：{}\n同级节点：{}\n已有子节点：{}\n备注：{}\n语言：{}\n写作风格：{}\n\n请输出 {} 个候选子节点标题，用 {} 分隔。",
        surface_label(&request.surface),
        non_empty_or_placeholder(&request.node_text),
        request.node_depth,
        join_path(&request.node_path),
        join_list(&request.siblings),
        join_list(&request.children),
        note_or_placeholder(request.note.as_deref()),
        language_label(request.language.as_deref()),
        style_label(request.style_preference.as_deref()),
        candidate_count,
        CANDIDATE_SEPARATOR,
    );
    (system, user)
}

/// 语言偏好 → Prompt 文案（auto/缺省 = 跟随树内容）。
fn language_label(language: Option<&str>) -> &'static str {
    match language.map(str::trim).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("zh") | Some("zh-cn") | Some("chinese") => "中文",
        Some("en") | Some("english") => "英文",
        _ => "跟随树内容（自动）",
    }
}

/// 写作风格 → Prompt 文案（未知/缺省 = 跟随树）。
fn style_label(style: Option<&str>) -> &'static str {
    match style.map(str::trim).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("concise") => "简洁",
        Some("formal") => "正式",
        Some("natural") => "自然",
        _ => "跟随树",
    }
}

/// surface → 中文界面名（未知取值回退为通用名称）。
fn surface_label(surface: &str) -> &'static str {
    let surface = surface.trim();
    if surface.eq_ignore_ascii_case("mindmap") {
        "思维导图"
    } else if surface.eq_ignore_ascii_case("outline") {
        "大纲笔记"
    } else {
        "思维导图/大纲笔记"
    }
}

/// 候选数（与输出层一致的 clamp：缺省 2，范围 1..=3）。
fn candidate_count(request: &TreeNodeCompletionRequest) -> u32 {
    request.candidate_count.unwrap_or(2).clamp(1, 3)
}

/// 父链连接（根 → 父，用 " > " 连接；空则「（无）」）。
fn join_path(path: &[String]) -> String {
    let parts: Vec<&str> = path
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        EMPTY_PLACEHOLDER.to_string()
    } else {
        parts.join(" > ")
    }
}

/// 列表连接（同级/子节点：用「、」连接；空则「（无）」）。
fn join_list(items: &[String]) -> String {
    let parts: Vec<&str> = items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        EMPTY_PLACEHOLDER.to_string()
    } else {
        parts.join("、")
    }
}

/// 文本为空 → 「（无）」。
fn non_empty_or_placeholder(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        EMPTY_PLACEHOLDER.to_string()
    } else {
        text.to_string()
    }
}

/// 备注为空 → 「（无）」。
fn note_or_placeholder(note: Option<&str>) -> String {
    note.map(non_empty_or_placeholder)
        .unwrap_or_else(|| EMPTY_PLACEHOLDER.to_string())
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
            tree_revision: 3,
            node_id: "n1".to_string(),
            node_text: String::new(),
            node_depth: 2,
            node_path: vec![],
            siblings: vec![],
            children: vec![],
            note: None,
            tree_size: 10,
            language: Some("zh-CN".to_string()),
            style_preference: None,
            max_suggestion_length: None,
            candidate_count: None,
        }
    }

    #[test]
    fn node_text_prompt_contains_rules_and_context() {
        let mut req = request();
        req.surface = "mindmap".to_string();
        req.node_text = "项目".to_string();
        req.node_path = vec!["规划".to_string(), "季度".to_string()];
        req.siblings = vec!["背景".to_string(), "目标".to_string()];
        req.children = vec!["范围".to_string()];
        req.note = Some("备注内容".to_string());

        let (system, user) = build("node_text", &req, 30);
        assert!(system.contains("节点文本续写助手"));
        assert!(system.contains("不重复当前已输入内容"));
        assert!(system.contains("不编造数据/来源/结论"));
        assert!(system.contains("长度不超过 30 字"));

        assert!(user.contains("思维导图"));
        assert!(user.contains("当前层级：第 2 层"));
        assert!(user.contains("父节点链：规划 > 季度"));
        assert!(user.contains("同级节点：背景、目标"));
        assert!(user.contains("子节点：范围"));
        assert!(user.contains("当前已输入：项目"));
        assert!(user.contains("备注：备注内容"));
        assert!(user.ends_with("请只输出应追加在当前节点文本后的续写内容。"));
    }

    #[test]
    fn child_nodes_prompt_contains_candidates_and_separator() {
        let mut req = request();
        req.mode = "child_nodes".to_string();
        req.surface = "outline".to_string();
        req.node_text = "第一章".to_string();
        req.candidate_count = Some(3);
        req.node_path = vec!["根".to_string()];
        req.siblings = vec!["前言".to_string()];
        req.children = vec!["1.1".to_string()];
        req.note = Some("".to_string());

        let (system, user) = build("child_nodes", &req, 20);
        assert!(system.contains("生成 3 个同级子节点标题候选"));
        assert!(system.contains("单独一行 <MDGO_SEP> 分隔"));
        assert!(system.contains("长度不超过 20 字"));
        assert!(system.contains("不重复父节点/已有兄弟节点/已有子节点标题"));
        assert!(system.contains("编号、项目符号、代码、链接或图片"));

        assert!(user.contains("大纲笔记"));
        assert!(user.contains("当前节点文本：第一章"));
        assert!(user.contains("父节点链：根"));
        assert!(user.contains("同级节点：前言"));
        assert!(user.contains("已有子节点：1.1"));
        // 空备注 → 占位符
        assert!(user.contains("备注：（无）"));
        assert!(user.ends_with("请输出 3 个候选子节点标题，用 <MDGO_SEP> 分隔。"));
    }

    #[test]
    fn prompt_carries_language_and_style_preferences() {
        let mut req = request();
        req.language = Some("zh-CN".to_string());
        req.style_preference = Some("concise".to_string());
        let (_, user) = build("node_text", &req, 30);
        assert!(user.contains("语言：中文"));
        assert!(user.contains("写作风格：简洁"));

        req.language = None;
        req.style_preference = None;
        let (_, user) = build("node_text", &req, 30);
        assert!(user.contains("语言：跟随树内容（自动）"));
        assert!(user.contains("写作风格：跟随树"));

        req.language = Some("en".to_string());
        req.style_preference = Some("formal".to_string());
        let (_, user) = build("child_nodes", &req, 30);
        assert!(user.contains("语言：英文"));
        assert!(user.contains("写作风格：正式"));
    }

    #[test]
    fn empty_context_uses_placeholder() {
        let req = request();
        let (_, user) = build("node_text", &req, 30);
        assert!(user.contains("父节点链：（无）"));
        assert!(user.contains("同级节点：（无）"));
        assert!(user.contains("子节点：（无）"));
        assert!(user.contains("当前已输入：（无）"));
        assert!(user.contains("备注：（无）"));

        let (_, user) = build("child_nodes", &req, 30);
        assert!(user.contains("父节点链：（无）"));
        assert!(user.contains("已有子节点：（无）"));
    }

    #[test]
    fn candidate_count_is_clamped_in_prompt() {
        let mut req = request();
        req.candidate_count = Some(0);
        let (system, _) = build("child_nodes", &req, 30);
        assert!(system.contains("生成 1 个同级子节点标题候选"));

        req.candidate_count = Some(99);
        let (system, _) = build("child_nodes", &req, 30);
        assert!(system.contains("生成 3 个同级子节点标题候选"));
    }
}
