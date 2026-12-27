//! 工作区文件访问边界与一次性用户授权。
//!
//! Tauri 自定义命令不受插件 ACL 的参数作用域保护，因此必须在业务入口自己做
//! canonical path 检查：普通读写默认只允许当前知识库根；用户在原生对话框选择
//! 的库外文件/目录由后端签发不可伪造的会话 token，渲染层只能持有该 token。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, RwLock};
use uuid::Uuid;

static WORKSPACE_ROOT: RwLock<Option<PathBuf>> = RwLock::new(None);
/// 只由 Rust 窗口的 `WindowEvent::DragDrop(Drop)` 写入；渲染层无法伪造系统拖放。
static DROPPED_READ_ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());
static GRANTS: LazyLock<Mutex<HashMap<String, Grant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
struct Grant {
    path: PathBuf,
    is_dir: bool,
    writable: bool,
}

#[derive(Clone, Copy)]
pub enum Access {
    Read,
    Write,
}

fn canonical_existing(raw: &Path) -> Result<PathBuf, String> {
    raw.canonicalize()
        .map_err(|e| format!("路径不存在或无法解析 ({}): {e}", raw.display()))
}

/// 不存在的写入目标：解析父目录（防 symlink/junction 逃逸），再拼回文件名。
fn canonical_for_write(raw: &Path) -> Result<PathBuf, String> {
    if raw.exists() {
        return canonical_existing(raw);
    }
    let mut missing = Vec::new();
    let mut cursor = raw;
    while !cursor.exists() {
        let name = cursor
            .file_name()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| "路径缺少有效文件名或父目录".to_string())?;
        missing.push(name.to_os_string());
        cursor = cursor
            .parent()
            .ok_or_else(|| "路径缺少父目录".to_string())?;
    }
    let mut base = canonical_existing(cursor)?;
    for name in missing.into_iter().rev() {
        base.push(name);
    }
    Ok(base)
}

pub fn set_workspace_root(dir: &str) -> Result<(), String> {
    let canon = canonical_existing(Path::new(dir))?;
    *WORKSPACE_ROOT.write().unwrap_or_else(|e| e.into_inner()) = Some(canon);
    // 根切换后旧的库外 grant 不再有效，避免携带到另一个知识库。
    GRANTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    Ok(())
}

/// 停止当前库但保留刚刚由原生选择器签发、即将用于启动新库的那枚授权。
pub fn clear_workspace_root_keeping(grant_token: Option<&str>) {
    *WORKSPACE_ROOT.write().unwrap_or_else(|e| e.into_inner()) = None;
    let mut grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
    match grant_token {
        Some(token) => grants.retain(|key, _| key == token),
        None => grants.clear(),
    }
}

/// 把原生目录选择器签发的授权（或后端已记住的上一个用户选择）升级为当前知识库根。
/// 不能直接信任渲染层传来的路径，否则任意 IPC 调用都能把根改到用户目录。
pub fn authorize_workspace_root(
    raw: &str,
    grant_token: Option<&str>,
    approved_persisted: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = canonical_existing(Path::new(raw))?;
    if !path.is_dir() {
        return Err("知识库路径必须是目录".to_string());
    }
    if let Some(token) = grant_token.filter(|t| !t.trim().is_empty()) {
        let grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(grant) = grants.get(token) {
            if grant.is_dir && grant.writable && within(&path, &grant.path) {
                return Ok(path);
            }
        }
    }
    if let Some(approved) = approved_persisted {
        if let Ok(approved) = canonical_existing(approved) {
            if path == approved {
                return Ok(path);
            }
        }
    }
    Err("尚未授权打开该知识库目录；请通过应用左上角的目录选择器重新选择".to_string())
}

/// 记录用户实际拖入窗口的路径（只读）。仅在有界会话内有效，路径上限防内存膨胀。
pub fn grant_dropped_paths(paths: &[PathBuf]) {
    let mut dropped = DROPPED_READ_ROOTS
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for p in paths {
        let canon = if p.exists() {
            canonical_existing(p)
        } else {
            canonical_for_write(p)
        };
        if let Ok(canon) = canon {
            if !dropped.contains(&canon) {
                dropped.push(canon);
            }
        }
    }
    // 只保留最近 256 条，避免长期运行无限增长。
    if dropped.len() > 256 {
        let excess = dropped.len() - 256;
        dropped.drain(..excess);
    }
}

fn dropped_read_allows(path: &Path) -> bool {
    let dropped = DROPPED_READ_ROOTS.read().unwrap_or_else(|e| e.into_inner());
    dropped
        .iter()
        .any(|root| path == root || (root.is_dir() && path.starts_with(root)))
}

fn within(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

fn grant_allows(grant: &Grant, path: &Path, access: Access) -> bool {
    let writable = grant.writable || matches!(access, Access::Read);
    if !writable {
        return false;
    }
    if grant.is_dir {
        within(path, &grant.path)
    } else {
        path == grant.path
    }
}

pub fn authorize(raw: &str, access: Access, grant_token: Option<&str>) -> Result<PathBuf, String> {
    let requested = Path::new(raw);
    if raw.trim().is_empty() {
        return Err("路径不能为空".to_string());
    }
    let path = match access {
        Access::Read => canonical_existing(requested)?,
        Access::Write => canonical_for_write(requested)?,
    };
    if let Some(token) = grant_token.filter(|t| !t.trim().is_empty()) {
        let grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(grant) = grants.get(token) {
            if grant_allows(grant, &path, access) {
                return Ok(path);
            }
        }
        return Err("访问授权无效、已过期或不覆盖该路径，请重新通过系统对话框选择".to_string());
    }
    let root = WORKSPACE_ROOT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if matches!(access, Access::Read) && dropped_read_allows(&path) {
        return Ok(path);
    }
    match root {
        Some(root) if within(&path, &root) => Ok(path),
        Some(_) => Err("路径越出当前知识库；库外文件必须由用户通过系统对话框授权".to_string()),
        None => Err("尚未打开知识库，拒绝文件访问".to_string()),
    }
}

/// 仅允许后端原生对话框调用，给选中的文件或目录签发会话级 grant。
pub fn issue_grant(path: &Path, writable: bool) -> Result<(String, PathBuf), String> {
    let canon = if path.exists() {
        canonical_existing(path)?
    } else {
        canonical_for_write(path)?
    };
    let token = Uuid::new_v4().to_string();
    let is_dir = canon.is_dir();
    GRANTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
        token.clone(),
        Grant {
            path: canon.clone(),
            is_dir,
            writable,
        },
    );
    Ok((token, canon))
}

#[cfg(test)]
mod tests {
    use super::*;
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn root_confines_absolute_and_traversal_paths() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        set_workspace_root(root.path().to_str().unwrap()).unwrap();
        let inside = root.path().join("a.md");
        std::fs::write(&inside, "ok").unwrap();
        assert!(authorize(inside.to_str().unwrap(), Access::Read, None).is_ok());
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "secret").unwrap();
        assert!(authorize(outside_file.to_str().unwrap(), Access::Read, None).is_err());
        let traversal = root
            .path()
            .join("..")
            .join(outside.path().file_name().unwrap())
            .join("secret.txt");
        assert!(authorize(traversal.to_str().unwrap(), Access::Read, None).is_err());
    }

    #[test]
    fn backend_grant_is_scoped_and_not_transferable_to_sibling() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        set_workspace_root(root.path().to_str().unwrap()).unwrap();
        let allowed = outside.path().join("picked.txt");
        let sibling = outside.path().join("other.txt");
        std::fs::write(&allowed, "x").unwrap();
        std::fs::write(&sibling, "y").unwrap();
        let (token, _) = issue_grant(&allowed, false).unwrap();
        assert!(authorize(allowed.to_str().unwrap(), Access::Read, Some(&token)).is_ok());
        assert!(authorize(sibling.to_str().unwrap(), Access::Read, Some(&token)).is_err());
        assert!(authorize(allowed.to_str().unwrap(), Access::Write, Some(&token)).is_err());
    }

    #[test]
    fn read_only_directory_grant_covers_reads_but_never_writes() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        set_workspace_root(root.path().to_str().unwrap()).unwrap();
        let picked_dir = outside.path().join("picked");
        let nested = picked_dir.join("nested.txt");
        std::fs::create_dir_all(&picked_dir).unwrap();
        std::fs::write(&nested, "read only").unwrap();
        let (read_token, _) = issue_grant(&picked_dir, false).unwrap();

        assert!(authorize(nested.to_str().unwrap(), Access::Read, Some(&read_token)).is_ok());
        assert!(
            authorize(nested.to_str().unwrap(), Access::Write, Some(&read_token)).is_err(),
            "只读目录授权不能借目录身份升级为写权限"
        );
        assert!(authorize(picked_dir.to_str().unwrap(), Access::Write, Some(&read_token)).is_err());

        let (write_token, _) = issue_grant(&picked_dir, true).unwrap();
        assert!(authorize(nested.to_str().unwrap(), Access::Write, Some(&write_token)).is_ok());
    }

    #[test]
    fn workspace_root_requires_writable_native_grant_or_persisted_approval() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let raw = dir.path().to_str().unwrap();
        assert!(authorize_workspace_root(raw, None, None).is_err(), "不能信任渲染层自报目录");

        let (read_token, _) = issue_grant(dir.path(), false).unwrap();
        assert!(authorize_workspace_root(raw, Some(&read_token), None).is_err());

        let (write_token, _) = issue_grant(dir.path(), true).unwrap();
        assert!(authorize_workspace_root(raw, Some(&write_token), None).is_ok());
        assert!(authorize_workspace_root(other.path().to_str().unwrap(), Some(&write_token), None).is_err());
        assert!(authorize_workspace_root(raw, None, Some(dir.path())).is_ok());
        assert!(authorize_workspace_root(other.path().to_str().unwrap(), None, Some(dir.path())).is_err());
    }
}
