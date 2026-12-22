//! 库外文档网关与系统打开队列。
//!
//! - 原生入口只把本地文件路径放入待处理队列，由前端在页面就绪后拉取；
//! - 库外文档经登记获得会话内 `docId`，之后的写回和另存只接受 `docId`；
//! - 写回必须匹配打开/上次保存时记录的内容摘要，原文件被外部修改时返回冲突；
//! - 队列与登记都在内存，退出即清理，不写任何知识库状态。

use crate::core::external_import::{import_into_library, ImportReport};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use tauri::{AppHandle, Emitter};

#[derive(Default)]
struct QueueAndRegistry {
    next_batch: u64,
    queue: VecDeque<PendingBatch>,
    next_doc: u64,
    docs: HashMap<String, ExternalDocEntry>,
    by_path: HashMap<PathBuf, String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBatch {
    pub id: u64,
    pub paths: Vec<String>,
}

struct ExternalDocEntry {
    path: PathBuf,
    digest: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExternalDocInfo {
    pub doc_id: String,
    pub path: String,
    pub name: String,
    pub extension: String,
    pub size: u64,
    pub modified_ms: u64,
    pub read_only: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRegistration {
    pub requested: String,
    pub doc: Option<ExternalDocInfo>,
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditStart {
    pub digest: String,
    pub size: u64,
    pub modified_ms: u64,
    pub read_only: bool,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExternalWriteOutcome {
    pub written: bool,
    pub conflict: bool,
    pub error: Option<String>,
    pub digest: Option<String>,
    pub size: Option<u64>,
    pub modified_ms: Option<u64>,
}

static STATE: OnceLock<Mutex<QueueAndRegistry>> = OnceLock::new();

fn state() -> &'static Mutex<QueueAndRegistry> {
    STATE.get_or_init(|| Mutex::new(QueueAndRegistry::default()))
}

/// 入队一次系统打开/图标投放请求。只接受真实存在的普通文件；目录和不存在的路径忽略。
pub fn enqueue_open_paths(paths: Vec<PathBuf>) -> Option<u64> {
    let mut clean = Vec::new();
    for p in paths {
        if p.is_file() {
            clean.push(p.to_string_lossy().to_string());
        }
    }
    if clean.is_empty() {
        return None;
    }
    let mut st = state().lock().ok()?;
    st.next_batch += 1;
    let id = st.next_batch;
    st.queue.push_back(PendingBatch { id, paths: clean });
    Some(id)
}

pub fn notify_open_available(app: &AppHandle) {
    let _ = app.emit("external-docs:open-available", ());
}

/// 将一次启动的原始参数解析为候选文件列表。路径不交给 Shell 解释，只保留真实普通文件。
pub fn file_args_from<I, S>(args: I, skip_first: bool) -> Vec<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    args.into_iter()
        .skip(if skip_first { 1 } else { 0 })
        .map(Into::into)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect()
}

#[tauri::command]
pub fn external_docs_take_pending() -> Vec<PendingBatch> {
    let mut st = match state().lock() {
        Ok(st) => st,
        Err(_) => return Vec::new(),
    };
    st.queue.drain(..).collect()
}

#[tauri::command]
pub fn external_docs_register(paths: Vec<String>) -> Vec<ExternalRegistration> {
    let mut out = Vec::with_capacity(paths.len());
    for requested in paths {
        out.push(register_one(&requested));
    }
    out
}

fn register_one(requested: &str) -> ExternalRegistration {
    let fail = |error: String| ExternalRegistration {
        requested: requested.to_string(),
        doc: None,
        error: Some(error),
    };
    let Ok(canon) = canonical_normal(Path::new(requested)) else {
        return fail("文件不存在或不可访问".to_string());
    };
    let Ok(meta) = fs::metadata(&canon) else {
        return fail("无法读取文件信息".to_string());
    };
    if !meta.is_file() {
        return fail("不是普通文件".to_string());
    }
    let mut st = match state().lock() {
        Ok(st) => st,
        Err(_) => return fail("外部文档状态不可用".to_string()),
    };
    let doc_id = if let Some(existing) = st.by_path.get(&canon) {
        existing.clone()
    } else {
        st.next_doc += 1;
        let id = format!("ext-{}", st.next_doc);
        st.docs.insert(id.clone(), ExternalDocEntry { path: canon.clone(), digest: None });
        st.by_path.insert(canon.clone(), id.clone());
        id
    };
    let info = doc_info(&doc_id, &canon, &meta);
    ExternalRegistration { requested: requested.to_string(), doc: Some(info), error: None }
}

fn doc_info(doc_id: &str, path: &Path, meta: &fs::Metadata) -> ExternalDocInfo {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let modified_ms = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
    ExternalDocInfo {
        doc_id: doc_id.to_string(),
        path: path.to_string_lossy().to_string(),
        name,
        extension,
        size: meta.len(),
        modified_ms,
        read_only: meta.permissions().readonly(),
    }
}

fn doc_entry(doc_id: &str) -> Result<(PathBuf, Option<String>), String> {
    let st = state().lock().map_err(|_| "外部文档状态不可用".to_string())?;
    let entry = st.docs.get(doc_id).ok_or_else(|| "外部文档未登记或已失效".to_string())?;
    Ok((entry.path.clone(), entry.digest.clone()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

#[tauri::command]
pub fn external_docs_begin_edit(doc_id: String) -> Result<EditStart, String> {
    let (path, _) = doc_entry(&doc_id)?;
    let canon = canonical_normal(&path).map_err(|_| "原文件已不存在".to_string())?;
    if canon != path {
        return Err("原文件路径身份已改变，请重新打开".to_string());
    }
    let meta = fs::metadata(&canon).map_err(|e| format!("无法读取原文件信息: {}", e))?;
    if meta.permissions().readonly() {
        return Err("原文件为只读，不能保存".to_string());
    }
    let bytes = fs::read(&canon).map_err(|e| format!("读取原文件失败: {}", e))?;
    let digest = sha256_hex(&bytes);
    if let Ok(mut st) = state().lock() {
        if let Some(entry) = st.docs.get_mut(&doc_id) {
            entry.digest = Some(digest.clone());
        }
    }
    let modified_ms = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
    Ok(EditStart { digest, size: meta.len(), modified_ms, read_only: false })
}

#[tauri::command]
pub fn external_docs_write(
    doc_id: String,
    content: String,
    expected_digest: String,
    overwrite: bool,
) -> ExternalWriteOutcome {
    let mut out = ExternalWriteOutcome::default();
    let (path, _) = match doc_entry(&doc_id) {
        Ok(v) => v,
        Err(e) => { out.error = Some(e); return out; }
    };
    let canon = match canonical_normal(&path) {
        Ok(c) => c,
        Err(_) => { out.error = Some("原文件已不存在或不可访问，未自动重建".to_string()); return out; }
    };
    if canon != path {
        out.error = Some("原文件路径身份已改变，请重新打开".to_string());
        return out;
    }
    let bytes = content.into_bytes();
    let current_digest = match fs::read(&canon) {
        Ok(old) => sha256_hex(&old),
        Err(e) => { out.error = Some(format!("读取原文件失败: {}", e)); return out; }
    };
    if !overwrite && current_digest != expected_digest {
        out.conflict = true;
        out.error = Some("原文件已被其他程序修改".to_string());
        return out;
    }
    match write_atomic_external(&canon, &bytes) {
        Ok(()) => {
            let new_digest = sha256_hex(&bytes);
            if let Ok(mut st) = state().lock() {
                if let Some(entry) = st.docs.get_mut(&doc_id) {
                    entry.digest = Some(new_digest.clone());
                }
            }
            let meta = fs::metadata(&canon).ok();
            out.written = true;
            out.digest = Some(new_digest);
            out.size = Some(bytes.len() as u64);
            out.modified_ms = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
        }
        Err(e) => out.error = Some(e),
    }
    out
}

fn write_atomic_external(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "原文件没有父目录".to_string())?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| "原文件名无效".to_string())?;
    let tmp = parent.join(format!(".{}.{}.mdgo-save.tmp", name, std::process::id()));
    let meta = fs::metadata(path).map_err(|e| format!("原文件不可访问: {}", e))?;
    if meta.permissions().readonly() {
        return Err("原文件为只读，无法保存".to_string());
    }
    let result = (|| -> Result<(), String> {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("创建同目录临时文件失败: {}", e))?;
        f.write_all(bytes).map_err(|e| format!("写入临时文件失败: {}", e))?;
        f.sync_all().map_err(|e| format!("刷盘失败: {}", e))?;
        drop(f);
        let _ = fs::set_permissions(&tmp, meta.permissions());
        fs::rename(&tmp, path).map_err(|e| format!("原子替换原文件失败: {}", e))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[tauri::command]
pub fn external_docs_import_to_library(
    doc_id: String,
    library_root: String,
    target_dir: String,
    file_name: String,
    content: Option<String>,
    overwrite: bool,
) -> Result<ImportReport, String> {
    let (path, _) = doc_entry(&doc_id)?;
    if file_name.is_empty() || file_name.contains('/') || file_name.contains('\\') || file_name == "." || file_name == ".." {
        return Err("目标文件名无效".to_string());
    }
    let dir = target_dir.trim_matches('/').replace('\\', "/");
    let rel = if dir.is_empty() { file_name } else { format!("{}/{}", dir, file_name) };
    import_into_library(&path, Path::new(&library_root), &rel, content.as_deref(), overwrite)
}

#[tauri::command]
pub fn external_docs_release(doc_id: String) {
    if let Ok(mut st) = state().lock() {
        if let Some(entry) = st.docs.remove(&doc_id) {
            st.by_path.remove(&entry.path);
        }
    }
}

/// Windows 的 canonicalize 会加 `\\?\` 前缀；统一去掉，保证与前端/对话框路径同形，
/// 同时仍可在每次写回前做规范化身份核对。
fn canonical_normal(path: &Path) -> std::io::Result<PathBuf> {
    let c = fs::canonicalize(path)?;
    #[cfg(target_os = "windows")]
    {
        let s = c.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{}", rest)));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mdgo-ext-doc-{}-{}-{}", name, std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn file_args_ignore_flags_and_non_files() {
        let d = tmp("args");
        let f = d.join("note.md");
        fs::write(&f, "x").unwrap();
        let got = file_args_from(vec!["mdgo.exe".to_string(), "--autostart".to_string(), f.to_string_lossy().to_string(), d.to_string_lossy().to_string()], true);
        assert_eq!(got, vec![f]);
    }

    #[test]
    fn write_conflict_does_not_overwrite() {
        let d = tmp("conflict");
        let f = d.join("a.md");
        fs::write(&f, "one").unwrap();
        let reg = register_one(&f.to_string_lossy());
        let id = reg.doc.unwrap().doc_id;
        let start = external_docs_begin_edit(id.clone()).unwrap();
        fs::write(&f, "external").unwrap();
        let r = external_docs_write(id.clone(), "mine".into(), start.digest.clone(), false);
        assert!(r.conflict);
        assert_eq!(fs::read_to_string(&f).unwrap(), "external");
        let r = external_docs_write(id, "mine".into(), start.digest, true);
        assert!(r.written);
        assert_eq!(fs::read_to_string(&f).unwrap(), "mine");
    }
}
