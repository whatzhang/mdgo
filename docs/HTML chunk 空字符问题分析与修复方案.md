# HTML 文件 Chunk 空字符与格式问题：分析与修复方案

> 范围：mdgo 全量索引链路中 **HTML 文件**的清洗 / 分块 / embedding 三段。
> 状态：分析完成，方案待评审。本文档的结论全部经过**实证**（真实管线 `benchmark --audit-chunks` +
> 与生产代码逐行一致的独立复现工程），不是推测。

---

## 1. 全量索引链路（HTML 文件路径）

```
HTML 文件字节
  → DocumentLoader::load_document            （core/document/loader.rs）
  │    Converter::Plain：UTF-8 直读，frontmatter=false，source_kind="markdown"（filekind.rs:301-310）
  │    HTML 是直读格式，不进转换缓存
  → pipeline::chunk_document                 （core/pipeline.rs:249）
  │    is_md=false → 跳过 frontmatter 解析，跳过 html_clean（清洗仅对 Markdown 家族生效）
  │    is_html=true → html_render_matcher 判定（indexer.rs:4556，htmlCodeShowBlacklist）
  │      未命中黑名单目录 → 直接放弃（不索引）；命中/未配置 → HtmlChunkSplitter
  │    HtmlChunkSplitter                     （core/db/chunk_splitter.rs:920）
  │      ├─ HtmlDocumentParser               （core/document/html_ast.rs，scraper）
  │      │     → DocumentNode 树（标题层级 + 块级节点）
  │      └─ SemanticChunkEngine              （core/document/chunk_engine.rs）
  │            → Chunk[]（text=上下文文本 / embedding_text=紧凑标题路径+正文）
  │    normalize_chunks + TokenBudgetValidator（core/db/token_budget.rs:35,314）
  │      → BOM 前缀剥离、行尾空白、\r\n→\n；token 预算超限重切/显式截断
  → utils::build_document_chunks             → DocumentChunk[]
  → pipeline::embed_chunks                   （core/pipeline.rs:399）
  │    向量化文本 = chunk.embedding_text（无则退 text）；BGE-M3 本地推理 1024 维
  │    内容哈希缓存（文本变 → 哈希变 → 旧缓存自动失效，无需手工处理）
  → write_chunks                             → LanceDB 向量 + tantivy BM25
```

**关键事实**：对独立 `.html` 文件，"清洗"环节**实际不存在**——`html_clean.rs`
（仓库里唯一的 HTML 标签清洗）只在 `is_md`（Markdown 家族）分支执行（pipeline.rs:284-291），
HTML 文件的文本**提取即入库**，提取层 `html_ast.rs` 是唯一的"清洗"。

---

## 2. 问题实证（复现数据）

### 2.1 提取层复现（与 html_ast.rs 逐行一致的独立工程）

| 现象 | 实测 chunk 文本 | 根因编号 |
|---|---|---|
| 行内元素词间粘连 | `正文第一句加粗和第二句斜体结尾`（`<strong>`/`<i>` 无空格） | A1 |
| 链接词粘连 | `第二段链接内容`（`<a>` 前后无空格） | A1 |
| 嵌套列表拍平 | `外层一内层甲内层乙外层二`（3 层 `<li>` 全粘连） | A1 |
| 表格结构拍平 | `列A列B值1值2`（无行/列分隔 → `table_headers` 提取失效） | A1 |
| 源排版空白内嵌 | `这是第一行内容⏎··继续第二行，行内标记⏎··第三行收尾。`（内部换行=6、连续空格段=3） | A2 |
| 不可见字符残留 | `这是⟦zwsp⟧一段⟦zwsp⟧…⟦nbsp⟧⟦nbsp⟧…⟦shy⟧⟦bom⟧`（不可见字符=9） | A3 |
| `<br>`/`<img>` 无语义 | `尾部图片后换行后文字`（`<br>` 不转 `\n`；`<img>` 含 alt 文本也整体丢失） | A4 |

（`⟦zwsp⟧`=U+200B 零宽空格、`⟦nbsp⟧`=U+00A0、`⟦shy⟧`=U+00AD 软连字符、`⟦bom⟧`=U+FEFF、`⏎`=换行、`·`=空格）

### 2.2 真实管线审计（`benchmark --audit-chunks`，4 个问题形态 HTML 样本）

```
文件          : 扫描 4 / 入库 4 / 跳过 0
chunk 总数    : 5       空块=0 无embedding_text=0 截断=0 重切=0
字符覆盖率    : 0.269（块正文/源文档）—— 标签剥离后正文占比过低，结构信息大量丢失
chunk 类型    : {"list": 2, "paragraph": 2, "table": 1}
```

---

## 3. 根因分析

### 3.1 提取层根因（`core/document/html_ast.rs`）

全文提取全部基于 `scraper::ElementRef::text()`——它只按 DOM 顺序**直接拼接文本节点**，
不感知元素边界、空白语义、块级结构。具体：

- **A1 无元素边界空格**：行内元素（`strong/em/a/span/b/i`…）之间、`<li>` 之间、`<table>` 单元格之间
  若源码无空白文本节点，则词直接粘连（minified/压缩 HTML 的常态）。
- **A2 源码排版空白原样保留**：段落内源码换行 + 缩进（pretty-printed HTML 的常态）进入正文，
  产生"段内多换行 + 行首缩进空格"——即"大量的空字符"。
- **A3 不可见字符不清理**：U+200B（ZWSP）、U+00A0（`&nbsp;`）、U+00AD（软连字符）、
  中间 U+FEFF、U+3000 全角空格、U+202F 窄空格全部原样进入 chunk 与 embedding 输入。
  它们不被 `trim()` 处理（非 White_Space），也不被 `normalize_text` 清理。
- **A4 空元素无语义**：`<br>` 不转 `\n`；`<img alt>` 文本完全丢失（scraper `text()` 不含属性）。
- **A5 表格/列表结构拍平**：`<table>` 作为叶子块取整棵子树文本 → 无 GFM 结构 →
  `chunk_engine::extract_table_headers`（chunk_engine.rs:733）找不到分隔行 → `table_headers=None`；
  列表项同理。

### 3.2 链路层根因

- **C 清洗层缺位**：`html_clean.rs` 仅对 Markdown 生效（pipeline.rs:284-291），独立 HTML 不走任何清洗。
- **B 规范化不足**：`normalize_text`（token_budget.rs:35-46）只做 BOM 前缀剥离 + 行尾空白 + `\r\n→\n`，
  不折叠段内空白、不清不可见字符。
- **D 元信息丢弃**：只遍历 `<body>`，`<title>` / `<meta name="description">` 的检索价值被丢弃。

### 3.3 影响面

- **BM25**：词被 `\u{200b}` 等隔断、被粘连改写 → 查询词无法命中（如"加粗""列A"）。
- **embedding**：不可见字符与粘连词占 token 预算、稀释语义（BGE-M3 1024 窗口）；
  同一含义在不同 HTML 里呈现不同粘连形态 → 向量一致性差。
- **上下文展示**：`text` 直接进 LLM 上下文与前端展示（检索命中片段）→ 用户可见"格式不正确"。
- **table_headers 元数据**：拍平后失效 → 按列名检索/展示退化。

---

## 4. 最优技术方案

### 4.0 原则

1. **只动索引文本，不动预览**：预览/渲染仍用原始 `src.text`（`DocumentLoader` 唯一入口不变），
   清洗发生在 `chunk_document` 阶段——与现有 frontmatter 剥离、Markdown `html_clean` 完全同构
   （loader.rs:18-23 注释即为此而设）。
2. **统一口径**：Markdown 内嵌 HTML 清洗（`html_clean.rs`）与独立 HTML 提取共用同一份
   "不可见字符清理 + 空白折叠"函数，避免两套实现漂移。
3. **可回滚**：清洗是纯函数、只改文本 → 全量重建即可回滚；不引入新表、新字段。

### 4.1 P0 — 修复提取层（根治字符污染，收益最大）

在 `HtmlDocumentParser`（html_ast.rs）中放弃裸 `el.text()` 拼接，改为**块级结构感知的
纯文本提取**。仓库已有成熟参照：`core/agent/tools/mod.rs:3246`（webfetch）与
`core/knowledge/bookmark/enrichment.rs:527` 都实现了 `readability → ammonia → htmd` 的
"网页 → 干净 Markdown"链，直接复用其思路与工具（依赖已在 Cargo.toml：`scraper/ammonia/readability/htmd`）。

具体规则（按优先级）：

| 规则 | 行为 | 解决的问题 |
|---|---|---|
| R1 行内边界空格 | 拼接相邻文本节点时，若前一节点不以空白结尾、后一节点不以空白开头 → 补一个空格（HTML 渲染的空白折叠语义） | A1 |
| R2 块级结构保留 | `<ul>/<ol>`：每个 `<li>` 独立成行（嵌套保留层级缩进）；`<table>`：行间 `\n`、单元格间 ` \| `（GFM 兼容）；`<br>` → `\n`；`<img alt>` → 保留 alt | A1/A4/A5 |
| R3 源码空白归零 | 块内文本按"文本节点序列"提取后做**空白折叠**（连续空白 → 单空格），段内源码换行/缩进不进入正文；块与块之间仍由 chunk 引擎统一 `\n\n` 连接 | A2 |
| R4 不可见字符清理 | `sanitize_html_text()`：删除 `\u{200B}-\u{200F}`、`\u{2060}`、`\u{FEFF}`（含非开头）、`\u{00AD}`、`\u{202F}`；`\u{00A0}`/`\u{3000}` → 空格 | A3 |
| R5 元信息 | `<title>` + `<meta name="description">` → `doc_title`（与 Markdown frontmatter 对齐，进 BM25 title 字段） | D |

**产出契约（保持不变）**：`DocumentNode` 树结构与 `chunk_type`（paragraph/code/table/list/quote/heading）
不变；`text`/`embedding_text` 内容变为清洗后文本；`table_headers` 恢复生效（R2 给出 GFM 结构）。

### 4.2 P1 — 正文提取增强（可选）

对 HTML 先尝试 `readability` 主内容提取（去除真实页面的导航/版权噪音——当前只跳过
`footer/aside/nav` 标签，对复杂页面不够）；提取失败降级回 P0 的结构化提取。
（注意 `readability` 会丢 `<pre>`/`<table>` 结构，故作为**可选增强**而非 P0 默认路径。）

### 4.3 P2 — 规范化层补强（全格式统一）

`normalize_text`（token_budget.rs:35）增加：段内空白折叠（连续 `\n` 归并、行首缩进剥除）
+ 不可见字符清理（与 P0 同一 `sanitize_html_text` 函数）。只作用于索引文本；预览不受影响。

### 4.4 工程约束（必须落实）

1. **触发全量重建**：清洗逻辑变化 = 索引文本变化 → 必须 bump 分块参数版本
   （`chunk_params_version`，见 `retrieval_eval/corpus_general/.mdgo/lancedb/index_meta.json`），
   使 UI 出现"分块参数已变更，请重建索引"（已有机制，见 `docs/文档解析与索引管线（Plan B v2）功能说明.md` §4.2）。
2. **embedding 缓存自动失效**：文本变 → 内容哈希变 → 旧向量缓存不命中（P0-5 机制），无需额外处理。
3. **回归防线先行**：在改动前先把第 5 节 V0 的不变量测试写进 `html_ast.rs` / `chunk_splitter.rs`，
   用失败证明问题存在，再让实现转绿。

---

## 5. 验证量化方案

### 5.0 测试语料（建议纳入 `retrieval_eval`）

覆盖 6 种形态的 HTML 样本集（问题形态 + 干净形态）：

| 样本 | 覆盖根因 |
|---|---|
| `minified.html`（压缩、行内无空格、内联 table） | A1/A5 |
| `pretty_printed.html`（格式化缩进、段内跨行） | A2 |
| `zero_width.html`（ZWSP / `&nbsp;` / 软连字符 / 中间 BOM） | A3 |
| `nested.html`（嵌套列表 + `<br>`/`<img>` + quote） | A1/A4 |
| `corpus_general/web/如何阅读一本书笔记方法.html`（现有干净样本，反回归） | 全链路回归 |
| 书签导出 / 真实网页另存（抽样 5~10 个） | 真实形态 |

### 5.1 V0 — 单测不变量（改动前建立，先红后绿）

在 `html_ast.rs` / `chunk_splitter.rs` 新增（输入为上述样本）：

| 测试 | 断言 |
|---|---|
| `no_invisible_chars_in_html_chunks` | 任意 chunk 文本不可见字符计数 = 0 |
| `no_source_indent_in_html_chunks` | chunk 内无"换行后跟缩进空格"的行 |
| `inline_boundary_space_preserved` | `<strong>加粗</strong>` 前后保留空格 |
| `html_table_headers_restored` | `<table>` chunk 的 `table_headers` = 真实列名（现有 `table_headers_metadata_extracted_and_not_in_embedding` 的 HTML 版） |
| `html_list_items_separated` | 嵌套 `<li>` 不粘连、有可读分隔 |
| `br_and_img_alt_preserved` | `<br>` → 换行；`<img alt>` 文本进入 chunk |
| 旧测试全绿 | `heading_nesting_matches_markdown_convention`、`inline_container_preserves_bare_text` 等不回归 |

### 5.2 V1 — 语料级量化（真实管线，`benchmark --audit-chunks --json`）

同一语料跑改前/改后两版，指标对比（**改前基线已实测**）：

| 指标 | 改前基线 | 目标 |
|---|---|---|
| 不可见字符总数（全语料） | `zero_width` 样本 9 | **0** |
| 段落内部换行数（`pretty` 样本） | 6 | ≤1（仅块间分隔） |
| 连续空格段（`pretty` 样本） | 3 | **0** |
| `table_headers` 命中率 | 0%（`列A列B值1值2` 提取失败） | 100% |
| 空块 / 截断 / 重切 | 0 / 0 / 0 | 保持 0（清洗不得引入新的超限） |
| `char_coverage` | 0.269 | 提升（正文占比恢复合理区间；注意不可盲目追 1.0——标签本就不该入正文，覆盖率是"信息保留"的代理指标） |

扩展 `ChunkAuditReport` 新增持续监控指标：`invisible_chars_total`、`table_headers_extracted`、
`paragraph_internal_newlines_gt_1`（段内多换行块计数，健康态 0）。

### 5.3 V2 — 检索质量评测（端到端回归）

1. `retrieval_eval` 增加 HTML 查询对：针对列表项词、表格列名（如"列A"）、行内加粗词、
   含 ZWSP 的词（如"零宽空格"）。
2. 跑 `benchmark`（Recall@5/10/20、MRR、NDCG@5/10）改前/改后对比：
   - 预期改善：表格列名命中从 miss → hit；被 `\u{200b}` 隔断的词恢复命中。
   - **反回归红线**：既有 4 套 queries（`queries_general/phrase/robust` + 原 `queries`）全量通过，指标不降。

### 5.4 V3 — 抽样人工验收

对真实 HTML（docs 内 HTML、书签导出 HTML）做 chunk 文本抽检清单：
无不可见字符、列表/表格结构可读、段内无源码缩进、行内词不粘连；输出前后对照样例表。

---

## 6. 风险与回滚

| 风险 | 缓解 |
|---|---|
| 清洗过度丢失语义（如 readability 误删正文） | P0 默认走结构化提取（只修空白/边界/结构），readability 仅在 P1 作为可开关增强 |
| 全量重建成本（分钟级） | 一次重建；`只重建 <类型>` 机制可先用 HTML 类型验证（§4.2 前提是 bump 后先全量） |
| 与现有 423+ 测试冲突 | V0 先红后绿；P2 规范化改动影响所有格式，需跑全量 `cargo test` + 4 套检索评测 |
| 表格 GFM 化改变 `table_headers` 语义 | R2 只加行/列分隔符，不改变"表头 = 首行 + 分隔行"判定契约；V0 断言钉死 |

---

## 7. 附录：复现工具

独立复现工程（与生产 `html_ast.rs` 逐行一致，仅依赖 `scraper`）位于
`%TEMP%\mdgo_html_repro`；输入为 5.0 语料时输出第 2.1 节全部证据。
实施阶段可将其整理为 `tauri/src-tauri/tests/html_extraction_contract.rs` 并入 CI。
