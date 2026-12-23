//! Deterministic ordering rules for the knowledge-base file tree.
//!
//! Each directory keeps two ordered groups: child directories first by a
//! natural name ascending key, then files by edit time descending and name.

use std::cmp::Ordering;

use super::model::{NodeId, NodeKind};

/// Compare two names using numeric-aware natural ordering.
///
/// Inputs are expected to already be lower-cased for the primary comparison.
/// ASCII digit runs are compared by numeric value (leading zeroes ignored).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let a_start = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let a_sig = trim_leading_zeroes(&a[a_start..i]);
            let b_sig = trim_leading_zeroes(&b[b_start..j]);
            match a_sig.len().cmp(&b_sig.len()).then_with(|| a_sig.cmp(b_sig)) {
                Ordering::Equal => continue,
                other => return other,
            }
        }
        match a[i].cmp(&b[j]) {
            Ordering::Equal => {
                i += 1;
                j += 1;
            }
            other => return other,
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn trim_leading_zeroes(mut s: &[u8]) -> &[u8] {
    while s.len() > 1 && s[0] == b'0' {
        s = &s[1..];
    }
    s
}

/// Pre-computed comparison key for a file/directory name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameKey {
    lower: String,
    original: String,
}

impl NameKey {
    pub fn new(name: &str) -> Self {
        Self {
            lower: name.to_lowercase(),
            original: name.to_string(),
        }
    }
}

impl Ord for NameKey {
    fn cmp(&self, other: &Self) -> Ordering {
        natural_cmp(&self.lower, &other.lower)
            .then_with(|| self.original.cmp(&other.original))
    }
}

impl PartialOrd for NameKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Key used inside each directory's ordered child map.
///
/// `Ord` groups directories before files; directory mtime is intentionally not
/// part of the ordering (editing a file inside a folder must not move it).
/// `Eq` is defined through `Ord` so the two traits stay consistent when a
/// directory's cached mtime changes.
#[derive(Clone, Debug)]
pub struct ChildOrder {
    pub mtime_ns: i128,
    pub name: NameKey,
    pub kind: NodeKind,
    pub id: NodeId,
}

impl PartialEq for ChildOrder {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ChildOrder {}

impl ChildOrder {
    pub fn new(mtime_ns: i128, name: &str, kind: NodeKind, id: NodeId) -> Self {
        Self {
            mtime_ns,
            name: NameKey::new(name),
            kind,
            id,
        }
    }
}

impl Ord for ChildOrder {
    fn cmp(&self, other: &Self) -> Ordering {
        self.kind
            .cmp(&other.kind) // directories before files
            .then_with(|| match self.kind {
                NodeKind::Dir => self.name.cmp(&other.name),
                NodeKind::File => {
                    other.mtime_ns
                        .cmp(&self.mtime_ns)
                        .then_with(|| self.name.cmp(&other.name))
                }
            })
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for ChildOrder {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_is_numeric_and_deterministic() {
        let mut names = vec!["file10", "file2", "File1", "file02", "文件2", "文件10"];
        names.sort_by(|a, b| {
            NameKey::new(a)
                .cmp(&NameKey::new(b))
                .then_with(|| a.cmp(b))
        });
        assert_eq!(names, vec!["File1", "file02", "file2", "file10", "文件2", "文件10"]);
    }

    #[test]
    fn child_order_groups_dirs_by_name_then_files_by_mtime() {
        let mut a = vec![
            ChildOrder::new(10, "b", NodeKind::File, 1),
            ChildOrder::new(20, "z", NodeKind::Dir, 2),
            ChildOrder::new(10, "a", NodeKind::File, 3),
            ChildOrder::new(5, "a", NodeKind::Dir, 4),
            ChildOrder::new(99, "y", NodeKind::File, 5),
        ];
        a.sort();
        assert_eq!(a.iter().map(|x| x.id).collect::<Vec<_>>(), vec![4, 2, 5, 3, 1]);
    }

    #[test]
    fn directory_order_and_eq_ignore_mtime() {
        let old = ChildOrder::new(1, "docs", NodeKind::Dir, 7);
        let new = ChildOrder::new(999, "docs", NodeKind::Dir, 7);
        assert_eq!(old.cmp(&new), Ordering::Equal);
        assert_eq!(old, new);

        let file_old = ChildOrder::new(1, "a.md", NodeKind::File, 8);
        let file_new = ChildOrder::new(2, "a.md", NodeKind::File, 8);
        assert_ne!(file_old, file_new);
    }
}
