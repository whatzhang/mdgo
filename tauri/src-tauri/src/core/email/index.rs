//! 邮件向量化（唯一入口：用户手动沉淀到知识库）。
//!
//! 设计约束（产品决定）：
//! - **只有**「沉淀到知识库 → 生成文档」这个用户确认动作才会建立 embedding 任务；
//! - 同步、轮询、发送、普通阅读都**不会**产生向量或索引任务；
//! - 未沉淀的邮件只存在于本地邮件库，可被 FTS/关键字检索，但不进入向量库与知识库。

use super::store::EmailStore;

/// 处理一封邮件（如果它有待执行的索引任务）。
///
/// 返回 `Ok(true)` 表示本次成功写入向量；`Ok(false)` 表示没有任务或本次失败（已按退避重排）。
pub async fn index_message(message_id: &str) -> Result<bool, String> {
    let store = match super::global_store() {
        Some(store) => store,
        None => return Err("邮件存储未初始化".into()),
    };
    let Some((job_id, text, retry_count)) = store.due_job_for(message_id)? else {
        return Ok(false);
    };
    store.mark_index_job(job_id, "running", retry_count, 0)?;

    let task_text = text.clone();
    let result = tokio::task::spawn_blocking(move || {
        let refs = vec![task_text.as_str()];
        crate::core::db::utils::call_embedding_batch(&refs, None).map(|b| {
            if b.truncated > 0 {
                log::warn!(
                    "[email] 邮件文本超模型窗口被截断（dim={}）",
                    b.dimension
                );
            }
            b.vectors
        })
    })
    .await;

    match result {
        Ok(Ok(mut vectors)) if !vectors.is_empty() => {
            store.upsert_embedding(message_id, &vectors.remove(0))?;
            store.mark_index_job(job_id, "done", retry_count, 0)?;
            Ok(true)
        }
        other => {
            let reason = match other {
                Ok(Err(e)) => e,
                Err(e) => format!("向量任务失败: {}", e),
                _ => "向量结果为空".into(),
            };
            log::warn!("[email] 沉淀邮件向量化失败 {}: {}", message_id, reason);
            // 指数退避，保留任务供后续重试（例如下次沉淀或手动触发）
            let next_retry = retry_count.saturating_add(1);
            let backoff = 60i64.saturating_mul(1i64 << next_retry.min(10));
            let next_at = chrono::Utc::now().timestamp() + backoff.min(86_400);
            store.mark_index_job(job_id, "failed", next_retry, next_at)?;
            Ok(false)
        }
    }
}

/// 沉淀后调用：确保任务存在并立即尝试一次。
pub async fn index_after_sediment(
    store: &EmailStore,
    email_id: &str,
) -> Result<(), String> {
    // add_relation 已入队；这里只做"尽力立即完成"，失败不影响沉淀结果。
    if store.due_job_for(email_id)?.is_some() {
        if let Err(e) = index_message(email_id).await {
            log::warn!("[email] 沉淀后向量化失败（不影响文档生成）: {}", e);
        }
    }
    Ok(())
}
