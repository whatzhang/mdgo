//! PDF 知识基础设施的 Tauri 命令边界。
//!
//! 只保留正式 PDF 查看器和 PDF 小助手桥接所需的文档状态接口。
//! 人工批注、Markdown Annotation Adapter 与文档 Link 子系统已整体删除。

use crate::core::pdfkb::{self, OpenDocumentResult, SourceCheckResult};

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(e) => Err(format!("PDF 任务执行失败: {e}")),
    }
}

#[tauri::command]
pub async fn pdf_document_open(
    dir_path: String,
    rel_path: String,
) -> Result<OpenDocumentResult, String> {
    run_blocking(move || pdfkb::open_document(&dir_path, &rel_path)).await
}

#[tauri::command]
pub async fn pdf_document_apply_change(
    dir_path: String,
    rel_path: String,
) -> Result<OpenDocumentResult, String> {
    run_blocking(move || pdfkb::apply_document_change(&dir_path, &rel_path)).await
}

/// 点击带出处的引用前做一次轻量哈希校验。只返回状态/当前路径，不跳转也不改文件。
#[tauri::command]
pub async fn document_source_check(
    dir_path: String,
    doc_id: Option<String>,
    fallback_rel_path: Option<String>,
    expected_hash: Option<String>,
) -> Result<SourceCheckResult, String> {
    run_blocking(move || {
        pdfkb::check_source_snapshot(
            &dir_path,
            doc_id.as_deref(),
            fallback_rel_path.as_deref(),
            expected_hash.as_deref(),
        )
    })
    .await
}
