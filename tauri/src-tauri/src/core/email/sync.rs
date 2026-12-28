//! 邮件同步内核（Iteration 2：初始全量、增量、后台核对分离）。
//!
//! 三个模式：
//! - Initial：首次枚举服务器全部 UID。`index` 阶段只拉邮件头（列表立即可用），
//!   `body` 阶段后台补齐完整 MIME；队列持久化，可断点续传。
//! - Delta：只检查 `UIDNEXT` 之后的新 UID 并入队 `full` 阶段，不做历史补齐、
//!   不做全量 UID 扫描、不重新 LIST 文件夹。
//! - Reconcile：低频核对删除/FLAGS，不进入用户点击同步的关键路径。

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;

use super::provider::{ImapSmtpProvider, ImapSyncSession, ParsedMessage, RawFetchedMessage};
use super::store::{EmailStore, MessageBatchItem};
use super::types::{EmailFolder, EmailSummary, FolderStatus, SyncState};

/// 首次索引/正文每批数量。
const INITIAL_INDEX_BATCH: usize = 100;
const INITIAL_BODY_BATCH: usize = 30;
/// 新增邮件 `full` 阶段每批数量。
const DELTA_FULL_BATCH: usize = 30;
/// 失败重试上限退避（秒）。
const MAX_RETRY_BACKOFF_SECS: i64 = 300;
/// 单封/单批最大尝试次数；超过后移入 failed 状态，不能永久阻塞首轮完成。
const MAX_QUEUE_ATTEMPTS: u32 = 5;
/// 正文批量拉取的字节预算（超过则拆成更小批次；单封超限仍单独成批）。
const MAX_FULL_BATCH_BYTES: u64 = 16 * 1024 * 1024;

async fn locked_select(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
) -> Result<FolderStatus, String> {
    let _op_guard = super::account_operation_lock(&folder.account_id)
        .lock_owned()
        .await;
    conn.select_folder(&folder.path).await
}

async fn locked_search(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    criteria: &str,
) -> Result<Vec<u32>, String> {
    let _op_guard = super::account_operation_lock(&folder.account_id)
        .lock_owned()
        .await;
    conn.search_uids(criteria).await
}

async fn locked_fetch(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    uids: &[u32],
    header_only: bool,
) -> Result<Vec<RawFetchedMessage>, String> {
    let _op_guard = super::account_operation_lock(&folder.account_id)
        .lock_owned()
        .await;
    conn.fetch_batch(uids, header_only).await
}

async fn locked_fetch_sizes(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    uids: &[u32],
) -> Result<Vec<(u32, u32)>, String> {
    let _op_guard = super::account_operation_lock(&folder.account_id)
        .lock_owned()
        .await;
    conn.fetch_sizes(uids).await
}

async fn locked_fetch_flags(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    uids: &[u32],
) -> Result<Vec<(u32, Vec<String>)>, String> {
    let _op_guard = super::account_operation_lock(&folder.account_id)
        .lock_owned()
        .await;
    conn.fetch_flags(uids).await
}

#[derive(Debug, Default, Clone)]
pub struct FolderSyncOutcome {
    /// 新写入索引（摘要）的邮件数。
    pub indexed: u32,
    /// 新写入/补齐正文的邮件数。
    pub messages: u32,
    pub attachments: u32,
    pub purged: u32,
    pub removed: u32,
    pub flags_updated: u32,
    /// 本次入队的新 UID 数。
    pub queued: u32,
    /// 本次 Delta 新完成入库的邮件数（仅用于新邮件通知，不含首次正文补齐）。
    pub new_mail: u32,
    pub failures: u32,
    /// 是否还有到期的待处理队列项（worker 可继续下一轮）。
    pub more: bool,
}

impl FolderSyncOutcome {
    pub fn merge(&mut self, other: &FolderSyncOutcome) {
        self.indexed += other.indexed;
        self.messages += other.messages;
        self.attachments += other.attachments;
        self.purged += other.purged;
        self.removed += other.removed;
        self.flags_updated += other.flags_updated;
        self.queued += other.queued;
        self.new_mail += other.new_mail;
        self.failures += other.failures;
        self.more = self.more || other.more;
    }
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

/// 同步失败退避秒数：5,10,20,40,80,160,300...。
pub fn retry_backoff_secs(failures: u32) -> i64 {
    let shift = failures.saturating_sub(1).min(6);
    5i64.saturating_mul(1i64 << shift).min(MAX_RETRY_BACKOFF_SECS)
}

pub fn is_auth_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    [
        "登录失败",
        "认证失败",
        "authentication",
        "invalid credentials",
        "login failed",
        "auth failed",
        "auth_error",
        "授权失败",
    ]
    .iter()
    .any(|needle| err.contains(needle) || lower.contains(needle))
}

/// 服务器明确回答“邮箱不存在”：Gmail 的 `[NONEXISTENT] Unknown Mailbox` 等。
/// 这类错误通常来自本地缓存的旧文件夹名（Gmail 标签被删除/重命名或界面语言切换），
/// 应刷新文件夹列表并清理本地缓存，而不是当作同步故障反复重试。
pub fn is_nonexistent_mailbox(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("nonexistent") || lower.contains("unknown mailbox")
}

/// 账号级连接失败的统一退避：
/// - 网络/服务器临时错误：5,10,20,... 最大 300 秒，无限重试；
/// - 认证错误：首次短退避 30 秒；连续第二次认证失败暂停自动重试（next_retry_at=0），
///   等待用户重新保存凭据或手动点击同步后再唤醒。
pub fn record_account_failure(store: &EmailStore, account_id: &str, err: &str) -> (i64, bool) {
    let mut state = store
        .sync_state(account_id, "")
        .ok()
        .flatten()
        .unwrap_or_default();
    state.account_id = account_id.to_string();
    state.folder_path = String::new();
    let auth = is_auth_error(err);
    // 网络错误后首次认证失败重新从 1 计数，保证认证路径有“短退避一次再暂停”的机会。
    state.consecutive_failures = if auth && state.status != "auth_error" {
        1
    } else {
        state.consecutive_failures.saturating_add(1)
    };
    state.last_error = err.to_string();
    state.last_sync_at = now_ts();
    if auth && state.consecutive_failures >= 2 {
        state.status = "auth_error".into();
        state.next_retry_at = 0;
        let _ = store.upsert_sync_state(&state);
        return (0, true);
    }
    let wait = if auth {
        30
    } else {
        retry_backoff_secs(state.consecutive_failures)
    };
    state.status = if auth { "auth_error".into() } else { "error".into() };
    state.next_retry_at = now_ts() + wait;
    let _ = store.upsert_sync_state(&state);
    (wait, false)
}

pub fn clear_account_failure(store: &EmailStore, account_id: &str) -> Result<(), String> {
    if let Some(mut state) = store.sync_state(account_id, "")? {
        state.consecutive_failures = 0;
        state.next_retry_at = 0;
        state.last_error.clear();
        state.status = "idle".into();
        store.upsert_sync_state(&state)?;
    }
    Ok(())
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|_| Utc::now().timestamp())
}

/// 推送离线期间累积的 FLAGS 变更（保持原有语义：先推本地变更，再合并服务器状态）。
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
                if retries >= 5 {
                    log::warn!("[email] 丢弃无法同步的状态变更 message={}", op.message_id);
                    let _ = store.clear_flag_op(&op.message_id);
                }
            }
        }
    }
    Ok(pushed)
}

/// 首次/账号启动时刷新文件夹列表（只有这里会 LIST；Delta 不再 LIST）。
pub async fn refresh_folders(
    provider: &ImapSmtpProvider,
    account_id: &str,
    store: &EmailStore,
) -> Result<Vec<EmailFolder>, String> {
    let all = provider.list_folders().await?;
    for folder in &all {
        store.upsert_folder(folder)?;
    }
    let keep: HashSet<String> = all.iter().map(|f| f.path.clone()).collect();
    let removed = store.prune_missing_folders(account_id, &keep)?;
    if removed > 0 {
        log::info!("[email] 服务器已删除 {} 个文件夹，已清理本地状态", removed);
    }
    store.folders(account_id)
}

fn effective_validity(status: &FolderStatus, state: &SyncState) -> u32 {
    if status.uid_validity > 0 {
        status.uid_validity
    } else if state.uid_validity > 0 {
        state.uid_validity
    } else {
        1
    }
}

/// SELECT 文件夹并加载/校正检查点。返回 (status, state, purged_count)。
/// UIDVALIDITY 变化时清理旧 UID 映射与队列，进入首次全量重建。
async fn prepare_folder_state(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
) -> Result<(FolderStatus, SyncState, u32), String> {
    let status = locked_select(conn, folder).await?;
    let mut state = store
        .sync_state(&folder.account_id, &folder.path)?
        .unwrap_or_default();
    state.account_id = folder.account_id.clone();
    state.folder_path = folder.path.clone();
    state.last_sync_at = now_ts();
    state.status = "syncing".into();
    state.last_error.clear();

    let mut purged = 0u32;
    if state.uid_validity != 0
        && status.uid_validity != 0
        && state.uid_validity != status.uid_validity
    {
        let removed = store.reset_folder_for_uidvalidity(
            &folder.account_id,
            &folder.path,
            &folder.id,
        )?;
        log::warn!(
            "[email] UIDVALIDITY 变化 {}: {} -> {}，清理本地 {} 封并重建",
            folder.path,
            state.uid_validity,
            status.uid_validity,
            removed
        );
        purged = removed;
        state = SyncState {
            account_id: folder.account_id.clone(),
            folder_path: folder.path.clone(),
            ..Default::default()
        };
        state.last_sync_at = now_ts();
        state.status = "syncing".into();
    }
    state.uid_validity = effective_validity(&status, &state);
    Ok((status, state, purged))
}

/// 初始全量的“发现”步骤：仅执行一次 `UID SEARCH ALL`，把缺失 UID 写入持久队列（index 阶段）。
pub async fn discover_initial(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
) -> Result<FolderSyncOutcome, String> {
    let mut out = FolderSyncOutcome::default();
    let (status, mut state, purged) = prepare_folder_state(conn, folder, store).await?;
    out.purged += purged;

    if state.initial_high_uid != 0 {
        // 已经发现过，直接返回（队列持久化，可断点续传）。
        return Ok(out);
    }

    let server_uids = locked_search(conn, folder, "ALL").await?;
    let local_uids: HashSet<u32> = store.folder_uids(&folder.id)?.into_iter().collect();
    let missing: Vec<u32> = server_uids
        .iter()
        .copied()
        .filter(|uid| !local_uids.contains(uid))
        .collect();
    let queued = store.enqueue_sync_uids(
        &folder.account_id,
        &folder.path,
        state.uid_validity,
        &missing,
        "index",
        "initial",
    )?;
    out.queued += queued as u32;

    let max_uid = server_uids.iter().copied().max().unwrap_or(0);
    state.initial_high_uid = status
        .uid_next
        .max(max_uid.saturating_add(1))
        .max(1);
    state.uid_next = status.uid_next;
    if server_uids.is_empty() {
        state.initial_index_done = true;
        state.initial_sync_done = true;
        state.history_done = true;
        state.last_success_at = now_ts();
        state.status = "idle".into();
    }
    // 本地已有全部邮件（例如旧版留下的数据）时，可能没有 index 队列，
    // 统一走一次完成度检查。
    finalize_initial_state(store, folder, &mut state)?;
    store.upsert_sync_state(&state)?;
    Ok(out)
}

/// 根据持久队列判断首次索引/全量是否完成，并维护 status/last_success。
fn finalize_initial_state(
    store: &EmailStore,
    folder: &EmailFolder,
    state: &mut SyncState,
) -> Result<(), String> {
    if state.initial_high_uid == 0 {
        return Ok(());
    }
    let validity = state.uid_validity;
    if !state.initial_index_done {
        let pending_index = store.sync_queue_stage_count(
            &folder.account_id,
            &folder.path,
            validity,
            "index",
        )?;
        if pending_index == 0 {
            state.initial_index_done = true;
        }
    }
    if state.initial_index_done && !state.initial_sync_done {
        let pending = store.sync_queue_count(&folder.account_id, &folder.path, validity)?;
        if pending == 0 {
            state.initial_sync_done = true;
            state.history_done = true;
            state.last_success_at = now_ts();
            state.consecutive_failures = 0;
            state.next_retry_at = 0;
            state.status = "idle".into();
            state.last_error.clear();
        }
    }
    Ok(())
}

/// 返回 true 表示该 UID 已达到最大尝试次数并被移入 failed。
fn fail_queue_item(
    store: &EmailStore,
    folder: &EmailFolder,
    validity: u32,
    uid: u32,
    stage: &str,
    attempts: u32,
) -> bool {
    let attempts = attempts.saturating_add(1);
    if attempts >= MAX_QUEUE_ATTEMPTS {
        if let Err(e) = store.park_sync_queue_item(
            &folder.account_id,
            &folder.path,
            validity,
            uid,
            stage,
            attempts,
        ) {
            log::warn!("[email] 隔离失败 UID 失败 uid={}: {}", uid, e);
            return false;
        }
        log::warn!(
            "[email] UID {} 连续失败 {} 次，已跳过该邮件（不再阻塞首次同步）",
            uid,
            attempts
        );
        return true;
    }
    let next = now_ts() + retry_backoff_secs(attempts);
    if let Err(e) = store.fail_sync_queue_item(
        &folder.account_id,
        &folder.path,
        validity,
        uid,
        stage,
        attempts,
        next,
    ) {
        log::warn!("[email] 更新失败队列项失败 uid={}: {}", uid, e);
    }
    false
}

/// 消费当前文件夹的持久队列（按阶段优先级）。
///
/// `allowed_stages`: None = 全部阶段（首次全量）；Some(&["full"]) = Delta。
/// 每批完成后提交检查点，失败 UID 保留在队列并安排退避重试。
pub async fn process_queue(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
    allowed_stages: Option<&[&str]>,
    max_batches: u32,
) -> Result<FolderSyncOutcome, String> {
    let mut out = FolderSyncOutcome::default();
    let state = match store.sync_state(&folder.account_id, &folder.path)? {
        Some(s) => s,
        None => return Ok(out),
    };
    let network_retry_at = now_ts()
        + retry_backoff_secs(state.consecutive_failures.saturating_add(1));
    let validity = state.uid_validity;
    if validity == 0 {
        return Ok(out);
    }
    let pre_due = store.due_sync_queue(&folder.account_id, &folder.path, validity, 1)?;
    if pre_due.is_empty() {
        return Ok(out);
    }
    if let Some(allowed) = allowed_stages {
        // 队列按 full > index > body 排序；若最高优先级阶段都不在允许列表，本次没有可做工作。
        if !allowed.iter().any(|stage| *stage == pre_due[0].stage) {
            return Ok(out);
        }
    }

    let status = match locked_select(conn, folder).await {
        Ok(s) => s,
        Err(e) => {
            let _ = store.defer_due_sync_queue(
                &folder.account_id,
                &folder.path,
                validity,
                network_retry_at,
            );
            return Err(e);
        }
    };
    if status.uid_validity > 0 && status.uid_validity != validity {
        let removed = store.reset_folder_for_uidvalidity(
            &folder.account_id,
            &folder.path,
            &folder.id,
        )?;
        log::warn!(
            "[email] UIDVALIDITY 在同步中变化 {}: {} -> {}，已清理旧映射 {} 封并回到初始重建",
            folder.path,
            validity,
            status.uid_validity,
            removed
        );
        return Err(format!(
            "UIDVALIDITY changed during sync: {} -> {}（已重置，等待重新发现）",
            validity, status.uid_validity
        ));
    }

    let mut batches = 0u32;
    let mut parked_total = 0u32;
    while batches < max_batches {
        let mut items = store.due_sync_queue(
            &folder.account_id,
            &folder.path,
            validity,
            INITIAL_INDEX_BATCH as u32,
        )?;
        if items.is_empty() {
            break;
        }
        if let Some(allowed) = allowed_stages {
            items.retain(|item| allowed.iter().any(|stage| *stage == item.stage));
            if items.is_empty() {
                break;
            }
        }
        let stage = items[0].stage.clone();
        items.retain(|item| item.stage == stage);
        let limit = match stage.as_str() {
            "index" => INITIAL_INDEX_BATCH,
            "body" => INITIAL_BODY_BATCH,
            _ => DELTA_FULL_BATCH,
        };
        items.truncate(limit);
        let mut uids: Vec<u32> = items.iter().map(|item| item.uid).collect();
        let attempts_by_uid: std::collections::HashMap<u32, u32> = items
            .iter()
            .map(|item| (item.uid, item.attempts))
            .collect();

        // 正文/完整邮件按 RFC822.SIZE 做字节预算，避免大附件邮件造成内存峰值。
        if stage != "index" && uids.len() > 1 {
            let sizes = match locked_fetch_sizes(conn, folder, &uids).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = store.defer_sync_queue_items(
                        &folder.account_id,
                        &folder.path,
                        validity,
                        &uids,
                        network_retry_at,
                    );
                    return Err(e);
                }
            };
            let size_map: std::collections::HashMap<u32, u64> = sizes
                .into_iter()
                .map(|(uid, size)| (uid, size as u64))
                .collect();
            let mut selected: Vec<u32> = Vec::new();
            let mut total_bytes = 0u64;
            for uid in &uids {
                let size = size_map.get(uid).copied().unwrap_or(0);
                if !selected.is_empty() && total_bytes.saturating_add(size) > MAX_FULL_BATCH_BYTES {
                    break;
                }
                total_bytes = total_bytes.saturating_add(size);
                selected.push(*uid);
            }
            if !selected.is_empty() {
                uids = selected;
            }
        }

        let fetched = match locked_fetch(conn, folder, &uids, stage == "index").await {
            Ok(f) => f,
            Err(e) => {
                let _ = store.defer_sync_queue_items(
                    &folder.account_id,
                    &folder.path,
                    validity,
                    &uids,
                    network_retry_at,
                );
                return Err(e);
            }
        };
        let fetched_uids: HashSet<u32> = fetched.iter().map(|item| item.uid).collect();

        // FETCH 未返回的 UID 不直接判定为服务器已删除：按失败重试，达到上限后隔离。
        // 这样可避免服务器部分响应/临时异常导致永久漏掉一封邮件。
        let missing: Vec<u32> = uids
            .iter()
            .copied()
            .filter(|uid| !fetched_uids.contains(uid))
            .collect();
        if !missing.is_empty() {
            for uid in &missing {
                let attempts = attempts_by_uid.get(uid).copied().unwrap_or(0);
                out.failures += 1;
                if fail_queue_item(store, folder, validity, *uid, &stage, attempts) {
                    parked_total += 1;
                }
            }
            log::debug!("[email] FETCH 未返回 UID {} 个，按失败退避重试", missing.len());
        }

        let mut success_full: Vec<u32> = Vec::new();
        let mut index_batch: Vec<EmailSummary> = Vec::new();
        let mut index_success_uids: Vec<u32> = Vec::new();
        let mut full_batch: Vec<(u32, ParsedMessage)> = Vec::new();
        for raw in &fetched {
            if stage == "index" {
                let provider = conn.provider_clone();
                let folder_owned = folder.clone();
                let raw_owned = raw.clone();
                let parsed = tokio::task::spawn_blocking(move || {
                    provider.parse_index_summary(
                        &folder_owned,
                        raw_owned.uid,
                        &raw_owned.raw,
                        &raw_owned.flags,
                    )
                })
                .await
                .unwrap_or_else(|e| Err(format!("解析任务失败: {}", e)));
                match parsed {
                    Ok(summary) => {
                        index_batch.push(summary);
                        index_success_uids.push(raw.uid);
                    }
                    Err(e) => {
                        log::warn!("[email] 解析邮件头失败 uid={}: {}", raw.uid, e);
                        out.failures += 1;
                        let attempts = attempts_by_uid.get(&raw.uid).copied().unwrap_or(0);
                        if fail_queue_item(store, folder, validity, raw.uid, &stage, attempts) {
                            parked_total += 1;
                        }
                    }
                }
            } else {
                let provider = conn.provider_clone();
                let folder_owned = folder.clone();
                let raw_owned = raw.clone();
                // MIME 解析/附件文本提取属于 CPU/阻塞操作，放入 Tokio blocking 解析池，
                // 主异步线程只做协议与很短的事务提交。
                let parsed = tokio::task::spawn_blocking(move || {
                    provider.parse_full_message(
                        &folder_owned,
                        raw_owned.uid,
                        &raw_owned.raw,
                        &raw_owned.flags,
                    )
                })
                .await
                .unwrap_or_else(|e| Err(format!("解析任务失败: {}", e)));
                match parsed {
                    Ok(message) => {
                        full_batch.push((raw.uid, message));
                    }
                    Err(e) => {
                        log::warn!("[email] 解析完整邮件失败 uid={}: {}", raw.uid, e);
                        out.failures += 1;
                        let attempts = attempts_by_uid.get(&raw.uid).copied().unwrap_or(0);
                        if fail_queue_item(store, folder, validity, raw.uid, &stage, attempts) {
                            parked_total += 1;
                        }
                    }
                }
            }
        }
        // 同一批次所有解析结果在一个 SQLite 事务内写入。
        if !index_batch.is_empty() {
            out.indexed += store.upsert_message_index_batch(&index_batch)?;
            for uid in &index_success_uids {
                store.advance_sync_queue_stage(
                    &folder.account_id,
                    &folder.path,
                    validity,
                    *uid,
                    "body",
                )?;
            }
        }
        if !full_batch.is_empty() {
            let items: Vec<MessageBatchItem<'_>> = full_batch
                .iter()
                .map(|(_, message)| MessageBatchItem {
                    summary: &message.summary,
                    cc: &message.cc,
                    body_text: &message.body_text,
                    body_html: &message.body_html,
                    attachments: &message.attachments,
                    local_only: false,
                })
                .collect();
            store.upsert_messages_batch(&items)?;
            for (uid, message) in &full_batch {
                out.messages += 1;
                out.attachments += message.attachments.len() as u32;
                success_full.push(*uid);
            }
        }
        if !success_full.is_empty() {
            store.complete_sync_queue_items(
                &folder.account_id,
                &folder.path,
                validity,
                &success_full,
            )?;
        }

        // 每批结束刷新完成度与计数。
        if let Some(mut latest) = store.sync_state(&folder.account_id, &folder.path)? {
            finalize_initial_state(store, folder, &mut latest)?;
            if parked_total > 0 {
                latest.last_error = format!("{} 封邮件处理失败，已跳过并保留队列记录", parked_total);
            }
            store.upsert_sync_state(&latest)?;
        }
        store.update_folder_counts(&folder.id)?;
        out.more = !store
            .due_sync_queue(&folder.account_id, &folder.path, validity, 1)?
            .is_empty();
        batches += 1;
    }

    Ok(out)
}

/// 首次全量工作的一步：发现全集（仅一次）+ 消费队列（index/body）。
pub async fn initial_step(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
    max_batches: u32,
) -> Result<FolderSyncOutcome, String> {
    // 已有初始发现标记时不再每次都 SELECT：失败退避期间 worker 反复调用时也不会造成网络风暴。
    let need_discover = match store.sync_state(&folder.account_id, &folder.path)? {
        None => true,
        Some(s) => s.uid_validity == 0 || s.initial_high_uid == 0,
    };
    let mut out = if need_discover {
        discover_initial(conn, folder, store).await?
    } else {
        FolderSyncOutcome::default()
    };
    if let Some(state) = store.sync_state(&folder.account_id, &folder.path)? {
        if state.initial_sync_done {
            let mut s = state;
            s.status = "idle".into();
            store.upsert_sync_state(&s)?;
            return Ok(out);
        }
        if state.initial_high_uid == 0 || state.uid_validity == 0 {
            return Ok(out);
        }
        if store
            .due_sync_queue(&folder.account_id, &folder.path, state.uid_validity, 1)?
            .is_empty()
        {
            let mut s = state;
            finalize_initial_state(store, folder, &mut s)?;
            if s.status == "syncing" {
                s.status = "idle".into();
            }
            store.upsert_sync_state(&s)?;
            return Ok(out);
        }
    }
    let queue_out = process_queue(conn, folder, store, None, max_batches).await?;
    out.merge(&queue_out);
    if let Some(mut latest) = store.sync_state(&folder.account_id, &folder.path)? {
        finalize_initial_state(store, folder, &mut latest)?;
        if latest.status == "syncing" {
            latest.status = "idle".into();
        }
        store.upsert_sync_state(&latest)?;
    }
    Ok(out)
}

/// 新增邮件增量：只检查 UIDNEXT 之后的新 UID 并入队 `full` 阶段。
/// 不执行历史补齐、不执行全量 UID 搜索，不重新 LIST 文件夹。
pub async fn sync_delta(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
    max_batches: u32,
) -> Result<FolderSyncOutcome, String> {
    let mut out = FolderSyncOutcome::default();
    let status = locked_select(conn, folder).await?;
    let mut state = match store.sync_state(&folder.account_id, &folder.path)? {
        Some(s) => s,
        None => {
            // 还没有任何检查点（新账号）：走首次全量的发现步骤；本次不阻塞在全量上。
            return discover_initial(conn, folder, store).await;
        }
    };
    if state.uid_validity != 0
        && status.uid_validity != 0
        && state.uid_validity != status.uid_validity
    {
        // 交给初始重建流程处理（清理旧映射/队列并重新发现）。
        return discover_initial(conn, folder, store).await;
    }

    if state.initial_high_uid == 0 {
        // 首次索引发现还没做；先做发现，不在这里拉历史正文。
        return discover_initial(conn, folder, store).await;
    }

    // IDLE/定时增量收到 EXPUNGE 通知时，服务器 EXISTS 会下降；不必等 30 分钟兜底核对。
    if state.initial_sync_done {
        let local_count = store.folder_message_count(&folder.id)?;
        if status.exists < local_count {
            if let Ok(rec) = reconcile_folder(conn, folder, store, true, false).await {
                out.removed += rec.removed;
            }
        }
    }

    // 不依赖服务器一定返回 UIDNEXT：163 等部分服务器可能不返回/返回 0。
    // 有水位从水位开始，否则从初始全量发现的最大 UID 之后开始；每次触发都做一次轻量 UID SEARCH。
    let start = if state.uid_next > 0 {
        state.uid_next
    } else {
        state.initial_high_uid.max(1)
    };
    let mut uids = locked_search(conn, folder, &format!("UID {}:*", start))
        .await?
        .into_iter()
        .filter(|uid| *uid >= start)
        .collect::<Vec<_>>();
    let found_max = uids.iter().copied().max();
    let local: HashSet<u32> = store.folder_uids(&folder.id)?.into_iter().collect();
    uids.retain(|uid| !local.contains(uid));
    uids.sort_unstable();
    uids.dedup();
    if !uids.is_empty() {
        out.queued += store.enqueue_sync_uids(
            &folder.account_id,
            &folder.path,
            state.uid_validity,
            &uids,
            "full",
            "delta",
        )? as u32;
    }
   
    let next_watermark = status
        .uid_next
        .max(found_max.map(|uid| uid.saturating_add(1)).unwrap_or(0));
    if next_watermark > state.uid_next {
        state.uid_next = next_watermark;
        state.last_sync_at = now_ts();
        state.status = "syncing".into();
        store.upsert_sync_state(&state)?;
    }

    let queue_out = process_queue(conn, folder, store, Some(&["full"]), max_batches).await?;
    // Delta 的 full 队列项都来自新增 UID，这里的正文入库数量即新邮件数。
    out.new_mail = queue_out.messages;
    out.merge(&queue_out);

    if let Some(mut latest) = store.sync_state(&folder.account_id, &folder.path)? {
        latest.last_sync_at = now_ts();
        if latest.initial_sync_done {
            // 同步最近 200 封 FLAGS：IDLE 的 FETCH 标志变化可秒级反映；完整核对仍由 30 分钟后台任务负责。
            if now_ts() - latest.last_flags_at >= 2 {
                let mut recent = store.folder_uids(&folder.id)?;
                if recent.len() > 200 {
                    recent = recent[recent.len() - 200..].to_vec();
                }
                for chunk in recent.chunks(200) {
                    match locked_fetch_flags(conn, folder, chunk).await {
                        Ok(flags) => {
                            for (uid, flags) in flags {
                                if store.upsert_flags_by_uid(&folder.id, uid, &flags)? {
                                    out.flags_updated += 1;
                                }
                            }
                        }
                        Err(e) => {
                            log::debug!("[email] 最近 FLAGS 同步失败（留给后台核对）: {}", e);
                            break;
                        }
                    }
                }
                latest.last_flags_at = now_ts();
                store.update_folder_counts(&folder.id)?;
            }
            latest.last_success_at = now_ts();
            latest.status = "idle".into();
            latest.consecutive_failures = 0;
            latest.next_retry_at = 0;
            latest.last_error.clear();
        }
        store.upsert_sync_state(&latest)?;
    }
    Ok(out)
}

/// 低频后台核对：删除（完整 UID 集合比对）与 FLAGS 合并。
///
/// 不进入用户点击同步关键路径；只在首次全量完成后运行。
pub async fn reconcile_folder(
    conn: &mut ImapSyncSession,
    folder: &EmailFolder,
    store: &EmailStore,
    do_deletions: bool,
    do_flags: bool,
) -> Result<FolderSyncOutcome, String> {
    let mut out = FolderSyncOutcome::default();
    let status = locked_select(conn, folder).await?;
    let mut state = match store.sync_state(&folder.account_id, &folder.path)? {
        Some(s) => s,
        None => return Ok(out),
    };
    if state.uid_validity == 0
        || (status.uid_validity > 0 && status.uid_validity != state.uid_validity)
    {
        return Ok(out);
    }
    if !state.initial_sync_done {
        return Ok(out);
    }

    if do_deletions {
        let server_uids: HashSet<u32> = locked_search(conn, folder, "ALL")
            .await?
            .into_iter()
            .collect();
        let local_uids = store.folder_uids(&folder.id)?;
        let gone: Vec<u32> = local_uids
            .iter()
            .copied()
            .filter(|uid| !server_uids.contains(uid))
            .collect();
        if !gone.is_empty() {
            out.removed += store.delete_messages_by_uids(&folder.id, &gone)?;
        }
        state.last_reconcile_at = now_ts();
    }

    if do_flags {
        let uids = store.folder_uids(&folder.id)?;
        for chunk in uids.chunks(500) {
            let flags = locked_fetch_flags(conn, folder, chunk).await?;
            for (uid, flags) in flags {
                if store.upsert_flags_by_uid(&folder.id, uid, &flags)? {
                    out.flags_updated += 1;
                }
            }
        }
        state.last_flags_at = now_ts();
    }

    state.last_sync_at = now_ts();
    state.status = "idle".into();
    store.upsert_sync_state(&state)?;
    store.update_folder_counts(&folder.id)?;
    Ok(out)
}

/// 记录同步失败状态（worker 捕获错误后调用，确保 UI/诊断可观测且退避可计算）。
pub fn record_failure(store: &EmailStore, account_id: &str, folder_path: &str, err: &str) -> i64 {
    let mut state = store
        .sync_state(account_id, folder_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    state.account_id = account_id.to_string();
    state.folder_path = folder_path.to_string();
    state.consecutive_failures = state.consecutive_failures.saturating_add(1);
    state.next_retry_at = now_ts() + retry_backoff_secs(state.consecutive_failures);
    state.status = "error".into();
    state.last_error = err.to_string();
    state.last_sync_at = now_ts();
    let _ = store.upsert_sync_state(&state);
    state.next_retry_at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::email::store::EmailStore;

    #[test]
    fn inbox_syncs_first() {
        assert!(role_priority("inbox") < role_priority("sent"));
        assert!(role_priority("sent") < role_priority("trash"));
        assert_eq!(role_priority("custom"), 6);
    }

    #[test]
    fn unified_account_retry_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = EmailStore::open(&dir.path().join("email.db")).unwrap();
        let (wait1, paused1) = record_account_failure(&store, "acc", "connection timeout");
        assert_eq!((wait1, paused1), (5, false));
        let (wait2, paused2) = record_account_failure(&store, "acc", "connection timeout");
        assert_eq!((wait2, paused2), (10, false));
        // 网络错误后首次认证失败：短退避 30 秒；再次认证失败：暂停自动重试。
        let (wait3, paused3) = record_account_failure(&store, "acc", "IMAP 登录失败: authentication failed");
        assert_eq!((wait3, paused3), (30, false));
        let (wait4, paused4) = record_account_failure(&store, "acc", "IMAP 登录失败: authentication failed");
        assert_eq!((wait4, paused4), (0, true));
        assert!(is_auth_error("IMAP 登录失败"));
        assert!(!is_auth_error("connection reset"));
        assert!(is_nonexistent_mailbox(
            "选择文件夹失败: no response: info: Some(\"[NONEXISTENT] Unknown Mailbox: &kc2JgQ-\")"
        ));
        assert!(is_nonexistent_mailbox("Unknown Mailbox: [Gmail]/Foo"));
        assert!(!is_nonexistent_mailbox("选择文件夹超时"));
        clear_account_failure(&store, "acc").unwrap();
        let state = store.sync_state("acc", "").unwrap().unwrap();
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(state.next_retry_at, 0);
        assert_eq!(state.status, "idle");
    }
}
