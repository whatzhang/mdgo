use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};

use crate::AppState;
use crate::core::IndexerConfig;

/// 启动文件监听（带防抖）
///
/// Idempotent：已在监听同一目录时直接返回；更换目录自动重启。
/// 黑名单写入 ConfigStore，供 Indexer 扫描时使用。
#[tauri::command]
pub async fn kb_start_watcher(
    app: AppHandle,
    dir_path: String,
    dir_blacklist: Vec<String>,
    file_blacklist: Vec<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();

    // 同步黑名单到全局 ConfigStore（保留已有分块/检索参数）
    state.config_store.update(IndexerConfig {
        dir_blacklist: dir_blacklist.clone(),
        file_blacklist: file_blacklist.clone(),
        ..state.config_store.read()
    });

    // 注入带 Tauri 事件发射的错误回调（覆盖初始的仅 eprintln 版本）
    let app_clone = app.clone();
    state.watcher.set_on_error(Arc::new(move |msg: &str| {
        log::error!("[watcher-err] {}", msg);
        let _ = app_clone.emit("watcher-error", msg.to_string());
    }));

    // 注入变更通知回调：索引更新后发射 kb-watcher-event，携带变更文件相对路径列表，通知前端刷新
    let app_clone2 = app.clone();
    state
        .watcher
        .set_on_changed(Arc::new(move |paths: &[String]| {
            let _ = app_clone2.emit("kb-watcher-event", paths.to_vec());
        }));

    // 启动 watcher（Idempotent）。文件 IPC 的安全边界以这个用户打开的目录为准，
    // 必须与 watcher 同步切换；先设边界成功再启动监听。
    crate::core::fs_policy::set_workspace_root(&dir_path)?;
    state
        .watcher
        .start(&dir_path, &dir_blacklist, &file_blacklist)?;
    app.asset_protocol_scope()
        .allow_directory(&dir_path, true)
        .map_err(|e| format!("授权当前知识库资源访问失败: {e}"))?;
    Ok(())
}

/// 停止文件监听
#[tauri::command]
pub async fn kb_stop_watcher(app: AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let old = state.watcher.get_watch_dir();
    state.watcher.stop();
    // 不保留上一个库的库外授权；根目录本身也失效，直到新库启动。
    crate::core::fs_policy::clear_workspace_root();
    if let Some(old) = old {
        let _ = app.asset_protocol_scope().forbid_directory(&old, true);
    }
    Ok(())
}

/// 设置索引开关（true = 对文件变更执行增量索引；false = 仅监听并失效缓存）
///
/// 即使索引关闭，watcher 仍持续运行并失效文件列表缓存，保证 ls 数据新鲜。
#[tauri::command]
pub async fn kb_set_indexing_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    state.watcher.set_indexing_enabled(enabled);
    Ok(())
}

/// 设置「代码文件索引」开关（true = 代码文件参与入库；false = 只索引文档类文件）
///
/// 关闭时立即清理索引里已有的代码文档，让「不索引、不入库」即时生效；
/// 文档 / PDF / Office / 大纲等文档类文件不受影响。
/// 返回被清理的代码文档数（开启时恒为 0）。
#[tauri::command]
pub async fn kb_set_code_indexing_enabled(
    app: AppHandle,
    enabled: bool,
    dir_path: Option<String>,
) -> Result<u32, String> {
    let state = app.state::<AppState>();

    // 先落配置：后续任何索引入口（全量/增量/watcher）都按同一口径过滤
    let mut cfg = state.config_store.read();
    if enabled && cfg.index_code_files {
        return Ok(0); // 已开启且无需重复处理
    }
    cfg.index_code_files = enabled;
    state.config_store.update(cfg);

    if enabled {
        return Ok(0);
    }

    let dir = match dir_path {
        Some(d) if !d.trim().is_empty() => d,
        _ => return Ok(0),
    };
    state.indexer.remove_code_documents(&dir).await
}
