//! 代码文件分块样本：验证符号提取（函数/常量/结构体）与代码块语义。

use std::collections::HashMap;

/// 检索配置（结构体样本）
#[derive(Debug, Clone)]
pub struct RetrievalConfig {
    pub top_k: usize,
    pub fusion_alpha: f32,
    pub rrf_k: usize,
}

/// 版本常量（常量符号样本）
pub const SCHEMA_VERSION: &str = "v5";

/// 默认配置
impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            top_k: 10,
            fusion_alpha: 0.6,
            rrf_k: 60,
        }
    }
}

/// 倒数排名融合（函数符号样本）
pub fn rrf_fuse(
    vec_ranks: &[usize],
    bm25_ranks: &[usize],
    k: usize,
    weight_vec: f32,
) -> HashMap<usize, f32> {
    let mut scores: HashMap<usize, f32> = HashMap::new();
    for (rank, id) in vec_ranks.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) += weight_vec / (k + rank + 1) as f32;
    }
    for (rank, id) in bm25_ranks.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) += (1.0 - weight_vec) / (k + rank + 1) as f32;
    }
    scores
}

/// 归一化到 [0,1]
pub fn normalize(scores: &mut HashMap<usize, f32>) {
    let max = scores.values().copied().fold(0.0_f32, f32::max);
    if max > 0.0 {
        for v in scores.values_mut() {
            *v /= max;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrf_prefers_shared_documents() {
        let s = rrf_fuse(&[1, 2], &[2, 1], 60, 0.6);
        assert!((s[&1] - s[&2]).abs() < 1e-6);
    }
}
