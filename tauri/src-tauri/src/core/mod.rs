pub mod db;
pub mod document;
pub mod config;
pub mod types;
pub mod agent;
pub mod skill;
pub mod bridge;
pub mod search;
pub mod approval;
pub mod provider;
pub mod context;
pub mod eval;
pub mod evidence;
pub mod memory;
pub mod mcp;
pub mod security;
pub mod subagent;
pub mod trace;
pub mod validation;
pub mod schedule;
pub mod agent_schedule;
pub mod assets;
pub mod external_import;
pub mod knowledge;
pub mod git;
pub mod vpn;
pub mod sync;

pub mod chat_types;
pub mod docagent;
pub mod pdfkb;
/// 进程级共享 HTTP 客户端（连接池复用；见模块注释）。
pub mod http;
/// ONNX Runtime 共享层（Environment / Session 构建 / 显存闸门 / 可恢复降级）。
pub(crate) mod onnx;
pub mod r#loop;
pub mod email;
mod embedding;
pub mod indexer;
pub mod scan_view;
pub(crate) mod model_download;
// `pub(crate)`：验收 harness（`crate::acceptance`）需要复用真实的 `chunk_document`
// 调用链；与 `model_download` 同一可见性惯例，不扩散到 crate 外部。
pub(crate) mod pipeline;
mod watcher;

pub use chat_types::{ChatMessage, ChatMessageSource, ChatSession, ChatSessionSearchResult, SessionTreeNode, ToolCallDto};
pub use config::{ConfigStore, IndexerConfig};
pub use db::lance::{QuerySource, SearchHit};
pub use db::utils::{call_embedding_query, call_embedding_queries, KbProgress};
pub(crate) use embedding::get_max_seq_len;
pub use indexer::Indexer;
pub use types::{KbIndexResult, KbStatus};
pub use watcher::WatcherService;
