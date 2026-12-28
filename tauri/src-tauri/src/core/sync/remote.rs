use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::StreamExt;
use reqwest::{Client, Method, StatusCode, Url};
use roxmltree::Document;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;
use tokio_util::io::ReaderStream;

use super::types::{GoogleTokens, RemoteEntry};

#[async_trait]
pub trait RemoteProvider: Send + Sync {
    async fn list(&self) -> Result<Vec<RemoteEntry>, String>;
    async fn download(&self, entry: &RemoteEntry, dest: &Path) -> Result<(), String>;
    async fn upload(&self, rel_path: &str, local: &Path) -> Result<RemoteEntry, String>;
    async fn upload_with_existing(
        &self,
        rel_path: &str,
        local: &Path,
        existing: Option<&RemoteEntry>,
    ) -> Result<RemoteEntry, String> {
        let _ = existing;
        self.upload(rel_path, local).await
    }
    async fn ensure_dir(&self, rel_path: &str) -> Result<(), String>;
    /// 用远端列表预热目录缓存，避免上传时重复探测/创建目录。
    async fn seed_remote_dirs(&self, _dirs: &[RemoteEntry]) {}
    async fn delete(&self, entry: &RemoteEntry) -> Result<(), String>;
}

pub enum RemoteClient {
    WebDav(WebDavClient),
    Google(GoogleClient),
}

#[async_trait]
impl RemoteProvider for RemoteClient {
    async fn list(&self) -> Result<Vec<RemoteEntry>, String> {
        match self {
            Self::WebDav(p) => p.list().await,
            Self::Google(p) => p.list().await,
        }
    }
    async fn download(&self, entry: &RemoteEntry, dest: &Path) -> Result<(), String> {
        match self {
            Self::WebDav(p) => p.download(entry, dest).await,
            Self::Google(p) => p.download(entry, dest).await,
        }
    }
    async fn upload(&self, rel_path: &str, local: &Path) -> Result<RemoteEntry, String> {
        match self {
            Self::WebDav(p) => p.upload(rel_path, local).await,
            Self::Google(p) => p.upload(rel_path, local).await,
        }
    }
    async fn upload_with_existing(
        &self,
        rel_path: &str,
        local: &Path,
        existing: Option<&RemoteEntry>,
    ) -> Result<RemoteEntry, String> {
        match self {
            Self::WebDav(p) => p.upload(rel_path, local).await,
            Self::Google(p) => p.upload_with_existing(rel_path, local, existing).await,
        }
    }
    async fn ensure_dir(&self, rel_path: &str) -> Result<(), String> {
        match self {
            Self::WebDav(p) => p.ensure_dir(rel_path).await,
            Self::Google(p) => p.ensure_dir(rel_path).await,
        }
    }
    async fn seed_remote_dirs(&self, dirs: &[RemoteEntry]) {
        match self {
            Self::WebDav(p) => p.seed_remote_dirs(dirs).await,
            Self::Google(p) => p.seed_remote_dirs(dirs).await,
        }
    }
    async fn delete(&self, entry: &RemoteEntry) -> Result<(), String> {
        match self {
            Self::WebDav(p) => p.delete(entry).await,
            Self::Google(p) => p.delete(entry).await,
        }
    }
}

// ─────────────────────────── WebDAV ───────────────────────────

pub struct WebDavClient {
    client: Client,
    base: Url,
    username: String,
    password: String,
    created_dirs: tokio::sync::Mutex<HashSet<String>>,
}

impl WebDavClient {
    pub fn new(url: &str, username: &str, password: &str) -> Result<Self, String> {
        let mut base = Url::parse(url).map_err(|e| format!("WebDAV 地址无效: {e}"))?;
        let host = base.host_str().unwrap_or("").to_string();
        if base.scheme() != "https" && host != "127.0.0.1" && host != "localhost" {
            return Err("WebDAV 必须使用 HTTPS（本地调试地址除外）".into());
        }
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            base,
            username: username.to_string(),
            password: password.to_string(),
            created_dirs: tokio::sync::Mutex::new(HashSet::new()),
        })
    }

    fn auth(&self) -> (String, String) {
        (self.username.clone(), self.password.clone())
    }

    fn url_for(&self, rel: &str) -> Result<Url, String> {
        let mut url = self.base.clone();
        let parts: Vec<&str> = rel.trim_matches('/').split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Ok(url);
        }
        for part in &parts {
            if *part == "." || *part == ".." {
                return Err("非法远端路径".into());
            }
        }
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| "WebDAV 地址不能作为目录基址".to_string())?;
            segments.pop_if_empty();
            for part in parts {
                segments.push(part);
            }
        }
        Ok(url)
    }

    async fn propfind(&self, rel: &str) -> Result<String, String> {
        let url = self.url_for(rel)?;
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop>
<d:resourcetype/><d:getcontentlength/><d:getlastmodified/><d:getetag/>
</d:prop></d:propfind>"#;
        let (user, pass) = self.auth();
        let resp = self
            .client
            .request(Method::from_bytes(b"PROPFIND").map_err(|e| e.to_string())?, url)
            .basic_auth(user, Some(pass))
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("WebDAV PROPFIND 失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("WebDAV PROPFIND HTTP {}", resp.status()));
        }
        resp.text().await.map_err(|e| e.to_string())
    }

    fn rel_from_href(&self, href: &str) -> Option<String> {
        let full = Url::parse(href).ok().or_else(|| self.base.join(href).ok())?;
        let base_path = self.base.path().trim_end_matches('/');
        let mut path = full.path().to_string();
        if !base_path.is_empty() && path.starts_with(base_path) {
            path = path[base_path.len()..].to_string();
        } else if !base_path.is_empty() {
            return None;
        }
        let decoded = percent_encoding::percent_decode_str(path.trim_start_matches('/'))
            .decode_utf8()
            .ok()?
            .to_string();
        let decoded = decoded.trim_end_matches('/').to_string();
        if decoded.split('/').any(|p| p == ".." || p == ".") {
            return None;
        }
        if decoded.is_empty() {
            None
        } else {
            Some(decoded)
        }
    }

    async fn stat_rev(&self, rel_path: &str) -> Option<String> {
        let xml = self.propfind(rel_path).await.ok()?;
        let doc = Document::parse(&xml).ok()?;
        for response in doc.descendants().filter(|n| n.tag_name().name() == "response") {
            for prop in response.descendants().filter(|n| n.tag_name().name() == "prop") {
                if let Some(n) = prop.descendants().find(|n| n.tag_name().name() == "getetag") {
                    let v = n.text().unwrap_or("").trim_matches('"');
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
                if let Some(n) = prop.descendants().find(|n| n.tag_name().name() == "getlastmodified") {
                    if let Some(v) = n.text() {
                        return Some(v.to_string());
                    }
                }
            }
        }
        None
    }

    async fn list_dir(&self, rel: &str) -> Result<Vec<RemoteEntry>, String> {        let xml = self.propfind(rel).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("WebDAV XML 解析失败: {e}"))?;
        let mut out = Vec::new();
        for response in doc.descendants().filter(|n| n.tag_name().name() == "response") {
            let href = response
                .descendants()
                .find(|n| n.tag_name().name() == "href")
                .and_then(|n| n.text())
                .unwrap_or("");
            let Some(rel_path) = self.rel_from_href(href) else { continue };
            if rel_path == rel.trim_end_matches('/') {
                continue;
            }
            let mut is_dir = false;
            let mut size = 0u64;
            let mut rev = String::new();
            for propstat in response.descendants().filter(|n| n.tag_name().name() == "propstat") {
                for prop in propstat.descendants().filter(|n| n.tag_name().name() == "prop") {
                    if prop.descendants().any(|n| n.tag_name().name() == "collection") {
                        is_dir = true;
                    }
                    if let Some(n) = prop.descendants().find(|n| n.tag_name().name() == "getcontentlength") {
                        size = n.text().and_then(|v| v.parse().ok()).unwrap_or(0);
                    }
                    if let Some(n) = prop.descendants().find(|n| n.tag_name().name() == "getetag") {
                        rev = n.text().unwrap_or("").trim_matches('"').to_string();
                    }
                    if rev.is_empty() {
                        if let Some(n) = prop.descendants().find(|n| n.tag_name().name() == "getlastmodified") {
                            rev = n.text().unwrap_or("").to_string();
                        }
                    }
                }
            }
            out.push(RemoteEntry {
                rel_path,
                kind: if is_dir { "dir".into() } else { "file".into() },
                size,
                rev,
                id: String::new(),
            });
        }
        Ok(out)
    }

    async fn ensure_dir(&self, rel_path: &str) -> Result<(), String> {
        let key = rel_path.trim_matches('/');
        if key.is_empty() {
            return Ok(());
        }
        if self.created_dirs.lock().await.contains(key) {
            return Ok(());
        }
        let mut current = String::new();
        for part in key.split('/').filter(|p| !p.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            let url = self.url_for(&current)?;
            let (user, pass) = self.auth();
            let resp = self
                .client
                .request(Method::from_bytes(b"MKCOL").map_err(|e| e.to_string())?, url)
                .basic_auth(user, Some(pass))
                .send()
                .await
                .map_err(|e| format!("WebDAV MKCOL 失败: {e}"))?;
            if !resp.status().is_success()
                && resp.status() != StatusCode::METHOD_NOT_ALLOWED
                && resp.status() != StatusCode::CONFLICT
            {
                return Err(format!("WebDAV 创建目录失败 HTTP {}", resp.status()));
            }
        }
        self.created_dirs.lock().await.insert(key.to_string());
        Ok(())
    }

    async fn put_file(&self, rel_path: &str, local: &Path) -> Result<reqwest::Response, String> {
        let file = tokio::fs::File::open(local)
            .await
            .map_err(|e| format!("读取本地文件失败: {e}"))?;
        let size = file
            .metadata()
            .await
            .map_err(|e| format!("读取本地文件信息失败: {e}"))?
            .len();
        let (user, pass) = self.auth();
        self.client
            .put(self.url_for(rel_path)?)
            .basic_auth(user, Some(pass))
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
            .send()
            .await
            .map_err(|e| format!("WebDAV 上传失败: {e}"))
    }

    async fn list_sequential(&self) -> Result<Vec<RemoteEntry>, String> {
        let mut result = Vec::new();
        let mut dirs = vec![String::new()];
        let mut guard = 0usize;
        while let Some(dir) = dirs.pop() {
            guard += 1;
            if guard > 10_000 {
                return Err("WebDAV 目录层级过深".into());
            }
            for entry in self.list_dir(&dir).await? {
                if entry.kind == "dir" {
                    dirs.push(entry.rel_path.clone());
                }
                result.push(entry);
            }
        }
        Ok(result)
    }
}

#[async_trait]
impl RemoteProvider for WebDavClient {
    async fn list(&self) -> Result<Vec<RemoteEntry>, String> {
        let batch_size = list_batch_size();
        if batch_size <= 1 {
            return self.list_sequential().await;
        }
        let mut result = Vec::new();
        let mut dirs = vec![String::new()];
        let mut guard = 0usize;
        while !dirs.is_empty() {
            let take = dirs.len().min(batch_size);
            let batch: Vec<String> = dirs.drain(..take).collect();
            let responses = join_all(batch.iter().map(|dir| self.list_dir(dir))).await;
            for (dir, response) in batch.iter().zip(responses) {
                guard += 1;
                if guard > 10_000 {
                    return Err("WebDAV 目录层级过深".into());
                }
                let entries = match response {
                    Ok(entries) => entries,
                    Err(e) => {
                        log::warn!("[云同步] WebDAV 并行列目录失败，回退串行：{dir}: {e}");
                        return self.list_sequential().await;
                    }
                };
                for entry in entries {
                    if entry.kind == "dir" {
                        dirs.push(entry.rel_path.clone());
                    }
                    result.push(entry);
                }
            }
        }
        Ok(result)
    }

    async fn download(&self, entry: &RemoteEntry, dest: &Path) -> Result<(), String> {
        let (user, pass) = self.auth();
        let resp = self
            .client
            .get(self.url_for(&entry.rel_path)?)
            .basic_auth(user, Some(pass))
            .send()
            .await
            .map_err(|e| format!("WebDAV 下载失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("WebDAV 下载 HTTP {}", resp.status()));
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
        }
        let tmp = dest.with_extension(format!(
            "{}.part",
            dest.extension().and_then(|s| s.to_str()).unwrap_or("tmp")
        ));
        let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?;
        let mut stream = resp.bytes_stream();
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        tokio::fs::rename(&tmp, dest).await.map_err(|e| e.to_string())
    }

    async fn upload(&self, rel_path: &str, local: &Path) -> Result<RemoteEntry, String> {
        let parent = rel_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        if !parent.is_empty() {
            self.ensure_dir(parent).await?;
        }
        let size = tokio::fs::metadata(local)
            .await
            .map_err(|e| format!("读取本地文件信息失败: {e}"))?
            .len();
        let mut resp = self.put_file(rel_path, local).await?;
        if !resp.status().is_success()
            && matches!(resp.status(), StatusCode::NOT_FOUND | StatusCode::CONFLICT)
            && !parent.is_empty()
        {
            // 缓存可能落后于远端（目录被外部删除）：清除缓存后重建目录并重试一次。
            self.created_dirs.lock().await.remove(parent);
            self.ensure_dir(parent).await?;
            resp = self.put_file(rel_path, local).await?;
        }
        if !resp.status().is_success() {
            return Err(format!("WebDAV 上传 HTTP {}", resp.status()));
        }
        let rev = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_matches('"')
            .to_string();
        let rev = if rev.is_empty() {
            self.stat_rev(rel_path).await.unwrap_or_default()
        } else {
            rev
        };
        Ok(RemoteEntry {
            rel_path: rel_path.to_string(),
            kind: "file".into(),
            size,
            rev,
            id: String::new(),
        })
    }

    async fn ensure_dir(&self, rel_path: &str) -> Result<(), String> {
        WebDavClient::ensure_dir(self, rel_path).await
    }

    async fn seed_remote_dirs(&self, dirs: &[RemoteEntry]) {
        let mut cache = self.created_dirs.lock().await;
        for dir in dirs {
            let key = dir.rel_path.trim_matches('/');
            if !key.is_empty() {
                cache.insert(key.to_string());
            }
        }
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<(), String> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let trash_dir = format!(".mdgo-trash/{stamp}");
        self.ensure_dir(&trash_dir).await?;
        let dest_rel = format!("{}/{}", trash_dir, entry.rel_path.trim_start_matches('/'));
        if let Some((parent, _)) = dest_rel.rsplit_once('/') {
            self.ensure_dir(parent).await?;
        }
        let destination = self.url_for(&dest_rel)?;
        let (user, pass) = self.auth();
        let resp = self
            .client
            .request(Method::from_bytes(b"MOVE").map_err(|e| e.to_string())?, self.url_for(&entry.rel_path)?)
            .basic_auth(user, Some(pass))
            .header("Destination", destination.as_str())
            .header("Overwrite", "T")
            .send()
            .await
            .map_err(|e| format!("WebDAV MOVE 失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "WebDAV 删除需先移动到回收站，但 MOVE 失败 HTTP {}",
                resp.status()
            ));
        }
        Ok(())
    }
}

// ─────────────────────────── Google Drive ───────────────────────────

pub struct GoogleClient {
    client: Client,
    client_id: String,
    client_secret: String,
    tokens: tokio::sync::Mutex<GoogleTokens>,
    root_folder: String,
    folder_cache: tokio::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl GoogleClient {
    pub fn new(
        client_id: String,
        client_secret: String,
        tokens: GoogleTokens,
        root_folder: String,
    ) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .expect("google client");
        Self {
            client,
            client_id,
            client_secret,
            tokens: tokio::sync::Mutex::new(tokens),
            root_folder,
            folder_cache: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    async fn access_token(&self) -> Result<String, String> {
        let mut tokens = self.tokens.lock().await;
        let now = chrono::Utc::now().timestamp();
        if !tokens.access_token.is_empty() && tokens.expires_at > now + 60 {
            return Ok(tokens.access_token.clone());
        }
        if tokens.refresh_token.is_empty() {
            return Err("Google 授权已过期，请重新授权".into());
        }
        let resp = self
            .client
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("refresh_token", tokens.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Google token 刷新失败 HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let access = json.get("access_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if access.is_empty() {
            return Err("Google token 刷新返回空 access_token".into());
        }
        let expires = json.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
        tokens.access_token = access.clone();
        tokens.expires_at = now + expires;
        Ok(access)
    }

    async fn find_child(&self, parent: &str, name: &str, is_dir: bool) -> Result<Option<String>, String> {
        let token = self.access_token().await?;
        let q = if is_dir {
            format!("'{}' in parents and name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false", parent, name.replace('\'', "\\'"))
        } else {
            format!("'{}' in parents and name = '{}' and trashed = false", parent, name.replace('\'', "\\'"))
        };
        let resp = self
            .client
            .get("https://www.googleapis.com/drive/v3/files")
            .bearer_auth(token)
            .query(&[
                ("q", q.as_str()),
                ("fields", "files(id,name,mimeType,size,modifiedTime,md5Checksum)"),
                ("pageSize", "10"),
            ])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Google files.list HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        Ok(json
            .get("files")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|f| f.get("id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()))
    }

    async fn ensure_folder(&self, path: &str) -> Result<String, String> {
        if let Some(id) = self.folder_cache.lock().await.get(path).cloned() {
            return Ok(id);
        }
        let mut parent = "root".to_string();
        let mut current = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            if let Some(id) = self.folder_cache.lock().await.get(&current).cloned() {
                parent = id;
                continue;
            }
            let found = self.find_child(&parent, part, true).await?;
            let id = match found {
                Some(id) => id,
                None => {
                    let token = self.access_token().await?;
                    let resp = self
                        .client
                        .post("https://www.googleapis.com/drive/v3/files")
                        .bearer_auth(token)
                        .json(&serde_json::json!({
                            "name": part,
                            "mimeType": "application/vnd.google-apps.folder",
                            "parents": [parent]
                        }))
                        .send()
                        .await
                        .map_err(|e| e.to_string())?;
                    if !resp.status().is_success() {
                        return Err(format!("Google 创建文件夹 HTTP {}", resp.status()));
                    }
                    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
                    json.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string()
                }
            };
            if id.is_empty() {
                return Err("Google 创建文件夹返回空 ID".into());
            }
            self.folder_cache.lock().await.insert(current.clone(), id.clone());
            parent = id;
        }
        Ok(parent)
    }

    async fn root_id(&self) -> Result<String, String> {
        self.ensure_folder(&self.root_folder).await
    }

    /// 查找任务云端根文件夹的现有 ID，不创建任何文件夹。
    /// 用于「打开云盘」：尚未首次同步（文件夹还不存在）时返回 None，由调用方回退到 Drive 首页。
    pub async fn existing_root_id(&self) -> Result<Option<String>, String> {
        let root_folder = self.root_folder.trim_matches('/');
        if root_folder.is_empty() {
            return Ok(None);
        }
        let mut parent = "root".to_string();
        let mut current = String::new();
        for part in root_folder.split('/').filter(|p| !p.is_empty()) {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            if let Some(id) = self.folder_cache.lock().await.get(&current).cloned() {
                parent = id;
                continue;
            }
            let Some(id) = self.find_child(&parent, part, true).await? else {
                return Ok(None);
            };
            self.folder_cache.lock().await.insert(current.clone(), id.clone());
            parent = id;
        }
        Ok(Some(parent))
    }

    async fn list_children(&self, parent: &str, rel: &str) -> Result<Vec<RemoteEntry>, String> {
        let token = self.access_token().await?;
        let q = format!("'{}' in parents and trashed = false", parent);
        let mut page_token: Option<String> = None;
        let mut out = Vec::new();
        loop {
            let mut req = self
                .client
                .get("https://www.googleapis.com/drive/v3/files")
                .bearer_auth(&token)
                .query(&[
                    ("q", q.as_str()),
                    ("fields", "nextPageToken,files(id,name,mimeType,size,modifiedTime,md5Checksum)"),
                    ("pageSize", "1000"),
                ]);
            if let Some(t) = &page_token {
                req = req.query(&[("pageToken", t.as_str())]);
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("Google files.list HTTP {}", resp.status()));
            }
            let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if let Some(files) = json.get("files").and_then(|v| v.as_array()) {
                for file in files {
                    let name = file.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let id = file.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if name.is_empty() || id.is_empty() {
                        continue;
                    }
                    let is_dir = file.get("mimeType").and_then(|v| v.as_str())
                        == Some("application/vnd.google-apps.folder");
                    let mime = file.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
                    if name.contains('/') || name.contains('\\') || name == ".." || name == "." {
                        continue;
                    }
                    if !is_dir && mime.starts_with("application/vnd.google-apps.") {
                        // Google Docs/Sheets 等原生文档不能按二进制下载，跳过。
                        continue;
                    }
                    let path = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
                    let size = file.get("size").and_then(|v| v.as_str()).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let rev = file
                        .get("md5Checksum")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| file.get("modifiedTime").and_then(|v| v.as_str()).map(|s| s.to_string()))
                        .unwrap_or_default();
                    out.push(RemoteEntry {
                        rel_path: path,
                        kind: if is_dir { "dir".into() } else { "file".into() },
                        size,
                        rev,
                        id: id.to_string(),
                    });
                }
            }
            page_token = json.get("nextPageToken").and_then(|v| v.as_str()).map(|s| s.to_string());
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    async fn list_sequential(&self) -> Result<Vec<RemoteEntry>, String> {
        let root = self.root_id().await?;
        let mut result = Vec::new();
        let mut dirs = vec![(root, String::new())];
        while let Some((id, rel)) = dirs.pop() {
            for entry in self.list_children(&id, &rel).await? {
                if entry.kind == "dir" {
                    dirs.push((entry.id.clone(), entry.rel_path.clone()));
                }
                result.push(entry);
            }
        }
        Ok(result)
    }
}

#[async_trait]
impl RemoteProvider for GoogleClient {
    async fn list(&self) -> Result<Vec<RemoteEntry>, String> {
        let batch_size = list_batch_size();
        if batch_size <= 1 {
            return self.list_sequential().await;
        }
        let root = self.root_id().await?;
        let mut result = Vec::new();
        let mut dirs = vec![(root, String::new())];
        let mut guard = 0usize;
        while !dirs.is_empty() {
            let take = dirs.len().min(batch_size);
            let batch: Vec<(String, String)> = dirs.drain(..take).collect();
            let responses = join_all(
                batch
                    .iter()
                    .map(|(id, rel)| self.list_children(id, rel)),
            )
            .await;
            for ((id, rel), response) in batch.into_iter().zip(responses) {
                guard += 1;
                if guard > 10_000 {
                    return Err("Google Drive 目录层级过深".into());
                }
                let entries = match response {
                    Ok(entries) => entries,
                    Err(e) => {
                        log::warn!("[云同步] Google 并行列目录失败，回退串行：{rel}: {e}");
                        return self.list_sequential().await;
                    }
                };
                for entry in entries {
                    if entry.kind == "dir" {
                        dirs.push((entry.id.clone(), entry.rel_path.clone()));
                    }
                    result.push(entry);
                }
                let _ = id;
            }
        }
        Ok(result)
    }

    async fn download(&self, entry: &RemoteEntry, dest: &Path) -> Result<(), String> {
        let token = self.access_token().await?;
        let resp = self
            .client
            .get(format!("https://www.googleapis.com/drive/v3/files/{}", entry.id))
            .bearer_auth(token)
            .query(&[("alt", "media")])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Google 下载 HTTP {}", resp.status()));
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
        }
        let tmp = dest.with_extension("mdgo-part");
        let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?;
        let mut stream = resp.bytes_stream();
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        tokio::fs::rename(&tmp, dest).await.map_err(|e| e.to_string())
    }

    async fn upload(&self, rel_path: &str, local: &Path) -> Result<RemoteEntry, String> {
        google_upload(self, rel_path, local, None, true).await
    }

    async fn upload_with_existing(
        &self,
        rel_path: &str,
        local: &Path,
        existing: Option<&RemoteEntry>,
    ) -> Result<RemoteEntry, String> {
        let result = google_upload(self, rel_path, local, existing, false).await;
        match (result, existing) {
            (Err(error), Some(_)) if error.contains("HTTP 404") => {
                // 远端文件可能在列表后被删除：回退为查找/新建。
                google_upload(self, rel_path, local, None, true).await
            }
            (result, _) => result,
        }
    }

    async fn ensure_dir(&self, rel_path: &str) -> Result<(), String> {
        let rel = rel_path.trim_matches('/');
        let path = if rel.is_empty() {
            self.root_folder.clone()
        } else {
            format!("{}/{}", self.root_folder, rel)
        };
        self.ensure_folder(&path).await?;
        Ok(())
    }

    async fn seed_remote_dirs(&self, dirs: &[RemoteEntry]) {
        let mut cache = self.folder_cache.lock().await;
        for dir in dirs {
            if dir.id.is_empty() || dir.rel_path.is_empty() {
                continue;
            }
            cache.insert(
                format!("{}/{}", self.root_folder.trim_end_matches('/'), dir.rel_path),
                dir.id.clone(),
            );
        }
    }

    async fn delete(&self, entry: &RemoteEntry) -> Result<(), String> {
        if entry.id.is_empty() {
            return Err("Google 文件缺少 ID，无法删除".into());
        }
        let token = self.access_token().await?;
        let resp = self
            .client
            .patch(format!("https://www.googleapis.com/drive/v3/files/{}", entry.id))
            .bearer_auth(token)
            .json(&serde_json::json!({"trashed": true}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Google 移至回收站 HTTP {}", resp.status()));
        }
        Ok(())
    }
}

async fn google_upload(
    client: &GoogleClient,
    rel_path: &str,
    local: &Path,
    existing_override: Option<&RemoteEntry>,
    lookup_existing: bool,
) -> Result<RemoteEntry, String> {
    let parent_rel = rel_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let parent = if parent_rel.is_empty() {
        client.root_id().await?
    } else {
        client
            .ensure_folder(&format!("{}/{}", client.root_folder, parent_rel))
            .await?
    };
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let size = tokio::fs::metadata(local)
        .await
        .map_err(|e| e.to_string())?
        .len();
    let token = client.access_token().await?;
    let existing = match existing_override {
        Some(entry) if !entry.id.is_empty() => Some(entry.id.clone()),
        Some(_) => None,
        None if lookup_existing => client.find_child(&parent, name, false).await?,
        None => None,
    };
    let metadata = if existing.is_some() {
        serde_json::json!({"name": name})
    } else {
        serde_json::json!({"name": name, "parents": [parent]})
    };

    // Drive multipart 适合小文件；超过 4 MiB 使用 resumable，避免 5 MiB 限制。
    if size > 4 * 1024 * 1024 {
        let init_url = match &existing {
            Some(id) => format!("https://www.googleapis.com/upload/drive/v3/files/{}?uploadType=resumable&fields=id,name,size,modifiedTime,md5Checksum", id),
            None => "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&fields=id,name,size,modifiedTime,md5Checksum".to_string(),
        };
        let init = if existing.is_some() {
            client.client.patch(init_url)
        } else {
            client.client.post(init_url)
        };
        let init = init
            .bearer_auth(&token)
            .header("X-Upload-Content-Type", "application/octet-stream")
            .header("X-Upload-Content-Length", size.to_string())
            .json(&metadata)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !init.status().is_success() {
            return Err(format!("Google 初始化 resumable 上传 HTTP {}", init.status()));
        }
        let location = init
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "Google 未返回 resumable 上传地址".to_string())?
            .to_string();
        let file = tokio::fs::File::open(local)
            .await
            .map_err(|e| format!("读取本地文件失败: {e}"))?;
        let resp = client
            .client
            .put(location)
            .bearer_auth(&token)
            .header("Content-Type", "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Google 上传 HTTP {}", resp.status()));
        }
        let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let id = json.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let rev = json
            .get("md5Checksum")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| json.get("modifiedTime").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .unwrap_or_default();
        return Ok(RemoteEntry { rel_path: rel_path.to_string(), kind: "file".into(), size, rev, id });
    }

    let bytes = tokio::fs::read(local).await.map_err(|e| e.to_string())?;

    let form = reqwest::multipart::Form::new()
        .part(
            "metadata",
            reqwest::multipart::Part::text(metadata.to_string())
                .mime_str("application/json; charset=UTF-8")
                .map_err(|e| e.to_string())?,
        )
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes)
                .file_name(name.to_string())
                .mime_str("application/octet-stream")
                .map_err(|e| e.to_string())?,
        );
    let url = match &existing {
        Some(id) => format!("https://www.googleapis.com/upload/drive/v3/files/{}?uploadType=multipart&fields=id,name,size,modifiedTime,md5Checksum", id),
        None => "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,name,size,modifiedTime,md5Checksum".to_string(),
    };
    let request = if existing.is_some() {
        client.client.patch(url)
    } else {
        client.client.post(url)
    };
    let resp = request
        .bearer_auth(&token)
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Google 上传 HTTP {}", resp.status()));
    }
    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let id = json.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let rev = json
        .get("md5Checksum")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| json.get("modifiedTime").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_default();
    Ok(RemoteEntry {
        rel_path: rel_path.to_string(),
        kind: "file".into(),
        size,
        rev,
        id,
    })
}

fn list_batch_size() -> usize {
    std::env::var("MDGO_SYNC_LIST_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|v| v.clamp(1, 20))
        .unwrap_or(8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webdav_url_encoding_and_href() {
        let c = WebDavClient::new("https://example.com/dav/", "u", "p").unwrap();
        assert_eq!(c.url_for("a/中文.md").unwrap().as_str(), "https://example.com/dav/a/%E4%B8%AD%E6%96%87.md");
        assert_eq!(c.rel_from_href("/dav/foo/bar%20b.md").as_deref(), Some("foo/bar b.md"));
        assert_eq!(c.rel_from_href("/dav/../escape").as_deref(), None);
        assert!(WebDavClient::new("http://example.com/dav/", "u", "p").is_err());
    }
}
