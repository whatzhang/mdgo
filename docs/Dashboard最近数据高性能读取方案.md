# Dashboard 快捷面板「最新类型文档 / 最近工具记录」高性能读取方案

> 状态：**已按 2026-12-24 审核结论实施**
>
> 目标：降低这两栏数据获取的时间复杂度，并解决 TTL 失效、手动刷新和多请求并发时的重复计算问题。
>
> 说明：第 1–6 节是评审稿；第 7 节记录审核结论；第 8 节记录首轮落地结果；第 9 节记录复审后的修复结果。与评审稿冲突时，以第 7、8、9 节为准。

## 1. 结论

不把“继续调大 TTL”当作主要优化手段。改成三个层次的组合：

1. **最新类型文档 = 读模型投影**：复用 Dashboard 已经先构建好的 `ScanService` 文件树快照，在快照中增量维护“六类各自最新一条”。正常查询只读内存，不再 `WalkDir`、排序或读看板文件。
2. **最近工具记录 = 专用快路径**：Git 不再为了取当前分支而枚举全部分支/标签；邮件把“账号 → 文件夹 → 最新邮件”合并成一条专用只读查询；搜索最近记录改为直接读前端内存，不再每次 `localStorage.getItem + JSON.parse`。
3. **统一并发缓存层**：按 key 单飞（single-flight）、过期返回旧值并行刷新（stale-while-revalidate）、按 generation 失效；缓存命中不再占用 `spawn_blocking` 线程，`force_refresh` 不再让 N 个并发请求各自触发一次重计算。

对前端保持现有 `dashboard_quick_overview` **单次 IPC、同一份 DTO**，不改 UI 轮询和刷新入口。

---

## 2. 现状与真实瓶颈

### 2.1 当前调用链

- `renderDashboardLight()` 先 `scanDashboardData()` → `scan_ensure_root`，后端已经用 `ScanService` 构建并维护了一份完整的内存文件树快照。
- 随后快捷面板单独调用 `dashboard_quick_overview`。`gather()` 又用 `spawn_blocking` 并行启动 sync / GitHub / **Git** / **邮件** / **最近新增扫描** 等任务。
- 因此 Dashboard 冷启动时，“文件树扫描一次 + 快捷面板又扫一次”；而且 `gather()` 每次调用都会无条件创建这些 `spawn_blocking` 任务，**即使缓存命中也要占用阻塞线程池**。

相关代码：`main.html` 的 `scanDashboardData` / `renderDashboardLight`、`css_js/modules/dashboard-charts.js`、`tauri/src-tauri/src/services/dashboard.rs::gather`。

### 2.2 最新类型文档

当前关键路径：`services/dashboard.rs::gather_creations → scan_creations`（约 859、894 行）。

缓存未命中或 `force_refresh=true` 时：

1. `WalkDir` 全量遍历知识库（最大深度 20）；
2. 每个条目经过 `IgnoreMatcher` 的路径规范化、逐级祖先匹配、正则规则匹配；
3. 收集所有 `.md` 候选，按 mtime 全量排序；
4. 从最新开始逐个读取 `.md` 开头最多 8KB，判断 `kanban-plugin`，直到找到最新看板；
5. 再按固定六类顺序组装结果。

若文件数为 `N`、平均路径深度 `D`、忽略规则数 `R`、Markdown 候选数 `M`、读到看板前检查的候选数为 `K`：

```text
一次缓存未命中 ≈ O(N·D·R) + O(M log M) + O(K·H)
```

其中 H 是单次读取/判定看板的成本；最坏情况下 `K = M`。而且遍历、排序、读文件都在同一个阻塞任务内串行。

现有缓存能避免每次都走到这里，但有三个问题：

- TTL 到期时没有 single-flight：多个并发请求同时看到 miss，会同时各自全量扫描；
- `force_refresh=true` 直接绕过缓存，手动刷新或重复点击会放大成本；
- 文件树已经由 `ScanService` 扫描过一次，这份结果却没有被复用。

另外，`kanban_cache` 是进程级无上限 `HashMap`，只按 path 累积、不随根目录切换或文件删除清理，长期运行有内存和锁竞争风险。

### 2.3 最近工具记录

这一栏不是单一数据源，实际包括 **Git、全局搜索、邮件** 三个来源：

| 来源 | 当前获取方式 | 缓存情况 | 主要问题 |
|---|---|---|---|
| Git 最新提交 | `gather_git → fetch_git`：`log(limit=1)` 之后又调用 `refs(Branches)` 取当前分支 | 30 分钟 TTL，按目录隔离 | `log` 结果已经带 `HEAD -> branch` 的 refs 信息，却又额外跑完整 `refs()`：`for-each-ref` 会枚举全部分支/远程/标签，最后才截断到 1 条；缓存过期并发时重复启动 Git 子进程 |
| 邮件 | `fetch_email` 顺序调用 `accounts() → folders() → list_messages(limit=1)` | 30 分钟 TTL，`global` key | 至少三次独立读取；只有 `ok` 状态写入缓存，空/未配置等状态每次都会重新查；同步/已读/移动后没有主动失效 |
| 全局搜索最近记录 | `readSearchInfo → window.mdgoSearch.recent() → loadRecent()` | 无 TTL，渲染时现读 | 每次 Dashboard 渲染都 `localStorage.getItem + JSON.parse + map/filter/slice`，虽然最多 10 条，但仍是同步主线程 I/O，且是被动的“缓存未命中式”读取 |

### 2.4 通用缓存层的问题

`TtlCache`（`services/dashboard.rs` 约 201–240 行）现在是：

- 单个 `Mutex<HashMap<key, (Instant, T)>>`；
- `get` 命中时在锁内 clone 值；
- 没有 `in_flight` / `OnceCell`，miss 时所有调用者都执行 loader；
- `force_refresh` 直接绕过 `get`；
- `get` 遇到过期条目只返回 `None`，不清理；`set` 只在 map 长度超过 128 时才顺带清理。

它在“顺序请求 + 缓存命中”时没有问题；问题出在**TTL 到期的那一刻、手动刷新、多个 Dashboard 刷新源同时到达**。

---

## 3. 推荐方案

### 3.1 最新类型文档：复用 ScanService，维护增量投影

#### 数据来源

`ScanService` 已经是后端统一的文件树读模型：

- 已有 `RootIndex`：文件 `rel_path / ext / size / mtime_ns`、可见性过滤和稳定 generation；
- 已支持 `ensure` 单飞和 watcher 增量 `apply_upsert` / `apply_remove`；
- 文件变化、可见性规则变化、watcher 溢出重建都会更新或重建这份快照。

Dashboard 当前已经先调用 `scan_ensure_root`，所以快捷面板读这份快照不需要新增扫描。

#### 派生结构

在 `RootIndex` 内（或与它同一个 `RwLock` 持有）维护 `RecentCreationsIndex`：

- 对五个按扩展名确定的类型（chart / whiteboard / canvas / mindmap / outline），每类维护一个有序候选集合：`(Reverse(mtime_ns), rel_path) → NodeId`；
- 查询直接取每类第一项，再按固定 `TYPE_ORDER` 输出，保留原有 **mtime 降序、同 mtime 路径升序** 的 tie-break；
- 不同时缓存大对象/文件名副本，候选只存 `NodeId` 或轻量 path 引用，最终 DTO 在查询时组装。

#### 更新算法

- 整棵快照建立时，在同一次 `RootIndex` 构建中顺带插入候选：一次遍历 `O(N log N)`（可后续改成堆/选择算法降到 `O(N)`，但不增加磁盘扫描）；
- watcher 的 `apply_upsert`：
  - mtime / size / 路径真的变化时：从旧 key 删除 → 插入新 key，`O(log N)`；
- `apply_remove`：删除该 file 的候选，`O(log N)`；
- watcher 溢出 / 重命名 / 可见性变更：沿用现有 `needs_resync` 全量重建，同步重建投影；
- 查询：`O(6)` 取顶项（或每类维护 top 指针则 `O(1)`），不触碰文件系统。

这样正常查询从“每次 miss 全量 I/O”变成**常数级内存读取**，且 watcher 更新只处理变化文件。

#### 看板 `.md` 的特殊处理

其余五类只看扩展名，只有看板需要读文件头，不能把“每个 Markdown 都读 8KB”挪到每次查询里。建议单独维护：

1. 所有 `.md` 的有序候选集；
2. 按 `(path, mtime_ns, size)` 记录分类结果的 per-root 有界缓存：`kanban: bool`；
3. 只在下面两种情况下读文件头：
   - 新增/修改的 `.md` 可能比当前最新看板更新 → 只检查这个变化文件；
   - 当前最新看板被删除/变成非看板 → 从有序候选集往下找，读取并缓存每个候选的判定，直到找到下一个看板。

“冷启动第一次需要读若干 Markdown 文件头”是这个信息的信息论下限：不读内容无法知道谁是看板。但可以做到：

- 每个文件版本最多读一次；
- 之后只检查变化文件，不重读未变化文件；
- 分类缓存不再全局无界增长，根切换时随快照释放。

如果要求“进程重启后的第一次也必须 O(1)”，可在 P2 把 `(path, mtime_ns, size, kanban)` 持久化到该知识库的 `.mdgo` 轻量元数据表中；第一版先不引入数据库 schema 变更。

#### `force_refresh` 的处理

- 普通进入/轮询/焦点恢复：直接读投影，**不重新扫描**；
- Dashboard 的整体强制刷新：现有 `scanEnsureRoot(true)` 已触发 `ScanService.ensure(force=true)` 重建，投影随之重建；
- 单独点击快捷面板刷新按钮（`dashboard_quick_overview(force_refresh=true)`）：最新文档这一项委托 `ScanService.ensure(root, true)`（已有单飞和 generation 合并），不再走另一套 `WalkDir`。这样手动刷新语义仍成立，但重复点击会被合并为一次快照重建。

#### 回退

旧 `scan_creations` 保留为仅处理“ScanService 不可用/非活动根”的 fallback，或作为灰度开关；验证稳定后删除 `gather_creations`、`CREATIONS_TTL`、独立 creations `TtlCache` 和旧扫描路径，避免长期维护两套逻辑。

### 3.2 最近工具记录：Git 专用快照

#### 立即收益：不要调用完整 `refs()`

`GitReadService::log(limit=1)` 已经解析 `CommitSummary.refs`，内容形如 `HEAD -> main, origin/main, tag: v1.0`。`fetch_git` 目前丢掉这个信息，之后又调用 `refs(Branches, max=1)`。

`refs()` 实际会：

- `for-each-ref refs/heads refs/remotes refs/tags`，**先枚举所有 refs**，之后才 `truncate(1)`；
- 再执行 `symbolic-ref` / `rev-parse HEAD` / `remote` 等额外 Git 子进程。

方案：

1. 正常有提交的仓库，直接从 `commits[0].refs` 中解析 `HEAD -> <branch>`，删掉仪表盘对 `refs()` 的调用；
2. 在 `core::git::GitReadService` 增加一个窄接口 `head_summary(dir)`（返回 oid / subject / committed_at / branch / state），把解析 `refs` 与 unborn 的处理收口在 git 领域内，Dashboard 不直接拼 Git 语义；
3. unborn（还没有提交）才在少数分支里用一条 `symbolic-ref --short HEAD`（或复用范围解析结果）取分支；不把“无提交”的冷路径变成复杂逻辑；
4. P2 可进一步把 `RepoScope 解析 + log -1` 合并为一条专用 `git log` 快照命令，进一步降低固定子进程开销——先把 P1 的“取消全 refs 枚举”做掉，风险更低。

复杂度影响：从 `O(子进程固定开销 + 全部 refs)` 降到“只读 HEAD 一条提交信息、不随分支/标签数量增长”；缓存命中仍是 `O(1)`。

#### 失效

- 表单/命令层的 Git 写操作成功后，调用 `invalidate_dashboard_git_cache(root)`（与现在的 `invalidate_github_cache` 同一模式）；
- 外部 Git CLI 提交仍靠现有 TTL 兜底；不要为了这个目的在每个请求里执行 `git status`。

### 3.3 最近工具记录：邮件的单次聚合读取

在 `EmailStore` 增加专用只读方法，例如 `dashboard_latest(account_id?)`：

- 在一个只读连接/事务内完成“当前账号 → 收件箱 folder → 最新一封邮件”；
- 用一条 JOIN / 子查询直接返回 Dashboard 所需的 `id / subject / from / date / unread`，不再分三次 getter 往返；
- 现有 `idx_email_msg_folder_date` 可以支持按 folder/date 取最新，排序和 `limit=1` 语义保持；
- 对空、未配置也做短 TTL 缓存（当前只有 `ok` 写缓存，空状态会反复查询）；账号添加/删除、同步、标记已读、移动/删除等操作后主动失效，失败时保留短 TTL/保留旧值由缓存层统一处理；
- 邮箱是应用级数据，保留 `global` key；不把它塞进文件树快照。

这个改动的主要收益是把三次查询/三次读取协调降为一次、减少锁与连接池往返，并让缓存命中结构更完整；单条走索引的 SQLite 查询仍是 `O(log n + 1)`，不会假装是 `O(1)`。

### 3.4 最近工具记录：搜索内存缓存

`global-search.js` 的 `rememberQuery` 已经把最近记录写到内存 `S.recent` 和 localStorage。`mdgoSearch.recent()` 目前每次调用仍重新执行 `loadRecent()`：

```text
localStorage.getItem → JSON.parse → map → filter → slice
```

改为：

- `recent()` 直接返回 `S.recent.slice()`（K 最大 10，`O(K)` 的复制）；
- `loadRecent()` 只在搜索页打开或当前库 key 变化时执行（按用户确认，不实现 `storage` 事件监听）；
- 搜索记录变化时可以发一个轻量自定义事件或让 Dashboard 下一次刷新自然拿到新值，不需要让后端参与。

### 3.5 统一并发缓存层

建议在 `services/dashboard.rs` 抽出小型异步缓存（或独立 `services/dashboard_cache.rs`），只先用于 Git、邮件；最新文档已经由 ScanService 的读模型取代。

#### 数据结构与语义

每个 key 维护：

```text
value: Arc<V>
fresh_until: Instant
generation: u64
in_flight: 一次正在执行的加载（其他调用 await 它）
```

API 语义：

1. **fresh hit**：只读快路径，直接返回 `Arc<V>`，不创建 `spawn_blocking`；
2. **stale hit（非 force）**：立即返回旧值，同时只启动一个后台刷新（SWR）；刷新失败继续保留旧值并记录错误，下次重试；
3. **miss**：同一 key 只有一个 leader 执行 loader，其余并发者等同一个结果；不同 key 互不阻塞；
4. **force**：如果已有 in-flight 加载，join 它，不另起一份；当前加载完成后才允许下一次 force。这样哪怕 100 个并发刷新也只产生一次实际重算；
5. **invalidate**：删除条目/递增 generation；正在运行的旧 loader 结果不得回写（防止二次旧值污染）；
6. **容量管理**：按 key 数上限 + 过期清理（后台或写入时低频清扫），避免当前 `TtlCache` 的“过期项只在下一次超容量才清理”问题。

实现建议：

- key 本身用轻量 struct（canonical root / global），用 `DashMap` 或 `RwLock<HashMap<...>>` 持有 per-key entry；**不在加载期间持有全局锁**；
- 真正 I/O 仍放在 `spawn_blocking`，但只对 miss/leader 放入；加载完成后在锁内检查 generation 再提交；
- Git 的缓存可以继续按根目录隔离；邮件仍是应用级 key。

#### 快路径不占 `spawn_blocking`

当前即使缓存命中，`gather()` 也会无条件 `spawn_blocking` 5 个任务。改造后：

- `gather` 在 async 层先读取最新文档投影和缓存 Arc；
- 只有 miss/refresh 的 Git、邮件才启动阻塞任务；
- 仍是单个 `dashboard_quick_overview` 和 `tokio::join!`，不改变外部行为；但并发 Dashboard 请求不会因为阻塞线程池排队。

---

## 4. 复杂度 / 并发效果对照

| 数据 | 现在：缓存命中 | 现在：未命中或 force | 目标：常态查询 | 目标：数据变化/刷新 |
|---|---|---|---|---|
| 最新类型文档 | clone 6 条，但每次仍要 `spawn_blocking`；TTL 到期时并发重复 | `O(N·D·R + M log M + K·H)`，每次都全盘 I/O | `O(6)` 内存读取；0 文件遍历、0 Markdown 读取 | watcher 每个变化文件 `O(log N)` 更新投影；只有 force 才做一次 ScanService 重建 |
| Git 最新提交 | clone 小对象 | 多次 Git 子进程；含全 refs 枚举后再 truncate | `O(1)` 缓存命中，不启动子进程 | 单飞后最多一次的最小 Git HEAD 查询；不再随分支/标签数增长 |
| 邮件最新一封 | 仅 `ok` 有缓存；仍 clone | 3 次读取 | 单次聚合 SQLite 读 + 缓存所有稳定状态 | `O(log n + 1)` 单索引查询；同步/变更后主动失效 |
| 搜索最近记录 | 每次 localStorage 解析 | — | 内存 `S.recent.slice()` | 搜索记录变更时更新内存即可 |

并发方面：

- **TTL 到期并发**：同 key 只计算一次，其余等待或直接拿 stale；
- **手动连点/强制刷新**：同 key 只保留一个 in-flight，不会出现 N 个 Walker / git 子进程；
- **不同根目录 / 不同 section**：按 key 独立，不共享全局互斥锁；
- **Dashboard 高频状态轮询**：命中路径不占 `spawn_blocking`，不挤占后台扫描/邮件/Agent 的阻塞线程池。

---

## 5. 分阶段实施

### P0：低风险、先拿到大部分收益

1. 抽出异步 single-flight + SWR 缓存层，替换 Git/邮件当前的 `TtlCache` 使用点；
2. 缓存命中不再 `spawn_blocking`；
3. Git：从 `log` 的 commit refs 取当前分支，删除 Dashboard 的完整 `refs()` 调用；
4. `mdgoSearch.recent()` 改为读内存；
5. 邮件空/未配置状态也纳入缓存（加必要失效点）。

### P1：最新类型文档投影

1. 在 `RootIndex` 上维护 `RecentCreationsIndex`；
2. watcher `apply_upsert/remove` 增量更新；
3. 看板 `.md` 用有序候选 + per-root 每版本分类缓存；
4. Dashboard 从 `ScanService` 读最新六类，删除第二次 `WalkDir`；
5. `force_refresh` 委托 `ScanService.ensure(force=true)`，并保留旧扫描 fallback 供灰度/异常降级。

### P2：可选的冷启动与数据一致性增强

1. `GitReadService::head_summary` 单命令快照；
2. `EmailStore::dashboard_latest` 单查询；
3. 把看板分类结果按 `(path, mtime_ns, size)` 轻量持久化，进一步降低第一次冷启动的 Markdown 头读取；
4. 为 Git / 邮件补主动失效事件或 revision；外部 Git CLI 仍靠 TTL 兜底。

---

## 6. 验证与验收

### 正确性

- 最新类型文档：
  - 现有 fixture 下与旧 `scan_creations` 的六类结果逐项相等；
  - 覆盖新增/修改/删除/重命名、mtime 相同路径 tie-break、忽略规则变更、看板由普通 Markdown 变为看板/再变回；
  - generation 切换后不会读到旧根目录投影。
- Git：有提交、无提交、非仓库、分离 HEAD 等情况与现有 `DashboardGit` 一致；不再调用全 `refs` 后分支字符串不回归。
- 邮件：未配置、无收件箱、空收件箱、有邮件、错误分支与当前结果一致。
- 搜索最近记录：打开搜索页/写入/切换库后读取到的最近项一致。

### 并发与性能

- 新增“并发 miss”单测：100 个同时请求同一 key，loader 只执行一次；
- stale-while-revalidate：过期后一个请求立即拿旧值，只触发一个后台刷新；force 请求共享进行中的刷新；
- 失效竞态：loader 运行期间 invalidate，旧结果不得覆盖新 generation；
- 缓存命中路径断言：没有启动 Git/邮件 loader、没有创建额外 `spawn_blocking`；
- 用合成大库（例如上万文件、含大量 Markdown）做基准对比：记录冷启动、TTL 过期并发、稳态轮询、文件单次修改后的耗时；验收以“稳态查询无全盘扫描、单变化仅处理变化文件、并发只算一次”为主，不先拍脑袋写绝对毫秒值。

### 回归范围

- 只改 `services/dashboard.rs`、`scan_view`、`core/git`、`core/email` 和少量前端缓存读取；不改变 Dashboard 现有 DTO 字段、单次 IPC 入口、前端布局和轮询策略。
- 旧扫描路径在灰度期保留，验证稳定后再删除，避免一次性大改不可回退。

---

## 7. 审核结论（已落地）

1. **最新类型文档直接复用 ScanService 快照**：同意；已删除快捷面板独立的 `WalkDir` 扫描路径。
2. **并发缓存采用 SWR**：同意；Git / 邮件过期时先返回旧值，后台单飞刷新；手动 `force_refresh` 等待一次合并后的刷新。
3. **不做 Git / 邮件主动失效 hook**：同意；写入后不显式失效，继续依赖现有 30 分钟 TTL 兜底；手动刷新仍可用。
4. **看板分类仅做进程内缓存**：同意；不持久化。按 `(路径, mtime_ns, ctime_ns, size)` 每版本最多读取一次；顶部刷新按钮触发的 `scan_ensure_root(force=true)` 会清空分类结果，下一次查询重新读取看板头。

## 8. 实际落地结果

### 最新类型文档

- `core/scan_view/creations.rs` 新增 `CreationsIndex`：五类扩展名各用 `BTreeSet` 保存候选，`.md` 维护待分类/已确认看板集合与每版本分类结果。
- `RootIndex` 在 `insert_new_node` / `apply_upsert` / `apply_remove` 中同步维护派生索引；`from_scanned_entries` 初始化时一并建立。
- `ScanService` 新增 `latest_creations()`：只做内存读取；仅当顶部待分类 Markdown 可能超过已知看板时，才 `spawn_blocking` 读文件头。同一根用 `creations_gate` 串行化分类。
- `ScanService.ensure(force=true)` 通过 `rebuild_locked(..., reset_kanban_results=true)` 清空分类结果；非 force 的 watcher 重建按文件版本继承分类结果。未引入持久化。
- `services/dashboard.rs` 删除 `gather_creations` / `scan_creations` / 全局 `kanban_cache` / creations `TtlCache` 与旧 `WalkDir`；改为 `scan_service.ensure(dir,false) → latest_creations()`。快捷面板调用不再传黑名单参数（直接使用 ScanService 统一可见性）。
- 旧的独立扫描路径没有保留 fallback，避免双事实源；测试覆盖扩展名排序、同 mtime 路径 tie-break、懒分类、版本复用和 ScanService 端到端六类结果。
- 行为随 ScanService 统一：取消旧快捷面板的 20 层深度上限，使用 ScanService 的可见性与完整文件树快照。

### Git / 邮件 / 搜索

- Git：正常仓库直接从 `log` 的 `CommitSummary.refs` 解析 `HEAD -> branch`；仅 unborn 回退调用 `refs(Branches)`。未新增 `GitReadService::head_summary`（P2 保留），也未加入主动失效 hook。
- 邮件：`EmailStore::dashboard_latest_inbox()` 使用一条带 CTE 的只读 SQL 返回未配置 / 空箱 / 最新邮件；`fetch_email` 直接映射结果。失败状态不写缓存，`ok / empty / unconfigured` 都走缓存；未加入主动失效 hook。
- 搜索：`global-search.js` 的 `S.recent` 增加 `recentLoadedKey`；`mdgoSearch.recent()` 只在库切换/首次访问时读 localStorage，平时返回内存切片。

### 并发缓存

- `services/dashboard_cache.rs` 的 `SwrCache` 使用 `DashMap` 按 key 存 entry + per-key `tokio::sync::Mutex`；fresh hit 直接返回 `Arc`，不 `spawn_blocking`。
- stale hit 立即返回旧值，`refresh_queued` 保证只启动一个后台刷新；miss 单飞；并发 `force` 共享同一次加载。
- 由于审核结论第 3、4 点，本次没有实现 `invalidate` / generation 回写保护和缓存容量回收；Git/邮件仅依赖 30 分钟 TTL 与手动 `force_refresh`。未来若加入主动失效，再补 generation 语义。
- `gather` 的 Git / 邮件已从 `spawn_blocking → 旧 TtlCache` 改为 async cache 调用；miss 的真正 loader 才放进 `spawn_blocking`；GitHub / VPN node 的旧 `TtlCache` 未在本次改动范围。

### 已验证

- `cargo test scan_view --lib`：13 passed（含派生索引与 ScanService 集成测试）
- `cargo test --lib dashboard`：8 passed（含 SWR 单飞/过期刷新/force 合并、Git 装饰分支、邮件聚合查询）
- `cargo test --lib dashboard_cache`：3 passed
- `node --check`：`dashboard-quick-panel.js` / `global-search.js` 通过
- `npm run build`：通过

## 9. Code Review 后的修复

- 快捷面板手动刷新现在传 `force_creations_refresh=true` → `ScanService.ensure_if_active(root,true)` 重建当前活动根的 snapshot 并清空看板分类；顶部刷新仍走原来的 `scan_ensure_root(true)`。两者都能刷新最新类型文档，普通查询不会重复全扫。
- 读路径改用 `ensure_if_active()`，不再调用会创建/切换活动根的 `ensure()`；切库时滞后的旧库请求不会 stop 当前根的 watcher。
- SWR 缓存现在共享成功/失败结果；同 key 并发失败只加载一次。后台失败退避（5s 起，翻倍，封顶 320s），缓存 key 数封顶 128。
- 重建 `rebuild_locked` 与看板分类共用 `creations_gate`，避免重建丢分类或 force 结果被旧读取写回。
- Git 当前分支改为 `GitReadService::current_branch()`（`symbolic-ref`），修复含逗号分支名被 `%D` 截断。
- 邮件增加 `(account_id, folder_id, date DESC, uid DESC)` 索引；最新邮件改为同一只读连接内的账号/文件夹/消息三个点查，查询计划使用新索引、无临时排序。
- 最近搜索不实现 `storage` 事件监听；保持首次访问/当前库 key 变化/重新打开搜索时重读 localStorage。旧快捷面板技术方案文档的命令参数契约已同步。
- 未改动的已确认范围：单条扫描错误按 ScanService 语义影响整次快照（M3）、SWR force 仍 join 在途刷新；冷分类逐候选 `spawn_blocking` 属于后续性能优化项。

> 范围说明：这里的“最近工具记录”按当前 UI 拆为 Git 最新提交、全局搜索最近记录、邮件最新一封三个来源；三者都包含在上面的方案中。
