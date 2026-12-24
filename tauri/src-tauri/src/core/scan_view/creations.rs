//! Dashboard「最新类型文档」在 ScanService 快照上的派生索引。
//!
//! 这里只维护 O(候选文件数) 的内存索引，不做目录扫描：
//! - 五类按扩展名确定的文件各维护一个有序集合，取首项即最新；
//! - `.md` 是否看板需要读文件头，因此维护「待分类」和「已确认看板」集合，
//!   分类结果按文件版本缓存，同一版本进程内只读一次；
//! - 只有「待分类且比已知看板更新」的 Markdown 才会触发文件读取。
//!
//! 排序必须与旧 Dashboard 扫描一致：mtime 降序，同 mtime 按相对路径升序。

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::model::{name_of, ns_to_ms, FileNode};

const KANBAN_HEADER_BYTES: usize = 8192;
const EXT_KINDS: [&str; 5] = ["chart", "whiteboard", "canvas", "mindmap", "outline"];
const EXTENSIONS: [&str; 5] = ["mmd", "excalidraw", "canvas", "mm", "opml"];

fn ext_index(ext: &str) -> Option<usize> {
    EXTENSIONS.iter().position(|candidate| *candidate == ext)
}

/// 一个文件的版本键：路径 + 元数据版本。带路径是为了避免相同 mtime/size 的不同文件共享分类。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CreationFile {
    pub rel_path: String,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub size: u64,
}

impl CreationFile {
    pub fn from_node(file: &FileNode) -> Self {
        Self {
            rel_path: file.rel_path.clone(),
            mtime_ns: file.mtime_ns,
            ctime_ns: file.ctime_ns,
            size: file.size,
        }
    }
}

impl Ord for CreationFile {
    fn cmp(&self, other: &Self) -> Ordering {
        // 最新在前：mtime 大的在 BTreeSet 中更小；同 mtime 时路径升序。
        other
            .mtime_ns
            .cmp(&self.mtime_ns)
            .then_with(|| self.rel_path.cmp(&other.rel_path))
            .then_with(|| self.ctime_ns.cmp(&other.ctime_ns))
            .then_with(|| self.size.cmp(&other.size))
    }
}

impl PartialOrd for CreationFile {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Dashboard 使用的轻量结果项，由 services::dashboard 映射到自己的序列化 DTO。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatestCreation {
    pub kind: &'static str,
    pub name: String,
    pub path: String,
    pub mtime_ms: i64,
}

#[derive(Clone, Debug)]
pub struct CreationsIndex {
    ext: [BTreeSet<CreationFile>; 5],
    md_unclassified: BTreeSet<CreationFile>,
    kanban_known: BTreeSet<CreationFile>,
    kanban_results: HashMap<CreationFile, bool>,
}

impl Default for CreationsIndex {
    fn default() -> Self {
        Self {
            ext: std::array::from_fn(|_| BTreeSet::new()),
            md_unclassified: BTreeSet::new(),
            kanban_known: BTreeSet::new(),
            kanban_results: HashMap::new(),
        }
    }
}

impl CreationsIndex {
    pub(super) fn add_file(&mut self, file: &FileNode) {
        let candidate = CreationFile::from_node(file);
        if let Some(index) = ext_index(&file.ext) {
            self.ext[index].insert(candidate);
        } else if file.ext == "md" {
            self.md_unclassified.insert(candidate);
        }
    }

    pub(super) fn remove_file(&mut self, file: &FileNode) {
        let candidate = CreationFile::from_node(file);
        if let Some(index) = ext_index(&file.ext) {
            self.ext[index].remove(&candidate);
        } else if file.ext == "md" {
            self.md_unclassified.remove(&candidate);
            self.kanban_known.remove(&candidate);
            self.kanban_results.remove(&candidate);
        }
    }

    /// 顶部待分类 Markdown 是否还有可能影响“最新看板”。
    pub fn next_kanban_candidate(&self) -> Option<CreationFile> {
        let pending = self.md_unclassified.first()?;
        if let Some(known) = self.kanban_known.first() {
            if pending >= known {
                return None;
            }
        }
        Some(pending.clone())
    }

    pub fn cached_kanban_verdict(&self, candidate: &CreationFile) -> Option<bool> {
        self.kanban_results.get(candidate).copied()
    }

    /// 只有仍处于待分类集合里的版本才能应用结果，避免旧读取覆盖 watcher 新版本。
    pub fn apply_kanban_verdict(&mut self, candidate: &CreationFile, kanban: bool) -> bool {
        if !self.md_unclassified.remove(candidate) {
            return false;
        }
        self.kanban_results.insert(candidate.clone(), kanban);
        if kanban {
            self.kanban_known.insert(candidate.clone());
        }
        true
    }

    pub fn results_snapshot(&self) -> HashMap<CreationFile, bool> {
        self.kanban_results.clone()
    }

    /// 非强制重建后复用仍为同一文件版本的分类结果；新文件/已变化文件保持待分类。
    pub(super) fn carry_kanban_results_from(&mut self, previous: &HashMap<CreationFile, bool>) {
        let candidates: Vec<CreationFile> = self.md_unclassified.iter().cloned().collect();
        for candidate in candidates {
            if let Some(&verdict) = previous.get(&candidate) {
                self.md_unclassified.remove(&candidate);
                self.kanban_results.insert(candidate.clone(), verdict);
                if verdict {
                    self.kanban_known.insert(candidate);
                }
            }
        }
    }

    pub fn latest_creations(&self) -> Vec<LatestCreation> {
        let mut out = Vec::with_capacity(6);
        for (index, kind) in EXT_KINDS.iter().enumerate() {
            if let Some(file) = self.ext[index].first() {
                out.push(LatestCreation {
                    kind,
                    name: name_of(&file.rel_path).to_string(),
                    path: file.rel_path.clone(),
                    mtime_ms: ns_to_ms(file.mtime_ns),
                });
            }
        }
        if let Some(file) = self.kanban_known.first() {
            out.push(LatestCreation {
                kind: "kanban",
                name: name_of(&file.rel_path).to_string(),
                path: file.rel_path.clone(),
                mtime_ms: ns_to_ms(file.mtime_ns),
            });
        }
        out
    }
}

pub fn read_kanban_header(path: &Path) -> bool {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut buf = vec![0u8; KANBAN_HEADER_BYTES];
    let read = match file.read(&mut buf) {
        Ok(read) => read,
        Err(_) => return false,
    };
    let text = String::from_utf8_lossy(&buf[..read]);
    is_kanban_text(&text)
}

/// 与前端 `isObsidianKanban` 对齐：frontmatter 起始行 `---` 且包含 `kanban-plugin:`，再以 `---` 结束。
pub fn is_kanban_text(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return false;
    };
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return false;
    }
    let mut header = String::new();
    for line in lines {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            return header
                .lines()
                .any(|line| line.trim_start().starts_with("kanban-plugin:"));
        }
        header.push_str(line);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_node(rel_path: &str, mtime_ns: i128) -> FileNode {
        let name = name_of(rel_path).to_string();
        FileNode {
            id: 0,
            parent: 0,
            ext: super::super::model::extension_lower(&name),
            name,
            rel_path: rel_path.to_string(),
            size: 10,
            mtime_ns,
            ctime_ns: mtime_ns,
        }
    }

    #[test]
    fn kanban_header_detection_matches_frontmatter() {
        assert!(is_kanban_text("---\nkanban-plugin: basic\n---\nbody"));
        assert!(is_kanban_text("---\r\nkanban-plugin: board\r\n---\r\n"));
        assert!(!is_kanban_text("---\ntitle: demo\n---\nkanban-plugin: x"));
        assert!(!is_kanban_text("body\n---\nkanban-plugin: x\n---\n"));
        assert!(!is_kanban_text("---\nkanban-plugin: x\n"));
    }

    #[test]
    fn extension_kinds_pick_latest_with_path_tie_break() {
        let mut index = CreationsIndex::default();
        for file in [
            file_node("z/chart-old.mmd", 10),
            file_node("a/chart-new.mmd", 20),
            file_node("b.mmd", 20),
            file_node("white.excalidraw", 1),
            file_node("canvas.canvas", 1),
            file_node("map.mm", 1),
            file_node("outline.opml", 1),
            file_node("note.md", 100),
        ] {
            index.add_file(&file);
        }
        let items = index.latest_creations();
        assert_eq!(
            items.iter().map(|item| item.kind).collect::<Vec<_>>(),
            vec!["chart", "whiteboard", "canvas", "mindmap", "outline"]
        );
        // 同 mtime 下路径升序：a/chart-new.mmd 在 b.mmd 之前。
        assert_eq!(items[0].path, "a/chart-new.mmd");
    }

    #[test]
    fn kanban_classification_only_resolves_newer_candidates_and_is_cached() {
        let mut index = CreationsIndex::default();
        let old = file_node("old.md", 10);
        let new = file_node("new.md", 20);
        let newer = file_node("newer.md", 30);
        index.add_file(&old);
        index.add_file(&new);

        let first = index.next_kanban_candidate().unwrap();
        assert_eq!(first.rel_path, "new.md");
        // 新 Markdown 是普通笔记：不需要再读更旧的 old.md，因为还有未见过的 new。
        assert!(index.apply_kanban_verdict(&first, false));
        let second = index.next_kanban_candidate().unwrap();
        assert_eq!(second.rel_path, "old.md");
        assert!(index.apply_kanban_verdict(&second, true));
        assert!(index.next_kanban_candidate().is_none());
        assert_eq!(index.latest_creations()[0].path, "old.md");

        // 同版本不重复读：迁移到重建后的索引时直接复用分类结果。
        let cached = index.results_snapshot();
        let mut rebuilt = CreationsIndex::default();
        rebuilt.add_file(&old);
        rebuilt.add_file(&new);
        rebuilt.add_file(&newer);
        rebuilt.carry_kanban_results_from(&cached);
        assert_eq!(rebuilt.next_kanban_candidate().unwrap().rel_path, "newer.md");
        assert!(rebuilt.apply_kanban_verdict(&newer_key(), false));
        assert!(rebuilt.next_kanban_candidate().is_none());
        assert_eq!(rebuilt.latest_creations()[0].path, "old.md");

        // 已知看板被删除后，才应该继续检查更旧的待分类候选。
        rebuilt.remove_file(&old);
        assert!(rebuilt.latest_creations().is_empty() || rebuilt.latest_creations()[0].kind != "kanban");
    }

    fn newer_key() -> CreationFile {
        CreationFile::from_node(&file_node("newer.md", 30))
    }
}
