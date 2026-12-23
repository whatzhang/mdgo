# Watcher 黑名单处理逻辑说明

> 适用版本：当前未提交工作树（Tauri 桌面端）。
> 本文用于说明两个文件 Watcher 如何应用“目录黑名单 / 文件黑名单”，以及当前已知的行为差异。

## 1. 两个 Watcher 的职责

| Watcher | 代码位置 | 职责 |
|---|---|---|
| **快照 Watcher（新）** | `tauri/src-tauri/src/core/scan_view/store.rs` | 维护文件树/查询使用的内存快照，发送 `scan://changed` |
| **索引 Watcher（旧）** | `tauri/src-tauri/src/core/watcher.rs`、`commands/fs_watcher.rs` | 触发知识库增量索引、缓存失效，发送 `kb-watcher-event`；前端只有 `agent.js` 监听它刷新知识库状态，不直接刷新左侧文件树 |

---

## 2. 快照 Watcher 的黑名单逻辑

### 2.1 使用的规则

快照侧只使用设置里的：

- `DIR_BLACKLIST`
- `FILE_BLACKLIST`

不使用：

- `DOC_INDEX_EXCLUDE`：仅用于索引侧
- `RANDOM_DIR_BLACKLIST`：仅用于随机打开
- `HTML_CODE_SHOW_BLACKLIST`：仅用于 HTML 渲染方式判断

### 2.2 规则如何进入后端

前端 `main.html` 中：

1. `getScanRootPath()` 获取当前根路径；
2. `scanEnsureRoot(force)` 首先调用 `_syncScanVisibilityRules(rootPath)`；
3. `_syncScanVisibilityRules` 计算规则签名 `JSON.stringify([rootPath, DIR_BLACKLIST, FILE_BLACKLIST])`；
4. 签名变化时调用 Tauri 命令 `scan_set_visibility_rules`；
5. Rust 端 `ScanService::set_visibility_rules`：
   - 构造 `ViewVisibilityPolicy::from_rules(dir_rules, file_rules)`；
   - 写入当前活动根 `RootScanState.visibility`；
   - 设置 `RootSlot.needs_resync = true`；
6. 随后的 `scan_ensure_root` 执行重建，扫描与增量应用都使用该规则。

设置保存时 `settings-view.js` 更新全局 `DIR_BLACKLIST/FILE_BLACKLIST`，然后调用 `scanDashboardData(true)`，因此**新快照 Watcher 的黑名单保存后立即生效**。

### 2.3 全量扫描阶段

`scanner::scan_root()` 的 `WalkDir::filter_entry` 使用：

```rust
visibility.allows(rel, entry.file_type().is_dir())
```

效果：

- 被排除的目录直接剪枝，不遍历其子项；
- 被排除的文件不进入 `RootIndex`；
- `ViewVisibilityPolicy::allows()` 中 `.mdgo` 始终强制隐藏，即使用户删除 `.*` 等默认规则也不会暴露 `.mdgo`。

### 2.4 增量 Watcher 阶段

notify 回调不直接用黑名单丢弃事件，仅过滤 `.mdgo` 路径，然后把路径送入 `apply_batch()`。

`apply_batch()` 中：

- Resync 分类使用 `visibility.allows(path, false)` 过滤变更路径；
- 增量应用 `apply_ops()` 调用 `apply_upsert(path, &visibility)`；
- `RootIndex::apply_upsert()` 中：
  - `visibility.allows(...) == false` 且路径已存在：调用 `apply_remove` 从快照删除；
  - `visibility.allows(...) == false` 且路径不存在：返回 `Unchanged`；
- 文件内容修改的静默 upsert 同样遵守可见性；
- 新建目录、文件→目录转换返回 `NeedsResync`，触发全量重建，重建同样使用当前可见性。

因此：

- 黑名单路径的新增/修改事件不会进入快照；
- 已被跟踪后加入黑名单的路径会被移除；
- 从黑名单移除的路径在 force 重建或 Resync 后会重新出现；
- `mdgo_trash` 在默认快照规则下可见；只有用户把它加入 `DIR_BLACKLIST` 才隐藏。

---

## 3. 索引 Watcher（旧）的黑名单逻辑

### 3.1 收到的规则

`main.html` 的 `startWatcherIfNeeded()` 调用 `kb_start_watcher` 时传入：

```js
dirBlacklist: getIndexDirBlacklist(), // DIR_BLACKLIST + DOC_INDEX_EXCLUDE
fileBlacklist: FILE_BLACKLIST
```

因此索引侧使用：

- `DIR_BLACKLIST` + `DOC_INDEX_EXCLUDE`
- `FILE_BLACKLIST`

`DOC_INDEX_EXCLUDE` 只影响知识库索引/旧 Watcher，不影响左侧快照树。

### 3.2 Watcher 启动时的过滤

`WatcherService::start()` 中：

```rust
let ignore = IgnoreMatcher::new(dir_blacklist, file_blacklist);
```

该 `IgnoreMatcher` 被 notify 回调闭包捕获。

每个事件路径的处理顺序：

1. 仅处理 `Modify / Create / Remove`；
2. 判断事件是否为目录；
3. 强制排除 `.mdgo`；
4. 强制排除任意层级的 `mdgo_trash`；
5. 计算相对根目录路径（去掉根前缀，统一 `/`）；
6. 用 `ignore.allows_path(rel, is_dir)` 过滤（包含祖先目录逐级判定）；
7. 通过过滤的路径才发送给防抖队列，后续参与索引、缓存失效和 `kb-watcher-event`。

### 3.3 索引时按最新配置再次检查

`core/indexer.rs` 在以下入口会重新读取 `ConfigStore` 并重建 `IgnoreMatcher`：

- `index_file`
- `index_files_batch`
- 全量/增量扫描等相关路径

因此即使旧 Watcher 的事件过滤闭包仍持有旧规则，真正入库前还会按最新 `ConfigStore` 黑名单再过滤一次，不会把新排除的文件写入索引。

---

## 4. 需要特别注意：旧 Watcher 目前不会热更新规则

`WatcherService::start()` 开头存在：

```rust
if self.running.load(Ordering::Acquire) {
    let current_dir = self.watch_dir.lock()...;
    if let Some(ref d) = *current_dir {
        if d == dir_path {
            return Ok(()); // 直接返回，不重建 IgnoreMatcher
        }
    }
    self.stop_inner();
}
```

`kb_start_watcher` 虽然会先更新 `ConfigStore`，再调用 `watcher.start(...)`，但同一根目录正在监听时会直接返回，**不会替换 running Watcher 的 notify 回调及其旧 `IgnoreMatcher`**。

因此保存设置后当前行为是：

| 环节 | 新快照 Watcher | 旧索引 Watcher |
|---|---|---|
| 规则同步 | 每次 `scanEnsureRoot` 检查签名，变化立即 `scan_set_visibility_rules` + force 重建 | `ConfigStore` 更新；running 同目录不重建 IgnoreMatcher |
| 事件过滤 | notify 后用当前 `RootScanState.visibility` 处理 | running 期间继续使用启动时捕获的旧 IgnoreMatcher |
| 实际入库 | 快照已使用新规则 | `index_file/index_files_batch` 会按最新 ConfigStore 再过滤，不会入库新排除文件 |
| 重启后 | 继续使用当前规则 | `WatcherService.start` 重建 IgnoreMatcher 后才使用新规则 |

**结论：** 如果产品预期是“设置保存后，两个 Watcher 的事件过滤都必须立即使用新黑名单”，旧索引 Watcher 目前不满足，需要修改：

- 方案 A：在 `WatcherService::start()` 中识别黑名单签名变化并重启 Watcher；
- 方案 B：把 `IgnoreMatcher` 改为 `RwLock<IgnoreMatcher>`（或等价可替换结构），由 `kb_start_watcher` 保存新规则时直接替换运行中 Watcher 的匹配器；
- 方案 C：停止旧的 notify Watcher，仅在有规则变化时重建。

> 当前未修改代码，仅记录现状及风险，便于确认产品预期。

---

## 5. 关键源码索引

- `main.html`
  - `_syncScanVisibilityRules` / `scanEnsureRoot`
  - `getIndexDirBlacklist` / `startWatcherIfNeeded`
  - `DIR_BLACKLIST` / `FILE_BLACKLIST` / `DOC_INDEX_EXCLUDE`
- `tauri/src-tauri/src/commands/scan_view.rs`
  - `scan_set_visibility_rules`
- `tauri/src-tauri/src/core/scan_view/visibility.rs`
  - `ViewVisibilityPolicy`、`IndexVisibilityPolicy`
- `tauri/src-tauri/src/core/scan_view/store.rs`
  - `ScanService::set_visibility_rules`
  - `start_watcher_if_needed` 中 `.mdgo` 过滤
  - `apply_batch` / `apply_ops`
- `tauri/src-tauri/src/core/scan_view/scanner.rs`
  - `scan_root` 的 `visibility.allows` 过滤
- `tauri/src-tauri/src/commands/fs_watcher.rs`
  - `kb_start_watcher` 先更新 ConfigStore 再调用 `watcher.start`
- `tauri/src-tauri/src/core/watcher.rs`
  - `WatcherService::start`：IgnoreMatcher 创建、`.mdgo`/`mdgo_trash` 硬排除、`allows_path` 过滤、同目录早退
- `tauri/src-tauri/src/core/indexer.rs`
  - 入库前按 ConfigStore 最新规则再过滤
