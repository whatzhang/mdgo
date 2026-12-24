# Dashboard 快捷面板技术实现方案

> 状态：**已实施 v1.0（D1–D8 已确认；2026-12-15 完成实现与自审，真实桌面端人工验收待执行）**
> 制定日期：2026-12-15
> 视觉与交互基准：[`demo.html`](../demo.html)（可通过 `?preset=normal|empty|unconfigured|error|progress|mixed` 查看状态）
> 适用范围：Dashboard（`#dashboard-container`）按钮栏下方左侧卡片 `#dashboard-info-left`
> 实现与 Review 记录：[`Dashboard快捷面板实现与Review记录.md`](./Dashboard快捷面板实现与Review记录.md)
>
> 已确认决策摘要：后端汇总一次返回 + 后端并行采集与短 TTL 缓存（D1）；全局搜索记录按库隔离存 localStorage 并记录时间戳（D2）；最近新增按最后修改时间（D3）；六类文件严格映射 + 看板内容识别（D4）；最近邮件取收件箱（D5）；Agent/Chat 未配置以模型配置为准、有历史优先（D6）；允许补充后端持久化错误/运行态（D7）；异常状态卡按类型直接重试或跳转（D8）。

---

## 1. 背景与目标

Dashboard 按钮栏下方现有两个并排的空白卡片（`#dashboard-info-left` / `#dashboard-info-right`）。本次只实现左卡片：

- 快捷操作：VPN 连接状态与开关；
- 服务状态：知识库索引、云同步、GitHub Star；
- 最近新增：图表 / 白板 / 画板 / 思维导图 / 大纲 / 笔记看板六类文件，各取最新一条；
- 最近记录：Git 最新提交、全局搜索最近查询、最近一封邮件、最近一次 Agent 对话、最近一次 Chat 对话。

正常态视觉以 `demo.html` 定稿为准：左卡片内没有标题头，直接从「快捷操作」开始；四张状态卡一行；整体沿用系统白卡片、圆角、阴影、`--color-*`/`--t-*` 设计令牌与整数 px 字号。

### 1.1 非目标

- 不改右侧空卡片（`#dashboard-info-right`）的结构与布局；
- 不重做 Dashboard 现有统计卡、热力图、监控面板与按钮栏；
- 不在本面板内新增完整的同步/索引/对话页面，只做状态展示、跳转与异常重试（VPN 开关属于快捷动作，VPN 卡片主体进入 VPN 页面）；
- 不在浏览器 Web 预览模式提供完整功能；以 Tauri 桌面端为准。

---

## 2. 数据作用域

面板同时展示“当前知识库数据”和“应用级数据”，需在实现和测试中明确区分，切库时不能串数据。

| 模块 | 作用域 | 当前存储/来源 |
|---|---|---|
| VPN | 应用级 | `VpnManager` 内存状态 |
| 邮件 | 应用级（单账号） | 应用级邮件 SQLite（账号/文件夹/邮件缓存） |
| 全局搜索最近记录 | 当前知识库（D2） | `localStorage` 按规范化的库路径分 key，记录补时间戳 |
| 知识库索引 | 当前知识库 | `{kb}/.mdgo` 索引与元数据 |
| 云同步 | 当前知识库 | `{kb}/.mdgo/mdgo.db` 的 `sync_*` 表（刚完成按库隔离） |
| GitHub Star | 当前知识库数据 + 应用级 Token | `{kb}/.mdgo/mdgo.db` 的 `github_stars` / `githubstars_meta`；Token 在系统钥匙串 |
| Git 最新提交 | 当前知识库目录所属 Git 仓库 | 仓库 `.git`，通过 Git 只读服务读取 |
| 最近新增文件 | 当前知识库 | 聚合服务后台扫描当前知识库（忽略规则与 Dashboard 扫描一致） |
| Agent/Chat 最近对话 | 当前知识库 | `{kb}/.mdgo/mdgo.db` 的 `chat_sessions` |

> D2 已确认：全局搜索最近记录按库隔离，作用域与 `chat_sessions` 一致，均为当前知识库。

---

## 3. 组件与前端集成

### 3.1 新增/修改文件（已定）

| 文件 | 作用 |
|---|---|
| `css_js/modules/dashboard-quick-panel.js` | 调用聚合命令、合并全局搜索记录、渲染、交互、事件监听；暴露 `window.DashboardQuickPanel` |
| `css_js/modules/dashboard-quick-panel.css` | 面板样式（从 `demo.html` 抽离，沿用 `qp-*` 类名）；仅作用于面板根节点 |
| `tauri/src-tauri/src/commands/dashboard.rs` | 新增 Tauri 命令门面 `dashboard_quick_overview` |
| `tauri/src-tauri/src/services/dashboard.rs` | 聚合 DTO、并发采集、状态推导、短 TTL 缓存（纯逻辑可单测） |

修改文件：

- `main.html`：
  - 在模块 CSS 引入区加入 `dashboard-quick-panel.css`；
  - 在 `dashboard-charts.js` 之前引入 `dashboard-quick-panel.js`；
  - 将左侧卡片挂载点改为 `<div class="chart-card qp-panel" id="dashboard-info-left">`，模块直接向其中渲染三个 section；`.qp-panel` 自带 `12px 14px 10px` 内边距；右侧卡片 DOM 保持原样；
  - 在 `toggleDashboardView()` 中先调用 `DashboardQuickPanel.prepare()` 挂载骨架屏，再执行 Dashboard 扫描；
  - 在 `cleanupDashboardData()` 中调用面板销毁/解绑（与已有 Dashboard 清理同级）；
  - 在 `setCurrentRootPath()` 切库时，若 Dashboard 可见则立即让快捷面板按新库重载，避免清理后停在空白/旧数据。
- `css_js/modules/dashboard-charts.js`：
  - `renderDashboardLight(data, opts?)` 的 `Promise.all` 中调用 `window.DashboardQuickPanel?.render({ force: opts.quickPanelForce })`；保证每次渲染 Dashboard（包括首次扫描、返回 Dashboard、强制刷新）都会刷新面板；
  - 若模块未加载，静默跳过，不影响 Dashboard 现有渲染。
- `css_js/modules/global-search.js`：最近搜索改为按库存储并补时间戳；暴露 `recent()` 与带 query 的打开接口（D2）。
- 后端既有模块：按 §7 补充聚合所需读取方法、D7 持久化字段与事件；新命令在 `lib.rs` 注册。

### 3.2 模块接口

```js
window.DashboardQuickPanel = {
  version: '1.0.0',
  prepare(),          // Dashboard 扫描前先挂载骨架屏（不发请求）
  render(opts),       // 由 renderDashboardLight 调用；opts 可含 force
  refresh(opts),      // 仅重新拉取聚合快照（Dashboard 可见时使用；opts.force 绕过缓存）
  destroy(),          // 解绑事件、取消请求、清空挂载点（cleanupDashboardData 调用）
  isMounted()
};
```

内部实现要求：

- `render/refresh` 只发起 **一次** `dashboard_quick_overview(dirPath, force_refresh?)` IPC；后端负责并行采集与缓存；前端再把当前库的 `localStorage` 全局搜索最近记录合并到快照上；
- 使用请求序号（generation/seq）防止切库或重复刷新时旧响应覆盖新结果；
- 后端每个数据源独立收集，单模块失败在对应 section 的 `error` 字段/状态中返回，不影响其它卡片；整个聚合命令失败时，前端保留上次有效快照或展示整面板异常提示；
- 进入新知识库或 `currentRootPath` 变化时先清空旧数据/停止旧请求，再按新路径加载；
- 模块内所有来自文件系统、邮件、Git、对话标题、搜索词的文本必须先做 HTML 转义或使用 `textContent`；不得把原始字符串直接拼入 `innerHTML`。

### 3.3 视觉状态映射

沿用 demo 的四档语义（不新增颜色）：

| 语义 | 状态点/文字 | 适用 |
|---|---|---|
| 正常 `ok` | 绿色点、正常图标 | 已连接 / 已就绪 / 已同步 / 正常邮件与对话 |
| 中性 `muted` | 灰点、低饱和图标 | 未配置、未同步、未索引、无记录、无 Git、无对话、未连接 |
| 进行中 `warn` | 琥珀点（呼吸动画）、浅琥珀底 | 连接中、索引中/整理中、同步中 |
| 异常 `error` | 红点、红图标/标题、浅红底 | 连接失败、索引失败、同步失败、读取失败、仓库错误 |

空态与部分空态：

- 整个「最近新增」为空：显示 demo 中的整块空态提示，并隐藏“每类最新一条”提示；
- 只有部分类型存在：只渲染已有类型，隐藏缺失类型卡片；
- 记录类为空：保留对应行位，显示中性空态文案（不改变网格结构）。

> 实现说明：`prepare()` 在 Dashboard 扫描前先挂载轻量骨架屏；数据到达后由 `render()` 一次性替换。刷新失败时若已有快照则保留旧快照，只有首次加载失败才展示整面板错误与重试按钮。

---

## 4. 各模块数据来源与状态推导

> D1 已定：除“全局搜索最近记录”（前端 localStorage，D2）外，以下数据均由后端 `dashboard_quick_overview` 一次聚合返回。前端只负责状态展示、搜索记录合并、交互动作与事件响应；下方“现有 API”是聚合服务内部的数据来源。

### 4.1 VPN

**现有 API / 事件**

- `commands/vpn.rs`：`vpn_state()`、`vpn_connect()`、`vpn_disconnect()`
- `core/vpn/types.rs::VpnState`：`connection.state`（disconnected / connecting / connected / degraded）、`core.state`、`system_proxy.state`、`intent`、`connected_at`
- 事件：`vpn://state`（全局；页面当前可监听）
- 当前节点与延迟：`vpn_proxies()`（会访问 mihomo 并对托盘同步节点；仅在已连接且需要展示节点时调用，失败则降级）

**状态推导**

| 条件 | 展示 | 点击/交互 |
|---|---|---|
| `connection.state=connected` | 已连接；meta 显示当前节点（可选）+ 延迟；ok | 开关断开；点击卡片/开关切换 |
| `connection.state=degraded` | 已连接（降级）；warn | 同上 |
| `connection.state=connecting` 或操作进行中 | 连接中；warn；开关 disabled | 不重复触发 |
| `core.state=error` 或 `system_proxy.state=error` | 连接失败；error | 再次点击重连（或跳 VPN 页，见 D8） |
| 其它（disconnected/stopped/disabled） | 未连接；muted | 连接 |

**实现**

- 聚合服务读取 `vpn_state`；已连接时并行尝试 `vpn_proxies` 获取当前节点/延迟，失败则退化为仅显示“已连接”；
- 前端监听 `vpn://state`，经约 120ms 节流后触发一次聚合刷新（状态实时读取、重数据走缓存）；不直接用事件 payload 重绘，避免前端映射与后端状态字段漂移；
- 开关：调用 `vpn_connect` / `vpn_disconnect`，调用期间显示 busy 状态并禁用重复点击；完成后以返回值 + `vpn_state` 回读确认，失败 toast 并把状态映射为 error；
- 节点/延迟在聚合服务内做短 TTL 缓存（见 §7.3）；无强制后端缺口。

### 4.2 知识库索引

**现有 API**

- `commands/knowledge.rs::kb_status(dir_path) -> KbStatus`
  - 字段：`file_count`、`chunk_count`、`vector_count`、`indexed_at`（**毫秒**）、`status`（`indexed`/`unknown`）、`stale`、`stale_kinds`、`building`、`maintaining`
- `kb-index`/`kb_index_unindexed`/`kb_reindex_kinds` 为写入口（面板本身只读状态；是否提供一键重试见 D8）
- 事件：改造前 `kb-progress` payload 只有 `{ percent, message }`；D7 已补 `dir_path`（`commands/knowledge.rs` 三处 emit，向后兼容）

**状态推导（优先级从高到低）**

| 条件 | 展示 | 说明 |
|---|---|---|
| `kb_status` 调用失败，或存在持久化的最近失败记录（D7 已确认新增） | 索引失败；error | 失败原因放 tooltip/模块页 |
| `building === true` | 索引中；warn；可用 `kb-progress` 更新百分比/文案 | 首次索引或重建期间 |
| `maintaining === true` | 整理中；warn（或显示“已就绪 · 整理中”） | 索引已可检索，仅后台整理；不要误报为未索引 |
| `stale === true` 且非 building | 索引过期 / 需重建；warn | 例如分块参数或转换器版本变更 |
| `status !== indexed` 或 `indexed_at === 0`（且非 building） | 未索引；muted | 从未建立索引 |
| 其它 | 已就绪；ok；meta 为相对时间 | tooltip 展示文件数/分块数/向量数 |

**点击**（D8 已定）：`error` 态点击触发重建（复用知识库页相同入口与当前黑名单）；其它状态点击打开知识库页（`toggleFile('knowledge')`）。

**缺口/改造点（已定）**

- `kb-progress` 补 `dir_path`，面板只消费当前库事件；
- 索引失败持久化（D7 允许）：在 `IndexMeta` 中增加 `last_error` / `last_error_at` / `last_attempt_at`（字段加 `#[serde(default)]` 兼容旧库），由 `kb_index` / `kb_index_unindexed` / `kb_reindex_kinds` 的成功失败路径写入并在成功时清错；聚合服务读取这些字段输出 `error` 状态与最近失败时间；
- watcher 后台增量索引失败不强制进入“索引失败”态（保留日志），如后续需要可复用同一错误字段。

### 4.3 云同步

**现有 API / 事件**

- `commands/sync.rs::sync_get_state(dir_path) -> SyncSnapshot`
  - 字段：`dir_path`、`task`、`status`、`message`、`progress`、`history`、`last_sync_at`、`files_synced`、`authorized`
- 事件：`sync://state`（带 `dir_path`）；`sync://progress`（payload 为 `{ dir_path, progress }`）
- 数据已按知识库存储于 `{kb}/.mdgo/mdgo.db`

**状态推导**

| 条件 | 展示 | 点击 |
|---|---|---|
| `task == null` | 未配置；muted；meta「点击配置」 | 打开云同步页（显示配置入口） |
| 任务存在但 `task.root_path` 与当前库不一致 | 需重新绑定；warn | 打开云同步页处理 |
| `authorized === false` | 待授权（或待填写凭据）；warn | 打开云同步页 |
| `status === running/cancelling` | 同步中；warn；可显示 progress 百分比/当前文件 | 打开云同步页；不重复启动 |
| `task.paused === true` 或 status paused | 已暂停；muted/warn | 打开云同步页 |
| `status === error`（最近同步失败） | 同步失败；error | 打开云同步页；是否直接重试由 D8 决定 |
| `last_sync_at === 0` 且无历史（或历史全空） | 未同步；muted；meta「尚未同步」 | 打开云同步页 |
| 其它 | 已同步；ok；meta 为 `last_sync_at` 相对时间 | 打开云同步页 |

补充：

- 最近一次取消 / 部分失败（历史 `status=cancelled/partial`）按实际 `snapshot.status` 与历史展示为中性或告警，不伪装成正常；
- 文件名应展示 `files_synced` 仅作为 tooltip/辅助信息，保持 demo 的短 meta。

**缺口**：无强制后端缺口；已有事件满足实时更新。只需前端过滤 `dir_path`，并在切库/刷新时防止旧库 `sync://state` 覆盖。

### 4.4 GitHub Star

**现有 API**

- `commands/githubstars.rs::githubstars_token_status()`：全局钥匙串 Token 状态 `{ connected, masked }`（不走网络）
- `commands/githubstars.rs::githubstars_get_settings(dir_path)`：返回 `settings` + `last_synced_at` + `stats`
- `commands/githubstars.rs::githubstars_sync(dir_path, mode?)`：写入口
- 同步数据在 `{kb}/.mdgo/mdgo.db`，同步时间元数据 key 为 `last_synced_at`；Token 在系统钥匙串
- 改造前**没有**同步中状态事件，也没有持久化的最近一次同步错误；D7 已补充（见本条下方方案）

**状态推导**

| 条件 | 展示 |
|---|---|
| token_status 返回 `connected=false` | 未配置；muted；meta「点击配置」 |
| token 已配置且 `last_synced_at=null` | 未同步；muted |
| token 已配置且后端报告同步中（D7 新增运行态） | 同步中；warn |
| 最近一次同步失败（D7 新增持久化字段） | 同步失败；error |
| 其它 | 已同步；ok；meta 为 `last_synced_at` 相对时间 |

**点击**（D8 已定）：`error` 态点击直接重试 `githubstars_sync`；未配置时打开设置页（需给 `githubstars.js` 增加 `openSettings()` 或通过模块 API 切换 tab；当前 `githubStarsApp` 只暴露 `mount/unmount/refresh`）；其它状态打开 GitHub Star 页面（`toggleFile('githubStars')`）。

**缺口（D7 已确认补充）**

- 增加运行时 syncing 标记（按库目录）与 `githubstars://sync-state` 事件；成功/失败分别写入/清除 `last_sync_error`、`last_sync_failed_at` 元数据；
- 无直接打开设置 tab 的公开方法（小改动）。

### 4.5 Git

**现有 API**

- `commands/git.rs::git_log(dir, depth, filepath, ref_name, skip)` 返回 `Vec<CommitInfo>`；`git_parse_refs`、`git_status` 等
- 错误来自 `core/git/error.rs::GitError`，可区分 `NotARepo`、`UnbornHead`、`NotInstalled`、`Timeout`、`UnsafeRepo` 等，但现有 Tauri 命令把错误统一转成 `String`，缺少结构化错误码
- Git 页面入口：`toggleFile('gitRecords')`（`openGitPageCore`）

**结构化映射（D1 聚合服务内实现）**：由聚合服务直接调用 `GitReadService`，把 `GitError` 映射为状态（可抽成 `core/git` 或 `commands/git.rs` 内部可复用函数；如其它页面需要再注册公开 Tauri 命令）：

```text
GitQuickStatus {
  state: "ok" | "not_repo" | "unborn" | "error",
  commit: { oid, subject, author_timestamp } | null,
  branch: String | null,
  error: String | null,
}
```

提交记录取 `depth=1`；分支通过 `refs`/`status` 结果或新增方法获取；错误分类直接复用 `GitError` 枚举，不通过匹配中文错误文案判断。

**状态展示**

| 条件 | 展示 |
|---|---|
| 正常仓库有提交 | 最近提交标题（subject 截断）；meta 短 hash + 分支；时间相对时间 |
| 非 Git 仓库（NotARepo） | 未检测到 Git 仓库；muted；meta「当前目录尚未初始化 Git」 |
| 有仓库但无提交（UnbornHead） | 仓库暂无提交；muted；meta「创建首个提交后会显示在这里」 |
| 其它错误（NotInstalled/Timeout/UnsafeRepo/IO 等） | Git 仓库读取失败；error；详细原因放 tooltip，meta「查看详情」（D8：该错误进入 Git 页，不直接重试） |

**点击**：打开 Git 记录页；不直接在面板执行提交/拉取等写操作。

### 4.6 全局搜索最近记录

**现状**

- 位于 `css_js/modules/global-search.js`，`RECENT_KEY = 'mdgo_global_search_recent_v1'`，存储在 `localStorage`
- 记录结构约 `{ q: 查询词, n: 结果数 }`，**没有时间戳**；最后一条按时间倒序排在最前（`rememberQuery`）
- 当前 key 是全局的，未按知识库隔离
- `window.mdgoSearch.open()` 只打开页面，不接受预填查询词；宿主桥 `showSearchView` 也未带 query

**面板展示**

- 正常：查询词（截断）、meta「全局搜索 · N 条结果」、时间
- 无记录：暂无搜索记录；muted；meta「在全局搜索中查找文档」
- 错误：仅在 `localStorage` 读取异常时显示读取失败（低频）

**点击**：打开全局搜索并预填/执行该查询；需为 `window.mdgoSearch.open` 或宿主桥增加可选 query 参数（`open(query)` / `openSearchView(query)`），并在模块内把 query 写入输入框并触发检索。

**实现（D2 已定）**

- 存储：`localStorage`，按规范化当前库路径分 key；记录结构扩展为 `{ q, n, t }`（`t` 为毫秒时间戳）；
- 旧全局 key（`mdgo_global_search_recent_v1`）保留但不自动导入新库 key，避免跨库污染；
- `rememberQuery` 写入 `t`；`global-search.js` 暴露 `recent()`（返回当前库记录）并扩展 `open(query)` 以预填/执行查询；面板通过该 API 读取/打开，不重复实现 key 规则；
- 无记录时显示空态；缺 `t` 的旧格式记录时间留空。

### 4.7 邮件

**现状**

- 应用级单账号：`email_accounts_list()`、`email_folders(account_id)`、`email_messages(ListQuery)`
- `ListQuery` 需要 `account_id + folder_id`；传入收件箱的 `folder_id` 且 `limit=1` 即可按 `ORDER BY date DESC` 取最新一封
- 邮件模块入口：`window.MdEmail.open()`；打开指定邮件：`window.MdEmail.openMessage(messageId)`（内部 `openMessageById`）
- 邮件数据库带 `email_sync_state`，可读取 `last_error`，但“最近一封”本身以本地缓存为准

**聚合服务内部查询（D5 已定：收件箱最新一封）**：聚合服务直接复用 `EmailStore::accounts()` / `folders(account_id)` / `list_messages(limit=1)`，先定位 `role='inbox'` 文件夹再取最新一封；不新增独立前端命令。

- 无账号：返回结构化 `state='unconfigured'`
- 有账号但无匹配邮件：空
- 有邮件：返回最小 `EmailSummary`（id、subject、from、date、unread、folder_id），只取 `role='inbox'` 文件夹

**状态展示**

| 条件 | 展示 |
|---|---|
| 无账号 | 未配置邮箱；muted；meta「前往配置邮箱账号」 |
| 有账号但无邮件 | 收件箱暂无邮件；muted |
| 正常 | 主题（截断）+ 未读小圆点（未读时）；meta「发件人姓名 · 邮箱」；时间；点击打开该邮件 |
| 查询失败 | 邮件读取失败；error |

> 范围已确认：收件箱（role=inbox）最新一封；空态文案“收件箱暂无邮件”。

### 4.8 最近新增（六类创作文件）

**现有数据**

- `commands/fs.rs::scan_dir_full` 返回条目包含 `name/path/kind/size/modified/created`（Unix 秒）；
- `main.html::scanDirToIndexByLocal()` 当前把 `ctime` 直接设为 `mtime`，没有保留 `created` 字段；
- Dashboard 扫描结果通过 `_scanData.files` 提供；`getScanFileList()` 可取全量文件；
- 打开文件：`openFileFromPath(relPath)` / `openFileByPath(relPath)`（按知识库相对路径定位并打开）。

**文件类型映射（D4 已定：严格映射 + 看板内容识别）**

| 展示类型 | 文件识别 |
|---|---|
| 图表 | `.mmd`（Mermaid） |
| 白板 | `.excalidraw` |
| 画板（对应应用内“画布”） | `.canvas` |
| 思维导图 | `.mm`（FreeMind） |
| 大纲 | `.opml` |
| 笔记看板 | `.md` 且内容包含 Obsidian Kanban frontmatter：`kanban-plugin:`（判定逻辑见 `css_js/modules/kanban-view.js::isObsidianKanban`） |

> `.opml` 在应用内也可用 jsMind 打开；按已确认规则只归入「大纲」，不重复计数。

**状态**

- 正常：每类取最新一条，按 demo 的 3×2 卡片布局展示类型、图标、文件名、相对时间；点击打开对应文件；
- 部分：只显示有数据的类型；
- 全部为空：显示整块空态；
- 读取错误：该类型按空处理（或整块空态），同时可记录日志，不阻塞其它类型。

**实现（D1 聚合服务内扫描；D3 已定按修改时间）**

- 聚合服务按当前库忽略规则（忽略黑名单、`.mdgo`、回收站）扫描；`.mmd`/`.excalidraw`/`.canvas`/`.mm`/`.opml` 按扩展名归类，`.md` 读取文件头部判定 Obsidian Kanban frontmatter；
- 所有类型按 **最后修改时间（mtime）** 倒序取一条；同 mtime 用路径稳定排序；不使用 `created` 字段；
- 扫描结果与“看板内容判定”结果按 `(库路径, 文件路径, mtime, size)` 做短 TTL/进程内缓存；文件读取失败按无数据处理，不阻塞面板；
- 首次进入与 Dashboard 现有全量扫描可能重复一次 I/O；若实测有压力，可让聚合器复用 `scan_dir_full` 的扫描缓存，或保留独立短 TTL 缓存；文件系统读取必须在阻塞线程执行；
- 标注“画板”对应应用内“画布”（`.canvas`），UI 文案沿用 demo 的「画板」。

### 4.9 Agent / Chat 最近对话

**现有 API**

- `commands/chat.rs::chat_session_list(dir_path)` 返回 `ChatSession[]`；字段含 `id/title/created_at/updated_at/message_count/token_usage/type`
- 类型：`type='rag'` 为 Agent 对话，`type='regular'` 为普通 Chat 对话（见 `main.html` 的 `sessionType` 逻辑）
- 模型配置：`commands/config.rs::kb_get_llm_config() -> LlmConfigView`（含 `endpoint`、`model`、`has_key` 等）
- 打开指定会话：`window.__mdgoHost.openChatSession(sessionId)` → `toggleFile('aiChat')` + `switchChatSession(sessionId)`（内部会根据 `session.type` 切换 chatMode）

**状态推导**

| 条件 | 展示 |
|---|---|
| 模型未配置且无历史对话（D6 已定） | 未配置 Agent / 未配置对话模型；muted；meta「前往配置模型」 |
| 有符合类型且 `message_count > 0` 的会话（D6：有历史优先，即使模型当前未配置也显示最近对话） | 最近一条标题；meta「Agent · N 轮对话」/「Chat · N 轮对话」；相对时间；点击恢复会话 |
| 无会话（或全部 `message_count=0`）且模型已配置 | 暂无 Agent 对话 / 暂无 Chat 对话；muted |
| 查询失败 | 对话读取失败；error |

实现建议：

- 过滤空会话：`message_count <= 0` 的自动创建会话不视为“有对话”；
- 取最新：按 `updated_at DESC`，按类型各取一条；
- “N 轮对话”口径：使用 `chat_messages` 中 `role='user'` 的计数；在 `services/chat.rs` 增加聚合查询方法（如 `latest_sessions_for_dashboard`），一次返回两类最近会话及用户消息数，避免应用层拉全量会话；
- 模型未配置判定（D6 已定）：以 `AppState.llm_config` 的 `endpoint/model` 均非空视为已配置；`has_key` 作为附加提示，不硬判缺失（本地模型可能不需要 Key）；Agent/Chat 同规则；
- 至少存在一个 `message_count > 0` 的对应类型会话时状态为 `ok`，即使模型当前未配置；仅当无有效历史且模型未配置时为 `unconfigured`。

---

## 5. 交互与跳转矩阵（D8 已定：按类型处理，能重试就重试）

| 元素 | 点击行为 | 交互细节 |
|---|---|---|
| VPN 卡主体 / 开关 | 主体点击 → 打开 VPN 主页 `toggleFile('vpn')`；仅 VPN 开关执行连接/断开/重连 | 操作中开关禁用并展示“连接中”；主体仍可进入 VPN 页；失败进入 error，卡片 meta 为“右侧开关重连”；`vpn://state` 同步更新 |
| 知识库索引卡 | `error` → 直接重试重建；其它状态（未索引、过期、已就绪等）→ 打开知识库页 `toggleFile('knowledge')` | 重试直接调用 `kb_index` 并复用知识库页同一套 `getIndexDirBlacklist()` + `FILE_BLACKLIST`；重试立即乐观切到“索引中”；重试失败继续显示 error |
| 云同步卡 | `failed` → 直接重试 `sync_start`；`unconfigured` → 打开云同步页配置；`error`（聚合读取失败）/其它 → 打开云同步页诊断 | 事件实时更新；重试需当前任务已授权；操作中不重复触发 |
| GitHub Star 卡 | `failed` → 直接重试 `githubstars_sync`；`unconfigured` → 打开设置 tab；`error`（聚合读取失败）→ 打开 GitHub Star 页；其它 → 打开 GitHub Star 页 | 已给 `githubStarsApp` 增加 `openSettings()`；重试后依赖 D7 运行态/事件更新 |
| Git 记录行 | 打开 Git 记录页 `toggleFile('gitRecords')`；`error` 不直接重试 | 可选：尝试定位/选中最近提交（现有 `openGitPageCore(null)` 入口，不传文件） |
| 全局搜索行 | 打开全局搜索并预填/执行该查询 | 已为 `mdgoSearch.open(query)` 增加 query 参数 |
| 邮件行 | 正常 → `window.MdEmail.openMessage(id)` 直接打开邮件；`unconfigured` → `MdEmail.open()`（自动显示添加账号表单）；空态/错误 → 打开邮件页 | 邮件错误不直接重试，页面内处理 |
| Agent / Chat 行 | 正常 → `window.__mdgoHost.openChatSession(id)`；`unconfigured` → 打开 Agent/模型配置入口；空态/错误 → 打开 Agent 页 | host 内部切到 Agent 视图并恢复会话；类型由会话自身决定 |
| 最近新增卡片 | `openFileFromPath(path)` 打开对应文件 | 路径必须先转义；文件不存在时由宿主提示 |
| 「全部记录」/ 其它链接 | 按 demo：非必要；可打开对应模块首页 | 不在本次必做范围 |

> D8 文案联动：VPN 连接失败时卡片主体进入 VPN 页面，meta 为「右侧开关重连」；索引/云同步/GitHub Star 的业务失败态保留 demo 的「点击重试」；云同步/GitHub Star 的聚合读取失败（`state=error`）显示「点击查看」进模块页诊断；Git / 邮件 / Agent / Chat 的异常态实际进入模块页，文案为「查看详情」（demo 已同步），避免“点着重试实际只是跳转”。未配置状态保持「点击配置」。

---

## 6. 刷新、事件与性能

### 6.1 刷新策略（D1 聚合命令）

1. **进入/刷新 Dashboard**：`renderDashboardLight(data)` 触发面板 `render()` → 前端只调用一次 `dashboard_quick_overview(dirPath, force_refresh?)`；后端并行采集后一次返回；前端再合并当前库的全局搜索最近记录（localStorage）。普通进入可走短 TTL 缓存；Dashboard 强制扫描/手动刷新时传 `force_refresh=true`。
2. **事件驱动**（仅在面板挂载且 Dashboard 可见期间）：
   - `vpn://state`：节流后触发聚合刷新，更新 VPN 卡；
   - `sync://state`：按 `dir_path` 过滤后触发聚合刷新；`sync://progress` 直接更新进度/当前文件，终态用聚合快照校验；
   - `kb-progress`：按 `dir_path` 过滤后更新索引进度；终态用聚合快照校验；
   - `githubstars://sync-state`（D7 新增）：更新 GitHub 卡同步中状态，失败/结束后刷新聚合；
   - 邮件 / 对话 / Git / 全局搜索：Dashboard 再次进入、窗口重新获得焦点或动作完成后重新请求聚合。
3. **进行中状态的兜底刷新**：聚合结果中存在 VPN connecting、索引 building/maintaining、云同步 running、GitHub 同步中时，启动节流定时器（实现为 4 秒）轮询聚合；全部进入终态或 Dashboard 隐藏/应用不可见后停止，避免后台常驻轮询。
4. **窗口重新可见/获得焦点**：Dashboard 可见时请求聚合（焦点/可见性恢复用 `force_refresh=false` 复用缓存）；隐藏时不轮询、不主动刷新。
5. **操作后**：VPN 开关、重试等动作完成后回读状态并以 `force_refresh=true` 刷新聚合并校验；切库时清空旧状态、停止定时器、取消旧请求。

### 6.2 性能约束

- 前端只发一次聚合 IPC；后端使用并行采集（见 §7.2）并返回每项独立错误，单模块失败不阻塞其它卡片；
- 聚合服务对重计算项做短 TTL 缓存（见 §7.3）；状态类实时读取、不缓存，保证事件与进行中状态准确；
- Git 命令为子进程，需放在阻塞线程池执行；Git 只读服务本身已有超时；
- 不在面板中调用 GitHub 网络 API；`githubstars_token_status` 只读 keyring；
- VPN 节点延迟查询仅在已连接时按需触发并短缓存，失败静默降级；
- 「最近新增」扫描与看板内容判定在阻塞线程执行并缓存；当前与 Dashboard 全量扫描是两份独立 I/O，后续可复用/共享扫描缓存（见 Review 记录剩余风险）；
- 事件通知与聚合刷新需节流合并；聚合请求需单飞（同一库同时只允许一个在途请求），旧响应按 generation 丢弃；Dashboard 隐藏或面板销毁后停止定时器与事件处理。

---

## 7. 后端实现（D1 已定：聚合命令 + 并行采集 + 缓存）

### 7.1 聚合命令与文件

新增文件：

- `tauri/src-tauri/src/commands/dashboard.rs`：Tauri 命令门面；
- `tauri/src-tauri/src/services/dashboard.rs`：聚合 DTO、并发采集、状态推导、缓存（纯逻辑可单测）。

命令契约：

> 后续优化更新：最新类型文档已改为读取 `ScanService` 的活跃快照派生索引；快捷面板刷新可通过 `force_creations_refresh=true` 触发一次当前活动根的重建。原 `dir_blacklist/file_blacklist` 参数已移除，可见性统一由 `scan_set_visibility_rules` 同步。详见 `Dashboard最近数据高性能读取方案.md`。

```text
dashboard_quick_overview(
  app, dir_path,
  force_refresh: Option<bool>,
  force_creations_refresh: Option<bool>
)
  -> Result<DashboardQuickSnapshot, String>
```

- 入口先做路径规范化/校验（复用 `sanitize_kb_dir`）；非法路径等致命错误返回 `Err`；
- 单个数据源失败不使整个命令失败：对应 section 返回 `state`/`error`，其它 section 正常返回；
- 「全局搜索最近记录」不在后端快照中（D2 选择 localStorage），由前端合并；
- 最新类型文档的可见性跟随后端 `ScanService`（`scan_set_visibility_rules`），快捷面板不再单独接收黑名单参数；
- 响应字段（实际 DTO，字段统一为 snake_case，与前端读取一致）：

```text
DashboardQuickSnapshot {
  dir_path,
  generated_at,
  vpn:            { state, node?, delay_ms?, error? },
  index:          { state, indexed_at_ms, file_count, chunk_count, stale, stale_kinds,
                    percent?, message?, error?, last_error_at_ms, last_attempt_at_ms },
  sync:           { state, last_sync_at_ms, files_synced, percent?, current?, message?, error? },
  github_stars:   { state, last_synced_at_ms?, last_failed_at_ms?, total, error? },
  git:            { state, oid?, subject?, committed_at_ms?, branch?, error? },
  email:          { state, message?: { id, subject, from_name, from_email, date_ms, unread }, error? },
  agent:          { state, session?: { id, title, updated_at_ms, user_message_count }, error? },
  chat:           { state, session?: { id, title, updated_at_ms, user_message_count }, error? },
  creations:      { items: [{ kind, name, path, mtime_ms }], error? }
}
```

各 section 的 `state` 枚举沿用 §4 的推导结果（如索引 `ready/unindexed/indexing/maintaining/stale/error`、同步 `unconfigured/unbound/unauthorized/never/syncing/paused/failed/synced` 等）；前端只做文案/图标映射。

新命令在 `tauri/src-tauri/src/lib.rs` 的 `invoke_handler` 注册。

### 7.2 并行采集与错误隔离

聚合服务在单次命令内并行采集所有 section，禁止串行累加等待：纯阻塞源（SQLite/子进程/文件 I/O/keyring）放入 `spawn_blocking` 多线程池并行，异步源用 `tokio::join!` 并发等待。

| Section | 采集方式 | 是否阻塞/异步 | 备注 |
|---|---|---|---|
| VPN | 读 `VpnManager::state()`；已连接时并行取节点/延迟 | 同步状态 + 可选异步 `proxies` | 节点信息失败不阻塞 |
| 索引 | `Indexer::status(dir)` + D7 的最近失败字段 | async（LanceDB） | `building/maintaining/stale` 直接映射 |
| 云同步 | 读 `SyncManager::state(dir)` | 同步（内存/库） | 使用按库隔离后的数据 |
| GitHub Star | keyring Token 状态 + `store_for_dir` 设置/统计 + 运行态/最近错误 | 同步操作放 `spawn_blocking` | 不访问 GitHub 网络 |
| Git | `GitReadService` 取 depth=1 提交与分支 | `spawn_blocking`（子进程） | `GitError` 映射状态 |
| 邮件 | `EmailStore` 查账号 + `inbox` 最新一封 | `spawn_blocking`（SQLite） | 应用级数据 |
| Agent/Chat | `ChatStore` 最近会话 + 用户消息数 + `AppState.llm_config` | `spawn_blocking`（SQLite） | 两类各取一条 |
| 最近新增 | 后台文件扫描 + `.md` 看板内容识别 | `spawn_blocking`（文件 I/O） | 复用忽略规则；结果缓存 |

实现约束：

- 使用 `tokio::join!` 并行等待异步源；同步 DB/进程/文件操作放入 `spawn_blocking`，避免阻塞 Tokio worker；
- 不要把 `Mutex`/数据库锁跨 `.await` 持有；敏感信息不返回（Token 只返回是否已配置）；
- 每个源在自身作用域内捕获错误并写入 section 的 `error`，不把单个错误提升为整命令失败；
- 入口与各读取路径使用同一规范化知识库路径，防止切库时聚合到旧库；
- 聚合过程不主动写入业务数据（缓存除外）；打开 ChatStore 等既有存储句柄可能触发既有的表初始化，但不写入业务记录。

### 7.3 缓存策略（D1 已允许）

在 `services/dashboard.rs` 内实现进程级短 TTL 缓存（`Mutex<HashMap<CacheKey, CacheEntry>>`，key 含规范化库路径 + section + 必要参数）：

| 数据 | 实际 TTL | 说明 |
|---|---|---|
| Git 最新提交 | 10 秒 | 子进程成本较高 |
| 最近邮件 | 10 秒 | SQLite 查询 + 单账号 |
| Agent/Chat 最近会话 | 10 秒 | 仅在 Agent 与 Chat 都有有效历史时缓存；空/未配置状态不缓存 |
| GitHub Star 设置/统计/最近失败信息 | 15 秒 | Token 每次实时读取 keyring；同步命令结束主动失效此缓存 |
| 最近新增文件扫描/看板识别 | 20 秒 | 文件分类另按 `(path, mtime, size)` 缓存 |
| VPN 节点/延迟 | 10 秒 | 只在已连接时请求 |
| VPN 连接态、索引状态、云同步态、GitHub 同步中运行态 | **不跨请求缓存** | 实时读取，保证状态与事件一致 |

规则：

- `force_refresh=true` 绕过全部 section 缓存（前端在用户主动刷新、动作/重试完成后使用）；
- 数据读取本身失败（Git/邮件/会话/文件扫描的 DB/IO 错误）不写入缓存；GitHub 的“最近同步失败”属于业务数据，会随基础信息缓存，由同步命令主动失效；
- 缓存仅内存、不持久化；按库隔离，旧库条目按 TTL 过期并可加容量上限；
- GitHub Star 同步开始/结束会主动失效对应库的 GitHub 缓存；其余数据依赖 `force_refresh` 与 TTL。

### 7.4 D7 持久化与运行态改造

**GitHub Star**

- 在 `githubstars_meta` 增加 key：`last_sync_error`、`last_sync_failed_at`；
- `githubstars_sync` 开始/结束更新运行时 syncing 标记（按库目录），并 emit `githubstars://sync-state`（payload 含 `dir_path`、`syncing`、可选 `error`）；
- 用 `try_begin_sync_activity` 原子占位，防止同一库并发重复同步；成功后清理错误、失败后记录错误，均主动失效快捷面板缓存；
- 同步成功时清除 `last_sync_error`/失败时间；失败时写入错误文案与时间；聚合命令读取这些字段并输出 `failed` 状态；
- 哈希/网络错误等均不得泄漏 Token 明文；错误文案截断后返回。

**知识库索引**

- `IndexMeta` 增加 `last_error`、`last_error_at`、`last_attempt_at`（`#[serde(default)]` 兼容旧库）；
- `kb_index` / `kb_index_unindexed` / `kb_reindex_kinds` 失败时写入错误与时间；成功命令路径会清错。watcher 增量更新会保留最近失败记录，只有显式成功索引命令才清错；错误记录在恢复 watcher 之前写入，避免立刻被增量覆盖；
- 聚合命令把最近失败映射为 `error` 状态并带给 tooltip；`KbStatus` 直接透出 `last_error`/`last_error_at`/`last_attempt_at`；
- `kb-progress` payload 补 `dir_path`（三个 emit 点），前端只接受当前库事件；
- `KbStatus` 可按需透出这些字段，保持旧字段兼容。

**内部查询方法**

- 邮件：复用 `EmailStore::accounts` / `folders` / `list_messages(limit=1)`，按 `role='inbox'` 取最新一封（D5）；
- `services/chat.rs`：按 `type` 取最近会话并统计用户消息数（D6）；
- Git：聚合服务直接调用 `GitReadService`，把 `GitError` 映射为聚合状态（D1）；
- 聚合服务内部统一组装；如其它页面需要复用，再提升为独立 Tauri 命令。

### 7.5 D8 动作与命令

- VPN：`vpn_connect` / `vpn_disconnect`（既有）；
- 云同步：`sync_start`（既有）；
- GitHub Star：`githubstars_sync`（既有）；
- 索引：快捷面板直接调用 `kb_index`，使用与知识库页相同的 `getIndexDirBlacklist()` + `FILE_BLACKLIST` 黑名单；扫描用 `DIR_BLACKLIST` + `FILE_BLACKLIST`（与 Dashboard 扫描一致）；
- 其它错误/未配置：通过既有模块打开入口处理（`toggleFile('sync'|'githubStars'|'knowledge'|'gitRecords')`、`MdEmail.openMessage`、`openChatSession` 等）。

所有新增查询/缓存都要求路径校验、错误隔离、旧数据兼容；所有错误信息做截断，禁止返回凭据明文。

---

## 8. 测试与验收

### 8.1 后端测试

- 聚合命令：多源并行采集、单源失败不影响其它 section、每 section 状态映射、`force_refresh` 绕过缓存、短 TTL 缓存命中/失效、按库隔离；
- Git 最新状态：正常仓库 / 非仓库 / 空仓库（无提交）/ 不可用 Git/权限错误；
- 最近邮件：无账号 / 收件箱为空 / 收件箱有邮件；只取 inbox（已发送、垃圾箱、草稿不参与，D5）；
- 最近会话：Agent 与 Chat 各自最新、空会话过滤、用户消息轮次、无会话；模型未配置但已有历史 → `ok`，无历史且未配置 → `unconfigured`（D6）；
- GitHub Star：无 Token / 未同步 / 有同步时间 / 同步中运行态 / 失败持久化（D7）；
- 索引状态：未索引 / building / maintaining / stale / ready；错误持久化与 `kb-progress` 的 `dir_path`（D7）；
- 搜索记录（前端可测）：按库 key 隔离、`t` 时间戳写入、旧全局 key 不污染新库。
- 新命令参数校验与旧数据兼容。

### 8.2 前端/手工验收

以 `demo.html` 的 6 个预设及逐项状态控制为视觉基准，逐项验证：

1. 正常态与 demo 一致（四张状态卡一行、无标题头、最近新增 6 项、记录布局）；
2. 每项空态：索引未索引、云同步未同步/未配置、GitHub Star 未同步/未配置、无 Git、无提交、无邮件、无搜索、未配置模型、无 Agent/Chat 对话、最近新增为空/部分；
3. 每项异常态：索引失败/读取失败、云同步失败、GitHub Star 失败、Git 非仓库/无提交/读取失败、邮件读取失败、Agent/Chat 读取失败、VPN 连接失败；
4. 进行中态：索引中/整理中、同步中、GitHub 同步中、VPN 连接中；
5. 额外的真实状态：云同步待授权/已暂停/取消/部分失败、索引过期、VPN 降级、Git 未安装/所有者异常；
6. 切库：切换知识库后左卡片数据全部切换，无上一库残留；事件不带错库；
7. 点击行为（D8）：VPN 卡片主体打开 VPN 主页、仅右侧开关切换 VPN；云同步/索引/GitHub Star 异常点击直接重试；其它错误进入对应模块页；未配置进入配置入口；正常记录精确打开（邮件、会话、搜索 prefill、文件）；错误/未配置文案与实际行为一致；
8. 性能与稳定性：大库首次进入不卡顿、单模块失败不影响其它模块、重复刷新/切库无竞态、Dashboard 隐藏时停止轮询/更新；
9. 安全：文件名/邮件主题/提交信息/会话标题含 HTML 特殊字符时正确转义；不泄漏 Token/密码；
10. 现有 Dashboard 功能回归：右侧卡片仍为空、原有统计/热力图/按钮正常。

执行命令（按现有工程基线）：

- `cargo check`（`tauri/src-tauri`）
- `cargo test --lib`（按需定向测试模块）
- `node --check css_js/modules/dashboard-quick-panel.js`
- `npm run build`（`tauri` 目录）

> 本次实施的实际测试命令、mock 验收结果与 Review 发现/修复见 [`Dashboard快捷面板实现与Review记录.md`](./Dashboard快捷面板实现与Review记录.md)。

---

## 9. 实施顺序

1. D1–D8 决策已锁定（本稿 v1.0）；
2. 实现后端聚合命令：DTO/命令门面/并行采集/错误隔离/短 TTL 缓存；实现 D7 持久化与运行态、内部查询方法（Git/邮件/会话/创作文件）；补单元测试并注册命令；
3. 新建前端模块与 CSS，接入左卡片挂载点；前端单次聚合 + 合并搜索记录；渲染正常/空/未配置/异常/进行中状态；
4. 实现探索到的跳转与 D8 动作（VPN 开关、云同步/索引/GitHub 重试、配置页/模块页、精确打开）；补充 `global-search.js` 的按库时间戳与带查询打开、`githubStarsApp.openSettings()` 等小接口；
5. 接入事件监听、进行中节流刷新、单飞/切库并发保护、Dashboard 销毁清理；
6. 后端测试 + 手工状态矩阵 + 性能/异常验证 + `cargo check` / `npm run build`；
7. 更新本方案实施记录与 `docs/目录索引.md`。

---

## 10. 已确认决策（2026-12-15）

| 编号 | 决策 | 最终结论 |
|---|---|---|
| **D1** | 数据接口总体方案 | **后端 `dashboard_quick_overview` 汇总一次返回；后端并行采集各数据源；高频数据使用短 TTL 缓存（可 `force_refresh` 绕过）** |
| **D2** | 全局搜索最近记录范围与存储 | **按库隔离 + localStorage + 时间戳**；新 key 按库路径区分，记录结构 `{q,n,t}`；旧全局历史不自动迁移 |
| **D3** | “最近新增”的时间口径 | **最后修改时间（mtime）** |
| **D4** | 六类文件识别；OPML 归属；看板识别 | **严格映射 + 看板内容识别**：`.mmd`=图表、`.excalidraw`=白板、`.canvas`=画板、`.mm`=思维导图、`.opml`=大纲、`.md` 含 `kanban-plugin:`=笔记看板 |
| **D5** | “最近一封邮件”范围 | **收件箱（role=inbox）最新一封** |
| **D6** | Agent/Chat“未配置”判定与优先级 | **以模型 endpoint/model 配置为准；已有历史对话优先显示最近对话；仅无有效历史且模型未配置时显示“未配置”；Agent/Chat 同规则** |
| **D7** | 后端持久化/运行态 | **允许补充**：GitHub Star 最近失败字段 + 同步中运行态/事件；索引最近失败/尝试时间字段；`kb-progress` 补 `dir_path` |
| **D8** | 异常/未配置状态卡点击行为 | **按类型处理，能重试就重试**：VPN 卡片主体打开 VPN 主页、仅开关执行连接/断开/重连；云同步/索引/GitHub 异常直接重试；未配置进配置页；Git/邮件/Agent/Chat 错误进对应模块页 |

> 实施提醒：D8 下，VPN 卡片主体进 VPN 页面，仅开关重连，卡片 meta 为「右侧开关重连」；索引 / 云同步失败 / GitHub Star 同步失败的异常文案保持「点击重试」；云同步/GitHub Star 的聚合读取失败为「点击查看」；Git / 邮件 / Agent / Chat 的异常实际跳模块页，文案为「查看详情」，避免语义不一致。

---

## 11. 参考代码位置

- 本次新增：`css_js/modules/dashboard-quick-panel.{js,css}`、`tauri/src-tauri/src/commands/dashboard.rs`、`tauri/src-tauri/src/services/dashboard.rs`
- Dashboard 接入点：`main.html::toggleDashboardView/prepare/setCurrentRootPath/cleanupDashboardData`、`css_js/modules/dashboard-charts.js::renderDashboardLight`
- Dashboard 布局与左卡片：`main.html` `#dashboard-info-panel`、`#dashboard-info-left`、`#dashboard-info-right`；`renderDashboardLight` / `cleanupDashboardData`
- 设计稿与状态视觉：`demo.html`（`?preset=` 六种预设 + 逐项状态控制）
- VPN：`tauri/src-tauri/src/commands/vpn.rs`、`core/vpn/types.rs`、`css_js/modules/vpn.js`
- 索引：`tauri/src-tauri/src/commands/knowledge.rs`、`core/indexer.rs`、`core/types.rs`（`KbStatus`/`IndexMeta`）
- 云同步：`tauri/src-tauri/src/commands/sync.rs`、`core/sync/{mod,store,types}.rs`
- GitHub Star：`tauri/src-tauri/src/commands/githubstars.rs`、`core/knowledge/githubstars/{mod,sync}.rs`
- Git：`tauri/src-tauri/src/commands/git.rs`、`core/git/{service,error,scope}.rs`
- 全局搜索：`css_js/modules/global-search.js`
- 邮件：`tauri/src-tauri/src/commands/email.rs`、`core/email/{store,types}.rs`、`css_js/modules/email.js`
- 创作文件扫描/打开：`tauri/src-tauri/src/commands/fs.rs::scan_dir_full`、`main.html::scanDirToIndexByLocal` / `openFileFromPath`、`css_js/modules/kanban-view.js::isObsidianKanban`
- 对话与会话：`tauri/src-tauri/src/commands/chat.rs`、`services/chat.rs`、`core/chat_types.rs`、`main.html::switchChatSession`、`window.__mdgoHost.openChatSession`
