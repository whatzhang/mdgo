//! 邮件模块公共类型。
//!
//! 约定：所有面向前端的结构体使用 camelCase（Tauri 命令参数/返回值），
//! 数据库字段使用 snake_case。

use serde::{Deserialize, Serialize};

/// 邮件账号（凭据不在此结构体中，密码/OAuth token 存系统 keyring）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailAccount {
    pub id: String,
    pub display_name: String,
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    /// `ssl`（隐式 TLS，993）或 `starttls`（143）
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// `ssl`（465）或 `starttls`（587）
    pub smtp_tls: String,
    pub username: String,
    /// `password` | `oauth2`
    pub auth_kind: String,
}

impl EmailAccount {
    pub fn normalized(mut self) -> Self {
        self.imap_tls = normalize_tls(&self.imap_tls, self.imap_port == 993);
        self.smtp_tls = normalize_tls(&self.smtp_tls, self.smtp_port == 465);
        self
    }
}

fn normalize_tls(value: &str, implicit: bool) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "ssl" | "tls" | "implicit" => "ssl".into(),
        "starttls" | "start_tls" => "starttls".into(),
        _ => {
            if implicit {
                "ssl".into()
            } else {
                "starttls".into()
            }
        }
    }
}

/// 新增账号请求（包含一次性明文密码，只用于写入 keyring / 测试连接）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddAccountRequest {
    pub display_name: String,
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    pub username: String,
    pub password: String,
}

impl AddAccountRequest {
    pub fn into_account(self) -> EmailAccount {
        EmailAccount {
            id: uuid::Uuid::new_v4().to_string(),
            display_name: self.display_name,
            email: self.email,
            imap_host: self.imap_host,
            imap_port: self.imap_port,
            imap_tls: self.imap_tls,
            smtp_host: self.smtp_host,
            smtp_port: self.smtp_port,
            smtp_tls: self.smtp_tls,
            username: self.username,
            auth_kind: "password".into(),
        }
        .normalized()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailFolder {
    pub id: String,
    pub account_id: String,
    pub path: String,
    pub name: String,
    pub role: String,
    pub unread: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailAddress {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailSummary {
    pub id: String,
    pub account_id: String,
    pub folder_id: String,
    pub uid: u32,
    pub message_id: String,
    pub subject: String,
    pub from: EmailAddress,
    pub to: Vec<EmailAddress>,
    pub date: i64,
    pub flags: Vec<String>,
    pub snippet: String,
    pub has_attachments: bool,
    pub unread: bool,
    pub starred: bool,
    /// 彩色标记（red/orange/green/blue/purple），空串表示未标记。
    /// 与系统文件标记色一致，仅存本地（不走 IMAP）
    #[serde(default)]
    pub marker: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailAttachment {
    pub id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    /// 本地缓存路径；未下载时为空。
    pub path: String,
    /// 附件抽取文本（仅文本类附件；不返回给前端）。
    #[serde(default, skip_serializing)]
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailDetail {
    pub summary: EmailSummary,
    pub cc: Vec<EmailAddress>,
    pub body_text: String,
    pub body_html: String,
    pub attachments: Vec<EmailAttachment>,
    /// `pending` = 只有索引（主题/发件人/时间等），正文尚未后台补齐；
    /// `ready` = 正文与附件已补齐（旧数据默认 ready）。
    #[serde(default)]
    pub body_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub folders: u32,
    pub messages: u32,
    pub attachments: u32,
    /// UIDVALIDITY 变化后清理的本地邮件数
    #[serde(default)]
    pub purged: u32,
    /// 服务器已删除、本地同步移除的邮件数
    #[serde(default)]
    pub removed: u32,
    /// 本轮合并的 FLAGS 条数
    #[serde(default)]
    pub flags_updated: u32,
    /// 新入队的索引任务数
    #[serde(default)]
    pub index_jobs: u32,
}

/// 待发送附件（前端读文件后以 base64 传入，避免额外文件对话框插件）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInput {
    pub filename: String,
    pub mime: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendRequest {
    pub account_id: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    pub body_html: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
    /// 可选幂等操作 ID：相同 ID 生成相同 Message-ID（定时通知等系统路径使用）
    #[serde(default)]
    pub operation_id: Option<String>,
}

/// 发送结果：SMTP 与服务器归档是两个独立状态（归档失败绝不允许重发）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendOutcome {
    /// 本地「已发送」记录 id（为空表示本地记录失败）
    pub message_id: String,
    /// SMTP 已成功，但本地落库是否成功
    pub local_saved: bool,
    pub archived: bool,
    pub archive_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkerCount {
    pub color: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchFailure {
    pub id: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub succeeded: Vec<String>,
    pub failed: Vec<BatchFailure>,
}

/// 单个文件夹的同步检查点（按 account + folder path 持久化）。
///
/// 设计要点（对应评审意见）：
/// - `uid_validity` 必须**按文件夹**维护，不同文件夹有独立 UID 空间；
/// - `uid_next` 只用于确定新增邮件的搜索起点，不能代替 FLAGS/EXPUNGE 核对；
/// - `oldest_synced_uid` 用于历史邮件分页补齐，补齐完成置 `history_done`。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub account_id: String,
    pub folder_path: String,
    pub uid_validity: u32,
    pub uid_next: u32,
    /// 服务器存在的最早 UID（用于历史补齐边界）
    pub oldest_synced_uid: u32,
    pub history_done: bool,
    pub last_sync_at: i64,
    pub last_success_at: i64,
    /// `idle` | `syncing` | `error`
    pub status: String,
    pub last_error: String,
    /// 首次索引阶段是否完成（已枚举服务器全部 UID 并写入摘要）。
    #[serde(default)]
    pub initial_index_done: bool,
    /// 首次全量是否彻底完成（索引 + 正文/附件全部补齐）。
    #[serde(default)]
    pub initial_sync_done: bool,
    /// 首次枚举时的 UIDNEXT 快照；同时作为“已做过全集发现”的标记（>0）。
    #[serde(default)]
    pub initial_high_uid: u32,
    /// 上次完整 UID 集合（删除）核对时间。
    #[serde(default)]
    pub last_reconcile_at: i64,
    /// 上次 FLAGS 核对时间。
    #[serde(default)]
    pub last_flags_at: i64,
    /// 连续失败次数与下次重试时间（后台调度用）。
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub next_retry_at: i64,
}

/// 持久化待拉取 UID 队列项。
#[derive(Debug, Clone)]
pub struct SyncQueueItem {
    pub uid: u32,
    /// `index`（只取摘要）| `body`（补齐正文）| `full`（直接取完整 MIME，用于新增邮件）
    pub stage: String,
    /// `initial` | `delta`
    pub source: String,
    pub attempts: u32,
}

/// 推送给前端的同步状态事件。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSyncStateEvent {
    pub account_id: String,
    /// `starting` | `initial` | `syncing` | `idle` | `backoff` | `auth_error` | `stopped`
    pub mode: String,
    /// `initial_index` | `initial_body` | `delta` | `reconcile` | `idle`
    pub phase: String,
    pub initial_done: bool,
    pub pending_queue: u32,
    pub last_error: String,
    pub consecutive_failures: u32,
    pub next_retry_at: i64,
    pub last_success_at: i64,
}

/// 推送给前端的邮件变化事件。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailChangedEvent {
    pub account_id: String,
    pub folder_id: Option<String>,
    /// inbox / drafts / sent 等文件夹角色，前端据此只对收件箱新邮件弹提示。
    pub folder_role: String,
    pub added: u32,
    pub removed: u32,
    pub flags_updated: u32,
    /// 仅 Delta 新邮件入库时大于 0；首次同步历史邮件不计入。
    #[serde(default)]
    pub new_mail_count: u32,
    /// 首次全量是否已完成（前端可据此停止进度显示）。
    pub initial_done: bool,
}

/// 离线期间产生的 FLAGS 变更（待推送到服务器）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingFlagOp {
    pub message_id: String,
    pub account_id: String,
    pub folder_path: String,
    pub uid: u32,
    pub seen: Option<bool>,
    pub starred: Option<bool>,
    /// 已失败重试次数；超过阈值后丢弃，避免阻塞整个队列
    #[serde(default)]
    pub retry_count: u32,
}

/// IMAP SELECT 返回的文件夹状态（UIDVALIDITY / UIDNEXT / EXISTS）。
#[derive(Debug, Clone, Copy, Default)]
pub struct FolderStatus {
    pub uid_validity: u32,
    pub uid_next: u32,
    #[allow(dead_code)]
    pub exists: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    pub account_id: String,
    pub folder_id: String,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub unread_only: Option<bool>,
    pub starred_only: Option<bool>,
    pub query: Option<String>,
    /// 按彩色标记过滤（空 = 不过滤）
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlagRequest {
    pub account_id: String,
    pub message_id: String,
    pub seen: Option<bool>,
    pub starred: Option<bool>,
}
