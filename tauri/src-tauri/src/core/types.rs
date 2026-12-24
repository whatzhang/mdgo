use serde::{Deserialize, Serialize};

/// 文件类型计数（用于文档类型分布）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTypeCount {
    pub file_type: String,
    pub count: u32,
    pub percentage: f32,
}

/// 按底层索引类型（`source_kind`）汇总的文件/切片统计。
///
/// 与旧 `FileTypeCount` 的展示分类不同，这里直接使用索引管线与 LanceDB chunk
/// 共用的 `source_kind`（markdown / pdf / office / epub / code / data / text）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IndexTypeKindStat {
    pub source_kind: String,
    pub file_count: u32,
    pub chunk_count: u32,
    pub file_percentage: f32,
    pub chunk_percentage: f32,
}

/// 知识库「核心数据类型」统计（来自文件清单 + 当前索引类型注册表）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IndexTypeStats {
    pub total_files: u32,
    pub total_chunks: u32,
    pub kinds: Vec<IndexTypeKindStat>,
}

/// 索引分段耗时（全量索引可观测性；单位毫秒）。
///
/// 目标：把"全量索引为什么慢"从猜测变成可读数字——prepare(转换+分块+分词/hash)、
/// embed(推理)、write(Lance+BM25) 三段在流水线里是**重叠**的，因此三者之和会大于
/// `total_ms`；它们各自表示该阶段的"占用墙钟时间"，用于判断瓶颈归属。
#[derive(Debug, Default, Clone, Serialize)]
pub struct IndexTimings {
    /// 扫描目录 + 过滤
    pub scan_ms: u64,
    /// 转换 + 分块 + chunk 身份（CPU 生产者线程占用时间）
    pub prepare_ms: u64,
    /// 向量化（GPU 推理线程占用时间，含分词与缓存读写）
    pub embed_ms: u64,
    /// 落库（LanceDB + BM25）
    pub write_ms: u64,
    /// 收尾后台任务：Lance 碎片整理（0 = 未在本次调用内执行）
    #[serde(default)]
    pub optimize_ms: u64,
    /// 收尾后台任务：IVF 向量索引（0 = 未在本次调用内执行）
    #[serde(default)]
    pub ivf_ms: u64,
    /// 全过程墙钟时间（从进入 index_all 到返回）
    pub total_ms: u64,
    /// 实际向量化的 chunk 数
    pub chunks: u32,
}

/// **文件清单条目**（对账式全量的最小单元）。
///
/// 记录「这个文件在库里的身份」：内容哈希（判断是否变化）、大小（诊断）、
/// 该文件实际写入的 chunk 数（用于库级计数与增量 delta）、文件类型（类型分布）、
/// 是否整体未入库（转换失败/空内容等）。
///
/// 语义约束：`chunks == 0` 且 `skipped == false` 表示"文件可读但无可索引内容"；
/// `skipped == true` 表示"整体未入库（有 SkipReason）"，二者在 UI 上分开呈现。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// 文件内容哈希（SHA-256 十六进制）：判断"是否变化"的唯一依据
    pub hash: String,
    /// 文件字节大小（诊断/审计用；不参与变化判定）
    #[serde(default)]
    pub size: u64,
    /// 该文件在库中的 chunk 数（0 = 未入库/无内容）
    #[serde(default)]
    pub chunks: u32,
    /// 文件类型（`filekind::category` 的展示名；类型分布图消费）
    #[serde(default)]
    pub file_type: String,
    /// 是否整文件未入库（与 `IndexMeta.skipped_files` 对应）
    #[serde(default)]
    pub skipped: bool,
    /// 未入库原因码（`SkipReason::code()`；非 skipped 为空串）。
    ///
    /// 用途：对账时区分"**可重试**的瞬时失败"与"**确定性**失败"。
    /// `io`（文件被占用/权限/盘符抖动）在下一次全量必须重试——否则一次瞬时
    /// 锁定会让文件永远缺在索引里；`encrypted`/`needs_ocr` 这类确定性失败则
    /// 直接信任结论，不在每次全量里重复跑昂贵的转换。
    #[serde(default)]
    pub skip_code: String,
}

/// **文件清单**（`.mdgo/lancedb/file_manifest.json` 侧文件）。
///
/// 为什么不放进 `IndexMeta`：meta 每批都要重写（进度可见性），而清单规模随文件数
/// 线性增长（万级文件≈MB 级 JSON），放一起会把"每批一次原子写"放大成 MB 级写放大。
///
/// 同时携带**身份快照**：任何一项与当前配置不一致，全量索引就**不允许**对账
/// （必须走强制重建），从而保证"跳过未变化文件"永远不会跳过不该跳的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileManifest {
    /// 清单格式版本（字段语义变化时递增；不匹配 → 强制重建）
    pub version: u32,
    /// 与 `IndexMeta.generation` 对应：代际变化 → 清单失效
    #[serde(default)]
    pub generation: String,
    /// 分块参数版本快照（`IndexerConfig::chunk_params_version()`）
    #[serde(default)]
    pub chunk_params_version: String,
    /// embedding 模型指纹快照
    #[serde(default)]
    pub model_fingerprint: String,
    /// 推理窗口快照
    #[serde(default)]
    pub inference_window: usize,
    /// 各 source_kind 的转换器快照
    #[serde(default)]
    pub kind_converters: std::collections::BTreeMap<String, String>,
    /// rel_path → 文件条目
    #[serde(default)]
    pub files: std::collections::BTreeMap<String, FileEntry>,
}

/// 文件清单格式版本
pub const FILE_MANIFEST_VERSION: u32 = 1;

impl Default for FileManifest {
    fn default() -> Self {
        Self {
            version: FILE_MANIFEST_VERSION,
            generation: String::new(),
            chunk_params_version: String::new(),
            model_fingerprint: String::new(),
            inference_window: 0,
            kind_converters: std::collections::BTreeMap::new(),
            files: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct KbIndexResult {
    pub file_count: u32,
    pub chunk_count: u32,
    pub vector_count: u32,
    pub indexed_at: u64,
    /// 显式降级截断的 chunk 数（P0-1 可观测性；健康态应为 0）
    #[serde(default)]
    pub truncated_chunks: u32,
    /// 超限后被重切的 chunk 数（P0-1 可观测性）
    #[serde(default)]
    pub resplit_chunks: u32,
    /// **整文件未入库**清单（Plan B v2 §5.3 / §7.2 F9）：路径 + 原因（+ 需 OCR 的页号）
    #[serde(default)]
    pub skipped_files: Vec<crate::core::pipeline::SkippedFile>,
    /// **部分索引**清单（§5.3：与 `skipped_files` 语义不同，必须分开显示）：
    /// 文件进了库，但有页被跳过（Q8）——路径 + 被跳过页号 + 页级诊断
    #[serde(default)]
    pub partial_files: Vec<crate::core::pipeline::PartialFile>,
    /// 分段耗时（全量索引；其它索引入口为默认 0）
    #[serde(default)]
    pub timings: IndexTimings,
    /// **对账式全量**：内容未变化而被整条跳过的文件数
    #[serde(default)]
    pub reused_files: u32,
    /// **对账式全量**：本次真正重建（新增或内容变化）的文件数
    #[serde(default)]
    pub rebuilt_files: u32,
    /// **对账式全量**：本次从索引中移除（磁盘已删除）的文件数
    #[serde(default)]
    pub removed_files: u32,
}

#[derive(Debug, Serialize)]
pub struct KbStatus {
    pub file_count: u32,
    pub chunk_count: u32,
    pub vector_count: u32,
    pub indexed_at: u64,
    pub status: String,
    /// 分块参数已变更但索引未重建（P0-4 配置版本化；true 时前端提示重建）
    #[serde(default)]
    pub stale: bool,
    /// **按文件类型**的过期集合（Plan B v2 / Phase 0C）。
    ///
    /// 取值如 `["pdf"]` / `["office","pdf"]`；空表示各类型转换器均与注册表一致。
    /// `stale` 仍表示"任意类型过期"（`stale == !stale_kinds.is_empty() || 参数版本不一致`），
    /// 保持旧前端兼容；新前端可据此只重建受影响类型。
    #[serde(default)]
    pub stale_kinds: Vec<String>,
    /// **整文件未入库**清单（Plan B v2 §5.3 / §7.2 F9，持久化于 `IndexMeta`）。
    /// 让用户在仪表盘随时看到「哪个文件没进库 + 为什么」，而不是只能看索引当次的日志。
    #[serde(default)]
    pub skipped_files: Vec<crate::core::pipeline::SkippedFile>,
    /// **部分索引**清单（§5.3）：文件进了库但有页被跳过（含页号）。
    #[serde(default)]
    pub partial_files: Vec<crate::core::pipeline::PartialFile>,
    /// 全量索引进行中/未完成（见 `IndexMeta.building`；含进程内实时状态）。
    #[serde(default)]
    pub building: bool,
    /// **收尾后台任务进行中**（Lance 碎片整理 + IVF 向量索引）。
    ///
    /// 语义与 `building` 刻意区分：此时索引**已写完且可检索**（`building=false`），
    /// 后台只是在做"检索更快"的整理；UI 应提示"整理中，可正常使用"而不是"未完成"。
    #[serde(default)]
    pub maintaining: bool,
    /// 最近一次索引失败原因（为空表示最近一次执行未失败或尚无记录）
    #[serde(default)]
    pub last_error: String,
    /// 最近一次索引失败时间（毫秒）
    #[serde(default)]
    pub last_error_at: u64,
    /// 最近一次索引尝试时间（毫秒）
    #[serde(default)]
    pub last_attempt_at: u64,
}

/// 索引元数据（持久化到 JSON）
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct IndexMeta {
    pub file_count: u32,
    pub chunk_count: u32,
    pub vector_count: u32,
    pub indexed_at: u64,
    /// 已索引文件的类型分布（由 index_all/index_file 写入，chart 消费）
    #[serde(default)]
    pub type_distribution: Vec<FileTypeCount>,
    /// 分块参数版本（P0-4）：由 `IndexerConfig::chunk_params_version()` 写入；
    /// 旧索引（无该字段）反序列化为空串 → 视为 stale
    #[serde(default)]
    pub chunk_params_version: String,
    /// **embedding 模型指纹**（权重+tokenizer+config+revision 的哈希）。
    ///
    /// 用途：同一 `model_id` 但权重不同（换镜像/换导出）时，status() 能识别 stale；
    /// 旧索引无该字段 → 反序列化为空串，按"未知"处理（不因此误判为最新）。
    #[serde(default)]
    pub model_fingerprint: String,
    /// 建索引时的推理窗口（token）。与指纹一起构成"向量身份"，
    /// 窗口变化意味着截断/分块语义变化，应提示重建。
    #[serde(default)]
    pub inference_window: usize,
    /// **索引代际 id**（全量重建生成，如时间戳）。用于代际安全迁移与审计。
    #[serde(default)]
    pub generation: String,
    /// 上一代 id（重建成功后记录；便于回滚/对比）
    #[serde(default)]
    pub previous_generation: String,
    /// **全量索引是否正在进行/未完成**。
    ///
    /// 落库可见性修复：旧实现只在全量结束时写一次 index_meta（开始时还先删掉它），
    /// 于是整个索引期间仪表盘读到"未索引/0 向量"，即使向量已按批落库——
    /// 用户看到的正是"内存飙升但向量没进库"。现在开始时写 true、每批更新计数、
    /// 成功结束写 false；进程中途被杀 → 保留 true（如实反映"全量未完成"）。
    #[serde(default)]
    pub building: bool,
    /// **每个 source_kind 实际使用的转换器**（Phase 0C）：`{"pdf": "pdf-inspector@1.19.0", ...}`。
    ///
    /// 作为 `stale_kinds` 判定的**快照**（避免每次 status 都全表扫 LanceDB）；
    /// 由索引写入路径维护，`kb_reindex_kinds` 会同步刷新对应键。
    #[serde(default)]
    pub kind_converters: std::collections::BTreeMap<String, String>,
    /// **整文件未入库**清单（§5.3 / §7.2 F9）：按 `rel_path` 去重维护。
    #[serde(default)]
    pub skipped_files: Vec<crate::core::pipeline::SkippedFile>,
    /// **部分索引**清单（§5.3）：按 `rel_path` 去重维护，含被跳过页号。
    #[serde(default)]
    pub partial_files: Vec<crate::core::pipeline::PartialFile>,
    /// 最近一次索引失败原因（空串表示无失败）；由索引命令失败路径写入，成功时清空
    #[serde(default)]
    pub last_error: String,
    /// 最近一次索引失败时间（毫秒）
    #[serde(default)]
    pub last_error_at: u64,
    /// 最近一次索引尝试时间（毫秒）
    #[serde(default)]
    pub last_attempt_at: u64,
}

/// 嵌入模型信息（动态获取，非硬编码）
#[derive(Debug, Serialize)]
pub struct KbEmbeddingInfo {
    pub model_name: String,
    pub dimension: u32,
    pub status: String,
    /// 模型 max_position_embeddings（P0-1：前端据此约束 chunk_size 上限）
    #[serde(default)]
    pub max_position_embeddings: u32,
    /// 最近一次加载/初始化失败原因（正常或下载中为空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Reranker（精排）模型信息与运行状态（知识库「模型信息」卡片消费）。
#[derive(Debug, Serialize)]
pub struct KbRerankerInfo {
    pub model_name: String,
    /// 设置中的精排开关是否开启
    pub enabled: bool,
    /// 模型文件是否已完整下载，可按需离线加载
    pub cached: bool,
    /// 当前进程内是否持有已加载的 ONNX 会话（空闲卸载后为 false）
    pub loaded: bool,
    /// 后台是否正在下载模型
    pub downloading: bool,
    /// 最近一次下载/初始化失败原因（无失败为空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// cross-encoder 输入窗口（token）
    pub max_length: u32,
}

/// 检索链路分阶段耗时（A2：Latency 分阶段计时；benchmark 消费，定位瓶颈）。
#[derive(Debug, Default, Clone, Serialize)]
pub struct RetrievalTimings {
    /// 查询理解（intent 路由 + 符号提取 + Filter 构造）
    pub planner_ms: u64,
    /// 向量路召回
    pub dense_ms: u64,
    /// BM25 路召回
    pub bm25_ms: u64,
    /// 符号路召回
    pub symbol_ms: u64,
    /// RRF 融合
    pub rrf_ms: u64,
    /// cross-encoder 精排（未启用为 0）
    pub rerank_ms: u64,
    /// 聚簇 + 上下文扩展
    pub finalize_ms: u64,
    /// 全链路
    pub total_ms: u64,
}
