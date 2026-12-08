//! 检索过滤器（分面下推）。
//!
//! # 职责（SRP）
//! 只描述"用户显式选择的检索约束"，不感知检索实现：
//! - 扩展名白名单（由前端类型分面经宿主桥换算）
//! - 标签（AND 语义，与 `tag:xxx` 查询语法合并）
//! - 目录前缀（相对知识库根目录，正斜杠）
//! - 是否尊重查询意图的类型收窄
//!
//! # 为什么独立成模块
//! 过滤器需要在**召回前**进入 LanceDB `only_if` 与 BM25/符号路的内存过滤，
//! 否则"分面"只能在已返回的候选集内过滤（大库里会误报"没有结果"）。
//! 把它做成值对象，`Indexer` 只消费、不修改，避免检索管线与 UI 状态耦合。

use serde::{Deserialize, Serialize};

/// 检索过滤器。`Default` = 无约束且尊重查询意图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchFilters {
    /// 扩展名白名单（小写、不含前导点）。空 = 不限。
    #[serde(default)]
    pub exts: Vec<String>,
    /// 标签约束（AND 语义）。空 = 不限。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 目录前缀（相对路径，正斜杠，不带前导 `/`）。None = 不限。
    #[serde(default)]
    pub dir_prefix: Option<String>,
    /// 是否尊重查询意图的类型收窄（默认 true）。
    #[serde(default = "default_true")]
    pub respect_intent: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SearchFilters {
    fn default() -> Self {
        Self {
            exts: Vec::new(),
            tags: Vec::new(),
            dir_prefix: None,
            respect_intent: true,
        }
    }
}

/// 单次检索实际生效的过滤条件（回传前端用于"为什么结果是这样"的解释）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedSearchFilters {
    /// `code` / `document` / `outline` / `general`
    pub intent: String,
    /// 生效的扩展名白名单（空 = 不限类型）
    pub exts: Vec<String>,
    /// 生效的标签（AND）
    pub tags: Vec<String>,
    /// 生效的目录前缀
    pub dir_prefix: Option<String>,
    /// 是否实际应用了查询意图的类型收窄
    pub intent_applied: bool,
    /// 是否应用了任意显式过滤
    pub filters_applied: bool,
}

const MAX_EXTS: usize = 64;
const MAX_TAGS: usize = 8;
const MAX_DIR_PREFIX_CHARS: usize = 256;

impl SearchFilters {
    /// 归一化：扩展名小写去点去重、标签去空白去重、目录前缀统一分隔符。
    /// 幂等：`normalized().normalized() == normalized()`。
    pub fn normalized(&self) -> Self {
        let mut exts: Vec<String> = self
            .exts
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .collect();
        exts.sort();
        exts.dedup();
        exts.truncate(MAX_EXTS);

        let mut tags: Vec<String> = self
            .tags
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort_by_key(|t| t.to_lowercase());
        tags.dedup_by_key(|t| t.to_lowercase());
        tags.truncate(MAX_TAGS);

        let dir_prefix = self.dir_prefix.as_deref().and_then(|raw| {
            let p = raw
                .trim()
                .trim_matches('/')
                .trim_matches('\\')
                .replace('\\', "/");
            if p.is_empty() || p.chars().count() > MAX_DIR_PREFIX_CHARS || p.contains("..") {
                None
            } else {
                Some(p)
            }
        });

        Self {
            exts,
            tags,
            dir_prefix,
            respect_intent: self.respect_intent,
        }
    }

    /// 是否没有任何显式约束（`respect_intent=false` 也算一种显式选择）。
    pub fn is_empty(&self) -> bool {
        self.exts.is_empty()
            && self.tags.is_empty()
            && self.dir_prefix.is_none()
            && self.respect_intent
    }

    /// 文件相对路径（`\` 或 `/`）是否落在目录前缀内。
    pub fn matches_dir(&self, doc_name: &str) -> bool {
        let Some(prefix) = self.dir_prefix.as_deref() else {
            return true;
        };
        let normalized = doc_name.replace('\\', "/");
        // 路径边界：`notes/sub` 不能匹配 `notes/subway`
        normalized == prefix || normalized.starts_with(&format!("{}/", prefix))
    }

    /// 兼容空过滤器的匹配（供调用方省略分支）。
    pub fn all(&self) -> bool {
        self.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_is_idempotent_and_lowercases() {
        let f = SearchFilters {
            exts: vec![".RS".into(), " rs ".into(), "md".into(), String::new()],
            tags: vec!["RAG".into(), "rag".into(), " ".into()],
            dir_prefix: Some("/notes\\sub/".into()),
            respect_intent: false,
        };
        let n = f.normalized();
        assert_eq!(n.exts, vec!["md".to_string(), "rs".to_string()]);
        assert_eq!(n.tags, vec!["RAG".to_string()]);
        assert_eq!(n.dir_prefix.as_deref(), Some("notes/sub"));
        assert!(!n.respect_intent);
        assert_eq!(n.normalized(), n, "归一化必须幂等");
    }

    #[test]
    fn empty_filters_report_empty() {
        assert!(SearchFilters::default().is_empty());
        assert!(!SearchFilters { respect_intent: false, ..Default::default() }.is_empty());
        assert!(!SearchFilters { exts: vec!["md".into()], ..Default::default() }.is_empty());
    }

    #[test]
    fn dir_prefix_matches_both_separators() {
        let f = SearchFilters {
            dir_prefix: Some("notes/sub".into()),
            ..Default::default()
        };
        assert!(f.matches_dir("notes/sub/a.md"));
        assert!(f.matches_dir("notes\\sub\\a.md"));
        assert!(!f.matches_dir("notes/other/a.md"));
        assert!(!f.matches_dir("notes/subway/a.md"), "前缀必须带路径边界");
        assert!(SearchFilters::default().matches_dir("any/a.md"));
    }

    #[test]
    fn dir_prefix_rejects_traversal() {
        let f = SearchFilters {
            dir_prefix: Some("../etc".into()),
            ..Default::default()
        };
        assert!(f.normalized().dir_prefix.is_none(), "`..` 不可作为前缀");
        let f2 = SearchFilters {
            dir_prefix: Some("/".into()),
            ..Default::default()
        };
        assert!(f2.normalized().dir_prefix.is_none(), "空前缀等价于不限");
    }
}
