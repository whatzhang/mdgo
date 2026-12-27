//! JSON 配置的低层事务 I/O。
//!
//! 只处理“读对象 → 迁移/修改 → 原子替换 + 备份”，不承载业务默认值。
//! 同一进程内的配置写入共用一把锁；写入先落同目录临时文件并 sync，再 rename。
//! 发现损坏文件时先改名隔离，绝不把它当成 `{}` 然后覆盖。

use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static CONFIG_WRITE_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 当前工作区配置 schema。新增字段时递增，并在 [`migrate_workspace`] 加迁移。
pub const WORKSPACE_SCHEMA_VERSION: u64 = 2;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    CONFIG_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn temp_path(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config.json");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.{}.{seq}.{suffix}", std::process::id()))
}

fn sync_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("创建临时配置文件失败 ({}): {e}", path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(path);
        return Err(format!("写入临时配置文件失败 ({}): {e}", path.display()));
    }
    Ok(())
}

fn sanitize_backup(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        // 备份不能成为“迁移后仍遗留明文凭据”的地方。只移除已知敏感字段，
        // 不改变业务的非敏感历史值。
        for key in ["apiKey", "localLlmToken", "access_token", "refresh_token", "keys"] {
            obj.remove(key);
        }
    }
}

fn backup_existing(path: &Path) -> Result<(), String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Ok(());
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&raw) else {
        // 损坏文件由隔离逻辑保留，不把它复制成“有效备份”。
        return Ok(());
    };
    sanitize_backup(&mut value);
    let bytes =
        serde_json::to_vec_pretty(&value).map_err(|e| format!("序列化配置备份失败: {e}"))?;
    let backup = path.with_extension("json.bak");
    let tmp = temp_path(&backup, "bak.tmp");
    sync_write(&tmp, &bytes)?;
    if let Err(e) = fs::rename(&tmp, &backup) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换配置备份失败 ({}): {e}", backup.display()));
    }
    Ok(())
}

fn write_locked(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
    }
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| format!("序列化配置失败: {e}"))?;
    bytes.push(b'\n');
    backup_existing(path)?;
    let tmp = temp_path(path, "tmp");
    sync_write(&tmp, &bytes)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("原子替换配置文件失败 ({}): {e}", path.display()));
    }
    Ok(())
}

fn quarantine_corrupt_locked(path: &Path, raw: &str, why: &str) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config.json");
    for n in 0..100u32 {
        let suffix = if n == 0 {
            format!("corrupt-{}", stamp())
        } else {
            format!("corrupt-{}-{n}", stamp())
        };
        let quarantine = path.with_file_name(format!(".{name}.{suffix}"));
        if quarantine.exists() {
            continue;
        }
        // 用 create_new 防并发覆盖已有隔离文件。
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&quarantine)
            .map_err(|e| format!("创建损坏配置隔离副本失败: {e}"))?;
        f.write_all(raw.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("保存损坏配置隔离副本失败: {e}"))?;
        if let Err(e) = fs::remove_file(path) {
            return Err(format!(
                "配置解析失败（{why}），已保留隔离副本 {}，但无法移走原损坏文件: {e}",
                quarantine.display()
            ));
        }
        return Ok(quarantine);
    }
    Err(format!("配置解析失败（{why}），但无法生成隔离副本"))
}

/// 读取 JSON 对象。
///
/// - 文件不存在：返回空对象（调用方使用默认值）；
/// - 非对象/语法错误：先把原始字节隔离为同级 `.<name>.corrupt-*`，再返回 Err；
/// - I/O 错误：直接返回 Err。调用方不得把 Err 当成默认值继续覆盖写入。
fn read_locked(path: &Path) -> Result<Map<String, Value>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("读取配置文件失败 ({}): {e}", path.display())),
    };
    if raw.trim().is_empty() {
        let q = quarantine_corrupt_locked(path, &raw, "空文件")?;
        return Err(format!("配置文件为空，已隔离到 {}", q.display()));
    }
    let value: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            let q = quarantine_corrupt_locked(path, &raw, &e.to_string())?;
            return Err(format!(
                "配置文件解析失败，已隔离到 {}；请检查后重试: {e}",
                q.display()
            ));
        }
    };
    match value.as_object().cloned() {
        Some(obj) => Ok(obj),
        None => {
            let q = quarantine_corrupt_locked(path, &raw, "顶层不是 JSON 对象")?;
            Err(format!(
                "配置文件顶层必须是 JSON 对象，已隔离到 {}",
                q.display()
            ))
        }
    }
}

/// 读取配置对象（不自动恢复损坏；由调用方把 Err 展示给用户）。
pub fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    let _guard = lock();
    read_locked(path)
}

/// 原子写入一个 JSON 对象，并保留脱敏的上一版本 `.bak`。
pub fn write_json_object(path: &Path, obj: &Map<String, Value>) -> Result<(), String> {
    let _guard = lock();
    write_locked(path, &Value::Object(obj.clone()))
}

/// 在同一把进程内锁下完成读-改-原子写；闭包返回 Err 时不写回。
pub fn update_json_object<T>(
    path: &Path,
    mutate: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = lock();
    let mut obj = read_locked(path)?;
    let out = mutate(&mut obj)?;
    write_locked(path, &Value::Object(obj))?;
    Ok(out)
}

/// 将工作区配置迁移到当前 schema（幂等）。
///
/// v1 → v2：`localLlmToken` 不再进入工作区（模型 key 归系统凭据库；旧值由
/// 前端/后端迁移路径读取后清掉），写入 schemaVersion。
pub fn migrate_workspace(obj: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let old = obj
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    // 调用方在删除前会先把旧 token 迁到 keyring；若迁移失败则不应调用此函数。
    // 即使文件误写了 schemaVersion=2，也绝不允许明文 token 留在工作区。
    changed |= obj.remove("localLlmToken").is_some();
    if old < WORKSPACE_SCHEMA_VERSION {
        obj.insert(
            "schemaVersion".into(),
            Value::from(WORKSPACE_SCHEMA_VERSION),
        );
        changed = true;
    }
    if old > WORKSPACE_SCHEMA_VERSION {
        // 未来版本写出的配置：保留未知字段和版本号，不降级。
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trip_atomic_write_and_sanitized_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setting.json");
        let mut first = Map::new();
        first.insert("schemaVersion".into(), json!(1));
        first.insert("localLlmToken".into(), json!("secret-old"));
        first.insert("keep".into(), json!("值"));
        write_json_object(&path, &first).unwrap();
        let mut second = first.clone();
        second.insert("schemaVersion".into(), json!(2));
        second.remove("localLlmToken");
        write_json_object(&path, &second).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("secret-old"));
        let backup = fs::read_to_string(path.with_extension("json.bak")).unwrap();
        assert!(!backup.contains("secret-old"));
        assert!(backup.contains("值"));
    }

    #[test]
    fn corrupt_file_is_quarantined_not_treated_as_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setting.json");
        fs::write(&path, "{not json").unwrap();
        let err = read_json_object(&path).unwrap_err();
        assert!(err.contains("解析失败"));
        assert!(!path.exists());
        let quarantined = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(quarantined);
        fs::write(&path, "[]").unwrap();
        assert!(read_json_object(&path).unwrap_err().contains("顶层必须"));
        assert!(!path.exists(), "非对象 JSON 也必须隔离而不是反复卡住读取");
    }

    #[test]
    fn legacy_web_search_keys_are_not_copied_into_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web_search.json");
        fs::write(
            &path,
            r#"{"enabled":true,"provider":"brave","keys":{"brave":"search-secret"}}"#,
        )
        .unwrap();
        let mut migrated = Map::new();
        migrated.insert("enabled".into(), json!(true));
        migrated.insert("provider".into(), json!("brave"));
        write_json_object(&path, &migrated).unwrap();
        let backup = fs::read_to_string(path.with_extension("json.bak")).unwrap();
        assert!(!backup.contains("search-secret"));
        assert!(!backup.contains("\"keys\""));
    }

    #[test]
    fn migration_is_idempotent_and_drops_only_legacy_secret_for_v2() {
        let mut obj = Map::new();
        obj.insert("localLlmToken".into(), json!("x"));
        obj.insert("localLlmModel".into(), json!("m"));
        assert!(migrate_workspace(&mut obj));
        assert_eq!(obj.get("schemaVersion"), Some(&json!(2)));
        assert!(!obj.contains_key("localLlmToken"));
        assert_eq!(obj.get("localLlmModel"), Some(&json!("m")));
        assert!(!migrate_workspace(&mut obj));
    }
}
