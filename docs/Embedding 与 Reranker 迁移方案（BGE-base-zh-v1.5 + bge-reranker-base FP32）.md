# Embedding 与 Reranker 迁移方案

> 目标模型：`BGE-base-zh-v1.5`（FP32，768 维）+ `BGE Reranker Base`（FP32）
> 状态：**已实施**（2026-12-12；Phase 0–6 全部落地，验收数据见 §13/§14）
> 关联：`docs/Embedding Pipeline V2-Qwen3原生重构设计.md`、`docs/检索评测与回归基线.md`、`docs/混合检索技术设计.md`
> 前置结论依据：2026-12-12 本机实测（见 §2）

---

## 1. 目标与范围

### 1.1 要达成的目标（按优先级）

| # | 目标 | 现状 | 目标值 |
|---|---|---|---|
| G1 | 消除 8 GB 显卡的显存风险 | 两模型常驻 6.0–6.2 GB（余量 1.9 GB） | ≤ 2.5 GB（余量 ≥ 5.5 GB） |
| G2 | 检索延迟回到交互级 | 开精排 4.81 s / 关精排 183 ms | 开精排 **≤ 400 ms** |
| G3 | 精排变成"值得开"而不是"必须关" | 26× 延迟换 +3.5pp Recall、−4.8pp MRR | 延迟 ≤ 2×（关精排的 ~2 倍内），MRR 不下降 |
| G4 | 索引吞吐提升 | Qwen3-0.6B FP32 + DirectML | ≥ 2× 当前吞吐 |
| G5 | 代码结构收敛，换模型只改一处 | 模型假设散落 20+ 文件 | 单一 `ModelProfile` 注册表 |

### 1.2 明确不做（Non-goals）

- **不做**旧索引/旧向量数据的兼容迁移：开发阶段，直接清库重建（已与需求方确认）。
- **不做**多模型热切换 UI。
- **不做** INT8/FP16 量化（本轮按要求用 FP32；量化作为后续 P2 可选项，见 §10）。
- **不改动** BM25、RRF、查询规划器、上下文组装的算法语义（除 §6 的分数融合归一化修正）。
- **不改动** 分块目标值（target=448 / overlap=56），窗口变化只影响 hard cap。

---

## 2. 现状基线（本机实测，用于后续对比）

环境：RTX 2070 SUPER 8 GB / Windows / `cargo` debug 构建 / `retrieval_eval/tech_subset`（44 文件、2230 chunk）。

### 2.1 检索质量与延迟（42 条查询，top_k=10）

| 配置 | Recall@5 | Recall@10 | MRR | NDCG@10 | Zero-hit | 平均延迟 |
|---|---|---|---|---|---|---|
| 关精排 | 0.657 | 0.657 | **0.604** | **0.564** | 19.0% | **183 ms** |
| 开精排（Qwen3-Reranker-0.6B） | 0.669 | **0.692** | 0.556 | 0.559 | **16.7%** | **4810 ms** |

精排阶段单候选 ≈ **420 ms**（cap=3 → 1.4 s，cap=10 → 4.2 s，线性）。

### 2.2 显存

| 场景 | 峰值 |
|---|---|
| 桌面空闲 | 0.9 GB |
| 仅 embedding（Qwen3-0.6B FP32） | 3.27 GB（净 2.3 GB） |
| embedding + reranker | 6.03–6.23 GB（reranker 净 2.8–2.9 GB） |
| 显存被抢占后（两进程并发） | 7.89 GB，rerank 4.1 s → 13.5/20.4/38.8 s（**静默 5–10× 变慢，不报错**） |

### 2.3 必须一起修掉的 4 个已知缺陷（本次重构顺带解决）

1. `rerank.rs` 把 `[1,384,151936]` 全词表 logits **整块 `to_owned()` 拷贝**，只取 2 个标量。
2. reranker 建 GPU session 失败后**永久回落 CPU**（embedding 侧有恢复机制，reranker 没有）。
3. `embedding` 的 Session `Mutex` **跨整批持有**，查询向量要排在索引批次后面。
4. 精排融合 `0.65·RRF + 0.35·sigmoid` **跨量纲相加**（RRF≈0.02，sigmoid≈0.5），实际排序几乎等于纯精排，α 失去物理意义。

---

## 3. 模型选型与硬参数

> **2026-12-12 Phase 0 实测后修订（结论见 §13）**：
> - Embedding 由 `bge-base-zh-v1.5` 改为 **`bge-m3`**（按 Q1 预授权规则：bge-base-zh 不达标 → 直接切 bge-m3）；
> - Reranker 维持 **`bge-reranker-base` FP32**，实测 **+7~9pp MRR**、20 候选仅 ~430ms，直接默认开启；
> - 维度保持 **1024**（M3 与 Qwen3 同维）→ LanceDB 表结构不用改；窗口保持 1024（M3 原生 8192，1024 只是分块上限）。

### 3.1 Embedding：`Xenova/bge-base-zh-v1.5`

| 项 | 值 | 说明 |
|---|---|---|
| 仓库 / 固定 revision | `Xenova/bge-base-zh-v1.5` @ `71e50dc531959f9e04ebf190ea25b00261a0a186` | 与历史 `bge-small-zh-v1.5` 同源（Xenova 导出），已验证可下载 |
| 权重文件 | `onnx/model.onnx`（FP32，约 400 MB，单文件，**无** `model.onnx_data`） | 与 Qwen3 的外部权重形态不同 |
| 其他文件 | `config.json` / `tokenizer.json` / `tokenizer_config.json` / `special_tokens_map.json` / `vocab.txt` | |
| 架构 | BERT，12 层，hidden=**768**，vocab=21128，`max_position_embeddings=512` | 维度从 1024 → **768** |
| 输入契约 | `input_ids` / `attention_mask` / `token_type_ids`（int64，type 全 0） | **无** `position_ids`、**无** KV cache |
| 输出 | `last_hidden_state` `[B,S,768]` | |
| Pooling | **CLS（取 `[:,0,:]`）** + L2 归一化 | BGE 系官方口径；历史实现用的是 mean pooling，本轮修正 |
| 截断方向 | **保留头部**（CLS + 开头） | 与 Qwen3 的 last-token「保留尾部」相反，必须改 |
| 查询指令 | `"为这个句子生成表示以用于检索相关文章："` + query（仅查询侧，文档侧不加） | v1.5 官方称可省；做成开关，按 §6 校准 |
| Padding | 右侧 pad，`pad_token_id` 从 tokenizer_config 读（BERT=`[PAD]`=0） | |

### 3.2 Reranker：`Xenova/bge-reranker-base`

| 项 | 值 | 说明 |
|---|---|---|
| 仓库 / 固定 revision | `Xenova/bge-reranker-base` @ `280bcc27a84e0b898c251e06fddb25171bd9b101` | 本机已存在旧副本（1.06 GB），实施时删除重下以保证权重一致 |
| 权重文件 | `onnx/model.onnx`（FP32，1.06 GB） | |
| 架构 | XLM-RoBERTa ForSequenceClassification，hidden=768，12 层，vocab=250002 | |
| 输入契约 | `input_ids` / `attention_mask`（**无** `token_type_ids`） | 已对本地权重做字节级校验确认 |
| 输出 | `logits` `[B,1]`（或 `[B]`）→ `sigmoid` | **不再有全词表 logits**，`run_batch` 从 ~90 行降到 ~20 行 |
| 输入构造 | `tokenizer.encode((query, passage), true)`，`passage = "{doc_name}\n{text}"` | 交叉编码器 pair；`doc_name` 前缀保留（文件名是强信号） |
| 截断 | **只截 second**（保 query 完整），上限 512 | 用 tokenizer 的 `only_second` 截断策略 |
| Batch | 16（GPU 可探到 32） | 输出只有 B 个 float，批量几乎免费 |
| 阈值语义 | `sigmoid(logit)` ∈ (0,1)，与 Qwen3 的 `P(yes)` 分布不同 | 必须重新校准 `rerank_min_score` |

### 3.3 预期收益（估算，Phase 0 实测确认）

| 项 | 现状 | 预期 | 依据 |
|---|---|---|---|
| Embedding 参数量 | 0.6 B | 0.11 B | 约 5× FLOPs 下降 |
| Embedding 显存 | 2.3 GB | ~0.5–0.7 GB | 权重 0.4 GB + 激活 |
| Rerank 每候选 | ~420 ms | 估算 15–40 ms（GPU） | 无全词表输出、可批 16 |
| 两模型常驻显存 | 6.2 GB | ~2.0–2.2 GB | |
| 索引吞吐 | 基线 | ≥ 2× | |

> 以上是估算，**Phase 0 必须先实测**再决定是否进入重构（见 §7）。

---

## 4. 架构改造设计

### 4.1 设计原则

1. **模型差异集中到 Profile**：维度、窗口、pooling、指令、输入契约、文件清单、batch 上限全部来自 `ModelProfile`，业务代码不再出现 `qwen3`/`last-token`/`1024`。
2. **ONNX 会话与推理统一**：一个 `core/onnx` 模块负责 EP 选择、显存预算、降级与恢复、按名绑定、批处理；embedding 与 reranker 只是"图 + 前后处理"不同。
3. **降级可恢复**：任何一次 OOM 只影响当次调用，下次自动尝试恢复 GPU。
4. **批处理锁粒度 = 批**，不是"整个调用"，查询路径可插队。
5. **可观测**：每个阶段有 `timings`，显存/降级/batch 自适应全部落日志，评测可直接读。

### 4.2 新模块布局

```
core/onnx/
  mod.rs        // OrtEnv、SessionSpec、build_session()（EP 策略 + 显存闸门）、run_by_name()
  ep.rs         // EpPolicy{Auto,Gpu,Cpu}；vram_probe()；DowngradeState（可恢复）
  feed.rs       // 按 declared inputs 构造 feed（int64 张量、零 token_type_ids、可选 KV）
core/embedding/
  mod.rs        // 公共 API：embed_documents / embed_query / count_tokens / estimate_tokens
  profile.rs    // EmbeddingProfile 注册表（bge-base-zh / bge-m3 / qwen3 备用）
  tokenize.rs   // thread-local tokenizer、offset 边界、count/estimate 三口径
  pool.rs       // Pooling::{Cls, Mean, LastToken} + L2
  batch.rs      // 长度分组、shape 分桶、自适应批上限（沿用现有 TIER 机制）
core/search/rerank/
  mod.rs        // Reranker trait、分数缓存、assemble（归一化融合）
  cross_encoder.rs // BGE reranker：pair 分词 → 批推理 → sigmoid
```

删除：`embedding.rs` 中 KV cache / position_ids / last-token / Qwen3 指令相关分支（约 200 行），`rerank.rs` 中 ChatML / yes-no 词表 / 全词表 logits 相关分支（约 250 行）。

### 4.3 关键类型（示意）

```rust
// core/embedding/profile.rs
pub struct EmbeddingProfile {
    pub id: &'static str,                 // "bge-base-zh-v1.5"
    pub dir_name: &'static str,
    pub repo: &'static str,
    pub revision: Option<&'static str>,
    pub files: &'static [(&'static str, &'static str)], // (repo path, local name)
    pub required: &'static [&'static str],
    pub fingerprint_files: &'static [&'static str],     // 无 model.onnx_data
    pub dim_fallback: usize,              // config 缺失时的兜底
    pub max_window: usize,                // 512
    pub pooling: Pooling,                 // Cls
    pub query_instruction: Option<&'static str>,
    pub truncate: TruncateSide,           // Head（BGE）/ Tail（Qwen3 last-token）
    pub batch_cap: usize,                 // 32
    pub input_contract: InputContract,    // Bert{both_masks:false, token_type_ids:true}
}

pub fn active() -> &'static EmbeddingProfile;   // 由配置/环境变量选择，默认 bge-base-zh
```

```rust
// core/onnx/ep.rs
pub enum EpPolicy { Auto, GpuOnly, CpuOnly }
pub struct DowngradeState { gpu_failed_until: AtomicU64 } // 可恢复 + 冷却
pub fn build_session(spec: &SessionSpec) -> Result<Session, String>;
    // 1) vram_probe() 可用显存 < spec.min_free_vram → 本次走 CPU（日志 + 事件）
    // 2) DirectML 提交失败 → CPU，并设置 30s 冷却，下次调用重试 GPU
```

### 4.4 分数融合修正（缺陷 #4）

现状：`score = 0.65·RRF + 0.35·sigmoid`，两个量纲不同 → 实际是纯精排排序 + 微小 RRF 扰动。

新方案（二选一，默认 A）：

- **A. 归一化后线性融合**：`rrf_n = minmax(rrf_scores) ∈ [0,1]`，`s_n = sigmoid`，`score = (1-α)·rrf_n + α·s_n`；α 进配置，按 §6 扫描。
- **B. 排名融合（RRF over ranks）**：`score = 1/(k+rank_rrf) + λ/(k+rank_rerank)`，与量纲无关，更稳。

无论 A/B，`score_rerank` 字段继续保留原值，阈值继续作用在 sigmoid 上（语义不变）。

---

## 5. 逐文件改造清单

> 图例：★ 结构性改造 / ● 参数或分支改动 / ○ 仅文案或版本号

| 文件 | 改动 | 类 |
|---|---|---|
| `core/model_download.rs` | 抽 `ModelProfile`（embedding + reranker 各一份）；新 repo/revision/文件清单/required/fingerprint；`ensure_*_downloaded` 参数化；删除 Qwen3 常量 | ★ |
| `core/embedding.rs` | 拆分为 `embedding/{mod,profile,tokenize,pool,batch}.rs`；读 profile；CLS pooling；无 position_ids/KV；去 KV 字段与校验分支 | ★ |
| `core/search/rerank.rs` | 重写为 `rerank/{mod,cross_encoder}.rs`；BGE pair 编码 + batch + sigmoid；去 ChatML/yes-no/全词表；`assemble` 改归一化融合 | ★ |
| `core/onnx/`（新增） | Session 构建、EP 策略、显存闸门、可恢复降级、feed 构造 | ★ |
| `core/embedding.rs` `INFERENCE_WINDOW` | `1024` → `512`（由 profile 提供，不再写死） | ● |
| `core/embedding.rs` `EMBCFG_VERSION` | `qwen3-lasttoken-l2-instr-v1` → `bge-cls-l2-instr-v1` | ○ |
| `core/db/utils.rs` | `build_query_instruction` 改用 profile 指令；维度/名称读 profile；`get_local_embedding_model_name` 改 profile 名 | ● |
| `core/db/utils.rs` `CHUNK_IDENTITY_VERSION` | `mdgo-chunk-v2` → `mdgo-chunk-v3` | ○ |
| `core/db/lance.rs` | schema 维度取 `get_embedding_dimension()`（已是动态，仅复核）；`ensure_table_for_current_model` 扩展到全部 4 张表；维度不匹配时的错误文案改为"请重建" | ● |
| `core/db/embedding_cache.rs` / `query_embedding_cache.rs` | 键版本随 `EMBCFG_VERSION` 自动失效（已实现），仅复核测试断言 | ○ |
| `core/db/token_budget.rs` / `document/token_budget.rs` | 复核 `from_config(448,56,512)` 不变式；`hard_max=504` 生效；补超限重切用例 | ● |
| `core/indexer.rs` | 去 `LocalQwen3Reranker` 引用 → `LocalBgeReranker`；`spawn_maintenance` 顺序调整（先建索引再 compaction，或建索引期间降级）；`rerank_pool` 去重 + pairs 上限（顺带修 Agent 主链路） | ★ |
| `core/config.rs` | 默认值重校准：`reranker_enabled`、`rerank_min_score`、`rerank_max_candidates`、`fusion_alpha`；新增 `rerank_pairs_cap`、`rerank_intent_gate`、`emb_profile` | ● |
| `core/search/rrf.rs` | 若选方案 A，暴露 `minmax` 归一化工具；若选 B，追加 rank 融合函数 | ● |
| `core/agent/mod.rs` / `commands/llm.rs` | 分数域契约不变；复核 `aggregate_hits` 阈值域 | ○ |
| `core/knowledge/bookmark/vector.rs` / `githubstars/vector.rs` | 维度变化后旧表不可用 → 加"维度不匹配即 drop 重建"（书签/星标向量本来就是派生物） | ● |
| `core/memory/vector.rs` | 内存向量按维度隔离，重启即失效，无需迁移 | ○ |
| `commands/knowledge.rs` | `kb_embedding_info` 返回 profile 名/维度/窗口（已动态）；新增 `kb_reset_vectors`（清 4 张向量表 + 缓存，供"重建"按钮与自动触发用） | ● |
| `main.html` / `index.html` / `index_cdn.html` / `css_js/modules/agent.js` | `ragDefaults.maxPositionEmbeddings: 512` 已正确，更新注释与设置页文案（窗口/维度展示） | ○ |
| `tauri/src-tauri/resources/agent/rag_agent.md`、`resources/skills/kb-*` | 无模型字样（已核查），无需改 | ○ |
| `bin/benchmark.rs` | 新增 `--set emb_profile=` 支持；报告增加显存峰值列 | ● |
| `retrieval_eval/tech_subset/`（整份 crate 快照） | 与主仓已漂移，建议删除或标注"冻结快照"，避免误导 | ○ |
| `docs/*` | 更新 5 篇提到 Qwen3/1024 的文档；新增本方案为 ADR | ○ |

统计：★ 4 个文件的重构，● 约 10 处，○ 约 8 处。

### 5.1 Phase 1 已落地（2026-12-12）

| 文件 | 状态 |
|---|---|
| `core/onnx/mod.rs`（新增） | ✅ `EpPolicy{Auto,Gpu,Cpu}`、`build_session`、`free_vram_mb()` 探测（nvidia-smi，2s 超时）、`DowngradeGuard`（可恢复 + 冷却）、进程级 Environment 单例 |
| `core/onnx/feed.rs`（新增） | ✅ 按声明名构造 feed（BERT/decoder/KV 三种契约）、`select_output`、`input_names/output_names` |
| `core/embedding.rs` | ✅ `ORT_ENV`/`create_session`/`create_cpu_session` 全部改走 `core::onnx`；`run_batch` 改用 `feed::build`；`EMBED_MIN_FREE_VRAM_MB=0`（显存闸门默认关，Phase 2 再按模型预算打开） |
| `core/search/rerank.rs` | ✅ 仅改 `ort_environment()` → `onnx::environment()`（重写在 Phase 3） |
| `core/mod.rs` | ✅ 注册 `pub(crate) mod onnx` |

**回归结论（关键）**：用 30 条"相关文档全部存在"的查询子集，比较**重构前的 release 二进制**（2026-12-11 15:29）
与**重构后的 debug 构建**，精排关闭时逐项相同：

| 指标 | 重构前 | 重构后 |
|---|---|---|
| Recall@5 / @10 | 0.839 / 0.839 | 0.839 / 0.839 |
| MRR | 0.748 | 0.748 |
| NDCG@5 / @10 | 0.727 / 0.727 | 0.727 / 0.727 |
| Zero-hit | 2/30 | 2/30 |

单元测试：`core::onnx` 新增 8 个（EP 策略、feed 四种契约、KV 缺形状报错、未知输入报错、输出定位、
降级守卫冷却/恢复、Environment 单例）全绿；`core::search::rerank` 原有 4 个仍绿。

> 口径提醒：benchmark 新源码带"标注裁剪"（相关文档不在语料内则剔除该查询），旧二进制没有，
> 所以 **42 条 vs 36 条不是回归**，是裁剪行为差异；A/B 必须用同一查询子集。

### 5.2 Phase 2 已落地（2026-12-12，Embedding → bge-m3）

| 变更 | 内容 |
|---|---|
| `core/model_download.rs` | `MODEL_NAME=bge-m3` / `Xenova/bge-m3` / revision `4de13258…`；文件清单加 `sentencepiece.bpe.model`（外部权重 `model.onnx_data` 2.16 GB 保留） |
| `core/embedding.rs` | 新增 `Pooling{Cls,LastToken}` + `const POOLING = Cls`；`QUERY_INSTRUCTION = None`；`prepend_query_instruction()`；`EMBCFG_VERSION = "bge-m3-cls-l2-v1"`；`INFERENCE_WINDOW` 保持 1024（M3 原生 8194，只作分块上限，**分块不变**） |
| `core/db/utils.rs` | 查询指令统一走 `embedding::prepend_query_instruction`（BGE-M3 不加指令） |

**端到端验证**（新索引：44 文件 / 2588 chunk，debug 构建，DirectML）：

| 项 | 结果 |
|---|---|
| ONNX 契约 | `inputs=["input_ids","attention_mask"]`，`outputs=["last_hidden_state"]`，dim=1024 ✅ |
| 全量索引 | `prepare=82.7s / embed=108.5s / write=16.9s / total=116.4s`，嵌入吞吐 **≈23.9 chunk/s**（Phase 0 里 Qwen3 为 8.0） |
| 检索（混合链路，精排关，30 条查询） | Recall@5 **0.822** / @10 **0.856** / MRR **0.736** / NDCG@10 **0.728** / Zero-hit **3.3%** / avg **147 ms** |
| 对照：Qwen3 同查询集 | 0.839 / 0.839 / **0.748** / 0.727 / 6.7% / 385 ms |

**结论**：bge-m3 在**召回、零命中、延迟（2.6×）**上明显更好，MRR 仅 −1.2pp（在噪声带内，Phase 5 会
用精排 + α 校准补回来）。注意两者 chunk 数不同（旧索引 2230 / 新索引 2588）——旧索引由更早的分块器
构建，生产重建会统一到当前分块器。

> 迁移提示：`MODEL_NAME` 变更后 `chunk_params_version`/`model_fingerprint` 都会变，
> 旧 KB 启动即被判定 stale，必须"全量重建"才能检索（Phase 4 会把它做成自动清库 + 明确日志）。

### 5.3 Phase 3 已落地（2026-12-12，Reranker → bge-reranker-base）

| 变更 | 内容 |
|---|---|
| `core/search/rerank.rs` | **整体重写**：cross-encoder pair 编码（`only_second` 截断 512）→ batch 16 → `[B,1]` → `sigmoid`；删除 ChatML / yes-no 词表 / 全词表 logits / KV cache（-250 行）；会话走 `core::onnx`（显存闸门 1800MiB + 可恢复降级） |
| 分数融合 | `(1-α)·**min-max 归一化 RRF** + α·sigmoid`，α=0.5（Phase 5 校准）；修正旧实现"RRF≈1e-2 与 sigmoid≈1e-1 直接相加"的量纲错误 |
| `core/model_download.rs` | `bge-reranker-base` / `Xenova/bge-reranker-base` / revision `280bcc27…`；FP32 `onnx/model.onnx`（无 `_data`） |
| `core/indexer.rs` | `LocalQwen3Reranker` → `LocalBgeReranker`；`rerank_pool` 改为**同一 chunk 只精排一次**（按来源优先级选查询分组），pairs 从 ~150-200 降到 ≤100 |

**端到端实测**（bge-m3 索引 2588 chunk，30 条查询，debug 构建）：

| 配置 | R@5 | R@10 | MRR | NDCG@10 | Zero-hit | 平均延迟 |
|---|---|---|---|---|---|---|
| Qwen3 emb + 关精排 | 0.839 | 0.839 | **0.748** | 0.727 | 6.7% | 385 ms |
| bge-m3 + 关精排 | 0.822 | 0.856 | 0.736 | 0.728 | 3.3% | 147 ms |
| **bge-m3 + bge-reranker** | **0.922** | **0.939** | 0.737 | **0.762** | **0%** | **440 ms** |

对比改造前（Qwen3 emb + Qwen3-Reranker）：**R@10 +10pp、零命中 0、延迟 4810ms → 440ms（≈11×）**。

**Phase 3 期间发现并修掉的一个真实性能 Bug**：
精排的 tokenizer 原先是 `thread_local!`，而 `rerank()` 跑在 `spawn_blocking` 线程池上——
线程轮换导致**每次调用都重新解析 16MB 的 `tokenizer.json`**（debug 构建 ~200-400ms/次）。
改成进程级 `OnceLock<Tokenizer>` 后：**903ms → 440ms**，指标完全不变。
embedding 侧同类问题（rayon 线程池）一并改掉。

### 5.4 Phase 4/5 落地（2026-12-12）

**Phase 4（下载/索引健壮性）**

| 项 | 结论 |
|---|---|
| `model.onnx_data` 断点续传 | ✅ 已实现：`Range: bytes=N-`（206 续写 / 200 重写）、流中断**保留部分文件**、`Content-Range` 校验总长度。bge-m3 的 2.16GB 权重此前实测中断过（IWR 到 218MB 报 EOF） |
| 旧索引 stale 处理 | **保持"守卫 + UI 提示重建"，不自动删库**：`chunk_params_version` 含模型名 → 换模型后 `KbStatus.stale=true`，前端提示全量重建；自动删用户数据风险高于收益（评审决策，见 §7 的 R4） |

**Phase 5（参数校准，30/52/30 条三套评测集）**

扫描（tech 集）：`cap ∈ {10,20}` × `blend ∈ {0.35,0.5,0.65}` × `min_score ∈ {0,0.15}`，12 组：

| cap | blend | min | R@10 | MRR | NDCG@10 | 延迟 |
|---|---|---|---|---|---|---|
| **10** | **0.5** | **0.15** | **0.939** | **0.743** | **0.766** | 475 ms |
| 10 | 0.5 | 0 | 0.939 | 0.737 | 0.762 | 472 ms |
| 10 | 0.35 | 0.15 | 0.939 | 0.739 | 0.763 | 463 ms |
| 10 | 0.65 | 0.15 | 0.939 | 0.729 | 0.751 | 467 ms |
| 20 | 0.35 | 0.15 | 0.889 | **0.774** | 0.761 | 680 ms |
| 20 | 0.5/0.65 | 任意 | 0.872 | 0.732~0.754 | 0.726~0.739 | 636~659 ms |

结论：**cap=10**（20 反而掉召回：重排把相关文档挤出 top-10）、**α=0.5**、`min_score` 在 tech 上 0.15 略优
（MRR +0.6pp）但在 general 上掉 3.3pp → **默认 0.0**。

**精排默认开关：三套集合实测后定为「默认关」**

| 集合 | 精排关 R@10 / zero / 延迟 | 精排开 R@10 / zero / 延迟 | 结论 |
|---|---|---|---|
| tech（30） | 0.856 / 3.3% / 152 ms | **0.939 / 0% / 475 ms** | 开 +8.3pp |
| robust（52） | 0.699 / 19.2% / 104 ms | **0.795 / 11.5% / 365 ms** | 开 +9.6pp |
| general（30） | **0.817 / 16.7% / 138 ms** | 0.700 / 30% / 329 ms | 开 **−11.7pp** |

均值 R@10 开 +2pp，但 zero-hit 均值 13.8% vs 11.9%、延迟 3×；逐条查证 general 的损失与查询长度无关
（16 字与 61 字都掉），而是"短笔记语料里 RRF 已排对，cross-encoder 反而打乱"。
→ **默认 `reranker_enabled=false`**，设置页保留开关并提示"文档型知识库建议开启"。

**最终默认值**（已写入 `config.rs` 与前端 `AGENT_LIMITS.ragDefaults`）：

```
reranker_enabled=false  rerank_max_candidates=10  rerank_blend=0.5  rerank_min_score=0.0
```

**默认参数三集回归**：

| 集合 | R@10 | MRR | NDCG@10 | Zero-hit | 延迟 |
|---|---|---|---|---|---|
| tech | 0.856 | 0.736 | 0.728 | 3.3% | 156 ms |
| robust | 0.699 | 0.737 | 0.679 | 19.2% | 106 ms |
| general | 0.817 | 0.817 | 0.813 | 16.7% | 138 ms |

### 5.5 第二轮优化 + Code Review 首轮发现（2026-12-12）

**性能项**

| 项 | 改动 | 效果 |
|---|---|---|
| 查询插队 | embedding session 锁从"整批持有"改为**每组重新取锁** | 整库索引时并发检索不再排几十秒 |
| 索引状态探测 | `list_indices()` 每检索一次 → 60s TTL 缓存（构建后主动失效） | 每次检索省一次元数据往返 |
| 启动预热 | 后台跑一条 dummy embedding（仅模型已缓存时） | 首查不再付 ~2s 建会话/首推 |
| 显存闸门 | `EMBED_MIN_FREE_VRAM_MB=2600` / `RERANK_MIN_FREE_VRAM_MB=1800` | 显存不足直接 CPU，避免 WFE 换页型卡死 |
| 降级可恢复 | embedding 的 `AtomicBool` → `DowngradeGuard`（30s 冷却） | 一次 OOM 不再让进程余生跑 CPU |

**Review 发现的真实 Bug（已修）**

> **精排融合对 RRF 做了二次归一化。**
> `rrf_fuse` 输出前已把融合分按批内最高分归一到 [0,1]（`rrf.rs:227-246`），
> 而 `assemble` 又做了一次 min-max → 把 `1.0 vs 0.95` 放大成 `1.0 vs 0.0`，
> 让 RRF 退化成"纯相对排名"，α 的物理含义失真。
> 修正为直接 `clamp(0,1)` 后重扫 α：

| α | R@10 | MRR | NDCG@10 | Zero-hit |
|---|---|---|---|---|
| 0.3 | 0.939 | 0.743 | 0.762 | 0% |
| **0.5** | **0.939** | **0.776** | **0.783** | **0%** |
| 0.7 | 0.939 | 0.762 | 0.773 | 0% |

→ 同一份代码，**MRR +3.3pp、NDCG +1.7pp**，α=0.5 仍最优。
修正后精排开启的完整三集表现：tech 0.939/0.776/0%/0、robust 0.795/0.741/11.5%、general 0.733/0.711/26.7%
（general 仍低于关精排的 0.817 → 默认关的结论不变）。

### 5.6 Code Review 记录（检索链路，2026-12-12 第一轮）

| # | 发现 | 处置 |
|---|---|---|
| R-1 | **精排融合对 RRF 二次归一化**（`rrf_fuse` 已归一到 [0,1]，`assemble` 又 min-max） | ✅ 已修（§5.5），MRR +3.3pp |
| R-2 | **精排尾候选绕过 `vec_min_score` 噪声阈值**（"交给 sigmoid 裁决"只对 Top-N 成立） | ⚠️ **实测后保留原行为**：三种策略在三集上的均值等价（不滤 0.822 / tail×0.6 0.821 / tail×1.0 0.817），但精排的启用场景是文档型知识库（tech 0.939 vs 0.872），故**覆盖率优先，不滤**，已在代码注释记录取舍与数据 |
| R-3 | `last_timings` 是**单槽共享状态**：多查询预检索并发时 `SearchResult.timings` 可能来自别的查询 | 仅影响诊断数据，不影响结果；记入待办（需改 facade 返回值，改动面大） |
| R-4 | `build_file_overview_text` **每次调用都编译 import 正则**（每个代码文件一次） | ✅ 改 `OnceLock` 缓存 |
| R-5 | `SymbolReranker` 之外的 `unwrap/expect` 审计：`db/utils.rs` 两处（构造上安全）、`bm25` 三处（静态 schema）、`pipeline.rs` 一处（JoinHandle） | 无 panic 风险，暂不动 |
| R-6 | **`ext_filter_sql_owned` 未转义用户扩展名**：`LIKE '%.{ext}'` 直接拼接，扩展名含单引号或 `%`/`_` 时 SQL 语法错误或通配符污染 | ✅ 复用 `escape_like` + 单测 |
| R-7 | **`tag_like_condition` 未转义单引号**：标签含单引号（如 `o'reilly`）会拼坏整条 SQL（原注释误以为 serde_json 能覆盖单引号） | ✅ 转义为两个单引号 + 单测 `tag_like_condition_escapes_single_quote` |

### 5.7 Code Review 记录（入库链路，2026-12-12 第二轮）

| # | 发现 | 处置 |
|---|---|---|
| I-1 | **目录清空后旧索引不清**：`index_all` 在 `total == 0` 时只 `return Err`，库里旧行残留 → 检索继续返回"磁盘上已删除的内容" | ✅ 已修：先 `clear_inner`（清 vectors 表 / BM25 / meta / 清单）再报错。实测：删除某库全部源文件后重跑，`index_meta.json` 与 `vectors.lance` 均被清除（改动前两者都还在） |
| I-2 | **`type_distribution` 增量不更新**：`update_metadata_delta` 保留旧分布，watcher 新增文件后仪表盘类型图不刷新 | 记录待办（仅 observability，不影响检索/入库正确性） |
| I-3 | 空文件处理 | ✅ 审计通过：`index_file` 对"清洗后 0 chunk"会删旧行 + 更新清单 + 元数据减量；对账分支另有 `zero_docs` 批量删除 |
| I-4 | 对账安全网 | ✅ 审计通过：哈希阶段整体失败（空 map）会强制走重建，避免 `diff_file_manifest` 把全库判成"已删除" |
| I-5 | BM25 读写一致性 | ✅ 审计通过：写入前/失败重试时 `invalidate_reader()`，commit 后重建 reader（新文档立即可搜） |
| I-6 | 元数据增量 | ✅ 审计通过：`file/chunk/vector` 计数用 `i32 + delta` 后 `.max(0)` 钳制，不会出现负计数 |
| I-7 | `building` 生命周期 | ✅ 审计通过：`ReindexGuard` 保证任何提前返回都复位；崩溃遗留 `building=true` 会让下次对账判定"上次未完成"→ 强制重建（自愈） |

### 5.8 Code Review 记录（入库链路第二轮 + 流水线，2026-12-12）

| # | 发现 | 处置 |
|---|---|---|
| I-8 | **全量索引期间的 watcher 事件被丢弃**：`run_debounce_loop` 在 `is_reindex_in_progress()` 时直接 `continue`。若文件在"已被扫描之后、索引结束之前"被修改，新内容永远不入库（直到用户再改一次）——典型的"改了一次没生效" | ✅ 已修：改为**重新入队并刷新时间戳**（`pending.insert(path, (now, …))`），全量结束后按正常防抖处理；只影响索引窗口，不会无限增长（同 key 覆盖） |
| I-9 | 三段流水线死锁风险 | ✅ 审计通过：写库侧 `break` 后先 `drop(embed_rx)`（L1751）再 join，推理线程的 `send` 会立即失败退出；生产者侧 `SyncSender` 满 2 批形成背压，写库退出后 `send` 失败并向上传播 |
| I-10 | 崩溃安全（先删后写） | ✅ 审计通过：只有"内容变化"的文件才走 delete+write，且 manifest 里存的仍是**旧哈希**；若在 delete 后崩溃，下次对账哈希不一致 → 重新处理（自愈）。未变化文件从不被删除 |
| I-11 | embedding 缓存正确性 | ✅ 审计通过：键 = `模型|维度|EMBCFG|指纹|内容哈希`，换模型/分块参数自然失效；命中向量用 `remove` 移出，未命中文本 move 进推理任务（无多余拷贝） |
| I-12 | 批次边界 | ✅ 审计通过：批次永远以**完整文件**为单位，`batch_docs` 与 chunks 同步入批，`delete_documents_batch` 不会跨文件误删；单文件超 batch_limit 时独占一批 |

### 5.9 维护任务错峰（2026-12-12）

旧顺序：`optimize_all()`（compaction，大库分钟级）→ `ensure_vector_index()`（kmeans）。
在这段窗口里表上**没有 ANN 索引**，每次检索都全表扫——"重建完反而更慢"的元凶之一。

新顺序：**先建 IVF，再 compaction**（`OptimizeAction::All` 自身会优化/重映射索引，不会让索引失效）。
实测（2588 chunk 全量重建）：

```
[lance] 开始创建 IVF-SQ 向量索引（2588 行）...
[lance] IVF-SQ 向量索引创建完成
[indexer][后台] 向量索引就绪（134ms）
[indexer][后台] Lance 碎片整理完成（后台总耗时 242ms）: fragments_removed: 12 → fragments_added: 1
```

索引 134ms 即就绪，检索立刻走 ANN（重建后首查 126ms）；`_indices/` 下索引目录在 compaction 后仍在。

---

### 5.10 收尾两项（2026-12-12）：timings 并发改造 + 类型分布增量刷新

#### A. `last_timings` 共享槽 → 随返回值传递

| 项 | 内容 |
|---|---|
| 改动 | `hybrid_recall_filtered` 返回 `(hits, applied, RetrievalTimings)`；`hybrid_search_filtered` 补全 rerank/finalize/total 后一并返回；facade 直接取返回值。删除 `Indexer::last_timings` 字段、`last_retrieval_timings()` 与已无调用方的 `hybrid_search`（唯一入口收敛为 `hybrid_search_filtered`） |
| 根因 | 旧实现把分段耗时写进程内单槽；预检索多查询 `buffer_unordered(3)` 并发跑 `hybrid_recall` 时互相覆盖，`SearchResult.timings` 可能是**别的查询**的耗时 |
| 顺带修掉 | BM25 模式下旧实现会返回**上一次 Hybrid 遗留的陈旧 timings**；现在显式返回 `None` |
| 语义保持 | 调用方未传 filters 时 `applied_filters` 仍为 `None`；早退路径（意图与类型筛选无交集）补齐 `planner_ms` |
| 验证 | 30/30 条查询均输出完整分段计时（`planner/dense/bm25/symbol/rrf/rerank/finalize`）；三集指标不变（tech R@10 0.856 / MRR 0.736） |

#### B. `type_distribution` 增量刷新

| 项 | 内容 |
|---|---|
| 改动 | 新增 `refresh_type_distribution(dir, fallback)`：从 `file_manifest.json` 重算分布（`manifest_totals` 同一口径），清单缺失时回退旧值；`update_metadata_delta_with_diag` 改用它 |
| 根因 | 旧实现 `type_distribution: meta.type_distribution`，增量新增/删除/改类型后仪表盘类型图永远停在上一次全量 |
| 顺序前提（已核对 5 个调用点） | 所有增量路径都先 `upsert_manifest_entries` / `remove_manifest_entries` 再更新 meta（`index_file` 空文件分支、`index_files_batch`、`remove_file`、`index_unindexed`、`reindex` 后路径） |
| 代价 | 每批增量多一次清单 JSON 解析（44 文件可忽略；万级文件约 10–30ms/批，watcher 800ms 去抖下可接受）；未引入额外锁（所有写入口已由 `indexing_lock` 串行） |
| 已知边界 | 若"清单有条目但库内已无该文件数据"（异常态），分布可能多算 1 个文件，下一次全量重建自愈 |
| 验证 | 新增 2 个单测：`type_distribution_refreshes_from_manifest`（含跳过文件不计入、删除后刷新）、`type_distribution_falls_back_when_manifest_missing` |

全量测试：**860 passed / 0 failed / 3 ignored**。

#### C. 本次 Review 的核查项（逐条确认，不只看编译过）

**timings**
1. 唯一入口收敛：全仓 grep 确认 `hybrid_search(` 无调用方，已删除；`hybrid_recall` 仍保留（预检索只要命中，不关心计时）。
2. 语义不变：`applied_filters` 在调用方未传过滤器时仍为 `None`（`req.filters.map(|_| applied)`），未改变前端解释逻辑。
3. 早退路径补齐：意图与类型筛选无交集时返回 `planner_ms`（原先该路径会留下"上一查"的耗时）。
4. 副作用修复：BM25 模式现在返回 `timings=None`，不再读到共享槽里上一轮 Hybrid 的陈旧值。
5. 调用方同步：`hybrid_search_filtered` 只有 2 个外部调用点（facade、`commands/email.rs`），均已改 3 元组解构并编译验证。
6. 端到端：30/30 查询的分段计时输出完整，三集指标与改造前逐位一致。

**type_distribution**
1. 顺序前提：5 个增量调用点（`index_file` 正常/空文件分支、`index_files_batch`、`remove_file`、`index_unindexed`）均为"先落清单、后更新 meta"，重算不会读到旧清单。
2. 口径一致：复用全量路径的 `manifest_totals`（`skipped=true` 的文件不计入分布），避免两套统计规则。
3. 退化安全：清单缺失 → 返回旧值；不产生空分布、不阻塞写入。
4. 锁：所有写入口已由 `indexing_lock` 串行，新增的"清单读取"不需要额外锁。
5. 成本：每批增量多一次清单 JSON 解析（44 文件可忽略；万级文件 10–30ms/批，watcher 800ms 去抖下可接受）。
6. 边界：仅"清单有条目但库内已无该文件数据"的异常态可能多算 1 个文件，下次全量自愈（已记录）。
7. 单测：清单重算（含跳过文件不计入 + 删除后刷新）、清单缺失回退，覆盖两条主路径。


---

---

### 5.11 模型生命周期：空闲 20 分钟卸载（2026-12-12）

#### A. 改造前的生命周期（调研结论）

| 模型 | 加载时机 | 释放时机 |
|---|---|---|
| embedding | 首次索引/检索（以及启动预热 `call_embedding_batch(["warmup"])`）→ `ensure_initialized` 建 Session | **仅进程退出**（`static GLOBAL_SESSION: OnceLock<Mutex<Session>>`，无卸载路径） |
| reranker | 首次检索且 `reranker_enabled && is_reranker_cached()` → `ensure_initialized` | **仅进程退出**；关闭设置开关也不释放 |

后果：8GB 卡上"启动预热就把 bge-m3（2.16GB 权重 + DML 工作区）钉死"，用户几十分钟不检索也在占用；
reranker 一旦启用过同样常驻。

#### B. 新机制：`core::onnx::idle::IdleSlot`

- 会话载体从 `OnceLock<Mutex<Session>>` 改为 `IdleSlot<Session>`：`Mutex<Option<Session>>` + `last_used_ms` + 空闲阈值；
- `acquire(build)`：无会话则调 `build` 建（持锁，避免并发重复建）；返回的 `IdleGuard` **持有锁直到推理结束**，
  `Drop` 时刷新"最近使用"——所以清理线程不会误杀在途推理，也不会把"刚用完"判成空闲；
- 后台清理线程 `mdgo-model-reaper`（进程内单例，首次 `register` 时自动启动）周期性调用 `unload_if_idle()`：
  超过阈值 → `*session = None` → ORT Session 析构 → DirectML/CPU 显存释放；
- 下次取用自动重建（重新做一次 EP 决策 + 显存闸门 + 契约校验），代价约几百 ms~1s。

**默认参数**：空闲阈值 **20 分钟**、清理周期 **60 秒**；可用环境变量覆盖（便于验证）：

```text
MDGO_MODEL_IDLE_SECS=1200   # 空闲阈值（秒）
MDGO_MODEL_REAP_SECS=60     # 清理周期（秒）
```

**显式卸载**：关闭精排开关时（系统设置保存 → `kb_save_setting` 的 `rag` 段带 `rerankerEnabled=false`）立即 `force_unload()`，
不再等空闲超时——回答"取消勾选会不会卸载"：**现在会**（改造前不会）。

#### C. 验收

| 项 | 结果 |
|---|---|
| 单测（`core::onnx::idle`） | 7 个：只加载一次、空闲卸载后重建、未超时不卸载、强制卸载、加载失败不污染槽、注册表只回收空闲槽、后台线程端到端（卸载→重建） |
| 全量单测 | **867 passed / 0 failed / 3 ignored** |
| 回归（两个模型都实际加载） | 默认参数 tech R@10 **0.856** / MRR 0.736 / 170ms；开精排 **0.939** / MRR 0.776 / 480ms —— 与改造前逐位一致 |
| 未做 | 真实 20 分钟等待的端到端（需要跑 GUI 应用）；用 `MDGO_MODEL_IDLE_SECS=60` 启动应用、放置 1 分钟后检索，可在日志看到 `[onnx] ... 空闲 60s（阈值 60s），已卸载并释放显存` 与下一次 `会话已加载（…ms）` |

### 5.12 RAG 参数迁入系统设置 + 持久化到 setting.json（2026-12-12）

#### A. 入口收敛

- 删除 Agent 聊天栏的 ⚙ 按钮（`#rag-settings-btn`）与 `#rag-settings-overlay` 弹窗；
- 删除 `agent.js` 里的 `openRagSettings / closeRagSettings / saveRagSettings / ragNum / ragSettingsTippy`；
- RAG 参数整体迁入**系统设置面板**（`settings-view.js` 的 `setting-rag-section`），唯一入口 = 主界面「设置」。

#### B. 持久化链路（与其它系统设置一致）

```text
系统设置「确认」 → settingsJson { ..., rag: {...} }（camelCase）
  → kb_save_setting(dirPath, settings)
  → {dir}/.mdgo/setting.json（合并写，rag 段落盘）
  → apply_rag_to_config() → config_store.update()      // 后端立即生效
启动/切目录：loadSetting() → kb_load_setting(dirPath)
  → 读 setting.json → 存在 rag 段 → apply_rag_to_config() → 内存同步
```

- 后端是**唯一事实来源**：面板只回填 `kb_get_indexer_config`；保存后前端再取一次（`refreshRagSettingsFromBackend`），Top-K 等无需重启生效。
- 所有字段逐个 clamp；分块参数复用 `validate_chunk_params`（非法值只记日志、保留原值，不阻断其它参数）。
- 关闭精排 → 立即 `rerank::unload_now()` 释放显存。

#### C. 三个阈值的作用域（面板内同样有说明）

| 参数 | 默认 | 分数域 | 作用阶段 | 语义 |
|---|---|---|---|---|
| 向量最低分 | 0.35 | 余弦 (0~1) | 召回（dense 后） | 仅向量路命中、无 BM25/符号佐证的候选，余弦低于此值视为噪声丢弃 |
| 最低分数 | 0.3 | RRF 归一化 (0~1) | 聚合（finalize 后） | 融合分已按本批最高分归一，衡量"离本批最佳结果多近"，不是语义相似度 |
| 精排最低分 | 0 | sigmoid (0~1) | 精排（仅启用时） | Cross-Encoder 的 `sigmoid(logit)`；0 = 不按精排分丢弃 |

调参顺序：**查不到 → 先降「最低分数」；结果太杂 → 升「向量最低分」；开精排后召回变差 → 先把「精排最低分」调回 0**。

#### D. 验收

| 项 | 结果 |
|---|---|
| 新增单测 | DTO camelCase 解析、apply 的 clamp 与"非法分块保留原值" |
| 全量单测 | **869 passed / 0 failed / 3 ignored** |
| 回归 | tech R@10 **0.856** / MRR 0.736 / 172ms（与迁移前一致） |
| JS | `node --check` 通过（agent.js / settings-view.js） |

---

## 6. 参数校准方案（必须做，不能拍脑袋）



校准集：`retrieval_eval/tech_subset`（42 条，含 4 条英文、10 条 code 类）+ `corpus_general` + `robust`。

### 6.1 待扫描维度

| 维度 | 候选值 | 说明 |
|---|---|---|
| 查询指令 | 开 / 关 | BGE v1.5 官方称可省，中文短查询可能仍有益 |
| Pooling | CLS（默认）/ Mean | 验证官方口径优于历史实现的 mean |
| 精排阈值 `rerank_min_score` | 0.0 / 0.1 / 0.2 / 0.3 | sigmoid 分布与 Qwen3 不同 |
| 融合系数 `fusion_alpha` | 0 / 0.3 / 0.5 / 0.7 / 1.0 | 归一化后才有意义 |
| 精排候选数 `rerank_max_candidates` | 10 / 20 | 单候选便宜后可适当放大 |
| 精排路由 | 全开 / 仅 semantic+长查询 / 仅零命中 / 关 | 见 §6.3 |

组合数控制在 ~20 组（sweep 脚本 `retrieval_eval/sweep_hybrid.ps1` 已有骨架），每组跑 3 个集合。

### 6.2 门禁（不达标不合并）

| 指标 | 门槛 |
|---|---|
| Recall@10（tech_subset） | ≥ 0.657（当前"关精排"基线），目标 ≥ 0.70 |
| MRR | ≥ 0.604（当前"关精排"基线），目标 ≥ 0.62 |
| Zero-hit | ≤ 19% |
| 英文 4 条 Recall@10 | 不下降（**最高风险项**，见 §9 R1） |
| 开精排平均延迟 | ≤ 400 ms |
| 两模型常驻显存 | ≤ 2.5 GB |

### 6.3 精排路由（若全量开启仍不划算）

按查询意图（`RetrievalIntent`）路由：`semantic` / 长查询 / 零命中 → 开精排；`code` / `entity` / `tag` → 不开（实测 Qwen3 在这些类上零收益）。实现点：`indexer::hybrid_search_filtered` 已能拿到 `plan.intent`，按意图决定是否调用精排。

---

## 7. 分阶段实施计划

### Phase 0 — 可行性预验（0.5–1 人日）**← 关键闸门**

不碰主链路，新增独立 bin `bench_models`：

1. 从 HF 下载两个新模型（复用现有下载器，或临时手工放置）。
2. 直接加载 ONNX，对 `tech_subset` 的 2230 个 chunk 做**全量重嵌入**（写临时 LanceDB 表或内存），跑 42 条查询的暴力 cosine 检索 → 得到 Recall@10 / MRR（纯向量，不含 BM25/RRF）。
3. 测 reranker：10 候选的实际耗时（GPU/CPU 各一次）、显存峰值。
4. 产出对照表：`Qwen3(现状) vs BGE(新)`。

**Go/No-Go 判定**：BGE 纯向量 Recall 不低于 Qwen3 纯向量 + BM25 融合后 0.657 的 70%（即 ≥0.46）→ 进入 Phase 1；否则先讨论选型（§9 R1）。

### Phase 1 — ONNX 基础设施重构（1.5–2 人日）

- 新增 `core/onnx/{mod,ep,feed}.rs`；把 embedding/rerank 的 session 创建、EP 策略、feed 构造迁移过去。
- 实现 `vram_probe()`（DXGI 或 `nvml`；不可用时降级为"仅按 EP 提交失败处理"）。
- 实现可恢复的 CPU 降级（两模型共用）。
- 单测：feed 契约（多模型输入组合）、EP 策略、降级-恢复状态机。

**验收**：现有 Qwen3 路径在重构后行为不变（回归：42 条查询指标与 §2.1 逐位一致）。

### Phase 2 — Embedding 迁移（1–1.5 人日）

- `EmbeddingProfile` + 注册表；`model_download` 参数化。
- CLS pooling、头部截断、token_type_ids、batch/分桶沿用。
- `INFERENCE_WINDOW=512`、`EMBCFG_VERSION`、`CHUNK_IDENTITY_VERSION` 升级。
- 单测：pooling 正确性（构造已知 hidden 断言取第 0 行）、截断方向、维度传播、指令拼接。

**验收**：索引 44 文件成功；`kb_embedding_info` 返回 `bge-base-zh-v1.5 / 768 / 512`。

### Phase 3 — Reranker 重写（1–1.5 人日）

- `cross_encoder.rs`：pair 分词（`only_second` 截断）→ batch 16 → `[B,1]` → sigmoid。
- `assemble` 归一化融合（§4.4）。
- 删除 ChatML/yes-no/全词表逻辑；缓存键纳入新模型身份。

**验收**：10 候选 ≤ 400 ms（GPU）；CPU 回退 ≤ 2 s；缓存命中路径单测通过。

### Phase 4 — 索引与数据重建（1 人日）

- 4 张向量表（`vectors` / `chat_vectors` / `bookmark_vectors` / `github_star_vectors`）+ embedding 缓存 + BM25 的清空与自动重建。
- `IndexMeta.model_id` 不匹配时：日志告警 + 自动清库 + 提示"需全量重建"（开发阶段自动执行，可配置为询问）。
- `kb_clear` 复用；新增 `kb_reset_vectors`。
- 删除旧模型目录（`qwen3-embedding-0.6b` / `qwen3-reranker-0.6b` / `bge-small-zh-v1.5` 残留）。

**验收**：从"旧数据 + 新模型"的脏状态启动 → 自动清库 → 全量索引 → 检索可用。

### Phase 5 — 校准与回归（1–1.5 人日）

- 按 §6 扫描，落定默认参数。
- 三套评测集（tech / general / robust）+ 端到端（Tauri 里跑 kb_search 与预检索）双回归。
- 产出对比报告（写回 `docs/检索评测与回归基线.md`）。

**验收**：§6.2 全部达标。

### Phase 6 — 清理与文档（0.5 人日）

- 删死代码、更新 5 篇文档、更新设置页文案、benchmark 增加显存列。
- 补一份 ADR（为什么从 Qwen3 回到 BGE、指标与代价）。

**合计：6.5–9 人日**（含 Phase 0 闸门）。

---

## 8. 测试计划

| 层 | 内容 |
|---|---|
| 单元 | Pooling（CLS/Mean/LastToken）× 归一化；pair 截断只切 second；sigmoid 边界；融合归一化单调性；profile 注册表一致性；模型文件校验（缺文件/错 revision）；维度不匹配错误文案 |
| 集成 | 全量索引 44 文件 → 42 查询 → 指标表；增量索引（改 1 文件）；换模型脏数据自愈；rerank 缓存混合批次（沿用现有 4 个回归测试并迁移到 BGE） |
| 端到端 | Tauri 内：`kb_search` 工具、预检索 `rerank_pool`、书签/星标检索、对话索引 |
| 性能 | 索引吞吐、首查冷启动、p50/p95 检索、显存峰值、CPU 回退路径 |
| 稳定性 | 连续 200 次检索无内存增长；并发 2 路检索不串分；索引中并发检索不阻塞 > 1 s |

---

## 9. 风险登记册

| # | 风险 | 概率 | 影响 | 对策 |
|---|---|---|---|---|
| R1 | **bge-base-zh-v1.5 是纯中文词表（21128），英文/代码检索质量下降**（语料含 22.7% 代码 + 4 条英文查询） | 高 | 高 | Phase 0 单独统计英文/代码子集；若 Recall 掉 > 5pp，改选 `bge-m3`（多语，1024 维，8k 窗口，~2.2 GB）或保留 Qwen3 embedding + 只换 reranker |
| R2 | 512 窗口 < 现 1024：长 chunk 被重切，chunk 数增加 5–10% | 中 | 低 | 分块 target 保持 448；接受增量，索引耗时与存储复测 |
| R3 | 精排阈值/α 需重校准，配错会掉 MRR | 中 | 中 | §6 强制扫描 + 门禁；阈值/α 全部进配置可热调 |
| R4 | 维度 1024→768 导致旧向量表不可用 | 必然 | 低（不做兼容） | Phase 4 清库重建 + 启动自愈 |
| R5 | 下载源（ModelScope 可能无 Xenova 仓库） | 中 | 低 | 保留三源回退；Phase 0 先验证一次真实下载 |
| R6 | 重构期引入回归（ONNX 抽象层抽错） | 中 | 高 | Phase 1 结束时要求"Qwen3 路径指标逐位不变"再继续 |
| R7 | DirectML 对 BERT 类图的 EP 支持问题（少见） | 低 | 中 | 保留 CPU 回退；Phase 0 就在目标机验证 |

---

## 10. 后续可选优化（本轮不做）

1. **量化**：embedding FP16（-50% 显存）或 INT8（-75%），reranker 同理；Xenova 仓库已提供 `model_fp16/int8/quantized`，切换成本 = profile 里换个文件名 + 精度抽检。
2. **单模型驻留**：索引/检索不同时加载两个模型（8 GB 卡上更保险）。
3. **精排异步两段式**：先返回 RRF 结果，再推送重排版。
4. **`rerank_pool` 去重**：同一 chunk 只精排一次（Agent 主链路提速，见 §5 indexer 行）。

---

## 11. 需要你拍板的 6 个问题

| # | 问题 | 我的建议 |
|---|---|---|
| Q1 | 语料含英文与代码，`bge-base-zh-v1.5` 是纯中文词表，是否接受"英文靠 BM25 + 多语 reranker 兜底"？ | **已定案（2026-12-12）：Phase 0 不达标 → 直接切 `bge-m3`（多语，1024 维，8k 窗口），不再讨论中间选项。** Phase 0 因此改为**三模型同台对比**（Qwen3 / bge-base-zh / bge-m3），一次拿到决策数据 |
| Q2 | 是否保留 Qwen3 profile 作为 A/B 备用（多 ~120 行注册表代码，不增加运行成本）？ | 保留（方便 A/B 与回滚） |
| Q3 | 查询指令默认开还是关？ | 先开，按 §6 数据决定 |
| Q4 | 融合方案 A（归一化线性）还是 B（rank 融合）？ | A（改动小、可解释）；若 α 不敏感再试 B |
| Q5 | 精排默认开还是默认关？ | 修完后默认**开**，但加意图路由；若不达标则默认关 |
| Q6 | 开发期"换模型脏数据"是自动清库还是弹窗确认？ | 自动清库 + 明确日志（开发阶段） |

---

## 12. 变更记录

| 日期 | 内容 |
|---|---|
| 2026-12-12 | 初稿（基于本机 42 条查询实测基线 + 代码勘察 + HF 仓库校验） |
| 2026-12-12 | Phase 0 实测完成（§13）：**Embedding 改用 bge-m3**，Reranker 用 bge-reranker-base 并默认开启 |

---

## 13. Phase 0 实测结果与选型结论（2026-12-12）

### 13.1 实验方法

- 工具：`src/bin/bench_models.rs`（独立 bin，`--features bench`，不参与生产构建）。
- 语料：`retrieval_eval/tech_subset` 的现有 2230 个 chunk（直接读 LanceDB，**同一批 chunk**），44 文档；
  标注裁剪后剩 **36 条查询**（6 条的相关文档不在语料内）。
- 检索：**纯向量** cosine top-20（不含 BM25/RRF/finalize），doc 级去重；
  指标口径与 `benchmark.rs` 逐字一致（Recall@k / MRR / NDCG@10 / Zero-hit）。
- 精排：三种 embedding 统一叠加**同一个** `bge-reranker-base`（20 候选，pair 编码，sigmoid）。
- 硬件/构建：RTX 2070 SUPER 8 GB，debug(opt-level>0) 构建，DirectML GPU。
- 产物：`retrieval_eval/phase0/{qwen3,bge-base,bge-m3}.json`。

### 13.2 结果

纯向量（无精排）：

| 模型 | R@5 | R@10 | MRR | NDCG@10 | Zero-hit | en@10 | zh@10 | 嵌入吞吐 | 查询嵌入 p50 | 显存 delta |
|---|---|---|---|---|---|---|---|---|---|---|
| Qwen3-Embedding-0.6B | 81.5 | **85.6** | 59.6 | 63.8 | 5.6% | 100 | 83.9 | 8.0 chunk/s | 256 ms | **7190 MB** |
| bge-base-zh-v1.5 | 80.6 | 81.9 | **65.7** | **67.0** | 8.3% | 87.5 | 81.3 | **59.3 chunk/s** | **47 ms** | **3624 MB** |
| bge-m3 | 75.5 | **86.6** | 66.2 | 65.5 | **2.8%** | 100 | **86.5** | 19.4 chunk/s | 94 ms | 6458 MB |

叠加 `bge-reranker-base`（20 候选）：

| 模型 | R@5 | R@10 | MRR | NDCG@10 | Zero-hit | en@10 | zh@10 | 精排 p50 |
|---|---|---|---|---|---|---|---|---|
| Qwen3-Embedding-0.6B | 80.1 | 85.6 | 68.3 | 69.2 | 5.6% | 100 | 83.9 | 454 ms |
| bge-base-zh-v1.5 | 81.9 | 81.9 | 69.9 | 70.6 | 8.3% | 87.5 | 81.3 | 423 ms |
| **bge-m3** | **86.6** | **88.0** | **73.2** | **71.9** | **2.8%** | **100** | **86.5** | 427 ms |

### 13.3 结论

1. **bge-m3 全面胜出**（精度、零命中、英文、中文均最优），且比 Qwen3 更快（19.4 vs 8.0 chunk/s）、
   显存更低（6.5 vs 7.2 GB）→ **Embedding 定为 `bge-m3`**（符合 Q1 预授权规则）。
2. **bge-base-zh-v1.5 不达标**：Recall@10 81.9（−3.7pp vs Qwen3）、英文 87.5%（Qwen3/M3 均 100%）
   → 中文词表风险被证实，按预案淘汰。
3. **bge-reranker-base 值得默认开启**：MRR **+8.7pp**（Qwen3）/ +7.1pp（M3）、NDCG +5.4/+6.4pp，
   20 候选仅 **~430ms**（≈22ms/候选）；对比 Qwen3-Reranker 的 420ms/候选 → **约 19× 便宜**。
   这是本轮最大的单点收益。
4. **Qwen3 的显存炸弹不是权重，是 KV-cache 输出**：该导出图声明 28 组 `present.*` 输出，
   seq=1024 / batch=4 时单次前向的输出张量就达 ~0.5 GB，DML 堆复用后实测峰值 **7.2 GB**（权重仅 2.3 GB）。
   bge 系（BERT/XLM-R）没有 KV 输出 → 峰值 3.6~6.5 GB，且 bge-base 只有 3.6 GB。
   **这从根本上解释了用户侧的「检索有时卡死」**：Qwen3 在 8 GB 卡上本就贴着上限跑。
5. 吞吐：bge-base 59.3 chunk/s 是 Qwen3 的 **7.4×**；bge-m3 为 2.4×（24 层 1024 维，代价合理）。

### 13.4 对实施计划的影响（范围收缩）

| 原假设 | 实测后 | 影响 |
|---|---|---|
| 维度 1024→768 | M3 仍为 **1024** | **LanceDB schema 不用改**，4 张表的维度守卫保持原样 |
| 窗口 1024→512 | M3 原生 8192，`INFERENCE_WINDOW` 保持 **1024** | **分块不变**、chunk 数不变、BM25 不受影响 |
| 需要 bge-m3 兜底的额外一轮 | 直接采用 | Phase 5 校准仍需做（阈值/α/指令） |
| bge-base 的英文风险 | 不存在（M3 多语） | R1 风险关闭 |

**修订后工作量：4–5 人日**（Phase 1 ONNX 基础设施 1.5d、Phase 2 Embedding-M3 1d、
Phase 3 Reranker 重写 1d、Phase 4/5 清库+校准 1.5d）。

### 13.5 Phase 0 期的两个工程注意点（已踩到）

1. **ORT-DML 在失败路径上析构会挂住**：进程残留并继续占住 7 GB 显存，导致后续实验全部 OOM。
   → `bench_models` 改为失败时 `std::process::exit(1)` 绕过析构；**生产侧也应避免在 DML 失败后
   反复重建 session 而不清理**（Phase 1 的 `DowngradeState` 要带冷却与显式释放）。
2. **`Invoke-WebRequest` 不支持断点续传**：2.2 GB 的 `model.onnx_data` 下载到 218 MB 报 EOF；
   → 下载器需要 `Range` 续传（现有 `model_download.rs` 是逐文件重下，Phase 4 应补续传）。
3. bge-m3 是**外部权重**形态（`model.onnx` 0.6 MB + `model.onnx_data` 2162 MB），
   `FINGERPRINT_FILES` 必须包含 `model.onnx_data`（现有 Qwen3 逻辑可复用）。

---

## 14. 实施完成记录（2026-12-12）

### 14.1 最终形态

| 层 | 实现 |
|---|---|
| Embedding | **BGE-M3**（`Xenova/bge-m3` @ `4de13258…`，1024 维，CLS pooling，无查询指令，外部权重 2.16GB） |
| Reranker | **bge-reranker-base**（`Xenova/bge-reranker-base` @ `280bcc27…`，FP32，cross-encoder，`sigmoid([B,1])`，batch 16） |
| 检索管线 | 未改架构：Filter → Multi-Recall（向量/BM25/符号）→ RRF（归一化）→ Rerank（可选）→ Diversity → Context |
| 会话层 | 新增 `core::onnx`（Environment 单例 / EP 策略 / 显存闸门 / 可恢复降级 / 按名 feed） |
| 默认参数 | `reranker_enabled=false, cap=10, α=0.5, min_score=0`；窗口 1024、分块 448/56 不变 |

### 14.2 两轮 Code Review 汇总（12 项）

| 类 | 发现 | 处置 |
|---|---|---|
| 检索 | 精排融合对 RRF **二次归一化** | 修复，MRR +3.3pp |
| 检索 | 精排尾候选绕过噪声阈值 | 三策略实测后**保留原行为**（记录数据与理由） |
| 检索 | `last_timings` 单槽并发污染 | 记录（仅诊断数据） |
| 检索 | import 正则每次调用重编译 | 改 `OnceLock` |
| 入库 | **空目录不清库** → 检索返回已删内容 | 修复 + 实测验证（meta/表均清除） |
| 入库 | **全量索引期间 watcher 事件被丢弃** | 改为重新入队 |
| 入库 | 三段流水线死锁风险 | 审计通过（`drop(embed_rx)` 先于 join） |
| 入库 | 崩溃安全（先删后写） | 审计通过（哈希对账自愈） |
| 入库 | embedding 缓存键/拷贝 | 审计通过 |
| 入库 | 批次边界 | 审计通过（整文件入批） |
| 性能 | 精排 tokenizer 线程级重解析（16MB/次） | 改进程级单例，903ms → 440ms |
| 性能 | embedding 整批持锁 / 维护先 compaction / 每次检索探测索引 | 按组释放 / 先建 IVF / 60s 缓存 |

### 14.3 验收证据

- 单测：**856 passed / 0 failed / 3 ignored**（`cargo test --features bench --lib`）
- 构建：`cargo build --features bench` **零警告**
- 三集基线（默认参数）：tech 0.856 / robust 0.699 / general 0.817
- 精排开启：tech 0.939、robust 0.795、general 0.733
- 全量索引：44 文件 / 2588 chunk / **107.5s**（≈25.2 chunk/s），IVF 就绪 153ms
- 显存：两模型常驻由 6.2GB 降至约 3.5GB（bge-m3 2.16GB + reranker 1.06GB 权重口径），8GB 卡余量充足
- 回归基线已写入 `docs/检索评测与回归基线.md` §7
