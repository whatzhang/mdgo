# PDF 来源快照与引用定位实施归档

日期：2026-12-26  
状态：**已实施并通过回归**。本文记录当前代码的真实口径，不描述已经否决的“改文后重锚”方案。

## 1. 目标与最终规则

PDF 的搜索命中、主 Agent 引用和聊天历史引用，需要在点击时回答两个问题：

1. 文件还是不是当时建立索引的那一份？
2. 如果是，原来在第几页？

最终采用最简单、可验证的规则：

- **不保存历史文件，不做内容级重锚，不做候选页推断，不恢复 PDF 专用引用表。**
- 索引时只保存 `doc_id`、文件真实字节哈希 `source_hash`、PDF 页码 `page`。
- 点击时只比较当前文件 SHA-256 与 `source_hash`：
  - 一致：打开并跳到保存的页；
  - 不一致：右下角红色消息“文档已修改”；
  - 文件不存在：红色消息“文档不存在或已被移动”；
  - 无法校验或没有出处：红色消息，不跳转。
- 哈希按**整个文件字节**计算。只在格式/元数据层面重存也会判为已修改；这是有意不区分语义变化的简化。

## 2. 数据契约

```rust
pub struct SourceInfo {
    pub doc_id: Option<String>,
    pub source_hash: Option<String>,
    pub page: Option<u32>,
}
```

- `doc_id`：文档稳定身份，重命名后仍能找到同一文档。
- `source_hash`：**实际读取、实际解析的同一份字节**的 SHA-256，不是文件修改时间或大小。
- `page`：PDF 的 1-based 页码。一个 chunk 跨页时只记一个主要页，不承诺精确范围。
- 序列化为 JSON 后存放在索引的 `source_json` 与聊天来源的 `source_json`；其余相关代码统一使用嵌套的 `source` 字段。
- 非 PDF 文档在 P0 中也带 `doc_id/source_hash`，`page=None`；Word/Excel 的定位字段留给后续扩展。

## 3. 索引期链路

```text
文件字节
  → load_document_bytes：SHA-256 + pdf-inspector 逐页 Markdown/page_spans
  → load_with_cache：登记/复用 doc_id、version_id（同一文件哈希）
  → chunk_document：原始分块 → 规范化 → token budget 重切
  → 最终 chunk 文本回查 page_spans，补 SourceInfo
  → DocumentChunk.source
```

关键点：

- 保持 loader 唯一入口。`load_document_bytes` 对传入的同一份字节算哈希；转换缓存命中时使用缓存键中的字节哈希。`DocumentSource.page_count` 保存 PDF 实际总页数，经缓存也保留。
- `DocumentSource` 的 `source_hash` 在该字节路径上填充；`doc_id` 只在索引加载路径中登记后填入。
- 索引路径也调用文档登记（`ensure_document_for_index`）：首次创建 `doc_id/version_id`；文件未变复用；文件变化时更新版本。登记只保存元数据，不保存历史内容。
- 出处挂接发生在 **token budget 重切之后**：若在重切前挂整块位置，验证器把一块拆成多块时会把旧位置复制到新块上。`attach_source_info` 对最终 chunk 文本单独归因。
- PDF 页码归因使用 page_spans 的规范化文本与短窗口 n-gram：
  - 每页按窗口哈希建立“出现页列表”，同一文本在多页出现时不会只记住第一页；
  - chunk 的候选窗口（含按行拆出的正文，避免分块器合成的标题拖偏）投票选页，票数相同时取页号较小者；
  - 无法可靠归因时 `page=None`，不猜。

## 4. 存储、检索与 Agent 链路

| 层 | 当前实现 |
|---|---|
| LanceDB `DocumentChunk` | `source: Option<SourceInfo>`，落库为可空 `source_json`；旧表自动补列 |
| BM25 | 存储 `source_json`（schema **v8**）；旧 v7 会因版本不匹配自动重建，必须跑一次全量索引 |
| `SearchHit` | 新字段 `source: Option<SourceInfo>`；向量检索与 BM25 检索都读取并返回 |
| RRF | 命中合并时携带整块出处；多路出处相同保留，不同则丢弃，不拼接位置；无出处不补造 |
| rerank | 只改排序/分数，出处随 `SearchHit` 整体保留 |
| `RagSource` | 新增 `source`，由最高分的有效命中提供；PDF 按“文档 + 页”聚合，不同页不再合为一个来源 |
| 主 Agent structured sources | 工具结果的 `sources` JSON 同样带 `source` |
| 聊天持久化 | `chat_message_sources.source_json`；保存、读取、批量读取、会话复制都透传；旧行没有该字段时读出 `None` |
| 全局搜索 | 命中归一化保留 `source`，点击“打开并定位”把整条来源交给同一 `openSourceAndLocate` |

`build_sources` 以前按 `doc_name` 去重，会把同一 PDF 的多页文本合成一个引用来源，只能保留一页；现在改为“`doc_name + page` 去重”。这消除了“该跳哪一页”的歧义。无页码来源仍按文档聚合。

## 5. 点击引用：唯一后端校验入口

Tauri 命令：`document_source_check(dirPath, docId, fallbackRelPath, expectedHash)`。

实现位于 `core/pdfkb::check_source_snapshot`：

1. 优先用 `doc_id` 查当前有效路径；因此重命名后仍能命中，不需要旧路径存在。
2. `doc_id` 查不到或无 `doc_id` 时才尝试旧相对路径；两者都在知识库根内校验。
3. 对当前文件算 SHA-256：
   - 相等 → `unchanged`；
   - 不等 → `changed`；
   - 路径不存在 → `missing`；
   - 没有 `source_hash` → `unverified`。
4. 返回当前相对路径供前端打开；不修改文件，不重新解析全文，不搜索原文。

前端 `openSourceAndLocate`：

- 带 `SourceInfo` 的 PDF 引用先调用上述校验，**即使 `page` 归因失败也一样**；否则未归到页的旧命中会在文档修改后仍走文本兜底而不报警。
- `unchanged`：更新为当前路径 → 打开（或复用已开视图）→ 调用 PDF.js `locate({ page, quote })`。
- `changed` / `missing` / `unverified`：只调用现有 `showNotification(..., 'error', 4500)`。通知固定在右下角、错误类型背景为红色，不跳转、不打开。
- 哈希一致但没有页码的 PDF 引用仍会打开文件并按原文兜底查找，不能宣称已跳页；普通非 PDF 引用或旧记录没有 `source` 时走旧逻辑。
- 全局搜索在已由该校验发出红色提示时，不再追加“已打开但未定位”的误导消息。

## 6. 数据库与索引升级

- `pdfkb::open_db` 不再每次启动执行 `DROP TABLE`。历史遗留表保留但不再作为能力依赖；不恢复 `citations`/`document_page_fingerprints`。
- 聊天库初始化时检查 `chat_message_sources.source_json`，不存在则 `ALTER TABLE ... ADD COLUMN`；已有行读出 `None`。有迁移测试。
- Lance schema 的 `source_json` 是可空列，旧行无值。
- BM25 schema v8 加入 `source_json` 字段。**升级后必须对现有知识库执行一次全量重建索引**：旧 v7 BM25 会在首次打开时被重建为空；旧 chunks 也必须重新生成才带出 `source_json`。未重建前旧引用仍走原兜底，不应宣称精确。
- 存储不保留旧文件快照；`version_id` 仍沿用原元数据语义，只用于文档版本元数据，不用于页面定位。

## 7. 本轮 code review 发现并修正的问题

1. **多页重复文本会偏向第一页**：初版 n-gram 索引是 `哈希 → 第一页`，重复页眉/模板文字所在的后页 chunk 容易被判到第一页。已改为 `哈希 → 出现页列表`，并补重复页测试。
2. **来源聚合按文档去重后只能保存一页**：不同页的命中被合成一条引用，点击页存在歧义。已改为按文档+页聚合，并补测试。
3. **PDF 总页数可能在部分索引时少计**：若末尾页需 OCR/被跳过，以 `page_spans` 最大页会低估，而索引期先登记文档会让查看器不再补救。已让 loader/cache 保存 `page_count`，索引登记优先使用，最大页仅作旧缓存兜底。
4. **校验路径二次解析、读起来绕**：`check_source_snapshot` 原实现先解析相对路径再重新 `resolve_file`。已改为一次解析得到 `(rel, abs)`，减少歧义和 I/O。
5. **旧注释仍说按 `doc_name` 去重**：已更新为“文档 + 页（无页码按文档）”，避免后续维护误读。
6. **旧聊天库缺少列**：补迁移测试，确保 `source_json` 自动补齐且不破坏已有行。
7. **PDF 页码归因失败时漏掉哈希校验**：前端原来只在 `source.page` 存在时校验；现在带 `SourceInfo` 的 PDF 无论是否成功归页都先校验，未修改才允许回退到原文查找，已修改仍发红色消息。

## 8. 测试与验证

- 单元/集成覆盖：
  - 单页、跨页、带分块合成标题的页码归因；
  - 重复页文本不偏向第一页；
  - 真正 PDF fixture 的 `load_with_cache → chunk_document` 带出 `doc_id/source_hash/page`；
  - BM25 入库→检索保留 `source_json`；
  - LanceDB 入库→向量检索返回 `source`；
  - RRF 单路/多路保留出处、冲突时丢弃；
  - 聊天来源保存→读取→批量读取保留来源；旧 schema 自动补列；
  - 文档改名保持 `doc_id`，相同哈希可定位；改文件后判 `changed`；删除文件判 `missing`；无哈希判 `unverified`。
- 最近一轮全量结果：**1108 passed / 0 failed / 3 ignored**；`npm run build` 成功，修改的 JavaScript 文件 `node --check` 通过。

## 9. 已知限制与后续

- **仅 PDF 有 `page` 定位**。Word 段落、Excel 单元格需在各自适配器中扩展 `SourceInfo`。
- **PDF 页码是 chunk 级近似值**：多页模板内容可能落在同文页中，归因失败时 `page=None`；页面级校验哈希仍有效，但只能文字兜底。
- **哈希是整文件级**：内容级“文字未变但重存”仍会显示已修改；这是评审选择的低复杂度行为。
- **没有历史文件/版本回放**；不能按旧版本打开被修改前的页面。要回放需另立需求。
- **不保证精确文本高亮**：页码来自索引期归因，打开后仍可由现有 PDF.js 按引文查找；查找失败时至少已到页。
- **旧引用不升级**：历史消息没有 `source` 的记录继续走旧文本兜底，不会被伪造为可校验引用。
- **全量重建一次是必要的**：BM25 schema 变化及旧 Lance 行无出处，不能靠只加列自动恢复。
- 后续若引用来源是同一文件的多个页，会显示多条来源（各自带页号）；这是为保证点击无歧义而有意接受的 UI 变化。

## 10. 文件地图

- `tauri/src-tauri/src/core/document/provenance.rs`：来源类型、PDF 页码归因、挂接
- `tauri/src-tauri/src/core/document/loader.rs`：字节哈希、总页数
- `tauri/src-tauri/src/core/indexer.rs` / `services/chat.rs`：索引登记、聊天来源迁移
- `tauri/src-tauri/src/core/pdfkb/mod.rs`：索引登记、哈希校验、路径解析
- `tauri/src-tauri/src/core/db/lance.rs` / `db/bm25.rs`：来源列
- `tauri/src-tauri/src/core/search/rrf.rs`：融合出处
- `tauri/src-tauri/src/commands/llm.rs`：RagSource、页面级聚合
- `tauri/src-tauri/src/commands/pdfkb.rs` / `lib.rs`：Tauri 校验命令
- `css_js/main.js` / `css_js/modules/js/ai/agent.js` / `css_js/modules/js/documents/global-search.js`：保存来源、点击校验、页码徽标
- `docs/Word 与 Excel 技术方案（评审稿）.md`：整体后续方案
