# HTML Chunk 清洗修复：实施与 Code Review 报告

> 对应方案：`docs/HTML chunk 清洗修复方案 v2（评审修订版）.md`
> 审查对象：本次修改的全部代码（8 个文件 + 1 个新模块）。
> 审查方式：挑剔型逐行审查 + 链路入口/出口闭环核对 + 接壤逻辑回归评审 + 量化测试。
> 结论：**实现完成，全量测试 900 passed / 0 failed；量化指标达标；审查发现的 3 个问题已修复并复测。**

---

## 1. 变更清单

| 文件 | 变更 | 作用 |
|---|---|---|
| `core/document/text_sanitizer.rs` | **新增** | 不可见字符白名单清洗、空白折叠、审计计数、缩进残留判定 |
| `core/document/html_ast.rs` | **重写提取层** | DOM 语义提取（行内/块级/列表层级/表格 GFM/pre 保真/br/img alt）、`<title>` 元信息、排除名单扩展、空 HtmlBlock 过滤 |
| `core/db/chunk_splitter.rs` | 改 `HtmlChunkSplitter` + 量化测试 | `parse_with_meta` + `doc_title` 注入；新增 `html_quality_tests`（3 个量化断言） |
| `core/document/chunk_engine.rs` | 表格切分统一 | `split_table_row`（转义 `\|`）、`is_gfm_separator_row` 复用、无表头表格不虚构表头、`join_table_piece` |
| `core/db/token_budget.rs` | 表格重切同步 | `TableReSplitStrategy` 与引擎同口径（无表头表格按数据行切） |
| `core/config.rs` | 版本串扩展 | `chunk_params_version` 纳入 `html-extractor-{N}` |
| `core/indexer.rs` | 审计指标扩展 | `invisible_chars` / `whitespace_anomaly_chunks` / `header_table_chunks` / `table_headers_extracted`（**仅 HTML 来源**） |
| `bin/benchmark.rs` | 审计输出 | 打印 HTML 清洗指标与表头提取率 |
| `core/document/mod.rs` | 模块注册 | `pub mod text_sanitizer;` |

---

## 2. 链路入口 / 出口闭环核对（挑剔项：逐段确认）

| # | 环节 | 实现位置 | 闭环证据 |
|---|---|---|---|
| 1 | 文件字节 → `DocumentSource`（form=Html） | `loader.rs`（未改） | 审计"扫描 7 / 入库 7 / 跳过 0"；`DocumentForm::Html` 仅注册 html/htm |
| 2 | 路由 HTML → `HtmlChunkSplitter` | `pipeline.rs:259,309-317`（未改） | 工厂测试 `factory_routes_by_extension` |
| 3 | HTML → `DocumentNode`（结构 + 元信息） | `html_ast.rs`（重写） | 12 个提取契约测试（行内空格/列表层级/表格/pre/br/img/不可见字符/ZWNJ/空节点/畸形 HTML/title） |
| 4 | `DocumentNode` → `Chunk`（text/embedding_text/path/line） | `chunk_engine.rs`（仅表格 helper 变更） | 引擎不变量测试 + 表格测试全绿 |
| 5 | `Chunk` → `ChunkResult`（含 `doc_title`） | `chunk_splitter.rs:920-964` | `html_title_flows_to_doc_title`（所有 chunk 共享 doc_title 且不混入正文） |
| 6 | 规范化 + token 预算裁决 | `token_budget.rs`（表格重切同步） | 全量测试 + 审计"截断=0 重切=0" |
| 7 | → `DocumentChunk`（provenance/doc_title/table_headers 透传） | `utils::build_document_chunks`（未改） | 字段透传已核对（doc_title:765/table_headers:764） |
| 8 | → embedding（`embedding_text` 优先，内容哈希缓存） | `pipeline::embed_chunks`（未改） | 文本变 → 哈希变 → 缓存自动失效 |
| 9 | → LanceDB + BM25（title 字段） | `write_chunks`（未改） | BM25 title 使用 `doc_title`，缺失回退文件名（bm25.rs:1109-1115） |
| 10 | 版本失效（bump → stale） | `config.rs:101-112` | watcher/增量/按类型重建的既有守卫均按预期拒绝或跳过（indexer.rs:2002/2128/3589/4292） |

**结论：入口（文件）→ 出口（向量 + BM25 + 元数据）全链路无断点，doc_title / table_headers / provenance 均闭环。**

---

## 3. 审查发现与处置

### 3.1 已修复（本次审查新增修复）

| # | 严重度 | 发现 | 证据 | 处置 |
|---|---|---|---|---|
| R1 | **高** | 审计指标 `invisible_chars` / `whitespace_anomaly_chunks` 作用于**所有格式**：代码/纯文本 KB 会把缩进误报、Markdown 用户 ZWSP 被误计 | indexer 循环对全部 chunk 统计；PlainText chunk `chunk_type=None` 且含 `\n ` | 收敛为**仅 HTML 来源**（`src.form == Html`）；并用 `has_source_indent_residue`（排除列表项 `- ` 缩进）替代裸 `contains("\n ")` |
| R2 | 中 | 审计"表头提取率"分母含无表头表格 → 正确实现下也永远 <100%，指标误导 | 7 样本审计旧口径：table_chunks=2 / extracted=1 | 新增 `header_table_chunks`（文本含 GFM 分隔行的表格）作分母，审计输出 `1/1 (100%)` |
| R3 | 低 | `split_table_row` 文档称"与旧实现逐项等价"不严谨（连续管道符畸形表格会切出空单元格） | 代码推演 | 修正文档措辞（合法 GFM 表格等价；畸形表格按更严格语义） |
| R4 | 低 | 嵌套列表递归尾部换行被 `trim_end` 吃掉，导致 `内层乙- 外层二` 粘连 | 单测失败复现 | 递归后补回换行；测试转绿 |
| R5 | 低 | `edit` 工具剥离 4 个文件原有 UTF-8 BOM，产生无意义 diff 与编码噪声 | `git diff` 显示 `-﻿//!` → `+//!` | 已恢复 BOM，diff 仅剩语义变更 |

### 3.2 审查通过（无需修改，附理由）

| 检查点 | 结论 | 理由 |
|---|---|---|
| `parse` 仅测试使用 | 通过 | `#[allow(dead_code)]` + 注释说明生产走 `parse_with_meta` |
| `WhitespaceMode::Preserve` | 通过 | `preserve_text` 使用；`<pre>` 缩进/换行保真（测试覆盖） |
| 行内不补空格（R1） | 通过 | 中文粘连/英文显式空格/`hello<strong>world</strong>` 三契约测试 |
| 表格空表头单元格过滤 | 已知限制 | 沿用既有 `extract_table_headers` 行为，非本次引入 |
| `doc_title` 不进正文 | 通过 | `html_title_flows_to_doc_title` 断言正文不含 title |
| 空节点/脚本噪声 | 通过 | 扩展排除 template/canvas/video…；空 HtmlBlock 不再入树（旧实现会产空块） |
| 畸形 HTML 容错 | 通过 | `broken_html_no_panic`（html5ever 容错） |
| 多语言字符 | 通过 | ZWJ 保留测试；R4 白名单保留 ZWNJ/ZWJ/LRM/RLM |

---

## 4. 接壤逻辑回归评审

| 接壤点 | 是否被波及 | 验证 |
|---|---|---|
| **Markdown 分块**（`MarkdownChunkSplitter`） | 代码未改；共享表格 helper 仅对"含 `\|` 单元格 / 无分隔行表格"生效 | 既有 5 个表格测试全绿；混合语料 6 个 Markdown 文件 **token 统计逐项相同**（min/max/mean） |
| **PlainText / 代码 / OPML / FreeMind 分块** | 未改；`text_sanitizer` 未接入 | 全量测试 + 混合语料 token 统计相同 |
| **`html_clean.rs`**（Markdown 内嵌 HTML） | **未接线、未改行为**（按 v2 决定） | 文件未在 diff 中；其单测全绿 |
| **表格重切**（`TableReSplitStrategy`） | 仅"第二行非分隔行"的无表头表格走新分支 | `table_resplit_repeats_header` / `table_wide_atomic_single_truncation` 全绿；合法 Markdown 表格行为不变 |
| **PDF / Office / EPUB** | loader 未改、文本路径未改 | 混合语料 `.docx`（256 token）、`.pdf`（12/17 token）逐项相同 |
| **预览** | 不经过清洗（预览用原始文件/`src.text`） | 代码路径未改；`loader.rs` 头注释契约仍成立 |
| **watcher / 手动增量 / 按类型重建** | 版本 bump 触发既有 stale 守卫 | `params_version_mismatch` 四处守卫：watcher 跳过、手动增量/按类型重建提示全量重建（既有语义） |
| **BM25 title 字段** | `doc_title` 走既有 metadata 通道 | 回退文件名逻辑未改；title 参与 chunk 身份哈希（utils.rs L18），随全量重建一致更新 |
| **审计报告消费方** | 仅 `benchmark`（bench feature 窄门面） | JSON 新增字段为附加字段；`bench_api` 导出类型同步 |
| **`chunk_params_version` 消费方** | 全局 stale 标记 | `index_meta.json` 旧串 → 不一致 → 全量重建（预期的一次性成本） |

**关键实证（混合语料 `retrieval_eval/corpus_general`，旧/新二进制对比）**：
- chunk 总数 34 → 34，chunk 类型直方图**完全一致**；
- 9 个文件中 **8 个非 HTML 文件的 tokens min/max/mean 逐项相同**（文本未变）；
- 仅 HTML 文件 token 变化（max 65→68、mean 32.8→33.4，清洗后的正常差异）。

---

## 5. 量化测试结果

### 5.1 单元/契约测试

```
cargo test --lib  →  test result: ok. 914 passed; 0 failed; 3 ignored
```

新增覆盖：
- `text_sanitizer`：白名单删除/转空格/保留、空白折叠、计数、缩进残留（5 个）
- `html_ast`：行内边界 3 契约、块边界、表格（thead/全 th 行/无表头/转义）、列表层级、pre 保真、br/img alt、不可见字符、ZWJ 保留、空节点、畸形 HTML、title（13 个）
- `html_ast`（v3 残留修复）：混合容器裸文本、body 层裸文本、caption 前置、嵌套列表/表格线性化、无 alt 图片边界（8 个）
- `chunk_engine`：`split_table_row` 转义/等价、表头反转义、无表头超长切分、空表头单元格保留（4 个）
- `chunk_splitter`（量化）：`html_chunk_quality_metrics` / `html_structure_contracts` / `html_title_flows_to_doc_title` / caption / 混合容器 / 嵌套单元格 / 无 alt 图片（7 个）

### 5.2 真实管线审计（`benchmark --audit-chunks`，7 + 4 个 HTML 样本）

| 指标 | 改前（旧二进制） | 改后（新二进制） | 目标 |
|---|---|---|---|
| chunk 总数 | 7（7 样本） | 7（7 样本）/ 11（11 样本） | 边界稳定 |
| 不可见字符 | 未统计（抽样非 0：ZWSP/NBSP/SHY/BOM） | **0** | 0 ✅ |
| 段落空白异常块 | 未统计（pretty 样本存在） | **0** | 0 ✅ |
| 表头提取率 | 未统计（旧实现 `列A列B值1值2` 提取失败） | **1/1 = 100%**（7 样本）/ **3/3 = 100%**（11 样本） | 100% ✅ |
| 空块 / 截断 / 重切 | 0 / 0 / 0 | 0 / 0 / 0 | 0 ✅ |
| 字符覆盖率 | 0.238 | **0.281**（7 样本）/ 0.258（11 样本） | 提升（参考指标） |

### 5.3 单元级量化输出（`cargo test --lib html_quality -- --nocapture`）

```
[量化] chunks=7 invisible=0 ws_anomaly=0 empty=0
        table_chunks(有表头)=1 headers_extracted=1 rate=1.00
        headerless_table_chunks=1 fake_headers=0
```

---

## 6. 残留风险与已知限制

| # | 风险 | 状态 | 处置 |
|---|---|---|---|
| 1 | 混合容器裸文本（`<div>a<p>b</p>c</div>`） | ✅ **已解决（v3）** | 行内缓冲按顺序冲刷为段落；body 层裸文本同样覆盖（§8.1） |
| 2 | `<caption>` 未纳入 | ✅ **已解决（v3）** | caption 作为 HtmlBlock 前置节点，文本入 chunk 且不抢表格主导类型（§8.2） |
| 3 | 单元格/列表项内嵌复杂块被拍平 | ✅ **已解决（v3）** | 内嵌列表 `；` 分隔、内嵌表格按行线性化（§8.3） |
| 4 | `<img>` 无 `alt` 不产生分隔 | ✅ **已解决（v3）** | 仅拉丁字母/数字相邻补空格；中文不插空格（§8.4） |
| 5 | 一次性全量重建成本 | 接受（不处理） | 版本 bump 的预期成本；embedding 内容哈希缓存对未变内容直接命中 |
| 6 | 空表头单元格被过滤 | ✅ **已解决（v3）** | 保留空单元格对齐列位置；仅整行全空判为非表头（§8.5） |

---

## 7. 实施结论

- 方案 v2 的 P0（结构化提取 + 字符规范化 + 表格/列表结构 + 空白策略 + title 元信息）**全部落地**；
- P1（readability 增强）与 P2（全格式 normalize）按评审决定**未实施**；
- 链路闭环、接壤逻辑零回归（非 HTML 文件 token 统计逐项相同）；
- 量化指标全部达标（不可见字符 0、空白异常 0、表头提取 100%、空块 0）；
- 审查发现的 5 项问题（1 高 / 1 中 / 3 低）已全部修复并复测通过；
- **v3 残留风险修复**：§6 中 1–4、6 已全部解决（第 5 项按用户要求不处理），914 测试通过、混合语料 8/9 文件 token 统计逐项相同（仅 HTML 文件变化）。

---

## 8. 残留风险修复（v3）详解

> 约束：不引入新问题、不给完整链路引入新问题。所有改动只落在 HTML 提取路径 +
> 共享 `extract_table_headers`（仅 metadata），**不改变任何非 HTML 文件的 chunk 文本与
> embedding 输入**（混合语料逐文件 token 统计实证）。

### 8.1 风险 1：混合容器 / body 层裸文本丢失

**根因**：容器递归只遍历 `child_elements()`，直接挂在容器下的文本节点（`<div>a<p>b</p>c</div>`
的 `a/c`、`<body>text<h1>t</h1></body>` 的 `text`）被丢弃。

**方案**：新增 `walk_container_children`——按文档顺序遍历子节点：
文本/行内元素进缓冲；遇块级元素先 `flush_inline_paragraph`（空白折叠后非空才产段落），
再递归该块；末尾冲刷剩余缓冲。`body` 与"含块级子元素的容器"共用该函数。

**无新问题保证**：
- 无块级子元素的容器走原 `inline_text` 分支，行为不变；
- 空白文本节点折叠后为空 → 不产空段落（审计"空块=0"）；
- 节点顺序保持（缓冲在块前冲刷）；标题上下文按既有规则继承；
- body 回退路径（无 body 的畸形文档）保留原逐元素遍历。

**测试**：`mixed_container_bare_text_preserved`、`mixed_container_bare_text_not_glued_across_block`、
`body_level_bare_text_preserved`、chunk 级 `mixed_container_bare_text_enters_chunk`。

### 8.2 风险 2：`<caption>` 文本丢失

**根因**：`collect_table_rows` 只识别 `thead/tbody/tfoot/tr`，`<caption>` 被忽略。

**方案**：`table_caption()` 取直接子 `<caption>` 文本；在表格节点**之前**产出
`NodeType::HtmlBlock` 节点（流式上下文 blockquote 中则前置为表格文本首行）。

**无新问题保证**：
- 为什么是 `HtmlBlock` 而不是 `Paragraph`：`dominant_type` 的优先级中 html 最低（最后）。
  caption 不会抢占表格块的"主导类型"，因此 `table_headers` 的提取条件
  （`chunk_type == "table"`）不被改变——`[段落, caption, 表格]` 仍由表格主导；
- 表格节点保持纯 GFM（caption 不混入表格正文）→ 表头提取/超长切分的既有逻辑不受影响；
- 无 caption 的表格行为完全不变。

**测试**：`table_caption_preserved_before_table`、chunk 级 `caption_text_preserved_and_table_headers_kept`
（caption 进正文 + `table_headers = ["列A","列B"]`）。

### 8.3 风险 3：单元格/列表项内嵌复杂块被拍平

**根因**：`collect_inline_text` 对嵌套 `ul/ol`、`table` 直接递归文本，条目/行列边界丢失
（`<td><ul><li>甲</li><li>乙</li></ul></td>` → `甲乙`）。

**方案**：
- 内嵌 `ul/ol`：条目间插入 `；`（首个条目若前文非空/非分隔符也补 `；`）；
- 内嵌 `table`：按行线性化——行间 `；`、单元格间 `，`，**不使用管道符**（避免污染外层
  单元格的 GFM 结构与转义逻辑）。

**无新问题保证**：
- 只在**内联上下文**触发（段落/标题/单元格/列表项）；块级独立表格/列表仍走结构化路径；
- 普通段落/行内文本不含 `ul/ol/table` 时行为不变；
- 分隔符选择全角标点，中文自然；英文也至少不会词粘连。

**测试**：`nested_list_in_cell_separated`、`nested_table_in_cell_linearized_without_pipes`、
chunk 级 `nested_list_in_cell_kept_in_chunk_text`。

### 8.4 风险 4：`<img>` 无 `alt` 导致英文词粘连

**根因**：`<img>` 是替换元素（渲染为可见占位），无 `alt` 时文本两侧在 HTML 渲染中是被
分隔的，但提取时直接丢弃 → `before<img>after` → `beforeafter`。

**方案**：无 `alt`（含 `alt=""`）时置"图片边界"标记，仅在**前一字符与后一字符都是
拉丁字母/数字**时补一个空格；中文相邻不补空格。

**无新问题保证**：
- 与 R1"忠实 DOM、不补空格"原则一致：仅修复"替换元素造成的拉丁词边界"，不做通用补空格；
- `请点击<img>按钮` → `请点击按钮`（中文不插空格），有测试钉死；
- 有 `alt` 的图片行为不变（alt 前按需补空格）。

**测试**：`img_without_alt_repairs_latin_word_boundary`、`img_without_alt_keeps_cjk_glued`、
`img_with_empty_alt_treated_as_no_alt`、chunk 级 `img_without_alt_boundary_in_chunk_text`。

### 8.5 风险 6：空表头单元格被过滤导致列错位

**根因**：`extract_table_headers` 对表头单元格 `.filter(|c| !c.is_empty())`，
`| A |  | C |` 被压成 `["A","C"]`，与 3 列数据错位。

**方案**：保留空单元格（`["A","","C"]`）以对齐列位置；仅当**整行全空**时判为非表头。

**无新问题保证**：
- 只影响 `table_headers` 这个 **metadata** 字段；chunk 文本、`embedding_text`、
  BM25 打分均不涉及（表头列名从不进向量文本，既有不变量测试仍绿）；
- 合法无空单元格的表格输出逐字节不变；
- 下游（`rrf.rs` 合并、LanceDB 存储、前端展示）只做 Option 合并，无"非空"假设。

**测试**：`extract_table_headers_keeps_empty_cells`（含全空行仍判 None）；
既有 `table_headers_metadata_extracted_and_not_in_embedding` 保持通过。
