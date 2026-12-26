use tauri::{AppHandle, Emitter, Manager};

use crate::core::skill::SkillScope;
use crate::core::types::{FileTypeCount, IndexMeta, IndexTypeStats};
use crate::core::{IndexerConfig, KbIndexResult, KbProgress, KbStatus, SearchHit, call_embedding_query};
use crate::AppState;

// ─── 数据结构 ───

#[derive(Debug, serde::Serialize)]
pub struct KbDashboardStats {
    pub storage_size: String,
    pub type_distribution: Vec<FileTypeCount>,
    /// 底层索引类型（source_kind）维度的核心数据类型统计。
    pub index_type_stats: IndexTypeStats,
}

/// Skill 统计项（列表每项仅展示名称 / ID / description / tools）
#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillStatItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
}

/// kb_skill 返回值：总量 / 分层（system / global / project）/ 启停 + 列表
#[derive(Debug, serde::Serialize)]
pub struct SkillStats {
    pub total: usize,
    pub system_count: usize,
    pub global_count: usize,
    pub project_count: usize,
    /// 各来源中**已启用**的数量：前端按来源画「段内分启用/停用」的堆叠条要用
    /// （`{scope}_count` 与 `{scope}_enabled` 相减即该来源的停用数）。
    pub system_enabled: usize,
    pub global_enabled: usize,
    pub project_enabled: usize,
    pub enabled_count: usize,
    pub disabled_count: usize,
    pub skills: Vec<SkillStatItem>,
}

/// MCP 统计项（列表每项仅展示名称 / 类型 / 创建时间）
#[derive(Debug, Clone, serde::Serialize)]
pub struct McpStatItem {
    pub name: String,
    pub server_type: String,
    pub created_at: u64,
}

/// kb_mcp 返回值：已连接 / 已断开 / 失败 数量 + 列表
#[derive(Debug, serde::Serialize)]
pub struct McpStats {
    pub connected_count: usize,
    pub disconnected_count: usize,
    pub failed_count: usize,
    pub total: usize,
    pub servers: Vec<McpStatItem>,
}

// ─── 命令 ───

/// 索引当前目录（全量重建）
///
/// 使用本地模型，无需 API 配置。黑名单控制哪些目录/文件跳过。
/// P0-1 分块参数校验（🟠 M27 修复：`kb_index` / 系统设置 rag 段共用同一规则，
/// 杜绝双份复制漂移；并新增 **size+overlap 联合校验**，对齐 I-budget-2 不变式）。
///
/// - `chunk_size` 必须在 [64, 窗口−8]（token）；
/// - `chunk_overlap` 必须 < `chunk_size / 2`；
/// - `chunk_size + chunk_overlap ≤ 窗口−8`：否则 `ChunkBudget::from_config` 会把 overlap
///   静默钳到 0（用户设置被悄悄丢弃），此处改为显式拒绝；
/// - 返回最终生效的 `(chunk_size, chunk_overlap)`（未提供的参数沿用当前配置值参与校验）。
pub(crate) fn validate_chunk_params(
    chunk_size: Option<usize>,
    chunk_overlap: Option<usize>,
    current_size: usize,
    current_overlap: usize,
) -> Result<(usize, usize), String> {
    let max_seq = crate::core::get_max_seq_len();
    let max_ok = crate::core::db::token_budget::max_chunk_tokens(max_seq);

    let size = match chunk_size {
        Some(v) if v < 64 || v > max_ok => {
            return Err(format!(
                "chunk_size 需在 [64, {}]（token）之间；当前 embedding 模型窗口 {}，预留 {} token 给 special tokens",
                max_ok, max_seq, 8
            ));
        }
        Some(v) => v,
        None => current_size,
    };
    let overlap = chunk_overlap.unwrap_or(current_overlap);
    if overlap >= size / 2 {
        return Err(format!(
            "chunk_overlap 需小于 chunk_size 的一半（当前 chunk_size={} token）",
            size
        ));
    }
    if size.saturating_add(overlap) > max_ok {
        return Err(format!(
            "chunk_size + chunk_overlap 需 ≤ 模型窗口预算 {}（当前 {} + {} = {}）；请减小分块大小或重叠",
            max_ok,
            size,
            overlap,
            size.saturating_add(overlap)
        ));
    }
    Ok((size, overlap))
}

/// 索引期间自动暂停 watcher 增量处理，避免并发写 DB 竞态。
#[tauri::command]
pub async fn kb_index(
    app: AppHandle,
    dir_path: String,
    dir_blacklist: Vec<String>,
    file_blacklist: Vec<String>,
    chunk_size: Option<usize>,
    chunk_overlap: Option<usize>,
    top_k: Option<u32>,
    min_score: Option<f32>,
) -> Result<KbIndexResult, String> {
    let state = app.state::<AppState>();

    let old_cfg = state.config_store.read();
    // P0-1：分块参数校验（🟠 M27：公共校验函数，含 size+overlap 联合校验）
    let (chunk_size_final, chunk_overlap_final) = validate_chunk_params(
        chunk_size,
        chunk_overlap,
        old_cfg.chunk_size,
        old_cfg.chunk_overlap,
    )?;
    // 更新配置，保留已有值，新字段可选
    state.config_store.update(IndexerConfig {
        dir_blacklist,
        file_blacklist,
        chunk_size: chunk_size_final,
        chunk_overlap: chunk_overlap_final,
        top_k: top_k.unwrap_or(old_cfg.top_k),
        min_score: min_score.unwrap_or(old_cfg.min_score),
        ..old_cfg
    });

    // 暂停 watcher 增量处理（避免 index_all 与 watcher 并发写 DB）
    state.watcher.pause();

    // 委托 Indexer 执行全量索引。
    // `index_all` 需要 `'static` 闭包（内部会把它移到生产线程），而 `state` 仍借用
    // `app`，因此这里先 clone 一个 AppHandle 再 move 进闭包（不能直接 move `app`）。
    let app_handle = app.clone();
    let progress_dir = dir_path.clone();
    let result = state
        .indexer
        .index_all(&dir_path, move |percent, msg| {
            let _ = app_handle.emit(
                "kb-progress",
                KbProgress {
                    percent,
                    message: msg.to_string(),
                    dir_path: progress_dir.clone(),
                },
            );
        })
        .await;

    if let Err(ref e) = result {
        state.indexer.record_index_failure(&dir_path, e);
    } else {
        state.indexer.clear_index_failure(&dir_path);
        mark_provenance_migration_done(&dir_path);
    }
    // 无论成功失败都恢复 watcher（先记录结果，避免 watcher 立即增量覆盖错误态）
    state.watcher.resume();

    result
}

/// 增量索引：仅索引未索引的文件（不清理已有索引）///
/// 扫描目录后逐个检查 LanceDB，跳过已有 chunk 的文件，
/// 只对新文件执行 index_file。
#[tauri::command]
pub async fn kb_index_unindexed(
    app: AppHandle,
    dir_path: String,
    dir_blacklist: Vec<String>,
    file_blacklist: Vec<String>,
) -> Result<KbIndexResult, String> {
    let state = app.state::<AppState>();

    state.config_store.update(IndexerConfig {
        dir_blacklist,
        file_blacklist,
        ..state.config_store.read()
    });

    // 暂停 watcher 增量处理（避免并发写 DB）
    state.watcher.pause();

    let result = state
        .indexer
        .index_unindexed(&dir_path, |percent, msg| {
            let _ = app.emit(
                "kb-progress",
                KbProgress {
                    percent,
                    message: msg.to_string(),
                    dir_path: dir_path.clone(),
                },
            );
        })
        .await;

    if let Err(ref e) = result {
        state.indexer.record_index_failure(&dir_path, e);
    } else {
        state.indexer.clear_index_failure(&dir_path);
    }
    state.watcher.resume();

    result
}

/// **只重建指定文件类型**（Plan B v2 / Phase 0C："只重建受影响类型"）。
///
/// 用途：`KbStatus.stale_kinds` 非空时（例如升级了 pdf-inspector），用户可只重建该类型，
/// 不必全量重建——其它类型的 chunk 完全不动。
///
/// `kinds` 取值来自 `filekind` 注册表的 `source_kind`：
/// `pdf` / `office` / `markdown` / `code` / `text` / `data`。
#[tauri::command]
pub async fn kb_reindex_kinds(
    app: AppHandle,
    dir_path: String,
    kinds: Vec<String>,
) -> Result<KbIndexResult, String> {
    let state = app.state::<AppState>();

    // 与全量索引一致：先暂停 watcher 增量，避免并发写 DB
    state.watcher.pause();
    let result = state
        .indexer
        .reindex_kinds(&dir_path, &kinds, |percent, msg| {
            let _ = app.emit(
                "kb-progress",
                KbProgress {
                    percent,
                    message: msg.to_string(),
                    dir_path: dir_path.clone(),
                },
            );
        })
        .await;
    if let Err(ref e) = result {
        state.indexer.record_index_failure(&dir_path, e);
    } else {
        state.indexer.clear_index_failure(&dir_path);
    }
    state.watcher.resume();

    result
}

/// 获取当前索引器配置
#[tauri::command]
pub async fn kb_get_indexer_config(app: AppHandle) -> Result<IndexerConfig, String> {
    let state = app.state::<AppState>();
    Ok(state.config_store.read())
}


/// 混合检索（向量 + BM25 + RRF）
///
/// 内部自动使用本地模型生成查询向量，前端只需传入文本。
#[tauri::command]
pub async fn kb_search_hybrid(
    app: AppHandle,
    dir_path: String,
    query: String,
    top_k: u32,
) -> Result<Vec<SearchHit>, String> {
    let state = app.state::<AppState>();

    // 本地生成查询向量（bge-small-zh-v1.5, 维度由 config.json 动态决定）
    let query_text = query.clone();
    let query_embedding = tokio::task::spawn_blocking(move || call_embedding_query(&query_text))
        .await
        .map_err(|e| format!("Embedding 任务执行失败: {}", e))?
        .map_err(|e| format!("生成查询向量失败: {}", e))?;
    let query_vec = query_embedding
        .into_iter()
        .next()
        .ok_or("Embedding 返回空向量")?;

    let res = state
        .indexer
        .search(crate::core::search::facade::SearchRequest {
            dir_path: &dir_path,
            query: &query,
            query_vector: Some(&query_vec),
            filters: None,
            top_k,
            mode: crate::core::search::facade::RetrievalMode::Hybrid,
        })
        .await?;
    // 设置中的目录/文件黑名单即时兜底：不让尚未重建的旧索引 chunk 重新露出。
    let ignore = {
        let cfg = state.config_store.read();
        crate::core::db::utils::IgnoreMatcher::new(&cfg.dir_blacklist, &cfg.file_blacklist)
    };
    Ok(res
        .hits
        .into_iter()
        .filter(|h| ignore.allows_path(&h.doc_name, false))
        .collect())
}

/// 获取索引状态
/// 混合检索（带过滤器，分面下推）。
///
/// 与 [`kb_search_hybrid`] 的区别：
/// - 接受 [`SearchFilters`]（扩展名 / 标签 / 目录前缀 / 是否尊重查询意图）
/// - 过滤器在召回阶段生效，而不是在已返回的候选集内过滤
/// - 回传 `applied`（实际生效的意图与过滤条件），供前端解释"为什么这批结果被限定"
#[derive(Debug, serde::Serialize)]
pub struct HybridSearchResult {
    pub hits: Vec<SearchHit>,
    pub applied: crate::core::search::filters::AppliedSearchFilters,
}

#[tauri::command]
pub async fn kb_search_v2(
    app: AppHandle,
    dir_path: String,
    query: String,
    top_k: Option<u32>,
    filters: Option<crate::core::search::filters::SearchFilters>,
) -> Result<HybridSearchResult, String> {
    let state = app.state::<AppState>();
    let query_text = query.clone();
    let query_embedding = tokio::task::spawn_blocking(move || call_embedding_query(&query_text))
        .await
        .map_err(|e| format!("Embedding 任务执行失败: {}", e))?
        .map_err(|e| format!("生成查询向量失败: {}", e))?;
    let query_vec = query_embedding
        .into_iter()
        .next()
        .ok_or("Embedding 返回空向量")?;
    let top_k = top_k.unwrap_or(60).clamp(1, 500);
    let filters = filters.unwrap_or_default();
    let res = state
        .indexer
        .search(crate::core::search::facade::SearchRequest {
            dir_path: &dir_path,
            query: &query,
            query_vector: Some(&query_vec),
            filters: Some(&filters),
            top_k,
            mode: crate::core::search::facade::RetrievalMode::Hybrid,
        })
        .await?;
    let ignore = {
        let cfg = state.config_store.read();
        crate::core::db::utils::IgnoreMatcher::new(&cfg.dir_blacklist, &cfg.file_blacklist)
    };
    Ok(HybridSearchResult {
        hits: res
            .hits
            .into_iter()
            .filter(|h| ignore.allows_path(&h.doc_name, false))
            .collect(),
        applied: res.applied_filters.unwrap_or_default(),
    })
}

#[tauri::command]
pub async fn kb_status(app: AppHandle, dir_path: String) -> Result<KbStatus, String> {
    let state = app.state::<AppState>();
    let status = state.indexer.status(&dir_path).await?;
    // v0.4 索引 provenance（doc_id/version_id/chunk_id）：旧索引首次被打开时自动后台全量重建一次。
    // 只在已有索引且不处于构建中时触发；结果写入迁移标记，幂等不重复。
    let marker = provenance_marker_path(&dir_path);
    if !marker.exists()
        && !status.building
        && (status.indexed_at > 0 || status.file_count > 0 || status.chunk_count > 0)
    {
        static IN_FLIGHT: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashSet<String>>,
        > = std::sync::OnceLock::new();
        let set = IN_FLIGHT.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        let should_start = set
            .lock()
            .map(|mut guard| guard.insert(dir_path.clone()))
            .unwrap_or(false);
        if should_start {
            let indexer = state.indexer.clone();
            let dir_for_migration = dir_path.clone();
            tauri::async_runtime::spawn(async move {
                log::info!(
                    "[migration] 开始后台重建旧索引 provenance: {}",
                    dir_for_migration
                );
                match indexer.index_all(&dir_for_migration, |_, _| {}).await {
                    Ok(_) => mark_provenance_migration_done(&dir_for_migration),
                    Err(e) => log::warn!(
                        "[migration] 旧索引 provenance 重建失败，下次打开重试 ({}): {}",
                        dir_for_migration,
                        e
                    ),
                }
                if let Some(set) = IN_FLIGHT.get() {
                    if let Ok(mut guard) = set.lock() {
                        guard.remove(&dir_for_migration);
                    }
                }
            });
        }
    }
    Ok(status)
}

fn provenance_marker_path(dir_path: &str) -> std::path::PathBuf {
    std::path::Path::new(dir_path)
        .join(".mdgo")
        .join("index-provenance-v1.done")
}

fn mark_provenance_migration_done(dir_path: &str) {
    let marker = provenance_marker_path(dir_path);
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(marker, b"v1");
}

/// 清除索引
#[tauri::command]
pub async fn kb_clear(app: AppHandle, dir_path: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    state.indexer.clear(&dir_path).await
}

/// 递归计算目录下所有文件的总字节数
fn calc_dir_size(path: &std::path::Path) -> u64 {
    walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// 格式化字节数为人类可读字符串
fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[unit_idx])
    } else {
        format!("{:.1} {}", size, UNITS[unit_idx])
    }
}

/// 获取知识库仪表板统计（占用空间 + 文档类型分布）
#[tauri::command]
pub async fn kb_dashboard_stats(
    dir_path: String,
) -> Result<KbDashboardStats, String> {
    // 计算 .mdgo 目录实际占用空间
    let mdgo_dir = std::path::Path::new(&dir_path).join(".mdgo");
    let storage_size = if mdgo_dir.exists() {
        let bytes = calc_dir_size(&mdgo_dir);
        format_size(bytes)
    } else {
        "--".to_string()
    };

    // 从索引元数据中获取已索引文件的类型分布
    let data_dir = crate::core::db::utils::get_data_dir(&dir_path);
    let meta_path = std::path::Path::new(&data_dir).join("index_meta.json");
    let type_distribution = match std::fs::read_to_string(&meta_path) {
        Ok(c) => serde_json::from_str::<IndexMeta>(&c)
            .map(|meta| meta.type_distribution)
            .unwrap_or_default(),
        Err(_) => vec![],
    };
    let index_type_stats = crate::core::indexer::source_kind_stats(&dir_path).unwrap_or_default();

    Ok(KbDashboardStats {
        storage_size,
        type_distribution,
        index_type_stats,
    })
}

/// Skill 基本统计（总量 / 分层数量 / 启停数量 + 精简列表）。
///
/// 数据源为 `SkillRegistry`（内存注册表，首次访问 `ensure_loaded` 重建）。
/// 统计口径：
/// - 分层：system（系统内置）/ global（用户全局）/ project（项目）；
/// - 启停：按 `enabled` 字段；
/// - 列表：每项仅展示 id / name / description / tools（供前端表格精简展示）。
#[tauri::command]
pub async fn kb_skill(
    app: AppHandle,
    dir_path: String,
) -> Result<SkillStats, String> {
    let state = app.state::<AppState>();
    state.skill_registry.ensure_loaded(&dir_path)?;
    let skills = state.skill_registry.list(None);

    let total = skills.len();
    let system_count = skills.iter().filter(|s| s.scope == SkillScope::System).count();
    let global_count = skills.iter().filter(|s| s.scope == SkillScope::Global).count();
    let project_count = skills.iter().filter(|s| s.scope == SkillScope::Project).count();
    let system_enabled = skills
        .iter()
        .filter(|s| s.scope == SkillScope::System && s.enabled)
        .count();
    let global_enabled = skills
        .iter()
        .filter(|s| s.scope == SkillScope::Global && s.enabled)
        .count();
    let project_enabled = skills
        .iter()
        .filter(|s| s.scope == SkillScope::Project && s.enabled)
        .count();
    let enabled_count = skills.iter().filter(|s| s.enabled).count();
    let disabled_count = total - enabled_count;

    let list = skills
        .iter()
        .map(|s| SkillStatItem {
            id: s.id.clone(),
            name: s.name.clone(),
            description: s.description.clone(),
            tools: s.tools.clone(),
        })
        .collect();

    Ok(SkillStats {
        total,
        system_count,
        global_count,
        project_count,
        system_enabled,
        global_enabled,
        project_enabled,
        enabled_count,
        disabled_count,
        skills: list,
    })
}

/// MCP 基本统计（已连接 / 已断开 / 失败数量 + 精简列表）。
///
/// 数据源为 `McpRegistry`（内存注册表，`set_root` 后从 .mdgo/mcp.json 加载）。
/// 统计口径：
/// - connected = 已连接；stopped / connecting = 已断开；failed = 失败；
/// - 列表每项仅展示 name / server_type（stdio|http，由配置推断）/ created_at（秒）。
#[tauri::command]
pub async fn kb_mcp(
    app: AppHandle,
    dir_path: String,
) -> Result<McpStats, String> {
    let state = app.state::<AppState>();
    state.mcp.set_root(&dir_path).await;
    let stats = state.mcp.stats().await;

    let total = stats.len();
    let connected_count = stats.iter().filter(|s| s.status == "connected").count();
    let failed_count = stats.iter().filter(|s| s.status == "failed").count();
    let disconnected_count = total - connected_count - failed_count;

    let servers = stats
        .iter()
        .map(|s| McpStatItem {
            name: s.name.clone(),
            server_type: s.server_type.clone(),
            created_at: s.created_at,
        })
        .collect();

    Ok(McpStats {
        connected_count,
        disconnected_count,
        failed_count,
        total,
        servers,
    })
}

/// 获取嵌入模型信息（模型名称、向量维度、状态）
///
/// 模型下载由启动后台线程驱动；若尚未下载/部署完成，快速返回
/// `downloading` / `error` 状态，避免前端 invoke 挂起等待下载结束。
/// 已就绪时才进入 spawn_blocking 初始化 ONNX session 并返回真实维度。
///
/// 初始化失败也返回 `Ok(status = "error", error = Some(..))`，让「模型信息」
/// 卡片始终能显示真实模型名与错误原因，而不是整条命令失败后回退到旧名字。
#[tauri::command]
pub async fn kb_embedding_info() -> Result<crate::core::types::KbEmbeddingInfo, String> {
    use crate::core::db::utils as db_utils;
    use crate::core::types::KbEmbeddingInfo;

    // 模型既未在进程内就绪，也未在磁盘缓存 → 返回下载中/失败状态（非阻塞）
    if !db_utils::is_model_ready() && !crate::core::model_download::is_model_cached() {
        let error = db_utils::model_load_error();
        let status = if error.is_some() { "error" } else { "downloading" };
        return Ok(KbEmbeddingInfo {
            model_name: db_utils::get_local_embedding_model_name(),
            dimension: 0,
            status: status.into(),
            max_position_embeddings: 0,
            error,
        });
    }

    // 模型已缓存但可能尚未初始化：在阻塞池中初始化并返回真实维度与窗口。
    let init = tokio::task::spawn_blocking(|| {
        let dimension = db_utils::get_local_embedding_dimension()?;
        Ok::<_, String>((dimension, crate::core::get_max_seq_len() as u32))
    })
    .await;
    let model_name = db_utils::get_local_embedding_model_name();
    match init {
        Ok(Ok((dimension, max_position_embeddings))) => Ok(KbEmbeddingInfo {
            model_name,
            dimension,
            status: "loaded".into(),
            // P0-1：前端据此约束 chunk_size 上限（窗口 - special tokens 预留）
            max_position_embeddings,
            error: None,
        }),
        Ok(Err(e)) => Ok(KbEmbeddingInfo {
            model_name,
            dimension: 0,
            status: "error".into(),
            max_position_embeddings: 0,
            error: Some(e),
        }),
        Err(e) => Ok(KbEmbeddingInfo {
            model_name,
            dimension: 0,
            status: "error".into(),
            max_position_embeddings: 0,
            error: Some(format!("Embedding 任务执行失败: {}", e)),
        }),
    }
}

/// 获取 Reranker（精排）模型信息与运行状态（知识库「模型信息」卡片消费）。
///
/// 仅读取内存配置与运行时标志，不触发模型加载/下载，可安全地反复刷新。
#[tauri::command]
pub async fn kb_reranker_info(
    state: tauri::State<'_, AppState>,
) -> Result<crate::core::types::KbRerankerInfo, String> {
    let enabled = state.config_store.read().reranker_enabled;
    let cached = crate::core::model_download::is_reranker_cached();
    let loaded = crate::core::search::rerank::is_loaded();
    let (downloading, error) = crate::core::model_download::reranker_download_status();

    Ok(crate::core::types::KbRerankerInfo {
        model_name: crate::core::model_download::RERANKER_MODEL_NAME.to_string(),
        enabled,
        cached,
        loaded,
        downloading,
        error,
        max_length: crate::core::search::rerank::RERANK_MAX_SEQ as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 🟠 M27：分块参数校验——范围 / overlap 上限 / size+overlap 联合校验
    #[test]
    fn validate_chunk_params_range_and_joint() {
        // 预算随模型窗口变化（bge-m3 = 1024 → max_ok = 窗口−8），这里按实际窗口取上界，
        // 避免把"窗口 512 时代的 504"写死（换模型后会让断言失效）。
        let max_ok = crate::core::db::token_budget::max_chunk_tokens(crate::core::get_max_seq_len());
        assert!(max_ok > 448, "当前模型窗口应能容纳默认分块（max_ok={}）", max_ok);

        // 合法值
        let ok = validate_chunk_params(Some(448), Some(56), 448, 56).unwrap();
        assert_eq!(ok, (448, 56));

        // chunk_size 超窗口
        assert!(validate_chunk_params(Some(max_ok + 1), None, 448, 56).is_err());
        // chunk_size 低于下限
        assert!(validate_chunk_params(Some(32), None, 448, 56).is_err());
        // overlap ≥ size/2
        assert!(validate_chunk_params(Some(448), Some(224), 448, 56).is_err());
        // 联合校验：size + overlap 超预算 → 拒绝（旧实现会通过并静默钳 overlap 到 0）
        assert!(validate_chunk_params(Some(max_ok), Some(1), 448, 56).is_err());
        // 边界：size + overlap 恰好等于预算 → 通过
        assert!(validate_chunk_params(Some(max_ok - 10), Some(10), 448, 56).is_ok());
        assert!(validate_chunk_params(Some(448), Some(56), 448, 56).is_ok());
        // 回归：模型窗口 1024 时，512 合法（旧实现兜底 512 窗口会把 >504 误判为非法）
        if max_ok >= 520 {
            assert!(validate_chunk_params(Some(512), Some(56), 448, 56).is_ok());
        }
    }
}
