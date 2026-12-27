//! 本地推理模型的下载状态与缓存信息。模型字节写入系统缓存目录，不进入配置备份。

use std::sync::atomic::{AtomicBool, Ordering};

/// 一次 embedding 下载的生命周期；失败后复位，下次使用或启动时可自动重试。
static DOWNLOAD_STARTED: AtomicBool = AtomicBool::new(false);

/// 启动一次 embedding 后台下载（进程内幂等）。两个模型都由业务路径自动懒下载，
/// 此函数只用于启动后的后台预热，不要求用户额外允许。
pub fn start_embedding_download() -> bool {
    if crate::core::model_download::is_model_cached() || crate::core::db::utils::is_model_ready() {
        return false;
    }
    if DOWNLOAD_STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    std::thread::spawn(|| {
        let result = crate::core::db::utils::ensure_model_ready();
        DOWNLOAD_STARTED.store(false, Ordering::Release);
        match result {
            Ok(p) => log::info!("[model_download] 本地向量模型已就绪: {}", p.display()),
            Err(e) => log::warn!("[model_download] 本地向量模型下载失败: {e}"),
        }
    });
    true
}

#[derive(serde::Serialize)]
pub struct LocalModelItemInfo {
    pub name: String,
    pub path: String,
    pub cached: bool,
    pub downloading: bool,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
}

/// 缓存目录和进程内状态摘要；不返回文件内容，也不列举用户目录其他内容。
#[derive(serde::Serialize)]
pub struct LocalModelCacheInfo {
    pub embedding: LocalModelItemInfo,
    pub reranker: LocalModelItemInfo,
}

#[tauri::command]
pub fn local_model_cache_info() -> LocalModelCacheInfo {
    use crate::core::model_download as md;
    let embedding_cached = md::is_model_cached() || crate::core::db::utils::is_model_ready();
    let embedding_downloading = md::embedding_downloading() || DOWNLOAD_STARTED.load(Ordering::Acquire);
    let (reranker_downloading, reranker_error) = md::reranker_download_status();
    let reranker_cached = md::is_reranker_cached();
    LocalModelCacheInfo {
        embedding: LocalModelItemInfo {
            name: md::MODEL_NAME.to_string(),
            path: md::model_cache_dir().to_string_lossy().to_string(),
            cached: embedding_cached,
            downloading: embedding_downloading,
            downloaded_bytes: if embedding_downloading {
                md::temporary_download_bytes(md::MODEL_NAME)
            } else {
                0
            },
            total_bytes: md::EMBEDDING_TOTAL_BYTES,
            error: if embedding_cached {
                None
            } else {
                crate::core::db::utils::model_load_error()
            },
        },
        reranker: LocalModelItemInfo {
            name: md::RERANKER_MODEL_NAME.to_string(),
            path: md::reranker_cache_dir().to_string_lossy().to_string(),
            cached: reranker_cached,
            downloading: reranker_downloading,
            downloaded_bytes: if reranker_downloading {
                md::temporary_download_bytes(md::RERANKER_MODEL_NAME)
            } else {
                0
            },
            total_bytes: md::RERANKER_TOTAL_BYTES,
            error: if reranker_cached { None } else { reranker_error },
        },
    }
}
