//! `mdgo-pdf://` 受限 PDF 资源协议。
//!
//! URL 只携带 `doc_id`：后端从当前知识库的文档注册表解析路径，限定 kind=pdf、
//! 当前路径存在且在知识库根目录内。支持单段 Range（PDF.js 需要 206）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use http::header::{
    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, RANGE,
};
use http::{Method, Request, Response, StatusCode};
use percent_encoding::percent_decode_str;
use tauri::Manager;

fn cors(builder: http::response::Builder) -> http::response::Builder {
    builder
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
        .header(ACCESS_CONTROL_ALLOW_HEADERS, "Range")
        .header(ACCESS_CONTROL_EXPOSE_HEADERS, "Content-Range, Content-Length, Accept-Ranges")
}

fn plain(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    cors(Response::builder().status(status).header(CONTENT_TYPE, "text/plain; charset=utf-8"))
        .body(message.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

/// 解析单段 Range（`bytes=start-end` / `bytes=start-` / `bytes=-suffix`）。
/// 多段、语法错误返回 Ok(None) → 保守返回完整 200；起点越界返回 Err(()) → 416。
fn parse_range(raw: &str, total: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = raw.strip_prefix("bytes=") else { return Ok(None); };
    if spec.contains(',') || total == 0 {
        return Ok(None);
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return Ok(None); };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let Ok(suffix) = b.parse::<u64>() else { return Ok(None); };
        if suffix == 0 {
            return Err(());
        }
        let start = total.saturating_sub(suffix);
        return Ok(Some((start, total - 1)));
    }
    let Ok(start) = a.parse::<u64>() else { return Ok(None); };
    if start >= total {
        return Err(());
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        let Ok(v) = b.parse::<u64>() else { return Ok(None); };
        v.min(total - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some((start, end)))
}

fn read_slice(path: &std::path::Path, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(len.min(32 * 1024 * 1024) as usize);
    let mut take = file.take(len);
    take.read_to_end(&mut buf)?;
    Ok(buf)
}

pub fn handle_pdf_protocol<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    if request.method() == Method::OPTIONS {
        return cors(Response::builder().status(StatusCode::NO_CONTENT))
            .body(Vec::new())
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }
    let state = match app.try_state::<crate::AppState>() {
        Some(s) => s,
        None => return plain(StatusCode::SERVICE_UNAVAILABLE, "AppState 不可用"),
    };
    let Some(dir) = state.watcher.get_watch_dir() else {
        return plain(StatusCode::NOT_FOUND, "当前没有打开的知识库");
    };
    // convertFileSrc 在 Windows 可能把 /doc/<id> 的斜杠编码成 %2F；统一解码后解析。
    let decoded = percent_decode_str(request.uri().path()).decode_utf8_lossy();
    let trimmed = decoded.trim_start_matches('/');
    let Some(doc_id) = trimmed.strip_prefix("doc/").and_then(|r| r.split('/').next()) else {
        return plain(StatusCode::BAD_REQUEST, "资源路径必须是 /doc/{doc_id}");
    };
    let path = match super::resolve_doc_for_protocol(&dir, doc_id) {
        Ok(p) => p,
        Err(e) => return plain(StatusCode::NOT_FOUND, &e),
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return plain(StatusCode::NOT_FOUND, "PDF 文件不可读");
    };
    let total = meta.len();
    let range_header = request.headers().get(RANGE).and_then(|v| v.to_str().ok());
    let parsed = range_header.map(|raw| parse_range(raw, total)).unwrap_or(Ok(None));
    let (status, start, end) = match parsed {
        Err(()) => {
            let resp = cors(Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{total}")))
            .body(Vec::new());
            return resp.unwrap_or_else(|_| Response::new(Vec::new()));
        }
        Ok(Some((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
        Ok(None) => (StatusCode::OK, 0, total.saturating_sub(1)),
    };
    let len = if total == 0 { 0 } else { end.saturating_sub(start) + 1 };
    let body = if request.method() == Method::HEAD || len == 0 {
        Vec::new()
    } else {
        match read_slice(&path, start, len) {
            Ok(b) => b,
            Err(e) => return plain(StatusCode::INTERNAL_SERVER_ERROR, &format!("读取 PDF 失败: {e}")),
        }
    };
    let mut builder = cors(Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/pdf")
        .header(ACCEPT_RANGES, "bytes")
        .header(CONTENT_LENGTH, len.to_string()));
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(CONTENT_RANGE, format!("bytes {start}-{end}/{total}"));
    }
    builder.body(body).unwrap_or_else(|_| Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_range_forms_and_invalid_bounds() {
        assert_eq!(parse_range("bytes=0-9", 100), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=90-999", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Err(()));
        assert_eq!(parse_range("bytes=-0", 100), Err(()));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), Ok(None));
        assert_eq!(parse_range("not-bytes", 100), Ok(None));
    }
}
