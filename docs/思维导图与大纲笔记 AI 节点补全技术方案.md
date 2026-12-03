# 思维导图与大纲笔记 AI 节点补全技术方案

> 文档版本：0.2（评审稿·SOLID 与闭环强化）  
> 状态：待评审（依据 2026-12-03 评审决策更新：子节点自动触发、接受后进入编辑、V1.0 无撤销、大屏独立卡片、设置并入现有区块、`Alt+\` 共用）  
> 目标：在现有 jsMind 思维导图与 OPML 大纲笔记上实现节点级 AI 补全（文本续写 + 子节点补全），**严格遵循 SOLID**，功能逻辑闭环，且**不改变既有编辑器的任何正常行为**。  
> 关联代码：`main.html`、`css_js/modules/editor/inline-suggest.js`、`tauri/src-tauri/src/commands/inline_completion.rs`、`tauri/src-tauri/src/services/inline_suggest.rs`

---

## 1. 设计目标与硬约束

1. **零回归（最高优先级）**：不修改 `TreeShortcuts` 的映射与既有快捷键行为；不修改 jsMind 初始化选项；不改变 `JsMindHandle` / `OPMLHandle` 既有方法的默认行为；不修改 Markdown 内联建议模块的逻辑。
2. **SOLID**：每个模块单一职责；通过端口接口隔离读写与展示；控制器依赖抽象而非具体编辑器；对扩展开放（新增 surface/mode 通过新增实现），对修改关闭（不改既有行为）。
3. **闭环**：请求 → 响应校验 → 展示 → 接受 → 插入/写入 → 保存/视图互转，每一环都有明确校验与清理；失败/取消/销毁路径必须收敛到 Idle。
4. **最小上下文**：只发送父链、兄弟、子节点、备注截断，默认不发整棵树。
5. **异步安全**：所有结果按 `surface + documentId + treeRevision + nodeId + nodeText 快照 + requestId` 校验；视图销毁/切换必须取消。
6. **复用**：模型配置、鉴权、`LlmAdapter`、请求注册表、超时/取消、设置面板与统计链路全部复用，不建第二套。
7. **可降级**：textarea 灰字测量失败降级候选条；模型失败静默不影响编辑与保存。

---

## 2. 现状调研（关键代码事实）

### 2.1 思维导图（jsMind）

- 初始化：`jsMindCreate()`（`main.html:8037`）→ `new jsMind(options)`（`:8101`）；`view.engine='canvas'`、`custom_node_render`（`:8086`）、`shortcut.enable=false`（`:8093`）、`enable_dblclick_handle=false`（`:8097`）——**jsMind 自身快捷键与双击全部关闭**，由项目接管。
- `JsMindHandle`（`main.html:8510`）：
  - 自定义编辑：`_initCustomEdit`（`:8584`）在节点内插入 textarea（Enter 提交 / Esc 取消 / blur 保存），提交 `_endCustomEdit`（`:8704`）→ `jm.update_node`（`:8742`）；
  - `jm.update_node` 被重写（`overrideUpdateNode`，`:8748`）用于 markdown/附件数据与重绘；
  - 快捷键分发 `handleGlobalKeydown`（`:8840`），编辑态直接 `return`（`:8856`）——**编辑态按键由 textarea 处理，是文本补全的接入点**；
  - 节点创建：`jsmind_handleAddChild`（`:8973`）、`jsmind_handleAddBrother`（`:8985`）、`jsmind_insertParentNode`（`:9026`），新建后 `_editingNewNodeId` + 50ms 进入编辑；
  - 选择事件：`add_event_listener`（`:8820`）记录 `selectedNodeId`；
  - 右键菜单：`showContextMenu`（`:9158`）分组可扩展；
  - 节点 DOM：`jmnode[nodeid=...]` 可定位（`:8591`、`:8712`）；`node._data.view.{abs_x,abs_y,width,height}` 提供画布坐标（`_getJsMindBounds`，`:8886`）；**补全浮层可同时用 DOM rect 与画布坐标双路定位**。
- 渲染：`customNodeRender`（`:10418`）支持 markdown/图片/备注节点；节点数据 `data{heading,color,note,markdown,isMarkdown,images,local_images}`。

### 2.2 大纲笔记（OPMLHandle）

- `OPMLHandle`（`main.html:9387`，构造 `:9388`）：内存树 `{id,head,note,color,children,local_images,images}`；`_findNode`（`:9404`）、`_getSelected`（`:9412`）。
- 渲染：`render`（`:9415`）→ `_renderNodeHtml`（`:9438`）生成 `.mindmap-node[data-level][data-node-id]`、`.mindmap-head-row`、`.mindmap-children[data-node-id]`（`:9475`）；`_rebuildDOM`（`:9484`）整体重绘。
- 编辑：`_startEdit`（`:9565`）在 `.mindmap-head-row` 内插入 textarea（Enter 提交 / Esc 取消 / blur 保存），`_endEdit`（`:9639`）提交。
- 节点操作：`_addChild`（`:9744`）、`_addSibling`（`:9776`）、`_insertParent`（`:9799`）、`_deleteNode`、`_duplicateNode`、`_moveUp/_moveDown`、`_setNodeColor`（`:9961`）。
- 快捷键：`handleGlobalKeydown`（`:9967`）；只读模式仅展开折叠；编辑态 `return`（`:9986`）。
- 序列化：`_serializeTree`（`:10188`）、`save`（`:10167`）、`_toFreeMind`（`:10149`）。

### 2.3 视图切换与转换

- `mindmapViewModel`（`:7893`）/ `outlineViewModel`（`:7922`）互切；`_viewCache`（`:3982`）缓存 `opmlXml`/`jsMindData`；切换时 `destroyOPML`（`:6032`）/ `destroyJsMind`（`:6006`）。
- 转换：`exportFreeMindToOpml`（`:10556`）、`parseOPMLToJsMind`（`:10636`）、`_parseMarkdownToJsMind`（`:11532`）；只读入口 `viewMarkdownAsMindmap`（`:11567`）。

### 2.4 快捷键约束（TreeShortcuts，`main.html:8322`）

| 键 | 现有行为 | 补全接入策略 |
|---|---|---|
| Tab | 添加子节点 | **有建议时**接受；无建议照旧 |
| Shift+Tab | 插入父节点 | 不改 |
| Enter | 添加同级节点 | **有子节点候选时**接受；无候选照旧 |
| Shift+Enter | 编辑备注 | 不改 |
| Esc | 取消编辑 | **有建议时**先关闭建议，再按一次取消编辑 |
| Backspace/Delete | 删除节点 | 不改 |
| Ctrl/Cmd+D | 复制节点 | 不改 |
| Ctrl/Cmd+. 等 | 展开折叠 | 不改 |
| Ctrl/Cmd+Shift+↑/↓ | 移动 | 不改 |
| Alt+O/R/Y/G/B/P/Q | 颜色 | 不改 |
| Ctrl/Cmd+S | 保存 | 不改 |
| `Alt+\`（新增） | 空 | 手动触发节点补全（与 Markdown 共用） |

### 2.5 可复用链路

| 能力 | 位置 | 复用方式 |
|---|---|---|
| Markdown 内联建议（前端） | `css_js/modules/editor/inline-suggest.js` | 复用其去抖/缓存/遥测/结束结算/取消设计（**代码不修改**，仅借鉴结构） |
| Rust 补全服务 | `commands/inline_completion.rs`：`InlineCompletionState`（`:203`）、`build_system_prompt`（`:374`）、`build_user_prompt`（`:409`）、`process_candidates`（`:672`）、`complete_markdown_inline`（`:703`） | **复用注册表与 LlmAdapter**；新增独立命令与节点版 Prompt/清洗 |
| 统计入库 | `services/inline_suggest.rs`（`inline_suggest_events` 表、`inline_suggest_stats`） | 表**追加** `surface/mode` 列（幂等迁移）；新增按 surface 聚合 |
| 设置面板 | `main.html` `openSetting`（`:32713`）现有「AI 内联建议」区块 | **并入**该区块为子分区；`setting.json` 新增 `treeCompletion` 字段 |
| 大屏统计 | 现有「AI 内联建议」卡片（`kb-inline-*`，`:2921`） | **新增独立卡片**（`kb-node-*`），不改现有卡片逻辑 |
| 文档级 AI | `docQaQuick('mindmap'|'outline')`（`css_js/modules/doc-qa.js:1372`） | 与本需求互补：整篇生成 vs 局部节点续写 |

### 2.6 不可破坏契约（回归红线）

1. `TreeShortcuts.match()` 的匹配结果与既有按键行为不得变化；
2. jsMind 初始化 options 不得修改（含 `shortcut.enable=false`、`enable_dblclick_handle=false`、`custom_node_render`）；
3. `JsMindHandle._endCustomEdit` / `OPMLHandle._endEdit` 的提交、取消、空节点撤销语义不得变化；
4. `jm.add_node` / `insert_node_after` / `remove_node` / `move_node` / `update_node` 与 `OPMLHandle._addChild` 等既有方法的**默认参数行为**不得变化（只允许追加可选参数）；
5. `destroyJsMind` / `destroyOPML` / 视图切换 / `_viewCache` 的既有清理与缓存语义不得变化；
6. Markdown 内联建议（`inline-suggest.js`）行为不得变化；
7. 保存、导出图片、导出 OPML、Markdown → 导图只读视图行为不得变化。

---

## 3. 总体架构（端口-适配器 + 复用服务）

```mermaid
flowchart LR
    subgraph 前端
        MM[MindMapAdapter] -->|实现| RP[TreeReadPort]
        OL[OutlineAdapter] -->|实现| RP
        MM -->|实现| WP[TreeWritePort]
        OL -->|实现| WP
        MM -->|实现| VP[TreeViewPort]
        OL -->|实现| VP
        C[TreeCompletionController] -->|依赖| RP
        C -->|依赖| WP
        C -->|依赖| VP
        C --> CT[TreeContextBuilder]
        C --> AT[AutoTriggerPolicy]
        C --> CA[TreeCompletionCache]
        C --> TEL[TreeCompletionTelemetry]
        C --> TR[TransportPort]
    end
    TR -->|Tauri IPC| IPC[complete_tree_node / cancel]
    IPC --> SVC[TreeCompletionService]
    SVC --> PB[TreePromptBuilder]
    SVC --> OP[TreeNodeOutputProcessor]
    SVC --> LLM[LlmAdapter 复用]
    SVC --> REG[InlineCompletionState 注册表/取消]
    SVC -.事件.-> DB[(inline_suggest_events + surface/mode)]
```

- **前端**：控制器只依赖端口，不感知 jsMind/OPML 细节；两个适配器各自实现端口。
- **后端**：命令层只做 IPC 校验；服务层编排；Prompt/清洗为可单测纯逻辑；模型与注册表复用。
- **统计**：事件带 `surface/mode`，入库与聚合；大屏新增独立卡片。

---

## 4. SOLID 落地设计

### 4.1 单一职责（SRP）

**前端（`css_js/modules/editor/tree-completion/`）**

| 文件 | 职责（单一） | 不做什么 |
|---|---|---|
| `ports.js` | 定义读/写/展示/传输端口的契约常量与 JSDoc | 不含业务逻辑 |
| `context.js` | 由节点快照构建请求上下文与预算裁剪 | 不访问 DOM/不请求 |
| `auto-trigger.js` | 纯逻辑：是否自动触发（冷却/抑制/条件） | 不操作 UI |
| `cache.js` | LRU+TTL 缓存（可复用 `MdInlineCache` 实现或独立实现） | 不含请求 |
| `telemetry.js` | 计数与时延样本（surface/mode 维度） | 不落库（由后端负责） |
| `controller.js` | 状态机、去抖、请求、校验、候选选择、接受/拒绝编排 | 不直接碰 jsMind/OPML/DOM |
| `ghost-text.js` | textarea 灰字渲染（镜像测量 + 降级） | 不请求、不改模型 |
| `ghost-nodes.js` | 子节点候选浮层/幽灵行渲染 | 不插入真实节点 |
| `adapters/mindmap.js` | jsMind 端口实现 + `treeRevision` 包装 + 接受插入 | 不含请求/展示策略 |
| `adapters/outline.js` | OPML 端口实现 + `treeRevision` + 接受插入 | 同上 |
| `index.js` | 组装（依赖注入）、对外 API（attach/detach/settings） | 不含业务分支 |

**Rust（新增文件）**

| 文件 | 职责（单一） | 不做什么 |
|---|---|---|
| `commands/tree_completion.rs` | IPC：DTO 校验、调用服务、错误映射 | 不含 Prompt/清洗 |
| `services/tree_completion.rs` | 编排：注册表、超时、取消、调用 Prompt/清洗/模型 | 不含 IPC 细节 |
| `services/tree_prompt.rs` | `TreePromptBuilder`：两种模式的 system/user Prompt | 不含清洗 |
| `services/tree_output.rs` | `TreeNodeOutputProcessor`：单行/去符号/去重/截断/候选切分 | 不含请求 |
| `services/completion_llm.rs`（可选抽取） | `build_adapter(cfg, max_tokens)` 纯工厂（OpenAI/Anthropic） | 不含业务 Prompt |

> `completion_llm.rs` 为**纯函数抽取**：`inline_completion.rs` 改为调用它，行为不变，现有 20 个单测必须全绿；如评审更倾向零改动，可在新服务内保留等价私有函数（记为备选）。

### 4.2 接口隔离（ISP）

前端端口按使用方拆分（控制器只依赖它需要的能力）：

```ts
// 只读上下文
TreeReadPort {
  getSurface(): 'mindmap' | 'outline'
  getDocumentId(): string
  getTreeRevision(): number
  getSelectedNode(): { id, text, depth, isRoot } | null
  getPath(nodeId): string[]
  getSiblings(nodeId): string[]
  getChildren(nodeId): string[]
  getNote(nodeId): string | null
  getTreeSize(): number
  isEditable(): boolean
  isEditingNode(): boolean
}
// 应用建议（写）
TreeWritePort {
  applyTextCompletion(text): boolean
  insertChildNodes(texts: string[]): boolean
}
// 展示（视图）
TreeViewPort {
  showTextGhost(text): void
  clearTextGhost(): void
  showChildCandidates(items: string[], activeIndex: number): void
  setActiveCandidate(index: number): void
  clearChildCandidates(): void
}
// 传输（依赖倒置注入，便于测试 mock）
TransportPort {
  complete(request): Promise<response>
  cancel(requestId): Promise<void>
}
```

### 4.3 里氏替换（LSP）

两个适配器必须满足同一契约（文档化 + 单测共用契约用例）：

| 契约 | 行为要求 |
|---|---|
| `getSelectedNode` | 无选中返回 `null`（不得抛错）；根节点 `isRoot=true` |
| `getPath` | 返回根→父（不含自身），最多 6 段；节点不存在返回 `[]` |
| `insertChildNodes` | 输入 ≥1 条时按顺序插入为子节点，返回 `true`；只读/无选中返回 `false` 且不修改模型 |
| `applyTextCompletion` | 仅在编辑态生效，写入 textarea 不提交；非编辑态返回 `false` |
| `getTreeRevision` | 每次模型变更严格递增（单调） |
| `isEditable` | 与既有只读语义一致（`.mm` 大纲只读、Markdown 转导图、只读 OPML） |
| `clear*` | 幂等（重复调用无副作用） |

> 契约用例对两个适配器参数化执行（同一套断言），确保替换不破坏控制器逻辑。

### 4.4 依赖倒置（DIP）

- 控制器依赖 `TreeReadPort/TreeWritePort/TreeViewPort/TransportPort`（注入），不 `require` jsMind/OPML；
- 适配器依赖编辑器实例（构造注入），不依赖控制器；
- Rust `TreeCompletionService` 依赖 `LlmAdapter` trait（注入工厂）与纯函数 Prompt/清洗，不直接 `invoke` HTTP；
- 传输层在浏览器侧由 `window.__TAURI__.core.invoke` 实现，测试侧注入 mock。

### 4.5 开闭原则（OCP）

- 新增 surface 只需新增适配器实现与注册（不修改控制器）；
- 新增 mode 只需新增 Prompt 策略与清洗分支（不修改服务编排）；
- 统计新增维度通过**追加列 + additive API**（`record_event_with_surface`），旧方法保持默认 `markdown` 行为；
- 大屏新增独立卡片函数 `renderNodeCompletionStats`，不修改 `renderInlineSuggestStats`。

---

## 5. 前端详细设计

### 5.1 加载与组装

`main.html` 末尾按依赖顺序引入（普通 script，无构建）：

```html
<script src="./css_js/modules/editor/tree-completion/ports.js"></script>
<script src="./css_js/modules/editor/tree-completion/context.js"></script>
<script src="./css_js/modules/editor/tree-completion/auto-trigger.js"></script>
<script src="./css_js/modules/editor/tree-completion/cache.js"></script>
<script src="./css_js/modules/editor/tree-completion/telemetry.js"></script>
<script src="./css_js/modules/editor/tree-completion/ghost-text.js"></script>
<script src="./css_js/modules/editor/tree-completion/ghost-nodes.js"></script>
<script src="./css_js/modules/editor/tree-completion/adapters/mindmap.js"></script>
<script src="./css_js/modules/editor/tree-completion/adapters/outline.js"></script>
<script src="./css_js/modules/editor/tree-completion/controller.js"></script>
<script src="./css_js/modules/editor/tree-completion/index.js"></script>
```

组装（`index.js`，依赖注入）：

```js
MdTreeCompletion.attach({
  surface: 'mindmap',
  editor: jsMindHandle,
  transport: tauriTransport,
  settings: () => currentTreeCompletionSettings(),
  documentId: () => currentFileName + '|' + (currentActiveItem?.dataset.filePath || '')
});
```

挂载点（仅新增调用，不改既有逻辑）：

| 位置 | 调用 |
|---|---|
| `jsMindCreate()` 成功后（`:8107` 附近） | `attach({surface:'mindmap', editor:jsMindHandle})` |
| `openOPMLOutline()` / `outlineViewModel()` 渲染成功后（`:8024`、`:7935` 附近） | `attach({surface:'outline', editor:opmlHandle})` |
| `destroyJsMind()`（`:6006`）/ `destroyOPML()`（`:6032`） | `detach(surface)` |
| 视图切换前（`mindmapViewModel`/`outlineViewModel`） | `detachAll()` + 取消在途 |

### 5.2 上下文构建（`context.js`）

请求字段（camelCase）：

```js
{
  requestId, surface, mode, editorId,
  documentId, treeRevision,
  nodeId, nodeText, nodeDepth,
  nodePath, siblings, children, note, treeSize,
  language, style, maxSuggestionLength, candidateCount
}
```

预算（超限按优先级裁剪）：父链 ≤ 6 段（每段 ≤ 60 字）→ 兄弟前 5 后 2 → 子节点 ≤ 8 → 备注 ≤ 200 字 → 总 ≤ 2000 字符；空树/仅根且无文本 → `null`（不请求）。

### 5.3 自动触发策略（`auto-trigger.js`，纯逻辑）

```js
/**
 * @returns {{trigger:boolean, reason:string}}
 */
function decide(input) {
  // input: { enabled, autoChildEnabled, paused, editable, editing, isReadOnly,
  //          selectionStableMs, selectionDelayMs, nodeId, hasChildren,
  //          lastAutoAtByNode: Map, dismissedByNode: Set, interacting, hasInFlight,
  //          now, cooldownMs, hasVisibleSuggestion }
}
```

判定顺序（短路）：

1. 未启用 / 暂停 / 只读 / 正在编辑 / 交互中（拖拽、平移、菜单、弹窗）/ 已有可见建议 / 有在途请求 → `false`
2. `selectionStableMs < selectionDelayMs(600ms)` → `false`
3. 该节点在 `dismissedByNode`（本次会话 Esc 过）→ `false`
4. `hasChildren === false` → `true`（首次展开）
5. `now - lastAutoAtByNode.get(nodeId) >= 20_000` → `true`
6. 否则 `false`

> 单测覆盖：冷却、Esc 抑制、编辑态不触发、只读、交互中、无子节点优先、跨节点隔离。

### 5.4 文本灰字（`ghost-text.js`）

- 镜像层：在 textarea 的定位容器内插入 `.tree-ghost-layer`（与 textarea 同字体/行高/内边距/宽度/换行规则），`pointer-events:none`；
- 定位：canvas `measureText` 或镜像 span 测量 `text.slice(0, caret)`；已输入部分透明、后缀灰色；
- 同步：textarea `scroll`/`input`/`ResizeObserver`；
- 失败降级：`try/catch` + 特征检测，失败时改在节点下方渲染候选条（`Tab 采纳`），不影响功能；
- IME：`compositionstart/end` 冻结/恢复（复用内联建议的 ImeGate 思路）；
- 只读/非编辑态不渲染。

### 5.5 子节点候选展示（`ghost-nodes.js`）

- **jsMind**：`#jsmind_container` 内 `.tree-ghost-children` 浮层；锚点用 `jmnode` rect + `.jsmind-inner` 偏移；监听 `.jsmind-inner` 的 `scroll`、`jm.view` 缩放/平移与 `layout` 后用 `requestAnimationFrame` 重算；`pointer-events:none`；
- **OPML**：在 `.mindmap-children[data-node-id]` 下插入 `.mindmap-node.tree-ghost-node`；未展开时临时展开；
- 两者样式：虚线边框、半透明、候选序号、「Tab 采纳 · ↑↓ 切换 · Esc 关闭」；
- 任何模型变更/选中变化/视图销毁 → `clearChildCandidates()`（幂等）。

### 5.6 键盘路由

**编辑态（textarea keydown，两个适配器同一套策略）**

```text
有文本建议:
  Tab      → 接受（阻止默认；插入光标处；不提交）
  Esc      → 关闭建议（阻止默认；不退出编辑）
  Enter    → 原行为（提交节点）
无建议:
  完全走原有逻辑（Enter 提交 / Esc 取消 / Tab 原行为）
```

**选中态（document keydown，在既有 `handleGlobalKeydown` 最前插入补全判断）**

```text
有子节点候选:
  Tab / Enter → 接受当前高亮（阻止默认，不新增空节点）
  ArrowUp/Down→ 切换
  Esc         → 关闭
无候选: 继续既有 TreeShortcuts 分发
Alt+\       → 手动触发（见 5.10）
```

实现方式：在 `handleGlobalKeydown` 开头调用 `MdTreeCompletion.handleKeydown(e, surface)`：

- 返回 `true`（已处理）→ `e.preventDefault()` 后 `return`；
- 返回 `false` → 继续原有逻辑；
- **不修改 `TreeShortcuts.match` 与既有 switch**。

### 5.7 适配器实现要点

**MindMapAdapter**

| 端口方法 | 实现要点 |
|---|---|
| 读 | `jm.get_selected_node()`；`node.parent` 向上构建 path；`parent.children` 取兄弟；`node.children` 标题；`node.data.note` |
| `applyTextCompletion` | 仅当 `_customEditTA` 存在：在 `selectionStart` 插入文本并触发 `input`，光标移到末尾 |
| `insertChildNodes` | 逐条 `jm.add_node(parentId, newId, topic, {heading:0,color:''})`；方向沿用父节点 `direction`；插入后 `jm.select_node(firstChildId)` + `begin_edit`（**接受后进入编辑**）；`treeRevision++` |
| `treeRevision` | 包装 `jm.add_node / insert_node_after / remove_node / move_node / update_node`：先调用原方法，成功后 `revision++`；`destroy` 时恢复原方法（保存原引用），避免污染其他实例 |
| 只读 | `!jm.get_editable()` 或视图只读标记 |

**OutlineAdapter**

| 端口方法 | 实现要点 |
|---|---|
| 读 | `_selectedNodeId` + `_findNode`；`_parent` 链；兄弟为父节点 `children`；备注 `node.note` |
| `applyTextCompletion` | 仅当 `_customEditTA` 存在时写入 |
| `insertChildNodes` | 扩展 `_addChild(nodeId, opts?)`：`opts={text}` 时创建已有文本节点并插入，`_rebuildDOM()` 后 `_selectNode`；默认参数（无 opts）行为完全不变；`treeRevision++` |
| `treeRevision` | 在 `_addChild/_addSibling/_insertParent/_deleteNode/_duplicateNode/_moveUp/_moveDown/_endEdit/_setNodeColor` 成功路径自增 |
| 只读 | `this._readonly` |

> 所有包装方法保留原引用并在 `detach` 时恢复（幂等），并通过"契约用例"保证行为一致。

### 5.8 生命周期与失效

| 事件 | 处理 |
|---|---|
| textarea `input` | 清建议、清定时器、取消在途 |
| `_endCustomEdit` / `_endEdit`（提交/取消） | 结束建议；重置编辑态判定 |
| 选中变化（jsMind `select` / OPML `_selectNode`） | 清候选浮层、取消在途、重新计时自动触发 |
| 备注/图片弹窗、右键菜单、拖拽、平移缩放 | 清建议并暂停自动触发，结束后按 5.3 重判 |
| `destroyJsMind` / `destroyOPML` | `detach`：取消请求、移除监听/浮层、恢复包装方法 |
| 视图切换（`mindmapViewModel`/`outlineViewModel`） | 先 `detachAll()`，再切换（不展示旧结果） |
| 只读视图 | 不 attach（或 `isEditable()=false` 全部短路） |
| 文件切换 | `detach` + 清缓存（documentId 变化） |

### 5.9 去抖/并发/缓存/取消

- 文本续写：`input` 后 `debounce(settings.debounceMs=400)`；子节点自动触发：选中稳定 600ms（`AutoTriggerPolicy`）；
- 每编辑器并发 1（在途时新触发先取消旧请求）；
- 缓存 key：`surface|mode|nodePath|nodeText|siblingsFingerprint|childrenFingerprint|language|style|length`；LRU 100 / TTL 60s；
- 超时：前端 12s 兜底；`cancel_tree_node_completion(requestId)`；
- 接受后抑制 1000ms（避免立即重新请求）。

### 5.10 `Alt+\` 共用与分发

- Markdown 编辑器：既有 Monaco `addAction`（`mdgo.inlineSuggest.trigger`，precondition `editorTextFocus`）不变；
- 思维导图/大纲：在 `handleGlobalKeydown` 中识别 `Alt+\`（`e.altKey && !ctrl/meta/shift && (e.code==='Backslash'||e.key==='\\'||e.key==='|')`）→ 当前 surface 的控制器触发；
- 分发原则：按键只会在"当前焦点所在 surface"生效（Monaco 动作有 `editorTextFocus` 前置；树编辑器仅在自身容器聚焦/选中时处理），**不会双触发**；
- 提示文案复用平台化（macOS `Option+\`）。

---

## 6. Rust 详细设计

### 6.1 新增文件与职责

| 文件 | 内容 |
|---|---|
| `commands/tree_completion.rs` | `complete_tree_node`、`cancel_tree_node_completion`；DTO 校验（长度/数量/枚举）；调用 `TreeCompletionService`；错误映射 `CATEGORY|消息` |
| `services/tree_completion.rs` | `TreeCompletionService`：注册表登记、超时（12s）、取消、调用 Prompt/清洗、遥测记录 |
| `services/tree_prompt.rs` | `TreePromptBuilder`：`node_text` / `child_nodes`（预留 `sibling_nodes`）Prompt |
| `services/tree_output.rs` | `TreeNodeOutputProcessor`：单行化、去编号/符号、拒绝代码/URL/HTML、长度截断、与上下文去重、`<MDGO_SEP>` 切分、候选数截断 |

### 6.2 DTO 与命令

（同 0.1 版；`surface/mode` 为枚举化字符串，`tree_revision: u64`，`node_path/siblings/children: Vec<String>`，`note: Option<String>`）

- `complete_tree_node(state, request) -> Result<TreeNodeCompletionResponse, String>`
- `cancel_tree_node_completion(state, request_id) -> Result<(), String>`

### 6.3 复用 `InlineCompletionState`（组合 + 开闭原则）

- **不修改** `complete_markdown_inline` 流程与既有计数语义；
- 复用其 `register/finish/cancel`（per-editor 抢占）——`editorId` 使用 `mm:<path>` / `opml:<path>`，与 Markdown 的 `ed-*` 天然隔离；
- 新增 additive API：

```rust
impl InlineCompletionState {
    /// 兼容旧调用：等价 record_event_with_surface(event, "markdown")
    pub fn record_event(&self, event: &CompletionEventDto) { self.record_event_with_surface(event, "markdown") }
    /// 新调用：按 surface 分桶
    pub fn record_event_with_surface(&self, event: &CompletionEventDto, surface: &str) { /* 原逻辑 + surface 桶 */ }
}
```

- `CompletionStatsSnapshot` **追加** `by_surface`（`#[serde(default)]`），旧字段不变；`markdown_completion_stats` 命令保持原样（设置页不回归）。

### 6.4 Prompt 策略

- `node_text`：单行续写、≤ N 字、不重复已输入、不重复父/兄/子、不编造；
- `child_nodes`：N 个候选、`<MDGO_SEP>` 分隔、不重复已有节点、同层同粒度、无 Markdown/编号/代码/链接；
- 长度映射复用内联建议：`short/medium/long → max_tokens 96/256/512`，节点字符上限 20/30/50；
- 温度 0.4、单次尝试（不自动重试，沿用内联建议策略）。

### 6.5 输出清洗（纯函数，独立单测）

1. `trim` + 单行化（`\r?\n` → 空格）；
2. 去前缀：`^\s*(\d+[.)、]\s*|[-*+]\s+|#{1,6}\s+)`；
3. 去 Markdown 行内符号（`\`、`**`、`*`、`~~`、`[]()`、`<>`）；
4. 拒绝：三重反引号代码围栏、`http(s)://`、`<img/<script`、控制字符 → 丢弃该候选；
5. 长度截断（优先句读边界）；
6. 去重：与 `node_text` 尾部重叠（≤120 字）剥除；与父链/兄弟/子节点标题相同或高相似 → 丢弃；
7. `child_nodes`：按 `<MDGO_SEP>` 切分，逐条清洗、去重、按 `candidate_count` 截断；全空 → `Ok(candidates: [])`（前端视为无建议，不报错）。

### 6.6 遥测与数据库迁移

- `CompletionEventDto` 追加 `surface/mode`（`#[serde(default)]` 兼容旧调用）；
- `inline_suggest_events` 迁移（幂等）：`PRAGMA table_info` 检查后 `ALTER TABLE ... ADD COLUMN surface TEXT NOT NULL DEFAULT 'markdown'`、`mode TEXT`；新增 `idx_inline_suggest_events_surface(surface, day)`；旧数据按 `markdown` 兼容；
- `InlineSuggestStore::stats` 增加 `by_surface` 聚合（各 surface 的总量/接受率/P50/P90/日序列）；
- 大屏：**新增独立卡片**「节点补全统计」（`kb-node-*` + `renderNodeCompletionStats`），不改现有 `kb-inline-*` 卡片与 `renderInlineSuggestStats`。

### 6.7 错误分类与降级

`INVALID | LLM_NOT_CONFIGURED | TIMEOUT | CANCELLED | LLM_CALL | INTERNAL`；前端仅区分"无建议 / 服务不可用 / 配置未完成"；`CANCELLED/TIMEOUT` 静默；日志与埋点不含正文。

---

## 7. 状态机（含自动触发）

```text
Idle
  ├─ 选中稳定/编辑停顿 → Evaluating(AutoTriggerPolicy)
  ├─ Alt+\            → Requesting（manual）
  └─ 不满足           → Idle

Evaluating
  ├─ 允许 → Debouncing(剩余延迟) → Requesting
  └─ 不允许 → Idle（记录抑制原因）

Requesting
  ├─ 有效响应且快照一致 → Suggesting
  ├─ 输入/选中/交互/视图变化 → Cancelled → Idle
  └─ 错误/超时/空结果 → Idle

Suggesting
  ├─ Tab/Enter → Accepted（文本：写入 textarea；子节点：插入并进入编辑）→ Idle
  ├─ Esc → Dismissed（记录 dismissedByNode）→ Idle
  ├─ ↑↓ → 切换候选（保持 Suggesting）
  └─ 输入/选中/销毁 → Dismissed/Disposed → Idle
```

状态以 `surface + documentId + editorId` 隔离；每个编辑器同时最多一个 Requesting/Suggesting。

---

## 8. 业务闭环校验

| 环节 | 校验/清理点 |
|---|---|
| 触发 | 设置启用、可编辑、非交互中、冷却/抑制、无在途 |
| 请求 | 上下文预算、`requestId`、`treeRevision`、`nodeId`、`nodeText` 快照 |
| 响应 | `requestId/documentId/treeRevision/nodeId` 一致；`nodeText` 未变；否则丢弃并计 `expired` |
| 展示 | 节点仍在选中/编辑、视图未切换；灰字/浮层挂载成功（失败降级） |
| 接受 | 文本：textarea 存在且光标有效；子节点：模型仍可写、父节点存在；成功后 `treeRevision++` |
| 插入 | 新节点方向/层级正确；选中并进入编辑；`_serializeTree`/`node_tree` 可序列化 |
| 保存 | 既有 `Ctrl/Cmd+S` 路径可用；导出 OPML/图片回归 |
| 失败 | 错误分类静默降级；不修改模型、不阻塞编辑 |
| 销毁 | `detach` 取消请求、移除监听/浮层、恢复包装方法、清缓存 |

> 任一环节失败都必须回到 Idle，且不残留 UI/监听/在途请求。

---

## 9. 零回归保障

### 9.1 实现约束（红线）

- 不修改 `TreeShortcuts.match` 与既有 `switch` 分支；
- 不修改 jsMind 初始化 options；
- `_addChild` 只追加可选参数（默认行为不变）；
- 包装 `jm.*` 与 `OPMLHandle.*` 时保存原引用，`detach` 恢复（可重复 attach/detach）；
- 不修改 `inline-suggest.js` 与 Markdown 内联建议任何逻辑；
- 新增脚本仅按顺序加载，不改动既有脚本执行顺序；
- Rust 侧仅新增文件 + additive API + 幂等 DB 迁移；`complete_markdown_inline` 流程与计数不变。

### 9.2 回归测试矩阵

| 类别 | 用例 |
|---|---|
| 快捷键（无建议） | Tab=加子节点、Shift+Tab=插入父、Enter=加同级、Shift+Enter=备注、Esc=取消编辑、Backspace 删除、Ctrl+D 复制、Ctrl+. 展开、Alt+颜色、Ctrl+Shift+↑↓ 移动 |
| 编辑提交 | 双击进入编辑、Enter 提交、Esc 取消、空新建节点 Esc 撤销、blur 保存、图片粘贴 |
| 画布交互 | 拖拽节点、平移画布、滚轮缩放、右键菜单、双击空白 |
| 视图与文件 | mm ⇄ opml 互转数据一致、只读视图不触发、切换文件/目录、`_viewCache` 缓存命中 |
| 保存/导出 | Ctrl/Cmd+S、导出图片、导出 OPML、另存 .mm |
| 既有 AI | Markdown 内联建议（Tab/Esc/手动 `Alt+\`）不受影响；`docQaQuick` 不变 |
| 统计 | 旧数据（surface 缺省）可读；设置页统计字段不回归；大屏旧卡片不变 |

---

## 10. 与现有功能边界

| 功能 | 关系 |
|---|---|
| Markdown 内联建议 | 共用模型/设置/`Alt+\`；代码与状态隔离（surface 维度） |
| `docQaQuick` | 文档级生成，与节点补全互补，不整合 |
| `viewMarkdownAsMindmap` | 只读，禁用 |
| `.mm` 在 OPML 视图 | 只读，禁用 |
| 视图互转 | 切换前 detach，转换不触发补全 |
| 保存/导出 | 复用既有路径，不新增保存逻辑 |

---

## 11. 性能、隐私与成本

- 上下文 ≤ 2000 字符；不发送整树/图片；父链/兄弟/子节点/备注截断；
- 去抖 400ms、自动子节点 600ms 稳定 + 20s 冷却、并发 1、候选 ≤3、缓存 100 条/60s；
- 不做自动重试；接受后抑制 1s；
- 日志/埋点仅元数据（长度、时延、surface/mode、错误类别）。

---

## 12. 测试方案

### 12.1 单测

- `context.js`：预算裁剪、深树截断、空树、语言检测；
- `auto-trigger.js`：冷却、Esc 抑制、编辑态、只读、交互中、无子节点、跨节点隔离；
- `controller.js`：状态迁移、版本校验、并发 1、取消、接受后抑制；
- `tree_output.rs`：清洗规则全集、去重、截断、候选切分、边界（emoji/中文标点/多行）；
- `tree_prompt.rs`：两种模式包含必要字段、无正文泄漏；
- `InlineCompletionState`：`record_event_with_surface` 与旧 `record_event` 兼容（现有 20 测试全绿 + 新增 surface 单测）；
- `InlineSuggestStore`：surface 迁移幂等、按 surface 聚合。

### 12.2 UI 冒烟（无头浏览器）

1. jsMind 编辑 → 灰字 → Tab 写入（未提交）→ Enter 提交 → `node_tree` 断言；
2. jsMind 选中无子节点节点 → 自动出现候选 → Tab 插入并进入编辑 → 结构断言；
3. 大纲同上 → `_serializeTree()` 断言；
4. 有建议时 Tab/Enter/Esc 接管；无建议时回归（9.2）；
5. 只读/备注弹窗/拖拽/平移期间不触发；
6. 视图切换/文件切换后旧建议不出现，无未捕获异常；
7. 快速连续编辑/切换节点无重复请求、无控制台 `Canceled`/类型错误。

### 12.3 手工验收

中文/英文/混排、≥5 层深树、含备注/图片/markdown 节点的树；`.mm`/`.opml` 打开/编辑/保存/导出/互转；模型断开/超时/返回代码块。

---

## 13. 分阶段实施

| 阶段 | 内容 | 估算 |
|---|---|---|
| P0-1 | 前端 `tree-completion/` 基础（ports/context/auto-trigger/cache/telemetry/controller）+ Rust 命令/服务/Prompt/清洗 + 单测 | 2～3 人日 |
| P0-2 | jsMind 适配器（灰字/自动触发/候选浮层/接受插入/进入编辑） | 2～3 人日 |
| P0-3 | OPML 适配器（灰字/幽灵行/扩展 `_addChild`） | 1.5～2 人日 |
| P0-4 | 设置（并入现有区块）、统计入库与独立大屏卡片、回归矩阵 | 2 人日 |
| P1 | 多候选/↑↓、同级补全、长度语言风格、临时暂停、撤销评估、卡片完善 | 3～4 人日 |

---

## 14. 风险与备选

| 风险 | 对策 |
|---|---|
| 灰字定位不准 | 镜像测量 + 降级候选条 |
| 自动触发打扰 | 600ms 稳定 + 无子节点/20s 冷却 + Esc 抑制 + 单独开关 |
| 浮层漂移 | 双路定位（DOM rect/画布坐标）+ rAF 重算 |
| 包装方法污染 | 保存原引用、detach 恢复、契约用例 |
| 旧数据迁移失败 | 幂等 `PRAGMA table_info` + 默认值；失败仅告警不阻塞 |
| 共享 `Alt+\` 双触发 | 按焦点 surface 分发；Monaco 动作自带 `editorTextFocus` |
| 无撤销误接受 | V1.0 删除兜底；V1.1 评估单步撤销 |

---

## 15. 关键代码索引

| 位置 | 说明 |
|---|---|
| `main.html:8322` | `TreeShortcuts`（既有快捷键，不得改） |
| `main.html:8037` / `:8101` | `jsMindCreate` / `new jsMind`（options 不得改） |
| `main.html:8510` | `JsMindHandle` |
| `main.html:8584` / `:8704` / `:8748` | 自定义编辑 / 提交 / `update_node` 重写 |
| `main.html:8840` / `:9967` | 两个 `handleGlobalKeydown`（补全路由插入点） |
| `main.html:8973` / `:8985` / `:9026` | 添加子/同级/插入父 |
| `main.html:9387` | `OPMLHandle` |
| `main.html:9565` / `:9639` / `:9744` / `:9776` | 大纲编辑 / 提交 / 添加子/同级 |
| `main.html:10188` / `:10167` | `_serializeTree` / `save` |
| `main.html:7893` / `:7922` / `:3982` | 视图切换 / `_viewCache` |
| `main.html:6006` / `:6032` | `destroyJsMind` / `destroyOPML`（detach） |
| `main.html:11567` | `viewMarkdownAsMindmap`（只读禁用） |
| `main.html:32713` | `openSetting`（并入节点补全子分区） |
| `main.html:2921` | 现有「AI 内联建议」卡片（新卡片独立，不改此卡片） |
| `css_js/modules/editor/inline-suggest.js` | 可复用的设计模式（不修改） |
| `commands/inline_completion.rs:203/374/409/672/703` | 注册表 / Prompt / 清洗 / 命令（复用以新增 API 为主） |
| `services/inline_suggest.rs` | 统计表与聚合（surface/mode 迁移） |

---

## 16. 评审确认与剩余待确认

**已确认（2026-12-03）**：子节点自动触发；接受后自动选中并进入编辑；V1.0 不提供单步撤销；大屏独立卡片；设置并入现有「AI 内联建议」区块；`Alt+\` 共用。

**剩余待确认（建议默认）**：

1. 子节点候选默认 2（1～3 可配）；
2. 自动触发稳定 600ms、冷却 20s、Esc 后会话内抑制；
3. 根节点是否参与自动子节点触发（建议参与，沿用冷却）；
4. 大屏新卡片默认展示范围（建议「思维导图 + 大纲」，可选「全部」）；
5. `completion_llm.rs` 纯工厂抽取是否接受（备选：新服务内保留私有等价实现，零改动）。

---

## 17. V1.0 实施记录与评审结论（2026-12-03）

### 17.1 实际交付

| 端 | 文件 | 说明 |
|---|---|---|
| 前端 | `css_js/modules/editor/tree-completion/ports.js` | 端口常量/契约 |
| 前端 | `context.js` / `auto-trigger.js` / `cache.js` / `telemetry.js` | 纯逻辑（Node 可测） |
| 前端 | `ghost-text.js` / `ghost-nodes.js` | 灰字镜像层 / 幽灵子节点与幽灵行 |
| 前端 | `adapters/mindmap.js` / `adapters/outline.js` | 两个编辑器端口实现与 `treeRevision` 包装 |
| 前端 | `controller.js` / `index.js` | 状态机/请求治理；组装/生命周期/键盘路由 |
| 前端 | `css_js/modules/tree-completion.css` | 灰字、候选、统计卡片样式 |
| 前端 | `main.html` | 脚本/CSS 引入、挂载/卸载、快捷键路由、设置子分区、独立统计卡片 |
| 后端 | `commands/tree_completion.rs` | IPC DTO 与 2 个命令 |
| 后端 | `services/tree_completion.rs` / `tree_prompt.rs` / `tree_output.rs` | 编排 / Prompt / 输出清洗（纯函数） |
| 后端 | `commands/inline_completion.rs`、`services/inline_suggest.rs`、`lib.rs` 等 | surface 埋点、bySurface 聚合、幂等迁移、命令注册 |
| 测试 | `tests/tree-completion.test.mjs` | 18 个前端纯逻辑单测 |

### 17.2 与设计文档的偏差（均有理由）

1. **未抽取 `completion_llm.rs`**：在 `services/tree_completion.rs` 保留与内联建议等价的 10 行私有工厂；避免改动已上线的 `complete_markdown_inline` 热路径（20 个既有单测保护）。技术方案 §4.1 已将该抽取列为可选。
2. **统计顶层字段只统计 markdown**：为避免改变既有大屏「AI 内联建议」卡片语义；mindmap/outline 只进入 `bySurface`，大屏新增独立卡片展示。
3. **设置并入**「AI 内联建议」区块作为子分区；`setting.json` 新增 `treeCompletion` 字段；暂停为会话级（不落盘）。
4. **灰字实现**：`z-index:1001` 覆盖 jsMind 自定义 textarea（其 `z-index:1000` 且背景不透明）；测量失败降级为候选条。

### 17.3 Code Review 发现并修复的问题

| # | 问题 | 影响 | 修复 |
|---|---|---|---|
| 1 | 灰字层 `z-index:3` 低于 textarea 的 1000，且 textarea 背景不透明 | 灰字在思维导图中不可见 | `z-index:1001` + 无头冒烟断言可见性 |
| 2 | 接受建议时程序化 `input` 事件被当作"用户继续输入" | 误报 rejected、接受后仍可能重复请求 | 控制器 `_applying` 保护 |
| 3 | 缓存 key 未包含 `documentId` | 切换文件可能命中旧内容 | key 加入 documentId |
| 4 | 接受后 1s 抑制误用于"打字触发" | 接受后立即继续输入不出现建议 | 仅在自动子节点策略中使用冷却，不阻断输入触发 |
| 5 | 大纲 AI 节点 `_editingNewNodeId` 被标记 | Esc 取消后 DOM 显示空白（模型仍有标题） | 带初始标题时不标记新建态；冒烟覆盖 |
| 6 | Rust Prompt 未使用 `language/style_preference` | 设置项无效 | 两种 Prompt 增加语言/风格行 + 单测 |
| 7 | Rust 输出把制表符当控制字符拒绝 | 缩进输出的候选被误杀 | 单行化时 `\t` 归一为空格 |
| 8 | 分隔行要求严格行首，缩进分隔符不切分 | 多候选退化为一条 | `^\s*<MDGO_SEP>\s*$` |
| 9 | 校验缺少 `node_id` 非空 | 非法请求可进入生成 | 增加校验 + 单测 |
| 10 | 适配器 `begin_edit` 的 50ms 定时器未判 disposed | 销毁后仍尝试编辑 | 定时器内检查 `_disposed` |
| 11 | 新建空节点进入编辑后未输入不触发续写（仅 input 事件驱动） | 用户需先敲一个字才出建议，违背 PRD「新建空节点停顿即建议」 | 新增 `onEditingStart`（仅空文本节点）；包装 `begin_edit`/`_startEdit` 在编辑态建立后触发；双击编辑以编辑节点为上下文 |
| 12 | 大纲候选沿用真实节点样式（15px/600/危险色） | 候选字号过大、加粗且刺眼 | 拆出 `.tree-ghost-node-text`（13px / 400 / 次要色），幽灵行 head-row 改 flex 对齐 |
| 13 | 候选序号圆圈内数字未精确居中 | 两个编辑器中均视觉偏移 | 序号 `line-height:16px` + Arial + 去 `margin-top` + flex 居中，截图实测偏差 <0.3px |
| 14 | 思维导图/大纲未保存修改切页无确认提示 | 直接切换导致数据丢失 | 适配器内容指纹基线 + `_confirmTreeUnsaved` 接入 `toggleFile`/新建入口；保存成功清脏；视图缓存携带脏标记 |
| 15 | 大纲接受子节点候选后模型有节点但 DOM 未渲染、图标变三角 | 用户看不到子节点 | 幽灵行改用独立 `.tree-ghost-host`（不再复用 `.mindmap-children`）；接受时先清 UI，再由适配器直接改模型 + `_rebuildDOM` 后选中/进入编辑 |
| 16 | 新建空节点进入编辑偶发不触发自动续写（begin_edit 通知竞态） | 空白编辑器无建议 | 增加 `focusin` 与"选中后编辑态观察"两条兜底触发路径；`onEditingStart` 仍只对空文本生效 |
| 17 | 新建文档的默认根节点（思维导图 / 大纲笔记）也会触发建议 | 占位根节点产生无意义 AI 请求 | `context.build` 对根节点默认标题直接返回 null；改名后恢复；非根同名节点不受影响 |
| 18 | Dashboard 左上角 GitHub 链接在 Tauri 内点击无反应 | 无法在系统浏览器打开项目主页 | 链接改为调用 `open_url` 命令（系统默认浏览器），浏览器环境回退 `window.open` |
| 19 | 树视图点右上角「编辑」进入源码模式直接销毁树，未保存修改丢失 | 数据丢失 | `enterEditMode` / `previewFile` 入口接入 `_confirmTreeUnsaved`，与切换页面一致先确认保存 |

### 17.4 验证结果

- `node --test tests/tree-completion.test.mjs`：18 passed；
- `cargo test --lib tree`：25 passed；`cargo test --lib inline`：35 passed；`cargo check`：0 error / 0 warning；
- `npm run build`（tauri）：成功，`dist` 含 11 个新 JS + 1 个 CSS；
- 无头浏览器冒烟（36 步，全绿）：手动/自动子节点、接受后进入编辑、Tab/Enter/Esc/↑↓、只读禁用、Esc 抑制、大纲序列化、视图销毁清理、既有快捷键（Tab 加子节点 / Enter 加同级 / Esc 取消 / 双击编辑 / 右键菜单）、设置渲染与保存、独立统计卡片空态/有数据。

### 17.5 已知限制与后续

- V1.0 无树级撤销（按 PRD 决策）；可手动删除节点；
- 有子节点的节点首次被选中时，自动子节点会触发一次（冷却模型），如反馈打扰可收紧为"仅无子节点自动触发"；
- 建议展示期间若外部逻辑整体重建 OPML DOM，幽灵行可能消失，但接受仍作用于正确节点；
- `bySurface` 日序列未按日期范围过滤（历史极大数据量时建议增加 60 天窗口条件）；
- 统计卡片按 surface 拆分展示，Markdown 旧卡片语义保持不变。