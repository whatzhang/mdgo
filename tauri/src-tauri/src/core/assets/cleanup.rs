//! 资源附件清理与恢复服务。
//!
//! 所有破坏性/写操作都先在“当前磁盘状态重新扫描”的基础上做安全校验：
//! 1) 仍在引用的文件绝不移走；2) 限定在 `mdgo_assets/` 内且拒绝符号链接/目录穿越；
//! 3) 先移动文件，再原子写入状态清单；清单写入失败会回滚已移动文件；
//! 4) 恢复不覆盖原路径同名文件，冲突时自动换名。
//!
//! 并发：本模块本身是同步的（由命令层丢到阻塞线程池），互斥由命令层的全局异步锁保证；
//! 因此“校验 → 移动 → 写清单”不会被另一个清理/恢复/修复请求穿插。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;

use super::manifest::{
    load_manifest, recycle_dir, refresh_conflicts, save_manifest, safe_asset_rel,
};
use super::model::{
    AssetFile, AssetManifest, AssetSnapshot, BatchPurgeItem, BatchPurgeResult, BatchRestoreItem,
    BatchRestoreResult, CleanupExecuteResult, CleanupFile, CleanupPreview, CleanupPreviewItem,
    CleanupRecord, CleanupSkip, DeduplicateGroupResult, FixPathMovedResult, RecycleItem,
    RestoreExecuteResult, RestoreRecord,
};
use super::parser::{
    has_markdown_code_semantics, markdown_code_ranges, pos_in_ranges, resolve_asset_target,
    MarkdownHtmlReferenceParser, OutlineReferenceParser, ParsedReference, ReferenceParser,
};
use super::repository::{posix_rel, ScanConfig};
use super::scanner::{bytes_to_mb, scan_root};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

/// 与 JS `encodeURIComponent` 对齐的百分号编码集合。
fn encode_uri_component(s: &str) -> String {
    // NON_ALPHANUMERIC 已经 encode 了大部分保留字符；再加 `!` `'` `(` `)` `~`。
    const ADD: &AsciiSet = &NON_ALPHANUMERIC
        .add(b'!').add(b'\'').add(b'(').add(b')').add(b'*').add(b'-').add(b'_').add(b'.').add(b'~');
    utf8_percent_encode(s, ADD).to_string()
}

struct Candidate {
    name: String,
    path: String,
    ext: String,
    size_bytes: u64,
    modified: String,
}

fn canonical_root(root: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("知识库目录不存在或无法访问: {}", e))?;
    if !root.is_dir() {
        return Err(format!("知识库路径不是目录: {}", root.display()));
    }
    Ok(root)
}

/// 从本次真实扫描的快照里判定哪些已选附件仍可进入清理流程。
fn classify_candidates(
    snapshot: &AssetSnapshot,
    paths: &[String],
) -> (Vec<Candidate>, Vec<CleanupSkip>) {
    let by_path: HashMap<&str, &AssetFile> =
        snapshot.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut skipped: Vec<CleanupSkip> = Vec::new();
    // 解析范围不完整时整个清理建议暂停；未知文档可能引用任何未引用附件。
    let block_reason = snapshot.scan.auto_cleanup_block_reason();

    // path_moved_refs（文档里相对路径漂移）与“路径大小写不一致”这类失效引用，仍然
    // 指向真实存在的附件；只按 ref_docs 判定会把它们误当成“未引用”移走导致断链。
    let mut path_moved_targets: HashMap<&str, u32> = HashMap::new();
    for pm in &snapshot.path_moved_refs {
        *path_moved_targets.entry(pm.actual.as_str()).or_insert(0) += 1;
    }
    let mut broken_existing_targets: HashMap<&str, u32> = HashMap::new();
    for br in &snapshot.broken_refs {
        if snapshot
            .files
            .iter()
            .any(|f| format!("mdgo_assets/{}", f.path) == br.target)
        {
            *broken_existing_targets.entry(br.target.as_str()).or_insert(0) += 1;
        }
    }

    for raw in paths {
        let raw_name = raw.rsplit(['/', '\\']).next().unwrap_or(raw).to_string();
        let rel = match safe_asset_rel(raw) {
            Ok(rel) => rel,
            Err(_) => {
                skipped.push(CleanupSkip {
                    path: raw.clone(),
                    name: raw_name,
                    reason: "附件路径不在 mdgo_assets 根目录内，已拒绝".into(),
                });
                continue;
            }
        };
        if !seen.insert(rel.clone()) {
            continue;
        }
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        match by_path.get(rel.as_str()) {
            None => skipped.push(CleanupSkip {
                path: rel,
                name,
                reason: "附件已不存在或已不在扫描范围内".into(),
            }),
            Some(file) if file.ref_docs > 0 => skipped.push(CleanupSkip {
                path: rel,
                name,
                reason: format!("重新校验发现仍被 {} 篇文档引用，已保留", file.ref_docs),
            }),
            Some(file) => {
                if let Some(reason) = &block_reason {
                    skipped.push(CleanupSkip { path: rel, name, reason: reason.clone() });
                    continue;
                }
                let root_rel = format!("mdgo_assets/{}", file.path);
                let moved_refs = path_moved_targets.get(root_rel.as_str()).copied().unwrap_or(0);
                if moved_refs > 0 {
                    skipped.push(CleanupSkip {
                        path: rel,
                        name,
                        reason: format!(
                            "仍有 {} 处“路径变更”引用指向该附件，请先修复路径后再清理",
                            moved_refs
                        ),
                    });
                    continue;
                }
                let broken_refs = broken_existing_targets.get(root_rel.as_str()).copied().unwrap_or(0);
                if broken_refs > 0 {
                    skipped.push(CleanupSkip {
                        path: rel,
                        name,
                        reason: format!("仍有 {} 处失效引用指向该附件，请先修复后再清理", broken_refs),
                    });
                    continue;
                }
                candidates.push(Candidate {
                    name: file.name.clone(),
                    path: file.path.clone(),
                    ext: file.ext.clone(),
                    size_bytes: file.size_bytes,
                    modified: file.modified.clone(),
                })
            }
        }
    }
    (candidates, skipped)
}

pub fn cleanup_preview(
    root: &Path,
    config: &ScanConfig,
    paths: &[String],
) -> Result<CleanupPreview, String> {
    if paths.is_empty() {
        return Err("未选择任何待清理附件".into());
    }
    let root = canonical_root(root)?;
    let snapshot = scan_root(&root, config)?;
    let (candidates, skipped) = classify_candidates(&snapshot, paths);
    let total_bytes: u64 = candidates.iter().map(|c| c.size_bytes).sum();
    Ok(CleanupPreview {
        total_count: candidates.len() as u32,
        total_mb: bytes_to_mb(total_bytes),
        items: candidates
            .into_iter()
            .map(|c| CleanupPreviewItem {
                name: c.name,
                path: c.path,
                ext: c.ext,
                size_mb: bytes_to_mb(c.size_bytes),
                size_bytes: c.size_bytes,
                modified: c.modified,
            })
            .collect(),
        skipped,
    })
}

pub fn cleanup_execute(
    root: &Path,
    config: &ScanConfig,
    paths: &[String],
) -> Result<CleanupExecuteResult, String> {
    if paths.is_empty() {
        return Err("未选择任何待清理附件".into());
    }
    let root = canonical_root(root)?;
    let snapshot = scan_root(&root, config)?;
    let (candidates, skipped) = classify_candidates(&snapshot, paths);
    let skipped_count = skipped.len() as u32;

    let now = Local::now();
    let at = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let day = now.format("%Y%m%d").to_string();
    let mut manifest = load_manifest(&root);
    let task_id = next_task_id(&manifest, &day);
    let trash_task_dir = recycle_dir(&root).join(&task_id);
    let assets_dir = root.join("mdgo_assets");

    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut bin_items: Vec<RecycleItem> = Vec::new();
    let mut files: Vec<CleanupFile> = Vec::new();
    let mut failures: Vec<CleanupSkip> = Vec::new();
    let mut actual_bytes: u64 = 0;
    let mut planned_bytes: u64 = 0;

    for c in &candidates {
        planned_bytes += c.size_bytes;
        let src = assets_dir.join(&c.path);
        if let Err(reason) = ensure_regular_asset(&src, &assets_dir) {
            files.push(CleanupFile {
                name: c.name.clone(),
                path: c.path.clone(),
                ext: c.ext.clone(),
                size_mb: bytes_to_mb(c.size_bytes),
                size_bytes: c.size_bytes,
                status: "failed".into(),
                reason: Some(reason.clone()),
            });
            failures.push(CleanupSkip { path: c.path.clone(), name: c.name.clone(), reason });
            continue;
        }
        let dst = trash_task_dir.join(&c.path);
        let Some(parent) = dst.parent() else {
            let reason = "无法创建回收站目标目录".to_string();
            files.push(CleanupFile {
                name: c.name.clone(), path: c.path.clone(), ext: c.ext.clone(),
                size_mb: bytes_to_mb(c.size_bytes), size_bytes: c.size_bytes,
                status: "failed".into(), reason: Some(reason.clone()),
            });
            failures.push(CleanupSkip { path: c.path.clone(), name: c.name.clone(), reason });
            continue;
        };
        if let Err(e) = fs::create_dir_all(parent) {
            let reason = format!("创建回收站目标目录失败: {}", e);
            files.push(CleanupFile {
                name: c.name.clone(), path: c.path.clone(), ext: c.ext.clone(),
                size_mb: bytes_to_mb(c.size_bytes), size_bytes: c.size_bytes,
                status: "failed".into(), reason: Some(reason.clone()),
            });
            failures.push(CleanupSkip { path: c.path.clone(), name: c.name.clone(), reason });
            continue;
        }
        if dst.exists() {
            let reason = "回收站目标已存在，未覆盖".to_string();
            files.push(CleanupFile {
                name: c.name.clone(), path: c.path.clone(), ext: c.ext.clone(),
                size_mb: bytes_to_mb(c.size_bytes), size_bytes: c.size_bytes,
                status: "failed".into(), reason: Some(reason.clone()),
            });
            failures.push(CleanupSkip { path: c.path.clone(), name: c.name.clone(), reason });
            continue;
        }
        match fs::rename(&src, &dst) {
            Ok(()) => {
                moved.push((src, dst.clone()));
                actual_bytes += c.size_bytes;
                let trash_rel = posix_rel(&dst.strip_prefix(&root).unwrap_or(&dst));
                bin_items.push(RecycleItem {
                    id: format!("asset-bin:{}:{}", task_id, c.path),
                    name: c.name.clone(),
                    path: c.path.clone(),
                    ext: c.ext.clone(),
                    size_mb: bytes_to_mb(c.size_bytes),
                    size_bytes: c.size_bytes,
                    deleted_at: now.format("%Y-%m-%d %H:%M").to_string(),
                    task: task_id.clone(),
                    conflict: false,
                    trash_rel: Some(trash_rel),
                });
                files.push(CleanupFile {
                    name: c.name.clone(),
                    path: c.path.clone(),
                    ext: c.ext.clone(),
                    size_mb: bytes_to_mb(c.size_bytes),
                    size_bytes: c.size_bytes,
                    status: "moved".into(),
                    reason: None,
                });
            }
            Err(e) => {
                let reason = format!("移入回收站失败: {}", e);
                files.push(CleanupFile {
                    name: c.name.clone(), path: c.path.clone(), ext: c.ext.clone(),
                    size_mb: bytes_to_mb(c.size_bytes), size_bytes: c.size_bytes,
                    status: "failed".into(), reason: Some(reason.clone()),
                });
                failures.push(CleanupSkip { path: c.path.clone(), name: c.name.clone(), reason });
            }
        }
    }

    // 重新校验时被跳过的文件也写入任务明细，便于审计“为什么没清”。
    for s in &skipped {
        files.push(CleanupFile {
            name: s.name.clone(), path: s.path.clone(), ext: "none".into(),
            size_mb: 0.0, size_bytes: 0, status: "skipped".into(), reason: Some(s.reason.clone()),
        });
    }

    let success_count = bin_items.len() as u32;
    let failed_count = failures.len() as u32;
    let note = if failed_count == 0 && skipped_count == 0 {
        "清理前已重新校验引用关系，全部成功移入回收站。".to_string()
    } else {
        format!(
            "清理前已重新校验引用关系；成功 {} 个，失败 {} 个，重新校验跳过 {} 个。",
            success_count, failed_count, skipped_count
        )
    };
    let record = CleanupRecord {
        id: task_id.clone(),
        at: at.clone(),
        file_count: (planned_bytes > 0 || !candidates.is_empty() || skipped_count > 0)
            .then_some((candidates.len() + skipped.len()) as u32)
            .unwrap_or(0),
        size_mb: bytes_to_mb(planned_bytes),
        success: success_count,
        failed: failed_count,
        skipped: skipped_count,
        files,
        note: Some(note),
    };
    manifest.records.insert(0, record);
    manifest.bin.splice(0..0, bin_items);
    refresh_conflicts(&root, &mut manifest);

    if let Err(save_err) = save_manifest(&root, &manifest) {
        // 极端情况：清单写失败，回滚已移动的附件，不留下“文件消失但无记录”的状态。
        for (src, dst) in moved.iter().rev() {
            if let Some(parent) = src.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(e) = fs::rename(dst, src) {
                log::error!("[assets] 清理状态保存失败后回滚文件失败 {} -> {}: {}", dst.display(), src.display(), e);
            }
        }
        return Err(format!("保存清理状态失败，已回滚本次清理: {}", save_err));
    }

    let mut all_skipped = skipped;
    all_skipped.extend(failures);
    let refreshed = scan_root(&root, config).map_err(|e| {
        format!("清理已执行并保存记录，但刷新扫描失败，请重新扫描: {}", e)
    })?;

    Ok(CleanupExecuteResult {
        task_id,
        at,
        success_count,
        failed_count,
        skipped_count,
        actual_mb: bytes_to_mb(actual_bytes),
        skipped: all_skipped,
        snapshot: refreshed,
    })
}

pub fn restore_item(
    root: &Path,
    config: &ScanConfig,
    item_id: &str,
) -> Result<RestoreExecuteResult, String> {
    let root = canonical_root(root)?;
    let mut manifest = load_manifest(&root);
    let Some(pos) = manifest.bin.iter().position(|b| b.id == item_id) else {
        return Err("回收站条目不存在或已被恢复".into());
    };
    let item = manifest.bin[pos].clone();
    let outcome = move_one_restore(&root, &item, &mut manifest)?;
    let now = Local::now();
    let day = now.format("%Y%m%d").to_string();
    let restore_id = next_restore_id(&manifest, &day);
    manifest.restores.insert(
        0,
        RestoreRecord {
            id: restore_id,
            at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
            file_name: outcome.file_name.clone(),
            path: format!("mdgo_assets/{}", outcome.target_rel),
            task: item.task.clone(),
        },
    );
    refresh_conflicts(&root, &mut manifest);
    if let Err(save_err) = save_manifest(&root, &manifest) {
        let _ = fs::rename(&outcome.dst, &outcome.src);
        return Err(format!("保存恢复记录失败，已回滚恢复: {}", save_err));
    }
    let refreshed = scan_root(&root, config)
        .map_err(|e| format!("恢复成功，但刷新扫描失败，请重新扫描: {}", e))?;
    Ok(RestoreExecuteResult {
        item_id: item_id.to_string(),
        name: outcome.file_name,
        path: outcome.target_rel,
        was_conflict: outcome.was_conflict,
        snapshot: refreshed,
    })
}

/// 把单个回收站条目移回 `mdgo_assets/`；返回移动结果供调用方写记录/回滚。
fn move_one_restore(
    root: &Path,
    item: &RecycleItem,
    manifest: &mut AssetManifest,
) -> Result<MoveRestoreOutcome, String> {
    let trash_rel = item
        .trash_rel
        .clone()
        .ok_or_else(|| "该回收站条目缺少恢复位置信息".to_string())?;
    let trash_rel_norm = trash_rel.replace('\\', "/");
    if !trash_rel_norm.starts_with(".mdgo/assets_recycle/")
        || trash_rel_norm.split('/').any(|p| p.is_empty() || p == ".." || p == ".")
    {
        return Err("回收站路径不安全，拒绝恢复".into());
    }
    let src = root.join(&trash_rel_norm);
    let recycle_base = fs::canonicalize(recycle_dir(root))
        .map_err(|e| format!("回收站目录不存在: {}", e))?;
    ensure_regular_asset(&src, &recycle_base)?;

    let assets_dir = root.join("mdgo_assets");
    fs::create_dir_all(&assets_dir).map_err(|e| format!("创建 mdgo_assets 失败: {}", e))?;
    let original_rel = safe_asset_rel(&item.path)?;
    let conflict = assets_dir.join(&original_rel).exists();
    let target_rel = if conflict {
        unique_restore_rel(&assets_dir, &original_rel)
    } else {
        original_rel
    };
    let dst = assets_dir.join(&target_rel);
    if !dst.starts_with(&assets_dir) {
        return Err("恢复目标越出 mdgo_assets 目录，已拒绝".into());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建恢复目标目录失败: {}", e))?;
    }
    if dst.exists() {
        return Err("恢复目标已存在，未覆盖".into());
    }
    fs::rename(&src, &dst).map_err(|e| format!("恢复文件失败: {}", e))?;
    let file_name = target_rel.rsplit('/').next().unwrap_or(&target_rel).to_string();
    // 从 manifest 中移除该条目；批量场景按 id 移除，单条恢复由调用方已定位。
    manifest.bin.retain(|b| b.id != item.id);
    Ok(MoveRestoreOutcome {
        src,
        dst,
        file_name,
        target_rel,
        was_conflict: conflict,
    })
}

struct MoveRestoreOutcome {
    src: std::path::PathBuf,
    dst: std::path::PathBuf,
    file_name: String,
    target_rel: String,
    was_conflict: bool,
}

/// 批量恢复：对每个 bin_id 走单条恢复的同一安全路径（原路径被占用时自动换名）。
/// 任一单条失败不中断其它条目；最后统一写 manifest 并返回新快照。
pub fn restore_items(
    root: &Path,
    config: &ScanConfig,
    item_ids: &[String],
) -> Result<BatchRestoreResult, String> {
    if item_ids.is_empty() {
        return Err("未选择要恢复的回收站附件".into());
    }
    let root = canonical_root(root)?;
    let mut manifest = load_manifest(&root);
    let mut items = Vec::with_capacity(item_ids.len());
    let mut success = 0u32;
    let mut failed = 0u32;
    let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let now = Local::now();
    let day = now.format("%Y%m%d").to_string();

    for id in item_ids {
        let Some(item) = manifest.bin.iter().find(|b| &b.id == id).cloned() else {
            failed += 1;
            items.push(BatchRestoreItem {
                bin_id: id.clone(),
                name: String::new(),
                new_path: String::new(),
                was_conflict: false,
                status: "failed".into(),
                reason: Some("回收站条目不存在或已被恢复".into()),
            });
            continue;
        };
        let before_len = manifest.bin.len();
        match move_one_restore(&root, &item, &mut manifest) {
            Ok(outcome) => {
                moved.push((outcome.src.clone(), outcome.dst.clone()));
                success += 1;
                let rec = RestoreRecord {
                    id: next_restore_id(&manifest, &day),
                    at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
                    file_name: outcome.file_name.clone(),
                    path: format!("mdgo_assets/{}", outcome.target_rel),
                    task: item.task.clone(),
                };
                // 立即写回 manifest：否则同一批次里 next_restore_id 看不到已生成的记录，
                // 会为多个恢复项分配重复的 R{day}-001 id。
                manifest.restores.insert(0, rec);
                items.push(BatchRestoreItem {
                    bin_id: id.clone(),
                    name: outcome.file_name.clone(),
                    new_path: outcome.target_rel,
                    was_conflict: outcome.was_conflict,
                    status: "success".into(),
                    reason: None,
                });
            }
            Err(reason) => {
                // move_one_restore 已在成功时移除 bin 条目；失败时 bin 长度不变，保持原状。
                if manifest.bin.len() == before_len {
                    items.push(BatchRestoreItem {
                        bin_id: id.clone(),
                        name: item.name.clone(),
                        new_path: String::new(),
                        was_conflict: false,
                        status: "failed".into(),
                        reason: Some(reason.clone()),
                    });
                    failed += 1;
                }
            }
        }
    }
    if success == 0 {
        // 全部失败时返回当前扫描快照，便于前端不显示旧 bin。
        let refreshed = scan_root(&root, config).unwrap_or_else(|_| AssetSnapshot {
            scan: super::model::ScanSummary {
                id: String::new(), at: String::new(), duration_ms: 0, files: 0, docs: 0,
                parsed: 0, failed: 0, unsupported: 0, invalid_refs: 0, assets_missing: false,
                cleanup_blocked: false, cleanup_block_reason: None,
            },
            aggregate: super::model::AggregateStats::default(),
            files: vec![], broken_refs: vec![], documents: vec![], doc_types: vec![],
            path_moved_refs: vec![],
            duplicate_groups: vec![], duplicate_summary: super::model::DuplicateSummary::default(),
            bin: vec![], records: vec![], restores: vec![],
            manifest_warning: None,
        });
        return Ok(BatchRestoreResult {
            success_count: 0,
            failed_count: failed,
            skipped_count: 0,
            items,
            snapshot: refreshed,
        });
    }
    refresh_conflicts(&root, &mut manifest);
    if let Err(save_err) = save_manifest(&root, &manifest) {
        for (src, dst) in moved.iter().rev() {
            if let Some(parent) = src.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::rename(dst, src);
        }
        return Err(format!("保存批量恢复记录失败，已回滚本次恢复: {}", save_err));
    }
    let refreshed = scan_root(&root, config)
        .map_err(|e| format!("批量恢复已执行，但刷新扫描失败，请重新扫描: {}", e))?;
    Ok(BatchRestoreResult {
        success_count: success,
        failed_count: failed,
        skipped_count: 0,
        items,
        snapshot: refreshed,
    })
}

/// 批量永久删除：直接从回收站目录删除文件，不再保留副本。
/// 未传 bin_ids 时表示“清空回收站”，把当前 bin 内所有条目全部永久删除。
pub fn purge_items(
    root: &Path,
    config: &ScanConfig,
    bin_ids: &[String],
    empty_all: bool,
) -> Result<BatchPurgeResult, String> {
    let root = canonical_root(root)?;
    let mut manifest = load_manifest(&root);
    let recycle_base = fs::canonicalize(recycle_dir(&root))
        .map_err(|e| format!("回收站目录不存在: {}", e))?;
    let selected: Vec<RecycleItem> = if empty_all {
        manifest.bin.clone()
    } else {
        let mut out = Vec::new();
        for id in bin_ids {
            if let Some(it) = manifest.bin.iter().find(|b| &b.id == id) {
                out.push(it.clone());
            }
        }
        out
    };
    if selected.is_empty() {
        return Err("回收站为空，没有需要永久删除的附件".into());
    }
    let mut items = Vec::with_capacity(selected.len());
    let mut success = 0u32;
    let mut failed = 0u32;
    let mut released_bytes: u64 = 0;
    for it in &selected {
        let trash_rel = match it.trash_rel.clone() {
            Some(t) => t,
            None => {
                failed += 1;
                items.push(BatchPurgeItem {
                    bin_id: it.id.clone(),
                    name: it.name.clone(),
                    path: it.path.clone(),
                    size_mb: it.size_mb,
                    status: "failed".into(),
                    reason: Some("缺少回收站位置信息".into()),
                });
                continue;
            }
        };
        let trash_norm = trash_rel.replace('\\', "/");
        if !trash_norm.starts_with(".mdgo/assets_recycle/") {
            failed += 1;
            items.push(BatchPurgeItem {
                bin_id: it.id.clone(),
                name: it.name.clone(),
                path: it.path.clone(),
                size_mb: it.size_mb,
                status: "failed".into(),
                reason: Some("回收站路径不安全".into()),
            });
            continue;
        }
        let file = root.join(&trash_norm);
        // 幂等自愈：回收站文件已不存在（例如上一次永久删除后清单保存失败、或被外部清理）
        // → 视作删除成功并移除清单条目，避免该条目永远卡在 failed、无法再清掉。
        if !file.exists() {
            success += 1;
            items.push(BatchPurgeItem {
                bin_id: it.id.clone(),
                name: it.name.clone(),
                path: it.path.clone(),
                size_mb: it.size_mb,
                status: "success".into(),
                reason: Some("回收站文件已不存在，已从回收站清单移除".into()),
            });
            continue;
        }
        if let Err(e) = ensure_regular_asset(&file, &recycle_base) {
            failed += 1;
            items.push(BatchPurgeItem {
                bin_id: it.id.clone(),
                name: it.name.clone(),
                path: it.path.clone(),
                size_mb: it.size_mb,
                status: "failed".into(),
                reason: Some(e),
            });
            continue;
        }
        match fs::remove_file(&file) {
            Ok(()) => {
                success += 1;
                released_bytes += it.size_bytes;
                items.push(BatchPurgeItem {
                    bin_id: it.id.clone(),
                    name: it.name.clone(),
                    path: it.path.clone(),
                    size_mb: it.size_mb,
                    status: "success".into(),
                    reason: None,
                });
            }
            Err(e) => {
                failed += 1;
                items.push(BatchPurgeItem {
                    bin_id: it.id.clone(),
                    name: it.name.clone(),
                    path: it.path.clone(),
                    size_mb: it.size_mb,
                    status: "failed".into(),
                    reason: Some(format!("永久删除失败: {}", e)),
                });
            }
        }
    }
    let success_ids: Vec<String> = items
        .iter()
        .filter(|i| i.status == "success")
        .map(|i| i.bin_id.clone())
        .collect();
    manifest.bin.retain(|b| !success_ids.iter().any(|id| id == &b.id));
    // 清理空目录任务目录，避免空 task 目录堆积。
    if let Ok(entries) = fs::read_dir(recycle_dir(&root)) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && fs::read_dir(&p).map(|mut d| d.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(&p);
            }
        }
    }
    refresh_conflicts(&root, &mut manifest);
    if let Err(e) = save_manifest(&root, &manifest) {
        return Err(format!(
            "回收站文件已永久删除，但保存回收站状态失败: {}；请重试「永久删除」以完成清单同步",
            e
        ));
    }
    let emptied = manifest.bin.is_empty();
    let refreshed = scan_root(&root, config)
        .map_err(|e| format!("永久删除已执行，但刷新扫描失败，请重新扫描: {}", e))?;
    Ok(BatchPurgeResult {
        success_count: success,
        failed_count: failed,
        skipped_count: 0,
        release_mb: bytes_to_mb(released_bytes),
        items,
        emptied,
        snapshot: refreshed,
    })
}

/// 修复单个失效引用：把文档指定行里的原始路径替换为可解析的新路径。
/// 只写文档文本，不移动附件；随后重新扫描返回新快照。
pub fn repair_reference(
    root: &Path,
    config: &ScanConfig,
    doc_path: &str,
    line: u32,
    original: &str,
    new_reference: &str,
) -> Result<AssetSnapshot, String> {
    let root = canonical_root(root)?;
    let doc_rel = safe_doc_rel(doc_path)?;
    let doc_abs = root.join(&doc_rel);
    if !doc_abs.is_file() {
        return Err(format!("引用文档不存在: {}", doc_rel));
    }
    let raw = new_reference.trim();
    if raw.is_empty() || raw.contains(['\r', '\n', '\0']) {
        return Err("请填写有效的附件路径".into());
    }
    let target_root_rel = resolve_asset_target(raw, &doc_rel)
        .ok_or_else(|| "新引用必须指向 mdgo_assets/ 下的有效附件".to_string())?;
    let target_asset_rel = safe_asset_rel(&target_root_rel)?;
    let assets_dir = root.join("mdgo_assets");
    ensure_regular_asset(&assets_dir.join(&target_asset_rel), &assets_dir)?;
    let doc_dir = doc_rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let replacement = encode_doc_path(&relative_from_dir(doc_dir, &target_root_rel));
    if original.is_empty() || original.contains(['\r', '\n', '\0']) {
        return Err("原始引用片段无效".into());
    }

    let text = fs::read_to_string(&doc_abs).map_err(|e| format!("读取引用文档失败: {}", e))?;
    let mut output = String::with_capacity(text.len() + 16);
    let mut replaced = false;
    for (idx, piece) in text.split_inclusive('\n').enumerate() {
        if idx as u32 + 1 == line {
            let ending = if piece.ends_with("\r\n") {
                "\r\n"
            } else if piece.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let body = &piece[..piece.len() - ending.len()];
            if let Some(pos) = body.find(original) {
                output.push_str(&body[..pos]);
                output.push_str(&replacement);
                output.push_str(&body[pos + original.len()..]);
                output.push_str(ending);
                replaced = true;
                continue;
            }
        }
        output.push_str(piece);
    }
    if !replaced {
        return Err("未在指定位置找到原始引用片段，请重新扫描后再试".into());
    }

    let file_name = doc_abs
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document")
        .to_string();
    let tmp = doc_abs.with_file_name(format!(".{}.{}.repair.tmp", file_name, std::process::id()));
    fs::write(&tmp, output).map_err(|e| format!("写入引用修复临时文件失败: {}", e))?;
    if let Err(e) = fs::rename(&tmp, &doc_abs) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("保存引用修复失败: {}", e));
    }
    scan_root(&root, config)
}

fn ensure_regular_asset(path: &Path, base_dir: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "附件不存在或无法访问".to_string())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("不是位于允许目录内的普通文件".into());
    }
    let canon = fs::canonicalize(path).map_err(|e| format!("无法解析文件路径: {}", e))?;
    let base = fs::canonicalize(base_dir).map_err(|e| format!("无法解析允许目录: {}", e))?;
    if !canon.starts_with(&base) {
        return Err("路径越出允许的根目录，已拒绝".into());
    }
    Ok(())
}

fn safe_doc_rel(input: &str) -> Result<String, String> {
    let raw = input.replace('\\', "/");
    if raw.is_empty() || raw.starts_with('/') || raw.contains(':') {
        return Err("引用文档路径不安全".into());
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("引用文档路径不允许包含上级目录".into()),
            p => parts.push(p),
        }
    }
    if parts.is_empty() || matches!(parts[0], "mdgo_assets" | ".mdgo" | "mdgo_trash") {
        return Err("不能修复该位置的文档".into());
    }
    Ok(parts.join("/"))
}

fn relative_from_dir(from_dir: &str, to: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let target: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let common = from
        .iter()
        .zip(target.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<&str> = vec![".."; from.len().saturating_sub(common)];
    parts.extend_from_slice(&target[common..]);
    parts.join("/")
}

/// 让路径放进 Markdown/HTML 单行引用后仍保持可解析：编码空白、括号、引号等。
fn encode_doc_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '/') || !ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).as_bytes() {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn next_task_id(manifest: &AssetManifest, day: &str) -> String {
    let prefix = format!("C{day}-");
    let max = manifest
        .records
        .iter()
        .filter_map(|r| r.id.strip_prefix(&prefix).and_then(|n| n.parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    format!("C{day}-{:03}", max + 1)
}

fn next_restore_id(manifest: &AssetManifest, day: &str) -> String {
    let prefix = format!("R{day}-");
    let max = manifest
        .restores
        .iter()
        .filter_map(|r| r.id.strip_prefix(&prefix).and_then(|n| n.parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    format!("R{day}-{:03}", max + 1)
}

fn unique_restore_rel(assets_dir: &Path, rel: &str) -> String {
    let (dir, file) = match rel.rsplit_once('/') {
        Some((dir, file)) => (format!("{dir}/"), file),
        None => (String::new(), rel),
    };
    let (stem, ext) = match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (file, String::new()),
    };
    for n in 1..=10_000u32 {
        let suffix = if n == 1 {
            "（回收站恢复）".to_string()
        } else {
            format!("（回收站恢复 {}）", n)
        };
        let candidate = format!("{}{}{}{}", dir, stem, suffix, ext);
        if !assets_dir.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{}{}-{}{}", dir, stem, uuid::Uuid::new_v4(), ext)
}

/// 计算 `doc_rel_path` 到 `asset_root_rel`（mdgo_assets/...）的正确相对路径。
/// 与 scanner 中的同名 helper 保持一致。
pub(crate) fn relative_between_docs(doc_rel_path: &str, asset_root_rel: &str) -> String {
    let doc_parts: Vec<&str> = doc_rel_path.split('/').filter(|p| !p.is_empty()).collect::<Vec<_>>();
    let asset_parts: Vec<&str> = asset_root_rel.split('/').filter(|p| !p.is_empty()).collect::<Vec<_>>();
    let doc_dir = &doc_parts[..doc_parts.len().saturating_sub(1)];
    let mut common = 0;
    while common < doc_dir.len() && common < asset_parts.len() && doc_dir[common] == asset_parts[common] {
        common += 1;
    }
    let up = doc_dir.len() - common;
    let mut out = Vec::new();
    for _ in 0..up {
        out.push("..");
    }
    out.extend_from_slice(&asset_parts[common..]);
    let s = out.join("/");
    if s.is_empty() {
        "./".to_string()
    } else if !s.starts_with("../") && !s.starts_with("./") {
        format!("./{}", s)
    } else {
        s
    }
}

/// 按规则自动处理一个重复文件组：
/// 1. 选择“被引用最多、路径最短”的副本保留；
/// 2. 其它副本：把引用它的文档改写为保留副本；
/// 3. 把未保留副本移入 MDGO 回收站（不永久删除）。
pub fn deduplicate_group(
    root: &Path,
    config: &ScanConfig,
    group_id: &str,
) -> Result<DeduplicateGroupResult, String> {
    let root = canonical_root(root)?;
    let snapshot = scan_root(&root, config)?;
    // 与普通清理保持一致的安全闸门：存在无法解析/解析失败的文档时，无法证明冗余
    // 副本没有被这些文档引用，禁止自动移动任何文件（先交还人工处理/修复解析范围）。
    if let Some(reason) = snapshot.scan.auto_cleanup_block_reason() {
        return Err(format!("无法自动处理重复文件：{}", reason));
    }
    let group = snapshot
        .duplicate_groups
        .iter()
        .find(|g| g.id == group_id)
        .ok_or_else(|| "未找到该重复文件组".to_string())?;
    // 选择被引用最多的副本；相同则按路径较短（更靠近 mdgo_assets 根）优先。
    let keep_idx = group
        .copies
        .iter()
        .enumerate()
        .max_by_key(|(_, c)| (c.ref_docs, c.ref_count, std::cmp::Reverse(c.path.len())))
        .map(|(i, _)| i)
        .ok_or_else(|| "重复组没有有效副本".to_string())?;
    let keep_path = group.copies[keep_idx].path.clone();
    let other_paths: Vec<String> = group.copies.iter().enumerate()
        .filter(|(i, _)| *i != keep_idx)
        .map(|(_, c)| c.path.clone())
        .collect();
    if other_paths.is_empty() {
        return Ok(DeduplicateGroupResult {
            kept_path: keep_path,
            moved_paths: vec![],
            docs_rewritten: 0,
            refs_rewritten: 0,
            skipped: vec![],
            snapshot,
        });
    }

    // 失效引用（例如路径大小写不一致）也指向旧副本时，无法安全自动改写：中止，
    // 交还用户在“失效引用”里修复后再处理，避免移走文件后引用彻底断链。
    for br in &snapshot.broken_refs {
        if other_paths.iter().any(|p| br.target == format!("mdgo_assets/{}", p)) {
            let doc_name = snapshot
                .documents
                .get(br.doc_index)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "文档".to_string());
            return Err(format!(
                "《{}》中存在无法自动改写的失效引用（{}），请先在“失效引用”中修复后再自动处理重复文件。",
                doc_name, br.original
            ));
        }
    }

    let new_asset_rel = format!("mdgo_assets/{}", keep_path);

    // 按文档去重改写：每个文档只 read/write 一次。
    // 收集：doc_rel → 指向“将被移走副本”的旧附件路径集合（mdgo_assets/...）。
    // 同时覆盖普通 refs 与 path_moved_refs（文档写的相对路径漂移，但确实指向该附件）。
    let mut doc_to_olds: HashMap<String, HashSet<String>> = HashMap::new();
    for f in &snapshot.files {
        if !other_paths.contains(&f.path) {
            continue;
        }
        let old_asset_rel = format!("mdgo_assets/{}", f.path);
        for r in &f.refs {
            doc_to_olds
                .entry(r.doc_path.clone())
                .or_default()
                .insert(old_asset_rel.clone());
        }
    }
    for pm in &snapshot.path_moved_refs {
        if other_paths.iter().any(|p| pm.expected == format!("mdgo_assets/{}", p)) {
            doc_to_olds
                .entry(pm.doc_path.clone())
                .or_default()
                .insert(pm.expected.clone());
        }
    }

    // 先在内存中把所有改写算好并校验（不写盘）：只要有一篇引用没有被真实改写，
    // 或者改写后仍有指向旧副本的引用 → 直接失败，不动任何文件。
    let mut planned: Vec<(String, String, String)> = Vec::new(); // (doc_rel, original, rewritten)
    let mut docs_rewritten: u32 = 0;
    let mut refs_rewritten: u32 = 0;
    for (doc_rel, olds) in &doc_to_olds {
        let doc_abs = root.join(doc_rel);
        let original = fs::read_to_string(&doc_abs)
            .map_err(|e| format!("读取文档 {} 失败: {}", doc_rel, e))?;
        let mut content = original.clone();
        let mut changed: u32 = 0;
        for old in olds {
            changed += rewrite_document_refs(&mut content, doc_rel, old, &new_asset_rel, false);
        }
        if changed == 0 {
            return Err(format!(
                "无法安全改写文档 {} 中的冗余副本引用，已中止处理，未移动任何文件",
                doc_rel
            ));
        }
        // 二次校验：改写后该文档里不应再有任何指向旧副本的引用。
        let remaining = parse_document_refs(&content, doc_rel)
            .into_iter()
            .filter(|r| olds.contains(&r.target))
            .count();
        if remaining > 0 {
            return Err(format!(
                "文档 {} 仍有 {} 处引用指向冗余副本，已中止处理，未移动任何文件",
                doc_rel, remaining
            ));
        }
        planned.push((doc_rel.clone(), original, content));
        docs_rewritten += 1;
        refs_rewritten += changed;
    }

    // 原子写入所有改写后的文档；任何一篇写失败都回滚已写的（恢复原文）。
    let mut written: Vec<(String, String)> = Vec::new(); // (doc_rel, original)
    for (doc_rel, original, rewritten) in &planned {
        let doc_abs = root.join(doc_rel);
        let tmp = doc_abs.with_file_name(format!(
            ".{}.{}.dedup.tmp",
            doc_abs.file_name().and_then(|s| s.to_str()).unwrap_or("doc"),
            std::process::id()
        ));
        let write_result: Result<(), String> = (|| {
            fs::write(&tmp, rewritten).map_err(|e| format!("写入临时文件失败: {}", e))?;
            fs::rename(&tmp, &doc_abs).map_err(|e| format!("保存文档改写失败: {}", e))?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp);
            for (rel, orig) in written.iter().rev() {
                let _ = fs::write(root.join(rel), orig);
            }
            return Err(e);
        }
        written.push((doc_rel.clone(), original.clone()));
    }

    // 把未保留副本移入回收站（cleanup_execute 内部会重新扫描并校验引用）。
    let moved = match cleanup_execute(&root, config, &other_paths) {
        Ok(m) => m,
        Err(e) => {
            // cleanup_execute 在“保存清单失败”等错误路径会回滚已移动文件；
            // 只有在所有旧副本仍然存在时才回滚文档改写，避免把引用指回已经移走的文件。
            let all_still_exist = other_paths
                .iter()
                .all(|p| root.join("mdgo_assets").join(p).exists());
            if all_still_exist {
                for (rel, orig) in written.iter().rev() {
                    let _ = fs::write(root.join(rel), orig);
                }
            }
            return Err(format!("自动处理重复文件失败：{}", e));
        }
    };

    // moved_paths 只应包含真正移入回收站的副本：从 other_paths 里剔除 skipped / 失败的。
    let skipped_set: HashSet<&str> = moved.skipped.iter().map(|s| s.path.as_str()).collect();
    let moved_paths: Vec<String> = other_paths
        .iter()
        .filter(|p| !skipped_set.contains(p.as_str()))
        .cloned()
        .collect();

    Ok(DeduplicateGroupResult {
        kept_path: keep_path,
        moved_paths,
        docs_rewritten,
        refs_rewritten,
        skipped: moved.skipped,
        snapshot: moved.snapshot,
    })
}

fn is_outline_doc(doc_rel: &str) -> bool {
    let l = doc_rel.to_ascii_lowercase();
    l.ends_with(".opml") || l.ends_with(".mm")
}

/// 与 scanner.parse_doc 相同的解析器选择（.opml / .mm 走大纲解析器）。
fn parse_document_refs(content: &str, doc_rel: &str) -> Vec<ParsedReference> {
    if is_outline_doc(doc_rel) {
        OutlineReferenceParser::new().parse(content, doc_rel)
    } else {
        MarkdownHtmlReferenceParser::new().parse(content, doc_rel)
    }
}

/// 保留 raw 的 `<...>` 包裹与 `#fragment` / `?query` 后缀，只替换路径主体。
fn replacement_for_raw(raw: &str, new_rel: &str) -> String {
    let (open, close) = if raw.len() >= 2 && raw.starts_with('<') && raw.ends_with('>') {
        ("<", ">")
    } else {
        ("", "")
    };
    let inner = if open.is_empty() { raw } else { &raw[1..raw.len() - 1] };
    let tail = inner
        .find(|c| c == '#' || c == '?')
        .map(|i| &inner[i..])
        .unwrap_or("");
    format!("{}{}{}{}", open, new_rel, tail, close)
}

/// 用与扫描器相同的解析器拿到「实际写法」的引用 URL，再把指向 old 的引用逐个改写为
/// new 的相对路径。覆盖 `./` / `../` 相对路径、百分号编码、`<...>` 包裹、HTML 属性、
/// 引用式链接定义等各种写法。
///
/// 旧实现只做 `content.replace("(mdgo_assets/...)", ...)`，对 `./mdgo_assets/...` 和
/// `../mdgo_assets/...`（图片插入功能写出的正是这种）完全匹配不到，于是「改写成功」的
/// 计数是假的、旧副本重校验时仍被引用 → 跳过移动 → 重复组永远处理不掉。
fn rewrite_reference_urls(
    content: &str,
    doc_rel: &str,
    old_asset_rel: &str,
    new_asset_rel: &str,
    only_path_moved: bool,
) -> (String, u32) {
    let parsed = MarkdownHtmlReferenceParser::new().parse(content, doc_rel);
    let mut raws: Vec<String> = Vec::new();
    for r in &parsed {
        if r.target == old_asset_rel
            && (!only_path_moved || r.path_moved)
            && !r.raw.is_empty()
            && !raws.iter().any(|x| x == &r.raw)
        {
            raws.push(r.raw.clone());
        }
    }
    if raws.is_empty() {
        return (content.to_string(), 0);
    }
    // 长的先替换，避免短串先命中长串内部（如 `mdgo_assets/x` 命中 `../mdgo_assets/x`）。
    raws.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let new_rel = encode_doc_path(&relative_between_docs(doc_rel, new_asset_rel));
    let code_ranges = if has_markdown_code_semantics(doc_rel) {
        markdown_code_ranges(content)
    } else {
        Vec::new()
    };
    // 只按解析器认为的“真实引用”位置改写：代码块/行内代码里的同名文本不能动
    // （原来用全文字符串 replace，会把代码示例里的同名路径也改掉）。
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for raw in &raws {
        let repl = replacement_for_raw(raw, &new_rel);
        let mut from = 0usize;
        while let Some(pos) = content[from..].find(raw.as_str()) {
            let start = from + pos;
            let end = start + raw.len();
            from = end.max(start + 1);
            if pos_in_ranges(start, &code_ranges) {
                continue;
            }
            if edits.iter().any(|(s, e, _)| start < *e && end > *s) {
                continue;
            }
            edits.push((start, end, repl.clone()));
        }
    }
    if edits.is_empty() {
        return (content.to_string(), 0);
    }
    edits.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(content.len());
    let mut last = 0usize;
    for (start, end, repl) in &edits {
        out.push_str(&content[last..*start]);
        out.push_str(repl);
        last = *end;
    }
    out.push_str(&content[last..]);
    (out, edits.len() as u32)
}

/// 改写一个文档中所有指向 `old_asset_rel` 的引用为 `new_asset_rel`，返回实际改写次数。
fn rewrite_document_refs(
    content: &mut String,
    doc_rel: &str,
    old_asset_rel: &str,
    new_asset_rel: &str,
    only_path_moved: bool,
) -> u32 {
    if is_outline_doc(doc_rel) {
        let before = parse_document_refs(content, doc_rel)
            .iter()
            .filter(|r| r.target == old_asset_rel && (!only_path_moved || r.path_moved))
            .count() as u32;
        if before == 0 {
            return 0;
        }
        let new_rel = relative_between_docs(doc_rel, new_asset_rel);
        rewrite_outline_image_uris(content, old_asset_rel, &new_rel);
        let after = parse_document_refs(content, doc_rel)
            .iter()
            .filter(|r| r.target == old_asset_rel && (!only_path_moved || r.path_moved))
            .count() as u32;
        before.saturating_sub(after)
    } else {
        let (next, n) =
            rewrite_reference_urls(content, doc_rel, old_asset_rel, new_asset_rel, only_path_moved);
        *content = next;
        n
    }
}

/// 扫描 `_local_images` / `_mubu_images` / `_images` / `images` 属性，
/// 解码 → 解析 JSON 数组 → 替换 `uri` 字段 → 重新 encodeURIComponent。
fn rewrite_outline_image_uris(content: &mut String, old_asset_rel: &str, new_rel: &str) {
    // 收集所有匹配到的 (start, end, attr_name, raw_value)。
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let attr_re = regex::Regex::new(
        r#"(?is)\b(_local_images|_mubu_images|_images|images)\s*=\s*"([^"]*)""#
    ).expect("outline attr re");
    for cap in attr_re.captures_iter(content) {
        let Some(full) = cap.get(0) else { continue };
        let raw = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        // XML 反转义
        let decoded_xml = raw
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        // percent-decode
        let decoded = percent_encoding::percent_decode_str(&decoded_xml)
            .decode_utf8()
            .map(|s| s.into_owned())
            .unwrap_or(decoded_xml.clone());
        // 尝试解析 JSON 数组，逐项替换 uri。
        let new_decoded = rewrite_json_uris(&decoded, old_asset_rel, new_rel);
        if new_decoded == decoded {
            continue;
        }
        // 重新 encodeURIComponent + XML 转义（双引号 → &quot;）。
        let reencoded = encode_uri_component(&new_decoded);
        let xml_escaped = reencoded.replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
        let replacement = format!("{}=\"{}\"", cap.get(1).map(|m| m.as_str()).unwrap_or("_local_images"), xml_escaped);
        edits.push((full.start(), full.end(), replacement));
    }
    // 从后往前替换，避免偏移失效。
    let mut s = std::mem::take(content);
    for (start, end, repl) in edits.into_iter().rev() {
        s.replace_range(start..end, &repl);
    }
    *content = s;
}

/// 解析 `[{uri:"..."}, ...]` JSON 数组，把里面等于 `old_asset_rel` 或 `mdgo_assets/<old_rel>`
/// 的 uri 换成 `new_rel`；非数组/未变化时原样返回。
fn rewrite_json_uris(s: &str, old_asset_rel: &str, new_rel: &str) -> String {
    let trimmed = s.trim();
    if !trimmed.starts_with('[') {
        return s.to_string();
    }
    let old_rel_any = old_asset_rel.strip_prefix("mdgo_assets/").unwrap_or(old_asset_rel);
    // 简易 JSON 数组重写：找到所有 "uri":"..." 键值对并替换。
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        // 匹配 "uri"
        if i + 5 <= bytes.len() && bytes[i] == b'"' && &bytes[i + 1..i + 4] == b"uri" && bytes[i + 4] == b'"' {
            out.push_str("\"uri\"");
            i += 5;
            // 跳到冒号
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') { out.push(bytes[i] as char); i += 1; }
            if i < bytes.len() && bytes[i] == b':' {
                out.push(':'); i += 1;
            }
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') { out.push(bytes[i] as char); i += 1; }
            if i < bytes.len() && bytes[i] == b'"' {
                // 读字符串值
                out.push('"'); i += 1;
                let mut val = String::new();
                while i < bytes.len() {
                    let ch = bytes[i] as char;
                    if ch == '"' { break; }
                    if ch == '\\' && i + 1 < bytes.len() {
                        let esc = bytes[i + 1] as char;
                        let mapped = match esc {
                            '"' => '"',
                            '\\' => '\\',
                            '/' => '/',
                            'n' => '\n',
                            't' => '\t',
                            _ => esc,
                        };
                        val.push(mapped);
                        i += 2;
                    } else {
                        val.push(ch);
                        i += 1;
                    }
                }
                // 做替换
                let new_val = if val == old_asset_rel || val == old_rel_any || val.ends_with(&format!("/{}", old_rel_any)) {
                    new_rel.to_string()
                } else {
                    val
                };
                // 重新 JSON 转义
                for ch in new_val.chars() {
                    match ch {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        _ => out.push(ch),
                    }
                }
                if i < bytes.len() && bytes[i] == b'"' {
                    out.push('"'); i += 1;
                }
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// 一键修复所有 pathMovedRefs：把每条 original 写法替换为当前文档目录下的正确相对路径。
/// 传 doc_index 时只修复该文档。
pub fn fix_path_moved(
    root: &Path,
    config: &ScanConfig,
    doc_index: Option<usize>,
) -> Result<FixPathMovedResult, String> {
    let root = canonical_root(root)?;
    let snapshot = scan_root(&root, config)?;
    let mut refs_fixed: u32 = 0;
    let mut docs_rewritten: u32 = 0;
    // 按文档去重，保证同一文档只读/写一次。
    let mut doc_paths: Vec<String> = Vec::new();
    for pm in &snapshot.path_moved_refs {
        if let Some(idx) = doc_index {
            if pm.doc_index != idx {
                continue;
            }
        }
        if !doc_paths.contains(&pm.doc_path) {
            doc_paths.push(pm.doc_path.clone());
        }
    }

    for doc_path in doc_paths {
        let items: Vec<&crate::core::assets::model::PathMovedReference> = snapshot
            .path_moved_refs
            .iter()
            .filter(|x| x.doc_path == doc_path)
            .filter(|x| doc_index.map(|idx| x.doc_index == idx).unwrap_or(true))
            .collect();
        let doc_abs = root.join(&doc_path);
        let original = fs::read_to_string(&doc_abs)
            .map_err(|e| format!("读取文档 {} 失败: {}", doc_path, e))?;
        let mut content = original.clone();
        let mut changed: u32 = 0;
        for it in &items {
            // expected = mdgo_assets/...（按字面量归约出的目标），actual = 附件实际所在根路径。
            // 用解析器拿到文档里的原始写法，按“文档当前位置 → actual”的正确相对路径改写。
            // 只动 path_moved 的写法（本来正确的引用不要重复改写/计数）。
            changed += rewrite_document_refs(&mut content, &doc_path, &it.expected, &it.actual, true);
        }
        if changed == 0 {
            continue;
        }
        let tmp = doc_abs.with_file_name(format!(
            ".{}.{}.pathfix.tmp",
            doc_abs.file_name().and_then(|s| s.to_str()).unwrap_or("doc"),
            std::process::id()
        ));
        fs::write(&tmp, &content).map_err(|e| format!("写入临时文件失败: {}", e))?;
        fs::rename(&tmp, &doc_abs).map_err(|e| format!("保存文档失败: {}", e))?;
        refs_fixed += changed;
        docs_rewritten += 1;
    }
    let refreshed = scan_root(&root, config)?;
    Ok(FixPathMovedResult { refs_fixed, docs_rewritten, snapshot: refreshed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::assets::manifest::manifest_path;
    fn setup() -> (tempfile::TempDir, ScanConfig) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, data) in [
            ("mdgo_assets/a.png", b"A" as &[u8]),
            ("mdgo_assets/b.png", b"B"),
            ("mdgo_assets/keep.png", b"keep"),
        ] {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        fs::write(root.join("note.md"), "![keep](mdgo_assets/keep.png)\n").unwrap();
        (tmp, ScanConfig::default())
    }

    #[test]
    fn execute_moves_to_managed_trash_and_restores_without_overwrite() {
        let (tmp, config) = setup();
        let root = tmp.path();
        let preview = cleanup_preview(root, &config, &["a.png".into(), "keep.png".into()]).unwrap();
        assert_eq!(preview.total_count, 1);
        assert_eq!(preview.skipped.len(), 1);
        assert_eq!(preview.skipped[0].path, "keep.png");

        let result = cleanup_execute(root, &config, &["a.png".into()]).unwrap();
        assert_eq!(result.success_count, 1);
        assert_eq!(result.failed_count, 0);
        assert!(!root.join("mdgo_assets/a.png").exists());
        assert!(root.join("mdgo_assets/keep.png").exists());
        assert!(manifest_path(root).exists());
        assert_eq!(result.snapshot.bin.len(), 1);
        assert_eq!(result.snapshot.files.len(), 2);

        // 原路径出现同名新文件：恢复必须换名，不能覆盖。
        fs::write(root.join("mdgo_assets/a.png"), b"NEW").unwrap();
        let item_id = result.snapshot.bin[0].id.clone();
        let restored = restore_item(root, &config, &item_id).unwrap();
        assert!(restored.was_conflict);
        assert_ne!(restored.path, "a.png");
        assert!(restored.path.contains("回收站恢复"));
        assert_eq!(fs::read(root.join("mdgo_assets/a.png")).unwrap(), b"NEW");
        assert_eq!(fs::read(root.join("mdgo_assets").join(&restored.path)).unwrap(), b"A");
        assert!(restored.snapshot.bin.is_empty());
        assert_eq!(restored.snapshot.restores.len(), 1);
    }

    #[test]
    fn repair_reference_replaces_only_target_line_and_rescans() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("mdgo_assets")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("mdgo_assets/a.png"), b"A").unwrap();
        fs::write(
            root.join("docs/guide.md"),
            "# Guide\n![broken](../mdgo_assets/missing.png)\nend\n",
        )
        .unwrap();
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert_eq!(before.broken_refs.len(), 1);
        assert_eq!(before.broken_refs[0].original, "../mdgo_assets/missing.png");
        let after = repair_reference(
            root,
            &config,
            "docs/guide.md",
            before.broken_refs[0].line,
            &before.broken_refs[0].original,
            "mdgo_assets/a.png",
        )
        .unwrap();
        assert!(after.broken_refs.is_empty());
        assert_eq!(after.files[0].ref_docs, 1);
        let text = fs::read_to_string(root.join("docs/guide.md")).unwrap();
        assert!(text.contains("../mdgo_assets/a.png"));
        assert!(text.contains("# Guide") && text.contains("end"));
    }

    #[test]
    fn unresolved_documents_block_auto_cleanup_until_scope_is_parsed() {
        let (tmp, config) = setup();
        let root = tmp.path();
        // 无法解析的文档可能包含对 a.png 的引用：不能只因已解析文档未引用就自动清理。
        fs::write(root.join("spec.pdf"), b"unsupported fixture").unwrap();
        let snapshot = scan_root(root, &config).unwrap();
        assert!(snapshot.scan.cleanup_blocked);
        let reason = snapshot.scan.cleanup_block_reason.clone().unwrap_or_default();
        assert!(reason.contains("不支持解析"), "{reason}");

        let preview = cleanup_preview(root, &config, &["a.png".into()]).unwrap();
        assert_eq!(preview.total_count, 0);
        assert_eq!(preview.skipped.len(), 1);
        assert!(preview.skipped[0].reason.contains("自动清理已暂停"));

        let blocked = cleanup_execute(root, &config, &["a.png".into()]).unwrap();
        assert_eq!(blocked.success_count, 0);
        assert!(root.join("mdgo_assets/a.png").exists());
        assert!(blocked.snapshot.bin.is_empty());

        // 移除未解析范围后，重新校验通过才重新允许进入自动清理预览。
        fs::remove_file(root.join("spec.pdf")).unwrap();
        let preview = cleanup_preview(root, &config, &["a.png".into()]).unwrap();
        assert_eq!(preview.total_count, 1);
    }

    #[test]
    fn path_helpers_handle_relative_names_and_encoding() {
        assert_eq!(
            encode_doc_path(&relative_from_dir("docs/guides", "mdgo_assets/a b.png")),
            "../../mdgo_assets/a%20b.png"
        );
        assert_eq!(relative_from_dir("", "mdgo_assets/a.png"), "mdgo_assets/a.png");
        assert!(safe_doc_rel("../evil.md").is_err());
        assert!(safe_doc_rel("mdgo_assets/x.md").is_err());
    }

    #[test]
    fn batch_restore_restores_all_selected_without_overwrite() {
        let (tmp, config) = setup();
        let root = tmp.path();
        cleanup_execute(root, &config, &["a.png".into(), "b.png".into()]).unwrap();
        assert_eq!(scan_root(root, &config).unwrap().bin.len(), 2);
        // a.png 原路径被新文件占用
        fs::write(root.join("mdgo_assets/a.png"), b"NEW").unwrap();
        let bin = scan_root(root, &config).unwrap().bin;
        let a_id = bin.iter().find(|b| b.path == "a.png").unwrap().id.clone();
        let b_id = bin.iter().find(|b| b.path == "b.png").unwrap().id.clone();
        let res = restore_items(root, &config, &[a_id.clone(), b_id.clone()]).unwrap();
        assert_eq!(res.success_count, 2);
        assert_eq!(res.failed_count, 0);
        let a_item = res.items.iter().find(|i| i.bin_id == a_id).unwrap();
        assert!(a_item.was_conflict);
        assert!(a_item.new_path.contains("回收站恢复"));
        // 原 a.png 仍是 NEW
        assert_eq!(fs::read(root.join("mdgo_assets/a.png")).unwrap(), b"NEW");
        assert!(root.join("mdgo_assets").join(&a_item.new_path).exists());
        assert!(root.join("mdgo_assets/b.png").exists());
        assert!(res.snapshot.bin.is_empty());
        assert_eq!(res.snapshot.restores.len(), 2);
        let restore_ids: std::collections::HashSet<&str> =
            res.snapshot.restores.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(restore_ids.len(), 2, "同一批次恢复记录 id 不能重复");
    }

    #[test]
    fn purge_many_permanently_deletes_selected_and_empty_all() {
        let (tmp, config) = setup();
        let root = tmp.path();
        cleanup_execute(root, &config, &["a.png".into(), "b.png".into()]).unwrap();
        let bin = scan_root(root, &config).unwrap().bin;
        let a_id = bin.iter().find(|b| b.path == "a.png").unwrap().id.clone();
        let b_id = bin.iter().find(|b| b.path == "b.png").unwrap().id.clone();

        // 1) 只永久删除 a.png
        let res = purge_items(root, &config, &[a_id.clone()], false).unwrap();
        assert_eq!(res.success_count, 1);
        let remaining = scan_root(root, &config).unwrap().bin;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, b_id);

        // 2) 清空回收站
        let res2 = purge_items(root, &config, &[], true).unwrap();
        assert_eq!(res2.success_count, 1);
        assert!(res2.emptied);
        assert!(scan_root(root, &config).unwrap().bin.is_empty());
    }

    #[test]
    fn purge_is_idempotent_when_recycle_file_is_already_missing() {
        let (tmp, config) = setup();
        let root = tmp.path();
        cleanup_execute(root, &config, &["a.png".into()]).unwrap();
        let bin = scan_root(root, &config).unwrap().bin;
        let item = &bin[0];
        let trash_abs = root.join(item.trash_rel.clone().unwrap());
        fs::remove_file(&trash_abs).unwrap(); // 模拟“文件已删但清单没删”的残留
        let res = purge_items(root, &config, &[item.id.clone()], false).unwrap();
        assert_eq!(res.success_count, 1);
        assert!(scan_root(root, &config).unwrap().bin.is_empty());
    }

    fn write_file(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, data).unwrap();
    }

    #[test]
    fn deduplicate_rewrites_relative_markdown_refs_before_moving_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/a.png", b"same-bytes");
        write_file(root, "mdgo_assets/sub/b.png", b"same-bytes");
        write_file(root, "docs/one.md", b"![a](../mdgo_assets/a.png)\n");
        write_file(root, "docs/one2.md", b"![a2](../mdgo_assets/a.png)\n");
        write_file(
            root,
            "docs/two.md",
            b"# two\n![b](../mdgo_assets/sub/b.png)\n<img src=\"../mdgo_assets/sub/b.png\">\n\n[ref]: ../mdgo_assets/sub/b.png\n\n![ref][ref]\n",
        );
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert_eq!(before.duplicate_groups.len(), 1);
        assert_eq!(before.duplicate_groups[0].copies.len(), 2);
        // a.png 被 2 篇文档引用，sub/b.png 被 1 篇 → 保留 a.png，移走 sub/b.png
        let group_id = before.duplicate_groups[0].id.clone();
        let res = deduplicate_group(root, &config, &group_id).unwrap();
        assert_eq!(res.kept_path, "a.png");
        assert_eq!(res.moved_paths, vec!["sub/b.png".to_string()]);
        assert!(res.skipped.is_empty());
        assert_eq!(res.docs_rewritten, 1);
        assert_eq!(res.refs_rewritten, 3);
        assert!(res.snapshot.duplicate_groups.is_empty());
        assert!(root.join("mdgo_assets/a.png").exists());
        assert!(!root.join("mdgo_assets/sub/b.png").exists());
        assert_eq!(res.snapshot.bin.len(), 1);
        let doc = fs::read_to_string(root.join("docs/two.md")).unwrap();
        assert!(doc.contains("![b](../mdgo_assets/a.png)"), "{doc}");
        assert!(doc.contains("src=\"../mdgo_assets/a.png\""), "{doc}");
        assert!(doc.contains("[ref]: ../mdgo_assets/a.png"), "{doc}");
        assert!(!doc.contains("sub/b.png"), "{doc}");
        assert!(res.snapshot.broken_refs.is_empty());
        assert!(res.snapshot.path_moved_refs.is_empty());
        assert_eq!(res.snapshot.files.len(), 1);
        assert_eq!(res.snapshot.files[0].ref_docs, 3);
    }

    #[test]
    fn deduplicate_rewrites_path_moved_refs_and_moves_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/a.png", b"same-bytes");
        write_file(root, "mdgo_assets/sub/b.png", b"same-bytes");
        write_file(root, "docs/one.md", b"![a](../mdgo_assets/a.png)\n");
        // 文档写的相对路径已漂移（位于 docs/sub/deep/，../mdgo_assets 解析不到），
        // 但按字面量兜底仍指向 mdgo_assets/sub/b.png。
        write_file(
            root,
            "docs/sub/deep/note.md",
            b"![b](../mdgo_assets/sub/b.png)\n",
        );
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert_eq!(before.duplicate_groups.len(), 1);
        assert_eq!(before.path_moved_refs.len(), 1);
        let group_id = before.duplicate_groups[0].id.clone();
        let res = deduplicate_group(root, &config, &group_id).unwrap();
        assert_eq!(res.kept_path, "a.png");
        assert_eq!(res.moved_paths, vec!["sub/b.png".to_string()]);
        assert_eq!(res.docs_rewritten, 1);
        assert!(res.snapshot.duplicate_groups.is_empty());
        assert!(res.snapshot.path_moved_refs.is_empty());
        let doc = fs::read_to_string(root.join("docs/sub/deep/note.md")).unwrap();
        assert!(doc.contains("![b](../../../mdgo_assets/a.png)"), "{doc}");
        assert_eq!(res.snapshot.broken_refs.len(), 0);
    }

    #[test]
    fn deduplicate_refuses_when_scan_scope_is_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/a.png", b"same-bytes");
        write_file(root, "mdgo_assets/sub/b.png", b"same-bytes");
        write_file(root, "docs/one.md", b"![a](../mdgo_assets/a.png)\n");
        write_file(root, "docs/two.md", b"![b](../mdgo_assets/sub/b.png)\n");
        write_file(root, "spec.pdf", b"unsupported");
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert!(before.scan.cleanup_blocked);
        let group_id = before.duplicate_groups[0].id.clone();
        let err = deduplicate_group(root, &config, &group_id).unwrap_err();
        assert!(err.contains("无法自动处理重复文件"), "{err}");
        assert!(root.join("mdgo_assets/a.png").exists());
        assert!(root.join("mdgo_assets/sub/b.png").exists());
        assert_eq!(
            fs::read_to_string(root.join("docs/two.md")).unwrap(),
            "![b](../mdgo_assets/sub/b.png)\n"
        );
    }

    #[test]
    fn fix_path_moved_rewrites_relative_reference_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/img/a.png", b"img");
        write_file(root, "docs/sub/note.md", b"# n\n![a](../mdgo_assets/img/a.png)\n");
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert_eq!(before.path_moved_refs.len(), 1);
        assert_eq!(
            before.path_moved_refs[0].expected_rel,
            "../../mdgo_assets/img/a.png"
        );
        let res = fix_path_moved(root, &config, None).unwrap();
        assert_eq!(res.refs_fixed, 1);
        assert_eq!(res.docs_rewritten, 1);
        assert!(res.snapshot.path_moved_refs.is_empty());
        let text = fs::read_to_string(root.join("docs/sub/note.md")).unwrap();
        assert!(text.contains("![a](../../mdgo_assets/img/a.png)"), "{text}");
        assert_eq!(res.snapshot.files[0].ref_docs, 1);
    }

    #[test]
    fn cleanup_keeps_files_that_are_only_referenced_by_moved_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/img/a.png", b"img");
        write_file(root, "docs/sub/note.md", b"![a](../mdgo_assets/img/a.png)\n");
        let config = ScanConfig::default();
        let snap = scan_root(root, &config).unwrap();
        assert_eq!(snap.files[0].ref_docs, 0);
        assert_eq!(snap.path_moved_refs.len(), 1);
        let preview = cleanup_preview(root, &config, &["img/a.png".into()]).unwrap();
        assert_eq!(preview.total_count, 0);
        assert!(preview.skipped[0].reason.contains("路径变更"), "{:?}", preview.skipped);
        let res = cleanup_execute(root, &config, &["img/a.png".into()]).unwrap();
        assert_eq!(res.success_count, 0);
        assert!(root.join("mdgo_assets/img/a.png").exists());
    }

    #[test]
    fn deduplicate_does_not_rewrite_references_inside_code_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "mdgo_assets/a.png", b"same-bytes");
        write_file(root, "mdgo_assets/sub/b.png", b"same-bytes");
        write_file(
            root,
            "docs/one.md",
            b"![a](../mdgo_assets/a.png)\n![a2](../mdgo_assets/a.png)\n",
        );
        write_file(
            root,
            "docs/two.md",
            b"![b](../mdgo_assets/sub/b.png)\n\n```md\n![demo](../mdgo_assets/sub/b.png)\n```\n",
        );
        let config = ScanConfig::default();
        let before = scan_root(root, &config).unwrap();
        assert_eq!(before.duplicate_groups.len(), 1);
        let group_id = before.duplicate_groups[0].id.clone();
        let res = deduplicate_group(root, &config, &group_id).unwrap();
        // 代码块内的示例引用不计入引用数，所以只改写 1 处；代码块内容保持原样
        assert_eq!(res.refs_rewritten, 1);
        let doc = fs::read_to_string(root.join("docs/two.md")).unwrap();
        assert!(doc.contains("![b](../mdgo_assets/a.png)"), "{doc}");
        assert!(
            doc.contains("![demo](../mdgo_assets/sub/b.png)"),
            "代码块不应被改写: {doc}"
        );
        assert!(res.snapshot.duplicate_groups.is_empty());
    }
}
