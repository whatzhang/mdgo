//! PDF/文档知识基础设施。
//!
//! 本模块只负责“文档身份、轻量版本、Citation”的数据与状态，
//! 不负责 PDF 渲染，也不执行 Markdown 源文件编辑。
//! PDF 查看由项目内的官方 PDF.js viewer 直接提供。
//!
//! 设计约束：
//! - 不保存历史版本文件快照；只保存版本元数据（file_hash / content_fingerprint）。
//! - `file_hash` 是文件是否变化的唯一可靠依据；`content_fingerprint` 只辅助判断文本变化。
//! - 原始版本、文件哈希、内容指纹、锚点和摘录不改写；重定位结果单存 `relocation_json`。

pub mod assistant_tools;
pub mod protocol;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::core::db::global::kb_db_path;
use crate::core::db::utils::hash_file_sha256;
use crate::core::document::loader::load_document;

// ─────────────────────────── 状态枚举（与 v0.4 方案一致） ───────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Current,
    Changed,
    Relocated,
    Orphaned,
    Unavailable,
}

impl SourceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Changed => "changed",
            Self::Relocated => "relocated",
            Self::Orphaned => "orphaned",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "current" => Self::Current,
            "changed" => Self::Changed,
            "relocated" => Self::Relocated,
            "orphaned" => Self::Orphaned,
            "unavailable" => Self::Unavailable,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationStatus {
    Active,
    SourceChanged,
    Unavailable,
}

impl CitationStatus {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "active" => Self::Active,
            "source_changed" => Self::SourceChanged,
            "unavailable" => Self::Unavailable,
            _ => return None,
        })
    }
}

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

#[derive(Debug, Clone, Serialize, Default)]
pub struct AffectedCounts {
    pub citations: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingChange {
    pub file_hash_changed: bool,
    pub content_fingerprint_changed: bool,
    pub old_file_hash: String,
    pub new_file_hash: String,
    pub old_content_fingerprint: Option<String>,
    pub new_content_fingerprint: Option<String>,
    pub old_version_id: String,
    pub page_count: Option<u32>,
    pub affected: AffectedCounts,
    /// 页面级文本指纹发生变化的页码（1-based）；空表示所有可比较页面文本均未变化。
    pub changed_pages: Vec<u32>,
    /// 是否按页面指纹粒度完成比较（旧数据无页面指纹时为 false，退回整档失效）。
    pub page_level: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenDocumentResult {
    pub document: DocumentRecord,
    pub pending_change: Option<PendingChange>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CitationRecord {
    pub citation_id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub doc_id: String,
    pub version_id: String,
    pub file_hash: String,
    pub content_fingerprint: Option<String>,
    pub chunk_id: Option<String>,
    pub kind: String,
    pub anchor: Value,
    pub quote: String,
    pub source_status: SourceStatus,
    pub status: CitationStatus,
    pub relocation: Option<Value>,
    pub verification_status: String,
    pub created_at: i64,
    pub origin: String,
    pub answer_referenced: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateCitationInput {
    pub citation_id: Option<String>,
    pub conversation_id: String,
    pub message_id: String,
    pub quote: String,
    pub anchor: Value,
    pub verification_status: Option<String>,
    pub chunk_id: Option<String>,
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
    // v0.5.2：人工批注、Markdown Annotation Adapter、文档 Link 三个子系统已整体删除。
    // 按用户确认的“直接删除表和数据”，每次打开知识库数据库时清理旧版本遗留表。
    conn.execute_batch(
        "DROP TABLE IF EXISTS pdf_annotations;
         DROP TABLE IF EXISTS kb_links;
         DROP TABLE IF EXISTS markdown_annotation_index;",
    )
    .map_err(|e| format!("清理已废弃批注/关联/批注索引表失败: {e}"))?;
    // 旧版 citations 表可能没有 chunk_id（schema 迭代兼容）。
    let has_chunk_id: bool = conn
        .prepare("SELECT COUNT(*) FROM pragma_table_info('citations') WHERE name='chunk_id'")
        .and_then(|mut stmt| stmt.query_row([], |row| row.get::<_, i32>(0)))
        .map(|count| count > 0)
        .unwrap_or(false);
    if !has_chunk_id {
        let _ = conn.execute_batch("ALTER TABLE citations ADD COLUMN chunk_id TEXT");
    }
    for (col, typ) in [
        ("origin", "TEXT NOT NULL DEFAULT 'rag_source'"),
        ("answer_referenced", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has: bool = conn
            .prepare("SELECT COUNT(*) FROM pragma_table_info('citations') WHERE name=?1")
            .and_then(|mut stmt| stmt.query_row(params![col], |row| row.get::<_, i32>(0)))
            .map(|count| count > 0)
            .unwrap_or(false);
        if !has {
            let _ = conn.execute_batch(&format!("ALTER TABLE citations ADD COLUMN {col} {typ}"));
        }
    }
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

CREATE TABLE IF NOT EXISTS document_page_fingerprints (
  version_id TEXT NOT NULL,
  doc_id TEXT NOT NULL,
  page INTEGER NOT NULL,
  fingerprint TEXT NOT NULL,
  PRIMARY KEY (version_id, page)
);

CREATE INDEX IF NOT EXISTS idx_page_fingerprints_doc ON document_page_fingerprints(doc_id);

CREATE TABLE IF NOT EXISTS citations (
  citation_id TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  doc_id TEXT NOT NULL,
  version_id TEXT NOT NULL,
  file_hash TEXT NOT NULL,
  content_fingerprint TEXT,
  kind TEXT NOT NULL,
  anchor_json TEXT NOT NULL,
  quote TEXT NOT NULL,
  source_status TEXT NOT NULL DEFAULT 'current',
  status TEXT NOT NULL DEFAULT 'active',
  relocation_json TEXT,
  verification_status TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  origin TEXT NOT NULL DEFAULT 'rag_source',
  answer_referenced INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_citations_doc ON citations(doc_id);
CREATE INDEX IF NOT EXISTS idx_citations_message ON citations(message_id);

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
    /// 1-based page -> normalized page text SHA-256. Empty when page-level extraction is unavailable.
    page_fingerprints: Vec<(u32, String)>,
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
                page_fingerprints: Vec::new(),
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
            let mut page_fingerprints = Vec::new();
            if kind == "pdf" {
                if let Some(total) = page_count {
                    for page in 1..=total {
                        let text = src
                            .page_spans
                            .iter()
                            .find(|s| s.page == page)
                            .and_then(|s| src.text.get(s.byte_start..s.byte_end))
                            .map(normalize_text)
                            .unwrap_or_default();
                        page_fingerprints.push((page, sha256_hex(text.as_bytes())));
                    }
                }
            }
            ExtractedInfo {
                content_fingerprint: Some(fp),
                page_count,
                page_fingerprints,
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
                page_fingerprints: Vec::new(),
            }
        }
    }
}

fn read_sql_json(s: Option<String>) -> Option<Value> {
    s.and_then(|v| serde_json::from_str(&v).ok())
}

fn page_fingerprint_map(
    conn: &Connection,
    version_id: &str,
) -> Result<BTreeMap<u32, String>, String> {
    let mut stmt = conn
        .prepare("SELECT page, fingerprint FROM document_page_fingerprints WHERE version_id = ?1")
        .map_err(|e| format!("查询页面指纹失败: {e}"))?;
    let rows = stmt
        .query_map(params![version_id], |row| {
            Ok((row.get::<_, i64>(0)? as u32, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("查询页面指纹失败: {e}"))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (page, fp) = row.map_err(|e| format!("读取页面指纹失败: {e}"))?;
        out.insert(page, fp);
    }
    Ok(out)
}

fn page_map_of(info: &ExtractedInfo) -> BTreeMap<u32, String> {
    info.page_fingerprints.iter().cloned().collect()
}

/// 页面级比较：只把内容或页序确实发生变化的页列为失效；新增/缺失页也视为变化。
fn changed_pages_between(old: &BTreeMap<u32, String>, new: &BTreeMap<u32, String>) -> Vec<u32> {
    let mut pages: Vec<u32> = old.keys().chain(new.keys()).copied().collect();
    pages.sort_unstable();
    pages.dedup();
    pages
        .into_iter()
        .filter(|p| old.get(p) != new.get(p))
        .collect()
}

fn insert_page_fingerprints(
    conn: &Connection,
    doc_id: &str,
    version_id: &str,
    pages: &[(u32, String)],
) -> Result<(), String> {
    let mut stmt = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO document_page_fingerprints
             (version_id, doc_id, page, fingerprint) VALUES (?1, ?2, ?3, ?4)",
        )
        .map_err(|e| format!("写入页面指纹失败: {e}"))?;
    for (page, fp) in pages {
        stmt.execute(params![version_id, doc_id, page, fp])
            .map_err(|e| format!("写入页面指纹失败: {e}"))?;
    }
    Ok(())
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

fn document_by_id(conn: &Connection, doc_id: &str) -> Result<Option<DocumentRecord>, String> {
    let row = conn
        .query_row(
            "SELECT d.doc_id, d.kind, d.title, d.current_version_id, d.current_file_hash,
                    d.current_content_fingerprint, v.page_count, v.file_size, d.updated_at, p.rel_path
             FROM documents d
             JOIN document_paths p ON p.doc_id = d.doc_id AND p.is_current = 1
             LEFT JOIN document_versions v ON v.version_id = d.current_version_id
             WHERE d.doc_id = ?1 AND d.deleted_at IS NULL",
            params![doc_id],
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
        .map_err(|e| format!("按 doc_id 查询文档失败: {e}"))?;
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
    let content_fp = info.content_fingerprint.clone();
    let page_count = info.page_count;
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
    insert_page_fingerprints(&tx, &doc_id, &version_id, &info.page_fingerprints)?;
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

fn affected_counts(conn: &Connection, doc_id: &str) -> Result<AffectedCounts, String> {
    let count = |sql: &str| -> Result<i64, String> {
        conn.query_row(sql, params![doc_id], |row| row.get(0))
            .map_err(|e| format!("统计受影响记录失败: {e}"))
    };
    Ok(AffectedCounts {
        citations: count("SELECT COUNT(*) FROM citations WHERE doc_id = ?1")?,
    })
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
    let kind = existing.kind.clone();
    let info = extracted_info(&abs, &rel, &kind);
    let new_fp = info.content_fingerprint.clone();
    let page_count = info.page_count;
    let old_pages = page_fingerprint_map(&conn, &existing.current_version_id)?;
    let new_pages = page_map_of(&info);
    let page_level = kind == "pdf" && !old_pages.is_empty() && !new_pages.is_empty();
    let changed_pages = if page_level {
        changed_pages_between(&old_pages, &new_pages)
    } else {
        Vec::new()
    };
    let old_fp = existing.current_content_fingerprint.clone();
    let content_changed = match (&old_fp, &new_fp) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    };
    let affected = affected_counts(&conn, &existing.doc_id)?;
    let pending = PendingChange {
        file_hash_changed: true,
        content_fingerprint_changed: content_changed,
        old_file_hash: existing.current_file_hash.clone(),
        new_file_hash: file_hash,
        old_content_fingerprint: old_fp,
        new_content_fingerprint: new_fp,
        old_version_id: existing.current_version_id.clone(),
        page_count,
        affected,
        changed_pages,
        page_level,
    };
    Ok(OpenDocumentResult {
        document: existing,
        pending_change: Some(pending),
    })
}

/// 索引阶段使用的文档身份：返回 `(doc_id, version_id)`。
///
/// - 文件未变化：返回当前版本；若是旧版 PDF 且尚无页面级指纹，则幂等补齐当前版本的页面指纹。
/// - 文件已变化：为“待用户确认”的新文件哈希写入独立的版本元数据/页面指纹，
///   但不推进 `documents.current_version_id`，也不改 Citation 状态；
///   用户确认时 `apply_document_change` 会复用该版本。
pub fn ensure_document_identity_for_index(
    dir_path: &str,
    rel_path: &str,
) -> Result<(String, String), String> {
    let opened = open_document(dir_path, rel_path)?;
    let doc = opened.document;
    let (_root, rel, abs) = resolve_file(dir_path, rel_path)?;
    let mut conn = open_db(dir_path)?;
    if opened.pending_change.is_none() {
        if doc.kind == "pdf" {
            let existing = page_fingerprint_map(&conn, &doc.current_version_id)?;
            if existing.is_empty() {
                let info = extracted_info(&abs, &rel, "pdf");
                if !info.page_fingerprints.is_empty() {
                    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
                    insert_page_fingerprints(&tx, &doc.doc_id, &doc.current_version_id, &info.page_fingerprints)?;
                    tx.commit().map_err(|e| format!("补齐页面指纹失败: {e}"))?;
                }
            }
        }
        return Ok((doc.doc_id, doc.current_version_id));
    }
    let info = extracted_info(&abs, &rel, &doc.kind);
    let file_hash = opened
        .pending_change
        .as_ref()
        .map(|p| p.new_file_hash.as_str())
        .unwrap_or_default();
    let file_size = std::fs::metadata(&abs).map(|m| m.len() as i64).unwrap_or(0);
    let now = now_ms();
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let existing_version: Option<String> = tx
        .query_row(
            "SELECT version_id FROM document_versions WHERE doc_id = ?1 AND file_hash = ?2",
            params![doc.doc_id, file_hash],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("查询版本失败: {e}"))?;
    let version_id = if let Some(v) = existing_version {
        v
    } else {
        let vid = format!("ver_{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO document_versions (version_id, doc_id, file_hash, content_fingerprint,
                                            page_count, file_size, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                vid,
                doc.doc_id,
                file_hash,
                info.content_fingerprint.as_deref(),
                info.page_count.map(|v| v as i64),
                file_size,
                now
            ],
        )
        .map_err(|e| format!("写入索引用版本失败: {e}"))?;
        vid
    };
    insert_page_fingerprints(&tx, &doc.doc_id, &version_id, &info.page_fingerprints)?;
    tx.commit().map_err(|e| format!("提交索引用版本失败: {e}"))?;
    Ok((doc.doc_id, version_id))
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

/// 重命名/移动后把原 doc_id 的当前路径改到新路径，保留 Citation。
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
    // 从不可用状态恢复：保留业务状态，只恢复 source_status。
    tx.execute(
        "UPDATE citations SET source_status = CASE
                WHEN status = 'active' THEN 'current'
                WHEN status = 'source_changed' THEN 'changed'
                ELSE source_status END
         WHERE doc_id = ?1 AND source_status = 'unavailable'",
        params![doc.doc_id],
    )
    .map_err(|e| format!("恢复引用来源状态失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交文档重命名失败: {e}"))?;
    Ok(Some(doc.doc_id))
}

/// 文档被删除/移走后保留 doc_id、原始锚点与引用：路径置为非当前，来源状态置为 unavailable。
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
    tx.execute(
        "UPDATE citations SET source_status = 'unavailable'
         WHERE doc_id = ?1 AND status <> 'unavailable'",
        params![doc_id],
    )
    .map_err(|e| format!("标记引用不可用失败: {e}"))?;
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

/// 应用内容变化：创建新版本元数据、更新当前版本、推进 Citation 状态。
/// 不保存历史文件；旧引用的原始版本、哈希、锚点、摘录不改写。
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
    let content_changed = match (&existing.current_content_fingerprint, &new_fp) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    };
    let old_pages = page_fingerprint_map(&conn, &existing.current_version_id)?;
    let new_pages = page_map_of(&info);
    let page_level = kind == "pdf" && !old_pages.is_empty() && !new_pages.is_empty();
    let changed_pages = if page_level {
        changed_pages_between(&old_pages, &new_pages)
    } else {
        Vec::new()
    };
    let changed_page_set: std::collections::BTreeSet<u32> = changed_pages.iter().copied().collect();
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
    insert_page_fingerprints(&tx, &existing.doc_id, &new_version_id, &info.page_fingerprints)?;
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
    if page_level {
        // 页面级失效：只有内容指纹实际变化的页才推进 Citation 状态。
        let citation_rows: Vec<(String, Option<u32>)> = {
            let mut stmt = tx
                .prepare("SELECT citation_id, anchor_json FROM citations WHERE doc_id = ?1 AND status <> 'unavailable'")
                .map_err(|e| format!("查询引用失败: {e}"))?;
            let rows = stmt
                .query_map(params![existing.doc_id], |row| {
                    let id: String = row.get(0)?;
                    let anchor: String = row.get(1)?;
                    let page = serde_json::from_str::<Value>(&anchor)
                        .ok()
                        .and_then(|v| v.get("page").and_then(|p| p.as_u64()))
                        .map(|p| p as u32);
                    Ok((id, page))
                })
                .map_err(|e| format!("查询引用失败: {e}"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取引用失败: {e}"))?
        };
        for (citation_id, page) in citation_rows {
            let affected = page.map(|p| changed_page_set.contains(&p)).unwrap_or(true);
            if affected {
                tx.execute(
                    "UPDATE citations SET source_status = ?1, status = 'source_changed' WHERE citation_id = ?2",
                    params![SourceStatus::Changed.as_str(), citation_id],
                )
                .map_err(|e| format!("标记引用来源变化失败: {e}"))?;
            }
        }

    } else {
        // 旧数据无页面指纹 / Markdown 等非分页文档：退回整档失效。
        tx.execute(
            "UPDATE citations SET source_status = ?1 WHERE doc_id = ?2 AND status <> 'unavailable'",
            params![SourceStatus::Changed.as_str(), existing.doc_id],
        )
        .map_err(|e| format!("更新引用来源状态失败: {e}"))?;
        if content_changed {
            tx.execute(
                "UPDATE citations SET status = 'source_changed'
                 WHERE doc_id = ?1 AND status <> 'unavailable'",
                params![existing.doc_id],
            )
            .map_err(|e| format!("标记引用来源变化失败: {e}"))?;
        }
    }
    tx.commit().map_err(|e| format!("提交文档变更失败: {e}"))?;

    let Some(doc) = document_by_path(&conn, &rel)? else {
        return Err("应用变更后文档记录丢失".to_string());
    };
    Ok(OpenDocumentResult {
        document: doc,
        pending_change: None,
    })
}

// ─────────────────────────── Citation ───────────────────────────

fn citation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CitationRecord> {
    let anchor_json: String = row.get(9)?;
    let source_status: String = row.get(11)?;
    let status: String = row.get(12)?;
    let relocation_json: Option<String> = row.get(13)?;
    Ok(CitationRecord {
        citation_id: row.get(0)?,
        conversation_id: row.get(1)?,
        message_id: row.get(2)?,
        doc_id: row.get(3)?,
        version_id: row.get(4)?,
        file_hash: row.get(5)?,
        content_fingerprint: row.get(6)?,
        chunk_id: row.get(7)?,
        kind: row.get(8)?,
        anchor: serde_json::from_str(&anchor_json).unwrap_or(Value::Null),
        quote: row.get(10)?,
        source_status: SourceStatus::parse(&source_status).unwrap_or(SourceStatus::Current),
        status: CitationStatus::parse(&status).unwrap_or(CitationStatus::Active),
        relocation: read_sql_json(relocation_json),
        verification_status: row.get(14)?,
        created_at: row.get(15)?,
        origin: row.get::<_, Option<String>>(16)?.unwrap_or_else(|| "rag_source".to_string()),
        answer_referenced: row.get::<_, Option<i64>>(17)?.unwrap_or(0) != 0,
    })
}

const CITATION_COLS: &str =
    "citation_id, conversation_id, message_id, doc_id, version_id, file_hash, content_fingerprint,
     chunk_id, kind, anchor_json, quote, source_status, status, relocation_json, verification_status, created_at,
     origin, answer_referenced";
pub fn create_citation(
    dir_path: &str,
    rel_path: &str,
    input: CreateCitationInput,
) -> Result<CitationRecord, String> {
    let (_root, rel, _abs) = resolve_file(dir_path, rel_path)?;
    let conn = open_db(dir_path)?;
    let Some(doc) = document_by_path(&conn, &rel)? else {
        return Err("文档尚未登记".to_string());
    };
    verify_current_file(dir_path, &rel, &doc)?;
    if input.conversation_id.trim().is_empty() || input.message_id.trim().is_empty() {
        return Err("citation 必须绑定 conversation_id 与 message_id".to_string());
    }
    if input.quote.trim().is_empty() {
        return Err("citation 引文不能为空".to_string());
    }
    let citation_id = input
        .citation_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("cite_{}", Uuid::new_v4()));
    let now = now_ms();
    let citation_kind = if doc.kind == "pdf" { "pdf" } else if doc.kind == "markdown" { "markdown" } else { "document" };
    let anchor_json = serde_json::to_string(&input.anchor)
        .map_err(|e| format!("序列化引用锚点失败: {e}"))?;
    let verification_status = input.verification_status.unwrap_or_else(|| "partial".to_string());
    if !matches!(verification_status.as_str(), "verified" | "partial" | "failed") {
        return Err("无效的引用校验状态".to_string());
    }
    conn.execute(
        "INSERT INTO citations
         (citation_id, conversation_id, message_id, doc_id, version_id, file_hash,
          content_fingerprint, chunk_id, kind, anchor_json, quote, source_status, status,
          verification_status, created_at, origin, answer_referenced)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?13, ?12, ?8, ?9, 'current', 'active', ?10, ?11,
                 'rag_source', 0)",
        params![
            citation_id,
            input.conversation_id,
            input.message_id,
            doc.doc_id,
            doc.current_version_id,
            doc.current_file_hash,
            doc.current_content_fingerprint.as_deref(),
            anchor_json,
            input.quote,
            verification_status,
            now,
            citation_kind,
            input.chunk_id
        ],
    )
    .map_err(|e| format!("创建引用记录失败: {e}"))?;
    let sql = format!("SELECT {CITATION_COLS} FROM citations WHERE citation_id = ?1");
    conn.query_row(&sql, params![citation_id], |row| citation_from_row(row))
        .optional()
        .map_err(|e| format!("读取引用失败: {e}"))?
        .ok_or_else(|| "创建引用后读取失败".to_string())
}

pub fn list_citations(dir_path: &str, rel_path: &str) -> Result<Vec<CitationRecord>, String> {
    let (_root, rel, _abs) = resolve_file(dir_path, rel_path)?;
    // 首次打开引用面板：幂等回填旧聊天来源中的 PDF 页码引用。
    let _ = backfill_citations_from_chat_sources(dir_path, Some(&rel));
    let conn = open_db(dir_path)?;
    let Some(doc) = document_by_path(&conn, &rel)? else {
        return Err("文档尚未登记".to_string());
    };
    let sql = format!(
        "SELECT {CITATION_COLS} FROM citations WHERE doc_id = ?1 ORDER BY created_at ASC"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| format!("查询引用失败: {e}"))?;
    let rows = stmt
        .query_map(params![doc.doc_id], |row| citation_from_row(row))
        .map_err(|e| format!("查询引用失败: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("读取引用失败: {e}"))?);
    }
    Ok(out)
}

/// 由聊天消息保存的引用来源同步 PDF Citation。
///
/// 约束：
/// - 只接收带页码 provenance 的 PDF 来源；Markdown 等非 PDF 来源不进入 citations。
/// - 每条 Citation 绑定真实的 conversation_id + message_id。
/// - 同一 message_id 的重复保存按稳定引用键幂等 upsert（INSERT OR IGNORE），
///   不删除、不换 ID；已有历史 Citation 的原始版本/状态不被重建覆盖。
/// - 文件哈希已变化（来源对应的旧版本已不是当前版本）时不伪造“当前版本引用”，跳过该来源；
///   旧 Citation 的处理由文档变更流程负责。
pub fn sync_citations_from_sources(
    dir_path: &str,
    conversation_id: &str,
    message_id: &str,
    sources: &[crate::core::ChatMessageSource],
) -> Result<usize, String> {
    if conversation_id.trim().is_empty() || message_id.trim().is_empty() {
        return Ok(0);
    }
    let mut conn = open_db(dir_path)?;
    let tx = conn.transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let mut inserted = 0usize;
    for src in sources {
        let Some(rel) = normalize_rel_path(&src.doc_name).ok() else { continue; };
        if !rel.to_ascii_lowercase().ends_with(".pdf") {
            continue;
        }
        let quote = src.snippet.trim();
        if quote.is_empty() {
            continue;
        }
        let Some(page) = src.page_start.filter(|p| *p > 0) else { continue; };
        let mut doc = if let Some(source_doc_id) = src.doc_id.as_deref().filter(|s| !s.is_empty()) {
            let by_id = document_by_id(&tx, source_doc_id)?;
            if by_id.is_none() {
                continue;
            }
            by_id
        } else {
            document_by_path(&tx, &rel)?
        };
        if doc.is_none() {
            // 部分检索工具只给出 basename；仅在 basename 唯一匹配到一篇当前 PDF 时解析，
            // 同名多篇宁可不建立 Citation，避免把证据挂到错误文档。
            let suffix = format!("/{rel}");
            let mut stmt = tx
                .prepare(
                    "SELECT p.rel_path FROM document_paths p
                     JOIN documents d ON d.doc_id = p.doc_id
                     WHERE p.is_current = 1 AND d.kind = 'pdf' AND d.deleted_at IS NULL",
                )
                .map_err(|e| format!("查询 PDF 路径失败: {e}"))?;
            let paths = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("查询 PDF 路径失败: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("读取 PDF 路径失败: {e}"))?;
            let matches: Vec<&String> = paths.iter().filter(|p| p.ends_with(&suffix)).collect();
            if matches.len() == 1 {
                doc = document_by_path(&tx, matches[0])?;
            }
        }
        let Some(doc) = doc else { continue; };
        if doc.kind != "pdf" {
            continue;
        }
        // 若来源携带了版本 provenance，必须仍是当前版本；旧版本命中不伪造成新版本 Citation。
        if let Some(source_version) = src.version_id.as_deref().filter(|s| !s.is_empty()) {
            if source_version != doc.current_version_id {
                continue;
            }
        }
        let Ok((_root, _norm, abs)) = resolve_file(dir_path, &doc.rel_path) else { continue; };
        let Ok((current_hash, _)) = hash_file_sha256(&abs) else { continue; };
        if current_hash != doc.current_file_hash {
            continue;
        }
        let anchor = serde_json::json!({
            "docId": doc.doc_id,
            "kind": "pdf",
            "versionId": doc.current_version_id,
            "fileHash": doc.current_file_hash,
            "contentFingerprint": doc.current_content_fingerprint,
            "page": page,
            "pageEnd": src.page_end,
            "chunkId": src.chunk_id.clone(),
            "quote": quote
        });
        let anchor_json = serde_json::to_string(&anchor)
            .map_err(|e| format!("序列化引用锚点失败: {e}"))?;
        let stable_key = format!(
            "{}|{}|{}|{}|{}",
            message_id,
            doc.doc_id,
            page,
            src.page_end.unwrap_or(page),
            quote
        );
        let citation_id = format!("cite_{}", sha256_hex(stable_key.as_bytes()));
        // 幂等热路径：已存在则不做页面文本校验/全文读取；回填可反复调用。
        let already_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM citations WHERE citation_id = ?1)",
                params![citation_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .unwrap_or(false);
        if already_exists {
            continue;
        }
        let chunk_id = src
            .chunk_id
            .clone()
            .filter(|s| !s.trim().is_empty());
        let verification = crate::core::pdfkb::assistant_tools::verify_quote_in_file(
            dir_path,
            &doc.rel_path,
            page,
            quote,
        );
        let changed = tx.execute(
            "INSERT OR IGNORE INTO citations
             (citation_id, conversation_id, message_id, doc_id, version_id, file_hash,
              content_fingerprint, chunk_id, kind, anchor_json, quote, source_status, status,
              verification_status, created_at, origin, answer_referenced)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?11, 'pdf', ?8, ?9, 'current', 'active', ?12, ?10,
                     'rag_source', 0)",
            params![
                citation_id,
                conversation_id,
                message_id,
                doc.doc_id,
                doc.current_version_id,
                doc.current_file_hash,
                doc.current_content_fingerprint,
                anchor_json,
                quote,
                now_ms(),
                chunk_id,
                verification
            ],
        )
        .map_err(|e| format!("保存 PDF Citation 失败: {e}"))?;
        inserted += changed;
    }
    tx.commit().map_err(|e| format!("提交 Citation 失败: {e}"))?;
    Ok(inserted)
}

/// 自动幂等迁移：把旧聊天 `chat_message_sources` 中的 PDF 页码来源回填为 citations。
/// - 已存在的 Citation 由稳定 citation_id + INSERT OR IGNORE 去重；
/// - 旧来源没有 provenance 字段时按路径解析；有 doc_id/version_id 时只接受仍为当前版本者；
/// - `rel_filter=Some` 时只回填指定文档（打开 PDF 引用面板时使用）。
/// 可中断、可重复：已回填部分再次执行不会重复生成，后续消息继续补齐。
pub fn backfill_citations_from_chat_sources(
    dir_path: &str,
    rel_filter: Option<&str>,
) -> Result<usize, String> {
    let conn = open_db(dir_path)?;
    let has_sources: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='chat_message_sources'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if has_sources == 0 {
        return Ok(0);
    }
    let has_messages: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='chat_messages'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if has_messages == 0 {
        return Ok(0);
    }
    let has_col = |name: &str| -> bool {
        conn.prepare("SELECT COUNT(*) FROM pragma_table_info('chat_message_sources') WHERE name=?1")
            .and_then(|mut stmt| stmt.query_row(params![name], |row| row.get::<_, i64>(0)))
            .map(|n| n > 0)
            .unwrap_or(false)
    };
    let target_doc = if let Some(rel) = rel_filter {
        let rel = normalize_rel_path(rel)?;
        let Some(doc) = document_by_path(&conn, &rel)? else {
            return Ok(0);
        };
        Some((doc.doc_id, doc.rel_path))
    } else {
        None
    };
    let provenance_cols = if has_col("doc_id") && has_col("version_id") && has_col("chunk_id") {
        "s.doc_id, s.version_id, s.chunk_id"
    } else {
        "NULL, NULL, NULL"
    };
    let sql = format!(
        "SELECT m.session_id, m.id, s.doc_name, s.score, s.snippet,
                COALESCE(s.path_json, ''), s.page_start, s.page_end, {provenance_cols}
         FROM chat_message_sources s
         JOIN chat_messages m ON m.id = s.message_id
         WHERE s.page_start IS NOT NULL AND s.page_start > 0
         ORDER BY m.created_at ASC, s.id ASC"
    );
    type LegacyRow = (
        String, String, String, f64, String, String,
        Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>,
    );
    let rows: Vec<LegacyRow> = {
        let mut stmt = conn.prepare(&sql).map_err(|e| format!("查询历史聊天来源失败: {e}"))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            })
            .map_err(|e| format!("查询历史聊天来源失败: {e}"))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("读取历史聊天来源失败: {e}"))?
    };
    // 按消息分组，保持原顺序；每条消息只做一次事务同步。
    let mut grouped: BTreeMap<(String, String), Vec<crate::core::ChatMessageSource>> = BTreeMap::new();
    for (idx, row) in rows.into_iter().enumerate() {
        let (
            session_id, message_id, doc_name, score, snippet, path_json,
            page_start, page_end, doc_id, version_id, chunk_id,
        ) = row;
        if let Some((target_id, target_rel)) = target_doc.as_ref() {
            let basename_matches = Path::new(&doc_name)
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s == target_rel.rsplit('/').next().unwrap_or(target_rel.as_str()))
                .unwrap_or(false);
            let by_id = doc_id.as_deref() == Some(target_id.as_str());
            let by_path = doc_name == *target_rel || basename_matches;
            if !by_id && !by_path {
                continue;
            }
        }
        grouped
            .entry((session_id, message_id.clone()))
            .or_default()
            .push(crate::core::ChatMessageSource {
                id: format!("legacy-{message_id}-{idx}"),
                message_id,
                doc_name,
                score: score as f32,
                snippet,
                path_json: if path_json.trim().is_empty() { None } else { Some(path_json) },
                page_start: page_start.filter(|p| *p > 0).map(|p| p as u32),
                page_end: page_end.filter(|p| *p > 0).map(|p| p as u32),
                doc_id,
                version_id,
                chunk_id,
            });
    }
    drop(conn);
    let mut inserted = 0usize;
    for ((conversation_id, message_id), sources) in grouped {
        match sync_citations_from_sources(dir_path, &conversation_id, &message_id, &sources) {
            Ok(n) => inserted += n,
            Err(e) => log::warn!(
                "[pdfkb] 历史 Citation 回填跳过 message={} err={}",
                message_id,
                e
            ),
        }
    }
    Ok(inserted)
}

fn verify_current_file(
    dir_path: &str,
    rel: &str,
    doc: &DocumentRecord,
) -> Result<PathBuf, String> {
    let (_root, _rel, abs) = resolve_file(dir_path, rel)?;
    let (file_hash, _) = hash_file_sha256(&abs)?;
    if file_hash != doc.current_file_hash {
        return Err("文档内容已发生变化，请先确认处理后再写入引用".to_string());
    }
    Ok(abs)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kb_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn root(d: &tempfile::TempDir) -> String {
        d.path().to_string_lossy().to_string()
    }

    fn citation_input() -> CreateCitationInput {
        CreateCitationInput {
            citation_id: None,
            conversation_id: "conv-1".to_string(),
            message_id: "msg-1".to_string(),
            quote: "hello".to_string(),
            anchor: json!({ "page": 1, "quote": "hello" }),
            verification_status: Some("verified".to_string()),
            chunk_id: None,
        }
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
    fn content_change_preserves_citation_metadata_and_advances_statuses() {
        let d = kb_dir();
        let r = root(&d);
        let abs = d.path().join("note.md");
        std::fs::write(&abs, "# Note\nhello world\n").unwrap();
        let opened = open_document(&r, "note.md").unwrap();
        assert!(opened.pending_change.is_none());
        let doc = opened.document;
        let cit = create_citation(&r, "note.md", citation_input()).unwrap();

        std::fs::write(&abs, "# Note\nhello changed world\n").unwrap();
        let pending = open_document(&r, "note.md").unwrap().pending_change.unwrap();
        assert!(pending.file_hash_changed);
        assert!(pending.content_fingerprint_changed);
        assert_eq!(pending.affected.citations, 1);
        assert_eq!(
            open_document(&r, "note.md").unwrap().document.current_version_id,
            doc.current_version_id,
            "未确认前当前版本不变"
        );

        let applied = apply_document_change(&r, "note.md").unwrap();
        assert!(applied.pending_change.is_none());
        assert_ne!(applied.document.current_version_id, doc.current_version_id);
        assert_ne!(applied.document.current_file_hash, doc.current_file_hash);

        let cits = list_citations(&r, "note.md").unwrap();
        assert_eq!(cits[0].version_id, cit.version_id);
        assert_eq!(cits[0].file_hash, cit.file_hash);
        assert_eq!(cits[0].quote, cit.quote);
        assert_eq!(cits[0].anchor, cit.anchor);
        assert_eq!(cits[0].status, CitationStatus::SourceChanged);
        assert_eq!(cits[0].source_status, SourceStatus::Changed);
        assert_eq!(cits[0].conversation_id, "conv-1");
        assert_eq!(cits[0].message_id, "msg-1");
    }

    #[test]
    fn whitespace_only_change_keeps_citation_active_but_marks_source_changed() {
        let d = kb_dir();
        let r = root(&d);
        let abs = d.path().join("note.md");
        std::fs::write(&abs, "hello world").unwrap();
        open_document(&r, "note.md").unwrap();
        create_citation(&r, "note.md", citation_input()).unwrap();
        std::fs::write(&abs, "hello world   \n\n").unwrap();
        let pending = open_document(&r, "note.md").unwrap().pending_change.unwrap();
        assert!(pending.file_hash_changed);
        assert!(!pending.content_fingerprint_changed);
        apply_document_change(&r, "note.md").unwrap();
        let c = &list_citations(&r, "note.md").unwrap()[0];
        assert_eq!(c.status, CitationStatus::Active);
        assert_eq!(c.source_status, SourceStatus::Changed);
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
        // 追加 PDF 注释行（合法尾随字节），文件哈希改变；PDF 文本可能不变。
        let mut bytes = std::fs::read(&dest).unwrap();
        bytes.extend_from_slice(b"\n% mdgo-change-test\n");
        std::fs::write(&dest, bytes).unwrap();
        let pending = open_document(&r, "sample.pdf").unwrap().pending_change.unwrap();
        assert!(pending.file_hash_changed);
        assert!(pending.page_level, "PDF 应有页面级文本指纹");
        assert!(pending.changed_pages.is_empty(), "仅追加文件字节不应改变任何页的文本指纹");
        let applied = apply_document_change(&r, "sample.pdf").unwrap().document;
        assert!(applied.current_version_id != opened.document.current_version_id);
        assert!(open_document(&r, "sample.pdf").unwrap().pending_change.is_none());
    }

    #[test]
    fn chat_sources_create_bound_pdf_citations_and_are_idempotent() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let d = kb_dir();
        let r = root(&d);
        std::fs::copy(&fixture, d.path().join("sample.pdf")).unwrap();
        open_document(&r, "sample.pdf").unwrap();
        let source = crate::core::ChatMessageSource {
            id: "src-1".to_string(),
            message_id: "msg-cite-1".to_string(),
            doc_name: "sample.pdf".to_string(),
            score: 0.9,
            snippet: "Research".to_string(),
            path_json: None,
            page_start: Some(1),
            page_end: Some(1),
            doc_id: None,
            version_id: None,
            chunk_id: None,
        };
        let n = sync_citations_from_sources(&r, "conv-cite-1", "msg-cite-1", &[source.clone()]).unwrap();
        assert_eq!(n, 1);
        let cits = list_citations(&r, "sample.pdf").unwrap();
        assert_eq!(cits.len(), 1);
        assert_eq!(cits[0].conversation_id, "conv-cite-1");
        assert_eq!(cits[0].message_id, "msg-cite-1");
        assert_eq!(cits[0].anchor.get("page").and_then(|v| v.as_u64()), Some(1));
        // 同一个 message 再次保存 sources：幂等替换，不累加。
        let n2 = sync_citations_from_sources(&r, "conv-cite-1", "msg-cite-1", &[source]).unwrap();
        assert_eq!(n2, 0, "相同 message/source 重复保存应幂等，不换 citation_id、不新增");
        let after_resave = list_citations(&r, "sample.pdf").unwrap();
        assert_eq!(after_resave.len(), 1);
        assert_eq!(after_resave[0].citation_id, cits[0].citation_id);
        assert_eq!(after_resave[0].created_at, cits[0].created_at);
        // 无页码 provenance 的来源不落入 citations。
        let mut no_page = crate::core::ChatMessageSource {
            id: "src-2".to_string(),
            message_id: "msg-cite-2".to_string(),
            doc_name: "sample.pdf".to_string(),
            score: 0.1,
            snippet: "Research".to_string(),
            path_json: None,
            page_start: None,
            page_end: None,
            doc_id: None,
            version_id: None,
            chunk_id: None,
        };
        let n3 = sync_citations_from_sources(&r, "conv-cite-1", "msg-cite-2", &[no_page.clone()]).unwrap();
        assert_eq!(n3, 0);
        no_page.message_id = "msg-cite-3".to_string();
        no_page.page_start = Some(1);
        assert_eq!(sync_citations_from_sources(&r, "conv-cite-1", "msg-cite-3", &[no_page]).unwrap(), 1);
    }

    #[test]
    fn page_fingerprint_diff_identifies_only_changed_pages() {
        let mut old = BTreeMap::new();
        old.insert(1, "page-a".to_string());
        old.insert(2, "page-b".to_string());
        old.insert(3, "page-c".to_string());
        let mut new = old.clone();
        new.insert(2, "page-B-changed".to_string());
        new.insert(4, "page-d-added".to_string());
        new.remove(&3);
        assert_eq!(changed_pages_between(&old, &new), vec![2, 3, 4]);
    }

    #[test]
    fn index_identity_creates_pending_version_without_advancing_current() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let d = kb_dir();
        let r = root(&d);
        std::fs::copy(&fixture, d.path().join("sample.pdf")).unwrap();
        let before = open_document(&r, "sample.pdf").unwrap().document;
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(d.path().join("sample.pdf"))
                .unwrap();
            f.write_all(b"\n% mdgo index provenance metadata\n").unwrap();
        }
        let (doc_id, new_version_id) = ensure_document_identity_for_index(&r, "sample.pdf").unwrap();
        assert_eq!(doc_id, before.doc_id);
        assert_ne!(new_version_id, before.current_version_id);
        assert_eq!(
            open_document(&r, "sample.pdf").unwrap().document.current_version_id,
            before.current_version_id,
            "索引阶段不得把待确认版本推进为当前版本"
        );
        let applied = apply_document_change(&r, "sample.pdf").unwrap().document;
        assert_eq!(applied.current_version_id, new_version_id, "确认时应复用索引创建的版本");
    }

    #[test]
    fn rename_preserves_doc_id_and_missing_path_marks_unavailable() {
        let d = kb_dir();
        let r = root(&d);
        std::fs::write(d.path().join("note.md"), "# Note\nhello world").unwrap();
        let doc = open_document(&r, "note.md").unwrap().document;
        let cit = create_citation(&r, "note.md", citation_input()).unwrap();
        std::fs::rename(d.path().join("note.md"), d.path().join("renamed.md")).unwrap();
        let moved = rename_document_path(&r, "note.md", "renamed.md").unwrap();
        assert_eq!(moved.as_deref(), Some(doc.doc_id.as_str()));
        {
            let conn = open_db(&r).unwrap();
            let current = document_by_path(&conn, "renamed.md").unwrap().unwrap();
            assert_eq!(current.doc_id, doc.doc_id);
        }
        let cits = list_citations(&r, "renamed.md").unwrap();
        assert_eq!(cits.len(), 1);
        assert_eq!(cits[0].citation_id, cit.citation_id);
        mark_path_unavailable(&r, "renamed.md").unwrap();
        let conn = open_db(&r).unwrap();
        assert!(document_by_path(&conn, "renamed.md").unwrap().is_none());
        let status: String = conn
            .query_row(
                "SELECT source_status FROM citations WHERE citation_id = ?1",
                params![cit.citation_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "unavailable");
    }

    #[test]
    fn legacy_chat_sources_backfill_citations_idempotently() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let d = kb_dir();
        let r = root(&d);
        std::fs::copy(&fixture, d.path().join("sample.pdf")).unwrap();
        open_document(&r, "sample.pdf").unwrap();
        {
            let conn = open_db(&r).unwrap();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS chat_sessions (id TEXT PRIMARY KEY);
                 CREATE TABLE IF NOT EXISTS chat_messages
                   (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS chat_message_sources
                   (id TEXT PRIMARY KEY, message_id TEXT, doc_name TEXT, score REAL, snippet TEXT,
                    path_json TEXT, page_start INTEGER, page_end INTEGER);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO chat_sessions (id) VALUES (?1)",
                params!["legacy-conv"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO chat_messages (id, session_id, role, content, created_at)
                 VALUES ('legacy-msg', 'legacy-conv', 'assistant', 'old answer', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO chat_message_sources
                 (id, message_id, doc_name, score, snippet, path_json, page_start, page_end)
                 VALUES ('legacy-src', 'legacy-msg', 'sample.pdf', 0.9, 'Research', '', 1, 1)",
                [],
            )
            .unwrap();
        }
        let n = backfill_citations_from_chat_sources(&r, Some("sample.pdf")).unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            backfill_citations_from_chat_sources(&r, Some("sample.pdf")).unwrap(),
            0,
            "回填必须幂等"
        );
        let cits = list_citations(&r, "sample.pdf").unwrap();
        assert_eq!(cits.len(), 1);
        assert_eq!(cits[0].origin, "rag_source");
        assert_eq!(cits[0].verification_status, "verified");
    }

    #[test]
    fn assistant_citations_mark_answer_reference_and_tool_evidence() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../retrieval_eval/corpus_general/report/季度研究报告.pdf");
        if !fixture.exists() {
            return;
        }
        let d = kb_dir();
        let r = root(&d);
        std::fs::copy(&fixture, d.path().join("sample.pdf")).unwrap();
        let doc = open_document(&r, "sample.pdf").unwrap().document;
        let evidence = vec![
            crate::core::pdfkb::assistant_tools::PdfEvidence {
                source: "search".to_string(),
                doc_id: doc.doc_id.clone(),
                version_id: doc.current_version_id.clone(),
                page: 1,
                quote: "Research".to_string(),
                line: Some(1),
                chunk_id: Some("chunk-a".to_string()),
            },
            crate::core::pdfkb::assistant_tools::PdfEvidence {
                source: "get_page".to_string(),
                doc_id: doc.doc_id.clone(),
                version_id: doc.current_version_id.clone(),
                page: 2,
                quote: "这段工具证据没有被回答明确引用".to_string(),
                line: None,
                chunk_id: None,
            },
        ];
        let n = crate::core::pdfkb::assistant_tools::save_assistant_citations(
            &r,
            "sample.pdf",
            "conv-assistant",
            "msg-assistant",
            "第1页提到 Research。",
            &evidence,
        )
        .unwrap();
        assert_eq!(n, 2);
        let cits = list_citations(&r, "sample.pdf").unwrap();
        let answer = cits.iter().find(|c| c.quote == "Research").unwrap();
        assert_eq!(answer.origin, "assistant_answer");
        assert!(answer.answer_referenced);
        assert_eq!(answer.chunk_id.as_deref(), Some("chunk-a"));
        assert_eq!(answer.verification_status, "verified");
        let tool = cits.iter().find(|c| c.anchor.get("page").and_then(|p| p.as_u64()) == Some(2)).unwrap();
        assert_eq!(tool.origin, "assistant_tool");
        assert!(!tool.answer_referenced);
    }

    #[test]
    fn quote_verification_distinguishes_exact_partial_and_missing() {
        let page = "季度研究报告：收入同比增长。净利润也保持稳定。";
        assert_eq!(
            crate::core::pdfkb::assistant_tools::verify_quote_against_page_text(page, "收入同比增长"),
            "verified"
        );
        assert_eq!(
            crate::core::pdfkb::assistant_tools::verify_quote_against_page_text(page, "收入同比增长。净利润也保持稳定。"),
            "verified"
        );
        assert_eq!(
            crate::core::pdfkb::assistant_tools::verify_quote_against_page_text(page, "收入同比增长。完全不存在的一句话。"),
            "partial"
        );
        assert_eq!(
            crate::core::pdfkb::assistant_tools::verify_quote_against_page_text(page, "完全不存在的一句话"),
            "unverified"
        );
    }


}
