//! PDF/文档知识基础设施。
//!
//! 本模块只负责 PDF 文档身份、轻量版本和变更检测，
//! 不负责 PDF 渲染，也不执行 Markdown 源文件编辑。
//! PDF 查看由项目内的官方 PDF.js viewer 直接提供。
//!
//! 设计约束：
//! - 不保存历史版本文件快照；只保存版本元数据（file_hash / content_fingerprint）。
//! - `file_hash` 是文件是否变化的唯一可靠依据；`content_fingerprint` 只辅助判断文本变化。

pub mod assistant_tools;
pub mod protocol;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::core::db::global::kb_db_path;
use crate::core::db::utils::hash_file_sha256;
use crate::core::document::loader::load_document;

// ─────────────────────────── 对外数据类型 ───────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct DocumentRecord {
    pub doc_id: String,
    pub kind: String,
    pub rel_path: String,
    pub title: String,
    pub current_version_id: String,
    pub current_file_hash: String,
    pub current_content_fingerprint: Option<String>,
    pub page_count: Option<u32>,
    pub file_size: Option<u64>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingChange {
    pub file_hash_changed: bool,
    pub old_file_hash: String,
    pub new_file_hash: String,
    pub old_version_id: String,
    pub page_count: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenDocumentResult {
    pub document: DocumentRecord,
    pub pending_change: Option<PendingChange>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceCheckStatus {
    Unchanged,
    Changed,
    Missing,
    Unverified,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceCheckResult {
    pub status: SourceCheckStatus,
    pub rel_path: Option<String>,
}

// ─────────────────────────── 连接与 Schema ───────────────────────────

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn open_db(dir_path: &str) -> Result<Connection, String> {
    let db_path = kb_db_path(dir_path)?;
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建数据目录失败: {e}"))?;
    }
    let conn = Connection::open(&db_path).map_err(|e| format!("打开知识库数据库失败: {e}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| format!("设置数据库超时失败: {e}"))?;
    let _ = conn.execute_batch("PRAGMA journal_mode=WAL;");
    conn.execute_batch(SCHEMA).map_err(|e| format!("初始化 PDF 知识表失败: {e}"))?;
    Ok(conn)
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS documents (
  doc_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  title TEXT,
  current_version_id TEXT,
  current_file_hash TEXT,
  current_content_fingerprint TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  deleted_at INTEGER
);

CREATE TABLE IF NOT EXISTS document_paths (
  doc_id TEXT NOT NULL,
  rel_path TEXT NOT NULL,
  is_current INTEGER NOT NULL DEFAULT 1,
  first_seen_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  PRIMARY KEY (doc_id, rel_path)
);

CREATE UNIQUE INDEX IF NOT EXISTS document_current_path
  ON document_paths(rel_path) WHERE is_current = 1;

CREATE TABLE IF NOT EXISTS document_versions (
  version_id TEXT PRIMARY KEY,
  doc_id TEXT NOT NULL,
  file_hash TEXT NOT NULL,
  content_fingerprint TEXT,
  page_count INTEGER,
  file_size INTEGER,
  created_at INTEGER NOT NULL,
  UNIQUE(doc_id, file_hash)
);

"#;

// ─────────────────────────── 路径与内容辅助 ───────────────────────────

fn normalize_rel_path(rel: &str) -> Result<String, String> {
    let replaced = rel.trim().replace('\\', "/");
    let trimmed = replaced.trim_start_matches("./").trim_start_matches('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("相对路径不允许包含 ..".to_string());
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("文件路径不能为空".to_string());
    }
    Ok(parts.join("/"))
}

fn resolve_file(dir_path: &str, rel_path: &str) -> Result<(PathBuf, String, PathBuf), String> {
    let root = crate::core::db::global::sanitize_kb_dir(dir_path)?;
    let rel = normalize_rel_path(rel_path)?;
    let abs = root.join(&rel);
    let canon = abs
        .canonicalize()
        .map_err(|e| format!("文件不存在或无法访问: {e}"))?;
    if !canon.starts_with(&root) {
        return Err("文件路径越出知识库目录".to_string());
    }
    if !canon.is_file() {
        return Err("目标不是文件".to_string());
    }
    Ok((root, rel, canon))
}

pub fn kind_of(rel_path: &str) -> &'static str {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "pdf",
        "md" | "markdown" | "mdown" | "mdx" => "markdown",
        _ => "file",
    }
}

fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Default)]
struct ExtractedInfo {
    content_fingerprint: Option<String>,
    page_count: Option<u32>,
}

fn extracted_info(abs: &Path, rel: &str, kind: &str) -> ExtractedInfo {
    // Markdown 的内容指纹直接基于源文本；不依赖索引器的最低字符阈值。
    // 很短的笔记也应能区分“仅文件字节变了”与“规范化内容变了”。
    if kind == "markdown" {
        if let Ok(text) = std::fs::read_to_string(abs) {
            let fp = sha256_hex(normalize_text(&text).as_bytes());
            return ExtractedInfo {
                content_fingerprint: Some(fp),
                page_count: None,
            };
        }
    }
    match load_document(abs, rel) {
        Ok(src) => {
            let fp = sha256_hex(normalize_text(&src.text).as_bytes());
            let page_count = if kind == "pdf" {
                let extracted = src.page_spans.iter().map(|s| s.page).max().unwrap_or(0);
                let detected = std::fs::read(abs)
                    .ok()
                    .and_then(|bytes| pdf_inspector::detect_pdf_mem(&bytes).ok())
                    .map(|r| r.page_count)
                    .filter(|n| *n > 0);
                detected.or(if extracted > 0 { Some(extracted) } else { None })
            } else {
                None
            };
            ExtractedInfo {
                content_fingerprint: Some(fp),
                page_count,
            }
        }
        Err(_) => {
            // 转换失败（如扫描件/加密件）仍可尝试只检测页数，供查看器侧信息展示；
            // 内容指纹保持 None，后续文件变化按“内容可能已变化”处理（保守策略）。
            let page_count = if kind == "pdf" {
                std::fs::read(abs)
                    .ok()
                    .and_then(|bytes| pdf_inspector::detect_pdf_mem(&bytes).ok())
                    .map(|r| r.page_count)
            } else {
                None
            };
            ExtractedInfo {
                content_fingerprint: None,
                page_count,
            }
        }
    }
}

// ─────────────────────────── 文档注册 / 版本 / 变更检测 ───────────────────────────

fn document_by_path(conn: &Connection, rel_path: &str) -> Result<Option<DocumentRecord>, String> {
    let row = conn
        .query_row(
            "SELECT d.doc_id, d.kind, d.title, d.current_version_id, d.current_file_hash,
                    d.current_content_fingerprint, v.page_count, v.file_size, d.updated_at
             FROM documents d
             JOIN document_paths p ON p.doc_id = d.doc_id AND p.is_current = 1
             LEFT JOIN document_versions v ON v.version_id = d.current_version_id
             WHERE p.rel_path = ?1 AND d.deleted_at IS NULL",
            params![rel_path],
            |row| {
                let current_version_id: Option<String> = row.get(3)?;
                let current_file_hash: Option<String> = row.get(4)?;
                Ok(DocumentRecord {
                    doc_id: row.get(0)?,
                    kind: row.get(1)?,
                    rel_path: rel_path.to_string(),
                    title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    current_version_id: current_version_id.unwrap_or_default(),
                    current_file_hash: current_file_hash.unwrap_or_default(),
                    current_content_fingerprint: row.get(5)?,
                    page_count: row.get::<_, Option<i64>>(6)?.map(|v| v as u32),
                    file_size: row.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                    updated_at: row.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("查询文档注册表失败: {e}"))?;
    Ok(row)
}

fn insert_new_document(
    conn: &mut Connection,
    rel_path: &str,
    abs: &Path,
    file_hash: &str,
    file_size: u64,
) -> Result<DocumentRecord, String> {
    let kind = kind_of(rel_path);
    let info = extracted_info(abs, rel_path, kind);
    insert_new_document_with_info(
        conn,
        rel_path,
        kind,
        file_hash,
        file_size,
        info.content_fingerprint,
        info.page_count,
    )
}

fn insert_new_document_with_info(
    conn: &mut Connection,
    rel_path: &str,
    kind: &str,
    file_hash: &str,
    file_size: u64,
    content_fp: Option<String>,
    page_count: Option<u32>,
) -> Result<DocumentRecord, String> {
    let now = now_ms();
    let doc_id = format!("doc_{}", Uuid::new_v4());
    let version_id = format!("ver_{}", Uuid::new_v4());
    let title = Path::new(rel_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "INSERT INTO documents (doc_id, kind, title, current_version_id, current_file_hash,
                                current_content_fingerprint, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            doc_id,
            kind,
            title,
            version_id,
            file_hash,
            content_fp.as_deref(),
            now
        ],
    )
    .map_err(|e| format!("创建文档记录失败: {e}"))?;
    tx.execute(
        "INSERT INTO document_versions (version_id, doc_id, file_hash, content_fingerprint,
                                        page_count, file_size, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            version_id,
            doc_id,
            file_hash,
            content_fp.as_deref(),
            page_count.map(|v| v as i64),
            file_size as i64,
            now
        ],
    )
    .map_err(|e| format!("创建文档版本失败: {e}"))?;
    tx.execute(
        "INSERT INTO document_paths (doc_id, rel_path, is_current, first_seen_at, last_seen_at)
         VALUES (?1, ?2, 1, ?3, ?3)",
        params![doc_id, rel_path, now],
    )
    .map_err(|e| format!("登记文档路径失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档登记失败: {e}"))?;
    Ok(DocumentRecord {
        doc_id,
        kind: kind.to_string(),
        rel_path: rel_path.to_string(),
        title,
        current_version_id: version_id,
        current_file_hash: file_hash.to_string(),
        current_content_fingerprint: content_fp,
        page_count,
        file_size: Some(file_size),
        updated_at: now,
    })
}

/// 索引路径登记源文件：一次解析的结果已经拿到，不再为了写元数据重复抽取。
/// 文件内容未变时复用原 `doc_id/version_id`；内容变化时生成/复用新版本。
pub fn ensure_document_for_index(
    dir_path: &str,
    rel_path: &str,
    file_hash: &str,
    file_size: u64,
    text: &str,
    page_count: Option<u32>,
) -> Result<DocumentRecord, String> {
    let (_root, rel, _abs) = resolve_file(dir_path, rel_path)?;
    let content_fp = Some(sha256_hex(normalize_text(text).as_bytes()));
    let mut conn = open_db(dir_path)?;

    let Some(existing) = document_by_path(&conn, &rel)? else {
        let kind = kind_of(&rel);
        return insert_new_document_with_info(
            &mut conn,
            &rel,
            kind,
            file_hash,
            file_size,
            content_fp,
            page_count,
        );
    };
    if existing.current_file_hash == file_hash {
        return Ok(existing);
    }

    let now = now_ms();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let existing_version_id: Option<String> = tx
        .query_row(
            "SELECT version_id FROM document_versions WHERE doc_id = ?1 AND file_hash = ?2",
            params![existing.doc_id, file_hash],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("查询历史版本失败: {e}"))?;
    let new_version_id = if let Some(version_id) = existing_version_id {
        version_id
    } else {
        let version_id = format!("ver_{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO document_versions (version_id, doc_id, file_hash, content_fingerprint,
                                            page_count, file_size, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                version_id,
                existing.doc_id,
                file_hash,
                content_fp.as_deref(),
                page_count.map(|v| v as i64),
                file_size as i64,
                now
            ],
        )
        .map_err(|e| format!("写入文档版本失败: {e}"))?;
        version_id
    };
    tx.execute(
        "UPDATE documents SET current_version_id = ?1, current_file_hash = ?2,
                              current_content_fingerprint = ?3, updated_at = ?4
         WHERE doc_id = ?5",
        params![
            new_version_id,
            file_hash,
            content_fp.as_deref(),
            now,
            existing.doc_id
        ],
    )
    .map_err(|e| format!("更新文档当前版本失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档登记失败: {e}"))?;
    document_by_path(&conn, &rel)?
        .ok_or_else(|| "登记索引文档后记录丢失".to_string())
}

/// 打开/登记文档并检测变化；检测到变化时只返回 pending_change，不改变当前版本。
pub fn open_document(dir_path: &str, rel_path: &str) -> Result<OpenDocumentResult, String> {
    let (_root, rel, abs) = resolve_file(dir_path, rel_path)?;
    let mut conn = open_db(dir_path)?;
    let (file_hash, file_size) = hash_file_sha256(&abs)?;
    let Some(existing) = document_by_path(&conn, &rel)? else {
        let doc = insert_new_document(&mut conn, &rel, &abs, &file_hash, file_size)?;
        return Ok(OpenDocumentResult {
            document: doc,
            pending_change: None,
        });
    };
    if existing.current_file_hash == file_hash {
        return Ok(OpenDocumentResult {
            document: existing,
            pending_change: None,
        });
    }
    let pending = PendingChange {
        file_hash_changed: true,
        old_file_hash: existing.current_file_hash.clone(),
        new_file_hash: file_hash,
        old_version_id: existing.current_version_id.clone(),
        page_count: existing.page_count,
    };
    Ok(OpenDocumentResult {
        document: existing,
        pending_change: Some(pending),
    })
}

fn document_by_any_path(conn: &Connection, rel_path: &str) -> Result<Option<DocumentRecord>, String> {
    // 不能复用 document_by_id：它要求存在 is_current=1 的当前路径，而上一个平台事件
    // 可能已把旧路径置为 unavailable。rename 恢复必须能从 inactive 的历史路径找到文档。
    let row = conn
        .query_row(
            "SELECT d.doc_id, d.kind, d.title, d.current_version_id, d.current_file_hash,
                    d.current_content_fingerprint, v.page_count, v.file_size, d.updated_at, p.rel_path
             FROM documents d
             JOIN document_paths p ON p.doc_id = d.doc_id
             LEFT JOIN document_versions v ON v.version_id = d.current_version_id
             WHERE p.rel_path = ?1 AND d.deleted_at IS NULL
             ORDER BY p.is_current DESC, p.last_seen_at DESC LIMIT 1",
            params![rel_path],
            |row| {
                Ok(DocumentRecord {
                    doc_id: row.get(0)?,
                    kind: row.get(1)?,
                    rel_path: row.get(9)?,
                    title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    current_version_id: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    current_file_hash: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    current_content_fingerprint: row.get(5)?,
                    page_count: row.get::<_, Option<i64>>(6)?.map(|v| v as u32),
                    file_size: row.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                    updated_at: row.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("按路径查询文档失败: {e}"))?;
    Ok(row)
}

/// 重命名/移动后把原 doc_id 的当前路径改到新路径，保留文档身份。
/// 仅由 watcher 的同事件 rename 配对调用；普通复制/新增文件不会调用本函数。
pub fn rename_document_path(
    dir_path: &str,
    old_rel: &str,
    new_rel: &str,
) -> Result<Option<String>, String> {
    let old_rel = normalize_rel_path(old_rel)?;
    let new_rel = normalize_rel_path(new_rel)?;
    if old_rel == new_rel {
        return Ok(None);
    }
    let (_root, _norm_new, _new_abs) = resolve_file(dir_path, &new_rel)?;
    let mut conn = open_db(dir_path)?;
    let Some(doc) = document_by_any_path(&conn, &old_rel)? else {
        return Ok(None);
    };
    if let Some(other) = document_by_path(&conn, &new_rel)? {
        if other.doc_id != doc.doc_id {
            return Err(format!("目标路径已属于另一个文档: {new_rel}"));
        }
        return Ok(Some(doc.doc_id));
    }
    let now = now_ms();
    let title = Path::new(&new_rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&new_rel)
        .to_string();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "INSERT INTO document_paths (doc_id, rel_path, is_current, first_seen_at, last_seen_at)
         VALUES (?1, ?2, 1, ?3, ?3)
         ON CONFLICT(doc_id, rel_path) DO UPDATE SET
             is_current = 1, last_seen_at = excluded.last_seen_at",
        params![doc.doc_id, new_rel, now],
    )
    .map_err(|e| format!("更新文档路径失败: {e}"))?;
    tx.execute(
        "UPDATE document_paths SET is_current = 0
         WHERE doc_id = ?1 AND rel_path = ?2 AND rel_path <> ?3",
        params![doc.doc_id, old_rel, new_rel],
    )
    .map_err(|e| format!("停用旧文档路径失败: {e}"))?;
    tx.execute(
        "UPDATE documents SET title = ?1, updated_at = ?2 WHERE doc_id = ?3",
        params![title, now, doc.doc_id],
    )
    .map_err(|e| format!("更新文档标题失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档重命名失败: {e}"))?;
    Ok(Some(doc.doc_id))
}

/// 文档被删除/移走后保留 doc_id 以便协议解析知道该文档当前不可用。
fn mark_doc_unavailable(conn: &mut Connection, doc_id: &str) -> Result<(), String> {
    let now = now_ms();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "UPDATE document_paths SET is_current = 0 WHERE doc_id = ?1",
        params![doc_id],
    )
    .map_err(|e| format!("停用缺失路径失败: {e}"))?;
    tx.execute(
        "UPDATE documents SET updated_at = ?1 WHERE doc_id = ?2",
        params![now, doc_id],
    )
    .map_err(|e| format!("更新缺失文档失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档不可用状态失败: {e}"))?;
    Ok(())
}

pub fn mark_path_unavailable(dir_path: &str, rel_path: &str) -> Result<(), String> {
    let rel = normalize_rel_path(rel_path)?;
    let mut conn = open_db(dir_path)?;
    let Some(doc) = document_by_path(&conn, &rel)? else {
        return Ok(());
    };
    mark_doc_unavailable(&mut conn, &doc.doc_id)
}

/// 删除文件/目录后，按相对路径前缀把所有当前登记文档置为 unavailable。
/// 不依赖索引表（未索引但在查看器/工具里登记过的 PDF 也必须闭环）。
pub fn mark_paths_unavailable_under(dir_path: &str, rel_prefix: &str) -> Result<usize, String> {
    let prefix = normalize_rel_path(rel_prefix)?;
    let mut conn = open_db(dir_path)?;
    let mut rows = conn
        .prepare(
            "SELECT DISTINCT d.doc_id, p.rel_path
             FROM document_paths p JOIN documents d ON d.doc_id = p.doc_id AND d.deleted_at IS NULL
             WHERE p.is_current = 1",
        )
        .map_err(|e| format!("查询待停用文档失败: {e}"))?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| format!("查询待停用文档失败: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("读取待停用文档失败: {e}"))?;
    let slash_prefix = format!("{prefix}/");
    let doc_ids: Vec<String> = rows
        .drain(..)
        .filter(|(_, path)| path == &prefix || path.starts_with(&slash_prefix))
        .map(|(doc_id, _)| doc_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    for doc_id in &doc_ids {
        mark_doc_unavailable(&mut conn, doc_id)?;
    }
    Ok(doc_ids.len())
}

/// 供 watcher 判断 rename 是否仍指向同一内容（同哈希）。
pub fn current_file_hash_for_path(dir_path: &str, rel_path: &str) -> Option<String> {
    let rel = normalize_rel_path(rel_path).ok()?;
    let conn = open_db(dir_path).ok()?;
    document_by_path(&conn, &rel).ok().flatten().map(|d| d.current_file_hash)
}

/// 应用内容变化：创建新版本元数据并更新当前版本。
/// 不保存历史文件，只保留版本元信息。
pub fn apply_document_change(dir_path: &str, rel_path: &str) -> Result<OpenDocumentResult, String> {
    let (_root, rel, abs) = resolve_file(dir_path, rel_path)?;
    let mut conn = open_db(dir_path)?;
    let (file_hash, file_size) = hash_file_sha256(&abs)?;
    let Some(existing) = document_by_path(&conn, &rel)? else {
        return Err("文档尚未登记".to_string());
    };
    if existing.current_file_hash == file_hash {
        return Ok(OpenDocumentResult {
            document: existing,
            pending_change: None,
        });
    }
    let kind = existing.kind.clone();
    let info = extracted_info(&abs, &rel, &kind);
    let new_fp = info.content_fingerprint.clone();
    let page_count = info.page_count;
    let now = now_ms();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    // 文件可能被改回历史内容：同一 doc 的 file_hash 已有版本时复用该版本元数据，
    // 不重复插入（document_versions 有 UNIQUE(doc_id, file_hash)）。
    let existing_version_id: Option<String> = tx
        .query_row(
            "SELECT version_id FROM document_versions WHERE doc_id = ?1 AND file_hash = ?2",
            params![existing.doc_id, file_hash],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("查询历史版本失败: {e}"))?;
    let new_version_id = if let Some(v) = existing_version_id {
        v
    } else {
        let vid = format!("ver_{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO document_versions (version_id, doc_id, file_hash, content_fingerprint,
                                            page_count, file_size, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                vid,
                existing.doc_id,
                file_hash,
                new_fp.as_deref(),
                page_count.map(|v| v as i64),
                file_size as i64,
                now
            ],
        )
        .map_err(|e| format!("写入文档版本失败: {e}"))?;
        vid
    };
    tx.execute(
        "UPDATE documents SET current_version_id = ?1, current_file_hash = ?2,
                              current_content_fingerprint = ?3, updated_at = ?4
         WHERE doc_id = ?5",
        params![
            new_version_id,
            file_hash,
            new_fp.as_deref(),
            now,
            existing.doc_id
        ],
    )
    .map_err(|e| format!("更新文档当前版本失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档变更失败: {e}"))?;

    let Some(doc) = document_by_path(&conn, &rel)? else {
        return Err("应用变更后文档记录丢失".to_string());
    };
    Ok(OpenDocumentResult {
        document: doc,
        pending_change: None,
    })
}

/// 自定义协议解析入口：只允许当前知识库内已登记、当前路径有效的 PDF。
/// 不接收前端文件路径，只接收 doc_id；删改/穿越路径由数据库路径与 canonicalize 双重校验。
pub fn resolve_doc_for_protocol(dir_path: &str, doc_id: &str) -> Result<PathBuf, String> {
    if doc_id.trim().is_empty() || doc_id.len() > 128 {
        return Err("无效的 doc_id".to_string());
    }
    let conn = open_db(dir_path)?;
    let rel: Option<String> = conn
        .query_row(
            "SELECT p.rel_path FROM documents d
             JOIN document_paths p ON p.doc_id = d.doc_id AND p.is_current = 1
             WHERE d.doc_id = ?1 AND d.kind = 'pdf' AND d.deleted_at IS NULL
             LIMIT 1",
            params![doc_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("查询 PDF 文档失败: {e}"))?;
    let Some(rel) = rel else {
        return Err("未登记的 PDF 文档".to_string());
    };
    let (_root, _rel, abs) = resolve_file(dir_path, &rel)?;
    Ok(abs)
}

/// 按稳定 doc_id 找当前路径；找不到或其已删除时返回 `Ok(None)`。
pub fn current_rel_path_by_doc_id(dir_path: &str, doc_id: &str) -> Result<Option<String>, String> {
    if doc_id.trim().is_empty() || doc_id.len() > 128 {
        return Ok(None);
    }
    let conn = open_db(dir_path)?;
    conn.query_row(
        "SELECT p.rel_path FROM documents d
         JOIN document_paths p ON p.doc_id = d.doc_id AND p.is_current = 1
         WHERE d.doc_id = ?1 AND d.deleted_at IS NULL
         LIMIT 1",
        params![doc_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| format!("查询文档路径失败: {e}"))
}

/// 点击引用时的轻量校验：只比较索引时保存的源文件哈希与当前真实文件哈希。
/// 不读取历史版本，不做改文后重定位。
pub fn check_source_snapshot(
    dir_path: &str,
    doc_id: Option<&str>,
    fallback_rel_path: Option<&str>,
    expected_hash: Option<&str>,
) -> Result<SourceCheckResult, String> {
    let Some(expected_hash) = expected_hash.filter(|value| !value.is_empty()) else {
        return Ok(SourceCheckResult {
            status: SourceCheckStatus::Unverified,
            rel_path: None,
        });
    };

    let resolved = if let Some(doc_id) = doc_id.filter(|value| !value.is_empty()) {
        match current_rel_path_by_doc_id(dir_path, doc_id)? {
            Some(rel) => resolve_file(dir_path, &rel).ok().map(|(_, rel, abs)| (rel, abs)),
            None => None,
        }
    } else {
        None
    }
    .or_else(|| {
        let rel = fallback_rel_path?;
        resolve_file(dir_path, rel).ok().map(|(_, rel, abs)| (rel, abs))
    });

    let Some((rel, abs)) = resolved else {
        return Ok(SourceCheckResult {
            status: SourceCheckStatus::Missing,
            rel_path: None,
        });
    };
    let (current_hash, _) = hash_file_sha256(&abs)?;
    Ok(SourceCheckResult {
        status: if current_hash == expected_hash {
            SourceCheckStatus::Unchanged
        } else {
            SourceCheckStatus::Changed
        },
        rel_path: Some(rel),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kb_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn root(d: &tempfile::TempDir) -> String {
        d.path().to_string_lossy().to_string()
    }

    #[test]
    fn rel_path_rejects_traversal() {
        assert!(normalize_rel_path("../a.pdf").is_err());
        assert_eq!(normalize_rel_path("./docs\\a.pdf").unwrap(), "docs/a.pdf");
    }

    #[test]
    fn file_hash_and_content_fingerprint_are_distinct() {
        let d = kb_dir();
        let abs = d.path().join("a.md");
        std::fs::write(&abs, "# A\nhello").unwrap();
        let (h1, _) = hash_file_sha256(&abs).unwrap();
        let fp1 = extracted_info(&abs, "a.md", "markdown").content_fingerprint.unwrap();
        std::fs::write(&abs, "# A\nhello\n").unwrap();
        let (h2, _) = hash_file_sha256(&abs).unwrap();
        assert_ne!(h1, h2);
        let fp2 = extracted_info(&abs, "a.md", "markdown").content_fingerprint.unwrap();
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn real_pdf_fixture_registers_metadata_and_detects_byte_change() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let d = kb_dir();
        let r = root(&d);
        let dest = d.path().join("sample.pdf");
        std::fs::copy(&fixture, &dest).unwrap();
        let opened = open_document(&r, "sample.pdf").unwrap();
        assert!(opened.pending_change.is_none());
        assert_eq!(opened.document.kind, "pdf");
        assert_eq!(opened.document.current_file_hash.len(), 64);
        assert!(opened.document.page_count.unwrap_or(0) >= 1);
        let resolved = resolve_doc_for_protocol(&r, &opened.document.doc_id).unwrap();
        assert_eq!(resolved, dest.canonicalize().unwrap());
        assert!(resolve_doc_for_protocol(&r, "doc_missing").is_err());
        let mut bytes = std::fs::read(&dest).unwrap();
        bytes.extend_from_slice(b"\n% mdgo-change-test\n");
        std::fs::write(&dest, bytes).unwrap();
        let pending = open_document(&r, "sample.pdf").unwrap().pending_change.unwrap();
        assert!(pending.file_hash_changed);
        let applied = apply_document_change(&r, "sample.pdf").unwrap().document;
        assert!(applied.current_version_id != opened.document.current_version_id);
        assert!(open_document(&r, "sample.pdf").unwrap().pending_change.is_none());
    }

    #[test]
    fn rename_preserves_doc_id_and_missing_path_is_unavailable() {
        let d = kb_dir();
        let r = root(&d);
        std::fs::write(d.path().join("note.md"), "# Note\nhello world").unwrap();
        let doc = open_document(&r, "note.md").unwrap().document;
        std::fs::rename(d.path().join("note.md"), d.path().join("renamed.md")).unwrap();
        let moved = rename_document_path(&r, "note.md", "renamed.md").unwrap();
        assert_eq!(moved.as_deref(), Some(doc.doc_id.as_str()));
        {
            let conn = open_db(&r).unwrap();
            let current = document_by_path(&conn, "renamed.md").unwrap().unwrap();
            assert_eq!(current.doc_id, doc.doc_id);
        }
        mark_path_unavailable(&r, "renamed.md").unwrap();
        let conn = open_db(&r).unwrap();
        assert!(document_by_path(&conn, "renamed.md").unwrap().is_none());
    }

    #[test]
    fn index_snapshot_check_uses_bytes_and_survives_rename() {
        let d = kb_dir();
        let r = root(&d);
        let path = d.path().join("note.md");
        std::fs::write(&path, "# Note\nhello world").unwrap();
        let (hash, size) = hash_file_sha256(&path).unwrap();
        let doc = ensure_document_for_index(&r, "note.md", &hash, size, "# Note\nhello world", None)
            .unwrap();
        assert_eq!(doc.current_file_hash, hash);

        let unchanged = check_source_snapshot(&r, Some(&doc.doc_id), Some("note.md"), Some(&hash))
            .unwrap();
        assert_eq!(unchanged.status, SourceCheckStatus::Unchanged);

        std::fs::rename(&path, d.path().join("renamed.md")).unwrap();
        rename_document_path(&r, "note.md", "renamed.md").unwrap();
        let renamed = check_source_snapshot(&r, Some(&doc.doc_id), Some("note.md"), Some(&hash))
            .unwrap();
        assert_eq!(renamed.status, SourceCheckStatus::Unchanged);
        assert_eq!(renamed.rel_path.as_deref(), Some("renamed.md"));

        std::fs::write(d.path().join("renamed.md"), "# Note\nchanged").unwrap();
        let changed = check_source_snapshot(&r, Some(&doc.doc_id), Some("renamed.md"), Some(&hash))
            .unwrap();
        assert_eq!(changed.status, SourceCheckStatus::Changed);

        std::fs::remove_file(d.path().join("renamed.md")).unwrap();
        mark_path_unavailable(&r, "renamed.md").unwrap();
        let missing = check_source_snapshot(&r, Some(&doc.doc_id), Some("renamed.md"), Some(&hash))
            .unwrap();
        assert_eq!(missing.status, SourceCheckStatus::Missing);

        let unverified = check_source_snapshot(&r, Some(&doc.doc_id), Some("renamed.md"), None)
            .unwrap();
        assert_eq!(unverified.status, SourceCheckStatus::Unverified);
    }
}
