# Word 与 Excel 技术方案（评审稿 v3：只读）

日期：2026-12-26  
状态：**需求边界已调整为 Word/Excel 均只读；本方案待评审，尚未实施 Word/Excel 部分。P0 的出处快照与 PDF 引用校验已实施。**  
范围：本地优先的 Tauri 知识库，Word（DOCX）与 Excel（XLSX）。

> 本版替代 v2 的可编辑路线。**Word 和 Excel 都不做编辑器，不支持写回、编辑、批注或审阅。** 因此不再需要 EigenPal、Univer、ONLYOFFICE 等编辑引擎选型，也不存在“编辑 POC 不通过”的分支。

## 1. 新的最终边界

- Word：**只读**，保留内容、结构、表格、图片等阅读能力，不提供修改和保存。
- Excel：**只读**，保留工作表、单元格、合并区、值、公式文本等查看能力，不提供修改和保存。
- 不做批注、高亮写入、评论、修订处理或多人协同。
- 许可：仅用 MIT / Apache-2.0 / MPL-2.0 等宽松开源组件；不用 AGPL、商业 SDK、付费转换服务。
- 运行：纯 WebView，无本地常驻服务、Docker 或外部转换服务。
- 引用：沿用 P0 的简单规则——**索引时保存出处和文件哈希；点击时只比较当前文件与索引时是否同一份字节。相同则打开并定位；不同、缺失或无法确认只在右下角发红色消息。** 不保存历史文件，不做内容级重锚。

## 2. P0 已完成的公共底座

P0 已实现并在用，无需为只读 Word/Excel 重做：

```text
文件字节
  → SHA-256（source_hash）
  → 索引时登记文档（doc_id，改名后保持）
  → SourceInfo { doc_id, source_hash, page }（PDF 目前有 page）
  → LanceDB / BM25（source_json）
  → SearchHit.source → RRF / rerank
  → 全局搜索 / Agent 来源 / 聊天来源（source_json 持久化）
  → 点击：当前文件 SHA-256 与 source_hash 相同才定位，否则红色提示
```

- 文档身份、文件哈希由索引时实际解析的同一份文件字节产生；文件变化识别不依赖修改时间或文件大小。
- 聊天来源、全局搜索、主 Agent 来源已经可传递出处；索引新增字段后沿用同一条路。
- 旧文件快照、旧版本回放、改文后的重锚、候选页推断均不做。
- 来源展示按“文档 + 页”聚合；PDF 每个来源页有明确页码，不用一页代表整份文档。
- P0 只完整实现了 PDF 的 `page` 出处；Word/Excel 的定位字段属于 P1。

实现与测试记录见 [PDF 来源快照与引用定位实施归档](./PDF%20来源快照与引用定位实施归档.md)。

## 3. 只读架构

```text
索引/查看共用 DocumentLoader
  ├─ PDF：pdf-inspector → page_spans → SourceInfo.page
  ├─ DOCX：zip + roxmltree 结构化读取 → Word 定位信息
  ├─ XLSX：calamine + OOXML sheet 身份旁路 → Excel 定位信息
  └─ 其他格式：已有适配器或 Fallback（不提供精确结构定位）
                │
                ▼
  同一套向量 / BM25 / RRF / rerank / 搜索 / 引用链路
                │
                ▼
  只读查看器适配器
  ├─ PDF：PDF.js iframe
  ├─ Word：docx-preview 渲染出的只读页面
  └─ Excel：虚拟化只读网格
```

统一的是**文档身份、出处契约和索引检索**；三种查看器各自实现选择、滚动、定位，不强行共用一个 DOM 方案。

## 4. 文档定位信息的扩展（P1 待实现）

`SourceInfo` 保留公共字段，给 Word/Excel 增加可选的定位信息，而不是恢复已删除的 PDF 专用字段或旧引用表：

```rust
struct SourceInfo {
    doc_id: Option<String>,
    source_hash: Option<String>,
    page: Option<u32>,              // 现有 PDF 字段
    locator: Option<DocumentLocator>, // P1 新增，按格式保存结构位置
}

enum DocumentLocator {
    Word {
        part: String,               // word/document.xml 等
        story: WordStory,           // 正文、页眉页脚、脚注等
        heading_path: Vec<String>,
        block_path: Vec<u32>,       // 段落/表格行的结构序号
        para_id: Option<u32>,       // w14:paraId，仅作同版本提示
        quote: String,              // 来自源文的短引文
    },
    Excel {
        sheet_id: Option<u32>,
        sheet_name: String,
        range: String,              // A1 区域，如 B7:D15
        cells: Vec<(u32, u32)>,     // 实际贡献的零基行列
    },
}
```

- 这些定位信息只在**索引时**生成，并随 `source_json` 走过已有的检索、Agent 和聊天来源链路。
- Word 的 `w14:paraId`、书签等不是稳定主键：可能缺失、重复或被第三方编辑器重建。主定位依靠结构路径与引文，`para_id` 只辅助当前版本。
- Excel 的 `sheetId`、`r:id`、A1 地址也只在同版本内有效。因为文件哈希一致才允许定位，所以不做跨版本漂移补偿。
- **不需要** `generation_id`、内容指纹匹配、重锚状态、候选页、历史版本内容。
- 无法可靠生成定位的 chunk 只保留 `doc_id/source_hash`，不显示精确位置；点击不会伪装成功定位。

## 5. Word 只读方案

### 查看器

推荐 **docx-preview 0.4.x（Apache-2.0）**，`renderAsync` 将 DOCX 渲染为只读的语义 HTML：

- 纯 WebView、离线，不需要编辑器或 sidecar。
- 适合内容阅读与文字选择；支持段落、表格、图片、页眉页脚、脚注等渲染，具体以真实文件验收为准。
- 它只做页面渲染，不提供 DOM 之外的 Word 编辑能力；项目可围绕渲染结果加选区菜单与定位层。
- 分页只按文档中的换页信息处理，**不保证 Word 那样的实时自动分页**。因此 Word 的引用不用页码，只按段落/标题/表格定位；界面也不宣称“与 Word 打印版式完全一致”。
- 若需只读页与查找，采用同一渲染 DOM 的文字选择与滚动；不复用 PDF.js，也不把 PDF 页码规则套给 Word。

### 抽取与索引

- 使用现有 `zip + roxmltree` 自己遍历 OOXML：正文段落、标题层级、列表、表格行/单元格、嵌套表；先接正文，页眉页脚/脚注/评论/文本框按覆盖范围逐步补齐。
- 保留标题路径和结构序号；段落超预算时沿用现有 token budget 和语义分块。表格以行组为主，重复表头进入 `table_headers` 和块文本。
- chunk 可包含多个 Word 来源段，定位信息取对应段落的定位。`anydoc` 继续作无法结构化时的兜底，只能给 `Fallback`，不伪造段落定位。
- 现有 PDF 的 `page` 与 Word 的 `locator` 并存，不将 Word 强行放进“第几页”的概念。

### 只读页面交互

- 使用浏览器 DOM 文字选区，复用现有浮动工具栏的定位方式；动作只保留“问助手 / 搜索 / 复制引用”，**不做批注、高亮写入或清除标记**。
- 点击带出处的引用：先沿用 P0 的哈希校验；文件未变才打开 Word 并滚动到保存的标题/段落/表格区域，可对引文做短暂视觉高亮；找不到精确定位时只打开文档并说明，不冒充精确。
- 选区上下文传给右侧助手时包含选中文字、标题/段落路径及文档身份，不传不稳定的内部 DOM 节点。
- 不提供编辑、保存、自动保存、冲突覆盖或原文件备份流程。

## 6. Excel 只读方案

### 查看器

**首选先做现成框架 POC：FortuneSheet（MIT）+ FortuneExcel（MIT）。** 它提供类似 Excel 的表格 UI，且具备精确的选区与定位 API，不需要为了“能定位”就自己重写整套网格。POC 不通过再退回自研虚拟化只读网格。

- FortuneSheet 是 MIT 许可的 React 表格组件（当前 1.0.4），有工作表切换 `activateSheet`、读取/设置选区 `getSelection`/`setSelection`、`scroll` 到目标行列等 API；但它是编辑库，**没有经过验证的全局只读开关**。POC 必须验证：隐藏所有编辑工具、通过工作表保护/行只读配置阻断编辑，并用变更回调兜底拒绝写入；若仍有可编辑入口，就不能直接采用。
- FortuneSheet 的 XLSX/CSV 导入是独立的 MIT 包 FortuneExcel（2.x，仍在发布）；它负责把工作簿转成 FortuneSheet 数据，但我们仍需在真实样本上验证样式、合并区、冻结、数字格式、公式/缓存值和隐藏表覆盖度；不能当成 Excel 完整保真。
- 定位数据仍由 Rust 生成，不用 FortuneSheet 的内部 ID 当锚点：库内 `sheet name + A1 range` 与 Rust 的 `sheet + range` 对齐，`activateSheet` 切表后用 `setSelection`/`scroll` 定位并高亮。
- 若 FortuneSheet POC 不满足“真正只读 + 可定位 + 样式/数据可接受”，才改自研虚拟化只读网格：Rust 用 `calamine` 按可视窗口供数，前端实现虚拟滚动、页签、选择与定位。自研只承诺可靠的 **数据浏览 + 精准单元格定位**，不追求完整 Excel 版式、图表、透视表、条件格式或打印还原。
- 不引入 Univer 作为现成只读方案：它的 XLSX 导入导出在当前开源核心外依赖 Pro/服务端，浏览器 UI 规模也大；即便只用只读核心，仍需自己完成 XLSX→Snapshot 的映射。

### 抽取与索引

- `calamine 0.41.0`（MIT）负责值、公式文本、日期、合并区、样式、超链接、共享/数组公式和可见性；小段 `zip + roxmltree` 旁路补 `sheetId/r:id/sheet part`。
- 先按工作表建立确定性概览，再按表头和连续行组做语义块；列多时重复关键列/表头，不按单元格逐个建向量。
- 公式文本与缓存结果分开：`<v>` 可能缺失或过时，**索引和 UI 都不计算新值**；没有缓存就显示“未计算”，不能伪造 0 或空。
- 合并区以左上角单元格为值，定位存合并范围与实际贡献单元格；隐藏/非常隐藏表带 `visibility` 标记，默认不当作普通页签展示，检索可按需排除。
- 定位沿用 `sheetId/sheet name + A1 范围`；同一文件哈希匹配后，直接用网格滚动到目标工作表并高亮区域，不做重锚。
- `.xls/.xlsb/.xlsm` 只读解析，执行宏、外部链接、OLE/ActiveX 等一律禁止；无法解析的文件明确报错。

## 7. 全局搜索、助手与引用

- 全局搜索继续走现有 `kb_search_v2`、过滤、向量 + BM25 + RRF + rerank，不新建 Word/Excel 专属搜索。
- 命中显示可读位置：Word 如“标题路径 › 第 N 段”，Excel 如“销售表!B7:D15”；PDF 仍是 `P4`。没有可靠 locator 时不显示位置。
- 点击搜索结果/主 Agent 来源/聊天来源，统一走“哈希校验 → 打开当前文件 → 调用查看器适配器定位”的入口。
- 助手选区上下文按格式适配：Word 给文字与段落路径，Excel 给工作表与区域、值的摘要；大选区必须限长并标注截断。
- 来源 DTO 和聊天持久化继续携带 `SourceInfo`；引用来源聚合键在 PDF 是“文档 + 页”，在 Word/Excel 应扩展为“文档 + locator”；没有 locator 才按文档聚合。
- 模型只能引用工具返回的来源和定位，不能自行生成文档 ID、页码、工作表或单元格地址。

## 8. 实施顺序与验收

### P1：结构化读取与定位契约

- 扩展 `SourceInfo` 的 `locator`（按格式的 Word/Excel 分支），补齐生成、序列化、Lance/BM25/聊天来源透传与按 locator 聚合。
- 先做 Word OOXML 抽取和 Excel `calamine` 抽取；旧文档需要重建一次索引才能生成新定位。
- 验收：真实中文 DOCX/XLSX 的命中能返回标题路径/段落/表格区域/单元格范围；同一文件多处同名标题或重复值时，按结构路径而不是只按文字选第一处。

### P2：只读查看器

- Word：接入 docx-preview 渲染与选区桥，接入“按哈希校验后定位”；不接编辑器。
- Excel：先做 FortuneSheet + FortuneExcel 小范围 POC，验证只读阻断、定位 API 与真实 XLSX 还原；通过则接入，不通过则回退自研虚拟网格（工作表页签、选区、公式文本和区域定位）。
- 验收：未修改时点击引用准确到保存的定位；修改/缺失/无校验时只发红色消息；选区和助手上下文正确。

### P3：回归

- 测试 Word 合并/嵌套表格、标题/编号、页眉页脚、脚注、图片、缺失/重复 `paraId`、大型文档；Excel 合并区、前导零、日期、空串、共享/数组公式、无缓存公式、隐藏表、大表稀疏表、损坏/加密文件。
- 验证文件改名后 `doc_id` 仍可定位、外部修改后红色提示、旧记录不冒充精确，以及跨平台 WebView 离线运行。

## 9. 本轮需求变化带来的简化

- **取消** EigenPal/Univer 编辑器的引入、POC 与许可讨论。
- **取消** DOCX/XLSX 写回、原子保存、外部修改冲突处理、备份回滚、编辑后索引代际设计。
- **取消** 批注/评论/修订处理。
- 保留的只有：只读呈现、结构化索引、选区助手、搜索和引用定位；以及 P0 已实现的 SHA-256 校验与红色提示。
- 主要风险从“编辑器写坏原文件”变为“只读渲染保真度有限”“第三方表格库的只读保护不彻底”和“结构定位不精确”。P2 POC 要验证前三项；不通过就回退到自研只读网格。

## 10. 需要批准的边界

1. Word 采用 **docx-preview 只读渲染**，不追求 Word 级自动分页和完整版式还原。
2. Excel 先做 **FortuneSheet（MIT）+ FortuneExcel（MIT）只读 POC**：验证能阻止所有编辑入口、能用工作表与单元格范围定位、常见 XLSX 显示可接受；通过则复用它，不通过退回 **Rust 读取 + 自研虚拟只读网格**。两条路线都不承诺完整 Excel 版式、图表、透视表或公式重算。
3. 出处仍采用“索引时保存、点击时整文件 SHA-256 校验；相同定位，否则红色提示”，不保存历史、不做重锚。
