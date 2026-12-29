// ─── 支持平台：Windows 与 macOS（Apple Silicon / Intel x86_64）───
// Intel Mac 使用随包分发的 ORT 1.23.2 CPU 动态库；其他平台（如 Linux）
// 直接给出明确报错，而不是满屏 unresolved import。
#[cfg(not(any(
    target_os = "windows",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
)))]
compile_error!("mdgo 仅支持 Windows 与 macOS（Apple Silicon / Intel x86_64）；Linux 不受支持");

mod commands;
// 🟠 L31：`core` 保持私有（不暴露整个 core 层公共 API 面）；benchmark bin 通过
// 下面的窄门面 `bench_api` 访问所需符号（`required-features = ["bench"]` 见 Cargo.toml）。
mod core;
// Plan B v2 端到端验收 harness（真实样本，经 `MDGO_ACCEPT_DIR` 启用）。
// 放 crate 内是为了在不破坏上面 L31 边界的前提下拿到 `core` 的真实调用链。
#[cfg(test)]
mod acceptance;
mod services;
mod tray;

/// 🟠 L31：benchmark 专用窄门面——只在 `bench` feature 下公开，仅导出基准所需符号，
/// 默认构建不把 core 层（约 20 个模块）的公共 API 暴露到 `mdgo_lib` 外部。
#[cfg(feature = "bench")]
pub mod bench_api {
    pub use crate::core::db::utils::{call_embedding_query, embed_query, ensure_model_ready};
    pub use crate::core::indexer::{ChunkAuditFile, ChunkAuditReport};
    pub use crate::core::search::facade::{RetrievalMode, SearchRequest, SearchResult};
    pub use crate::core::{ConfigStore, Indexer, IndexerConfig};
}

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::core::agent::planner::PlanDecision;
use crate::core::approval::transport::IpcApprovalTransport;
use crate::core::knowledge::bookmark::enrichment::BookmarkSummarizer;
use crate::core::skill::metrics::SkillMetrics;
use crate::core::skill::{SkillRegistry, SkillStore};
use crate::core::subagent::LruResultStore;
use crate::core::{ConfigStore, Indexer, IndexerConfig, WatcherService};
use crate::services::llm::BookmarkSummaryOut;
use commands::llm::TaskRegistry;
use commands::system::SystemMonitorState;
use futures_util::future::BoxFuture;
use log::LevelFilter;
use tauri::{Emitter, Manager};
use tauri_plugin_window_state::{StateFlags, WindowExt};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

use crate::core::approval::ApprovalGate;

use std::sync::RwLock;
use std::time::Duration;

/// 主窗口持久化到 `.window-state.json` 的状态：尺寸、位置、最大化。
///
/// 刻意不启用 VISIBLE：Windows/Linux 点关闭只是隐藏到托盘，若记住「不可见」，
/// 下次启动窗口会直接处于隐藏状态。
pub(crate) fn main_window_state_flags() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

/// LLM 连接配置（中央化，由前端保存后通过命令更新）
#[derive(Clone, Debug)]
pub struct LlmConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
    /// 协议：openai（Chat Completions，默认）/ anthropic（Messages API）
    pub protocol: String,
    /// 规划用小模型（P0-6：可选；None = 主模型）
    pub planner_model: Option<String>,
    /// 摘要用小模型（P0-6：可选；None = 主模型）
    pub summary_model: Option<String>,
    /// 推理努力等级（P2-18：可选；low/medium/high，透传 additional_params）
    pub reasoning_effort: Option<String>,
    /// 最大输出 token（P3：可选；None/0 = 不发送，由服务器/模型默认；>0 时显式发送，
    /// 避免本地模型（LM Studio 等）使用过小的默认输出上限导致回答截断）
    pub max_tokens: Option<u32>,
    /// 模型上下文窗口长度（token）。压缩预算按窗口 80% 计算；0 = 未配置，
    /// 压缩预算回退固定 MAX_MESSAGE_TOKENS（后端兜底）。
    pub context_length: u32,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            api_key: String::new(),
            protocol: "openai".to_string(),
            planner_model: None,
            summary_model: None,
            reasoning_effort: None,
            max_tokens: None,
            context_length: 0,
        }
    }
}

/// 模型角色（P0-6 路由：规划/摘要用轻量模型、生成用主模型）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRole {
    /// 主生成模型（`cfg.model`）
    Main,
    /// 规划模型（`cfg.planner_model`；None 时回退 Main）
    Planner,
    /// 摘要模型（`cfg.summary_model`；None 时回退 Main）
    Summary,
}

impl LlmConfig {
    /// 解析模型名——**所有业务 LLM 的单一获取点**。
    ///
    /// P0-6/P1-6 路由：规划（Planner）/摘要（Summary）角色使用独立轻量模型
    /// （`planner_model`/`summary_model`），未配置或为空时回退主模型（`self.model`）；
    /// 主生成（Main）恒用主模型。多模型客户端按指纹缓存（见 `llm_client_for_cfg`）。
    /// 注意：AI 历史统计/UI 仍以主模型为口径，分叉仅影响请求路由，不改变数据归属。
    pub fn model_for_role(&self, role: ModelRole) -> &str {
        let fallback = self.model.as_str();
        match role {
            ModelRole::Main => fallback,
            ModelRole::Planner => self
                .planner_model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(fallback),
            ModelRole::Summary => self
                .summary_model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(fallback),
        }
    }
}

/// Tauri 托管的应用级共享状态
pub struct AppState {
    pub config_store: Arc<ConfigStore>,
    pub indexer: Arc<Indexer>,
    pub watcher: Arc<WatcherService>,
    /// 文件树视图快照服务：内存权威快照 + 实时 Watcher 增量（无磁盘缓存）。
    pub scan_service: Arc<crate::core::scan_view::ScanService>,
    /// 按目录路径缓存的 ChatStore 实例（惰性创建）
    pub chat_stores: Mutex<HashMap<String, Arc<services::chat::ChatStore>>>,
    /// 按目录路径缓存的 AiHistoryStore 实例（惰性创建）
    pub ai_history_stores: Mutex<HashMap<String, Arc<services::ai_history::AiHistoryStore>>>,
    /// 按目录路径缓存的「文档库分析」结果存储（`.mdgo/mdgo.db` 的 ai_summary 表，惰性创建）
    pub ai_summary_stores: Mutex<HashMap<String, Arc<services::ai_summary::AiSummaryStore>>>,
    /// 按目录路径缓存的使用行为统计存储（`usage_*` 三表，惰性创建）
    pub usage_stores: Mutex<HashMap<String, Arc<services::usage::UsageStore>>>,
    /// LLM 连接配置（中央化，由前端保存后通过 kb_update_llm_config 更新）
    pub llm_config: RwLock<LlmConfig>,
    /// LLM 客户端缓存（按「endpoint|model|api_key|reasoning_effort」指纹复用；
    /// 配置变化后自动重建，多模型各占一项）
    pub llm_client_cache:
        tokio::sync::Mutex<std::collections::HashMap<String, services::llm::LLMClient>>,
    /// Skill 注册表（内存读写分离 + DB 缓存同步）
    pub skill_registry: Arc<SkillRegistry>,

    /// Skill 执行指标收集器（环形缓冲 + 聚合统计）
    pub skill_metrics: Arc<SkillMetrics>,
    /// 工具审批门（破坏性操作确认）；None = 未启用（保持原行为）
    pub approval_gate: Option<Arc<ApprovalGate>>,
    /// 当前真正生效的权限模式（内存为准；不能通过重读磁盘伪装成已切换成功）
    pub approval_mode: std::sync::RwLock<crate::commands::approval::ApprovalMode>,
    /// 审批挂起表（IPC 审批通道与 approval_respond 共享，单一数据源）
    pub approval_pending: crate::core::approval::transport::PendingApprovals,
    /// 规划确认挂起表（plan:request 与 plan_respond 共享，单一数据源）
    pub plan_pending: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<PlanDecision>>>>,
    /// 用户澄清提问挂起表（ask_user_question 工具与 question_respond 共享，单一数据源；
    /// 应答值 = 整组结构化答案，None = 用户取消/未回答）
    pub user_question_pending:
        Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Option<crate::core::agent::loop_tools::UserQuestionAnswerBatch>>>>>,
    /// 子代理完整输出存储（LRU 有界：最多保留 16 条，按最近访问淘汰）
    pub subagent_results: Arc<LruResultStore>,
    /// 跨会话长期记忆存储（系统级全局单例：`{系统数据目录}/com.mdgo/memory.db`）
    pub memory_store: Arc<crate::core::memory::MemoryStore>,
    /// 邮件本地缓存（账号/文件夹/邮件/附件，全局单例）
    pub email_store: Arc<crate::core::email::EmailStore>,
    /// 常驻邮件同步服务（后台 worker + 收件箱 IDLE/轮询）
    pub email_sync: Arc<crate::core::email::MailSyncService>,
    /// 记忆向量索引（O1：内存惰性增量，embedding 本地 BGE 模型）
    pub memory_vectors: Arc<crate::core::memory::vector::MemoryVectorIndex>,
    /// AI 用量统计缓存（内存，30s TTL，dashboard 热力图数据源）
    pub ai_stats_cache: Arc<crate::commands::stats::AiStatsCache>,
    /// 上一请求过程摘要（自我调节 one-shot 槽：下一请求注入 system 后即清除）
    pub last_process_summary: std::sync::Mutex<Option<String>>,
    /// Prompt 模板存储（按知识库目录惰性创建，`{dir}/.mdgo/mdgo.db`）
    pub prompt_stores: std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Arc<crate::services::prompt::PromptStore>>,
    >,
    /// 全局 Prompt 存储（用户数据目录 `{APPDATA}/com.mdgo/prompts.db`，跨项目共享，进程内单例）
    pub global_prompt_store:
        std::sync::Mutex<Option<std::sync::Arc<crate::services::prompt::GlobalPromptStore>>>,
    /// MCP 服务器注册表（v2：配置 + 生命周期 + 工具清单）
    pub mcp: Arc<crate::core::mcp::McpRegistry>,
    /// 日程存储（按知识库目录惰性创建）
    pub schedule_stores: std::sync::Mutex<
        std::collections::HashMap<
            String,
            std::sync::Arc<std::sync::Mutex<crate::core::schedule::sqlite::SqliteStore>>,
        >,
    >,
    /// 书签知识资产存储（按知识库目录惰性创建；Arc 共享给 Enrichment Worker）
    pub bookmark_stores: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<
                String,
                std::sync::Arc<std::sync::Mutex<crate::core::knowledge::bookmark::BookmarkStore>>,
            >,
        >,
    >,
    /// 书签 Enrichment 后台 Worker（消费 bookmark_jobs，RAW → READY）
    pub bookmark_worker:
        std::sync::Arc<crate::core::knowledge::bookmark::enrichment::EnrichmentWorker>,
    /// 农历/节假日/调休服务（全局单例，调休缓存于 %APPDATA%/com.mdgo/schedule_cache）
    pub schedule_day_info: std::sync::Arc<dyn crate::core::schedule::lunar::DayInfoProvider>,
    /// 日程提醒调度器（tokio 后台循环，到点经 schedule:reminder 事件推前端）
    pub schedule_scheduler: std::sync::Arc<crate::core::schedule::scheduler::ScheduleScheduler>,
    /// Agent 后台任务状态中心（Phase 1：任务快照，切出页面任务继续、切回恢复视图）
    pub agent_tasks: std::sync::Arc<crate::core::agent::task_store::AgentTaskStore>,
    /// 待处理交互注册表（审批 / 计划评审 / 澄清提问；支持取消与页面刷新恢复）
    pub interactions: std::sync::Arc<crate::core::interaction::InteractionRegistry>,
    /// Markdown 内联续写（Ghost Text）：在途请求注册表 + 遥测计数
    pub inline_completion:
        std::sync::Arc<crate::commands::inline_completion::InlineCompletionState>,
    /// 内联建议交互统计存储（按知识库目录惰性创建，`{dir}/.mdgo/mdgo.db` 的
    /// `inline_suggest_events` 表；供知识库大屏面板查询）
    pub inline_suggest_stores: std::sync::Mutex<
        HashMap<String, std::sync::Arc<services::inline_suggest::InlineSuggestStore>>,
    >,
}

/// 基于 AppState LLM 配置的「书签摘要提供者」，注入 Enrichment Worker 使用。
///
/// 每次调用动态读取 `llm_config` 并走 `llm_client_for_role(ModelRole::Summary)`
/// （摘要用小模型，缺省回退主模型；客户端按指纹缓存由 AppState 层管理）。
struct AppBookmarkSummarizer {
    app: tauri::AppHandle,
}

impl BookmarkSummarizer for AppBookmarkSummarizer {
    fn summarize(
        &self,
        title: String,
        url: String,
        content: String,
    ) -> BoxFuture<'static, Result<Option<BookmarkSummaryOut>, String>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            // 读取当前配置（clone 后立即释放读写锁，避免 RwLock 守卫跨 await）
            let cfg = {
                let g = state
                    .llm_config
                    .read()
                    .map_err(|e| format!("读取 LLM 配置失败: {}", e))?;
                g.clone()
            };
            if cfg.endpoint.trim().is_empty() || cfg.model.trim().is_empty() {
                return Err("LLM 未配置（请在设置中填写端点与模型）".to_string());
            }
            let client = state
                .llm_client_for_role(&cfg, crate::ModelRole::Summary)
                .await
                .map_err(|e| format!("LLM 客户端不可用: {}", e))?;
            let cancel = tokio_util::sync::CancellationToken::new();
            client
                .summarize_bookmark(&title, &url, &content, cfg.context_length, cancel)
                .await
        })
    }
}

impl AppState {
    /// 获取或创建某知识库目录的日程存储（共享 Arc<Mutex>，所有读写路径共用同一把锁，
    /// 避免工具闭包 / IPC 命令 / 提醒调度器并发写同一数据库导致丢失更新）。
    /// dir_path 先规范化（防穿越 + 同目录多写法命中同一缓存实例）。
    pub fn schedule_store(
        &self,
        dir_path: &str,
    ) -> Result<std::sync::Arc<std::sync::Mutex<crate::core::schedule::sqlite::SqliteStore>>, String>
    {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut map = self
            .schedule_stores
            .lock()
            .unwrap_or_else(|e| e.into_inner()); // poison 恢复：锁被污染时不 panic，继续服务
        if let Some(store) = map.get(&key_str) {
            return Ok(store.clone());
        }
        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::core::schedule::sqlite::SqliteStore::new(&key_str)?,
        ));
        map.insert(key_str, store.clone());
        Ok(store)
    }

    /// 获取（或惰性创建）某知识库目录的 Prompt 模板存储（`{dir}/.mdgo/mdgo.db`）
    pub fn prompt_store_for(
        &self,
        dir_path: &str,
    ) -> Result<std::sync::Arc<crate::services::prompt::PromptStore>, String> {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut map = self.prompt_stores.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = map.get(&key_str) {
            return Ok(store.clone());
        }
        let store = std::sync::Arc::new(crate::services::prompt::PromptStore::new(&key_str)?);
        map.insert(key_str, store.clone());
        Ok(store)
    }

    /// 获取（或惰性创建）全局 Prompt 存储（用户数据目录 `{APPDATA}/com.mdgo/prompts.db`）。
    /// 首次创建时执行 seed.sql 灌入系统内置 Prompt。
    pub fn global_prompt_store(
        &self,
        app: &tauri::AppHandle,
    ) -> Result<std::sync::Arc<crate::services::prompt::GlobalPromptStore>, String> {
        let mut slot = self
            .global_prompt_store
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(store) = slot.as_ref() {
            return Ok(store.clone());
        }
        let store = std::sync::Arc::new(crate::services::prompt::GlobalPromptStore::new(app)?);
        *slot = Some(store.clone());
        Ok(store)
    }

    /// 获取（或惰性创建）某知识库目录的书签存储（`{dir}/.mdgo/mdgo.db`，与 schedule 同库）。
    /// dir_path 先规范化（防穿越 + 同目录多写法命中同一缓存实例）。
    pub fn bookmark_store(
        &self,
        dir_path: &str,
    ) -> Result<
        std::sync::Arc<std::sync::Mutex<crate::core::knowledge::bookmark::BookmarkStore>>,
        String,
    > {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut map = self
            .bookmark_stores
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(store) = map.get(&key_str) {
            return Ok(store.clone());
        }
        let db_path = crate::core::db::global::kb_db_path(&key_str)?;
        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::core::knowledge::bookmark::BookmarkStore::open_for_dir(&key_str, db_path)?,
        ));
        map.insert(key_str, store.clone());
        Ok(store)
    }

    /// 获取或创建 LLM 客户端（按配置指纹缓存，复用 reqwest 连接池；配置热更新后自动重建）。
    ///
    /// 供 commands 层与工具闭包（子代理深度调研）共用，避免 core 层反向依赖 commands 层。
    pub async fn llm_client_for(
        &self,
        endpoint: &str,
        model: &str,
        api_key: &str,
    ) -> Result<services::llm::LLMClient, String> {
        self.llm_client_for_cfg(endpoint, model, api_key, None)
            .await
    }

    /// 按模型角色路由客户端（P0-6）：规划/摘要可用独立轻量模型，缺省回退主模型；
    /// reasoning_effort（P2-18）作为客户端属性参与指纹缓存。
    pub async fn llm_client_for_role(
        &self,
        cfg: &LlmConfig,
        role: ModelRole,
    ) -> Result<services::llm::LLMClient, String> {
        let model = cfg.model_for_role(role).to_string();
        self.llm_client_for_cfg(
            &cfg.endpoint,
            &model,
            &cfg.api_key,
            cfg.reasoning_effort.as_deref(),
        )
        .await
    }

    /// 带 reasoning_effort 的客户端工厂（供 commands 层主对话/聊天流式链路使用；
    /// effort 参与指纹缓存，配置热更新后自动重建）。
    pub(crate) async fn llm_client_for_cfg(
        &self,
        endpoint: &str,
        model: &str,
        api_key: &str,
        reasoning_effort: Option<&str>,
    ) -> Result<services::llm::LLMClient, String> {
        let fingerprint = format!(
            "{}|{}|{}|{}",
            endpoint,
            model,
            api_key,
            reasoning_effort.unwrap_or("")
        );
        let mut cache = self.llm_client_cache.lock().await;
        if let Some(client) = cache.get(&fingerprint) {
            return Ok(client.clone());
        }
        let client = services::llm::LLMClient::new(
            endpoint.to_string(),
            model.to_string(),
            api_key.to_string(),
            reasoning_effort.map(|s| s.to_string()),
        )?;
        // 容量治理：多模型缓存最多保留 8 项——超出时**逐条淘汰最旧**（近似 FIFO），
        // 而非清空全部（P2 修复：全清会让高频切换配置/多角色路由时命中率骤降）
        const MAX_CACHED_CLIENTS: usize = 8;
        if cache.len() >= MAX_CACHED_CLIENTS {
            if let Some(oldest) = cache.keys().next().cloned() {
                cache.remove(&oldest);
            }
        }
        cache.insert(fingerprint, client.clone());
        Ok(client)
    }

    /// 获取或创建指定目录的 ChatStore
    pub fn get_chat_store(&self, dir_path: &str) -> Result<Arc<services::chat::ChatStore>, String> {
        // 先 sanitize（防路径穿越/任意路径写），规范路径作缓存 key（同目录多写法命中同一实例，
        // 避免同一 DB 文件产生多个写连接池并发写）
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut stores = self.chat_stores.lock().map_err(|e| e.to_string())?;
        if let Some(store) = stores.get(&key_str) {
            return Ok(Arc::clone(store));
        }
        // 聊天数据存储在 {dir_path}/.mdgo/mdgo.db
        let db_dir = std::path::Path::new(&key_str).join(".mdgo");
        let store = Arc::new(services::chat::ChatStore::new(&db_dir.to_string_lossy())?);
        stores.insert(key_str, Arc::clone(&store));
        Ok(store)
    }

    /// 获取或创建指定目录的 AiHistoryStore
    pub fn get_ai_history_store(
        &self,
        dir_path: &str,
    ) -> Result<Arc<services::ai_history::AiHistoryStore>, String> {
        // 先 sanitize（防路径穿越/任意路径写），规范路径作缓存 key
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut stores = self.ai_history_stores.lock().map_err(|e| e.to_string())?;
        if let Some(store) = stores.get(&key_str) {
            return Ok(Arc::clone(store));
        }
        // AI 历史数据存储在 {dir_path}/.mdgo/mdgo.db
        let db_dir = std::path::Path::new(&key_str).join(".mdgo");
        let store = Arc::new(services::ai_history::AiHistoryStore::new(
            &db_dir.to_string_lossy(),
        )?);
        stores.insert(key_str, Arc::clone(&store));
        Ok(store)
    }

    /// 获取或创建指定知识库的「文档库分析」结果存储（`{dir}/.mdgo/mdgo.db`）。
    ///
    /// 按规范化目录缓存实例：同一库的读写共用同一连接池，避免多写连接互相争锁；
    /// 不同库天然隔离（各自一份 mdgo.db）。
    pub fn get_ai_summary_store(
        &self,
        dir_path: &str,
    ) -> Result<Arc<services::ai_summary::AiSummaryStore>, String> {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut stores = self.ai_summary_stores.lock().map_err(|e| e.to_string())?;
        if let Some(store) = stores.get(&key_str) {
            return Ok(Arc::clone(store));
        }
        let db_dir = std::path::Path::new(&key_str).join(".mdgo");
        let store = Arc::new(services::ai_summary::AiSummaryStore::new(
            &db_dir.to_string_lossy(),
        )?);
        stores.insert(key_str, Arc::clone(&store));
        Ok(store)
    }

    /// 获取或创建指定知识库的使用行为统计存储（`{dir}/.mdgo/mdgo.db` 的 `usage_*` 三表）。
    pub fn get_usage_store(
        &self,
        dir_path: &str,
    ) -> Result<Arc<services::usage::UsageStore>, String> {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut stores = self.usage_stores.lock().map_err(|e| e.to_string())?;
        if let Some(store) = stores.get(&key_str) {
            return Ok(Arc::clone(store));
        }
        let db_dir = std::path::Path::new(&key_str).join(".mdgo");
        let store = Arc::new(services::usage::UsageStore::new(&db_dir.to_string_lossy())?);
        stores.insert(key_str, Arc::clone(&store));
        Ok(store)
    }

    /// 获取或创建指定知识库的内联建议交互统计存储（`{dir}/.mdgo/mdgo.db` 的
    /// `inline_suggest_events` 表；按规范化目录缓存实例）。
    pub fn get_inline_suggest_store(
        &self,
        dir_path: &str,
    ) -> Result<Arc<services::inline_suggest::InlineSuggestStore>, String> {
        let key = crate::core::db::global::sanitize_kb_dir(dir_path)?;
        let key_str = key.to_string_lossy().to_string();
        let mut stores = self
            .inline_suggest_stores
            .lock()
            .map_err(|e| e.to_string())?;
        if let Some(store) = stores.get(&key_str) {
            return Ok(Arc::clone(store));
        }
        let db_dir = std::path::Path::new(&key_str).join(".mdgo");
        let store = Arc::new(services::inline_suggest::InlineSuggestStore::new(
            &db_dir.to_string_lossy(),
        )?);
        stores.insert(key_str, Arc::clone(&store));
        Ok(store)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // ── 初始化日志（文件 + 终端双输出）──
    init_logging();

    log::info!("[startup] 启动 mdgo...");

    // 文件关联/拖到图标启动时，系统把本地文件路径作为启动参数传入。
    // 先放入独立于知识库的内存队列；前端完成库恢复后再拉取并打开。
    let initial_open_files = commands::external_docs::file_args_from(std::env::args(), true);
    if !initial_open_files.is_empty() {
        commands::external_docs::enqueue_open_paths(initial_open_files);
    }

    // 初始化共享服务
    let config_store = Arc::new(ConfigStore::new(IndexerConfig::default()));
    let indexer = Arc::new(Indexer::new(config_store.clone()));

    // watcher 错误回调：通过日志输出
    let on_error: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|msg: &str| {
        log::error!("[watcher-err] {}", msg);
    });
    // watcher 变更回调（初始无操作，启动时由 fs_watcher 注入真实 Tauri 事件发射器）
    let on_changed: Arc<dyn Fn(&[String]) + Send + Sync> = Arc::new(|_paths: &[String]| {});
    let watcher = Arc::new(WatcherService::new(indexer.clone(), on_error, on_changed));

    // 模型预下载不再无条件启动：在 setup 中读取用户同意；未授权时仅首次显式使用
    // 才会按需下载，明确拒绝后则返回可操作错误，直到用户重新启用。

    // ── 模型/词典均为懒加载（2026-12-14 内存评审决策 D1/D2）──
    // embedding 会话与 Jieba 词典都不在启动时预热：首次检索/索引时按需加载
    // （IdleSlot 惰性 acquire + Jieba get_or_init），避免启动即吃数百 MB 内存。
    // embedding 会话加载后仍由下方 reaper 按空闲 20 分钟卸载（MDGO_MODEL_IDLE_SECS）。
    // 模型文件的后台预下载（磁盘 IO，不加载进内存）保持不变，见上方 ensure_model_ready 线程。

    // ── 后台模型空闲清理线程 ──
    // embedding / reranker 的会话改为"按需加载 + 空闲 20 分钟卸载"（见 core::onnx::idle）。
    // 这里只启动清理线程；真正的加载/卸载由各模块的 IdleSlot 惰性完成（幂等）。
    crate::core::onnx::idle::spawn_reaper();

    // ── Skill 体系初始化 ──
    // 注册表（内存）+ 指标收集器。
    // Skill 目录监控已合并到 WatcherService 中，由 watcher.start() 时自动启动。
    // 首次打开目录时由 skill_list 懒加载注册表；全局目录不存在时自动创建。
    let skill_registry = Arc::new(SkillRegistry::new());
    let skill_metrics = Arc::new(SkillMetrics::new());
    watcher.set_skill_registry(skill_registry.clone());
    if let Err(e) = std::fs::create_dir_all(SkillStore::global_skills_dir()) {
        log::warn!("[skill] 创建全局技能目录失败: {}", e);
    }

    // ── 托盘创建是否成功：决定 Windows/Linux 关闭按钮是否拦截为「隐藏到托盘」。
    // 托盘不可用（如 Linux 无托盘宿主）时走系统原生关闭逻辑，避免窗口隐藏后无法恢复。
    let tray_ok = Arc::new(AtomicBool::new(false));
    #[cfg(not(target_os = "macos"))]
    let tray_ok_for_close = tray_ok.clone();

    let builder = tauri::Builder::default()
        // 受限 PDF 资源：URL 只携带 doc_id，由后端在当前知识库内解析并支持 Range/206。
        .register_uri_scheme_protocol("mdgo-pdf", |ctx, request| {
            crate::core::pdfkb::protocol::handle_pdf_protocol(ctx.app_handle(), &request)
        })
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            // 已运行实例收到第二次启动：文件参数转交唯一主实例，不能启动第二个窗口。
            let files: Vec<std::path::PathBuf> = argv
                .into_iter()
                .skip(1)
                .map(|a| {
                    let p = std::path::PathBuf::from(&a);
                    if p.is_absolute() { p } else { std::path::Path::new(&cwd).join(p) }
                })
                .filter(|p| p.is_file())
                .collect();
            if !files.is_empty() {
                commands::external_docs::enqueue_open_paths(files);
            }
            crate::tray::show_main_window(app);
            commands::external_docs::notify_open_available(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        // 记住主窗口上次的尺寸 / 位置 / 最大化状态，下次启动自动恢复。
        // 持久化文件为 app_config_dir 下的 .window-state.json。
        // skip_initial_state("main")：插件不再在窗口就绪后才恢复（那会让窗口先以
        // tauri.conf.json 的初始尺寸显示一帧）；改由 setup 在首次 show 前手动恢复。
        // 插件仍会注册窗口事件监听，并在退出时保存状态。
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(main_window_state_flags())
                .skip_initial_state("main")
                .build(),
        )
        .manage(SystemMonitorState::new())
        .manage(TaskRegistry::new())
        .setup(move |app| {
            // 主窗口在 tauri.conf.json 中以 visible=false 创建。先同步恢复上次的位置/
            // 尺寸/最大化状态，再首次 show，避免先以初始尺寸显示一帧再跳到恢复尺寸。
            let autostart = std::env::args().any(|a| a == "--autostart");
            if let Some(window) = app.get_webview_window("main") {
                if let Err(e) = window.restore_state(main_window_state_flags()) {
                    log::warn!("[window-state] 恢复主窗口状态失败: {e}");
                }
                if !autostart {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            // 本地检索模型由应用自动准备：启动后后台预热 embedding，精排模型在首次启用并检索时
            // 自动下载。下载状态只在系统设置中展示，不与“是否启用精排”这一业务开关耦合。
            crate::commands::models::start_embedding_download();
            // Intel macOS：ORT 的 x86_64 官方运行时是独立动态库，只随 Intel DMG 打包。
            // Tauri 把它放进 Contents/Frameworks（签名时可一并签名，避免资源目录内
            // 未签名 dylib 被 Hardened Runtime 拒绝）。
            // 必须在任何 embedding / reranker 推理前登记路径；未设置时 onnx 层会回退到
            // ORT_DYLIB_PATH。开发模式额外探测源码目录，便于 `tauri dev` / 单元测试运行。
            #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
            {
                let framework = std::env::current_exe().ok().and_then(|exe| {
                    let contents = exe.parent()?.parent()?;
                    Some(contents.join("Frameworks/libonnxruntime.dylib"))
                });
                let dev_resource = cfg!(debug_assertions).then(|| {
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("resources/onnxruntime/libonnxruntime.dylib")
                });
                if let Some(path) = framework
                    .into_iter()
                    .chain(dev_resource)
                    .find(|path| path.is_file())
                {
                    log::info!("[onnx] Intel macOS CPU 运行时: {}", path.display());
                    crate::core::onnx::set_dylib_path(path);
                } else {
                    log::warn!(
                        "[onnx] 未找到随包 ORT CPU 运行时；请执行 scripts/fetch-ort-intel-macos.sh 或设置 ORT_DYLIB_PATH"
                    );
                }
            }
            // P1-10：trace 事件追加落盘（JSONL），便于崩溃后回看；失败不影响启动。
            if let Ok(dir) = app.path().app_data_dir() {
                let _ = std::fs::create_dir_all(&dir);
                crate::core::trace::set_persist_path(dir.join("agent_trace.jsonl"));
            }
            // ── 组装工具审批门（破坏性操作确认，需 AppHandle 以走前端桥）──
            // 权限模式（ask/read-only/allow-all，持久化于 approval_mode 文件）
            // 决定默认策略；配置驱动规则（approval.yaml）始终叠加。
            // 模式切换经 approval_set_mode 命令热生效。
            let approval_mode = crate::commands::approval::load_approval_mode();
            let policies = match crate::commands::approval::load_rules_or_error() {
                Ok(config_rules) => {
                    if !config_rules.is_empty() {
                        log::info!(
                            "[approval] 已加载配置审批策略（{} 条规则）",
                            config_rules.len()
                        );
                    }
                    crate::commands::approval::policies_for_mode(approval_mode, config_rules)
                }
                Err(e) => {
                    // 用户审批：规则损坏时 fail-closed，保留只读操作并拒绝其它工具。
                    log::error!(
                        "[approval] approval.yaml 无效，进入只读保护模式（所有写操作拒绝）: {}",
                        e
                    );
                    crate::commands::approval::fail_closed_policies(e)
                }
            };
            log::info!("[approval] 启动权限模式: {}", approval_mode.as_str());
            // 审批挂起表：IPC 通道与 approval_respond 共享（依赖注入，非全局静态）
            let approval_pending: crate::core::approval::transport::PendingApprovals =
                Arc::new(Mutex::new(HashMap::new()));
            let interactions = Arc::new(crate::core::interaction::InteractionRegistry::new());
            let agent_tasks = Arc::new(crate::core::agent::task_store::AgentTaskStore::new());
            let approval_gate = Arc::new(ApprovalGate::new(
                policies,
                Box::new(IpcApprovalTransport::new(
                    app.handle().clone(),
                    approval_pending.clone(),
                    interactions.clone(),
                    agent_tasks.clone(),
                )),
                Duration::from_secs(60),
            ));
            approval_gate.set_task_store(agent_tasks.clone());
            approval_gate.set_interaction_registry(interactions.clone());
            // ── 书签知识资产：store 缓存与 Enrichment Worker 共享同一 Arc ──
            let bookmark_stores_shared: Arc<
                std::sync::Mutex<
                    HashMap<String, Arc<std::sync::Mutex<crate::core::knowledge::bookmark::BookmarkStore>>>,
                >,
            > = Arc::new(Mutex::new(HashMap::new()));
            // 系统内置技能改为运行时读盘（与全局/项目技能一致）：启动时解析
            // 打包资源目录并注入注册表；未打包环境回退源码 resources/skills。
            skill_registry.set_system_dir(crate::core::skill::SkillStore::resolve_system_skills_dir(
                app.handle(),
            ));
            // 邮件本地缓存：应用数据目录下 email.db（全局，不随知识库切换）
            let email_root = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            let email_store = Arc::new(
                crate::core::email::EmailStore::open(&email_root.join("email.db"))
                    .map_err(std::io::Error::other)?,
            );
            crate::core::email::install_global_store(Arc::clone(&email_store));
            // 进程重启后把上次遗留的 running 索引任务复位，避免永久卡住。
            let _ = email_store.reset_running_index_jobs();
            let email_sync_service = Arc::new(crate::core::email::MailSyncService::new(
                app.handle().clone(),
                Arc::clone(&email_store),
            ));
            let scan_service = crate::core::scan_view::ScanService::new();
            {
                let handle = app.handle().clone();
                scan_service.set_on_change(Arc::new(move |event| {
                    let _ = handle.emit("scan://changed", event);
                }));
            }
            app.manage(AppState {
                config_store,
                indexer,
                watcher,
                scan_service,
                chat_stores: Mutex::new(HashMap::new()),
                ai_history_stores: Mutex::new(HashMap::new()),
                ai_summary_stores: Mutex::new(HashMap::new()),
                usage_stores: Mutex::new(HashMap::new()),
                llm_config: RwLock::new(
                    // 启动时从应用数据目录恢复上次保存的 LLM 配置。
                    // 旧实现固定用 LlmConfig::default()（全空），导致重启后第一个对话请求
                    // 只能用空配置（401 / "LLM 未配置"），直到前端某次保存把值推上来。
                    crate::commands::config::load_persisted_llm_config(app.handle())
                        .unwrap_or_default(),
                ),
                llm_client_cache: tokio::sync::Mutex::new(std::collections::HashMap::new()),
                inline_completion: Default::default(),
                inline_suggest_stores: std::sync::Mutex::new(HashMap::new()),
                skill_registry,
                skill_metrics,
                approval_gate: Some(approval_gate),
                approval_mode: std::sync::RwLock::new(approval_mode),
                approval_pending,
                plan_pending: Arc::new(Mutex::new(HashMap::new())),
                // 用户澄清提问挂起表（ask_user_question 工具 ↔ question_respond）
                user_question_pending: Arc::new(Mutex::new(HashMap::new())),
                subagent_results: Arc::new(LruResultStore::new(16)),
                bookmark_stores: bookmark_stores_shared.clone(),
                bookmark_worker: Arc::new(
                    crate::core::knowledge::bookmark::enrichment::EnrichmentWorker::new(
                        bookmark_stores_shared,
                        Some(Arc::new(AppBookmarkSummarizer {
                            app: app.handle().clone(),
                        }) as Arc<dyn BookmarkSummarizer>),
                    ),
                ),
                memory_store: Arc::new(
                    crate::core::memory::MemoryStore::new()
                        .expect("初始化 MemoryStore 失败"),
                ),
                email_store: Arc::clone(&email_store),
                email_sync: Arc::clone(&email_sync_service),
                memory_vectors: Arc::new(crate::core::memory::vector::MemoryVectorIndex::new(
                    Arc::new(crate::core::memory::vector::LocalEmbedder),
                )),
                prompt_stores: std::sync::Mutex::new(std::collections::HashMap::new()),
                global_prompt_store: std::sync::Mutex::new(None),
                ai_stats_cache: Arc::new(crate::commands::stats::AiStatsCache::default()),
                last_process_summary: std::sync::Mutex::new(None),
                mcp: Arc::new(crate::core::mcp::McpRegistry::new()),
                schedule_stores: crate::commands::schedule::empty_store_cache(),
                schedule_day_info: crate::commands::schedule::build_day_info_provider(),
                schedule_scheduler: Arc::new(crate::core::schedule::scheduler::ScheduleScheduler::new()),
                agent_tasks,
                interactions,
            });
            // 启动常驻邮件同步：不依赖邮件页面是否打开，托盘常驻期间持续收信。
            email_sync_service.start();
            // 启动日程提醒调度器（后台 tokio 循环）
            {
                let sched = app.state::<AppState>().schedule_scheduler.clone();
                sched.spawn(app.handle().clone());
            }
            // 定时 Agent 任务存储与后台调度器（独立于日历 active dir）
            {
                let store = crate::core::agent_schedule::store::AgentScheduleStore::open(app.handle())
                    .expect("初始化定时 Agent 任务数据库失败");
                app.manage(store);
                crate::core::agent_schedule::scheduler::spawn(app.handle().clone());
            }

            // 注入 skill:changed 事件：AppHandle 就绪后替换 watcher 回调
            let handle = app.handle().clone();
            {
                let watcher = app.state::<AppState>().watcher.clone();
                watcher.set_on_skill_changed(Arc::new(move || {
                    let _ = handle.emit("skill:changed", ());
                }));
            }
            // 初始化系统托盘（关闭到托盘 / 左键显示 / 右键菜单：显示、退出）。
            // 托盘是外围功能：创建失败不阻断启动（如 Linux 无托盘宿主），降级为无托盘模式。
            // ── VPN 模块：管理器 + 崩溃恢复 + 后台监控（须在托盘之前注册，供托盘菜单取状态）──
            let vpn_manager = crate::core::vpn::VpnManager::new(app.handle().clone());
            // 启动即清理上次异常退出（调试 Ctrl+C / 崩溃 / 强杀）遗留的内核进程，
            // 避免下一次启动后出现两个 mihomo。
            vpn_manager.cleanup_stale_cores();
            app.manage(vpn_manager.clone());
            {
                let vpn_download_app = app.handle().clone();
                let manager = vpn_manager.clone();
                tauri::async_runtime::spawn(async move {
                    manager.recover_after_crash().await;
                    manager.ensure_monitors();
                    let settings = manager.settings();
                    // 启动后自动准备 mihomo 内核（不随安装包分发，避免增大包体）：
                    // 已存在且 SHA-256 校验通过则直接复用，否则后台下载/修复；
                    // 不阻塞窗口显示。用户显式配置了自定义内核时尊重其配置。
                    let has_custom_core = !settings.bin_path.trim().is_empty()
                        || std::env::var("MDGO_MIHOMO_BIN")
                            .map(|v| !v.trim().is_empty())
                            .unwrap_or(false);
                    if !has_custom_core {
                        if let Err(e) = crate::core::vpn::core_download::ensure_core_downloaded(
                            &vpn_download_app,
                        )
                        .await
                        {
                            log::warn!("[vpn] 启动时自动准备 mihomo 内核失败: {e}");
                        }
                    }
                    if settings.auto_connect {
                        manager.prepare_last_profile();
                        let _ = manager.connect().await;
                    }
                });
            }
            // 调试模式 Ctrl+C：先做收尾（恢复系统代理 + 停内核），再退出；
            // 避免终端中断后 mihomo 变成孤儿进程。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if tokio::signal::ctrl_c().await.is_ok() {
                        log::warn!("[vpn] 检测到 Ctrl+C，正在停止内核并恢复系统代理");
                        if let Some(state) = handle
                            .try_state::<std::sync::Arc<crate::core::vpn::VpnManager>>()
                        {
                            let manager = state.inner().clone();
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_secs(6),
                                manager.shutdown(),
                            )
                            .await;
                        }
                        handle.exit(0);
                    }
                });
            }
            match crate::tray::setup_tray(app) {
                Ok(()) => tray_ok.store(true, Ordering::Relaxed),
                Err(e) => log::warn!("[tray] 系统托盘创建失败，应用将以无托盘模式运行: {}", e),
            }
            // `--autostart`（开机自启）：静默进入托盘，不弹主窗口
            if autostart {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            // 启动 WebSocket 通信桥（替代 Tauri 事件/命令，Rust 工具闭包 ↔ 前端）
            tauri::async_runtime::spawn(async move {
                match crate::core::bridge::start_server().await {
                    Ok(port) => log::info!("[setup] WebSocket 桥已启动: 127.0.0.1:{}", port),
                    Err(e) => log::error!("[setup] WebSocket 桥启动失败: {}", e),
                }
            });
            // P2 后台整理：低频扫描记忆库并生成整理建议（只写建议表，不改记忆）。
            // 默认开启，可在记忆中心关闭；首轮延迟启动，避免拖慢应用启动。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(45)).await;
                    loop {
                        if crate::commands::memory::memory_consolidation_background_enabled(&handle) {
                            if let Some(state) = handle.try_state::<crate::AppState>() {
                                let store = state.memory_store.clone();
                                match tokio::task::spawn_blocking(move || {
                                    store.scan_consolidation_suggestions(None)
                                })
                                .await
                                {
                                    Ok(Ok(count)) if count > 0 => {
                                        log::info!("[memory] 后台整理新增建议 {} 条", count);
                                        let _ = handle.emit(
                                            "memory:suggestions-changed",
                                            serde_json::json!({ "count": count }),
                                        );
                                    }
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => log::warn!("[memory] 后台整理扫描失败: {e}"),
                                    Err(e) => log::warn!("[memory] 后台整理任务失败: {e}"),
                                }
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(6 * 60 * 60)).await;
                    }
                });
            }
            // 记忆自动抽取：持久队列 + 单并发 worker；前端完成事件只是快速入队入口。
            crate::commands::memory::start_extraction_worker(app.handle().clone());
            // 记忆使用明细保留 180 天；任务历史保留 7 天（累计统计已固化到总量表）。
            crate::commands::memory::start_usage_retention_worker(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::scan_view::scan_ensure_root,
            commands::scan_view::scan_set_visibility_rules,
            commands::scan_view::scan_reset_active,
            commands::scan_view::scan_tree_children,
            commands::scan_view::scan_tree_subtree,
            commands::scan_view::scan_directory_tree,
            commands::scan_view::scan_query_files,
            commands::scan_view::scan_search_files,
            commands::scan_view::scan_file_metas,
            commands::scan_view::scan_pick_random_file,
            commands::scan_view::scan_status,
            commands::scan_view::scan_dashboard_stats,
            commands::scan_view::scan_mtime_date_counts,
            commands::fs::read_dir,
            commands::fs::read_file,
            commands::fs::read_file_binary,
            commands::fs::write_file,
            commands::fs::write_file_binary,
            commands::fs::write_file_base64,
            commands::fs::write_file_atomic,
            commands::fs::delete,
            commands::fs::move_dir_to_trash,
            commands::fs::restore_dir_from_trash,
            commands::fs::clear_trash,
            commands::fs::rename,
            commands::fs::create_dir,
            commands::fs::exists,
            commands::fs::get_file_meta,
            commands::fs::fs_pick_files,
            commands::fs::fs_pick_folder,
            commands::fs::fs_pick_save_path,
            commands::external_docs::external_docs_take_pending,
            commands::external_docs::external_docs_register,
            commands::external_docs::external_docs_begin_edit,
            commands::external_docs::external_docs_write,
            commands::external_docs::external_docs_import_to_library,
            commands::external_docs::external_docs_release,
            core::external_import::external_cleanup_imported_assets,
            commands::file_associations::external_associations_status,
            commands::file_associations::external_associations_apply_defaults,
            commands::file_associations::external_associations_open_settings,
            commands::assets::assets_scan,
            commands::assets::assets_cancel_scan,
            commands::assets::assets_cleanup_preview,
            commands::assets::assets_cleanup_execute,
            commands::assets::assets_cleanup_restore,
            commands::assets::assets_cleanup_restore_many,
            commands::assets::assets_cleanup_purge_many,
            commands::assets::assets_deduplicate_group,
            commands::assets::assets_fix_path_moved,
            commands::assets::assets_repair_reference,
            commands::open_url::open_url,
            commands::open_url::show_file_dir_window,
            commands::git::git_log,
            commands::git::git_commit_files,
            commands::git::git_read_blob,
            commands::git::git_read_index_blob,
            commands::git::git_parse_refs,
            commands::git::git_stage,
            commands::git::git_unstage,
            commands::git::git_discard,
            commands::git::git_status,
            commands::git::git_identity,
            commands::git::git_set_identity,
            commands::git::git_commit,
            commands::git::git_remote_status,
            commands::git::git_pull,
            commands::git::git_push,
            commands::git_ai::git_suggest_commit_message,
            commands::system::start_monitor,
            commands::system::stop_monitor,
            commands::system::set_log_level,
            commands::diagnostics::diagnostics_build,
            commands::clipboard::copy_to_clipboard,
            commands::knowledge::kb_index,
            commands::knowledge::kb_index_unindexed,
            // 只重建受影响文件类型（Phase 0C）
            commands::knowledge::kb_reindex_kinds,
            commands::knowledge::kb_search_hybrid,
            commands::knowledge::kb_search_v2,
            commands::knowledge::kb_status,
            commands::knowledge::kb_clear,
            commands::knowledge::kb_dashboard_stats,
            commands::knowledge::kb_embedding_info,
            commands::knowledge::kb_reranker_info,
            commands::knowledge::kb_skill,
            commands::knowledge::kb_mcp,
            commands::ai_summary::kb_ai_summary,
            commands::ai_summary::ai_summary_load,
            commands::ai_summary::ai_summary_save,
            commands::ai_summary::ai_summary_clear,
            commands::ai_summary::ai_summary_conclusions,
            commands::usage::usage_record,
            commands::usage::usage_summary,
            commands::usage::usage_files,
            commands::knowledge::kb_get_indexer_config,
                    commands::config::kb_config_read,
            commands::config::kb_config_write,
            commands::config::kb_config_delete,
            commands::config::kb_update_llm_config,
            commands::config::llm_clear_active_config,
            commands::config::kb_save_setting,
            commands::config::kb_load_setting,
            commands::config::kb_get_llm_config,
            commands::secrets::llm_secret_get_profile,
            commands::secrets::llm_secret_set_profile,
            commands::secrets::llm_secret_delete_profile,
            commands::fs_watcher::kb_start_watcher,
            commands::fs_watcher::kb_stop_watcher,
            commands::fs_watcher::kb_set_indexing_enabled,
            commands::fs_watcher::kb_set_code_indexing_enabled,
            // 书签知识资产命令（UI 入口：导入/列表/搜索/统计/管理）
            commands::bookmark::bookmark_import,
            commands::bookmark::bookmark_list,
            commands::bookmark::bookmark_search,
            commands::bookmark::bookmark_stat,
            commands::bookmark::bookmark_get,
            commands::bookmark::bookmark_tree,
            commands::bookmark::bookmark_worker_start,
            commands::bookmark::bookmark_reanalyze,
            // Agent 记忆中心命令（UI 入口：列表/搜索/详情/增删改/设置）
            commands::memory::memory_list,
            commands::memory::memory_search,
            commands::memory::memory_get,
            commands::memory::memory_create,
            commands::memory::memory_update,
            commands::memory::memory_delete,
            commands::memory::memory_settings_get,
            commands::memory::memory_settings_set,
            commands::memory::memory_usage_stats,
            commands::memory::memory_session_no_record_get,
            commands::memory::memory_session_no_record_set,
            commands::memory::memory_auto_extract_settings_get,
            commands::memory::memory_auto_extract_settings_set,
            commands::memory::memory_candidates_list,
            commands::memory::memory_candidate_approve,
            commands::memory::memory_candidate_reject,
            commands::memory::memory_consolidation_settings_get,
            commands::memory::memory_consolidation_settings_set,
            commands::memory::memory_consolidation_scan,
            commands::memory::memory_suggestions_list,
            commands::memory::memory_suggestion_apply,
            commands::memory::memory_suggestion_dismiss,
            // GitHub 星标知识库命令（token/连接/同步/列表/检索/统计/详情/富化/设置）
            commands::githubstars::githubstars_set_token,
            commands::githubstars::githubstars_test_connection,
            commands::githubstars::githubstars_token_status,
            commands::githubstars::githubstars_sync,
            commands::githubstars::githubstars_list,
            commands::githubstars::githubstars_search,
            commands::githubstars::githubstars_stat,
            commands::githubstars::githubstars_get,
            commands::githubstars::githubstars_enrich_start,
            commands::githubstars::githubstars_deep_ingest,
            commands::githubstars::githubstars_update_meta,
            commands::githubstars::githubstars_get_settings,
            commands::githubstars::githubstars_save_settings,
            // AI 历史记录命令
            commands::ai_history::ai_history_add,
            commands::ai_history::ai_history_list,
            commands::ai_history::ai_history_delete,
            commands::ai_history::ai_history_toggle_favorite,
            commands::ai_history::ai_history_update_access_time,
            commands::ai_history::ai_history_update_file_path,
            commands::ai_history::ai_history_stats,
            // AI 聊天历史命令
            commands::chat::chat_session_list,
            commands::chat::chat_session_set_file_key,
            commands::chat::chat_sessions_by_file,
            commands::chat::chat_session_create,
            commands::chat::chat_session_delete,
            commands::chat::chat_session_rename,
            commands::chat::chat_session_toggle_favorite,
            commands::chat::chat_session_messages,
            commands::chat::chat_history_search,
            commands::email::email_attachment_open,
            commands::email::email_attachment_read,
            commands::email::email_draft_discard,
            commands::email::email_sediment,
            commands::email::email_related_docs,
            commands::email::email_documents_for_path,
            commands::email::email_search,
            commands::email::email_search_hybrid,
            commands::email::knowledge_search_all,
            commands::email::email_index_vectors,
            commands::email::email_index_pending,

            commands::email::email_accounts_list,
            commands::email::email_account_test,
            commands::email::email_account_add,
            commands::email::email_account_remove,
            commands::email::email_folders,
            commands::email::email_sync,
            commands::email::email_sync_folder,
            commands::email::email_sync_request,
            commands::email::email_sync_state,
            commands::email::email_messages,
            commands::email::email_message,
            commands::email::email_set_flags,
            commands::email::email_send,            commands::email::email_move,
            commands::email::email_delete,
            commands::email::email_save_draft,
            commands::email::email_batch,
            commands::email::email_set_marker,
            commands::email::email_marker_counts,
            commands::email::email_empty_trash,
            commands::email::email_archive_sent,


            commands::chat::chat_session_tree,
            commands::chat::chat_message_save,
            commands::chat::chat_session_clear_messages,
            commands::chat::chat_messages_delete,
            commands::chat::chat_message_sources_save,
            commands::chat::chat_messages_sources,
            commands::chat::chat_session_index_current,
            commands::chat::kb_chat_stats,
            commands::chat::chat_session_set_last,
            commands::chat::chat_session_get_last,
            commands::chat::chat_fork,
            // DocAgent（文档子 Agent）命令
            commands::doc::doc_read_meta,
            commands::doc::doc_build_context,
            commands::doc::doc_related,
            commands::doc::doc_dir_files,
            commands::doc::doc_tag_files,
            // 文档预览（Phase 0B：与索引共用 DocumentLoader）
            commands::doc::document_preview,
            commands::llm::doc_agent_query,
            commands::pdfkb::pdf_document_open,
            commands::pdfkb::pdf_document_apply_change,
            commands::pdfkb::document_source_check,
            // LLM 命令
            commands::llm::agent_query,
            commands::llm::agent_steer,
            commands::llm::agent_steer_drain,
            commands::llm::agent_eval_session,
            commands::llm::trace_recent,
            commands::provider::provider_registry,
            commands::provider::provider_for_protocol,
            commands::provider::provider_oauth_authorize,
            commands::agent_console::goal_get,
            commands::agent_console::goal_create,
            commands::agent_console::goal_complete,
            commands::agent_console::goal_pause,
            commands::agent_console::goal_resume,
            commands::agent_console::goal_update,
            commands::agent_console::todo_get,
            commands::agent_console::plan_get,
            commands::agent_console::subagent_list,
            commands::agent_console::subagent_interrupt,
            commands::agent_console::subagent_followup,
        commands::agent_console::workflow_run_console,
        commands::agent_console::workflow_cancel,
        commands::agent_console::workflow_active,
            commands::agent_console::agent_eval_history,
            commands::llm::kb_llm_query,
            commands::llm::kb_cancel_task,
            commands::llm::agent_task_list,
            commands::llm::agent_task_get,
            // LLM 端点探测（模型列表 / 连通性测试；绕开浏览器 CORS，见 commands/model_catalog.rs）
            commands::model_catalog::llm_catalog_probe,
            commands::models::local_model_cache_info,
            // LLM 单轮对话（AI 面板 / 选区改写等；绕开浏览器 CORS，见 commands/llm_chat.rs）
            commands::llm_chat::llm_chat_complete,
            // PlantUML 渲染（外部服务此前由 WebView 直连，受同源策略拦截）
            commands::plantuml::plantuml_render,
            commands::approval::approval_respond,
            commands::approval::approval_revoke_session,
            commands::approval::approval_get_mode,
            commands::approval::approval_set_mode,
            commands::question::question_respond,
            commands::interaction::interaction_list_pending,
            commands::approval::approval_list_session_grants,

            commands::plan::plan_respond,
            // 前端通信桥命令（WebSocket）
            commands::bridge::get_bridge_port,
            commands::bridge::get_bridge_token,
            // Skill 管理命令
            commands::skill::skill_allowed_tools,
            commands::skill::skill_list,
            commands::skill::skill_get,
            commands::skill::skill_create,
            commands::skill::skill_update,
            commands::skill::skill_delete,
            commands::skill::skill_set_enabled,
            commands::skill::skill_attach,
            commands::skill::skill_set_mount_mode,
            commands::skill::skill_detach,
            commands::skill::skill_get_attached,
            commands::skill::skill_metrics,
            commands::agent_metrics::tool_metrics_summary,
            commands::agent_metrics::subagent_metrics_summary,
            // Prompt 模板命令
            commands::prompt::prompt_list,
            commands::prompt::prompt_create,
            commands::prompt::prompt_update,
            commands::prompt::prompt_delete,
            // MCP 管理命令（v2：独立管理页）
            commands::mcp::mcp_list,
            commands::mcp::mcp_get,
            commands::mcp::mcp_logs,
            commands::mcp::mcp_upsert,
            commands::mcp::mcp_delete,
            commands::mcp::mcp_connect,
            commands::mcp::mcp_disconnect,
            commands::mcp::mcp_restart,
            commands::mcp::mcp_test,
            commands::schedule::schedule_list,
            commands::schedule::schedule_get,
            commands::schedule::schedule_add,
            commands::schedule::schedule_update,
            commands::schedule::schedule_remove,
            commands::schedule::schedule_events_on_date,
            commands::schedule::schedule_conflicts,
            commands::schedule::schedule_remind,
            commands::schedule::schedule_lunar,
            commands::schedule::schedule_next_available,
            commands::schedule::schedule_set_active_dir,
            commands::schedule::schedule_clear_active_dir,
            // 定时 Agent 任务
            commands::agent_schedule::agent_schedule_allowed_tools,
            commands::agent_schedule::agent_schedule_readonly_tools,
            commands::agent_schedule::agent_schedule_list_tasks,
            commands::agent_schedule::agent_schedule_get_task,
            commands::agent_schedule::agent_schedule_create_task,
            commands::agent_schedule::agent_schedule_update_task,
            commands::agent_schedule::agent_schedule_delete_task,
            commands::agent_schedule::agent_schedule_set_enabled,
            commands::agent_schedule::agent_schedule_run_now,
            commands::agent_schedule::agent_schedule_retry_run,
            commands::agent_schedule::agent_schedule_list_runs,
            commands::agent_schedule::agent_schedule_get_run,
            commands::agent_schedule::agent_schedule_delete_run,
            commands::agent_schedule::agent_schedule_run_notifications,
            commands::stats::stats_ai_usage,
            commands::web_search::web_search_config_get,
            commands::web_search::web_search_config_set,
            commands::web_search::web_search_test,
            // ── VPN（mihomo 内核 · 无 TUN）──
            commands::vpn::vpn_state,
            commands::vpn::vpn_connect,
            commands::vpn::vpn_disconnect,
            commands::vpn::vpn_restart_core,
            commands::vpn::vpn_diag_run,
            commands::vpn::vpn_proxies,
            commands::vpn::vpn_select_proxy,
            commands::vpn::vpn_delay,
            commands::vpn::vpn_group_delay,
            commands::vpn::vpn_mode_set,
            commands::vpn::vpn_rules,
            commands::vpn::vpn_connections,
            commands::vpn::vpn_kill_connection,
            commands::vpn::vpn_kill_all,
            commands::vpn::vpn_logs,
            commands::vpn::vpn_logs_clear,
            commands::vpn::vpn_profiles,
            commands::vpn::vpn_profile_add,
            commands::vpn::vpn_profile_update,
            commands::vpn::vpn_profile_remove,
            commands::vpn::vpn_profile_activate,
            commands::vpn::vpn_profile_versions,
            commands::vpn::vpn_profile_rollback,
            commands::vpn::vpn_settings_get,
            commands::vpn::vpn_settings_set,
            commands::vpn::vpn_sysproxy_set,
            commands::vpn::vpn_network_state,
            commands::vpn::vpn_open_data_dir,
            commands::vpn::vpn_pick_yaml,
            commands::sync::sync_get_state,
            commands::sync::sync_create_task,
            commands::sync::sync_reconfigure_task,
            commands::sync::sync_update_task,
            commands::sync::sync_rebind_task,
            commands::sync::sync_remove_task,
            commands::sync::sync_start,
            commands::sync::sync_cancel,
            commands::sync::sync_google_auth_start,
            commands::sync::sync_google_auth_state,
            commands::sync::sync_google_auth_cancel,
            commands::sync::sync_google_drive_link,
            // ── Dashboard 左卡片快捷面板聚合 ──
            commands::dashboard::dashboard_quick_overview,
            // ── Dashboard 右卡片 Agent 总览 ──
            commands::dashboard::dashboard_agent_overview,
            // ── Markdown 内联续写（Ghost Text）──
            commands::inline_completion::complete_markdown_inline,
            commands::inline_completion::cancel_markdown_completion,
            commands::inline_completion::markdown_completion_event,
            commands::inline_completion::markdown_completion_stats,
            commands::inline_completion::inline_suggest_stats,
            // ── 思维导图 / 大纲笔记 AI 节点补全 ──
            commands::tree_completion::complete_tree_node,
            commands::tree_completion::cancel_tree_node_completion,
        ]);

    // 只信任 Rust 侧真实窗口拖放事件：把路径登记为会话级只读范围，供外部图片/RAW
    // 导入这类合法功能读取；普通 IPC 调用不能伪造系统拖放。
    let builder = builder.on_window_event(|_window, event| {
        if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
            crate::core::fs_policy::grant_dropped_paths(paths);
        }
    });

    // Windows/Linux：拦截主窗口关闭请求，点击右上角关闭按钮 → 隐藏到系统托盘。
    // 仅当托盘创建成功时才拦截；托盘不可用时走系统原生关闭逻辑，避免窗口隐藏后无法恢复。
    // macOS：遵循系统原生逻辑（红 X 关闭窗口，进程保留、Dock 可见），不注册拦截。
    #[cfg(not(target_os = "macos"))]
    let builder = builder.on_window_event(move |window, event| {
        if window.label() == "main" {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if tray_ok_for_close.load(Ordering::Relaxed) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        }
    });

    builder
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, _event| {
            // macOS：Finder 双击 / 拖到 Dock 通过 Apple Event 打开本地文件。
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &_event {
                let files: Vec<std::path::PathBuf> =
                    urls.iter().filter_map(|u| u.to_file_path().ok()).collect();
                if !files.is_empty() {
                    commands::external_docs::enqueue_open_paths(files);
                    crate::tray::show_main_window(_app_handle);
                    commands::external_docs::notify_open_available(_app_handle);
                }
            }
            // 退出前收尾：恢复系统代理 + 停止 mihomo 内核（有界等待，避免退出卡死）
            if let tauri::RunEvent::ExitRequested { .. } = _event {
                if let Some(state) =
                    _app_handle.try_state::<std::sync::Arc<crate::core::vpn::VpnManager>>()
                {
                    let manager = state.inner().clone();
                    let _ = tauri::async_runtime::block_on(async move {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(6),
                            manager.shutdown(),
                        )
                        .await;
                    });
                }
                // 退出前刷新 Function Tool / 子 Agent 指标的内存队列（有界等待，失败不阻塞退出）
                crate::core::agent::exec_metrics::flush_blocking(std::time::Duration::from_millis(
                    1500,
                ));
            }
            // macOS：点击 Dock 图标 → 恢复/重新打开主窗口（系统原生习惯）
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                crate::tray::show_main_window(_app_handle);
            }
        });
}

/// tracing 侧日志过滤句柄（热重载；set_log_level 通过它更新默认级别，
/// 与 log::set_max_level 保持同步，rig span 与 log:: 桥接事件同受控制）。
pub static LOG_LEVEL_HANDLE: OnceLock<
    tracing_subscriber::reload::Handle<
        tracing_subscriber::filter::Targets,
        tracing_subscriber::registry::Registry,
    >,
> = OnceLock::new();

/// 构造日志过滤 Targets（init_logging 与 set_log_level 共用，单一来源）。
///
/// 级别规范化：
/// - 自己代码（`mdgo_lib` 前缀）按 `level`（默认 INFO；`set_log_level` 热切换可开 DEBUG/TRACE）
/// - 框架/第三方库统一 WARN（其 DEBUG/INFO 帧、连接日志为噪音，WARN/ERROR 保留）
/// - 高频噪音 target（lance/tantivy/datafusion/sqlparser/tao/ort）直接 OFF
///
/// 例外：**LLM 端点探测链路**（`model_catalog`）**至少 INFO**（全局更宽时跟随全局）。
/// 它是用户手点「测试连接」触发的排障路径，失败时前端只能拿到一句话；
/// 若这些诊断日志被 release 默认的 WARN 吞掉，用户就只剩"✗ 失败"而无从定位
/// （历史上正是"点了测试、日志里一条都没有"的成因）。见 `commands/model_catalog.rs` 模块注释。
pub fn log_filter_targets(
    level: tracing::level_filters::LevelFilter,
) -> tracing_subscriber::filter::Targets {
    // 排障链路的级别：**至少 INFO**；全局更宽（DEBUG/TRACE）时跟随全局，
    // 这样既保证默认/打包版能看到过程日志，又不会把热切换的 debug 卡死在 INFO。
    let probe_level = if level == tracing::level_filters::LevelFilter::OFF
        || level == tracing::level_filters::LevelFilter::ERROR
        || level == tracing::level_filters::LevelFilter::WARN
    {
        tracing::level_filters::LevelFilter::INFO
    } else {
        level
    };

    // 级别策略（规范化）：自己代码（mdgo_lib）按 `level`（默认 INFO），
    // 框架/第三方库统一 WARN；高频噪音 target 直接 OFF。
    // `level` 为调用方传入的全局级别（init 默认 INFO；set_log_level 热切换控制 mdgo_lib）。
    Targets::new()
        // 自己代码：按 level（默认 INFO，热切换可开 DEBUG/TRACE）
        .with_target("mdgo_lib", level)
        .with_default(tracing::level_filters::LevelFilter::WARN)
        // 排障链路例外：无论全局级别如何（含 release 的 WARN），都要留住探测过程日志
        .with_target("mdgo_lib::commands::model_catalog", probe_level)
        .with_target("mdgo_lib::services::model_catalog", probe_level)
}

#[cfg(test)]
mod log_policy_tests {
    use super::*;
    use tracing::Level;
    use tracing::level_filters::LevelFilter;

    /// 回归：release 口径（全局 WARN）下，探测链路仍必须留下 INFO 日志。
    ///
    /// 背景：用户点「测试连接」失败后，日志文件里一条都没有，无从定位；
    /// 原因是 release 默认 WARN 把误以为"已经加好了"的 info 全吞了。
    #[test]
    fn model_catalog_info_survives_release_warn_default() {
        let targets = log_filter_targets(LevelFilter::WARN);

        // 探测链路：命令层 + 服务层（含适配器子模块）→ INFO 必须放行
        assert!(targets.would_enable("mdgo_lib::commands::model_catalog", &Level::INFO));
        assert!(targets.would_enable("mdgo_lib::services::model_catalog", &Level::INFO));
        assert!(
            targets.would_enable("mdgo_lib::services::model_catalog::openai", &Level::INFO),
            "适配器子模块需按前缀匹配放行"
        );
        assert!(targets.would_enable("mdgo_lib::services::model_catalog::anthropic", &Level::INFO));

        // 其它模块保持原口径：release 下 INFO 被 WARN 默认挡掉，WARN/ERROR 照常输出
        assert!(!targets.would_enable("mdgo_lib::commands::fs", &Level::INFO));
        assert!(targets.would_enable("mdgo_lib::commands::fs", &Level::WARN));
        assert!(targets.would_enable("mdgo_lib::commands::fs", &Level::ERROR));
    }

    /// 热切换为 DEBUG 时，探测链路也能跟着放开（不因特例而锁死在 INFO）。
    #[test]
    fn model_catalog_follows_debug_level() {
        let targets = log_filter_targets(LevelFilter::DEBUG);
        assert!(targets.would_enable("mdgo_lib::services::model_catalog", &Level::DEBUG));
        assert!(targets.would_enable("mdgo_lib::commands::model_catalog", &Level::DEBUG));
    }
}

/// 初始化日志系统：基于 tracing 的统一输出（文件 + 终端双输出）。
///
/// 日志文件路径（与 [`log_dir_global`] 一致）：
/// - Windows: `%APPDATA%/com.mdgo/logs/mdgo.log`
/// - macOS: `~/Library/Logs/mdgo/mdgo.log`
/// - Linux: `~/.cache/mdgo/logs/mdgo.log`
///
/// **注意**：日志目录不会在项目目录内，避免触发 Tauri 开发服务器的文件监听重建循环。
///
/// 与旧 simplelog 实现的行为对齐：
/// - 文件 + 终端双输出，文件创建失败降级为仅终端（sink）
/// - 按 target 前缀屏蔽高频第三方日志（lance/tantivy/datafusion/sqlparser/tao），
///   网络库（h2/hyper/reqwest/tower/want/mio）仅保留 INFO 及以上（DEBUG 帧/连接日志为噪音）
/// - 级别上限：dev=INFO，release=WARN
///
/// 新增收益：rig 内部的 tracing span/event 进入同一输出（此前 100% 丢失）；
/// 现有 `log::` 宏经 `tracing_log::LogTracer` 桥接继续工作。
/// 保守日志轮转：单文件 20MB，保留 5 个历史文件。
const LOG_MAX_BYTES: u64 = 20 * 1024 * 1024;
const LOG_KEEP_FILES: usize = 5;

struct RotatingLogWriter {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
    written: u64,
}

impl RotatingLogWriter {
    fn new(path: std::path::PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut writer = Self {
            path,
            file: Some(file),
            written,
        };
        if writer.written >= LOG_MAX_BYTES {
            let _ = writer.rotate();
        }
        Ok(writer)
    }

    fn reopen(&mut self) -> std::io::Result<()> {
        self.file = Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?,
        );
        self.written = self
            .file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        Ok(())
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        // 关闭当前文件句柄，Windows 下才能重命名。
        self.file.take();
        for i in (1..LOG_KEEP_FILES).rev() {
            let src = std::path::PathBuf::from(format!("{}.{}", self.path.display(), i));
            let dst = std::path::PathBuf::from(format!("{}.{}", self.path.display(), i + 1));
            if dst.exists() {
                let _ = std::fs::remove_file(&dst);
            }
            if src.exists() {
                let _ = std::fs::rename(&src, &dst);
            }
        }
        let first = std::path::PathBuf::from(format!("{}.1", self.path.display()));
        if first.exists() {
            let _ = std::fs::remove_file(&first);
        }
        std::fs::rename(&self.path, &first)?;
        self.reopen()
    }
}

impl std::io::Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.file.is_none() {
            self.reopen()?;
        }
        if self.written + buf.len() as u64 > LOG_MAX_BYTES {
            let _ = self.rotate();
        }
        let file = self.file.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "log file unavailable")
        })?;
        let n = file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

fn init_logging() {
    let log_dir = log_dir_global();
    let log_path = log_dir.join("mdgo.log");
    // 最小崩溃证据：panic hook 在任何 unwinding/abort 前执行，独立追加而不依赖
    // 可能处于锁定状态的 tracing writer。Release 仍保留 panic=abort 的产物体积收益。
    {
        let panic_path = log_dir.join("panic.log");
        std::panic::set_hook(Box::new(move |info| {
            use std::io::Write as _;
            if let Some(parent) = panic_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_string());
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
                .unwrap_or("<non-string panic payload>");
            let safe_payload: String = payload.chars().take(300).collect();
            let thread = std::thread::current();
            let line = format!(
                "{} panic thread={:?} location={} message={}\n",
                chrono::Local::now().to_rfc3339(),
                thread.name().unwrap_or("<unnamed>"),
                location,
                safe_payload.replace('\n', " ")
            );
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&panic_path)
            {
                let _ = f.write_all(line.as_bytes());
                let _ = f.sync_all();
            }
        }));
    }

    // log:: → tracing 桥接：现有 log:: 宏进入统一 subscriber（target 保留）
    let _ = tracing_log::LogTracer::init();

    // 级别上限 + 高频第三方 target 屏蔽（行为与原 ignore 列表对齐）
    let level = if cfg!(debug_assertions) {
        tracing::level_filters::LevelFilter::DEBUG
    } else {
        tracing::level_filters::LevelFilter::WARN
    };
    let filter = crate::log_filter_targets(level);
    let (filter_layer, filter_handle) = tracing_subscriber::reload::Layer::new(filter);
    let _ = LOG_LEVEL_HANDLE.set(filter_handle);

    // 终端输出（彩色；含线程名/ID 便于多线程链路排查）
    let term_layer = tracing_subscriber::fmt::layer()
        .with_ansi(true)
        .with_thread_names(true)
        .with_thread_ids(true)
        .with_writer(std::io::stdout);

    // 文件输出（Mutex<Box<dyn Write>> 实现 MakeWriter；创建失败降级为 sink，仅终端输出）
    let mut has_file_logger = false;
    let file_writer: Mutex<Box<dyn std::io::Write + Send + Sync>> =
        match RotatingLogWriter::new(log_path.clone()) {
            Ok(writer) => {
                has_file_logger = true;
                Mutex::new(Box::new(writer))
            }
            Err(_) => Mutex::new(Box::new(std::io::sink())),
        };
    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_thread_names(true)
        .with_thread_ids(true)
        .with_writer(file_writer);

    let subscriber = tracing_subscriber::registry()
        .with(filter_layer)
        .with(term_layer)
        .with(file_layer);
    let _ = tracing::subscriber::set_global_default(subscriber);

    // 仅约束 log:: 宏侧（与旧实现一致）；tracing 侧由 Targets 过滤。
    // release 也放到 INFO：`log::` 的门控是**全局静态**的，若此处限 WARN，
    // `model_catalog` 那条排障链路（fixed INFO，见 log_filter_targets）会连桥接都进不去，
    // 用户点「测试连接」后日志仍是空的。其它模块的 INFO 依旧被 Targets 默认 WARN 挡掉，
    // 实际输出与原来一致。
    if cfg!(debug_assertions) {
        log::set_max_level(LevelFilter::Debug);
    } else {
        log::set_max_level(LevelFilter::Info);
    }

    if has_file_logger {
        log::info!("日志文件: {}", log_path.display());
    }
}

/// 跨平台日志根目录（不依赖 Tauri API，纯标准库实现）。
///
/// - Windows: `%APPDATA%/com.mdgo/logs/`
/// - macOS:   `~/Library/Logs/mdgo/`
/// - Linux:   `~/.cache/mdgo/logs/`
pub(crate) fn log_dir_global() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA")
            .map(|p| std::path::PathBuf::from(p).join("com.mdgo").join("logs"))
            .unwrap_or_else(|_| dirs_fallback())
    }
    #[cfg(target_os = "macos")]
    {
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()))
            .join("Library")
            .join("Logs")
            .join("mdgo")
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()))
            .join(".cache")
            .join("mdgo")
            .join("logs")
    }
}

/// 兜底日志路径（所有平台都无法获取标准目录时使用）
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn dirs_fallback() -> std::path::PathBuf {
    std::path::PathBuf::from("/tmp/mdgo/logs")
}
