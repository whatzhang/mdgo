# Markdown 编辑渲染一体化方案 —— mdgo 现状分析 · 技术选型 · 实施蓝图

> 配套调研报告：[Markdown 编辑器同屏渲染市场调研.md](Markdown%20编辑器同屏渲染市场调研.md)（12+ 产品实现机制、五大技术流派、全部引用来源）
>
> 本文回答两个问题：① 市面主流 Markdown 编辑器如何实现"编辑与渲染在同一界面"；② mdgo 应选哪条路线，如何完美承接现有全部功能点。

---

## 0. 结论先行（TL;DR）

1. **市面方案归为五个技术流派**：
   - **A 双栏分屏 + 同步滚动**（VS Code、GitHub、StackEdit、ByteMD、Vditor SV）
   - **B 富文本内核 + Markdown 序列化**（Notion/飞书/语雀、Tiptap、Lexical、Slate、Milkdown）
   - **C 装饰器覆盖式 Live Preview，源码为真相**（Obsidian LP、atomic-editor，基于 CodeMirror 6 decorations）
   - **D contenteditable 按块渲染自研内核**（Typora、muya/Mark Text、Vditor IR/WYSIWYG）
   - **E 源码优先 + 局部/块级预览**（Zettlr、各类 IDE 内联预览）
2. **mdgo 今天处于流派 A 的初级形态**：Monaco 双栏 + 1 秒防抖 + 全文档 `innerHTML` 全量重渲染 + 无滚动同步（`main.html:4615` `enterLivePreviewMode`）。
3. **推荐总路线：「源码为真源 + 分块渲染」的渐进式一体化**，分三阶段：
   - **P0 渲染管线正规化**：用 marked 扩展机制重写正则预处理层（地基）；
   - **P1 双栏一体化（必做，收益最大）**：块级增量渲染 + 双向滚动同步 + 百毫秒级响应 + 状态保持；
   - **P2 同屏 Live Preview（可选进阶）**：Markdown 编辑内核换 CodeMirror 6，用流派 C（Obsidian 同款装饰器方案）实现真正"同屏编辑即渲染"。
4. **明确不走 B（ProseMirror/Tiptap）和 D（contenteditable 自研）**：mdgo 是本地文件/Git/Obsidian 兼容的知识库工具，源码逐字保真是硬约束；B 的 round-trip 有损、D 的年级别投入都与产品定位冲突。
5. **功能点零丢失的关键设计**：现有 `postProcessCodeAndDiagrams` 渲染后处理管线（Mermaid/KaTeX/flowchart/seq/draw.io/Excalidraw/高亮/复制按钮/图片/双链/表格 CSV……）**整体保留**，P0~P2 只改变"渲染单位"（整文档 → 块），不重写任何图表/公式/嵌入逻辑。

---

## 1. mdgo 现状盘点

### 1.1 技术底座

| 层 | 现状 |
|---|---|
| 前端 | 单文件 `main.html`（约 3.8 万行）+ `css_js/modules/*`（agent、canvas、markdown.css 等模块） |
| 渲染依赖（vendored，`css_js/cdn/`） | marked（GFM+breaks）、mermaid 11.15、KaTeX + auto-render、highlight.js、DOMPurify、flowchart.js、js-sequence-diagrams、tippy、Excalidraw、html2canvas 等 |
| 编辑器 | Monaco（`main.html:4942` `createMonacoEditor`：vs-dark、wordWrap、Ctrl+S 保存） |
| 桌面壳 | Tauri / WebView2；亦可纯浏览器（file:// 与 GitHub Pages）运行，**无打包构建链**（依赖全部 vendored） |
| 后端 Rust | `tauri/src-tauri/src/core/document/markdown.rs` 用 comrak 解析 Markdown——仅服务于 RAG 索引/分块，**与编辑渲染无关** |

### 1.2 文档视图与渲染管线（现状）

```
Markdown 源文本
   │
   ├─ parseObsidianToHTML()      正则预处理：callout / [[双链]] / ![[嵌入]] / ==高亮== /
   │                             %%注释%% / 脚注 / ^块ID / #标签 / $math$   (main.html:13132)
   ├─ marked.parse()             GFM 渲染为 HTML                            (main.html:15430)
   ├─ photoLoadFromLocal()       本地媒体 URL 改写                          (main.html:29453)
   │
   ▼  .markdown-body  innerHTML  整体注入
   │
   └─ postProcessMarkdown()      requestIdleCallback 异步后处理             (main.html:14210)
        ├─ postProcessCodeAndDiagrams   (main.html:14365)
        │    ├─ mermaid / math·katex·latex / flow·flowchart / seq·sequence
        │    ├─ xml→draw.io iframe / json→Excalidraw
        │    └─ hljs 高亮 + 代码复制按钮 + KaTeX 行内 auto-render
        ├─ bindImagePreview   图片懒加载 + 点击放大
        ├─ dealWithTippy      悬浮提示
        ├─ bindInternalLinks  [[双链]] 跳转
        └─ bindDbViews        表格 CSV 导出按钮
```

三种视图：

| 视图 | 入口 | 实现 |
|---|---|---|
| 阅读模式 | `renderMarkdownFile` (`main.html:11439`) → `renderOriginalMarkdown` (`main.html:11456`) | 上图整管线 + TOC（`generateTOC`, `main.html:13782`） |
| 编辑模式 | `enterEditMode` (`main.html:4584`) | Monaco 纯源码 |
| **编辑预览模式** | `enterLivePreviewMode` (`main.html:4615`) | **左右 50% 双栏**：Monaco + `updateLivePreviewContent` (`main.html:5332`)，`onDidChangeModelContent` **1000ms 防抖后整文档重渲染**，`innerHTML` 整体替换；**无滚动同步** |

其他相关能力：Obsidian Kanban 解析（`parseMarkdownKanban`）、选区工具栏（高亮/标注/搜索/AI，**直接回写源码** `==...==`）、导出（`css_js/modules/editor/export.js` HTML/PDF/PNG、`slides.js` PPT）、AI 聊天流式渲染（`renderChatMarkdownStream` 轻量渲染 → 终版 DOMPurify，`main.html:15440-15456`）。

### 1.3 功能点清单（须逐项承接）

| # | 功能点 | 现有实现位置 |
|---|---|---|
| 1 | GFM：表格/任务列表/删除线/自动链接 + breaks | marked (`main.html:4049`) |
| 2 | Obsidian 语法：callout、[[双链]]、![[嵌入]]、==高亮==、%%注释%%、脚注、^块ID、#标签 | `parseObsidianToHTML` (`main.html:13132`) |
| 3 | 数学 $..$ / $$..$$ | KaTeX + auto-render (`main.html:14409, 14581`) |
| 4 | Mermaid 全家桶（流程/时序/类图/甘特/思维导图…） | `handlers.mermaid` (`main.html:14378`)，并发限制 3 |
| 5 | flowchart.js 流程图 / js-sequence 时序图 | `main.html:14431, 14455` |
| 6 | draw.io（```xml mxfile）嵌入 | `main.html:14479` |
| 7 | Excalidraw（```json）嵌入 | `main.html:14494` |
| 8 | 代码高亮 + 复制按钮 + 未知语言降级 | `main.html:14558-14569` |
| 9 | 表格 CSV 导出 | `bindDbViews` (`main.html:14225`) |
| 10 | 图片：本地路径解析、懒加载、点击放大、拖拽 | `photoLoadFromLocal`/`bindImagePreview` |
| 11 | 双链跳转 / tippy 悬浮 | `main.html:14262, 23289` |
| 12 | TOC 大纲 | `generateTOC` (`main.html:13782`) |
| 13 | 选区工具栏：高亮/标注/搜索/AI（回写源码） | `handleMarkdownToolbarAction` (`main.html:22804`) |
| 14 | Obsidian Kanban → 看板视图 | `parseMarkdownKanban` (`main.html:14780`) |
| 15 | 导出 HTML/PDF/PNG/PPT、思维导图生成 | `css_js/modules/editor/*`、`mdToHtml` (`main.html:14977`) |
| 16 | AI 聊天流式 Markdown 渲染（含 sanitize 分级） | `main.html:15440-15456` |

### 1.4 现状痛点（与市场顶配对标）

| 痛点 | 现状 | 市场顶配 |
|---|---|---|
| 更新时延 | 输入后 **1000ms** 才更新预览（`main.html:4657`） | ByteMD/VS Code：150ms 级防抖 + 增量 |
| 渲染成本 | **整文档** `innerHTML` 重渲染，Mermaid/KaTeX 全量重算 | 块级增量：只重渲染变更块（muya/Typora）；CM6 只渲染 viewport |
| 状态保持 | 整体替换 → 预览滚动跳动、tippy/复制按钮全部重绑 | 局部 DOM 替换，未变块不动 |
| 滚动同步 | **没有** | VS Code 二分查找行映射、ByteMD 比例映射、`data-source-line` 锚点 |
| 语法预处理 | 11 个正则 + 代码块占位符 hack（`main.html:13135`），嵌套/不闭合围栏/行内代码含 ``` ` ``` 等边界脆弱 | tokenizer 扩展（marked/marked-extensions、Lute、lezer） |
| 行号信息 | 无（无法建立源↔渲染映射） | 块级渲染天然携带行区间 |

---

## 2. 市场调研结论摘要

> 完整版（逐产品机制、坑位、全部引用 URL）见 [Markdown 编辑器同屏渲染市场调研.md](Markdown%20编辑器同屏渲染市场调研.md)。

五大流派速查：

| 流派 | 机制一句话 | 代表 | 源码保真 | 同屏体验 | 复杂元素 | 实现复杂度 |
|---|---|---|---|---|---|---|
| **A 双栏同步** | 纯文本编辑器 + 独立渲染区，行/块映射滚动互驱 | VS Code、GitHub、StackEdit、ByteMD | ✅ 逐字 | ◐ 分屏 | ✅ 零妥协 | 低-中 |
| **B 富文本内核** | JSON 文档树为真相，md 仅边界序列化 | Notion/飞书/语雀、Tiptap、Lexical | ❌ round-trip 有损 | ✅ 真 WYSIWYG | ✅ 最强 | 中-高 |
| **C 装饰器 LP** | 单 DOM 持有 md 文本，`Decoration.replace` 隐藏标记挂 widget，光标触及块回退源码 | **Obsidian LP**、atomic-editor | ✅ 逐字 | ✅ 同屏 | ◐ 可看不可编 | 中 |
| **D 按块 contenteditable** | 每块独立编辑区 + 块树数据层 + 光标回设 | Typora、muya/Mark Text、Vditor IR | ◐-✅ | ✅ 同屏 | ✅ | **高（年级）** |
| **E 局部预览** | 源码为主，仅个别语法内联渲染 | Zettlr、IDE 内联 | ✅ | ◐ | 各写一套 | 低-中 |

五个必须记住的实证事实（影响选型）：

1. **VS Code 的"Markdown 预览"就是双栏**，滚动同步用二分查找 `getLineElementsAtPageOffset` + `TopmostLineMonitor`；`display:none` 元素 bbox (0,0) 会破坏映射（[vscode #281247](https://github.com/microsoft/vscode/issues/281247)）。Monaco 生态**没有**成熟的同屏 live preview（monaco-markdown 只有编辑辅助命令）。
2. **Obsidian LP = CodeMirror 6 装饰器**：非活动节点 `Decoration.replace` 隐藏标记 + `Decoration.mark` 样式化，`atomicRanges` 整体跳过；光标/选区触及的节点展开源码（active-source）；IME 组合期冻结装饰、`compositionend` 后重建（[codepilot POC 0.A](https://github.com/op7418/codepilot/blob/65b3b4cdad84302bbc45399b06f351bf709ce4e6/docs/research/phase-0-pocs/0.A-live-preview-decoration-core.md)）。
3. **Typora 是按块渲染 + AST 局部修补**（改标题只换对应 `<h1>`）；"虚拟滚动"无实据。它与 SoloMD 的 IME bug（丢字、CJK 标点重复）是"视觉层隐藏标记/自研 contenteditable"路线的典型代价。
4. **Tiptap/ProseMirror/Lexical 的 Markdown round-trip 有损**（Outline 白皮书：边界 = schema 可表达节点集），复杂 md 导入丢表格/嵌套列表有实证；中间格式归一化还会造成源文件 offset 漂移（omnigent 迁移笔记）。
5. **双栏同步滚动永远是近似**：1:N/N:1 映射、Mermaid/图片异步渲染改变高度都会错位；成熟做法是"块锚点 + 比例映射 + 异步渲染完成后重新锚定"（ByteMD 源码分析）。

---

## 3. 功能点 × 流派适配矩阵

对 1.3 的 16 个功能点逐一评估"换流派后要付出什么"：

| 功能点 | 现状(A 初级) | A+ 增强(P1) | C 同屏(P2) | B 富文本 | D 自研内核 |
|---|---|---|---|---|---|
| 1 GFM | ✅ | ✅ | ✅ lezer 语法树 | ✅ schema 节点 | ✅ |
| 2 Obsidian 语法 | ✅ 正则 | ✅ 扩展化 | ✅ 自定义语法+装饰 | ⚠️ 每个语法 = 自定义节点 | ⚠️ 每个语法 = 块类型 |
| 3 KaTeX | ✅ 后处理 | ✅ 块级缓存 | ◐ block widget | ⚠️ node view | ⚠️ |
| 4-5 Mermaid/flow/seq | ✅ 后处理 | ✅ 块级缓存 | ◐ widget 可看不可编 | ⚠️ node view | ⚠️ |
| 6-7 draw.io/Excalidraw | ✅ iframe/嵌入 | ✅ 原样 | ◐ widget（交互受限） | ⚠️ | ⚠️ |
| 8 高亮+复制 | ✅ | ✅ | ✅ | ✅ | ✅ |
| 9-11 CSV/图片/双链 | ✅ | ✅ | ✅ | ⚠️ | ⚠️ |
| 12 TOC | ✅ | ✅ | ✅ | ✅ | ✅ |
| 13 选区标注**回写源码** | ✅ | ✅ | ✅ 源码即真相 | ❌ 需反向序列化，offset 漂移 | ◐ |
| 14 Kanban 独立视图 | ✅ | ✅ | ✅ | ✅ | ✅ |
| 15 导出（含 PPT/图） | ✅ | ✅ | ✅ | ⚠️ 序列化失真 | ◐ |
| 16 AI 流式渲染 | ✅ | ✅ | ✅ 独立管线不受影响 | ✅ | ✅ |
| **源码逐字保真（Git/Obsidian）** | ✅ | ✅ | ✅ | **❌** | ◐-✅ |
| 工程量 | — | **小-中（周级）** | 中（月级） | 大 | **年级** |

**结论**：A+（P1）以最小代价全绿承接 16 个功能点；C（P2）在"逐字保真 + 同屏体验"上唯二可行（另一条是 D，成本不匹配）；B 流派与 13/15/源码保真正面冲突，直接排除。

---

## 4. 推荐方案

### 4.0 总体架构：一管线 · 三模式

```
                    ┌──────────────────────────────────────────┐
                    │   MarkdownBlockRenderer（块级渲染管线）      │
                    │  P0: marked 扩展(tokenizer) 统一语法定义     │
                    │      ↓                                     │
                    │  块划分(行区间) → 逐块渲染 → 逐块后处理        │
                    │  (复用 postProcessCodeAndDiagrams 全部逻辑)  │
                    │  + 块缓存 / 图表结果缓存 / 媒体 URL 缓存       │
                    └───────────────┬──────────────────────────┘
                                    │ 同一管线服务三种呈现
          ┌─────────────────────────┼─────────────────────────┐
          ▼                         ▼                         ▼
   阅读模式（整文档一次性）   双栏模式（P1，增量块渲染）    同屏 LP（P2，CM6 widget）
```

**源码文本是唯一真相**——三种模式都直接读写同一份 Markdown 字符串，无中间格式，无序列化损耗。这也是选型的最高原则。

### 4.1 P0：渲染管线正规化（地基，约 1 周）

**目标**：把 `parseObsidianToHTML` 的 11 个正则迁移为 marked 的 tokenizer/renderer 扩展（marked 支持 `extensions` + `walkTokens`），并让每个顶层块携带行区间。

| 正则（现状） | 迁移为 |
|---|---|
| `> [!callout]` | block tokenizer → 自定义 token + renderer 输出 `.ob-callout` |
| `[[a\|b]]` / `![[a]]` | inline tokenizer（renderer 输出现有 `a.ob-internal-link` / embed DOM，**下游 bindInternalLinks 零改动**） |
| `==高亮==` / `%%注释%%` / `#tag` / `^id` / `[^fn]` | inline tokenizer |
| `$$..$$` / `$..$` | inline/block tokenizer（产出与现有 `.ob-math-block` 相同标记，KaTeX 后处理零改动） |

收益：

1. **正确性**：天然与代码块/行内代码互斥（删掉 `__CODE_BLOCK_n__` 占位符 hack，`main.html:13135`）；嵌套、转义、不闭合围栏等边界由 parser 处理。
2. **行号**：`marked.lexer()` 输出顶层 token，累计 `raw` 换行数即得每块 `[startLine, endLine]` —— P1 滚动同步与增量渲染的地基。
3. **可复用**：P2 若引入 CM6，同一套语法语义（lezer 侧）可对照实现，避免两套心智模型。
4. **回归保障**：为 1.3 表 16 个功能点各建语法用例（含边界），迁移前后 HTML diff 为零。

`postProcessCodeAndDiagrams` 及其全部 handler **不动**——它们已经是"给定 DOM 子树做后处理"的形状（`postProcessMarkdown(dom)` 接受容器参数，`main.html:14210`），天然支持按块调用。

### 4.2 P1：双栏一体化（必做，收益最大，约 2-3 周）

#### 模块 1：块级增量渲染 `BlockRenderPipeline`

```js
// 伪代码：编辑后只重渲染变更块
function updatePreview(newText) {
  const tokens = marked.lexer(newText);          // 得顶层块 + 行区间
  const blocks = toBlocks(tokens, newText);      // [{startLine, endLine, raw, key}]
  for (const b of blocks) {
    const cached = blockCache.get(b.key);        // key = hash(raw) + 上下文
    if (cached && cached.el.isConnected) continue;      // 未变：DOM 不动
    const el = renderBlock(b);                   // markedParse(parseObsidian) 逐块
    postProcessMarkdown(el);                     // 逐块后处理（复用现有函数）
    replaceBlockEl(cached?.el, el);              // 局部 replaceWith
    blockCache.set(b.key, { el });
  }
  correctScroll(anchor);                         // 用变更前可视锚点校正滚动
}
```

- **渲染结果缓存**：`Map<hash(code), svgHtml>`（Mermaid/KaTeX/flowchart/seq），未变更代码块不重算——现在每次全量重渲染中 Mermaid 是最大开销。
- **触发策略**：150ms 防抖 + `requestIdleCallback`（沿用现有 `TimerManager`/`yieldToMain` 基建）；**IME 门闩**：`compositionstart` 冻结更新、`compositionend` 补一次（中文输入绝不重建 DOM）。
- **交互状态保持**：未变块 DOM 原样 → 预览滚动位置、tippy、复制按钮、图片懒加载观察器都不再被打断；已变块替换时按 `data-line` 重新锚定。

#### 模块 2：双向滚动同步 `ScrollSync`

```js
// 编辑器 → 预览：块间二分 + 块内比例（VS Code 二分 + ByteMD 比例的结合）
editor.onDidScroll(() => {
  if (syncLock) return; syncLock = true;
  const line = editor.getVisibleRanges()[0].startLineNumber;
  const block = bisect(blocksByLine, line);            // 找到行所属块
  const ratio = (line - block.startLine) / (block.endLine - block.startLine || 1);
  preview.scrollTop = block.el.offsetTop + block.el.offsetHeight * ratio;
  requestAnimationFrame(() => syncLock = false);
});
// 预览 → 编辑器：视口顶块 → revealLineInCenter / setScrollTop，同样互锁
```

- **异步高度修正**：`ResizeObserver` 监听块高变化（Mermaid 出图、图片加载）→ 重新锚定一次（这是双栏同步最大的错位来源，必须处理）。
- **不可见块过滤**：映射前剔除 `display:none`/零高度块（vscode #281247 的坑）。
- **性能**：行映射数组随增量渲染维护，二分 O(log n)；同步回调 throttle 到 rAF。

#### 模块 3：体验收口

- 编辑预览模式防抖 1000ms → **150ms**（增量渲染后成本可控）；
- 滚动同步开关、预览宽度拖拽（沿用现有布局）；
- 保存/格式化/选区工具栏/AI 全部走 `currentEditor` 接口，零改动。

**P1 后的双栏体验即达到 VS Code/ByteMD 顶配水平**：16 个功能点 100% 承接（渲染管线未变，只是按块调用）。

### 4.3 P2：同屏 Live Preview（可选进阶，约 4-6 周）

当产品需要 Typora/Obsidian 式"单栏、边写边渲染、光标处展开源码"时，走**流派 C**：

**编辑内核**：Markdown 文件的编辑视图换 **CodeMirror 6**（Monaco 保留给代码/JSON/其他文件与 diff 视图）；用一个薄适配层 `EditorAdapter`（getValue/setValue/selection/saveCommand）隔离上层逻辑。依赖用 esbuild 打成 IIFE vendored 进 `css_js/cdn/`（与现有"无构建链直接运行"兼容）。

**装饰器设计**（Obsidian 同款）：

1. `StateField<DecorationSet>` 遍历语法树一次：
   - 非活动节点的标记 → `Decoration.replace`（隐藏 `**`、`# ` 等，注册 `atomicRanges` 整体跳过/整删）；
   - 正文 → `Decoration.mark`（加粗/斜体/行内代码着色）；
   - **光标/选区触及的节点不生成 replace 装饰** → 源码自然展开（active-source）。
2. 复杂块（Mermaid/KaTeX/表格/draw.io/Excalidraw）→ `Decoration.widget(side: -1)`，渲染**复用 P0 的块渲染器与结果缓存**；光标进入块 → 撤掉 widget 展开源码（缓存 detached DOM，返回时恢复）。
3. **IME 安全**：`composing` 期间冻结装饰更新（只用 `ChangeDesc` 映射位置），`compositionend` 后强制 rebuild —— 这是调研中 POC 实证过的必要措施。
4. 三模式并存：**源码（Monaco 保持现状）/ 同屏 LP（CM6）/ 双栏（P1）**共享同一份文本与渲染管线，用户按文件/按喜好切换。

**必须正视的成本与坑**（调研报告 §2.2/§2.7 实证）：widget 进出切换是 bug 高发区；`coordsAtPos` 在 focus 恢复后读到过期布局需 rAF 重测；Firefox `contenteditable=false` widget quirk；视觉选区是装饰而非原生 selection。**建议先做千行级 POC（隐藏标记 + 2~3 个 widget）验证手感，再决定产品化**。

### 4.4 明确不选的路线（及理由）

| 路线 | 不选理由 |
|---|---|
| **B：Tiptap/ProseMirror/Lexical** | ① round-trip 有损，与"本地 md 文件是真相、Git 友好、Obsidian 兼容"正面冲突；② 选区标注"回写源码 ==..=="、导出 PPT/图都依赖源文本，反向序列化引入 offset 漂移；③ 16 个功能点每个都要做成 schema 节点/node view，投入大且收益错位。未来若做"协作知识库产品"再重新评估。 |
| **D：contenteditable 自研块内核** | 年级别投入（光标/选区/undo/剪贴板/IME 全部自研）；Typora 光标 bug、SoloMD 被 WebView2 IME 逼到每块 textarea 都是前车之鉴。 |
| **Monaco 装饰器 hack** | Monaco 无 `Decoration.replace` 等价物，隐藏语法只能 CSS 透明度/字号 hack，光标定位与 CJK IME 风险高；生态无成功产品（VS Code 官方即双栏）。若 P2 坚持不引入 CM6，宁可停留在 P1 顶配双栏。 |

---

## 5. 实施里程碑与验收标准

| 阶段 | 内容 | 验收 |
|---|---|---|
| **P0** | marked 扩展化 + 语法回归测试集 | 16 个功能点用例（含边界：嵌套 callout、代码块内伪语法、行内代码含反引号、不闭合围栏）渲染 HTML 与现状 diff 为零 |
| **P1-a** | 块级增量渲染 + 缓存 | 100KB 文档连续输入，预览更新 <150ms；Mermaid/KaTeX 对未变更代码块零重算；输入时预览滚动不跳动 |
| **P1-b** | 双向滚动同步 | 编辑器⇄预览互驱偏差 < 一块内一行；Mermaid 出图后自动重新锚定；同步无振荡回弹 |
| **P1-c** | IME/状态 | 中文/日文输入无丢字、无重影；tippy/复制按钮/懒加载不因刷新丢失 |
| **P2**（可选） | CM6 LP | 保存 diff 为零（逐字保真）；光标进出块切换正确；组合输入无丢字；长文档滚动流畅（只渲染 viewport） |

**性能预算参考**：marked 解析 100KB ≈ 数十 ms（可接受为每次全量 re-lex）；单块渲染+后处理 ≈ 数 ms（图表除外，走缓存）；整文档首次渲染保持现状，长文档后续可加"视口内优先渲染"（P2 由 CM6 viewport 天然解决）。

## 6. 风险与对策

| 风险 | 对策 |
|---|---|
| 增量块划分与 marked 顶层 token 不一致（列表/引用多行块） | 以 `lexer` 顶层 token 为唯一划分依据，禁止自造切分规则；测试覆盖松散列表/嵌套引用 |
| 双栏同步错位（异步渲染改高度） | ResizeObserver 重新锚定 + 映射前过滤不可见块 + 同步互锁 |
| IME 丢字/重复 | composition 门闩（P1）/ 装饰冻结（P2）；真机测试搜狗/微软输入法 |
| Mermaid 缓存内存增长 | LRU（上限如 200 项）+ 文件切换时清空 |
| P2 引入 CM6 与 Monaco 双内核心智负担 | `EditorAdapter` 薄适配层；仅 Markdown 文件走 CM6；P0/P1 的渲染管线两者共享 |
| 导出/聊天 XSS | 文件内容维持现状（本地可信），AI 输出与导出 HTML 保持 DOMPurify |
| WebView2/浏览器双运行时差异 | 全部方案只用标准 DOM/编辑器 API，无 Node 依赖；P2 用 IIFE bundle 兼容 file:// |

## 7. 功能点承接对照表（承诺清单）

| 功能点 | P0 | P1 | P2 |
|---|---|---|---|
| 1-2 GFM/Obsidian 语法 | 语法层扩展化，输出 DOM 不变 | 同左 | lezer 语法 + 装饰呈现 |
| 3-7 KaTeX/Mermaid/flow/seq/draw.io/Excalidraw | handler 原样保留 | 块级调用 + 结果缓存 | block widget 呈现，光标进入回源码 |
| 8-12 高亮/复制/CSV/图片/双链/tippy/TOC | 不动 | 逐块绑定，状态保持 | 阅读侧不动，LP 侧 widget |
| 13 选区标注回写源码 | 不动 | 不动 | ✅（源码即真相的天然优势） |
| 14-16 Kanban/导出/AI 流式 | 不动 | 不动 | 不动（独立视图/管线） |

---

## 8. 实施记录（P0 + P1，2026-12）

### 8.1 交付物

| 文件 | 内容 |
|---|---|
| `css_js/modules/markdown-pipeline.js`（新增） | 单一渲染模块：`MdSyntax`（语法层，保真迁移）、`MdBlocks`（块划分 + `BlockRenderer` 增量渲染）、`MdScrollSync`（双向滚动同步）、`MdIme`（IME 门闩） |
| `main.html`（改动 ±197 行） | 删除内联旧实现（`parseObsidianToHTML`/`parseWiki`/`markedMd` 迁出，全局入口由模块提供）；编辑预览模式升级为块级增量渲染 + 双向同步 + 150ms 防抖 + IME 门闩；`postProcessMarkdown` 增加 `mathRoots` 作用域；`disposeEditor` 增加控制器清理 |
| `tests/legacy-fns.js` | 冻结基线（从 git HEAD 精确抽取的旧实现） |
| `tests/corpus.mjs` + `tests/render-regression.mjs` | 21 用例语料（16 功能点 + 边界）× 5 项检查；运行：`node tests/render-regression.mjs` |
| `tests/dom-smoke.html` | 真实 DOM 冒烟（无头 Edge）：增量替换/节点复用/缓存/脚注累计/同步/IME 共 29 项 |

### 8.2 五链路闭合（全部经同一模块）

阅读模式、编辑预览、导出（`editor/export.js`、`slides.js`）、AI 聊天（`doc-qa.js`/`agent.js` 的 `parseWiki`）、知识画布（`canvas.js`）原本全部经由全局 `parseObsidianToHTML`/`parseWiki`/`markedMd`/`markedParse` 进入渲染——重构保留这四个全局入口的名字与签名，实现收敛到 `markdown-pipeline.js` 单一实现源，**所有调用方（含 20+ 处内部调用与 6 个外部模块）零改动自动接入**。

### 8.3 关键设计与踩坑记录

1. **块划分**：以 `marked.lexer` 顶层 token 为界（`token.raw` 拼接必须还原原文，否则降级单块）；`%%注释%%`、`$$..$$`、`$..$`、`[[双链]]`、`` `反引号串` `` 等可跨行语法标记为“不可分割区间”，落在区间内的块边界合并——这是“逐块渲染 ≡ 整体渲染”成立的前提（病态奇数反引号会被遮蔽正则跨段配对，必须保持同块）。
2. **脚注编号是全文累计计数器**：按块渲染时每块从 0 计数会与整体渲染不一致；方案是对每块计算引用数（与遮蔽/删注释后的正则命中集合一致），渲染时传入累计偏移 `refIdStart`，缓存键含该偏移。
3. **行号语义**：块行区间用“占用行数”（以 `\n` 结尾则不计尾部空行），保证 `startLine = prev.endLine + 1` 连续覆盖全文，滚动映射才有意义。
4. **占位符冲突缺陷（有意修复）**：旧实现用 `__CODE_BLOCK_0__` 文本作遮蔽占位符，用户原文含该字样会被误替换为真实代码；新实现用 `\u0000` 哨兵，用户原文保留（回归测试显式断言，唯一允许的输出差异）。
5. **增量更新零重渲染**：未变更块 DOM 原样保留（节点身份不变）→ Mermaid/KaTeX 不重算、滚动位置不动、tippy/复制按钮/双链绑定不重挂；变更块局部 `replaceWith`（哨兵注释节点定位），替换前按锚块校正滚动，异步出图（Mermaid）后由 `ResizeObserver` + 快照锚定恢复阅读位置。
6. **后处理幂等复用**：`postProcessMarkdown` 的各绑定器本就有幂等守卫（`dataset.processed`/`data.mdgoBound`/`.mdgo-db-wrap`/`imagePreviewBound`），增量更新后整容器复跑安全；仅 KaTeX 增加 `mathRoots` 作用域避免全量重扫。
7. **IME 门闩**：组合输入期（`compositionstart→end`）冻结预览更新，结束后补渲染一次；双栏模式下该问题本不致命（预览独立 DOM），门闩同时避免拼音输入期的无谓渲染。

### 8.4 验证结果

- `node tests/render-regression.mjs`：**110/110 通过**（21 用例 × 语法层等价/parseWiki 等价/块划分还原/块级自洽/行号连续 + 5 专项：注释跨空行合并、反引号跨段合并、松散列表单块、普通文档多块、脚注跨块累计）。
- 无头 Edge DOM 冒烟：**29/29 通过**（`SMOKE_PASS`）——含“仅 1 块重渲染、未变块节点身份复用、重复更新零渲染、回滚缓存命中、脚注编号 1,2,3 跨块续号、双向滚动同步、IME 门闩”。
- 整页集成冒烟：`main.html` 无头加载启动链路跑通（进入 `initPageNone`），内联脚本 `node --check` 全过。

### 8.5 已知事项（非本次引入）

- 既有缺陷：纯浏览器（非 Tauri）模式启动时 `stopTauriSystemMonitor` 路径存在一处 `Uncaught (in promise) TypeError`（`window.__TAURI__.core` 未定义），**重构前的 HEAD 版本同样存在**，与渲染管线无关，建议后续单独修复（`window.__TAURI__?.core?.invoke` 一行加固即可）。
- 脚注定义行 `[^id]:` 会被引用正则先行消费（旧实现怪癖，渲染为上标 + `: 内容`），已保持行为等价；如需修正应作为独立变更走语料回归。
- P2（CodeMirror 6 同屏 Live Preview）按方案为可选进阶，未在本次范围。

---

*文档版本：v1.2（2026-12，P0+P1实施完成）。配套：[Markdown 编辑器同屏渲染市场调研.md](Markdown%20编辑器同屏渲染市场调研.md)*
