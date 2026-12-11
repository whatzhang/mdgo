# Retrieval Benchmark —— 目录结构与基线使用说明

> 知识库**检索质量**与**入库质量**的度量闭环：改动 chunk / BM25 / RRF / reranker /
> query planner / metadata / 分块或检索参数后，跑一遍基准，用 Recall / MRR / NDCG /
> Latency 判断变好还是变差，结果记回 §3 基线表。
>
> 当前链路：**Qwen3-Embedding-0.6B**（1024 维，last-token 池化）+ **Qwen3-Reranker-0.6B**（默认开）。
> 最后更新：2026-12-11（语料精简 + 标注裁剪 + 自适应批上限后的统一测试基线）。

---

## 1. 目录结构

### 1.1 结构总览

```text
retrieval_eval/
├── README.md               ← 本文件：目录结构 + 基线使用说明
├── 历史实验记录.md           ← 归档：v1~v5、BM25 单路、1A~1D、Phase 2 等过程记录
│
├── queries.jsonl           ← 查询集 ①：技术 42 条（语料配 tech_subset/ 或仓库根）
├── expected.jsonl
├── queries_robust.jsonl    ← 查询集 ②：鲁棒性 58 条（长中文/同义改写/表格/英文/跨文档）
├── expected_robust.jsonl
├── queries_general.jsonl   ← 查询集 ③：通用 30 条（语料配 corpus_general/）
├── expected_general.jsonl
├── queries_phrase.jsonl    ← 查询集 ④：短语路 8 条（显式引号；1 条负例不计分）
├── expected_phrase.jsonl
│
├── sweep_hybrid.ps1        ← OFAT 参数扫描工具（批量 --set + CSV 汇总）
│
├── tech_subset/            ← 语料 A：代码检索基准（44 文件 / 2230 chunk）
│   ├── docs/               │    34 个被查询引用的文档（冗余文档已裁掉）
│   ├── tauri/              │    10 个核心代码文件（见 1.3）
│   └── .mdgo/              │    索引（git 忽略，--reindex 重建）
│
├── corpus_general/         ← 语料 B：通用基准（9 文件 / 34 chunk）
│                             frontmatter、表格、会议纪要、读书笔记、技术指南、
│                             中英混合、HTML、PDF、DOCX——含 .mdgo 索引
│
├── pipeline_corpus/        ← 语料 C：分块审计专用（9 份结构样本 + README）
│                             多级标题/超长章节/宽表/代码/中英混合/短文/空白/重复段落
│                             只跑 --audit-chunks，不建索引、不推理
│
└── reports/                ← 所有 --json 报告的唯一合法存放地（当前 12 份存档）
```

### 1.2 查询集 × 语料 配对（不可混跑）

| 查询集 | 条数 | 配对语料 | 用途 |
|---|---|---|---|
| `queries.jsonl` | 42 | `tech_subset/`（或仓库根） | 代码/技术检索主基准 |
| `queries_robust.jsonl` | 58 | `tech_subset/`（或仓库根） | 鲁棒性：长中文、同义改写、表格、英文、跨文档 |
| `queries_general.jsonl` | 30 | `corpus_general/` | 通用语料基准 + 调参护栏 |
| `queries_phrase.jsonl` | 8 | `corpus_general/` | 短语（引号）召回专项 |
| （无查询集） | — | `pipeline_corpus/` | 分块质量审计（`--audit-chunks`） |

> **混跑禁令**：技术查询打通用语料 → Recall 恒 0。查询集必须与配对语料一起用。

### 1.3 `tech_subset/` 构成（精简原则：每个文件都有用途）

- **文档 34 个**：`queries.jsonl` 与 `queries_robust.jsonl` 全部 `relevant_documents` 的并集；
  未被任何查询引用的文档已删除（每个文件都是某条查询的答案，同时是其他查询的干扰项）。
- **代码 10 个**（按"两查询集引用次数"贪心挑选，代码在知识库中占小部分）：

| 文件 | 被查询引用次数（技术+鲁棒合计） |
|---|---|
| `core/db/bm25.rs` | 8 |
| `core/db/token_budget.rs` | 7 |
| `core/search/rrf.rs` | 7 |
| `core/indexer.rs` | 5 |
| `core/pipeline.rs` | 5 |
| `core/config.rs` / `core/db/embedding_cache.rs` / `core/db/utils.rs` | 各 4 |
| `core/embedding.rs` / `core/search/rerank.rs` | 各 3 |

> 10 个文件合计出现在 **46/100** 条查询的标注中（两集合计）；其余 24 个被引用的代码文件
> 已删除，指向它们的查询由标注自动裁剪跳过（§1.4）。

### 1.4 标注自动裁剪（一套标注跑任意语料）

标注中的 `relevant_documents` 若**不在当前语料**，benchmark 自动剔除该文档；
剔除后为空的查询整体跳过（不进指标），并在输出与 JSON 中明示裁剪量：

```text
[benchmark] 标注裁剪: 19 个相关文档不在本语料（已剔除）; 6 条查询因无有效相关文档跳过（不计指标）
```

因此**同一份 queries/expected 可以在不同语料上跑**，各语料指标自洽；
`--json` 报告含 `pruned_missing_docs` / `pruned_queries` 字段可审计。

---

## 2. 基线使用说明

### 2.1 构建（一次性）

```text
cd tauri/src-tauri
cargo build --release --bin benchmark --features bench
```

### 2.2 四种运行方式

```text
# ① 全量检索评测（hybrid 全链路，最常用）
.\target\release\benchmark.exe --kb <语料目录> ^
  --queries <queries.jsonl> --expected <expected.jsonl> --topk 20 ^
  [--reindex --yes-wipe] [--set key=value ...] [--json ..\retrieval_eval\reports\xxx.json]

# ② BM25 单路（跳过 embedding 模型初始化；输出 Strict-hit 归因）
... --mode bm25 ...

# ③ 分块质量审计（入口→切分；不建索引、不推理、不需要查询集）
... --kb <语料目录> --audit-chunks --json ..\retrieval_eval\reports\audit.json

# ④ 参数扫描（OFAT；语料需已有索引，不带 --reindex）
..\..\retrieval_eval\sweep_hybrid.ps1 -Cases "base","a0.4:fusion_alpha=0.4","k30:rrf_k=30"
```

### 2.3 可调参数（`--set key=value`，可重复，纯查询端、不触发重建）

`fusion_alpha` `rrf_k` `candidate_k` `vec_min_score` `rerank_min_score`
`rerank_max_candidates` `bm25_msm_ratio` `recall_pool_scale` `max_chunks_per_doc`
`reranker_enabled`

### 2.4 使用规则（都是实际踩过的坑）

1. **报告只写 `reports/`**——曾把 18 个 JSON 写进 `corpus_general/`，被当文档索引进库
   （9 文件变 26 文件），污染语料；
2. **`--reindex` 会清目标目录 `.mdgo` 索引**（先移入代际备份再重建，失败自动回滚），
   执行前退出正在运行的 App，并显式加 `--yes-wipe`；
3. 不要对**仓库根**随意 `--reindex`（会清掉根索引）；日常评测用 `tech_subset/`；
4. 同进程"先索引再查询"会污染查询延迟（DML 状态未恢复，实测 p95 出现 193s 单点）——
   **基线延迟以独立查询跑为准**（见 §3）；
5. 查询向量有进程内缓存：`QCache` 命中率在输出与 JSON 中可见。

### 2.5 指标说明

| 指标 | 含义 |
|---|---|
| Recall@5/10/topk | 前 K 个**去重文档**中相关文档占比（召回稳不稳，第一道关） |
| MRR | 首个相关文档排名倒数（排得对不对） |
| NDCG@5/10 | 排序质量（相关文档是否排前面） |
| Zero-hit | top-k 内无任何相关文档的查询占比 |
| Strict-hit | 严格 msm 直接命中占比（仅 bm25 模式；分母排除单 term 查询） |
| QCache | 查询向量进程内缓存命中率 |
| Latency avg/p95 | 全链路耗时（hybrid 含 rerank；bm25 仅单路） |
| 分段耗时 | planner/dense/bm25/symbol/rrf/rerank/finalize（日志逐查询输出） |

### 2.6 数据格式与标注原则

`queries.jsonl` 每行：`{"id","query","intent","difficulty","language"}`
（`intent` ∈ semantic/code/exact/navigation/cross/entity/tag；general 集另用 keyword/english/mixed）。

`expected.jsonl` 每行：`{"query_id","relevant_documents":["docs/xxx.md",...],"relevant_chunks":[]}`

- `relevant_documents` = **应该被召回的文档**，相对语料根的路径（正斜杠），与 `doc_name` 精确一致；
- **宁精勿滥**（误标直接污染指标）；标注前用 `Test-Path <语料根>\<path>` 逐条验证；
- `relevant_chunks` 保留未用（chunk 级评测待接入）；
- 负例（不存在的短语）`relevant_documents` 留空 → 不进指标（负例由单元测试覆盖）。

---

## 3. 当前基线（2026-12-11 · release · 默认参数含 Qwen3 精排）

### 3.1 总表

| # | 语料 | 查询集（参与/总） | Recall@5 | Recall@10 | MRR | NDCG@10 | Zero-hit | avg / p95 | 报告 |
|---|---|---|---|---|---|---|---|---|---|
| 1 | tech_subset（44 文件/2230 chunk） | 技术 36/42 | 0.847 | **0.963** | 0.652 | 0.708 | **0.000** | 4745/5406ms | `tech_v2.json` |
| 2 | tech_subset | 鲁棒 52/58 | 0.769 | 0.862 | **0.793** | 0.766 | 0.077 | 4358/5090ms | `robust_v2.json` |
| 3 | corpus_general（9 文件/34 chunk） | 通用 30/30 | 0.800 | 0.817 | 0.739 | 0.757 | 0.167 | 3548/4347ms | `general_v2.json` |
| 4 | corpus_general | 短语 7/7 | 1.000 | 1.000 | 0.929 | 0.947 | 0.000 | 6317/14292ms | `phrase_v2.json` |
| 5 | pipeline_corpus（9 文档/30 chunk） | 分块审计（无查询） | — | — | — | — | — | — | `audit_v2.json` |

**标注裁剪**：#1 剔 19 文档/跳 6 查询；#2 剔 20/跳 6；#4 跳 1（负例）；#3 无裁剪。

### 3.2 分组明细（intent）

**技术集（36 条）**：semantic(13) 0.769 · code(8) 0.938 · cross(4) 0.792 ·
exact(4) 1.000 · navigation(4) 1.000 · entity(2) 1.000 · tag(1) 1.000

**鲁棒集（52 条）**：semantic(34) 0.824 · cross(8) 0.958 · code(3) 0.833 ·
navigation(3) 1.000 · exact(2) 1.000 · tag(2) 1.000

**通用集（30 条）**：semantic(10) 0.750 · navigation(5) 0.600 · keyword(4) 1.000 ·
tag(4) 1.000 · english(3) 1.000 · mixed(3) 0.667 · entity(1) 1.000

### 3.3 分块审计基线（`audit_v2.json`）

```text
文件: 扫描 10 / 入库 9 / 跳过 1（空白文档被入口拒绝）
chunk: 30  token: mean=120.8 p50=94 p95=332 max=347（目标 448，余量充足）
告警: 空块 0 / 截断 0 / 重切 0 / 无 embedding_text 4（非 AST 分块回退，预期）
覆盖率: 0.993   类型: paragraph 10 · table 7 · list 5 · code 2 · heading 2
```

**门槛**：空块 0、截断 0、重切 0、p95 ≤ 448、覆盖率 0.9~1.15。

### 3.4 基线注意事项

1. **延迟口径**：同进程"先索引再查询"的延迟不可比（DML 状态污染，实测 p95 193s 单点）；
   本表 #1 取独立查询跑；跑基线请**索引与查询分进程**，或直接复用已有索引（不带 `--reindex`）。
2. **语料变更即基线变更**：`tech_subset` 裁切（275→44 文件）后旧基线作废，
   历史数字见《历史实验记录.md》与 `docs/Embedding Pipeline V2-最优技术方案（Qwen3-0.6B）.md`。
3. 精排默认开；对照实验用 `--set reranker_enabled=false`（技术集上"关精排"召回更低）。

---

## 4. 基线维护流程

1. **改前**：记录当前基线（本文件 §3 表 + 对应 `reports/*.json`）。
2. **改后**：按 §2.2 跑同一命令（分块/BM25/schema 变更必须 `--reindex --yes-wipe`）。
3. **对比**：Recall@10 / MRR / NDCG@10 是否退化；退化必须有可解释原因（如延迟换精度）。
4. **记录**：更新 §3 表（日期 + 报告文件名），旧数字移入《历史实验记录.md》。
5. **参数实验**：用 `sweep_hybrid.ps1` OFAT 扫描 → 关键参数做小规模组合 →
   无收益不保留，负结果写回文档。

**判定纪律**：单集 ±1pp 属噪声带；结论必须多集同向（技术/鲁棒/通用），
关键候选做 ≥3 次重复 + Bootstrap 后再合入。
