pub mod agent;
pub mod agent_schedule;
pub mod approval;
pub mod assets;
pub mod bridge;
pub mod config;
pub mod config_io;
pub mod context;
pub mod db;
pub mod document;
pub mod eval;
pub mod evidence;
pub mod external_import;
pub mod fs_policy;
pub mod interaction;
pub mod git;
pub mod knowledge;
pub mod mcp;
pub mod memory;
pub mod provider;
pub mod schedule;
pub mod search;
pub(crate) mod secrets;
pub mod security;
pub mod skill;
pub mod subagent;
pub mod sync;
pub mod trace;
pub mod types;
pub mod validation;
pub mod vpn;

pub mod chat_types;
pub mod docagent;
pub mod email;
mod embedding;
/// 进程级共享 HTTP 客户端（连接池复用；见模块注释）。
pub mod http;
pub mod indexer;
pub mod r#loop;
pub(crate) mod model_download;
/// ONNX Runtime 共享层（Environment / Session 构建 / 显存闸门 / 可恢复降级）。
pub(crate) mod onnx;
pub mod pdfkb;
pub mod scan_view;
// `pub(crate)`：验收 harness（`crate::acceptance`）需要复用真实的 `chunk_document`
// 调用链；与 `model_download` 同一可见性惯例，不扩散到 crate 外部。
pub(crate) mod pipeline;
mod watcher;

pub use chat_types::{
    ChatMessage, ChatMessageSource, ChatSession, ChatSessionSearchResult, SessionTreeNode,
    ToolCallDto,
};
pub use config::{ConfigStore, IndexerConfig};
pub use db::lance::{QuerySource, SearchHit};
pub use db::utils::{KbProgress, call_embedding_queries, call_embedding_query};
pub(crate) use embedding::get_max_seq_len;
pub use indexer::Indexer;
pub use types::{KbIndexResult, KbStatus};
pub use watcher::WatcherService;
