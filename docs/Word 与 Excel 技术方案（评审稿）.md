# Word 与 Excel 技术方案（评审稿 v3：只读）

日期：2026-12-26  
状态：**Word/Excel 均只读且已正式接入只读查看器；P0 出处快照与 Word/Excel 结构定位已实施，来源可经全局搜索、聊天引用和选区助手闭环。Office 旧索引升级后需要重建一次。**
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
  → SourceInfo { doc_id, source_hash, page?, locator? }
  → LanceDB / BM25（source_json）
  → SearchHit.source → RRF / rerank
  → 全局搜索 / Agent 来源 / 聊天来源（source_json 持久化）
  → 点击：当前文件 SHA-256 与 source_hash 相同才定位，否则红色提示
```

- 文档身份、文件哈希由索引时实际解析的同一份文件字节产生；文件变化识别不依赖修改时间或文件大小。
- 聊天来源、全局搜索、主 Agent 来源已经可传递出处；索引新增字段后沿用同一条路。
- 旧文件快照、旧版本回放、改文后的重锚、候选页推断均不做。
- 来源展示按“文档 + 页”聚合；PDF 每个来源页有明确页码，不用一页代表整份文档。
- P0 的 PDF `page` 出处之外，P1 已为 Word/Excel 增加 `locator`；旧 Markdown/代码等来源保持文档级出处。

实现与测试记录见 [PDF 来源快照与引用定位实施归档](./PDF%20来源快照与引用定位实施归档.md) 与 [Word 与 Excel 只读查看器实施归档](./Word%20与%20Excel%20只读查看器实施归档.md)。

## 3. 只读架构

```text
索引/查看共用 DocumentLoader
  ├─ PDF：pdf-inspector → page_spans → SourceInfo.page
  ├─ DOCX：zip + roxmltree 结构化读取 → Word 定位信息
  ├─ XLSX/XLSM：zip + roxmltree 读取 workbook/sharedStrings/sheet → Excel 定位信息
  └─ 其他格式：已有适配器或 Fallback（不提供精确结构定位）
                │
                ▼
  同一套向量 / BM25 / RRF / rerank / 搜索 / 引用链路
                │
                ▼
  只读查看器适配器
  ├─ PDF：PDF.js iframe
  ├─ Word：docx-preview 渲染出的只读页面
  └─ Excel：FortuneSheet 虚拟化只读网格 + ExcelJS 显示模型适配器
```

统一的是**文档身份、出处契约和索引检索**；三种查看器各自实现选择、滚动、定位，不强行共用一个 DOM 方案。

## 4. 文档定位信息的扩展（已实现）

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

实现状态：Word（`.docx/.docm`）由 `core/document/word.rs` 解析正文段落、标题路径和表格行；Excel（`.xlsx/.xlsm`）由 `core/document/excel.rs` 解析工作表/行并生成范围与贡献单元格。`DocumentSource.locator_spans` 经转换缓存保存，chunk 完成后再由 provenance 匹配器写回 `SourceInfo.locator`。旧 Office 缓存因转换器版本 `anydoc@0.2.4+office-structured1` 失效一次；旧索引的 `source_json` 缺少 locator 时不伪造定位，需重建后点击才能跳转。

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

**POC 结论：FortuneSheet（MIT）做只读网格 / 选区 / 定位 + 自写小型 ExcelJS→FortuneSheet 显示模型适配器（MIT）。不再使用 FortuneExcel 作为生产导入器。** 该路线提供类似 Excel 的表格 UI，且具备精确的选区与定位 API，不需要为了“能定位”就自己重写整套网格。POC 不通过再退回自研虚拟化只读网格。

- FortuneSheet 是 MIT 许可的 React 表格组件（当前 1.0.4），有工作表切换 `activateSheet`、读取/设置选区 `getSelection`/`setSelection`、`scroll` 到目标行列等 API；但它是编辑库，**没有开箱可用的全局只读开关**。POC 验证了：隐藏所有编辑工具、通过工作表保护 / 行只读配置阻断编辑、隐藏页签菜单和重命名入口，并用 `onOp` 验证无修改事件。
- FortuneSheet 1.0.4 的 `allowEdit=false` 在点击单元格时会触发 InputBox 无限更新并崩溃；POC 的 postinstall 脚本携带了与 DeepSeek Harness 公开补丁相同的最小守卫，正式接入必须固定版本并维护该补丁。
- 第一轮 FortuneExcel（2.x，MIT）虽然能导入图片、超链接、数据验证，但会丢冻结窗格、自动筛选、条件格式和图表，布尔公式显示为 `0/1`，且公式会被重算；因此只保留为对照，不进入生产。
- 第二轮用 ExcelJS 直接读取 XLSX，映射冻结窗格、公式文本 + 保存的缓存结果、布尔、样式/合并区/隐藏行列。实测 `=1+1` 且保存值 `999` 的单元格仍显示 `999`（不重算）；冻结表头和目标行均可显示。图片、条件格式、图表不显示，超链接只显示文字、数据验证不导入；这些须在产品边界和界面提示中明确。
- 定位数据仍由 Rust 生成，不用 FortuneSheet 的内部 ID 当锚点：库内 `sheet name + A1 range` 与 Rust 的 `sheet + range` 对齐，`activateSheet` 切表后用 `setSelection`/`scroll` 定位并高亮。
- 若 FortuneSheet POC 不满足“真正只读 + 可定位 + 样式/数据可接受”，才改自研虚拟化只读网格：Rust 用 `calamine` 按可视窗口供数，前端实现虚拟滚动、页签、选择与定位。自研只承诺可靠的 **数据浏览 + 精准单元格定位**，不追求完整 Excel 版式、图表、透视表、条件格式或打印还原。
- 不引入 Univer 作为现成只读方案：它的 XLSX 导入导出在当前开源核心外依赖 Pro/服务端，浏览器 UI 规模也大；即便只用只读核心，仍需自己完成 XLSX→Snapshot 的映射。

**两轮 POC 实测结论（2026-12-26，Edge Chromium headless；详细记录见实施归档）：**

- 第一轮：3 个工作表（含隐藏表）、合并区、图片、超链接、数据验证、行列/边框样式、1500 行表；`activateSheet → setSelection → scroll` 成功定位 `明细数据!H1200`；只读输入尝试不改值、不产生 `onOp`。但 FortuneExcel 的冻结/公式重算等缺口见上。
- 第二轮：ExcelJS 适配器通过 3 表、隐藏表、2 处冻结、合并区/样式/行高列宽；`F4=5140`、`F34=399742.5`、`G34=3`，布尔显示 `FALSE/TRUE`；`=1+1` 保存值 `999` 未重算；`明细数据!H1200` 选区和定位仍正确，且补偿冻结表头后目标行在截图可见。只读输入尝试 `onOp` 0→0，页面错误 0。
- 仍有边界：图片/条件格式/图表不显示，超链接只显示文字、数据验证不导入；原版 FortuneSheet 需要补丁和只读外壳；ExcelJS 解析已移入可终止 Worker（30 秒超时/切换取消），但 DrawingML 不支持内容仍靠解析失败回退文本，Word 的 docx-preview 排版依赖 DOM 仍在主线程；只在 Windows Edge/Chromium 验证过。若产品要求完整 Excel 版式、图表或条件格式，这条路线仍不够，需要重新评估。

### 抽取与索引

- 当前实现：`word.rs` 用 zip + roxmltree 读正文段落/标题栈/表格行；`excel.rs` 用 zip + roxmltree 读 workbook.xml、关系、sharedStrings 与各工作表，按非空行生成定位区间和实际贡献单元格。不引入 calamine；旧 `.xls/.xlsb/.ods` 及结构解析失败时回退 anydoc 文本，且不伪造 locator。
- 正文/行进入既有 Markdown 分块链路；列多时仍按普通 Markdown 文本分块，没有按表头重复列或逐单元格建向量。
- 公式文本与缓存结果：查看器保留公式文本和 Excel 保存的缓存值，索引文本包含显示值与公式文本；**都不计算新值**，没有缓存则留空。
- 查看器显示合并区与隐藏表；索引与 locator 以实际贡献的源行/行范围为准，不把列宽/样式当定位。
- 定位沿用 `sheetId/sheet name + A1 范围`；同一文件哈希匹配后，直接用网格滚动到目标工作表并高亮区域，不做重锚。
- `.xlsx/.xlsm/.docx/.docm` 与 `.xls` 走只读查看器（`.xls` 由 SheetJS 在 Worker 内转临时 XLSX 后复用 FortuneSheet，转换不保留冻结窗格且没有 Rust 结构化 locator）；`.xlsb/.ods` 等继续文本预览。执行宏、外部链接、OLE/ActiveX 等一律禁止；无法解析的文件明确报错或回退文本。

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
- 已实现 Word/Excel OOXML 结构化抽取；旧 Office 索引需要重建一次才能生成新定位（转换器版本 `anydoc@0.2.4+office-structured1`）。
- 验收：真实中文 DOCX/XLSX 的命中能返回标题路径/段落/表格区域/单元格范围；同一文件多处同名标题或重复值时，按结构路径而不是只按文字选第一处。

### P2：只读查看器

- Word：已接入 docx-preview 渲染、DOM 选区桥和“按哈希校验后定位”；结构定位覆盖正文段落/标题/表格行，以及页眉页脚、脚注尾注和正文文本框。
- Excel：已接入 **FortuneSheet + ExcelJS 只读适配器**；已固化冻结敏感定位补偿、修补 `allowEdit=false` 的版本补丁，并把文件大小/单元格规模限制和不支持内容的提示纳入实现。FortuneExcel 只作数据导入对照，不进入生产。
- 验收：未修改时点击引用准确到保存的定位；修改/缺失/无校验时只发红色消息；选区和助手上下文正确。

### P3：回归

- 测试 Word 合并/嵌套表格、标题/编号、页眉页脚、脚注、图片、缺失/重复 `paraId`、大型文档；Excel 合并区、前导零、日期、空串、共享/数组公式、无缓存公式、隐藏表、大表稀疏表、损坏/加密文件；另回归冻结窗格定位补偿、不重算的缓存值/布尔显示和只读输入阻断。
- 验证文件改名后 `doc_id` 仍可定位、外部修改后红色提示、旧记录不冒充精确，以及跨平台 WebView 离线运行。

## 9. 本轮需求变化带来的简化

- **取消** EigenPal/Univer 编辑器的引入、POC 与许可讨论。
- **取消** DOCX/XLSX 写回、原子保存、外部修改冲突处理、备份回滚、编辑后索引代际设计。
- **取消** 批注/评论/修订处理。
- 保留的只有：只读呈现、结构化索引、选区助手、搜索和引用定位；以及 P0 已实现的 SHA-256 校验与红色提示。
- 主要风险从“编辑器写坏原文件”变为“只读渲染保真度有限”“第三方表格库的只读保护不彻底”和“结构定位不精确”。两轮 POC 已验证核心只读查看、定位与冻结/缓存公式；正式实现仍需承担 FortuneSheet 1.0.4 本地补丁的维护成本，并明确图片、条件格式、图表、数据验证等不支持项。

## 10. 需要批准的边界

1. Word 采用 **docx-preview 只读渲染**，不追求 Word 级自动分页和完整版式还原。
2. Excel 已采用 **FortuneSheet（MIT）+ 自写 ExcelJS→FortuneSheet 只读适配器**：核心查看/定位/只读门槛（含冻结窗格与公式保存值）已通过。接受 FortuneSheet 1.0.4 的本地只读补丁维护成本，以及图片/条件格式/图表/数据验证不显示或导入的边界；不承诺完整 Excel 版式、图表、透视表或公式重算。
3. 出处仍采用“索引时保存、点击时整文件 SHA-256 校验；相同定位，否则红色提示”，不保存历史、不做重锚。
