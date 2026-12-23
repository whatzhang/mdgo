//! Separate visibility policies for UI snapshots and knowledge-base indexing.
//!
//! This split is deliberate:
//! - the UI tree shows `mdgo_trash` (the user still needs to see deleted files);
//! - the UI never exposes the internal `.mdgo` directory;
//! - indexing excludes both `.mdgo` and `mdgo_trash`.

use crate::core::db::utils::IgnoreMatcher;
use std::sync::Arc;

/// Default directory visibility patterns used by the left-hand file tree.
pub const VIEW_DIR_BLACKLIST: &[&str] = &[
    ".*/",
    "$*/",
    "mdgo_assets/",
    "node_modules/",
    "vendor/",
    "dist/",
    "build/",
    "target/",
    "__pycache__/",
];

/// Default file visibility patterns used by the left-hand file tree.
pub const VIEW_FILE_BLACKLIST: &[&str] = &[".*", "$*", "*.tmp", "*.log", "!.gitignore"];

/// Visibility policy for the user-facing tree snapshot.
#[derive(Clone, Debug)]
pub struct ViewVisibilityPolicy {
    matcher: Arc<IgnoreMatcher>,
}

impl ViewVisibilityPolicy {
    pub fn new() -> Self {
        let dirs = VIEW_DIR_BLACKLIST
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let files = VIEW_FILE_BLACKLIST
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        Self::from_rules(&dirs, &files)
    }

    /// Use the user-configured settings values for a specific root. `.mdgo`
    /// stays hidden regardless of user rules.
    pub fn from_rules(dir_patterns: &[String], file_patterns: &[String]) -> Self {
        Self {
            matcher: Arc::new(IgnoreMatcher::new(dir_patterns, file_patterns)),
        }
    }

    pub fn allows(&self, rel_path: &str, is_dir: bool) -> bool {
        let normalized = rel_path.replace('\\', "/");
        if normalized
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".mdgo"))
        {
            return false;
        }
        self.matcher.allows_path(&normalized, is_dir)
    }
}

impl Default for ViewVisibilityPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// Visibility policy for KB ingest/index scans.
///
/// The snapshot service does not use this policy itself; it exists so both
/// domains have an explicit type and cannot accidentally share settings.
#[allow(dead_code)]
pub struct IndexVisibilityPolicy {
    matcher: IgnoreMatcher,
}

#[allow(dead_code)]
impl IndexVisibilityPolicy {
    pub fn new(dir_blacklist: &[String], file_blacklist: &[String]) -> Self {
        Self {
            matcher: IgnoreMatcher::new(dir_blacklist, file_blacklist),
        }
    }

    pub fn allows(&self, rel_path: &str, is_dir: bool) -> bool {
        let normalized = rel_path.replace('\\', "/");
        if normalized
            .split('/')
            .any(|part| part.eq_ignore_ascii_case("mdgo_trash"))
        {
            return false;
        }
        self.matcher.allows_path(&normalized, is_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_shows_trash_but_hides_mdgo() {
        let policy = ViewVisibilityPolicy::new();
        assert!(policy.allows("mdgo_trash/deleted.md", false));
        assert!(policy.allows("mdgo_trash", true));
        assert!(!policy.allows(".mdgo/mdgo.db", false));
        assert!(!policy.allows(".mdgo", true));
        assert!(!policy.allows("node_modules/pkg/index.js", false));
        assert!(policy.allows("notes/a.md", false));
    }

    #[test]
    fn index_excludes_both_trash_and_mdgo() {
        let mut dirs = VIEW_DIR_BLACKLIST.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        dirs.push("mdgo_trash/".to_string());
        let files = VIEW_FILE_BLACKLIST.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let policy = IndexVisibilityPolicy::new(&dirs, &files);
        assert!(!policy.allows("mdgo_trash/deleted.md", false));
        assert!(!policy.allows(".mdgo/mdgo.db", false));
        assert!(policy.allows("notes/a.md", false));
    }
}
