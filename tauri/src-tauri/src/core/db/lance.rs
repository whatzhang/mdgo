use arrow_array::{
    Array, FixedSizeListArray, Float32Array, RecordBatch, StringArray, UInt32Array,
    types::Float32Type,
};
use arrow_schema::{DataType, Field, Schema};
use lancedb::index::vector::IvfSqIndexBuilder;
use lancedb::index::Index as LanceIndex;
use lancedb::query::{ExecutableQuery, QueryBase};
use lancedb::DistanceType;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use crate::core::db::utils::get_local_embedding_dimension;

pub(crate) fn escape_sql_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out
}

/// 分块表的**列定义唯一来源**（建表、旧表补列、以及 `add_chunks` 的 RecordBatch 顺序
/// 都必须与之一致——注意相邻 Utf8 列的顺序错位不会编译报错，只会静默串列）。
///
/// 前四列为**必需列**（主键与写入契约）；其余为可空元数据列，随版本演进追加：
/// `sentence_window` / `symbol_*` / `tags` / `source_kind` / `converter` / 页码 /
/// `source_spans` / `table_headers`。
fn chunk_fields() -> Vec<Field> {
    vec![
        Field::new("id", DataType::Utf8, false),
        Field::new("text", DataType::Utf8, false),
        Field::new("doc_name", DataType::Utf8, false),
        Field::new("chunk_index", DataType::UInt32, false),
        Field::new("path_depth", DataType::UInt32, true),
        Field::new("path_json", DataType::Utf8, true),
        Field::new("sentence_window", DataType::Utf8, true),
        Field::new("symbol_name", DataType::Utf8, true),
        Field::new("symbol_kind", DataType::Utf8, true),
        Field::new("chunk_type", DataType::Utf8, true),
        // A3：frontmatter 标签（JSON 数组字符串），供 metadata 过滤下推
        Field::new("tags", DataType::Utf8, true),
        // Plan B v2 / 0C：版本失效粒度（source_kind）与转换器身份（converter）
        Field::new("source_kind", DataType::Utf8, true),
        Field::new("converter", DataType::Utf8, true),
        // Plan B v2 / Phase 1：页码 provenance（分页来源）
        Field::new("page_start", DataType::UInt32, true),
        Field::new("page_end", DataType::UInt32, true),
        Field::new("source_spans", DataType::Utf8, true),
        // Plan B v2 / §4.7（决策 R3）：表格表头列名（JSON 数组字符串）
        Field::new("table_headers", DataType::Utf8, true),
        // 文档身份与版本 provenance（可选：PDF/Markdown 等已登记文档有值）
        Field::new("doc_id", DataType::Utf8, true),
        Field::new("version_id", DataType::Utf8, true),
    ]
}

/// `vector` 列（维度由本地 embedding 模型决定；固定大小的 Float32 列表）
fn vector_field(dim: i32) -> Field {
    Field::new(
        "vector",
        DataType::FixedSizeList(
            Arc::new(Field::new("item", DataType::Float32, true)),
            dim,
        ),
        true,
    )
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DocumentChunk {
    pub id: String,
    /// 独立文档身份（PDF/Markdown 索引阶段登记后填充）；其他文件可为 None。
    #[serde(default)]
    pub doc_id: Option<String>,
    /// 生成该 chunk 时对应的文档版本元数据 id。
    #[serde(default)]
    pub version_id: Option<String>,
    pub doc_name: String,
    pub chunk_index: u32,
    pub text: String,
    /// OPML 节点在树中的深度（仅 OPML 文件有值）
    pub path_depth: Option<u32>,
    /// OPML/FreeMind 节点路径的 JSON 数组
    pub path_json: Option<String>,
    /// 句子级 chunk 的上下文窗口文本（SentenceWindow 用）
    pub sentence_window: Option<String>,
    /// 代码符号名（仅代码文件有值），如函数名、类名
    pub symbol_name: Option<String>,
    /// 代码符号类型（仅代码文件有值），如 "function"、"class"
    pub symbol_kind: Option<String>,
    /// 向量化文本（AST 语义分块用）：与 `text` 分离，`None` 表示直接用 `text`。
    /// 仅用于写入前向量化，不落库。
    pub embedding_text: Option<String>,
    /// 分块类型（AST 语义分块用）：paragraph/code/table/list/quote/section 等
    pub chunk_type: Option<String>,
    /// **版本失效粒度键**（Plan B v2 / Phase 0C）：pdf / office / markdown / code / text / data。
    /// 用于"按文件类型失效"——升级 pdf-inspector 只让 PDF 相关索引 stale（方案 §5.5）。
    /// 必须落库（与仅进 BM25 的 doc_title/tags 不同）。
    pub source_kind: Option<String>,
    /// **转换器身份** `id@version`（如 `pdf-inspector@1.19.0` / `anydoc@0.2.4` / `native@1`）。
    /// 与 `source_kind` 一起构成"索引里实际用了哪个转换器"的事实记录。
    pub converter: Option<String>,
    /// **页码 provenance**（Plan B v2 / Phase 1）：起始页（1-indexed）。
    /// 仅分页来源（如 PDF）有值；**不是分块边界**——跨页 chunk 会 `page_end > page_start`。
    pub page_start: Option<u32>,
    /// 结束页（1-indexed）；单页 chunk 与 `page_start` 相同
    pub page_end: Option<u32>,
    /// 成员行区间的页归属明细（JSON：`[{"page":1,"line_start":10,"line_end":24}]`）
    pub source_spans: Option<String>,
    /// **表格表头列名**（JSON 数组，Plan B v2 §4.7 / 决策 R3）；非表格块为 `None`。
    /// 只进 metadata，**不进 `embedding_text`**。
    pub table_headers: Option<String>,
    /// 文档显式标题（P0-1：frontmatter title；BM25 title 字段优先使用，不落 LanceDB 列）
    pub doc_title: Option<String>,
    /// 文档标签（P0-1：frontmatter tags+aliases 的 JSON 数组字符串；BM25 tags 字段，不落 LanceDB 列）
    pub tags: Option<String>,
}

/// 命中来源查询（P1 预检索优化器：跨查询一致性统计）。
///
/// `Original` = 用户原始查询；`Expanded(n)` = 第 n 条扩展查询（0 起）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuerySource {
    Original,
    Expanded(u8),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchHit {
    pub text: String,
    pub doc_name: String,
    /// 独立文档身份；非 PDF/Markdown 或旧索引行可为 None。
    #[serde(default)]
    pub doc_id: Option<String>,
    /// 生成该命中的文档版本元数据 id。
    #[serde(default)]
    pub version_id: Option<String>,
    /// 稳定的 chunk 身份（== DocumentChunk.id；不再混用名为 doc_id 的字段）。
    #[serde(default)]
    pub chunk_id: Option<String>,
    pub chunk_index: u32,
    pub score: f32,
    pub score_vec: f32,
    pub score_bm25: f32,
    /// OPML 节点路径 JSON 数组（仅 OPML 文件有值），用于层级去重和前端展示
    pub path_json: Option<String>,
    /// 句子级 chunk 的上下文窗口文本（SentenceWindow 用）
    pub sentence_window: Option<String>,
    /// 代码符号名（仅代码文件有值）
    pub symbol_name: Option<String>,
    /// 代码符号类型（仅代码文件有值）
    pub symbol_kind: Option<String>,
    /// 分块类型（AST 语义分块用）
    pub chunk_type: Option<String>,
    /// 版本失效粒度键（Phase 0C；前端可据此对 PDF/Office 显示不同徽标）
    #[serde(default)]
    pub source_kind: Option<String>,
    /// 转换器身份 `id@version`（Phase 0C）
    #[serde(default)]
    pub converter: Option<String>,
    /// 起始页（1-indexed；Phase 1，仅分页来源有值）
    #[serde(default)]
    pub page_start: Option<u32>,
    /// 结束页（1-indexed；单页与 page_start 相同）
    #[serde(default)]
    pub page_end: Option<u32>,
    /// 页归属明细 JSON（Phase 1）
    #[serde(default)]
    pub source_spans: Option<String>,
    /// 表格表头列名 JSON 数组（§4.7 / R3）；非表格块为 None
    #[serde(default)]
    pub table_headers: Option<String>,
    /// 文档标签（P0-1：frontmatter tags+aliases 的 JSON 数组字符串；
    /// 🟠 M9：落 SearchHit 供融合后内存标签过滤——BM25/符号路无法 SQL 下推）
    pub tags: Option<String>,
    /// 精排分数（本地 bge-reranker sigmoid 相关性分数，仅精排启用时有值）
    pub score_rerank: Option<f32>,
    /// 命中来源查询列表（原始 / 扩展），预检索多查询路径打标；
    /// 其他路径（kb_search 工具/索引管线）为空。`#[serde(default)]` 保证兼容。
    #[serde(default)]
    pub query_sources: Vec<QuerySource>,
}

/// 代码符号条目缓存（search_symbols 内存过滤用，避免每次查询全表 LIKE 扫描）
#[derive(Debug, Clone)]
struct SymbolEntry {
    chunk_id: Option<String>,
    doc_id: Option<String>,
    version_id: Option<String>,
    text: String,
    doc_name: String,
    chunk_index: u32,
    symbol_name: String,
    symbol_kind: Option<String>,
    path_json: Option<String>,
    sentence_window: Option<String>,
    chunk_type: Option<String>,
    /// Phase 0C：版本失效粒度键（符号路命中同样要携带 provenance）
    source_kind: Option<String>,
    /// Phase 0C：转换器身份
    converter: Option<String>,
    /// Phase 1：页码 provenance
    page_start: Option<u32>,
    page_end: Option<u32>,
    source_spans: Option<String>,
    /// §4.7 / R3：表格表头列名
    table_headers: Option<String>,
    /// 🟠 M9：文档标签（JSON 数组字符串），供融合后标签过滤
    tags: Option<String>,
}

pub struct LanceStore {
    uri: String,
    table_name: String,
    /// 缓存连接，同一实例内复用（解决 C4）
    db: Mutex<Option<lancedb::connection::Connection>>,
    /// 代码符号名缓存（首次查询全量加载，写操作后自动失效）
    symbol_cache: std::sync::Mutex<Option<Vec<SymbolEntry>>>,
    /// 向量索引存在性缓存 `(采样时刻, 是否有索引)`：避免每次检索都查一次元数据。
    /// TTL 60s；索引构建/重建后由 `ensure_vector_index` 主动失效。
    vector_index_cache: std::sync::Mutex<Option<(std::time::Instant, bool)>>,
}

impl LanceStore {
    pub fn new(base_uri: &str, table_name: &str) -> Self {
        Self {
            uri: base_uri.to_string(),
            table_name: table_name.to_string(),
            db: Mutex::new(None),
            symbol_cache: std::sync::Mutex::new(None),
            vector_index_cache: std::sync::Mutex::new(None),
        }
    }

    /// 获取或创建缓存连接
    async fn get_connection(&self) -> Result<lancedb::connection::Connection, String> {
        let mut guard = self.db.lock().await;
        if let Some(ref conn) = *guard {
            return Ok(conn.clone());
        }
        let conn = lancedb::connect(&self.uri)
            .execute()
            .await
            .map_err(|e| format!("LanceDB 连接失败: {}", e))?;
        let cloned = conn.clone();
        *guard = Some(conn);
        Ok(cloned)
    }

    /// 创建或确保向量表存在（维度由本地 embedding 模型决定）
    ///
    /// 策略：
    /// - 表已存在 → 先做**列补齐自愈**（[`Self::upgrade_legacy_schema`]：只补可空列、
    ///   不重写旧数据），再确保向量索引存在；
    /// - 表不存在 → 按 [`chunk_fields`] + 当前模型维度创建。
    ///
    /// 需要重写数据的结构变更（必需列缺失、向量维度变化）不做原地迁移，
    /// 由调用方 `drop_table_only` 后重建；`upgrade_legacy_schema` 会返回明确错误。
    pub async fn create_table(&self) -> Result<(), String> {
        let db = self.get_connection().await?;

        // 表已存在 → 补齐旧版本缺的列后直接返回。
        // 注意（决策）：**向量维度不做兼容**——维表以当前模型参数为准；
        // 换模型后旧维表由用户手动全量重建（dev 阶段明确取舍，不写迁移分支）。
        let open_result = tokio::time::timeout(
            Duration::from_secs(30),
            db.open_table(&self.table_name).execute(),
        )
        .await;
        if let Ok(Ok(table)) = open_result {
            self.upgrade_legacy_schema(&table).await?;
            // 补建向量索引（已有索引则瞬间跳过；构建失败不阻断，仅影响检索性能）
            if let Err(e) = self.ensure_vector_index().await {
                log::warn!("[lance] 确保向量索引失败（检索将退化为全表扫描）: {}", e);
            }
            return Ok(());
        }

        // 表不存在 → 创建新表（维度由当前 embedding 模型决定）
        // 维度获取可能在首次使用时触发模型下载/初始化（秒~分钟级），
        // 移入 spawn_blocking 避免阻塞 Tokio worker
        let dim = tokio::task::spawn_blocking(get_local_embedding_dimension)
            .await
            .map_err(|e| format!("获取模型维度任务失败: {}", e))??;
        let schema = Arc::new(Schema::new(
            chunk_fields()
                .into_iter()
                .chain(std::iter::once(vector_field(dim as i32)))
                .collect::<Vec<_>>(),
        ));

        tokio::time::timeout(
            Duration::from_secs(30),
            db.create_empty_table(&self.table_name, schema).execute(),
        )
        .await
        .map_err(|_| "LanceDB 创建表超时 (30s)".to_string())?
        .map_err(|e| format!("LanceDB 创建表失败: {}", e))?;

        Ok(())
    }

    /// 确保表与**当前 embedding 模型维度**一致；不一致时重建该表（仅用于可重建表）。
    ///
    /// 背景：换模型（512→1024）后旧表维度不可写，`chat_vectors` 又没有全量重建入口，
    /// 不处理会让对话索引永久失败。这里按当前模型维度 drop+create——旧向量丢失，
    /// 但消息本体在 SQLite，可由会话历史重新增量索引（不丢数据）。
    ///
    /// 返回 `true` 表示发生了重建。**文档主表 `vectors` 不走这里**：
    /// 它由 `kb_index` 全量重建流程显式清表，避免误删正在使用的文档索引。
    pub async fn ensure_table_for_current_model(&self) -> Result<bool, String> {
        let db = self.get_connection().await?;
        let open = tokio::time::timeout(
            Duration::from_secs(30),
            db.open_table(&self.table_name).execute(),
        )
        .await;

        if let Ok(Ok(table)) = open {
            let schema = tokio::time::timeout(Duration::from_secs(30), table.schema())
                .await
                .map_err(|_| format!("读取表 {} 结构超时 (30s)", self.table_name))?
                .map_err(|e| format!("读取表 {} 结构失败: {}", self.table_name, e))?;
            let existing_dim = schema
                .field_with_name("vector")
                .ok()
                .and_then(|f| match f.data_type() {
                    DataType::FixedSizeList(_, n) => Some(*n),
                    _ => None,
                });
            let current_dim = get_local_embedding_dimension()? as i32;
            if let Some(dim) = existing_dim {
                if dim != current_dim {
                    log::warn!(
                        "[lance] 表 `{}` 向量维度 {} ≠ 当前模型 {}，重建该表（源数据可重建）",
                        self.table_name,
                        dim,
                        current_dim
                    );
                    drop(table);
                    let _ = db.drop_table(&self.table_name, &[]).await;
                    self.create_table().await?;
                    return Ok(true);
                }
            }
            return Ok(false);
        }

        self.create_table().await?;
        Ok(false)
    }

    /// 旧表结构自愈：把后续版本新增的**可空**列原地补上（旧行置 NULL）。
    ///
    /// 背景：`create_table` 复用已存在的表。若该表是旧版本建的（列集合是当前 schema
    /// 的子集），`add_chunks` 会在 LanceDB 的 `validate_schema` 处硬失败：
    /// `Invalid input, field 'source_kind' does not exist in table schema`
    /// （输入多出表里没有的列即报错；表多出输入没有的列则允许）。
    ///
    /// 为什么必须自愈而不是"让用户重建"：文档表有全量重建入口（`clear` → 重建），
    /// 对话索引表 `chat_vectors` **没有任何重建入口**，一旦命中旧结构就再也无法
    /// 索引任何会话（错误只在后端日志与 `chat-index-error` 事件里可见）。
    ///
    /// 用 `NewColumnTransform::AllNulls` 只做**元数据级**演进：不重写旧数据、不重建
    /// 已有向量索引。必需列缺失或向量维度变化属于需要重写数据的结构变更 → 明确报错。
    async fn upgrade_legacy_schema(&self, table: &lancedb::Table) -> Result<(), String> {
        let schema = tokio::time::timeout(Duration::from_secs(30), table.schema())
            .await
            .map_err(|_| format!("读取表 {} 结构超时 (30s)", self.table_name))?
            .map_err(|e| format!("读取表 {} 结构失败: {}", self.table_name, e))?;

        // 必需列缺失：无法用 NULL 补齐（写入契约依赖），只能重建
        let missing_required: Vec<String> = chunk_fields()
            .into_iter()
            .filter(|f| !f.is_nullable())
            .map(|f| f.name().clone())
            .filter(|name| schema.field_with_name(name).is_err())
            .collect();
        if !missing_required.is_empty() {
            return Err(format!(
                "表 {} 缺少必需列 {:?}（旧版本结构），无法原地补齐，请重建该索引",
                self.table_name, missing_required
            ));
        }

        let missing: Vec<Field> = chunk_fields()
            .into_iter()
            .filter(|f| f.is_nullable() && schema.field_with_name(f.name()).is_err())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let names: Vec<String> = missing.iter().map(|f| f.name().clone()).collect();
        let null_columns = Arc::new(ArrowSchema::new(missing));
        let attempt = tokio::time::timeout(
            Duration::from_secs(60),
            table.add_columns(
                lancedb::table::NewColumnTransform::AllNulls(null_columns),
                None,
            ),
        )
        .await;
        match attempt {
            Ok(Ok(_)) => {}
            other => {
                // 并发竞争：另一写入方（两个窗口/并发索引任务）可能已补齐同一批列，
                // 此时重新读 schema 确认即可，不必把一次无害的重复自愈当成写入失败
                let all_present = table
                    .schema()
                    .await
                    .map(|after| {
                        names
                            .iter()
                            .all(|name| after.field_with_name(name).is_ok())
                    })
                    .unwrap_or(false);
                if all_present {
                    log::debug!(
                        "[lance] 表 {} 的缺失列已由并发写入方补齐: {}",
                        self.table_name,
                        names.join(",")
                    );
                    return Ok(());
                }
                return Err(match other {
                    Ok(Err(e)) => format!("补齐旧表列失败 ({}): {}", names.join(","), e),
                    _ => format!("补齐旧表列超时 (60s): {}", names.join(",")),
                });
            }
        }

        log::info!(
            "[lance] 表 {} 为旧版本结构，已原地补齐缺失列（旧行置 NULL）: {}",
            self.table_name,
            names.join(",")
        );
        Ok(())
    }

    /// 确保向量表上存在向量索引（消除全表暴力扫描，大幅降低检索延迟）。
    ///
    /// - 已存在向量索引 → 直接返回（Lance 会自动维护后续增量数据）
    /// - 表为空 → 跳过（全量重建时由 index_all 写入完成后再次调用）
    /// - 构建失败仅记日志，不阻断查询（索引只影响性能，不影响正确性）
    pub async fn ensure_vector_index(&self) -> Result<(), String> {
        let table = self.open_table().await?;

        let indices = table
            .list_indices()
            .await
            .map_err(|e| format!("读取向量索引列表失败: {}", e))?;
        if indices
            .iter()
            .any(|idx| idx.columns.iter().any(|c| c == "vector"))
        {
            return Ok(());
        }

        let row_count = table
            .count_rows(None)
            .await
            .map_err(|e| format!("读取向量表行数失败: {}", e))?;
        if row_count == 0 {
            log::info!("[lance] 向量表为空，跳过索引创建");
            return Ok(());
        }

        // 距离类型必须与检索时一致（Cosine），否则搜索结果不准确。
        // 索引选型与训练参数（36k 行实测）：
        // - IVF-PQ 需做 32 个子向量的 kmeans 训练，512 维下超 10 分钟无法完成 → 弃用
        // - IVF-SQ 仅做 IVF 分区 kmeans + 逐维 min/max 标量化，训练快 5-10 倍，
        //   且 SQ 压缩率（1 字节/维）低于 PQ（32 字节/向量），召回率更高
        // - sample_rate=128、max_iterations=20：削减 kmeans 训练量，召回损失可忽略
        let builder = IvfSqIndexBuilder::default()
            .distance_type(DistanceType::Cosine)
            .sample_rate(128)
            .max_iterations(20);
        log::info!("[lance] 开始创建 IVF-SQ 向量索引（{} 行）...", row_count);
        tokio::time::timeout(
            Duration::from_secs(1800),
            table.create_index(&["vector"], LanceIndex::IvfSq(builder)).execute(),
        )
        .await
        .map_err(|_| "创建向量索引超时 (1800s)，训练任务可能仍在后台继续，下次启动将自动跳过已建索引".to_string())?
        .map_err(|e| format!("创建向量索引失败: {}", e))?;
        log::info!("[lance] IVF-SQ 向量索引创建完成");
        // 索引状态缓存失效：下一次检索重新探测（否则最长 60s 仍以为无索引）
        *self
            .vector_index_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    /// 获取或打开已有表
    pub async fn open_table(&self) -> Result<lancedb::Table, String> {
        let db = self.get_connection().await?;
        db.open_table(&self.table_name)
            .execute()
            .await
            .map_err(|e| format!("打开表失败: {}", e))
    }

    /// 批量写入文档块 + 向量（维度校验：仅检查非零，一致性由单一模型保证）
    pub async fn add_chunks(
        &self,
        chunks: &[DocumentChunk],
        vectors: &[Vec<f32>],
    ) -> Result<(), String> {
        if chunks.is_empty() || vectors.is_empty() {
            return Ok(());
        }
        if chunks.len() != vectors.len() {
            return Err(format!(
                "chunks 数量 ({}) 与 vectors 数量 ({}) 不匹配",
                chunks.len(),
                vectors.len()
            ));
        }

        let n = chunks.len();
        let dim = vectors[0].len() as i32;

        if dim == 0 {
            return Err("向量维度为 0，请检查 Embedding 模型配置".into());
        }

        // 校验所有向量维度一致
        for (i, v) in vectors.iter().enumerate() {
            if v.len() as i32 != dim {
                return Err(format!(
                    "向量维度不一致：第 {} 个向量维度为 {}，期望 {}",
                    i,
                    v.len(),
                    dim
                ));
            }
        }

        let table = self.open_table().await?;

        // 构建 RecordBatch
        let mut id_arr = Vec::with_capacity(n);
        let mut text_arr = Vec::with_capacity(n);
        let mut doc_name_arr = Vec::with_capacity(n);
        let mut chunk_idx_arr = Vec::with_capacity(n);
        let mut path_depth_arr: Vec<Option<u32>> = Vec::with_capacity(n);
        let mut path_json_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut sentence_window_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut symbol_name_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut symbol_kind_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut chunk_type_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut tags_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut source_kind_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut converter_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut page_start_arr: Vec<Option<u32>> = Vec::with_capacity(n);
        let mut page_end_arr: Vec<Option<u32>> = Vec::with_capacity(n);
        let mut source_spans_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut table_headers_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut doc_id_arr: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut version_id_arr: Vec<Option<&str>> = Vec::with_capacity(n);

        for chunk in chunks {
            id_arr.push(chunk.id.as_str());
            text_arr.push(chunk.text.as_str());
            doc_name_arr.push(chunk.doc_name.as_str());
            chunk_idx_arr.push(chunk.chunk_index);
            path_depth_arr.push(chunk.path_depth);
            path_json_arr.push(chunk.path_json.as_deref());
            sentence_window_arr.push(chunk.sentence_window.as_deref());
            symbol_name_arr.push(chunk.symbol_name.as_deref());
            symbol_kind_arr.push(chunk.symbol_kind.as_deref());
            chunk_type_arr.push(chunk.chunk_type.as_deref());
            tags_arr.push(chunk.tags.as_deref());
            source_kind_arr.push(chunk.source_kind.as_deref());
            converter_arr.push(chunk.converter.as_deref());
            page_start_arr.push(chunk.page_start);
            page_end_arr.push(chunk.page_end);
            source_spans_arr.push(chunk.source_spans.as_deref());
            table_headers_arr.push(chunk.table_headers.as_deref());
            doc_id_arr.push(chunk.doc_id.as_deref());
            version_id_arr.push(chunk.version_id.as_deref());
        }

        let vector_arrays: Vec<Option<Vec<Option<f32>>>> = vectors
            .iter()
            .map(|v| Some(v.iter().map(|x| Some(*x)).collect()))
            .collect();

        let vector_arr = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
            vector_arrays.into_iter(),
            dim,
        );

        let batch = RecordBatch::try_new(
            Arc::new(ArrowSchema::new(
                chunk_fields()
                    .into_iter()
                    .chain(std::iter::once(vector_field(dim)))
                    .collect::<Vec<_>>(),
            )),
            vec![
                Arc::new(StringArray::from(id_arr)),
                Arc::new(StringArray::from(text_arr)),
                Arc::new(StringArray::from(doc_name_arr)),
                Arc::new(UInt32Array::from(chunk_idx_arr)),
                Arc::new(UInt32Array::from(path_depth_arr)),
                Arc::new(StringArray::from(path_json_arr)),
                Arc::new(StringArray::from(sentence_window_arr)),
                Arc::new(StringArray::from(symbol_name_arr)),
                Arc::new(StringArray::from(symbol_kind_arr)),
                Arc::new(StringArray::from(chunk_type_arr)),
                Arc::new(StringArray::from(tags_arr)),
                Arc::new(StringArray::from(source_kind_arr)),
                Arc::new(StringArray::from(converter_arr)),
                Arc::new(UInt32Array::from(page_start_arr)),
                Arc::new(UInt32Array::from(page_end_arr)),
                Arc::new(StringArray::from(source_spans_arr)),
                Arc::new(StringArray::from(table_headers_arr)),
                Arc::new(StringArray::from(doc_id_arr)),
                Arc::new(StringArray::from(version_id_arr)),
                Arc::new(vector_arr),
            ],
        )
        .map_err(|e| format!("构建 RecordBatch 失败: {}", e))?;

        tokio::time::timeout(Duration::from_secs(120), table.add(batch).execute())
            .await
            .map_err(|_| "LanceDB 写入超时 (120s)，请检查磁盘空间或数据一致性".to_string())?
            .map_err(|e| format!("LanceDB 写入失败: {}", e))?;

        // 数据变更后失效符号缓存
        self.invalidate_symbol_cache();
        Ok(())
    }

    /// 碎片整理：合并小 fragment + 清理旧 manifest 版本（Lance 官方建议 ~20 次写操作后执行）。
    ///
    /// 全量索引 = N 次 `table.add` → N 个 fragment + N 个版本；不整理会让 manifest
    /// 与版本链持续膨胀（每次写入解析全量版本、检索面对海量小文件）。
    /// 失败只返回 Err，由调用方决定是否阻断（index_all 仅告警）。
    pub async fn optimize_all(&self) -> Result<lancedb::table::OptimizeStats, String> {
        let table = self.open_table().await?;
        tokio::time::timeout(
            Duration::from_secs(600),
            table.optimize(lancedb::table::OptimizeAction::All),
        )
        .await
        .map_err(|_| "Lance 碎片整理超时 (600s)".to_string())?
        .map_err(|e| format!("Lance 碎片整理失败: {}", e))
    }

    /// 向量检索（无预过滤）。
    pub async fn search_vectors(
        &self,
        query: &[f32],
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        self.search_vectors_impl(query, top_k, None).await
    }

    /// 带 SQL 预过滤的向量检索（**Filter 前置**）。
    ///
    /// `filter_sql` 在 ANN 检索前限定候选行范围（如 `LOWER(doc_name) LIKE '%.rs'`），
    /// 保证被过滤类型外的文档不占用候选池名额——旧"检索后过滤"方案中，
    /// 大量无关文档会把相关候选挤出 `top_k` 窗口，是本项目"查出许多不相关文档"的
    /// 核心根因之一。
    pub async fn search_vectors_with_filter(
        &self,
        query: &[f32],
        top_k: u32,
        filter_sql: &str,
    ) -> Result<Vec<SearchHit>, String> {
        self.search_vectors_impl(query, top_k, Some(filter_sql)).await
    }

    async fn search_vectors_impl(
        &self,
        query: &[f32],
        top_k: u32,
        filter_sql: Option<&str>,
    ) -> Result<Vec<SearchHit>, String> {
        let t0 = std::time::Instant::now();
        let table = self.open_table().await?;
        let open_elapsed = t0.elapsed();

        // 维度守卫：查询向量维度必须与索引表一致。
        // 换 embedding 模型（512→1024）后旧库不会自动迁移，若不拦截，
        // LanceDB 会抛出底层错误（用户看不懂），这里给出可执行提示。
        {
            let schema = tokio::time::timeout(Duration::from_secs(10), table.schema())
                .await
                .map_err(|_| "读取索引表结构超时 (10s)".to_string())?
                .map_err(|e| format!("读取索引表结构失败: {}", e))?;
            if let Ok(field) = schema.field_with_name("vector") {
                if let DataType::FixedSizeList(_, size) = field.data_type() {
                    if *size != query.len() as i32 {
                        return Err(format!(
                            "向量维度不匹配：索引表 `{}` 是 {} 维，当前 embedding 模型输出 {} 维。\
                             换模型后旧索引不可复用，请对该知识库执行「全量重建索引」",
                            self.table_name,
                            size,
                            query.len()
                        ));
                    }
                }
            }
        }

        // 向量索引存在性：**缓存 60s**（旧实现每次检索都 list_indices 走一次元数据往返）。
        // 缺索引 = 全表暴力扫描，属于需要告警的性能退化；有索引时只在 debug 打点。
        {
            let cached = self
                .vector_index_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(60))
                .map(|(_, has)| *has);
            let has_vector = match cached {
                Some(v) => v,
                None => match table.list_indices().await {
                    Ok(indices) => {
                        let has = indices
                            .iter()
                            .any(|idx| idx.columns.iter().any(|c| c == "vector"));
                        *self
                            .vector_index_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) =
                            Some((std::time::Instant::now(), has));
                        has
                    }
                    Err(e) => {
                        log::debug!("[lance] search_vectors 读取索引状态失败: {}", e);
                        true // 探测失败时按"有索引"处理，避免误报刷日志
                    }
                },
            };
            if has_vector {
                log::debug!("[lance] search_vectors: 向量索引就绪");
            } else {
                log::warn!(
                    "[lance] search_vectors 无向量索引，退化为全表扫描（table={}）",
                    self.table_name
                );
            }
        }

        let mut query_builder = table
            .query()
            .nearest_to(query)
            .map_err(|e| format!("查询向量格式错误: {}", e))?
            .distance_type(DistanceType::Cosine)
            .limit(top_k as usize);
        if let Some(sql) = filter_sql {
            query_builder = query_builder.only_if(sql);
        }
        let batches: Vec<arrow_array::RecordBatch> = query_builder
            .execute()
            .await
            .map_err(|e| format!("LanceDB 检索失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取检索结果失败: {}", e))?;
        let query_elapsed = t0.elapsed();

        let mut hits = Vec::new();
        for batch in &batches {
            let texts = batch
                .column_by_name("text")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 text 列")?;
            let doc_names = batch
                .column_by_name("doc_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 doc_name 列")?;
            let chunk_idxs = batch
                .column_by_name("chunk_index")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>())
                .ok_or("缺少 chunk_index 列")?;
            let distances = batch
                .column_by_name("_distance")
                .and_then(|c| c.as_any().downcast_ref::<Float32Array>())
                .ok_or("缺少 _distance 列")?;

            let path_jsons = batch
                .column_by_name("path_json")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let sentence_windows = batch
                .column_by_name("sentence_window")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let symbol_names = batch
                .column_by_name("symbol_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let symbol_kinds = batch
                .column_by_name("symbol_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let chunk_types = batch
                .column_by_name("chunk_type")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // 🟠 M9：tags 列（旧表迁移前可能缺失 → None，融合后过滤时视为无标签）
            let tags_col = batch
                .column_by_name("tags")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // Phase 0C：旧表（0C 之前建的表）无这两列 → None，由 stale 判定要求重建
            let source_kind_col = batch
                .column_by_name("source_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let converter_col = batch
                .column_by_name("converter")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // Phase 1：旧表无这三列 → None
            let page_start_col = batch
                .column_by_name("page_start")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>());
            let page_end_col = batch
                .column_by_name("page_end")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>());
            let source_spans_col = batch
                .column_by_name("source_spans")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // §4.7 / R3：旧表无该列 → None（与上面三列同一"缺列即 None"策略）
            let table_headers_col = batch
                .column_by_name("table_headers")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let ids_col = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let doc_ids_col = batch
                .column_by_name("doc_id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let version_ids_col = batch
                .column_by_name("version_id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());

            for i in 0..batch.num_rows() {
                let dist = distances.value(i);
                let score: f32 = 1.0 - dist;
                let path_json_val = path_jsons.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let sentence_window_val = sentence_windows.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let symbol_name_val = symbol_names.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let symbol_kind_val = symbol_kinds.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let chunk_type_val = chunk_types.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let tags_val = tags_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let source_kind_val = source_kind_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let converter_val = converter_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let page_start_val = page_start_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i)) }
                });
                let page_end_val = page_end_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i)) }
                });
                let source_spans_val = source_spans_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let table_headers_val = table_headers_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let chunk_id_val = ids_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let doc_id_val = doc_ids_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                let version_id_val = version_ids_col.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                hits.push(SearchHit {
                    text: texts.value(i).to_string(),
                    doc_name: doc_names.value(i).to_string(),
                    doc_id: doc_id_val,
                    version_id: version_id_val,
                    chunk_id: chunk_id_val,
                    chunk_index: chunk_idxs.value(i),
                    score: score.max(0.0),
                    score_vec: score.max(0.0),
                    score_bm25: 0.0,
                    path_json: path_json_val,
                    sentence_window: sentence_window_val,
                    symbol_name: symbol_name_val,
                    symbol_kind: symbol_kind_val,
                    chunk_type: chunk_type_val,
                    tags: tags_val,
                    source_kind: source_kind_val,
                    converter: converter_val,
                    page_start: page_start_val,
                    page_end: page_end_val,
                    source_spans: source_spans_val,
                    table_headers: table_headers_val,
                    score_rerank: None,
                    query_sources: Vec::new(),
                });
            }
        }

        log::info!(
            "[lance] [向量查库结果] open_table={:.3}s query={:.3}s total={:.3}s hits={}",
            open_elapsed.as_secs_f64(),
            query_elapsed.as_secs_f64(),
            t0.elapsed().as_secs_f64(),
            hits.len()
        );
        Ok(hits)
    }

    /// 按代码符号名检索（内存过滤 `symbol_name`），用于代码语义问答。
    ///
    /// 与向量检索互补：向量检索找"语义相关"，此函数精确找"符号定义"所在 chunk。
    /// 只返回代码 chunk（`symbol_name` 非空），按匹配质量（精确 > 前缀 > 包含）排序。
    ///
    /// 性能：符号条目首次查询时全量加载进内存缓存（只读含符号的行），
    /// 后续查询直接内存过滤（毫秒级），避免反复对 LanceDB 做全表 LIKE 扫描
    /// （36k 行量级每次可达数秒）。写操作（add_chunks/delete 等）会自动失效缓存。
    pub async fn search_symbols(
        &self,
        symbol: &str,
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        let sym = symbol.trim();
        if sym.is_empty() {
            return Ok(Vec::new());
        }
        let entries = self.get_symbol_entries().await?;
        let sym_lower = sym.to_lowercase();

        // (hit, 匹配质量)：0 精确匹配，1 前缀匹配，2 包含匹配
        let mut hits: Vec<(SearchHit, u8)> = Vec::new();
        for e in entries.iter() {
            let sn = e.symbol_name.to_lowercase();
            if !sn.contains(&sym_lower) {
                continue;
            }
            let quality = if sn == sym_lower {
                0u8
            } else if sn.starts_with(&sym_lower) {
                1u8
            } else {
                2u8
            };
            hits.push((
                SearchHit {
                    text: e.text.clone(),
                    doc_name: e.doc_name.clone(),
                    doc_id: e.doc_id.clone(),
                    version_id: e.version_id.clone(),
                    chunk_id: e.chunk_id.clone(),
                    chunk_index: e.chunk_index,
                    score: 0.0,
                    score_vec: 0.0,
                    score_bm25: 0.0,
                    path_json: e.path_json.clone(),
                    sentence_window: e.sentence_window.clone(),
                    symbol_name: Some(e.symbol_name.clone()),
                    symbol_kind: e.symbol_kind.clone(),
                    chunk_type: e.chunk_type.clone(),
                    tags: e.tags.clone(),
                    source_kind: e.source_kind.clone(),
                    converter: e.converter.clone(),
                    page_start: e.page_start,
                    page_end: e.page_end,
                    source_spans: e.source_spans.clone(),
                    table_headers: e.table_headers.clone(),
                    score_rerank: None,
                    query_sources: Vec::new(),
                },
                quality,
            ));
        }

        hits.sort_by_key(|(_, q)| *q);
        hits.truncate(top_k as usize);
        // score 按匹配质量归一（供注入 RRF 融合时参考排序）
        Ok(hits
            .into_iter()
            .enumerate()
            .map(|(i, (mut h, q))| {
                let base = if q == 0 { 0.95 } else if q == 1 { 0.85 } else { 0.7 };
                h.score = (base - i as f32 * 0.02).max(0.1);
                h
            })
            .collect())
    }

    /// 获取代码符号缓存条目（未缓存则全量加载）。
    async fn get_symbol_entries(&self) -> Result<Vec<SymbolEntry>, String> {
        {
            let guard = self.symbol_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref v) = *guard {
                return Ok(v.clone());
            }
        }
        let entries = self.load_symbol_entries().await?;
        *self.symbol_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(entries.clone());
        Ok(entries)
    }

    /// 全量加载符号条目：只读取 `symbol_name` 非空的行及所需列（不含 vector 列）。
    async fn load_symbol_entries(&self) -> Result<Vec<SymbolEntry>, String> {
        let table = self.open_table().await?;
        let batches: Vec<arrow_array::RecordBatch> = table
            .query()
            .only_if("symbol_name IS NOT NULL")
            .select(lancedb::query::Select::columns(&[
                "text",
                "doc_name",
                "chunk_index",
                "symbol_name",
                "symbol_kind",
                "path_json",
                "sentence_window",
                "chunk_type",
                "tags",
                "source_kind",
                "converter",
                "page_start",
                "page_end",
                "source_spans",
                "table_headers",
                "id",
                "doc_id",
                "version_id",
            ]))
            .execute()
            .await
            .map_err(|e| format!("LanceDB 符号条目加载失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取符号条目失败: {}", e))?;

        let mut entries: Vec<SymbolEntry> = Vec::new();
        for batch in &batches {
            let texts = batch
                .column_by_name("text")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 text 列")?;
            let doc_names = batch
                .column_by_name("doc_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 doc_name 列")?;
            let chunk_idxs = batch
                .column_by_name("chunk_index")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>())
                .ok_or("缺少 chunk_index 列")?;
            let symbol_names = batch
                .column_by_name("symbol_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 symbol_name 列")?;
            let symbol_kinds = batch
                .column_by_name("symbol_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let path_jsons = batch
                .column_by_name("path_json")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let sentence_windows = batch
                .column_by_name("sentence_window")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let chunk_types = batch
                .column_by_name("chunk_type")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // 🟠 M9：tags 列（旧表迁移前可能缺失 → None）
            let tags_col = batch
                .column_by_name("tags")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            // Phase 0C：旧表无这两列 → None
            let source_kind_col = batch
                .column_by_name("source_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let converter_col = batch
                .column_by_name("converter")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let page_start_col = batch
                .column_by_name("page_start")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>());
            let page_end_col = batch
                .column_by_name("page_end")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>());
            let source_spans_col = batch
                .column_by_name("source_spans")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let table_headers_col = batch
                .column_by_name("table_headers")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let ids_col = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let doc_ids_col = batch
                .column_by_name("doc_id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let version_ids_col = batch
                .column_by_name("version_id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());

            for i in 0..batch.num_rows() {
                if symbol_names.is_null(i) {
                    continue;
                }
                entries.push(SymbolEntry {
                    chunk_id: ids_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    doc_id: doc_ids_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    version_id: version_ids_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    text: texts.value(i).to_string(),
                    doc_name: doc_names.value(i).to_string(),
                    chunk_index: chunk_idxs.value(i),
                    symbol_name: symbol_names.value(i).to_string(),
                    symbol_kind: symbol_kinds.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    path_json: path_jsons.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    sentence_window: sentence_windows.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    chunk_type: chunk_types.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    tags: tags_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    source_kind: source_kind_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    converter: converter_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    page_start: page_start_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i)) }
                    }),
                    page_end: page_end_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i)) }
                    }),
                    source_spans: source_spans_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                    table_headers: table_headers_col.and_then(|arr| {
                        if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                    }),
                });
            }
        }
        log::info!("[lance] 符号缓存加载完成: entries={}", entries.len());
        Ok(entries)
    }

    /// 写操作后失效符号缓存（下次查询自动重新加载）
    fn invalidate_symbol_cache(&self) {
        if let Ok(mut guard) = self.symbol_cache.lock() {
            *guard = None;
        }
    }


    /// **Phase 0C**：读取索引中实际出现的 `(source_kind, converter)` 去重集合。
    ///
    /// 用途：`KbStatus.stale_kinds` 的判定依据——把"索引里真实用的转换器"与
    /// 注册表的**期望值**比对，得到**按文件类型**的过期集合（方案 §5.5）。
    ///
    /// 行为约定：
    /// - `source_kind` 为 NULL 的行（0C 之前的旧索引）**不返回**，由调用方判定为"全部过期"；
    /// - 只 select 两列，不读 vector（避免全量向量解码）。
    pub async fn kind_converter_pairs(
        &self,
    ) -> Result<std::collections::HashSet<(String, String)>, String> {
        let table = self.open_table().await?;
        let batches: Vec<RecordBatch> = table
            .query()
            .select(lancedb::query::Select::columns(&["source_kind", "converter"]))
            .limit(100_000)
            .execute()
            .await
            .map_err(|e| format!("读取 source_kind/converter 失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取 source_kind/converter 失败: {}", e))?;

        let mut pairs = std::collections::HashSet::new();
        for batch in &batches {
            // 旧表缺列 → 视为空集合（调用方按"无 kind 记录"处理）
            let kinds = batch
                .column_by_name("source_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let converters = batch
                .column_by_name("converter")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            let (Some(kinds), Some(converters)) = (kinds, converters) else {
                continue;
            };
            for i in 0..batch.num_rows() {
                if kinds.is_null(i) {
                    continue;
                }
                let k = kinds.value(i).to_string();
                let c = if converters.is_null(i) {
                    String::new()
                } else {
                    converters.value(i).to_string()
                };
                pairs.insert((k, c));
            }
        }
        Ok(pairs)
    }

    /// 获取所有已索引的文档名列表（去重）。
    ///
    /// 用于 `index_unindexed` 中批量判断哪些文件已索引，避免逐文件 O(N) 查询。
    pub async fn list_document_names(&self) -> Result<std::collections::HashSet<String>, String> {
        let table = self.open_table().await?;
        let batches: Vec<RecordBatch> = table
            .query()
            .limit(10_000)
            .execute()
            .await
            .map_err(|e| format!("扫描文档名失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取文档名失败: {}", e))?;

        let mut names = std::collections::HashSet::new();
        for batch in &batches {
            let doc_names = batch
                .column_by_name("doc_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());
            if let Some(arr) = doc_names {
                for i in 0..batch.num_rows() {
                    if !arr.is_null(i) {
                        names.insert(arr.value(i).to_string());
                    }
                }
            }
        }
        Ok(names)
    }

    /// 获取指定文档 `[start, end]` 闭区间内的所有 chunks（任意区间版本）。
    ///
    /// 供混合检索 Context 扩展使用：多个命中 chunk 可合并为一次区间查询
    /// （区间并集），避免同文档重复全表扫描。
    ///
    /// 实现说明：lancedb 0.31 的 Query 类型（不带 nearest_to）无 execute() 方法，
    /// 因此仍走零向量 + Cosine 的向量查询；通过 `only_if(doc_name = ...)` 把
    /// 扫描范围限制到单文档行（SQL 预过滤），从根本上避免全表 limit 截断风险
    /// （旧实现 limit(2000) 在行数超过上限时目标 chunk 可能被丢弃）。
    pub async fn fetch_chunks_between(
        &self,
        doc_name: &str,
        start: u32,
        end: u32,
    ) -> Result<Vec<(u32, String, Option<String>)>, String> {
        if end < start {
            return Ok(Vec::new());
        }
        let table = self.open_table().await?;
        let expected = (end - start + 1) as usize;

        // 维度直接从表 schema 读取，无需依赖 embedding 模型（模型不可用时上下文功能仍可用）
        let schema = table
            .schema()
            .await
            .map_err(|e| format!("读取表 schema 失败: {}", e))?;
        let dim = schema
            .fields()
            .iter()
            .find_map(|f| match f.data_type() {
                DataType::FixedSizeList(_, size) => Some(*size as usize),
                _ => None,
            })
            .ok_or_else(|| "无法从表 schema 读取向量维度".to_string())?;
        let query_vec = vec![0.0f32; dim];
        // SQL 单引号转义（doc_name 可能含引号），与搜索路径的过滤语义一致
        let escaped = doc_name.replace('\'', "''");
        let filter_sql = format!("doc_name = '{}'", escaped);
        let batches: Vec<RecordBatch> = table
            .query()
            .nearest_to(query_vec)
            .map_err(|e| format!("nearest_to 失败: {}", e))?
            .only_if(&filter_sql)
            .distance_type(DistanceType::Cosine)
            .limit(5000) // 单文档行规模，5000 上限覆盖超大文档；仍远超典型 chunk 数
            .execute()
            .await
            .map_err(|e| format!("上下文范围查询失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("读取上下文范围结果失败: {}", e))?;

        let mut results = Vec::new();
        for batch in &batches {
            let doc_names = batch
                .column_by_name("doc_name")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 doc_name 列")?;
            let texts = batch
                .column_by_name("text")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .ok_or("缺少 text 列")?;
            let chunk_idxs = batch
                .column_by_name("chunk_index")
                .and_then(|c| c.as_any().downcast_ref::<UInt32Array>())
                .ok_or("缺少 chunk_index 列")?;
            let path_jsons = batch
                .column_by_name("path_json")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>());

            for i in 0..batch.num_rows() {
                if doc_names.value(i) != doc_name { continue; }
                let idx = chunk_idxs.value(i);
                if idx < start || idx > end { continue; }
                let path_json_val = path_jsons.and_then(|arr| {
                    if arr.is_null(i) { None } else { Some(arr.value(i).to_string()) }
                });
                results.push((idx, texts.value(i).to_string(), path_json_val));
                if results.len() >= expected { break; }
            }
            if results.len() >= expected { break; }
        }

        results.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(results)
    }

    /// 仅删除当前表（不删除数据目录），用于知识库重新索引时保留对话索引数据
    pub async fn drop_table_only(&self) -> Result<(), String> {
        let db = self.get_connection().await?;
        let _ = db.drop_table(&self.table_name, &[]).await;
        // 重置连接缓存与符号缓存
        let mut guard = self.db.lock().await;
        *guard = None;
        self.invalidate_symbol_cache();
        Ok(())
    }

    /// 列出某文档在向量表中的全部 chunk id（增量索引：只重写变化的块）。
    ///
    /// chunk id 是「文档路径 + 内容哈希」的稳定值（见 `utils::build_document_chunks`），
    /// 因此「id 集合差」正好等于「新增/删除的块」——未变化的块无需重写。
    ///
    /// 注意错误语义：**只有"表不存在"才返回空集**（新建知识库的正常状态），
    /// 其它读取失败一律上抛。旧实现把 `open_table` 的所有错误都当成空集，
    /// 上层会把全部块重新 add 一遍、旧行仍在 → 同一文档出现重复 chunk。
    pub async fn list_chunk_ids(
        &self,
        doc_name: &str,
    ) -> Result<std::collections::HashSet<String>, String> {
        let db = self.get_connection().await?;
        let names = db
            .table_names()
            .execute()
            .await
            .map_err(|e| format!("列出向量表失败: {}", e))?;
        if !names.iter().any(|n| n == &self.table_name) {
            return Ok(std::collections::HashSet::new());
        }
        let table = self.open_table().await?;
        let escaped = escape_sql_string(doc_name);
        let batches: Vec<RecordBatch> = table
            .query()
            .only_if(format!("doc_name = '{}'", escaped))
            .select(lancedb::query::Select::columns(&["id"]))
            .limit(1_000_000)
            .execute()
            .await
            .map_err(|e| format!("读取文档 chunk id 失败: {}", e))?
            .try_collect()
            .await
            .map_err(|e| format!("收集文档 chunk id 失败: {}", e))?;
        let mut ids = std::collections::HashSet::new();
        for batch in &batches {
            if let Some(arr) = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
            {
                for i in 0..batch.num_rows() {
                    if !arr.is_null(i) {
                        ids.insert(arr.value(i).to_string());
                    }
                }
            }
        }
        Ok(ids)
    }

    /// 按 id 批量删除 chunk（增量索引的删除侧）。
    pub async fn delete_chunks_by_ids(&self, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let table = self.open_table().await?;
        let list: Vec<String> = ids
            .iter()
            .map(|id| format!("'{}'", escape_sql_string(id)))
            .collect();
        table
            .delete(&format!("id IN ({})", list.join(", ")))
            .await
            .map_err(|e| format!("按 id 删除 chunk 失败: {}", e))?;
        self.invalidate_symbol_cache();
        Ok(())
    }

    /// 删除指定文档的所有块
    ///
    /// 注意：doc_name 由 Rust 端内部生成（文件相对路径），不直接来自前端输入。
    /// LanceDB delete 接口只接受字符串谓词，这里做严格的转义防止边界情况。
    pub async fn delete_document(&self, doc_name: &str) -> Result<(), String> {
        if doc_name.is_empty() {
            return Err("doc_name 不能为空".into());
        }
        // 拒绝控制字符，防止 SQL 谓词注入
        if doc_name.chars().any(|c| c.is_control()) {
            return Err("doc_name 包含非法字符".into());
        }
        let table = self.open_table().await?;
        let escaped = escape_sql_string(doc_name);
        let predicate = format!("doc_name = '{}'", escaped);
        table
            .delete(&predicate)
            .await
            .map_err(|e| format!("删除文档失败: {}", e))?;
        self.invalidate_symbol_cache();
        Ok(())
    }

    /// **批量**删除多个文档的全部行（对账式全量：已删除文件/内容变为空/整文件跳过）。
    ///
    /// 相比逐个 `delete_document`（每次一个版本），这里用一条 `doc_name IN (...)` 谓词
    /// 一次提交：N 个文件 → 1 个 manifest 版本，避免"删 1000 个文件 = 1000 次版本"。
    /// 谓词值走与单删相同的转义（单引号加倍）+ 控制字符拒绝，禁止 SQL 注入。
    pub async fn delete_documents_batch(&self, doc_names: &[String]) -> Result<(), String> {
        if doc_names.is_empty() {
            return Ok(());
        }
        if doc_names
            .iter()
            .any(|n| n.is_empty() || n.chars().any(|c| c.is_control()))
        {
            return Err("批量删除的 doc_name 含空值或非法字符".into());
        }
        let table = self.open_table().await?;
        let list = doc_names
            .iter()
            .map(|n| format!("'{}'", escape_sql_string(n)))
            .collect::<Vec<_>>()
            .join(",");
        let predicate = format!("doc_name IN ({})", list);
        table
            .delete(&predicate)
            .await
            .map_err(|e| format!("批量删除文档失败（{} 个）: {}", doc_names.len(), e))?;
        self.invalidate_symbol_cache();
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个含全部 provenance/元数据列的 chunk（其余列用占位值）
    fn sample_chunk(id: &str) -> DocumentChunk {
        DocumentChunk {
            id: id.to_string(),
            doc_id: Some("doc_roundtrip".to_string()),
            version_id: Some("ver_roundtrip".to_string()),
            doc_name: "表.md".to_string(),
            chunk_index: 0,
            text: "| Postcode | Sales_Rep_Name |\n|---|---|\n| 2121 | Jane |".to_string(),
            path_depth: None,
            path_json: Some(r#"["销售"]"#.to_string()),
            sentence_window: None,
            symbol_name: None,
            symbol_kind: None,
            embedding_text: None,
            chunk_type: Some("table".to_string()),
            source_kind: Some("markdown".to_string()),
            converter: Some("native@1".to_string()),
            page_start: Some(2),
            page_end: Some(3),
            source_spans: Some(r#"[{"page":2,"line_start":1,"line_end":3}]"#.to_string()),
            table_headers: Some(r#"["Postcode","Sales_Rep_Name"]"#.to_string()),
            doc_title: None,
            tags: None,
        }
    }

    /// **LanceDB 落库往返**（Plan B v2 的 provenance/元数据列）：
    /// 这条路径此前**完全没有测试**，而它是"schema 字段顺序 ↔ RecordBatch 数组顺序"
    /// 必须严格对齐的地方——顺序错位（尤其是相邻的两个 Utf8 列互换）不会编译报错，
    /// 只会在运行时静默把 A 列的值写进 B 列。
    ///
    /// 需要本地 embedding 模型只为拿到建表维度（`create_table` 的 384 维来自模型）；
    /// 模型不可用时跳过并说明原因，避免把环境依赖带进日常 `cargo test`。
    #[tokio::test]
    async fn chunk_metadata_round_trips_through_lancedb() {
        if crate::core::db::utils::get_local_embedding_dimension().is_err() {
            eprintln!("[skip] 本地 embedding 模型不可用，跳过 LanceDB 往返测试");
            return;
        }
        let dim = crate::core::db::utils::get_local_embedding_dimension().unwrap() as usize;

        let dir = std::env::temp_dir().join("mdgo_lance_roundtrip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let store = LanceStore::new(&dir.to_string_lossy(), "vectors");
        store.create_table().await.expect("建表");

        let chunk = sample_chunk("row1");
        let vectors = vec![vec![0.01f32; dim]];
        store.add_chunks(&[chunk.clone()], &vectors).await.expect("写入 chunks");

        // 读回全部列，逐列核对（含 vector 列，确保数组与 schema 仍对齐）
        let table = store.open_table().await.expect("打开表");
        let batches: Vec<arrow_array::RecordBatch> = table
            .query()
            .execute()
            .await
            .expect("查询")
            .try_collect()
            .await
            .expect("收集");
        assert_eq!(batches.len(), 1, "应恰好一个 batch");
        let batch = &batches[0];
        assert_eq!(batch.num_rows(), 1, "应恰好一行");

        let s = |col: &str| -> Option<String> {
            batch
                .column_by_name(col)
                .and_then(|c| c.as_any().downcast_ref::<arrow_array::StringArray>())
                .map(|a| a.value(0).to_string())
        };

        // 关键：这几列都是 Utf8 且相邻，最容易被"顺序错位"写串
        assert_eq!(s("chunk_type").as_deref(), Some("table"), "chunk_type 列串位");
        assert_eq!(s("source_kind").as_deref(), Some("markdown"), "source_kind 列串位");
        assert_eq!(s("converter").as_deref(), Some("native@1"), "converter 列串位");
        assert_eq!(
            s("source_spans").as_deref(),
            Some(r#"[{"page":2,"line_start":1,"line_end":3}]"#),
            "source_spans 列串位"
        );
        assert_eq!(
            s("table_headers").as_deref(),
            Some(r#"["Postcode","Sales_Rep_Name"]"#),
            "table_headers 列串位（§4.7 / R3）"
        );
        assert_eq!(s("doc_id").as_deref(), Some("doc_roundtrip"), "doc_id 列串位");
        assert_eq!(s("version_id").as_deref(), Some("ver_roundtrip"), "version_id 列串位");

        let u = |col: &str| -> Option<u32> {
            batch
                .column_by_name(col)
                .and_then(|c| c.as_any().downcast_ref::<arrow_array::UInt32Array>())
                .map(|a| a.value(0))
        };
        assert_eq!(u("page_start"), Some(2), "page_start 列串位");
        assert_eq!(u("page_end"), Some(3), "page_end 列串位");

        // vector 列必须仍在最后且维度正确（数组顺序与 schema 对齐的最终凭据）
        let vec_col = batch.column_by_name("vector").expect("vector 列存在");
        assert_eq!(
            vec_col.len(),
            1,
            "vector 列行数不符（数组整体错位的典型症状）"
        );
    }

    /// **增量索引的组件契约**：按文档列出 chunk id、按 id 删除（只动目标块）。
    ///
    /// 索引器依赖「id 集合差 = 新增/删除的块」来做增量写入，两个方法必须语义正确，
    /// 否则会出现"删错块/漏删块"的静默数据损坏。
    #[tokio::test]
    async fn chunk_ids_can_be_listed_and_deleted_individually() {
        if crate::core::db::utils::get_local_embedding_dimension().is_err() {
            eprintln!("[skip] 本地 embedding 模型不可用，跳过 chunk id 增量测试");
            return;
        }
        let dim = crate::core::db::utils::get_local_embedding_dimension().unwrap() as usize;
        let dir = std::env::temp_dir().join("mdgo_lance_chunk_ids");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let store = LanceStore::new(&dir.to_string_lossy(), "vectors");
        store.create_table().await.expect("建表");

        let mut c1 = sample_chunk("a.md#1");
        c1.id = "a.md#1".into();
        c1.doc_name = "a.md".into();
        c1.chunk_index = 0;
        let mut c2 = sample_chunk("a.md#2");
        c2.id = "a.md#2".into();
        c2.doc_name = "a.md".into();
        c2.chunk_index = 1;
        store
            .add_chunks(&[c1, c2], &[vec![0.01f32; dim], vec![0.02f32; dim]])
            .await
            .expect("写入两块");

        let ids = store.list_chunk_ids("a.md").await.expect("列 id");
        assert_eq!(ids.len(), 2, "应列出该文档的两块");
        assert!(ids.contains("a.md#1") && ids.contains("a.md#2"));

        // 只删一块：另一块必须保留（增量索引的删除侧）
        store
            .delete_chunks_by_ids(&["a.md#1".to_string()])
            .await
            .expect("按 id 删除");
        let ids = store.list_chunk_ids("a.md").await.expect("再列 id");
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("a.md#2"), "未删除的块必须保留");

        // 空列表是 no-op（不能把整表删掉）
        store.delete_chunks_by_ids(&[]).await.expect("空删除应 no-op");
        assert_eq!(store.list_chunk_ids("a.md").await.unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **回归：旧版本创建的表必须能自愈后继续写入。**
    ///
    /// 现场错误（用户可见）：
    /// `索引当前会话失败: LanceDB 写入失败: Invalid input, field 'source_kind'
    /// does not exist in table schema`。
    /// 成因：旧版本建的 `chat_vectors` 没有任何 Plan B v2 新增列，而 `create_table`
    /// 遇到已存在的表直接返回；`add_chunks` 的 RecordBatch 含 `source_kind`，被
    /// LanceDB `validate_schema` 拒收（输入列在表里不存在即报错）。文档表有重建入口，
    /// 对话索引表没有，所以命中后**永久不可索引**。
    ///
    /// 不依赖 embedding 模型：旧表由测试按旧 schema（8 维向量）手工创建，
    /// 自愈只做可空列的元数据级演进。
    #[tokio::test]
    async fn legacy_table_is_upgraded_before_write() {
        let dim: i32 = 8;
        let dir = std::env::temp_dir().join("mdgo_lance_legacy_upgrade");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let uri = dir.to_string_lossy().to_string();

        let legacy_fields = || {
            vec![
                Field::new("id", DataType::Utf8, false),
                Field::new("text", DataType::Utf8, false),
                Field::new("doc_name", DataType::Utf8, false),
                Field::new("chunk_index", DataType::UInt32, false),
                Field::new("path_depth", DataType::UInt32, true),
                Field::new("path_json", DataType::Utf8, true),
                vector_field(dim),
            ]
        };

        let conn = lancedb::connect(&uri).execute().await.expect("连接");
        conn.create_empty_table(
            "chat_vectors",
            Arc::new(ArrowSchema::new(legacy_fields())),
        )
        .execute()
        .await
        .expect("建旧表");

        // 旧数据先落进旧表：验证自愈不丢历史行
        let legacy_batch = RecordBatch::try_new(
            Arc::new(ArrowSchema::new(legacy_fields())),
            vec![
                Arc::new(StringArray::from(vec!["chat:s1:0"])),
                Arc::new(StringArray::from(vec!["[user] 旧消息"])),
                Arc::new(StringArray::from(vec!["s1"])),
                Arc::new(UInt32Array::from(vec![0u32])),
                Arc::new(UInt32Array::from(vec![None::<u32>])),
                Arc::new(StringArray::from(vec![None::<&str>])),
                Arc::new(
                    FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                        vec![Some(vec![Some(0.5f32); dim as usize])],
                        dim,
                    ),
                ),
            ],
        )
        .expect("构造旧数据");
        conn.open_table("chat_vectors")
            .execute()
            .await
            .expect("打开旧表")
            .add(legacy_batch)
            .execute()
            .await
            .expect("写旧数据");

        // 生产入口：create_table 发现旧表 → 原地补列（改前这里直接返回，之后写入必败）
        let store = LanceStore::new(&uri, "chat_vectors");
        store.create_table().await.expect("旧表应被原地补齐，而不是报错");

        let schema = store
            .open_table()
            .await
            .expect("打开表")
            .schema()
            .await
            .expect("读 schema");
        for col in [
            "sentence_window",
            "symbol_name",
            "symbol_kind",
            "chunk_type",
            "tags",
            "source_kind",
            "converter",
            "page_start",
            "page_end",
            "source_spans",
            "table_headers",
        ] {
            assert!(
                schema.field_with_name(col).is_ok(),
                "缺失列 {col} 未被补齐"
            );
        }

        // 自愈后的写入——正是现场报错的那一步
        store
            .add_chunks(&[sample_chunk("chat:s1:1")], &[vec![0.01f32; dim as usize]])
            .await
            .expect("自愈后写入不应再报 field 'source_kind' 不存在");

        let table = store.open_table().await.expect("打开表");
        assert_eq!(
            table.count_rows(None).await.expect("行数"),
            2,
            "旧行必须保留，新行必须写入"
        );

        // 旧行的新列为 NULL（元数据级演进，不重写历史数据）
        let batches: Vec<RecordBatch> = table
            .query()
            .execute()
            .await
            .expect("查询")
            .try_collect()
            .await
            .expect("收集");
        let mut old_rows = 0;
        for batch in &batches {
            let ids = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .expect("id 列");
            let kinds = batch
                .column_by_name("source_kind")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                .expect("source_kind 列");
            for i in 0..batch.num_rows() {
                if ids.value(i) == "chat:s1:0" {
                    old_rows += 1;
                    assert!(kinds.is_null(i), "旧行的 source_kind 应为 NULL");
                }
            }
        }
        assert_eq!(old_rows, 1, "旧行应可读回");

        // 空旧表（建了表但从未写入）同样要能自愈：这是"升级后第一次索引"的形态
        conn.create_empty_table("chat_vectors_empty", Arc::new(ArrowSchema::new(legacy_fields())))
            .execute()
            .await
            .expect("建空的旧表");
        let empty_store = LanceStore::new(&uri, "chat_vectors_empty");
        empty_store
            .create_table()
            .await
            .expect("空旧表也应被原地补齐");
        let empty_schema = empty_store
            .open_table()
            .await
            .expect("打开空表")
            .schema()
            .await
            .expect("schema");
        assert!(
            empty_schema.field_with_name("source_kind").is_ok(),
            "空旧表也必须补齐 source_kind"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

// 别名，用于构建 Schema 时避免歧义
use arrow_schema::Schema as ArrowSchema;

// 导入 Stream 扩展
use futures::TryStreamExt;
