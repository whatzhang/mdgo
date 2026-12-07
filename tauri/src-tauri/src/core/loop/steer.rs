//! Steering / follow-up 输入队列（P1-2）。
//!
//! 用户在 Agent 已开始生成后仍可追加一条消息；消息先进入请求级队列，
//! loop 在**下一个 step 边界**将其作为 user 消息注入，而不是打断当前流。
//! 请求结束/取消时未被消费的消息可通过 `take_all` 还给调用方。

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

fn queues() -> &'static Mutex<HashMap<String, VecDeque<String>>> {
    static Q: OnceLock<Mutex<HashMap<String, VecDeque<String>>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 并发请求队列上限：防止异常 request_id 无限占内存。
const MAX_STEER_REQUESTS: usize = 64;

pub fn push(request_id: &str, message: &str) {
    let text = message.trim();
    if text.is_empty() {
        return;
    }
    let mut guard = queues().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_STEER_REQUESTS && !guard.contains_key(request_id) {
        if let Some(oldest) = guard.keys().next().cloned() {
            guard.remove(&oldest);
        }
    }
    guard.entry(request_id.to_string()).or_default().push_back(text.to_string());
    // 单请求最多 8 条；超出丢最旧的，防止异常调用无限堆积。
    if let Some(q) = guard.get_mut(request_id) {
        while q.len() > 8 {
            q.pop_front();
        }
    }
}

/// 取走当前请求的全部排队消息（step 边界调用）。
pub fn take_all(request_id: &str) -> Vec<String> {
    let mut guard = queues().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .remove(request_id)
        .map(|q| q.into_iter().collect())
        .unwrap_or_default()
}

/// 取消时取回未消费消息（命令层可回传给前端）。
pub fn drain(request_id: &str) -> Vec<String> {
    take_all(request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_orders_and_drains() {
        push("r", "a");
        push("r", "b");
        assert_eq!(take_all("r"), vec!["a".to_string(), "b".to_string()]);
        assert!(take_all("r").is_empty());
    }
}
