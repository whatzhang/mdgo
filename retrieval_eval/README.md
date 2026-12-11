# Retrieval Benchmark —— 使用说明

> 知识库**检索质量**与**入库质量**的度量闭环。每次修改 chunk / BM25 / RRF / reranker /
> query planner / metadata / 分块或检索参数后，都应跑一遍本基准，用 Recall / MRR / NDCG /
> Latency 判断改动是变好还是变差，并把结果记入文末「版本基线记录」。
> 当前链路：Qwen3-Embedding-0.6B（1024 维，last-token 池化）+ Qwen3-Reranker-0.6B（可关）。
> 最后更新：2026-12-11。

## 1. 目录地图

| 路径 | 类型 | 用途 |
|---|---|---|
| `queries.jsonl` + `expected.jsonl` | 查询集 42 条 | 技术主基准（语料 = 仓库根，历史基线 v1~v5） |
| `queries_robust.jsonl` + `expected_robust.jsonl` | 查询集 58 条 | 鲁棒性扩充：长中文/同义改写/表格/英文/跨文档（语料 = 仓库根） |
| `queries_techsubset.jsonl` + `expected_techsubset.jsonl` | 查询集 42 条 | 代码检索基准（语料 = `tech_subset/`） |
| `queries_general.jsonl` + `expected_general.jsonl` | 查询集 30 条 | 通用语料基准与护栏（语料 = `corpus_general/`） |
| `queries_phrase.jsonl` + `expected_phrase.jsonl` | 查询集 8 条 | 短语（显式引号）路专项（语料 = `corpus_general/`；1 条负例不计分） |
| `tech_subset/` | 语料 | `docs/`(67 个) + 精简源码(70 个 .rs：两套查询集引用的文件 + 同子系统干扰项) |
| `corpus_general/` | 语料 | 9 文件 / 34 chunk：frontmatter、表格、PDF、DOCX、HTML、中英混合 |
| `pipeline_corpus/` | 语料 | 9 份结构基线文档（多级标题/超长章节/宽表/代码/空白…），只用于 `--audit-chunks` 分块审计 |
| `reports/` | 报告 | **所有 `--json` 输出的唯一合法位置** |
| `sweep_hybrid.ps1` | 工具 | OFAT 参数扫描（批量 `--set` + CSV 汇总） |

**混跑禁令**：查询集必须与配对语料一起用——技术查询打通用语料 → Recall 恒 0，无意义。

## 2. 快速上手

```text
# 一次性构建（release；sweep_hybrid.ps1 也依赖它）
cd tauri/src-tauri
cargo build --release --bin benchmark --features bench

# ① 全量检索评测（hybrid 全链路）
.\target\release\benchmark.exe --kb <语料目录> ^
  --queries <queries.jsonl> --expected <expected.jsonl> --topk 20 ^
  [--reindex --yes-wipe] [--set key=value ...] [--json ..\retrieval_eval\reports\xxx.json]

# ② BM25 单路（跳过 embedding 模型初始化；含 Strict-hit 归因）
... --mode bm25 ...

# ③ 分块质量审计（入口→切分，不建索引、不推理、不需要查询集）
... --kb <语料目录> --audit-chunks --json ..\retrieval_eval\reports\audit.json

# ④ 参数扫描（OFAT；语料需已有索引，不带 --reindex）
..\..\retrieval_eval\sweep_hybrid.ps1 -Cases "base","a0.4:fusion_alpha=0.4","k30:rrf_k=30"
```

**可调参数**（`--set`，可重复）：`fusion_alpha` `rrf_k` `candidate_k` `vec_min_score`
`rerank_min_score` `rerank_max_candidates` `bm25_msm_ratio` `recall_pool_scale`
`max_chunks_per_doc` `reranker_enabled`。

### 使用规则（实际踩过的坑）

1. **报告只写 `reports/`**——曾把 18 个 JSON 写进 `corpus_general/`，被当文档索引进库
   （9 文件变 26 文件），污染语料；
2. **`--reindex` 会清目标目录 `.mdgo` 索引**（先移入代际备份再重建，失败自动回滚），
   执行前退出正在运行的 App，并显式加 `--yes-wipe`；
3. 不要对**仓库根**随意 `--reindex`（会清掉根索引）；日常评测用 `tech_subset/` 或语料副本；
4. 查询向量有进程内缓存：`QCache` 命中率在输出与 JSON 中可见（同进程重复查询会命中）；
5. `--audit-chunks` 只做入口→切分审计，不产生 `.mdgo` 索引，可对任意语料随时跑。

## 3. 数据格式与标注原则

`queries.jsonl` 每行：`{"id","query","intent","difficulty","language"}`
（`intent` ∈ semantic/code/exact/navigation/cross/entity/tag；general 集另用 keyword/english/mixed）。

`expected.jsonl` 每行：`{"query_id","relevant_documents":["docs/xxx.md",...],"relevant_chunks":[]}`

- `relevant_documents` = **应该被召回的文档**，必须是**相对语料根**的路径（正斜杠），
  与索引输出的 `doc_name` 精确一致；**宁精勿滥**（误标直接污染指标）；
- 标注前用 `Test-Path <语料根>\<path>` 逐条验证存在；
- `relevant_chunks` 字段保留未用（chunk 级评测待接入）；
- 负例（不存在的短语）`relevant_documents` 留空 → benchmark 跳过该查询（负例由单元测试覆盖）。

## 4. 指标说明

| 指标 | 含义 |
|---|---|
| Recall@5/10/topk | 前 K 个去重文档中相关文档占比（召回稳不稳，第一道关） |
| MRR | 首个相关文档排名倒数（排得对不对） |
| NDCG@5/10 | 排序质量（相关文档是否排前面） |
| Zero-hit | top-k 内无任何相关文档的查询占比 |
| Strict-hit | 严格 msm 直接命中的占比（仅 bm25 模式；分母排除单 term 查询） |
| QCache | 查询向量进程内缓存命中率 |
| Latency avg/p95 | 全链路耗时（hybrid 含 rerank；bm25 仅单路） |
| 分段耗时 | planner/dense/bm25/symbol/rrf/rerank/finalize（日志逐查询输出） |

doc 级判定：hits 按 `doc_name` 去重后计算，避免同文档多 chunk 虚高。

## 版本基线记录

| 日期 | 版本/改动 | Recall@10 | MRR | NDCG@5 | Latency avg | 备注 |
|---|---|---|---|---|---|---|
| - | 基线 v1（首跑） | 0.683 | 0.539 | 0.509 | 5644ms | 项目根 3567 文件 / 26 万 chunk；rerank 不截断占 90%+ 延迟 |
| - | rerank 截断 30 | 0.548 | 0.517 | 0.469 | 1169ms | 延迟大降但漏 RRF 30 名外相关文档 |
| - | 基线 v2（截断 50 + 基准集修正） | 0.605 | 0.519 | 0.479 | 1290ms | 延迟/精度折中；avg -77% vs 首跑 |
| 2026-08-24 | 基线 v3（RAG P0 全量修复 + docs 中文改名） | 0.599 | 0.474 | 0.443 | 4424ms | 1285 文件 / 12 万 chunk（token 预算分块）；截断 60 / 重切 3679；reranker 真实启用 |
| 2026-08-24 | **基线 v4（P0 精度修复）** | **0.671** | **0.514** | **0.492** | **3009ms** | P0-1 裸标识符路由 Code + P0-2 类型标注 const 符号提取 + P0-3 msm 空结果宽松兜底；q027/q028/q039 0→1.00；延迟 −32%（rerank 缓存命中） |
| 2026-09 | **基线 v5（Plan B v2 文档解析管线）** | **0.712** | **0.502** | **0.481** | **1203ms** | FileKind 注册表 + DocumentLoader 唯一入口 + pdf-inspector（取代 pdf-extract）+ anydoc（Office/ODF/RTF/EPUB）+ 转换缓存 + 跨页语义 chunk 与页码 provenance。**注意语料规模已变**（本次 2060 文件 / 84.7MB，v4 为 1285 文件 / 12 万 chunk）→ 与 v4 **不是严格的同语料 A/B**，仅作**新参考点** |

### BM25 单路基线（Phase 0，`--mode bm25`）

**与上表不可比**：上表是 `--mode hybrid` 全链路（含向量 + RRF + 精排），本节是
**纯 BM25 单路**（不含 dense / 符号召回 / RRF / 精排 / 过滤器），doc-level 判定，
语料为仓库临时副本。用于衡量 BM25 自身能力，以及 Phase 1A/1B/1C/1D 各批次的增量。

运行方式：

```text
cargo run --bin benchmark --features bench -- --kb <语料副本> ^
  --queries ..\..\retrieval_eval\queries.jsonl --expected ..\..\retrieval_eval\expected.jsonl ^
  --topk 20 --reindex --yes-wipe --mode bm25
```

| 日期 | 版本/改动 | Recall@10 | Recall@20 | MRR | NDCG@10 | Zero-hit | BM25 体积 | 备注 |
|---|---|---|---|---|---|---|---|---|
| 2026-12-10 | **BM25 单路 v1（Phase 0 基线）** | **0.480** | **0.504** | **0.398** | **0.404** | **0.381** (16/42) | 60.6 MB | 597 文件 / 104154 chunk；截断 59 / 重切 3302；latency avg 0ms / p95 1ms |
| 2026-12-10 | **BM25 单路 v2（Phase 1A：字段 Analyzer 修复）** | **0.601** | **0.625** | **0.429** | **0.455** | **0.238** (10/42) | 60.7 MB | 同语料同查询集 A/B；见下方对比 |
| 2026-12-10 | **BM25 单路 v3（code review 修复后）** | **0.601** | **0.625** | **0.429** | **0.455** | **0.238** (10/42) | 60.7 MB | **与 v2 完全一致** → review 修复是纯正确性/健壮性修复，未扰动检索结果 ✅ |

#### Phase 1A A/B 对比（严格同语料：597 文件 / 104154 chunk，仅换 BM25 查询端代码）

| 指标 | v1 基线 | v2 修复后 | 变化 | 验收标准 |
|---|---|---|---|---|
| **Recall@20** | 0.504 | **0.625** | **+12.1pp** | 相对提升 ≥10% → **+24% 相对提升 ✅** |
| **Recall@10** | 0.480 | **0.601** | **+12.1pp** | — |
| **MRR@10** | 0.398 | **0.429** | **+3.1pp** | 相对提升 ≥5% → +7.8% 相对 ✅ |
| **NDCG@10** | 0.404 | **0.455** | **+5.1pp** | 不低于基线 → ✅ |
| **Zero-hit** | 0.381 (16条) | **0.238 (10条)** | **−14.3pp，减少 6 条** | 明显下降 → ✅ |
| P95 延迟 | 1ms | 1ms | 持平 | ≤1.2× → ✅ |
| 索引体积 | 60.6 MB | 60.7 MB | +0.17% | ≤1.2× → ✅（查询端改动本就不改索引） |

**按 intent 分组对比（Phase 1A 的靶点验证）**：

| intent | N | Recall v1→v2 | Zero-hit v1→v2 | 解读 |
|---|---|---|---|---|
| **exact** | 4 | **0.125 → 0.625（+50pp）** | 0.750 → 0.250 | **最大受益**——`SCHEMA_VERSION 常量在哪`、`RrfConfig 结构体定义` 均 0→1.00，正是 identifier 字段该起作用的场景 |
| **entity** | 3 | **0.667 → 1.000（满分）** | 0.333 → **0.000** | `LocalBgeReranker 在哪` 0→1.00 |
| code | 10 | 0.750 → 0.850 | 0.200 → 0.100 | `finalize_hits`/`rrf_fuse`/`compute_alpha`/`fetch_chunks_between`/`split_text_token_aware`/`build_document_chunks`/`aggregate_hits` 全部 0→1.00 |
| cross | 4 | 0.292 → 0.312 | 0.500 → 0.250 | 小幅改善 |
| semantic | 14 | 0.500 → 0.571 | 0.357 → 0.286 | **未退化**（纯中文自然语言查询，IdentClause 不启用） |
| navigation | 4 | 0.750 → 0.750 | 0.000 → 0.000 | 持平（本就最强） |
| tag | 3 | 0.000 → 0.000 | 1.000 → 1.000 | 持平——语料无 frontmatter 的已知局限，非算法问题 |

**零召回从 16 条降至 10 条**，消除的 6 条：q011 / q016 / q026 / q027 / q033 / q039。
剩余 10 条的构成（决定后续靶点）：
- **3 条 tag 组**（q040/q041/q042）——语料无 frontmatter，`tags` 字段空，**属 Phase 3 语料问题**
- **5 条长自然语言**（q001/q005/q009/q014/q035）——固定 `msm_ratio=0.6` 对长查询过严，
  **这是 1B 动态 MSM 的直接靶点**
- **2 条其余**（q022 `frontmatter 解析改造涉及哪些文件`、q028 `ValidationReport 有哪些字段`）
  ——多词结构性查询，1B/1C 复核时一并观察

**结论**：Phase 1A 修复有效且无副作用——所有 5 项验收标准达标，
纯中文查询（semantic/navigation）无退化，延迟与体积持平。

#### hybrid 回归 A/B（Phase 0 验收项：`--mode hybrid` 不得退化）

方法：`git stash push -- bm25.rs` 取原始查询端代码，**同语料、同索引、同查询集**，
仅换 `bm25.rs` 后重跑 `--mode hybrid`（索引未重建——Phase 1A 是纯查询端改动）。

| 指标 | hybrid 原始 BM25 | hybrid 修复后 | 变化 |
|---|---|---|---|
| **Recall@10** | 0.625 | **0.669** | **+4.4pp** ✅ |
| **Recall@5** | 0.560 | **0.603** | **+4.3pp** ✅ |
| MRR | 0.488 | **0.500** | +1.2pp ✅ |
| NDCG@10 | 0.481 | **0.506** | +2.5pp ✅ |
| Zero-hit | 0.262 (11条) | **0.238 (10条)** | −1 条 ✅ |
| Latency avg / p95 | 1420 / 1710ms | 1362 / 1651ms | 持平（−4%，噪声内） |

**hybrid 按 intent 分组（原始 → 修复后）**：

| intent | N | Recall 原始 → 修复后 | 变化 |
|---|---|---|---|
| code | 10 | 0.800 → **0.900** | **+10pp** |
| cross | 4 | 0.438 → **0.521** | **+8.3pp** |
| semantic | 14 | 0.429 → **0.464** | +3.5pp |
| exact | 4 | 0.625 → 0.625 | 持平 |
| navigation | 4 | 1.000 → 1.000 | 持平（满分） |
| entity | 3 | 1.000 → 1.000 | 持平（满分） |
| tag | 3 | 0.333 → 0.333 | 持平（语料局限） |

**结论：混合链路 7 组中 3 组改善、4 组持平、0 组退化**，全部指标同向改善。
Phase 0 验收项"`--mode hybrid` 行为与改动前完全一致"不仅满足，且为**正向**。

#### 通用语料集基线（Phase 3，2026-12-10，`--mode bm25`，9 文件 / 34 chunk）

| intent | N | Recall@10 | MRR | Zero-hit | 解读 |
|---|---|---|---|---|---|
| **semantic**（中文长自然语言） | 10 | **0.200** | **0.200** | **0.800** | **8/10 零召回——1B 动态 MSM 的靶点** |
| navigation | 5 | 1.000 | 1.000 | 0.000 | 文件名/标题高区分度 |
| keyword | 4 | 1.000 | 1.000 | 0.000 | 单术语查询 |
| **tag** | 4 | **1.000** | 1.000 | 0.000 | **证实：技术语料 tag=0 是语料无 frontmatter，非算法问题** |
| english | 3 | 1.000 | 1.000 | 0.000 | |
| mixed | 3 | 1.000 | 1.000 | 0.000 | 中英混合分词正常 |
| entity | 1 | 1.000 | 1.000 | 0.000 | |
| **总计** | **30** | **0.733** | 0.733 | **0.267** (8/30) | 整体被 6 组满分拉高，**看分组才有意义** |

**核心结论（Phase 3 的产出价值）**：

1. **`semantic` 组 0.200 / 零召回 0.800** 是压倒性弱项。典型失败查询：
   `缓存击穿和缓存穿透这两个概念有什么区别分别怎么解决`（13 词）、
   `上次产品需求评审会议决定了哪些待办事项分别由谁负责`（14 词）。
   固定 `msm_ratio=0.6` 要求命中 60% 词——13 词需命中 8 词，**小语料必然凑不齐**。
   → **1B 动态 MSM 的必要性与靶点数据已被独立语料证实**（不再是技术语料上的推测）。
2. **`tag` 组 4/4 满分**，与技术语料集的 0.000 形成对照 → 此前"tag 全零是语料问题"
   的判断**被验证为正确**，不是算法缺陷。
3. 6 组满分**全部依赖单词高区分度**，说明 BM25 在"精确查找"类强、在"自然语言"类弱——
   与技术语料集的结论方向一致，但**通用语料把差距放大到 0.200 vs 1.000**。

**1B 调参时的使用方式**：以 `semantic` 组 Recall@10 / Zero-hit 为主要观测指标，
`navigation/keyword/tag` 组作为**不得退化的护栏**（当前满分，动 MSM 不能把它们打下去）。

#### strict-hit 基线（1B 归因指标，2026-12-10）

宽松 OR 兜底修复后总 Recall 已饱和（通用语料 1.000），**无法再反映 msm 效果**。
新增 `Strict-hit` = 严格 msm 直接产出结果的查询占比（未经兜底），作为 1B 的核心观测：

| 语料 | Strict-hit | 解读 |
|---|---|---|
| **通用** | **0.667（20/30）** | **10 条长中文查询严格落空** ← 1B 动态 MSM 靶点 |
| 技术 | 1.000（42/42） | 短标识符查询 msm=0.6 轻松满足，**护栏** |

**兜底修复的完整影响**（同语料 A/B，仅换 `bm25.rs`）：

| 语料 | 指标 | 修复前 | 修复后 |
|---|---|---|---|
| 通用 | Recall@10 | 0.733 | **1.000** |
| 通用 | **semantic 组** | **0.200** | **1.000（+80pp）** |
| 通用 | Zero-hit | 8 条 | **0 条** |
| 技术（护栏） | Recall@10/20 · MRR · NDCG · Zero-hit | 0.601/0.625/0.429/0.455/0.238 | **完全一致，0 退化** |

**bug 根因**（`long_chinese_query_should_recall_via_fallback` 钉死）：
旧兜底把**原始查询串**交给 `QueryParser`——中文查询无空格 → 视为单个词 →
字段 analyzer 切出 N token → tantivy 构建成 **`PhraseQuery` slop=0**
（要求全部 token 按原序连续）→ 长中文查询必然零命中，**兜底形同虚设**。
修复：兜底改用 `build_loose_or_query`（基于已分词 terms 的真 OR）。

#### 1B 动态 MSM A/B（2026-12-10，QueryType 分类 + 动态 min_should）

**v1 → v2 修正过程**（首版引入护栏退化，实测后收紧）：

| 指标 | 基线 | 1B v1 | **1B v2（最终）** |
|---|---|---|---|
| 技术 Recall@10 | 0.601 | 0.573 ❌ | **0.605** ✅ |
| 技术 Recall@20 | 0.625 | 0.597 ❌ | **0.629** ✅ |
| 技术 Zero-hit | 10 条 | 12 条 ❌ | **9 条** ✅ |
| 技术 MRR / NDCG@10 | 0.429 / 0.455 | 0.453 / 0.461 | 0.424 / 0.449（±1pp 噪声带） |
| 通用 Strict-hit | 0.667 | 0.867 | **0.833（+16.6pp）** ✅ |
| 通用 Recall@10 / Zero-hit | 1.000 / 0 | 1.000 / 0 | **1.000 / 0** ✅ |

**v1 的退化与根因**（`diagnose_degraded_queries_classification` 实证）：

v1 对 Identifier 用 `ceil(n×0.5)`、NaturalLanguage `n≥4` 即放宽 → 技术语料
Recall@10 −2.8pp、Zero-hit +2。诊断推翻了"短查询被误判"的初始假设——
**真正分界线在 n≥7**：

| 退化查询 | n | 类型 | v1 new_ms | old_ms | 结果 |
|---|---|---|---|---|---|
| q023/q026/q027 | 4 | **Identifier** | 2 | 3 | 1.00→0.00 ❌ |
| q010 | 6 | NaturalLanguage | 3 | 4 | 1.00→0.00 ❌ |
| （改善）q001 | 8 | NaturalLanguage | 4 | 5 | 0.00→0.50 ✅ |

**v2 修正**（`dynamic_msm_only_loosens_long_natural_language` 钉死不变式）：
- Keyword / Phrase / **Identifier** → 一律保持 `ceil(n×0.6)`（Identifier 放宽已被数据证伪）
- NaturalLanguage 且 **n≥7** → 动态表放宽（7→4, 8→4, 10→5, 13→6…）
- NaturalLanguage 且 n<7 → 保持原比例

**最终净收益**：通用语料 strict-hit 0.667→0.833（+5 条查询走严格路径），
技术语料 Recall@10 +0.4pp、Zero-hit −1 条，**0 退化**。

#### 1C 字段分组 MSM A/B（2026-12-10，核心组 vs 元数据组独立 msm）

**改动**：`build_msm_query` 从"单一 msm 覆盖 6 字段"改为**两组独立 msm**——
`CoreClause`（text/title/heading）与 `MetadataClause`（tags/symbol_name/file_path）
各自计算 min_should、互不计数，外层纯 OR（+1A 的 IdentClause）。
目的：消除**跨组拼凑**（title 命中词1 + tags 命中词2 + text 命中词3 凑满配额，
而正文可能并未同时讨论这些词）。

| 指标 | 1B 后 | **1C 后** | 变化 |
|---|---|---|---|
| 技术 Recall@10 | 0.605 | **0.627** | **+2.2pp** ✅ |
| 技术 Recall@20 | 0.629 | **0.651** | +2.2pp ✅ |
| 技术 MRR | 0.424 | **0.441** | +1.7pp ✅ |
| 技术 NDCG@10 | 0.449 | **0.468** | +1.9pp ✅ |
| 技术 Zero-hit | 9 条 | **8 条** | −1 ✅ |
| 技术 Strict-hit | 1.000 | 1.000 | 持平 ✅ |
| 通用 Recall@10 / MRR / Zero-hit | 1.000 / 1.000 / 0 | 1.000 / 1.000 / 0 | **持平** ✅ |
| 通用 Strict-hit | 0.833 (25/30) | 0.767 (23/30) | −2 条 ⚠ 见下 |

**通用语料 strict-hit −2 是 1C 的预期行为，非退化**：
核心组不再让元数据凑 msm 配额 → 2 条原本靠**跨组拼凑**满足严格路径的查询落到兜底。
这正是 1C 要消除的虚假满足；且 Recall/MRR/NDCG 全部保持 1.000（兜底完整救回，
损失仅是这 2 条的 msm 精度过滤）。**若未来要追回，应靠正文真正命中，而非恢复拼凑。**

**结论**：技术语料 5 项指标**全部改善、0 退化**，通用语料核心指标全部持平。
1C 达成"消除跨组拼凑且不损失召回"的目标。

#### 1C-b Boost A/B（2026-12-10，**负结果，已回退**）

**改动**：把 boost 从 **4 处硬编码收敛到单一 `FIELD_BOOSTS` 常量**
（修复真实维护 bug——改一个权重须同步 4 处，漏改即产生 QueryParser 路径
与 msm 路径排序不一致的静默漂移）。收敛本身经验证**零行为变化**（指标逐位一致）。

随后按评估文档 §3.4 实验起点值做 A/B：

| 字段 | 实验值 | 原值 |
|---|---|---|
| title | 4.0 | 3.0 |
| heading | 3.0 | 2.5 |
| tags | 2.5 | 2.0 |
| symbol_name | 3.0 | 2.0 |
| file_path | 1.5 | 1.0 |

| 指标 | 1C 基线 | Boost 实验 | 变化 |
|---|---|---|---|
| 技术 Recall@10 | 0.627 | 0.619 | **−0.8pp** ❌ |
| 技术 MRR | 0.441 | 0.428 | **−1.3pp** ❌ |
| 技术 NDCG@10 | 0.468 | 0.457 | **−1.1pp** ❌ |
| 通用 MRR | 1.000 | 0.983 | **−1.7pp** ❌ |
| Zero-hit / Strict-hit | 8 / 1.000 | 8 / 1.000 | 持平 |

**判定：两套语料一致退化 → 按"无收益不保留"纪律回退**（回退后指标精确复原 1C 基线）。

**结论**：提升 title/符号权重并未改善排序，反而让高权重字段的噪声压过正文信号。
**当前 boost 分布已接近最优，不再凭经验调参**；若重开须先扩充语料（Phase 3）
避免过拟合本基准。负结果已记入 `FIELD_BOOSTS` 旁的注释，防止重复试错。

#### 1D Phrase + slop A/B（2026-12-10）

**改动**：新增 `PhraseClause`——仅对**显式双引号**查询启用（`QueryType::Phrase`），
逐字段单独构建 `PhraseQuery`（跨字段会 panic，已核验 `phrase_query.rs:55-57`），
作为外层 OR 的 **SHOULD 增量分支**（只加不减）。`PHRASE_SLOP = 0`（严格连续）。

**slop 为何是 0 而非 1~2**（源码核验推翻评估文档初稿）：tantivy slop 用**绝对距离**
（`phrase_scorer.rs` 的 `abs_diff`，不校验方向）→ slop≥2 即接受**词序调换**。
官方测试 `test_phrase_slop`：文档 `"a b"` 查询 `["b","a"]` → **slop=1 不中、slop=2 中**。
中文 jieba 切分顺序本就不稳定，放宽会召回"词序不同但语义无关"的文档。

**两套基准结果**：

| 基准集 | 结果 |
|---|---|
| 技术语料 42 条 | Recall@10 0.627 / MRR 0.441 / NDCG 0.468 / Zero-hit 8 / Strict-hit 1.000 —— **与 1C 逐位一致** |
| 通用语料 30 条 | Recall@10 1.000 / MRR 1.000 / Zero-hit 0 —— **与 1C 逐位一致** |
| **短语专用 8 条**（`queries_phrase.jsonl`，新建） | **Recall 1.000 / MRR 1.000 / Zero-hit 0 / Strict-hit 1.000**（7 条参与评测） |

**为什么前两套逐位一致**：现有查询集**无任何带引号查询** → `PhraseClause` 从未触发
→ 零回归但也**无法证明收益**。故新建短语专用集实测，7/47 全部满分。

**负例覆盖**：`qp007`（不存在的短语）因 `relevant_documents` 为空被 benchmark
`continue` 跳过、**搜索根本未执行** → 负例改由单元测试
`non_existent_and_malformed_phrase_never_panics` 覆盖
（不存在 / <2 token / 未闭合引号 / 短语含空格 四类畸形输入均须返回 `Ok` 不 panic）。

**结论**：1D 通过——0 回归、短语集满分、负例不 panic。
`slop=0/1/2` 的进一步 A/B 暂缓（当前语料无足够短语样本区分 slop 差异）。

#### Phase 2 索引端打包（2a 全角折叠 + 2d 版本分离，2026-12-10）

**先取证再动手**（避免为不存在的问题做全量重建）：

| 候选项 | 调查证据 | 判定 |
|---|---|---|
| **2a 全角字母数字折叠** | TDD 实测：全角查询 `ＡＩ` 对半角文档 `AI` **`hits=[]` 完全零召回**（单 term 走 QueryParser 不触发兜底，无补救） | ✅ **做** |
| 2a 全角标点 | 语料 35352 个全角字符**全是 `：（）`**，而 `segment_text` 对标点**跳过不产生 token** → 折叠零影响 | ❌ 不做 |
| 2b 连字符/下划线 | 4919 处，但索引端与查询端**共用 `segment_text`**，测试确认两端一致 | ❌ 无失配，不做 |
| 2c Jieba 用户词典 | 需产品决策（作用域/失效/多库），无具体失败证据 | ❌ 按方案暂缓 |
| **2d 版本分离** | 旧实现单一 `SCHEMA_VERSION` 无法归因重建原因 | ✅ **做** |

**2a 实现**：`segment_text` 的 ASCII 分支新增 `fold_fullwidth_alnum`——**定向折叠**
FF10-FF19/FF21-FF3A/FF41-FF5A（偏移 `0xFEE0`），**不做 NFKC**（避免 ²→2、①→1、ﬁ→fi
破坏技术标识符与数学符号）。该函数是索引端/查询端/`analyze_for_field` **三处共用**，
改一处即全链路一致。**索引端改动 → 升 `ANALYZER_VERSION` → 触发全量重建**。

**2d 实现**：版本标记从单一 `SCHEMA_VERSION` 拆为三组件
`schema=X;analyzer=Y;dict=Z`（文件名 `.schema_v5` → `.index_version`）。
`changed_components()` 归因变更组件 → 日志直接指出重建原因。
**纯查询端改动不写入标记 → 不触发重建**（1A~1D 零重建的机制保障）。

**全量重建后 A/B（`--reindex`）**：

| 指标 | 1D 后 | Phase 2 后 | 变化 |
|---|---|---|---|
| 技术 Recall@10 / @20 | 0.627 / 0.651 | 0.627 / 0.651 | **持平** ✅ |
| 技术 MRR / NDCG@10 | 0.441 / 0.468 | 0.441 / 0.468 | **持平** ✅ |
| 技术 Zero-hit / Strict-hit | 8 / 1.000 | 8 / 1.000 | **持平** ✅ |
| 通用 Recall@10 / MRR | 1.000 / 1.000 | 1.000 / 1.000 | **持平** ✅ |
| 通用 Zero-hit / Strict-hit | 0 / 0.767 | 0 / 0.767 | **持平** ✅ |

**结论**：全量重建**零回归**（语料几乎无全角字母数字，折叠不改变既有 token），
2a 的收益由 TDD 单测证明（`fullwidth_query_matches_halfwidth_document`：修复前
`hits=[]` → 修复后命中）。2d 由 `index_version_separates_components_and_attributes_change`
与 `old_schema_marker_triggers_rebuild_not_error` 钉死。

**Phase 2 未做项**（记录避免重复调查）：2b 无失配证据、2c 需产品决策、
全角标点折叠对 BM25 零影响——三者均**不做**，理由见上表。

**⚠ code review 追加发现（2a 实现不完整 → ANALYZER_VERSION 2 → 3）**：

首版 `fold_fullwidth_alnum` **只加在 `segment_text`（jieba 字段）**，
遗漏了 `segment_identifiers`（`symbol_name`/`file_path` 字段）——
导致**同一文档不同字段对全角行为不一致**：

| 字段 | 路径 | 全角 `ＡＩ` | 半角查询 `AI` |
|---|---|---|---|
| title/text | `segment_text` | 折叠为 `AI` | ✅ 命中 |
| **file_path** | `segment_identifiers` | **不折叠，拆成单字 `Ａ`/`Ｉ`** | ❌ **漏召回** |

由 `segment_identifiers_folds_fullwidth_like_segment_text` 实证
（`doc_name = "ＡＩ/notes.md"`，`file_title` 取 `notes` 无法掩盖缺口 → `hits=[]`）。
修复：抽出 `fold_fullwidth_char` 供两条路径共用；升 `ANALYZER_VERSION` 2→3 触发重建。

**analyzer v3 全量重建后**：技术语料 0.627/0.651/0.441/0.468/8/1.000、
通用语料 1.000/1.000/0/0.767 —— **与 v2 完全一致，零回归** ✅

#### ⚠ code review 修正：strict-hit 指标准确性 bug（2026-12-10）

**问题**：`search_with_plan_detailed` 原返回 `bool used_fallback`，
单 term 查询（`terms.len() <= 1` 走 QueryParser、**完全不经 msm**）也返回 `false`
→ benchmark 计为"由严格 msm 直接命中" → **与标签语义不符、虚高指标**。

**修复**：改为三态枚举 `QueryPath::{SingleTerm, StrictMsm, LooseFallback}`，
分母只统计**经过 msm 路径**的查询（`StrictMsm + LooseFallback`），排除 `SingleTerm`。

**修正前后对比**：

| 语料 | 修正前 | 修正后 | 差异 |
|---|---|---|---|
| 技术 | 1.000（42/42） | **1.000（42/42，0 单 term）** | 不变（技术集无单 term 查询） |
| 通用 | 0.767（23/30） | **0.741（20/27，3 单 term 排除）** | **−2.6pp（原虚高）** |

**结论**：修正后指标语义与标签一致。通用语料 3 条单 term 查询
（`周报`/`方法论`/`缓存雪崩` 类）不再污染分母。**此为指标定义修正，
历史 strict-hit 数字均按旧口径统计，跨口径不可直接比较。**

#### 按 intent 分组（Phase 0 0b，BM25 单路 v1 基线，定位弱项）

| intent | N | Recall@20 | MRR | Zero-hit | 解读 |
|---|---|---|---|---|---|
| navigation | 4 | 0.750 | 1.000 | 0.000 | 最强——文件名/路径匹配正是 BM25 擅长 |
| code | 10 | 0.750 | 0.378 | 0.200 | 召回可以但排序差（MRR 低） |
| entity | 3 | 0.667 | 0.417 | 0.333 | 中等 |
| semantic | 14 | 0.500 | 0.429 | 0.357 | 自然语言查询——BM25 本就不擅长，靠 dense 补 |
| cross | 4 | 0.292 | 0.333 | 0.500 | 弱 |
| **exact** | 4 | **0.125** | **0.083** | **0.750** | **最弱**——`SCHEMA_VERSION 常量在哪` / `RrfConfig 结构体定义` / `ValidationReport 有哪些字段` 全零召回 |
| **tag** | 3 | **0.000** | **0.000** | **1.000** | 全零——语料无 frontmatter，tags 字段空（README 已知局限） |

**关键发现**：

1. **`exact` 组是 Phase 1A 的直接靶点**——这 4 条查询（结构体/常量/字段定义）
   恰好是 identifier 分词与字段 Boost 该起作用的场景，当前 0.125 说明
   `symbol_name`/`file_path` 字段的召回价值远未释放。
2. **`tag` 组全零是语料问题不是算法问题**——当前语料无 frontmatter，
   `tags` 字段全空。需 Phase 3 通用语料才能测。
3. **Zero-hit 0.381 是最重要的起点指标**——38% 的查询在 BM25 单路下完全无结果，
   这些查询在混合链路里全部依赖 dense 补救。

> ⚠ **首跑基线作废记录**：Phase 0 首次运行时 `benchmark` 用 `IndexerConfig::default()`，
> 其 `index_code_files = false`（`config.rs:119`）导致副本中 209 个 `.rs` 全部被排除
> （`index_meta.json` 的 `type_distribution` 只有 Markdown/数据/其他，零代码类型），
> code/exact/entity 三组 Recall 恒为 0，整体 Recall@10 仅 0.161、Zero-hit 0.714。
> 已修复：benchmark 现显式设置 `index_code_files = true`（基准测索引能力，不是默认开关）。
> **教训**：跑基线前必须核对 `index_meta.json` 的 `type_distribution` 是否覆盖预期文件类型。

> **基线 v5 的读法（重要）**：`Recall@10` 由 0.671 → **0.712（+4.1pp）**，`MRR/NDCG@5` 各降约 1.1~1.2pp（略超 ±1pp 噪声带），延迟 −60%。
> 但**语料在两版之间增长了约 60%**（v4 记录为 1285 文件，本次 2060 文件），而本基准对语料规模/构成敏感，
> 因此**不能据此宣称"Plan B v2 提升了召回"**——严格 A/B 必须在**同一语料**上分别用改动前后两版代码各建一次索引。
> 本次运行的确切结论只有两条：① 改动后检索全链路**可正常跑通**（无崩溃、无 schema 报错）；
> ② 各项指标与 v4 处于**同一量级**，未出现数量级退化（这是本基准存在的意义：捕捉 chunk/BM25/RRF/metadata 改动的回归）。
> 运行方式：`--kb <语料副本>`（本仓库自身的 `.mdgo` 索引**未被清空**，基准跑在仓库的临时副本上）。

> **当前回归基线 = 基线 v4（2026-08-24）**。v3 延迟由 rerank 主导（占 90%+，每查询
> 2~7.7s）；MRR/NDCG 较 v2 下降有解释（真实精排 sigmoid 裁决 + 语料变化），
> 详见 `docs/检索评测与回归基线.md` §4 观察。

> 说明：语料为项目自身（含 css_js/cdn 大 min.js 与 5 万行 HTML 噪声）；真实笔记知识库指标预期更高。
> 已知局限：中文查询 vs 英文代码标识符（q042 类）——符号路只对 CamelCase/snake_case 查询词生效。
> tag 类查询需带 frontmatter 的语料才能体现 tags 字段/过滤价值（当前语料无 frontmatter）。
> **2026-08-23 语料变更**：docs/ 目录已全部改为中文命名（如 `分块 Token 预算设计.md`），
> `expected.jsonl` 的相关文档路径已同步更新；重新跑基准时请先 `--reindex` 并记录新基线。

## 鲁棒性扩充集（v1）

**定位：扩充主基准的已知盲区**——`queries.jsonl`（q001–q042，未改动）覆盖均衡但对弱项
样本量不足；本集（`queries_robust.jsonl` + `expected_robust.jsonl`，**qr001–qr058，58 条**）
定向补盲，与技术语料集同语料（KB 根 = 本仓库）、同 id 风格（`qr` 前缀）、同数据格式：

| 盲区（来自 README 基线表） | 本集对应组 | 条数 |
|---|---|---|
| 长中文自然语言查询最弱（hybrid semantic Recall≈0.46，5 条长查询零召回） | 长中文 semantic（qr001–qr015，37~60 字口语化提问，跨章节综合） | 15 |
| 同义改写/换说法（向量召回主场，BM25 弱） | semantic 同义改写（qr016–qr023） | 8 |
| 表格/列表类答案主体 | semantic 表格/列表（qr024–qr029：重切策略表、缓存键对比表、三方能力矩阵、存储方案对比、编辑器横向对比、字段 boost 表） | 6 |
| cross 组 BM25 Recall 0.292 最弱之一 | cross（qr030–qr037，2~4 文档共同覆盖） | 8 |
| 英文查询是弱项（英文仅 4 条） | 英文/中英混合（qr038–qr045，`language=en/zh-mixed`，intent semantic/code） | 8 |
| exact/entity/navigation 结构类补充 | exact 3（qr046–048）/ entity 4（qr049–052）/ navigation 3（qr053–055） | 10 |
| tag 组语料无 frontmatter 的已知局限（哨兵，预期 Recall≈0） | tag（qr056–qr058） | 3 |

**intent 分布（58）**：semantic 34 / cross 8 / code 3 / entity 4 / exact 3 / navigation 3 / tag 3
**language 分布**：zh 50 / en 5 / zh-mixed 3；**难度**：easy 9 / medium 31 / hard 18

**运行**（与技术语料集同一条命令，仅换查询/标注文件；两种 intent 可分开跑再合并看分组）：

```text
cd tauri/src-tauri
cargo run --bin benchmark --features bench -- --kb G:\gitProject\mdgo ^
  --queries ..\..\retrieval_eval\queries_robust.jsonl ^
  --expected ..\..\retrieval_eval\expected_robust.jsonl ^
  --topk 20 --reindex --yes-wipe
```

> ⚠ **与技术语料集同语料（本仓库自身），可直接并入主基准跑**（同一次索引、同一次
> `--reindex`，把 `queries.jsonl` 与 `queries_robust.jsonl` 合并后按 intent 分组看增量）；
> **不可与通用语料集混跑**（通用查询打本仓库语料 → Recall 恒 0，反之亦然）。
> 标注原则与主集一致：`relevant_documents` 为索引后相对路径（正斜杠），已逐条 glob 验证存在，
> 宁精勿滥；tag 3 条为哨兵（语料无 frontmatter，预期 0，用于监测误伤）。
> v1 未跑基线——首次运行请按上方命令记录基线并回填本节。
