//! 邮件相关 Tauri 命令（P0）。

use std::sync::Arc;

use serde::Deserialize;

use tauri::State;

use crate::core::email::{
    self, AddAccountRequest, AttachmentInput, BatchFailure, BatchResult, EmailAccount, EmailDetail,
    EmailFolder, EmailStore, EmailSummary, FlagRequest, ImapSmtpProvider, ListQuery, SendOutcome,
    SendRequest, SyncResult,
};

fn store(state: &State<'_, crate::AppState>) -> Arc<EmailStore> {
    Arc::clone(&state.email_store)
}

fn data_dir(store: &EmailStore) -> std::path::PathBuf {
    store
        .db_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

async fn provider_for(
    state: &State<'_, crate::AppState>,
    account_id: &str,
) -> Result<ImapSmtpProvider, String> {
    let account = store(state)
        .account(account_id)?
        .ok_or_else(|| format!("邮件账号不存在: {}", account_id))?;
    let password = email::load_password(account_id)?;
    Ok(ImapSmtpProvider::new(account, password, data_dir(&store(state))))
}

/// 是否 Gmail 邮箱（googlemail.com 为历史别名）。
fn is_gmail_account(email: &str) -> bool {
    let e = email.trim().to_ascii_lowercase();
    e.ends_with("@gmail.com") || e.ends_with("@googlemail.com")
}

/// 当前版本明确支持的邮箱服务商：163、Gmail、QQ（含其官方别名域名）。
fn is_supported_mailbox_email(email: &str) -> bool {
    let domain = email
        .trim()
        .rsplit('@')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    domain == "gmail.com"
        || domain == "googlemail.com"
        || domain == "163.com"
        || domain.ends_with(".163.com")
        || domain == "qq.com"
        || domain.ends_with(".qq.com")
        || domain == "foxmail.com"
}

/// 把服务商原始错误翻译成可操作的中文提示（目前主要覆盖 Gmail 认证）。
fn friendly_mail_error(email: &str, err: String) -> String {
    let lower = err.to_ascii_lowercase();
    if is_gmail_account(email) {
        if lower.contains("authentication")
            || lower.contains("invalid credentials")
            || lower.contains("login failed")
            || lower.contains("auth failed")
            || lower.contains("401")
        {
            return format!(
                "Gmail 认证失败：Google 已停用普通密码登录。请开启两步验证，生成 16 位「应用专用密码」，\
                 并在 Gmail 设置中启用 IMAP，再用该应用专用密码登录。原始错误：{}",
                err
            );
        }
        if lower.contains("imap") && (lower.contains("disabled") || lower.contains("not enabled")) {
            return format!(
                "Gmail 未启用 IMAP：请到 Gmail「设置 → 转发和 POP/IMAP」启用 IMAP 后重试。原始错误：{}",
                err
            );
        }
    }
    err
}

#[tauri::command]
pub fn email_accounts_list(state: State<'_, crate::AppState>) -> Result<Vec<EmailAccount>, String> {
    store(&state).accounts()
}

#[tauri::command]
pub async fn email_account_test(req: AddAccountRequest) -> Result<(), String> {
    if !is_supported_mailbox_email(&req.email) {
        return Err("当前仅支持 163 邮箱、Gmail、QQ 邮箱".to_string());
    }
    let email = req.email.clone();
    let account = req.clone().into_account();
    let provider = ImapSmtpProvider::new(
        account,
        req.password,
        std::env::temp_dir().join("mdgo-mail-test"),
    );
    provider
        .test()
        .await
        .map_err(|e| friendly_mail_error(&email, e))
}

#[tauri::command]
pub async fn email_account_add(
    state: State<'_, crate::AppState>,
    req: AddAccountRequest,
) -> Result<EmailAccount, String> {
    if !is_supported_mailbox_email(&req.email) {
        return Err("当前仅支持 163 邮箱、Gmail、QQ 邮箱".to_string());
    }
    // 单账号模式：已有账号时直接拒绝，且在连接测试前检查，避免无谓的外部连接。
    if !store(&state).accounts()?.is_empty() {
        return Err("当前仅支持一个邮箱账号，请先移除现有账号后再添加".to_string());
    }
    let account = req.clone().into_account();
    let provider = ImapSmtpProvider::new(
        account.clone(),
        req.password.clone(),
        data_dir(&store(&state)),
    );
    provider
        .test()
        .await
        .map_err(|e| friendly_mail_error(&req.email, e))?;
    email::save_password(&account.id, &req.password)?;
    if let Err(e) = store(&state).add_account(&account) {
        let _ = email::delete_password(&account.id);
        return Err(e);
    }
    // 新账号立即启动后台同步（首次全量：索引先行 + 正文后台补齐）。
    if let Err(e) = state.email_sync.ensure_account(&account.id) {
        log::warn!("[email] 启动新账号后台同步失败: {}", e);
    }
    Ok(account)
}

#[tauri::command]
pub fn email_account_remove(
    state: State<'_, crate::AppState>,
    account_id: String,
) -> Result<(), String> {
    let local = store(&state);
    // 必须先校验账号真实存在且 id 字符安全，避免未校验路径拼接导致目录穿越删除。
    if local.account(&account_id)?.is_none() {
        return Err("邮件账号不存在".to_string());
    }
    if account_id.is_empty()
        || !account_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("非法邮件账号 ID".to_string());
    }
    state.email_sync.remove_account(&account_id);
    if let Err(e) = email::delete_password(&account_id) {
        log::warn!("[email] 删除邮箱凭据失败: {}", e);
    }
    let attachments_root = data_dir(&local).join("attachments");
    let attachments = attachments_root.join(&account_id);
    if attachments.exists() {
        let root_real = std::fs::canonicalize(&attachments_root).ok();
        let target_real = std::fs::canonicalize(&attachments).ok();
        let safe = matches!(
            (root_real, target_real),
            (Some(root), Some(target)) if target.starts_with(&root)
        );
        if safe {
            let _ = std::fs::remove_dir_all(&attachments);
        } else {
            log::warn!("[email] 跳过不安全的附件目录删除: {}", attachments.display());
        }
    }
    local.remove_account(&account_id)
}

#[tauri::command]
pub fn email_folders(
    state: State<'_, crate::AppState>,
    account_id: String,
) -> Result<Vec<EmailFolder>, String> {
    store(&state).folders(&account_id)
}

/// 兼容旧前端：触发一次新增增量（只拉新增，不触发首次全量补齐），并等待本轮结果。
#[tauri::command]
pub async fn email_sync(
    state: State<'_, crate::AppState>,
    account_id: String,
) -> Result<SyncResult, String> {
    state.email_sync.sync_and_wait(&account_id, None).await
}

/// 只同步单个文件夹（只新增；用于兼容旧调用/手动刷新单个文件夹）。
#[tauri::command]
pub async fn email_sync_folder(
    state: State<'_, crate::AppState>,
    account_id: String,
    folder_id: String,
) -> Result<SyncResult, String> {
    let folder = store(&state)
        .folder(&folder_id)?
        .ok_or_else(|| "文件夹不存在".to_string())?;
    state
        .email_sync
        .sync_and_wait(&account_id, Some(folder.path))
        .await
}

/// 非阻塞触发新增增量：立即返回，完成情况通过 `email://sync-state` / `email://changed` 推送。
#[tauri::command]
pub async fn email_sync_request(
    state: State<'_, crate::AppState>,
    account_id: String,
    folder_id: Option<String>,
) -> Result<bool, String> {
    let folder_path = match folder_id {
        Some(fid) => Some(
            store(&state)
                .folder(&fid)?
                .ok_or_else(|| "文件夹不存在".to_string())?
                .path,
        ),
        None => None,
    };
    state
        .email_sync
        .trigger_delta(&account_id, folder_path)
        .await?;
    Ok(true)
}

/// 返回账号各文件夹的同步检查点（供 UI 诊断/展示）。
#[tauri::command]
pub fn email_sync_state(
    state: State<'_, crate::AppState>,
    account_id: String,
    folder_path: Option<String>,
) -> Result<Vec<crate::core::email::SyncState>, String> {
    let local = store(&state);
    let folders = local.folders(&account_id)?;
    let mut out = Vec::new();
    for folder in folders {
        if let Some(path) = folder_path.as_deref() {
            if folder.path != path {
                continue;
            }
        }
        if let Some(state) = local.sync_state(&account_id, &folder.path)? {
            out.push(state);
        }
    }
    Ok(out)
}

#[tauri::command]
pub fn email_messages(
    state: State<'_, crate::AppState>,
    query: ListQuery,
) -> Result<Vec<EmailSummary>, String> {
    store(&state).list_messages(&query)
}

#[tauri::command]
pub fn email_message(
    state: State<'_, crate::AppState>,
    message_id: String,
) -> Result<Option<EmailDetail>, String> {
    store(&state).message(&message_id)
}

/// 统一的标志变更：本地立即生效，远端失败进入待同步队列。
async fn apply_flag_change(
    state: &State<'_, crate::AppState>,
    account_id: &str,
    message_id: &str,
    seen: Option<bool>,
    starred: Option<bool>,
) -> Result<(), String> {
    let local = store(state);
    let detail = local
        .message(message_id)?
        .ok_or_else(|| "邮件不存在".to_string())?;
    let folder = local
        .folder(&detail.summary.folder_id)?
        .ok_or_else(|| "邮件文件夹不存在".to_string())?;
    let mut flags = detail.summary.flags.clone();
    if let Some(seen) = seen {
        flags.retain(|f| f != "\\Seen");
        if seen {
            flags.push("\\Seen".into());
        }
    }
    if let Some(starred) = starred {
        flags.retain(|f| f != "\\Flagged");
        if starred {
            flags.push("\\Flagged".into());
        }
    }
    local.set_flags(message_id, &flags)?;
    local.update_folder_counts(&detail.summary.folder_id)?;

    // 本地创建的行（草稿 / 已发送副本）没有服务器 UID，无法推送，直接完成。
    if local.is_local_only(message_id).unwrap_or(false) {
        return Ok(());
    }

    match provider_for(state, account_id).await {
        Ok(provider) => {
            match provider
                .set_flags(&folder.path, detail.summary.uid, seen, starred)
                .await
            {
                Ok(()) => {
                    let _ = local.clear_flag_op(message_id);
                }
                Err(e) => {
                    log::warn!("[email] 远程更新标志失败，加入待同步队列: {}", e);
                    local.enqueue_flag_op(message_id, seen, starred)?;
                }
            }
        }
        Err(e) => {
            log::warn!("[email] 无法连接服务器，标志变更待下次同步: {}", e);
            local.enqueue_flag_op(message_id, seen, starred)?;
        }
    }
    Ok(())
}

/// 本地行"彻底删除"：服务器上可能仍存在副本（例如刚移动、尚未回填 UID），
/// 先按 Message-ID 定位并删除，再删本地，避免下次同步又拉回来。
async fn delete_local_row_with_server_lookup(
    state: &State<'_, crate::AppState>,
    account_id: &str,
    message_id: &str,
    detail: &EmailDetail,
) -> Result<(), String> {
    let local = store(state);
    if !detail.summary.message_id.trim().is_empty() {
        if let Ok(Some(folder)) = local.folder(&detail.summary.folder_id) {
            if let Ok(provider) = provider_for(state, account_id).await {
                if let Ok(Some(uid)) = provider
                    .find_uid_by_message_id(&folder.path, &detail.summary.message_id)
                    .await
                {
                    let _ = provider.delete_message(&folder.path, uid).await;
                }
            }
        }
    }
    local.delete_message(message_id)?;
    local.update_folder_counts(&detail.summary.folder_id)?;
    Ok(())
}

async fn apply_move(
    state: &State<'_, crate::AppState>,
    account_id: &str,
    message_id: &str,
    target_folder_id: &str,
) -> Result<(), String> {
    let local = store(state);
    let detail = local
        .message(message_id)?
        .ok_or_else(|| "邮件不存在".to_string())?;
    let target = local
        .folder(target_folder_id)?
        .ok_or_else(|| "目标文件夹不存在".to_string())?;
    let source = local
        .folder(&detail.summary.folder_id)?
        .ok_or_else(|| "源文件夹不存在".to_string())?;
    if source.path == target.path {
        return Ok(());
    }

    // 本地创建的行没有服务器副本，只更新本地归属。
    if local.is_local_only(message_id).unwrap_or(false) {
        local.move_message(message_id, target_folder_id)?;
        local.update_folder_counts(&source.id)?;
        local.update_folder_counts(&target.id)?;
        return Ok(());
    }

    let provider = provider_for(state, account_id).await?;
    provider
        .move_message(&source.path, &target.path, detail.summary.uid)
        .await?;
    local.move_message(message_id, target_folder_id)?;
    // 立即按 Message-ID 回填目标 UID，避免"本地有行但服务器 UID 未知"的窗口期
    if !detail.summary.message_id.trim().is_empty() {
        if let Ok(Some(uid)) = provider
            .find_uid_by_message_id(&target.path, &detail.summary.message_id)
            .await
        {
            let _ = local.set_server_uid(message_id, uid);
        }
    }
    local.update_folder_counts(&source.id)?;
    local.update_folder_counts(&target.id)?;
    Ok(())
}

async fn apply_delete(
    state: &State<'_, crate::AppState>,
    account_id: &str,
    message_id: &str,
    to_trash: bool,
) -> Result<(), String> {
    let local = store(state);
    let detail = local
        .message(message_id)?
        .ok_or_else(|| "邮件不存在".to_string())?;
    let folders = local.folders(account_id)?;
    let trash = folders.iter().find(|f| f.role == "trash");
    let local_only = local.is_local_only(message_id).unwrap_or(false);
    let source = local
        .folder(&detail.summary.folder_id)?
        .ok_or_else(|| "源文件夹不存在".to_string())?;

    if to_trash {
        let Some(trash) = trash else {
            // 没有垃圾箱时绝不"只删本地"——否则下次同步会把它重新拉回来。
            return Err("该账号没有垃圾箱文件夹，无法移到垃圾箱；可改用彻底删除".to_string());
        };
        if local_only {
            local.move_message(message_id, &trash.id)?;
        } else {
            let provider = provider_for(state, account_id).await?;
            provider
                .move_message(&source.path, &trash.path, detail.summary.uid)
                .await?;
            local.move_message(message_id, &trash.id)?;
        }
        local.update_folder_counts(&source.id)?;
        local.update_folder_counts(&trash.id)?;
        return Ok(());
    }

    if local_only {
        return delete_local_row_with_server_lookup(state, account_id, message_id, &detail).await;
    }
    let provider = provider_for(state, account_id).await?;
    provider
        .delete_message(&source.path, detail.summary.uid)
        .await?;
    local.delete_message(message_id)?;
    local.update_folder_counts(&source.id)?;
    Ok(())
}

#[tauri::command]
pub async fn email_set_flags(
    state: State<'_, crate::AppState>,
    req: FlagRequest,
) -> Result<(), String> {
    apply_flag_change(&state, &req.account_id, &req.message_id, req.seen, req.starred).await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveRequest {
    pub account_id: String,
    pub message_id: String,
    pub target_folder_id: String,
}

/// 移动邮件到目标文件夹（先服务器后本地；服务器失败则本地不动，保证一致）。
#[tauri::command]
pub async fn email_move(
    state: State<'_, crate::AppState>,
    req: MoveRequest,
) -> Result<(), String> {
    apply_move(&state, &req.account_id, &req.message_id, &req.target_folder_id).await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRequest {
    pub account_id: String,
    pub message_id: String,
    /// true = 移入垃圾箱；false = 从服务器彻底删除
    pub to_trash: Option<bool>,
}

#[tauri::command]
pub async fn email_delete(
    state: State<'_, crate::AppState>,
    req: DeleteRequest,
) -> Result<(), String> {
    apply_delete(
        &state,
        &req.account_id,
        &req.message_id,
        req.to_trash.unwrap_or(true),
    )
    .await
}

const MARKER_COLORS: [&str; 5] = ["red", "orange", "green", "blue", "purple"];

/// 设置 / 清除邮件彩色标记（仅本地存储，不同步服务器）。
#[tauri::command]
pub fn email_set_marker(
    state: State<'_, crate::AppState>,
    message_id: String,
    marker: String,
) -> Result<(), String> {
    let marker = marker.trim().to_ascii_lowercase();
    if !marker.is_empty() && !MARKER_COLORS.contains(&marker.as_str()) {
        return Err("未知的标记颜色".to_string());
    }
    let local = store(&state);
    if local.message(&message_id)?.is_none() {
        return Err("邮件不存在".to_string());
    }
    local.set_marker(&message_id, &marker)?;
    Ok(())
}

/// 各标记颜色下的邮件数量（左侧「标记」栏）。
#[tauri::command]
pub fn email_marker_counts(
    state: State<'_, crate::AppState>,
    account_id: String,
) -> Result<Vec<crate::core::email::MarkerCount>, String> {
    Ok(store(&state)
        .marker_counts(&account_id)?
        .into_iter()
        .map(|(color, count)| crate::core::email::MarkerCount { color, count })
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRequest {
    pub account_id: String,
    pub message_ids: Vec<String>,
    /// seen | unseen | star | unstar | archive | trash | delete
    pub action: String,
    pub target_folder_id: Option<String>,
    /// action = "marker" 时的目标颜色（空串 = 清除标记）
    #[serde(default)]
    pub marker: Option<String>,
}

fn merged_flags(
    base: &[String],
    seen: Option<bool>,
    starred: Option<bool>,
) -> Vec<String> {
    let mut flags = base.to_vec();
    if let Some(seen) = seen {
        flags.retain(|f| f != "\\Seen");
        if seen {
            flags.push("\\Seen".into());
        }
    }
    if let Some(starred) = starred {
        flags.retain(|f| f != "\\Flagged");
        if starred {
            flags.push("\\Flagged".into());
        }
    }
    flags
}

/// 批量操作：按文件夹合并为少量 IMAP 命令，返回逐项结果。
#[tauri::command]
pub async fn email_batch(
    state: State<'_, crate::AppState>,
    req: BatchRequest,
) -> Result<BatchResult, String> {
    use std::collections::HashMap;

    let local = store(&state);

    // 批量标记：纯本地操作，不走 IMAP
    if req.action == "marker" {
        let marker = req
            .marker
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !marker.is_empty() && !MARKER_COLORS.contains(&marker.as_str()) {
            return Err("未知标记颜色".to_string());
        }
        let mut succeeded = Vec::new();
        let mut failed = Vec::new();
        for id in req.message_ids {
            match local.message(&id) {
                Ok(Some(_)) => match local.set_marker(&id, &marker) {
                    Ok(()) => succeeded.push(id),
                    Err(e) => failed.push(BatchFailure { id, error: e }),
                },
                Ok(None) => failed.push(BatchFailure {
                    id,
                    error: "邮件不存在".into(),
                }),
                Err(e) => failed.push(BatchFailure { id, error: e }),
            }
        }
        return Ok(BatchResult { succeeded, failed });
    }

    let folders = local.folders(&req.account_id)?;
    let mut succeeded: Vec<String> = Vec::new();
    let mut failed: Vec<BatchFailure> = Vec::new();

    // 目标文件夹（archive / trash / move）
    let target: Option<EmailFolder> = match req.action.as_str() {
        "archive" => folders.iter().find(|f| f.role == "archive").cloned(),
        "trash" => folders.iter().find(|f| f.role == "trash").cloned(),
        "move" => req
            .target_folder_id
            .as_deref()
            .and_then(|id| folders.iter().find(|f| f.id == id).cloned()),
        _ => None,
    };
    if matches!(req.action.as_str(), "archive" | "trash" | "move") && target.is_none() {
        let msg = match req.action.as_str() {
            "archive" => "没有归档文件夹",
            "trash" => "没有垃圾箱文件夹",
            _ => "目标文件夹不存在",
        };
        return Ok(BatchResult {
            succeeded: Vec::new(),
            failed: req
                .message_ids
                .into_iter()
                .map(|id| BatchFailure {
                    id,
                    error: msg.to_string(),
                })
                .collect(),
        });
    }

    /// 一条待处理的服务器邮件
    struct RemoteItem {
        id: String,
        uid: u32,
    }

    let mut local_items: Vec<String> = Vec::new();
    // folder_id -> (folder_path, items)
    let mut groups: HashMap<String, (String, Vec<RemoteItem>)> = HashMap::new();

    for id in req.message_ids {
        let Some(detail) = local.message(&id)? else {
            failed.push(BatchFailure {
                id,
                error: "邮件不存在".into(),
            });
            continue;
        };
        if local.is_local_only(&id).unwrap_or(false) {
            local_items.push(id);
            continue;
        }
        let Some(folder) = local.folder(&detail.summary.folder_id)? else {
            failed.push(BatchFailure {
                id,
                error: "文件夹不存在".into(),
            });
            continue;
        };
        groups
            .entry(folder.id.clone())
            .or_insert_with(|| (folder.path.clone(), Vec::new()))
            .1
            .push(RemoteItem {
                id,
                uid: detail.summary.uid,
            });
    }

    // ── 本地行：只更新本地（草稿 / 已发送副本没有服务器 UID） ──
    for id in local_items {
        if req.action == "delete" {
            let result = match local.message(&id) {
                Ok(Some(detail)) => {
                    delete_local_row_with_server_lookup(&state, &req.account_id, &id, &detail)
                        .await
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => succeeded.push(id),
                Err(e) => failed.push(BatchFailure { id, error: e }),
            }
            continue;
        }
        let result = match req.action.as_str() {
            "seen" | "unseen" | "star" | "unstar" => {
                let seen = match req.action.as_str() {
                    "seen" => Some(true),
                    "unseen" => Some(false),
                    _ => None,
                };
                let starred = match req.action.as_str() {
                    "star" => Some(true),
                    "unstar" => Some(false),
                    _ => None,
                };
                (|| -> Result<(), String> {
                    let detail = local.message(&id)?.ok_or_else(|| "邮件不存在".to_string())?;
                    let flags = merged_flags(&detail.summary.flags, seen, starred);
                    local.set_flags(&id, &flags)?;
                    local.update_folder_counts(&detail.summary.folder_id)?;
                    Ok(())
                })()
            }
            "archive" | "trash" | "move" => {
                let target = target.as_ref().expect("已在前面校验");
                (|| -> Result<(), String> {
                    local.move_message(&id, &target.id)?;
                    Ok(())
                })()
            }
            "delete" => local.delete_message(&id),
            other => Err(format!("未知批量操作: {other}")),
        };
        match result {
            Ok(()) => succeeded.push(id),
            Err(e) => failed.push(BatchFailure { id, error: e }),
        }
    }

    // ── 服务器行：按文件夹合并执行 ──
    if !groups.is_empty() {
        let provider = match provider_for(&state, &req.account_id).await {
            Ok(p) => Some(p),
            Err(e) => {
                log::warn!("[email] 批量操作无法连接服务器: {}", e);
                None
            }
        };
        for (folder_id, (folder_path, items)) in groups {
            let uids: Vec<u32> = items.iter().map(|i| i.uid).collect();
            let outcome: Result<(), String> = match (provider.as_ref(), req.action.as_str()) {
                (None, _) => Err("无法连接邮件服务器".to_string()),
                (Some(p), "seen") => p.set_flags_batch(&folder_path, &uids, Some(true), None).await,
                (Some(p), "unseen") => p.set_flags_batch(&folder_path, &uids, Some(false), None).await,
                (Some(p), "star") => p.set_flags_batch(&folder_path, &uids, None, Some(true)).await,
                (Some(p), "unstar") => p.set_flags_batch(&folder_path, &uids, None, Some(false)).await,
                (Some(p), "archive") | (Some(p), "trash") | (Some(p), "move") => {
                    let target = target.as_ref().expect("已在前面校验");
                    p.move_batch(&folder_path, &target.path, &uids).await
                }
                (Some(p), "delete") => p.delete_batch(&folder_path, &uids).await,
                (_, other) => Err(format!("未知批量操作: {other}")),
            };

            match outcome {
                Ok(()) => {
                    for item in items {
                        let applied = (|| -> Result<(), String> {
                            match req.action.as_str() {
                                "seen" | "unseen" | "star" | "unstar" => {
                                    let seen = match req.action.as_str() {
                                        "seen" => Some(true),
                                        "unseen" => Some(false),
                                        _ => None,
                                    };
                                    let starred = match req.action.as_str() {
                                        "star" => Some(true),
                                        "unstar" => Some(false),
                                        _ => None,
                                    };
                                    let detail = local
                                        .message(&item.id)?
                                        .ok_or_else(|| "邮件不存在".to_string())?;
                                    let flags = merged_flags(&detail.summary.flags, seen, starred);
                                    local.set_flags(&item.id, &flags)?;
                                    local.clear_flag_op(&item.id).ok();
                                }
                                "delete" => local.delete_message(&item.id)?,
                                _ => {
                                    let target = target.as_ref().expect("已在前面校验");
                                    local.move_message(&item.id, &target.id)?;
                                }
                            }
                            Ok(())
                        })();
                        match applied {
                            Ok(()) => succeeded.push(item.id),
                            Err(e) => failed.push(BatchFailure {
                                id: item.id,
                                error: e,
                            }),
                        }
                    }
                }
                Err(e) => {
                    // 整组失败：入待同步队列，下次同步重试
                    for item in items {
                        if matches!(req.action.as_str(), "seen" | "unseen" | "star" | "unstar") {
                            let seen = match req.action.as_str() {
                                "seen" => Some(true),
                                "unseen" => Some(false),
                                _ => None,
                            };
                            let starred = match req.action.as_str() {
                                "star" => Some(true),
                                "unstar" => Some(false),
                                _ => None,
                            };
                            let _ = local.enqueue_flag_op(&item.id, seen, starred);
                        }
                        failed.push(BatchFailure {
                            id: item.id,
                            error: e.clone(),
                        });
                    }
                }
            }
            let _ = folder_id;
        }
    }

    // 刷新受影响文件夹计数
    if let Ok(all) = local.folders(&req.account_id) {
        for folder in all {
            let _ = local.update_folder_counts(&folder.id);
        }
    }

    Ok(BatchResult { succeeded, failed })
}

/// 清空垃圾箱：服务器 EXPUNGE + 本地清理。
#[tauri::command]
pub async fn email_empty_trash(
    state: State<'_, crate::AppState>,
    account_id: String,
) -> Result<u32, String> {
    let local = store(&state);
    let folders = local.folders(&account_id)?;
    let trash = folders
        .iter()
        .find(|f| f.role == "trash")
        .ok_or_else(|| "没有垃圾箱文件夹".to_string())?;
    let provider = provider_for(&state, &account_id).await?;
    provider.delete_all_in_folder(&trash.path).await?;
    let removed = local.delete_all_in_folder(&trash.id)?;
    local.update_folder_counts(&trash.id)?;
    Ok(removed)
}

/// 仅重试"归档到服务器已发送"（绝不重新发送 SMTP）。
#[tauri::command]
pub async fn email_archive_sent(
    state: State<'_, crate::AppState>,
    account_id: String,
    message_id: String,
) -> Result<(), String> {
    use base64::Engine;
    let local = store(&state);
    if local
        .account(&account_id)?
        .map(|a| is_gmail_account(&a.email))
        .unwrap_or(false)
    {
        return Ok(()); // Gmail 自动保存到已发送，无需重复归档
    }
    let detail = local
        .message(&message_id)?
        .ok_or_else(|| "邮件不存在".to_string())?;
    let folders = local.folders(&account_id)?;
    let sent = folders
        .iter()
        .find(|f| f.role == "sent")
        .ok_or_else(|| "没有已发送文件夹".to_string())?;

    // 把本地已保存的附件读回来，保证归档副本与真正发出去的一致。
    let mut attachments = Vec::new();
    for att in &detail.attachments {
        let path = std::path::Path::new(&att.path);
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(path).map_err(|e| format!("读取附件失败: {}", e))?;
        if bytes.len() > 25 * 1024 * 1024 {
            continue;
        }
        attachments.push(AttachmentInput {
            filename: att.filename.clone(),
            mime: att.mime.clone(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }

    let req = SendRequest {
        account_id: account_id.clone(),
        to: detail
            .summary
            .to
            .iter()
            .map(|a| a.email.clone())
            .collect::<Vec<_>>()
            .join(", "),
        cc: detail
            .cc
            .iter()
            .map(|a| a.email.clone())
            .collect::<Vec<_>>()
            .join(", "),
        subject: detail.summary.subject.clone(),
        body: detail.body_text.clone(),
        body_html: detail.body_html.clone(),
        attachments,
        operation_id: None,
    };
    let mid = detail.summary.message_id.trim();
    let message_id_header = if mid.is_empty() { None } else { Some(mid) };
    let provider = provider_for(&state, &account_id).await?;
    let email = provider.build_message(&req, message_id_header)?;
    provider
        .append_message(&sent.path, &email.formatted(), Some("(\\Seen)"))
        .await?;
    if let Ok(Some(uid)) = provider
        .find_uid_by_message_id(&sent.path, mid)
        .await
    {
        local.set_server_uid(&message_id, uid)?;
    } else {
        local.mark_server_pushed(&message_id)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftRequest {
    pub account_id: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    /// 传入时更新同一份草稿（续写），否则新建
    pub draft_id: Option<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
    /// false = 自动保存：只落本地，不 APPEND 服务器（避免刷出大量服务器副本）
    #[serde(default)]
    pub push_server: Option<bool>,
}

/// 保存 / 更新草稿。
#[tauri::command]
pub async fn email_save_draft(
    _state: State<'_, crate::AppState>,
    req: DraftRequest,
) -> Result<String, String> {
    crate::core::email::save_draft_ext(
        &req.account_id,
        &req.to,
        &req.cc,
        &req.subject,
        &req.body,
        req.draft_id.as_deref(),
        &req.attachments,
        req.push_server.unwrap_or(true),
    )
    .await
}

fn parse_addresses(raw: &str) -> Vec<crate::core::email::EmailAddress> {
    raw.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| crate::core::email::EmailAddress {
            name: String::new(),
            email: s.to_string(),
        })
        .collect()
}

/// 本地记录"已发送"（附件落盘 + 入库）。失败不影响"邮件已发送"的结论。
fn record_sent(
    local: &EmailStore,
    req: &SendRequest,
    message_id_header: &str,
    sent: &EmailFolder,
) -> Result<String, String> {
    let account = local
        .account(&req.account_id)?
        .ok_or_else(|| "邮件账号不存在".to_string())?;
    let id = format!("{}:sent:{}", req.account_id, uuid::Uuid::new_v4());
    let attachment_meta =
        crate::core::email::persist_attachments(&req.account_id, &id, &req.attachments)?;
    let now = chrono::Utc::now().timestamp();
    let summary = EmailSummary {
        id: id.clone(),
        account_id: req.account_id.clone(),
        folder_id: sent.id.clone(),
        // 本地行：uid=0 由 store 分配高位本地 UID，不参与服务器 UID 核对
        uid: 0,
        message_id: message_id_header.to_string(),
        subject: req.subject.clone(),
        from: crate::core::email::EmailAddress {
            name: account.display_name,
            email: account.email,
        },
        to: parse_addresses(&req.to),
        date: now,
        flags: vec!["\\Seen".into()],
        snippet: req.body.chars().take(140).collect(),
        has_attachments: !attachment_meta.is_empty(),
        unread: false,
        starred: false,
        marker: String::new(),
    };
    local.upsert_message(
        &summary,
        &parse_addresses(&req.cc),
        &req.body,
        &req.body_html,
        &attachment_meta,
        true,
    )?;
    local.update_folder_counts(&sent.id)?;
    Ok(id)
}

/// 发送邮件：SMTP 成功、本地记录、服务器 Sent 归档是三个独立状态。
///
/// - SMTP 成功后**绝不重发**；
/// - 本地记录失败只降级（`local_saved=false`），不能让前端误以为没发出去；
/// - 归档失败只返回 `archived=false`，可用 `email_archive_sent` 单独重试。
#[tauri::command]
pub async fn email_send(
    state: State<'_, crate::AppState>,
    req: SendRequest,
) -> Result<SendOutcome, String> {
    // 附件体积上限（base64 解码后约 3/4）
    let raw_size: usize = req
        .attachments
        .iter()
        .map(|a| a.data_base64.len().saturating_mul(3) / 4)
        .sum();
    if raw_size > 25 * 1024 * 1024 {
        return Err("附件总大小超过 25 MB，请分批发送".to_string());
    }

    let provider = provider_for(&state, &req.account_id).await?;
    // 稳定 Message-ID：服务器副本与本地记录靠它去重/合并；
    // 系统路径（定时任务通知等）传入 operation_id 时跨重试复用同一 Message-ID。
    let message_id_header = match req
        .operation_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(op) => format!(
            "<{}@mdgo.local>",
            crate::core::interaction::stable_id_digest(op)
        ),
        None => format!("<{}@mdgo.local>", uuid::Uuid::new_v4()),
    };
    let email = provider.build_message(&req, Some(&message_id_header))?;
    let raw = email.formatted();

    // 1) SMTP 发送（此后绝不重发）
    provider.send_message(email).await.map_err(|e| {
        if e.uncertain {
            format!("发送结果未知（邮件可能已发出，请先到已发送/服务器确认，切勿直接重发）：{}", e.message)
        } else {
            e.message
        }
    })?;

    // 2) 本地 Sent 记录（失败降级，不改变"已发送"结论）
    let local = store(&state);
    let folders = local.folders(&req.account_id).unwrap_or_default();
    let sent = folders.iter().find(|f| f.role == "sent").cloned();
    let mut local_saved_id = String::new();
    let mut local_saved = false;
    match sent.as_ref() {
        Some(folder) => match record_sent(&local, &req, &message_id_header, folder) {
            Ok(id) => {
                local_saved_id = id;
                local_saved = true;
            }
            Err(e) => log::warn!("[email] 发送成功但本地记录失败: {}", e),
        },
        None => log::warn!("[email] 账号没有已发送文件夹，跳过本地记录"),
    }

    // 3) 服务器 Sent 归档
    // Gmail 在 SMTP 发送后会自动写入「已发送」，再 APPEND 会产生重复副本；本地记录仍然保留，
    // 后续同步会用 Message-ID 与服务器副本合并。
    // 此处已经在 SMTP 成功之后：本地账号读取失败只能降级为“无法判断是否 Gmail”，
    // 绝不能把错误向上传播而让调用方误以为邮件未发送。
    let gmail = match local.account(&req.account_id) {
        Ok(account) => account.map(|a| is_gmail_account(&a.email)).unwrap_or(false),
        Err(e) => {
            log::warn!("[email] 发送成功但读取本地账号失败（按非 Gmail 处理）: {}", e);
            false
        }
    };
    let (archived, archive_error) = if gmail {
        log::info!("[email] Gmail 账号跳过 APPEND，已发送由服务器自动保存");
        (true, None)
    } else {
        match sent.as_ref() {
        Some(folder) => match provider
            .append_message(&folder.path, &raw, Some("(\\Seen)"))
            .await
        {
            Ok(()) => {
                // 回填服务器 UID：已发送副本立即与服务器对齐，同步时不会重复插入
                if local_saved {
                    if let Ok(Some(uid)) = provider
                        .find_uid_by_message_id(&folder.path, &message_id_header)
                        .await
                    {
                        let _ = local.set_server_uid(&local_saved_id, uid);
                    }
                }
                (true, None)
            }
            Err(e) => {
                log::warn!("[email] 已发送邮件归档到服务器失败: {}", e);
                (false, Some(e))
            }
        },
        None => (false, Some("账号没有已发送文件夹".to_string())),
        }
    };

    Ok(SendOutcome {
        message_id: local_saved_id,
        local_saved,
        archived,
        archive_error,
    })
}

#[tauri::command]
pub fn email_attachment_open(
    state: State<'_, crate::AppState>,
    path: String,
) -> Result<(), String> {
    let root = store(&state)
        .db_path()
        .parent()
        .map(|p| p.join("attachments"))
        .ok_or_else(|| "附件目录不可用".to_string())?;
    let target = std::fs::canonicalize(&path).map_err(|_| "附件文件不存在".to_string())?;
    let root = std::fs::canonicalize(&root).map_err(|_| "附件目录不存在".to_string())?;
    if !target.starts_with(&root) {
        return Err("附件路径不在允许的目录内".to_string());
    }
    open::that(target).map_err(|e| format!("打开附件失败: {}", e))
}

/// 读取本地附件为 base64（草稿续写时把附件重新带回编辑器）。
#[tauri::command]
pub fn email_attachment_read(
    state: State<'_, crate::AppState>,
    path: String,
) -> Result<String, String> {
    use base64::Engine;
    let root = store(&state)
        .db_path()
        .parent()
        .map(|p| p.join("attachments"))
        .ok_or_else(|| "附件目录不可用".to_string())?;
    let target = std::fs::canonicalize(&path).map_err(|_| "附件文件不存在".to_string())?;
    let root = std::fs::canonicalize(&root).map_err(|_| "附件目录不存在".to_string())?;
    if !target.starts_with(&root) {
        return Err("附件路径不在允许的目录内".to_string());
    }
    let bytes = std::fs::read(&target).map_err(|e| format!("读取附件失败: {}", e))?;
    if bytes.len() > 25 * 1024 * 1024 {
        return Err("附件超过 25 MB，无法再次附加".to_string());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// 丢弃本地草稿（发送成功后清理，避免草稿箱残留已发送内容）。
#[tauri::command]
pub fn email_draft_discard(
    state: State<'_, crate::AppState>,
    message_id: String,
) -> Result<(), String> {
    let local = store(&state);
    if let Some(detail) = local.message(&message_id)? {
        local.delete_message(&message_id)?;
        local.update_folder_counts(&detail.summary.folder_id)?;
    }
    Ok(())
}

fn safe_rel_path(value: &str) -> Result<std::path::PathBuf, String> {
    let mut out = std::path::PathBuf::new();
    for part in std::path::Path::new(value).components() {
        match part {
            std::path::Component::Normal(name) => out.push(name),
            std::path::Component::CurDir => {}
            _ => return Err("目标目录不能是绝对路径或包含 ..".to_string()),
        }
    }
    Ok(out)
}

fn safe_file_name(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("文件名不能为空".to_string());
    }
    if trimmed.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || trimmed.contains("..") {
        return Err("文件名包含非法字符".to_string());
    }
    let mut name = trimmed.to_string();
    if !name.to_ascii_lowercase().ends_with(".md") {
        name.push_str(".md");
    }
    Ok(name)
}

#[tauri::command]
pub async fn email_sediment(
    state: State<'_, crate::AppState>,
    dir_path: String,
    account_id: String,
    message_id: String,
    target_dir: String,
    file_name: String,
    content: String,
) -> Result<String, String> {
    let _ = account_id;
    if store(&state).message(&message_id)?.is_none() {
        return Err("邮件不存在".to_string());
    }
    if content.trim().is_empty() {
        return Err("内容不能为空".to_string());
    }
    let root = std::path::Path::new(&dir_path);
    if !root.is_dir() {
        return Err("知识库目录不存在".to_string());
    }
    let rel_dir = safe_rel_path(&target_dir)?;
    let name = safe_file_name(&file_name)?;
    let rel = rel_dir.join(name);
    let full = root.join(&rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    std::fs::write(&full, content.as_bytes()).map_err(|e| format!("写入知识文档失败: {}", e))?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let local = store(&state);
    // 唯一触发点：这里写入关系的同时建立向量任务
    local.add_relation(&message_id, &rel_str)?;
    // 立即尝试一次（失败不影响文档生成，任务会保留待重试）
    crate::core::email::index::index_after_sediment(&local, &message_id).await?;
    Ok(rel_str)
}

#[tauri::command]
pub fn email_related_docs(
    state: State<'_, crate::AppState>,
    message_id: String,
) -> Result<Vec<String>, String> {
    store(&state).related_docs(&message_id)
}

#[tauri::command]
pub fn email_documents_for_path(
    state: State<'_, crate::AppState>,
    path: String,
) -> Result<Vec<String>, String> {
    store(&state).emails_for_doc(&path)
}

#[tauri::command]
pub fn email_search(
    state: State<'_, crate::AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<EmailSummary>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    store(&state).search_all(q, limit.unwrap_or(20))
}

/// 处理到期的邮件索引任务（持久化队列：可中断、重启恢复、失败退避重试）。
#[tauri::command]
pub async fn email_index_vectors(
    state: State<'_, crate::AppState>,
    limit: Option<u32>,
) -> Result<usize, String> {
    let store = store(&state);
    let limit = limit.unwrap_or(32).clamp(1, 100);
    let jobs = store.due_index_jobs(limit)?;
    let mut done = 0usize;
    for (job_id, message_id, text, retry_count) in jobs {
        store.mark_index_job(job_id, "running", retry_count, 0)?;
        let task_text = text.clone();
        let result = tokio::task::spawn_blocking(move || {
            let refs = vec![task_text.as_str()];
            crate::core::db::utils::call_embedding(&refs, None)
        })
        .await;

        let vector = match result {
            Ok(Ok(mut vectors)) => vectors.pop(),
            Ok(Err(e)) => {
                log::warn!("[email] 索引任务 {} 失败: {}", message_id, e);
                None
            }
            Err(e) => {
                log::warn!("[email] 索引任务 {} 线程失败: {}", message_id, e);
                None
            }
        };

        match vector {
            Some(v) if !v.is_empty() => {
                store.upsert_embedding(&message_id, &v)?;
                store.mark_index_job(job_id, "done", retry_count, 0)?;
                done += 1;
            }
            _ => {
                // 指数退避：60s, 120s, 240s… 上限 24h；保留任务供后续重试。
                let next_retry = retry_count.saturating_add(1);
                let backoff = 60i64.saturating_mul(1i64 << next_retry.min(10));
                let next_at = chrono::Utc::now().timestamp() + backoff.min(86_400);
                store.mark_index_job(job_id, "failed", next_retry, next_at)?;
            }
        }
    }
    Ok(done)
}

/// 索引队列剩余数量（UI 可展示"后台补索引中"）。
#[tauri::command]
pub fn email_index_pending(state: State<'_, crate::AppState>) -> Result<u32, String> {
    store(&state).pending_index_job_count()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..n {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

#[tauri::command]
pub async fn email_search_hybrid(
    state: State<'_, crate::AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<EmailSummary>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let limit = limit.unwrap_or(20).clamp(1, 60) as usize;
    let store = store(&state);
    let lexical = store.search_fts(&q, 40)?;

    let query_text = q.clone();
    let query_vec = tokio::task::spawn_blocking(move || {
        crate::core::db::utils::call_embedding_query(&query_text)
    })
    .await
    .ok()
    .and_then(|r| r.ok())
    .and_then(|mut v| if v.is_empty() { None } else { Some(v.remove(0)) });

    let mut scores: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    let mut summaries: std::collections::HashMap<String, EmailSummary> = std::collections::HashMap::new();
    for (rank, item) in lexical.iter().enumerate() {
        *scores.entry(item.id.clone()).or_default() += 1.0 / (60.0 + rank as f64 + 1.0);
        summaries.insert(item.id.clone(), item.clone());
    }

    if let Some(qv) = query_vec {
        let embeddings = store.load_embeddings()?;
        let mut vector_hits: Vec<(String, f32)> = embeddings
            .into_iter()
            .map(|(id, vec)| {
                let score = cosine(&qv, &vec);
                (id, score)
            })
            .filter(|(_, s)| *s > 0.2)
            .collect();
        vector_hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (rank, (id, _)) in vector_hits.into_iter().take(40).enumerate() {
            *scores.entry(id.clone()).or_default() += 1.0 / (60.0 + rank as f64 + 1.0);
            if !summaries.contains_key(&id) {
                if let Some(detail) = store.message(&id)? {
                    summaries.insert(id, detail.summary);
                }
            }
        }
    }

    let mut ranked: Vec<(String, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    Ok(ranked
        .into_iter()
        .filter_map(|(id, _)| summaries.remove(&id))
        .take(limit)
        .collect())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossSearchHit {
    pub source: String,
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
}

#[tauri::command]
pub async fn knowledge_search_all(
    app: tauri::AppHandle,
    dir_path: String,
    query: String,
    top_k: Option<u32>,
) -> Result<Vec<CrossSearchHit>, String> {
    use tauri::Manager;
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let state = app.state::<crate::AppState>();
    let limit = top_k.unwrap_or(20).clamp(1, 60) as usize;

    let query_text = q.clone();
    let embedding = tokio::task::spawn_blocking(move || {
        crate::core::db::utils::call_embedding_query(&query_text)
    })
    .await
    .map_err(|e| format!("查询向量任务失败: {}", e))?
    .map_err(|e| format!("生成查询向量失败: {}", e))?;
    let query_vec = embedding.into_iter().next().unwrap_or_default();

    let mut scored: std::collections::HashMap<String, (CrossSearchHit, f64)> =
        std::collections::HashMap::new();

    if !query_vec.is_empty() {
        if let Ok((docs, _, _)) = state
            .indexer
            .hybrid_search_filtered(
                &dir_path,
                &query_vec,
                &q,
                (limit * 2) as u32,
                &Default::default(),
            )
            .await
        {
            for (rank, hit) in docs.iter().enumerate() {
                let key = format!("doc:{}:{}", hit.doc_name, hit.chunk_index);
                let entry = CrossSearchHit {
                    source: "document".into(),
                    id: hit.doc_name.clone(),
                    title: hit.doc_name.clone(),
                    snippet: hit.text.chars().take(220).collect(),
                    score: 0.0,
                };
                let rrf = 1.0 / (60.0 + rank as f64 + 1.0);
                scored
                    .entry(key)
                    .and_modify(|(_, s)| *s += rrf)
                    .or_insert((entry, rrf));
            }
        }
    }

    if let Ok(emails) = state.email_store.search_fts(&q, (limit * 2) as u32) {
        for (rank, mail) in emails.iter().enumerate() {
            let key = format!("email:{}", mail.id);
            let entry = CrossSearchHit {
                source: "email".into(),
                id: mail.id.clone(),
                title: mail.subject.clone(),
                snippet: mail.snippet.chars().take(220).collect(),
                score: 0.0,
            };
            let rrf = 1.0 / (60.0 + rank as f64 + 1.0);
            scored
                .entry(key)
                .and_modify(|(_, s)| *s += rrf)
                .or_insert((entry, rrf));
        }
    }

    let mut out: Vec<(CrossSearchHit, f64)> = scored.into_values().collect();
    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out
        .into_iter()
        .take(limit)
        .map(|(mut hit, score)| {
            hit.score = score;
            hit
        })
        .collect())
}
