# Embedding Pipeline V2 —— 最优技术方案（执行版 v1）

> 本文是**执行方案**：把《评审与重构方案》《Qwen3 原生重构设计》的决议收敛为可执行步骤、
> 参数基线与量化验收口径。模型固定为 **Qwen3-Embedding-0.6B（FP32 ONNX，不量化）**。
>
> 文档关系：评审结论/取舍 → 《评审与重构方案》；模型适配细节 → 《Qwen3 原生重构设计》；
> **本文 = 当前正在执行的技术方案 + 参数表 + 测量协议 + 状态**。

---

## 1. 目标（可量化）

| 编号 | 目标 | 指标 | 通过条件 |
|---|---|---|---|
| G1 | 链路闭环 | 写入链路（文档→chunk→向量→索引）与检索链路（查询→向量→三路召回→RRF→精排→finalize）端到端可跑 | 四套查询集跑通，无 panic/无维度错 |
| G2 | 语义质量 | Dense/Hybrid Recall@10/20、NDCG@10、命中 Span 率 | 不低于 BGE 冻结基线；分 intent 单组退化 ≤3pp |
| G3 | 性能 | 单查询 p50/p95、100 chunk 批量、峰值内存、截断率 | 绝对门槛（§6）+ 相对不退化 |
| G4 | 数据安全 | 迁移中断不丢旧索引 | generation 隔离 + 原子切换 |
| G5 | 可量化 | 所有结论有 JSON 报告/基线表行 | 每轮实验可复现（同集、同参数、同模型指纹） |

---

## 2. 模型与身份（已固定）

| 项 | 值 |
|---|---|
| 模型 | `Qwen/Qwen3-Embedding-0.6B` → ONNX `onnx-community/Qwen3-Embedding-0.6B-ONNX` |
| revision | `c25a394dd583836952667c12f008335071b3f43d`（固定，不跟默认分支） |
| 精度 | **FP32**（第一版不量化；`model.onnx` + 外部权重 `model.onnx_data`） |
| 维度 / 池化 | 1024 / **last-token + L2**（`1_Pooling` 实测 `pooling_mode_lasttoken=true`） |
| 原生窗口 → 推理窗口 | 32768 → **1024**（分块 hard cap 与截断兜底都按 1024） |
| 查询指令 | `Instruct: {task}\nQuery: {q}`，task=官方检索指令（A/B/C 待校准） |
| 文档端 | 不加指令 |
| 指纹 | `sha256(model.onnx ⊕ model.onnx_data ⊕ tokenizer ⊕ config ⊕ revision ⊕ fp32)`，入缓存键/索引元数据/报告 |

---

## 3. 闭环结构（入口 / 出口）

```text
【写入链路 · embedding 入口】
文件 → document_stage → chunk_stage(预算裁决/embedding_text)
     → embedding_stage: EmbeddingService.embed_documents
         ├─ 缓存键 = model|dim|embcfg|fingerprint|content_hash
         ├─ 未命中 → tokenize(右填充) → 按名绑定推理 → last-token 池化 + L2
         └─ 回填缓存 → Vec<Vec<f32>> + EmbeddedBatch.stats
     → index_stage: LanceDB(1024) + BM25 双写 → index_meta{generation, fingerprint}

【检索链路 · 出口】
query → EmbeddingService.embed_query(指令 + 查询缓存)
     → hybrid_recall(dense ∥ bm25 ∥ symbol) → RRF(alpha, k)
     → rerank(sigmoid, cap) → finalize(聚簇/窗口)
     → SearchResult{hits, timings, diagnostics(按需)}
```

---

## 4. 参数基线（当前默认 → 校准目标）

| 参数 | 现值 | 校准候选 | 校准依据 |
|---|---|---|---|
| chunk target / overlap | 448 / 56（**已与窗口解耦**） | 448·256·128 / 56·32 | E3 + Recall/延迟 |
| 推理窗口 | 1024 | 512 / 1024 / 2048 | S1.3 吞吐 + 质量 |
| batch size | 128 | 8/16/32/64/128 | 吞吐峰值与内存 |
| fusion_alpha | 0.6 | 0.4~0.8 | A1 |
| rrf_k | 60 | 20/40/60/100/150 | A2 |
| recall_pool_scale | 1.0 | 0.5/1.0/1.5/2.0 | A3 |
| reranker_enabled | **true**（Qwen3-Reranker，默认开） | true/false | §8.6：关掉可回 0.817/371ms |
| rerank_max_candidates | 10 | 5/10/20 | 全词表 logits，延迟主因 |
| rerank_min_score | **0.02** | 0.02/0.05/0.1/0.2 | §8.6：P(yes) 校准 |
| bm25_msm_ratio | 0.6 | 0.5/0.6/0.7 | A6 |
| max_chunks_per_doc | 3 | 2/3/5 | A7 |
| vec_min_score | 0.35 | 0.2~0.4（关精排时） | A8 |
| top_k | 10（配置）/120/60/50（各入口） | 统一 return_k | 入口收敛 |

**校准方法**：OFAT 粗筛 → 2~3 参数小规模组合 → Bootstrap(1000) + ≥3 次重复；
判定：技术集与鲁棒集同向、中位 +1pp、退化 ≤1pp、通用集护栏、延迟 ≤1.2×。

---

## 5. 实施步骤（含代码落点）

| 步 | 内容 | 落点 | 状态 |
|---|---|---|---|
| S1.1 | 固定 revision + manifest + 指纹 | `model_download.rs` | ✅ 已改（指纹已写入 `.model_fingerprint`） |
| S1.2 | 按名绑定 + position_ids + 右填充 + last-token + 契约校验 | `embedding.rs` | ✅ 已改 |
| S1.3 | 窗口钳制 / pad token / 分块解耦 | `embedding.rs`、`config.rs` | ✅ 已改 |
| S1.4 | 缓存键升级（embcfg + fingerprint） | `embedding_cache.rs`、`query_embedding_cache.rs` | ✅ 已改 |
| S1.5 | 指令模板替换 | `db/utils.rs` | ✅ 已改 |
| S1.6 | generation 迁移入口 + chat_vectors 重建 | `indexer.rs`、`lance.rs` | ⬜ 待做 |
| S2 | Entry/Exit 收敛（EmbeddingService / SearchRequest） | `core/embedding/`、`core/search/facade.rs` | ⬜ 待做 |
| S3 | 参数校准 + 精排消融 + 文本构造实验 | benchmark + sweep | ⬜ 待做 |
| S4 | 性能（batch/session/双缓冲/回退） | `embedding.rs` | ⬜ 待做 |
| S5 | 回归一键化 + 报告 + 基线表 | `retrieval_eval/` | ⬜ 待做 |

---

## 6. 测量协议

**数据集**（唯一口径，合计 138 条）：技术 42 / 鲁棒 58 / 通用 30 / 短语 8。

**每轮记录**：
- 质量：Recall@5/10/20、MRR、NDCG@5/10、Zero-hit、Strict-hit、分 intent；
- 性能：单查询 p50/p95/p99、100/1000 chunk 批量总耗时、docs·s、tokens·s、峰值内存、截断率；
- 身份：`model_fingerprint`、`embcfg_version`、`revision`、窗口、batch、EP。

**绝对门槛（S1 实测后填实测值，不预先编造）**：
单查询 p95（命中/未命中）、冷启动耗时、1000 chunk 批量峰值内存、常驻 RSS。
**硬件分列**：Windows DirectML / macOS CoreML / macOS CPU（degraded）。

**方法学**：同一语料快照 + 同索引 + 同查询集；单变量；关键结论 Bootstrap 1000 次 +
重复 3 次；负结果与失败案例入库。

---

## 7. 风险与回滚

- 迁移：generation 隔离，新代 verified 前不删旧代；`active_generation` 原子切换 → 回指旧代即回滚；
- EP：DirectML/CoreML 失败按四阶段回退，记录实际 EP；
- 质量不达标：回退代码提交 + 旧索引仍在（未删），不改模型文件；
- 性能不达标：先降 batch / 窗口 512，再评估 INT8（本轮不做）。

---

## 8. 本轮实测结果（2026-12-10）

### 8.1 模型落地

| 项 | 实测 |
|---|---|
| 权重 | `model.onnx` 292.9MB + `model.onnx_data` 1996.5MB（FP32，共 ~2.29GB） |
| 下载源 | ModelScope 11.3MB/s 可用；hf-mirror 仅 ~237KB/s 且大文件偶发 502 → 生产下载链应把 ModelScope 放首位（已是） |
| ONNX 契约 | 输入含 `input_ids / attention_mask / position_ids / past_key_values.*`（KV cache）；**契约校验按设计先失败、后适配**：喂 `past_len=0` 的零长度 KV |
| 输出 | 3D `last_hidden_state`，按名取值 |
| 池化 | last-token（mask 反向取最后非零位）+ L2 |
| 维度 | 512 → **1024** 全链路一致 |

### 8.2 入口→切分审计（`--audit-chunks`，9 份基线文档）

```
文件        : 扫描 9 / 入库 8 / 跳过 1（空白文档，原因可见："未提取到任何内容"）
chunk 总数  : 26
token 分布  : mean=112.2 p50=69 p95=332 max=347
质量告警    : 空块=0 无embedding_text=4(非AST回退) 截断=0 重切=0
字符覆盖率  : 0.987
类型分布    : paragraph 10 / table 5 / list 4 / heading 2 / code 1（4 块无类型=纯文本回退）
```

结论：448/56 预算下 p95=332 远低于硬上限，无截断/重切；长章节样本被正确切成 2 块（183/347 token）；
宽表 22 行被切成 3 个 table 块（36/…/332）且每片带表头；空白文档在入口被拒绝并计入 skipped（不产生空块）。

> 复现性说明：`chunk_type` 的并列判定曾依赖 HashMap 迭代顺序（进程间随机），
> 导致 table 块数在 1/2/3 之间跳变（`table_headers` 随机缺失）。已改为固定优先级破平并加回归测试；
> 修复后连续 3 次审计 `table=5` 完全一致。

**已知偏差**：HTML 样本 char_coverage=0.276——HTML 清洗后正文远小于原始 HTML，覆盖率口径应改按"清洗后正文"为分母；
这是报表口径问题，不是切分问题（已记录）。

### 8.3 通用语料检索基线（`--mode hybrid`，30 查询）

| 指标 | 值 |
|---|---|
| Recall@5 / @10 | 0.683 / 0.683 |
| MRR / NDCG@5 / NDCG@10 | 0.700 / 0.700 / 0.700 |
| Zero-hit | 0.300（9/30） |
| Latency avg / p95 | 4190ms / 6132ms（debug 构建，rerank 占 1–4s/查询） |
| 索引 | BM25 47.8KB / .mdgo 448KB |

分组：semantic 0.750 / navigation 0.600 / keyword 1.000 / tag 0.500 / english 0.333 / mixed 0.667 / entity 1.000。

### 8.4 精排消融（同一索引，仅关精排）

| 配置 | Recall@10 | MRR | NDCG@10 | Zero-hit | Latency avg |
|---|---|---|---|---|---|
| reranker=true（默认，阈值 0.2） | 0.683 | 0.700 | 0.700 | 0.300 | 4190ms |
| **reranker=false** | **0.817** | **0.817** | **0.813** | **0.167** | **371ms** |

**结论（首个可量化发现）**：在 Qwen3 向量 + 该语料上，`bge-reranker-base` + 绝对阈值 0.2 是**净损失**
（Recall −13.4pp、Zero-hit +13.3pp、延迟 ×11）。这与"精排阈值/截断是历史手工调参"的判断一致。

阈值扫描（release 构建，通用语料）：

| rerank_min_score | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|
| 0.05 | 0.717 | 0.733 | 0.720 | 0.267 | 1036ms |
| 0.10 | 0.717 | 0.733 | 0.733 | 0.267 | 1115ms |
| 0.15 | 0.717 | 0.733 | 0.733 | 0.267 | 1002ms |
| 0.20（当前默认） | 0.683 | 0.700 | 0.700 | 0.300 | 1066ms |
| 关闭精排 | **0.817** | **0.817** | **0.813** | **0.167** | 371ms |

→ 降阈值只能拿回 3.4pp，**仍不及不用精排**；说明 bge-reranker-base 与该向量空间的排序不一致，
**精排模型本身需要替换**（已按此执行：换 Qwen3-Reranker-0.6B）。

**待归因（下一轮）**：navigation 类仍存在 0 命中（如"产品需求文档"），tag/english 偏低——
需区分是 intent 扩展名收窄、BM25 分词、还是 rerank 阈值所致（已排除"精排是唯一原因"：关精排后仍有 5 条零召回）。

### 8.5 本轮已闭环的入口 / 出口

```text
入口：文件 → 装载（拒绝空白并记账）→ 预算裁决（448/56，无截断）→ embedding_text（标题路径3级+正文）
出口：LanceDB 1024 维 + BM25 双写 → 查询（指令+缓存）→ 三路召回 → RRF → rerank → finalize → SearchHit
```

度量产物：审计 JSON（`pipeline_corpus/audit.json`）+ 检索 JSON
（`corpus_general/baseline_qwen3.json`、`baseline_qwen3_norerank.json`）。

### 8.6 Reranker 最终决策：采用 Qwen3-Reranker-0.6B（不回退 bge）

**决策**：精排固定为 **Qwen3-Reranker-0.6B**（`onnx-community/Qwen3-Reranker-0.6B-ONNX`，
revision `9995c50e…`，INT8 导出），默认开启：`rerank_min_score=0.02`、
`rerank_max_candidates=10`。bge 实现已移除。

**打分**：官方 ChatML 判定输入 → 末位 token `sigmoid(logit_yes − logit_no)`；
输入**保留尾部**（判定位置在尾部，与 embedding 的头部截断相反）；KV cache 喂零长度。

**实测（通用语料 30 查询，intent 分组见下）**：

| 配置 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|
| 不精排 | 0.817 | 0.817 | 0.813 | 0.167 | 371ms |
| bge-reranker，min=0.2 / cap=50 | 0.683 | 0.700 | 0.700 | 0.300 | 956ms |
| **Qwen3-Reranker，min=0.02 / cap=10** | **0.733** | **0.733** | **0.733** | **0.267** | **5148ms** |
| Qwen3-Reranker，min=0.2 / cap=50 | 0.417 | 0.433 | 0.433 | 0.567 | 15479ms |

**结论与风险**：
1. 阈值必须按 P(yes) 重新校准——沿用 bge 的 0.2 会造成 −31.6pp 召回；
2. 质量仍低于"不精排"（0.733 vs 0.817）：关键词类（布隆过滤器/费曼技巧）被精排降权，
   属**模型与语料不匹配**；
3. 延迟 5.1s 源于导出物输出全词表 logits（`[b,seq,151k]`），只能 batch=1。
   要让它真正可用，需要：① 导出 `num_logits_to_keep=1`；② 或 FP32/更优 INT8；
   ③ 或精排仅作用于 RRF top-5 并做阈值融合。
4. 保留开关：`reranker_enabled=false` 可回到 0.817/371ms 的纯 RRF 结果。
### 8.7 技术子集基线 + 参数校准（2026-12-11）

**子集**：`retrieval_eval/tech_subset` = `docs/`(67) + `tauri/src-tauri/src`(208)，
275 文件 / **9077 chunk**（截断 0 / 重切 0），覆盖全部 42 条技术查询（relevant_documents 全部命中子集）。

**基线**（关精排、`recall_pool_scale=1.0`）：

| 指标 | 值 |
|---|---|
| Recall@5 / @10 / @20 | 0.762 / 0.806 / 0.813 |
| MRR / NDCG@10 | 0.664 / 0.657 |
| Zero-hit | 0.048（2/42） |
| Latency avg / p95 | 427ms / 525ms |
| 分组 Recall@10 | semantic .750 / code .950 / cross .542 / exact 1.0 / navigation 1.0 / entity 1.0 / tag .333 |

**参数扫描（单变量，关精排）**：`fusion_alpha`(0.4~0.8)、`rrf_k`(30/100)、`bm25_msm_ratio`(0.5/0.7)、
`max_chunks_per_doc`(2/5) **均无显著收益**（±0.5pp 内）；唯一有效项：

| 参数 | Recall@10 | MRR | NDCG@10 |
|---|---|---|---|
| 基线 pool=1.0 | 0.806 | 0.664 | 0.657 |
| **pool=2.0** | **0.831** | **0.674** | **0.670** |
| pool=3.0 / pool=2.0+cap200 | 0.831 | 0.674 | 0.670（封顶，`candidate_k=100` 是实际上限） |

**精排路径修复**（本轮两个真 bug）：
1. **召回天花板**：旧实现只把精排 top-N 回传 finalize，`top_k>N` 时召回被钉死
   （cap=10 → Recall@10 0.831 掉到 0.764）。→ 修复：top-N 重排后**按 RRF 顺序追加 N 之外的候选**；
2. **排序质量**：纯精排替换分数使 MRR 掉 8pp。→ 改为**分数融合** `score=(1-α)·RRF+α·P(yes)`，α=0.35。

**最终默认参数下的指标**（精排开，cap=10、min=0、pool=2.0、α=0.35）：

| 配置 | Recall@5 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|---|
| 纯 RRF（精排关） | 0.762 | 0.806→0.831(pool×2) | 0.674 | 0.670 | 0.048 | 427ms |
| **Qwen3-Reranker 融合** | 0.720 | **0.867** | 0.591 | 0.640 | **0.000** | 4.9s |

**结论**：融合精排把**召回与零召回做到最好**（+3.6pp/+0 命中），但 MRR/NDCG 低于纯 RRF
（−8.3pp/−3.0pp），且延迟 4.9s——这是 INT8 精排排序质量与全词表 logits 导出的代价。
若产品更看重"首条命中"，`reranker_enabled=false` 仍是更优解；两者已可通过配置一键切换。

**通用语料护栏（同默认参数）**：Recall@10 0.800、MRR 0.767、NDCG@10 0.775、Zero-hit 0.200、5.0s。
对比关闭精排的 0.817/0.817/0.813/0.167：召回 −1.7pp、MRR −5.0pp → **精排融合在通用语料上不占优**，
技术语料上占优；这是两类语料的差异，需在更多真实知识库上复核后再决定最终默认。

**鲁棒集（58 条，技术子集索引）对照**：

| 配置 | Recall@5 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|---|
| 精排关 | 0.638 | 0.695 | 0.753 | 0.654 | 0.121 | 306ms |
| **精排开（默认）** | **0.730** | **0.773** | 0.752 | **0.698** | **0.069** | 4.9s |

→ 鲁棒集上精排是**净收益**（Recall +7.8pp、Zero-hit −5.2pp、NDCG +4.4pp、MRR 持平），
说明"精排只对特定语料有害"的结论需要修正：**技术/鲁棒类文档收益明确，通用短笔记语料略有损失**。
### 8.8 下一轮（按优先级）

1. release 构建复跑通用语料（debug 延迟不具参考性），确认指标一致；
2. **rerank 参数扫描**（min_score × max_candidates）→ 决定默认值；
3. 技术语料（本仓库 42 条查询）全量索引 + 基线，验证 zero-hit 归因；
4. 文本构造 E3（chunk 448/256/128）与指令 A/B/C；
5. entry/exit 收敛（EmbeddingService / SearchRequest）与 generation 迁移入口。

### 8.9 评测数据卫生修复 + 干净重跑（2026-12-11）

**发现**：多轮 benchmark 的 `--json` 输出曾写在 `corpus_general/` 内部，被索引器当作文档
一并入库（26 文件 / 85 chunk，正确应为 9 文件 / 34 chunk）。虽未改变 top-10 指标
（JSON 文本不匹配查询），但这是**评测数据污染**，已全部清理到 `retrieval_eval/reports/`。

**干净语料重跑（9 文件 / 34 chunk）**：

| 配置 | Recall@5 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg |
|---|---|---|---|---|---|---|
| 精排关 | 0.817 | 0.817 | 0.817 | 0.813 | 0.167 | 234ms |
| 精排开（默认） | 0.800 | 0.800 | 0.750 | 0.763 | 0.200 | 5.0s |

与污染版本对比：召回一致（0.817/0.800），MRR/NDCG 精排开时略降（0.767→0.750 / 0.775→0.763），
说明旧数字里的 JSON 文档只是噪声、不改变结论方向。

**规范**：此后 benchmark 报告统一输出到 `retrieval_eval/reports/`，**禁止写入被索引的语料目录**。

### 8.10 索引代际安全迁移（实现 + 验证）

**机制**：`index_all` 在清库前把旧代产物（`vectors.lance` / `index_meta.json` / `bm25`）
**同卷 rename** 到 `.mdgo/generation_backup/<new_gen>/`，由 `IndexGenerationGuard` 持有：

- 新代构建 + 元数据落盘成功后 `commit()` → 删除旧代备份；
- 中途任何 `?` 提前返回 → `Drop` 自动回滚（删新代残留、把旧代 rename 回原位）；
- `IndexMeta` 新增 `generation` / `previous_generation`，作为代际审计与回滚依据。

**验证（corpus_general）**：

| 场景 | 结果 |
|---|---|
| 单测（未 commit → Drop） | 旧代 `vectors.lance` / `bm25` / `index_meta.json` 全部恢复 ✅ |
| 首次重建成功 | `generation=1796934682224`、备份子目录已清空 ✅ |
| 二次重建 | `previous=1796934682224`、备份子目录清空 ✅ |

**边界（诚实说明）**：这是"**重建窗口内可回滚**"，不是"新旧代长期共存 + 读指针原子切换"。
长期双代会占双倍磁盘，桌面场景暂不做；换模型的一次性重建风险已由该窗口 + 指纹守卫覆盖。
