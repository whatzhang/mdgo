//! 资源附件扫描的只读仓储接口与本地文件系统实现。
//!
//! SOLID：
//! - `AssetRepository` 抽象扫描/读取/哈希能力，扫描器只依赖此接口（DIP）；
//! - `LocalAssetRepository` 只负责文件系统访问，不参与统计或清理决策（SRP）；
//! - 通过 `ScanConfig` 传入忽略规则，避免把应用的全局黑名单硬编码在服务里。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use crate::core::db::utils::{hash_file_sha256, IgnoreMatcher};

const ASSETS_DIR_NAME: &str = "mdgo_assets";
const RESERVED_DIRS: &[&str] = &["mdgo_assets", ".mdgo", "mdgo_trash", ".git", "node_modules"];

#[derive(Debug, Clone, Default)]
pub struct ScanConfig {
    pub dir_blacklist: Vec<String>,
    pub file_blacklist: Vec<String>,
    pub max_depth: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct AssetEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: u64,
    pub created: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocumentKind {
    Markdown,
    Html,
    Text,
    OutlineOpml,
    MindMapMm,
    Unsupported,
}

impl DocumentKind {
    pub fn type_name(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Text => "文本",
            Self::OutlineOpml => "大纲笔记",
            Self::MindMapMm => "思维导图",
            Self::Unsupported => "其他",
        }
    }

    pub fn is_parsable(self) -> bool {
        matches!(self, Self::Markdown | Self::Html | Self::Text | Self::OutlineOpml | Self::MindMapMm)
    }
}

#[derive(Debug, Clone)]
pub struct DocumentEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub name: String,
    pub kind: DocumentKind,
}

pub trait AssetRepository: Send + Sync {
    fn root(&self) -> &Path;
    fn assets_dir(&self) -> PathBuf;
    fn assets_exist(&self) -> bool;
    fn collect_assets(&self) -> Result<Vec<AssetEntry>, String>;
    fn collect_documents(&self) -> Result<Vec<DocumentEntry>, String>;
    fn read_text(&self, path: &Path) -> Result<String, String>;
    fn hash_file(&self, path: &Path) -> Result<(String, u64), String>;
}

pub struct LocalAssetRepository {
    root: PathBuf,
    config: ScanConfig,
}

impl LocalAssetRepository {
    pub fn new(root: impl AsRef<Path>, config: ScanConfig) -> Result<Self, String> {
        let root = fs::canonicalize(root.as_ref())
            .map_err(|e| format!("知识库目录不存在或无法访问: {}", e))?;
        if !root.is_dir() {
            return Err(format!("知识库路径不是目录: {}", root.display()));
        }
        Ok(Self { root, config })
    }
}

impl AssetRepository for LocalAssetRepository {
    fn root(&self) -> &Path {
        &self.root
    }

    fn assets_dir(&self) -> PathBuf {
        self.root.join(ASSETS_DIR_NAME)
    }

    fn assets_exist(&self) -> bool {
        self.assets_dir().is_dir()
    }

    fn collect_assets(&self) -> Result<Vec<AssetEntry>, String> {
        let assets_dir = self.assets_dir();
        if !assets_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in WalkDir::new(&assets_dir).follow_links(false).min_depth(1) {
            let Ok(entry) = entry else { continue };
            let file_type = entry.file_type();
            if !file_type.is_file() {
                continue; // 不跟随符号链接：walkdir 对 symlink 的 file_type().is_file() 为 false
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if is_temp_file(&name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(rel) = entry.path().strip_prefix(&assets_dir) else { continue };
            let rel_path = posix_rel(rel);
            if rel_path.is_empty() {
                continue;
            }
            let (modified, created) = file_times(&meta);
            out.push(AssetEntry {
                rel_path,
                abs_path: entry.path().to_path_buf(),
                name,
                size: meta.len(),
                modified,
                created,
            });
        }
        out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(out)
    }

    fn collect_documents(&self) -> Result<Vec<DocumentEntry>, String> {
        let ignore = IgnoreMatcher::new(&self.config.dir_blacklist, &self.config.file_blacklist);
        let max_depth = self
            .config
            .max_depth
            .map(|d| d.max(1))
            .unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let walker = WalkDir::new(&self.root)
            .follow_links(false)
            .max_depth(max_depth)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 {
                    return true;
                }
                let Ok(rel) = entry.path().strip_prefix(&self.root) else {
                    return false;
                };
                let rel_posix = posix_rel(rel);
                if entry.file_type().is_dir() {
                    if let Some(first) = rel_posix.split('/').next() {
                        if RESERVED_DIRS.contains(&first) {
                            return false;
                        }
                    }
                    return !ignore.should_skip_dir(&rel_posix);
                }
                !ignore.should_skip_file(&rel_posix)
            });

        for entry in walker {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if is_temp_file(&name) {
                continue;
            }
            let ext = extension_of(&name);
            let Some(kind) = classify_document(&ext) else { continue };
            let Ok(rel) = entry.path().strip_prefix(&self.root) else { continue };
            let rel_path = posix_rel(rel);
            if rel_path.is_empty() {
                continue;
            }
            out.push(DocumentEntry {
                abs_path: entry.path().to_path_buf(),
                name,
                kind,
                rel_path,
            });
        }
        out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(out)
    }

    fn read_text(&self, path: &Path) -> Result<String, String> {
        fs::read_to_string(path).map_err(|e| format!("读取文档失败（{}）: {}", path.display(), e))
    }

    fn hash_file(&self, path: &Path) -> Result<(String, u64), String> {
        hash_file_sha256(path)
    }
}

/// 以 `/` 表示相对路径，保证在所有平台返回一致的前端路径。
pub fn posix_rel(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn file_times(meta: &fs::Metadata) -> (u64, u64) {
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let created = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(modified);
    (modified, created)
}

/// 取最后一个扩展名并小写；没有扩展名统一用 `none`。
pub fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => "none".to_string(),
    }
}

pub fn classify_document(ext: &str) -> Option<DocumentKind> {
    match ext {
        "md" | "markdown" => Some(DocumentKind::Markdown),
        "html" | "htm" => Some(DocumentKind::Html),
        "txt" => Some(DocumentKind::Text),
        "opml" => Some(DocumentKind::OutlineOpml),
        "mm" => Some(DocumentKind::MindMapMm),
        // 这些文档是 PRD 认可的知识库文档，但当前版本不做正文引用解析，
        // 只记入“不支持解析”，绝不据此给出可清理结论。
        // 注意：.mdx 按产品口径归为“不支持解析”（即使主编辑器可把它当 Markdown 打开），
        // 扫描统计 / 清理阻断 / 前端文案统一按“不支持”处理。
        "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "rtf" | "odt" | "ods"
        | "odp" | "epub" | "mdx" => Some(DocumentKind::Unsupported),
        _ => None,
    }
}

fn is_temp_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("~$")
        || lower.starts_with(".~")
        || lower.starts_with("._")
        || lower.ends_with(".tmp")
        || lower.ends_with(".temp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || matches!(lower.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_and_document_kinds_are_normalized() {
        assert_eq!(extension_of("A.PNG"), "png");
        assert_eq!(extension_of("archive.tar.gz"), "gz");
        assert_eq!(extension_of("README"), "none");
        assert_eq!(extension_of(".gitignore"), "none");
        assert_eq!(classify_document("md"), Some(DocumentKind::Markdown));
        assert_eq!(classify_document("pdf"), Some(DocumentKind::Unsupported));
        assert_eq!(classify_document("rs"), None);
    }

    #[test]
    fn temp_file_filter_matches_os_and_partial_artifacts() {
        for n in ["~$report.docx", ".~lock.md#", "a.tmp", "b.PART", ".DS_Store", "Thumbs.db"] {
            assert!(is_temp_file(n), "{n}");
        }
        assert!(!is_temp_file("real.png"));
    }
}
