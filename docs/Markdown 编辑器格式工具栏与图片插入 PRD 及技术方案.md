# Markdown 编辑器格式工具栏与图片插入 PRD 及技术方案

> 文档版本：1.0  
> 日期：2026-12-21  
> 状态：已评审通过，本次全量实施  
> 适用：mdgo `main.html` 编辑模式 / 分屏预览模式 / 新建 Markdown 文件

---

## 1. 背景与目标

### 1.1 背景

mdgo 的 Markdown 编辑基于 Monaco 源码编辑器：对熟悉 Markdown 语法的用户够用，但需要手写 `**`、`>`、`| --- |` 等语法，对大多数用户门槛高、体验差。市面上成熟方案（Obsidian 插件、Toast UI、Vditor、EasyMDE 等）都提供了可视化格式工具栏与图片插入能力。

### 1.2 本轮目标

1. **格式工具栏**：在编辑器头部（`editor-header`）**下方新增第二行**工具栏（不放进 header 内部），覆盖主流产品的全部功能清单并做体验增强，UI 与现有系统风格（`--color-*` 变量、圆角、按钮体系）保持一致。
2. **图片插入**：拖拽图片文件、Ctrl+V 粘贴图片（含截图）、工具栏按钮选择图片、右键菜单，均可插入到**当前编辑器光标处**；保存到 `mdgo_assets/md/<uuid>.<ext>`，以相对路径插入标准 Markdown `![alt](path)`；**>5MB 自动压缩**；保存行为沿用**手动 Ctrl+S**，插入完成后**右下角提示**。
3. 编辑模式与分屏预览模式均可用；新建的 Markdown 文件（未保存、无句柄）也能使用格式工具栏，图片插入会给出明确提示。

---

## 2. 市场调研

### 2.1 调研对象

| 产品 | 类型 | 说明 |
|---|---|---|
| Obsidian **Editing Toolbar** (cumany) | Obsidian 插件 | Word 式顶部/跟随光标工具栏，词色、对齐、缩进、格式刷等 |
| Obsidian **DocFlow Toolbar** | Obsidian 插件 | 参考腾讯文档/飞书，带浮动选区条、格式刷、字号/颜色/背景色、脚注等 |
| **Vditor** (b3log) | 开源编辑器 | 36+ 工具栏项：表情、标题、表格、上传、预览、大纲等 |
| **Toast UI Editor** (NHN) | 开源编辑器 | Markdown/WYSIWYG 双模式，默认工具栏 `heading/bold/italic/strike/hr/quote/ul/ol/task/indent/outdent/table/image/link/code/codeblock` |
| **EasyMDE** | 开源编辑器 | 经典 Markdown 工具栏：标题 1-6、粗斜体、删除线、引用、代码、列表、链接、图片、表格、撤销重做、预览/并排/全屏 |
| **Typora / Milkdown Crepe** | 所见即所得编辑器 | 斜杠菜单、选区浮动工具栏（加粗/斜体/代码/链接等） |

参考来源：
- <https://www.obsidianstats.com/plugins/editing-toolbar>
- <https://www.obsidianstats.com/plugins/docflow-toolbar>
- <https://ui.toast.com/tui-editor>
- Vditor 工具栏配置文档 / EasyMDE toolbar 文档 / Milkdown Crepe 文档

### 2.2 功能矩阵（主流对照）

| 功能 | Editing Toolbar | DocFlow | Vditor | ToastUI | EasyMDE | Crepe/Typora | 本方案 |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| 撤销 / 重做 | ✅ | ✅ | ✅ | ✅ | ✅ | — | ✅ |
| 正文 / 标题 H1–H6 | ✅ | ✅ | ✅(headings) | ✅ | ✅ | ✅ | ✅ 下拉 |
| 加粗 / 斜体 / 删除线 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 下划线 | ✅ | ✅ | — | — | — | — | ✅（`<u>`） |
| 上标 / 下标 | ✅ | ✅ | — | — | — | — | ✅（`<sup>/<sub>`） |
| 高亮 `==…==` | ✅ | ✅ | — | — | — | — | ✅ |
| 行内代码 / 代码块 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ 代码块可选语言 |
| 字体颜色 | ✅ | ✅ | — | — | — | — | ✅ 色板 + 自定义色 |
| 背景色 / 高亮色 | ✅ | ✅ | — | — | — | — | ✅ 色板 + 自定义色 |
| 字号 | — | ✅ | — | — | — | — | ✅（HTML `span`） |
| 文本对齐（左右居中两端） | ✅ | — | — | — | — | — | ✅ |
| 格式刷 | ✅ | ✅ | — | — | — | — | ✅ 轻量版 |
| 清除格式 | ✅ | ✅ | — | — | — | — | ✅ |
| 引用 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 无序 / 有序 / 任务列表 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 列表缩进 / 反缩进 | ✅ | ✅ | ✅ | ✅ | — | — | ✅ |
| 链接 / 移除链接 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| 双链 `[[…]]` | — | ✅ | — | — | — | — | ✅（已有 `parseWiki` 支持） |
| 图片（上传/粘贴/拖拽/URL） | ✅ | ✅（附件） | ✅(upload) | ✅ | ✅ | ✅ | ✅ |
| 表格 | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ 行列对话框 |
| 分割线 | ✅ | ✅ | ✅(line) | ✅ | ✅ | ✅ | ✅ |
| 数学公式（行内/块） | — | ✅ | — | — | — | ✅ | ✅（已有 KaTeX） |
| 提示框 Callout | — | ✅ | — | — | — | — | ✅（已有 callout 样式） |
| 脚注 | — | ✅ | — | — | — | ✅ | ✅ 自动编号 + 文末定义 |
| 注释 `%%…%%` | — | ✅ | — | — | — | — | ✅（已有语法支持） |
| 日期 / 时间 | — | ✅ | — | — | — | — | ✅ |
| 表情 | ✅(配合插件) | — | ✅ | — | — | ✅ | ✅ 常用表情面板 |
| 标签 `#tag` | — | — | — | — | — | — | ✅ |
| 查找替换 | — | — | — | — | — | — | ✅（Monaco 查找） |
| 自动换行开关 | — | — | — | — | — | — | ✅ |
| 全屏专注模式 | ✅ | — | ✅(fullscreen) | — | ✅ | — | ✅ |
| 帮助 / 快捷键说明 | — | — | ✅(help/info) | — | ✅(guide) | — | ✅ |
| 按钮态跟随光标（active state） | ✅ | ✅ | ✅ | ✅ | — | — | ✅ |
| 选区浮动工具栏 | ✅ | ✅ | — | — | — | ✅ | ✅（轻量浮动条） |
| 工具栏吸顶 | ✅ | ✅ | — | — | — | — | ✅（sticky） |

### 2.3 我们的差异化改进

1. **按钮态跟随光标**：光标在粗体/斜体/标题/列表/引用内时按钮高亮，段落样式下拉实时显示当前 H1–H6。
2. **分组 + 下拉收敛**：不堆 40 个裸露按钮；高频操作直接可见，低频收进下拉/对话框，窄屏（分屏左栏）可横向滚动不换行。
3. **全中文 tooltip + 帮助卡**：鼠标悬停提示语法与用法；「?」按钮弹出快捷键/语法速查卡。
4. **与现有渲染管线严丝合缝**：所有输出（`==高亮==`、`%%注释%%`、`> [!NOTE]`、`$$…$$`、`[[双链]]`）都是 `parseObsidianToHTML` 已支持的语法，插入后分屏预览即刻正确渲染。
5. **图片插入编辑链路业内更顺**：粘贴/拖拽直接落盘 + 插入 + 一次 Ctrl+Z 撤销 + 右下角结果提示（含压缩前后大小）。
6. **格式刷 / 清除格式 / 脚注自动编号**等增强能力一并内置。

---

## 3. 产品需求（PRD）

### 3.1 工具栏位置与布局

- 位置：`editor-container` 内、`editor-header` **正下方**、编辑器区上方，独立第二行（`.md-toolbar-slot > .md-toolbar`）。
- 高度：`38px`；`editor-container` 中编辑器区高度随之从 `calc(100% - 60px)` 调整为 `calc(100% - 98px)`。
- 吸顶：`position: sticky; top: 35px; z-index: 9`，滚动时随 header 一起固定。
- 视觉：背景 `var(--color-bg-subtle)`、底边 1px `var(--color-border)`、文字 `var(--t1)`；hover `var(--color-hover-subtle)`；active 态 `var(--color-primary-bg)` + `var(--color-primary)` 文字；与顶部按钮同圆角（`--radius-sm`）、同字体。
- 溢出：超窄容器（分屏 50% 宽）下 `overflow-x: auto`，隐藏滚动条，滚轮可横向滚动。
- 分组（从左到右，用 1px 竖线分隔）：
  1. 撤销 / 重做
  2. 段落样式下拉（正文 / 标题 1-6）
  3. 行内：加粗、斜体、下划线、删除线、高亮、行内代码
  4. 颜色：字体颜色 ▾、背景色 ▾
  5. 结构：引用、无序列表、有序列表、任务列表、缩进、反缩进
  6. 插入：链接 ▾、图片 ▾、表格、代码块 ▾、数学公式 ▾、提示框 ▾、更多插入 ▾
  7. 工具：格式刷、清除格式、查找、自动换行、全屏专注、帮助

### 3.2 功能详表

| 功能 | 输出 / 行为 |
|---|---|
| 撤销 / 重做 | Monaco 原生 undo/redo |
| 段落样式 | 选中行切换 `#`…`######`；已是同级再点一次 → 还原正文 |
| 加粗 / 斜体 / 删除线 / 高亮 / 行内代码 | 选择文本 → 包裹 `**…**` / `*…*` / `~~…~~` / `==…==` / `` `…` ``；再点一次取消；无选区时插入成对标记并停光标中间 |
| 下划线 / 上标 / 下标 | `<u>…</u>` / `<sup>…</sup>` / `<sub>…</sub>`（marked 透传 HTML，预览可用） |
| 字体颜色 / 背景色 | `<span style="color:#xxx">…</span>`、`<span style="background-color:#xxx">…</span>`；色板：文字色 16 色 + 自定义 `<input type=color>` + 默认（清除该样式）；背景色为柔和浅色 12 色 + 自定义 + 清除 |
| 字号 | `<span style="font-size:16px">…</span>`；档位 12/14/16/18/20/24/28px + 默认 |
| 文本对齐 | 左/居中/右/两端，包裹 `<p align="left|center|right|justify">…</p>` |
| 引用 | 对所选行切换 `> ` 前缀；全部已引用则去一层 |
| 无序 / 有序 / 任务列表 | 对所选行切换 `- ` / `1. 2. …` / `- [ ] `；再点一次还原；空行自动跳过（仅光标所在空行时直接生成前缀） |
| 缩进 / 反缩进 | 所选行加/去 2 个空格（或一个 Tab） |
| 链接 | 对话框（文本、URL）→ `[文本](URL)`；有选区时预填文本；无选区只填 URL → `[URL](URL)` |
| 双链 | 对话框（目标、别名）→ `[[目标]]` 或 `[[目标|别名]]`（`parseWiki` 已支持） |
| 移除链接 | 选区（或光标所在行）内把 `[文本](url)` 替换为 `文本`、`[[目标|别名]]` 替换为 `别名` |
| 图片 | 见第 3.4 节；另含「图片链接」URL 对话框 → `![alt](url)` |
| 表格 | 对话框（列数 1-12，数据行数 1-20）→ 标准 GFM 表格（表头 + 分隔行 + 空行），有选区行数时自动预填 |
| 代码块 | 下拉选语言（plaintext/js/ts/python/bash/json/html/css/sql/yaml/markdown/…）→ 围栏代码块；有选区则包裹选中内容；光标停在代码块内 |
| 行内公式 / 块公式 | `$…$`（toggle）/ `$$\n…\n$$`（块，光标停中间） |
| 提示框 | 菜单选类型（note/info/tip/warning/danger/error/success/question/abstract/quote）→ `> [!NOTE] 标题` + `> 内容`（选区正文自动加 `> ` 前缀） |
| 更多插入 | 分割线 `---`、脚注（自动取下一个编号，文末追加 `[^n]: ` 定义）、日期 `YYYY-MM-DD`、日期时间 `YYYY-MM-DD HH:mm`、表情面板、注释 `%%…%%` toggle、标签 `#tag` |
| 格式刷 | 先选中带格式文本 → 点格式刷 → 再选中目标文本 → 应用同款行内标记（粗体/斜体/删除线/高亮/行内代码/下划线/上下标）与行前缀（标题/引用/列表）；Esc 取消 |
| 清除格式 | 去掉选区（无选区则当前行）内的行内标记、HTML 样式标签；并去除行首标题/引用/列表前缀 |
| 查找 | 打开 Monaco 查找/替换面板（`actions.find`） |
| 自动换行 | 切换 `wordWrap: 'on' | 'off'` |
| 全屏专注 | 把 `.editor-container` 固定成全屏（Esc 退出），再次点击取消 |
| 帮助 | 快捷键 + 用法速查弹窗 |

**交互细则**
- 所有命令 `executeEdits` 前 `pushUndoStop()`、后 `pushUndoStop()` → 一次 Ctrl+Z 撤销整步。
- 选区为空时对「当前行」生效的块级命令（标题/引用/列表/缩进等）按当前行处理。
- 多行选区对每一行分别处理；空行按规则跳过（不制造 `> ` 之类的空标记，仅当唯一选中行为空时生成前缀供继续输入）。
- 下拉菜单：点击外部 / Esc / 滚动 → 关闭；`aria-haspopup`、`aria-expanded` 同步。
- 按钮 `title` 给出中文名 + 语法（如「加粗 **文本**」）。

### 3.3 画面示意（工具栏，第二行）

```
┌ editor-header ────────────────────────────────────────────────┐
├ 撤销 ↶ │ 重做 ↷ │ 正文▾ │ B I U S == <> │ A▾ 🎨▾ │ ❝ • 1. ☑ ⇥⇤ │
│ 🔗▾ 🖼▾ ▦ {}▾ ∑▾ 💬▾ ⋯▾ │ 🖌 🧹 │ 🔍 换行 ⛶ ?                  │
├ #editor-inner (Monaco) ───────────────────────────────────────┤
```

### 3.4 图片插入需求

#### 3.4.1 触发入口

| 入口 | 行为 |
|---|---|
| **Ctrl+V 粘贴图片** | `paste` 事件（editor DOM 捕获）：`clipboardData.items` 存在 `image/*` → `getAsFile()` → 保存 → 插入；**纯文本粘贴不拦截**走 Monaco 默认；支持多张；Windows 截图工具（Win+Shift+S）复制后直达 |
| **拖拽图片文件** | editor DOM `dragenter/dragover/dragleave/drop`：存在 `Files` 时显示蓝色虚线蒙层「松开以插入图片」；drop 后过滤图片（`image/*` 或扩展名兜底）→ 按序插入；非图片文件给提示，不静默破坏 |
| **工具栏「图片」按钮 / 下拉** | 文件选择器（`<input type=file accept="image/*" multiple>`）→ 同一管线；或「图片链接…」输入 URL → `![alt](url)` 不入库 |
| **编辑器右键菜单** | `editor.addAction`：「插入图片…」→ 文件选择器 |

#### 3.4.2 存储与命名

- 目录：`<工作区根>/mdgo_assets/md/`（不存在自动创建；`mdgo_assets/` 已在 `DIR_BLACKLIST`，文件树/索引自动忽略）。
- 文件名：`crypto.randomUUID()` + 规范化扩展名，如 `mdgo_assets/md/9f1c...e7.png`。
- 扩展名：按真实 MIME/原扩展名归一：png / jpg(jpeg) / gif / webp / bmp / svg / avif。
- 写入：Tauri 用 `invoke('write_file_base64', { path: absPath, content: base64 })`（后端已保证 `create_dir_all(parent)`，命令已注册）；非 Tauri 环境降级 `getOrCreateDirectory + writeFileByDirHandle`。
- 限制：单图压缩前 > 64MB 直接提示拒绝；0 字节拒绝；未知/非图片类型拒绝。

#### 3.4.3 压缩（> 5MB 自动）

- 阈值：`> 5 × 1024 × 1024` 字节才触发压缩，否则原样保存（无损）。
- 方案：**Chromium 原生 `createImageBitmap` + Canvas + WebP 编码的自适应阶梯（自适应质量 + 尺寸二分）**，不引入第三方库（零 bundle 成本、离线可用）。
  1. `createImageBitmap(file, { imageOrientation: 'from-image' })` 解码（自动处理 EXIF 方向）；
  2. 长边 > 4096 先等比缩到 4096；
  3. 画到 Canvas → `toBlob('image/webp', q)` 编码：
     - 先试 `q=0.9`；不超过目标（`min(原大小×0.5, 2MB)`，但至少允许到原大小的 0.9）即完成；
     - 否则在 `0.45–0.9` 二分质量最多 4 轮；
     - 质量下限仍超标 → 尺寸 ×0.8 等比缩小再来一轮（最多 4 轮）；
  4. 取所有尝试中最小的满足目标的结果；极端情况保底取最小者，仍大于原图则放弃压缩用原图。
- 输出：`image/webp`，扩展名 `.webp`（保留透明通道）；GIF（可能动图）与 SVG 不压缩，原样保存。
- 结果：toast 显示 `已压缩 6.4MB → 1.2MB`。
- 为什么不用 Squoosh/`browser-image-compression`：Squoosh WASM 体积大、需额外 worker bundle 集成成本高；`browser-image-compression` 本质也是 Canvas 编码且依赖 npm 包。自研同思路阶梯，无依赖、可控、可离线。调研对比参考：Squoosh(MozJPEG/OxiPNG/WebP) ≈ highest compression、browser-image-compression（Canvas + Web Worker）、compressorjs（Canvas）。

#### 3.4.4 插入文本与行为

- 语法：标准 Markdown `![alt](相对路径)`。相对路径相对**当前 md 文件**：`getRelativePath(fileRelPath, 'mdgo_assets/md/uuid.ext')` → 根目录文件得 `./mdgo_assets/md/uuid.ext`，子目录文件得 `../mdgo_assets/md/uuid.ext`；`buildLocalImgSrc()` 解析规则一致，阅读模式/分屏预览都能正常显示（已有懒加载 + 点击放大）。
- alt：默认由原文件名去扩展名（清洗 `[]\` 与换行）；粘贴的无名截图用「图片」。
- 多张：按顺序换行拼接，一次插入。
- 撤销：一次 `executeEdits` → 一次 Ctrl+Z 撤回整段。
- 落点：**插入光标处**（有选区则替换选区）。保存期间文档发生变更（`model.getVersionId()` 变化）→ 回退为「当前光标处」插入。
- 光标落点：插入文本末尾。
- 保存：**不自动保存文档**，沿用 Ctrl+S；右下角 `Notify` 提示：`已插入 N 张图片（6.4MB → 1.2MB）→ mdgo_assets/md/xxx.webp  · Ctrl+S 保存`（`Notify` 本身右下角定位）。
- 失败：写盘/压缩失败仅提示，不插入任何文本；部分成功则插入成功部分并提示失败原因。
- 前置条件：需要已打开工作区且当前文件已保存（`currentActiveItem.dataset.filePath` 存在）；新建未保存文件/临时编辑器 → 提示「请先保存文件后再插入图片」。
- 并发：多张图片串行处理（避免并发写目录/内存峰值）；编辑器被销毁后丢弃结果。

### 3.5 非目标（本轮不做）

- 完整所见即所得（预览区直接编辑正文）。
- 图片缩放/裁剪编辑器、图片管理器、图床上传。
- 拖入视频/PDF 等附件（仅图片）。
- 移动端适配。

---

## 4. 技术方案（实现细节）

### 4.1 现状关键点

| 点 | 位置 |
|---|---|
| 编辑模式入口 `enterEditMode()` | main.html |
| 分屏预览入口 `enterLivePreviewMode()` | main.html |
| 编辑器创建 `createMonacoEditor()`（统一做 inline-suggest 挂载，同样位置挂工具栏/图片） | main.html |
| 容器模板 `createEditorContainer(headerLabel, innerId, containerStyle)` | main.html |
| 新建文件 `newFile()` / 临时编辑器 `openTempEditor()` | main.html |
| 销毁 `disposeEditor(editor)` | main.html |
| 路径：`currentRootPath` / `currentActiveItem.dataset.filePath` / `getRelativePath()` / `getOrCreateDirectory()` / `writeFileByDirHandle()` | main.html |
| 后端命令 `write_file_base64(path, content)`（自动建父目录） | tauri/src-tauri/src/commands/fs.rs |
| 通知 `showNotification()` → `Notify`（固定右下角） | main.html |
| 预览图片解析 `markedParse → replaceMediaUrl → buildLocalImgSrc`（相对当前 md 目录） | main.html |

### 4.2 模块划分

```
css_js/modules/editor/
  md-toolbar.js        # 全局 window.MdToolbar：工具栏渲染 + 命令注册 + 选区文本变换 + 状态同步
  md-toolbar.css       # 工具栏/菜单/对话框/浮动条样式（用 --color-* 变量）
  image-insert.js      # 全局 window.MdImageInsert：paste/drop/picker + 压缩 + 落盘 + 插入
docs/Markdown 编辑器格式工具栏与图片插入 PRD 及技术方案.md   （本文档）
main.html              # 接线：容器模板、挂载、dispose、CSS/JS 引入
tests/md-toolbar-smoke.js  # 纯文本变换单元测试（Node）
tests/image-insert-smoke.js# 压缩/命名/路径纯逻辑测试（Node，可 stub）
```

### 4.3 DOM 与布局

`createEditorContainer()` 增加第 4 参数 `opts.toolbar`：

```html
<div class="editor-container" >
  <div class="editor-header">…</div>
  <div class="md-toolbar-slot" id="editor-inner-toolbar"></div>   <!-- 仅 Markdown 时 -->
  <div id="editor-inner" style="height:calc(100% - 98px)">…Monaco…</div>
  <div class="editor-footer">…</div>
</div>
```

- 槽位高度固定 38px（CSS），未挂载时占位稳定，避免布局跳动。
- 挂载时机：`createMonacoEditor()` 返回后（`initMonacoEditor().then` 回调内）：
  - 先 `editor.__mdImageInsert = MdImageInsert.attach(editor, ctx)`；
  - 再 `editor.__mdToolbar = MdToolbar.mount(editor, { slotEl, … })`；
- 销毁：`disposeEditor()` 开头依次调用 `editor.__mdToolbar.dispose()`、`editor.__mdImageInsert.dispose()`。
- 适用条件：
  - 编辑模式：`/\.(md|markdown)$/i.test(currentFileName)`
  - 分屏预览：恒为 Markdown
  - 新建文件：文件名 `.md` 结尾
  - 临时编辑器（openTempEditor）：无文档路径，不挂。

### 4.4 工具栏模块（md-toolbar.js）

**API**：`window.MdToolbar.mount(editor, { slotEl, onNotify }) → { dispose() }`。

**内部结构**：
- `COMMANDS` 注册表：`id -> fn(editor, api)`。
- 纯文本变换函数（纯函数、可单测，挂到 `MdToolbar._pure`）：`applyHeading(lines, level)`、`applyList(lines, kind)`、`applyQuote(lines)`、`applyIndent(lines, delta)`、`toggleInlineRange(text, before, after)`、`buildTable(rows, cols)` 等。
- UI 描述数组：分组 → 按钮/下拉定义（icon svg、title、id）。
- `buildDom()`：生成 `<div class="md-toolbar"><div class="md-toolbar-inner">…</div></div>`。
- `wire()`：事件委托（click → data-cmd / data-dd / data-color / data-emoji）。
- `stateSync`：`editor.onDidChangeCursorSelection` + `editor.onDidChangeModelContent` → rAF 节流 → 更新 data-active / 段落样式文字。

**核心编辑原语**（统一走 Monaco）：

```js
editor.pushUndoStop();
editor.executeEdits('mdgo-toolbar', [{ range, text, forceMoveMarkers: true }]);
editor.pushUndoStop();
```

- 块级命令：取 `sel.startLineNumber…endLineNumber` 各行文本 → 纯函数变换 → 用一次 `executeEdits` 替换整段行范围（`startLine,1 → endLine, lineLength+1`），并还原选区/光标。
- 行内命令：`sel.isEmpty()` → 插入成对标记、光标停中间；否则取选区文本（含上下文包裹判断）→ 去/加标记，`setSelection` 保持选中内部文本。
- 选区上下文检测：`model.getValue()` 取选区前后紧邻字符判断是否已有包裹标记。

**下拉菜单 / 对话框**：
- 菜单节点 append 到 `document.body`，`position: fixed` 用锚点按钮 `getBoundingClientRect()` 定位；视口底部放不下自动上弹；点击外部/Esc/滚动关闭；z-index 8500。
- 对话框 `.md-tb-dialog-overlay`（fixed 全覆盖，z-index 9100）内 `.md-tb-dialog`，字段渲染为 input/select/number，Enter 提交、Esc 取消；复用 `--color-bg`、`--color-border`、`--radius-lg` 等变量。
- 调色板：CSS grid 色块按钮（`data-color`）+ `<input type="color">` 自定义 + 「默认」清除。
- 表情面板：常用 emoji 网格按钮。
- 所有动态文本用 `textContent`（防注入）；静态模板无用户输入。

**状态同步算法**（光标处）：
- 取当前行文本 `line` 与光标列 `col`：
  - 标题：`/^\s{0,3}(#{1,6})\s+/` → 段落下拉文字 `H1..H6` / `正文`
  - 引用 `/^\s{0,3}>\s?/`、任务 `/^\s*[-*+]\s+\[[ xX]\]\s+/`、无序 `/^\s*[-*+]\s+/`、有序 `/^\s*\d+[.)]\s+/`
  - 行内（选区非空：选区文本是否被包裹；光标空：`line.slice(0,col-1)` 中标记出现次数奇数）→ 加粗 `**`、斜体 `*`、删除线 `~~`、高亮 `==`、行内代码 `` ` ``
- 仅当状态变化才改 class（避免每帧写 DOM）。

**全屏**：给 `.editor-container` 加 `.md-tb-fullscreen`（CSS `position:fixed;inset:0;z-index:6000`），`keydown Esc` 退出；打开时若 Monaco 未自适应，调用 `editor.layout()`。

**浮动选区条**（差异化增强，可配置但默认开启）：`editor.onDidChangeCursorSelection` 且选区非空、非鼠标拖拽中 → 用 `editor.getScrolledVisiblePosition(sel.getStartPosition())` 结合编辑器 DOM 位置定位一个 `.md-tb-floatbar`（加粗/斜体/删除线/高亮/行内代码/链接/清除/格式刷），选区为空/失焦/滚动隐藏。定位失败静默不显示，不影响功能。

### 4.5 图片插入模块（image-insert.js）

**API**：`window.MdImageInsert.attach(editor, ctx) → { pick(), insertFiles(files, opts), dispose() }`

`ctx`（由 main.html 注入，闭包读当前状态）：

```js
{
  getContext: () => ({ rootPath, fileRelPath, isTauri }) | null,
  notify: (text, type, duration) => showNotification(...),
  toRelative: (targetRelPath) => getRelativePath(currentActiveItem.dataset.filePath, targetRelPath),
  saveAsset: async (relPath, bytes, base64) => { Tauri invoke 或 FS API 降级 },
  uuid: () => crypto.randomUUID()
}
```

**事件挂载**（`editor.getDomNode()`）：
- `paste`（capture）：遍历 `e.clipboardData.items`，收集 `kind==='file' && type.startsWith('image/')` 的 `getAsFile()`；有则 `preventDefault()+stopPropagation()` → `insertFiles(files, {source:'paste'})`；无则直接 return（Monaco 文本粘贴不受影响）。
- `dragenter/dragover`：`e.dataTransfer.types` 含 `'Files'` → `preventDefault()`、`dropEffect='copy'`、显示蒙层（`.md-image-drop-overlay` 绝对定位盖在编辑器上）。
- `dragleave`：`relatedTarget` 不在编辑器内 → 隐藏蒙层。
- `drop`：`preventDefault()`；`files = [...e.dataTransfer.files]`；图片 → 插入；否则 notify「仅支持插入图片文件」。
- `editor.addAction({ id:'mdgo.insertImage', label:'插入图片…', contextMenuGroupId:'navigation', contextMenuOrder: 1.5, run })`。
- 工具栏按钮调用 `editor.__mdImageInsert.pick()`（创建隐藏 `<input type=file accept="image/*" multiple>`，change → insertFiles）。

**文件处理管线**（`insertFiles`）：
1. `ctx.getContext()` 校验（无 → notify 并返回）。
2. 捕获选区/offset/version（`model.getVersionId()`）。
3. 逐文件：类型校验 →（`file.size > 5MB`）`compressImage(file)` → 取得最终 bytes/ext/mime → `uuid.ext` → 路径 `mdgo_assets/md/uuid.ext` → bytes→Uint8Array→base64 → `ctx.saveAsset(relPath, bytes, base64)`。
4. 生成文本：`![alt](ctx.toRelative(relPath))`；多张 `'\n'` 连接。
5. 版本未变 → 用捕获的 range；变了 → 用 `editor.getSelection()`；`executeEdits` 插入；`setPosition` 末尾；`revealPositionInCenterIfOutsideViewport`。
6. 右下角提示（成功/压缩/失败，`Notify` 已在右下角）。

**压缩实现**（`compressImage(file)`）：

```js
const MAX_BYTES = 5 * 1024 * 1024;
async function compressImage(file) {
  const bitmap = await createImageBitmap(file, { imageOrientation: 'from-image' });
  let w = bitmap.width, h = bitmap.height;
  const MAX_EDGE = 4096;
  const scale0 = Math.min(1, MAX_EDGE / Math.max(w, h));
  const target = Math.min(2 * 1024 * 1024, Math.max(256 * 1024, file.size * 0.5));
  // 质量阶梯：对同一画布重复 toBlob（每次重新绘制的 canvas 不会累积损失）
  // 尺寸阶梯：不达标则 w*=0.82 h*=0.82 继续
  ...
  return { blob, compressed: true, ext: 'webp', width, height };
}
```

- `canvas.toBlob(cb, 'image/webp', q)` 包 Promise；若返回类型不是 `image/webp`（不支持）→ 回退 `image/jpeg`（无透明）或 `image/png` 后按原样保存。
- 用 `width/height` 设置 canvas，`ctx.drawImage(bitmap, 0, 0, w, h)`；每轮重新 `drawImage` + `toBlob`（避免 canvas 反复编码残留）。
- 早退：首轮结果已 ≤ target 或 ≤ 0.5 原大小 → 结束。
- 失败（解码失败等）：抛错 → 该文件提示失败、不插入。
- 压缩期间需要 UI 反馈：`notify('正在压缩图片…', 'info', 0) ` 或简单 `busy` class；完成后覆盖为结果 toast。

**类型与扩展名**：
- `file.type` → ext 映射表；`file.type` 为空时按 `file.name` 扩展名兜底。
- 允许：png jpg jpeg gif webp bmp svg avif；`image/heic` 等无法在 WebView 解码的 → 提示不支持。
- 文件名永远由 uuid 生成，不使用用户文件名（防路径注入、同名冲突）。

**base64 转换**：分块（0x8000）`String.fromCharCode.apply(null, subarray)` → `btoa`，避免大数组栈溢出。

### 4.6 main.html 改动点清单

1. `<link rel="stylesheet" href="./css_js/modules/editor/md-toolbar.css">`
2. body 尾部（inline-suggest 附近）加载 `image-insert.js`、`md-toolbar.js`。
3. `createEditorContainer(headerLabel, innerId='editor-inner', containerStyle='', opts={})`：
   - `opts.toolbar` 为真时插入 `<div class="md-toolbar-slot" id="${innerId}-toolbar"></div>`；
   - 编辑器区高度 `calc(100% - 98px)`。
4. `enterEditMode()`：`isMarkdown = /\.(md|markdown)$/i.test(currentFileName)`，传 `{toolbar:isMarkdown}`；创建编辑器后 `attachMarkdownEditing(editor, editorInnerId)`。
5. `enterLivePreviewMode()`：`{toolbar:true}`；创建后同样 attach。
6. `newFile()`：按文件名判断 `.md` → 同样。
7. 新增 `attachMarkdownEditing(editor, innerId)`（挂 image-insert 再挂 toolbar，返回句柄挂 `editor.__mdToolbar / __mdImageInsert`；`catch` 记录日志不影响编辑器）。
8. `disposeEditor(editor)`：调用两个句柄的 `dispose()`。
9. 新增 `mdgoImageContext()` / `saveMdgoImageAsset(relPath, bytes, base64)`：Tauri invoke `write_file_base64`；浏览器回退用 `getOrCreateDirectory` + `writeFileByDirHandle`。

### 4.7 性能 / 安全 / 兼容

- 工具栏只在 Markdown 文档创建时挂载；`dispose` 解绑 Monaco 订阅与 window/document 监听。
- 光标状态同步 rAF 节流，只读当前行文本，O(行长度)。
- 图片压缩在事件回调 async 执行（Canvas 编码主线程但一次性；>5MB 才触发）；处理期间不禁用编辑器输入。
- 所有写入路径来自 uuid + 固定前缀，不拼用户输入；`getRelativePath` 输出只用于 Markdown 文本。
- `executeEdits` 走 Monaco 撤销栈；与 AI 内联建议（`MdInlineSuggest`）并存，互不依赖。
- 兼容现有 `MdSyntax/MdBlocks/MdScrollSync`：插入文本后分屏预览经 300ms 节流 + 块增量渲染自动刷新；图片高度变化由 ResizeObserver/realign 校正。

### 4.8 测试计划

**自动化**
- `node --check` 所有新模块 + 改动后的 `markdown-pipeline.js`。
- `tests/md-toolbar-smoke.js`：纯文本变换（标题切换/列表切换/引用/缩进/行内包裹/表格生成/脚注编号）。
- `tests/image-insert-smoke.js`：类型判断、扩展名归一、base64 分块、uuid/alt 生成。
- `tests/md-toolbar-dom-smoke.js`（需要 `jsdom`，未安装则自动 SKIP）：真实 DOM 级验证 mount、按钮点击（加粗/标题/列表/引用/清除格式/颜色）、对话框（表格/链接）、图片 insertFiles（uuid 路径/相对路径/插入文本/undo 边界）、剪贴板图片 paste 事件、>5MB 压缩路径（stub canvas，验证 .webp 与 toast 压缩提示）。
- `tests/check-inline-scripts.js`：提取 `main.html` 内联脚本做语法编译校验。
- 已有 `tests/scrollsync-smoke.js` 回归通过。
- `npx vite build`（tauri 目录）构建通过，`tauri/dist` 产物包含新模块与样式。

**手工验收矩阵**
- 两模式 × {加粗/标题/列表/引用/表格/代码块/公式/callout/脚注/链接/颜色/字号/对齐/清除格式/格式刷/全屏/自动换行/查找/帮助}
- 两模式 × {截图粘贴、复制图片文件粘贴、拖入图片、多图拖入、按钮选择、右键菜单、图片链接}
- 压缩：6MB PNG → 产生 `.webp` + toast 显示压缩比；4.9MB 不压缩原扩展名保存
- 路径：根目录 md → `./mdgo_assets/md/uuid.png`；`a/b.md` → `../mdgo_assets/md/uuid.png`
- 插入后预览正常显示、Ctrl+Z 一次撤回、Ctrl+S 保存后重开仍在；未保存新文件提示；无工作区提示
- 窄栏（分屏）横向滚动可用；Esc 关闭菜单/对话框/退出全屏

### 4.9 风险

| 风险 | 应对 |
|---|---|
| Monaco 版本无 `getSelection().isEmpty()` 之外 API 差异 | 只用长期稳定 API（executeEdits/pushUndoStop/setSelection/setPosition/getScrolledVisiblePosition/addAction/getAction/updateOptions/getRawOptions）；可选 API 均 try/catch 回退 |
| `createImageBitmap` 不可用（WebView2 老版本） | 回退 `new Image()` + `URL.createObjectURL` + `onload` 解码 |
| 浏览器模式（非 Tauri）写入 | 降级 FS Access API 路径（`getOrCreateDirectory`/`writeFileByDirHandle`） |
| 压缩耗时/内存峰值 | 只在 >5MB 触发；每轮重建 canvas 并释放 bitmap；串行处理 |
| 选区/光标在异步保存期间变化 | versionId 比对：未变用原 range，变了用当前选区 |
| 工具栏在分屏窄栏溢出 | `overflow-x:auto` + 滚轮横向滚动；不换行不撑破布局 |

---

## 5. 验收标准（Definition of Done）

1. `editor-header` 下方出现第二行 Markdown 工具栏，编辑模式/分屏预览/新建 .md 文件均可见；其它语言文件不可见。
2. 3.2 表中全部功能可用且输出语法正确渲染；按钮态跟随光标；菜单/对话框/提示可用键盘退出。
3. 图片插入四条入口全部可用；存 `mdgo_assets/md/<uuid>.<ext>`；相对路径；一次撤销；>5MB 压缩为 webp 且提示压缩前后体积；右下角提示；Ctrl+S 手动保存。
4. 全部自动化测试通过；`node --check` 通过；无控制台报错。
5. 不破坏既有滚动同步、块级增量渲染、AI 内联建议。
