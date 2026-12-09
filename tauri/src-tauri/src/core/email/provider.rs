//! IMAP / SMTP 实现。
//!
//! - 收件：`async-imap`（tokio 原生）；
//! - 发件：`lettre`（SMTP + rustls）；
//! - MIME：`mail-parser`。
//!
//! P0 只做密码/应用专用密码；OAuth2（XOAUTH2）在 P1 接入。

use std::sync::Arc;

use async_imap::types::{Flag, NameAttribute};
use base64::Engine;
use futures::TryStreamExt;
use mail_parser::MimeHeaders;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::types::{
    EmailAccount, EmailAddress, EmailAttachment, EmailFolder, EmailSummary, FolderStatus,
    SendRequest,
};
use super::store::EmailStore;

type ImapSession = async_imap::Session<TlsStream<TcpStream>>;

pub struct ImapSmtpProvider {
    account: EmailAccount,
    password: String,
    data_dir: std::path::PathBuf,
}

impl ImapSmtpProvider {
    pub fn new(account: EmailAccount, password: String, data_dir: std::path::PathBuf) -> Self {
        // 项目同时启用了 aws-lc-rs 与 ring（reqwest/lettre 特性合并），rustls 无法自动选择；
        // 显式安装进程级 CryptoProvider，避免首次 TLS 握手 panic。
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Self {
            account,
            password,
            data_dir,
        }
    }

    async fn connect(&self) -> Result<ImapSession, String> {
        let host = self.account.imap_host.trim();
        if host.is_empty() {
            return Err("IMAP 服务器地址为空".into());
        }
        let tcp = TcpStream::connect((host, self.account.imap_port))
            .await
            .map_err(|e| format!("连接 IMAP 服务器失败: {}", e))?;

        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|_| format!("无效的 IMAP 服务器域名: {}", host))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("IMAP TLS 握手失败: {}", e))?;

        let mut client = async_imap::Client::new(tls);
        let _greeting = client
            .read_response()
            .await
            .map_err(|e| format!("读取 IMAP 问候失败: {}", e))?;
        let mut session = client
            .login(&self.account.username, &self.password)
            .await
            .map_err(|(e, _)| format!("IMAP 登录失败: {}", e))?;
        // 163/126/yeah.net 等网易邮箱要求客户端发送 ID，否则 SELECT 返回
        // "Unsafe Login. Please contact kefu@188.com for help"。
        // 其他服务器不支持 ID 时忽略错误（不影响后续命令）。
        let domain = self
            .account
            .email
            .rsplit('@')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let imap_host = self.account.imap_host.to_ascii_lowercase();
        if matches!(domain.as_str(), "163.com" | "126.com" | "yeah.net" | "188.com" | "vip.163.com")
            || imap_host.contains("163.com")
            || imap_host.contains("126.com")
            || imap_host.contains("yeah.net")
            || imap_host.contains("188.com")
        {
            let id_cmd = "ID (\"name\" \"mdgo\" \"version\" \"1.0.0\" \"vendor\" \"mdgo\" \"support-email\" \"support@mdgo.local\")";
            if let Err(e) = session.run_command_and_check_ok(id_cmd).await {
                log::warn!("[email] IMAP ID 失败（网易邮箱可能拒绝 SELECT）: {}", e);
            }
        }
        Ok(session)
    }

    pub async fn test(&self) -> Result<(), String> {
        let mut session = self.connect().await?;
        let _: Vec<_> = session
            .list(None, Some("INBOX"))
            .await
            .map_err(|e| format!("读取邮箱失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取邮箱失败: {}", e))?;
        let _ = session.logout().await;
        Ok(())
    }

    pub async fn list_folders(&self) -> Result<Vec<EmailFolder>, String> {
        let mut session = self.connect().await?;
        let names: Vec<_> = session
            .list(None, Some("*"))
            .await
            .map_err(|e| format!("读取文件夹失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取文件夹失败: {}", e))?;
        let mut out = Vec::new();
        for name in names {
            let path = name.name().to_string();
            if path.is_empty() {
                continue;
            }
            let decoded = decode_modified_utf7(&path);
            let lower = decoded.to_ascii_lowercase();
            // 优先使用 RFC 6154 SPECIAL-USE（\Sent / \Drafts / \Trash / \Junk / \Archive），
            // 服务器不支持时回退到名称推断（含中文文件夹名）。
            let role = special_use_role(name.attributes()).unwrap_or_else(|| {
                if lower == "inbox" {
                    "inbox"
                } else if lower.contains("sent") || lower.contains("已发送") {
                    "sent"
                } else if lower.contains("draft") || lower.contains("草稿") {
                    "drafts"
                } else if lower.contains("trash") || lower.contains("deleted") || lower.contains("已删除") {
                    "trash"
                } else if lower.contains("junk") || lower.contains("spam") || lower.contains("垃圾") {
                    "spam"
                } else if lower.contains("archive") || lower.contains("归档") {
                    "archive"
                } else {
                    "custom"
                }
            });
            out.push(EmailFolder {
                id: format!("{}:{}", self.account.id, path),
                account_id: self.account.id.clone(),
                path: path.clone(),
                name: decoded
                    .rsplit(['/', '.'])
                    .next()
                    .unwrap_or(&decoded)
                    .to_string(),
                role: role.to_string(),
                unread: 0,
                total: 0,
            });
        }
        let _ = session.logout().await;
        Ok(out)
    }

    /// SELECT 文件夹并返回 UIDVALIDITY / UIDNEXT / EXISTS（增量同步的检查点来源）。
    pub async fn folder_status(&self, folder_path: &str) -> Result<FolderStatus, String> {
        let mut session = self.connect().await?;
        let mailbox = session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let out = FolderStatus {
            uid_validity: mailbox.uid_validity.unwrap_or(0),
            uid_next: mailbox.uid_next.unwrap_or(0),
            exists: mailbox.exists,
        };
        let _ = session.logout().await;
        Ok(out)
    }

    /// 按 IMAP 搜索条件取 UID 列表，例如 `"100:*"`、`"SINCE 01-Jan-2026"`。
    pub async fn search_uids(&self, folder_path: &str, criteria: &str) -> Result<Vec<u32>, String> {
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let mut list: Vec<u32> = session
            .uid_search(criteria)
            .await
            .map_err(|e| format!("搜索邮件失败: {}", e))?
            .into_iter()
            .collect();
        list.sort_unstable();
        list.dedup();
        let _ = session.logout().await;
        Ok(list)
    }

    /// 拉取指定 UID 的完整邮件（正文 + 附件）并落库，按 50 个一批。
    pub async fn fetch_uids(
        &self,
        folder: &EmailFolder,
        uids: &[u32],
        store: &EmailStore,
    ) -> Result<(u32, u32), String> {
        if uids.is_empty() {
            return Ok((0, 0));
        }
        let mut session = self.connect().await?;
        session
            .select(&folder.path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let mut count = 0u32;
        let mut attachment_count = 0u32;
        for chunk in uids.chunks(50) {
            let set = chunk
                .iter()
                .map(|u| u.to_string())
                .collect::<Vec<_>>()
                .join(",");
            {
                let mut stream = session
                    .uid_fetch(&set, "(UID FLAGS BODY.PEEK[])")
                    .await
                    .map_err(|e| format!("拉取邮件失败: {}", e))?;
                while let Some(item) = stream
                    .try_next()
                    .await
                    .map_err(|e| format!("读取邮件流失败: {}", e))?
                {
                    let uid = match item.uid {
                        Some(uid) => uid,
                        None => continue,
                    };
                    let body = match item.body() {
                        Some(body) => body,
                        None => continue,
                    };
                    let flags = normalize_flags(item.flags());
                    match self.parse_and_save(folder, uid, body, &flags, store) {
                        Ok(att) => {
                            count += 1;
                            attachment_count += att;
                        }
                        Err(e) => log::warn!("[email] 解析邮件失败 uid={}: {}", uid, e),
                    }
                }
            }
        }
        let _ = session.logout().await;
        store.update_folder_counts(&folder.id)?;
        Ok((count, attachment_count))
    }

    /// 只拉 FLAGS（服务器状态合并用，避免重复下载正文）。
    pub async fn fetch_flags(
        &self,
        folder_path: &str,
        uids: &[u32],
    ) -> Result<Vec<(u32, Vec<String>)>, String> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let mut out = Vec::new();
        for chunk in uids.chunks(200) {
            let set = chunk
                .iter()
                .map(|u| u.to_string())
                .collect::<Vec<_>>()
                .join(",");
            {
                let mut stream = session
                    .uid_fetch(&set, "(UID FLAGS)")
                    .await
                    .map_err(|e| format!("拉取邮件状态失败: {}", e))?;
                while let Some(item) = stream
                    .try_next()
                    .await
                    .map_err(|e| format!("读取邮件状态失败: {}", e))?
                {
                    if let Some(uid) = item.uid {
                        out.push((uid, normalize_flags(item.flags())));
                    }
                }
            }
        }
        let _ = session.logout().await;
        Ok(out)
    }

    /// 按 Message-ID 在文件夹内定位服务器 UID。
    ///
    /// 使用 RFC 3501 的 `UID SEARCH HEADER`，不依赖 UIDPLUS/COPYUID，
    /// 因此可以把「本地写入的草稿 / 已发送副本 / 刚移动的邮件」与服务器副本对齐：
    /// - 草稿编辑后替换服务器旧副本；
    /// - 移动后立即回填目标文件夹 UID；
    /// - 彻底删除时定位可能尚未回填 UID 的服务器副本。
    pub async fn find_uid_by_message_id(
        &self,
        folder_path: &str,
        message_id: &str,
    ) -> Result<Option<u32>, String> {
        let trimmed = message_id.trim().trim_start_matches('<').trim_end_matches('>');
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;

        let escaped = trimmed.replace('"', "");
        // UNDELETED 优先：草稿替换时旧副本可能还带 \Deleted 标志，避免定位到即将被清理的那封。
        // 再按"带尖括号 / 裸 id"两种写法兜底（不同服务器对 HEADER 匹配的宽容度不同）。
        let mut found: Option<u32> = None;
        for criteria in [
            format!("UNDELETED HEADER Message-ID \"<{}>\"", escaped),
            format!("UNDELETED HEADER Message-ID \"{}\"", escaped),
            format!("HEADER Message-ID \"<{}>\"", escaped),
            format!("HEADER Message-ID \"{}\"", escaped),
        ] {
            if let Ok(uids) = session.uid_search(&criteria).await {
                found = uids.into_iter().min();
                if found.is_some() {
                    break;
                }
            }
        }
        let _ = session.logout().await;
        Ok(found)
    }

    fn parse_and_save(
        &self,
        folder: &EmailFolder,
        uid: u32,
        raw: &[u8],
        flags: &[String],
        store: &EmailStore,
    ) -> Result<u32, String> {
        let parsed = mail_parser::MessageParser::default()
            .parse(raw)
            .ok_or_else(|| "MIME 解析失败".to_string())?;

        let subject = repair_opt(parsed.subject());
        let from = parsed
            .from()
            .and_then(|list| list.first())
            .map(|addr| EmailAddress {
                name: repair_opt(addr.name()),
                email: addr.address().unwrap_or_default().to_string(),
            })
            .unwrap_or_else(|| EmailAddress {
                name: String::new(),
                email: String::new(),
            });
        let to: Vec<EmailAddress> = parsed
            .to()
            .map(|list| {
                list.iter()
                    .map(|addr| EmailAddress {
                        name: repair_opt(addr.name()),
                        email: addr.address().unwrap_or_default().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let cc: Vec<EmailAddress> = parsed
            .cc()
            .map(|list| {
                list.iter()
                    .map(|addr| EmailAddress {
                        name: addr.name().unwrap_or_default().to_string(),
                        email: addr.address().unwrap_or_default().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let date = parsed
            .date()
            .map(|d| d.to_timestamp())
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        let body_text = repair_opt(parsed.body_text(0).as_deref());
        let body_html = repair_opt(parsed.body_html(0).as_deref());
        let message_id = parsed.message_id().unwrap_or_default().to_string();
        let snippet: String = body_text
            .chars()
            .take(140)
            .collect::<String>()
            .replace('\n', " ");

        let message_id_key = format!("{}:{}:{}", self.account.id, folder.id, uid);
        let attachments = self.save_attachments(&message_id_key, &parsed);

        let summary = EmailSummary {
            id: message_id_key,
            account_id: self.account.id.clone(),
            folder_id: folder.id.clone(),
            uid,
            message_id,
            subject,
            from,
            to,
            date,
            flags: flags.to_vec(),
            snippet,
            has_attachments: !attachments.is_empty(),
            unread: !flags.iter().any(|f| f == "\\Seen"),
            starred: flags.iter().any(|f| f == "\\Flagged"),
            marker: String::new(),
        };
        store.upsert_message(&summary, &cc, &body_text, &body_html, &attachments, false)?;
        Ok(attachments.len() as u32)
    }

    fn save_attachments(
        &self,
        message_key: &str,
        parsed: &mail_parser::Message<'_>,
    ) -> Vec<EmailAttachment> {
        let mut out = Vec::new();
        for (index, part) in parsed.attachments().enumerate() {
            let name = part
                .attachment_name()
                .map(|n| n.to_string())
                .unwrap_or_else(|| format!("attachment-{}", index + 1));
            let filename = sanitize_filename(&name);
            let content = part.contents();
            if content.len() > 25 * 1024 * 1024 {
                continue;
            }
            let dir = self
                .data_dir
                .join("attachments")
                .join(sanitize_filename(&self.account.id))
                .join(sanitize_filename(message_key));
            if std::fs::create_dir_all(&dir).is_err() {
                continue;
            }
            let path = dir.join(&filename);
            if std::fs::write(&path, content).is_err() {
                continue;
            }
            let mime = part
                .content_type()
                .map(|ct| {
                    let sub = ct.c_subtype.as_deref().unwrap_or("octet-stream");
                    format!("{}/{}", ct.c_type, sub)
                })
                .unwrap_or_else(|| "application/octet-stream".into());
            let text = extract_attachment_text(&path, &filename);
            out.push(EmailAttachment {
                id: format!("{}:{}", message_key, index),
                filename,
                mime,
                size: content.len() as u64,
                path: path.to_string_lossy().to_string(),
                text,
            });
        }
        out
    }

    pub async fn set_flags(
        &self,
        folder_path: &str,
        uid: u32,
        seen: Option<bool>,
        starred: Option<bool>,
    ) -> Result<(), String> {
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        if let Some(seen) = seen {
            let op = if seen { "+FLAGS" } else { "-FLAGS" };
            let mut stream = session
                .uid_store(&uid.to_string(), &format!("{} (\\Seen)", op))
                .await
                .map_err(|e| format!("更新已读状态失败: {}", e))?;
            while (stream.try_next().await).map_err(|e| format!("更新已读状态失败: {}", e))?.is_some() {}
        }
        if let Some(starred) = starred {
            let op = if starred { "+FLAGS" } else { "-FLAGS" };
            let mut stream = session
                .uid_store(&uid.to_string(), &format!("{} (\\Flagged)", op))
                .await
                .map_err(|e| format!("更新星标失败: {}", e))?;
            while (stream.try_next().await).map_err(|e| format!("更新星标失败: {}", e))?.is_some() {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 移动邮件：UID COPY + 标记 \Deleted + UID EXPUNGE（服务器不支持 MOVE 时的通用做法）。
    pub async fn move_message(
        &self,
        from_folder: &str,
        to_folder: &str,
        uid: u32,
    ) -> Result<(), String> {
        let mut session = self.connect().await?;
        session
            .select(from_folder)
            .await
            .map_err(|e| format!("选择源文件夹失败: {}", e))?;
        session
            .uid_copy(&uid.to_string(), to_folder)
            .await
            .map_err(|e| format!("复制到目标文件夹失败: {}", e))?;
        {
            let mut stream = session
                .uid_store(&uid.to_string(), "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("标记删除失败: {}", e))?;
            while (stream.try_next().await).map_err(|e| format!("标记删除失败: {}", e))?.is_some() {}
        }
        {
            let exp = session
                .uid_expunge(&uid.to_string())
                .await
                .map_err(|e| format!("清理源邮件失败: {}", e))?;
            let mut exp = Box::pin(exp);
            while exp.try_next().await.map_err(|e| format!("清理源邮件失败: {}", e))?.is_some() {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 删除邮件（移到垃圾箱由上层决定；此方法仅在源文件夹内彻底删除）。
    pub async fn delete_message(&self, folder_path: &str, uid: u32) -> Result<(), String> {
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        {
            let mut stream = session
                .uid_store(&uid.to_string(), "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("标记删除失败: {}", e))?;
            while (stream.try_next().await).map_err(|e| format!("标记删除失败: {}", e))?.is_some() {}
        }
        {
            let exp = session
                .uid_expunge(&uid.to_string())
                .await
                .map_err(|e| format!("删除邮件失败: {}", e))?;
            let mut exp = Box::pin(exp);
            while exp.try_next().await.map_err(|e| format!("删除邮件失败: {}", e))?.is_some() {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 追加邮件到服务器文件夹（草稿 / 已发送）。
    pub async fn append_message(
        &self,
        folder_path: &str,
        raw: &[u8],
        flags: Option<&str>,
    ) -> Result<(), String> {
        let mut session = self.connect().await?;
        session
            .append(folder_path, flags, None, raw)
            .await
            .map_err(|e| format!("追加邮件失败: {}", e))?;
        let _ = session.logout().await;
        Ok(())
    }

    fn uid_set(uids: &[u32]) -> String {
        uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",")
    }

    /// 批量设置 FLAGS（一条 IMAP 命令处理多个 UID，批量操作不再逐封建连）。
    pub async fn set_flags_batch(
        &self,
        folder_path: &str,
        uids: &[u32],
        seen: Option<bool>,
        starred: Option<bool>,
    ) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let set = Self::uid_set(uids);
        if let Some(seen) = seen {
            let op = if seen { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
            let mut stream = session
                .uid_store(&set, &format!("{} (\\Seen)", op))
                .await
                .map_err(|e| format!("批量更新已读状态失败: {}", e))?;
            while stream
                .try_next()
                .await
                .map_err(|e| format!("批量更新已读状态失败: {}", e))?
                .is_some()
            {}
        }
        if let Some(starred) = starred {
            let op = if starred { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
            let mut stream = session
                .uid_store(&set, &format!("{} (\\Flagged)", op))
                .await
                .map_err(|e| format!("批量更新星标失败: {}", e))?;
            while stream
                .try_next()
                .await
                .map_err(|e| format!("批量更新星标失败: {}", e))?
                .is_some()
            {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 批量移动：UID COPY + 标记删除 + UID EXPUNGE。
    pub async fn move_batch(
        &self,
        from_folder: &str,
        to_folder: &str,
        uids: &[u32],
    ) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        let mut session = self.connect().await?;
        session
            .select(from_folder)
            .await
            .map_err(|e| format!("选择源文件夹失败: {}", e))?;
        let set = Self::uid_set(uids);
        session
            .uid_copy(&set, to_folder)
            .await
            .map_err(|e| format!("批量复制到目标文件夹失败: {}", e))?;
        {
            let mut stream = session
                .uid_store(&set, "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("批量标记删除失败: {}", e))?;
            while stream
                .try_next()
                .await
                .map_err(|e| format!("批量标记删除失败: {}", e))?
                .is_some()
            {}
        }
        {
            let exp = session
                .uid_expunge(&set)
                .await
                .map_err(|e| format!("批量清理源邮件失败: {}", e))?;
            let mut exp = Box::pin(exp);
            while exp
                .try_next()
                .await
                .map_err(|e| format!("批量清理源邮件失败: {}", e))?
                .is_some()
            {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 批量彻底删除。
    pub async fn delete_batch(&self, folder_path: &str, uids: &[u32]) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        let mut session = self.connect().await?;
        session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        let set = Self::uid_set(uids);
        {
            let mut stream = session
                .uid_store(&set, "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("批量标记删除失败: {}", e))?;
            while stream
                .try_next()
                .await
                .map_err(|e| format!("批量标记删除失败: {}", e))?
                .is_some()
            {}
        }
        {
            let exp = session
                .uid_expunge(&set)
                .await
                .map_err(|e| format!("批量删除失败: {}", e))?;
            let mut exp = Box::pin(exp);
            while exp
                .try_next()
                .await
                .map_err(|e| format!("批量删除失败: {}", e))?
                .is_some()
            {}
        }
        let _ = session.logout().await;
        Ok(())
    }

    /// 构建 MIME 消息：text/plain + text/html 的 alternative，有附件时包一层 mixed。
    pub fn build_message(
        &self,
        req: &SendRequest,
        message_id: Option<&str>,
    ) -> Result<lettre::Message, String> {
        use lettre::message::header::{ContentDisposition, ContentType};
        use lettre::message::{MultiPart, SinglePart};
        use lettre::Message;

        let from = self
            .account
            .email
            .parse()
            .map_err(|e| format!("发件人地址无效: {}", e))?;
        let mut builder = Message::builder()
            .from(from)
            .subject(req.subject.clone());
        if let Some(id) = message_id {
            builder = builder.message_id(Some(id.to_string()));
        }
        for addr in split_addresses(&req.to) {
            builder = builder.to(addr.parse().map_err(|e| format!("收件人地址无效: {}", e))?);
        }
        for addr in split_addresses(&req.cc) {
            builder = builder.cc(addr.parse().map_err(|e| format!("抄送地址无效: {}", e))?);
        }
        let html = if req.body_html.trim().is_empty() {
            format!("<p>{}</p>", escape_html(&req.body).replace('\n', "<br/>"))
        } else {
            req.body_html.clone()
        };
        let alt = MultiPart::alternative()
            .singlepart(
                SinglePart::builder()
                    .header(ContentType::TEXT_PLAIN)
                    .body(req.body.clone()),
            )
            .singlepart(
                SinglePart::builder()
                    .header(ContentType::TEXT_HTML)
                    .body(html),
            );

        let body = if req.attachments.is_empty() {
            alt
        } else {
            let mut mixed = MultiPart::mixed().multipart(alt);
            for att in &req.attachments {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(att.data_base64.as_bytes())
                    .map_err(|e| format!("附件《{}》解码失败: {}", att.filename, e))?;
                let ctype = ContentType::parse(att.mime.trim()).unwrap_or_else(|_| {
                    ContentType::parse("application/octet-stream")
                        .expect("application/octet-stream 是合法 MIME")
                });
                mixed = mixed.singlepart(
                    SinglePart::builder()
                        .header(ctype)
                        .header(ContentDisposition::attachment(att.filename.as_str()))
                        .body(bytes),
                );
            }
            mixed
        };
        builder
            .multipart(body)
            .map_err(|e| format!("构建邮件失败: {}", e))
    }

    /// 发送已构建的消息（SMTP）。
    pub async fn send_message(&self, email: lettre::Message) -> Result<(), String> {
        use lettre::transport::smtp::authentication::Credentials;
        use lettre::transport::smtp::client::{Tls, TlsParameters};
        use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

        let builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
            self.account.smtp_host.trim(),
        )
        .port(self.account.smtp_port);
        let tls_params = TlsParameters::new(self.account.smtp_host.trim().to_string())
            .map_err(|e| format!("初始化 SMTP TLS 失败: {}", e))?;
        let builder = if self.account.smtp_tls == "ssl" {
            builder.tls(Tls::Wrapper(tls_params))
        } else {
            builder.tls(Tls::Required(tls_params))
        };
        let mailer = builder
            .credentials(Credentials::new(
                self.account.username.clone(),
                self.password.clone(),
            ))
            .build();
        mailer
            .send(email)
            .await
            .map_err(|e| format!("SMTP 发送失败: {}", e))?;
        Ok(())
    }

    /// 发送邮件（无附件场景的便捷入口，Agent 工具复用）。
    pub async fn send(&self, req: &SendRequest) -> Result<(), String> {
        let email = self.build_message(req, None)?;
        self.send_message(email).await
    }

    /// 清空文件夹：标记全部 \Deleted 并 EXPUNGE（垃圾箱清空）。
    pub async fn delete_all_in_folder(&self, folder_path: &str) -> Result<(), String> {
        let mut session = self.connect().await?;
        let mailbox = session
            .select(folder_path)
            .await
            .map_err(|e| format!("选择文件夹失败: {}", e))?;
        if mailbox.exists == 0 {
            let _ = session.logout().await;
            return Ok(());
        }
        {
            let mut stream = session
                .uid_store("1:*", "+FLAGS.SILENT (\\Deleted)")
                .await
                .map_err(|e| format!("标记删除失败: {}", e))?;
            while (stream
                .try_next()
                .await
                .map_err(|e| format!("标记删除失败: {}", e))?)
                .is_some()
            {}
        }
        {
            let exp = session
                .uid_expunge("1:*")
                .await
                .map_err(|e| format!("清空文件夹失败: {}", e))?;
            let mut exp = Box::pin(exp);
            while exp
                .try_next()
                .await
                .map_err(|e| format!("清空文件夹失败: {}", e))?
                .is_some()
            {}
        }
        let _ = session.logout().await;
        Ok(())
    }
}

/// RFC 6154 SPECIAL-USE 属性 → 文件夹角色。
fn special_use_role(attrs: &[NameAttribute<'_>]) -> Option<&'static str> {
    for attr in attrs {
        match attr {
            NameAttribute::Sent => return Some("sent"),
            NameAttribute::Drafts => return Some("drafts"),
            NameAttribute::Trash => return Some("trash"),
            NameAttribute::Junk => return Some("spam"),
            NameAttribute::Archive => return Some("archive"),
            _ => {}
        }
    }
    None
}

/// IMAP modified UTF-7（RFC 3501 5.1.3）解码：目录名显示用。
fn decode_modified_utf7(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let mut encoded = String::new();
        let mut terminated = false;
        while let Some(&next) = chars.peek() {
            if next == '-' {
                chars.next();
                terminated = true;
                break;
            }
            encoded.push(next);
            chars.next();
        }
        if !terminated {
            out.push('&');
            out.push_str(&encoded);
            continue;
        }
        if encoded.is_empty() {
            out.push('&');
            continue;
        }
        let mut b64 = encoded.replace(',', "/");
        let pad = (4 - b64.len() % 4) % 4;
        b64.push_str(&"=".repeat(pad));
        match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
            Ok(bytes) => {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                out.push_str(&String::from_utf16_lossy(&units));
            }
            Err(_) => {
                out.push('&');
                out.push_str(&encoded);
            }
        }
    }
    out
}


/// 修复“UTF-8 被按 Latin-1/CP1252 解码”造成的乱码。
/// 网易/部分营销邮件会声明错误的 charset；mail-parser 解码后产生 U+0080..U+009F
/// 或 "Ã/Â/â" 等典型 mojibake。若字节可逆且能按 UTF-8 解码，则恢复。
fn repair_mojibake(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    for ch in value.chars() {
        let code = ch as u32;
        if code <= 0xFF {
            bytes.push(code as u8);
        } else {
            return value.to_string();
        }
    }
    match String::from_utf8(bytes) {
        Ok(fixed) if !fixed.contains('\u{FFFD}') && fixed != value => fixed,
        _ => value.to_string(),
    }
}

fn repair_opt(value: Option<&str>) -> String {
    value.map(repair_mojibake).unwrap_or_default()
}

fn normalize_flags<'a>(flags: impl Iterator<Item = Flag<'a>>) -> Vec<String> {
    flags
        .map(|flag| match flag {
            Flag::Seen => "\\Seen".to_string(),
            Flag::Answered => "\\Answered".to_string(),
            Flag::Flagged => "\\Flagged".to_string(),
            Flag::Deleted => "\\Deleted".to_string(),
            Flag::Draft => "\\Draft".to_string(),
            Flag::Recent => "\\Recent".to_string(),
            Flag::MayCreate => "\\MayCreate".to_string(),
            other => format!("{:?}", other),
        })
        .collect()
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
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

pub(crate) fn extract_attachment_text(path: &std::path::Path, filename: &str) -> String {
    let ext = filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "md" | "markdown" | "txt" | "csv" | "html" | "htm" | "json" | "xml" | "log"
            | "yaml" | "yml" | "pdf" | "docx" | "pptx" | "xlsx" | "epub"
    ) {
        return String::new();
    }
    // 文本类直接读；PDF/Office/EPUB 复用文档装载层（anydoc / pdf-inspector）。
    if matches!(ext.as_str(), "pdf" | "docx" | "pptx" | "xlsx" | "epub") {
        return crate::core::document::loader::load_document(path, filename)
            .map(|doc| doc.text.chars().take(20_000).collect())
            .unwrap_or_default();
    }
    std::fs::read_to_string(path)
        .map(|s| s.chars().take(20_000).collect())
        .unwrap_or_default()
}

fn split_addresses(value: &str) -> Vec<String> {
    value
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod utf7_tests {
    use super::decode_modified_utf7;

    #[test]
    fn decodes_netease_folder_names() {
        assert_eq!(decode_modified_utf7("&g0l6P3ux-"), "草稿箱");
        assert_eq!(decode_modified_utf7("&XfJT0ZAB-"), "已发送");
        assert_eq!(decode_modified_utf7("&-"), "&");
        assert_eq!(decode_modified_utf7("Archive"), "Archive");
    }
}

#[cfg(test)]
mod mojibake_tests {
    use super::repair_mojibake;

    #[test]
    fn repairs_utf8_decoded_as_latin1() {
        // UTF-8 "你好" 被按 Latin-1 解码后的典型结果
        let broken: String = "你好".as_bytes().iter().map(|&b| b as char).collect();
        assert_eq!(repair_mojibake(&broken), "你好");
        assert_eq!(repair_mojibake("你好"), "你好");
    }
}
