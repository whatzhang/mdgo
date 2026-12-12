//! ONNX 输入/输出绑定：按图的**声明名**构造 feed，避免"按位置喂错张量"。
//!
//! 背景：不同导出物的输入契约不同——
//! - Qwen3 系（decoder-only）：`input_ids` / `attention_mask` / `position_ids` + 28 组零长度
//!   `past_key_values.*`（不加 KV 会污染上下文，长度必须为 0）；
//! - BERT 系（bge-m3 等）：`input_ids` / `attention_mask` / `token_type_ids`（全 0）；
//! - Cross-Encoder（bge-reranker）：只有 `input_ids` / `attention_mask`。
//!
//! 一律"读声明名 → 逐个构造 → 遇未知输入直接报错"，而不是按位置传参。

use ndarray::{Array2, Array4};
use ort::session::{Session, SessionInputValue};

/// 一批已经 padding 好的张量。
pub(crate) struct BatchTensors {
    pub input_ids: Array2<i64>,
    pub attention_mask: Array2<i64>,
    pub position_ids: Array2<i64>,
    /// `(num_key_value_heads, head_dim)`；模型未声明 `past_key_values.*` 时可为 `None`
    pub kv: Option<(usize, usize)>,
}

/// 读取图的输入名（顺序即声明顺序）。
pub(crate) fn input_names(session: &Session) -> Vec<String> {
    session
        .inputs()
        .iter()
        .map(|i| i.name().to_string())
        .collect()
}

/// 读取图的输出名。**必须在 `run` 之前取**：`run` 返回的 `SessionOutputs` 会独占借用 session。
pub(crate) fn output_names(session: &Session) -> Vec<String> {
    session
        .outputs()
        .iter()
        .map(|o| o.name().to_string())
        .collect()
}

/// 在输出名列表里定位目标输出；找不到时回退第一个（与旧实现一致）。
pub(crate) fn select_output(names: &[String], preferred: &str) -> usize {
    names
        .iter()
        .position(|n| n == preferred)
        .unwrap_or(0)
}

/// 按声明名构造 feed。
///
/// 错误语义：模型声明了适配器不认识的输入（如新的 cache 变体）→ 明确报错，
/// 不做"猜一个张量喂进去"的兜底。
pub(crate) fn build(
    declared: &[String],
    t: BatchTensors,
) -> Result<Vec<(String, SessionInputValue<'static>)>, String> {
    let (batch, seq) = t.input_ids.dim();
    let mut feeds: Vec<(String, SessionInputValue<'static>)> = Vec::with_capacity(declared.len());
    for name in declared {
        let value: SessionInputValue<'static> = if name == "input_ids" {
            ort::value::Tensor::<i64>::from_array(t.input_ids.clone())
                .map_err(|e| format!("创建输入张量 input_ids 失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "attention_mask" {
            ort::value::Tensor::<i64>::from_array(t.attention_mask.clone())
                .map_err(|e| format!("创建输入张量 attention_mask 失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "position_ids" {
            ort::value::Tensor::<i64>::from_array(t.position_ids.clone())
                .map_err(|e| format!("创建输入张量 position_ids 失败: {e}"))?
                .into_dyn()
                .into()
        } else if name == "token_type_ids" {
            ort::value::Tensor::<i64>::from_array(Array2::<i64>::zeros((batch, seq)))
                .map_err(|e| format!("创建输入张量 token_type_ids 失败: {e}"))?
                .into_dyn()
                .into()
        } else if name.starts_with("past_key_values.") {
            // 零长度历史：past_len = 0 才不参与注意力（长度 1 会污染上下文）
            let (heads, head_dim) = t.kv.ok_or_else(|| {
                format!("模型声明了 `{name}`，但调用方未提供 KV 形状（num_key_value_heads/head_dim）")
            })?;
            let kv = Array4::<f32>::zeros((batch, heads, 0, head_dim));
            ort::value::Tensor::<f32>::from_array(kv)
                .map_err(|e| format!("创建 KV cache 张量 {name} 失败: {e}"))?
                .into_dyn()
                .into()
        } else {
            return Err(format!(
                "ONNX 模型含未支持的输入 `{name}`（支持 input_ids/attention_mask/position_ids/token_type_ids/past_key_values.*）"
            ));
        };
        feeds.push((name.clone(), value));
    }
    Ok(feeds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tensors(batch: usize, seq: usize) -> BatchTensors {
        BatchTensors {
            input_ids: Array2::<i64>::zeros((batch, seq)),
            attention_mask: Array2::<i64>::ones((batch, seq)),
            position_ids: Array2::<i64>::zeros((batch, seq)),
            kv: Some((8, 128)),
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// BERT 契约：input_ids + attention_mask + token_type_ids，必须全部构造成功
    #[test]
    fn builds_bert_feed() {
        let f = build(
            &names(&["input_ids", "attention_mask", "token_type_ids"]),
            tensors(2, 8),
        )
        .expect("BERT feed");
        assert_eq!(f.len(), 3);
        assert_eq!(f[2].0, "token_type_ids");
    }

    /// Qwen3 契约：position_ids + 零长度 KV 全部构造成功
    #[test]
    fn builds_decoder_feed_with_kv() {
        let declared = names(&[
            "input_ids",
            "attention_mask",
            "position_ids",
            "past_key_values.0.key",
            "past_key_values.0.value",
        ]);
        let f = build(&declared, tensors(1, 4)).expect("decoder feed");
        assert_eq!(f.len(), 5);
    }

    /// 声明了 KV 但调用方没给形状 → 明确报错（不静默喂错）
    #[test]
    fn kv_without_shape_is_error() {
        let mut t = tensors(1, 4);
        t.kv = None;
        let err = match build(&names(&["input_ids", "past_key_values.0.key"]), t) { Ok(_) => panic!("应当报错"), Err(e) => e };
        assert!(err.contains("未提供 KV 形状"), "{err}");
    }

    /// 未知输入 → 报错（而不是按位置猜）
    #[test]
    fn unknown_input_is_error() {
        let err = match build(&names(&["input_ids", "mystery_tensor"]), tensors(1, 4)) { Ok(_) => panic!("应当报错"), Err(e) => e };
        assert!(err.contains("未支持的输入"), "{err}");
    }

    /// 输出定位：有 preferred 用 preferred，否则回退第 0 个
    #[test]
    fn output_selection() {
        let ns = names(&["logits", "last_hidden_state"]);
        assert_eq!(select_output(&ns, "last_hidden_state"), 1);
        assert_eq!(select_output(&ns, "missing"), 0);
    }
}
