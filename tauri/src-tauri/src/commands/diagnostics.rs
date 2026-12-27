//! 本地诊断包：只生成文件，不上传网络，不读取/输出凭据。

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

fn redact(line: &str) -> String {
    // 收敛旧日志里也可能存在的查询正文/密钥；宁可多删，不能把秘密打进诊断包。
    let lower = line.to_ascii_lowercase();
    if lower.contains("query=")
        || lower.contains("input: query")
        || lower.contains("api_key=")
        || lower.contains("authorization:")
        || lower.contains("x-api-key:")
        || lower.contains("\"apikey\"")
        || lower.contains("\"localllmtoken\"")
    {
        return "[redacted diagnostic line]\n".to_string();
    }
    let mut out = line.to_string();
    for key in [
        "Authorization:",
        "x-api-key:",
        "api_key=",
        "token=",
        "password=",
    ] {
        let mut from = 0usize;
        while let Some(rel) = out[from..]
            .to_ascii_lowercase()
            .find(&key.to_ascii_lowercase())
        {
            let start = from + rel + key.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | '"'))
                .map(|i| start + i)
                .unwrap_or(out.len());
            out.replace_range(start..end, "[REDACTED]");
            from = start + 10;
            if from >= out.len() {
                break;
            }
        }
    }
    if out.to_ascii_lowercase().contains("sk-") {
        let mut from = 0usize;
        while let Some(rel) = out[from..].to_ascii_lowercase().find("sk-") {
            let start = from + rel;
            let end = out[start..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
                .map(|i| start + i)
                .unwrap_or(out.len());
            if end - start >= 8 {
                out.replace_range(start..end, "[REDACTED_KEY]");
                // 必须跳过替换后文本的完整字节长度，不能落在一个多字节字符中间。
                from = start + "[REDACTED_KEY]".len();
            } else {
                from = start + 3;
            }
            if from >= out.len() {
                break;
            }
        }
    }
    out
}

fn tail_sanitized(path: &PathBuf, max_bytes: u64) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    let _ = f.take(max_bytes).read_to_end(&mut buf);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        // 从任意字节偏移截取可能把首行的 `query=`/`api_key=` 关键字截掉，只剩密钥正文。
        // 丢弃首个不完整行，从下一个换行后开始。
        match text.find('\n') {
            Some(i) => { text = text[i + 1..].to_string(); }
            None => text.clear(),
        }
    }
    text.lines().map(redact).collect::<Vec<_>>().join("\n")
}

/// 对 trace 的字符串值逐个脱敏，保留 JSON 结构和未敏感的其它事件。
fn redact_json_values(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            let cleaned = redact(s);
            *s = cleaned.trim_end_matches('\n').to_string();
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_json_values),
        serde_json::Value::Object(map) => map.values_mut().for_each(redact_json_values),
        _ => {}
    }
}

/// 生成纯本地诊断目录，返回目录路径；不含密钥、完整查询正文或文件内容。
#[tauri::command]
pub fn diagnostics_build(app: AppHandle) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out_dir = data_dir
        .join("diagnostics")
        .join(format!("mdgo-diagnostics-{now_ms}"));
    fs::create_dir_all(&out_dir).map_err(|e| format!("创建诊断目录失败: {e}"))?;

    let root = app
        .try_state::<crate::AppState>()
        .and_then(|s| s.watcher.get_watch_dir());
    let kb_setting = root
        .as_ref()
        .map(|r| std::path::Path::new(r).join(".mdgo").join("setting.json"));
    let app_settings = data_dir.join("app_settings.json");
    let llm_config = data_dir.join("llm_config.json");
    let valid_json = |p: &std::path::Path| -> bool {
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some()
    };
    let summary = serde_json::json!({
        "product": "mdgo",
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "workspaceOpen": root.is_some(),
        "workspaceSettingPresent": kb_setting.as_ref().map(|p| p.exists()).unwrap_or(false),
        "workspaceSettingValid": kb_setting.as_ref().map(|p| valid_json(p)).unwrap_or(false),
        "appSettingsValid": valid_json(&app_settings),
        "globalModelConfigValid": valid_json(&llm_config),
        "logLevel": "configured-at-runtime (not persisted)",
        "containsSecrets": false,
        "note": "仅本地生成；未执行网络上传。"
    });
    fs::write(
        out_dir.join("summary.json"),
        serde_json::to_vec_pretty(&summary).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("写诊断摘要失败: {e}"))?;

    let log_file = crate::log_dir_global().join("mdgo.log");
    let logs = tail_sanitized(&log_file, 128 * 1024);
    if !logs.is_empty() {
        fs::write(out_dir.join("mdgo.log.tail.redacted.txt"), logs)
            .map_err(|e| format!("写诊断日志失败: {e}"))?;
    }
    let mut trace = crate::core::trace::recent_events(200);
    for event in &mut trace {
        redact_json_values(event);
    }
    let trace_text = serde_json::to_string_pretty(&trace).unwrap_or_else(|_| "[]".to_string());
    fs::write(out_dir.join("agent_trace.recent.redacted.json"), trace_text)
        .map_err(|e| format!("写诊断 trace 失败: {e}"))?;

    // 确保目录项已落盘后再返回路径。
    if let Ok(mut dir) = fs::File::open(&out_dir) {
        let _ = dir.flush();
    }
    Ok(out_dir.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_credentials_and_query_lines() {
        let auth = redact("Authorization: Bearer abcdef123456\n");
        assert!(auth.contains("redacted"));
        assert!(!auth.contains("abcdef123456"));
        assert!(redact("query=secret").contains("redacted"));
        assert!(!redact("sk-1234567890abcdef").contains("1234567890"));
        assert!(!redact("sk-1234567890abcdef中文").contains("1234567890"));
        assert_eq!(redact("普通日志\n").trim_end(), "普通日志");
    }
}
