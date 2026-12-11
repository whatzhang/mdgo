# Embedding Pipeline V2 —— Code Review 与链路闭环核查

> 范围：本轮全部改动（`git diff` 15 文件 / +1221 −853）的挑剔式复核，重点为
> **检索链路**与**文档入库（trunk embedding）链路**的功能完整性与逻辑闭环。
> 结论：发现并修复 2 个真 bug + 3 个口径/一致性问题；记录 5 项已知边界。

---

## 1. 发现并已修复的问题

### P0-1 缓存键在模型初始化前计算 → 指纹失效（已修复）

- **现象**：`pipeline::embed_chunks` 先算缓存键（键含 `model_fingerprint`），
  再 `spawn_blocking` 调 `call_embedding` 触发模型初始化。
- **后果**：新进程首批键的前缀是 `uninitialized`；这些向量被写入该前缀下。
  一旦模型文件更新（同 `model_id` 不同权重），指纹本应隔离，但 `uninitialized`
  前缀恒定 → **旧向量可能被新模型错误复用**（检索语义错位且无报错）。
- **修复**：`embed_chunks` 入口先 `get_model_dir()` + `spawn_blocking(ensure_initialized)`
  再算键；初始化失败直接返回错误（不静默降级）。

### P0-2 指纹文件清单不一致 → 两个不同指纹（已修复）

- **现象**：安装期 `compute_model_fingerprint(required_files=6 个)`，运行时惰性计算
  用 `weight+meta=4 个` 文件。
- **后果**：同一模型可能得到两个指纹（是否走过下载路径决定），导致缓存键分裂。
- **修复**：统一为常量 `FINGERPRINT_FILES = [model.onnx, model.onnx_data,
  tokenizer.json, config.json]`，安装与运行时共用。

### P0-3 `dominant_type` 用 HashMap 迭代顺序破平 → chunk_type 不确定（已修复）

- **现象**：同一份基线文档连续审计，`table` 块数在 **1 / 2 / 3** 之间跳变
  （`chunks=26`、`p95=332` 均不变，仅类型标签变化）。
- **根因**：`dominant_type` 遍历 `HashMap<&str, usize>` 且只在 `count > best` 时更新；
  并列时取"先遍历到的"，而 Rust 的 `RandomState` 每进程随机 → 结果不确定。
- **影响**：`chunk_type == "table"` 才填 `table_headers` → **表头元数据随机缺失**；
  审计指标/评测结论不可复现；BM25/Lance 的 chunk_type 列值漂移。
- **修复**：并列时按**固定优先级**破平（table > code > list > quote > heading > paragraph > section），
  并加回归测试 `dominant_type_is_deterministic_on_ties`。
- **验证**：修复后连续 3 次审计均 `table=5`（03 宽表 3 + HTML 表格 1 + 笔记表格 1），完全一致。

### P1-4 审计在 async worker 里做秒级阻塞初始化（已修复）

- `audit_chunks` 直接调用 `ensure_initialized`（Session 创建 + 指纹哈希 2.3GB）。
- **修复**：改 `spawn_blocking`，避免阻塞 tokio worker。

### P1-5 精排截断语义在 Qwen3-Reranker 上错误（已随回退消除）

- Qwen3-Reranker 需保留**尾部**（答案判定位在尾部），bge cross-encoder 需保留**头部**。
- 现回退 bge：恢复 pair 编码 + `token_type_ids` 真实分段 + 头截断。

### P2-6 `vector_dim_from_schema` 死代码（已删除）

---

## 2. 本次按决策移除/回退的部分

| 项 | 决策 |
|---|---|
| Qwen3-Reranker-0.6B | **回退**为 bge-reranker-base（实测更慢更差：16s/查询、Recall 0.417 vs 0.683） |
| 维表兼容分支 | **删除**：维表以当前模型参数为准，不做 512→1024 迁移；用户手动全量重建 |
| reranker 默认开关 | 恢复 `true`（与回退一致） |

---

## 3. 已知边界（记录，不阻塞）

1. **旧维表会写入失败**：`chat_vectors` / 其他知识库的 512 维表在 1024 维模型下
   `add_chunks` 报错。按决策不兼容 → 需手动全量重建（`kb_index` 会先清表）。
2. **HTML 覆盖率口径**：`char_coverage` 以原始文件字符为分母，HTML 清洗后仅 0.28，
   属报表口径问题（应改用"清洗后正文"）。
3. **截断方向**：embedding 侧超窗时保留头部（last-token 取到的是截断点），
   对"原子超长块"语义有损；分块层 Validator 已保证常规不触发。
4. **查询缓存首个查询**：初始化前 get 用 `uninitialized` 前缀，put 用真实前缀，
   首个查询必 miss（无害，第二次起命中）。
5. **精排质量负结论未消除**：bge-reranker 在 Qwen3 向量 + 通用语料上仍弱于"不精排"
   （0.683 vs 0.817 @阈值 0.2；0.717 @0.15）。这是**模型间不匹配**，不是代码 bug。

---

## 4. 闭环核查

### 4.1 文档入库链路（入口 → 出口）

```text
文件 → scan/装载（失败记账）→ TokenBudgetValidator（448/56，硬上限=窗口-8）
     → embedding_text（最近3级标题路径 + 正文）
     → EmbeddingService: 初始化 → 缓存键(指纹) → 命中跳过 → 未命中推理
     → last-token 池化 + L2（NaN/零向量拒绝）
     → LanceDB(1024) + BM25 双写 → index_meta(stale 版本)
```

核查点：✅ 维度单一来源（config.json→1024）；✅ 缓存键含指纹；✅ 空白文档不产生空块；
✅ 截断/重切可观测；✅ 审计可量化（26 chunk / p95 332 / 覆盖率 0.987）。

### 4.2 检索链路（入口 → 出口）

```text
query → 指令模板(Instruct/Query) → 查询缓存(指纹作用域) → 向量
      → dense ∥ bm25 ∥ symbol → RRF(alpha,k) → rerank(bge,可选) → finalize → SearchHit
```

核查点：✅ 查询/文档同一模型同一指纹；✅ 指令只加查询侧；
✅ 精排可开关且失败回退 RRF；✅ 分段计时可用（benchmark）。

### 4.3 端到端验证命令

```text
cargo build --release --bin benchmark --features bench
.\target\release\benchmark.exe --kb ..\..\retrieval_eval\corpus_general \
  --queries ..\..\retrieval_eval\queries_general.jsonl \
  --expected ..\..\retrieval_eval\expected_general.jsonl --topk 10 --json out.json
.\target\release\benchmark.exe --kb ..\..\retrieval_eval\pipeline_corpus --audit-chunks --json audit.json
```

---

## 5. 复测结论（release，bge 回退后）

| 配置 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|
| bge 精排开（0.2，默认） | 0.683 | 0.700 | 0.700 | 0.300 | 977ms |
| bge 精排开（0.15） | 0.717 | 0.733 | 0.733 | 0.267 | 937ms |
| bge 精排关 | **0.817** | **0.817** | **0.813** | **0.167** | **359ms** |
| （对照）Qwen3-Reranker 0.2 | 0.417 | 0.433 | 0.433 | 0.567 | 15479ms |

- 三组 bge 指标与回退前**逐位一致** → 回退无回归；
- 入口→切分：26 chunk、p95=332、截断/重切 0、空块 0、跳过 1（空白文档，原因可见）；
- 审计确定性：修复 `dominant_type` 后连续 3 次 `table=5`，与修复前的 1/2/3 跳变形成对照。

---

## 6. 第二轮复核（Reranker 最终态：Qwen3-Reranker）

### 6.1 Qwen3-Reranker 落地核查

| 检查项 | 结果 |
|---|---|
| 模型常量 | ✅ `qwen3-reranker-0.6b` / `onnx-community/...-ONNX` / revision `9995c50e…`，权重 `onnx/model_quantized.onnx`（INT8） |
| 打分实现 | ✅ ChatML 判定输入 + `sigmoid(logit_yes − logit_no)`；保留尾部 384 token |
| 输入绑定 | ✅ 按名绑定，支持 `past_key_values.*` 零长度 KV、`position_ids=cumsum(mask)-1` |
| 越界防护 | ✅ yes/no id 在索引前校验（旧实现先索引会 panic） |
| 缓存隔离 | ✅ 分数缓存键含 `name|revision`，换模型不串分 |
| 引用一致性 | ✅ `LocalQwen3Reranker`，indexer 两处调用点 |
| 残留物 | ✅ 无 bge 分支；本地 bge 目录保留但不再被引用（可后续清理） |
| 编译 | ✅ check / debug / release 全通过 |

### 6.2 校准结果（通用语料）

| 配置 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|
| 不精排 | 0.817 | 0.817 | 0.813 | 0.167 | 371ms |
| bge（历史） | 0.683 | 0.700 | 0.700 | 0.300 | 956ms |
| **Qwen3-Reranker min=0.02 cap=10** | **0.733** | **0.733** | **0.733** | **0.267** | **5148ms** |
| Qwen3-Reranker min=0.2 cap=50 | 0.417 | 0.433 | 0.433 | 0.567 | 15479ms |

默认值已按此落库：`reranker_enabled=true`、`rerank_min_score=0.02`、`rerank_max_candidates=10`。

### 6.3 本轮新发现并修复

1. **DirectML 长序列大 batch OOM（P0，运行期暴露）**：全仓重建时 `MultiHeadAttention`
   返回 `8007000E`（内存资源不足），整库索引直接失败。根因是 0.6B FP32 + batch128 +
   长序列注意力工作区。→ 修复：`BATCH_SIZE 128→16`；新增**运行期 CPU 降级**
   （失败后切换 CPU EP 重试）+ **组级二分重试**（单条仍失败才向上报错）。
2. **精排阈值语义变化未校准（P0）**：P(yes) 与 bge sigmoid 分布不同，沿用 0.2
   造成 −31.6pp 召回 → 扫描后改 0.02。
3. **精排分数缓存跨模型串用（P0）**：键加入 `RERANKER_MODEL_NAME|REVISION`。
4. **旧维度索引检索无友好错误（P0 闭环缺口）**：`search_vectors` 增加维度守卫。
5. **`chunk_params_version` 进程内抖动（P1）**：改用 `模型名 + INFERENCE_WINDOW` 稳定串。
6. **embedding 死代码（P1）**：删除 `token_type_ids` 收集链路，pooling 注释修正。
7. **精排召回天花板（P0，本轮新发现）**：`hybrid_search_filtered` 只把精排 top-N 送回 finalize，
   `top_k>N` 时召回被钉死（cap=10：技术子集 Recall@10 0.831→0.764）。→ 修复：top-N 之后
   **按 RRF 顺序追加尾候选**，召回恢复到 0.867。
8. **精排分数替换破坏排序（P0）**：纯精排分替换 RRF 分使 MRR 掉 8pp。→ 改为
   `score=(1-α)·RRF+α·P(yes)` 融合（α=0.35），并保留 `score_rerank` 字段可观测。

### 6.4 仍未闭环（下一轮）

1. **精排效果存在语料分歧**：技术子集 Recall@10 0.867（优于纯 RRF 0.831）但 MRR 0.591（差于 0.674）；
   通用语料 0.800（差于 0.817）；**鲁棒集 0.773（优于 0.695）**——技术/鲁棒类净收益，通用短笔记略损。
2. **延迟 4.9s**：全词表 logits + batch1 的代价；桌面交互需 ≤1s，需导出优化后才能全场景默认开启。
3. **完整代际迁移未实现**：`chat_vectors` 等旧表仍无自动重建入口（`active_generation` / 原子切换缺失），
   当前只有"指纹/窗口守卫 + 维度报错"。
4. `candidate_k` 恒生效上限（pool×2 后 80/80/160/120 被 100 截断）——入口收敛时统一语义。

### 6.5 索引身份守卫（本轮新增）

`IndexMeta` 新增两个字段并接入增量守卫：

| 字段 | 用途 |
|---|---|
| `model_fingerprint` | 同一 `model_id` 但权重/导出变化时识别 stale（旧索引为空串→不误判） |
| `inference_window` | 窗口变化（512/1024/2048）意味着截断/分块语义变化，需重建 |

增量路径（`params_version_mismatch`）依次校验：分块版本 → 模型指纹 → 推理窗口，
任一不一致即跳过增量并提示全量重建，避免"换模型但没重建"把新旧向量混库。

**注意**：这只是**守卫**，不是完整代际迁移——`chat_vectors` 等表仍无自动重建入口。

### 6.6 可重建表维度自愈（chat_vectors）+ 短语集基线

**chat_vectors 维度自愈**：新增 `LanceStore::ensure_table_for_current_model()`：
表已存在但 `vector` 维度 ≠ 当前模型 → **自动 drop + 按当前维度重建**（日志告警）。
仅用于可重建表（`chat_vectors`）；文档主表 `vectors` 仍走 `kb_index` 显式清表，避免误删。
背景：换模型后 `chat_vectors` 没有全量重建入口，不处理会让对话索引永久写失败
（消息本体在 SQLite，重建只丢向量，不丢数据）。

**短语集基线**（`corpus_general` 索引，8 条查询，7 条计分）：

| 指标 | 值 |
|---|---|
| Recall@5 / @10 | 1.000 / 1.000 |
| MRR / NDCG@10 | 1.000 / 1.000 |
| Zero-hit | 0.000 |

说明：短语路（显式引号 → PhraseClause）在 Qwen3 索引上未回归；`qp007`（不存在的短语）
按约定不计分（负例由单元测试覆盖）。

**顺带修掉一个"哑"测试**：`chunk_engine` 里 `table_headers_metadata_extracted_and_not_in_embedding`
因 `#[test]` 重复/错挂，实际从未被编译执行（只剩 dead_code 警告）。已修复并复跑通过
（6/6：精排 4 项 + 分块 2 项）。

### 6.7 检索入口/出口收敛（本轮落地第一刀）

新增 `core/search/facade.rs`：

```text
SearchRequest { dir_path, query, query_vector, top_k, mode: Hybrid|Bm25 }
SearchResult  { hits, timings, bm25_path }
Indexer::search(req) -> SearchResult
```

- benchmark 的 hybrid / bm25 两条路径**全部改走门面**，不再直接调
  `hybrid_search` / `bm25_search_only_detailed`，分段计时也从出口读取（不再旁路访问 indexer）；
- 等价性验收（tech_subset、关精排）：
  Recall@10 **0.831** / MRR **0.674** / NDCG@10 **0.670** / Zero-hit **4.8%**，
  与重构前逐位一致 → 门面是纯重构、无行为漂移；
- BM25 单路经门面同样正常：Recall@10 0.627 / MRR 0.446 / Strict-hit 1.000 / 4ms；
- 剩余：Tauri 命令与 Agent 工具尚未改走门面；`Dense`/`Exact` 模式待向量层暴露
  `use_exact` 后并入同一枚举。

### 6.8 入口/出口收敛（第二轮：命令/Agent + embedding）

**检索侧（已完成）**：
- facade 扩展 `filters` + `applied_filters`，`kb_search_v2` 的分面下推语义随门面回传；
- `kb_search_hybrid`、`kb_search_v2`、Agent `kb_search` 三个调用方全部改走 `Indexer::search`；
- 等价性（tech_subset、关精排）：Recall@10 **0.831** / MRR **0.674** / Zero-hit **4.8%**，与改造前逐位一致。

**embedding 侧（已完成第一层）**：
- 文档端统一入口 `embedding::embed_documents(...) -> EmbeddedBatch { vectors, dimension, truncated }`，
  `utils::call_embedding` 退化为薄包装（6 个消费方签名不变）；
- 查询端统一入口 `utils::embed_query(...) -> QueryEmbedding { vector, from_cache }`，
  `call_embedding_query` 委托之；
- benchmark 改用 `embed_query` 并输出**查询缓存命中率**（`QCache` 行 + JSON
  `query_cache_hits/misses/hit_rate`），把"缓存效果"变成可量化指标。

**仍未闭环**：记忆/书签/星标/邮件四个消费方尚未直接使用 `EmbeddedBatch` 统计
（当前只透传 vectors）；`active_generation` 原子切换未实现。

### 6.9 消费方接入 + 评测数据卫生（Round 5）

**4 个消费方接入统一出口**：记忆 / 书签 / 星标 / 邮件改用 `call_embedding_batch`，
消费 `EmbeddedBatch.{dimension, truncated}` 并对截断打告警（不再各自静默丢弃尾部）。

**元数据备份（代际安全前置）**：`index_all` 在 `clear_inner` 之前把 `index_meta.json`
复制为 `index_meta.backup.json`，重建中断时至少有旧代元数据可核对/回滚。
实测：`corpus_general` 重建后 `index_meta.json` 含
`model_fingerprint=4d017f…`、`inference_window=1024`、版本串含模型名，备份文件存在。

**评测数据卫生（真问题）**：benchmark 的 `--json` 报告曾写进 `corpus_general/`，
被当作文档索引（26 文件/85 chunk vs 正确 9/34）。已全部移到 `retrieval_eval/reports/`，
并在干净语料上重跑（见方案 §8.9）：召回不变（0.817 关精排 / 0.800 开精排），
MRR/NDCG 略降，结论方向不变。**规范：报告不得写入被索引目录。**

### 6.10 索引代际安全迁移（Round 6）

`index_all` 现在有**重建窗口级回滚**：

```text
prepare：vectors.lance / index_meta.json / bm25  →  rename →  .mdgo/generation_backup/<new_gen>/
构建：新代照常写入
commit ：元数据落盘成功 → 删除旧代备份
失败   ：Guard::drop → 删新代残留 → 旧代 rename 回原位（日志 warn）
```

`IndexMeta` 增加 `generation` / `previous_generation` 作为审计与回滚依据。

**验证证据**：
- 单测 `generation_backup_rolls_back_on_drop`：未 commit 时三项产物全部恢复，**通过**；
- 实测两次重建：`generation=1796934682224` → 二次重建 `previous=1796934682224`，
  且 `generation_backup/` 子目录清空（commit 生效）。

**已知边界**：这是"重建窗口内可回滚"，**不是**长期双代 + 读指针原子切换；
双代会占双倍磁盘，桌面场景暂不做。至此目标里的"索引代际安全迁移"达到可交付程度，
但若产品要求"重建期间检索不中断"，仍需真正的双代读切换。

### 6.11 全量索引"内存飙升 + 向量没落库"深度排查与修复（2026-12-11）

**现象**：大屏点全量索引后内存持续飙升，且看似向量没有落库。

**实测结论（docs_corpus 68 文件 / 2720 chunk，debug 构建，外部 3s 采样）**：

| 指标 | 排查前 | 修复后 | 变化 |
|---|---|---|---|
| 推理期峰值 RSS | **8194 MB** | **4806 MB** | **−3388 MB（−41%）** |
| 批后稳态 RSS | 3794→4386 MB | 3619→4260 MB | 略降且有界 |
| 全量耗时 | 362s | 297s | **−18%** |
| 逐查询召回（42 条） | — | — | **0 差异**（分桶只加 pad 列，mask 屏蔽） |

**根因与修复（4 项）**：

1. **"没落库"是观测假象 + 崩溃可见性缺口（P0）**：
   向量其实每批都写入 LanceDB（实测 vectors.lance 15.7MB / meta 2720 条），
   但 `index_meta.json` 在索引**开始时被删、只在全部结束时写** → 整个索引期间
   仪表盘读到"未索引/0 向量"；中途被杀则永远没有 meta。
   → 修复：`IndexMeta.building` 字段 + **开始写 building=true → 每批更新计数 →
   成功结束 false**；`KbStatus.building = meta.building ∥ 进程内 reindex 标记`。
   实测运行中 meta：`building=True files=19 chunks=878 vectors=878` ✓。
   中途被杀 → meta 保留 true + 已写计数（如实反映"全量未完成"），下次全量清除。

2. **内存尖峰根因 = 唯一 shape 过多（P1）**：
   每组按组内实际 max_len 定形状 → 几百个唯一 (batch,seq) 组合 →
   推理引擎逐个走算子/图准备与缓冲池扩容（ORT-DML 尤甚）→ 推理期尖峰 8.2GB、
   且耗时被拖慢。→ 修复：**形状分桶** `max_len` 向上取整到 64
   （`SHAPE_BUCKET`/`RERANK_SHAPE_BUCKET`），唯一 shape 收敛到个位数；
   代价 ≤63 个 pad 列（mask 屏蔽，召回逐查询零差异），反而**快 18%**。
   批后稳态有界且出现过 −290MB 回收 → 证实非泄漏。

3. **配置读锁跨整个索引（P1 活性隐患）**：
   `index_all` 持 `RwLockReadGuard` 数分钟~数小时（含多个 await），
   期间设置页任何 `config_update` 都会阻塞到索引结束。
   → 修复：读一次 `clone()` 后立即释放；循环内用 `cfg_chunk_size/overlap` 局部值。

4. **Lance 碎片无整理（P1 性能债）**：
   全量 = N 次 `table.add` → N 个 fragment + N 个 manifest 版本
   （实测 docs_corpus 37 个），Lance 官方建议 ~20 次写后 optimize。
   → 修复：`LanceStore::optimize_all()`（`OptimizeAction::All` = Compact+Prune+Index），
   在建 IVF-SQ 之前调用；失败仅告警不阻断。

**顺带修复**：benchmark 进程从未安装 `log` logger → `log::info/warn`（批次 RSS、
跳过原因、截断告警）全被丢弃；已装 stdout 简易 logger（Info 级），并新增
**每批落库 RSS 日志**（`批次落库: 文件 X/Y | 累计 N chunk/M vec | RSS K MB`）
作为该段逻辑的永久观测点。

**验证**：`cargo check --all-targets` / 837 单测 / debug+release 构建通过；
分桶前后 42 条查询逐条召回完全一致。

**release 最终回归**（默认参数、含 Qwen3 精排）：

| 集 | 指标 | 修复前 | 修复后 |
|---|---|---|---|
| tech_subset（42） | Recall@5 / @10 | 0.720 / 0.867 | 0.732 / **0.867** |
| | MRR / NDCG@10 | 0.591 / 0.640 | **0.637 / 0.656** |
| | Zero-hit / avg | 0.000 / 4913ms | 0.000 / **4457ms** |
| corpus_general（30） | Recall@10 / Zero-hit | 0.800 / 0.200 | **0.817 / 0.167** |
| | MRR / NDCG@10 | 0.750 / 0.763 | 0.739 / 0.757（±1 查询噪声带内） |

→ 关键指标（Recall@10、Zero-hit）持平或改善，MRR/NDCG 在 ±1 查询噪声带内，
延迟 −9%；碎片整理与 building 生命周期在 release 实测生效
（`批次落库…RSS 2098MB`、`碎片整理完成`、`meta building=False vectors=34`）。
