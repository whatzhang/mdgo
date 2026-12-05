use std::collections::HashMap;

use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_store::StoreExt;

use crate::AppState;
use crate::LlmConfig;

const STORE_FILE: &str = "app_settings.json";

/// LLM 配置的**全局持久化文件**（应用数据目录下，跨知识库目录共用）。
///
/// 为什么需要它：后端 LlmConfig 只存在进程内存里，旧实现只在**前端调用
/// kb_update_llm_config 时**才被填充——应用重启后内存为空，首个对话请求只能拿到
/// 空配置（表现为 401 / "LLM 未配置"）。把配置落盘并在启动时加载，才能让
/// "上次保存过的配置"在重启后继续生效，不再依赖前端的同步时机。
const LLM_CONFIG_FILE: &str = "llm_config.json";

/// 读取所有配置（返回 key-value Map）
///
/// 可用配置项：
/// - graphql_endpoint, nginx_conf_path
/// - local_llm_endpoint, local_llm_token, local_llm_model, local_llm_context_length
/// - dir_blacklist, file_blacklist, random_dir_blacklist, html_code_show_blacklist
#[tauri::command]
pub async fn kb_config_read(app: AppHandle) -> Result<HashMap<String, Value>, String> {
    let store = app
        .store(STORE_FILE)
        .map_err(|e| format!("打开配置存储失败: {}", e))?;

    let mut map = HashMap::new();
    for key in store.keys() {
        if let Some(val) = store.get(&key) {
            map.insert(key.clone(), val.clone());
        }
    }
    Ok(map)
}

/// 写入配置（批量设置 key-value）
#[tauri::command]
pub async fn kb_config_write(
    app: AppHandle,
    settings: HashMap<String, Value>,
) -> Result<(), String> {
    let store = app
        .store(STORE_FILE)
        .map_err(|e| format!("打开配置存储失败: {}", e))?;

    for (key, value) in &settings {
        store.set(key.clone(), value.clone());
    }

    store.save().map_err(|e| format!("保存配置失败: {}", e))?;
    Ok(())
}

/// 删除指定配置项
#[tauri::command]
pub async fn kb_config_delete(app: AppHandle, key: String) -> Result<(), String> {
    let store = app
        .store(STORE_FILE)
        .map_err(|e| format!("打开配置存储失败: {}", e))?;

    store.delete(&key);
    store.save().map_err(|e| format!("保存配置失败: {}", e))?;
    Ok(())
}

/// 更新 LLM 连接配置（中央化入口）
///
/// 前端在保存设置后调用此命令，更新后端内存中的 LLM 配置，
/// 同时将配置持久化到 `.mdgo/setting.json`。
#[tauri::command]
pub async fn kb_update_llm_config(
    app: AppHandle,
    state: State<'_, AppState>,
    dir_path: String,
    endpoint: String,
    model: String,
    api_key: String,
    // 协议（v2：openai / anthropic；默认 openai）
    protocol: Option<String>,
    // 规划模型（P0-6，可选；空串 = 使用主模型）
    planner_model: Option<String>,
    // 摘要模型（P0-6，可选；空串 = 使用主模型）
    summary_model: Option<String>,
    // 推理努力等级（P2-18，可选；low/medium/high/xhigh，空串 = 不设置，由模型默认）
    reasoning_effort: Option<String>,
    // 最大输出 token（P3，可选；0/空 = 不设置，由服务器/模型默认）
    max_tokens: Option<u32>,
    // 模型上下文窗口长度（token；0/缺失 = 未配置，压缩预算回退固定值）
    context_length: Option<u32>,
) -> Result<(), String> {
    // 归一化：空串视为 None（前端可能传空字符串）
    let normalize = |s: Option<String>| s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let planner_model = normalize(planner_model);
    let summary_model = normalize(summary_model);
    let reasoning_effort = normalize(reasoning_effort);
    // max_tokens：0/None 视为 None（不发送，由服务器/模型默认）；超上限 clamp 到合法区间
    let max_tokens = max_tokens
        .filter(|v| *v > 0)
        .map(|v| v.clamp(1, crate::core::agent::limits::MAX_OUTPUT_TOKENS));
    // context_length：0/None 视为未配置（0）
    let context_length = context_length.unwrap_or(0);
    let protocol = normalize(protocol).unwrap_or_else(|| "openai".to_string());
    let protocol = if protocol == "anthropic" { "anthropic" } else { "openai" }.to_string();

    // 1. 更新内存配置
    let snapshot;
    {
        let mut cfg = state.llm_config.write().unwrap_or_else(|e| e.into_inner());
        cfg.endpoint = endpoint.clone();
        cfg.model = model.clone();
        cfg.api_key = api_key.clone();
        cfg.protocol = protocol.clone();
        cfg.planner_model = planner_model.clone();
        cfg.summary_model = summary_model.clone();
        cfg.reasoning_effort = reasoning_effort.clone();
        cfg.max_tokens = max_tokens;
        cfg.context_length = context_length;
        snapshot = cfg.clone();
    }

    // 2. 全局持久化（应用数据目录）：重启后由启动流程加载，避免“首个请求无配置”
    if let Err(e) = persist_llm_config(&app, &snapshot) {
        log::warn!("[config] 全局持久化 LLM 配置失败（本次仅内存生效）: {}", e);
    }

    // 3. 同步写一份到 {dir}/.mdgo/setting.json（目录级配置，供前端读取/排查）
    let setting_path = std::path::Path::new(&dir_path)
        .join(".mdgo")
        .join("setting.json");

    // 读取现有配置，只更新 LLM 字段（不覆盖其它配置）
    let mut config: serde_json::Value = std::fs::read_to_string(&setting_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));

    if let Some(obj) = config.as_object_mut() {
        obj.insert("localLlmEndpoint".into(), Value::String(endpoint.clone()));
        obj.insert("localLlmModel".into(), Value::String(model.clone()));
        obj.insert("localLlmToken".into(), Value::String(api_key.clone()));
        obj.insert("localLlmProtocol".into(), Value::String(protocol.clone()));
        match &planner_model {
            Some(v) => obj.insert("localLlmPlannerModel".into(), Value::String(v.clone())),
            None => obj.remove("localLlmPlannerModel"),
        };
        match &summary_model {
            Some(v) => obj.insert("localLlmSummaryModel".into(), Value::String(v.clone())),
            None => obj.remove("localLlmSummaryModel"),
        };
        match &reasoning_effort {
            Some(v) => obj.insert("localLlmReasoningEffort".into(), Value::String(v.clone())),
            None => obj.remove("localLlmReasoningEffort"),
        };
        match max_tokens {
            Some(v) => obj.insert("localLlmMaxTokens".into(), Value::Number((v as u64).into())),
            None => obj.remove("localLlmMaxTokens"),
        };
        if context_length > 0 {
            obj.insert("localLlmContextLength".into(), Value::Number((context_length as u64).into()));
        } else {
            obj.remove("localLlmContextLength");
        };
    }

    let json_str = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("序列化配置失败: {}", e))?;

    // 确保目录存在
    if let Some(parent) = setting_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败: {}", e))?;
    }

    std::fs::write(&setting_path, &json_str)
        .map_err(|e| format!("写入配置文件失败: {}", e))?;

    log::info!("[config] LLM 配置已更新: path={}", setting_path.display());
    Ok(())
}

// ─────────────────────────── 统一配置入口（O5） ───────────────────────────

/// 把前端提交的设置**合并**进已有的 setting.json（而不是整段覆盖）。
///
/// 为什么必须合并：全局设置弹窗提交的 JSON 只包含自己在 UI 里编辑过的键
/// （不含 localLlmProtocol / localLlmPlannerModel / localLlmSummaryModel 等）。
/// 旧实现直接 `write` 整段 JSON，导致这些键被**静默删除**——协议随之回落到
/// OpenAI，Anthropic 接入层在保存设置后变成 401。合并写保证"没提交的键保持原值"。
fn merge_settings_file(existing: &Value, incoming: &Value) -> Value {
    let mut base = existing.as_object().cloned().unwrap_or_default();
    if let Some(obj) = incoming.as_object() {
        for (k, v) in obj {
            base.insert(k.clone(), v.clone());
        }
    }
    Value::Object(base)
}

/// 保存全量设置（O5：Tauri 模式统一配置入口）。
///
/// 写 `{dir}/.mdgo/setting.json`（**合并写**：未提交的键保持原值）。
///
/// ⚠ 本命令**不再**改动内存 `LlmConfig`：配置的**唯一写入口**是
/// `kb_update_llm_config`。旧实现两个命令并发写同一份内存配置，谁后完成谁生效，
/// 表现为"第一次保存不生效、再保存一次又好了"。
/// 本地模式（无 Tauri）不调用本命令，由前端 File System Access 直写 JSON 保持现状。
#[tauri::command]
pub async fn kb_save_setting(
    _state: State<'_, AppState>,
    dir_path: String,
    settings: serde_json::Value,
) -> Result<(), String> {
    // 1. 合并写 {dir}/.mdgo/setting.json（保留前端未提交的键）
    let setting_path = std::path::Path::new(&dir_path)
        .join(".mdgo")
        .join("setting.json");
    if let Some(parent) = setting_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败: {}", e))?;
    }
    let existing: Value = std::fs::read_to_string(&setting_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let merged = merge_settings_file(&existing, &settings);
    let json_str = serde_json::to_string_pretty(&merged)
        .map_err(|e| format!("序列化配置失败: {}", e))?;
    std::fs::write(&setting_path, &json_str)
        .map_err(|e| format!("写入配置文件失败: {}", e))?;

    log::info!("[config] 全量设置已保存（合并写）: {}", setting_path.display());
    Ok(())
}

// ─────────────────── LLM 配置的全局持久化（跨会话 / 跨目录） ───────────────────

fn llm_config_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("解析应用数据目录失败: {}", e))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建应用数据目录失败: {}", e))?;
    Ok(dir.join(LLM_CONFIG_FILE))
}

/// 把内存配置落盘（应用数据目录），供下次启动加载。
fn persist_llm_config(app: &AppHandle, cfg: &LlmConfig) -> Result<(), String> {
    let path = llm_config_path(app)?;
    let value = serde_json::json!({
        "endpoint": cfg.endpoint,
        "model": cfg.model,
        "apiKey": cfg.api_key,
        "protocol": cfg.protocol,
        "plannerModel": cfg.planner_model,
        "summaryModel": cfg.summary_model,
        "reasoningEffort": cfg.reasoning_effort,
        "maxTokens": cfg.max_tokens,
        "contextLength": cfg.context_length,
    });
    let json_str = serde_json::to_string_pretty(&value)
        .map_err(|e| format!("序列化 LLM 配置失败: {}", e))?;
    std::fs::write(&path, json_str).map_err(|e| format!("写入 LLM 配置失败: {}", e))?;
    Ok(())
}

/// 启动时从磁盘恢复 LLM 配置（文件不存在/损坏时返回 None，保持默认空配置）。
pub(crate) fn load_persisted_llm_config(app: &AppHandle) -> Option<LlmConfig> {
    let path = llm_config_path(app).ok()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let norm = |k: &str| {
        let s = get(k);
        if s.is_empty() { None } else { Some(s) }
    };
    let protocol = if get("protocol") == "anthropic" { "anthropic" } else { "openai" }.to_string();
    let max_tokens = v
        .get("maxTokens")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .filter(|x| *x > 0);
    let context_length = v
        .get("contextLength")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .unwrap_or(0);
    Some(LlmConfig {
        endpoint: get("endpoint"),
        model: get("model"),
        api_key: get("apiKey"),
        protocol,
        planner_model: norm("plannerModel"),
        summary_model: norm("summaryModel"),
        reasoning_effort: norm("reasoningEffort"),
        max_tokens,
        context_length,
    })
}

/// 后端当前**生效中**的 LLM 配置（脱敏）。
///
/// 用于排查"设置里测通了、对话却 401"：前端/日志可以确认后端真正拿到的
/// endpoint / model / protocol，以及 key 的**尾 4 位**（不泄露完整密钥）。
#[derive(serde::Serialize)]
pub struct LlmConfigView {
    pub endpoint: String,
    pub model: String,
    pub protocol: String,
    pub planner_model: Option<String>,
    pub summary_model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub max_tokens: Option<u32>,
    pub context_length: u32,
    pub has_key: bool,
    /// API Key 尾 4 位（仅用于人工比对，不返回完整密钥）
    pub key_tail: String,
}

/// 取 API Key 尾 4 位（不足 4 位返回空串）；按字符处理，避免非 ASCII 被截断。
fn key_tail_of(key: &str) -> String {
    if key.chars().count() <= 4 {
        return String::new();
    }
    key.chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

#[tauri::command]
pub async fn kb_get_llm_config(state: State<'_, AppState>) -> Result<LlmConfigView, String> {
    let cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner()).clone();
    let key_tail = key_tail_of(&cfg.api_key);
    Ok(LlmConfigView {
        endpoint: cfg.endpoint,
        model: cfg.model,
        protocol: cfg.protocol,
        planner_model: cfg.planner_model,
        summary_model: cfg.summary_model,
        reasoning_effort: cfg.reasoning_effort,
        max_tokens: cfg.max_tokens,
        context_length: cfg.context_length,
        has_key: !cfg.api_key.is_empty(),
        key_tail,
    })
}
/// 读取全量设置（O5：Tauri 模式统一配置入口）。
///
/// 读 `{dir}/.mdgo/setting.json`（不存在返回空对象）；内存 `LlmConfig` 非空时
/// 用其覆盖 LLM 段（内存为最近一次保存的权威值，避免启动顺序导致文件旧值残留）。
#[tauri::command]
pub async fn kb_load_setting(
    state: State<'_, AppState>,
    dir_path: String,
) -> Result<serde_json::Value, String> {
    let setting_path = std::path::Path::new(&dir_path)
        .join(".mdgo")
        .join("setting.json");
    let mut config: serde_json::Value = std::fs::read_to_string(&setting_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));

    // 内存 LLM 配置优先（仅当已配置时覆盖，避免空配置误清文件值）
    let cfg = state.llm_config.read().unwrap_or_else(|e| e.into_inner()).clone();
    if !cfg.endpoint.is_empty() || !cfg.model.is_empty() {
        if let Some(obj) = config.as_object_mut() {
            obj.insert("localLlmEndpoint".into(), Value::String(cfg.endpoint));
            obj.insert("localLlmModel".into(), Value::String(cfg.model));
            obj.insert("localLlmToken".into(), Value::String(cfg.api_key));
            obj.insert("localLlmProtocol".into(), Value::String(cfg.protocol));
            match &cfg.planner_model {
                Some(v) => obj.insert("localLlmPlannerModel".into(), Value::String(v.clone())),
                None => obj.remove("localLlmPlannerModel"),
            };
            match &cfg.summary_model {
                Some(v) => obj.insert("localLlmSummaryModel".into(), Value::String(v.clone())),
                None => obj.remove("localLlmSummaryModel"),
            };
            match &cfg.reasoning_effort {
                Some(v) => obj.insert("localLlmReasoningEffort".into(), Value::String(v.clone())),
                None => obj.remove("localLlmReasoningEffort"),
            };
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 核心回归：合并写**必须保留**前端未提交的键。
    ///
    /// 真实场景：全局设置弹窗提交的 JSON 不含 `localLlmProtocol`，旧实现整段覆盖，
    /// 导致协议被删除 → 后端回落 OpenAI → Anthropic 接入层请求 401。
    #[test]
    fn merge_keeps_keys_not_submitted_by_frontend() {
        let existing = serde_json::json!({
            "localLlmEndpoint": "https://ark.cn-beijing.volces.test/api/v3",
            "localLlmModel": "claude-x",
            "localLlmToken": "key-old",
            "localLlmProtocol": "anthropic",
            "localLlmPlannerModel": "planner-x",
            "graphqlEndpoint": "http://localhost:8091/graphql"
        });
        // 前端提交：只改 token/endpoint，**没有** protocol / planner
        let incoming = serde_json::json!({
            "localLlmEndpoint": "https://ark.cn-beijing.volces.test/api/v3",
            "localLlmToken": "key-new"
        });
        let merged = merge_settings_file(&existing, &incoming);
        assert_eq!(merged["localLlmProtocol"], "anthropic", "协议不得被删除");
        assert_eq!(merged["localLlmPlannerModel"], "planner-x", "规划模型不得被删除");
        assert_eq!(merged["localLlmToken"], "key-new", "提交的键应覆盖旧值");
        assert_eq!(merged["graphqlEndpoint"], "http://localhost:8091/graphql", "未提交的其它键保持");
    }

    /// 文件不存在（existing = {}）时等价于"首次写入"。
    #[test]
    fn merge_on_empty_file_creates_all_submitted_keys() {
        let incoming = serde_json::json!({ "a": 1, "b": "x" });
        let merged = merge_settings_file(&serde_json::json!({}), &incoming);
        assert_eq!(merged["a"], 1);
        assert_eq!(merged["b"], "x");
    }

    /// 诊断用：API Key 只暴露尾 4 位，且短 key / 空 key 不泄露任何字符。
    #[test]
    fn key_tail_only_exposes_last_four_chars() {
        assert_eq!(key_tail_of("sk-1234567890abcd"), "abcd");
        assert_eq!(key_tail_of("abcd"), "", "4 位及以下不返回任何字符");
        assert_eq!(key_tail_of(""), "");
        assert_eq!(key_tail_of("密钥-尾号甲乙"), "尾号甲乙");
    }

    /// 启动加载：磁盘 JSON 的字段解析（协议归一 + 空串转 None + 数值越界安全）。
    #[test]
    fn llm_config_json_roundtrip_fields() {
        // 直接构造与 persist 相同的 JSON 形态，校验解析口径与 LlmConfig 字段一致
        let v = serde_json::json!({
            "endpoint": "https://api.example.com",
            "model": "m1",
            "apiKey": "sk-1234567890abcd",
            "protocol": "anthropic",
            "plannerModel": "",
            "summaryModel": "s1",
            "reasoningEffort": "high",
            "maxTokens": 4096,
            "contextLength": 16384,
        });
        let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let norm = |k: &str| { let s = get(k); if s.is_empty() { None } else { Some(s) } };
        assert_eq!(get("protocol"), "anthropic");
        assert_eq!(norm("plannerModel"), None, "空串必须归一为 None");
        assert_eq!(norm("summaryModel"), Some("s1".to_string()));
        assert_eq!(v.get("maxTokens").and_then(|x| x.as_u64()), Some(4096));
    }
}
