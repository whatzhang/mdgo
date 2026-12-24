//! In-memory domain model for one knowledge-base root.
//!
//! The model is deliberately independent from Tauri and from the legacy JSON
//! snapshot shape. The frontend receives narrow DTOs built from this index.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::creations::{CreationFile, CreationsIndex, LatestCreation};
use super::order::ChildOrder;
use super::visibility::ViewVisibilityPolicy;

pub type NodeId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    Dir,
    File,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Dir => "directory",
            NodeKind::File => "file",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DirNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub name: String,
    pub rel_path: String,
    /// Filesystem metadata mtime of the directory itself (not descendants).
    pub mtime_ns: i128,
    pub children: BTreeMap<ChildOrder, NodeId>,
}

#[derive(Clone, Debug)]
pub struct FileNode {
    pub id: NodeId,
    pub parent: NodeId,
    pub name: String,
    pub rel_path: String,
    pub ext: String,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub total_files: u64,
    pub total_folders: u64,
    pub total_size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ScannedEntry {
    pub rel_path: String,
    pub name: String,
    pub is_dir: bool,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Changed,
    Unchanged,
    NeedsResync,
}

#[derive(Clone, Debug)]
pub struct RootIndex {
    pub root_path: PathBuf,
    pub root_name: String,
    pub generation: u64,
    pub scan_time_ms: i64,
    dirs: HashMap<NodeId, DirNode>,
    files: HashMap<NodeId, FileNode>,
    by_path: HashMap<String, NodeId>,
    next_id: NodeId,
    stats: ScanStats,
    /// Dashboard 最新类型文档的派生索引；随文件树变化增量维护。
    creations: CreationsIndex,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn system_time_to_ns(t: SystemTime) -> i128 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

pub fn ns_to_ms(ns: i128) -> i64 {
    (ns / 1_000_000).try_into().unwrap_or(0)
}

/// Normalize a relative path to `/` separators without leading/trailing `/`.
/// Returns `None` for absolute paths or paths containing `..`.
pub fn normalize_rel_path(input: &str) -> Option<String> {
    // On Unix a backslash is a legal filename character and must not be
    // reinterpreted as a separator. Windows paths are normalized to `/`.
    #[cfg(windows)]
    let replaced = input.replace('\\', "/");
    #[cfg(not(windows))]
    let replaced = input.to_string();
    if replaced.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for (index, part) in replaced.split('/').enumerate() {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        // Reject a Windows drive prefix such as `C:`; a colon elsewhere is a
        // legal filename character on Unix and must not be rejected.
        let p = part.as_bytes();
        if index == 0 && p.len() == 2 && p[0].is_ascii_alphabetic() && p[1] == b':' {
            return None;
        }
        parts.push(part);
    }
    Some(parts.join("/"))
}

pub fn parent_of(rel_path: &str) -> &str {
    rel_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

pub fn name_of(rel_path: &str) -> &str {
    rel_path.rsplit('/').next().unwrap_or(rel_path)
}

pub fn extension_lower(name: &str) -> String {
    // Match the historical JS `name.split('.').pop()` behavior: extensionless
    // names (Dockerfile, Makefile) and dotfiles (.env, .gitignore) classify by
    // their filename suffix instead of falling into "其他".
    match name.rfind('.') {
        Some(idx) => name[idx + 1..].to_lowercase(),
        None => name.to_lowercase(),
    }
}

impl RootIndex {
    pub fn new_empty(root_path: PathBuf, root_name: String, root_mtime_ns: i128, generation: u64, scan_time_ms: i64) -> Self {
        let mut dirs = HashMap::new();
        dirs.insert(
            0,
            DirNode {
                id: 0,
                parent: None,
                name: root_name.clone(),
                rel_path: String::new(),
                mtime_ns: root_mtime_ns,
                children: BTreeMap::new(),
            },
        );
        Self {
            root_path,
            root_name,
            generation,
            scan_time_ms,
            dirs,
            files: HashMap::new(),
            by_path: HashMap::from([(String::new(), 0)]),
            next_id: 1,
            stats: ScanStats::default(),
            creations: CreationsIndex::default(),
        }
    }

    pub fn from_scanned_entries(
        root_path: PathBuf,
        root_name: String,
        root_mtime_ns: i128,
        generation: u64,
        scan_time_ms: i64,
        entries: impl IntoIterator<Item = ScannedEntry>,
    ) -> Result<Self, String> {
        let mut index = Self::new_empty(root_path, root_name, root_mtime_ns, generation, scan_time_ms);
        for entry in entries {
            let rel = normalize_rel_path(&entry.rel_path)
                .ok_or_else(|| format!("非法相对路径: {}", entry.rel_path))?;
            if rel.is_empty() || index.by_path.contains_key(&rel) {
                return Err(format!("重复或空路径: {}", entry.rel_path));
            }
            let parent_rel = parent_of(&rel).to_string();
            let parent_id = *index
                .by_path
                .get(&parent_rel)
                .ok_or_else(|| format!("父目录不存在: {}", parent_rel))?;
            if !index.dirs.contains_key(&parent_id) {
                return Err(format!("父节点不是目录: {}", parent_rel));
            }
            index
                .insert_new_node(
                    &rel,
                    entry.name,
                    entry.is_dir,
                    entry.mtime_ns,
                    entry.ctime_ns,
                    entry.size,
                    parent_id,
                )
                .map_err(|_| format!("无法插入节点: {}", entry.rel_path))?;
        }
        Ok(index)
    }

    pub fn stats(&self) -> &ScanStats {
        &self.stats
    }

    pub fn dir_node(&self, id: NodeId) -> Option<&DirNode> {
        self.dirs.get(&id)
    }

    pub fn file_node(&self, id: NodeId) -> Option<&FileNode> {
        self.files.get(&id)
    }

    pub fn dir_id(&self, rel_path: &str) -> Option<NodeId> {
        let normalized = normalize_rel_path(rel_path)?;
        let id = *self.by_path.get(&normalized)?;
        self.dirs.contains_key(&id).then_some(id)
    }

    pub fn file_id(&self, rel_path: &str) -> Option<NodeId> {
        let normalized = normalize_rel_path(rel_path)?;
        let id = *self.by_path.get(&normalized)?;
        self.files.contains_key(&id).then_some(id)
    }

    pub fn iter_files(&self) -> impl Iterator<Item = &FileNode> {
        self.files.values()
    }

    pub fn iter_dirs(&self) -> impl Iterator<Item = &DirNode> {
        self.dirs.values()
    }

    pub fn subdirectories_for_stats(&self) -> usize {
        self.dirs.len().saturating_sub(1)
    }

    fn dir_child_order(&self, id: NodeId) -> Option<ChildOrder> {
        let d = self.dirs.get(&id)?;
        Some(ChildOrder::new(d.mtime_ns, &d.name, NodeKind::Dir, d.id))
    }

    fn file_child_order(f: &FileNode) -> ChildOrder {
        ChildOrder::new(f.mtime_ns, &f.name, NodeKind::File, f.id)
    }

    fn remove_from_parent(&mut self, parent_id: NodeId, order: &ChildOrder) {
        if let Some(parent) = self.dirs.get_mut(&parent_id) {
            parent.children.remove(order);
        }
    }

    fn insert_new_node(
        &mut self,
        rel_path: &str,
        name: String,
        is_dir: bool,
        mtime_ns: i128,
        ctime_ns: i128,
        size: u64,
        parent_id: NodeId,
    ) -> Result<NodeId, ()> {
        if !self.dirs.contains_key(&parent_id) {
            return Err(());
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(())?;
        let order = if is_dir {
            self.dirs.insert(
                id,
                DirNode {
                    id,
                    parent: Some(parent_id),
                    name: name.clone(),
                    rel_path: rel_path.to_string(),
                    mtime_ns,
                    children: BTreeMap::new(),
                },
            );
            self.stats.total_folders += 1;
            ChildOrder::new(mtime_ns, &name, NodeKind::Dir, id)
        } else {
            let ext = extension_lower(&name);
            self.files.insert(
                id,
                FileNode {
                    id,
                    parent: parent_id,
                    name: name.clone(),
                    rel_path: rel_path.to_string(),
                    ext,
                    size,
                    mtime_ns,
                    ctime_ns,
                },
            );
            self.stats.total_files += 1;
            self.stats.total_size_bytes = self.stats.total_size_bytes.saturating_add(size);
            if let Some(file) = self.files.get(&id) {
                self.creations.add_file(file);
            }
            ChildOrder::new(mtime_ns, &name, NodeKind::File, id)
        };
        self.by_path.insert(rel_path.to_string(), id);
        self.dirs
            .get_mut(&parent_id)
            .ok_or(())?
            .children
            .insert(order, id);
        Ok(id)
    }

    fn remove_existing_subtree(&mut self, id: NodeId, parent_id: NodeId) {
        let order = if let Some(d) = self.dirs.get(&id) {
            Some(ChildOrder::new(d.mtime_ns, &d.name, NodeKind::Dir, id))
        } else {
            self.files.get(&id).map(Self::file_child_order)
        };
        if let Some(order) = order {
            self.remove_from_parent(parent_id, &order);
        }

        let mut stack = vec![id];
        while let Some(node_id) = stack.pop() {
            if let Some(dir) = self.dirs.remove(&node_id) {
                self.by_path.remove(&dir.rel_path);
                self.stats.total_folders = self.stats.total_folders.saturating_sub(1);
                for child_id in dir.children.values() {
                    stack.push(*child_id);
                }
            } else if let Some(file) = self.files.remove(&node_id) {
                self.creations.remove_file(&file);
                self.by_path.remove(&file.rel_path);
                self.stats.total_files = self.stats.total_files.saturating_sub(1);
                self.stats.total_size_bytes =
                    self.stats.total_size_bytes.saturating_sub(file.size);
            }
        }
    }

    /// Re-stat a directory and propagate its own mtime change to its parent order.
    ///
    /// Folder ordering deliberately uses the folder's own metadata mtime, not
    /// the newest descendant file. This loop only repositions ancestors whose
    /// own metadata actually changed.
    fn refresh_dir_mtime(&mut self, mut dir_id: NodeId) {
        loop {
            let Some(dir) = self.dirs.get(&dir_id) else {
                return;
            };
            let rel = dir.rel_path.clone();
            let parent = dir.parent;
            let old_mtime = dir.mtime_ns;
            let name = dir.name.clone();
            let abs = if rel.is_empty() {
                self.root_path.clone()
            } else {
                self.root_path.join(&rel)
            };
            let Ok(meta) = fs::metadata(&abs) else {
                return;
            };
            let Ok(modified) = meta.modified() else {
                return;
            };
            let new_mtime = system_time_to_ns(modified);
            if new_mtime == old_mtime {
                return;
            }
            if let Some(parent_id) = parent {
                let old_order = ChildOrder::new(old_mtime, &name, NodeKind::Dir, dir_id);
                self.remove_from_parent(parent_id, &old_order);
            }
            let parent_id = {
                let Some(d) = self.dirs.get_mut(&dir_id) else {
                    return;
                };
                d.mtime_ns = new_mtime;
                d.parent
            };
            if let Some(parent_id) = parent_id {
                let order = ChildOrder::new(new_mtime, &name, NodeKind::Dir, dir_id);
                if let Some(parent_dir) = self.dirs.get_mut(&parent_id) {
                    parent_dir.children.insert(order, dir_id);
                }
            }
            let Some(parent_id) = parent_id else {
                return;
            };
            dir_id = parent_id;
        }
    }

    /// Apply one filesystem path as upsert (create/modify).
    pub fn apply_upsert(
        &mut self,
        rel_path: &str,
        visibility: &ViewVisibilityPolicy,
    ) -> ApplyOutcome {
        let Some(rel) = normalize_rel_path(rel_path) else {
            return ApplyOutcome::NeedsResync;
        };
        if rel.is_empty() {
            return ApplyOutcome::Unchanged;
        }
        let abs = self.root_path.join(&rel);
        let meta = match fs::symlink_metadata(&abs) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return self.apply_remove(&rel);
            }
            Err(_) => return ApplyOutcome::NeedsResync,
        };
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            return if self.by_path.contains_key(&rel) {
                self.apply_remove(&rel)
            } else {
                ApplyOutcome::Unchanged
            };
        }
        let is_dir = file_type.is_dir();
        if !is_dir && !file_type.is_file() {
            return ApplyOutcome::Unchanged;
        }
        if !visibility.allows(&rel, is_dir) {
            return if self.by_path.contains_key(&rel) {
                self.apply_remove(&rel)
            } else {
                ApplyOutcome::Unchanged
            };
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .map(system_time_to_ns)
            .unwrap_or(0);
        let ctime_ns = meta
            .created()
            .ok()
            .map(system_time_to_ns)
            .unwrap_or(mtime_ns);
        let size = meta.len();
        let name = name_of(&rel).to_string();
        let parent_rel = parent_of(&rel).to_string();
        let Some(parent_id) = self.by_path.get(&parent_rel).copied() else {
            return ApplyOutcome::NeedsResync;
        };
        if !self.dirs.contains_key(&parent_id) {
            return ApplyOutcome::NeedsResync;
        }

        let existing = self.by_path.get(&rel).copied();
        match existing {
            Some(id) if self.dirs.contains_key(&id) => {
                if !is_dir {
                    self.remove_existing_subtree(id, parent_id);
                    if self
                        .insert_new_node(
                            &rel, name, false, mtime_ns, ctime_ns, size, parent_id,
                        )
                        .is_err()
                    {
                        return ApplyOutcome::NeedsResync;
                    }
                    self.refresh_dir_mtime(parent_id);
                    return ApplyOutcome::Changed;
                }
                let old_mtime = self.dirs.get(&id).map(|d| d.mtime_ns).unwrap_or(0);
                if old_mtime == mtime_ns {
                    return ApplyOutcome::Unchanged;
                }
                if let Some(old_order) = self.dir_child_order(id) {
                    self.remove_from_parent(parent_id, &old_order);
                }
                if let Some(dir) = self.dirs.get_mut(&id) {
                    dir.mtime_ns = mtime_ns;
                }
                if let Some(parent) = self.dirs.get_mut(&parent_id) {
                    parent.children.insert(
                        ChildOrder::new(mtime_ns, &name, NodeKind::Dir, id),
                        id,
                    );
                }
                self.refresh_dir_mtime(parent_id);
                ApplyOutcome::Changed
            }
            Some(id) if self.files.contains_key(&id) => {
                if is_dir {
                    // A file/directory type replacement may carry an arbitrary
                    // existing subtree. Inserting just the directory node would
                    // leave its children missing from the snapshot.
                    return ApplyOutcome::NeedsResync;
                }
                let Some(old) = self.files.get(&id).cloned() else {
                    return ApplyOutcome::NeedsResync;
                };
                if old.name == name
                    && old.mtime_ns == mtime_ns
                    && old.size == size
                    && old.ctime_ns == ctime_ns
                {
                    return ApplyOutcome::Unchanged;
                }
                self.remove_from_parent(parent_id, &Self::file_child_order(&old));
                self.creations.remove_file(&old);
                self.stats.total_size_bytes = self
                    .stats
                    .total_size_bytes
                    .saturating_sub(old.size)
                    .saturating_add(size);
                let new_node = FileNode {
                    id,
                    parent: parent_id,
                    name: name.clone(),
                    rel_path: rel.clone(),
                    ext: extension_lower(&name),
                    size,
                    mtime_ns,
                    ctime_ns,
                };
                let new_order = Self::file_child_order(&new_node);
                self.files.insert(id, new_node);
                if let Some(file) = self.files.get(&id) {
                    self.creations.add_file(file);
                }
                if let Some(parent) = self.dirs.get_mut(&parent_id) {
                    parent.children.insert(new_order, id);
                }
                self.refresh_dir_mtime(parent_id);
                ApplyOutcome::Changed
            }
            Some(_) => ApplyOutcome::NeedsResync,
            None => {
                if is_dir {
                    // A moved-in/new directory can already contain descendants;
                    // enumerate them through a full rescan instead of publishing
                    // an empty directory node.
                    return ApplyOutcome::NeedsResync;
                }
                if self
                    .insert_new_node(&rel, name, is_dir, mtime_ns, ctime_ns, size, parent_id)
                    .is_err()
                {
                    return ApplyOutcome::NeedsResync;
                }
                self.refresh_dir_mtime(parent_id);
                ApplyOutcome::Changed
            }
        }
    }

    /// Apply one removed path. Directory leaves are removed as a whole subtree.
    pub fn apply_remove(&mut self, rel_path: &str) -> ApplyOutcome {
        let Some(rel) = normalize_rel_path(rel_path) else {
            return ApplyOutcome::NeedsResync;
        };
        if rel.is_empty() {
            return ApplyOutcome::Unchanged;
        }
        let Some(id) = self.by_path.get(&rel).copied() else {
            return ApplyOutcome::Unchanged;
        };
        let parent_id = if let Some(d) = self.dirs.get(&id) {
            d.parent
        } else {
            self.files.get(&id).map(|f| f.parent)
        };
        let Some(parent_id) = parent_id else {
            return ApplyOutcome::NeedsResync;
        };
        self.remove_existing_subtree(id, parent_id);
        self.refresh_dir_mtime(parent_id);
        ApplyOutcome::Changed
    }

    /// Replace the root directory's mtime after a rescan (used when rebuilding in place is
    /// impossible); kept for completeness of the domain API.
    pub fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    /// Dashboard「最新类型文档」的派生查询；不触碰文件系统。
    pub fn latest_creations(&self) -> Vec<LatestCreation> {
        self.creations.latest_creations()
    }

    /// 下一个需要读取文件头的 Markdown（只返回可能改变“最新看板”的候选）。
    pub fn next_kanban_candidate(&self) -> Option<CreationFile> {
        self.creations.next_kanban_candidate()
    }

    pub fn cached_kanban_verdict(&self, candidate: &CreationFile) -> Option<bool> {
        self.creations.cached_kanban_verdict(candidate)
    }

    pub fn apply_kanban_verdict(&mut self, candidate: &CreationFile, kanban: bool) -> bool {
        self.creations.apply_kanban_verdict(candidate, kanban)
    }

    pub fn kanban_results_snapshot(&self) -> HashMap<CreationFile, bool> {
        self.creations.results_snapshot()
    }

    /// 非强制重建时保留同一文件版本的看板分类结果。
    pub fn carry_kanban_results_from(&mut self, previous: &HashMap<CreationFile, bool>) {
        self.creations.carry_kanban_results_from(previous);
    }

    pub fn root_path_ref(&self) -> &Path {
        &self.root_path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rel: &str, is_dir: bool, mtime_ms: i64) -> ScannedEntry {
        ScannedEntry {
            rel_path: rel.to_string(),
            name: name_of(rel).to_string(),
            is_dir,
            mtime_ns: mtime_ms as i128 * 1_000_000,
            ctime_ns: mtime_ms as i128 * 1_000_000,
            size: if is_dir { 0 } else { 10 },
        }
    }

    #[test]
    fn tree_groups_dirs_by_name_then_files_by_mtime_desc() {
        let idx = RootIndex::from_scanned_entries(
            PathBuf::from("."),
            "root".into(),
            0,
            1,
            0,
            vec![
                entry("old.md", false, 10),
                entry("new.md", false, 30),
                entry("dirA", true, 20),
                entry("dirB", true, 40),
            ],
        )
        .unwrap();
        let root = idx.dir_node(0).unwrap();
        let order: Vec<_> = root
            .children
            .values()
            .map(|id| {
                if let Some(d) = idx.dir_node(*id) {
                    d.name.clone()
                } else {
                    idx.file_node(*id).unwrap().name.clone()
                }
            })
            .collect();
        assert_eq!(order, vec!["dirA", "dirB", "new.md", "old.md"]);
    }

    #[test]
    fn incremental_upsert_and_remove_keep_tree_sorted() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().to_path_buf();
        let mut idx = RootIndex::from_scanned_entries(
            root_path.clone(),
            "root".into(),
            0,
            1,
            0,
            vec![],
        )
        .unwrap();
        let a = root_path.join("a.md");
        let b = root_path.join("b.md");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "bb").unwrap();
        let vis = ViewVisibilityPolicy::new();
        assert!(matches!(idx.apply_upsert("a.md", &vis), ApplyOutcome::Changed));
        assert!(matches!(idx.apply_upsert("b.md", &vis), ApplyOutcome::Changed));
        assert_eq!(idx.stats().total_files, 2);
        assert_eq!(idx.stats().total_size_bytes, 3);
        assert!(matches!(idx.apply_remove("a.md"), ApplyOutcome::Changed));
        assert_eq!(idx.stats().total_files, 1);
        assert_eq!(idx.stats().total_size_bytes, 2);
    }
}
