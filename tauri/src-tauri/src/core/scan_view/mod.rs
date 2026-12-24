//! Backend-owned, in-memory view snapshot for knowledge-base file trees.
//!
//! This domain is intentionally separate from the content indexer
//! (`core::indexer`): it owns tree ordering/visibility for the UI and has no
//! persistence. The indexer keeps its own visibility and completeness rules.

pub mod analytics;
pub mod classifier;
pub mod creations;
pub mod model;
pub mod order;
pub mod query;
pub mod scanner;
pub mod store;
pub mod visibility;

pub use analytics::DashboardStatsDto;
pub use query::{
    DirTreeDto, FileMetaDto, FilePageDto, FileQuery, FileSearchHitDto, RootStatusDto,
    TreeChildDto, TreeChildrenDto, TreeSubtreeDto,
};
pub use store::ScanService;
