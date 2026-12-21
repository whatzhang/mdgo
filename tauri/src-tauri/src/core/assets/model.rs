//! 资源附件分析的数据契约。
//!
//! 这一层只描述可序列化数据，不包含文件系统、解析或并发逻辑；前端只消费这些 DTO。

use serde::{Deserialize, Serialize};

/// 扫描 + 分析 + 清理记录的一次性快照。
///
/// `files` 是当前 `mdgo_assets/` 的物理文件（已合并引用关系与哈希）；
/// 回收站、清理记录和恢复记录来自 `.mdgo/assets_manager.json`，因此刷新页面仍可恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSnapshot {
    pub scan: ScanSummary,
    pub aggregate: AggregateStats,
    pub files: Vec<AssetFile>,
    pub broken_refs: Vec<BrokenReference>,
    #[serde(default)]
    pub path_moved_refs: Vec<PathMovedReference>,
    pub documents: Vec<DocumentInfo>,
    pub doc_types: Vec<DocTypeStat>,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub duplicate_summary: DuplicateSummary,
    #[serde(default)]
    pub bin: Vec<RecycleItem>,
    #[serde(default)]
    pub records: Vec<CleanupRecord>,
    #[serde(default)]
    pub restores: Vec<RestoreRecord>,
    /// 清理状态清单损坏等非致命问题提示（随快照回传，前端展示警告 banner）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSummary {
    pub id: String,
    pub at: String,
    pub duration_ms: u64,
    pub files: u32,
    pub docs: u32,
    pub parsed: u32,
    pub failed: u32,
    pub unsupported: u32,
    pub invalid_refs: u32,
    /// `mdgo_assets/` 目录不存在时为 true；前端据此展示 PRD 的空状态。
    pub assets_missing: bool,
    /// 解析范围不完整时为 true：自动清理整体暂停，而不是把未知范围当成“无引用”。
    #[serde(default)]
    pub cleanup_blocked: bool,
    #[serde(default)]
    pub cleanup_block_reason: Option<String>,
}

impl ScanSummary {
    /// 高风险判定统一在领域层得出：只要存在解析失败或不支持解析的文档，
    /// 就不能证明任何未引用附件可安全清理（它们仍可能被这些文档引用）。
    pub fn auto_cleanup_block_reason(&self) -> Option<String> {
        auto_cleanup_block_reason(self.failed, self.unsupported)
    }
}

pub fn auto_cleanup_block_reason(failed: u32, unsupported: u32) -> Option<String> {
    let mut unresolved = Vec::new();
    if failed > 0 {
        unresolved.push(format!("{} 篇文档解析失败", failed));
    }
    if unsupported > 0 {
        unresolved.push(format!("{} 篇文档不支持解析", unsupported));
    }
    if unresolved.is_empty() {
        None
    } else {
        Some(format!(
            "仍有{}，无法确认未引用附件是否被这些文档引用。为避免误删，自动清理已暂停；请先核对扫描范围或人工处理。",
            unresolved.join("、")
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AggregateStats {
    pub total_files: u32,
    #[serde(rename = "totalMB")]
    pub total_mb: f64,
    pub ref_files: u32,
    #[serde(rename = "refMB")]
    pub ref_mb: f64,
    pub unref_files: u32,
    #[serde(rename = "unrefMB")]
    pub unref_mb: f64,
    pub rate: f64,
    pub exts: Vec<ExtensionStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionStat {
    pub key: String,
    pub ext: String,
    pub label: String,
    pub count: u32,
    pub ref_count: u32,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    #[serde(rename = "refMB")]
    pub ref_mb: f64,
    pub unref_count: u32,
    #[serde(rename = "unrefMB")]
    pub unref_mb: f64,
    pub avg: f64,
    #[serde(rename = "maxMB")]
    pub max_mb: f64,
    pub rate: f64,
    pub count_share: f64,
    pub size_share: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetFile {
    pub id: String,
    pub name: String,
    pub ext: String,
    /// 相对 `mdgo_assets/` 的路径，统一使用 `/`。
    pub path: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub size_bytes: u64,
    pub modified: String,
    pub created: String,
    pub hash: Option<String>,
    pub ref_docs: u32,
    pub ref_count: u32,
    pub refs: Vec<AssetReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetReference {
    pub doc_index: usize,
    pub doc: String,
    pub doc_path: String,
    pub doc_type: String,
    pub count: u32,
    #[serde(rename = "type")]
    pub ref_type: String,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokenReference {
    pub id: String,
    pub doc_index: usize,
    pub original: String,
    pub target: String,
    #[serde(rename = "type")]
    pub ref_type: String,
    pub line: u32,
    #[serde(default)]
    pub loc: Option<String>,
    pub reason: String,
    pub tone: String,
}

/// 路径变更（文件被移动后引用路径仍能解析，但目标文件实际位置已变）。
///
/// 与 `BrokenReference` 不同：这类引用**目标文件实际存在**，只是文档当前位置
/// 与附件当前位置不再匹配——通常是文档被移动到其他目录后产生的相对路径漂移。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathMovedReference {
    pub id: String,
    pub doc_index: usize,
    pub doc: String,
    pub doc_path: String,
    pub doc_type: String,
    /// 文档中写的原始相对路径。
    pub original: String,
    /// 目标附件在知识库根下的路径（mdgo_assets/...）。
    pub expected: String,
    /// 文档当前位置到目标附件的正确相对路径（前端展示/修复时使用）。
    pub expected_rel: String,
    /// 实际存在的文件路径（知识库根下）。
    pub actual: String,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentInfo {
    pub index: usize,
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub doc_type: String,
    /// 文档中所有可解析到 `mdgo_assets/` 的引用次数（含失效引用）。
    pub refs: u32,
    /// 文档引用的不同有效附件数。
    pub assets: u32,
    /// 文档引用附件去重后的文件大小，单位 MB。
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocTypeStat {
    #[serde(rename = "type")]
    pub doc_type: String,
    pub docs: u32,
    pub assets: u32,
    pub refs: u32,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub images: u32,
    pub others: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateCopy {
    pub index: usize,
    pub name: String,
    pub path: String,
    pub ref_docs: u32,
    pub ref_count: u32,
    pub doc_indexes: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub id: String,
    pub name: String,
    pub ext: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub hash: String,
    pub copies: Vec<DuplicateCopy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSummary {
    pub groups: u32,
    pub redundant: u32,
    #[serde(rename = "releaseMB")]
    pub release_mb: f64,
    #[serde(rename = "occupiedMB")]
    pub occupied_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AssetManifest {
    #[serde(default = "manifest_version")]
    pub version: u32,
    #[serde(default)]
    pub bin: Vec<RecycleItem>,
    #[serde(default)]
    pub records: Vec<CleanupRecord>,
    #[serde(default)]
    pub restores: Vec<RestoreRecord>,
}

fn manifest_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecycleItem {
    pub id: String,
    pub name: String,
    /// 原始相对路径（相对 `mdgo_assets/`）。
    pub path: String,
    pub ext: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub size_bytes: u64,
    pub deleted_at: String,
    pub task: String,
    /// 由后端在执行恢复/快照时根据原路径是否被占用计算。
    #[serde(default)]
    pub conflict: bool,
    /// 回收站中的相对根目录路径；用于恢复，前端仅透传展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_rel: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupFile {
    pub name: String,
    pub path: String,
    pub ext: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub size_bytes: u64,
    /// moved / failed / skipped
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupRecord {
    pub id: String,
    pub at: String,
    pub file_count: u32,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub success: u32,
    pub failed: u32,
    #[serde(default)]
    pub skipped: u32,
    pub files: Vec<CleanupFile>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRecord {
    pub id: String,
    pub at: String,
    pub file_name: String,
    /// 恢复后的根目录相对路径（以 `mdgo_assets/` 开头）。
    pub path: String,
    pub task: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupSkip {
    pub path: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPreviewItem {
    pub name: String,
    pub path: String,
    pub ext: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    pub size_bytes: u64,
    pub modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPreview {
    pub items: Vec<CleanupPreviewItem>,
    pub skipped: Vec<CleanupSkip>,
    pub total_count: u32,
    #[serde(rename = "totalMB")]
    pub total_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupExecuteResult {
    pub task_id: String,
    pub at: String,
    pub success_count: u32,
    pub failed_count: u32,
    pub skipped_count: u32,
    #[serde(rename = "actualMB")]
    pub actual_mb: f64,
    pub skipped: Vec<CleanupSkip>,
    pub snapshot: AssetSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreExecuteResult {
    pub item_id: String,
    pub name: String,
    /// 恢复后的 `mdgo_assets/` 相对路径（不含 `mdgo_assets/` 前缀）。
    pub path: String,
    pub was_conflict: bool,
    pub snapshot: AssetSnapshot,
}

/// 批量恢复结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRestoreResult {
    pub success_count: u32,
    pub failed_count: u32,
    pub skipped_count: u32,
    /// 恢复结果明细：每条 bin_id / name / new_path / was_conflict / reason。
    pub items: Vec<BatchRestoreItem>,
    pub snapshot: AssetSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRestoreItem {
    pub bin_id: String,
    pub name: String,
    /// 恢复后的路径（不含 `mdgo_assets/` 前缀）。失败/跳过时为空字符串。
    pub new_path: String,
    pub was_conflict: bool,
    /// success / failed / skipped。
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}

/// 批量永久删除（从回收站直接删除文件，不再进入正常磁盘）结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPurgeResult {
    pub success_count: u32,
    pub failed_count: u32,
    pub skipped_count: u32,
    #[serde(rename = "releaseMB")]
    pub release_mb: f64,
    pub items: Vec<BatchPurgeItem>,
    /// 是否清空了整个回收站（区别于批量永久删除）。
    pub emptied: bool,
    pub snapshot: AssetSnapshot,
}

/// 重复组自动处理结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeduplicateGroupResult {
    /// 被保留的附件路径。
    pub kept_path: String,
    /// 被移入回收站的附件路径列表。
    pub moved_paths: Vec<String>,
    /// 被改写引用的文档数量。
    pub docs_rewritten: u32,
    /// 改写的引用次数。
    pub refs_rewritten: u32,
    /// 本次未能处理（重校验跳过 / 移动失败）的冗余副本。
    #[serde(default)]
    pub skipped: Vec<CleanupSkip>,
    pub snapshot: AssetSnapshot,
}

/// 路径变更自动修复结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FixPathMovedResult {
    pub refs_fixed: u32,
    pub docs_rewritten: u32,
    pub snapshot: AssetSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPurgeItem {
    pub bin_id: String,
    pub name: String,
    pub path: String,
    #[serde(rename = "sizeMB")]
    pub size_mb: f64,
    /// success / failed。
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}
