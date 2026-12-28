//! 邮件知识源（P0）：账号、文件夹、邮件缓存、IMAP/SMTP。

use base64::Engine;

pub mod index;
pub mod provider;
pub mod store;
pub mod sync;
pub mod types;
pub mod worker;

pub use provider::ImapSmtpProvider;
pub use store::EmailStore;
pub use types::*;
pub use worker::MailSyncService;

/// 账号密码在系统凭据库中的 service 名。
pub const KEYRING_SERVICE: &str = "mdgo-mail";

/// 全局邮件缓存（Agent 工具/命令层共享；应用启动时安装）。
static GLOBAL_STORE: std::sync::OnceLock<std::sync::Arc<EmailStore>> = std::sync::OnceLock::new();

/// 每账号 IMAP 操作串行锁：同步 worker 与用户操作（标记/移动/删除/发送归档等）共享，
/// 避免同一账号同时 SELECT 不同文件夹 / 改 UID 状态导致竞争。锁只在网络批次期间持有。
static ACCOUNT_OP_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

pub fn account_operation_lock(account_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let map = ACCOUNT_OP_LOCKS.get_or_init(|| {
        std::sync::Mutex::new(std::collections::HashMap::new())
    });
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(account_id.to_string())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// 账号移除后释放对应的操作锁表项，避免长期运行下 Map 无界增长。
pub fn forget_account_operation_lock(account_id: &str) {
    if let Some(map) = ACCOUNT_OP_LOCKS.get() {
        if let Ok(mut guard) = map.lock() {
            guard.remove(account_id);
        }
    }
}

pub fn install_global_store(store: std::sync::Arc<EmailStore>) {
    let _ = GLOBAL_STORE.set(store);
}

pub fn global_store() -> Option<std::sync::Arc<EmailStore>> {
    GLOBAL_STORE.get().cloned()
}

pub fn keyring_entry(account_id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, account_id).map_err(|e| format!("打开系统凭据库失败: {}", e))
}

pub fn save_password(account_id: &str, password: &str) -> Result<(), String> {
    keyring_entry(account_id)?
        .set_password(password)
        .map_err(|e| format!("保存邮箱密码失败: {}", e))
}

pub fn load_password(account_id: &str) -> Result<String, String> {
    keyring_entry(account_id)?
        .get_password()
        .map_err(|e| format!("读取邮箱密码失败: {}", e))
}

pub fn delete_password(account_id: &str) -> Result<(), String> {
    match keyring_entry(account_id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("删除邮箱密码失败: {}", e)),
    }
}

/// 按账号构造 IMAP/SMTP provider（密码取自系统凭据库，不经过模型）。
pub fn provider_for(account_id: &str) -> Result<ImapSmtpProvider, String> {
    let store = global_store().ok_or_else(|| "邮件存储未初始化".to_string())?;
    let account = store
        .account(account_id)?
        .ok_or_else(|| "邮件账号不存在".to_string())?;
    let password = load_password(account_id)?;
    let data_dir = store
        .db_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(ImapSmtpProvider::new(account, password, data_dir))
}

/// 保存草稿（Agent 工具入口，无附件、新草稿）。
pub async fn save_draft(
    account_id: &str,
    to: &str,
    cc: &str,
    subject: &str,
    body: &str,
) -> Result<String, String> {
    save_draft_ext(account_id, to, cc, subject, body, None, &[], true).await
}

/// 保存 / 更新草稿。
///
/// - `draft_id`：传入时更新同一份草稿（续写），否则新建；
/// - `push_server`：是否 APPEND 到服务器 Drafts。自动保存传 false，避免每次编辑都产生服务器副本；
/// - 附件会写入本地 `attachments/<account>/<draft_id>/` 并登记到 `email_attachments`。
pub async fn save_draft_ext(
    account_id: &str,
    to: &str,
    cc: &str,
    subject: &str,
    body: &str,
    draft_id: Option<&str>,
    attachments: &[AttachmentInput],
    push_server: bool,
) -> Result<String, String> {
    let store = global_store().ok_or_else(|| "邮件存储未初始化".to_string())?;
    let account = store
        .account(account_id)?
        .ok_or_else(|| "邮件账号不存在".to_string())?;
    let folders = store.folders(account_id)?;
    let folder = folders
        .iter()
        .find(|f| f.role == "drafts")
        .or_else(|| folders.iter().find(|f| f.role == "inbox"))
        .ok_or_else(|| "没有可用的草稿文件夹".to_string())?;

    let address = |raw: &str| -> Vec<EmailAddress> {
        raw.split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| EmailAddress {
                name: String::new(),
                email: s.to_string(),
            })
            .collect()
    };
    let to_list = address(to);
    let cc_list = address(cc);

    let now = chrono::Utc::now().timestamp();
    // 更新已有草稿：沿用原 id / uid，避免列表出现重复草稿。
    let existing = match draft_id {
        Some(id) => store.message(id)?,
        None => None,
    };
    let id = existing
        .as_ref()
        .map(|d| d.summary.id.clone())
        .unwrap_or_else(|| format!("{}:draft:{}", account_id, uuid::Uuid::new_v4()));

    // 稳定 Message-ID：服务器草稿副本与本地草稿据此去重。
    let message_id_header = existing
        .as_ref()
        .map(|d| d.summary.message_id.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("<{}@mdgo.local>", uuid::Uuid::new_v4()));

    // 附件落盘（与发送路径共用同一实现）
    let saved_atts = persist_attachments(account_id, &id, attachments)?;

    let snippet: String = body.chars().take(140).collect();
    if let Some(detail) = existing.as_ref() {
        store.update_draft(
            &id,
            subject,
            &to_list,
            &cc_list,
            &snippet,
            body,
            &saved_atts,
        )?;
        store.update_folder_counts(&detail.summary.folder_id)?;
    } else {
        let summary = EmailSummary {
            id: id.clone(),
            account_id: account_id.to_string(),
            folder_id: folder.id.clone(),
            // 本地行：uid=0 由 store 分配高位本地 UID
            uid: 0,
            message_id: message_id_header.clone(),
            subject: subject.to_string(),
            from: EmailAddress {
                name: account.display_name.clone(),
                email: account.email.clone(),
            },
            to: to_list,
            date: now,
            flags: vec![r"\Seen".into()],
            snippet,
            has_attachments: !saved_atts.is_empty(),
            unread: false,
            starred: false,
            marker: String::new(),
        };
        store.upsert_message(&summary, &cc_list, body, "", &saved_atts, true)?;
        store.update_folder_counts(&folder.id)?;
    }

    // 手动保存（push_server=true）时同步到服务器：
    // IMAP 没有"原位替换"，正确做法是「删除旧 UID → APPEND 新版本 → 回填新 UID」。
    if push_server {
        if let Ok(provider) = provider_for(account_id) {
            if let Ok(Some(old_uid)) = store.server_uid(&id) {
                if let Err(e) = provider.delete_message(&folder.path, old_uid).await {
                    log::warn!("[email] 删除旧服务器草稿失败 uid={}: {}", old_uid, e);
                }
            }
            let req = SendRequest {
                account_id: account_id.to_string(),
                to: to.to_string(),
                cc: cc.to_string(),
                subject: subject.to_string(),
                body: body.to_string(),
                body_html: String::new(),
                attachments: attachments.to_vec(),
                operation_id: None,
            };
            match provider.build_message(&req, Some(&message_id_header)) {
                Ok(email) => match provider
                    .append_message(&folder.path, &email.formatted(), Some("(\\Draft)"))
                    .await
                {
                    Ok(()) => match provider
                        .find_uid_by_message_id(&folder.path, &message_id_header)
                        .await
                    {
                        Ok(Some(uid)) => {
                            let _ = store.set_server_uid(&id, uid);
                        }
                        _ => {
                            let _ = store.mark_server_pushed(&id);
                        }
                    },
                    Err(e) => log::warn!("[email] 草稿上传服务器失败（本地已保存）: {}", e),
                },
                Err(e) => log::warn!("[email] 草稿 MIME 构建失败（本地已保存）: {}", e),
            }
        }
    }
    Ok(id)
}

/// 把前端传入的 base64 附件写入本地缓存目录，并登记为 EmailAttachment。
/// 草稿与已发送共用（附件同时落盘，离线可再次打开）。
pub fn persist_attachments(
    account_id: &str,
    message_id: &str,
    attachments: &[AttachmentInput],
) -> Result<Vec<EmailAttachment>, String> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    let store = global_store().ok_or_else(|| "邮件存储未初始化".to_string())?;
    let dir = store
        .db_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("attachments")
        .join(sanitize_component(account_id))
        .join(sanitize_component(message_id));
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建附件目录失败: {}", e))?;

    let mut out = Vec::new();
    // 同名附件加序号前缀，避免后者覆盖前者的文件
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, att) in attachments.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(att.data_base64.as_bytes())
            .map_err(|e| format!("附件《{}》解码失败: {}", att.filename, e))?;
        let mut filename = sanitize_component(&att.filename);
        if !used.insert(filename.clone()) {
            filename = format!("{}-{}", index + 1, filename);
            used.insert(filename.clone());
        }
        let path = dir.join(&filename);
        // 自动保存会反复提交同一批附件：大小一致时跳过重复写盘
        let up_to_date = std::fs::metadata(&path)
            .map(|m| m.len() == bytes.len() as u64)
            .unwrap_or(false);
        if !up_to_date {
            std::fs::write(&path, &bytes).map_err(|e| format!("保存附件失败: {}", e))?;
        }
        let text = provider::extract_attachment_text(&path, &filename);
        out.push(EmailAttachment {
            id: format!("{}:{}", message_id, index),
            filename,
            mime: att.mime.clone(),
            size: bytes.len() as u64,
            path: path.to_string_lossy().to_string(),
            text,
        });
    }
    Ok(out)
}

fn sanitize_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']).to_string();
    if trimmed.is_empty() {
        "attachment".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}
