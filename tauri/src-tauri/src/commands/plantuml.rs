//! PlantUML 渲染命令层（IPC 边界）。
//!
//! 只做参数校验与错误抹平，渲染逻辑在 `services::plantuml`（SRP / DIP）。
//! 前端传入的是已编码好的 PlantUML 片段（编码在前端完成，避免在 Rust 重造 deflate 变体编码器）。

use crate::services::plantuml;

/// 渲染 PlantUML 为 SVG 文本。
///
/// `encoded`：PlantUML 压缩编码串（前端 `plantumlEncoder.encode()` 的产物）。
/// 返回 SVG 原始文本；语法错误时 PlantUML 返回的是错误图片的 SVG，前端按原逻辑展示。
#[tauri::command]
pub async fn plantuml_render(encoded: String) -> Result<String, String> {
    log::info!(
        "[plantuml] 收到渲染请求: encoded_chars={}",
        encoded.chars().count()
    );
    plantuml::render_svg(&encoded).await.map_err(|e| {
        log::warn!("[plantuml] 渲染失败: {}", e);
        e
    })
}
