//! 内置审批策略(开闭原则:新增工具类型 = 新增实现,不改 Hook/门)。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use serde_json::Value;

use super::{ApprovalPolicy, ApprovalRequest};

/// 策略:edit / delete 等破坏性写操作需要审批；open-ui 的 open_file（打开文件）同样需确认。
///
/// `enabled` 开关便于自动化测试与降级(如无人值守模式)。
pub struct DestructiveWritePolicy {
    enabled: Arc<AtomicBool>,
}

impl DestructiveWritePolicy {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
        }
    }

    /// 动态开关（保留给未来的自动化测试/降级场景，当前无调用方）
    #[allow(dead_code)]
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }
}

impl ApprovalPolicy for DestructiveWritePolicy {
    fn evaluate(&self, tool: &str, args: &Value) -> Option<ApprovalRequest> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        // 新结构工具的参数名是 `path`（`rel_path` 是 edit/write/multi_edit 的名字）。
        // 只认 `rel_path` 会让审批弹窗显示"整节替换 ?（章节：安装）"，用户没法确认改的是哪个文件。
        let rel_path = args
            .get("rel_path")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        match tool {
            "edit" => {
                let old_len = args
                    .get("old_string")
                    .and_then(|v| v.as_str())
                    .map(|s| s.chars().count())
                    .unwrap_or(0);
                let new_len = args
                    .get("new_string")
                    .and_then(|v| v.as_str())
                    .map(|s| s.chars().count())
                    .unwrap_or(0);
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: args.clone(),
                    summary: format!(
                        "编辑文件 {rel_path}(替换 {old_len} 字符 → {new_len} 字符)"
                    ),
                    detail: "内容替换不可撤销,请确认这是预期修改".to_string(),
                })
            }
            "delete" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("删除文件 {rel_path}(不可恢复)"),
                detail: "删除操作不可恢复,已删除内容无法通过本应用找回".to_string(),
            }),
            "move" => {
                let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("?");
                let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("?");
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: args.clone(),
                    summary: format!("移动/重命名文件 {from} -> {to}"),
                    detail: if args.get("overwrite").and_then(|v| v.as_bool()).unwrap_or(false) {
                        "目标已存在时将被覆盖，且原路径会消失，请确认".to_string()
                    } else {
                        "文件路径将被改变，请确认目标路径".to_string()
                    },
                })
            }
            "copy" => {
                let from = args.get("from").and_then(|v| v.as_str()).unwrap_or("?");
                let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("?");
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: args.clone(),
                    summary: format!("复制文件 {from} -> {to}"),
                    detail: if args.get("overwrite").and_then(|v| v.as_bool()).unwrap_or(false) {
                        "目标已存在时将被覆盖，请确认".to_string()
                    } else {
                        "将在知识库内创建一份文件副本".to_string()
                    },
                })
            }
            "mkdir" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("创建目录 {rel_path}"),
                detail: "将在知识库内创建目录（父目录不存在时一并创建）".to_string(),
            }),
            "rmdir" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("删除空目录 {rel_path}"),
                detail: "仅允许删除空目录，不可恢复".to_string(),
            }),
            // 大文档结构写工具（按章节/补丁改写）：与 edit/write 同等风险，必须确认
            "replace_section" | "insert_after_heading" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!(
                    "{} {rel_path}（章节：{}）",
                    if tool == "replace_section" { "整节替换" } else { "插入内容到" },
                    args.get("heading").and_then(|v| v.as_str()).unwrap_or("?")
                ),
                detail: "章节级改写会直接覆盖原有正文且不可撤销,请确认这是预期修改".to_string(),
            }),
            "apply_patch" => {
                let patch = args.get("patch").and_then(|v| v.as_str()).unwrap_or("");
                let lines = patch.lines().count();
                // 补丁可能一次改多个文件：必须把目标文件列出来，否则用户只能"盲批"
                let mut files: Vec<String> = Vec::new();
                for l in patch.lines() {
                    if let Some(rest) = l.strip_prefix("+++ ") {
                        let p = rest.split_whitespace().next().unwrap_or("");
                        let p = p.trim_start_matches("b/");
                        if !p.is_empty() && p != "/dev/null" && !files.iter().any(|f| f == p) {
                            files.push(p.to_string());
                        }
                    }
                }
                let file_hint = if files.is_empty() {
                    String::new()
                } else {
                    let shown = files.iter().take(3).cloned().collect::<Vec<_>>().join("、");
                    let more = files.len().saturating_sub(3);
                    if more > 0 {
                        format!("，文件：{shown} 等 {} 个", files.len())
                    } else {
                        format!("，文件：{shown}")
                    }
                };
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: args.clone(),
                    summary: format!("应用补丁（{lines} 行 unified diff{file_hint}）"),
                    detail: "补丁会同时修改补丁内的多个文件且不可撤销,请确认".to_string(),
                })
            }
            "mail_send" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!(
                    "发送邮件到 {}（主题：{}）",
                    args.get("to").and_then(|v| v.as_str()).unwrap_or("?"),
                    args.get("subject").and_then(|v| v.as_str()).unwrap_or("?")
                ),
                detail: "发送后不可撤回，请确认收件人、主题与正文。".to_string(),
            }),
            "mail_save_to_kb" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!(
                    "沉淀邮件到知识库（{}）",
                    args.get("file_name").and_then(|v| v.as_str()).unwrap_or("?")
                ),
                detail: "将写入 Markdown 文件并建立邮件关联。".to_string(),
            }),
            "write" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("写入/覆盖文件 {rel_path}"),
                detail: "创建新文件或整体覆盖已有文件,覆盖内容不可撤销,请确认".to_string(),
            }),
            "multi_edit" => {
                let edits_arr = args.get("edits").and_then(|v| v.as_array());
                let count = edits_arr.map(|a| a.len()).unwrap_or(0);
                // 摘要列出前几条目标路径，便于用户确认
                let paths: Vec<String> = edits_arr
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| e.get("rel_path").and_then(|v| v.as_str()).map(|s| s.to_string()))
                            .take(3)
                            .collect()
                    })
                    .unwrap_or_default();
                let path_hint = if paths.is_empty() {
                    String::new()
                } else if count > 3 {
                    format!("（如 {} 等，共 {count} 个文件）", paths.join("、"))
                } else {
                    format!("（{}）", paths.join("、"))
                };
                Some(ApprovalRequest {
                    tool: tool.to_string(),
                    args: args.clone(),
                    summary: format!("批量编辑 {count} 个文件{path_hint}"),
                    detail: "批量替换多个文件,全部通过校验后一次性写入,请确认".to_string(),
                })
            }
            "git_commit" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: "Git 提交（commit）".to_string(),
                detail: "将暂存区改动提交为一次 commit,会修改仓库历史,请确认".to_string(),
            }),
            "git_checkout" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: "Git 恢复文件（checkout）".to_string(),
                detail: "将工作区文件恢复到 HEAD,未提交的修改会丢失且不可恢复,请确认".to_string(),
            }),
            // MCP 工具通配：外部服务器实现，可执行任意逻辑（读写文件/执行命令/网络访问），
            // 默认需确认（对齐 Claude Code 对 MCP 工具的默认 prompt 权限）；如需免确认，
            // 可在审批策略配置（approval.yaml）中为该工具添加 allow 规则。
            t if t.starts_with("mcp_") => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("调用 MCP 工具 {t}"),
                detail: "MCP 工具由外部服务器实现，可执行服务器侧任意逻辑（读写文件、执行命令、网络访问等）。请确认这是预期调用；如需免确认，可在审批策略配置（approval.yaml）中为该工具添加 allow 规则。".to_string(),
            }),
            // open-ui 的 open_file：打开文件前需用户确认（对齐 delete/write 的确认语义，
            // 防止模型未经确认打开用户未预期的文件）；open_page（跳转页面/视图）无需确认。
            "open-ui" => {
                if args.get("action").and_then(|v| v.as_str()) == Some("open_file") {
                    let rel = args.get("relativePath").and_then(|v| v.as_str()).unwrap_or("?");
                    Some(ApprovalRequest {
                        tool: tool.to_string(),
                        args: args.clone(),
                        summary: format!("打开文件 {rel}"),
                        detail: "将在系统中打开该文件预览。请确认这是预期要打开的文件。".to_string(),
                    })
                } else {
                    None
                }
            }
            "agent_schedule" => {
                let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(action, "list" | "get" | "runs" | "run_detail") {
                    None
                } else {
                    let verb = match action {
                        "create" => "创建",
                        "update" => "修改",
                        "remove" => "删除",
                        "set_enabled" => "启停",
                        "run_now" => "立即执行",
                        "retry" => "重试",
                        _ => "操作",
                    };
                    Some(ApprovalRequest {
                        tool: tool.to_string(),
                        args: args.clone(),
                        summary: format!(
                            "{}定时 Agent 任务{}",
                            verb,
                            args.get("name")
                                .and_then(|v| v.as_str())
                                .map(|s| format!("「{s}」"))
                                .unwrap_or_default()
                        ),
                        detail: "将修改当前知识库的定时 Agent 任务配置或立即触发运行。".to_string(),
                    })
                }
            }
            _ => None,
        }
    }
}

// ─────────────────────────── 配置驱动策略（P2-19） ───────────────────────────

/// 一条审批规则（YAML 配置）。
///
/// ```yaml
/// - tool: edit
///   action: deny      # allow 直接放行 | ask 需确认 | deny 直接禁止
/// - tool: "*"
///   action: ask
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct ApprovalRule {
    /// 工具名；`*` 匹配全部工具
    pub tool: String,
    /// `allow` 直接放行（短路默认策略）| `ask` 走用户确认 | `deny` 直接禁止
    pub action: String,
}

/// 默认审批策略配置文件：`%APPDATA%/com.mdgo/approval.yaml`。
pub fn default_rules_path() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    #[cfg(target_os = "macos")]
    let base =
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()))
            .join("Library")
            .join("Application Support");
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let base =
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()))
            .join(".local")
            .join("share");
    base.join("com.mdgo").join("approval.yaml")
}

/// 从 YAML 加载审批规则（文件不存在 → 空集；解析失败 → Err）。
pub fn load_approval_rules(path: &std::path::Path) -> Result<Vec<ApprovalRule>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读取审批规则配置失败: {}", e))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let rules: Vec<ApprovalRule> =
        serde_yaml::from_str(&raw).map_err(|e| format!("审批规则配置 YAML 解析失败: {}", e))?;
    let mut validated = Vec::with_capacity(rules.len());
    for rule in rules {
        let tool = rule.tool.trim();
        if tool.is_empty() {
            return Err("审批规则存在空的 tool".to_string());
        }
        let action = rule.action.trim().to_ascii_lowercase();
        if !matches!(action.as_str(), "allow" | "ask" | "deny") {
            return Err(format!(
                "审批规则 `{tool}` 的 action `{}` 非法（仅支持 allow / ask / deny）",
                rule.action
            ));
        }
        validated.push(ApprovalRule {
            tool: tool.to_string(),
            action,
        });
    }
    Ok(validated)
}

/// 配置驱动审批策略：按规则表给出 allow / ask / deny 判定。
///
/// - `allow` 规则：`allow()` 命中并短路其余策略（覆盖默认 DestructiveWritePolicy）
/// - `deny` 规则：`deny()` 返回原因，gate 直接拒绝（不弹窗）
/// - `ask` 规则：`evaluate()` 返回通用确认请求
/// 规则按表顺序首个匹配者生效。
#[derive(Debug, Clone)]
pub struct ConfigApprovalPolicy {
    rules: Vec<ApprovalRule>,
}

impl ConfigApprovalPolicy {
    pub fn new(rules: Vec<ApprovalRule>) -> Self {
        Self { rules }
    }

    fn first_match<'a>(&'a self, tool: &str) -> Option<&'a ApprovalRule> {
        self.rules.iter().find(|r| r.tool == "*" || r.tool == tool)
    }
}

impl ApprovalPolicy for ConfigApprovalPolicy {
    fn evaluate(&self, tool: &str, args: &Value) -> Option<ApprovalRequest> {
        match self.first_match(tool) {
            Some(rule) if rule.action == "ask" => Some(ApprovalRequest {
                tool: tool.to_string(),
                args: args.clone(),
                summary: format!("工具「{tool}」需要确认后执行"),
                detail: "该操作由审批规则配置为需用户确认".to_string(),
            }),
            _ => None,
        }
    }

    fn allow(&self, tool: &str, _args: &Value) -> bool {
        matches!(
            self.first_match(tool),
            Some(rule) if rule.action == "allow"
        )
    }

    fn deny(&self, tool: &str, _args: &Value) -> Option<String> {
        match self.first_match(tool) {
            Some(rule) if rule.action == "deny" => {
                Some(format!("工具「{tool}」已被审批策略禁止（action=deny）"))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::approval::ApprovalPolicy;
    use serde_json::json;

    fn rules_yaml() -> &'static str {
        r#"
- tool: edit
  action: allow
- tool: delete
  action: deny
- tool: pomodoro
  action: ask
"#
    }

    #[test]
    fn load_rules_parses_yaml() {
        use std::io::Write;
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("approval_test_{}.yaml", uuid::Uuid::new_v4()));
        let mut f = std::fs::File::create(&tmp).unwrap();
        f.write_all(rules_yaml().as_bytes()).unwrap();
        let rules = load_approval_rules(&tmp).expect("YAML 应可解析");
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[1].action, "deny");
        assert!(
            load_approval_rules(&std::path::Path::new("C:/nonexistent_approval.yaml"))
                .unwrap()
                .is_empty()
        );
        std::fs::remove_file(&tmp).ok();
    }

    #[test]
    fn config_policy_routes_by_action() {
        let rules = load_approval_rules_for_test();
        let policy = ConfigApprovalPolicy::new(rules);
        let args = json!({"rel_path": "a.md"});
        // allow：短路放行
        assert!(policy.allow("edit", &args));
        assert!(policy.deny("edit", &args).is_none());
        assert!(policy.evaluate("edit", &args).is_none());
        // deny：直接拒绝（不弹窗）
        assert!(policy.deny("delete", &args).is_some());
        // ask：走用户确认
        assert!(policy.evaluate("pomodoro", &json!({})).is_some());
        // 未配置工具：全部 None（交给默认策略）
        assert!(!policy.allow("read", &args));
        assert!(policy.deny("read", &args).is_none());
        assert!(policy.evaluate("read", &args).is_none());
    }

    #[test]
    fn destructive_policy_asks_for_open_file_but_not_open_page() {
        let policy = DestructiveWritePolicy::new(true);
        // open_file：打开文件需用户确认，摘要含目标路径
        let req = policy.evaluate(
            "open-ui",
            &json!({"action": "open_file", "relativePath": "notes/plan.md"}),
        );
        let req = req.expect("open_file 应触发审批");
        assert!(req.summary.contains("notes/plan.md"));
        assert!(req.summary.contains("打开文件"));
        // open_page：跳转页面无需确认（放行）
        assert!(
            policy
                .evaluate(
                    "open-ui",
                    &json!({"action": "open_page", "page": "calendar"})
                )
                .is_none()
        );
        // 开关关闭时不弹
        let off = DestructiveWritePolicy::new(false);
        assert!(
            off.evaluate(
                "open-ui",
                &json!({"action": "open_file", "relativePath": "a.md"})
            )
            .is_none()
        );
    }

    fn load_approval_rules_for_test() -> Vec<ApprovalRule> {
        use std::io::Write;
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("approval_test2_{}.yaml", uuid::Uuid::new_v4()));
        let mut f = std::fs::File::create(&tmp).unwrap();
        f.write_all(rules_yaml().as_bytes()).unwrap();
        let rules = load_approval_rules(&tmp).unwrap();
        std::fs::remove_file(&tmp).ok();
        rules
    }
}
