# 知识库文档入库流水线：BM25 与 Embedding 完整链路

> 本文梳理「文件 → 索引」的完整链路（入口 → 四阶段 → 出口），重点展开 **BM25** 与
> **Embedding** 两条子链路的写入与消费逻辑，为后续两条链路的优化提供基线地图。
>
> 代码位置：`tauri/src-tauri/src/`
> 关联文档：`docs/文档解析与索引管线（Plan B v2）功能说明.md`、`docs/混合检索技术设计.md`、
> `docs/分块 Token 预算设计.md`、`docs/Embedding 缓存设计.md`

---

## 0. 一句话总览

```text
文件 → document_stage(装载) → chunk_stage(分块+预算裁决) → embedding_stage(向量化) → index_stage(LanceDB + BM25 双写)
                                                                                          ↓
                                        检索出口：hybrid_recall(向量∥BM25∥符号) → RRF → Rerank → finalize
```

四阶段编排的**唯一实现**在 `core/pipeline.rs`，由 `core/indexer.rs` 的 4 个入口方法调用；
BM25 与 Embedding 分别在 `core/db/bm25.rs` 与 `core/embedding.rs` 中实现。

---

## 1. 入口（Entry）

### 1.1 入口清单

| # | 入口 | 触发方 | 编排方法 | 写入形态 | 是否清库 |
|---|------|--------|----------|----------|----------|
| E1 | `kb_index` | 前端「全量重建」按钮 | `Indexer::index_all` | 攒批 → 批量追加 | ✅ 先 `clear_inner` |
| E2 | `kb_index_unindexed` | 前端「增量索引」 | `Indexer::index_unindexed` | 攒批 → 批量追加 | ❌ 只补缺失文件 |
| E3 | `kb_reindex_kinds` | 前端「按类型重建」 | `Indexer::reindex_kinds` | 逐文件先删后写 | ❌ 只动目标类型 |
| E4 | `kb_start_watcher` → notify | 文件系统事件（防抖 2s） | `Indexer::index_files_batch` | 逐文件先删后写 + BM25 批量 1 次 commit | ❌ |
| E5 | `kb_start_watcher` → notify | 删除事件 | `Indexer::remove_file` | 双库删除 | ❌ |
| E6 | `fs::delete` / `move_dir_to_trash` | 前端删文件/目录 | `Indexer::remove_file`（按 `collect_remove_targets` 展开） | 双库删除 | ❌ |
| E7 | `kb_clear` | 前端「清除索引」 | `Indexer::clear` → `clear_inner` | drop Lance 表 + `bm25.clear()` + 清 embedding 缓存 | ✅ |
| E8 | `bin/benchmark.rs` | 回归基线 CLI | `Indexer::index_all` | 同 E1 | ✅ |

**入口接线事实（重要）**：

- `Indexer::index_file`（单文件路径）**当前无生产调用方** —— 它唯一的调用点是
  `Indexer::sync_on_start`（`indexer.rs:2962`），而 `sync_on_start` 自身在整个仓库中
  **没有任何调用方**（启动同步未接线）。因此 watcher 的单文件增量实际统一走
  `index_files_batch`。优化时若要动单文件路径，需先确认这条链是否为死代码。
- 所有写入口共用同一把 `indexing_lock`（`Indexer::indexing_lock`），写入天然串行；
  全量/增量还会置 `reindex_in_progress`（RAII `ReindexGuard`），watcher 在该标记为
  true 时跳过整批增量事件，避免元数据竞态。
- 全量/按类型/增量三个手动入口在命令层先 `watcher.pause()`，结束后 `resume()`。

### 1.2 入口 → 编排方法映射（Mermaid）

```mermaid
flowchart LR
    subgraph FE["前端 / 外部触发"]
        A1["kb_index<br/>全量重建"]
        A2["kb_index_unindexed<br/>增量补索引"]
        A3["kb_reindex_kinds<br/>按类型重建"]
        A4["notify 文件事件<br/>防抖 2s + 突发抑制"]
        A5["fs::delete<br/>删除文件/目录"]
        A6["kb_clear<br/>清除索引"]
        A7["benchmark CLI"]
    end

    subgraph ENTRY["Indexer 写入门（共用 indexing_lock）"]
        B1["index_all"]
        B2["index_unindexed"]
        B3["reindex_kinds"]
        B4["index_files_batch"]
        B5["remove_file"]
        B6["clear → clear_inner"]
    end

    A1 --> B1
    A7 --> B1
    A2 --> B2
    A3 --> B3
    A4 -->|"修改事件（合并成批）"| B4
    A4 -->|"删除事件（逐个）"| B5
    A5 --> B5
    A6 --> B6

    B1 -->|"先清空"| C["四阶段流水线<br/>pipeline.rs"]
    B2 --> C
    B3 --> C
    B4 --> C
    B5 --> D["LanceDB + BM25 双删"]
    B6 --> D

    style C fill:#e8f4ff,stroke:#1f6feb
    style D fill:#fff1f0,stroke:#cf222e
```

---

## 2. 主流水线：四阶段（`core/pipeline.rs`）

```text
File → document_stage → chunk_stage → embedding_stage → index_stage
```

### 2.1 document_stage — 装载

唯一入口 `load_with_cache`（`indexer.rs:324`）：

```mermaid
flowchart TD
    S["文件 (rel, abs)"] --> C{"ConversionCache<br/>open_shared 命中?"}
    C -->|是| L1["load_or_convert<br/>转换缓存直读"]
    C -->|否| L2["pipeline::load_document<br/>PDF/Office 转换 · UTF-8 直读"]
    L1 --> SRC["DocumentSource<br/>text · form · frontmatter ·<br/>line_page_map · page_spans · doc_status"]
    L2 --> SRC
    SRC --> ST{"doc_status ==<br/>PartiallyIndexed?"}
    ST -->|是| P["record_partial<br/>页级诊断记账"]
    ST -->|否| OK["进入 chunk_stage"]
    P --> OK
    SRC -.->|读取失败| SKIP["record_skip<br/>SkipReason 记账"]
```

- 失败**带原因**返回 `SkipReason`，由 `pipeline::record_skip` 记账（前端「为什么这个文件没进库」面板）。
- `PartiallyIndexed`（文件入库但有页被跳过）单独记入 `partial_files`，与整文件跳过**分开统计**。

### 2.2 chunk_stage — 分块 + Token 预算最终裁决

`pipeline::chunk_document`（`pipeline.rs:249`），**所有索引路径的唯一汇聚点**：

```mermaid
flowchart TD
    SRC["DocumentSource"] --> FM{"is_md?<br/>Markdown 类"}
    FM -->|是| F1["parse_frontmatter<br/>→ fm_title / fm_tags"]
    F1 --> CL1["strip_custom_html_tags<br/>Mark 标注清洗"]
    CL1 --> EP{"source_kind == epub?"}
    EP -->|是| EP1["strip_image_destinations<br/>图片 URL 置空（防污染 BM25/embedding）"]
    EP -->|否| SP
    EP1 --> SP
    FM -->|否| SP["filekind 注册表选分块器<br/>html / markdown AST / code / plain"]
    SP --> HTML{"HTML 文件?"}
    HTML -->|命中黑名单| ABORT["return Vec::new()<br/>不索引"]
    HTML -->|其他| SPLIT
    SP --> SPLIT["split_with_pages(text, chunk_size, chunk_overlap, page_map)"]
    SPLIT --> NORM["token_budget::normalize_chunks<br/>text 与 embedding_text 同步规范化"]
    NORM --> VAL["TokenBudgetValidator::validate<br/>⚠ 最终裁决层"]
    VAL --> FM_INJ["注入 doc_title / tags 到每个 chunk"]
    FM_INJ --> BUILD["utils::build_document_chunks<br/>稳定内容哈希 id = rel#FNV1a128(...)"]
    BUILD --> OUT["Vec&lt;DocumentChunk&gt;"]

    VAL -.->|"超限"| RS{"可重切?"}
    RS -->|"是（≤2 轮）"| RES["Table/Code/Prose 重切策略<br/>resplit_count++"]
    RES --> VAL
    RS -->|"否（原子块）"| DEG["显式降级截断<br/>truncated_count++（绝不静默）"]

    style VAL fill:#fff7e6,stroke:#d46b08
    style DEG fill:#fff1f0,stroke:#cf222e
```

**关键点（与两条链路直接相关）**：

- `TokenBudgetValidator` 是**任何进入 embedding 的文本的强制闸门**，硬上限 =
  模型窗口 − 8（special tokens 预留）；最多重切 2 轮，仍超限则显式降级截断并计数。
- `doc_title` / `tags`（frontmatter）**只进 BM25 的 title/tags 字段，不进 embedding 文本**。
- `chunk.id` = `rel_path#FNV1a128(版本|路径|source_kind|converter|序号|text|embedding_text|path_json|symbol|title|tags)`
  —— 这个 id 同时是 **LanceDB 主键**、**BM25 doc_id**、**embedding 缓存键的输入**。
  改动其中任何一项都会触发大规模重建。
- `embedding_text`（AST 路径产出）= 紧凑标题路径（最近 ≤3 级、token 预算裁剪）+ 正文；
  无则回退 `text`（代码/纯文本）。**表格 `table_headers` 绝不进 `embedding_text`**。

### 2.3 index_stage — 双写

`pipeline::write_chunks`（`pipeline.rs:557`）：

```rust
store.add_chunks(chunks, vectors).await?;   // LanceDB（向量 + 全字段）
bm25.add_documents(chunks)?;                // BM25（tantivy，一次 commit）
```

> ⚠ `write_chunks` 是**追加**语义（用于 E1/E2 全量与增量补索引，前置已清库或文件确实缺失）。
> 逐文件更新路径（E3/E4）走的是 `replace_document_chunks` / `sync_lance_chunks` +
> `bm25.replace_documents(_batch)`（先删后写），两者不可混用。

---

## 3. Embedding 链路

### 3.1 写入侧：`pipeline::embed_chunks`（`pipeline.rs:399`）

```mermaid
flowchart TD
    CH["Vec&lt;DocumentChunk&gt;"] --> TX["texts[i] = embedding_text ?? text"]
    TX --> KEY["缓存键 = model|dim|content_hash<br/>content_hash = FNV1a128(送嵌文本)"]
    KEY --> Q["EmbeddingCache::get_many<br/>SQLite 批查（≤500 键/SQL）"]
    Q --> HIT{"命中?"}
    HIT -->|是| AS1["取缓存向量"]
    HIT -->|否| MISS["miss_texts 收集"]
    MISS --> SB["tokio::spawn_blocking<br/>utils::call_embedding(refs)"]
    SB --> INF["embedding::call_embedding_parallel"]
    INF --> WB["回填缓存 put_many<br/>（按 miss 下标配对，失败不影响索引）"]
    WB --> AS2["新向量"]
    AS1 --> ORD["按原输入顺序组装<br/>（命中取缓存 / 未命中取新向量）"]
    AS2 --> ORD
    ORD --> V["Vec&lt;Vec&lt;f32&gt;&gt;"]

    subgraph INF ["call_embedding_parallel（core/embedding.rs:520）"]
        I1["ensure_initialized<br/>ONNX Session + tokenizer（OnceLock）"]
        I1 --> I2["rayon 并行分词（thread_local tokenizer）<br/>encode(text, true)"]
        I2 --> I3{"ids.len() > max_seq_len?"}
        I3 -->|是| I4["截断 + batch_truncated++<br/>⚠ 兜底，健康态应为 0"]
        I3 -->|否| I5
        I4 --> I5["按长度降序排序<br/>chunks(BATCH_SIZE=128) 分组"]
        I5 --> I6["动态 padding 批量推理<br/>Windows/macOS-ARM: ort(GPU)<br/>其他: tract-onnx(CPU)"]
        I6 --> I7["mean pooling (valid tokens) + L2 归一化"]
        I7 --> I8["恢复原始顺序返回"]
    end

    style I4 fill:#fff1f0,stroke:#cf222e
    style I3 fill:#fff7e6,stroke:#d46b08
```

**Embedding 链路关键参数与设计**：

| 项 | 值 / 位置 | 说明 |
|---|---|---|
| 模型 | BGE-Small-ZH v1.5（本地 ONNX） | 维度取 `config.json` 的 `hidden_size`（默认 512 兜底） |
| 窗口 | `max_position_embeddings`（默认 512） | 分块硬上限 = 窗口 − 8 |
| 推理批 | `BATCH_SIZE = 128`（`embedding.rs:90`） | 长度降序分组降 padding 浪费 |
| chunk 攒批 | `batch_chunk_limit()`：内存 ≥16G→256 / ≥8G→128 / 其他 64 | 进程内探测一次 |
| 文件攒批 | `MAX_FILES_PER_BATCH = 100`（watcher 批量） | 防整目录拷贝内存爆 |
| 文档缓存 | `{dir}/.mdgo/embedding_cache.sqlite`，键 `model\|dim\|hash`，100k 条裁剪 | **模型/分块参数变化 → 键变化 → 自动失效** |
| 查询缓存 | `query_embedding_cache`（进程内 FIFO） | 只用于查询端 |
| 查询前缀 | `BGE_QUERY_INSTRUCTION = "为这个句子生成表示以用于检索相关文章："` | 文档端**不加**，查询端必加 |
| 截断可观测 | `EMBED_TRUNCATED` 基线差分 | 计入 `KbIndexResult.truncated_chunks` |

**优化关注点**：
1. `texts` 由 `embedding_text.clone().unwrap_or(text.clone())` 全量克隆，大批量时有内存放大。
2. 缓存键基于**最终送嵌文本**的哈希 —— 标题路径/正文任何微调都会导致全量缓存失效。
3. 缓存是 SQLite 单表 + `Mutex<Connection>`，全量索引期间是串行写；`put_many` 在推理完成后一次性回填。
4. ort 路径（Windows）**各组串行推理**（`&mut session` 限制），tract 路径才并行 —— Windows 是本项目主平台，这里是吞吐天花板。
5. 分词是 rayon 并行的，但推理持全局 `Mutex<Session>`，GPU 批处理本身是瓶颈平衡点。

### 3.2 查询侧：`call_embedding_query`（`utils.rs:422`）

```mermaid
flowchart TD
    Q["查询文本"] --> C{"query_embedding_cache<br/>命中?"}
    C -->|是| R1["返回缓存向量"]
    C -->|否| P["加 BGE instruction 前缀"]
    P --> E["call_embedding(&[prefixed])"]
    E --> PUT["缓存 put"]
    PUT --> R2["返回向量"]
    R1 --> OUT["query_vec: Vec&lt;f32&gt;"]
    R2 --> OUT
    OUT --> H["hybrid_recall_filtered"]
```

批量形态 `call_embedding_queries`（`utils.rs:445`）：逐条查缓存 → 仅 miss 批量推理 → 按位回填，
供预检索多查询扩展（`commands/llm.rs` Stage 2）使用。

---

## 4. BM25 链路

### 4.1 索引结构（`core/db/bm25.rs`）

**Schema v5**（`SCHEMA_VERSION = "5"`，标记文件 `.schema_v5`，版本不符自动删目录重建）：

| 字段 | 分词器 | 索引选项 | 语义 |
|---|---|---|---|
| `doc_id` | — | STRING \| STORED | = `chunk.id`（内容哈希） |
| `doc_name` | — | STRING \| STORED | 完整相对路径，**删除 term 的依据** |
| `file_path` | `identifier` | WithFreqsAndPositions | 路径模糊检索 |
| `chunk_index` | — | u64 STORED | |
| `text` | `jieba_chinese` | boost **1.0** | **纯正文**（剥离标题前缀，B5 防双重计数） |
| `display_text` | — | 仅 STORED | 上下文文本，检索结果展示/回传 LLM |
| `title` | `jieba_chinese` | boost **3.0** | frontmatter `title` ?? 文件名主干 |
| `heading` | `jieba_chinese` | boost **2.5** | `path_json` 标题层级路径 |
| `tags` | `jieba_chinese` | boost **2.0** | frontmatter `tags + aliases` |
| `symbol_name` | `identifier` | boost **2.0** | 代码符号整体匹配（`lru_cache` 不切） |
| `symbol_kind` / `chunk_type` | — | 仅 STORED | |

**两套分词器**：

- `jieba_chinese` = `JiebaTokenizer`（CJK 段走 jieba `cut(hmm=true)`，英文/数字按字母数字段）→ `RemoveLongFilter(40)` → `LowerCaser`
  - Jieba 实例 `OnceLock` 全局缓存，启动时 `bm25::warmup()` 预热（1-2s 词典加载）
- `identifier` = `IdentifierTokenizer`（`字母/数字/_` 连续段整体成 token；CJK 逐字成 token）→ `RemoveLongFilter(120)` → `LowerCaser`
  - 用于 `symbol_name` / `file_path`，保证 `parseJSON`、`lru_cache` 整体命中

**并发模型**（模块最关键的设计约束）：单 `Index` 长驻 + 单 `IndexWriter` + **路径级写锁**
（`path_write_lock`，同目录多实例共享）+ 写前/写后 `invalidate_reader()`。
根因：tantivy `ManagedDirectory` 的 `.managed.json` 每次 commit/merge 整体重写，
多实例并发 = Windows rename 冲突 `PermissionDenied`。

### 4.2 写入侧

```mermaid
flowchart TD
    subgraph CALLERS ["调用方（按入口分流）"]
        C1["index_all / index_unindexed<br/>write_chunks → add_documents<br/>（纯追加，前置已清库/确为新文件）"]
        C2["index_file / reindex_kinds<br/>replace_document_chunks<br/>→ replace_documents（单文档 1 commit）"]
        C3["index_files_batch<br/>Lance 逐文件 sync_lance_chunks<br/>+ replace_documents_batch（整批 1 commit）"]
        C4["remove_file<br/>delete_document"]
        C5["clear_inner<br/>clear()（删目录重建）"]
    end

    C1 --> L
    C2 --> L
    C3 --> L
    C4 --> L
    C5 --> L

    L["路径级写锁 path_write_lock<br/>（同目录互斥）"] --> W{"writer 槽存在?"}
    W -->|否| NEW["index.writer(50MB 内存预算)"]
    W -->|是| FILL
    NEW --> FILL["fill(writer)：<br/>delete_term(旧) + add_document(新)"]
    FILL --> COMMIT["writer.commit()"]
    COMMIT -->|成功| IR["invalidate_reader()<br/>下次查询重建 reader"]
    COMMIT -->|失败| RS["reset_writer()（丢弃重建）<br/>+ invalidate_reader()"]
    RS --> RET{"attempt < 5?"}
    RET -->|是| FILL["⚠ 必须完整重放（上次 commit 未发布 meta）"]
    RET -->|否| ERR["返回错误<br/>调用方回滚 LanceDB"]

    IR --> OUT1["tantivy segment + 后台 merge"]
    ERR --> ROLL["回滚本批 Lance 写入<br/>（避免 Lance 有 / BM25 无 的永久不一致）"]

    style L fill:#e8f4ff,stroke:#1f6feb
    style ROLL fill:#fff1f0,stroke:#cf222e
```

**写入侧关键事实**：

- `add_chunk` 的 `text` 字段取 `body_text(chunk)`：若 `embedding_text = heading前缀 + 正文`，
  则剥离前缀得**纯正文**，避免 `text` + `heading` 双重计数导致标题词过度加权（B5）。
- 三种写入粒度对应不同 commit 次数：

| 方法 | 操作 | commit 次数 |
|---|---|---|
| `add_documents(chunks)` | 纯追加 | 1 |
| `replace_documents(doc, chunks)` | delete_term + add | **1**（旧实现 2） |
| `replace_documents_batch(items)` | N×delete_term + 全部 add | **1**（旧实现 2N） |
| `delete_document(doc)` | delete_term | 1 |
| `clear()` | 删目录 + 重建 Index | 0（文件级） |

- 重试：`COMMIT_MAX_ATTEMPTS = 5`，退避 `150ms × 2^n`；commit 失败后 **writer 必须丢弃重建**
  （内部状态不可信），重试时完整重放（幂等，因上次 commit 未发布 meta）。
- **一致性契约**：BM25 写失败 → 回滚同批 LanceDB 写入，让文件回到「未索引」状态，
  下次增量自愈。反向（Lance 失败）在批量路径是 `continue` 跳过该文件、不写 BM25。

### 4.3 检索侧：`search_with_plan`（`bm25.rs:822`）

```mermaid
flowchart TD
    Q["query_str + top_k + msm_ratio"] --> SEG["segment_query_terms<br/>jieba 切词 + 小写化<br/>+ 停用词过滤 + 去重"]
    SEG --> N{"terms.len() ≤ 1?"}
    N -->|是| LOOSE["QueryParser 宽松 OR<br/>（escape_query 转义特殊字符）"]
    N -->|否| MSM["build_msm_query<br/>每词 = OR(text/title/heading/tags/symbol/path 的 TermQuery+boost)<br/>词间 minimum_should_match = ceil(n × msm_ratio)（至少 1）"]
    MSM --> COL["collect_hits<br/>TopDocs(top_k) 读取存储字段"]
    LOOSE --> COL
    COL --> EMPTY{"结果为空<br/>且 terms ≥ 2?"}
    EMPTY -->|是| FALLBACK["宽松 OR 兜底重试一次<br/>（防专名查询整体漏召回）"]
    EMPTY -->|否| NORM
    FALLBACK --> NORM["第二遍：BM25 分数归一化<br/>score = raw / max(raw) ∈ [0,1]<br/>score = score_bm25 = 归一化值"]
    NORM --> HITS["Vec&lt;SearchHit&gt;"]

    style MSM fill:#e8f4ff,stroke:#1f6feb
    style FALLBACK fill:#fff7e6,stroke:#d46b08
```

**msm 语义**：`bm25_msm_ratio` 默认 `0.6` —— 6 词查询至少命中 4 词才进候选。
每个词在 6 个字段任一命中即算该词命中（保留 field boost）。
停用词清单 `is_stopword`（中英虚词，保守名单），避免"的/the"占据 msm 配额。

---

## 5. 出口（Exit）

### 5.1 数据出口（落盘）

| 产物 | 路径 | 写入方 |
|---|---|---|
| 向量表 `vectors` | `{dir}/.mdgo/lancedb/` | `LanceStore::add_chunks` |
| IVF-PQ 向量索引 | 同上 | `ensure_vector_index()`（全量/按类型重建**结束后**建一次，失败仅告警 → 退化全表扫描） |
| BM25 倒排索引 | `{dir}/.mdgo/bm25/` | `Bm25Index`（含 `.schema_v5` 版本标记） |
| Embedding 缓存 | `{dir}/.mdgo/embedding_cache.sqlite` | `EmbeddingCache::put_many` |
| 转换缓存 | `{dir}/.mdgo/` | `ConversionCache`（PDF/Office 转换产物） |
| 索引元数据 | `{dir}/.mdgo/lancedb/index_meta.json` | `update_metadata_delta_with_diag` |

**删除出口**：`remove_file` 同时删 Lance 行 + BM25 `delete_document`（返回真实删除条数用于元数据差值）；
`clear_inner` 顺序为 **drop Lance 表 → 删 index_meta.json → `bm25.clear()`（错误必须传播）→ 清 embedding 缓存 → invalidate 缓存**。

### 5.2 检索出口：混合检索管线

两条链路的**消费侧**是同一套五层管线（`indexer.rs:1483 hybrid_recall_filtered` + `:1782 hybrid_search_filtered`）：

```mermaid
flowchart TD
    Q["query + query_vec + filters"] --> P0["0. RuleQueryPlanner.plan<br/>→ intent / allowed_exts / symbols / tags<br/>respect_intent=false 时放弃意图收窄"]
    P0 --> P1["1. Filter 前置<br/>向量路: LanceDB only_if SQL 下推<br/>（exts / dir_prefix / tags JSON 精确匹配）"]
    P1 --> P2

    subgraph P2 ["2. Multi-Recall（tokio::join! 并行）"]
        direction LR
        V["向量路<br/>search_vectors(_with_filter)<br/>Cosine · limit=adaptive_k<br/>→ score_vec"]
        B["BM25 路<br/>spawn_blocking → search_with_plan<br/>msm 严格 + 宽松兜底<br/>→ score_bm25"]
        S["符号路（仅 Code 意图）<br/>search_symbols ×3 并行<br/>→ symbol_name"]
    end

    P2 --> MEMF["BM25/符号路内存过滤<br/>（tantivy 无 SQL 级过滤）"]
    MEMF --> P3["3. RRF 融合 rrf_fuse<br/>key = (doc_name, chunk_index)<br/>weight_vec = alpha（代码查询偏 BM25）<br/>weight_bm25 = 1 − alpha<br/>score 归一化到 [0,1]"]
    P3 --> TAGF["标签/目录兜底内存过滤"]
    TAGF --> T1["4. 双阈值(一) 纯向量噪声过滤<br/>score_bm25>0 ∥ symbol ∥ rerank_active<br/>∥ score_vec ≥ vec_min_score"]
    T1 --> RR{"精排启用且模型就绪?"}
    RR -->|是| R1["5. cross-encoder 精排<br/>只取 RRF 序 Top-50<br/>sigmoid ≥ rerank_min_score"]
    RR -->|否| R2["回退 RRF 序<br/>（模型未就绪 → 后台触发下载）"]
    R1 -->|失败| R3["补做 vec_min_score 过滤<br/>（M11：精排激活时已旁路）"]
    R2 --> FIN
    R3 --> FIN
    R1 -->|成功| FIN
    FIN["6. finalize_hits<br/>OPML 层级去重 → 文件聚簇(max_chunks_per_doc)<br/>→ 同节 MMR 降权 → take(top_k)<br/>→ 上下文扩展 sentence_window（±window 并行区间查询）"]
    FIN --> OUT["Vec&lt;SearchHit&gt;"]

    style P2 fill:#e8f4ff,stroke:#1f6feb
    style FIN fill:#f6ffed,stroke:#389e0d
```

### 5.3 检索出口的调用方

| 调用方 | 走的形态 | 备注 |
|---|---|---|
| `kb_search_v2`（前端） | `hybrid_search_filtered` | 带 filters 分面下推 |
| `kb_search_hybrid`（前端） | `hybrid_search` | 无过滤器 |
| Agent `kb_search` 工具 | `hybrid_search` | `agent/mod.rs:401` |
| LLM 预检索（`llm.rs` Stage 1-3） | `hybrid_recall` × N 查询 → `rerank_pool` → `finalize_hits` | 多查询扩展 + embedding cosine 去重 |
| 会话检索（`chat.rs`） | `search_chat_sessions` | **仅向量**，无 BM25（chat_vectors 独立表） |
| `benchmark` CLI | `hybrid_search` | 回归基线，输出 planner/dense/bm25/symbol/rrf/rerank/finalize 分段耗时 |

**分段计时**（`RetrievalTimings`）：`planner_ms / dense_ms / bm25_ms / symbol_ms / rrf_ms / rerank_ms / finalize_ms / total_ms`，
由 `last_timings` 持有，`kb` 状态查询可读 —— 这是两条链路优化的**现成观测点**。

---

## 6. 全链路总图（入口 → 四阶段 → 出口）

```mermaid
flowchart TB
    subgraph E["入口"]
        E1["kb_index 全量"]
        E2["kb_index_unindexed 增量"]
        E3["kb_reindex_kinds 按类型"]
        E4["watcher 批量 / 删除"]
        E5["fs::delete / kb_clear"]
    end

    subgraph S1["① document_stage"]
        D1["load_with_cache<br/>ConversionCache ∥ load_document"]
        D2["SkipReason / Partial 记账"]
        D1 --> D2
    end

    subgraph S2["② chunk_stage"]
        C1["frontmatter 解析 + HTML/EPUB 清洗"]
        C2["filekind 注册表 → 分块器<br/>Markdown AST / Code / Plain / Html"]
        C3["normalize + TokenBudgetValidator<br/>（超限重切 ≤2 轮 → 显式降级）"]
        C4["注入 doc_title/tags<br/>build_document_chunks → 内容哈希 id"]
        C1 --> C2 --> C3 --> C4
    end

    subgraph S3["③ embedding_stage"]
        B1["embed_chunks<br/>缓存键 model|dim|hash"]
        B2{"缓存命中?"}
        B3["call_embedding_parallel<br/>rayon 分词 → 128/组 → ONNX<br/>mean-pool + L2"]
        B4["回填 embedding_cache.sqlite"]
        B1 --> B2
        B2 -->|miss| B3 --> B4
        B2 -->|hit| B5["跳过推理"]
    end

    subgraph S4["④ index_stage"]
        I1["LanceStore::add_chunks<br/>（或 sync_lance_chunks 先删后写）"]
        I2["Bm25Index::add/replace_documents<br/>（1 次 commit，退避重试 5 次）"]
        I3["ensure_vector_index（全量后）"]
        I1 --> I3
        I2
    end

    E --> D1
    D2 -.->|跳过| X["不入库"]
    D1 --> C1
    C4 --> B1
    B1 --> I1
    B1 --> I2

    I1 --> OUT1[("LanceDB<br/>vectors 表 + IVF-PQ")]
    I2 --> OUT2[("BM25<br/>tantivy 倒排")]
    B4 --> OUT3[("embedding_cache.sqlite")]
    C4 -.->|id 契约| OUT1
    C4 -.->|doc_id| OUT2

    OUT1 --> R["检索出口<br/>hybrid_recall（向量∥BM25∥符号）<br/>→ RRF → Rerank → finalize"]
    OUT2 --> R
    OUT3 -.->|增量只重嵌变化 chunk| B1

    R --> F["Vec&lt;SearchHit&gt; → 前端 / LLM 上下文"]

    style S3 fill:#f0f9ff,stroke:#0369a1
    style S4 fill:#f6ffed,stroke:#389e0d
    style R fill:#fff7e6,stroke:#d46b08
```

---

## 7. 两条链路的优化切入点（现状基线）

### 7.1 Embedding 链路

| # | 现状 | 潜在优化方向 |
|---|---|---|
| 1 | Windows(ort) 各 128-条组**串行**推理，持全局 `Mutex<Session>` | 多 session / 流水线化（分词与上一批推理重叠） |
| 2 | `embed_chunks` 每批全量 `clone` 文本 | 改 `Cow`/复用 buffer，降 GC 压力 |
| 3 | 缓存键 = 最终文本哈希，标题路径微调 → 全量失效 | 键拆分（正文 hash + 前缀 hash 分离） |
| 4 | SQLite 单连接 `Mutex`，`put_many` 串行 | 批量事务合并 / WAL / 异步回填 |
| 5 | 查询端 FIFO 缓存（非 LRU） | LRU + 容量调优 |
| 6 | 截断兜底仅计数，尾部语义已丢 | 分块层提前保证（已有 Validator，关注 `truncated_chunks > 0` 的告警） |
| 7 | 分词 rayon 并行，但推理组间无重叠 | 双缓冲：组 N 推理时组 N+1 分词 |

### 7.2 BM25 链路

| # | 现状 | 潜在优化方向 |
|---|---|---|
| 1 | 每次写入 `Fields::from_schema(&Self::schema())` **重建一遍 schema**（含 12 次 `get_field` + 全部 tokenizer 注册判断） | schema/fields 进 `OnceLock` 复用（写入热路径） |
| 2 | `collect_hits` 逐 doc 读存储字段（`searcher.doc()` × top_k） | 需要时才读 display_text（延迟加载） |
| 3 | 归一化 = `raw / max(raw)`，**批次内相对值**，跨查询不可比 | 若要做分数阈值/跨查询比较需改为静态归一 |
| 4 | `build_msm_query` 每次查询重建 6 字段 × n 词的 BooleanQuery 树 | 查询对象缓存（同 query 复用） |
| 5 | `body_text()` 每次写入都做 `serde_json::parse(path_json)` + 字符串拼接剥离前缀 | 分块阶段预计算 body，写入侧零解析 |
| 6 | `path_write_lock` 的 `fs::canonicalize` 每次调用都做系统调用 | 调用方缓存 |
| 7 | 单 writer + 单 commit（Windows 文件锁权衡） | 批量路径已优化为 1 commit；可评估 `wait_merging_threads` 触发时机 |
| 8 | `text` 字段存**纯正文**但 `display_text` 存全文，索引体积双份 | 评估 display_text 是否可改为检索时回表读 LanceDB |
| 9 | 停用词为静态清单，`is_stopword` 每词线性查 60+ 项 | `HashSet` 化（微优化） |
| 10 | msm 空结果 → 宽松 OR 兜底会**破坏严格语义的预期**（有界例外） | 观察触发频率，考虑按查询类型分流 |

### 7.3 跨链路的公共改动风险

> 以下任一改动都会触发**全量重建**，优化时需明确代价：

- `CHUNK_IDENTITY_VERSION`（`mdgo-chunk-v2`）/ `build_document_chunks` 的哈希输入项
- `SCHEMA_VERSION`（BM25 v5）/ schema 字段增删改
- 分块参数 `chunk_size` / `chunk_overlap`（`chunk_params_version` → `stale` 标记）
- embedding 模型 / 维度（缓存键自动失效，但 LanceDB 主键维度不可变）

**建议**：优化前先跑 `bin/benchmark.rs` 建立基线（它输出 `planner/dense/bm25/symbol/rrf/rerank/finalize` 分段耗时与 Recall 指标），
改完再跑同一查询集对比 —— 仓库注释明确「每次修改 chunk/BM25/RRF/reranker/query planner/metadata 后都应跑一遍」。
