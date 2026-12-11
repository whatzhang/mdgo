# Embedding Pipeline V2 —— Qwen3-Embedding-0.6B 重构设计

> **范围**：只保留 **Qwen3-Embedding-0.6B** 一个 embedding 模型——**无 BGE 回退、无灰度、
> 无双模型共存**；平台只保留 **Windows 与 macOS Apple Silicon**（Intel Mac / Linux 的
> tract-onnx 后端已删除）。项目处于开发阶段，旧方案直接推翻，一次性重建索引，不留兼容层。
>
> 规格来源：`Qwen/Qwen3-Embedding-0.6B` 的 `config.json`、`1_Pooling/config.json`、
> `tokenizer_config.json`（2026-12 经 hf-mirror 实读，见 §2）。

---

## 1. 决策摘要

| # | 决策 | 内容 |
|---|---|---|
| D1 | **唯一模型** | Qwen3-Embedding-0.6B 为唯一 embedding 模型，BGE-Small-ZH 彻底移除 |
| D2 | **模型身份集中** | 维度/窗口/pooling/指令/下载源/缓存版本集中在一个配置常量，链路不再各自硬编码 |
| D3 | **分块与窗口解耦** | chunk 预算固定默认（448/56），模型 32k 原生窗口只做截断上限，推理窗口固定 1024 |
| D4 | **入口收敛** | 检索多入口 → `SearchRequest` 门面；向量化 3 入口 → `EmbeddingService` |
| D5 | **出口结构化** | `SearchResult{hits, timings, diagnostics}` / `EmbeddedBatch{vectors, stats}` |
| D6 | **按名绑定 + 显式填充约定** | ONNX 输入按名字绑定；**右填充 + 按 mask 反向取最后有效位**；`position_ids = cumsum(mask)-1`（对左右填充都正确） |
| D7 | **一次性重建** | 换模型 = 4 张向量表 + 缓存 + chunk id 全量重建；不保留旧键、不双写 |

**保留不动**（与模型无关、已验证有效）：四阶段流水线、混合检索五层
（三路召回 → RRF → cross-encoder → finalize）、chunk id 内容哈希契约、
SQLite 批量缓存 + LanceDB 双写、`chunk_params_version` stale 提示、截断可观测机制。

---

## 2. 模型规格（已核实）

**模型**：`Qwen/Qwen3-Embedding-0.6B`（decoder-only，Qwen3-0.6B 底座，Apache-2.0）

| 项 | 值 | 影响 |
|---|---|---|
| 输出维度 | **1024**（`hidden_size`，`1_Pooling.word_embedding_dimension` 一致） | LanceDB 4 张表维度 512→1024 不兼容；按 **generation 隔离重建**（§3.6），不做原地迁移 |
| 原生窗口 | **32768**（`max_position_embeddings`） | 只做截断上限；推理窗口默认 1024，由 512/1024/2048 实测后定型（§3.4） |
| pooling | **last-token**（`1_Pooling/config.json`：`pooling_mode_lasttoken=true`，mean/cls 均为 false） | 现有 Rust 后处理写死 mean pooling，**必须改** |
| 指令模板 | `Instruct: {task}\nQuery: {query}`（文档端不加指令） | 替换 BGE 前缀，模板集中到模型配置 |
| pad token | `tokenizer_config.json`：`pad_token="<|endoftext|>"`；`config.json` **无** `pad_token_id` | 改读 tokenizer 配置，缺省回退不可依赖 0 |
| 特殊 token | bos/eos=151643，eos=`<|im_end|>` | special reserve 需覆盖 |
| tokenizer | Qwen BPE（vocab 151669） | 分块 token 计数口径变化 → chunk 边界随之变化 |
| 体积 | 0.6B → FP32 ≈ 2.2GB / FP16 ≈ 1.1GB / INT8 ≈ 0.6GB | 下载源、磁盘预算、DirectML 内存压力 |
| ONNX 源 | **`onnx-community/Qwen3-Embedding-0.6B-ONNX`**，**固定 commit revision**（不用默认分支） | 下载链沿用 HF → hf-mirror → modelscope 三级回退 |
| 版本一致性 | 每个文件登记 SHA-256 manifest，**所有镜像必须匹配同一 manifest**，不匹配拒绝安装 | 同一 `model_id` 不得对应不同权重 |
| 模型指纹 | `model_fingerprint = SHA256(model.onnx) + tokenizer.json + config.json + quant_dtype` | 写入缓存键、索引元数据、benchmark 报告 |

**落地时必须由代码在加载期校验**（不是人工核对清单，见 §3.5）：
输入/输出名称、类型、Rank、动态维度；`position_ids` 是否存在；输出是 token 级还是已池化；
pooling 只能执行一次；向量维度必须 1024；NaN/Inf/零向量即失败。

---

## 3. 六处关键改造

### 3.1 模型下载、版本固定与配置（`core/model_download.rs`）

- 常量改为 `MODEL_NAME="qwen3-embedding-0.6b"`、`MODEL_REPO="onnx-community/Qwen3-Embedding-0.6B-ONNX"`，
  **固定 commit revision**（写死 40 位 SHA，不跟随默认分支）；
- **文件清单 + SHA-256 manifest**：仓库内维护 `model_manifest.json`（文件名 → sha256、体积、dtype）；
  下载后逐文件校验，**所有镜像必须匹配同一 manifest**，不匹配拒绝安装并给出文件名；
  这解决"同一 model_id 不同用户下载到不同权重"的隐蔽风险；
- 保留 `.download_ok` 就绪标记、大文件超时（`TOTAL_TIMEOUT_LARGE`）与 HF → hf-mirror → modelscope 三级回退；
- `embedding.rs::ensure_initialized` 读取 `hidden_size` / `max_position_embeddings` 后
  **钳到推理窗口**（`INFERENCE_WINDOW`，默认 1024），`get_max_seq_len()` 返回该值——
  32k 永不进入分块与截断逻辑；
- pad_token_id 优先读 `tokenizer_config.json`（Qwen3 为 `<|endoftext|>`），其次 `config.json`，最后按模型常量；
- 计算并缓存 `model_fingerprint`（见 §5），供缓存键、索引元数据、benchmark 报告统一使用。

### 3.2 Pooling：last-token + 显式填充约定（正确性，最高优先级）

**先纠正一个设计错误**：`sum(mask) - 1` **不等价于**"最后一个有效位置"，只在右侧填充时成立：

| 填充 | attention_mask | 最后有效位 | `sum(mask)-1` |
|---|---|---|---|
| 右侧 | `[1,1,1,0,0]` | 2 | 2 ✓ |
| 左侧 | `[0,0,1,1,1]` | 4 | 2 ✗ |

Qwen3 官方示例是**左填充 + 取最后位置**。两种约定不能混用，必须显式声明：

- **本项目采用右填充**（与现有 `process_one_group` 的尾部补 pad 一致，改动最小），
  pooling 用 **`attention_mask` 从右向左查找最后一个非零位置**取值——
  **禁止** `sum(mask)-1`；随后 L2 归一化；
- 若导出物的 `position_ids` 语义要求左填充，则改左填充并取 `hidden[:, -1, :]`；
  方向由 `ModelConfig.padding_side` **单点声明**，tokenizer 侧与后处理侧共用同一来源，
  不允许各自维护；
- `position_ids = cumsum(attention_mask) - 1`（负值置 0）——该公式对左/右填充都正确，
  不写死 `0..seq_len`；
- 输出为 2D（导出图已内置 pooling）时**跳过**池化只做归一化，防双重 pooling；
- 保留形状校验与"空 token 报错、不写零向量"的防御；整行全 pad 必须报错而非产出零向量；
- 单测覆盖：右填充 / 左填充 / 动态 padding（组内长度不一）/ 单 token / 全 pad，
  断言维度 = 1024、模长 ≈ 1、且不同填充方式下同文本向量一致（±1e-5）。

### 3.3 查询指令：A/B/C 三方案对比，不预设官方示例最优

删除 `BGE_QUERY_INSTRUCTION`，指令集中在模型配置；**文档端不加指令**（非对称检索）不变。

查询端至少对比三种（同文档集、同分块、同参数，只换指令）：

| 方案 | 查询指令 | 定位 |
|---|---|---|
| A | `Given a web search query, retrieve relevant passages that answer the query` | 官方示例（Web Search 偏向） |
| B | `Given a question, retrieve relevant passages that answer the question` | 问答式检索 |
| C | 面向本地知识库的通用检索指令（中英混合，如"检索与查询相关的本地知识库段落"） | mdgo 主场景 |

- 判定看**分组指标**：技术文档 / 通用笔记 / 英文与中英混合 / 标签 / 长中文，不只看总 Recall；
- 指令模板版本写入 `instruction_version`（进缓存键与索引元数据），换模板必须失效缓存。

### 3.4 分块预算与推理窗口解耦（D3）

- `IndexerConfig::default()` 不再用 `from_model_window(get_max_seq_len())` 推导——
  否则 32k 窗口会把默认 chunk 推到 **32704 token**；
- 默认 `chunk_size=448 / chunk_overlap=56`，硬上限由
  `budget_from_config(…, inference_window)` 裁决；
- 不变式测试：`target ≤ inference_window - reserve`、`target + overlap ≤ hard`；
- `chunk_params_version` 用 `model_id + inference_window` 替代裸窗口值；
- **推理窗口不是拍脑袋值**：512 / 1024 / 2048 三档必须实测后定型（见总方案 S1.3），
  单独统计四类占比：文档端截断率、**查询端截断率**（查询同样可能超窗，
  不能因 chunk 受控就默认查询永不超限）、标题路径与指令占用 token、special token 预留。

### 3.5 输入输出契约校验 + CPU 回退分阶段（加载期 fail-fast）

现 `run_batch` 按位置传参、第三输入假定 `token_type_ids`——Qwen3 导出若第三输入是
`position_ids` 会**喂错张量**。改造为"契约驱动"：

**加载期校验（`ensure_initialized` 内，任一不满足直接失败，不等到首次检索）**

| 校验项 | 要求 |
|---|---|
| 输入名称 | 必须能被适配器映射（`input_ids` / `attention_mask` / 可选 `position_ids` / `token_type_ids`）；出现未知必填输入即失败 |
| 输入类型 | 与 ONNX Tensor 类型一致（i64） |
| 输入 Rank | 2 维 `[batch, seq]`；动态维度必须支持运行时 batch/seq |
| 输出名称 | **按名字取值**，不依赖输出下标 |
| 输出 Rank | 3 维（token 级，需自行池化）或 2 维（已池化）；其他形态拒绝 |
| Pooling | 全链路只能执行一次；2D 输出不再池化 |
| 向量维度 | 必须等于 1024，否则拒绝建表 |
| 数值 | 首条推理做 NaN/Inf/零向量检查，异常即失败 |

**CPU 回退必须分阶段**（不能用一句"失败回退 CPU"概括）：

```text
创建 Session（DirectML / CoreML）
  ├── 成功 → 使用该 EP（记录实际 EP）
  └── 失败 → 创建 CPU Session
              ├── 成功 → 使用 CPU（日志 + 状态标记 degraded）
              └── 失败 → 模型不可用（向上返回明确错误）
```

- 区分四类失败：EP 初始化失败 / Session 创建失败 / 算子级回退（ORT 内部行为，需日志确认）/
  推理运行时错误；**运行时错误不能假定 ORT 会自动整体切 CPU**，按类型定义恢复策略；
- 状态与诊断必须记录**实际使用的 EP**，而不是用户配置的 EP。

### 3.6 迁移：隔离构建 → 校验 → 原子切换（不先删旧）

换模型后 512 维索引不可复用，但**迁移不能做成"先删后建"的破坏性操作**：
模型初始化失败或索引中途崩溃时，旧索引已没了、新索引没建完，用户直接失去知识库。

**引入索引代际**：

```text
index_generation_id   本次构建的索引代（如 20261210T2140）
model_fingerprint     模型+tokenizer+配置+量化类型的哈希（见 §2/§5）
index_status          building | verified | active | retired
active_generation     index_meta.json 中指向当前可用代
migration_checkpoint  中断后可续跑的位置（文件游标 + 已完成计数）
```

**流程（旧代在新代通过校验前始终保留）**：

```text
1 备份 index_meta.json 与 schema 版本
2 校验模型文件 + ONNX 契约（§3.5）——失败即中止，旧索引完好
3 建新代向量表（vectors_<gen> / chat_vectors_<gen> / bookmark_vectors_<gen> / github_star_vectors_<gen>）
4 重建：文档索引 → 书签/星标 enrichment → 会话索引；BM25 同步重建
5 完整性检查：chunk 数、维度=1024、NaN/零向量=0、每表非空校验
6 检索回归：三套查询集跑分，与冻结基线对比（Gate 1）
7 原子切换：改 index_meta 的 active_generation（单文件rename/写 tmp 再 rename）
8 观察一个使用周期后，清理旧代与旧缓存
```

- 中断恢复：读 `migration_checkpoint` 续跑，**不清空已有新代数据**；
- `chat_vectors` 现无重建入口（`lance.rs` 注释自认）→ 本批次补统一入口 `migrate_index_generation`；
- 其他知识库目录（如 `G:\gitProject\Laws`）在 `status()` 报 stale 并展示代际状态，由用户触发迁移；
- dev 阶段可以不做双写，但**必须保留旧代直到新代 verified**——这是数据安全底线，不是灰度发布。

---

## 4. 入口 / 出口重构

### 4.1 Embedding 入口与出口

```rust
impl EmbeddingService {
    fn embed_documents(&self, texts: &[&str], prog: Progress) -> Result<EmbeddedBatch>; // 无指令
    fn embed_query(&self, text: &str) -> Result<EmbeddedBatch>;   // 加指令 + 进程缓存
    fn embed_queries(&self, texts: &[&str]) -> Result<EmbeddedBatch>; // 批量：仅 miss 推理
}

pub struct EmbeddedBatch {
    vectors: Vec<Vec<f32>>,
    stats: EmbedStats { truncated, cache_hit, cache_miss, ms_tokenize, ms_pad, ms_infer, ms_pool },
}
```

- 6 个消费方统一接入：知识库 `pipeline::embed_chunks`、会话、记忆 `memory/vector.rs`、
  书签 `bookmark/enrichment.rs`、星标 `githubstars/enrichment.rs`、邮件 `email/index.rs`；
- 全局 `OnceLock` 静态量（`HIDDEN_SIZE` / `MAX_SEQ_LEN` / `TOKENIZER_JSON` / `GLOBAL_SESSION`）
  改为模型配置 + 单一运行时结构体的字段，禁止再散落；
- **Tokenizer 职责分离**（不要合并）：`TokenizerProvider` 下分三类角色——
  `EmbeddingTokenizer`（分块/截断/向量化口径）、`ChatModelTokenizer`（对话上下文预算）、
  `RerankerTokenizer`（精排 pair 拼接）。只有**确认逐 token 一致**才允许共享底层实现；
  现状 `core/context::TokenizerBackedEstimator` 直接调用 `embedding::estimate_tokens`
  属于职责混用（对话预算用 embedding tokenizer 估算），换模型后必须解耦为独立实现；
- 查询缓存 `clear()` 接到重建/换模型路径（现无调用点，旧向量残留）。

### 4.2 检索入口与出口

```rust
pub struct SearchRequest {
    query: String,
    return_k: usize,               // 返回层（统一语义）
    candidate_k: Option<usize>,    // 候选层（原 adaptive_k，按 intent 自动）
    filters: Option<SearchFilters>,
    retrieval_mode: RetrievalMode,   // Hybrid | Dense | Bm25
    vector_search_mode: VectorSearchMode, // Ann | Exact（与检索方式正交）
    source: SearchSource,          // Ui | Agent | Ragger | Bench（只影响默认值与诊断标签）
}
pub struct SearchResult {
    hits: Vec<SearchHit>,
    timings: Option<RetrievalTimings>,   // 含 dense_embed_ms；按 source 决定是否回传
    diagnostics: Option<SearchDiagnostics>, // 仅 Bench / Debug 模式填充
}
// kb_search_hybrid / kb_search_v2 / agent kb_search / agent_query 预检索 /
// knowledge_search_all / benchmark → 统一构造 SearchRequest 委托 facade
```

- **模式两维拆分**：`retrieval_mode`（怎么召回）× `vector_search_mode`（向量用 ANN 还是暴力），
  可表达 Dense+ANN、Dense+Exact、Hybrid+ANN、Hybrid+Exact，避免把 `Exact` 混进检索方式枚举；
- **诊断信息按需开启**：常规用户检索只返回 hits（+ 可选 timings）；
  `diagnostics` 仅在 benchmark / debug 下填充，控制序列化成本与前端耦合；
- **top_k 语义统一**：命令层只暴露 `return_k`，clamp 集中在 facade
  （消灭现配置 10 / 前端 120·60 / agent 50 / v2 500 四套口径）；
- **查询向量化**只经 `EmbeddingService::embed_query`；
- **出口可观测**：timings 从"只有 benchmark 消费"升级为可回传，附按需 diagnostics；
- **ANN 对照**：`search_vectors` 暴露 `nprobes` 与 exact 开关，产出 ANN Recall@10/20/50；
  IVF-SQ 参数保持（PQ 已实测否决）。

---

## 5. 缓存与增量

- **键改为 SHA-256 结构**（持久化缓存的完整性身份不应用 FNV）：

  ```text
  cache_key = hex( SHA256(
      model_fingerprint        // sha256(model.onnx)+tokenizer+config+quant_dtype
    | tokenizer_fingerprint
    | pooling_version          // "lasttoken-v1"
    | normalization_version    // "l2-v1"
    | instruction_version      // 查询指令模板哈希
    | embedding_text_version   // 文本构造策略版本
    | input_text
  ) )
  ```

  `model_id` / `dimension` 继续入库用于观测与建表断言，但**不再作为唯一身份**；
  换镜像但权重不一致时指纹不同 → 缓存自动隔离；
- `embedding_cache.sqlite` 开 `PRAGMA journal_mode=WAL; busy_timeout=5000`
  （对齐主库 `pool.rs`），保留 500 键批量查询 + 事务回填 + 10 万条裁剪；
- 增加 hit/miss 原子计数与 `get_stats()`，进索引结果与基准报告；
- 增量三场景自动化测试：文件不变 100% 复用 / 改单 chunk 只重算该 chunk /
  改标题路径只重算受影响 chunk（现有 id 差集机制已满足，补测试防回归）；
- body/context 键拆分**不做**（复用判定仍以完整文本哈希为准）。

---

## 6. 评测与门禁

**已完成的基础设施**（本次已落地，直接用）：

| 能力 | 状态 |
|---|---|
| `benchmark --set key=value`（查询端参数覆盖，可重复，不触发重建） | ✅ 已实现 |
| `benchmark --json out.json`（机器可读报告） | ✅ 已实现 |
| `retrieval_eval/sweep_hybrid.ps1`（OFAT 参数扫描 + CSV 汇总） | ✅ 已实现 |
| 查询集：技术 42 + 鲁棒 58 + 通用 30 + 短语 8（合计 138） | ✅ 已就绪 |
| Recall@5/10/20、MRR、NDCG@5/10、Zero-hit、Latency、intent 分组、分段耗时 | ✅ 已有 |

**仍需补**：

| 能力 | 落点 | 用途 |
|---|---|---|
| `--mode dense\|exact`（`retrieval_mode` + `vector_search_mode`） | benchmark + indexer | Dense-only 语义质量、ANN 近似损失分离 |
| **Passage/Span 级标注 + chunk 映射** | `expected_*.jsonl` 增 `spans:[{doc,quote}]`；benchmark 评测时把 quote 映射到当前索引 chunk | 跨模型/跨分块可比的稳定标注（见下） |
| `embedding_benchmark.rs` 独立 bin | 冷启动/热推理(关缓存)/增量(命中 0/50/100%) | docs/s、tokens/s、p50/p95/p99、峰值内存、截断率 |
| Reranker 消融 | Dense-only / BM25-only / Hybrid 前精排 / 后精排 / 关闭精排 | 区分 embedding 收益与 reranker 收益 |
| 基线表 | `retrieval_eval/README.md` | 模型 × 文本构造二维表 |

**标注层级必须重新定义**（现有 `expected.jsonl` 只有 doc 级；`relevant_chunks` 字段空置）：
doc 级命中在新旧分块配置下都稳定，但无法反映 chunk 定位精度；chunk 级又会因换模型/换分块全部失效。
因此以 **Passage/Span（引用片段）作为跨版本稳定标注**，评测时再映射到当前代际的 chunk：

| 层级 | 用途 | 跨版本稳定性 |
|---|---|---|
| Document | 是否找到正确文档（当前基准在用） | 稳定 |
| **Passage / Span** | 是否找到正确内容范围（**新增，主判据**） | 稳定（按原文引用） |
| Chunk | 当前索引内定位精度 | 随分块/代际变化（派生） |
| Relevance Grade 0~3 | NDCG 权重 | 稳定 |

**数据集盘点（唯一口径）**：技术 42 + 鲁棒 58 + 通用 30 + 短语 8 = **138 条**；
其中短语集单独跑（`queries_phrase.jsonl`，含 1 条负例不计分）。

**三 Gate**：
- **Gate 1 语义**：Dense Recall@10/20、Hybrid NDCG@10 不低于基线，分领域无退化；
- **Gate 2 性能**：热推理吞吐与 P95 达标、截断=0、NaN=0、维度错误=0；
- **Gate 3 产品**：端到端 Recall/NDCG 不退化，BM25/RRF/rerank 行为不变。

---

## 7. 实施批次

```text
B1 模型替换（拆成 5 步，避免"一次替换 + 全量迁移"故障面过大）
   B1.1 ONNX 独立验证：固定 revision + manifest 校验 + 契约校验 + 冷启动/单条/批量推理
   B1.2 Rust ORT 适配：按名绑定、padding 方向、position_ids、last-token、CPU 回退分阶段
   B1.3 Embedding 正确性：维度/模长/NaN/左右填充一致性/同文本跨填充一致 单测
   B1.4 单知识库迁移：generation 隔离构建 → 完整性检查 →（已验证的库）原子切换
   B1.5 全消费方迁移：知识库 / 会话 / 记忆 / 书签 / 星标 / 邮件 + 其他 KB 的 stale 提示
   验收：四套集首跑记录；任何一步失败都不影响旧代索引

B2 入口/出口收敛
   EmbeddingService + SearchRequest(retrieval_mode × vector_search_mode)/SearchResult
   timings 可选回传 + diagnostics 仅 debug/bench 填充
   前置：B1 的模型版本与文本构造版本已冻结，并有一份固定基线分数
   验收：四套集分数与 B1 逐位一致（纯重构）

B3 文本构造与参数校准
   E1 tags+doc_title / E2 表格结构化 / E3 chunk target 128·256·448 / E4 指令 A/B/C
   参数：两轮——OFAT 粗筛 → 关键参数小规模组合（见总方案 §4）
   Reranker 消融：Dense-only / Hybrid-无精排 / Hybrid-精排 对比
   验收：单变量可归因；四套集同向；延迟约束内；无收益不保留

B4 推理性能
   单 Session batch 扫描（8/16/32/64）→ 再评估 Session 2/4 的内存增量
   → FP16/INT8 → 双缓冲 + 有界队列 → 记录实际 EP 与内存预算

B5 工程化
   回归一键化、报告 JSON 化、基线表二维化、CI 门槛（含平台矩阵）
```

依赖：B1 是一切前提；B2 与 B3 并行开发，但**合并前必须回到同一冻结版本基线**，
避免"入口重构 + 文本构造"两个变量同时动导致无法归因；B4 必须在模型定型（B1 过 Gate）之后。

---

## 8. 风险

| 风险 | 等级 | 缓解 |
|---|---|---|
| 0.6B 在 DirectML 上延迟/内存不可接受（参数量约为 BGE-Small 的 20+ 倍） | **高** | 先跑 embedding_benchmark 定基线；不达标 → INT8/FP16 → 仍不达标 → 降推理窗口至 512 或调 batch；**绝对门槛按硬件分列**（见总方案 Gate） |
| pooling/padding 方向与导出物约定不一致 | **高** | padding 方向单点声明 + mask 反向取位 + 左右填充一致性单测；**禁止** `sum(mask)-1` |
| 模型镜像版本不一致（同 model_id 不同权重） | **高** | 固定 commit + manifest 逐文件 SHA-256 + 指纹入缓存键/索引元数据；不匹配拒绝安装 |
| 迁移中途失败导致旧索引丢失 | **高** | generation 隔离构建 + checkpoint + 原子切换；**新代 verified 前不删旧代** |
| 分块默认随 32k 窗口暴涨（32704 token） | 高 | 推理窗口钳制 + `target ≤ inference_window - reserve` 不变式测试 |
| 4 张表 + 缓存 + chunk id 全量重建耗时 | 中 | 统一 `migrate_index_generation`；`chat_vectors` 重建入口本批次补齐 |
| tokenizer 变化导致 chunk 边界漂移、指标抖动 | 中 | Passage/Span 级标注 + 分领域评测，不用全局均值掩盖退化 |
| 消费方漏改（6 处） | 中 | B2 收敛后只剩 Service 一个改造点；编译期由薄委托兜底 |

**回滚**：不设模型回退开关。Gate 失守时回退代码提交，旧代索引仍在（未被删除），
可直接把 `active_generation` 指回旧代；新代清理放在观察期之后。
