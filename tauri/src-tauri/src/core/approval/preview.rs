//! 审批请求的结构化预览（单一职责：把工具参数转换为用户可核对的内容）。
//!
//! 输出只包含审批当次调用实际携带的参数摘要，不额外读取磁盘/外部服务，
//! 避免在审批阶段引入长耗时 I/O 或把未批准的内容泄露到事件通道。
//! 预览有明确行数/字符上限，超出截断并标记 truncated。

use serde_json::{json, Value};

const MAX_PREVIEW_LINES: usize = 160;
const MAX_LINE_CHARS: usize = 240;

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

/// 构建审批预览；未知/无结构化内容的工具返回 `None`，前端回退到 summary/detail。
pub fn build(tool: &str, args: &Value) -> Option<Value> {
    match tool {
        "edit" => {
            let mut b = PreviewBuilder::new("diff");
            let path = str_arg(args, "rel_path");
            meta(&mut b, &format!("文件：{}", if path.is_empty() { "?" } else { path }));
            if let Some(start) = args.get("start_line").and_then(|v| v.as_u64()) {
                let end = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(start);
                meta(&mut b, &format!("行范围：{}–{}", start, end));
            }
            let old = str_arg(args, "old_string");
            let new = str_arg(args, "new_string");
            if !old.is_empty() {
                b.lines("del", old);
            }
            b.lines("add", new);
            Some(b.finish())
        }
        "write" => {
            let mut b = PreviewBuilder::new("diff");
            let path = str_arg(args, "rel_path")
                .is_empty()
                .then(|| str_arg(args, "path"))
                .unwrap_or_else(|| str_arg(args, "rel_path"));
            meta(&mut b, &format!("文件：{}", if path.is_empty() { "?" } else { path }));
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
            let prefix = if tool == "insert_after_heading" { "add" } else { "add" };
            b.lines(prefix, str_arg(args, "content"));
            Some(b.finish())
        }
        "multi_edit" => {
            let mut b = PreviewBuilder::new("diff");
            if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                for (i, e) in edits.iter().enumerate() {
                    meta(
                        &mut b,
                        &format!("—— 编辑 {} · {}", i + 1, str_arg(e, "rel_path")),
                    );
                    let old = str_arg(e, "old_string");
                    if !old.is_empty() {
                        b.lines("del", old);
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
        "remember" | "update_memory" => {
            // 敏感记忆确认必须展示实际写入的最终字段（内容哈希在交互注册表 args_hash）。
            let mut b = PreviewBuilder::new("memory");
            meta(&mut b, "以下内容将写入长期记忆，请核对后确认：");
            meta(&mut b, &format!("标题：{}", str_arg(args, "title")));
            meta(&mut b, "正文：");
            b.lines("context", str_arg(args, "body"));
            for key in ["keywords", "scope", "expires_in_days", "pinned"] {
                if let Some(v) = args.get(key) {
                    if !v.is_null() {
                        meta(&mut b, &format!("{key}：{}", v));
                    }
                }
            }
            Some(b.finish())
        }
        "schedule" => {
            let mut b = PreviewBuilder::new("generic");
            meta(&mut b, &format!("动作：{}", str_arg(args, "action")));
            if let Ok(pretty) = serde_json::to_string_pretty(args) {
                b.lines("context", &pretty);
            }
            Some(b.finish())
        }
        t if t.starts_with("mcp_") || t == "agent_schedule" => {
            let mut b = PreviewBuilder::new("generic");
            meta(&mut b, &format!("工具：{t}"));
            if let Ok(pretty) = serde_json::to_string_pretty(args) {
                b.lines("context", &pretty);
            }
            Some(b.finish())
        }
        _ => None,
    }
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
    fn unknown_tool_returns_none() {
        assert!(build("read", &json!({})).is_none());
    }
}
