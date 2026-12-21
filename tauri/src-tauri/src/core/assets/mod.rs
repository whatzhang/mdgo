//! 资源附件管理中心领域模块。
//!
//! 分层：
//! - `model`     纯 DTO / 状态清单契约
//! - `parser`    纯引用解析（Markdown / HTML / 文本）
//! - `repository` 文件系统抽象 + 本地实现（只读扫描/读取/哈希）
//! - `scanner`   并行编排 + 引用聚合 + 统计（不访问前端）
//! - `manifest`  回收站/清理记录的原子持久化
//! - `cleanup`   再校验、移入回收站、恢复、引用修复（有副作用的操作集中于此）

pub mod cleanup;
pub mod manifest;
pub mod model;
pub mod parser;
pub mod repository;
pub mod scanner;
