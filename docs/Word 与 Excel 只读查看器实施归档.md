# Word 与 Excel 只读查看器实施归档

日期：2026-12-26  
状态：已实施并通过第一轮全量回归。Word/Excel 均只读，不写回、不批注。

## 1. 交付范围

- Word：`.docx/.docm` 用 docx-preview 渲染标题、段落、表格、图片和页眉页脚等；不接编辑器。
- Excel：`.xlsx/.xlsm` 用 FortuneSheet + 本地 ExcelJS 显示模型适配器；只读网格、工作表切换、选区与定位。`.xls` 在同一个 Worker 中由 SheetJS 转成临时 XLSX 字节后复用同一 FortuneSheet 查看器，界面统一。
- 旧版 `.doc`、`.xlsb`、`.ods`、`.odt` 等继续走既有的 `document_preview` 文本兜底，不宣称结构化定位或表格保真。
- 出处：`SourceInfo` 在 `doc_id/source_hash/page` 之外增加 `locator`；Word/Excel 索引时生成结构位置，经检索、聊天来源、全局搜索、Agent 来源传递到前端。
- 引用规则沿用 P0：点击先比较当前文件与索引时 SHA-256；相同才打开并定位，不同/缺失/未校验只在右下角发红色错误。
- 助手选区：Word DOM 文字选区、Excel 单元格范围选区都进入 doc-qa / 主 Agent 的 `pdfContext`（历史字段名，内容现为通用查看器上下文）。

## 2. 链路

```text
文件树打开 Word/Excel
  → renderFile 分派到 renderWordFile / renderExcelWorkbook
  → 只传相对/绝对路径，不搬字节到主 JS
  → md-word-preview / md-excel-preview 模块按需加载重依赖
  → asset 协议读字节（文件大小硬上限 80 MB）
  → Word: docx-preview 渲染 DOM；Excel: (.xls 经 SheetJS 转临时 XLSX) → ExcelJS → FortuneSheet
  → 页面内选择 / 定位 / 选区 → getCurrentViewerAgentContext
  → openDocQA / sendRagQuery 的 pdfContext → 后端只读 LLM 上下文

索引
  → DocumentLoader（唯一入口）
  → Word/Excel 结构化提取（locator_spans）
  → Markdown 分块 → 文本匹配归因 locator → SourceInfo.locator
  → Lance/BM25 source_json → RRF → 搜索/聊天来源 → 点击引用
  → document_source_check 哈希校验 → 打开 → 等待 viewer 激活 → locate(locator)
```

## 3. 后端实现

| 文件 | 职责 |
|---|---|
| `tauri/src-tauri/src/core/document/provenance.rs` | `DocumentLocator`、`LocatorSpan`、`SourceInfo.locator`；分块后按文本窗口匹配到结构 span；来源聚合键含 locator |
| `tauri/src-tauri/src/core/document/word.rs` | zip + roxmltree 读正文/页眉/页脚/脚注/尾注及正文文本框段落；解析标题栈、段落、表格行、`w14:paraId`、quote、block_path |
| `tauri/src-tauri/src/core/document/excel.rs` | zip + roxmltree 读 workbook/rels/sharedStrings/sheets；每个非空行一个 Excel locator（sheetId/name/range/cells）；公式文本与缓存结果分开保留 |
| `tauri/src-tauri/src/core/document/loader.rs` | DOCX/DOCM/XLSX/XLSM 先走结构化读取；失败回退 anydoc 文本且不伪造 locator；新增 `locator_spans`；转换器版本 `anydoc@0.2.4+office-structured1` |
| `tauri/src-tauri/src/core/db/conversion_cache.rs` | 缓存保存/恢复 `locator_spans` |
| `tauri/src-tauri/src/commands/llm.rs` | 引用来源按文档 + locator 聚合；查看器上下文标签改为通用 PDF/Word/Excel |

- Word 正文以 Markdown 形态进入原有分块链路；分块后 `attach_source_info` 生成 `locator`。
- Excel 每行以 `H1200: 定位目标 ✓ | ...` 形态进入分块；同一行的 chunk 带 `sheet_name`、`sheet_id`、`range` 和实际贡献 `cells`。
- 小 Word 文档整篇落在一个 chunk 时归到该 chunk 的首个结构块（例如标题），这是 chunk 粒度近似，不冒充精确到词。
- `DocumentSource.locator_spans`、`SourceInfo.locator` 都带 `#[serde(default)]` 兼容旧 `source_json`；但旧 Office 索引缺 locator，必须重建一次才能点击跳转。
- 旧转换缓存由 `anydoc@0.2.4+office-structured1` 失效一次；其他 Office 文案仍由 anydoc 处理。

## 4. 前端实现

| 文件 | 职责 |
|---|---|
| `css_js/modules/js/documents/office/exceljs-adapter.mjs` | ExcelJS → FortuneSheet 显示模型；冻结窗格、公式缓存、布尔 TRUE/FALSE、数字格式、合并/边框/行列、隐藏行列；不执行公式；限制 150 万单元格/工作簿 |
| `css_js/modules/js/documents/office/excel-preview.mjs` | 主线程按需加载 React/FortuneSheet；只读配置、防误删 hooks、冻结敏感滚动定位、选区上下文、生命周期与 Worker 超时/取消 |
| `css_js/modules/js/documents/office/excel-worker.mjs` | ExcelJS 解包/转换/ZIP 预检独立 module Worker；主线程 30 秒超时或切换文件时 terminate，字节经 Transferable 传入 |
| `css_js/modules/js/documents/office/word-preview.mjs` | docx-preview 渲染；按 quote 定位并短暂高亮；DOM 选区→助手上下文；清理外链/远程图片；错误回退 |
| `css_js/modules/js/documents/office/file-access.mjs` | 大小先检、asset fetch、超时与小文件 binary fallback |
| `css_js/main.js` | 路由到只读查看器、生命周期销毁、等待 viewer 就绪、引用哈希校验后的 locator 定位、来源 badge、工具栏/选区守卫 |
| `css_js/modules/js/ai/doc-qa.js` / `agent.js` | Word/Excel 选区快照与当前查看器上下文接入 doc-qa / 主 Agent |
| `css_js/modules/js/documents/global-search.js` | Office locator 徽标；有出处时阻止误导性兜底提示 |
| `tauri/scripts/patch-office-deps.mjs` | postinstall 修复 FortuneSheet 1.0.4 `allowEdit=false` 点击崩溃（与 DSH 公开补丁同样的最小守卫） |

### 只读边界

- Word 仅由 docx-preview 生成 DOM；无 contenteditable、无保存/编辑按钮；链接去 `href` 且不可点击，远程图片不加载。
- Excel 设置 `allowEdit=false` + 工作表保护 + `beforeUpdateCell/beforePaste` 等 hooks 返回 false + 移除工具栏/公式栏/右键菜单 + 页签不可重命名；`allowEdit=false` 补丁后不再触发 InputBox 无限更新。
- Excel 不导入或显示图表、图片、条件格式、自动筛选、数据验证；超链接只显示文字。布局/样式是实用保真，不承诺等同 Excel 打印版。
- 文件上限 80 MB，Excel 显示模型额外限制 150 万单元格；Word XML 与 Excel sheet XML 解压上限见两个 parser；超限明确报错并可回退文本预览。

## 5. 第一轮全量回归

- `cargo test --lib`：1114 passed / 0 failed / 3 ignored（含 Word/Excel parser、provenance、缓存、来源聚合和原有回归）。
- `npm run build`：成功（含 Vite 打包 + minify-dist）。
- `npm run test:office-ui`：Edge headless 通过；覆盖 Excel 导入统计/合并/冻结/公式缓存/布尔/定位/只读输入，Word 渲染/定位/DOM 选区上下文。
- Node syntax checks / production main page smoke：通过（仅 Tauri API 在纯浏览器下按预期缺失）。
- 新增测试夹具：`tauri/src-tauri/tests/fixtures/office/poc-workbook.xlsx`、`poc-workbook.xls`、`poc-workbook.docx`、`poc-workbook-rich.docx`（Word 完整预览回归用）。

### 第一轮回归发现并修复的问题

1. **冻结窗格会遮住定位目标**：`scroll.targetRow` 放到滚动区首行会被固定表头盖住；按冻结行列数反向补偿并加 UI 回归断言/截图人工确认。
2. **引用点击与查看器挂载竞态**：`openFileFromPath` 只触发点击、不等待查看器就绪；Office 引用改为等待 viewer active 后再 `locate`。
3. **Office 来源错误合并**：此前仅按页去重，多个 Word/Excel 位置会被合并成一条或丢 locator；来源键改为文档 + locator，聊天来源同样走该键。
4. **Word 选区上下文在原逻辑中只认 PDF**：doc-qa / main Agent 泛化为当前查看器上下文，并允许 Office 文件进入小助手白名单。
5. **旧来源兜底误导**：全局搜索对带 locator 的 Office 来源不再追加“未定位到精确位置”的二次提示；有没有校验仍由 P0 哈希规则决定。
6. **只读来源的潜在 XSS/外部请求**：Word 渲染后清除 script/iframe/object/embed/link，去掉链接 href，阻止远程图片。
7. **缩放/文件规模风险**：增加 80 MB 文件上限、ExcelJS 150 万单元格上限、解压 XML 上限与明确的错误/文本回退。

### 第二轮 code review 后修复

1. **DOCX 只索引正文造成搜索回归**：结构化提取最初只读 `word/document.xml`，会漏页眉页脚/脚注/文本框；现补齐页眉、页脚、脚注、尾注和正文文本框的段落/表格定位，并保留每个 part 的 `WordStory`。
2. **大写扩展名无 locator**：`REPORT.DOCX`/`ABC.XLSX` 曾因比较未转小写走 anydoc；现统一小写后匹配，并加测试。
3. **重复段落定位错行**：Word 定位最初只按 quote 找最短块；现优先使用 `part/story + block_path + heading_path`，并保留标题路径匹配和脚注数字容错，同时加重复段落 UI 回归。
4. **主 Agent Office 上下文仍被标成 PDF 且没有 Office 工具**：RAG `agent_query` 的上下文标题改为通用查看器，并为 docx/docm/xlsx/xlsm 注册绑定的只读 doc_outline/doc_search/doc_read_section 工具（不注册 doc_edit）。
5. **普通 Chat 未发送 Office 选区**：非 RAG 路径改用统一 `getCurrentViewerAgentContext()`。
6. **只读依赖补丁不完整**：postinstall 在 React 崩溃守卫外补上 core 1.0.4 的剪贴板 HTML 转义、只读冻结分隔线和只读触摸板滚动修复。
7. **locator 匹配哈希窗口长度不一致**：PDF/Office 共用的 16 字索引 gram 与 24 字查询窗口不匹配，快路径失效；已统一为 24 字并保留短文本 fallback。
8. **同路径重载时旧选区快照**：Word/Excel 卸载/重载会通知 doc-qa 清除旧选区快照；主 Agent 上下文也统一走当前查看器入口。
9. **Word 选区没有位置**：Word DOM 选区上下文补上当前标题路径；doc-qa 的选区快照清理与标题路径均有回归断言。
10. **ExcelJS 解析拖入主线程**：现已把 ZIP 预检、ExcelJS 解码与显示模型转换移入 module Worker；字节用 Transferable 传入，超时（30 秒）、切换文件/卸载调用 `worker.terminate()` 并 reject 挂起任务，成功即释放 Worker。主题颜色在 Worker 无 DOMParser 时用受限 XML 正则解析。回归已覆盖取消、超时、超大文件和正常渲染。

### 联调时发现的 AMD 全局冲突

`main.html` 先加载了 Monaco 的 `monaco-editor-loader.js`，它会建立全局 AMD `define`。FortuneSheet 的 UMD 依赖 `numeral` 检测到 `define.amd` 后在 ES module chunk 里调用 `define(factory)`，抛出 `Can only have one anonymous define call per script file`，Excel 查看器随后回退文本。修复：仅在主线程动态 `import` React/FortuneSheet/CSS 的这段期间临时设置 `window.define = undefined`，并在 `finally` 恢复原值；不改变 Monaco 后续加载。`office-viewer-harness.html` 现在先加载同一个 Monaco loader，UI 回归断言 AMD `define` 存在、FortuneSheet 加载后仍被恢复且 Excel 正常打开。

### 界面与旧版 .xls 统一

- `.xls` 不再走旧的 SheetJS HTML 表格，而是由同一 Worker 中的 SheetJS CE 读取 BIFF 工作簿、写成临时 XLSX（仅内存，不写回）后交给 ExcelJS→FortuneSheet；`.xls` 与 `.xlsx/.xlsm` 共用表头、工作表页签、选区、定位和只读外壳。旧 `renderExcelFile`/`switchExcelSheet` 死代码已删除。
- 表头文字改为“表格预览”；原描述不再平铺，改为复用系统 `.setting-help` 的 `ⓘ` 图标 + Tippy `theme: 'custom'`（`--color-bg` / `--color-text` / `--color-border` 等主题变量）的 hover/focus 浮层，与系统设置/help 及 Power/VPN 面板的主题色一致；不再使用自定义深色气泡样式。右上角“演示”按钮已移除。
- 回归 harness 按 `main.html` 的同序加载 Popper → Tippy → Monaco，验证 `ⓘ` 使用 `setting-help`/`custom` Tippy、浮层可显示且卸载后清理，并断言表头没有演示按钮。
- Excel 打开过渡态不再使用自建的 `.mdgo-office-loading` 网格，改为与 PDF 完全相同的 DOM/CSS：`.mdgo-pdf-loading` + `.mdgo-pdf-spinner` 旋转指示器，文案“正在加载中…”，复用 `main.css` 的主题变量与动画；回归在延迟 `get_file_meta` 期间断言结构、`role=status` / `aria-live` 和无旧 loading 类。
- FortuneSheet 右侧 `.luckysheet-scrollbar-y` 的 `z-index` 为 1003，高于原先 1000 的右侧悬浮页签，导致滚动条压住“文件小助手”开关并吞掉点击。已将 `.doc-qa-toggle-btn`（以及同层的 `.toc-toggle-btn`）提高到 1004；UI 回归在滚动条真实重叠区域做 `elementFromPoint` 与鼠标点击断言。
- `.xls` 的边界：SheetJS CE 不提供 BIFF 冻结窗格元数据，因此转换后冻结数为 0；数值格式、缓存值、合并/隐藏表保留，公式显示仍依赖原文件携带的缓存（测试夹具由 SheetJS 转写丢失公式元数据，只验证缓存值/格式）。Rust 侧结构化 locator 仍只覆盖 `.xlsx/.xlsm`；`.xls` 走 anydoc 文本索引、无结构化 locator。

### Excel 查看器 header 与演示入口（2026-12-27）

- 关闭 FortuneSheet 底部 `SheetTab`（`showSheetTabs:false`），把工作表切换与缩放移到顶部 `.excel-preview-bar`：
  - 页签做成 header 内的分段式 pill：图标 + 名称、当前页签白底高亮、hover/focus 态；隐藏工作表不显示。点击调用 `activateSheet`；`afterActivateSheet` / `afterSelectionChange` 钩子同步高亮，`locate()` 切换工作表后页签也同步。
  - 交互：页签只响应点击切换（不提供键盘切换快捷键）、页签溢出时鼠标滚轮横向滚动、当前页签自动滚入可见区。
  - 恢复缩放控件（`−` / 百分比 / `+`，100% 可点开预设菜单，点击外部或 Esc 关闭）：通过 `applyOp` 写 FortuneSheet 的 `zoomRatio`（context + 当前 sheet），与内置 ZoomControl 语义一致（按 sheet 记忆、切换 sheet 恢复）；不提供键盘缩放快捷键（拦截 FortuneSheet 内置的 `Ctrl+/-/0`）。
- 移除 header 的「表格预览」文字；保留 `.setting-help .excel-preview-help` 的 ⓘ + 系统 Tippy（`custom` 主题）hover/focus 说明，与页签同处 header。
- header 右上角新增「演示」按钮（`btn btn-orange btn-sm`，与系统 `#demo-btn` 一致），点击调用主页面 `window.toggleDemoMode()`（全屏 + 缩放 + 退出条/缩放控制）；演示模式下 `.demo-mode .excel-preview-bar` 隐藏 header。
- UI 回归：断言顶部页签展示/隐藏表过滤/点击切换与高亮/定位后高亮同步、键盘快捷键不切换 sheet/不缩放、无底部 SheetTab、无「表格预览」文字、放大缩小按钮与预设菜单、按 sheet 记忆缩放、演示按钮样式与调用，以及 Tippy 行为。

### 演示模式：Excel 缩放清晰化与缩放按钮按类型显示（2026-12-27）

- Excel 演示字体虚化原因：`enterDemoMode` 对 `contentMain` 设 CSS `zoom=1.4`，而 FortuneSheet 是 canvas 位图渲染，CSS zoom 只会把位图放大（不重绘），所以字发虚。修复：Excel 演示不设 CSS zoom，改调 `MdExcelPreview.getZoom/setZoom` 走 FortuneSheet 内部 `zoomRatio`（按新比例重绘 canvas）；退出演示恢复进入前的缩放比例。
- 演示缩放按钮（右上角 hover 出现的「放大 / 缩小 / 重置」）不再对所有类型显示：新增 `_demoZoomCapability()` 仅对 image / mermaid / graph / excel 返回可用类型；Markdown、代码、HTML、JSON、CSV、书签、画布、词云等其他内容不创建 trigger/controls（hover 右上角无按钮）。
- 修复此前 `_customDemoZoom` 对所有可见容器一律 `return true` 导致缩放按钮空转的问题：统一由 `_runDemoZoom(type)` 按能力分发（图片走 `zoomImage/resetZoom`，Mermaid 走 pan/zoom 控制器，图谱走 `graphZoomIn/Out/reset`，Excel 走 `zoomRatio`）。
- 演示缩放按钮的发现提示：可缩放类型进入演示后，缩放按钮自动亮出约 2.6 秒后淡出；悬停顶部触发条或「退出演示」按钮时，退出条与缩放按钮同步显示，离开后（1 秒延迟）同步隐藏；悬停右上角触发区或按钮本身仍只显示缩放按钮。

### Word 完整预览链路复查（2026-12-27）

对 `.docx/.docm` 从打开到页面展示做了一轮全量核对，补齐三处配置/健壮性问题：

1. **页间距重复**：docx-preview 默认给每个 `section.docx` 设 `margin-bottom:30px`，而我们的 `.docx-wrapper` 又用 `gap:18px` 控制页间距，实际变成 48px；已把 section 的 `margin-bottom` 归零，由 wrapper gap 唯一控制，并加 `getComputedStyle` 回归断言。
2. **遗漏 `experimental` 制表位**：docx-preview 的 `experimental` 选项负责把 Word 制表位渲染成 `.docx-tab-stop`（否则退化成空格）；已启用，回归断言富夹具中 2 个制表位成 span。
3. **空白/损坏文档未回退**：docx-preview 对空正文可能只产出 `<style>` 而不产出 `<article>`，原实现会显示空白页；现渲染后若无 `article` 主动抛错，交给上层回退文本预览。
4. **加载过渡统一**：Word 的加载态同样改用 `.mdgo-pdf-loading` + `.mdgo-pdf-spinner`，与 PDF/Excel 一致。

新增富夹具覆盖：页眉、页脚、分页（2 个 section）、行内加粗/斜体/下划线/颜色/字号、制表位、项目符号与编号列表、合并单元格表格、内嵌图片（base64 data URL）。UI 回归逐项断言这些结构真实渲染，确认 `renderHeaders/renderFooters/renderFootnotes/renderEndnotes/breakPages/ignoreFonts/useBase64URL/experimental` 等选项生效。

## 6. 仍需明确的产品边界

- FortuneSheet 1.0.4 是编辑库：正式采用依赖本地补丁；升级依赖需重新回归，不能静默丢掉补丁。
- 仅 Windows Edge/Chromium 头less 验证；macOS WKWebView、Linux WebKitGTK、真实 Tauri 跨平台 WebView 需发版前回归。
- Word 结构定位覆盖正文段落/标题/表格行，以及页眉页脚、脚注/尾注和正文文本框的段落；批注不纳入只读索引（边界为不处理评论/修订），这些 story 的定位按 part/quote 回退，不保证跨多页页眉的首次出现之外还能逐一区分。
- Word 小文档整篇一个 chunk 时，locator 采用匹配到的首个结构块；若产品要求每条命中都精确到具体句子/单元格，需要再细分 Word chunk 粒度。
- Excel 公式显示 Excel 保存的缓存结果，无缓存时留空；不计算新值。数据验证/超链接/图表/条件格式/图片不在显示范围。
- `.xls` 进入同一 FortuneSheet 只读网格，但经 SheetJS 转换不保留冻结窗格，也不伪造 Rust locator；`.xlsb/.ods` 等更旧/其他表格格式仍保持文本预览。
- ExcelJS 解析现在在可终止的 Worker 中，主线程保留 React/FortuneSheet 渲染；ZIP 预检（中央目录条目数 50,000 / 解压总量 400 MB）、80 MB 压缩文件与 150 万单元格上限、30 秒超时、切换文件取消和文本回退共同生效。Word 的 docx-preview 同时依赖解析与浏览器 DOM 布局 API（`document`、Range/计算样式），本次未强行搬入 Worker；其 80 MB 文件与 64 MB 单 part XML 上限仍在，但 Word 排版本身仍可能阻塞主线程，属于已知剩余风险。
