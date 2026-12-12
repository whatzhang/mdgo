# HTML 文件 Chunk 空字符与格式问题：修复方案 v2（评审修订版）

> 本版是 v1（`HTML chunk 空字符问题分析与修复方案.md`）经**对照真实代码逐条评审**后的修订终稿。
> 每条评审意见均给出结论（采纳 / 修订 / 拒绝）与代码依据；与代码事实冲突的表述已更正。
> 状态：方案定稿，待实施。

---

## 0. 评审结论总览（对评审意见的回应）

| 评审项 | 评审建议 | 结论 | 依据（代码事实） |
|---|---|---|---|
| 整体架构（原始 HTML 不动、索引阶段清洗） | 保留 | **采纳** | `DocumentLoader`（loader.rs）与 `chunk_document`（pipeline.rs:249）职责边界本就如此；预览用原始 `src.text` |
| R1 行内边界空格 | 不能无条件补空格 | **采纳（v1 此条设计错误）** | 见 §2.1 |
| R2 表格/列表先结构化再序列化 | 采纳方向，修订实现 | **采纳，按代码约束收敛** | `extract_table_headers` 依赖 GFM 头+分隔行（chunk_engine.rs:733-757），naive `|` 切分（:743-749）；`split_oversize_table` 假定前两行为表头（:776-777） |
| R3 空白折叠按节点类型 | Collapse/Preserve/Structural | **采纳** | v1 的 R3 会破坏 `<pre>` 代码（实证样本 `const b = 2;` 缩进被折叠） |
| R4 Unicode 白名单式处理 | 不整段删 U+200B–U+200F | **采纳（v1 此条过粗）** | ZWJ/ZWNJ 对阿拉伯/印度文字/Emoji 有语义 |
| R5 元信息不混入正文 | title→doc_title，description 暂缓 | **采纳** | `doc_title` 是 chunk metadata（lance.rs:112），只进 BM25 title 字段（bm25.rs:1109-1115），天然"frontmatter→HTML title→文件名"优先级 |
| P2 全局 normalize_text | 暂缓 | **采纳** | `normalize_chunks` 对**所有格式**生效（pipeline.rs:355 + token_budget.rs:35-46），改它影响 Markdown 代码缩进/PDF/EPUB |
| Readability 不作为默认路径 | 可选 + 质量检查 + 原始 HTML 回退 | **采纳** | 与 v1 P1 定位一致；补充"回退用原始 HTML" |
| 版本管理覆盖提取器版本 | 纳入参数指纹 | **采纳** | `chunk_params_version`（config.rs:93-110）加 `html-extractor-{N}` 常量；stale 机制强制全量重建（indexer.rs:1887-1895） |
| embedding_text 表格语义化（"表格：列A、列B…"） | 先实验后接入 | **修订为实验项，不进默认** | 与既有不变量测试 `table_headers_metadata_extracted_and_not_in_embedding`（chunk_engine.rs:958-1005）冲突：该测试断言列名在 embedding_text 中**恰好出现 1 次** |
| 评审未覆盖、代码实证发现的新缺陷 | — | **新增修复项** | 空 `HtmlBlock` 节点泄漏：html_ast.rs:143-145 对空内容 HtmlBlock **不跳过**，chunk_engine.rs:224-227 将其作为空块加入正文拼接 → 多余空行（`<template>/<canvas>/<video>` 等） |

**评审中值得商榷、按代码事实修正的两处：**
1. **"table_headers 从结构化数据直通，避免二次解析"**：方向对，但第一版不必改 `DocumentNode`/`Chunk` 公共接口（评审者自己也要求"不改变现有 Chunk 公共接口"）。既有 `extract_table_headers` 在 GFM 序列化正确后**自然生效**（它正是为 GFM 设计的），零接口改动。结构化元数据直通列为可选优化（§2.2 备注）。
2. **"R1 英文可配置启发式"**：同意作为**实验项**而非基础规则——HTML 语义下 `hello<strong>world</strong>` 浏览器渲染为 `helloworld`，补空格属于猜测作者意图，默认路径必须忠实。

---

## 1. 目标架构（三阶段拆分，职责独立）

```
Stage 1  HTML Semantic Extraction      html_ast.rs（DOM→DocumentNode + 结构序列化）
           原始 HTML → 结构化节点（标题层级 / 列表层级 / 表格结构 / 段落）
Stage 2  Text Sanitization & Normalization   text_sanitizer.rs（新）
           不可见字符白名单处理 + 按节点类型的空白策略（WhitespaceMode）
Stage 3  Semantic Chunking & Embedding chunk_engine.rs（**不改公共契约**）
           标题路径 / token 预算 / text vs embedding_text / table_headers
```

模块划分（与 v1 相比新增 `text_sanitizer.rs`，职责独立、可单测；不新增其他公共模块）：

```
core/document/
├── html_ast.rs          // Stage 1：DOM 语义提取 + 结构序列化（改造）
├── text_sanitizer.rs    // Stage 2：sanitize_invisible_chars + WhitespaceMode（新增）
├── html_clean.rs        // **本轮不接线**：Markdown 内嵌 HTML 清洗逻辑与输出保持原样；
│                        //   sanitize_invisible_chars 仅为未来统一预留，本轮不调用
├── chunk_engine.rs      // Stage 3：结构不变（仅验证；`split_table_row` 的影响见 §7）
└── token_budget.rs      // 不动 normalize_text（P2 暂缓）
```

**不变的边界**：`DocumentLoader` 不产出清洗文本；预览/渲染永远读原始 `src.text`；清洗只发生在 `chunk_document` 阶段（与 frontmatter 剥离、`html_clean` 完全同构）。

---

## 2. 修订后的处理规则

### 2.1 R1（修订）— 行内边界空格：默认**不补空格**，忠实 DOM

HTML 语义：`hello<strong>world</strong>` 渲染为 `helloworld`，`这是<strong>重要</strong>内容` 渲染为 `这是重要内容`。
`scraper::text()` 已保留源码中的显式空白文本节点，问题只在"压缩 HTML 无空白节点"时出现——而那种情况下**作者意图不可知**，补空格是猜测。

最终规则：
- 保留文本节点中的显式空白（现状即如此）；
- 行内元素边界**默认不产生**空格；
- 块级元素边界产生结构分隔符（`\n`）；
- 表格单元格 / 列表项等**结构语义明确**的节点主动产生分隔符（`|` / `\n` + 缩进）；
- 英文补空格启发式：**实验项**（P3），不进默认路径。

测试契约（按评审拆 4 条，全部进 `html_ast.rs` 单测）：

| 测试 | 输入 → 预期 |
|---|---|
| `inline_explicit_space_preserved` | `hello <strong>world</strong>` → `hello world` |
| `inline_chinese_glued` | `这是<strong>重要</strong>内容` → `这是重要内容`（不插空格） |
| `inline_english_glued` | `hello<strong>world</strong>` → `helloworld`（忠实渲染） |
| `block_boundary_separated` | 两个 `<p>` → 块间有 `\n` 分隔（由引擎 `\n\n` 保证） |

### 2.2 R2（修订）— 表格/列表：先结构，后序列化；不虚构表头；单元格转义

**提取阶段**（html_ast.rs 内，临时结构，不改 `DocumentNode`）：

```
struct HtmlTable { headers: Option<Vec<String>>, rows: Vec<Vec<String>> }
struct HtmlListItem { text: String, children: Vec<HtmlListItem> }
```

- 表头识别优先级：`<thead>` > `<th>` > `scope="col"/"colgroup"`；**无明确表头 → `headers: None`**。
- 列表保留层级（3~5 层嵌套实证）。

**序列化阶段**（html_ast.rs 内，产出 GFM/缩进文本）：
- 有表头：`| 列A | 列B |` + `| --- | --- |` + 数据行 → 既有 `extract_table_headers`（chunk_engine.rs:733）直接生效；
- **无表头：不生成分隔行**（数据行序列化）→ `extract_table_headers` 诚实返回 `None`；
- **单元格转义**：内嵌 `|` → `\|`；内嵌换行/`<br>` → 空格。
  - 配套：新增 `split_table_row(line) -> Vec<&str>`（按**未转义** `|` 切分），统一替换 4 处 naive 切分：
    `is_gfm_separator_row`（chunk_engine.rs:711）、`extract_table_headers`（:743-749）、
    `split_oversize_table`（:768-809）、`TableReSplitStrategy`（token_budget.rs:232）。
- 列表：`- 外层一` / `  - 内层甲`（空格层级缩进），不再拍平为 `外层一内层甲内层乙外层二`。

**备注（可选优化，不进第一版）**：表格结构化元数据直通 `Chunk.table_headers`，绕开 GFM 二次解析。
第一版依赖"序列化正确 → 既有 `extract_table_headers` 生效"，零公共接口改动、复用已测代码；
待 GFM 管道稳定后再评估直通改造。

### 2.3 R3（修订）— 空白策略按节点类型（WhitespaceMode）

```
enum WhitespaceMode { Collapse, Preserve, Structural }
```

| 节点 | 模式 | 行为 |
|---|---|---|
| `p`、标题、无块子 `div/section/span` 等内联容器 | Collapse | 连续空白 → 单空格（**含源码换行与缩进**，解决"段内多换行+行首缩进"） |
| `pre` / `code` | Preserve | 换行与缩进原样保留（代码可读性/语义） |
| `li` / `td` / `th` | Structural | 内容按 Collapse 处理，结构边界产生 `\n` / ` \| ` |
| `blockquote` | Collapse + 保留引用段落层级 | 段间 `\n` 分隔 |
| `br` | Structural | → `\n` |
| `script / style / noscript / svg / form / footer / aside`（既有排除，html_ast.rs:98-99）| 排除 | 不进入正文 |

**新增排除（代码实证的漏洞）**：html_ast.rs:143-145 对**空内容 `HtmlBlock`** 不跳过
（`content.is_empty()` 且 kind 为 `html` 时仍入树），chunk_engine.rs:224-227 将其作为空块
拼入正文（`"\n\n"` join 产生多余空行）。修复：`template / canvas / video / audio / picture / object / embed / map / area` 加入排除名单，且空内容 HtmlBlock 与 `p` 同规则（跳过）。

### 2.4 R4（修订）— 不可见字符白名单式处理

`sanitize_html_text()` 是**有明确规则的字符处理函数**，不是"不可见字符大扫除"：

| 字符 | 处理 |
|---|---|
| U+200B ZWSP、U+00AD SHY、U+2060 WJ、U+FEFF BOM（含非开头）、U+2061–U+2064、U+2066–U+2069 | **删除** |
| U+00A0 NBSP、U+202F NNBSP、U+3000 全角空格 | **转普通空格** |
| U+200C ZWNJ、U+200D ZWJ | **默认保留**（阿拉伯/印度文字/Emoji 序列语义） |
| U+200E LRM、U+200F RLM | **默认保留**（方向控制单独策略，暂不处理） |

复用：`sanitize_invisible_chars` 本轮**只接入 HTML 提取路径**（html_ast.rs）；
`html_clean.rs`（Markdown 内嵌 HTML 清洗）**不接线、输出不变**——统一口径是设计意图，
待 HTML 路径验证稳定后再评估对 Markdown 的扩展（届时单独 bump 版本并重新评测）。

### 2.5 R5（修订）— 元信息：title 进 doc_title，description 暂缓

- `<title>` → `doc_title`：走**既有 metadata 通道**（pipeline.rs:377-387 的注入逻辑扩展一个 HTML 来源），
  **不进 `text` / `embedding_text`**；BM25 title 字段消费（bm25.rs:1109-1115），缺失时回退文件名主干（`file_title`）。
- 优先级天然成立：frontmatter（HTML 无）→ HTML title → 文件名（bm25.rs:1109 的 `doc_title.or(file_title)` 链）。
- `<meta name="description">`：**暂不提取**（`DocumentChunk` 无对应字段；避免每 chunk 重复污染向量/BM25 词频），列为 P1-3 独立增强。

### 2.6 P2（暂缓）— 不动 `normalize_text`

`normalize_chunks` 对**所有格式**生效（pipeline.rs:355），`normalize_text`（token_budget.rs:35-46）
若加入空白折叠/行首缩进剥除，会破坏 Markdown 缩进代码块、PDF 版面换行、EPUB 段落。
**决定：P2 整体暂缓**。只产出 `sanitize_invisible_chars`（跨格式安全）供未来按格式自选接入；
空白规范化由各解析器按自身语义决定（HTML 走 WhitespaceMode，Markdown/PDF/EPUB 不动）。

---

## 3. 版本管理与全量重建

- `IndexerConfig::chunk_params_version()`（config.rs:101-109）格式串追加稳定常量：
  `budget-v2:{CHUNK_IDENTITY_VERSION}:{model}:{window}:{chunk_size}:{chunk_overlap}:registry-{N}:html-extractor-{M}`；
  提取器/清洗器任一逻辑变化 → bump `M` → 与索引 `IndexMeta.chunk_params_version` 不一致 → stale
  （indexer.rs:1887-1895）→ UI 提示"分块参数已变更，请重建索引"（全量重建，旧 chunk 全量替换）。
- 增量索引不会混用新旧 chunk：全局参数不匹配时按既有机制要求全量重建（见
  `docs/文档解析与索引管线（Plan B v2）功能说明.md` §4.2）。
- embedding 缓存：文本变 → 内容哈希变（utils.rs:712-765，doc_title 也参与）→ 旧向量自动失效。

---

## 4. 测试与量化验证（修订版）

### 4.1 语料（新增 8 类形态，覆盖评审补充 + 代码实证漏洞）

| 样本 | 覆盖 |
|---|---|
| `minified.html` / `pretty_printed.html` / `zero_width.html` / `nested.html`（v1 已有） | A1/A2/A3/A4 |
| `code_block.html`（`<pre><code>` 缩进/换行） | R3 Preserve、code_block_integrity |
| `headerless_table.html`（无 `<thead>/<th>`） | 不虚构表头 |
| `escaped_cell.html`（单元格含 `\|`、`<br>`、链接） | 转义、GFM 不破坏 |
| `empty_nodes.html`（空 `<p>`/`<div>`/`<template>`/`<canvas>`） | 不产空 chunk |
| `figure.html`（`<figure><img><figcaption>`） | alt + 说明保留 |
| `deep_list.html`（3~5 层嵌套） | list_structure_retention |
| `broken_html.html`（标签不闭合/嵌套异常） | 不 panic、尽量恢复（html5ever 容错） |
| `multilingual.html`（中文/英文/阿拉伯文/Emoji/ZWJ） | BGE-M3 多语言回归 |
| 现有 `corpus_general/web/如何阅读一本书笔记方法.html` | 干净样本反回归 |

### 4.2 V0 单测不变量（先红后绿，全部进 html_ast.rs / text_sanitizer.rs / chunk_splitter.rs）

评审 5.1 全部采纳，合并为：

- `no_invisible_chars_in_html_chunks`（白名单处理后残留 = 0）
- `no_source_indent_in_html_chunks`（段内无源码缩进残留；**`<pre>` 除外**）
- 行内空格 4 契约（§2.1 表）
- `html_table_headers_restored`（有表头 → 真实列名）
- `headerless_table_no_fake_headers`（无表头 → `table_headers = None`，且**不虚构分隔行**）
- `table_cell_pipe_escaped`（含 `|` 的单元格不破坏 GFM；`split_table_row` 正确）
- `html_list_hierarchy_preserved`（嵌套层级完整，不拍平）
- `pre_code_block_integrity`（`<pre>` 缩进/换行保真）
- `br_and_img_alt_preserved`（`<br>`→`\n`；`<img alt>`/`figcaption` 进入正文）
- `empty_html_nodes_no_chunks`（空节点不产空块/多余空行；template/canvas 排除）
- `broken_html_no_panic`（无效 HTML 不 panic）
- `multilingual_chars_preserved`（阿拉伯文/Emoji/ZWJ 序列不被破坏）
- 旧测试全绿（`heading_nesting_matches_markdown_convention` 等）

### 4.3 V1 语料级量化（`benchmark --audit-chunks --json`，同语料改前/改后）

主指标（替换 v1 的 char_coverage 主导地位）：

| 指标 | 定义 | 目标 |
|---|---|---|
| `invisible_chars_total` | 全语料不可见字符残留 | **0** |
| `paragraph_whitespace_anomaly` | 段内"换行+行首缩进"块数 | **0** |
| `table_header_extraction_rate` | 有表头表格中 `table_headers` 命中率 | **100%** |
| `list_structure_retention` | 嵌套列表层级保留率 | 100% |
| `code_block_integrity` | `<pre>` 缩进/换行保真（对比源） | 100% |
| `empty_chunk_ratio` | 空块 / chunk 总数 | **0** |
| `visible_text_retention` | 块正文字符 / **可见文本**字符（排除标签/script/style 后）| ≥0.9（overlap 略 >1）|
| `embedding_token_overhead` | （清洗后 embedding 输入 token − 有效可见文本 token）/ 有效可见文本 token | 下降且信息不损（与检索评测联动判读）|
| `char_coverage`（对原始 HTML） | 保留为**参考**指标，不作主要判据 | 提升即可 |

`ChunkAuditReport`（indexer.rs:5738）扩展上述新字段；`visible_text` 字符数由 Stage 1 提取时
同源计数（天然排除标签/script/style）。

### 4.4 V2 检索评测（端到端，红线）

- 新增 HTML 查询对：表格列名、行内加粗词、含 ZWSP 词、列表项词、`figcaption` 词。
- 跑 `benchmark`（Recall@5/10/20、MRR、NDCG@5/10）改前/改后：
  - 预期：列名命中 miss→hit；被 `\u{200b}` 隔断的词恢复命中；多语言查询不降。
  - **红线**：既有 4 套 queries（`queries_general/phrase/robust` + `queries`）全部不降。
- `embedding_token_overhead` 下降必须伴随检索指标不降（防"删结构降 token"假阳性）。

### 4.5 V3 抽样人工验收

真实 HTML（书签导出 / 网页另存 5~10 个）chunk 文本抽检：无不可见字符、列表/表格结构可读、
`<pre>` 完整、段内无源码缩进、行内词忠实（中文粘连 / 英文按渲染语义）；输出前后对照表。

---

## 5. 实施顺序（采纳评审 7 阶段，微调）

1. **回归测试固化**：8+2 类样本 + V0 失败测试 + 保存改前真实管线审计报告（`--audit-chunks --json`）。
2. **Stage 1 结构化提取**（html_ast.rs）：替换裸 `text()` 拼接；行内/块级识别；列表层级；表格结构
   （表头识别 + 转义）；`br`/`img alt`/`figcaption`；扩展排除名单（template/canvas/video/audio…）；
   空 HtmlBlock 跳过。
3. **Stage 2 文本规范化**（text_sanitizer.rs）：`sanitize_invisible_chars`（白名单）+ `WhitespaceMode`；
   只接入 HTML 提取路径（html_clean.rs 本轮不接线）；提取 `<title>` → doc_title。
4. **Stage 3 接入**：验证 chunk 引擎契约（text/embedding_text 分工、`table_headers`、TokenBudgetValidator
   超限重切/显式截断）；`split_table_row` 统一 4 处 GFM 切分。
5. **版本 + 全量重建 + 检索评测**：bump `chunk_params_version`（config.rs 格式串）；全量重建 HTML 样本；
   对比 BM25/向量/混合检索；4 套既有评测不退化红线。
6. **Readability 增强（P1）**：可选路径 + 质量检查（空/过短/结构丢失）+ **失败回退原始 HTML 的 DOM 提取**。
7. **实验项（P3，不进默认）**：英文行内补空格启发式；HTML 表格 embedding_text 语义化
   （与 `table_headers_metadata_extracted_and_not_in_embedding` 不变量冲突，需独立开关与对照实验）；
   meta description 字段。

---

## 6. 风险与回滚

| 风险 | 缓解 |
|---|---|
| 结构化序列化改变既有 `extract_table_headers`/`split_oversize_table` 行为 | `split_table_row` 统一 helper + V0 覆盖；Markdown 路径行为不变（helper 对无转义输入与现状等价） |
| 清洗过度丢失语义 | 默认路径只做"空白/边界/结构"，不做正文重写（readability 是可选开关）；P1 质量检查 + 原始 HTML 回退 |
| 全量重建成本（分钟级） | 一次性；`只重建 <类型>` 先用 HTML 类型验证（版本 bump 后首轮全量） |
| 多语言字符被误删 | R4 白名单保留 ZWJ/ZWNJ/LRM/RLM；`multilingual_chars_preserved` 单测 + BGE-M3 多语言检索评测 |
| 与既有 423+ 测试冲突 | V0 先红后绿；P2 不动 normalize_text（回归面收窄到 HTML 单格式） |

---

## 7. 与 v1 的差异摘要

| 项 | v1 | v2（本版） |
|---|---|---|
| R1 行内空格 | 无条件补空格 | 默认不补，忠实 DOM；英文启发式降为实验项 |
| R2 表格 | 文本拼接 + GFM 字符串 | 先结构化（表头识别、不虚构）、单元格转义、`split_table_row` 统一切分 |
| R2 列表 | 换行分隔 | 嵌套层级保留（缩进序列化） |
| R3 空白折叠 | 一刀切折叠 | `WhitespaceMode`（Collapse/Preserve/Structural），`<pre>` 保真 |
| R4 Unicode | 删 U+200B–U+200F | 白名单：删 ZWSP/SHY/WJ/BOM/2061-2064/2066-2069；NBSP 族转空格；保留 ZWJ/ZWNJ/LRM/RLM |
| R5 元信息 | title+description → doc_title | title → doc_title（metadata 通道）；description 暂缓 |
| P2 normalize_text | 全局改造 | 暂缓；只产跨格式安全的 `sanitize_invisible_chars` |
| 新增 | — | 空 HtmlBlock 泄漏修复；扩展排除名单；`visible_text_retention`/`embedding_token_overhead` 指标 |
| 架构 | 清洗集中在 html_ast | 三阶段拆分 + `text_sanitizer.rs`（职责独立） |

---

## 8. 影响面确认（其他格式 chunk / embedding 零影响声明）

**结论：按 v2 定稿的作用域实施，非 HTML 文件的 chunk 文本与 embedding 输入完全不变。**
依据为代码路由事实：

| 改动项 | 生效范围 | 代码依据 |
|---|---|---|
| Stage 1 结构化提取（html_ast.rs） | **仅 `html` / `htm`** | `chunk_document` 仅在 `is_html` 分支调用 `get_splitter("html")`（pipeline.rs:259,309-313）；其余扩展名走各自 splitter（chunk_splitter.rs:1569-1586）；`DocumentForm::Html` 仅注册给 html/htm（filekind.rs:301-310） |
| Stage 2 sanitize / WhitespaceMode | **仅 HTML 提取路径** | 只从 html_ast.rs 调用；`html_clean.rs`（Markdown 路径，唯一调用点 pipeline.rs:287 位于 `if is_md`）**本轮不接线、输出不变** |
| R5 `<title>` → doc_title | **仅 HTML** | 提取发生在 HTML 解析器内；Markdown 仍走 frontmatter（pipeline.rs:377-387） |
| `split_table_row` 统一 GFM 切分 | 见下方 §8.1 说明 | `extract_table_headers`/`split_oversize_table`/`TableReSplitStrategy` 是 Markdown 与 HTML 表格**共享**函数 |
| `normalize_text` / `TokenBudgetValidator` / `SemanticChunkEngine` | **不动** | P2 暂缓（token_budget.rs:35-46）；Stage 3 仅验证（chunk_engine.rs 无结构性改动） |
| 版本串 bump（config.rs:101-109） | 全局索引**失效标记**，非内容变化 | 见 §8.2 |

### 8.1 `split_table_row` 对 Markdown 表格的唯一交集

三个共享函数（chunk_engine.rs:711/733/767、token_budget.rs:232）以 `|` 切分表格行。
统一为按**未转义** `|` 切分的 `split_table_row` 后：

- **普通 Markdown 表格（单元格不含 `\|`）**：输出与现状**逐字节相同**（无转义输入下两种切分等价）——对现有索引内容零影响。
- **含 `\|` 的 Markdown 表格（罕见）**：当前是**解析错误**（naive 切分把 `\|` 当列分隔），
  统一后从"错误"变为"正确"（`table_headers` 元数据与超长表格重切修正）。属修复，非回归。
- 若要求**严格零交集**，可改为"仅 HTML 表格走新 helper、Markdown 走原逻辑"——但 chunk 引擎
  无法区分表格来源，代价是维护两套切分逻辑。**建议接受该交集**（正常表格字节不变 + 修复一个
  既有 bug），并由 V0 的 `table_cell_pipe_escaped` 与既有 Markdown 表格测试双面钉死。

### 8.2 唯一"波及"：一次全量重建（触发所有格式重新索引，但内容不变）

- 版本串 bump → `params_version_mismatch`（indexer.rs:1887-1895）→ 整库标记 stale → UI 提示
  "分块参数已变更，请重建索引"，需要**一次全量重建**。
- 这次重建对**非 HTML 文件不改变任何 chunk 文本 / embedding 输入**（代码路径未变）；
  embedding 内容哈希缓存（pipeline.rs:434-456）对未变化文本直接命中 → **不重新推理**，
  重建主要成本是重读文件 + 缓存查找，远低于首次索引。
- 该行为与既有"分块参数变更"口径一致（`docs/文档解析与索引管线（Plan B v2）功能说明.md` §4.2）。

**一句话**：HTML 修复只改 HTML 的 chunk/embedding；其他格式唯一受到的影响是一次
内容不变的全量重建（可预测、一次性、有缓存兜底）。
