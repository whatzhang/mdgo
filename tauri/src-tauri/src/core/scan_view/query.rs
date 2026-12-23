//! Read-side DTOs and use-case queries over an immutable snapshot read guard.

use serde::{Deserialize, Serialize};

use super::classifier;
use super::model::{
    name_of, normalize_rel_path, ns_to_ms, parent_of, DirNode, FileNode, NodeKind, RootIndex,
};
use super::order::natural_cmp;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootStatusDto {
    pub root_path: String,
    pub root_name: String,
    pub generation: u64,
    pub scan_time_ms: i64,
    pub total_files: u64,
    pub total_folders: u64,
    pub total_size_bytes: u64,
    pub state: String,
}

impl RootStatusDto {
    pub fn from_index(index: &RootIndex, state: &str) -> Self {
        let stats = index.stats();
        Self {
            root_path: index.root_path.to_string_lossy().to_string(),
            root_name: index.root_name.clone(),
            generation: index.generation,
            scan_time_ms: index.scan_time_ms,
            total_files: stats.total_files,
            total_folders: stats.total_folders,
            total_size_bytes: stats.total_size_bytes,
            state: state.to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeChildDto {
    pub id: u32,
    pub kind: &'static str,
    pub name: String,
    pub path: String,
    pub mtime_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctime_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_children: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_count: Option<usize>,
}

impl TreeChildDto {
    fn from_dir(dir: &DirNode) -> Self {
        Self {
            id: dir.id,
            kind: "directory",
            name: dir.name.clone(),
            path: dir.rel_path.clone(),
            mtime_ms: ns_to_ms(dir.mtime_ns),
            ctime_ms: None,
            size: None,
            ext: None,
            icon_type: None,
            category: None,
            has_children: Some(!dir.children.is_empty()),
            child_count: Some(dir.children.len()),
        }
    }

    fn from_file(file: &FileNode) -> Self {
        Self {
            id: file.id,
            kind: "file",
            name: file.name.clone(),
            path: file.rel_path.clone(),
            mtime_ms: ns_to_ms(file.mtime_ns),
            ctime_ms: Some(ns_to_ms(file.ctime_ns)),
            size: Some(file.size),
            ext: Some(file.ext.clone()),
            icon_type: Some(classifier::icon_type(&file.ext)),
            category: Some(classifier::category(&file.ext)),
            has_children: None,
            child_count: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeChildrenDto {
    pub generation: u64,
    pub root_path: String,
    pub dir_path: String,
    pub total: usize,
    pub items: Vec<TreeChildDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TreeBranchDto {
    #[serde(flatten)]
    pub node: TreeChildDto,
    pub children: Vec<TreeBranchDto>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeSubtreeDto {
    pub generation: u64,
    pub root_path: String,
    pub dir_path: String,
    pub items: Vec<TreeBranchDto>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirTreeDto {
    pub name: String,
    pub path: String,
    pub children: Vec<DirTreeDto>,
}

fn build_dir_tree(index: &RootIndex, dir: &DirNode) -> DirTreeDto {
    let children = dir
        .children
        .values()
        .filter_map(|child| index.dir_node(*child))
        .map(|child| build_dir_tree(index, child))
        .collect();
    DirTreeDto {
        name: dir.name.clone(),
        path: dir.rel_path.clone(),
        children,
    }
}

/// Directory-only tree for directory pickers (no files). Unlimited depth, but
/// only directory nodes are serialized.
pub fn directory_tree(index: &RootIndex) -> Result<DirTreeDto, String> {
    let root = index.dir_node(0).ok_or_else(|| "根节点不存在".to_string())?;
    Ok(build_dir_tree(index, root))
}

pub const DEFAULT_PAGE_SIZE: usize = 200;
pub const MAX_PAGE_SIZE: usize = 1000;

fn clamp_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE)
}

pub fn tree_children(
    index: &RootIndex,
    dir_path: Option<&str>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<TreeChildrenDto, String> {
    let normalized_dir = match dir_path {
        Some(raw) => normalize_rel_path(raw)
            .ok_or_else(|| format!("非法目录路径: {}", raw))?,
        None => String::new(),
    };
    let dir_id = index
        .dir_id(&normalized_dir)
        .ok_or_else(|| format!("目录不存在: {}", normalized_dir))?;
    let dir = index
        .dir_node(dir_id)
        .ok_or_else(|| "目录节点不存在".to_string())?;
    let total = dir.children.len();
    let offset = offset.unwrap_or(0).min(total);
    let limit = clamp_limit(limit);
    let mut items = Vec::with_capacity(limit.min(total - offset));
    for child_id in dir.children.values().skip(offset).take(limit) {
        if let Some(d) = index.dir_node(*child_id) {
            items.push(TreeChildDto::from_dir(d));
        } else if let Some(f) = index.file_node(*child_id) {
            items.push(TreeChildDto::from_file(f));
        }
    }
    let next_offset = (offset + items.len() < total).then_some(offset + items.len());
    Ok(TreeChildrenDto {
        generation: index.generation,
        root_path: index.root_path.to_string_lossy().to_string(),
        dir_path: normalized_dir,
        total,
        items,
        next_offset,
    })
}

fn build_branch(index: &RootIndex, child_id: u32, remaining_depth: usize) -> Option<TreeBranchDto> {
    if let Some(dir) = index.dir_node(child_id) {
        let mut children = Vec::new();
        if remaining_depth > 0 {
            for grandchild in dir.children.values() {
                if let Some(branch) = build_branch(index, *grandchild, remaining_depth - 1) {
                    children.push(branch);
                }
            }
        }
        Some(TreeBranchDto {
            node: TreeChildDto::from_dir(dir),
            children,
        })
    } else {
        index
            .file_node(child_id)
            .map(|file| TreeBranchDto {
                node: TreeChildDto::from_file(file),
                children: Vec::new(),
            })
    }
}

/// Return a depth-limited subtree in one IPC. `max_depth` counts additional
/// directory levels below the requested directory (0 = direct children only).
pub fn tree_subtree(
    index: &RootIndex,
    dir_path: Option<&str>,
    max_depth: Option<usize>,
) -> Result<TreeSubtreeDto, String> {
    let normalized_dir = match dir_path {
        Some(raw) if !raw.is_empty() => normalize_rel_path(raw)
            .ok_or_else(|| format!("非法目录路径: {}", raw))?,
        _ => String::new(),
    };
    let dir_id = index
        .dir_id(&normalized_dir)
        .ok_or_else(|| format!("目录不存在: {}", normalized_dir))?;
    let dir = index
        .dir_node(dir_id)
        .ok_or_else(|| "目录节点不存在".to_string())?;
    let remaining = max_depth.unwrap_or(2).min(32);
    let items = dir
        .children
        .values()
        .filter_map(|child_id| build_branch(index, *child_id, remaining))
        .collect();
    Ok(TreeSubtreeDto {
        generation: index.generation,
        root_path: index.root_path.to_string_lossy().to_string(),
        dir_path: normalized_dir,
        items,
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileQuery {
    pub dir_path: Option<String>,
    /// When a dirPath is given, include descendants by default.
    pub recursive: Option<bool>,
    pub keyword: Option<String>,
    pub extensions: Option<Vec<String>>,
    /// `doc`, `code`, `image`, `video`, `other`
    pub icon_type: Option<String>,
    pub category: Option<String>,
    pub modified_after_ms: Option<i64>,
    pub modified_before_ms: Option<i64>,
    /// `mtimeDesc` (default), `mtimeAsc`, `nameAsc`, `pathAsc`
    pub sort_by: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePageDto {
    pub generation: u64,
    pub root_path: String,
    pub total: usize,
    pub items: Vec<TreeChildDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

fn file_matches(file: &FileNode, query: &FileQuery, normalized_dir: &str, recursive: bool) -> bool {
    if !normalized_dir.is_empty() {
        if recursive {
            let prefix = format!("{}/", normalized_dir);
            if !file.rel_path.starts_with(&prefix) {
                return false;
            }
        } else if parent_of(&file.rel_path) != normalized_dir {
            return false;
        }
    }
    if let Some(keyword) = query.keyword.as_deref() {
        let key_lower = keyword.trim().to_lowercase();
        if !key_lower.is_empty() {
            let name_lower = file.name.to_lowercase();
            let path_lower = file.rel_path.to_lowercase();
            for term in key_lower.split_whitespace() {
                if !name_lower.contains(term) && !path_lower.contains(term) {
                    return false;
                }
            }
        }
    }
    if let Some(exts) = query.extensions.as_ref() {
        if !exts.is_empty()
            && !exts
                .iter()
                .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&file.ext))
        {
            return false;
        }
    }
    if let Some(icon_type) = query.icon_type.as_deref() {
        if !icon_type.is_empty() && classifier::icon_type(&file.ext) != icon_type {
            return false;
        }
    }
    if let Some(category) = query.category.as_deref() {
        if !category.is_empty() && classifier::category(&file.ext) != category {
            return false;
        }
    }
    let mtime_ms = ns_to_ms(file.mtime_ns);
    if let Some(after) = query.modified_after_ms {
        if mtime_ms < after {
            return false;
        }
    }
    if let Some(before) = query.modified_before_ms {
        if mtime_ms > before {
            return false;
        }
    }
    true
}

pub fn query_files(index: &RootIndex, query: &FileQuery) -> Result<FilePageDto, String> {
    let normalized_dir = match query.dir_path.as_deref() {
        Some(raw) if !raw.is_empty() => {
            let n = normalize_rel_path(raw).ok_or_else(|| format!("非法目录路径: {}", raw))?;
            if index.dir_id(&n).is_none() {
                return Err(format!("目录不存在: {}", n));
            }
            n
        }
        _ => String::new(),
    };
    let recursive = query.recursive.unwrap_or(true);
    let mut files: Vec<&FileNode> = index
        .iter_files()
        .filter(|f| file_matches(f, query, &normalized_dir, recursive))
        .collect();

    let sort_by = query.sort_by.as_deref().unwrap_or("mtimeDesc");
    match sort_by {
        "mtimeAsc" => files.sort_by(|a, b| {
            a.mtime_ns
                .cmp(&b.mtime_ns)
                .then_with(|| natural_cmp(&a.rel_path.to_lowercase(), &b.rel_path.to_lowercase()))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.id.cmp(&b.id))
        }),
        "nameAsc" => files.sort_by(|a, b| {
            natural_cmp(&a.name.to_lowercase(), &b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| natural_cmp(&a.rel_path.to_lowercase(), &b.rel_path.to_lowercase()))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.id.cmp(&b.id))
        }),
        "pathAsc" => files.sort_by(|a, b| {
            natural_cmp(&a.rel_path.to_lowercase(), &b.rel_path.to_lowercase())
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.id.cmp(&b.id))
        }),
        _ => files.sort_by(|a, b| {
            b.mtime_ns
                .cmp(&a.mtime_ns)
                .then_with(|| natural_cmp(&a.rel_path.to_lowercase(), &b.rel_path.to_lowercase()))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.id.cmp(&b.id))
        }),
    }

    let total = files.len();
    let offset = query.offset.unwrap_or(0).min(total);
    let limit = clamp_limit(query.limit);
    let items = files
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(TreeChildDto::from_file)
        .collect::<Vec<_>>();
    let next_offset = (offset + items.len() < total).then_some(offset + items.len());
    Ok(FilePageDto {
        generation: index.generation,
        root_path: index.root_path.to_string_lossy().to_string(),
        total,
        items,
        next_offset,
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSearchHitDto {
    pub path: String,
    pub name: String,
    pub ext: String,
    pub type_label: &'static str,
    pub mtime_ms: i64,
    pub size: u64,
    pub score: u32,
}

/// Name/path file search scoring for the global search L1 channel. The
/// frontend sends only the query; matching and ranking happen here.
pub fn search_files(index: &RootIndex, keyword: &str, limit: Option<usize>) -> Vec<FileSearchHitDto> {
    let nq = keyword.trim().to_lowercase();
    if nq.is_empty() {
        return Vec::new();
    }
    let max = limit.unwrap_or(60).clamp(1, 200);
    let mut hits: Vec<FileSearchHitDto> = Vec::new();
    for file in index.iter_files() {
        let name_lower = file.name.to_lowercase();
        let path_lower = file.rel_path.to_lowercase();
        let mut score = if name_lower == nq {
            130
        } else if name_lower.starts_with(&nq) {
            110
        } else if name_lower.contains(&nq) {
            84
        } else if path_lower.contains(&nq) {
            52
        } else {
            continue;
        };
        if !file.ext.is_empty() && nq == file.ext {
            score += 6;
        }
        hits.push(FileSearchHitDto {
            path: file.rel_path.clone(),
            name: file.name.clone(),
            ext: file.ext.clone(),
            type_label: classifier::category(&file.ext),
            mtime_ms: ns_to_ms(file.mtime_ns),
            size: file.size,
            score,
        });
    }
    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.mtime_ms.cmp(&a.mtime_ms))
            .then_with(|| natural_cmp(&a.path.to_lowercase(), &b.path.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    hits.truncate(max);
    hits
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMetaDto {
    pub path: String,
    pub name: String,
    pub ext: String,
    pub type_label: &'static str,
    pub mtime_ms: i64,
    pub ctime_ms: i64,
    pub size: u64,
}

pub fn file_metas(index: &RootIndex, paths: &[String]) -> Vec<FileMetaDto> {
    paths
        .iter()
        .filter_map(|p| normalize_rel_path(p))
        .filter_map(|rel| {
            let id = index.file_id(&rel)?;
            let file = index.file_node(id)?;
            Some(FileMetaDto {
                path: file.rel_path.clone(),
                name: file.name.clone(),
                ext: file.ext.clone(),
                type_label: classifier::category(&file.ext),
                mtime_ms: ns_to_ms(file.mtime_ns),
                ctime_ms: ns_to_ms(file.ctime_ns),
                size: file.size,
            })
        })
        .collect()
}

/// Pick one randomly from a filtered snapshot without sending the whole list
/// over IPC. Used by the "random open" feature.
pub fn pick_random_file(
    index: &RootIndex,
    dir_path: Option<&str>,
    extensions: Option<&[String]>,
    exclude_dirs: Option<&[String]>,
    seed: u64,
) -> Result<Option<TreeChildDto>, String> {
    let normalized_dir = match dir_path {
        Some(raw) if !raw.is_empty() => normalize_rel_path(raw)
            .ok_or_else(|| format!("非法目录路径: {}", raw))?,
        _ => String::new(),
    };
    let candidates: Vec<&FileNode> = index
        .iter_files()
        .filter(|file| {
            if !normalized_dir.is_empty()
                && !file.rel_path.starts_with(&format!("{}/", normalized_dir))
            {
                return false;
            }
            if let Some(exclude) = exclude_dirs {
                if exclude.iter().any(|prefix| {
                    let p = prefix.trim_matches('/');
                    !p.is_empty()
                        && (file.rel_path == p || file.rel_path.starts_with(&format!("{}/", p)))
                }) {
                    return false;
                }
            }
            if let Some(exts) = extensions {
                if !exts.is_empty()
                    && !exts
                        .iter()
                        .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&file.ext))
                {
                    return false;
                }
            }
            true
        })
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    // Simple deterministic LCG-like mixing; avoids pulling in an RNG crate.
    let idx = (seed as usize).wrapping_mul(6364136223846793005usize.wrapping_add(1442695040888963407))
        % candidates.len();
    Ok(Some(TreeChildDto::from_file(candidates[idx])))
}

#[allow(dead_code)]
pub fn basename(rel_path: &str) -> &str {
    name_of(rel_path)
}

#[allow(dead_code)]
pub const KIND_DIR: NodeKind = NodeKind::Dir;
