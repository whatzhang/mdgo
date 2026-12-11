//! 查询 embedding 缓存（B1）：进程内 LRU，重复/近似查询零推理。
//!
//! 键 = **模型身份（model|dim|embcfg|fingerprint）+** 原始查询文本的 FNV-1a 128 哈希
//! （不缓存指令前缀后的文本，保证同一用户查询命中）。
//! 模型替换（同名同维不同 checkpoint / 不同量化）时指纹变化 → 查询向量与文档向量
//! 来自同一模型，避免检索语义错位；与磁盘缓存 `model|dim|embcfg|fp|content_hash` 对齐。
//! 容量 [`CACHE_CAPACITY`]，满时按 FIFO 淘汰（查询侧调用频率低，Mutex 足够）。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::core::db::utils::fnv1a_128;

/// 缓存容量（条）
const CACHE_CAPACITY: usize = 512;

/// 模型作用域（`model|dim|embcfg|fingerprint`）：模型/维度/配置变化 → 键自然失效。
/// 每次调用实时计算（格式化成本远低于一次推理），避免初始化前固化回退名。
fn model_scope() -> String {
    format!(
        "{}|{}|{}|{}",
        crate::core::embedding::get_model_name(),
        crate::core::embedding::get_embedding_dimension(),
        crate::core::embedding::EMBCFG_VERSION,
        crate::core::embedding::get_model_fingerprint_cached()
    )
}

fn cache_key(query: &str) -> u128 {
    fnv1a_128(format!("{}|{}", model_scope(), query).as_bytes())
}

struct Inner {
    map: HashMap<u128, Vec<f32>>,
    order: VecDeque<u128>,
}

pub struct QueryEmbeddingCache {
    inner: Mutex<Inner>,
}

impl QueryEmbeddingCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    /// 查询缓存（键 = 模型作用域 + 查询文本哈希）；未命中返回 None
    pub fn get(&self, query: &str) -> Option<Vec<f32>> {
        let key = cache_key(query);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.map.get(&key).cloned()
    }

    /// 写入缓存（FIFO 淘汰）
    pub fn put(&self, query: &str, vector: Vec<f32>) {
        let key = cache_key(query);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.map.contains_key(&key) {
            return;
        }
        inner.map.insert(key, vector);
        inner.order.push_back(key);
        while inner.order.len() > CACHE_CAPACITY {
            if let Some(oldest) = inner.order.pop_front() {
                inner.map.remove(&oldest);
            }
        }
    }

    /// 清空缓存（模型切换时调用；当前无调用点——模型进程内固定，保留供未来模型热切换）
    #[allow(dead_code)]
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.map.clear();
        inner.order.clear();
    }
}

impl Default for QueryEmbeddingCache {
    fn default() -> Self {
        Self::new()
    }
}

/// 全局查询 embedding 缓存（懒初始化）
pub fn global_query_embedding_cache() -> &'static QueryEmbeddingCache {
    static CACHE: std::sync::OnceLock<QueryEmbeddingCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(QueryEmbeddingCache::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_put_roundtrip() {
        let c = QueryEmbeddingCache::new();
        assert!(c.get("Redis 连接池").is_none());
        c.put("Redis 连接池", vec![1.0, 2.0, 3.0]);
        assert_eq!(c.get("Redis 连接池").unwrap(), vec![1.0, 2.0, 3.0]);
        assert!(c.get("不同查询").is_none());
    }

    #[test]
    fn fifo_eviction() {
        let c = QueryEmbeddingCache {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        };
        // 塞满容量 + 1
        for i in 0..CACHE_CAPACITY + 1 {
            c.put(&format!("查询{}", i), vec![i as f32]);
        }
        // 最旧的被淘汰
        assert!(c.get("查询0").is_none());
        assert!(c.get(&format!("查询{}", CACHE_CAPACITY)).is_some());
    }
}
