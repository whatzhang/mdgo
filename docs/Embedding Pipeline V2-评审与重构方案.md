# Embedding Pipeline V2 —— 评审结论与整体优化方案

> 本文是 **V2 的总方案与实施步骤**：① 保留对《Embedding 优化建议》的事实核对结论（决策依据）；
> ② 把"六层面体系"落到本项目的具体动作；③ 给出分阶段步骤、参数校准矩阵与验收 Gate。
>
> 分工：**模型替换的落地细节**（下载源、pooling、指令、窗口、4 表迁移）见
> [Embedding Pipeline V2-Qwen3原生重构设计](<Embedding Pipeline V2-Qwen3原生重构设计.md>)；
> 本文只做全局编排，不重复实现级内容。
>
> 评审依据：实读 `core/embedding.rs`、`core/db/{utils,embedding_cache,query_embedding_cache,lance}.rs`、
> `core/pipeline.rs`、`core/document/chunk_engine.rs`、`core/config.rs`、`core/indexer.rs`、
> `core/search/{rrf,rerank}.rs`、`core/model_download.rs`、`src/bin/benchmark.rs`、
> `retrieval_eval/`。

---

## 0. 外部审核意见采纳记录

两份文档经一轮外部审核（P0×7 / P1×12 / 跨文档统一×11），处置如下：

| 审核意见 | 处置 | 落点 |
|---|---|---|
| P0-1 `sum(mask)-1` 在左填充下取错位置 | **采纳（我方硬错误）**：明确右填充 + mask 反向取位，禁用 `sum(mask)-1`，`position_ids=cumsum(mask)-1` | 设计 §3.2 |
| P0-2 ONNX 输入/输出契约靠推测 | **采纳**：加载期契约校验表 + fail-fast，输出按名取值，2D 输出不再池化 | 设计 §3.5 |
| P0-3 迁移"先 drop 后建"不可恢复 | **采纳**：改为 generation 隔离构建 → 完整性检查 → 原子切换，新代 verified 前不删旧代 | 设计 §3.6 |
| P0-4 Web Search 指令未必适合 mdgo | **采纳**：A/B/C 三方案对比（官方 / 问答式 / 本地知识库），分组判定 | 设计 §3.3、本文 §2.1 |
| P0-5 模型版本未固定、镜像可能不一致 | **采纳**：固定 commit + manifest 逐文件 SHA-256 + `model_fingerprint` 入缓存键/元数据/报告 | 设计 §2/§3.1/§5 |
| P0-6 标注与 chunk 边界耦合，跨模型不可比 | **采纳**：以 Passage/Span 为稳定标注层，评测时映射到当前代际 chunk | 设计 §6 |
| P0-7 性能门槛缺绝对值与硬件维度 | **采纳**：相对门槛（对基线）+ 绝对门槛（产品可接受），Windows DirectML / macOS CoreML / macOS CPU 分列 | 本文 §5 |
| P1-8 推理窗口 1024 缺实验依据 | **采纳**：512/1024/2048 × chunk 尺寸实测后定型；补文档/查询/前缀/预留四类截断统计 | 设计 §3.4、本文 §2.1 |
| P1-9 Embedding/Chat/Reranker Tokenizer 混用 | **采纳**：`TokenizerProvider` 三角色分离；现状 `context::TokenizerBackedEstimator` 调用 embedding tokenizer 属技术债，换模型时解耦 | 设计 §4.1 |
| P1-10 FNV 不适合做持久缓存身份 | **采纳**：缓存键改 SHA-256（指纹 + 版本 + 文本） | 设计 §5 |
| P1-11 Session 池可能内存放大 | **采纳**：首版默认单 Session + 有界批处理 + 有界队列，2/4 Session 仅实测有收益才保留 | 本文 §2.3 |
| P1-12 CPU 回退未区分失败阶段 | **采纳**：EP 初始化 / Session 创建 / 算子回退 / 运行时错误四类分开，记录实际 EP | 设计 §3.5 |
| P1-13 Reranker 未独立消融 | **采纳**：Dense/BM25/Hybrid 前后精排/关闭精排 五模式 | 本文 §2.6、§5 |
| P1-14 `Exact` 与检索方式混在一个枚举 | **采纳**：拆 `retrieval_mode` × `vector_search_mode` | 设计 §4.2 |
| P1-15 diagnostics 默认全量回传前端 | **采纳**：timings 可选、diagnostics 仅 debug/bench 填充 | 设计 §4.2 |
| P1-16 评测集规模与 1pp 判据在小样本下不可靠 | **采纳**：明确唯一数据集口径 138 条；判据加 Bootstrap 置信区间与重复评测；发布前扩到 300~500 | 本文 §4.4、§5 |
| P1-17 OFAT 不能覆盖参数交互 | **采纳**：两轮——OFAT 粗筛 → 关键参数小规模组合；`candidate_k` 当前无效，移出扫描矩阵 | 本文 §4.2 |
| P1-18 实施顺序冲突、B1 故障面过大 | **采纳**：B1 拆 5 步；S2/S3 并行前先冻结模型与文本构造版本 | 设计 §7、本文 §3 |
| P1-19 平台收敛是产品决策，需落到发布物 | **采纳**：补编译期守卫、安装包限制、错误提示、CI 平台矩阵、EP 产物检查 | 本文 §2.3、§5 |

**保留意见（不采纳）**：无。审核未提出需要否决的建议；仅对"P0-7 绝对门槛的具体数值"
留待实测后填入（方案给出测量口径与初始预算，不预先编造数字）。

---

## 第一部分：评审结论（决策依据）

> 以下事实核对基于 **BGE-Small-ZH 时代的代码**，其中"现状"类结论在模型替换后仍成立
> （链路结构不变），"模型相关"结论已随 D1 决策作废。

### 1.1 与代码相符、可直接采信的部分

| 建议声称 | 代码事实 | 证据 |
|---|---|---|
| 文档端不加指令、查询端加指令 | `BGE_QUERY_INSTRUCTION` 仅在查询侧拼接 | `utils.rs:395,430,463-466` |
| 动态 Padding、长度排序、批量推理 | 长度降序 → `chunks(128)` → 组内 max_len 补 pad | `embedding.rs:529-532,565-596` |
| Mean Pooling + L2 归一化 | `post_process_batch`，形状不匹配即报错、不写零向量 | `embedding.rs:346-408` |
| SQLite Embedding 缓存 | 键 `model\|dim\|FNV1a(送嵌文本)`，500 键批量 IN 查询 + 事务回填 | `embedding_cache.rs:9-11,93-166` |
| LanceDB + Cosine | `distance_type(Cosine)`，`score = 1 - distance` | `lance.rs:405-408,611-619` |
| Hybrid + RRF + Cross-Encoder | 三路召回 `tokio::join!` → `rrf_fuse` → `bge-reranker-base` sigmoid | `indexer.rs:1483-1925`、`rerank.rs` |
| Windows 全局 Session Mutex、组间串行 | `GLOBAL_SESSION: OnceLock<Mutex<Session>>`，ort 路径 `&mut session` | `embedding.rs:102,545-560` |
| 截断可观测（建议未提，实为优点） | `EMBED_TRUNCATED` 基线差分 → `truncated_chunks` | `embedding.rs:46-61,515-527` |

### 1.2 事实纠错（4 条，直接改变工作量判断）

| # | 建议声称 | 代码事实 | 对方案的影响 |
|---|---|---|---|
| 1 | 调 IVF-PQ 参数、PQ 压缩率 | 实际 **IVF-SQ**，仅 `sample_rate=128 / max_iterations=20`，无 nprobes/num_partitions 暴露；PQ 因训练超 10 分钟被弃用 | "PQ 调参"整节删除，改为**暴露 nprobes + exact 对照** |
| 2 | 表格 `table_headers` 没进 embedding_text | 元数据字段确实不额外注入（有测试保护）；但**表头行本就在表格正文里**，超长表格每片重复表头 | "表头丢失"不是缺陷，降级为可选实验 |
| 3 | 需从零建 300~500 条 Golden Dataset | 已有 `benchmark.rs`（Recall/MRR/NDCG/Zero-hit/intent 分组/分段耗时）+ 基线 v1~v5（当前 Recall@10 0.712）+ 42 条查询 | 改为**扩展现有 benchmark**；本次已加鲁棒集 58 条 |
| 4 | 书签/星标/邮件/记忆与知识库同一条链 | 是**独立并行检索链**，但共用同一模型与查询指令 | 换模型必须同时覆盖 6 个消费方，不能只改知识库 |

### 1.3 建议遗漏、但本项目必须处理（5 条）

1. **分块默认值由模型窗口推导**：`IndexerConfig::default()` 调 `from_model_window(get_max_seq_len())`；
   Qwen3 的 32768 窗口会让默认 chunk 变成 **32704 token** → 必须解耦（设计文档 D3）。
2. **Mean pooling 写死在 Rust 后处理**：Qwen3 为 decoder-only，官方 `1_Pooling` 明确
   `pooling_mode_lasttoken=true` → 换模型必须改池化，否则向量质量直接崩。
3. **查询指令硬编码**：BGE 前缀写死在 `utils.rs`，查询缓存键不含模板版本 → 换模型必须配置化。
4. **缓存与观测缺口**：`embedding_cache.sqlite` 未开 WAL、无命中率统计；查询缓存 `clear()` 无调用点；
   `RetrievalTimings` 只有 benchmark 消费，未回传前端。
5. **工程事实**：无任何量化产物；embedding 侧 EP 失败**无 CPU 回退**（rerank 有）；
   top_k 有四套默认口径（配置 10 / 前端 120·60 / v2 500 / agent 50）。

### 1.4 对建议的取舍结论

| 建议项 | 判定 |
|---|---|
| 六层面体系 | **采纳**为本文第 2 部分的目录 |
| 先评测后优化、先语义后性能、三 Gate | **采纳**，作为阶段顺序与合入门槛 |
| 模型横向评测（BGE-M3 / Qwen3-4B 等） | **作废**——模型已定为 Qwen3-Embedding-0.6B（单模型，无灰度） |
| Golden Dataset 从零建 300~500 条 | **改为**扩展现有集（现 42 + 58 鲁棒 + 30 通用 + 8 短语） |
| 表格表头专项 A/B | **降级**为可选实验（事实前提已被证伪） |
| IVF-PQ / PQ 参数调优 | **删除**（实现是 IVF-SQ，PQ 已否决） |
| Session 池 / 批量调优 / 量化 | **保留**，但排在模型定型之后（S4）；首版默认单 Session |
| 缓存键 body/context 拆分 | **不做**（复用判定仍以完整文本哈希为准，收益仅观测） |

---

## 第二部分：六层优化体系 → 本项目落点

| 层面 | 本项目现状 | 本轮动作 | 优先级 |
|---|---|---|---|
| **1 语义质量** | BGE-Small 512 维、mean pooling；查询加 BGE 指令 | 换 Qwen3（1024 维、last-token）；指令 A/B/C；窗口 512/1024/2048 实测；四套集分组验收 | **P0** |
| **2 文本构造** | `embedding_text`=最近 3 级标题路径+正文；tags 只进 BM25；表头在正文 | 注入策略可配置；E1 tags/doc_title、E2 表头结构化、E3 chunk 尺寸 A/B | P1 |
| **3 模型与推理** | 单 Session+Mutex、batch 128、DirectML、无量化、无 CPU 回退 | 按名绑定+契约校验；**首版单 Session + 有界队列**；batch/量化；EP 回退分阶段 | P2 |
| **4 缓存与增量** | 键 `model\|dim\|FNV`、无 WAL、无命中统计 | 键改 SHA-256（指纹+版本）；WAL；命中率；三场景回归 | P1 |
| **5 存储与检索** | IVF-SQ、cosine、参数半硬编码 | generation 隔离迁移、nprobes/exact、参数校准（见第 4 部分） | P1 |
| **6 评测与可观测** | benchmark 有 5 类指标；缺 dense/exact/span 级/吞吐 | 加模式拆分、Passage/Span 标注、embedding benchmark、timings 按需回传 | **P0** |

### 2.1 语义质量层

- 模型已定：**Qwen3-Embedding-0.6B**（1024 维、last-token），不做横向评测；
- 质量验收不看 MTEB，只看本项目四套集：技术 42 + 鲁棒 58 + 通用 30 + 短语 8（**合计 138**），按 intent 分组；
- 重点观测已知弱项：长中文 semantic、cross、英文/中英混合、tag（通用集哨兵）；
- **查询指令 A/B/C**（同集同参数，只换指令）：
  A 官方 Web Search 指令 / B 问答式（`Given a question, retrieve…`）/ C 本地知识库通用指令；
  不预设官方示例最优，判定看分组而非总均值；
- **推理窗口 × 分块联合实验**（窗口不是经验值）：

  | 组 | 推理窗口 | chunk target | 观察 |
  |---|---|---|---|
  | W1 | 512 | 128 / 256 | 低内存、低延迟 |
  | W2 | 1024 | 256 / 448 | 默认候选 |
  | W3 | 2048 | 448 / 768 | 长内容保留 |

  同时统计：文档端截断率、**查询端截断率**、标题路径/指令占用 token、special token 预留、
  超长表格与代码块截断；`target + overlap ≤ hard` 只是必要条件，不等于分块正确。

### 2.2 文本构造层

现状（`chunk_engine.rs`）：
- `embedding_text = 最近≤3级标题路径(按 prefix_max_tokens 裁剪，单空格连接) + "\n" + body`；
- 超长表格按行分组且每片重复表头；表头元数据 `table_headers` 不额外注入（有测试钉死）；
- `doc_title` / frontmatter `tags` **只进 BM25 的 title/tags 字段，不进 embedding**。

实验矩阵（每轮只动一个变量，四套集同跑）：

| 编号 | 实验 | 预期 | 判断依据 |
|---|---|---|---|
| E1 | 注入 `tags` + `doc_title` | 短文档/标签查询召回 ↑ | 通用集 tag 组、鲁棒集 semantic 组 |
| E2 | 表头结构化注入（`字段：值`） | 表格行语义 ↑ 或持平 | 鲁棒集表格组（6 条） |
| E3 | chunk target 128 / 256 / 448 | 找 Recall@10 与延迟的甜点 | 技术集 + 延迟 P95 |
| E4 | 查询指令 A/B/C（见 §2.1，非"官方 vs 空"） | 找到 mdgo 场景最优模板 | 四套集同向才保留 |

### 2.3 模型与推理层

- 正确性优先：ONNX 输入**按名绑定** + 加载期契约校验（名称/类型/Rank/动态维度/输出形态/维度 1024/NaN），
  不符合即初始化失败（设计 §3.5）；
- **首版默认单 Session + 有界批处理 + 有界队列**：桌面知识库场景优先稳定与可控内存；
  Session 2/4 只在实测吞吐提升明显且内存增量可接受时才保留，并设全局并发上限与内存预算；
- 性能在模型定型后按数据调：batch 8/16/32/64、FP16/INT8、分词与推理双缓冲（有界 channel + 背压）；
- EP：DirectML（Windows）/ CoreML（macOS ARM）；**回退分四阶段**（EP 初始化失败 / Session 创建失败 /
  算子回退 / 运行时错误），状态记录**实际使用的 EP**，不记录配置值；
- 平台收敛属产品决策：补安装包平台限制、初始化错误提示（不支持平台/EP 不可用）、
  CI 平台矩阵（Windows + macOS ARM 双跑），并检查 ORT 构建产物是否真的含 DirectML/CoreML；
- 明确不做：CUDA/TensorRT、自定义 rayon 线程池、多写入者 SQLite。

### 2.4 缓存与增量层

- 键升级为 **SHA-256 结构**：`model_fingerprint + tokenizer_fingerprint + pooling_version +
  normalization_version + instruction_version + embedding_text_version + input_text`
  （`model_id/dim` 只做观测与断言，不作唯一身份）；
- SQLite 开 WAL + busy_timeout，保留 500 键批量与事务回填，加 hit/miss 计数；
- 增量三场景回归：文件不变 100% 复用 / 改单 chunk 只重算该 chunk / 改标题路径只重算受影响 chunk；
- 不做：body/context 键拆分、异步多写入者。

### 2.5 存储与检索层

- 维度 512→1024：**不做"先删后建"**，按 generation 隔离构建 → 完整性检查 → 原子切换，
  新代 verified 前旧代保留（设计 §3.6）；`chat_vectors` 目前没有重建入口，本批次补齐；
- `search_vectors` 暴露 `nprobes` 与 exact 开关，固定产出 ANN Recall@10/20/50；
- IVF-SQ 参数保持现状（PQ 不复议）。

### 2.6 评测与可观测层

**已就绪**：`benchmark --set key=value`（查询端覆盖，不触发重建）、`--json` 报告、
`retrieval_eval/sweep_hybrid.ps1`（OFAT 扫描 + CSV）、四套集（42/58/30/8 = 138）、
Recall@5/10/topk、MRR、NDCG@5/10、Zero-hit、Strict-hit、intent 分组、分段耗时、索引体积。

**待补**：
- 检索方式两维拆分（`retrieval_mode` × `vector_search_mode`），支持 Dense+ANN / Dense+Exact /
  Hybrid+ANN / Hybrid+Exact 四种组合；
- **Passage/Span 级标注**（`spans:[{doc,quote}]`）：跨模型、跨分块稳定；评测时映射到当前代际 chunk，
  doc 级只作粗判、chunk 级只作定位精度；
- **Reranker 独立消融**五模式：Dense-only / BM25-only / Hybrid 前精排 / Hybrid 后精排 / 关闭精排，
  记录 Reranker 的召回保留率与 NDCG 增益——避免把 embedding 问题误判成 reranker 问题；
- `embedding_benchmark` 独立 bin（冷启动 / 热推理关缓存 / 增量 0·50·100% 命中），
  docs·s、tokens·s、p50/p95/p99、峰值内存、截断率；
- 诊断信息按需：timings 可选回传，diagnostics 仅 debug/bench 填充（控制序列化成本与前端耦合）。

---

## 第三部分：实施步骤

```text
S0 已完成（记录，勿重复做）
   · 平台收敛：删除 tract-onnx，仅 Windows + macOS ARM（lib.rs 加 compile_error 守卫）
   · benchmark: --set / --json；sweep_hybrid.ps1
   · 评测资产：鲁棒集 58 条（queries_robust / expected_robust）
   · 参数配置化：rerank_max_candidates、recall_pool_scale 进 IndexerConfig

S1 模型替换（P0，主线，拆 5 步隔离故障面）—— 细节见设计文档 §3
   S1.1 ONNX 可行性：固定 revision + manifest + 契约校验 + 冷启动/单条/批量推理（Windows/macOS 双跑）
   S1.2 Rust 适配：按名绑定、右填充 + mask 取位、position_ids=cumsum(mask)-1、last-token、EP 回退分阶段
   S1.3 正确性：维度 1024、模长≈1、NaN/Inf/零向量、左右填充一致性、窗口 512/1024/2048 实测
   S1.4 单库迁移：generation 隔离构建 → 完整性检查 → 原子切换（旧代保留）
   S1.5 全消费方：6 处调用方 + 其他 KB 的 stale/代际提示
   验收：S1 完成后冻结 model_fingerprint 与文本构造版本，产出一份固定基线分数（后续所有对比以此为准）

S2 入口/出口收敛（P0）
   EmbeddingService（documents/query/queries + EmbeddedBatch 统计）
   SearchRequest(retrieval_mode × vector_search_mode) / SearchResult（timings 可选、diagnostics 按需）
   top_k 口径统一
   前置：S1 基线已冻结
   验收：四套集分数与 S1 逐位一致（纯重构）

S3 文本构造 + 参数校准 + 精排消融（P1）
   E1~E4 指令/文本构造实验；窗口×分块联合实验结论落地
   Reranker 五模式消融
   参数：两轮——OFAT 粗筛 → 关键参数小规模组合（第 4 部分）
   验收：单变量可归因；四套集同向；延迟约束内；无收益不保留

S4 推理性能（P2，S1 过 Gate 后）
   单 Session batch 扫描 → Session 2/4 内存增量评估 → FP16/INT8 → 双缓冲 + 有界队列
   验收：相对门槛 + 绝对门槛双达标（第 5 部分），按硬件分列

S5 工程化（P2）
   回归一键化、报告 JSON 化、基线表二维化（模型 × 文本构造）、CI 平台矩阵与门槛
```

依赖：S1 → S2/S3 → S4 → S5。S2 与 S3 可并行开发，但**合并前必须回到 S1 冻结基线**，
且同一轮只允许一个变量改变（入口结构 or 文本构造/参数），否则无法归因。

> 编号对应：本文 S1~S5 与设计文档 §7 的 B1~B5 一一对应（S1.x ↔ B1.x），
> 设计文档只负责模型替换的实现顺序，本文负责全局阶段与验收。

---

## 第四部分：混合检索参数校准（专项）

### 4.1 参数清单与证据等级

| 参数 | 默认 | 消费点 | 现状判断 |
|---|---|---|---|
| `fusion_alpha` | 0.6 | RRF 向量权重（`compute_alpha` 再按 intent/长度调整：Code −0.2、Document +0.1、Outline +0.05；短查询 −0.2、长查询 +0.1） | **经验值**，从未系统扫描 |
| `rrf_k` | 60 | RRF 常数 | 行业通用值（Azure/ES/Weaviate 同值），未在本项目验证 |
| `candidate_k` | 100 | 候选池上限 | **当前恒不起作用**：自适应池 max 80 < 100 → 扫描该值无意义 |
| `recall_pool_scale` | 1.0 | intent 基准池（40/40/80/60）缩放 | 原硬编码，本次配置化；待扫描 |
| `vec_min_score` | 0.35 | 纯向量噪声阈值 | 仅精排**未激活**时生效；换模型后余弦分布变化 → 必须重标 |
| `rerank_min_score` | 0.2 | 精排 sigmoid 阈值 | 经验值 |
| `rerank_max_candidates` | 50 | 精排截断 | 历史试过 30（Recall −13.5pp）/50/60，属手工调参 |
| `bm25_msm_ratio` | 0.6 | BM25 最低命中比例 | 有动态 MSM（QueryType + n≥7 放宽）补偿 |
| `max_chunks_per_doc` | 3 | finalize 每文档 chunk 上限 | 经验值 |
| top_k | 10 | 返回数 | 四套口径不一致（见 §1.3 第 5 条），S2 统一 |

### 4.2 第一轮：OFAT 粗筛（一次一个参数）

明确移出扫描的：`candidate_k`（恒不起作用，`adaptive_k ≤ 80 < 100`）——要么先修其消费逻辑，
要么在矩阵中删除；本文删除，待 S2 统一 top_k 口径后再评估是否恢复其作用。

| 轮次 | 参数 | 候选值 | 观测 |
|---|---|---|---|
| A1 | fusion_alpha | 0.4 / 0.5 / 0.6 / 0.7 / 0.8 | Recall@10、MRR、NDCG@10 |
| A2 | rrf_k | 20 / 40 / 60 / 100 / 150 | 同上 |
| A3 | recall_pool_scale | 0.5 / 1.0 / 1.5 / 2.0 | Recall@20、延迟 P95 |
| A4 | rerank_max_candidates | 25 / 50 / 75 / 100 | Recall@10、延迟 avg |
| A5 | rerank_min_score | 0.1 / 0.15 / 0.2 / 0.25 / 0.3 | Recall@10、NDCG@10 |
| A6 | bm25_msm_ratio | 0.5 / 0.6 / 0.7 | Strict-hit、Zero-hit |
| A7 | max_chunks_per_doc | 2 / 3 / 5 | NDCG@10（文档级去重后影响有限） |
| A8 | vec_min_score | 0.2 / 0.3 / 0.35 / 0.4（**须先关精排**） | Zero-hit、噪声率 |

运行方式：

```text
cd tauri/src-tauri
cargo build --release --bin benchmark --features bench
..\..\retrieval_eval\sweep_hybrid.ps1 -Cases "base","a0.4:fusion_alpha=0.4","rrf30:rrf_k=30"
# 换集合：-QuerySet queries_robust.jsonl -ExpectedSet expected_robust.jsonl
# 通用语料护栏：-Kb ..\..\retrieval_eval\corpus_general -QuerySet queries_general.jsonl -ExpectedSet expected_general.jsonl
```

### 4.3 第二轮：关键参数小规模组合（覆盖交互）

OFAT 只能排除明显无效值，**不能覆盖交互**（已知可疑对：`fusion_alpha × rrf_k`、
`recall_pool_scale × rerank_max_candidates`、`bm25_msm_ratio × fusion_alpha`、
`chunk_size × max_chunks_per_doc`）。

- 从第一轮选出对指标影响最大的 2~3 个参数，取各 3 档做**小规模因子实验**（≤27 组）；
- 组合结果与 OFAT 最优值比较：若组合显著更优 → 采用组合值；否则保守取 OFAT 值；
- `chunk_size` 属索引侧参数，每档必须 `--reindex`，单独成轮，不与查询端参数混跑。

### 4.4 决策规则（防止过拟合小样本）

0. **先承认样本量限制**：通用集 30 条、鲁棒集 58 条，单条查询在小组内可占 10~17pp，
   因此以下阈值都以"多集同向 + 置信区间"为前提，单次 1pp 波动不构成结论；
1. 单参数改变后，**技术集与鲁棒集 Recall@10 或 NDCG@10 同向改善**，
   且中位数 ≥ +1.0pp、退化项不超过 1.0pp；
2. 关键候选（可能合入的参数组合）做 **Bootstrap 置信区间**（1000 次重采样）
   与 **≥3 次重复评测**，判据用区间下界而非单点均值；
3. 通用集作为**护栏**：semantic/navigation/keyword/tag 各组不得退化；
4. 延迟纳入判定：rerank 相关参数以 P95 ≤ 基线 1.2× 为界；
5. 无收益不保留（对齐 `FIELD_BOOSTS` 的负结果纪律），负结果与**失败案例**一并写回文档，
   不只记录平均分；
6. 发布前评测集扩到 **300~500 条**（按意图/领域/难度分层），固定语料快照与标注版本。

---

## 第五部分：验收 Gate

### 5.1 相对门槛（对冻结基线，衡量"有没有变差"）

| Gate | 指标 | 通过条件 |
|---|---|---|
| **G1 语义** | 四套集 Dense Recall@10/20、Hybrid NDCG@10、命中 Span 率 | 不低于冻结基线；分 intent 无单组 >3pp 退化 |
| **G2 工程** | 热推理吞吐、P95、截断、NaN、维度 | 吞吐 ≥ 1.0×（S4 目标 1.2×）、P95 ≤ 1.2×、截断 0、NaN 0、维度全 1024 |
| **G3 产品** | 端到端 Recall/NDCG、分段耗时、精排增益 | 不退化；BM25/RRF/rerank 行为不变；`retrieval_eval/README.md` 记录一行新基线 |

### 5.2 绝对门槛（真实产品可接受度，按硬件分列）

BGE 基线不能直接当 Qwen3 的准入线（参数量差 20+ 倍），必须同时卡绝对耗时/内存。
下表为**必须测量的口径**；"初始预算"一列在 S1.3 实测后填入，不预先编造：

| 场景 | 指标 | 初始预算（待实测校准） |
|---|---|---|
| 单条查询（缓存命中） | p50 / p95 | ≤ 前端可感知阈值（待定，建议 p95 < 300ms） |
| 单条查询（缓存未命中，含 query embedding） | p50 / p95 / p99 | 待实测 |
| 100 chunk 批量向量化 | 总耗时、docs/s | 待实测 |
| 1000 chunk 批量向量化 | 总耗时、峰值内存 | 待实测 |
| 冷启动 | 模型加载、首次推理 | 待实测（影响启动体验） |
| 增量索引 | 单文件修改后重索引耗时 | 待实测 |
| 常驻内存 | RSS 峰值 | 桌面应用预算内（建议 < 1.5GB，待验证） |

**硬件维度必须分列**：Windows DirectML / macOS CoreML / macOS CPU 回退（degraded）
三组分别记录，不混在一个基线里；每组注明模型精度（FP32/FP16/INT8）与 batch。

### 5.3 语义专项（换模型必测）

| 项 | 判据 |
|---|---|
| 向量一致性 | 同文本在不同 batch/padding 下向量 cosine ≥ 0.999 |
| 维度/归一化 | 全部 1024 维、模长 1±1e-3、NaN/Inf/零向量 = 0 |
| 指令 A/B/C | 至少一组在四套集上不劣于其他组，且技术集与通用集同向 |
| Reranker 增益 | 记录精排前后 Recall 保留率与 NDCG 增量；增益为负则考虑关精排或调阈值 |

---

## 第六部分：状态对照（防文档漂移）

| 项 | 状态 |
|---|---|
| 平台收敛（仅 Windows + macOS ARM） | ✅ 代码已改（安装包/错误提示/CI 矩阵待补） |
| benchmark `--set` / `--json` | ✅ 已实现 |
| 参数配置化（rerank 截断、召回池缩放） | ✅ 已实现 |
| 鲁棒评测集 58 条（合计 138） | ✅ 已就绪 |
| Qwen3 模型替换（下载/pooling/指令/窗口/输入绑定/契约校验） | ⬜ 待做（S1.1~S1.3） |
| generation 隔离迁移 + `chat_vectors` 重建入口 | ⬜ 待做（S1.4） |
| 模型指纹 + manifest + 缓存键 SHA-256 | ⬜ 待做（S1.2） |
| Passage/Span 级标注与映射 | ⬜ 待做（S2） |
| EmbeddingService / SearchRequest（两维模式）门面 | ⬜ 待做（S2） |
| Reranker 五模式消融 | ⬜ 待做（S3） |
| embedding benchmark（吞吐/延迟/内存） | ⬜ 待做（S3） |
| 参数扫描执行与最优值回填 | ⬜ 待做（S3） |
| 缓存 WAL / 命中率 / timings 按需回传 | ⬜ 待做（S2） |
| 绝对性能门槛实测填表 | ⬜ 待做（S1.3 → §5.2） |
