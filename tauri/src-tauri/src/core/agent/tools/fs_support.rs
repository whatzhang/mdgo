//! 文件工具底座：跨会话路径锁 + 跨平台原子写入/批量提交。
//!
//! 目标（不是“单次调用看起来原子”，而是并发与崩溃下的可预期行为）：
//!
//! - **进程内线性化**：同一路径（规范化后）的读改写由 [`lock_paths`] 串行化；多文件操作按
//!   排序后的锁顺序一次取齐，避免 A/B 两个并发批量操作互相死锁。注意这不能约束外部编辑器，
//!   外部并发由 `read` 的版本令牌 + `write/edit` 的 `expected_version` 检测。
//! - **原子替换**：先写同目录唯一临时文件、`fsync` 再 rename；POSIX 与 Windows 的
//!   `std::fs::rename` 都会替换已有目标（Windows 走 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`），
//!   旧实现“失败则删除目标再 rename”的窗口已移除。Unix 上再对父目录 `fsync`，保证目录项
//!   落盘；Windows 不支持目录 fsync，跳过。
//! - **批量事务**：多文件编辑先全部落临时文件，再逐文件替换；中途替换失败时尽力回滚已替换
//!   文件并清理临时文件。回滚是 best-effort（磁盘故障/权限变化无法完全保证），但不会再留下
//!   “校验都过、写到一半失败”的静默半成品。
//! - **跨平台**：只使用 `std` 与 `tokio`，不调用 Win32/Unix 专属 API；macOS 与 Windows 共用
//!   同一实现（唯一平台差异是目录 fsync 的 `cfg(unix)`）。

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// 把路径规范化为进程内锁键：存在则 canonicalize，不存在则规范化父目录 + 文件名；
/// Windows/macOS 默认大小写不敏感文件系统，统一小写，避免同一文件因大小写不同绕过锁。
pub fn lock_key(path: &Path) -> PathBuf {
    let resolved = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(_) => {
            let Some(name) = path.file_name() else {
                return normalize_case(path.to_path_buf());
            };
            match path.parent().and_then(|p| std::fs::canonicalize(p).ok()) {
                Some(parent) => parent.join(name),
                None => path.to_path_buf(),
            }
        }
    };
    normalize_case(resolved)
}

fn normalize_case(path: PathBuf) -> PathBuf {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let mut key = path.to_path_buf();
        // 只对 Unicode 可表示的路径做小写折叠；不可表示时保留原样（仍比完全不加锁安全）。
        if let Some(s) = path.to_str() {
            key = PathBuf::from(s.to_lowercase());
        }
        return key;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    path
}

fn lock_slots() -> &'static Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn slot_for(key: PathBuf) -> Arc<AsyncMutex<()>> {
    let mut map = lock_slots().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 512 {
        // 只有 map 自身持有 Arc 的条目可以安全移除：仍被 guard/等待者引用的条目保留。
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

/// 按规范路径获取顺序锁；返回的 guard 持有期间同路径的其它写操作会等待。
///
/// `paths` 可以包含重复/符号链接别名；内部会规范化、去重并排序后一次取齐。
pub async fn lock_paths(paths: &[PathBuf]) -> Vec<OwnedMutexGuard<()>> {
    let mut keys: Vec<PathBuf> = paths.iter().map(|p| lock_key(p)).collect();
    keys.sort();
    keys.dedup();
    let mut slots: Vec<Arc<AsyncMutex<()>>> = Vec::with_capacity(keys.len());
    for key in keys {
        slots.push(slot_for(key));
    }
    // 槽位已在 map 外持有；按排序后的顺序 await，避免锁顺序反转导致死锁。
    let mut guards = Vec::with_capacity(slots.len());
    for slot in slots {
        guards.push(slot.lock_owned().await);
    }
    guards
}

/// 同目录唯一临时文件（隐藏文件，避免被知识库枚举/索引当成正式文件）。
fn unique_temp_path(target: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".mdgo-tmp-{}-{}", std::process::id(), seq))
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        // 目录 fsync 在 macOS / Linux 均可用；Windows 不支持目录 File::open，故跳过。
        if let Ok(dir) = File::open(dir) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn sync_parent_dir(target: &Path) {
    if let Some(parent) = target.parent() {
        sync_dir(parent);
    }
}

fn is_transient_rename_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Interrupted {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_ACCESS_DENIED / ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
        return matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33));
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// 把已经写完并 sync 的临时文件替换到目标（Windows 短暂占用时有限重试）。
/// 不负责目录 fsync，由调用方按批/单文件统一处理。
fn replace_temp_raw(tmp: &Path, target: &Path) -> Result<(), String> {
    const DELAYS_MS: [u64; 4] = [0, 20, 60, 150];
    let mut last_err = String::new();
    for (i, delay) in DELAYS_MS.iter().enumerate() {
        if *delay > 0 {
            std::thread::sleep(Duration::from_millis(*delay));
        }
        match std::fs::rename(tmp, target) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                if i + 1 == DELAYS_MS.len() || !is_transient_rename_error(&e) {
                    break;
                }
            }
        }
    }
    Err(format!(
        "替换目标文件失败（{} -> {}）: {}",
        tmp.display(),
        target.display(),
        last_err
    ))
}

/// 单文件替换：rename 后立刻 fsync 父目录。
fn replace_temp(tmp: &Path, target: &Path) -> Result<(), String> {
    replace_temp_raw(tmp, target)?;
    sync_parent_dir(target);
    Ok(())
}

fn sync_unique_parent_dirs<'a>(targets: impl IntoIterator<Item = &'a Path>) {
    let parents: HashSet<&Path> = targets
        .into_iter()
        .filter_map(|p| p.parent())
        .collect();
    for parent in parents {
        // 目录 fsync 在 Windows 下是 no-op，在 Unix 下按目录去重执行一次。
        sync_dir(parent);
    }
}

/// 写临时文件 + fsync + 保留已有目标权限（若存在）。
fn prepare_temp(target: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let tmp = unique_temp_path(target);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("创建临时文件失败: {e}"))?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入临时文件失败: {e}"));
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("临时文件落盘失败: {e}"));
    }
    drop(file);
    // 保留已有文件的权限位；新建文件使用系统默认 umask。失败不阻断写入（权限继承是优化）。
    if let Ok(meta) = std::fs::metadata(target) {
        if meta.is_file() {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
    }
    Ok(tmp)
}

/// 原子写单个文件：临时文件 + fsync + rename（已有目标会被原子替换）。
pub fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = prepare_temp(target, bytes)?;
    if let Err(e) = replace_temp(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// 原子复制并校验：先把内容完整复制到临时文件，确认临时文件大小等于预期后才替换目标。
///
/// 任何源被并发改写/读取不完整的情况都会在 rename 前失败，旧的目标文件保持不动。
pub fn atomic_copy_file_checked(
    source: &Path,
    target: &Path,
    expected_len: u64,
) -> Result<u64, String> {
    let tmp = unique_temp_path(target);
    let result = (|| -> Result<u64, String> {
        let mut src = File::open(source).map_err(|e| format!("打开源文件失败: {e}"))?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("创建目标临时文件失败: {e}"))?;
        let copied = std::io::copy(&mut src, &mut dst)
            .map_err(|e| format!("复制文件失败: {e}"))?;
        if copied != expected_len {
            return Err(format!(
                "复制校验失败：已复制 {copied} 字节 ≠ 源文件大小 {expected_len} 字节（源文件可能在复制期间被修改）；目标未改动"
            ));
        }
        dst.sync_all().map_err(|e| format!("临时文件落盘失败: {e}"))?;
        drop(dst);
        if let Ok(meta) = std::fs::metadata(source) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        replace_temp(&tmp, target)?;
        Ok(copied)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 批量事务条目：`original` 为 `None` 表示目标原本不存在（回滚时删除）。
pub struct AtomicBatchEntry {
    target: PathBuf,
    temp: PathBuf,
    original: Option<Vec<u8>>,
}

/// 第一阶段：所有新内容先写临时文件并 fsync；任一失败清理全部临时文件，不触碰目标。
pub fn stage_write_batch(
    writes: &[(PathBuf, Vec<u8>, Option<Vec<u8>>)],
) -> Result<Vec<AtomicBatchEntry>, String> {
    let mut staged = Vec::with_capacity(writes.len());
    for (target, bytes, original) in writes {
        match prepare_temp(target, bytes) {
            Ok(temp) => staged.push(AtomicBatchEntry {
                target: target.clone(),
                temp,
                original: original.clone(),
            }),
            Err(e) => {
                for entry in &staged {
                    let _ = std::fs::remove_file(&entry.temp);
                }
                return Err(format!("{}: {}", target.display(), e));
            }
        }
    }
    Ok(staged)
}

/// 第二阶段：逐文件原子替换；失败时回滚已替换文件、清理未提交临时文件。
pub fn commit_write_batch(entries: Vec<AtomicBatchEntry>) -> Result<(), String> {
    let mut committed: Vec<usize> = Vec::new();
    for i in 0..entries.len() {
        let entry = &entries[i];
        // 目录 fsync 推迟到整批 rename 完成后按父目录去重执行，避免 N 次文件 = N 次目录 fsync。
        match replace_temp_raw(&entry.temp, &entry.target) {
            Ok(()) => committed.push(i),
            Err(e) => {
                let mut rollback_errors: Vec<String> = Vec::new();
                for &idx in committed.iter().rev() {
                    let done = &entries[idx];
                    let rollback = match &done.original {
                        Some(original) => atomic_write_file(&done.target, original),
                        None => match std::fs::remove_file(&done.target) {
                            Ok(()) => Ok(()),
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                            Err(err) => Err(format!("删除新文件失败: {err}")),
                        },
                    };
                    if let Err(err) = rollback {
                        rollback_errors.push(format!("{}: {err}", done.target.display()));
                    }
                }
                for entry in entries.iter().skip(i) {
                    let _ = std::fs::remove_file(&entry.temp);
                }
                sync_unique_parent_dirs(entries.iter().map(|e| e.target.as_path()));
                let rollback_note = if rollback_errors.is_empty() {
                    format!("已回滚此前 {} 个文件", committed.len())
                } else {
                    format!(
                        "回滚此前 {} 个文件时出现错误：{}",
                        committed.len(),
                        rollback_errors.join("；")
                    )
                };
                return Err(format!(
                    "批量写入失败（第 {} 个文件：{}）: {}；{}",
                    i + 1,
                    entry.target.display(),
                    e,
                    rollback_note
                ));
            }
        }
    }
    sync_unique_parent_dirs(entries.iter().map(|e| e.target.as_path()));
    Ok(())
}

/// 批量提交成功后的校验失败回滚：恢复原内容（原本不存在的目标删除）。
///
/// 返回无法回滚的目标及错误；调用方应把结果告知模型。best-effort，不掩盖回滚失败。
pub fn rollback_targets(targets: &[(PathBuf, Option<Vec<u8>>)]) -> Vec<String> {
    let mut errors = Vec::new();
    for (target, original) in targets.iter().rev() {
        let result = match original {
            Some(bytes) => atomic_write_file(target, bytes),
            None => match std::fs::remove_file(target) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!("删除新文件失败: {err}")),
            },
        };
        if let Err(err) = result {
            errors.push(format!("{}: {err}", target.display()));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn path_locks_are_serialized_and_support_nested_order() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        // 以不同顺序取 A/B：内部排序保证第二个等待者不需要反向锁即可推进。
        let g1 = lock_paths(&[a.clone(), b.clone()]).await;
        assert_eq!(g1.len(), 2);
        let waiter = {
            let a = a.clone();
            let b = b.clone();
            tokio::spawn(async move { lock_paths(&[b, a]).await })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!waiter.is_finished(), "同一路径锁未释放前第二个写者必须等待");
        drop(g1);
        let g2 = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("等待锁超时（可能发生锁顺序反转）")
            .expect("等待任务 panic");
        assert_eq!(g2.len(), 2);
    }

    #[test]
    fn atomic_write_replaces_existing_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("note.md");
        std::fs::write(&target, "old").unwrap();
        atomic_write_file(&target, b"new content").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new content");
        let leftover: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".mdgo-tmp-"))
            .collect();
        assert!(leftover.is_empty(), "临时文件应清理: {leftover:?}");
    }

    #[test]
    fn atomic_write_creates_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("new.md");
        atomic_write_file(&target, b"hello").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"hello");
    }

    #[test]
    fn batch_commit_replaces_all_and_rolls_back_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        let c = dir.path().join("c.md");
        std::fs::write(&a, "A0").unwrap();
        std::fs::write(&b, "B0").unwrap();
        std::fs::write(&c, "C0").unwrap();

        let writes = vec![
            (a.clone(), b"A1".to_vec(), Some(b"A0".to_vec())),
            (b.clone(), b"B1".to_vec(), Some(b"B0".to_vec())),
        ];
        let staged = stage_write_batch(&writes).unwrap();
        commit_write_batch(staged).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"A1");
        assert_eq!(std::fs::read(&b).unwrap(), b"B1");

        // 让第二个目标替换失败：把 b 改成目录（非空），rename 会失败。
        std::fs::remove_file(&b).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(b.join("blocker"), "x").unwrap();
        let writes = vec![
            (a.clone(), b"A2".to_vec(), Some(b"A1".to_vec())),
            (b.clone(), b"B2".to_vec(), Some(b"B1".to_vec())),
        ];
        let staged = stage_write_batch(&writes).unwrap();
        let err = commit_write_batch(staged).unwrap_err();
        assert!(err.contains("批量写入失败"), "{err}");
        assert_eq!(std::fs::read(&a).unwrap(), b"A1", "已替换文件必须回滚");
    }

    #[test]
    fn checked_copy_rejects_size_mismatch_without_touching_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("src.bin");
        let target = dir.path().join("dst.bin");
        std::fs::write(&source, b"hello").unwrap();
        std::fs::write(&target, b"old").unwrap();
        let err = atomic_copy_file_checked(&source, &target, 99).unwrap_err();
        assert!(err.contains("复制校验失败"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old", "校验失败不得覆盖旧目标");
        let leftover = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".mdgo-tmp-"))
            .count();
        assert_eq!(leftover, 0, "临时文件必须清理");
    }

    #[test]
    fn rollback_targets_restores_existing_and_removes_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.md");
        let created = dir.path().join("created.md");
        std::fs::write(&existing, b"new").unwrap();
        std::fs::write(&created, b"new").unwrap();
        let errors = rollback_targets(&[
            (existing.clone(), Some(b"old".to_vec())),
            (created.clone(), None),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(std::fs::read(&existing).unwrap(), b"old");
        assert!(!created.exists());
    }
}
