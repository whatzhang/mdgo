//! 资源附件清理状态（回收站、清理记录、恢复记录）的原子持久化。

use std::fs;
use std::path::{Path, PathBuf};

use super::model::AssetManifest;

pub const MANIFEST_DIR: &str = ".mdgo";
pub const MANIFEST_FILE: &str = "assets_manager.json";
pub const RECYCLE_DIR: &str = "assets_recycle";

pub fn manifest_path(root: &Path) -> PathBuf {
    root.join(MANIFEST_DIR).join(MANIFEST_FILE)
}

pub fn recycle_dir(root: &Path) -> PathBuf {
    root.join(MANIFEST_DIR).join(RECYCLE_DIR)
}

/// 读取状态并返回 (manifest, 警告)。
/// 文件损坏时把原文件备份为 `assets_manager.json.corrupt-<时间>.bak` 再重置为空清单；
/// 警告会随快照回传前端，避免“静默丢掉清理历史”。
pub fn load_manifest_checked(root: &Path) -> (AssetManifest, Option<String>) {
    let path = manifest_path(root);
    let Ok(text) = fs::read_to_string(&path) else {
        return (AssetManifest::default(), None);
    };
    if text.trim().is_empty() {
        return (AssetManifest::default(), None);
    }
    match serde_json::from_str::<AssetManifest>(&text) {
        Ok(mut m) => {
            if m.version == 0 {
                m.version = 1;
            }
            (m, None)
        }
        Err(e) => {
            log::warn!("[assets] 清理状态文件无法解析 {}: {}", path.display(), e);
            let backup_name = format!(
                "assets_manager.json.corrupt-{}.bak",
                chrono::Local::now().format("%Y%m%d-%H%M%S")
            );
            let backup_path = root.join(MANIFEST_DIR).join(&backup_name);
            let mut backup_ok = fs::rename(&path, &backup_path).is_ok();
            if !backup_ok && fs::copy(&path, &backup_path).is_ok() {
                let _ = fs::remove_file(&path);
                backup_ok = true;
            }
            let warning = if backup_ok {
                format!(
                    "清理状态文件 assets_manager.json 无法解析（{}），已备份为 .mdgo/{} 并重置回收站/清理记录为空。",
                    e, backup_name
                )
            } else {
                format!(
                    "清理状态文件 assets_manager.json 无法解析（{}），备份失败，已重置回收站/清理记录为空。",
                    e
                )
            };
            (AssetManifest::default(), Some(warning))
        }
    }
}

/// 兼容旧调用：只取 manifest（不带警告）。
pub fn load_manifest(root: &Path) -> AssetManifest {
    load_manifest_checked(root).0
}

/// 原子写入：同目录临时文件 + rename；不会出现半写 JSON。
pub fn save_manifest(root: &Path, manifest: &AssetManifest) -> Result<(), String> {
    let dir = root.join(MANIFEST_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 .mdgo 目录失败: {}", e))?;
    let path = manifest_path(root);
    let tmp = dir.join(format!(".{}.{}.tmp", MANIFEST_FILE, std::process::id()));
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|e| format!("序列化资源清理状态失败: {}", e))?;
    fs::write(&tmp, json).map_err(|e| format!("写入资源清理状态临时文件失败: {}", e))?;
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("保存资源清理状态失败: {}", e));
    }
    Ok(())
}

/// 回收站中的原路径是否已被新文件占用；由后端计算，前端不自行判断。
pub fn refresh_conflicts(root: &Path, manifest: &mut AssetManifest) {
    let assets_dir = root.join("mdgo_assets");
    for item in &mut manifest.bin {
        item.conflict = assets_dir.join(&item.path).exists();
    }
}

/// 确保任意外部传入的相对路径只能落在 `mdgo_assets/` 内。
pub fn safe_asset_rel(input: &str) -> Result<String, String> {
    let raw = input.replace('\\', "/");
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return Err("附件路径为空".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("附件路径不允许包含上级目录: {}", input)),
            // 冒号在 Windows 上可表示盘符前缀（Path::join 会整个替换掉 base）或 NTFS 数据流，
            // 必须拒绝，否则伪造的 manifest item.path 可以把恢复目标写到 mdgo_assets 之外。
            p if p.contains('\0') || p.contains(':') => {
                return Err("附件路径包含非法字符".into())
            }
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err("附件路径无效".into());
    }
    let rel = parts.join("/");
    // 允许传 mdgo_assets/...，统一剥离前缀后返回相对 mdgo_assets 的路径。
    let rel = rel.strip_prefix("mdgo_assets/").unwrap_or(&rel).to_string();
    if rel.is_empty() {
        return Err("附件路径无效".into());
    }
    Ok(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_asset_rel_rejects_traversal_and_normalizes_prefix() {
        assert_eq!(safe_asset_rel("mdgo_assets/a/b.png").unwrap(), "a/b.png");
        assert_eq!(safe_asset_rel("a\\b.png").unwrap(), "a/b.png");
        assert!(safe_asset_rel("../evil.png").is_err());
        assert!(safe_asset_rel("a/../../evil.png").is_err());
        assert!(safe_asset_rel("C:/Windows/win.ini").is_err());
        assert!(safe_asset_rel("a.png:stream").is_err());
        assert!(safe_asset_rel("").is_err());
    }

    #[test]
    fn manifest_roundtrip_on_temp_root() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = AssetManifest::default();
        m.bin.push(super::super::model::RecycleItem {
            id: "b1".into(), name: "a.png".into(), path: "a.png".into(), ext: "png".into(),
            size_mb: 1.0, size_bytes: 1024 * 1024, deleted_at: "2026-01-01 00:00:00".into(),
            task: "C20260101-001".into(), conflict: false, trash_rel: Some(".mdgo/assets_recycle/x/a.png".into()),
        });
        save_manifest(tmp.path(), &m).unwrap();
        let loaded = load_manifest(tmp.path());
        assert_eq!(loaded.bin.len(), 1);
        assert_eq!(loaded.bin[0].name, "a.png");
    }

    #[test]
    fn corrupt_manifest_is_backed_up_and_warned_instead_of_silent_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(MANIFEST_DIR)).unwrap();
        std::fs::write(manifest_path(root), b"{ not json").unwrap();
        let (m, warning) = load_manifest_checked(root);
        assert!(m.bin.is_empty());
        let w = warning.expect("损坏应有警告");
        assert!(w.contains("已备份"), "{w}");
        // 原文件已挪走，备份文件存在且保留原始损坏内容
        assert!(!manifest_path(root).exists());
        let mut found = false;
        for e in std::fs::read_dir(root.join(MANIFEST_DIR)).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("assets_manager.json.corrupt-") && name.ends_with(".bak") {
                found = true;
                assert_eq!(std::fs::read_to_string(e.path()).unwrap(), "{ not json");
            }
        }
        assert!(found, "应保留损坏文件的备份");
        // 再次读取不应再告警（原文件已移除）
        let (_, warning2) = load_manifest_checked(root);
        assert!(warning2.is_none());
    }
}
