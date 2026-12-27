use std::collections::HashMap;

use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_store::StoreExt;

use crate::AppState;
use crate::LlmConfig;
use crate::core::IndexerConfig;
use crate::core::config_io;

const STORE_FILE: &str = "app_settings.json";

/// LLM 配置的**全局持久化文件**（应用数据目录下，跨知识库目录共用）。
///
/// 为什么需要它：后端 LlmConfig 只存在进程内存里，旧实现只在**前端调用
/// kb_update_llm_config 时**才被填充——应用重启后内存为空，首个对话请求只能拿到
/// 空配置（表现为 401 / "LLM 未配置"）。把配置落盘并在启动时加载，才能让
/// "上次保存过的配置"在重启后继续生效，不再依赖前端的同步时机。
const LLM_CONFIG_FILE: &str = "llm_config.json";
/// 模型配置跨 keyring / 全局文件 / 工作区 / 内存的事务串行锁。
static LLM_CONFIG_TX_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 读取所有配置（返回 key-value Map）
///
/// 可用配置项：
/// - nginx_conf_path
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
    let _tx_guard = LLM_CONFIG_TX_LOCK.lock().await;
    crate::core::http::validate_model_base_url(&endpoint)?;
    if model.trim().is_empty() {
        return Err("模型名称不能为空".to_string());
    }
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
    let protocol = if protocol == "anthropic" {
        "anthropic"
    } else {
        "openai"
    }
    .to_string();

    let api_key = api_key.trim().to_string();
    let endpoint = endpoint.trim().trim_end_matches('/').to_string();
    let model = model.trim().to_string();

    // 先准备新配置，所有持久化动作成功后再替换内存；任何一步失败都返回 Err，
    // 不再出现“UI 以为已保存、重启却变回旧值”的静默成功。
    let previous = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let next = crate::LlmConfig {
        endpoint: endpoint.clone(),
        model: model.clone(),
        api_key: api_key.clone(),
        protocol: protocol.clone(),
        planner_model: planner_model.clone(),
        summary_model: summary_model.clone(),
        reasoning_effort: reasoning_effort.clone(),
        max_tokens,
        context_length,
    };
    let previous_secret = crate::core::secrets::get_active_llm_secret().ok().flatten();

    // 1. 凭据只写系统库。模型 profile 的 key 由前端按 profile id 单独管理；
    //    active 条目供后端启动恢复和不携带 profile id 的旧调用使用。
    crate::core::secrets::set_active_llm_secret(&api_key)?;

    let rollback = |reason: String| -> String {
        if let Some(old_key) = previous_secret.as_deref() {
            let _ = crate::core::secrets::set_active_llm_secret(old_key);
        } else {
            let _ = crate::core::secrets::delete_active_llm_secret();
        }
        let _ = persist_llm_config(&app, &previous);
        reason
    };

    // 2. 全局文件只保存非敏感配置，供启动恢复端点/模型/协议等。
    if let Err(e) = persist_llm_config(&app, &next) {
        return Err(rollback(format!("持久化全局模型配置失败: {e}")));
    }

    // 3. 再更新当前知识库的非敏感镜像。凭据永久删除（含历史 localLlmToken）。
    let setting_path = std::path::Path::new(&dir_path)
        .join(".mdgo")
        .join("setting.json");
    let kb_result = config_io::update_json_object(&setting_path, |obj| {
        obj.insert("localLlmEndpoint".into(), Value::String(endpoint.clone()));
        obj.insert("localLlmModel".into(), Value::String(model.clone()));
        obj.remove("localLlmToken");
        obj.insert("localLlmProtocol".into(), Value::String(protocol.clone()));
        match &planner_model {
            Some(v) => {
                obj.insert("localLlmPlannerModel".into(), Value::String(v.clone()));
            }
            None => {
                obj.remove("localLlmPlannerModel");
            }
        }
        match &summary_model {
            Some(v) => {
                obj.insert("localLlmSummaryModel".into(), Value::String(v.clone()));
            }
            None => {
                obj.remove("localLlmSummaryModel");
            }
        }
        match &reasoning_effort {
            Some(v) => {
                obj.insert("localLlmReasoningEffort".into(), Value::String(v.clone()));
            }
            None => {
                obj.remove("localLlmReasoningEffort");
            }
        }
        match max_tokens {
            Some(v) => {
                obj.insert("localLlmMaxTokens".into(), Value::Number((v as u64).into()));
            }
            None => {
                obj.remove("localLlmMaxTokens");
            }
        }
        if context_length > 0 {
            obj.insert(
                "localLlmContextLength".into(),
                Value::Number((context_length as u64).into()),
            );
        } else {
            obj.remove("localLlmContextLength");
        }
        config_io::migrate_workspace(obj);
        Ok(())
    });
    if let Err(e) = kb_result {
        return Err(rollback(format!("写入知识库模型配置失败: {e}")));
    }

    // 所有持久化成功后才提交内存，并清空客户端缓存（旧 key 不再留在缓存里）。
    {
        let mut cfg = state.llm_config.write().unwrap_or_else(|e| e.into_inner());
        *cfg = next;
    }
    state.llm_client_cache.lock().await.clear();
    log::info!("[config] LLM 配置已更新: path={}", setting_path.display());
    Ok(())
}

/// 清空后端当前模型配置（删除最后一个接入层时调用）。这是显式撤销：
/// 不依赖“endpoint 为空就跳过同步”，会删除 active 密钥与内存客户端缓存。
#[tauri::command]
pub async fn llm_clear_active_config(
    app: AppHandle,
    state: State<'_, AppState>,
    dir_path: Option<String>,
) -> Result<(), String> {
    let _tx_guard = LLM_CONFIG_TX_LOCK.lock().await;
    let previous_cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    // 删除前先保留可回滚的旧值；读都读不到时不要把唯一凭据删掉再报错。
    let previous_secret = crate::core::secrets::get_active_llm_secret()?;
    let restore = |reason: String| -> String {
        match previous_secret.as_deref() {
            Some(old_key) => {
                if let Err(e) = crate::core::secrets::set_active_llm_secret(old_key) {
                    log::error!("[config] 撤销模型配置失败后恢复旧密钥失败: {e}");
                }
            }
            None => {
                if let Err(e) = crate::core::secrets::delete_active_llm_secret() {
                    log::error!("[config] 撤销模型配置失败后清理新密钥失败: {e}");
                }
            }
        }
        if let Err(e) = persist_llm_config(&app, &previous_cfg) {
            log::error!("[config] 撤销模型配置失败后恢复旧全局配置失败: {e}");
        }
        reason
    };
    crate::core::secrets::delete_active_llm_secret()?;
    let cleared = crate::LlmConfig::default();
    if let Err(e) = persist_llm_config(&app, &cleared) {
        return Err(restore(format!("清空全局模型配置失败: {e}")));
    }
    if let Some(dir) = dir_path.filter(|d| !d.trim().is_empty()) {
        let path = std::path::Path::new(&dir)
            .join(".mdgo")
            .join("setting.json");
        if path.exists() {
            if let Err(e) = config_io::update_json_object(&path, |obj| {
                for key in [
                    "localLlmEndpoint",
                    "localLlmModel",
                    "localLlmProtocol",
                    "localLlmPlannerModel",
                    "localLlmSummaryModel",
                    "localLlmReasoningEffort",
                    "localLlmMaxTokens",
                    "localLlmContextLength",
                    "localLlmToken",
                ] {
                    obj.remove(key);
                }
                config_io::migrate_workspace(obj);
                Ok(())
            }) {
                return Err(restore(format!("清空知识库模型配置失败: {e}")));
            }
        }
    }
    *state.llm_config.write().unwrap_or_else(|e| e.into_inner()) = cleared;
    state.llm_client_cache.lock().await.clear();
    log::info!("[config] 已撤销当前模型配置及系统凭据库中的 active 密钥");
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

/// RAG 检索参数的写入 DTO（系统设置面板以 camelCase 提交，字段全部可选）。
///
/// 与 `IndexerConfig` 的 snake_case 序列化不同：设置面板的 JSON 走 camelCase（与其它系统设置一致），
/// 这里显式反序列化 + 逐字段 clamp，避免"面板里能填非法值、后端静默接受"。
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RagSettingDto {
    // 统一用 f64 接收：面板/手写 JSON 里出现 12.5、448.0 这类数值时不至于让整段解析失败
    // （旧实现用 u32，一个字段类型不符 → 整段 rag 被丢弃、参数静默不生效）。
    top_k: Option<f64>,
    min_score: Option<f64>,
    chunk_size: Option<f64>,
    chunk_overlap: Option<f64>,
    fusion_alpha: Option<f64>,
    max_context_docs: Option<f64>,
    max_chunks_per_doc: Option<f64>,
    candidate_k: Option<f64>,
    rrf_k: Option<f64>,
    vec_min_score: Option<f64>,
    rerank_min_score: Option<f64>,
    rerank_max_candidates: Option<f64>,
    rerank_blend: Option<f64>,
    bm25_msm_ratio: Option<f64>,
    reranker_enabled: Option<bool>,
    evidence_check_enabled: Option<bool>,
}

/// 把 `setting.json` 里的 `rag` 段应用到内存配置（**后端从此文件获取的唯一入口**）。
/// 纯函数：把 `rag` 段应用到配置（可单测，不依赖 AppState）。
/// 纯函数：把 `rag` 段应用到配置（可单测，不依赖 AppState）。
///
/// 返回是否解析成功；分块参数复用 `validate_chunk_params`，非法值只保留原值（不阻断其它参数）。
/// 数值字段的容错转换：四舍五入 + clamp；非有限值（NaN/inf）视为未提供。
fn as_u32(v: Option<f64>, lo: u32, hi: u32) -> Option<u32> {
    v.filter(|x| x.is_finite())
        .map(|x| (x.round() as i64).clamp(lo as i64, hi as i64) as u32)
}

fn as_usize(v: Option<f64>, lo: usize, hi: usize) -> Option<usize> {
    v.filter(|x| x.is_finite())
        .map(|x| (x.round() as i64).clamp(lo as i64, hi as i64) as usize)
}

fn as_f32(v: Option<f64>, lo: f32, hi: f32) -> Option<f32> {
    v.filter(|x| x.is_finite())
        .map(|x| (x as f32).clamp(lo, hi))
}

fn apply_rag_to_config(cfg: &mut IndexerConfig, rag: &Value) -> bool {
    let dto: RagSettingDto = match serde_json::from_value(rag.clone()) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("[config] setting.json 的 rag 段解析失败（忽略）: {}", e);
            return false;
        }
    };
    if let Some(v) = as_u32(dto.top_k, 1, 50) {
        cfg.top_k = v;
    }
    if let Some(v) = as_u32(dto.candidate_k, 10, 500) {
        cfg.candidate_k = v;
    }
    if let Some(v) = as_u32(dto.rrf_k, 1, 200) {
        cfg.rrf_k = v;
    }
    if let Some(v) = as_u32(dto.rerank_max_candidates, 1, 100) {
        cfg.rerank_max_candidates = v;
    }
    if let Some(v) = as_usize(dto.max_context_docs, 1, 10) {
        cfg.max_context_docs = v;
    }
    if let Some(v) = as_usize(dto.max_chunks_per_doc, 1, 10) {
        cfg.max_chunks_per_doc = v;
    }
    if let Some(v) = as_f32(dto.min_score, 0.0, 1.0) {
        cfg.min_score = v;
    }
    if let Some(v) = as_f32(dto.fusion_alpha, 0.0, 1.0) {
        cfg.fusion_alpha = v;
    }
    if let Some(v) = as_f32(dto.vec_min_score, 0.0, 1.0) {
        cfg.vec_min_score = v;
    }
    if let Some(v) = as_f32(dto.rerank_min_score, 0.0, 1.0) {
        cfg.rerank_min_score = v;
    }
    if let Some(v) = as_f32(dto.rerank_blend, 0.0, 1.0) {
        cfg.rerank_blend = v;
    }
    if let Some(v) = as_f32(dto.bm25_msm_ratio, 0.0, 1.0) {
        cfg.bm25_msm_ratio = v;
    }
    if let Some(v) = dto.reranker_enabled {
        cfg.reranker_enabled = v;
    }
    if let Some(v) = dto.evidence_check_enabled {
        cfg.evidence_check_enabled = v;
    }
    let want_size = as_usize(dto.chunk_size, 64, 4000);
    let want_overlap = as_usize(dto.chunk_overlap, 0, 500);
    if want_size.is_some() || want_overlap.is_some() {
        match crate::commands::knowledge::validate_chunk_params(
            want_size,
            want_overlap,
            cfg.chunk_size,
            cfg.chunk_overlap,
        ) {
            Ok((size, overlap)) => {
                cfg.chunk_size = size;
                cfg.chunk_overlap = overlap;
            }
            Err(e) => log::warn!("[config] 设置里的分块参数非法（保留原值）: {}", e),
        }
    }
    true
}

/// 把工作区的 `rag` 快照应用到内存配置。RAG 按用户审批选择为“仅当前知识库”：
/// 缺少 `rag`（新库/旧库）时必须回到代码默认值，绝不沿用上一个知识库的状态。
/// 为应用一份工作区 RAG 快照准备配置：检索参数从默认开始，运行态字段原样保留。
fn new_rag_config_preserving_runtime(previous: &IndexerConfig) -> IndexerConfig {
    let mut cfg = IndexerConfig::default();
    // 这些字段不属于 RAG 设置、也不是按知识库保存的检索参数。重置 RAG 默认值时必须
    // 保留当前运行状态，不能把代码索引开关、黑名单等一起清回默认。
    cfg.dir_blacklist = previous.dir_blacklist.clone();
    cfg.file_blacklist = previous.file_blacklist.clone();
    cfg.recall_pool_scale = previous.recall_pool_scale;
    cfg.index_code_files = previous.index_code_files;
    cfg
}

fn apply_rag_setting(state: &AppState, rag: Option<&Value>) -> bool {
    let previous = state.config_store.read().clone();
    let was_enabled = previous.reranker_enabled;
    let mut cfg = new_rag_config_preserving_runtime(&previous);
    let parsed = match rag {
        Some(v) => apply_rag_to_config(&mut cfg, v),
        None => true,
    };
    if !parsed {
        // 解析失败：保持默认值而不是沿用上一个库或部分脏值。
        cfg = new_rag_config_preserving_runtime(&previous);
    }
    let turned_off = was_enabled && !cfg.reranker_enabled;
    state.config_store.update(cfg);
    if turned_off {
        // 仅在"开 → 关"时卸载（每次 load 都调 force_unload 会白抢一次会话锁）
        crate::core::search::rerank::unload_now();
    }
    parsed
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
    state: State<'_, AppState>,
    dir_path: String,
    settings: serde_json::Value,
) -> Result<(), String> {
    // 1. 先迁移可能残留的历史明文 token，再原子合并写（保留前端未提交的键）。
    let setting_path = std::path::Path::new(&dir_path)
        .join(".mdgo")
        .join("setting.json");
    let legacy_existing = config_io::read_json_object(&setting_path)?;
    let legacy_token = settings
        .get("localLlmToken")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            legacy_existing
                .get("localLlmToken")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
        });
    if let Some(token) = legacy_token.as_deref() {
        // 迁移失败就不能删除旧凭据，宁可让保存失败提示用户。
        crate::core::secrets::set_active_llm_secret(token)?;
    }
    let merged = config_io::update_json_object(&setting_path, |obj| {
        let existing = Value::Object(obj.clone());
        let mut merged = merge_settings_file(&existing, &settings);
        if let Some(m) = merged.as_object_mut() {
            // 凭据不进入工作区配置或备份。
            m.remove("localLlmToken");
            let incoming_version = m.get("schemaVersion").and_then(Value::as_u64).unwrap_or(0);
            if incoming_version < config_io::WORKSPACE_SCHEMA_VERSION {
                m.insert(
                    "schemaVersion".into(),
                    Value::from(config_io::WORKSPACE_SCHEMA_VERSION),
                );
            }
        }
        let mut merged_obj = merged
            .as_object()
            .cloned()
            .ok_or_else(|| "设置必须是 JSON 对象".to_string())?;
        config_io::migrate_workspace(&mut merged_obj);
        *obj = merged_obj;
        Ok(Value::Object(obj.clone()))
    })?;

    // RAG 检索参数：从同一份 setting.json 应用。没有 rag 时回到默认，
    // 这是“当前知识库”语义的一部分，不能让上一个库的参数残留。
    let rag = merged.get("rag");
    if apply_rag_setting(&state, rag) {
        log::info!("[config] RAG 检索参数已从 setting.json 应用");
    } else {
        log::warn!("[config] 当前库 rag 段非法，已回退安全默认值");
    }

    log::info!(
        "[config] 全量设置已保存（合并写）: {}",
        setting_path.display()
    );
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

/// 把非敏感的内存配置原子落盘（应用数据目录），供下次启动加载。
///
/// API Key 永远不写入这里；它只存在系统凭据库的 active 条目中。
fn persist_llm_config(app: &AppHandle, cfg: &LlmConfig) -> Result<(), String> {
    let path = llm_config_path(app)?;
    let value = serde_json::json!({
        "endpoint": cfg.endpoint,
        "model": cfg.model,
        "protocol": cfg.protocol,
        "plannerModel": cfg.planner_model,
        "summaryModel": cfg.summary_model,
        "reasoningEffort": cfg.reasoning_effort,
        "maxTokens": cfg.max_tokens,
        "contextLength": cfg.context_length,
    });
    let obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| "构造 LLM 配置对象失败".to_string())?;
    config_io::write_json_object(&path, &obj)
}

/// 启动时从磁盘恢复非敏感 LLM 配置，并从系统凭据库读取 active key。
///
/// 兼容迁移：旧 `llm_config.json` 中的 `apiKey` 在成功写入 keyring 后会从
/// 文件移除；若凭据库不可用则保留原文件并在本次内存中使用旧值，避免丢 key。
pub(crate) fn load_persisted_llm_config(app: &AppHandle) -> Option<LlmConfig> {
    let path = llm_config_path(app).ok()?;
    let obj = match config_io::read_json_object(&path) {
        Ok(obj) if obj.is_empty() => return Some(LlmConfig::default()),
        Ok(obj) => obj,
        Err(e) => {
            log::error!("[config] 读取全局模型配置失败，本次保持未配置且不覆盖原文件: {e}");
            return None;
        }
    };
    let v = Value::Object(obj);
    let get = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let norm = |k: &str| {
        let s = get(k);
        if s.is_empty() { None } else { Some(s) }
    };
    let protocol = if get("protocol") == "anthropic" {
        "anthropic"
    } else {
        "openai"
    }
    .to_string();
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
    let mut cfg = LlmConfig {
        endpoint: get("endpoint"),
        model: get("model"),
        api_key: String::new(),
        protocol,
        planner_model: norm("plannerModel"),
        summary_model: norm("summaryModel"),
        reasoning_effort: norm("reasoningEffort"),
        max_tokens,
        context_length,
    };
    // 旧版本可能持久化过非回环明文 HTTP。启动恢复时同样执行当前安全约束，
    // 不能绕过表单/保存入口直接把历史不安全端点重新用于携带密钥的请求。
    if !cfg.endpoint.is_empty() {
        if let Err(e) = crate::core::http::validate_model_base_url(&cfg.endpoint) {
            log::error!("[config] 忽略历史模型端点（安全校验未通过）: {e}");
            cfg.endpoint.clear();
        }
    }
    let legacy_key = get("apiKey");
    match crate::core::secrets::get_active_llm_secret() {
        Ok(Some(key)) => {
            cfg.api_key = key;
            if !legacy_key.is_empty() {
                // 旧文件中的值已被 keyring 取代，清除明文（备份也脱敏）。
                if let Err(e) = persist_llm_config(app, &cfg) {
                    log::warn!("[config] 清理全局模型配置旧明文失败: {e}");
                }
            }
        }
        Ok(None) if !legacy_key.is_empty() => {
            cfg.api_key = legacy_key.clone();
            match crate::core::secrets::set_active_llm_secret(&legacy_key) {
                Ok(()) => {
                    if let Err(e) = persist_llm_config(app, &cfg) {
                        log::warn!("[config] 迁移模型密钥后重写配置失败: {e}");
                    } else {
                        log::info!("[config] 已将旧全局模型密钥迁移到系统凭据库");
                    }
                }
                Err(e) => {
                    log::error!("[config] 模型密钥迁移到系统凭据库失败，保留旧文件仅内存使用: {e}");
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            log::error!("[config] 读取系统凭据库失败: {e}");
            cfg.api_key = legacy_key;
        }
    }
    Some(cfg)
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
    let cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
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
    // 读取失败（损坏/权限）必须返回错，让前端保留现状并提示；不能当空对象继续覆盖。
    let mut obj = config_io::read_json_object(&setting_path)?;

    // 旧工作区的明文 token：先迁移到系统凭据库，再清理工作区明文。若 keyring
    // 写入失败则保留旧配置并报错，不丢凭据。
    if let Some(legacy_token) = obj
        .get("localLlmToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    {
        let has_active = state
            .llm_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .api_key
            .trim()
            .to_string();
        let token = if has_active.is_empty() {
            crate::core::secrets::set_active_llm_secret(&legacy_token)?;
            let mut cfg = state.llm_config.write().unwrap_or_else(|e| e.into_inner());
            if cfg.api_key.trim().is_empty() {
                cfg.api_key = legacy_token.clone();
            }
            legacy_token
        } else {
            has_active
        };
        let _ = token;
    }
    let migrated = {
        let before = obj.clone();
        let changed = config_io::migrate_workspace(&mut obj);
        changed && before != obj
    };
    if migrated {
        config_io::write_json_object(&setting_path, &obj)?;
    }
    let mut config = Value::Object(obj);

    // 内存 LLM 配置优先（仅当已配置时覆盖，避免空配置误清文件值）。
    // 只回送非敏感字段；凭据由按 profile 的 keyring 命令单独读取。
    let cfg = state
        .llm_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !cfg.endpoint.is_empty() || !cfg.model.is_empty() {
        if let Some(obj) = config.as_object_mut() {
            obj.insert("localLlmEndpoint".into(), Value::String(cfg.endpoint));
            obj.insert("localLlmModel".into(), Value::String(cfg.model));
            obj.remove("localLlmToken");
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
    // RAG 检索参数按用户名明确选择是“当前知识库”作用域：无 rag 时也应用
    // 默认快照（清掉上一个库的 ConfigStore 状态）。
    if apply_rag_setting(&state, config.get("rag")) {
        log::info!("[config] RAG 检索参数已从当前知识库快照加载（无段则默认）");
    } else {
        log::warn!("[config] 当前库 rag 段非法，已回退默认值");
    }

    Ok(config)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rag_reset_preserves_unrelated_runtime_configuration() {
        let mut previous = crate::core::IndexerConfig::default();
        previous.dir_blacklist = vec!["node_modules".into()];
        previous.file_blacklist = vec!["*.tmp".into()];
        previous.recall_pool_scale = 1.75;
        previous.index_code_files = true;
        previous.top_k = 50;
        previous.reranker_enabled = true;
        let next = super::new_rag_config_preserving_runtime(&previous);
        assert_eq!(next.dir_blacklist, previous.dir_blacklist);
        assert_eq!(next.file_blacklist, previous.file_blacklist);
        assert_eq!(next.recall_pool_scale, 1.75);
        assert!(next.index_code_files, "RAG 重置不能关闭代码索引");
        assert_eq!(next.top_k, crate::core::IndexerConfig::default().top_k);
        assert!(!next.reranker_enabled);
    }

    /// RAG 设置段：camelCase 解析 + 缺字段容忍（前端只提交自己编辑过的键）
    #[test]
    fn rag_setting_dto_parses_camel_case_and_tolerates_missing() {
        let v = serde_json::json!({
            "topK": 12,
            "rerankMinScore": 0.0,
            "rerankBlend": 0.35,
            "rerankerEnabled": false,
            "chunkSize": 448,
            "chunkOverlap": 56,
            "bogusKey": "ignored"
        });
        let dto: RagSettingDto = serde_json::from_value(v).expect("camelCase 应可解析");
        assert_eq!(dto.top_k, Some(12.0));
        assert_eq!(dto.rerank_min_score, Some(0.0));
        assert_eq!(dto.rerank_blend, Some(0.35));
        assert_eq!(dto.reranker_enabled, Some(false));
        assert_eq!(dto.chunk_size, Some(448.0));
        assert_eq!(
            dto.rerank_max_candidates, None,
            "缺字段应为 None（保留后端原值）"
        );
    }

    /// 应用 `rag` 段：camelCase 生效、越界值被 clamp、非法分块参数保留原值（不阻断）
    #[test]
    fn rag_setting_applies_clamps_and_keeps_invalid_chunk() {
        let mut cfg = crate::core::config::IndexerConfig::default();
        let before_size = cfg.chunk_size;
        let before_overlap = cfg.chunk_overlap;
        let v = serde_json::json!({
            "topK": 999,            // clamp 到与前端口径一致的 50
            "minScore": -1.0,       // clamp 到 0
            "rerankBlend": 0.5,
            "rerankMaxCandidates": 0, // clamp 到 1
            "rerankerEnabled": true,
            "chunkSize": 999999,    // 非法（超模型窗口）→ 保留原值
            "chunkOverlap": 56
        });
        assert!(apply_rag_to_config(&mut cfg, &v));
        assert_eq!(cfg.top_k, 50);
        assert_eq!(cfg.min_score, 0.0);
        assert_eq!(cfg.rerank_blend, 0.5);
        assert_eq!(cfg.rerank_max_candidates, 1);
        assert!(cfg.reranker_enabled);
        assert_eq!(cfg.chunk_size, before_size, "非法分块参数必须保留原值");
        assert_eq!(cfg.chunk_overlap, before_overlap);

        // 解析失败（类型不符）→ 返回 false 且不改动配置
        let mut cfg2 = crate::core::config::IndexerConfig::default();
        assert!(!apply_rag_to_config(
            &mut cfg2,
            &serde_json::json!({"topK": "abc"})
        ));
        assert_eq!(cfg2.top_k, 10);
    }

    /// 数值容错：小数（12.5 / 448.6）不会让整段 rag 解析失败，按四舍五入 + clamp 落地
    #[test]
    fn rag_setting_tolerates_fractional_numbers() {
        let mut cfg = crate::core::config::IndexerConfig::default();
        let v = serde_json::json!({ "topK": 12.5, "chunkSize": 448.6, "chunkOverlap": 56.2, "minScore": 1.7 });
        assert!(
            apply_rag_to_config(&mut cfg, &v),
            "小数不应导致整段解析失败"
        );
        assert_eq!(cfg.top_k, 13, "12.5 四舍五入");
        assert_eq!(cfg.chunk_size, 449);
        assert_eq!(cfg.min_score, 1.0, "越界值被 clamp 到 1.0");
    }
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
        assert_eq!(
            merged["localLlmPlannerModel"], "planner-x",
            "规划模型不得被删除"
        );
        assert_eq!(merged["localLlmToken"], "key-new", "提交的键应覆盖旧值");
        assert_eq!(
            merged["graphqlEndpoint"], "http://localhost:8091/graphql",
            "未提交的其它键保持"
        );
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
        let get = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let norm = |k: &str| {
            let s = get(k);
            if s.is_empty() { None } else { Some(s) }
        };
        assert_eq!(get("protocol"), "anthropic");
        assert_eq!(norm("plannerModel"), None, "空串必须归一为 None");
        assert_eq!(norm("summaryModel"), Some("s1".to_string()));
        assert_eq!(v.get("maxTokens").and_then(|x| x.as_u64()), Some(4096));
    }
}
