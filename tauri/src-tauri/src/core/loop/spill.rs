//! Tool-output spill store（P1-1）。
//!
//! 上下文预算只允许工具结果保留 head/tail；完整输出不能丢。这里提供进程内、
//! 有界的 spilled-output 表：工具结果写入后，模型可用 `read_tool_output(call_id)`
//! 分页读取完整内容。进程重启后丢失（磁盘 spill 留给后续持久化层），但足以覆盖
//! 单次长任务；条目数和单条大小都有硬上限，防止内存膨胀。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const MAX_ENTRIES: usize = 128;
const MAX_CONTENT_CHARS: usize = 4 * 1024 * 1024;
/// 总内存硬上限：约 256MB（按 UTF-8 字节计）。
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

fn store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 保存完整工具输出；超长内容截到硬上限，返回是否保存成功。
pub fn put(call_id: &str, content: &str) -> bool {
    if call_id.is_empty() || content.is_empty() {
        return false;
    }
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_ENTRIES && !guard.contains_key(call_id) {
        if let Some(oldest) = guard.keys().next().cloned() {
            guard.remove(&oldest);
        }
    }
    let content: String = content.chars().take(MAX_CONTENT_CHARS).collect();
    let old_len = guard.get(call_id).map(|s| s.len()).unwrap_or(0);
    let mut total: usize = guard.values().map(|s| s.len()).sum::<usize>().saturating_sub(old_len);
    while total + content.len() > MAX_TOTAL_BYTES && !guard.is_empty() {
        if let Some(oldest) = guard.keys().next().cloned() {
            if let Some(removed) = guard.remove(&oldest) {
                total = total.saturating_sub(removed.len());
            }
        } else {
            break;
        }
    }
    guard.insert(call_id.to_string(), content);
    true
}

/// 读取完整输出（不存在返回 None）。
pub fn get(call_id: &str) -> Option<String> {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(call_id)
        .cloned()
}

/// 清空（测试用）。
#[cfg(test)]
pub fn clear() {
    store().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_round_trip_and_page() {
        clear();
        assert!(put("c1", "hello world"));
        assert_eq!(get("c1").as_deref(), Some("hello world"));
        assert!(get("missing").is_none());
    }
}
