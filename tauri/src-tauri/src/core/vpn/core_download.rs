//! 首次使用 VPN 时按需下载 mihomo 内核。
//!
//! 安装包不再携带约 64MB 的内核：应用启动后后台自动准备并校验；
//! 连接时若仍无可用内核也会兜底触发。按固定版本下载对应平台压缩包，
//! 校验压缩包与解压后可执行文件的 SHA-256，再原子写入用户数据目录的 `bin/`
//! （重启/升级后继续复用）。

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use super::paths;

const MIHOMO_VERSION: &str = "v1.19.36";
const RELEASE_BASE: &str = "https://github.com/MetaCubeX/mihomo/releases/download";
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_BINARY_BYTES: usize = 128 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const USER_AGENT: &str = concat!("mdgo-mihomo-downloader/", env!("CARGO_PKG_VERSION"));
/// 应用启动任务与连接命令可能同时触发准备内核：串行化，避免重复下载/同时写文件。
static ENSURE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

#[derive(Clone, Copy)]
enum ArchiveFormat {
    Zip,
    Gz,
}

struct CoreAsset {
    asset_stem: &'static str,
    archive_ext: &'static str,
    format: ArchiveFormat,
    /// ZIP 内可执行文件名（gz 无需）
    entry: Option<&'static str>,
    /// 写入用户数据目录后的文件名（与 paths::core_file_stem 的命名约定一致）
    binary: &'static str,
    archive_sha256: &'static str,
    binary_sha256: &'static str,
}

/// 升级内核时同步更新 MIHOMO_VERSION 与本表全部 SHA-256（发布资产 + 解压后的可执行文件）。
fn current_asset() -> Result<CoreAsset, String> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Ok(CoreAsset {
            asset_stem: "mihomo-windows-amd64-compatible",
            archive_ext: "zip",
            format: ArchiveFormat::Zip,
            entry: Some("mihomo-windows-amd64-compatible.exe"),
            binary: "mihomo-windows-x64.exe",
            archive_sha256: "db4f54de11ebc2e8dcfeb1fe5bee722a4cdcafe66c5f79fc652a55ad98911609",
            binary_sha256: "b52a72e207ada0074425e75e7bdf8c0cfdf30d5db507a6d9bc52acd7efa1a74b",
        })
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Ok(CoreAsset {
            asset_stem: "mihomo-darwin-arm64",
            archive_ext: "gz",
            format: ArchiveFormat::Gz,
            entry: None,
            binary: "mihomo-darwin-arm64",
            archive_sha256: "49ef7ee8877093f645c1c3b233af7846411591fca2c02c95e9626ae558536acb",
            binary_sha256: "ab7097e9c93227b6f60db8640b3a5057d87e6120ccaaced8f3a4f2381569618d",
        })
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Ok(CoreAsset {
            asset_stem: "mihomo-darwin-amd64-compatible",
            archive_ext: "gz",
            format: ArchiveFormat::Gz,
            entry: None,
            binary: "mihomo-darwin-amd64",
            archive_sha256: "36cd7990fe964a73fc17d0cfa7faf95e29e2d4cdfbd7c810bdb395f3e34c3f63",
            binary_sha256: "4bdfa50e6260f0a72618efc580674a3d9367bc81ee3d5ebba0ed02a4c400537f",
        })
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Ok(CoreAsset {
            asset_stem: "mihomo-linux-amd64-compatible",
            archive_ext: "gz",
            format: ArchiveFormat::Gz,
            entry: None,
            binary: "mihomo-linux-amd64",
            archive_sha256: "fd5dffb1d8b3a9428fc63b42dc31c7620165cb46a76e0fe313eb1d41ef4d0f69",
            binary_sha256: "9c927c23d633c486dd22badbc093a7f4d1bf95460925e37a0c85cb7fb6efc169",
        })
    } else {
        Err(format!(
            "当前平台（{} / {}）暂不支持自动下载 mihomo 内核，请在设置中手动指定内核路径",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn verify_digest(label: &str, actual: &str, expected: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label} SHA-256 校验失败（期望 {expected}，实际 {actual}）"))
    }
}

fn extract_zip_entry(archive: &[u8], entry: &str) -> Result<Vec<u8>, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|e| format!("解压内核压缩包失败: {e}"))?;
    let mut file = zip
        .by_name(entry)
        .map_err(|e| format!("内核压缩包内未找到 {entry}: {e}"))?;
    if file.size() > MAX_BINARY_BYTES as u64 {
        return Err("内核文件异常过大".into());
    }
    let mut out = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut out)
        .map_err(|e| format!("读取内核文件失败: {e}"))?;
    if out.is_empty() {
        return Err("内核文件为空".into());
    }
    Ok(out)
}

fn extract_gzip(archive: &[u8]) -> Result<Vec<u8>, String> {
    let decoder = GzDecoder::new(Cursor::new(archive));
    let mut limited = decoder.take((MAX_BINARY_BYTES + 1) as u64);
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|e| format!("解压内核文件失败: {e}"))?;
    if out.len() > MAX_BINARY_BYTES {
        return Err("内核文件异常过大".into());
    }
    if out.is_empty() {
        return Err("内核文件为空".into());
    }
    Ok(out)
}

fn emit_download_progress(app: &AppHandle, label: String) {
    let _ = app.emit(
        "vpn://progress",
        serde_json::json!({
            "step": "core-download",
            "label": label,
            "ok": true,
            "error": serde_json::Value::Null,
        }),
    );
}

fn build_client(no_proxy: bool) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(10));
    if no_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("初始化内核下载客户端失败: {e}"))
}

async fn download_archive(
    app: &AppHandle,
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|e| format!("下载请求失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let total = resp.content_length().map(|n| n as usize);
    if let Some(total) = total {
        if total > MAX_ARCHIVE_BYTES {
            return Err("内核压缩包异常过大".into());
        }
    }
    let mut stream = resp.bytes_stream();
    let mut data = Vec::with_capacity(total.unwrap_or(0).min(MAX_ARCHIVE_BYTES));
    let mut last_emit = Instant::now();
    let mut last_percent = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("下载中断: {e}"))?;
        data.extend_from_slice(&chunk);
        if data.len() > MAX_ARCHIVE_BYTES {
            return Err("内核压缩包异常过大".into());
        }
        if last_emit.elapsed() >= Duration::from_millis(400) {
            last_emit = Instant::now();
            let label = if let Some(total) = total.filter(|total| *total > 0) {
                let pct = ((data.len() as u64 * 100) / total as u64).min(100) as usize;
                if pct == last_percent {
                    None
                } else {
                    last_percent = pct;
                    Some(format!("下载 VPN 内核 {pct}%"))
                }
            } else {
                Some(format!(
                    "下载 VPN 内核 {:.1} MB",
                    data.len() as f64 / 1024.0 / 1024.0
                ))
            };
            if let Some(label) = label {
                emit_download_progress(app, label);
            }
        }
    }
    if data.is_empty() {
        return Err("下载结果为空".into());
    }
    Ok(data)
}

async fn verify_existing(path: &Path, expected: &str) -> bool {
    match tokio::fs::read(path).await {
        Ok(bytes) => !bytes.is_empty() && sha256_hex(&bytes) == expected,
        Err(_) => false,
    }
}

/// 确保用户数据目录存在可用的 mihomo 内核；已存在且校验通过时直接复用。
pub async fn ensure_core_downloaded(app: &AppHandle) -> Result<PathBuf, String> {
    let lock = ENSURE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    let asset = current_asset()?;
    let dest = paths::bin_dir().join(asset.binary);
    if verify_existing(&dest, asset.binary_sha256).await {
        log::info!("[vpn] 已存在校验通过的 mihomo 内核: {}", dest.display());
        return Ok(dest);
    }

    let archive_name = format!(
        "{}-{}.{}",
        asset.asset_stem, MIHOMO_VERSION, asset.archive_ext
    );
    let url = format!("{}/{}/{}", RELEASE_BASE, MIHOMO_VERSION, archive_name);
    emit_download_progress(app, "下载 VPN 内核…".to_string());
    log::info!("[vpn] 首次使用，下载 mihomo {}: {}", MIHOMO_VERSION, url);

    let mut archive: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for (label, no_proxy) in [("系统网络", false), ("直连", true)] {
        let client = build_client(no_proxy)?;
        match download_archive(app, &client, &url).await {
            Ok(bytes) => {
                archive = Some(bytes);
                break;
            }
            Err(e) => {
                log::warn!("[vpn] 内核下载失败（{label}）: {e}");
                last_err = e;
            }
        }
    }
    let archive = archive.ok_or_else(|| format!("VPN 内核下载失败：{last_err}"))?;

    emit_download_progress(app, "校验 VPN 内核…".to_string());
    verify_digest(
        &format!("mihomo {archive_name}"),
        &sha256_hex(&archive),
        asset.archive_sha256,
    )?;
    let binary = match asset.format {
        ArchiveFormat::Zip => {
            let entry = asset
                .entry
                .ok_or_else(|| "内核压缩包条目配置缺失".to_string())?;
            extract_zip_entry(&archive, entry)?
        }
        ArchiveFormat::Gz => extract_gzip(&archive)?,
    };
    verify_digest(
        &format!("mihomo {}", asset.binary),
        &sha256_hex(&binary),
        asset.binary_sha256,
    )?;

    let dest_for_write = dest.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        paths::atomic_write(&dest_for_write, &binary)
            .map_err(|e| format!("写入内核文件失败: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &dest_for_write,
                std::fs::Permissions::from_mode(0o755),
            )
            .map_err(|e| format!("设置内核可执行权限失败: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("写入内核任务失败: {e}"))??;

    log::info!("[vpn] mihomo 内核下载完成并校验通过: {}", dest.display());
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn gzip_extract_returns_original_bytes() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"mihomo-test-binary").unwrap();
        let gz = encoder.finish().unwrap();
        assert_eq!(extract_gzip(&gz).unwrap(), b"mihomo-test-binary");
    }
}
