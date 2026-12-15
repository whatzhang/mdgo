//! 工具结果缓存：只读工具（read / read_document）的有界 LRU，按文件指纹与内容版本失效。
//!
//! # 设计
//!
//! - **命名空间隔离**：键由 `namespace + 规范化绝对路径 + 显示/参数` 组成，不同知识库根下
//!   的相对路径不会互相命中（旧实现只把 `display` 放进 key，切换知识库时可能读到另一库内容）。
//! - **指纹校验**：条目同时校验 `mtime_ns + len`，写入方还会主动按路径清理（专门处理
//!   “同时间戳、同大小”的 ABA：低分辨率文件系统/快速原子替换时仅靠 mtime 不够）。
//! - **有界**：条目数 + 总字节数双上限；LRU 顺序用带惰性删除的访问队列维护，热路径不持有
//!   字符串副本进行克隆，返回 `Arc` 共享值，减少锁内拷贝。
//! - **版本令牌**：缓存条目携带 `v1:<sha256>`；`read` 把它输出给模型，`write`/`edit` 用
//!   `expected_version` 做条件写入，避免并发覆盖（对 in-process 文件锁与外部编辑器都有效）。
//!
//! 只对纯函数只读工具启用；edit/delete/审批类绝不缓存（副作用工具缓存会掩盖真实状态）。

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

/// 行索引上限（约 8MB 额外内存）；极端多行文件回退到逐行扫描。
pub const MAX_LINE_INDEX_LINES: usize = 1_000_000;

/// 文件指纹：用于判定缓存条目是否仍对应当前磁盘文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileFingerprint {
    pub len: u64,
    pub mtime_ns: u64,
}

impl FileFingerprint {
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            mtime_ns: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        }
    }
}

/// 一次缓存命中的共享值。
#[derive(Debug)]
pub struct CachedValue {
    pub content: Arc<str>,
    /// `v1:<sha256>`；无版本的条目（如技能内存正文）为 `None`。
    #[allow(dead_code)] // 供后续结构化读取/诊断使用；模型可见版本已包含在 content 尾部
    pub version: Option<Arc<str>>,
}

struct CacheEntry {
    fingerprint: FileFingerprint,
    /// 最近访问序号（用于 LRU 淘汰）
    seq: u64,
    value: Arc<CachedValue>,
}

struct Inner {
    map: HashMap<String, CacheEntry>,
    /// (访问序号, key)。删除/更新后旧条目惰性丢弃，队列过长时重建。
    order: VecDeque<(u64, String)>,
    total_bytes: usize,
}

/// 有界 LRU 工具结果缓存。
pub struct ToolResultCache {
    inner: Mutex<Inner>,
    seq: AtomicU64,
    max_entries: usize,
    max_total_bytes: usize,
}

/// 单文件文本内容缓存（跨分页共享）：避免每翻一页都重新读盘、重新 SHA-256。
#[derive(Debug)]
pub struct CachedText {
    pub text: Arc<str>,
    pub version: Arc<str>,
    /// 每一行起始字节偏移（按 `split_inclusive('\n')` 生成；与 `str::lines()` 的行切分一致）。
    /// 当行数超过索引上限时为空，`indexed=false`，渲染回退到逐行扫描。
    pub line_starts: Arc<Vec<usize>>,
    pub total_lines: usize,
    pub total_chars: usize,
    pub indexed: bool,
}

impl CachedText {
    pub fn total_lines(&self) -> usize {
        self.total_lines
    }
}

struct TextCacheEntry {
    fingerprint: FileFingerprint,
    seq: u64,
    value: Arc<CachedText>,
    bytes: usize,
}

struct TextInner {
    map: HashMap<String, TextCacheEntry>,
    order: VecDeque<(u64, String)>,
    total_bytes: usize,
}

/// 有界 LRU 文本内容缓存。
pub struct TextCache {
    inner: Mutex<TextInner>,
    seq: AtomicU64,
    max_entries: usize,
    max_total_bytes: usize,
}

impl TextCache {
    pub fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(TextInner {
                map: HashMap::new(),
                order: VecDeque::new(),
                total_bytes: 0,
            }),
            seq: AtomicU64::new(0),
            max_entries: max_entries.max(1),
            max_total_bytes: max_total_bytes.max(1),
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    pub fn get(&self, key: &str, fingerprint: FileFingerprint) -> Option<Arc<CachedText>> {
        let seq = self.next_seq();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.map.get_mut(key) {
            Some(entry) if entry.fingerprint == fingerprint => {
                entry.seq = seq;
                let value = entry.value.clone();
                inner.order.push_back((seq, key.to_string()));
                compact_text_order_if_needed(&mut inner);
                Some(value)
            }
            Some(_) => {
                remove_text_entry(&mut inner, key);
                None
            }
            None => None,
        }
    }

    pub fn put(&self, key: &str, fingerprint: FileFingerprint, value: Arc<CachedText>) {
        // 文本体 + 行偏移数组 + Arc/哈希表开销；超过总预算的大文件直接不缓存，
        // 仍通过读盘结果的 Arc 返回，依靠调用方并发闸门限制峰值内存。
        let bytes = value
            .text
            .len()
            .saturating_add(
                value
                    .line_starts
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(64);
        if bytes > self.max_total_bytes {
            return;
        }
        let seq = self.next_seq();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = inner.map.remove(key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
        }
        inner.total_bytes = inner.total_bytes.saturating_add(bytes);
        inner.map.insert(
            key.to_string(),
            TextCacheEntry {
                fingerprint,
                seq,
                value,
                bytes,
            },
        );
        inner.order.push_back((seq, key.to_string()));
        while inner.map.len() > self.max_entries || inner.total_bytes > self.max_total_bytes {
            if !evict_one_text_lru(&mut inner) {
                break;
            }
        }
        compact_text_order_if_needed(&mut inner);
    }

    pub fn invalidate_key(&self, key: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        remove_text_entry(&mut inner, key);
        compact_text_order_if_needed(&mut inner);
    }

    pub fn invalidate_keys(&self, keys: &[String]) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            remove_text_entry(&mut inner, key);
        }
        compact_text_order_if_needed(&mut inner);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner.lock().map(|m| m.map.len()).unwrap_or(0)
    }
}

fn remove_text_entry(inner: &mut TextInner, key: &str) {
    if let Some(old) = inner.map.remove(key) {
        inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
    }
}

fn evict_one_text_lru(inner: &mut TextInner) -> bool {
    while let Some((seq, key)) = inner.order.pop_front() {
        if inner.map.get(&key).is_some_and(|e| e.seq == seq) {
            remove_text_entry(inner, &key);
            return true;
        }
    }
    if let Some(oldest) = inner
        .map
        .iter()
        .min_by_key(|(_, e)| e.seq)
        .map(|(k, _)| k.clone())
    {
        remove_text_entry(inner, &oldest);
        return true;
    }
    false
}

fn compact_text_order_if_needed(inner: &mut TextInner) {
    if inner.order.len() <= inner.map.len().saturating_mul(8).saturating_add(128) {
        return;
    }
    let mut entries: Vec<(u64, String)> = inner
        .map
        .iter()
        .map(|(k, e)| (e.seq, k.clone()))
        .collect();
    entries.sort_by_key(|(seq, _)| *seq);
    inner.order = entries.into_iter().collect();
}

/// 全局缓存默认总内存上限：32MB（每页结果最多约 32k 字符，256 条不会无限膨胀）。
const DEFAULT_MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

impl ToolResultCache {
    pub fn new(max: usize) -> Self {
        Self::with_limits(max, DEFAULT_MAX_TOTAL_BYTES)
    }

    pub fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
                total_bytes: 0,
            }),
            seq: AtomicU64::new(0),
            max_entries: max_entries.max(1),
            max_total_bytes: max_total_bytes.max(1),
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// 读取缓存：仅当文件指纹与当前一致时命中并刷新 LRU 位置。
    pub fn get(&self, key: &str, fingerprint: FileFingerprint) -> Option<Arc<CachedValue>> {
        let seq = self.next_seq();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.map.get_mut(key) {
            Some(entry) if entry.fingerprint == fingerprint => {
                entry.seq = seq;
                let value = entry.value.clone();
                inner.order.push_back((seq, key.to_string()));
                compact_order_if_needed(&mut inner);
                Some(value)
            }
            Some(_) => {
                remove_entry(&mut inner, key);
                None
            }
            None => None,
        }
    }

    /// 写入缓存；超限时按 LRU 淘汰。单条超过总字节上限时直接不缓存。
    pub fn put(&self, key: &str, fingerprint: FileFingerprint, content: &str, version: Option<&str>) {
        let bytes = content.len();
        if bytes > self.max_total_bytes {
            return;
        }
        let seq = self.next_seq();
        let value = Arc::new(CachedValue {
            content: Arc::from(content),
            version: version.map(Arc::from),
        });
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // 同 key 覆盖：先扣掉旧值再插入，避免总字节数虚高。
        if let Some(old) = inner.map.remove(key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.value.content.len());
        }
        inner.total_bytes += bytes;
        inner.map.insert(
            key.to_string(),
            CacheEntry {
                fingerprint,
                seq,
                value,
            },
        );
        inner.order.push_back((seq, key.to_string()));
        while inner.map.len() > self.max_entries || inner.total_bytes > self.max_total_bytes {
            if !evict_one_lru(&mut inner) {
                break;
            }
        }
        compact_order_if_needed(&mut inner);
    }

    /// 删除所有以 `prefix` 开头的缓存键（按命名空间/规范化路径精确失效）。
    pub fn invalidate_prefix(&self, prefix: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let stale: Vec<String> = inner
            .map
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for key in stale {
            remove_entry(&mut inner, &key);
        }
        compact_order_if_needed(&mut inner);
    }

    /// 一次锁内失效多个前缀（批量写工具使用，避免每个文件反复加锁/扫描）。
    pub fn invalidate_prefixes(&self, prefixes: &[String]) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let stale: Vec<String> = inner
            .map
            .keys()
            .filter(|k| prefixes.iter().any(|p| k.starts_with(p)))
            .cloned()
            .collect();
        for key in stale {
            remove_entry(&mut inner, &key);
        }
        compact_order_if_needed(&mut inner);
    }

    /// 清空（测试用）。
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.map.clear();
        inner.order.clear();
        inner.total_bytes = 0;
    }

    /// 当前条目数（观测/测试用）。
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.inner.lock().map(|m| m.map.len()).unwrap_or(0)
    }
}

fn remove_entry(inner: &mut Inner, key: &str) {
    if let Some(old) = inner.map.remove(key) {
        inner.total_bytes = inner.total_bytes.saturating_sub(old.value.content.len());
    }
}

/// 淘汰最久未访问的存活条目（跳过已删除/已更新的惰性记录）。
fn evict_one_lru(inner: &mut Inner) -> bool {
    while let Some((seq, key)) = inner.order.pop_front() {
        if inner.map.get(&key).is_some_and(|e| e.seq == seq) {
            remove_entry(inner, &key);
            return true;
        }
    }
    // 队列空但 map 仍有条目（理论上只会出现在重建前）：兜底淘汰 seq 最小者。
    if let Some(oldest) = inner
        .map
        .iter()
        .min_by_key(|(_, e)| e.seq)
        .map(|(k, _)| k.clone())
    {
        remove_entry(inner, &oldest);
        return true;
    }
    false
}

fn compact_order_if_needed(inner: &mut Inner) {
    // 访问会不断追加 order；当队列长度明显大于存活条目时按 seq 重建，保证内存有界。
    if inner.order.len() <= inner.map.len().saturating_mul(8).saturating_add(128) {
        return;
    }
    let mut entries: Vec<(u64, String)> = inner
        .map
        .iter()
        .map(|(k, e)| (e.seq, k.clone()))
        .collect();
    entries.sort_by_key(|(seq, _)| *seq);
    inner.order = entries.into_iter().collect();
}

static TOOL_RESULT_CACHE: OnceLock<ToolResultCache> = OnceLock::new();
static TEXT_CONTENT_CACHE: OnceLock<TextCache> = OnceLock::new();

/// 全局工具结果缓存（单例，容量 256 / 32MB）。
pub fn tool_result_cache() -> &'static ToolResultCache {
    TOOL_RESULT_CACHE.get_or_init(|| ToolResultCache::new(256))
}

/// 全局文本内容缓存（单例，容量 24 个文件 / 64MB）。
///
/// 与页级结果缓存分离：分页读取不同区间时共享同一份文本、版本号与行索引。
pub fn tool_text_cache() -> &'static TextCache {
    TEXT_CONTENT_CACHE.get_or_init(|| TextCache::with_limits(24, 64 * 1024 * 1024))
}

/// 构造缓存键：`namespace\0规范化绝对路径\0附加信息`。
///
/// 绝对路径固定在第 2 段，使 [`invalidate_key_for_file`] 能用固定前缀精确失效，
/// 不会误删同名前缀的其他文件/知识库。
pub fn cache_key(namespace: &str, canonical_path: &str, extra: &str) -> String {
    format!("{namespace}\u{0}{canonical_path}\u{0}{extra}")
}

/// 失效某文件在所有只读结果命名空间中的缓存。
pub fn invalidate_key_for_file(canonical_path: &str) {
    let cache = tool_result_cache();
    for namespace in ["read", "doc"] {
        let prefix = format!("{namespace}\u{0}{canonical_path}\u{0}");
        cache.invalidate_prefix(&prefix);
    }
    tool_text_cache().invalidate_key(canonical_path);
}

/// 批量失效多个文件的所有只读缓存（单次加锁；供 multi_edit/apply_patch 使用）。
pub fn invalidate_keys_for_files(canonical_paths: &[String]) {
    if canonical_paths.is_empty() {
        return;
    }
    let cache = tool_result_cache();
    let mut prefixes = Vec::with_capacity(canonical_paths.len() * 2);
    for path in canonical_paths {
        for namespace in ["read", "doc"] {
            prefixes.push(format!("{namespace}\u{0}{path}\u{0}"));
        }
    }
    cache.invalidate_prefixes(&prefixes);
    tool_text_cache().invalidate_keys(canonical_paths);
}

/// 文本内容版本令牌：`v1:<sha256>`（64 位小写十六进制）。
pub fn content_version(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("v1:{}", hex_lower(&h.finalize()))
}

/// 构建行起始字节偏移索引（与 `str::lines()` 的行数一致）。
///
/// `str::lines()` 对 `a\n` 只产生一行，对空串不产生行；`split_inclusive('\n')`
/// 的分段数与之一致。这里只记录每行起点，渲染时按区间切片，避免 I/O 后再次全表扫描。
pub fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut offset = 0usize;
    for part in text.split_inclusive('\n') {
        starts.push(offset);
        offset += part.len();
    }
    starts
}

/// 上限为 `max_lines` 的行索引：避免 32MB 全换行文本生成上亿个 usize 偏移。
///
/// 返回 `(starts, total_lines, indexed)`；超过上限时 starts 为空、indexed=false，
/// 调用方仍可得到精确总行数并回退到逐行扫描渲染。
pub fn line_index_bounded(text: &str, max_lines: usize) -> (Vec<usize>, usize, bool) {
    let mut starts = Vec::new();
    let mut total = 0usize;
    let mut offset = 0usize;
    for part in text.split_inclusive('\n') {
        total += 1;
        if total <= max_lines {
            starts.push(offset);
        }
        offset += part.len();
    }
    let indexed = total <= max_lines;
    if !indexed {
        starts.clear();
    }
    (starts, total, indexed)
}

/// 流式计算文件版本（用于二进制/大文件的复制/移动条件校验）。
pub fn file_version(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取文件失败: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("v1:{}", hex_lower(&h.finalize())))
}

/// 规范化模型传入的版本令牌，接受 `v1:<hex>` / `sha256:<hex>` / `<hex>`。
///
/// 返回标准 `v1:<hex>`；非法格式返回可操作错误，避免静默跳过并发保护。
pub fn normalize_version_token(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("expected_version 为空；请传入 read 输出中的“文件版本”令牌".into());
    }
    let hex = trimmed
        .strip_prefix("v1:")
        .or_else(|| trimmed.strip_prefix("sha256:"))
        .unwrap_or(trimmed);
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(
            "expected_version 格式无效：应为 read 输出中的 `v1:<64位十六进制>` 文件版本令牌".into(),
        );
    }
    Ok(format!("v1:{}", hex.to_ascii_lowercase()))
}

/// 条件写入校验：`expected_version` 为 `None` 时保持向后兼容（不检查）。
pub fn check_expected_version(
    current: &str,
    expected: Option<&str>,
    display: &str,
) -> Result<(), String> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let expected = normalize_version_token(expected)?;
    if current != expected {
        return Err(format!(
            "版本冲突：{display} 在读取后已被修改。当前版本 {current}，你持有 {expected}。\
             请重新调用 read 读取最新内容与版本后再决定是否写入，本次未修改任何内容"
        ));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(len: u64, mtime_ns: u64) -> FileFingerprint {
        FileFingerprint { len, mtime_ns }
    }

    #[test]
    fn cache_hits_on_same_fingerprint_and_evicts_on_change() {
        let c = ToolResultCache::new(2);
        c.put("read|a.md|0", fp(4, 100), "内容A", Some("v1:aa"));
        let hit = c.get("read|a.md|0", fp(4, 100)).expect("相同指纹应命中");
        assert_eq!(&*hit.content, "内容A");
        assert_eq!(hit.version.as_deref(), Some("v1:aa"));
        // mtime 变化（文件被编辑）→ 失效
        assert!(c.get("read|a.md|0", fp(4, 101)).is_none());
        // 重新写入后可命中
        c.put("read|a.md|0", fp(4, 101), "内容A2", None);
        assert_eq!(&*c.get("read|a.md|0", fp(4, 101)).unwrap().content, "内容A2");
    }

    #[test]
    fn cache_evicts_least_recently_used() {
        let c = ToolResultCache::new(2);
        c.put("k1", fp(1, 1), "v1", None);
        c.put("k2", fp(1, 1), "v2", None);
        // 刷新 k1 访问序
        assert!(c.get("k1", fp(1, 1)).is_some());
        // 插入 k3 → 淘汰 k2（最久未访问）
        c.put("k3", fp(1, 1), "v3", None);
        assert_eq!(c.len(), 2);
        assert!(c.get("k2", fp(1, 1)).is_none(), "应淘汰最久未访问的 k2");
        assert!(c.get("k1", fp(1, 1)).is_some());
        assert!(c.get("k3", fp(1, 1)).is_some());
    }

    #[test]
    fn cache_enforces_byte_budget_and_single_large_value() {
        let c = ToolResultCache::with_limits(16, 8);
        c.put("a", fp(1, 1), "1234", None);
        c.put("b", fp(1, 1), "5678", None);
        c.put("c", fp(1, 1), "90", None);
        assert!(c.len() <= 2, "总字节上限必须生效");
        c.put("huge", fp(1, 1), "123456789", None);
        assert!(c.get("huge", fp(1, 1)).is_none(), "单条超过上限不缓存");
    }

    #[test]
    fn namespace_and_path_prefix_invalidation_are_precise() {
        let c = ToolResultCache::new(8);
        let k1 = cache_key("read", "/kb/a/b.md", "b.md\0line");
        let k2 = cache_key("read", "/kb/a/b.md.bak", "b.md.bak\0line");
        let k3 = cache_key("doc", "/kb/a/b.md", "b.pdf\0line");
        c.put(&k1, fp(1, 1), "one", None);
        c.put(&k2, fp(1, 1), "two", None);
        c.put(&k3, fp(1, 1), "three", None);
        c.invalidate_prefix(&format!("read\u{0}/kb/a/b.md\u{0}"));
        assert!(c.get(&k1, fp(1, 1)).is_none());
        assert!(c.get(&k2, fp(1, 1)).is_some(), "同前缀的其它路径不得误删");
        assert!(c.get(&k3, fp(1, 1)).is_some());
    }

    #[test]
    fn version_token_round_trip_and_conflict_detection() {
        let v = content_version(b"hello");
        assert!(v.starts_with("v1:"));
        assert_eq!(normalize_version_token(&v).unwrap(), v);
        let hex = &v[3..];
        assert_eq!(normalize_version_token(hex).unwrap(), v);
        assert_eq!(
            normalize_version_token(&format!("sha256:{}", hex.to_uppercase())).unwrap(),
            v
        );
        assert!(normalize_version_token("v1:xyz").is_err());
        assert!(check_expected_version(&v, Some(&v), "a.md").is_ok());
        let err = check_expected_version(&content_version(b"changed"), Some(&v), "a.md")
            .expect_err("版本不一致必须拒绝");
        assert!(err.contains("版本冲突"), "{err}");
        assert!(check_expected_version("anything", None, "a.md").is_ok());
    }

    #[test]
    fn line_starts_match_std_lines_count_for_edge_cases() {
        for text in [
            "",
            "a",
            "a\n",
            "a\nb",
            "a\r\nb\r\n",
            "\n",
            "\n\n",
            "a\n\n",
            "a\r",
        ] {
            assert_eq!(
                line_starts(text).len(),
                text.lines().count(),
                "文本 {:?} 的行数索引应与 str::lines() 一致",
                text
            );
        }
    }

    #[test]
    fn line_index_bounded_refuses_oversized_index() {
        let (starts, total, indexed) = line_index_bounded("a\nb\nc\n", 2);
        assert_eq!(total, 3);
        assert!(!indexed, "超过上限的行数不应生成偏移索引");
        assert!(starts.is_empty());
        let (starts, total, indexed) = line_index_bounded("a\nb\n", 2);
        assert_eq!(total, 2);
        assert!(indexed);
        assert_eq!(starts, vec![0, 2]);
    }

    #[test]
    fn text_cache_hits_by_fingerprint_and_invalidates_by_key() {
        let c = TextCache::with_limits(2, 1024);
        let value = Arc::new(CachedText {
            text: Arc::from("hello\n"),
            version: Arc::from("v1:aa"),
            line_starts: Arc::new(line_starts("hello\n")),
            total_lines: 1,
            total_chars: 6,
            indexed: true,
        });
        c.put("/kb/a.md", fp(6, 100), value.clone());
        assert!(c.get("/kb/a.md", fp(6, 100)).is_some());
        assert!(c.get("/kb/a.md", fp(7, 100)).is_none());
        c.put("/kb/a.md", fp(7, 100), value);
        assert_eq!(c.len(), 1);
        c.invalidate_keys(&["/kb/a.md".to_string()]);
        assert!(c.get("/kb/a.md", fp(7, 100)).is_none());
    }
}
