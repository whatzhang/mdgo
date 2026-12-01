# Markdown 编辑器「编辑与渲染同屏」实现机制调研报告

> 调研范围：商用 / 开源主流 Markdown 编辑器中"所见即所得（WYSIWYG）/ Live Preview / 同屏实时渲染"的技术实现。
> 调研方式：web 检索 + 一手文档/源码文档/发布日志/逆向分析文章交叉验证。文中所有关键结论均附来源链接。
> 注意：Typora 为闭源产品（逻辑代码加密），其内部机制部分来自逆向分析与社区文章，属"推定性结论"，文中已标注置信度。

---

## 一、问题定义：什么叫"编辑和渲染在同一界面"

Markdown 是纯文本标记语言，天然存在两个状态：**源码态**（`## 标题 **粗体**`）与**渲染态**（大号粗体字）。"同屏实时渲染"要解决的核心问题是：

> **如何在一个编辑界面里同时维护源码与渲染态的映射，并保证光标、选区、输入法、撤销栈、剪贴板在两态之间不丢。**

实现上归结为三个基本问题：

1. **渲染单位**：整文档渲染 / 按块（block）渲染 / 行内装饰（inline decoration）；
2. **源码↔渲染映射与同步**：单 DOM 覆盖式（一个 DOM 里既存源码又存渲染）、双 DOM 同步式（左右两个 DOM）、装饰器覆盖式（源码 DOM 恒真，视觉上替换/隐藏）；
3. **光标与输入法**：字符偏移量 ↔ 视觉位置的双向换算，以及 IME 组合期（composition）不得重建 DOM。

下文按产品逐一分析，最后归纳为五大技术流派。

---

## 二、逐产品 / 项目分析

### 2.1 Typora（商用，闭源；Electron + 自研即时渲染引擎）

**核心架构**
- Electron（Chromium + Node.js）跨平台壳，主进程/渲染进程分离；渲染进程内是自研的"即时渲染 / Hybrid View"引擎，基于 **AST 实时解析**驱动渲染（[百度百科 Typora 词条](https://baike.baidu.com/item/typora/59397163)、[CSDN 文库：揭秘 Typora 底层渲染机制](https://wenku.csdn.net/column/gfrtj41eck)）。
- 逆向分析证实其 JS 逻辑（`atom.js`）加密存储于 `app.asar`，由原生 `main.node`（napi）解密加载——**渲染引擎细节不公开**（[52pojie：Typora 最新版逆向分析](https://www.52pojie.cn/forum.php?mod=viewthread&tid=1990569)）。
- 渲染单位为**按块**（段落/列表项/代码块各自为独立渲染单元）。社区对其引擎的分析认为采用"AST diff → 局部 DOM 修补"策略：修改一个标题只替换对应 `<h1>`，不重建整个文档（[CSDN 文库同上](https://wenku.csdn.net/column/gfrtj41eck)）。

**源码↔渲染映射与同步（单 DOM 覆盖式）**
- 输入即触发：键入 `# ` 的瞬间隐藏 `#`、放大加粗当前行、光标留在原位；底层 Markdown 源码不变，Ctrl+/ 切源码模式可验证（[腾讯云专栏：所见即所得的 Markdown](https://cloud.tencent.cn/developer/article/2714357)）。
- 光标保持是最大难点：源码以字符偏移计，渲染后 `**加粗**` 的星号被视觉隐藏，光标需按"渲染前偏移 ↔ 渲染后视觉位置"双向映射（同上）。
- 关于"虚拟滚动、分屏 DOM 同步"的说法：**未能找到可靠证据**。Typora 是单编辑区 WYSIWYG，"源码模式"是切换视图而非分屏同步；虚拟滚动亦无一手证据。反例证据是长文档（万字级）在有格式区输入明显卡顿、源码模式/代码块内流畅（[CSDN：Typora 输入文字卡顿的问题](https://blog.csdn.net/w8y56f/article/details/147880782)），说明其可见区优化有限。**建议按"按块渲染 + AST 局部修补"理解，勿采信虚拟滚动说法。**

**光标 / IME**
- 历史 bug 集中在 IME 与光标：中文引号/括号无法输入、emoji 后光标跳动、YAML 块下输入中文截断+光标错位直至崩溃（[Typora 0.9.71 发布日志](https://support.typoraio.cn/What's-New-0.9.71/)、[typora-issues #5945](https://github.com/typora/typora-issues/issues/5945)）。这是"视觉层隐藏标记"路线的典型代价。

**复杂元素**：代码块（高亮、可折叠）、表格（专用表格编辑 UI）、LaTeX（MathJax）、Mermaid/流程图、图片、TOC、脚注、YAML frontmatter 均按块特化渲染；提供源码模式兜底修复格式问题。

**性能**：按块局部渲染使常规文档流畅；超长文档/超长代码块为已知痛点（[华为云博客：Typora 代码块功能优化](https://bbs.huaweicloud.com/blogs/471159)）。

**扩展性**：CSS 主题可换；**无插件 API**（闭源）。自定义语法需等官方支持。

**已知坑**：闭源不可二次开发；IME 边界 bug 多年未清零；长文档性能非线性下降。

---

### 2.2 Obsidian（CodeMirror 6 + 自研 Live Preview）

**核心架构**
- 编辑器内核为 **CodeMirror 6**。Live Preview（又称"WYSIWYG 模式"）于 v0.13.0（2021-11-10）以实验特性发布：隐藏 Markdown 格式符号、wikilink/图片/音视频/PDF 嵌入即显、块级 `$$` LaTeX 渲染（[obsidian-help v0.13.0 Release notes](https://github.com/obsidianmd/obsidian-help/blob/ced32050c0d9d1e1f8d3faa19a8ba8474d75a32d/Release%20notes/v0.13.0.md)）。
- 渲染单位：**行内 decorations + 块级 widget**。属于"装饰器覆盖式"：文档（Markdown 源码）恒为真相，视图层做替换。

**源码↔渲染映射与同步（装饰器覆盖式）**
- 典型行为（Obsidian 风格 Live Preview 的通用契约）：**光标/选区触及的块展开为源码，其余块渲染**。第三方复刻实现的描述高度一致："点击任意行编辑该行 raw source，光标在点击处；移开后渲染恢复；没有 preview/editor 切换、没有缓冲——切换只是一次 decoration update"（[@fedoup/markdown-editor README](https://www.npmjs.com/package/@fedoup/markdown-editor)、[atomic-editor README](https://github.com/kenforthewin/atomic-editor/blob/main/README.md)）。
- callout 等复杂块：光标在外时整块渲染为 **block widget**；光标进入时"widget 换回源码行，并缓存 detached 元素"（[saberzero1/motions 1.0.1 变更日志](https://newreleases.io/project/github/saberzero1/motions/release/1.0.1)）。
- 插件侧双渲染管线：编辑模式用 CM6 `StateField + DecorationSet`，阅读模式用 post-processor + `MarkdownRenderChild` 注入 HTML（[DeepWiki：any-block 的 Obsidian 插件架构](https://deepwiki.com/any-block/any-block/3.1-obsidian-plugin)、[CodeblockCustomizer 双渲染系统](https://deepwiki.com/mugiwara85/CodeblockCustomizer/2.2-view-systems)）。

**光标 / IME**
- 光标进入/离开块时的 widget↔源码切换是核心机制，但带来时序 bug：focus 恢复后装饰展开与 `coordsAtPos()` 读到 stale 布局冲突，块光标显示错误字符（需 `requestAnimationFrame` 延迟重测）（[saberzero1/motions 0.65.0](https://newreleases.io/project/github/saberzero1/motions/release/0.65.0)）。
- 视觉选区（visual selection）本质是 decoration 而非原生 selection，行选择/yank 后高亮残留是典型坑（同 1.0.1 日志）。

**复杂元素**：嵌入预览（wikilink/图片/PDF/音视频）、块级 LaTeX、callouts、表格（Live Preview 表格渲染但单元格内编辑体验受限，光标处回退源码）、代码块（折叠+高亮）。

**性能**：CM6 只渲染 viewport/visibleRanges；decorations 用 RangeSet 增量 map（见 2.7）。

**扩展性**：全量 JS API + CM6 扩展体系，插件生态极大（obsidian 社区插件数以千计）。

**已知坑**：widget 无 mark decoration 可达（样式需直接操作 DOM class）；IME 组合期更新装饰导致候选框/字符丢失类问题需特殊处理；"同一文档两套渲染"（LP vs 阅读模式）需插件维护双管线。

---

### 2.3 Mark Text（开源；muya 内核，contenteditable + 按块渲染）

**核心架构**
- Electron（主进程/预加载/渲染进程三层）+ Vue 3 + Pinia UI 层；核心编辑引擎 **muya** 是纯 JS/DOM 库（禁用 Electron/Node API），定位为可复用的实时预览 Markdown 编辑内核（[MarkText ARCHITECTURE.md](https://raw.githubusercontent.com/pedoc/marktext/refs/heads/develop/docs/dev/ARCHITECTURE.md)）。
- 数据层：**JSON State + Block Tree**——整篇文档建模为块树，每段/标题/列表项/代码块/表格是一个 `Block`；`Map<muId, Block>` + 兄弟双向链表 + 父子引用，任意块 O(1) 查找、O(1) 插删、局部渲染（[MarkText Wiki：WYSIWYG 块结构与协同编辑](https://opendeep.wiki/marktext/marktext/7-muya-engine/7.3-block-structure)）。
- 每块一个 `contenteditable` 节点；块内文本经 **Markdown 词法分析（lexical analysis）**生成行内 token 渲染，编辑后局部重渲染并**回设光标/选区**（[Jocs：Muya 编辑器介绍及架构](https://github.com/Jocs/jocs.github.io/issues/28)）。
- `ContentState` 是块树唯一可变入口；块级原子操作（update/replace/remove/merge/insert）以 `muId` 为主键记 Operation Log，支撑协同（OT/CRDT 思路）与远端幽灵光标（同 Wiki）。

**源码↔渲染映射（单 DOM 覆盖式，D2 变体）**
- 与 Typora 不同：muya 的**数据层是 JSON 而非 Markdown 字符串**，Markdown 是序列化格式。渲染态 DOM 直接反映 JSON 块树，"源码"是导出视图。
- 块内行内语法（粗体/斜体/行内码）渲染后标记隐藏，光标进入可编辑底层文本，词法器保证 round-trip。

**光标 / IME**：以 `(block | muId, path, offset)` 三元组定位字符位置；重渲染后按 token 映射回设光标。IME 相关问题与 contenteditable 浏览器行为强绑定（浏览器 quirk 多）。

**复杂元素**：块类型覆盖 paragraph/heading/list/table/code/math/image/toc/frontmatter/multilineBlockquote/github-alert 等；任务列表用判别联合 meta 区分有序/无序（有序禁止"勾选后移至末尾"以免破坏编号）；表格有专用 UI。

**性能**：块级局部渲染，修改成本与文档长度解耦；新 TypeScript 内核 `@muyajs/core` 支持 JSON state + OT 协同（[DocSearch：MarkText 仓库概览](https://docsearch.algolia.com/mcp/docs/repo/marktext/marktext)）。

**扩展性**：muya 自带插件套件（UI 插件：快速插入、格式工具条等），内核与 UI 解耦。

**已知坑**：contenteditable 的输入法/复制粘贴/跨块选区是最大 bug 来源；块间合并/拆分时光标回设逻辑极复杂；工程量大导致项目维护缓慢。

---

### 2.4 Vditor（开源；三模式，Lute 引擎 + contenteditable）

**核心架构**
- TypeScript 浏览器端编辑器，Markdown 解析由 **Lute** 引擎完成（Go 编写、GopherJS 编译为 JS，亦服务链滴社区）（[@yltrcc/vditor 技术架构文档](https://www.npmjs.com/package/@yltrcc/vditor)、[Lute API 文档](https://pkg.go.dev/github.com/88250/lute)）。
- **三种模式三套实现**：`src/ts/wysiwyg/`（所见即所得，面向 Markdown 不熟的用户）、`src/ts/ir/`（即时渲染，"类似 Typora，理论最优雅"）、`src/ts/sv/`（分屏预览，传统左右分屏）（同上；[@siyuan-community/vditor](https://socket.dev/npm/package/%40siyuan-community%2Fvditor)）。
- Lute 针对三种模式提供**专用 DOM 转换 API**：`Md2VditorDOM`（WYSIWYG）、`Md2VditorIRDOM`（IR）、`Md2VditorSVDOM`（SV），以及对应的 `HTML2Vditor{,IR,S}DOM` 处理各模式下的粘贴转换（[Lute pkg.go.dev](https://pkg.go.dev/github.com/88250/lute)）——即**同一 Markdown 在不同模式下渲染成不同 DOM 形态**。

**源码↔渲染映射**
- IR 模式：contenteditable + 按块即时渲染，与 Typora 同路线（块级"渲染/展开源码"切换，光标处显示标记）。
- WYSIWYG 模式：接近富文本，标记隐藏为格式；SV 模式：双栏（左编辑右预览），属流派 A。
- 三模式共享 Lute 解析与工具链（格式化、语法树查看、CommonMark/GFM 兼容）。

**光标 / IME**：contenteditable 路线，IME 兼容依赖浏览器；IR 模式渲染切换时需光标回设（与 muya 同类难点）。

**复杂元素**：内置 KaTeX 公式、Mermaid/ECharts 图表、高亮、任务列表、表格、脚注；IR/WYSIWYG 下按块特化渲染。

**性能**：按块渲染 + Lute 增量解析；SV 模式整块重渲染可节流。

**扩展性**：可配置项 10+，支持原生 JS/Vue/React/Angular/Svelte 封装；插件化不及 Obsidian 但可嵌入。

**已知坑**：三模式行为一致性维护成本高；contenteditable 固有 quirk；Lute 为 Go→JS 编译产物，体积较大、调试门槛高。

---

### 2.5 Milkdown（ProseMirror + remark 插件生态）

**核心架构**
- 数据管线：**Markdown 字符串 → remark → mdast → ProseMirror 文档**，反向由 ProseMirror 文档序列化回 mdast→Markdown（[Milkdown Transformer API](https://milkdown.dev/docs/api/transformer)、[Milkdown Core API](https://milkdown.dev/docs/api/core)、[Milkdown 架构综述](https://codewiki.google/github.com/Milkdown/milkdown)）。
- 转换层 API：`ParserState`（状态机：`injectRoot/openNode/closeNode/addNode` 把 remark AST 变成 PM state）与 `SerializerState`（反向）。每个语法插件同时声明 **schema（PM 节点/标记）+ 解析 + 序列化**，是"schema 驱动"的双向映射。
- 编辑体验（input rules、keymap、history、剪贴板）全部来自 ProseMirror；上层有 `@milkdown/kit` 与 Crepe（开箱所见即所得预设）。

**源码↔渲染映射（流派 B，但 mdast-native）**
- 编辑态是 PM 富文本 DOM（所见即所得），Markdown 是输入/输出格式。Milkdown 的特殊性在于保留 mdast 中间层，往返（round-trip）保真度优于"直接字符串序列化"的方案。

**光标 / IME**：光标/选区由 ProseMirror 管理（业界最成熟的模型之一）；IME 由 PM 的 DOM 事件处理兜底，但仍有组合期已知边界（PM 官方处理 composition 的历史包袱）。

**复杂元素**：表格（PM table 插件）、公式/代码块（原子节点 + node view）、图片、脚注（社区插件）；自定义语法 = 写一个声明 mdast↔PM 映射的插件。

**性能**：PM 视图按需更新 DOM；大文档表现良好，但 mdast 全量转换在超大文档导入导出时是 O(n)。

**扩展性**：**最强项**——remark 插件生态（remark-math、remark-gfm 等）+ PM 插件生态双吃。

**已知坑**：round-trip 边界 = PM schema 可表达的节点集合；标记风格（`*` vs `_`）、空白、转义等无法逐字保真（参见 2.6 的 Outline 白皮书结论）；学习曲线陡（需同时懂 remark 与 ProseMirror）。

---

### 2.6 Tiptap / ProseMirror 系（Notion 风格 block editor）

**核心架构**
- ProseMirror：文档 = schema 定义的 JSON 树，视图 = 渲染该树的 contenteditable。Tiptap 是 PM 的易用封装（命令、扩展、React/Vue 绑定）。
- Markdown 支持：官方 `@tiptap/markdown` 扩展集成 **MarkedJS** 解析 + `MarkdownManager` 双向转换（解析 Markdown 进编辑器、序列化编辑器内容回 Markdown）（[Tiptap 双向 Markdown 支持发布公告](https://tiptap.dev/blog/release-notes/introducing-bidirectional-markdown-support-in-tiptap)）。
- 社区工程实践（避坑）：`@tiptap/markdown` 的 beta parser 会静默丢表格/嵌套列表/mention 内容，成熟做法是"marked 渲染 HTML → PM HTML parser 载入，`@tiptap/markdown` 只做 `getMarkdown()` 序列化"（[multica 迁移 commit](https://github.com/multica-ai/multica/commit/097630c73378f804653c7c30d1a63ac39e96b7f0)）。

**源码↔渲染映射（流派 B）**
- 编辑态即富文本（Notion 风格块编辑器：slash menu、拖拽把手、块 handle）；Markdown 只是边界格式（粘贴识别、导入导出、markdown shortcuts 自动转换——输入 `# ` 变标题块）。
- 典型教训（Lexical→Tiptap 迁移报告）：Markdown 序列化必须"不碰文档"——用 ProseMirror Decorations 做注释高亮，序列化才能干净；若中间格式归一化会造成源文件 offset 漂移，锚点错位（[omnigent TIPTAP_MIGRATION_NOTES](https://github.com/omnigent-ai/omnigent/blob/eebef8041fe4beddc61ea232b951cddddd7f890/web/TIPTAP_MIGRATION_NOTES.md)）。

**光标 / IME**：PM 光标模型成熟；IME 组合输入由 PM 内部处理（各浏览器仍有小坑但生态有大量修复积累）。

**复杂元素**：表格/嵌套列表/图片/代码块均是 schema 节点 + node view；公式/Mermaid 通过自定义原子节点 + node view 实现。

**性能**：PM 增量 DOM 更新 + node view 按需渲染；协同（Y.js/prosemirror-collab）成熟。

**扩展性**：PM 插件体系 + Tiptap 扩展市场；企业级首选。

**已知坑**：**Markdown round-trip 有损**——Outline 白皮书明确："往返保证的边界与 ProseMirror schema 可表达的节点集合一致"，markdown-it 解析 + 自研序列化才能逼近保真（[Outline 白皮书](https://www.cncf.co.kr/wp-content/uploads/2026/06/Outline_whitepaper.pdf)）；"Markdown 源码即真相"被打破（用户手写的 `*`/`_`/转义会被归一化）。

---

### 2.7 CodeMirror 6 的 Markdown Live Preview 方案（装饰器覆盖式，流派 C 的标准实现）

**核心架构与机制**（CM6 官方文档为一手依据）：
- `@codemirror/lang-markdown` 提供 Markdown 的 **lezer 增量解析语法树**；装饰来源是 `EditorView.decorations` facet，数据结构为 `RangeSet<Decoration>`，文档变化时 `map(tr.changes)` 增量更新（[CodeMirror Decorations 示例](https://codemirror.net/examples/decoration/)）。
- 四类装饰：`mark`（加属性/包裹元素——语法高亮即此）、`widget`（插入 DOM，如复选框/图片）、`replace`（**隐藏一段文本**，可挂 widget 替换——live preview 的核心）、`line`（整行属性）。
- **性能关键**：间接装饰（view 函数产出）只对 `viewport` / `visibleRanges` 生效；语法树只遍历可见区一次（跨 visible range 的节点不重复生成）。
- **atomicRanges facet**：把 replace 区域注册为原子范围——光标移动跳过、退格整体删除，避免光标落进被隐藏的标记内部。
- **Obsidian 式行为的最小实现**（有 POC 完整验证）：inactive 节点的标题前缀/粗体斜体 marker/行内码 marker/链接语法生成 `Decoration.replace`，正文 `Decoration.mark`；**光标或选区触及完整 Markdown 节点时不生成装饰，原始标记自然恢复**（"inactive-rendered / active-source"）（[op7418/codepilot POC 0.A](https://github.com/op7418/codepilot/blob/65b3b4cdad84302bbc45399b06f351bf709ce4e6/docs/research/phase-0-pocs/0.A-live-preview-decoration-core.md)）。
- **IME 处理（重要实证）**：`composing=true` 期间冻结装饰——组合期只用 `ChangeDesc` 映射既有装饰、不重解析不重建 DOM；`compositionend` 后强制 rebuild。即"装饰层可避免组合期拆重 DOM，但不能替代真机 IME 候选框验证"（同 POC）。

**代表封装**：[atomic-editor](https://github.com/kenforthewin/atomic-editor/blob/main/README.md)（React，"copy/save/round-trip 与纯 textarea 一致"）、[@fedoup/markdown-editor](https://www.npmjs.com/package/@fedoup/markdown-editor)、[@yuya296/cm6-live-preview-core](https://www.npmjs.com/package/@yuya296/cm6-live-preview-core)（render state 按元素判定：nearby > block > always/never）、[@plannotator/atomic-editor](https://socket.dev/npm/package/%40plannotator/atomic-editor)。

**光标 / IME / 已知坑**
- DOM 由编辑器管理，直接改结构会被重置，一切视觉变更必须走 decorations（CM6 官方明确）。
- 大幅改变垂直布局的装饰（替换换行、块 widget）必须"直接提供"而非间接，否则 viewport 计算错误。
- Widget 需处理 `ignoreEvent`、Firefox 对 `contenteditable=false` 的 quirk（官方示例给 checkbox 包 span 即为此）。
- 实测待验证项：真实 DOM 点击命中（`posAtCoords`）、跨 marker 选区/删除、IME 候选框视觉稳定（POC 明列为未证实）。

---

### 2.8 Monaco Editor / VS Code 方案

**核心架构**
- **VS Code 的 Markdown 预览不是同屏 WYSIWYG，而是"编辑器 + webview 双栏"**：预览 webview 中渲染 markdown-it 产出的 HTML（[Stack Overflow：VS Code 官方扩展作者答复](https://stackoverflow.com/questions/51171733/how-to-get-markdown-preview-in-the-monaco-editor/51236124)、[vscode previewManager.ts](https://raw.githubusercontent.com/microsoft/vscode/main/extensions/markdown-language-features/src/preview/previewManager.ts)）。
- **滚动同步（双栏同步的教科书实现）**：`preview-src/scroll-sync.ts` 用**二分查找 `getLineElementsAtPageOffset`** 把预览滚动位置映射回编辑器行号；编辑器侧 `TopmostLineMonitor` 取顶行、`scrollEditorToLine`/`StartingScrollLine` 反向驱动。已知 bug：元素 `display:none` 时 bounding box 为 (0,0)，破坏"行元素 top 单调递增"的二分假设，导致同步错位（[vscode issue #281247](https://github.com/microsoft/vscode/issues/281247)）——典型双 DOM 同步的固有脆弱性。
- **monaco-markdown**（janhellar）：VS Code Markdown 扩展向 Monaco 的移植，只提供**编辑侧命令**（粗体/斜体/列表/表格格式化、自动编号、tab 缩进、链接建议），**不含内联渲染**（[janhellar/monaco-markdown](https://github.com/janhellar/monaco-markdown)）。

**结论**：Monaco 生态没有成熟的"同屏 live preview"方案；官方推荐路径就是"取文本 → markdown-it/markdown.js 渲染 → iframe/webview 预览"（SO 答复原话）。Monaco 的 decorations/viewZones 也可做类 CM6 的装饰方案，但社区实践极少。同屏诉求下 Monaco 不是优选；双栏诉求下 VS Code 的 scroll-sync 设计可直接借鉴（含 display:none 教训）。

---

### 2.9 Lexical（Meta）与 Slate.js

**Lexical**
- `@lexical/markdown` 提供 import/export 与 shortcuts：`$convertFromMarkdownString` / `$convertToMarkdownString` + `TRANSFORMERS`（text-format / text-match / multiline-element / element 四类 transformer）；`MarkdownShortcutPlugin` 让输入 `# `、`- ` 等**边打边转**为富文本节点（[Lexical @lexical/markdown](https://lexical.dev/docs/packages/lexical-markdown)、[MarkdownShortcutPlugin API](https://lexical.dev/docs/api/modules/lexical_react_LexicalMarkdownShortcutPlugin)）。
- Meta 内部（如 astryx）将 transformers 暴露为可配置 prop，自定义节点配自定义 transformer（[meta/astryx commit](https://github.com/meta/astryx/commit/faa200af3352af8ad5d72e66420e9aafe72219b5)）。
- 已知坑（迁移报告实证）：Lexical 树 → 归一化 markdown 会产生系统性 drift（软换行折叠、字符转义、表格竖线），导致"markdown offset ↔ 源文件 offset"锚定失败（[omnigent 迁移笔记](https://github.com/omnigent-ai/omnigent/blob/eebef8041fe4beddc61ea232b951cddddd7f890/web/TIPTAP_MIGRATION_NOTES.md)）。

**Slate.js**
- Slate 数据模型（plain JSON）官方即以"易序列化到 HTML/Markdown"为设计目标；反序列化用 `slate-hyperscript` 等（[Slate 序列化文档](https://docs.slatejs.org/concepts/10-serializing.md)）。
- Markdown 方案以社区库为主：`remark-slate`（mdast ↔ Slate 0.50+，双向）（[@st.matthew/remark-slate](https://www.npmjs.com/package/@st.matthew/remark-slate)）、`slate-md-serializer`（Element/Matrix 曾用其 schema 驱动 MD/HTML/plaintext 互转，[matrix-react-sdk slate-formats.md](https://raw.githubusercontent.com/arekinath/matrix-react-sdk/refs/heads/master/docs/slate-formats.md)）。
- 语雀等国内文档产品即"基于 Slate 自研"路线（见 2.10）。

**共同点**：两者都是**流派 B**——富文本内核 + Markdown 边界格式；Markdown shortcuts 提供"像写 Markdown 一样写富文本"的体验，但文档真相是 JSON 而非 Markdown 源码。

---

### 2.10 GitHub / GitLab 与飞书 / 语雀 / Notion（块编辑产品概述）

**GitHub / GitLab（双栏/切换式）**
- GitHub 评论框、GitLab 评论框均为 **Write / Preview 标签切换**（时间上分离，非同屏同步）。
- github.dev（GitHub Web Editor）与 GitLab Web IDE 均为 **VS Code 内核**，Markdown 预览即 2.8 的 webview 双栏 + scroll-sync。GitLab 通过 "Markdown 扩展"让单文件编辑器与 Web IDE 行为一致、支持编辑 Markdown 时的实时预览（[GitLab MR !68274](https://gitlab.com/gitlab-org/gitlab/-/merge_requests/68274/)、[GitLab Web IDE 文档](https://docs.gitlab.cn/docs/jh/user/project/web_ide/index.html)）。
- **双栏同步滚动的通用做法**（byteMD 源码级分析）：建立编辑区一级块节点与预览 DOM 节点在各自滚动距离中的**比例映射**，一侧滚动时计算顶行比例、换算另一侧滚动距离，双向 throttle 驱动（[掘金：ByteMD 编辑器源码阅读](https://juejin.cn/post/7256438624602882103)）。难点实证：行号↔DOM 是 1:N / N:1（嵌套列表一行一个 li、表格多行一个 table）、Mermaid 等异步渲染改高度、line-height/margin 干扰、多光标/粘贴/选区拖拽时锚点错位；进阶做法是 **mdast 节点注入 `data-source-line`** 建语义锚点 + 增量解析 + `requestIdleCallback` 调度（[CSDN 问答：实时预览与同步滚动](https://ask.csdn.net/questions/9354075)）。

**飞书 / 语雀 / Notion（块编辑，流派 B 的产品化）**
- 富文本编辑器业界分级：L0 = contenteditable + `execCommand`；L1 = contenteditable + 自定义数据模型（语雀、飞书属此类）；L1.5 = DOM 呈现 + 自绘选区；L2 = 完全自绘引擎（[腾讯云：从零写富文本编辑器·方案选型](https://cloud.tencent.com.cn/developer/article/2523524)）。
- **飞书文档**：自研渲染引擎 Bear + 自研 OT（Couper）；Doc 类文档用 **DOM 渲染**（IME 与无障碍成熟是选型理由）；数据模型为纯 **Block 树**（Page 为根，30+ 块类型：text/heading1~9/bullet/ordered/code/quote/todo 共享 Text 结构，grid 等容器块）；三类文档三套渲染引擎（[腾讯云：在线协同文档编辑器](https://cloud.tencent.com.cn/developer/article/2671761)）。
- **语雀**：OT/CRDT 混合，自研内核基于 **Slate**（同上）。
- **Notion**：block-based 数据模型（每块一条数据库记录，可嵌套/引用/查询）；并发从"块级 last-write-wins"演进为**冲突自由富文本编辑（CRDT 化）**并处理块模型特例（[Notion 官方博客：How Notion handles concurrent editing with CRDTs](https://www.notion.com/es/blog/how-notion-handles-concurrent-editing-with-crdts)、[Notion 系统设计解析](https://www.educative.io/blog/notion-system-design)）。
- 这些产品中 **Markdown 仅是快捷输入/粘贴/导入导出格式**，不是存储真相；所谓"所见即所得"是富文本块编辑，与 Markdown 源码保真无关。

---

### 2.11 其他值得了解的项目

| 项目 | 架构与同屏方案 | 要点 / 来源 |
|---|---|---|
| **Zettlr** | Electron + **CodeMirror 6**（v3 把主题做成 CM6 插件；`markdown-parser.ts` 自定义语法 + `foldService`/`customFoldNodeProp` 折叠） | 提供 **Preview vs Raw（WYSIWYG vs WYSIWYM）** 两种显示模式：Preview 隐藏格式符号/内嵌显示图片，Raw 显示源码；倾向"源码保真 + 渲染可读"的混合（[Zettlr Appearance 文档](https://docs.zettlr.com/en/editor/appearance.html)、[Zettlr 代码块渲染指南](https://blog.gitcode.com/487a0c1920ee69a4970d9d13fb21da8b.html)） |
| **StackEdit** | Vue + CodeMirror + **PageDown**（Google pagedown 定制版）；`editorSvc` 事件总线协调编辑/预览 | 双栏实时预览 + 滚动同步（流派 A）；[DeepWiki：StackEdit Editor System](https://deepwiki.com/benweet/stackedit/3-editor-system)、[pagedownconverter 文章](https://blog.csdn.net/weixin_35935514/article/details/143062807) |
| **Dillinger** | 早期 AngularJS，新版 Next.js + CodeMirror + Node 后端 | 双栏 live preview；marked 深度定制 + MathJax + HTML 白名单过滤（[CSDN 文库：Dillinger](https://wenku.csdn.net/doc/7dgikp0rua)、[TokRepo：Dillinger](https://tokrepo.com/zh/workflows/asset-7ad1ef7b)） |
| **Markdown Here** | 浏览器扩展（Chrome/Firefox/Thunderbird） | 在 Gmail/Thunderbird 的 contenteditable 富文本框写 GFM，右键 "Markdown Toggle" **一次性**转 HTML，可再切回；非实时渲染，属"切换式"（[Chrome 商店](https://chromewebstore.google.com/detail/markdown-here/elifhakcjgalahccnjkneoccemfahfoa)、[GitHub](https://github.com/adam-p/markdown-here)） |
| **ByteMD（字节/掘金）** | Svelte 内核、框架无关（React/Vue/Angular 封装）；**CodeMirror 编辑区 + 分屏预览** | 插件系统（@bytemd/plugin-gfm、highlight、math-ssr、frontmatter、gemoji）走 markdown-it/remark 钩子；滚动同步用比例映射（[DeepWiki：ByteMD Editor and Viewer](https://deepwiki.com/pd4d10/bytemd/3-editor-and-viewer-components)、[掘金源码阅读](https://juejin.cn/post/7256438624602882103)） |
| **react-markdown-editor（uiw）** | React + CodeMirror + 预览面板 | 典型"组件化双栏编辑器"（[README](https://github.com/uiwjs/react-markdown-editor/blob/1cbf59f3/core/README.md)） |
| **cm6 live preview 封装族** | atomic-editor / @fedoup/markdown-editor / @yuya296/cm6-live-preview-core / @plannotator/atomic-editor | Obsidian 风格 live preview 的开源复刻，证明流派 C 可独立于 Obsidian 落地（来源见 2.7） |
| **SoloMD** | Windows 下放弃 CodeMirror，改**每块一个原生 `<textarea>`**（OS 原生 IME 路径） | 反例实证：WebView2 的 contentEditable **丢首字符、CJK 标点重复（搜狗最重）**，CM 内无法修复；新架构"inactive 块渲染、active 块可编辑"（[SoloMD v4.7.0](https://newreleases.io/project/github/zhitongblog/solomd/release/v4.7.0)） |

---

## 三、横向对比（关键维度速查）

| 产品 | 内核 | 渲染单位 | 同步机制 | 源码保真 | IME 表现 | 可扩展性 |
|---|---|---|---|---|---|---|
| Typora | Electron + 自研 AST 引擎 | 按块 | 单 DOM 视觉覆盖 | 高（源码模式可验） | 历史 bug 多 | 无插件 API |
| Obsidian | CodeMirror 6 | 行内装饰 + 块 widget | 装饰器覆盖（active-source） | 高（md 为真相） | 需冻结装饰 | 极强（插件生态） |
| MarkText | muya（contenteditable） | 按块（Block Tree/JSON） | 单 DOM，JSON 为真相 | 中（JSON↔md 序列化） | contenteditable quirk | 内核可复用 |
| Vditor | contenteditable + Lute | 按块（三模式三 DOM） | 单 DOM / 双 DOM（SV） | 中-高 | contenteditable quirk | 中 |
| Milkdown | ProseMirror + remark | 富文本文档 | mdast↔PM 双向 | 中（mdast 加分） | PM 成熟 | 强（remark+PM） |
| Tiptap/PM | ProseMirror | 富文本文档 | Markdown 为边界格式 | 低-中（round-trip 有损） | PM 成熟 | 强 |
| CM6 live preview | CodeMirror 6 | 行内装饰 + 块 widget | 装饰器覆盖 + atomicRanges | 高 | 需组合期冻结 | 强（CM6 扩展） |
| Monaco/VS Code | Monaco + webview | 整文档双栏 | 双 DOM + 行号二分同步 | 高（md 为真相） | 优（编辑区纯文本） | 中（扩展 API） |
| Lexical/Slate | 自研富文本内核 | 富文本文档 | Markdown 为边界格式 | 低-中 | 各自处理 | 强 |
| 飞书/语雀/Notion | 自研/Slate/CRDT | 块树 | 富文本块编辑 | 低（md 仅输入） | 专门投入（飞书 DOM 选型即为 IME） | 产品内闭环 |
| Zettlr | CodeMirror 6 | 行内装饰 + 折叠 | Preview/Raw 双模式 | 高 | CM6 表现 | 中（CM6 插件） |
| ByteMD/StackEdit/Dillinger | CodeMirror + 预览 | 整文档双栏 | 双 DOM + 比例映射同步 | 高 | 优 | ByteMD 插件化强 |

---

## 四、技术流派总结

### 流派 A：双栏分屏（编辑 + 预览双 DOM）+ 同步滚动
- **机制**：左（上）为纯文本编辑器（textarea/CodeMirror/Monaco），右（下）为独立 HTML 渲染区；两侧通过行号/块节点比例映射或 `data-source-line` 语义锚点做滚动互驱；输入经 debounce 后整块重渲染预览。
- **代表**：VS Code 预览、GitHub/GitLab（Write/Preview 或 VS Code 内核 Web IDE）、StackEdit、Dillinger、ByteMD、uiw react-markdown-editor、Vditor SV 模式。
- **优点**：实现最简单、渲染保真（完整渲染管线，公式/图表/表格零妥协）、源码永远可见可编辑、天然对 IME 友好（编辑区是标准文本控件）。
- **缺点**：视觉分裂（需"脑内翻译"）；同步滚动永远是近似（1:N/N:1 映射、异步渲染、display:none 等都会错位）；小屏/移动端不友好；预览区交互（改表格）不可行。
- **适用场景**：技术写作、README、CI 文档、代码托管平台；对 Markdown 逐字保真有要求的场合。
- **实现复杂度**：**低-中**（难点全在同步滚动的边界打磨）。

### 流派 B：WYSIWYG 富文本内核（ProseMirror/Tiptap/Lexical/Slate）+ Markdown 序列化
- **机制**：文档真相是富文本 JSON（schema 节点树），contenteditable 只是视图；Markdown 在边界处 parse/serialize（MarkedJS/markdown-it/remark + 自研或库提供的 serializer）；"写 `# ` 变标题"靠 input rules / markdown shortcuts。
- **代表**：Notion/飞书/语雀（自研块编辑器）、Tiptap、Lexical、Slate、Milkdown（mdast-native 的改良变体）、Outline。
- **优点**：编辑体验天花板（块拖拽、slash menu、表格编辑、协同 OT/CRDT、undo/选区模型成熟）；复杂内容（嵌套块、媒体）表达力最强；产品化能力最好。
- **缺点**：**Markdown round-trip 有损**（标记风格/转义/空白被归一化，边界=PM schema 表达力）；"源码即真相"理念被放弃；从 Markdown 导入复杂文档可能丢内容（Tiptap beta parser 丢表格的实证）；offset 锚定到源文件需额外设计。
- **适用场景**：知识库/协作文档产品、需要块编辑与协同的场景、Markdown 只是兼容格式的场合。
- **实现复杂度**：**中-高**（内核成熟但 schema/序列化/协同的定制工程量大）。

### 流派 C：混合式 Live Preview（编辑器装饰器覆盖式，Markdown 源码为真相）
- **机制**：单 contenteditable（通常是 CodeMirror 6）持有 Markdown 纯文本；用 `Decoration.replace` 隐藏标记并挂 `widget` 渲染复杂元素、`Decoration.mark` 样式化正文；**光标/选区触及的节点回退为源码**（active-source/inactive-rendered）；replace 范围注册为 `atomicRanges`；IME 组合期冻结装饰更新。
- **代表**：Obsidian Live Preview、atomic-editor、@fedoup/markdown-editor、@yuya296/cm6-live-preview-core、Zettlr（部分行为）。
- **优点**：Markdown **逐字保真**（copy/save/round-trip 与 textarea 一致）；单 DOM 无同步问题；"越写越像富文本"的渐进体验；可增量落地（先隐藏标记，后加 widget）。
- **缺点**：复杂元素"可看不可编"（表格/公式处光标进入即回退源码）；强绑定 CodeMirror 6（Monaco 无对等生态）；IME/光标进入退出的 widget 切换是 bug 高发区；块级 widget 与 mark decoration 不互通（Obsidian 插件的实证坑）。
- **适用场景**：笔记工具、开发者写作、"Markdown 源码必须是真相"的工具链（Git 友好）。
- **实现复杂度**：**中**（核心 ~千行级 POC 可验证，产品化打磨于边缘交互）。

### 流派 D：contenteditable 按块渲染（自研块级内核）
- **机制**：每个块一个 contenteditable（或整区 contenteditable + 块约束）；数据层为块树（muya：JSON Block Tree；Typora/Vditor-IR：Markdown 文本按块映射）；块内词法解析行内 token，重渲染后回设光标；块间操作走原子协议。
- **代表**：Typora（D1：Markdown 文本 + 视觉层转换）、muya/MarkText（D2：JSON 块树 + Markdown 序列化）、Vditor WYSIWYG/IR、SoloMD（每块 textarea 的极端变体）。
- **优点**：真正"标记即快捷键"的 WYSIWYG；块级局部渲染使修改成本与文档长度解耦；比流派 B 更贴近 Markdown 语义（可做到源码模式逐字一致）。
- **缺点**：**工程量最大**——自研光标/选区/undo/剪贴板/协同/IME，全部要与 contenteditable 的浏览器 quirk 博斗（Typora 光标跳动、SoloMD 被 WebView2 IME 逼到换 textarea 都是实证）；生态封闭（多为产品私有内核）。
- **适用场景**：桌面级 Markdown 写作产品、追求"极致写作体验"的商业产品。
- **实现复杂度**：**高**（年级别投入）。

### 流派 E：源码优先 + 局部/块级预览
- **机制**：主体保持源码编辑，仅对特定语法做**局部渲染**：图片/公式内联显示、代码块折叠、光标所在块渲染预览、或"选中块渲染为 widget、其他保持源码"。可视为 C/D 的降级形态或 A 的局部化。
- **代表**：Zettlr 的 Preview/Raw 混合、Vditor IR 的"光标块展开"、Obsidian 部分元素渲染、Markdown Here 的 Toggle、各类 IDE 的语法级内联预览（图片 hover、`$...$` 上屏渲染）。
- **优点**：源码可控性最高；实现可增量（每种语法独立加局部渲染）；性能可控（只渲染少数元素）。
- **缺点**：体验不统一（部分富文本部分源码）；一致性成本（每种元素各写一套局部渲染）。
- **适用场景**：对源码控制要求极高的开发者工具、大文档场景、作为流派 C 的渐进第一步。
- **实现复杂度**：**低-中**。

---

## 五、技术选型建议（决策速查）

1. **Markdown 源码必须逐字保真 + 期望"编辑即渲染"** → 流派 C（CodeMirror 6 + decorations + atomicRanges + IME 冻结），参考 Obsidian LP 与 atomic-editor；复杂元素用 block widget + 光标进入回退源码。
2. **做知识库/协作文档产品，Markdown 只是兼容格式** → 流派 B（Tiptap/ProseMirror 或 Lexical），接受 round-trip 归一化；序列化层建议 markdown-it/marked + 自研 serializer 逼近保真（Outline 经验）。
3. **嵌入式编辑器组件（博客后台、CMS）** → 流派 A（ByteMD 系）最省力；若要同屏体验选 Vditor（三模式可切换，兼顾三类用户）。
4. **桌面端极致写作体验、可接受长周期投入** → 流派 D（参考 muya 的 Block Tree + ContentState 设计），务必先解决 IME（必要时每块 textarea，见 SoloMD 教训）。
5. **通用坑位预判**：① 双栏同步滚动的 1:N 映射与异步渲染（Mermaid/图片）错位；② IME 组合期禁止重建 DOM（冻结装饰/延迟 rebuild）；③ 装饰/widget 与原生选区、undo 栈的交互；④ Markdown round-trip 有损的验收清单（标记风格、转义、表格、脚注、frontmatter）；⑤ 长文档按需渲染（visibleRanges/按块局部渲染/虚拟滚动必须实测，勿信宣传）。

---

## 六、主要引用来源

**Typora**
- [百度百科：Typora](https://baike.baidu.com/item/typora/59397163)；[CSDN 文库：揭秘 Typora 底层渲染机制](https://wenku.csdn.net/column/gfrtj41eck)；[52pojie：Typora 最新版逆向分析](https://www.52pojie.cn/forum.php?mod=viewthread&tid=1990569)；[腾讯云：所见即所得的 Markdown（Typora 渲染模型）](https://cloud.tencent.cn/developer/article/2714357)；[CSDN：Typora 输入卡顿](https://blog.csdn.net/w8y56f/article/details/147880782)；[Typora 0.9.71 更新日志](https://support.typoraio.cn/What's-New-0.9.71/)；[typora-issues #5945](https://github.com/typora/typora-issues/issues/5945)；[华为云博客：Typora 代码块优化](https://bbs.huaweicloud.com/blogs/471159)

**Obsidian / CodeMirror 6**
- [obsidian-help v0.13.0 Release notes（Live Preview 发布）](https://github.com/obsidianmd/obsidian-help/blob/ced32050c0d9d1e1f8d3faa19a8ba8474d75a32d/Release%20notes/v0.13.0.md)；[CodeMirror 6 Decorations 示例（含 atomicRanges）](https://codemirror.net/examples/decoration/)；[op7418/codepilot POC 0.A：Live Preview 装饰核心](https://github.com/op7418/codepilot/blob/65b3b4cdad84302bbc45399b06f351bf709ce4e6/docs/research/phase-0-pocs/0.A-live-preview-decoration-core.md)；[saberzero1/motions 变更日志](https://newreleases.io/project/github/saberzero1/motions/release/1.0.1)；[DeepWiki：any-block Obsidian 插件](https://deepwiki.com/any-block/any-block/3.1-obsidian-plugin)；[DeepWiki：CodeblockCustomizer 双渲染系统](https://deepwiki.com/mugiwara85/CodeblockCustomizer/2.2-view-systems)；[@fedoup/markdown-editor](https://www.npmjs.com/package/@fedoup/markdown-editor)；[atomic-editor README](https://github.com/kenforthewin/atomic-editor/blob/main/README.md)；[@yuya296/cm6-live-preview-core](https://www.npmjs.com/package/@yuya296/cm6-live-preview-core)

**MarkText / Muya**
- [MarkText ARCHITECTURE.md](https://raw.githubusercontent.com/pedoc/marktext/refs/heads/develop/docs/dev/ARCHITECTURE.md)；[Jocs：Muya 编辑器介绍及架构](https://github.com/Jocs/jocs.github.io/issues/28)；[MarkText Wiki：WYSIWYG 块结构与协同编辑](https://opendeep.wiki/marktext/marktext/7-muya-engine/7.3-block-structure)

**Vditor / Lute**
- [@yltrcc/vditor 技术架构文档](https://www.npmjs.com/package/@yltrcc/vditor)；[@siyuan-community/vditor](https://socket.dev/npm/package/%40siyuan-community%2Fvditor)；[Lute pkg.go.dev API](https://pkg.go.dev/github.com/88250/lute)

**Milkdown / Tiptap / ProseMirror**
- [Milkdown Transformer API](https://milkdown.dev/docs/api/transformer)；[Milkdown Core API](https://milkdown.dev/docs/api/core)；[Milkdown 架构综述](https://codewiki.google/github.com/Milkdown/milkdown)；[Tiptap 双向 Markdown 支持](https://tiptap.dev/blog/release-notes/introducing-bidirectional-markdown-support-in-tiptap)；[multica 迁移 commit（@tiptap/markdown 的坑）](https://github.com/multica-ai/multica/commit/097630c73378f804653c7c30d1a63ac39e96b7f0)；[Outline 白皮书（round-trip 边界）](https://www.cncf.co.kr/wp-content/uploads/2026/06/Outline_whitepaper.pdf)；[omnigent TIPTAP_MIGRATION_NOTES（Lexical→Tiptap）](https://github.com/omnigent-ai/omnigent/blob/eebef8041fe4beddc61ea232b951cddddd7f890/web/TIPTAP_MIGRATION_NOTES.md)

**Monaco / VS Code**
- [Stack Overflow：Monaco Markdown preview（VS Code 扩展作者答复）](https://stackoverflow.com/questions/51171733/how-to-get-markdown-preview-in-the-monaco-editor/51236124)；[vscode previewManager.ts](https://raw.githubusercontent.com/microsoft/vscode/main/extensions/markdown-language-features/src/preview/previewManager.ts)；[vscode issue #281247（scroll-sync 二分查找）](https://github.com/microsoft/vscode/issues/281247)；[janhellar/monaco-markdown](https://github.com/janhellar/monaco-markdown)

**Lexical / Slate**
- [@lexical/markdown](https://lexical.dev/docs/packages/lexical-markdown)；[MarkdownShortcutPlugin](https://lexical.dev/docs/api/modules/lexical_react_LexicalMarkdownShortcutPlugin)；[meta/astryx transformers commit](https://github.com/meta/astryx/commit/faa200af3352af8ad5d72e66420e9aafe72219b5)；[Slate 序列化文档](https://docs.slatejs.org/concepts/10-serializing.md)；[@st.matthew/remark-slate](https://www.npmjs.com/package/@st.matthew/remark-slate)；[matrix-react-sdk slate-formats.md](https://raw.githubusercontent.com/arekinath/matrix-react-sdk/refs/heads/master/docs/slate-formats.md)

**GitHub / GitLab / 块编辑产品**
- [GitLab MR !68274（Web IDE Markdown live preview）](https://gitlab.com/gitlab-org/gitlab/-/merge_requests/68274/)；[GitLab Web IDE 文档](https://docs.gitlab.cn/docs/jh/user/project/web_ide/index.html)；[掘金：ByteMD 源码阅读（同步滚动比例映射）](https://juejin.cn/post/7256438624602882103)；[CSDN 问答：实时预览与同步滚动难点](https://ask.csdn.net/questions/9354075)；[腾讯云：在线协同文档编辑器（飞书/语雀）](https://cloud.tencent.com.cn/developer/article/2671761)；[腾讯云：富文本编辑器方案选型（L0/L1/L2 分级）](https://cloud.tencent.com.cn/developer/article/2523524)；[Notion：CRDT 并发博客](https://www.notion.com/es/blog/how-notion-handles-concurrent-editing-with-crdts)；[Notion 系统设计解析](https://www.educative.io/blog/notion-system-design)

**其他**
- [Zettlr Appearance（WYSIWYG vs WYSIWYM）](https://docs.zettlr.com/en/editor/appearance.html)；[Zettlr 代码块渲染指南](https://blog.gitcode.com/487a0c1920ee69a4970d9d13fb21da8b.html)；[DeepWiki：StackEdit Editor System](https://deepwiki.com/benweet/stackedit/3-editor-system)；[CSDN：StackEdit/pagedownconverter](https://blog.csdn.net/weixin_35935514/article/details/143062807)；[CSDN 文库：Dillinger](https://wenku.csdn.net/doc/7dgikp0rua)；[Markdown Here（Chrome 商店）](https://chromewebstore.google.com/detail/markdown-here/elifhakcjgalahccnjkneoccemfahfoa)；[DeepWiki：ByteMD Editor and Viewer](https://deepwiki.com/pd4d10/bytemd/3-editor-and-viewer-components)；[uiwjs/react-markdown-editor](https://github.com/uiwjs/react-markdown-editor/blob/1cbf59f3/core/README.md)；[SoloMD v4.7.0（WebView2 IME 实证）](https://newreleases.io/project/github/zhitongblog/solomd/release/v4.7.0)

---

*报告完。声明：Typora 内部机制部分为社区逆向/分析推定，已标注置信度；其余结论均有一手文档、源码文件或发布日志佐证。*
