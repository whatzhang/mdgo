# 知识库大屏 · 上一次索引结果卡片（Demo）

日期：2026-12-27  
状态：第一版 Demo，等待评审。

![上一次索引结果卡片 Demo](索引结果卡片-Demo.png)

> Demo 使用 mock 数据（137 文件 / 7 未入库 / 32 部分索引 / 全量索引 12.4s），
> 复现原截图中「知识库健康度」被长清单拉长的量级，用于评审信息密度和布局。

## 1. 背景

索引完成后原本把 `skipped_files` / `partial_files` 的完整清单直接渲染在「知识库健康度」小卡片里。
这两份清单最长各 100 条（`SKIP_DETAIL_LIMIT`），一旦有问题文件：

- 四张小卡片的同一行全部被拉高，文档类型分布/模型信息/AI 使用统计底部出现大片空白；
- 索引结果与健康指标混在一起，问题文件缺少分组、计数和处置入口；
- `KbIndexResult` 里已有但未展示的数据被浪费：耗时拆解、对账结果、切片截断/重切等。

## 2. 从索引逻辑挖掘的数据

数据来源：`KbIndexResult`（全量/增量/按类型重建的返回值）、`KbStatus`（持久化的当前诊断）、`kb_dashboard_stats`（统计辅助）。

### 2.1 本次执行概览

| 指标 | 来源 | 说明 |
|---|---|---|
| 本次处理文件 | 全量：`rebuilt_files`；增量/按类型重建：`file_count` | 全量对账时**只统计真正重建/新增的文件**，不会把复用的文件算成“本次处理” |
| 重建 / 复用 / 移除 | `rebuilt_files` / `reused_files` / `removed_files` | 全量对账的关键结果，之前在通知里只展示一部分 |
| 本次写入切片 | 全量：`timings.chunks`；增量/按类型重建：`chunk_count` | 与“库内总切片”区分，避免把 3400 总切片误读为本次写入 |
| 总耗时 | 全量：`timings.total_ms`；其他：前端测得的调用 wall time | 增量后端不填 timings，用调用耗时兜底 |
| 吞吐 | `本次处理文件 / 总耗时`、`本次写入切片 / 总耗时` | 派生指标；没有有效耗时时显示“未记录吞吐” |

顶部 KPI 行复用下方统计卡的 4 列 `wide-kpis`：`本次处理文件` / `本次写入切片` / `总耗时` /
`问题文件`；未入库、部分索引、缺页数及对账的 重建/复用/移除 放在对应 KPI 的副文案里。

### 2.2 耗时拆解（全量索引）

`IndexTimings` 字段：`scan_ms`、`prepare_ms`、`embed_ms`、`write_ms`、`optimize_ms`、`ivf_ms`、`total_ms`、`chunks`。

UI 展示「扫描 / 转换·分块 / 向量化 / 写入」，`optimize_ms + ivf_ms > 0` 时额外展示「后台整理」。
**注意**：这些阶段是并行流水线的墙钟占用时间，可能重叠，不能把各阶段相加当作总耗时；
因此横条按最长阶段归一显示，而不是画成“占比 100% 的堆叠图”。

增量/按类型重建后端 `timings` 为默认 0：卡片显示总耗时并注明未采集分段明细，不伪造阶段数据。
切片完整性（`truncated_chunks` / `resplit_chunks`）作为耗时区块底部的一行：正常为灰绿色，
>0 时变红提示“检索可能受影响”。

### 2.3 问题画像（最有价值的新增数据）

基于当前 `kbStatus.skipped_files` / `partial_files` 做聚合：

| 指标 | 来源 | 说明 |
|---|---|---|
| 未入库文件数 | `skipped_files.length` | 整文件未进入索引、搜索不到 |
| 部分索引文件数 | `partial_files.length` | 文件已入库但有页未进入索引 |
| 缺页数 | `partial_files[].skipped_pages.length` / `page_count` | 回答“到底缺多少页”，不只是“有多少个文件” |
| 需 OCR 页数 | `skipped_files[].pages.length`（`code=needs_ocr`） | 区分“扫描件需 OCR”与其他解析失败 |
| 切片截断 / 重切 | `truncated_chunks` / `resplit_chunks` | P0-1 可观测性字段；健康态应为 0，>0 时红色提示可能影响检索 |
| 原因分布 | `skipped_files[].code` + `partial_files[].diagnostics[].code` | 把 `needs_ocr` / `encrypted` / `malformed` / `unsupported` 等机器码聚合成可读标签 + 文件数 + 页数 + 比例条 |

原因标签映射：
`needs_ocr` 需 OCR、`encrypted` 已加密、`malformed` 结构损坏、`unsupported` 不支持格式、
`resource_limit` 超出安全上限、`missing_part` 缺少部件、`too_large` 文件过大、
`too_small` 内容过少、`empty_content` 内容为空、`not_utf8` 非 UTF-8、`io` 读取失败、其它归其他。

### 2.4 状态和兜底

- 卡片标题固定为“上一次索引结果”。`recordIndexResult` 记录最近一次点击 **全量索引 / 增量索引**
  （以及按类型重建）返回的 `KbIndexResult`，同时把**摘要**（不含问题明细数组，避免本地存储膨胀）
  持久化到 localStorage 的 `mdgo.kb.lastIndexReport.v1`（按 `dirPath` 分键）。刷新/重启后仍能显示
  上一次点击的指标与耗时；问题文件清单始终取最新的 `kbStatus.skipped_files / partial_files`。
- 没有保存过点击结果时降级为“当前快照”模式（标题仍是“上一次索引结果”，模式 pill 明确标“当前快照”）：
  展示 `kbStatus.file_count / chunk_count / vector_count`、未入库/部分索引、原因分布与问题清单；
  不编造耗时、复用、吞吐。
- 如果索引完成后的 watcher/后台索引让 `kb_status.indexed_at` 更新，之前保存的 `lastIndexReport`
  会失效并回退“当前快照”，避免把旧结果标成“最近一次”。不同 root 的目录也按 path 隔离。

## 3. UI 布局设计

新卡片在 `main.html` 中放在「四张小卡片 activity-section」之后、`技能执行统计`之前，
即大屏中「AI 使用统计」的下方、「技能执行统计」的上方。它是一行全宽 `.chart-card`，
不参与四张小卡片的等高布局。卡片顶部补了 `margin-top: 0.5rem`，与上一行小卡片留出间距；
卡片内部三段（KPI / 耗时与原因 / 问题清单）用 `gap: 0.75rem` 分开。

```text
┌────────────────────────────────────────────────────────────────────────────────────┐
│ ⚡ 上一次索引结果  [全量索引] [有待关注]              2026-12-27 11:39:18 · 1 小时前 │
│                                                       库内 137 文件 · 3,400 切片 · 3,400 向量 │
├────────────────────────────────────────────────────────────────────────────────────┤
│ [本次处理文件 42个] [本次写入切片 1,204块] [总耗时 12s] [问题文件 39个]            │
│   重建42 复用95 移除3   平均28.7/文件    3.4文件/s·97切片/s   未入库7·部分索引32·缺69页 │
├──────────────────────────────────┬─────────────────────────────────────────────────┤
│ 耗时拆解                          │ 问题原因分布                                    │
│ 扫描 210ms ▏转换分块 6.1s ████   │ ██████████████████████████▌▌ (按问题文件数)     │
│ 向量化 4.2s ███ 写入 1.2s █      │ ● 需 OCR 37 · 249页  ● 已加密 1  ● 结构损坏 1   │
│ 切片完整性：截断 0 · 重切 0       │                                                 │
├──────────────────────────────────┴─────────────────────────────────────────────────┤
│ 未入库 7 ─ 整文件未进入索引 · 180 页需 OCR  │ 部分索引 32 ─ 缺 69 页 / 共 583 页   │
│ ┌ 滚动容器（最多 9.5rem）────────────────┐ │ ┌ 滚动容器（最多 9.5rem）─────────────┐ │
│ │ 路径 … 原因 … 原因标签                 │ │ │ 路径 … 缺 N 页 原因标签 …          │ │
│ └────────────────────────────────────────┘ │ └────────────────────────────────────┘ │
└────────────────────────────────────────────────────────────────────────────────────┘
```

设计要点：

1. **一屏信息层级**：标题+状态 → 4 个 KPI → 耗时/原因 → 问题清单，自上而下从概览到细节；三段之间用 `.kb-ir` 的 gap 明确分开。
2. **固定高度，内部滚动**：两个问题清单各自 `max-height: 9.5rem; overflow:auto`，
   条目再多只增加内部滚动，不再拉高卡片；滚动区域 `tabindex=0` 可键盘操作。
3. **问题文件同屏对照**：左「未入库」/右「部分索引」并排，标签区分原因，长路径/长原因
   省略并带 `title` 悬浮全文；完整页号与诊断详情保留在 `title` 内。
4. **不再把长清单塞回健康度**：`renderHealthDetails` 只保留 5 个健康指标和摘要事实
   （未入库/部分索引计数）；详细清单迁移到本卡片。
5. **响应式**：≤980px 时耗时/原因面板及两个清单改为单列；KPI 继续沿用下方统计卡的四列样式。
6. **风格统一 & 复用（SOLID）**：
   - 卡片根节点挂 `.kbe-stats.kb-ir`，4 个 KPI 直接调用已有的 `_kbeKpiHtml(...)`，使用 `.wide-kpis/.wide-kpi/.wide-kpi-icon/...`；
   - 耗时/原因/两个清单用 `.wide-grid` + `.wide-block` + `.wide-block-head` + `.wide-block-hint`（与“技能执行统计”“Function Tool 执行统计”同一套样式）；
   - 标题用 `.chart-title.kb-ico-amber`；右侧摘要用 `.kb-wide-window`；
   - 只保留 `.kb-ir-*` 本卡片专属的条带、原因图例、问题列表和滚动规则；旧的 `.kb-ir-kpi*`、`.kb-ir-panel*`、`.kb-ir-insights` 自建网格样式已删除；
   - 数据渲染分层：`_kbIndexInt/_kbIndexFmtMs/_kbIndexReasonSummary` 等纯函数负责计算，`renderIndexReport` 负责拼装，`recordIndexResult` 负责保存；不把索引统计口径散落到多个调用点。
7. **配色**：沿用大屏的卡片底色/边框/主色变量；问题文件 KPI 使用 warm tone，切片降级用 danger tone，正常项用 success tone。

## 4. 实现位置与数据接线

- UI 容器：`main.html` 的 `#kb-index-report-card` / `#kb-index-report`
- 渲染：`css_js/modules/js/workspace/knowledge-dashboard.js`
  - `recordIndexResult(kind, result, elapsedMs, dirPath, detail)`
  - `renderIndexReport(kbStatus, scanData, totalFiles, dirPath, forcedReport)`
  - 在 `refreshKnowledgeStatus()` 里调用 `renderIndexReport(...)`
  - `renderHealthDetails` 不再调用旧 `renderIndexDiagnostics`
- 数据接线：
  - `css_js/main.js` 的 `indexAllDir` / `indexUnindexedDir` / `reindexStaleKinds` / `__mdgoHost.kbIndex`
  - `css_js/modules/js/workspace/dashboard-quick-panel.js` 的首页快捷面板全量索引
- 样式：`css_js/main.css` 的 `.kb-ir*` / `.kb-index-report-card` 区块
- 复用样式：`.kbe-stats` 宽卡容器、`.wide-kpis` / `.wide-kpi*`、`.wide-grid`、`.wide-block*`、`.chart-title`、`.kb-wide-window`（均来自下方技能 / Function Tool / 子 Agent 统计卡）
- 回归：`tauri/tests/knowledge-index-report-ui.mjs`（`npm run test:kb-report-ui`）
  - 使用真实 `main.css` 与 `knowledge-dashboard.js` 渲染 mock 数据；
  - 断言标题“上一次索引结果”、KPI 使用 `.wide-kpi`（4 个）、内容块使用 `.wide-block`（4 个）、耗时/原因/清单、卡片高度上限、更多问题文件不拉长卡片、fallback 快照模式、
    `main.html` 中卡片位于 AI 使用统计与技能执行统计之间。

## 5. 待评审问题

1. 问题清单默认显示约 3 条 + 内部滚动是否合适？还是默认折叠成“查看全部问题文件”更清爽？
2. “本次处理 / 本次写入切片”对全量对账与增量语义不同，当前文案是否清楚？
3. “切片截断/重切”是否应常显，还是仅在 >0 时显示？
4. 原因分布用文件数占比，是否还需要同时呈现页数占比？
5. 问题文件清单是否需要支持点击定位/重试，或至少显示完整路径？Demo 目前只读展示 + title 全文。
