use tauri::{AppHandle, Emitter, Manager};

use crate::core::skill::SkillScope;
use crate::core::types::{FileTypeCount, IndexMeta};
use crate::core::{IndexerConfig, KbIndexResult, KbProgress, KbStatus, SearchHit, call_embedding_query};
use crate::AppState;

// ─── 数据结构 ───

#[derive(Debug, serde::Serialize)]
pub struct KbDashboardStats {
    pub storage_size: String,
    pub type_distribution: Vec<FileTypeCount>,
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
/// P0-1 分块参数校验（🟠 M27 修复：`kb_index` / `kb_update_indexer_config` 共用同一规则，
/// 杜绝双份复制漂移；并新增 **size+overlap 联合校验**，对齐 I-budget-2 不变式）。
///
/// - `chunk_size` 必须在 [64, 窗口−8]（token）；
/// - `chunk_overlap` 必须 < `chunk_size / 2`；
/// - `chunk_size + chunk_overlap ≤ 窗口−8`：否则 `ChunkBudget::from_config` 会把 overlap
///   静默钳到 0（用户设置被悄悄丢弃），此处改为显式拒绝；
/// - 返回最终生效的 `(chunk_size, chunk_overlap)`（未提供的参数沿用当前配置值参与校验）。
fn validate_chunk_params(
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
    let result = state
        .indexer
        .index_all(&dir_path, move |percent, msg| {
            let _ = app_handle.emit(
                "kb-progress",
                KbProgress {
                    percent,
                    message: msg.to_string(),
                },
            );
        })
        .await;

    // 无论成功失败都恢复 watcher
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
                },
            );
        })
        .await;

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
                },
            );
        })
        .await;
    state.watcher.resume();

    result
}

/// 获取当前索引器配置
#[tauri::command]
pub async fn kb_get_indexer_config(app: AppHandle) -> Result<IndexerConfig, String> {
    let state = app.state::<AppState>();
    Ok(state.config_store.read())
}

/// 更新索引器配置（不影响当前索引状态）
#[tauri::command]
pub async fn kb_update_indexer_config(
    app: AppHandle,
    chunk_size: Option<usize>,
    chunk_overlap: Option<usize>,
    top_k: Option<u32>,
    min_score: Option<f32>,
    fusion_alpha: Option<f32>,
    max_context_docs: Option<usize>,
    max_chunks_per_doc: Option<usize>,
    candidate_k: Option<u32>,
    rrf_k: Option<u32>,
    vec_min_score: Option<f32>,
    rerank_min_score: Option<f32>,
    bm25_msm_ratio: Option<f32>,
    reranker_enabled: Option<bool>,
    evidence_check_enabled: Option<bool>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut cfg = state.config_store.read();

    let (size, overlap) = validate_chunk_params(chunk_size, chunk_overlap, cfg.chunk_size, cfg.chunk_overlap)?;
    cfg.chunk_size = size;
    cfg.chunk_overlap = overlap;
    if let Some(v) = top_k { cfg.top_k = v; }
    if let Some(v) = min_score { cfg.min_score = v; }
    if let Some(v) = fusion_alpha { cfg.fusion_alpha = v.clamp(0.0, 1.0); }
    if let Some(v) = max_context_docs { cfg.max_context_docs = v.max(1); }
    if let Some(v) = max_chunks_per_doc { cfg.max_chunks_per_doc = v.max(1); }
    if let Some(v) = candidate_k { cfg.candidate_k = v.max(10); }
    if let Some(v) = rrf_k { cfg.rrf_k = v.max(1); }
    if let Some(v) = vec_min_score { cfg.vec_min_score = v.clamp(0.0, 1.0); }
    if let Some(v) = rerank_min_score { cfg.rerank_min_score = v.clamp(0.0, 1.0); }
    if let Some(v) = bm25_msm_ratio { cfg.bm25_msm_ratio = v.clamp(0.0, 1.0); }
    if let Some(v) = reranker_enabled {
        cfg.reranker_enabled = v;
        // 关闭精排 → 立即卸载常驻的精排会话（释放约 1GB 显存）；重新启用时按需重建。
        if !v && crate::core::search::rerank::unload_now() {
            log::info!("[knowledge] 精排已关闭，会话已卸载并释放显存");
        }
    }
    if let Some(v) = evidence_check_enabled { cfg.evidence_check_enabled = v; }
    state.config_store.update(cfg);
    Ok(())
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
    Ok(res.hits)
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
    Ok(HybridSearchResult {
        hits: res.hits,
        applied: res.applied_filters.unwrap_or_default(),
    })
}

#[tauri::command]
pub async fn kb_status(app: AppHandle, dir_path: String) -> Result<KbStatus, String> {
    let state = app.state::<AppState>();
    state.indexer.status(&dir_path).await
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

    Ok(KbDashboardStats {
        storage_size,
        type_distribution,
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
#[tauri::command]
pub async fn kb_embedding_info() -> Result<crate::core::types::KbEmbeddingInfo, String> {
    use crate::core::db::utils as db_utils;

    // 模型既未在进程内就绪，也未在磁盘缓存 → 返回下载中/失败状态（非阻塞）
    if !db_utils::is_model_ready() && !crate::core::model_download::is_model_cached() {
        let status = if db_utils::model_load_error().is_some() {
            "error"
        } else {
            "downloading"
        };
        return Ok(crate::core::types::KbEmbeddingInfo {
            model_name: db_utils::get_local_embedding_model_name(),
            dimension: 0,
            status: status.into(),
            max_position_embeddings: 0,
        });
    }

    // 模型已就绪，在阻塞池中初始化并返回真实维度
    tokio::task::spawn_blocking(|| {
        let dimension = db_utils::get_local_embedding_dimension()?;
        let model_name = db_utils::get_local_embedding_model_name();
        Ok::<_, String>(crate::core::types::KbEmbeddingInfo {
            model_name,
            dimension,
            status: "loaded".into(),
            // P0-1：前端据此约束 chunk_size 上限（窗口 - special tokens 预留）
            max_position_embeddings: crate::core::get_max_seq_len() as u32,
        })
    })
    .await
    .map_err(|e| format!("Embedding 任务执行失败: {}", e))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 🟠 M27：分块参数校验——范围 / overlap 上限 / size+overlap 联合校验
    #[test]
    fn validate_chunk_params_range_and_joint() {
        // 窗口 512 → max_ok = 504
        // 合法值
        let ok = validate_chunk_params(Some(448), Some(56), 448, 56).unwrap();
        assert_eq!(ok, (448, 56));

        // chunk_size 超窗口
        assert!(validate_chunk_params(Some(600), None, 448, 56).is_err());
        // chunk_size 低于下限
        assert!(validate_chunk_params(Some(32), None, 448, 56).is_err());
        // overlap ≥ size/2
        assert!(validate_chunk_params(Some(448), Some(224), 448, 56).is_err());
        // 联合校验：448 + 100 > 504 → 拒绝（旧实现会通过并静默钳 overlap 到 0）
        assert!(validate_chunk_params(Some(448), Some(100), 448, 56).is_err());
        // 边界：恰好等于预算
        assert!(validate_chunk_params(Some(448), Some(56), 448, 56).is_ok());
    }
}

