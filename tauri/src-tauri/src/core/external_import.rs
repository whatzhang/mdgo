//! 库外文档“另存入文档库”的受控导入。
//!
//! 顺序很重要：先准备成功复制到 `mdgo_assets/imported/` 的资源，再原子写入文档。
//! 单个资源读取/写入失败时保留该处原引用，不阻断文档保存；最终文档写入失败时清理
//! 本次新建的未引用资源。解析只覆盖有明确引用语法的格式，不做全文件字符串替换。

use regex::{Captures, Regex};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const MAX_ASSET_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedAsset {
    pub reference: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub relative_path: String,
    pub imported_assets: usize,
    pub skipped_assets: Vec<SkippedAsset>,
    pub created_assets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Embedded,
    Link,
}

struct ImportCtx<'a> {
    library_root: &'a Path,
    source_dir: &'a Path,
    target_dir_rel: &'a str,
    resolved: HashMap<PathBuf, Option<String>>,
    created: Vec<PathBuf>,
    imported_assets: usize,
    skipped: Vec<SkippedAsset>,
}

impl<'a> ImportCtx<'a> {
    fn skipped(&mut self, reference: &str, reason: impl Into<String>) {
        let reason = reason.into();
        if !self.skipped.iter().any(|s| s.reference == reference && s.reason == reason) {
            self.skipped.push(SkippedAsset { reference: reference.to_string(), reason });
        }
    }

    fn import_ref(&mut self, raw: &str, kind: RefKind) -> Option<String> {
        let raw_trim = raw.trim();
        if raw_trim.is_empty() || raw_trim.starts_with('#') || raw_trim.starts_with("//") {
            return None;
        }
        let (path_part, suffix) = split_url_suffix(raw_trim);
        let lower = path_part.to_ascii_lowercase();
        if lower.starts_with("data:") || lower.starts_with("blob:") || lower.starts_with("mailto:") {
            return None;
        }
        let mut local_part = path_part.to_string();
        if lower.starts_with("file:") {
            local_part = decode_file_url(&local_part)?;
        } else if has_remote_scheme(&local_part) {
            return None;
        }
        let decoded = percent_decode_utf8(&local_part)?;
        let candidate = PathBuf::from(decoded.replace('/', std::path::MAIN_SEPARATOR_STR));
        let abs = if candidate.is_absolute() {
            candidate
        } else {
            self.source_dir.join(candidate)
        };
        let Ok(canon) = fs::canonicalize(&abs) else {
            self.skipped(raw_trim, "无法定位本地引用");
            return None;
        };
        let Ok(meta) = fs::metadata(&canon) else {
            self.skipped(raw_trim, "无法读取资源元信息");
            return None;
        };
        if !meta.is_file() {
            self.skipped(raw_trim, "引用目标不是普通文件");
            return None;
        }
        if kind == RefKind::Link && !is_link_attachment(&canon) {
            return None;
        }
        if meta.len() > MAX_ASSET_BYTES {
            self.skipped(raw_trim, "资源超过大小上限");
            return None;
        }
        if let Some(cached) = self.resolved.get(&canon) {
            return cached.clone().map(|p| format!("{}{}", p, suffix));
        }

        let asset_url = match self.asset_url_for_existing(&canon) {
            Some(url) => url,
            None => match self.copy_asset(&canon, &meta) {
                Ok(url) => url,
                Err(reason) => {
                    self.skipped(raw_trim, reason);
                    self.resolved.insert(canon, None);
                    return None;
                }
            },
        };
        self.imported_assets += 1;
        self.resolved.insert(canon, Some(asset_url.clone()));
        Some(format!("{}{}", asset_url, suffix))
    }

    fn asset_url_for_existing(&self, canon: &Path) -> Option<String> {
        let assets_root = self.library_root.join("mdgo_assets");
        let assets_root = fs::canonicalize(assets_root).ok()?;
        let rel = canon.strip_prefix(&assets_root).ok()?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        let asset_rel = format!("mdgo_assets/{}", rel);
        Some(encode_doc_path(&relative_url(self.target_dir_rel, &asset_rel)))
    }

    fn copy_asset(&mut self, canon: &Path, _meta: &fs::Metadata) -> Result<String, String> {
        let bytes = fs::read(canon).map_err(|_| "读取引用资源失败".to_string())?;
        // read 后再次确认大小上限，防检查后文件被外部替换成大文件。
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err("资源超过大小上限".to_string());
        }
        let digest = hex_sha256(&bytes);
        let name = safe_file_name(canon.file_name().and_then(|n| n.to_str()).unwrap_or("resource"));
        let asset_root = self.library_root.join("mdgo_assets").join("imported");
        let dir = asset_root.join(&digest[..32]);
        let dest = dir.join(&name);
        if !dest.exists() {
            fs::create_dir_all(&dir).map_err(|_| "创建资产目录失败".to_string())?;
            let tmp = dir.join(format!(".{}.{}.tmp", name, std::process::id()));
            let result = (|| -> Result<(), String> {
                let mut f = fs::File::create(&tmp).map_err(|_| "创建资产临时文件失败".to_string())?;
                f.write_all(&bytes).map_err(|_| "写入资产临时文件失败".to_string())?;
                f.sync_all().map_err(|_| "刷盘资产失败".to_string())?;
                drop(f);
                fs::rename(&tmp, &dest).map_err(|_| "资产落盘失败".to_string())?;
                Ok(())
            })();
            if let Err(e) = result {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            self.created.push(dest.clone());
        } else if fs::read(&dest).ok().as_deref() != Some(bytes.as_slice()) {
            // 摘要前缀碰撞/无关同名不同内容：绝对不覆盖已有文件，改用独立名。
            let alt = dir.join(format!("{}-{}", &digest[32..48], name));
            if !alt.exists() {
                fs::create_dir_all(&dir).map_err(|_| "创建资产目录失败".to_string())?;
                write_atomic(&alt, &bytes).map_err(|_| "写入资产失败".to_string())?;
                self.created.push(alt.clone());
            } else if fs::read(&alt).ok().as_deref() != Some(bytes.as_slice()) {
                return Err("资产命名冲突".to_string());
            }
            let rel = format!(
                "mdgo_assets/imported/{}/{}",
                &digest[..32],
                alt.file_name().and_then(|n| n.to_str()).unwrap_or("resource")
            );
            return Ok(encode_doc_path(&relative_url(self.target_dir_rel, &rel)));
        }
        let rel = format!("mdgo_assets/imported/{}/{}", &digest[..32], name);
        Ok(encode_doc_path(&relative_url(self.target_dir_rel, &rel)))
    }
}

/// 导入一个库外文档。`content_override` 是编辑器中已确认要保存的文本；没有时读原文件字节。
pub fn import_into_library(
    source: &Path,
    library_root: &Path,
    target_rel_path: &str,
    content_override: Option<&str>,
    overwrite: bool,
) -> Result<ImportReport, String> {
    let source = fs::canonicalize(source).map_err(|e| format!("原文件不可访问: {}", e))?;
    if !source.is_file() {
        return Err("原文件不是普通文件".to_string());
    }
    let library_root = fs::canonicalize(library_root).map_err(|e| format!("文档库不可访问: {}", e))?;
    if !library_root.is_dir() {
        return Err("文档库路径不是目录".to_string());
    }
    let target_rel_path = normalize_rel_path(target_rel_path)?;
    let target_abs = library_root.join(&target_rel_path);
    let target_dir = target_abs.parent().ok_or_else(|| "无法确定目标目录".to_string())?;
    let target_dir_canon = fs::canonicalize(target_dir).map_err(|e| format!("目标目录不存在: {}", e))?;
    if !target_dir_canon.starts_with(&library_root) {
        return Err("目标目录不在当前文档库内".to_string());
    }
    let target_name = target_abs.file_name().and_then(|n| n.to_str()).ok_or_else(|| "目标文件名无效".to_string())?;
    let source_ext = extension_lower(&source);
    let target_ext = Path::new(target_name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if target_ext != source_ext {
        return Err("另存不能改变文件类型，扩展名必须与原文件一致".to_string());
    }
    if target_abs.exists() && !overwrite {
        return Err("TARGET_EXISTS: 目标文件已存在".to_string());
    }
    let original = fs::read(&source).map_err(|e| format!("读取原文件失败: {}", e))?;
    let bytes = content_override.map(|s| s.as_bytes().to_vec()).unwrap_or(original);
    let target_dir_rel = parent_rel(&target_rel_path);

    let mut ctx = ImportCtx {
        library_root: &library_root,
        source_dir: source.parent().unwrap_or(Path::new(".")),
        target_dir_rel: &target_dir_rel,
        resolved: HashMap::new(),
        created: Vec::new(),
        imported_assets: 0,
        skipped: Vec::new(),
    };
    let final_bytes = if is_rewritable_format(&source_ext) {
        match String::from_utf8(bytes) {
            Ok(text) => {
                let rewritten = rewrite_document(&source_ext, &text, &mut ctx);
                rewritten.into_bytes()
            }
            Err(e) => e.into_bytes(), // 非 UTF-8：不猜文本引用，按原字节保存
        }
    } else {
        bytes
    };

    if let Err(e) = write_atomic(&target_abs, &final_bytes) {
        for p in &ctx.created {
            let _ = fs::remove_file(p);
        }
        return Err(e);
    }
    Ok(ImportReport {
        relative_path: target_rel_path,
        imported_assets: ctx.imported_assets,
        skipped_assets: ctx.skipped,
        created_assets: ctx
            .created
            .iter()
            .filter_map(|p| p.strip_prefix(&library_root).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect(),
    })
}

/// 清理已成功导入但文档最终打开失败时不再引用的资产（由前端确认新文件未保存后调用）。
#[tauri::command]
pub fn external_cleanup_imported_assets(library_root: String, assets: Vec<String>) -> Result<(), String> {
    let root = fs::canonicalize(&library_root).map_err(|e| e.to_string())?;
    for rel in assets {
        let rel = normalize_rel_path(&rel)?;
        if !rel.starts_with("mdgo_assets/imported/") {
            continue;
        }
        let p = root.join(&rel);
        if let Ok(c) = fs::canonicalize(&p) {
            if c.starts_with(root.join("mdgo_assets").join("imported")) {
                let _ = fs::remove_file(c);
            }
        }
    }
    Ok(())
}

fn rewrite_document(ext: &str, text: &str, ctx: &mut ImportCtx<'_>) -> String {
    match ext {
        "md" | "markdown" | "mdown" | "mdx" => rewrite_markdown(text, ctx),
        "html" | "htm" | "xhtml" => rewrite_html(text, ctx),
        "mm" | "opml" => rewrite_outline_attrs(text, ctx),
        _ => text.to_string(),
    }
}

fn is_rewritable_format(ext: &str) -> bool {
    matches!(ext, "md" | "markdown" | "mdown" | "mdx" | "html" | "htm" | "xhtml" | "mm" | "opml")
}

fn rewrite_markdown(text: &str, ctx: &mut ImportCtx<'_>) -> String {
    // 跳过围栏代码块；行内反引号片段不参与改写。
    let mut result = String::with_capacity(text.len());
    let mut in_fence: Option<char> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let fence_char = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        if let Some(ch) = in_fence {
            result.push_str(line);
            if fence_char == Some(ch) && trimmed.starts_with(&ch.to_string().repeat(3)) {
                in_fence = None;
            }
            continue;
        }
        if let Some(ch) = fence_char {
            if trimmed.starts_with(&ch.to_string().repeat(3)) && trimmed.len() >= 3 {
                in_fence = Some(ch);
                result.push_str(line);
                continue;
            }
        }
        result.push_str(&transform_inline_code(line, |seg| rewrite_markdown_segment(seg, ctx)));
    }
    result
}

fn transform_inline_code(line: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let Some(pos) = rest.find('`') else {
            out.push_str(&f(rest));
            break;
        };
        out.push_str(&f(&rest[..pos]));
        let run = rest[pos..].chars().take_while(|c| *c == '`').count();
        let marker = "`".repeat(run);
        let after = &rest[pos + run..];
        if let Some(end) = after.find(&marker) {
            out.push_str(&marker);
            out.push_str(&after[..end]);
            out.push_str(&marker);
            rest = &after[end + run..];
        } else {
            out.push_str(rest);
            break;
        }
    }
    out
}

fn rewrite_markdown_segment(seg: &str, ctx: &mut ImportCtx<'_>) -> String {
    static INLINE: OnceLock<Regex> = OnceLock::new();
    static REFDEF: OnceLock<Regex> = OnceLock::new();
    static IMG_REF: OnceLock<Regex> = OnceLock::new();
    let inline = INLINE.get_or_init(|| {
        Regex::new(r#"(?m)(!?\[[^\]\r\n]*\]\(\s*)(?:<([^>\r\n]+)>|([^\s\)\r\n]+))((?:\s+(?:"[^"]*"|'[^']*'|\([^)]*\)))?\s*\))"#)
            .expect("markdown inline ref regex")
    });
    let refdef = REFDEF.get_or_init(|| {
        Regex::new(r#"(?m)^(\s{0,3}\[([^\]\r\n]+)\]:\s*)(?:<([^>\r\n]+)>|(\S+))"#)
            .expect("markdown reference definition regex")
    });
    let img_ref = IMG_REF.get_or_init(|| {
        Regex::new(r#"(?m)!\[[^\]\r\n]*\]\[([^\]\r\n]+)\]"#).expect("markdown image ref regex")
    });
    let mut image_labels = HashSet::new();
    for c in img_ref.captures_iter(seg) {
        if let Some(l) = c.get(1) {
            image_labels.insert(l.as_str().trim().to_ascii_lowercase());
        }
    }
    let mut out = replace_captures(seg, inline, |caps| {
        let is_image = caps.get(1).map(|m| m.as_str().starts_with('!')).unwrap_or(false);
        let (path, angle) = if let Some(p) = caps.get(2) {
            (p.as_str(), true)
        } else {
            (caps.get(3)?.as_str(), false)
        };
        let rewritten = ctx.import_ref(path, if is_image { RefKind::Embedded } else { RefKind::Link })?;
        let rendered = if angle { format!("<{}>", rewritten) } else { rewritten };
        Some(format!("{}{}{}", caps.get(1)?.as_str(), rendered, caps.get(4)?.as_str()))
    });
    out = replace_captures(&out, refdef, |caps| {
        let label = caps.get(2)?.as_str().trim().to_ascii_lowercase();
        let kind = if image_labels.contains(&label) { RefKind::Embedded } else { RefKind::Link };
        let (path, angle) = if let Some(p) = caps.get(3) {
            (p.as_str(), true)
        } else {
            (caps.get(4)?.as_str(), false)
        };
        let rewritten = ctx.import_ref(path, kind)?;
        let rendered = if angle { format!("<{}>", rewritten) } else { rewritten };
        Some(format!("{}{}", caps.get(1)?.as_str(), rendered))
    });
    rewrite_html(&out, ctx)
}

fn rewrite_html(text: &str, ctx: &mut ImportCtx<'_>) -> String {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        Regex::new(r#"(?is)<(img|source|video|audio|track|embed|object|a)\b[^>]*>"#).expect("html tag regex")
    });
    let attr = ATTR.get_or_init(|| {
        Regex::new(r#"(?is)\b(src|href|data|poster)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("html attr regex")
    });
    replace_captures(text, tags, |caps| {
        let tag = caps.get(0)?.as_str();
        let name = caps.get(1)?.as_str().to_ascii_lowercase();
        let kind = if name == "a" { RefKind::Link } else { RefKind::Embedded };
        let rebuilt = replace_captures(tag, attr, |ac| {
            let attr_name = ac.get(1)?.as_str().to_ascii_lowercase();
            if attr_name == "href" {
                if name != "a" {
                    return None;
                }
            }
            let (value, quote) = if let Some(v) = ac.get(2) {
                (v.as_str(), '"')
            } else {
                (ac.get(3)?.as_str(), '\'')
            };
            let val = html_unescape(value);
            let rewritten = ctx.import_ref(&val, kind)?;
            let escaped = html_escape_attr(&rewritten);
            let attr_name = ac.get(1)?.as_str();
            Some(if quote == '"' {
                format!("{}=\"{}\"", attr_name, escaped)
            } else {
                format!("{}='{}'", attr_name, escaped)
            })
        });
        if rebuilt == tag { None } else { Some(rebuilt) }
    })
}

fn rewrite_outline_attrs(text: &str, ctx: &mut ImportCtx<'_>) -> String {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr = ATTR.get_or_init(|| {
        Regex::new(r#"(?is)\b(_local_images|_mubu_images|_images|images)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("outline image attribute regex")
    });
    replace_captures(text, attr, |caps| {
        let raw = caps.get(2).or_else(|| caps.get(3))?.as_str();
        let expanded = xml_unescape(raw);
        let decoded = percent_decode_utf8(&expanded).unwrap_or(expanded.clone());
        let quote = if caps.get(2).is_some() { '"' } else { '\'' };
        if let Ok(mut arr) = serde_json::from_str::<Vec<serde_json::Value>>(&decoded) {
            let mut changed = false;
            for item in &mut arr {
                let Some(uri) = item.get("uri").and_then(|v| v.as_str()).map(str::to_string) else { continue };
                if let Some(new_uri) = ctx.import_ref(&uri, RefKind::Embedded) {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("uri".to_string(), serde_json::Value::String(new_uri));
                        changed = true;
                    }
                }
            }
            if !changed {
                return None;
            }
            let json = serde_json::to_string(&arr).ok()?;
            let encoded = encode_uri_component(&json);
            Some(format!("{}={}{}{}", caps.get(1)?.as_str(), quote, xml_escape_attr(&encoded), quote))
        } else {
            let separator = if decoded.contains(';') && !decoded.contains(',') { ';' } else { ',' };
            let mut changed = false;
            let mut parts = Vec::new();
            for part in decoded.split(separator) {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                if let Some(new_p) = ctx.import_ref(p, RefKind::Embedded) {
                    parts.push(new_p);
                    changed = true;
                } else {
                    parts.push(p.to_string());
                }
            }
            if !changed {
                return None;
            }
            let joined = parts.join(&separator.to_string());
            let encoded = encode_uri_component(&joined);
            Some(format!("{}={}{}{}", caps.get(1)?.as_str(), quote, xml_escape_attr(&encoded), quote))
        }
    })
}

fn replace_captures(
    text: &str,
    re: &Regex,
    mut f: impl FnMut(&Captures<'_>) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if let Some(rep) = f(&caps) {
            out.push_str(&text[last..m.start()]);
            out.push_str(&rep);
            last = m.end();
        }
    }
    if last == 0 {
        return text.to_string();
    }
    out.push_str(&text[last..]);
    out
}

fn split_url_suffix(s: &str) -> (&str, &str) {
    match s.find(|c| c == '?' || c == '#') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

fn has_remote_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else { return false };
    if colon == 1 && s.as_bytes()[0].is_ascii_alphabetic() {
        // Windows 盘符 `C:\` / `C:/`，不是 URL scheme。
        return false;
    }
    let scheme = &s[..colon];
    !scheme.is_empty()
        && scheme.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn decode_file_url(s: &str) -> Option<String> {
    let rest = s.strip_prefix("file:")?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let decoded = percent_decode_utf8(rest)?;
    #[cfg(target_os = "windows")]
    {
        let d = decoded.trim_start_matches('/');
        if d.len() >= 2 && d.as_bytes()[1] == b':' {
            return Some(d.to_string());
        }
    }
    Some(decoded)
}

fn percent_decode_utf8(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = (bytes[i + 1] as char).to_digit(16)?;
            let l = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((h << 4) | l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn encode_doc_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '/') || !ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).as_bytes() {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn xml_escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn html_escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#39;").replace('<', "&lt;").replace('>', "&gt;")
}

fn is_link_attachment(path: &Path) -> bool {
    let ext = extension_lower(path);
    let document_ext = [
        "md", "markdown", "mdown", "mdx", "mm", "opml", "mmd", "excalidraw", "canvas", "drawio",
        "html", "htm", "xhtml", "txt", "text", "json", "jsonl", "xml", "yaml", "yml", "csv", "tsv",
        "js", "jsx", "ts", "tsx", "css", "scss", "py", "java", "c", "cpp", "h", "hpp", "cs", "go",
        "rs", "rb", "php", "swift", "kt", "scala", "sh", "bat", "cmd", "ps1", "sql", "vue", "svelte",
    ];
    !ext.is_empty() && !document_ext.contains(&ext.as_str())
}

fn safe_file_name(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() || out == "." || out == ".." {
        "resource.bin".to_string()
    } else {
        // Windows 路径总长有限：哈希目录之外仍保留可读文件名，但截断过长主名。
        if out.chars().count() > 96 {
            let chars: Vec<char> = out.chars().collect();
            let ext: String = Path::new(&out).extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.chars().take(12).collect::<String>())).unwrap_or_default();
            let keep = 96usize.saturating_sub(ext.chars().count());
            out = format!("{}{}", chars.into_iter().take(keep).collect::<String>(), ext);
        }
        out
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn parent_rel(rel: &str) -> String {
    rel.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default()
}

fn normalize_rel_path(input: &str) -> Result<String, String> {
    let normalized = input.replace('\\', "/").trim_matches('/').to_string();
    if normalized.is_empty() {
        return Err("目标文件名不能为空".to_string());
    }
    let p = Path::new(&normalized);
    if p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_))) {
        return Err("目标路径必须是文档库内相对路径".to_string());
    }
    Ok(normalized)
}

fn relative_url(from_dir_rel: &str, target_rel: &str) -> String {
    let from: Vec<&str> = from_dir_rel.split('/').filter(|s| !s.is_empty()).collect();
    let to: Vec<&str> = target_rel.split('/').filter(|s| !s.is_empty()).collect();
    let common = from.iter().zip(to.iter()).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<&str> = vec![".."; from.len().saturating_sub(common)];
    parts.extend_from_slice(&to[common..]);
    if parts.is_empty() { "./".to_string() } else { parts.join("/") }
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "目标文件没有父目录".to_string())?;
    if !parent.is_dir() {
        return Err("目标目录不存在".to_string());
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("document");
    let tmp = parent.join(format!(".{}.{}.mdgo-import.tmp", name, std::process::id()));
    let existing_meta = fs::metadata(path).ok();
    let result = (|| -> Result<(), String> {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败: {}", e))?;
        f.write_all(bytes).map_err(|e| format!("写入临时文件失败: {}", e))?;
        f.sync_all().map_err(|e| format!("刷盘失败: {}", e))?;
        drop(f);
        if let Some(meta) = existing_meta {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, path).map_err(|e| format!("替换目标文件失败: {}", e))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mdgo-ext-import-{}-{}-{}", name, std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn markdown_local_image_is_copied_and_rewritten() {
        let base = tmp_dir("md");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(lib.join("notes")).unwrap();
        fs::create_dir_all(ext.join("img")).unwrap();
        fs::write(ext.join("img/pic.png"), b"PNGDATA").unwrap();
        fs::write(ext.join("a.md"), "# A\n![pic](img/pic.png)\n![missing](img/none.png)\n").unwrap();
        let report = import_into_library(&ext.join("a.md"), &lib, "notes/a.md", None, false).unwrap();
        assert_eq!(report.imported_assets, 1);
        assert_eq!(report.skipped_assets.len(), 1);
        let saved = fs::read_to_string(lib.join("notes/a.md")).unwrap();
        assert!(saved.contains("../mdgo_assets/imported/"));
        assert!(saved.contains("img/none.png"));
    }

    #[test]
    fn import_reads_override_text_and_uses_requested_dir() {
        let base = tmp_dir("override");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("a.md"), "old").unwrap();
        let report = import_into_library(&ext.join("a.md"), &lib, "new.md", Some("new content"), false).unwrap();
        assert_eq!(report.relative_path, "new.md");
        assert_eq!(fs::read_to_string(lib.join("new.md")).unwrap(), "new content");
        assert_eq!(fs::read_to_string(ext.join("a.md")).unwrap(), "old");
    }

    #[test]
    fn target_collision_requires_explicit_overwrite() {
        let base = tmp_dir("collision");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("a.md"), "new").unwrap();
        fs::write(lib.join("a.md"), "keep").unwrap();
        assert!(import_into_library(&ext.join("a.md"), &lib, "a.md", None, false).unwrap_err().starts_with("TARGET_EXISTS"));
        assert_eq!(fs::read_to_string(lib.join("a.md")).unwrap(), "keep");
        import_into_library(&ext.join("a.md"), &lib, "a.md", None, true).unwrap();
        assert_eq!(fs::read_to_string(lib.join("a.md")).unwrap(), "new");
    }

    #[test]
    fn outline_image_attribute_is_rewritten() {
        let base = tmp_dir("outline");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("p.png"), b"PNG").unwrap();
        let text = r#"<outline _local_images="p.png,missing.png" text="root"/>"#;
        fs::write(ext.join("a.opml"), text).unwrap();
        let report = import_into_library(&ext.join("a.opml"), &lib, "a.opml", None, false).unwrap();
        assert_eq!(report.imported_assets, 1);
        let saved = fs::read_to_string(lib.join("a.opml")).unwrap();
        assert!(saved.contains("mdgo_assets"));
        assert!(saved.contains("missing.png"));
    }

    #[test]
    fn fenced_markdown_reference_is_not_rewritten() {
        let base = tmp_dir("fence");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("p.png"), b"PNG").unwrap();
        fs::write(ext.join("a.md"), "```md\n![x](p.png)\n```\n![y](p.png)\n").unwrap();
        let report = import_into_library(&ext.join("a.md"), &lib, "a.md", None, false).unwrap();
        assert_eq!(report.imported_assets, 1);
        let saved = fs::read_to_string(lib.join("a.md")).unwrap();
        assert!(saved.contains("```md\n![x](p.png)\n```"));
        assert!(saved.contains("mdgo_assets"));
    }

    #[test]
    fn html_embedded_image_is_copied_but_external_url_is_untouched() {
        let base = tmp_dir("html");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("p.png"), b"PNG").unwrap();
        fs::write(
            ext.join("a.html"),
            r#"<img src="p.png"><img src="https://example.com/a.png"><a href="note.md">note</a>"#,
        )
        .unwrap();
        let report = import_into_library(&ext.join("a.html"), &lib, "a.html", None, false).unwrap();
        assert_eq!(report.imported_assets, 1);
        let saved = fs::read_to_string(lib.join("a.html")).unwrap();
        assert!(saved.contains("mdgo_assets/imported/"));
        assert!(saved.contains("https://example.com/a.png"));
        assert!(saved.contains("href=\"note.md\""));
    }

    #[test]
    fn extension_change_and_parent_target_are_rejected() {
        let base = tmp_dir("reject");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("a.md"), "x").unwrap();
        assert!(import_into_library(&ext.join("a.md"), &lib, "a.txt", None, false).is_err());
        assert!(import_into_library(&ext.join("a.md"), &lib, "../a.md", None, false).is_err());
    }

    #[test]
    fn duplicate_resource_is_copied_once_and_existing_target_survives_failed_unknown_ext() {
        let base = tmp_dir("dupe");
        let lib = base.join("lib");
        let ext = base.join("ext");
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("p.png"), b"PNG").unwrap();
        fs::write(ext.join("a.md"), "![a](p.png)\n![b](./p.png)\n").unwrap();
        let report = import_into_library(&ext.join("a.md"), &lib, "a.md", None, false).unwrap();
        assert_eq!(report.imported_assets, 1);
        assert_eq!(report.created_assets.len(), 1);
        let saved = fs::read_to_string(lib.join("a.md")).unwrap();
        assert_eq!(saved.matches("mdgo_assets/imported/").count(), 2);
    }
}
