//! Full initial scan for the view snapshot.
//!
//! Directory walking is performed by `walkdir` without a depth limit. Metadata
//! fetching/classification is parallelized with Rayon, while the deterministic
//! tree assembly happens once in a linear pass.

use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use super::model::{
    name_of, normalize_rel_path, now_ms, system_time_to_ns, RootIndex, ScannedEntry,
};
use super::visibility::ViewVisibilityPolicy;

struct RawEntry {
    rel_path: String,
    abs_path: PathBuf,
    is_dir: bool,
}

pub fn scan_root(
    root_path: &Path,
    generation: u64,
    visibility: &ViewVisibilityPolicy,
) -> Result<RootIndex, String> {
    log::debug!(
        "[scan_view] scanner::scan_root 开始 root={} generation={}",
        root_path.display(), generation
    );
    let canon = fs::canonicalize(root_path)
        .map_err(|e| format!("解析根目录失败: {} ({})", root_path.display(), e))?;
    let meta = fs::metadata(&canon).map_err(|e| format!("读取根目录元数据失败: {}", e))?;
    if !meta.is_dir() {
        return Err(format!("根路径不是目录: {}", canon.display()));
    }
    let root_mtime_ns = meta
        .modified()
        .ok()
        .map(system_time_to_ns)
        .unwrap_or(0);
    let root_name = canon
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| canon.to_string_lossy().to_string());

    let mut raw_entries: Vec<RawEntry> = Vec::new();
    let walker = walkdir::WalkDir::new(&canon)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_symlink() {
                return false;
            }
            let Ok(rel) = entry.path().strip_prefix(&canon) else {
                return false;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            visibility.allows(&rel, entry.file_type().is_dir())
        });
    for item in walker {
        let entry = match item {
            Ok(entry) => entry,
            Err(error) => {
                return Err(format!(
                    "遍历目录失败 ({}): {}",
                    error
                        .path()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|| canon.to_string_lossy().to_string()),
                    error
                ));
            }
        };
        if entry.depth() == 0 || entry.file_type().is_symlink() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon) else {
            continue;
        };
        let Some(rel_path) = normalize_rel_path(&rel.to_string_lossy()) else {
            continue;
        };
        if rel_path.is_empty() {
            continue;
        }
        raw_entries.push(RawEntry {
            rel_path,
            abs_path: entry.path().to_path_buf(),
            is_dir: entry.file_type().is_dir(),
        });
    }
    log::debug!(
        "[scan_view] scanner 遍历完成 root={} raw_entries={}",
        canon.display(), raw_entries.len()
    );

    // `Vec::into_par_iter` is an indexed parallel iterator, so `collect`
    // preserves the pre-order needed for resolving parent directories.
    let scanned_results: Vec<Result<ScannedEntry, String>> = raw_entries
        .into_par_iter()
        .map(|raw| {
            let meta = fs::metadata(&raw.abs_path)
                .map_err(|e| format!("读取文件元数据失败 ({}): {}", raw.rel_path, e))?;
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
            Ok(ScannedEntry {
                name: name_of(&raw.rel_path).to_string(),
                rel_path: raw.rel_path,
                is_dir: raw.is_dir,
                mtime_ns,
                ctime_ns,
                size: if raw.is_dir { 0 } else { meta.len() },
            })
        })
        .collect();
    let scanned = scanned_results.into_iter().collect::<Result<Vec<_>, _>>()?;
    log::debug!(
        "[scan_view] scanner 元数据收集完成 root={} entries={}",
        canon.display(), scanned.len()
    );

    let index = RootIndex::from_scanned_entries(
        canon,
        root_name,
        root_mtime_ns,
        generation,
        now_ms(),
        scanned,
    )?;
    log::debug!(
        "[scan_view] scanner::scan_root 成功 generation={} files={} folders={} bytes={}",
        index.generation,
        index.stats().total_files,
        index.stats().total_folders,
        index.stats().total_size_bytes
    );
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::scan_view::visibility::ViewVisibilityPolicy;
    use std::io::Write;

    #[cfg(unix)]
    fn set_mtime(path: &Path, secs: u64) {
        use std::os::unix::fs::FileTimesExt;
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        f.set_times(std::fs::FileTimes::new().set_modified(t)).unwrap();
    }

    #[test]
    fn scan_root_finds_deep_entries_and_trash() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w")).unwrap();
        fs::write(root.join("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w/deep.txt"), "x").unwrap();
        fs::create_dir_all(root.join("mdgo_trash")).unwrap();
        fs::write(root.join("mdgo_trash/deleted.md"), "x").unwrap();
        fs::create_dir_all(root.join(".mdgo")).unwrap();
        fs::write(root.join(".mdgo/internal.json"), "x").unwrap();
        let idx = scan_root(root, 1, &ViewVisibilityPolicy::new()).unwrap();
        assert_eq!(idx.stats().total_files, 2);
        assert!(idx.dir_id("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w").is_some());
        assert!(idx.dir_id("mdgo_trash").is_some());
        assert!(idx.dir_id(".mdgo").is_none());
        let _ = std::fs::File::open("/dev/null").and_then(|mut f| f.write_all(b""));
    }
}
