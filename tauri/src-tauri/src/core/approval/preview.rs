//! 审批请求的结构化预览（单一职责：把工具参数转换为用户可核对的内容）。
//!
//! D-10：审批 UI 需要“真实 diff/目标信息”，因此对文件类工具读取知识库根目录下
//! 当前文件内容、大小与修改时间，并展示旧内容/新内容/覆盖提示；对 Git 工具读取
//! 暂存区或目标路径列表。读取范围仅限 `_mdgo_dir` 注入的可读根目录，拒绝绝对
//! 路径、`..` 与 `.mdgo` 内部数据；所有输出有明确行数/字符上限，超出标记 truncated。
//! 未声明/外部/MCP 工具返回通用 JSON 预览（隐藏 `_mdgo_dir` 内部参数）。

use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

const MAX_PREVIEW_LINES: usize = 160;
const MAX_LINE_CHARS: usize = 240;
/// 读取旧内容的最大字节数；超过则只显示元数据，避免审批阶段把超大文件读入内存。
const MAX_READ_BYTES: u64 = 1024 * 1024;
/// 旧内容最多展示行数（给新内容预留空间）。
const MAX_OLD_LINES: usize = 60;

struct PreviewBuilder {
    kind: &'static str,
    lines: Vec<Value>,
    additions: usize,
    deletions: usize,
    truncated: bool,
}

impl PreviewBuilder {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            lines: Vec::new(),
            additions: 0,
            deletions: 0,
            truncated: false,
        }
    }

    fn push(&mut self, kind: &str, text: &str) {
        if self.lines.len() >= MAX_PREVIEW_LINES {
            self.truncated = true;
            return;
        }
        let text: String = if text.chars().count() > MAX_LINE_CHARS {
            let head: String = text.chars().take(MAX_LINE_CHARS).collect();
            self.truncated = true;
            format!("{head}…")
        } else {
            text.to_string()
        };
        if kind == "add" {
            self.additions += 1;
        } else if kind == "del" {
            self.deletions += 1;
        }
        self.lines.push(json!({ "kind": kind, "text": text }));
    }

    fn lines(&mut self, kind: &str, text: &str) {
        for l in text.lines() {
            self.push(kind, l);
        }
        if text.is_empty() {
            self.push(kind, "");
        }
    }

    /// 展示最多 `max_lines` 行；超出时标记 truncated 并插入省略提示，避免旧内容
    /// 占满整个预览导致新内容不可见。
    fn lines_capped(&mut self, kind: &str, text: &str, max_lines: usize) {
        let mut count = 0usize;
        for l in text.lines() {
            if count >= max_lines {
                self.truncated = true;
                self.push("meta", "……（旧内容过长，已截断）");
                return;
            }
            self.push(kind, l);
            count += 1;
        }
        if text.is_empty() {
            self.push(kind, "");
        }
    }

    fn finish(self) -> Value {
        json!({
            "kind": self.kind,
            "lines": self.lines,
            "truncated": self.truncated,
            "additions": self.additions,
            "deletions": self.deletions,
        })
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn meta(b: &mut PreviewBuilder, text: &str) {
    b.push("meta", text);
}

/// 去掉内部注入参数（如 `_mdgo_dir`），避免展示无意义的内部路径。
fn visible_args(args: &Value) -> Value {
    match args {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k.starts_with('_') && k == "_mdgo_dir" {
                    continue;
                }
                out.insert(k.clone(), visible_args(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(visible_args).collect()),
        other => other.clone(),
    }
}

/// 解析审批时的知识库根目录（由 ApprovalHook 注入）。
fn root_dir(args: &Value) -> Option<PathBuf> {
    let root = str_arg(args, "_mdgo_dir").trim();
    if root.is_empty() {
        return None;
    }
    std::fs::canonicalize(root).ok()
}

/// 把相对路径安全地解析到根目录内：拒绝绝对路径、`..`、以及 `.mdgo` 内部数据。
fn resolve_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim();
    if rel.is_empty() {
        return None;
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return None;
    }
    for c in p.components() {
        match c {
            Component::Normal(seg) => {
                if seg == ".mdgo" {
                    return None;
                }
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    let full = root.join(p);
    // 若目标已存在，规范路径必须仍在根内（防符号链接逃逸）。
    if let Ok(canon) = std::fs::canonicalize(&full) {
        if !canon.starts_with(root) {
            return None;
        }
        return Some(canon);
    }
    Some(full)
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn human_mtime(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| {
            let secs = d.as_secs() as i64;
            chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .unwrap_or_else(|| format!("{secs}（Unix 秒）"))
        })
        .unwrap_or_else(|| "未知".to_string())
}

/** 目标文件状态描述与可读旧内容。 */
struct FileSnapshot {
    meta_text: String,
    exists: bool,
    content: Option<String>,
}

fn snapshot_file(root: Option<&Path>, rel: &str) -> FileSnapshot {
    let Some(root) = root else {
        return FileSnapshot {
            meta_text: "无法读取目标文件（缺少审批上下文根目录）".to_string(),
            exists: false,
            content: None,
        };
    };
    let Some(path) = resolve_path(root, rel) else {
        return FileSnapshot {
            meta_text: "目标路径不在允许的知识库目录内（或指向 .mdgo 内部数据）".to_string(),
            exists: false,
            content: None,
        };
    };
    match std::fs::metadata(&path) {
        Err(_) => FileSnapshot {
            meta_text: "目标文件不存在（将新建）".to_string(),
            exists: false,
            content: None,
        },
        Ok(meta) if meta.is_dir() => FileSnapshot {
            meta_text: "目标是目录，不是文件".to_string(),
            exists: true,
            content: None,
        },
        Ok(meta) => {
            let mut meta_text = format!(
                "当前文件：{}，修改时间：{}",
                human_size(meta.len()),
                human_mtime(&meta)
            );
            let mut content = None;
            if meta.len() <= MAX_READ_BYTES {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    content = Some(text);
                } else {
                    meta_text.push_str("；非文本或无法读取，不展示旧内容");
                }
            } else {
                meta_text.push_str("；超过 1 MB，不展示旧内容");
            }
            FileSnapshot {
                meta_text,
                exists: true,
                content,
            }
        }
    }
}

/// 提取 Markdown 标题文本（去掉前导 # 与空白）。
fn heading_text(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('#') {
        return None;
    }
    let rest = trimmed.trim_start_matches('#').trim();
    if rest.is_empty() {
        // "###" 空标题也视为标题
        return Some(String::new());
    }
    Some(rest.to_string())
}

fn normalize_heading(heading: &str) -> String {
    heading.trim().trim_start_matches('#').trim().to_string()
}

/// 找到标题对应章节的行范围（含标题行；结束于下一个任意级别标题之前）。
fn find_section(text: &str, heading: &str) -> Option<(usize, usize)> {
    let target = normalize_heading(heading);
    if target.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| heading_text(l).as_deref() == Some(target.as_str()))?;
    let mut end = lines.len();
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        if heading_text(l).is_some() {
            end = i;
            break;
        }
    }
    Some((start, end))
}

fn first_heading_line(text: &str, heading: &str) -> Option<String> {
    let target = normalize_heading(heading);
    text.lines()
        .find(|l| heading_text(l).as_deref() == Some(target.as_str()))
        .map(|s| s.to_string())
}

fn block_lines(text: &str, start: usize, end: usize) -> String {
    text.lines()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 读取 Git 暂存区文件列表（`git diff --cached --name-status`），失败时返回错误文本。
fn git_staged_summary(root: &Path) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--cached", "--name-status"])
        .output()
        .map_err(|e| format!("无法执行 git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 读取指定路径的 Git 工作区状态（`git status --short -- <paths>`）。
fn git_status_for(root: &Path, paths: &[String]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--short", "--"])
        .args(paths)
        .output()
        .map_err(|e| format!("无法执行 git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 构建审批预览。
pub fn build(tool: &str, args: &Value) -> Option<Value> {
    let root = root_dir(args);
    match tool {
        "edit" | "doc_edit" => {
            let mut b = PreviewBuilder::new("diff");
            let path = str_arg(args, "rel_path");
            meta(&mut b, &format!("文件：{}", if path.is_empty() { "?" } else { path }));
            let snap = snapshot_file(root.as_deref(), path);
            meta(&mut b, &snap.meta_text);
            if let Some(start) = args.get("start_line").and_then(|v| v.as_u64()) {
                let end = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(start);
                meta(&mut b, &format!("行范围：{}–{}", start, end));
                if let Some(content) = rest_opt(&snap.content) {
                    let old_lines: Vec<&str> = content.lines().collect();
                    let from = start.saturating_sub(1) as usize;
                    let to = end as usize;
                    let old: String = old_lines
                        .iter()
                        .skip(from)
                        .take(to.saturating_sub(from))
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n");
                    meta(&mut b, "—— 当前行区间内容（将被替换）——");
                    b.lines_capped("del", &old, MAX_OLD_LINES);
                }
            } else {
                let old = str_arg(args, "old_string");
                if !old.is_empty() {
                    meta(&mut b, "—— 匹配到的原文（将被替换）——");
                    if old.contains('…') {
                        // 省略锚点：展示首尾锚点，提示实际替换范围以文件为准
                        meta(&mut b, "旧文本使用省略锚点，实际替换范围可能包含中间内容");
                        b.lines_capped("del", old, MAX_OLD_LINES);
                    } else {
                        let matched = snap
                            .content
                            .as_deref()
                            .and_then(|c| text_contains(c, old));
                        if let Some(matched) = matched {
                            b.lines_capped("del", &matched, MAX_OLD_LINES);
                        } else {
                            if snap.exists {
                                meta(&mut b, "未在当前文件中找到该原文（执行时可能失败或内容已变化）");
                            }
                            b.lines_capped("del", old, MAX_OLD_LINES);
                        }
                    }
                }
            }
            meta(&mut b, "—— 写入后的新内容 ——");
            b.lines("add", str_arg(args, "new_string"));
            Some(b.finish())
        }
        "write" => {
            let mut b = PreviewBuilder::new("diff");
            let path = if str_arg(args, "rel_path").is_empty() {
                str_arg(args, "path")
            } else {
                str_arg(args, "rel_path")
            };
            meta(&mut b, &format!("文件：{}", if path.is_empty() { "?" } else { path }));
            let snap = snapshot_file(root.as_deref(), path);
            if snap.exists {
                meta(&mut b, "覆盖已有文件（整体覆盖，原内容将丢失，不可撤销）");
            }
            meta(&mut b, &snap.meta_text);
            if let Some(content) = rest_opt(&snap.content) {
                meta(&mut b, "—— 当前内容（将被整体覆盖）——");
                b.lines_capped("del", content, MAX_OLD_LINES);
            }
            meta(&mut b, "—— 写入后的完整新内容 ——");
            b.lines("add", str_arg(args, "content"));
            Some(b.finish())
        }
        "replace_section" | "insert_after_heading" => {
            let mut b = PreviewBuilder::new("diff");
            let path = str_arg(args, "path");
            let heading = str_arg(args, "heading");
            meta(
                &mut b,
                &format!(
                    "文件：{} · 标题：{}",
                    if path.is_empty() { "?" } else { path },
                    if heading.is_empty() { "?" } else { heading }
                ),
            );
            let snap = snapshot_file(root.as_deref(), path);
            meta(&mut b, &snap.meta_text);
            if let Some(content) = rest_opt(&snap.content) {
                match find_section(content, heading) {
                    Some((start, end)) => {
                        if tool == "replace_section" {
                            meta(&mut b, "—— 将被替换的原章节（含标题行）——");
                            b.lines_capped(
                                "del",
                                &block_lines(content, start, end),
                                MAX_OLD_LINES,
                            );
                        } else {
                            meta(&mut b, "—— 插入位置（标题行及后续内容）——");
                            b.lines_capped(
                                "context",
                                &block_lines(content, start, (start + 6).min(end)),
                                MAX_OLD_LINES,
                            );
                        }
                    }
                    None => {
                        meta(&mut b, "未找到该标题对应的章节（执行时可能失败）");
                        if let Some(line) = first_heading_line(content, heading) {
                            b.push("context", &line);
                        }
                    }
                }
            }
            meta(&mut b, "—— 将写入的新章节/内容 ——");
            b.lines("add", str_arg(args, "content"));
            Some(b.finish())
        }
        "multi_edit" => {
            let mut b = PreviewBuilder::new("diff");
            if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                for (i, e) in edits.iter().enumerate() {
                    let rel = str_arg(e, "rel_path");
                    meta(&mut b, &format!("—— 编辑 {} · {}", i + 1, rel));
                    let snap = snapshot_file(root.as_deref(), rel);
                    meta(&mut b, &snap.meta_text);
                    let old = str_arg(e, "old_string");
                    if !old.is_empty() {
                        let matched = snap.content.as_deref().and_then(|c| text_contains(c, old));
                        if let Some(matched) = matched {
                            b.lines_capped("del", &matched, MAX_OLD_LINES);
                        } else {
                            b.lines_capped("del", old, MAX_OLD_LINES);
                        }
                    }
                    b.lines("add", str_arg(e, "new_string"));
                }
            }
            Some(b.finish())
        }
        "apply_patch" => {
            let mut b = PreviewBuilder::new("diff");
            for line in str_arg(args, "patch").lines() {
                if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                    b.push("meta", line);
                } else if line.starts_with('+') {
                    b.push("add", &line[1..]);
                } else if line.starts_with('-') {
                    b.push("del", &line[1..]);
                } else {
                    b.push("context", line);
                }
            }
            // 目标文件是否存在/将被新建
            if let Some(root) = root.as_deref() {
                let mut files: Vec<String> = Vec::new();
                for line in str_arg(args, "patch").lines() {
                    if let Some(rest) = line.strip_prefix("+++ ") {
                        let p = rest
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .trim_start_matches("b/");
                        if !p.is_empty() && p != "/dev/null" && !files.iter().any(|x| x == p) {
                            files.push(p.to_string());
                        }
                    }
                }
                for f in files {
                    let snap = snapshot_file(Some(root), &f);
                    meta(&mut b, &format!("目标 {f}：{}", snap.meta_text));
                }
            }
            Some(b.finish())
        }
        "delete" => {
            let mut b = PreviewBuilder::new("diff");
            let path = str_arg(args, "rel_path");
            meta(&mut b, &format!("将删除文件：{}", if path.is_empty() { "?" } else { path }));
            let snap = snapshot_file(root.as_deref(), path);
            if snap.exists {
                meta(&mut b, &snap.meta_text);
                if let Some(content) = rest_opt(&snap.content) {
                    meta(&mut b, "—— 将被删除的内容（不可恢复）——");
                    b.lines_capped("del", content, MAX_OLD_LINES);
                }
            } else {
                meta(&mut b, &snap.meta_text);
            }
            Some(b.finish())
        }
        "forget" => {
            let mut b = PreviewBuilder::new("memory");
            meta(&mut b, "将删除长期记忆（不可恢复）：");
            meta(&mut b, &format!("id：{}", str_arg(args, "id")));
            Some(b.finish())
        }
        "write_memory" | "remember" | "update_memory" => {
            // 敏感记忆确认必须展示实际写入的最终字段（内容哈希在交互注册表 args_hash）。
            let mut b = PreviewBuilder::new("memory");
            meta(&mut b, "以下内容将写入长期记忆，请核对后确认：");
            if tool == "update_memory" {
                meta(&mut b, &format!("id：{}", str_arg(args, "id")));
            }
            meta(&mut b, &format!("标题：{}", str_arg(args, "title")));
            meta(&mut b, "正文：");
            b.lines("context", str_arg(args, "body"));
            for key in [
                "keywords",
                "scope",
                "kind",
                "pinned",
                "expires_in_days",
                "expires_at",
            ] {
                if let Some(v) = args.get(key) {
                    if !v.is_null() {
                        meta(&mut b, &format!("{key}：{}", v));
                    }
                }
            }
            Some(b.finish())
        }
        "mail_send" | "mail_save_draft" => {
            let mut b = PreviewBuilder::new("email");
            meta(&mut b, &format!("收件人：{}", str_arg(args, "to")));
            if !str_arg(args, "cc").is_empty() {
                meta(&mut b, &format!("抄送：{}", str_arg(args, "cc")));
            }
            meta(&mut b, &format!("主题：{}", str_arg(args, "subject")));
            meta(&mut b, "—— 正文 ——");
            b.lines("context", str_arg(args, "body"));
            Some(b.finish())
        }
        "mail_save_to_kb" => {
            let mut b = PreviewBuilder::new("diff");
            let target_dir = {
                let d = str_arg(args, "target_dir").trim().trim_matches(['/', '\\']);
                if d.is_empty() {
                    "邮件沉淀".to_string()
                } else {
                    d.to_string()
                }
            };
            let file_name = str_arg(args, "file_name").trim();
            let name = if file_name.is_empty() {
                "?".to_string()
            } else if file_name.to_ascii_lowercase().ends_with(".md") {
                file_name.to_string()
            } else {
                format!("{file_name}.md")
            };
            let rel = format!("{target_dir}/{name}");
            meta(&mut b, &format!("目标文件：{rel}"));
            meta(&mut b, &format!("来源邮件 Message-ID：{}", str_arg(args, "message_id")));
            let snap = snapshot_file(root.as_deref(), &rel);
            if snap.exists {
                meta(&mut b, &snap.meta_text);
                meta(&mut b, "目标已存在：写入将覆盖原文件（原内容将丢失）");
                if let Some(content) = rest_opt(&snap.content) {
                    meta(&mut b, "—— 当前内容（将被覆盖）——");
                    b.lines_capped("del", content, MAX_OLD_LINES);
                }
            } else {
                meta(&mut b, &snap.meta_text);
            }
            meta(&mut b, "—— 将写入的知识库 Markdown 内容 ——");
            b.lines("add", str_arg(args, "content"));
            Some(b.finish())
        }
        "git_commit" => {
            let mut b = PreviewBuilder::new("generic");
            meta(&mut b, &format!("提交信息：{}", str_arg(args, "message")));
            meta(&mut b, "—— 暂存区文件（git diff --cached --name-status）——");
            match root.as_deref().map(git_staged_summary) {
                Some(Ok(out)) if !out.trim().is_empty() => b.lines_capped("context", out.trim_end(), MAX_OLD_LINES),
                Some(Ok(_)) => meta(&mut b, "暂存区当前为空（执行时可能没有可提交改动）"),
                Some(Err(e)) => meta(&mut b, &format!("无法读取暂存区：{}", e.chars().take(200).collect::<String>())),
                None => meta(&mut b, "无法读取暂存区（缺少审批上下文根目录）"),
            }
            Some(b.finish())
        }
        "git_checkout" => {
            let mut b = PreviewBuilder::new("generic");
            let paths: Vec<String> = args
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            meta(&mut b, "将把以下文件恢复到 Git HEAD（未提交修改将丢失，不可恢复）：");
            for p in &paths {
                b.push("del", p);
            }
            if paths.is_empty() {
                meta(&mut b, "（未提供 paths）");
            }
            if let Some(root) = root.as_deref() {
                match git_status_for(root, &paths) {
                    Ok(out) if !out.trim().is_empty() => {
                        meta(&mut b, "—— 当前工作区状态 ——");
                        b.lines_capped("context", out.trim_end(), MAX_OLD_LINES);
                    }
                    Ok(_) => {}
                    Err(e) => meta(&mut b, &format!("无法读取工作区状态：{}", e.chars().take(200).collect::<String>())),
                }
            }
            Some(b.finish())
        }
        // 未知/外部/MCP/agent_schedule 工具：通用参数 JSON 预览（隐藏内部参数）。
        _ => {
            let mut b = PreviewBuilder::new("generic");
            meta(&mut b, &format!("工具：{tool}"));
            if let Ok(pretty) = serde_json::to_string_pretty(&visible_args(args)) {
                b.lines("context", &pretty);
            }
            Some(b.finish())
        }
    }
}

fn rest_opt(content: &Option<String>) -> Option<&str> {
    content.as_deref()
}

/// 在文件内容中尝试定位 `old_string`；若含省略锚点则返回 None（由调用方退化展示）。
fn text_contains(content: &str, old: &str) -> Option<String> {
    if old.is_empty() {
        return None;
    }
    if content.contains(old) {
        return Some(old.to_string());
    }
    // 允许 CRLF/行尾空白差异时做宽松比较：按行匹配首行即可展示
    let first = old.lines().next().unwrap_or("");
    if !first.is_empty() && content.lines().any(|l| l.trim_end() == first.trim_end()) {
        return Some(old.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_preview_marks_deleted_and_added_lines() {
        let preview = build(
            "edit",
            &json!({"rel_path": "a.md", "old_string": "old\nline", "new_string": "new"}),
        )
        .expect("edit 应有预览");
        assert_eq!(preview["kind"], "diff");
        assert_eq!(preview["deletions"], 2);
        assert_eq!(preview["additions"], 1);
        let lines = preview["lines"].as_array().unwrap();
        assert!(lines.iter().any(|l| l["kind"] == "del" && l["text"] == "old"));
        assert!(lines.iter().any(|l| l["kind"] == "add" && l["text"] == "new"));
    }

    #[test]
    fn long_write_preview_is_truncated() {
        let content = (0..400).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let preview = build("write", &json!({"rel_path": "a.md", "content": content})).unwrap();
        assert_eq!(preview["truncated"], true);
        assert!(preview["lines"].as_array().unwrap().len() <= MAX_PREVIEW_LINES);
    }

    #[test]
    fn email_preview_shows_recipients_subject_body() {
        let preview = build(
            "mail_send",
            &json!({"to": "a@example.com", "subject": "周报", "body": "正文内容"}),
        )
        .unwrap();
        assert_eq!(preview["kind"], "email");
        let text = preview.to_string();
        assert!(text.contains("a@example.com"));
        assert!(text.contains("周报"));
        assert!(text.contains("正文内容"));
    }

    #[test]
    fn unknown_tool_gets_generic_preview_without_hidden_dir() {
        let preview = build(
            "some_external_tool",
            &json!({"foo": "bar", "_mdgo_dir": "C:/secret/root"}),
        )
        .expect("未知工具应有通用预览");
        assert_eq!(preview["kind"], "generic");
        let text = preview.to_string();
        assert!(text.contains("foo"));
        assert!(text.contains("bar"));
        assert!(!text.contains("_mdgo_dir"));
        assert!(!text.contains("C:/secret/root"));
    }

    #[test]
    fn write_preview_reads_existing_file_and_shows_old_content() {
        let dir = std::env::temp_dir().join(format!("mdgo-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.md");
        std::fs::write(&file, "旧的第一行\n旧的第二行").unwrap();
        let preview = build(
            "write",
            &json!({"rel_path": "notes.md", "content": "全新的内容", "_mdgo_dir": dir.to_string_lossy()}),
        )
        .unwrap();
        let lines = preview["lines"].as_array().unwrap();
        assert!(lines.iter().any(|l| l["kind"] == "del" && l["text"] == "旧的第一行"));
        assert!(lines.iter().any(|l| l["kind"] == "add" && l["text"] == "全新的内容"));
        let text = preview.to_string();
        assert!(text.contains("覆盖已有文件"));
        assert!(!text.contains("_mdgo_dir"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_range_edit_preview_reads_current_lines() {
        let dir = std::env::temp_dir().join(format!("mdgo-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.md");
        std::fs::write(&file, "line1\nold line2\nline3\n").unwrap();
        let preview = build(
            "edit",
            &json!({"rel_path": "doc.md", "start_line": 2, "end_line": 2, "new_string": "new line2", "_mdgo_dir": dir.to_string_lossy()}),
        )
        .unwrap();
        let lines = preview["lines"].as_array().unwrap();
        assert!(lines.iter().any(|l| l["kind"] == "del" && l["text"] == "old line2"));
        assert!(lines.iter().any(|l| l["kind"] == "add" && l["text"] == "new line2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_section_preview_shows_old_section() {
        let dir = std::env::temp_dir().join(format!("mdgo-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.md");
        std::fs::write(&file, "# 标题\n## 安装\n旧安装说明\n## 下一节\n保留内容\n").unwrap();
        let preview = build(
            "replace_section",
            &json!({"path": "doc.md", "heading": "安装", "content": "## 安装\n新说明", "_mdgo_dir": dir.to_string_lossy()}),
        )
        .unwrap();
        let lines = preview["lines"].as_array().unwrap();
        assert!(lines.iter().any(|l| l["kind"] == "del" && l["text"] == "旧安装说明"));
        assert!(!lines.iter().any(|l| l["kind"] == "del" && l["text"] == "保留内容"));
        assert!(lines.iter().any(|l| l["kind"] == "add" && l["text"] == "新说明"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_preview_shows_size_and_mtime() {
        let dir = std::env::temp_dir().join(format!("mdgo-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("gone.md");
        std::fs::write(&file, "内容").unwrap();
        let preview = build(
            "delete",
            &json!({"rel_path": "gone.md", "_mdgo_dir": dir.to_string_lossy()}),
        )
        .unwrap();
        let text = preview.to_string();
        assert!(text.contains("当前文件"));
        assert!(text.contains("修改时间"));
        assert!(text.contains("将被删除的内容"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_is_not_read() {
        let dir = std::env::temp_dir().join(format!("mdgo-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let outside = dir.parent().unwrap().join("mdgo-preview-outside.md");
        std::fs::write(&outside, "secret-content-marker").unwrap();
        let preview = build(
            "delete",
            &json!({"rel_path": "../mdgo-preview-outside.md", "_mdgo_dir": dir.to_string_lossy()}),
        )
        .unwrap();
        let text = preview.to_string();
        assert!(!text.contains("secret-content-marker"));
        assert!(text.contains("不在允许的知识库目录内"));
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_preview_shows_all_final_fields() {
        let preview = build(
            "update_memory",
            &json!({
                "id": "m1", "title": "标题", "body": "正文",
                "keywords": ["k"], "scope": "global", "kind": "preference",
                "pinned": true, "expires_at": 123456, "_mdgo_dir": "C:/x"
            }),
        )
        .unwrap();
        let text = preview.to_string();
        for s in ["kind", "preference", "pinned", "true", "expires_at", "123456", "keywords", "scope"] {
            assert!(text.contains(s), "记忆预览缺少字段 {s}: {text}");
        }
        assert!(!text.contains("_mdgo_dir"));
    }
}
