# Markdown 编辑器「即时编辑」模式 PRD 及技术方案

> 版本：1.0 · 日期：2026-12-21
> 状态：已实现（第三种编辑模式）
> 关联：[格式工具栏与图片插入 PRD 及技术方案](./Markdown%20编辑器格式工具栏与图片插入%20PRD%20及技术方案.md)、[同屏渲染市场调研](./Markdown%20编辑器同屏渲染市场调研.md)

---

## 1. 背景与定位

mdgo 原有两种 Markdown 编辑模式：

| 模式 | 形式 | 体验 |
|---|---|---|
| 编辑（纯编辑器） | 单栏 Monaco 源码 | 熟悉 Markdown 者高效；新手门槛高 |
| 分屏编辑（原名「分屏预览」） | 左 Monaco + 右块级渲染，双向滚动同步 | 需要左右对照 / 滚动同步妥协 |

**第三种模式：即时编辑** —— 单栏、像 Typora 一样「写即所见」：

> 大部分内容是排版后的渲染态；**点击任意块**，该块原地变成源码编辑器（深色 Monaco 浮层），其余块保持渲染；按 `Esc` / `Ctrl+Enter` / 点击其它块 → 提交并局部重渲染。Markdown 源码始终是唯一真相（逐字保真），并完整复用已有工具栏 / 图片插入 / AI 内联建议 / 保存链路。

选择「路线 A：块聚焦即时编辑（Obsidian Live Preview 同路线）」而非全量 contenteditable 富文本：保留源码保真、规避 WebView2 contenteditable IME 缺陷、复用现有 BlockRenderer 全部投资。

---

## 2. 产品需求（PRD）

### 2.1 入口与三模式切换

- 顶部按钮：`即时编辑`，位于 `分屏编辑` 旁（`#live-edit-btn`）。
- 「分屏预览」文案更名为「分屏编辑」（按钮行为不变）。
- 三模式可互跳：编辑 ↔ 分屏编辑 ↔ 即时编辑 ↔ 预览。
- **按钮可见性**：`liveEditBtn` 未显式传值时**跟随 `livePreviewBtn`**（都只在 Markdown 文档可编辑态出现）；即时编辑按钮在自身模式下隐藏。
- **保存提醒适配**：三模式互跳统一走 `destroyEditor(false, true)`：
  - 有未保存修改 → 弹「确认保存 / 是否保存当前编辑内容？」；
  - 确认保存 → 保存全文并更新 `originalContent`，再切换；
  - 放弃保存 → `previewFileText` 保留当前文本，切换后新编辑器以该文本初始化（不丢内容）；
  - 取消切换 → 保持不变。
  - 从预览页也可直接进入「分屏编辑 / 即时编辑」（Markdown 文档）。
  - 原有其他模式/文件类型的按钮显隐逻辑不变。

### 2.2 核心交互（即时编辑）

| 操作 | 行为 |
|---|---|
| 点击任意块（正文/标题/列表/引用/表格/代码块/公式/提示框…） | 该块渲染 DOM 暂时隐藏，原地出现 Monaco 源码编辑器（深色、带蓝色焦点描边与光晕），光标按点击位置粗略定位到行/列 |
| 输入 | 实时回写整篇内存文本（`getText()`）；块编辑器自动增高/收缩；状态栏行号按块起始行偏移为**全文行号** |
| `Esc` / `Ctrl+Enter` | 提交当前块并重渲染（回到渲染态） |
| 点击其它块 | 先提交当前块（局部重渲染），再用点击坐标重新命中目标块并激活 |
| 点击空白区域 | 提交当前块 |
| `↑` 在第一行 / `↓` 在最后一行 | 提交并跳到上一块/下一块（块间键盘导航） |
| 悬停块 | 淡蓝色虚线轮廓提示「可点击编辑」 |
| 悬停/双击图片、图表、公式、表格 | 单击保留原有交互（点击放大/复制等）；**双击**进入该块源码编辑 |
| 点击任务复选框（渲染态） | 直接反写源码 `- [ ]` ↔ `- [x]`（用块内第 n 个 task 行定位）并重渲染 |
| 底部「＋ 添加段落」 | 文末追加空段并立即进入源码编辑；未输入直接取消则自动回滚空行 |
| 撤销/重做 | 块内输入走 Monaco 原生 undo；提交后的文档级快照走控制器历史栈（Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z / 工具栏按钮统一入口） |
| `Ctrl+S` | 沿用主链路 `saveFileOnly()`：`currentEditor.getValue()` 已被适配为返回**全文**，保存后更新 `originalContent`，右下角 Notify |
| 工具栏（第二行） | 完整复用：`MdToolbar.mount(blockEditor)`，所有格式化命令作用在当前块的选区/光标 |
| 图片插入 | 完整复用：`MdImageInsert.attach(blockEditor)` → Ctrl+V / 拖拽 / 按钮 / 右键；`mdgo_assets/md/uuid.ext`、>5MB 与压缩、相对路径同前 |
| AI 内联建议 | 完整复用：`createMonacoEditor` 自动 `MdInlineSuggest.attach`（上下文为当前块） |
| 格式化按钮 | 即时编辑下改为 `prettier.format(全文)` → `ctl.setText(全文)` → 重渲染（不依赖 Monaco formatDocument） |
| 查找 | 工具栏查找复用 Monaco `actions.find`（对当前块生效） |

### 2.3 视觉（与系统风格一致）

- 滚动区/阅读区背景 `var(--color-bg-secondary)`；正文复用 `.markdown-body` 排版（最大宽度 860px、居中、`padding: 18px 26px`）。
- 活跃块编辑器：Monaco 深色（与编辑模式一致）+ 1px `var(--color-primary)` 边框 + `rgba(22,91,250,.13)` 光晕；圆角 6px。
- hover 块：淡蓝虚线 `rgba(22,91,250,.38)` + 极淡背景。
- 底部「＋ 添加段落」虚线按钮 + 提示文案（点击任意段落即可原地编辑源码 · Esc 完成 · Ctrl+S 保存）。
- 右下角 Notify 沿用既有组件。

---

## 3. 技术方案

### 3.1 模块划分

| 文件 | 职责 |
|---|---|
| `css_js/modules/editor/live-edit.js` | **新** `window.MdLiveEdit.mount(opts)`：即时编辑控制器（渲染/激活/提交/跨块导航/任务反写/undo 历史） |
| `css_js/modules/editor/md-instant.css` | **新** 即时编辑样式（滚动区/活跃块编辑器宿主/尾部添加条） |
| `main.html` | 新增按钮与 `enterInstantEditMode()`；三模式按钮显隐、保存提醒、`getValue` 全文适配、状态栏偏移、格式化适配、`disposeEditor` 清理 |

### 3.2 控制器（live-edit.js）结构

```
MdLiveEdit.mount({ scrollEl, container, editor, editorHost, initialText, renderHtml, postProcess, notify })
  ├─ blockRenderer = new MdBlocks.BlockRenderer({container, scrollEl, renderHtml, postProcess})
  ├─ lines[]            —— 全文按行（canonical），getText() = lines.join('\n')
  ├─ activeIndex / activeRange{startLine,endLine} / activeOrigText / activeAdded
  ├─ metaBlocks[]       —— splitBlocks(getText()) 最新块元数据（行号）
  ├─ elIndexMap         —— 块根元素 → 块索引（Map）
  ├─ history[] / historyIndex —— 文档级 undo/redo 快照
  └─ API：render/getText/setText/activate/commitActive/beginNewBlockAtEnd/isEditing/getActiveStartLine/undo/redo/dispose
```

**渲染**：复用现有 BlockRenderer（块划分、htmlCache、局部 DOM 替换、`data-md-line`）。初始 `render()` → `renderer.update(text)` → `refreshMeta()`。

**激活 `activate(index,{clickX,clickY})`**：
1. 如正在编辑其它块 → 先 `commitActive()`；
2. 由 `metaBlocks[index]` 取 `startLine..endLine` → 块源码 = `lines.slice(start-1,end).join('\n')`；
3. 给该块所有根元素加 `.md-instant-hidden`；把 `editorHost` 移到块首节点之前并显示；
4. `settingValue=true` 保护下 `model.setValue(blockText)`；
5. `layoutEditorHeight()`：估算高度 → `editor.layout()` → 读 `editor.getContentHeight()` 校正；
6. 按 clickY/clickX 估算行/列 setPosition + reveal + focus。

**输入同步**：`editor.onDidChangeModelContent` → 读 `model.getValue()` → `lines.splice(startIdx, oldCount, ...newLines)` → 更新 `activeRange.endLine` → `emitTextChange()` → 16ms 防抖 `scheduleHeight()`。

**提交 `commitActive()`**：
1. 新建段落未输入时回滚临时空行（activeAdded）；
2. `pushHistory(getText())`（去重合并）；
3. 取消隐藏块节点、恢复 `editorHost` 到容器末尾并隐藏、`model.setValue('')`；
4. `blockRenderer.invalidateLayouts()` → `await blockRenderer.update(getText())`（块级 diff 局部重渲染）；
5. `refreshMeta()`（重新 splitBlocks 校正行号 + 重刷 `data-md-line` + 重建 `elIndexMap`）。

> `refreshMeta()` 是一处必要修正：BlockRenderer 对未变后缀块保留旧对象，其 `startLine/endLine` 在上方编辑后过期。控制器每次 commit 后用 `splitBlocks` 的最新行号回写 `renderer.blocks[i]`、DOM 的 `data-md-line` 并 `invalidateLayouts()`，保证布局/锚点/点击映射始终正确。

**任务复选框**：捕获 click → 找所在块 → 取块内第 n 个 `li.task-list-item input[type=checkbox]` → 定位块源码第 n 个任务行 → 切换 `[ ]`/`[x]` → splice → `blockRenderer.update` + `refreshMeta`。

**块间键盘导航**：`editor.getDomNode()` 捕获 `keydown`：Esc/Ctrl+Enter → commit；`ArrowDown` 在模型最后一行 → commit 后用最新 metaBlocks 找 `startLine > 原 endLine` 的首块激活；`ArrowUp` 在首行 → 找 `endLine < 原 startLine` 的上一块激活（光标放末尾）。

**undo/redo**：控制器 `history[]` 快照（初始 + 每次 commit，上限 200，连续相同去重）。激活时记录 `activeOrigText`；`undo()` 时若当前块模型值 ≠ activeOrigText → `editor.trigger('mdgo-instant','undo',null)` 走 Monaco 原生；否则 commit 后回退历史快照并 `blockRenderer.update` 重渲染。main 中通过包装 `editor.getAction('undo'|'redo')` 与 `editor.addCommand(Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z)` 把工具栏按钮与快捷键都接到控制器。

**新建段落**：`beginNewBlockAtEnd()` → 若文末非空行则 push 两行空行（保证与上文隔一个空行），否则 push 一个空行；`activeRange` 指向最后一行、`activeIndex = blocks.length`（虚拟块）；提交时若未输入内容则按 `activeAdded` 回滚空行。

### 3.3 与既有功能的适配（关键点）

| 既有能力 | 适配方式 |
|---|---|
| 保存 / 脏标记 / 切换提醒 | `enterInstantEditMode` 中包一层 `currentEditor.getValue = () => instantEditCtl ? instantEditCtl.getText() : 原getValue()`。`saveFileOnly`、`destroyEditor(diffSave)`、`previewFile`、`copyEditorCode`、导出等 16 处 `currentEditor.getValue()` 全部自动拿到**全文** |
| `enterEditMode` 保存提醒 | 原为 `destroyEditor(true)`（强销毁，不提示）→ 改为 `await destroyEditor(false, true)` + 清理残留 currentEditor；与 `enterLivePreviewMode` 一致，切换前未保存会询问 |
| 工具栏 | `attachMarkdownEditing(currentEditor, 'editor-inner-instant')` → `MdToolbar.mount(blockEditor)`；命令基于 Monaco 选区/编辑，对当前块生效 |
| 图片插入 | 同上 `MdImageInsert.attach(blockEditor)`；`_mdEditorFileRel` 已设置，相对路径正确；粘贴/拖拽/按钮/右键全部可用 |
| AI 内联建议 | `createMonacoEditor({language:'markdown'})` 自动 `MdInlineSuggest.attach` |
| 状态栏 | `updateStatus(currentEditor, contentEdit, '', false)`；行号显示加 `instantEditCtl.getActiveStartLine()-1` 偏移为全文行号 |
| 格式化按钮 | `formatEditorValue()` 开头增加 `instantEditCtl` 分支：`executeFormat(全文,'markdown')` → `instantEditCtl.setText()` |
| 编辑器销毁/模式切换 | `disposeEditor` 开头 `instantEditCtl.dispose(); instantEditCtl = null;` |
| 按钮显隐 | `setControlsState` 新增 `liveEditBtn` 处理 + 跟随 `livePreviewBtn` 的默认规则；各模式显式设置 |
| 滚动/布局 | 复用 BlockRenderer 的 `_captureAnchor/_restoreAnchor`（`scrollEl` 传入即时编辑滚动容器） |
| 图片/公式/图表点击 | 单击保留既有交互，双击进入块编辑；普通元素单击即进入编辑 |

### 3.4 文件 / 条目改动清单

- `main.html`：
  - `#live-preview-btn` 文案「分屏预览」→「分屏编辑」；新增 `#live-edit-btn` 按钮（`onclick="enterInstantEditMode()"`）。
  - 新增 `liveEditBtn` 常量；`setControlsState` 新增 `liveEditBtn` 逻辑与跟随默认。
  - 新增 `instantEditCtl`、`enterInstantEditMode()`。
  - `enterEditMode` 改为保存提醒切换；`enterLivePreviewMode` `liveEditBtn:true`；`previewFile` 显示 `livePreviewBtn/liveEditBtn`（Markdown）。
  - `disposeEditor`、`formatEditorValue`、`updateStatus` 适配。
  - 引入 `md-instant.css`、`live-edit.js`。
- 新增：`css_js/modules/editor/live-edit.js`、`css_js/modules/editor/md-instant.css`。

### 3.5 兼容性 / 风险

- Monaco 块编辑器为**每模式一个实例**（复用 `createMonacoEditor`），不是每块一个实例 —— 创建成本只在进入模式时发生一次；
- 块渲染仍沿用现有全部后处理（KaTeX/Mermaid/流程图/hljs 等），无新增依赖；
- 分屏编辑的滚动同步、块级增量渲染、IME 门闩逻辑未改；
- 未引入 contenteditable（规避 WebView2 IME 缺陷）；
- 行内语法仍以源码文本显示在活跃块编辑器中（Obsidian Live Preview 风格），非 Typora 的「行内标记隐藏」——这是路线 A 的既定取舍，后续可作为增强迭代（在活跃块内用 Monaco decorations 隐藏标记）。

### 3.6 测试

- `tests/check-inline-scripts.js`：`main.html` 内联脚本语法检查。
- `tests/live-edit-dom-smoke.js`（jsdom）：覆盖
  - mount + BlockRenderer 渲染块 / md-instant-block class；
  - 点击块 → 激活（块隐藏、编辑器宿主显示、模型载入块源码）；
  - 输入实时同步（getText 与 onTextChange）；
  - 提交（Esc / commitActive）重渲染并保留新内容；
  - undo 历史回退；
  - 「添加段落」（beginNewBlockAtEnd，含空行回滚/新块渲染）；
  - 任务复选框反写源码；
  - 点击空白处提交。
- `node --check`：`live-edit.js` 语法通过。
- `npx vite build`（tauri）：构建通过（`tauri/dist` 已刷新）。
