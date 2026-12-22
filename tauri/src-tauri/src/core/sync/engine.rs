use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{stream, StreamExt};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use super::ignore::IgnoreMatcher;
use super::remote::RemoteProvider;
use super::types::{IndexEntry, LocalEntry, RemoteEntry, SyncIndex, SyncProgress, SyncTask};
use super::types::{MODE_LOCAL, MODE_REMOTE};
use crate::core::sync::types::SyncRun;

#[derive(Debug, Default)]
pub struct EngineResult {
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub uploaded_files: Vec<String>,
    pub downloaded_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub cancelled: bool,
}

fn cancelled_result() -> EngineResult {
    EngineResult {
        cancelled: true,
        ..Default::default()
    }
}

async fn wait_cancel(cancel: Arc<AtomicBool>) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[derive(Clone)]
struct WorkItem {
    rel: String,
    action: Action,
    local: Option<LocalEntry>,
    remote: Option<RemoteEntry>,
}

struct WorkOutcome {
    rel: String,
    action: Action,
    index: Option<IndexEntry>,
    remove: bool,
    error: Option<String>,
}

pub async fn run(
    task: &SyncTask,
    remote: &dyn RemoteProvider,
    index: &mut SyncIndex,
    base_dir: &Path,
    cancel: Arc<AtomicBool>,
    progress: impl Fn(&SyncProgress) + Send + Sync,
) -> Result<EngineResult, String> {
    let root = PathBuf::from(&task.root_path);
    if !root.is_dir() {
        return Err(format!("文档库不存在或不可访问: {}", task.root_path));
    }

    let concurrency = transfer_concurrency(&task.provider);
    let full_hash = env_bool("MDGO_SYNC_FULL_HASH", false);
    let run_started = std::time::Instant::now();
    log::info!(
        "[云同步] 引擎配置：并发={} 增量哈希={}",
        concurrency,
        !full_hash
    );

    // 云同步只使用任务自身配置，不附加 `.mdgo/`、`.mdgo-trash/` 等内置排除规则。
    let matcher = Arc::new(IgnoreMatcher::from_task_config(
        &task.ignore_dirs,
        &task.ignore_files,
    ));
    progress(&SyncProgress {
        phase: "scan_local".into(),
        total: 0,
        current: "扫描本地文档…".into(),
        ..Default::default()
    });

    let root_clone = root.clone();
    let matcher_clone = matcher.clone();
    let index_snapshot = index.clone();
    let local_vec = tokio::task::spawn_blocking(move || {
        scan_local(&root_clone, &matcher_clone, &index_snapshot, full_hash)
    })
    .await
    .map_err(|e| e.to_string())??;
    if cancel.load(Ordering::Relaxed) {
        log::info!("[云同步] 本地扫描后检测到取消");
        return Ok(cancelled_result());
    }

    let local: BTreeMap<String, LocalEntry> = local_vec
        .iter()
        .filter(|e| e.kind == "file")
        .map(|e| (e.rel_path.clone(), e.clone()))
        .collect();
    log::info!("[云同步] 本地扫描完成：{} 个文件", local.len());
    eprintln!("[云同步] 本地扫描完成：{} 个文件", local.len());
    let scan_ms = run_started.elapsed().as_millis();

    let local_dirs: BTreeSet<String> = local_vec
        .iter()
        .filter(|e| e.kind == "dir")
        .map(|e| e.rel_path.clone())
        .collect();

    progress(&SyncProgress {
        phase: "scan_remote".into(),
        total: 0,
        current: "读取云端列表…".into(),
        ..Default::default()
    });

    let remote_vec = tokio::select! {
        result = remote.list() => result?,
        _ = wait_cancel(cancel.clone()) => {
            log::info!("[云同步] 读取云端列表时检测到取消");
            return Ok(cancelled_result());
        }
    };
    log::info!("[云同步] 云端扫描完成：{} 个条目", remote_vec.len());
    eprintln!("[云同步] 云端扫描完成：{} 个条目", remote_vec.len());
    let remote_ms = run_started.elapsed().as_millis();

    progress(&SyncProgress {
        phase: "planning".into(),
        total: 0,
        current: String::new(),
        ..Default::default()
    });

    let remote_dirs: BTreeSet<String> = remote_vec
        .iter()
        .filter(|e| e.kind == "dir" && safe_rel(&e.rel_path))
        .filter(|e| !matcher.is_ignored(&e.rel_path, true))
        .map(|e| e.rel_path.clone())
        .collect();
    let remote_dir_entries: Vec<RemoteEntry> = remote_vec
        .iter()
        .filter(|e| e.kind == "dir" && safe_rel(&e.rel_path))
        .filter(|e| !matcher.is_ignored(&e.rel_path, true))
        .cloned()
        .collect();
    remote.seed_remote_dirs(&remote_dir_entries).await;
    // 预热根目录（Google Drive 需要根文件夹 ID；WebDAV 为空操作）。
    log::info!("[云同步] 正在准备远端根目录与目录缓存");
    if let Err(e) = remote.ensure_dir("").await {
        log::warn!("[云同步] 预热远端根目录失败：{e}");
    }
    log::info!("[云同步] 远端根目录与目录缓存准备完成");
    let remote_map: BTreeMap<String, RemoteEntry> = remote_vec
        .into_iter()
        .filter(|e| safe_rel(&e.rel_path))
        .filter(|e| !matcher.is_ignored(&e.rel_path, e.kind == "dir"))
        .filter(|e| e.kind == "file")
        .map(|e| (e.rel_path.clone(), e))
        .collect();

    // 空目录也属于同步范围：只按同步方向在目标端创建（不做反向操作）。
    let mode = normalize_mode(Some(task.mode.as_str()));
    log::info!(
        "[云同步] 目录准备（方向 {}）：本地 {} 个，云端 {} 个",
        mode,
        local_dirs.len(),
        remote_dirs.len()
    );
    if mode == MODE_LOCAL {
        for rel in local_dirs.difference(&remote_dirs) {
            if let Err(e) = remote.ensure_dir(rel).await {
                log::warn!("[云同步] 创建远端目录失败 {rel}: {e}");
            }
        }
    } else {
        for rel in remote_dirs.difference(&local_dirs) {
            let dest = root.join(rel);
            if let Err(e) = tokio::fs::create_dir_all(&dest).await {
                log::warn!("[云同步] 创建本地目录失败 {rel}: {e}");
            }
        }
    }
    log::info!("[云同步] 目录准备完成");

    let mut paths: Vec<String> = local.keys().chain(remote_map.keys()).cloned().collect();
    paths.sort();
    paths.dedup();
    let total = paths.len();

    let mut items = Vec::with_capacity(total);
    for rel in paths {
        let local_entry = local.get(&rel).cloned();
        let remote_entry = remote_map.get(&rel).cloned();
        let idx = index.entries.get(&rel);
        let action = decide(task, local_entry.as_ref(), remote_entry.as_ref(), idx);
        items.push(WorkItem {
            rel,
            action,
            local: local_entry,
            remote: remote_entry,
        });
    }
    log::info!("[云同步] 待处理文件计划：{} 个", items.len());
    progress(&SyncProgress {
        phase: "sync".into(),
        done: 0,
        total,
        current: String::new(),
        ..Default::default()
    });

    let mut result = EngineResult::default();
    let mut done = 0usize;
    let work = stream::iter(items)
        .map(|item| execute(remote, &root, base_dir, item))
        .buffer_unordered(concurrency);
    futures_util::pin_mut!(work);

    loop {
        let next = tokio::select! {
            next = work.next() => next,
            _ = wait_cancel(cancel.clone()) => {
                log::info!("[云同步] 文件处理阶段检测到取消");
                result.cancelled = true;
                break;
            }
        };
        let Some(outcome) = next else { break };
        done += 1;
        let current = outcome.rel.clone();
        apply_outcome(outcome, index, &mut result);
        progress(&SyncProgress {
            phase: "sync".into(),
            done,
            total,
            current,
            uploaded: result.uploaded,
            downloaded: result.downloaded,
            deleted: result.deleted,
        });
    }

    progress(&SyncProgress {
        phase: "done".into(),
        done,
        total,
        current: String::new(),
        uploaded: result.uploaded,
        downloaded: result.downloaded,
        deleted: result.deleted,
    });
    log::info!(
        "[云同步] 同步计划完成：路径={} 上传={} 下载={} 删除={} 失败={} 取消={} 本地扫描={}ms 云端扫描={}ms 总耗时={}ms",
        total,
        result.uploaded,
        result.downloaded,
        result.deleted,
        result.errors.len(),
        result.cancelled,
        scan_ms,
        remote_ms - scan_ms,
        run_started.elapsed().as_millis()
    );
    eprintln!(
        "[云同步] 同步计划完成：路径={} 上传={} 下载={} 删除={} 失败={} 取消={}",
        total,
        result.uploaded,
        result.downloaded,
        result.deleted,
        result.errors.len(),
        result.cancelled
    );
    Ok(result)
}

fn transfer_concurrency(provider: &str) -> usize {
    // 生产回滚开关：设置 MDGO_SYNC_CONCURRENCY=1 可恢复完全串行同步。
    if let Ok(raw) = std::env::var("MDGO_SYNC_CONCURRENCY") {
        if let Ok(value) = raw.parse::<usize>() {
            return value.clamp(1, 32);
        }
    }
    if provider == "google" { 4 } else { 6 }
}

fn env_bool(name: &str, fallback: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => fallback,
    }
}

async fn execute(
    remote: &dyn RemoteProvider,
    root: &Path,
    base_dir: &Path,
    item: WorkItem,
) -> WorkOutcome {
    let WorkItem { rel, action, local, remote: remote_entry } = item;
    let failure = |error: String| WorkOutcome {
        rel: rel.clone(),
        action,
        index: None,
        remove: false,
        error: Some(error),
    };

    match action {
        Action::Skip => {
            let index = match (local.as_ref(), remote_entry.as_ref()) {
                (Some(local), Some(remote)) => Some(index_entry(local, remote)),
                _ => None,
            };
            WorkOutcome { rel, action, index, remove: false, error: None }
        }
        Action::Upload => {
            let Some(local) = local.as_ref() else {
                return failure("本地文件不存在".into());
            };
            match upload_file(remote, root, local, remote_entry.as_ref()).await {
                Ok(index) => WorkOutcome { rel, action, index: Some(index), remove: false, error: None },
                Err(e) => failure(e),
            }
        }
        Action::Download => {
            let Some(remote_entry) = remote_entry.as_ref() else {
                return failure("云端文件不存在".into());
            };
            // 反向同步以云端为准：下载前先把本地副本移入应用回收站，
            // 避免本地未同步的修改被静默覆盖（可恢复）。
            if let Some(local) = local.as_ref() {
                if let Err(e) = trash_local(base_dir, root, &local.rel_path).await {
                    log::warn!("[云同步] 下载前备份本地副本失败 {}: {e}", local.rel_path);
                }
            }
            match download_file(remote, root, remote_entry).await {
                Ok(index) => WorkOutcome { rel, action, index: Some(index), remove: false, error: None },
                Err(e) => failure(e),
            }
        }
        Action::DeleteLocal => {
            let Some(local) = local.as_ref() else {
                return failure("本地文件不存在".into());
            };
            match trash_local(base_dir, root, &local.rel_path).await {
                Ok(()) => WorkOutcome { rel, action, index: None, remove: true, error: None },
                Err(e) => failure(e),
            }
        }
        Action::DeleteRemote => {
            let Some(remote_entry) = remote_entry.as_ref() else {
                return failure("云端文件不存在".into());
            };
            match remote.delete(remote_entry).await {
                Ok(()) => WorkOutcome { rel, action, index: None, remove: true, error: None },
                Err(e) => failure(e),
            }
        }
        Action::DropIndex => WorkOutcome { rel, action, index: None, remove: true, error: None },
    }
}

fn apply_outcome(outcome: WorkOutcome, index: &mut SyncIndex, result: &mut EngineResult) {
    if let Some(error) = outcome.error {
        result.errors.push(format!("{}: {error}", outcome.rel));
        return;
    }
    if outcome.remove {
        index.entries.remove(&outcome.rel);
    }
    if let Some(entry) = outcome.index {
        index.entries.insert(outcome.rel.clone(), entry);
    }
    match outcome.action {
        Action::Upload => {
            result.uploaded += 1;
            result.uploaded_files.push(outcome.rel);
        }
        Action::Download => {
            result.downloaded += 1;
            result.downloaded_files.push(outcome.rel);
        }
        Action::DeleteLocal | Action::DeleteRemote => {
            result.deleted += 1;
            result.deleted_files.push(outcome.rel);
        }
        Action::DropIndex => {} // 仅清理索引，不算删除
        Action::Skip => result.skipped += 1,
    }
}

/// 同步方向归一：仅接受 local / remote；历史值（merge 等）迁移为 local。
pub fn normalize_mode(mode: Option<&str>) -> String {
    match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
        Some(MODE_REMOTE) => MODE_REMOTE.to_string(),
        _ => MODE_LOCAL.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Skip,
    Upload,
    Download,
    DeleteLocal,
    DeleteRemote,
    DropIndex,
}

/// 单向同步决策（源端为准，目标端镜像）：
///
/// - `local`（单向：本地→云端）：只上传；从不下载；本地删除会删除云端对应文件。
/// - `remote`（反向：云端→本地）：只下载；从不上传；云端删除会把本地文件移入应用回收站。
/// - 目标端"从未同步过"的独有文件不删除（首次同步安全，避免误删目标端已有内容）。
/// - 双方都无、索引仍有记录 → 仅清理索引（DropIndex）。
fn decide(
    task: &SyncTask,
    local: Option<&LocalEntry>,
    remote: Option<&RemoteEntry>,
    idx: Option<&IndexEntry>,
) -> Action {
    let remote_mode = normalize_mode(Some(task.mode.as_str())) == MODE_REMOTE;
    match (local, remote, idx) {
        (Some(_), Some(_), None) => {
            if remote_mode { Action::Download } else { Action::Upload }
        }
        (Some(local), Some(remote), Some(idx)) => {
            let local_changed = local.hash != idx.local_hash;
            let remote_changed = remote.rev != idx.remote_rev;
            if !local_changed && !remote_changed {
                Action::Skip
            } else if remote_mode {
                Action::Download // 反向：云端为准
            } else {
                Action::Upload // 单向：本地为准
            }
        }
        (Some(_), None, None) => {
            if remote_mode {
                Action::Skip // 本地独有且从未同步：反向模式下保留，不误删
            } else {
                Action::Upload
            }
        }
        (Some(_), None, Some(_)) => {
            if remote_mode {
                Action::DeleteLocal // 云端删除传播到本地（进回收站）
            } else {
                Action::Upload // 云端被删：以本地为准重新上传
            }
        }
        (None, Some(_), None) => {
            if remote_mode {
                Action::Download
            } else {
                Action::Skip // 云端独有且从未同步：单向模式下保留，不误删
            }
        }
        (None, Some(_), Some(_)) => {
            if remote_mode {
                Action::Download // 本地缺失：以云端为准补齐
            } else {
                Action::DeleteRemote // 本地删除传播到云端
            }
        }
        (None, None, Some(_)) => Action::DropIndex,
        (None, None, None) => Action::Skip,
    }
}

fn scan_local(
    root: &Path,
    matcher: &IgnoreMatcher,
    index: &SyncIndex,
    full_hash: bool,
) -> Result<Vec<LocalEntry>, String> {
    let mut out = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        let rel = e
            .path()
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let dir = e.file_type().is_dir();
        !matcher.is_ignored(&rel, dir)
    }) {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.depth() == 0 {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        if entry.file_type().is_dir() {
            out.push(LocalEntry {
                rel_path: rel,
                kind: "dir".into(),
                size: 0,
                mtime: 0,
                mtime_ns: 0,
                hash: String::new(),
            });
        } else if entry.file_type().is_file() {
            let (mtime, mtime_ns) = file_mtime(&meta);
            let cached = if full_hash { None } else { index.entries.get(&rel) };
            let hash = match cached {
                Some(idx)
                    if idx.kind == "file"
                        && idx.local_size == meta.len()
                        && idx.local_mtime_ns > 0
                        && idx.local_mtime_ns == mtime_ns
                        && !idx.local_hash.is_empty() =>
                {
                    idx.local_hash.clone()
                }
                _ => String::new(),
            };
            out.push(LocalEntry {
                rel_path: rel,
                kind: "file".into(),
                size: meta.len(),
                mtime,
                mtime_ns,
                hash,
            });
        }
    }

    // 只对新增或变化的文件计算 SHA-256；未变化文件直接复用索引中的哈希。
    let parallel_hash = out
        .par_iter_mut()
        .filter(|e| e.kind == "file" && e.hash.is_empty())
        .try_for_each(|entry| -> Result<(), String> {
            entry.hash = hash_file(&root.join(&entry.rel_path))?;
            Ok(())
        });
    if let Err(e) = parallel_hash {
        // Rayon 失败时回退到单线程逐文件哈希，避免整次同步直接失败。
        log::warn!("[云同步] 并行哈希失败，回退串行：{e}");
        for entry in out
            .iter_mut()
            .filter(|e| e.kind == "file" && e.hash.is_empty())
        {
            entry.hash = hash_file(&root.join(&entry.rel_path))?;
        }
    }
    Ok(out)
}

fn file_mtime(meta: &std::fs::Metadata) -> (i64, u64) {
    let duration = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    match duration {
        Some(d) => (d.as_secs() as i64, d.as_nanos() as u64),
        None => (0, 0),
    }
}

fn index_entry(local: &LocalEntry, remote: &RemoteEntry) -> IndexEntry {
    IndexEntry {
        kind: "file".into(),
        local_hash: local.hash.clone(),
        local_size: local.size,
        local_mtime: local.mtime,
        local_mtime_ns: local.mtime_ns,
        remote_rev: remote.rev.clone(),
        remote_id: remote.id.clone(),
        remote_size: remote.size,
    }
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 256 * 1024];
    loop {
        use std::io::Read;
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

async fn upload_file(
    remote: &dyn RemoteProvider,
    root: &Path,
    local: &LocalEntry,
    existing: Option<&RemoteEntry>,
) -> Result<IndexEntry, String> {
    if !safe_rel(&local.rel_path) {
        return Err("非法本地路径".into());
    }
    let full = root.join(&local.rel_path);
    let entry = remote
        .upload_with_existing(&local.rel_path, &full, existing)
        .await?;
    Ok(IndexEntry {
        kind: "file".into(),
        local_hash: local.hash.clone(),
        local_size: local.size,
        local_mtime: local.mtime,
        local_mtime_ns: local.mtime_ns,
        remote_rev: entry.rev,
        remote_id: entry.id,
        remote_size: entry.size,
    })
}

async fn download_file(
    remote: &dyn RemoteProvider,
    root: &Path,
    remote_entry: &RemoteEntry,
) -> Result<IndexEntry, String> {
    if !safe_rel(&remote_entry.rel_path) {
        return Err("远端返回了非法路径".into());
    }
    let dest = root.join(&remote_entry.rel_path);
    remote.download(remote_entry, &dest).await?;
    let meta = tokio::fs::metadata(&dest).await.map_err(|e| e.to_string())?;
    let path = dest.clone();
    let hash = tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(|e| e.to_string())??;
    let (mtime, mtime_ns) = file_mtime(&meta);
    Ok(IndexEntry {
        kind: "file".into(),
        local_hash: hash,
        local_size: meta.len(),
        local_mtime: mtime,
        local_mtime_ns: mtime_ns,
        remote_rev: remote_entry.rev.clone(),
        remote_id: remote_entry.id.clone(),
        remote_size: remote_entry.size,
    })
}

async fn trash_local(base_dir: &Path, root: &Path, rel: &str) -> Result<(), String> {
    if !safe_rel(rel) {
        return Err("非法本地路径".into());
    }
    let stamp = format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let dest = base_dir.join("trash").join(stamp).join(rel);
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
    }
    let src = root.join(rel);
    match tokio::fs::rename(&src, &dest).await {
        Ok(()) => Ok(()),
        Err(_) => {
            tokio::fs::copy(&src, &dest)
                .await
                .map_err(|e| format!("移动本地文件到回收站失败: {e}"))?;
            tokio::fs::remove_file(&src)
                .await
                .map_err(|e| format!("删除已备份文件失败: {e}"))
        }
    }
}

pub fn safe_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\0') {
        return false;
    }
    let p = Path::new(rel);
    p.components().all(|c| {
        matches!(
            c,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    })
}

pub fn new_run(status: &str) -> SyncRun {
    SyncRun {
        id: format!("run_{}", uuid::Uuid::new_v4()),
        started_at: chrono::Utc::now().timestamp(),
        status: status.to_string(),
        ..Default::default()
    }
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(mode: &str) -> SyncTask {
        SyncTask {
            id: "t".into(), root_path: "/tmp".into(), name: "t".into(),
            provider: "webdav".into(), account: String::new(), remote_root: String::new(),
            webdav_url: String::new(), webdav_username: String::new(),
            google_client_id: String::new(), ignore_dirs: vec![], ignore_files: vec![],
            mode: mode.into(), paused: false, created_at: 0,
        }
    }

    fn local(hash: &str) -> LocalEntry {
        LocalEntry { rel_path: "a.md".into(), kind: "file".into(), size: 1, mtime: 1, mtime_ns: 1, hash: hash.into() }
    }

    fn remote(rev: &str) -> RemoteEntry {
        RemoteEntry { rel_path: "a.md".into(), kind: "file".into(), size: 1, rev: rev.into(), id: "r".into() }
    }

    fn index(hash: &str, rev: &str) -> IndexEntry {
        IndexEntry { kind: "file".into(), local_hash: hash.into(), local_size: 1, local_mtime: 1, local_mtime_ns: 1, remote_rev: rev.into(), remote_id: "r".into(), remote_size: 1 }
    }

    #[test]
    fn decides_one_way_local_mode() {
        let t = task("local");
        // 新文件：本地→云端上传；云端独有（从未同步）保留
        assert_eq!(decide(&t, Some(&local("h1")), None, None), Action::Upload);
        assert_eq!(decide(&t, None, Some(&remote("r1")), None), Action::Skip);
        // 双方都有但无索引：本地为准上传
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), None), Action::Upload);
        // 双方都未变化：跳过
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Skip);
        // 任一端变化（含仅云端变化）：本地为准上传
        assert_eq!(decide(&t, Some(&local("h2")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Upload);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r2")), Some(&index("h1", "r1"))), Action::Upload);
        // 本地删除（索引存在）→ 删除云端副本
        assert_eq!(decide(&t, None, Some(&remote("r1")), Some(&index("h1", "r1"))), Action::DeleteRemote);
        // 云端被外部删除但本地仍在 → 以本地为准重新上传
        assert_eq!(decide(&t, Some(&local("h1")), None, Some(&index("h1", "r1"))), Action::Upload);
        // 双方都不存在 → 清理索引
        assert_eq!(decide(&t, None, None, Some(&index("h1", "r1"))), Action::DropIndex);
        assert_eq!(decide(&t, None, None, None), Action::Skip);
    }

    #[test]
    fn decides_reverse_mode_remote_wins() {
        let t = task("remote");
        // 本地独有且从未同步：保留（不误删）
        assert_eq!(decide(&t, Some(&local("h1")), None, None), Action::Skip);
        assert_eq!(decide(&t, None, Some(&remote("r1")), None), Action::Download);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), None), Action::Download);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Skip);
        // 任一端变化：云端为准下载
        assert_eq!(decide(&t, Some(&local("h2")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Download);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r2")), Some(&index("h1", "r1"))), Action::Download);
        // 本地缺失但云端存在（索引存在）→ 补齐下载
        assert_eq!(decide(&t, None, Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Download);
        // 云端删除（源端删除）→ 本地移入回收站
        assert_eq!(decide(&t, Some(&local("h1")), None, Some(&index("h1", "r1"))), Action::DeleteLocal);
        assert_eq!(decide(&t, None, None, Some(&index("h1", "r1"))), Action::DropIndex);
    }

    #[test]
    fn legacy_mode_migrates_to_local() {
        assert_eq!(normalize_mode(Some("merge")), "local");
        assert_eq!(normalize_mode(Some("")), "local");
        assert_eq!(normalize_mode(None), "local");
        assert_eq!(normalize_mode(Some("local")), "local");
        assert_eq!(normalize_mode(Some("remote")), "remote");
        assert_eq!(normalize_mode(Some("REMOTE")), "remote");
    }

    #[test]
    fn paths_cannot_escape_root() {
        assert!(safe_rel("notes/a.md"));
        assert!(!safe_rel("../a.md"));
        assert!(!safe_rel("notes/../../a.md"));
        assert!(!safe_rel("/abs"));
        assert!(!safe_rel(""));
    }

    struct FakeRemote {
        files: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
    }

    #[async_trait::async_trait]
    impl RemoteProvider for FakeRemote {
        async fn list(&self) -> Result<Vec<RemoteEntry>, String> {
            Ok(self.files.lock().unwrap().iter().map(|(k, v)| RemoteEntry {
                rel_path: k.clone(), kind: "file".into(), size: v.len() as u64,
                rev: format!("rev:{}", v.len()), id: k.clone(),
            }).collect())
        }
        async fn download(&self, entry: &RemoteEntry, dest: &Path) -> Result<(), String> {
            let bytes = self.files.lock().unwrap().get(&entry.rel_path).cloned().ok_or("missing")?;
            if let Some(p) = dest.parent() { std::fs::create_dir_all(p).map_err(|e| e.to_string())?; }
            std::fs::write(dest, bytes).map_err(|e| e.to_string())
        }
        async fn upload(&self, rel_path: &str, local: &Path) -> Result<RemoteEntry, String> {
            let bytes = std::fs::read(local).map_err(|e| e.to_string())?;
            self.files.lock().unwrap().insert(rel_path.to_string(), bytes.clone());
            Ok(RemoteEntry { rel_path: rel_path.into(), kind: "file".into(), size: bytes.len() as u64, rev: format!("rev:{}", bytes.len()), id: rel_path.into() })
        }
        async fn delete(&self, entry: &RemoteEntry) -> Result<(), String> {
            self.files.lock().unwrap().remove(&entry.rel_path);
            Ok(())
        }
        async fn ensure_dir(&self, _rel_path: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn incremental_scan_reuses_unchanged_hash() {
        let tmp = std::env::temp_dir().join(format!("mdgo-scan-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("a.md");
        std::fs::write(&path, "content").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let (mtime, mtime_ns) = file_mtime(&meta);
        let mut index = SyncIndex::default();
        index.entries.insert("a.md".into(), IndexEntry {
            kind: "file".into(),
            local_hash: "cached-hash".into(),
            local_size: meta.len(),
            local_mtime: mtime,
            local_mtime_ns: mtime_ns,
            remote_rev: "r".into(),
            remote_id: "id".into(),
            remote_size: meta.len(),
        });
        let matcher = IgnoreMatcher::new(&[], &[]);
        let entries = scan_local(&tmp, &matcher, &index, false).unwrap();
        assert_eq!(entries[0].hash, "cached-hash");

        let entries = scan_local(&tmp, &matcher, &index, true).unwrap();
        assert_eq!(entries[0].hash, hash_file(&path).unwrap());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn empty_ignore_config_syncs_mdgo_and_trash_directories() {
        let tmp = std::env::temp_dir().join(format!("mdgo-sync-internal-test-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("kb");
        let base = tmp.join("data");
        std::fs::create_dir_all(root.join(".mdgo")).unwrap();
        std::fs::create_dir_all(root.join(".mdgo-trash")).unwrap();
        std::fs::write(root.join(".mdgo/mdgo.db"), "local-db").unwrap();
        std::fs::write(root.join(".mdgo-trash/old.md"), "local-trash").unwrap();
        std::fs::write(root.join("note.md"), "local-note").unwrap();
        let remote = FakeRemote { files: std::sync::Mutex::new(BTreeMap::new()) };
        let task = SyncTask {
            id: "t".into(), root_path: root.to_string_lossy().to_string(), name: "t".into(),
            provider: "webdav".into(), account: String::new(), remote_root: "mdgo".into(),
            webdav_url: String::new(), webdav_username: String::new(),
            google_client_id: String::new(), ignore_dirs: vec![], ignore_files: vec![],
            mode: "local".into(), paused: false, created_at: 0,
        };
        let mut index = SyncIndex::default();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));

        let result = run(&task, &remote, &mut index, &base, cancel, |_| {}).await.unwrap();
        assert_eq!(result.uploaded, 3);
        let files = remote.files.lock().unwrap();
        assert!(files.contains_key(".mdgo/mdgo.db"));
        assert!(files.contains_key(".mdgo-trash/old.md"));
        assert!(files.contains_key("note.md"));
        drop(files);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn one_way_local_sync_uploads_updates_and_propagates_deletes() {
        let tmp = std::env::temp_dir().join(format!("mdgo-sync-test-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("kb");
        let base = tmp.join("data");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.md"), "local-a").unwrap();
        std::fs::write(root.join("sub/b.txt"), "local-b").unwrap();
        let remote = FakeRemote { files: std::sync::Mutex::new(BTreeMap::new()) };
        let task = SyncTask {
            id: "t".into(), root_path: root.to_string_lossy().to_string(), name: "t".into(),
            provider: "webdav".into(), account: String::new(), remote_root: "mdgo".into(),
            webdav_url: String::new(), webdav_username: String::new(),
            google_client_id: String::new(), ignore_dirs: vec![], ignore_files: vec![],
            mode: "local".into(), paused: false, created_at: 0,
        };
        let mut index = SyncIndex::default();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));

        // 首次同步：本地 → 云端上传 2 个文件
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.uploaded, 2);
        assert_eq!(result.downloaded, 0);
        assert!(remote.files.lock().unwrap().contains_key("a.md"));
        assert!(remote.files.lock().unwrap().contains_key("sub/b.txt"));

        // 云端独有且从未同步：单向模式不下载、不删除
        remote.files.lock().unwrap().insert("remote.md".into(), b"remote".to_vec());
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.downloaded, 0);
        assert_eq!(result.deleted, 0);
        assert!(remote.files.lock().unwrap().contains_key("remote.md"));
        assert!(!root.join("remote.md").exists());

        // 本地修改 + 本地删除：修改上传覆盖、删除传播到云端
        std::fs::write(root.join("a.md"), "local-a2").unwrap();
        std::fs::remove_file(root.join("sub/b.txt")).unwrap();
        let result = run(&task, &remote, &mut index, &base, cancel, |_| {}).await.unwrap();
        assert_eq!(result.uploaded, 1);
        assert_eq!(result.deleted, 1);
        assert_eq!(
            remote.files.lock().unwrap().get("a.md").map(|v| v.as_slice()),
            Some("local-a2".as_bytes())
        );
        assert!(!remote.files.lock().unwrap().contains_key("sub/b.txt"));
        // 本地文件从不被云端覆盖
        assert_eq!(std::fs::read(root.join("a.md")).unwrap(), b"local-a2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn reverse_sync_downloads_remote_wins_and_trashes_local() {
        let tmp = std::env::temp_dir().join(format!("mdgo-sync-rev-test-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("kb");
        let base = tmp.join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "local-a").unwrap();
        let remote = FakeRemote { files: std::sync::Mutex::new(BTreeMap::new()) };
        remote.files.lock().unwrap().insert("a.md".into(), b"remote-a".to_vec());
        let task = SyncTask {
            id: "t".into(), root_path: root.to_string_lossy().to_string(), name: "t".into(),
            provider: "webdav".into(), account: String::new(), remote_root: "mdgo".into(),
            webdav_url: String::new(), webdav_username: String::new(),
            google_client_id: String::new(), ignore_dirs: vec![], ignore_files: vec![],
            mode: "remote".into(), paused: false, created_at: 0,
        };
        let mut index = SyncIndex::default();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));

        // 首次同步：云端为准下载，本地旧副本进回收站
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.downloaded, 1);
        assert_eq!(result.uploaded, 0);
        assert_eq!(std::fs::read(root.join("a.md")).unwrap(), b"remote-a");
        let trash_files: Vec<_> = WalkDir::new(base.join("trash"))
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.path().to_path_buf())
            .collect();
        assert_eq!(trash_files.len(), 1, "本地旧副本应备份到回收站");

        // 本地独有且从未同步：保留，绝不上传
        std::fs::write(root.join("local.md"), "local-only").unwrap();
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.uploaded, 0);
        assert!(!remote.files.lock().unwrap().contains_key("local.md"));
        assert!(root.join("local.md").exists());

        // 云端删除（源端删除）→ 本地移入回收站
        remote.files.lock().unwrap().remove("a.md");
        let result = run(&task, &remote, &mut index, &base, cancel, |_| {}).await.unwrap();
        assert_eq!(result.deleted, 1);
        assert!(!root.join("a.md").exists());
        assert!(root.join("local.md").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
