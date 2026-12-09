//! 增量同步与状态合并（Iteration 1：可靠性改造）。
//!
//! 核心约束（对应评审意见）：
//! - `UIDVALIDITY` 按文件夹维护，变化即废弃本地 UID 映射并重建；
//! - `UIDNEXT` 只用于确定新增邮件的搜索起点，不能代替 FLAGS / EXPUNGE 核对；
//! - 历史邮件分页补齐，不阻塞新邮件接收；
//! - 离线 FLAGS 变更先推送服务器，再以服务器状态合并（避免简单本地优先）；
//! - 每次同步最多做一批补齐，保证可中断、可恢复。

use std::collections::HashSet;

use chrono::Utc;

use super::provider::ImapSmtpProvider;
use super::store::EmailStore;
use super::types::{EmailFolder, FolderStatus, SyncState};

/// 首次同步默认回看的天数（避免一上来下载整个邮箱）。
const FIRST_SYNC_DAYS: i64 = 30;
/// 首次同步至少拉取的最新邮件数（应对 SINCE 为空或邮箱很新）。
const FIRST_BATCH: usize = 30;
/// 每次同步最多补齐的历史邮件数。
const BACKFILL_BATCH: u32 = 50;
/// FLAGS 核对只看最近 N 封（控制单次同步耗时）。
const FLAG_RECONCILE_LIMIT: usize = 200;
/// 删除核对时，补洞最多拉取的邮件数。
const GAP_FILL_LIMIT: usize = 200;

#[derive(Debug, Default, Clone)]
pub struct FolderSyncOutcome {
    pub messages: u32,
    pub attachments: u32,
    pub purged: u32,
    pub removed: u32,
    pub flags_updated: u32,
}

/// 单个 FLAGS 变更最多重试次数；超过后丢弃，避免永久失败卡死整个队列。
const MAX_FLAG_RETRIES: u32 = 5;

/// 推送离线期间累积的 FLAGS 变更。
///
/// - 单条失败不阻塞后续（继续尝试下一条）；
/// - 超过重试上限的条目直接丢弃并记日志（毒丸隔离）；
/// - 本地创建的行没有服务器 UID，直接清掉队列项。
pub async fn drain_pending_flags(
    provider: &ImapSmtpProvider,
    account_id: &str,
    store: &EmailStore,
) -> Result<u32, String> {
    let ops = store.pending_flag_ops(account_id)?;
    let mut pushed = 0u32;
    for op in ops {
        if store.is_local_only(&op.message_id).unwrap_or(false) {
            let _ = store.clear_flag_op(&op.message_id);
            continue;
        }
        match provider
            .set_flags(&op.folder_path, op.uid, op.seen, op.starred)
            .await
        {
            Ok(()) => {
                store.clear_flag_op(&op.message_id)?;
                pushed += 1;
            }
            Err(e) => {
                let retries = store.bump_flag_retry(&op.message_id).unwrap_or(0);
                log::warn!(
                    "[email] 推送离线状态失败 uid={} retry={}: {}",
                    op.uid,
                    retries,
                    e
                );
                if retries >= MAX_FLAG_RETRIES {
                    log::warn!("[email] 丢弃无法同步的状态变更 message={}", op.message_id);
                    let _ = store.clear_flag_op(&op.message_id);
                }
            }
        }
    }
    Ok(pushed)
}

/// 同步单个文件夹：新增 → 历史补齐 → 删除核对 → FLAGS 合并。
pub async fn sync_folder(
    provider: &ImapSmtpProvider,
    folder: &EmailFolder,
    store: &EmailStore,
    allow_backfill: bool,
) -> Result<FolderSyncOutcome, String> {
    let mut out = FolderSyncOutcome::default();
    let status: FolderStatus = provider.folder_status(&folder.path).await?;
    let mut state = store
        .sync_state(&folder.account_id, &folder.path)?
        .unwrap_or_default();
    state.account_id = folder.account_id.clone();
    state.folder_path = folder.path.clone();
    state.last_sync_at = Utc::now().timestamp();
    state.status = "syncing".into();
    state.last_error.clear();

    // ── UIDVALIDITY 变化：服务器 UID 空间已重建，本地映射必须废弃 ──
    if state.uid_validity != 0
        && status.uid_validity != 0
        && state.uid_validity != status.uid_validity
    {
        let removed = store.purge_folder_messages(&folder.id)?;
        log::warn!(
            "[email] UIDVALIDITY 变化 {}: {} -> {}，清理本地 {} 封",
            folder.path,
            state.uid_validity,
            status.uid_validity,
            removed
        );
        out.purged += removed;
        state = SyncState {
            account_id: folder.account_id.clone(),
            folder_path: folder.path.clone(),
            ..Default::default()
        };
        state.last_sync_at = Utc::now().timestamp();
        state.status = "syncing".into();
    }

    let first_sync = state.uid_validity == 0;
    state.uid_validity = status.uid_validity;

    // ── 1) 新增邮件 ──
    let start_uid = if state.uid_next > 0 {
        state.uid_next
    } else if status.uid_next > 0 {
        status.uid_next.saturating_sub(1).max(1)
    } else {
        1
    };
    let mut new_uids: Vec<u32> = if first_sync {
        let since = (Utc::now() - chrono::Duration::days(FIRST_SYNC_DAYS))
            .format("%d-%b-%Y")
            .to_string();
        let mut uids = provider
            .search_uids(&folder.path, &format!("SINCE {}", since))
            .await?;
        if uids.is_empty() {
            let all = provider.search_uids(&folder.path, "1:*").await?;
            let take = all.len().saturating_sub(FIRST_BATCH);
            uids = all[take..].to_vec();
        }
        uids
    } else {
        provider
            .search_uids(&folder.path, &format!("{}:*", start_uid))
            .await?
            .into_iter()
            .filter(|u| *u >= start_uid)
            .collect()
    };

    let known: HashSet<u32> = store.folder_uids(&folder.id)?.into_iter().collect();
    new_uids.retain(|u| !known.contains(u));
    new_uids.sort_unstable();
    new_uids.dedup();

    let mut fetched_uids: Vec<u32> = Vec::new();
    if !new_uids.is_empty() {
        let (m, a) = provider.fetch_uids(folder, &new_uids, store).await?;
        out.messages += m;
        out.attachments += a;
        fetched_uids.extend(new_uids.iter().copied());
    }

    // ── 2) 历史补齐（每轮一批，可中断） ──
    if allow_backfill && !state.history_done {
        let mut oldest = if state.oldest_synced_uid > 0 {
            state.oldest_synced_uid
        } else {
            fetched_uids.iter().copied().min().unwrap_or(0)
        };
        if oldest == 0 {
            // 没有任何已同步邮件：由服务器状态决定边界
            oldest = status.exists.saturating_sub(1).max(1);
        }
        if oldest <= 1 {
            state.history_done = true;
        } else {
            let from = oldest.saturating_sub(BACKFILL_BATCH).max(1);
            let older: Vec<u32> = provider
                .search_uids(&folder.path, &format!("{}:{}", from, oldest - 1))
                .await?
                .into_iter()
                .filter(|u| *u >= from && *u < oldest)
                .collect();
            if !older.is_empty() {
                let (m, a) = provider.fetch_uids(folder, &older, store).await?;
                out.messages += m;
                out.attachments += a;
            }
            state.oldest_synced_uid = from;
            if from <= 1 {
                state.history_done = true;
            }
        }
    }

    // ── 3) 删除核对：本地数量与服务器 EXISTS 不一致时比对 UID 全集 ──
    let local_count = store.folder_message_count(&folder.id)?;
    if !first_sync && status.exists != local_count {
        let server_uids: HashSet<u32> = provider
            .search_uids(&folder.path, "1:*")
            .await?
            .into_iter()
            .collect();
        let local_uids = store.folder_uids(&folder.id)?;
        let gone: Vec<u32> = local_uids
            .iter()
            .copied()
            .filter(|u| !server_uids.contains(u))
            .collect();
        if !gone.is_empty() {
            out.removed += store.delete_messages_by_uids(&folder.id, &gone)?;
        }
        // 反向补洞：服务器有、本地没有的邮件。
        // 收件箱允许补得多一些；其它文件夹（归档/已发送/自定义）也会因"移动后回填 UID"
        // 需要补洞，给一个较小的上限，避免拖慢同步。
        let gap_limit = if folder.role == "inbox" { GAP_FILL_LIMIT } else { 50 };
        let mut missing: Vec<u32> = server_uids
            .iter()
            .copied()
            .filter(|u| !local_uids.contains(u))
            .collect();
        if !missing.is_empty() && missing.len() <= gap_limit {
            missing.sort_unstable();
            let (m, a) = provider.fetch_uids(folder, &missing, store).await?;
            out.messages += m;
            out.attachments += a;
        }
    }

    // ── 4) FLAGS 合并（服务器为准，但离线操作已在 drain_pending_flags 先推送） ──
    // 若仍有未推送的本地变更，本轮跳过合并，避免把用户刚改的状态覆盖回去。
    let has_pending = !store
        .pending_flag_ops(&folder.account_id)
        .unwrap_or_default()
        .is_empty();
    let mut recent = if has_pending {
        Vec::new()
    } else {
        store.folder_uids(&folder.id)?
    };
    if recent.len() > FLAG_RECONCILE_LIMIT {
        recent = recent[recent.len() - FLAG_RECONCILE_LIMIT..].to_vec();
    }
    if !recent.is_empty() {
        let server_flags = provider.fetch_flags(&folder.path, &recent).await?;
        for (uid, flags) in server_flags {
            store.upsert_flags_by_uid(&folder.id, uid, &flags)?;
            out.flags_updated += 1;
        }
    }

    // ── 检查点收尾 ──
    if status.uid_next > 0 {
        state.uid_next = status.uid_next;
    }
    if state.oldest_synced_uid == 0 {
        state.oldest_synced_uid = store
            .folder_uids(&folder.id)?
            .into_iter()
            .min()
            .unwrap_or(0);
    }
    if status.exists == 0 {
        state.history_done = true;
    }
    state.last_success_at = Utc::now().timestamp();
    state.status = "idle".into();
    store.upsert_sync_state(&state)?;
    store.update_folder_counts(&folder.id)?;
    Ok(out)
}

/// 各文件夹同步优先级：收件箱先，草稿/已发送次之，垃圾箱最后。
pub fn role_priority(role: &str) -> u8 {
    match role {
        "inbox" => 0,
        "sent" => 1,
        "drafts" => 2,
        "archive" => 3,
        "spam" => 4,
        "trash" => 5,
        _ => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::role_priority;

    #[test]
    fn inbox_syncs_first() {
        assert!(role_priority("inbox") < role_priority("sent"));
        assert!(role_priority("sent") < role_priority("trash"));
        assert_eq!(role_priority("custom"), 6);
    }
}
