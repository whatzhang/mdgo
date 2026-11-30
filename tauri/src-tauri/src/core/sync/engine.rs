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
use super::types::{IndexEntry, LocalEntry, RemoteEntry, SyncConflict, SyncIndex, SyncProgress, SyncTask};
use crate::core::sync::types::SyncRun;

#[derive(Debug, Default)]
pub struct EngineResult {
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted: usize,
    pub conflicts: usize,
    pub conflict_items: Vec<SyncConflict>,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub uploaded_files: Vec<String>,
    pub downloaded_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub conflict_files: Vec<String>,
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
    conflict: Option<SyncConflict>,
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

    let matcher = Arc::new(IgnoreMatcher::new(&task.ignore_dirs, &task.ignore_files));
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

    // 空目录也属于同步范围：本地新增目录推到云端，云端目录补到本地。
    log::info!(
        "[云同步] 目录准备：本地 {} 个，云端 {} 个",
        local_dirs.len(),
        remote_dirs.len()
    );
    for rel in local_dirs.difference(&remote_dirs) {
        if let Err(e) = remote.ensure_dir(rel).await {
            log::warn!("[云同步] 创建远端目录失败 {rel}: {e}");
        }
    }
    for rel in remote_dirs.difference(&local_dirs) {
        let dest = root.join(rel);
        if let Err(e) = tokio::fs::create_dir_all(&dest).await {
            log::warn!("[云同步] 创建本地目录失败 {rel}: {e}");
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
        .map(|item| execute(task, remote, &root, base_dir, item))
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
            conflicts: result.conflicts,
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
        conflicts: result.conflicts,
        deleted: result.deleted,
    });
    log::info!(
        "[云同步] 同步计划完成：路径={} 上传={} 下载={} 删除={} 冲突={} 失败={} 取消={} 本地扫描={}ms 云端扫描={}ms 总耗时={}ms",
        total,
        result.uploaded,
        result.downloaded,
        result.deleted,
        result.conflicts,
        result.errors.len(),
        result.cancelled,
        scan_ms,
        remote_ms - scan_ms,
        run_started.elapsed().as_millis()
    );
    eprintln!(
        "[云同步] 同步计划完成：路径={} 上传={} 下载={} 删除={} 冲突={} 失败={} 取消={}",
        total,
        result.uploaded,
        result.downloaded,
        result.deleted,
        result.conflicts,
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
    task: &SyncTask,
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
        conflict: None,
        error: Some(error),
    };

    match action {
        Action::Skip => {
            let index = match (local.as_ref(), remote_entry.as_ref()) {
                (Some(local), Some(remote)) => Some(index_entry(local, remote)),
                _ => None,
            };
            WorkOutcome { rel, action, index, remove: false, conflict: None, error: None }
        }
        Action::Upload => {
            let Some(local) = local.as_ref() else {
                return failure("本地文件不存在".into());
            };
            match upload_file(remote, root, local, remote_entry.as_ref()).await {
                Ok(index) => WorkOutcome { rel, action, index: Some(index), remove: false, conflict: None, error: None },
                Err(e) => failure(e),
            }
        }
        Action::Download => {
            let Some(remote_entry) = remote_entry.as_ref() else {
                return failure("云端文件不存在".into());
            };
            match download_file(remote, root, remote_entry).await {
                Ok(index) => WorkOutcome { rel, action, index: Some(index), remove: false, conflict: None, error: None },
                Err(e) => failure(e),
            }
        }
        Action::Conflict => {
            let (Some(local), Some(remote_entry)) = (local.as_ref(), remote_entry.as_ref()) else {
                return failure("冲突文件不存在".into());
            };
            match resolve_conflict(task, remote, root, base_dir, local, remote_entry).await {
                Ok((conflict, index)) => WorkOutcome {
                    rel,
                    action,
                    index: Some(index),
                    remove: false,
                    conflict: Some(conflict),
                    error: None,
                },
                Err(e) => failure(e),
            }
        }
        Action::DeleteLocal => {
            let Some(local) = local.as_ref() else {
                return failure("本地文件不存在".into());
            };
            match trash_local(base_dir, root, &local.rel_path).await {
                Ok(()) => WorkOutcome { rel, action, index: None, remove: true, conflict: None, error: None },
                Err(e) => failure(e),
            }
        }
        Action::DeleteRemote => {
            let Some(remote_entry) = remote_entry.as_ref() else {
                return failure("云端文件不存在".into());
            };
            match remote.delete(remote_entry).await {
                Ok(()) => WorkOutcome { rel, action, index: None, remove: true, conflict: None, error: None },
                Err(e) => failure(e),
            }
        }
        Action::KeepLocalDeleteRemote => {
            let mut errors = Vec::new();
            if let Some(remote_entry) = remote_entry.as_ref() {
                if let Err(e) = remote.delete(remote_entry).await {
                    errors.push(e);
                }
            }
            if let Some(local) = local.as_ref() {
                if let Err(e) = trash_local(base_dir, root, &local.rel_path).await {
                    errors.push(e);
                }
            }
            if errors.is_empty() {
                WorkOutcome { rel, action, index: None, remove: true, conflict: None, error: None }
            } else {
                failure(errors.join("；"))
            }
        }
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
        Action::Conflict => {
            result.conflicts += 1;
            result.conflict_files.push(outcome.rel);
            if let Some(conflict) = outcome.conflict {
                result.conflict_items.push(conflict);
            }
        }
        Action::DeleteLocal | Action::DeleteRemote | Action::KeepLocalDeleteRemote => {
            result.deleted += 1;
            result.deleted_files.push(outcome.rel);
        }
        Action::Skip => result.skipped += 1,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Skip,
    Upload,
    Download,
    Conflict,
    DeleteLocal,
    DeleteRemote,
    KeepLocalDeleteRemote,
}

fn decide(
    task: &SyncTask,
    local: Option<&LocalEntry>,
    remote: Option<&RemoteEntry>,
    idx: Option<&IndexEntry>,
) -> Action {
    match (local, remote, idx) {
        (Some(_), Some(_), None) => match task.mode.as_str() {
            "local" => Action::Upload,
            "remote" => Action::Download,
            _ => Action::Conflict,
        },
        (Some(local), Some(_), Some(idx)) => {
            let local_changed = local.hash != idx.local_hash;
            let remote_changed = remote.map(|r| r.rev != idx.remote_rev).unwrap_or(false);
            match (local_changed, remote_changed) {
                (false, false) => Action::Skip,
                (true, false) => Action::Upload,
                (false, true) => Action::Download,
                (true, true) => Action::Conflict,
            }
        }
        (Some(_), None, None) => Action::Upload,
        (Some(local), None, Some(idx)) => {
            if local.hash != idx.local_hash {
                Action::Upload
            } else {
                Action::DeleteLocal
            }
        }
        (None, Some(_), None) => Action::Download,
        (None, Some(remote), Some(idx)) => {
            if remote.rev != idx.remote_rev {
                Action::Download
            } else {
                Action::DeleteRemote
            }
        }
        (None, None, Some(_)) => Action::KeepLocalDeleteRemote,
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

async fn resolve_conflict(
    task: &SyncTask,
    remote: &dyn RemoteProvider,
    root: &Path,
    base_dir: &Path,
    local: &LocalEntry,
    remote_entry: &RemoteEntry,
) -> Result<(SyncConflict, IndexEntry), String> {
    if !safe_rel(&local.rel_path) {
        return Err("非法冲突路径".into());
    }
    let stamp = format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let name = local.rel_path.rsplit('/').next().unwrap_or(&local.rel_path);
    let parent = local.rel_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let ext = name.rsplit_once('.').map(|(_, e)| format!(".{e}")).unwrap_or_default();
    let stem = name.strip_suffix(&ext).unwrap_or(name);
    let conflict_rel = if parent.is_empty() {
        format!("{stem}.conflict-{stamp}{ext}")
    } else {
        format!("{parent}/{stem}.conflict-{stamp}{ext}")
    };
    let remote_saved = base_dir
        .join("conflicts")
        .join(&task.id)
        .join(&conflict_rel);
    remote.download(remote_entry, &remote_saved).await?;
    // 保留本地版本为主文件，远端旧版本已保存到应用数据目录。
    let full = root.join(&local.rel_path);
    let uploaded = remote
        .upload_with_existing(&local.rel_path, &full, Some(remote_entry))
        .await?;
    let index = IndexEntry {
        kind: "file".into(),
        local_hash: local.hash.clone(),
        local_size: local.size,
        local_mtime: local.mtime,
        local_mtime_ns: local.mtime_ns,
        remote_rev: uploaded.rev,
        remote_id: uploaded.id,
        remote_size: uploaded.size,
    };
    Ok((
        SyncConflict {
            id: format!("conflict_{}", uuid::Uuid::new_v4()),
            rel_path: local.rel_path.clone(),
            local_copy: remote_saved.to_string_lossy().to_string(),
            remote_rev: remote_entry.rev.clone(),
            created_at: chrono::Utc::now().timestamp(),
            resolved: false,
        },
        index,
    ))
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
    fn decides_upload_download_conflict_and_skip() {
        let t = task("merge");
        assert_eq!(decide(&t, Some(&local("h1")), None, None), Action::Upload);
        assert_eq!(decide(&t, None, Some(&remote("r1")), None), Action::Download);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), None), Action::Conflict);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Skip);
        assert_eq!(decide(&t, Some(&local("h2")), Some(&remote("r1")), Some(&index("h1", "r1"))), Action::Upload);
        assert_eq!(decide(&t, Some(&local("h1")), Some(&remote("r2")), Some(&index("h1", "r1"))), Action::Download);
        assert_eq!(decide(&t, Some(&local("h2")), Some(&remote("r2")), Some(&index("h1", "r1"))), Action::Conflict);
    }

    #[test]
    fn local_mode_prefers_upload_and_remote_mode_prefers_download() {
        assert_eq!(decide(&task("local"), Some(&local("h1")), Some(&remote("r1")), None), Action::Upload);
        assert_eq!(decide(&task("remote"), Some(&local("h1")), Some(&remote("r1")), None), Action::Download);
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
    async fn sync_uploads_downloads_and_conflicts() {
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
            mode: "merge".into(), paused: false, created_at: 0,
        };
        let mut index = SyncIndex::default();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.uploaded, 2);
        assert!(remote.files.lock().unwrap().contains_key("a.md"));

        // 远端新增，应下载。
        remote.files.lock().unwrap().insert("remote.md".into(), b"remote".to_vec());
        let result = run(&task, &remote, &mut index, &base, cancel.clone(), |_| {}).await.unwrap();
        assert_eq!(result.downloaded, 1);
        assert_eq!(std::fs::read(root.join("remote.md")).unwrap(), b"remote");

        // 双方同时修改，应保留冲突副本并继续。
        std::fs::write(root.join("a.md"), "local-a2").unwrap();
        remote.files.lock().unwrap().insert("a.md".into(), b"remote-a2".to_vec());
        let result = run(&task, &remote, &mut index, &base, cancel, |_| {}).await.unwrap();
        assert_eq!(result.conflicts, 1);
        assert_eq!(std::fs::read(root.join("a.md")).unwrap(), b"local-a2");
        assert!(!result.conflict_items.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
