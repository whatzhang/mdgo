//! 资源附件分析的 Tauri 命令层。
//!
//! 这一层只做参数适配、并发闸门和阻塞线程池调度，不包含扫描/解析/统计逻辑。
//! 互斥锁把清理、恢复、修复引用等“写操作”串行化；
//! 只读扫描可并行执行，互不阻塞。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use tokio::sync::RwLock;

use crate::core::assets::cleanup;
use crate::core::assets::model::{
    AssetSnapshot, BatchPurgeResult, BatchRestoreResult, CleanupExecuteResult, CleanupPreview,
    DeduplicateGroupResult, FixPathMovedResult, RestoreExecuteResult,
};
use crate::core::assets::repository::ScanConfig;
use crate::core::assets::scanner::{scan_root, scan_root_with_cancel};

/// 读写闸门：
/// - 写操作（清理/恢复/去重/修复）取写锁，保证“重新校验 → 移动 → 写清单”不交错；
/// - 只读扫描/预览取读锁，避免并发写操作期间读到“移动了一半”的中间态，
///   同时多个只读扫描之间仍可并行（读锁共享）。
static MUTATION_LOCK: RwLock<()> = RwLock::const_new(());

/// 运行中的可取消扫描：request_id → 取消令牌。只保存轻量标志，不保留扫描数据。
fn scan_registry() -> &'static StdMutex<HashMap<String, Arc<AtomicBool>>> {
    static REGISTRY: OnceLock<StdMutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn config_from(
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
) -> ScanConfig {
    ScanConfig {
        dir_blacklist: dir_blacklist.unwrap_or_default(),
        file_blacklist: file_blacklist.unwrap_or_default(),
        max_depth: max_depth.map(|d| d.clamp(1, 64)),
    }
}

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("资源附件后台任务执行失败: {}", e))?
}

/// 扫描当前知识库：`mdgo_assets/` + 所有可解析文档，返回完整快照。
#[tauri::command]
pub async fn assets_scan(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    request_id: Option<String>,
) -> Result<AssetSnapshot, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let cancel = request_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map(|id| {
            let flag = Arc::new(AtomicBool::new(false));
            if let Ok(mut registry) = scan_registry().lock() {
                registry.insert(id.to_string(), flag.clone());
            }
            flag
        });
    let _guard = MUTATION_LOCK.read().await;
    let result = blocking(move || {
        if cancel.is_some() {
            scan_root_with_cancel(Path::new(&root), &config, cancel)
        } else {
            scan_root(Path::new(&root), &config)
        }
    })
    .await;
    if let Some(id) = request_id.as_deref() {
        if let Ok(mut registry) = scan_registry().lock() {
            registry.remove(id);
        }
    }
    result
}

/// 取消仍在运行的显式扫描请求；返回是否找到该请求。
/// 取消是协作式的：当前正在计算的文件完成后停止，不返回半成品快照。
#[tauri::command]
pub fn assets_cancel_scan(request_id: String) -> bool {
    let Some(flag) = scan_registry()
        .lock()
        .ok()
        .and_then(|registry| registry.get(&request_id).cloned())
    else {
        return false;
    };
    flag.store(true, Ordering::Relaxed);
    true
}

/// 清理预览：基于当前磁盘状态重新扫描，过滤掉“仍有引用/已不存在”的附件。
#[tauri::command]
pub async fn assets_cleanup_preview(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    paths: Vec<String>,
) -> Result<CleanupPreview, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.read().await;
    blocking(move || cleanup::cleanup_preview(Path::new(&root), &config, &paths)).await
}

/// 执行清理：重新校验后移动到 MDGO 管理的回收站，原子保存任务记录，返回刷新后的快照。
#[tauri::command]
pub async fn assets_cleanup_execute(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    paths: Vec<String>,
) -> Result<CleanupExecuteResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::cleanup_execute(Path::new(&root), &config, &paths)).await
}

/// 从回收站恢复指定条目；原路径存在同名文件时自动使用新名称，绝不覆盖。
#[tauri::command]
pub async fn assets_cleanup_restore(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    item_id: String,
) -> Result<RestoreExecuteResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::restore_item(Path::new(&root), &config, &item_id)).await
}

/// 批量恢复回收站条目；原路径被占用时逐条自动换名，绝不覆盖。
#[tauri::command]
pub async fn assets_cleanup_restore_many(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    item_ids: Vec<String>,
) -> Result<BatchRestoreResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::restore_items(Path::new(&root), &config, &item_ids)).await
}

/// 批量永久删除回收站条目（不再可恢复）；传 empty_all=true 时清空整个回收站。
#[tauri::command]
pub async fn assets_cleanup_purge_many(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    item_ids: Vec<String>,
    empty_all: Option<bool>,
) -> Result<BatchPurgeResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let empty_all = empty_all.unwrap_or(false);
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::purge_items(Path::new(&root), &config, &item_ids, empty_all)).await
}

/// 自动处理一个重复文件组：保留最优副本，改写引用，其它副本移入回收站。
#[tauri::command]
pub async fn assets_deduplicate_group(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    group_id: String,
) -> Result<DeduplicateGroupResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::deduplicate_group(Path::new(&root), &config, &group_id)).await
}

/// 自动修复所有路径变更引用（doc_index 传 None 时修复全部文档）。
#[tauri::command]
pub async fn assets_fix_path_moved(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    doc_index: Option<usize>,
) -> Result<FixPathMovedResult, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || cleanup::fix_path_moved(Path::new(&root), &config, doc_index)).await
}

/// 修复文档中的一个失效引用（只改指定行的原始路径），随后重新扫描返回新快照。
#[tauri::command]
pub async fn assets_repair_reference(
    root_dir: String,
    dir_blacklist: Option<Vec<String>>,
    file_blacklist: Option<Vec<String>>,
    max_depth: Option<usize>,
    doc_path: String,
    line: u32,
    original: String,
    new_reference: String,
) -> Result<AssetSnapshot, String> {
    let config = config_from(dir_blacklist, file_blacklist, max_depth);
    let root = root_dir.clone();
    let _guard = MUTATION_LOCK.write().await;
    blocking(move || {
        cleanup::repair_reference(
            Path::new(&root),
            &config,
            &doc_path,
            line,
            &original,
            &new_reference,
        )
    })
    .await
}
