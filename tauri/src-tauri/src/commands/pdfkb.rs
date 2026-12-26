//! PDF 知识基础设施的 Tauri 命令边界。
//!
//! 只保留文档身份/Citation 相关命令和正式 PDF 查看器桥接所需的数据接口。
//! 人工批注、Markdown Annotation Adapter 与文档 Link 子系统已整体删除。

use crate::core::pdfkb::{self, CitationRecord, CreateCitationInput, OpenDocumentResult};
use tauri::Emitter;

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

#[tauri::command]
pub async fn pdf_citations_create(
    dir_path: String,
    rel_path: String,
    input: CreateCitationInput,
) -> Result<CitationRecord, String> {
    run_blocking(move || pdfkb::create_citation(&dir_path, &rel_path, input)).await
}

#[tauri::command]
pub async fn pdf_citations_list(
    dir_path: String,
    rel_path: String,
) -> Result<Vec<CitationRecord>, String> {
    run_blocking(move || pdfkb::list_citations(&dir_path, &rel_path)).await
}

#[tauri::command]
pub async fn pdf_assistant_citations_save(
    app: tauri::AppHandle,
    dir_path: String,
    rel_path: String,
    conversation_id: String,
    message_id: String,
    answer: String,
    evidence: Vec<pdfkb::assistant_tools::PdfEvidence>,
) -> Result<usize, String> {
    let rel_path_for_emit = rel_path.clone();
    let inserted = run_blocking(move || {
        pdfkb::assistant_tools::save_assistant_citations(
            &dir_path,
            &rel_path,
            &conversation_id,
            &message_id,
            &answer,
            &evidence,
        )
    })
    .await?;
    if inserted > 0 {
        let _ = app.emit(
            "pdf:citations-changed",
            serde_json::json!({
                "relPath": rel_path_for_emit,
                "inserted": inserted,
                "origin": "assistant"
            }),
        );
    }
    Ok(inserted)
}
