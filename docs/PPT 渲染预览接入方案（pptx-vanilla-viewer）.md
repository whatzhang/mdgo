# PPT 渲染预览接入方案（pptx-vanilla-viewer · 只读）

> **状态**：已实施（P1 MVP，2026-12-06）；P0 POC 已验证渲染 / PDF / PNG 导出（Edge headless）；Tauri asset fetch 与 legacy `.ppt` 待实机验证
> **最后更新**：2026-12-06
> **修订**：仅 Tauri（不管 `index.html` / `index_cdn.html`）；新增导出 PDF / 当前页 PNG；单文件上限 100MB；接受 13MB 懒加载；legacy `.ppt` 按 POC 结论；默认幻灯片、失败自动文本。
> **落地记录**：见 §13；实际文件/命令与本文档的少数偏差（xmldom shim、dev 预构建、data URL 导出）已在该节列出。
> **参考样例**：`docs/pptx-viewer/samples/deepseek_html_20261206_853ac4.html`（esm.sh 直连的 `pptx-vanilla-viewer@4.8.0` Demo）
> **关联文档**：`docs/文档解析管线升级方案（anydoc + pdf-inspector）.md`、`docs/EPUB 支持方案（anydoc + rbook）.md`、`docs/文档解析与索引管线（Plan B v2）功能说明.md`

---

## 0. 评审摘要（先看这 7 条）

| # | 决策点 | 本方案建议 | 理由一句话 | 评审结论 |
|---|---|---|---|---|
| **D1** | 功能定位 | **只读预览 + 导出 PDF / 当前页 PNG**，不做编辑 / 保存 PPTX / 协作 / GIF / 视频 | 导出是「输出副本」，不写回源文件；与知识库只读素材定位兼容 | ✅ 已确认（Q2：要导出，不做 GIF/视频） |
| **D2** | 渲染库 | **`pptx-vanilla-viewer@4.8.0`**（Apache-2.0，纯浏览器、零框架） | 在调研范围内，唯一同时满足「离线、纯前端、版式渲染、旧 `.ppt`、可导出」的成熟方案 | ✅ 已确认（库选型） |
| **D3** | 数据通路 | **`get_file_meta` 预检 + `fetch(convertFileSrc(路径))` 取 ArrayBuffer**，不新增渲染用 Rust 命令 | 走现有 asset 协议；避免 `read_file_binary` 的 JSON 数组双重搬运 | ✅ 按方案（POC 验证 CORS） |
| **D4** | 打包方式 | **仅 Tauri 主链（`main.html`）**；`index.html` / `index_cdn.html` 不管；库由 Vite 懒加载成独立 chunk | 浏览器模式已有自己的分发链，不纳入本期 | ✅ 已确认（Q1：浏览器不管） |
| **D5** | 失败与超限 | **一律降级到现有 anydoc 文本预览**，并提供「文本视图 / 幻灯片视图」切换 | 现有转换链已经能读 PPT 文本；渲染失败不能让用户「打不开文件」 | ✅ 已确认（降级策略） |
| **D6** | 体积与上限 | 首次打开 PPT 懒加载 **≈13.1MB JS（gzip≈4.4MB，含导出依赖）**；单文件渲染上限 **100MB** | 不影响启动；上限与 `MAX_FILE_SIZE` 对齐，超限走文本预览 | ✅ 已确认（Q3=100MB，Q4 接受 13MB） |
| **D7** | 导出落盘 | **受控捕获库生成的 Blob → `dialog.save` → 新增 `write_file_base64` 写盘** | 库里 `exportPdf/exportSlidePng` 只做浏览器下载；Tauri 需要自己选路径、自己写文件 | **待 POC 验证捕获方案** |

> 本方案默认 **不改后端索引/检索/AI 读取链路**。PPTX 仍然由 anydoc 转 Markdown 入库；新增的是「打开文件时怎么显示」+「导出时怎么写盘」两层。导出写盘会新增 **1 个很小的 Rust 命令**（`write_file_base64`），其余后端不动。

---

## 1. 需求与边界

### 1.1 目标

在文件树中点击 `.pptx` / `.pptm` / `.ppsx` / `.ppt` 时，正文区**按幻灯片版式渲染**，而不是像现在这样只显示转换后的 Markdown 文本。最低可用集：

1. 正确显示文字、图片、形状、表格、图表、SmartArt（近似）；
2. 翻页（上一页 / 下一页 / 页码跳转）、缩放（放大 / 缩小 / 适应窗口）；
3. 幻灯片缩略图侧栏；
4. 放映模式（进入全屏、Esc 退出）；
5. 「文本视图」切换——复用现有 `document_preview`，保证可复制、可检索、可给 AI 用；
6. 完全离线可用，不发起任何外网请求；
7. **导出 PDF**（整份 deck，一页一张，优先矢量；失败可退化为逐页图片）；
8. **导出当前页 PNG**（2x 分辨率，用于贴图/分享）。

### 1.2 非目标

| 不做 | 原因 |
|---|---|
| 编辑幻灯片、保存/另存 PPTX | 会写回二进制容器、破坏 anydoc 索引缓存；与知识库「只读素材」定位冲突 |
| 导出 GIF / WebM 视频 / 可编辑 PPTX | 需要额外打包编码器，且不是本期需求；本期只做 PDF + 当前页 PNG |
| 实时协作、评论、演示者视图 | 依赖 yjs / WebRTC / 中转服务，知识库是单机场景 |
| 备注编辑、母版编辑、动画编辑 | 库的能力边界；预览不做 |
| 服务端转 PDF/图片 | 需要 LibreOffice/OnlyOffice 运行时（数百 MB），与轻量本地应用冲突 |
| 改变 anydoc 索引格式 | 索引侧仍按 Markdown 处理，避免「预览与入库两套文本」 |

### 1.3 验收口径（可度量）

- **不回归**：启动、打开 md/pdf/xlsx/docx、搜索、历史记录、切换视图全部不受影响；
- **不预载**：应用启动时不加载 PPT 渲染 chunk（Network/DevTools 可验证）；
- **可降级**：任何渲染失败都能一键回到文本预览，且文本预览与现在逐字一致；
- **离线**：断网后首次打开 PPT 不产生任何外部请求；断网也能导出；
- **性能**：5MB / 20 页的 PPTX 冷打开 ≤ 1.5s（Windows 参考机），内存增量 ≤ 250MB；
- **只读/不改源**：源文件 mtime/size/hash 在预览与导出前后不变；界面无「保存/编辑」，只有「导出副本」；
- **可导出**：PDF 页数 = 参与导出的幻灯片数、能被系统阅读器打开；PNG 为 2x 分辨率；保存对话框取消不写文件，失败有明确错误提示。

---

## 2. 现状：PPT 文件今天是怎么打开的

### 2.1 实际链路

```text
文件树点击
  └─ renderFile(relativePath)                         main.html:4608
       ├─ checkFileExt(ext)                           main.html:6247  （DOC_EXT_SET 已含 ppt/pptx）
       ├─ 命中 CONVERTED_DOC_EXT_SET                  main.html:3825 / 4648
       │    └─ renderConvertedDocFile(relativePath)   main.html:4786
       │         └─ invoke('document_preview')        tauri/src-tauri/src/commands/doc.rs:358
       │              └─ DocumentLoader → anydoc      tauri/src-tauri/src/core/document/loader.rs
       │                   └─ Markdown → renderMarkdownFile()
       └─ 兜底：getFile() → 按扩展名分发
```

关键事实：

| 事实 | 位置 / 证据 |
|---|---|
| `CONVERTED_DOC_EXT_SET` 含 `ppt/pps/pot/pptx/pptm/ppsx/ppsm`，打开即走「后端转换预览」 | `main.html:3825` |
| 转换预览在 `renderFile` 里是**提前 return**，完全跳过 `getFile()`，所以前端不搬字节 | `main.html:4648-4659` |
| `document_preview` 与索引共用 `DocumentLoader`，只产出 **Markdown 文本 + 页跨度**，没有版式 | `commands/doc.rs:358`；`loader.rs` |
| 该路径对图片型 PPT 几乎无内容：实测两个 `.pptx` 的 slide XML 可见文本只有 **56 / 72 字符** | `docs/文档解析管线升级方案（anydoc + pdf-inspector）.md` §验收 |
| `support.js` 用 `CONVERTED_DOC_RE` 与主文件集合保持同步，并有 Rust 测试钉死 | `css_js/modules/support.js:88`；`core/document/filekind.rs:1001-1027` |
| 现有 PDF / Excel 走 `getFile()`（`read_file_binary` → JSON 数组 → Blob），大文件有双倍搬运 | `main.html:4697-4702`；`tauri/src/adapters/file-system.js:69` |

### 2.2 为什么现在「看起来能打开」但需求没满足

用户点击 PPTX 后确实能看到一页 Markdown 文字（标题、少量正文），所以容易误判「已经支持」。真实体验是：

- 图片型 / 图表型 / 设计稿型 PPT **几乎空白**；
- 不知道共有几页、无法翻页、无法缩放、无法放映；
- 文本顺序与阅读顺序可能错位（anydoc 按段落抽取，不按视觉位置）。

这正是本方案要补的「显示层」，**不否定**现有 anydoc 链路——它仍然是索引、检索、AI 读文档、文本视图的唯一来源。

---

## 3. 样例拆解：哪些能照搬，哪些不能

样例 `deepseek_html_20261206_853ac4.html` 只有 93 行，核心是：

```js
async function boot() {
  const { createPptxViewer } = await import('https://esm.sh/pptx-vanilla-viewer@4.8.0');
  const viewer = createPptxViewer(host, { locale: 'zh-CN', showToolbar: true, showThumbnails: true, ... });
  await viewer.loadFile(file);   // 直接吃 <input type=file> 的 File
  window.addEventListener('beforeunload', () => viewer.destroy());
}
```

| 样例做法 | 判断 | 产品化处理 |
|---|---|---|
| `import('https://esm.sh/...')` | ❌ 不能用于 Tauri：断网即失败；还引入第三方 CDN 供应链与版本漂移 | 改为**本地依赖 + Vite 懒加载**（见 §7） |
| 用 `async boot()` 包住动态 import，而不是顶层 `await` | ✅ 正确，规避 Safari 15–26.6 的 TLA bug | 保留：模块内用 `async load()`，不写顶层 await |
| `createPptxViewer(host, options)` | ✅ 主入口 | 保留，但补齐只读、离线、限制、回调 |
| `viewer.loadFile(File)` | ⚠️ 产品里没有 `File`，只有绝对路径 | 先 `fetch(assetUrl)` 拿 ArrayBuffer，再 `loadFile(bytes)` |
| 容器必须有明确尺寸 | ✅ 关键 | 宿主 `height:100%` + `content-main` 临时 `overflow:hidden`，POC 验证 |
| `beforeunload` 里 `destroy()` | ❌ 只覆盖关窗，不覆盖 SPA 内切文件/切视图 | 挂到 `destroyEverything()`（见 §6.4） |
| 无大小 / 超时 / 失败降级 | ❌ | 100MB 预检、30s fetch 超时、90s 解析看门狗、文本降级 |
| `showToolbar:true` | ❌ 会在正文区叠加一套 Office 风格 Ribbon，含保存/导出/分享入口 | `showToolbar:false`，自建极简顶栏（见 §6.5） |
| `editable` 未显式关闭 | ⚠️ 默认 false，但样例二显式 `editable:true` | 显式 `editable:false` + `readOnly:true`，双保险 |
| `locale:'zh-CN'` 但不传字典 | ⚠️ 内置只有英文；中文需 `pptx-vanilla-viewer/i18n/zh-CN` | 懒加载中文词典（494KB，4914 个键） |
| 未关 Google Fonts | ❌ 库默认联网拉字体（`fonts.googleapis.com`） | `googleFonts:false`，只用系统字体 |
| 样例没做导出；库有 `exportPdf` / `exportSlidePng` | ⚠️ 两个 API 都是「浏览器下载」语义，Tauri 里落不了盘 | **受控捕获 Blob → `dialog.save` → `write_file_base64`**（见 §6.10） |

> 样例本身是「单文件、单实例、在线」的演示，产品化还差**数据通路、生命周期、打包、导出落盘、降级、安全**六块。

---

## 4. 选型对比

| 方案 | 离线 | 版式保真 | 旧 `.ppt` | 体积/依赖 | 许可 | 结论 |
|---|---|---|---|---|---|---|
| **pptx-vanilla-viewer 4.8.0** | ✅ 纯前端 | 高（DOM 渲染，支持图表/SmartArt/动画近似；内置 PDF/PNG 导出） | ✅ 自述支持 legacy `.ppt`（待 POC） | 自包含 bundle ≈13.1MB min / 4.36MB gzip；Apache-2.0 | Apache-2.0（需保留 NOTICE） | **采纳** |
| pptxjs（jQuery 系） | ✅ | 中低（旧版渲染，图表/主题弱） | ❌ | 小 | MIT | 不采纳：维护停滞、视觉差距大 |
| `@js-preview/pptx` | ✅ | 低（Canvas 逐页绘制，文字不可选） | ❌ | 小 | MIT | 不采纳：无法满足「版式 + 可读」 |
| Office Online / Google Slides 嵌入 | ❌ 需上传/联网/账号 | 最高 | ✅ | 0 | 服务条款 | 不采纳：知识库是本地隐私场景 |
| LibreOffice / OnlyOffice 服务端转 PDF | ✅ 本地 | 高 | ✅ | 运行时数百 MB；转换 1–5s/份 | MPL/LGPL/AGPL 混合 | 不采纳：与轻量安装包冲突 |
| Aspose.Slides | ✅ | 最高 | ✅ | 商业授权 | 商业 | 不采纳：成本 |
| 后端调 PowerPoint COM 导出图片 | 仅 Windows 且装 Office | 高 | ✅ | 依赖用户环境 | — | 不采纳：不可靠、不可跨平台 |

补充：`pptx-viewer-core`（`ooxml-core/pptx` 的再导出）单独打 bundle 约 **5.47MB min / 1.87MB gzip**，体积约为完整 viewer 的 42%，但没有现成的顶栏/缩略图/放映/兼容提示，需要自建。**作为「体积不可接受」时的备选**，不作为首期方案（见 §10.2 Q4）。

---

## 5. 总体架构

```text
main.html（现有单页）
  renderFile(relativePath)
    ├─ PPT_RENDER_EXT_SET ? ──► window.MdPptxPreview.mount({ container, relPath })
    │                              ├─ ① invoke get_file_meta → size 预检
    │                              ├─ ② getAssetUrl(absPath) → fetch → ArrayBuffer
    │                              ├─ ③ await import('./pptx-preview-engine.mjs')（仅首次）
    │                              ├─ ④ createPptxViewer(host, 只读配置)
    │                              ├─ ⑤ loadFile(bytes) → onLoad / onError
    │                              ├─ ⑥ 自建顶栏：翻页 / 缩放 / 放映 / 文本视图
    │                              └─ ⑦ 导出：捕获 Blob → dialog.save → write_file_base64
    └─ 失败 / 超限 / 用户点「文本视图」 ──► renderConvertedDocFile(relPath)（现有链路）
```

分层职责：

| 层 | 归属 | 职责 |
|---|---|---|
| 路由层 | `main.html` | 扩展名判定、分支优先级、控制按钮显隐、文本降级 |
| 预览组件 | 新增 `css_js/modules/pptx-preview.mjs` | 实例生命周期、数据获取、顶栏、错误面板、放映 |
| 渲染引擎 | `pptx-vanilla-viewer`（Vite 懒加载 chunk） | 解析 OOXML、DOM 渲染、缩略图、缩放、放映 |
| 数据源 | Tauri `get_file_meta` + asset 协议 | 元信息、字节读取 |
| 导出层 | `pptx-preview.mjs` + `write_file_base64` | 捕获 PDF/PNG Blob、保存对话框、写盘 |
| 文本兜底 | `document_preview` + `renderConvertedDocFile` | 文本视图、渲染失败降级、索引一致性 |

---

## 6. 详细设计

### 6.1 类型路由与单一事实源

**新增常量**（放在 `main.html` 的 `CONVERTED_DOC_EXT_SET` 旁边）：

```js
// 只取「库明确支持」且「本仓库前端/后端已登记」的四类
const PPT_RENDER_EXT_SET = new Set(['pptx', 'pptm', 'ppsx', 'ppt']);
```

**为什么不是全部 PPT 家族**：

- 库 README 还列了 `.potx`，但 `potx` **既不在** `DOC_EXT_SET`（`checkFileExt` 会拒开）**也不在** `CONVERTED_DOC_EXT_SET`（无文本兜底），anydoc 注册表也未登记——要支持得同时改前端集合、注册表、索引与测试，属于独立扩展，首期不做。
- `.pps` / `.pot` / `.ppsm` 在 `CONVERTED_DOC_EXT_SET` 里、能文本预览，但库未承诺渲染，首期继续走文本；POC 验证通过后再扩。
- `.potm` 不在任何集合，现状即「不支持」，不在本需求范围。

**分支优先级**（必须放在 `CONVERTED_DOC_EXT_SET` 提前 return **之前**）：

```js
const extLower = getExt(relativePath).toLowerCase();
if (PPT_RENDER_EXT_SET.has(extLower) && PPT_RENDER_ENABLED) {
    ... // 只传相对路径，不 getFile()
    await renderPptxFile(relativePath);
    recordView(...); _startBrowsingTimer(...);
    return;
}
if (CONVERTED_DOC_EXT_SET.has(extLower)) { ... } // 现有逻辑不动
```

**第二条分发链** `previewFile()`（编辑→预览）也要加同样分支。虽然 PPT 走 `supportsEdit=false` 到不了这里，但显式加上可防止将来 `supportsEdit` 变化时漏判。

**集合关系（重要）**：

- `PPT_RENDER_EXT_SET` 是 `CONVERTED_DOC_EXT_SET` 的**子集**，不是替代。
- 保留 `CONVERTED_DOC_EXT_SET` 里的 PPT 项，因为「文本视图 / 渲染失败降级」仍然依赖 `document_preview`。
- `DOC_EXT_SET`、`_EXT_TYPE_MAP`、`CONVERTED_DOC_RE` **全部不需要改**（PPT 扩展名已在册）。

**跨层守卫**：`core/document/filekind.rs` 的现有测试会解析 `main.html` 里的 `new Set([...])`。新增一条断言：

```text
PPT_RENDER_EXT_SET ⊆ CONVERTED_DOC_EXT_SET
PPT_RENDER_EXT_SET ⊆ DOC_EXT_SET
```

这样一旦有人把 `.docx` 误加进渲染集合，或把 `.pptx` 从转换集合删掉，`cargo test` 直接失败。

### 6.2 数据通路：为什么不走 `getFile()` / `read_file_binary`

| 方案 | 机制 | 20MB PPTX 的实际代价 | 结论 |
|---|---|---|---|
| A. `currentFileHandle.getFile()` | `get_file_meta` + `read_file_binary`（`Vec<u8>` → JSON 数组）→ `new Uint8Array` → Blob | Rust 侧 20MB + IPC JSON 约 70–90MB 字符串 + JS 侧再建 20MB 数组；**两份字节、可感知卡顿** | ❌ 现有 PDF/Excel 路径，不适用于大 PPT |
| B. 新增 raw IPC 命令 | `tauri::ipc::Response::new(bytes)` → JS `ArrayBuffer` | 一份字节 + 一次序列化，效率好；但要新增 Rust 命令、路径校验、ACL | ⚠️ 备选（A 失败时） |
| **C. asset 协议 + fetch** | `getAssetUrl(abs)` → `fetch()` → `ArrayBuffer` | 文件由 WebView 直接从磁盘读，只进 JS 一次；无新 Rust 代码 | ✅ **推荐** |

**C 的可行性证据**：

- `tauri.conf.json` 已开 `assetProtocol.enable=true`，`scope=["**"]`；
- asset 协议处理器会设置 `Access-Control-Allow-Origin: <window_origin>`（Tauri 2.11.5 `src/protocol/asset.rs:39`），页面 `fetch` 同源策略可通过；
- 仓库已有 `getAssetUrl()` 封装（`main.html:24802`），图片/视频均走该协议；
- 路径由 `normalizePath(currentRootPath) + joinPath(relPath)` 生成，不接受渲染库或文件内容传入的 URL；`SafePathBuf` 拒绝 `..`。

**时序**：

```text
renderPptxFile(relPath)
  ├─ abs = joinPath(rootPath, relPath)
  ├─ meta = invoke('get_file_meta', { path: abs })      // size / mtime
  ├─ if (meta.size > PPT_MAX_BYTES) → 降级面板
  ├─ url = getAssetUrl(abs)
  ├─ ctrl = new AbortController(); 30s timeout
  ├─ [并行] import('./pptx-preview-engine')             // 13MB chunk，首次才拉
  ├─ bytes = await (await fetch(url, {signal})).arrayBuffer()
  ├─ if (stale) return                                   // 世代号校验
  ├─ createPptxViewer(host, { source: bytes, ... })
  └─ bytes = null                                        // 不保留第二份引用
```

**为什么自己 fetch 而不直接把 URL 交给 `source`**：

1. 可以先 `get_file_meta` 做 100MB 预检，避免拉完 100MB 才报错；
2. 可以 `AbortController` 取消、统一超时、统一错误文案；
3. 避免渲染库内部 fetch 的报错形态不可控；
4. 后续如果要加「加载进度」，字节读取层在自己手里。

**POC 必验**：`fetch` 到 `http://asset.localhost/...` 是否真的通过（不同 Tauri 版本/平台 origin 可能不同）。实际实现已加**小文件兜底**：fetch 失败且 `size ≤ 20MB` 时回退现有 `read_file_binary`（JSON 数字数组，慢但可用）；大文件失败仍走文本预览/报错。备选 B（新增 `document_render_bytes` 返回 `tauri::ipc::Response`）留作后续优化。

**上限与限制参数**：

```js
const PPT_MAX_BYTES = 100 * 1024 * 1024;         // 渲染上限（与 MAX_FILE_SIZE 对齐）
const PPT_WARN_BYTES = 50 * 1024 * 1024;         // 超过则弹「可能较慢」确认
limits: {
  maxInputBytes: PPT_MAX_BYTES,
  maxUncompressedBytes: 500 * 1024 * 1024,       // 解压上限（默认 500MiB，防 zip bomb）
  maxEntries: 65536,
  // maxSlides / maxShapes 用库默认，避免误伤长 deck
}
```

- 100MB 是首期值，POC 用 5/20/50/100MB 样本校准；>50MB 先弹确认框（继续渲染 / 文本预览）。
- 超过 100MB **不报错中断**，直接进文本预览并提示「文件较大，已用文本模式打开」。
- 100MB 输入不代表一定能渲染：解压后超过 500MB 会被库以 `ZipBombError` 拒绝 → 同样文本降级；这是有意的安全边界。
- 解析看门狗 90s（100MB deck 放宽）：超时 `destroy()` + 错误面板 + 文本降级按钮。

### 6.3 组件 API 与状态机

新增 `css_js/modules/pptx-preview.mjs`（ES module，由 Vite 处理；首期只在 `main.html` 引用）：

```js
window.MdPptxPreview = {
  mount({ container, absPath, fileName, relPath, onTextFallback }), // 返回 Promise
  destroy(),                 // 幂等；取消 fetch/导出、销毁 viewer、清空容器、恢复样式
  isActive(),                // 当前是否有实例
  isExporting(),             // 导出中（禁用切文件/再次导出）
  showText(),                // 调 onTextFallback（由 main.html 接到 renderConvertedDocFile）
  exportPdf(),               // 整份 PDF：捕获 → save dialog → write_file_base64
  exportPng(),               // 当前页 PNG：捕获 → save dialog → write_file_base64
};
```

内部状态机：

```text
idle ──mount──► loading ──onLoad──► ready ──destroy──► idle
                  │                    │
                  ├─error──► error ────┘
                  └─timeout─► error
```

**世代号（防竞态）**：模块内 `let _gen = 0;`，每次 `mount/destroy` 自增；所有 `await` 之后检查 `gen === _gen`，不匹配直接 return。覆盖「快速连点两个文件」「加载中切到设置页」两类竞态。

**销毁清单**：

1. `AbortController.abort()`；
2. `viewer.destroy()`（库负责移除 DOM、事件、Blob URL、引擎 handler）；
3. 移除 `ResizeObserver` / `keydown` 监听；
4. `container.innerHTML = ''`；
5. 恢复 `contentMain` 的 `overflow` / `position` 临时样式；
6. 置空 `viewer`、`bytes`、`host` 引用。

### 6.4 生命周期与清理

| 时机 | 处理 |
|---|---|
| 打开任意文件 | `renderFile` 开头的 `switchToView(contentMain)`（约 4615）→ `destroyEverything()` → 我们的 `destroy()` 被调用，旧实例必然先销毁 |
| 切到设置/图谱/画布等视图 | 同上（`switchToView` 统一走 `destroyEverything`） |
| 关闭窗口 / 刷新 | `beforeunload` 里 best-effort `destroy()`（库的 presentation 全屏也要退出） |
| 容器尺寸变化（侧栏/TOC 折叠、窗口缩放） | `ResizeObserver` 150ms 防抖 → 若当前是「适应窗口」则 `viewer.zoomToFit()`，否则保持用户缩放 |
| 同一文件再次打开 | 先 `destroy()` 再 `mount()`，不热复用实例（避免脏状态） |

**改动点**：在 `destroyEverything()`（`main.html:5843`）的 `Promise.allSettled` 列表里加一行：

```js
Promise.resolve().then(() => window.MdPptxPreview?.destroy?.()),
```

> - 用 `.then()` 包一层：`destroy()` 是同步函数，若它抛错，直接调用会在建 Promise 前就打断 `destroyEverything`。
> - 不要塞进 `cleanupCommonIframe()`——那是给 iframe 用的，语义不符；单独一行更清楚。

### 6.5 UI 与交互

**只读配置（创建实例时）**：

| 选项 | 值 | 说明 |
|---|---|---|
| `editable` | `false` | 默认就是 false，显式写死 |
| `readOnly` | `true` | 优先级高于 `editable`，双保险 |
| `showToolbar` | `false` | 不显示库自带的 Ribbon/文件菜单，避免保存/导出/分享入口 |
| `showThumbnails` | `true`（首期） | 缩略图是 PPT 预览的核心体验；窄窗口可后续做开关 |
| `showInspector` | `false` | 只在编辑态有意义 |
| `showCompatibilityToasts` | `true`（首期） | 先暴露「近似渲染」提示；样式冲突后再改自建 notice |
| `locale` | `'zh-CN'` | 配 `messages: translationsZhCN` |
| `googleFonts` | `false` | **必须**；否则断网/隐私都不过关 |
| `allowExternalContent` | `false` | 链接图片/媒体默认不加载 |
| `fitPadding` | `8` | 幻灯片四周留白 |
| `limits` | 见 §6.2 | zip bomb / 超大 deck 防护 |

**自建顶栏**（放在宿主容器顶部，用现有 `.btn btn-sm` 风格）：

```text
[◀] [ 3 / 24 ] [▶]   |   [－] [100%] [＋] [适应]   |   [导出 ▾] [放映] [文本视图]
                             导出菜单：导出 PDF（整份） / 导出当前页 PNG
```

- 翻页/页码：`viewer.prev()` / `next()` / `onSlideChange`；
- 缩放：`zoomIn()` / `zoomOut()` / `zoomToFit()` / `onZoomChange`；
- 放映：`viewer.enterPresentation()`，`onModeChange` 同步按钮态；
- 导出：`viewer.exportPdf({ ... })` / `viewer.exportSlidePng(currentIndex)`，落盘细节见 §6.10；**只有 `onLoad` 之后才可用**，导出中禁用再次导出/翻页/切文件。
- 文本视图：`onTextFallback()` → `destroy()` → `renderConvertedDocFile(relPath)`；
- 顶栏右侧固定，不随幻灯片滚动（宿主 `display:flex; flex-direction:column`，舞台 `flex:1; min-height:0`）。
- **缩略图不做运行时开关**：库只提供构造期的 `showThumbnails`，没有 setter（已查 `index.d.ts`）。首期固定开启；若将来要「窄屏隐藏」，需要重建实例，放到 Phase 2 再评估。
- **宿主高度**：先试 `height:100%`（`#content-main` 是 flex 拉伸项，通常可解析）；若实机不解析，改 `position:absolute; inset:0` 并给 `#content-main` 临时 `position:relative`。POC 确认一种后写死。

**控制按钮显隐**：进入 PPT 分支后调用

```js
setControlsState({
  topControls: false,
  commonToolControls: false,   // 隐藏「演示 / 放映」旧按钮
  editBtn: false, previewBtn: false, saveBtn: false,
  copyBtn: false, livePreviewBtn: false, formatBtn: false,
  mdImageBtn: false, mdHtmlBtn: false, mdPdfBtn: false, mdMindmapBtn: false,
});
```

> 现有 `topRightBtnDisplay()`（`main.html:6720`）对所有文件都会打开 `commonToolControls/demoBtn`。PPT 分支在其之后覆盖即可，不改公共函数。

**键盘**：

- 只在宿主获得焦点时处理 `ArrowLeft/Right`、`PageUp/Down`、`Space`、`+/-`、`F5`、`Esc`；
- 不与全局快捷键（搜索、文件树）抢事件：监听器绑在宿主 `keydown`（冒泡阶段），不挂 `document`；
- 库自身可能已绑定快捷键，POC 确认后删除重复实现，避免「一次按键翻两页」。

**放映与全屏**：

- 优先 `viewer.enterPresentation()`（库内会处理全屏/退出）；
- 若 WebView2 下全屏失败，改为先 `window.enterFullscreen()`（`main.html:24692`，Tauri `setFullscreen`）再进入放映，退出时对称调用；
- `Esc` 必须能退出，且退出后窗口恢复非全屏。

**超链接**：传 `onHyperlinkClick`，只允许 `http/https`，交给现有 `openUrlInBrowser()`（`window.__tauriOpenUrl`）；`file:` / `javascript:` 直接拒绝。避免库默认 `window.open` 在 Tauri 里弹出空窗口。

**文本视图回切**：

- 文本预览页对 PPT 扩展名多显示一个「幻灯片视图」按钮；
- 用 `localStorage` 记住每个文件上次的模式（可选，Phase 2）：`ppt_view_mode:<relPath>`；
- 默认首次进入用幻灯片模式；渲染失败自动落到文本模式并提示原因。

### 6.6 只读、安全与隐私

| 风险 | 控制 |
|---|---|
| 渲染库写回 PPTX | 不调用 `save()` / `downloadPptx()`；`readOnly:true` 且隐藏工具栏；文件 mtime/size 验收前后比对 |
| 文档内嵌外部图片/媒体回连 | `allowExternalContent:false`；库默认还会弹安全条，保持默认 |
| Web 字体外连（Google Fonts） | `googleFonts:false`；CSS 审计确认 `styles.css` 内 **0 个 `@import` / 0 个 `url()` / 0 个 `@font-face`** |
| 恶意 zip / zip bomb | `limits.maxInputBytes/maxUncompressedBytes/maxEntries`；`get_file_meta` 预检 |
| 任意本地文件读取 | 只接受「文件树相对路径 + 当前根目录」拼出的绝对路径；不接受文档内容/URL 参数；asset 协议本身有 `SafePathBuf`。注：`assetProtocol.scope` 当前是 `**`，属既有配置，本功能**不扩大** scope；若要收紧需单独立项评估图片/视频/EPUB 链路 |
| 宏病毒（`.pptm`） | 库不执行 VBA；`.pptm` 仅按 OOXML 数据解析；不调用任何 Office/COM |
| 超链接钓鱼 | 只放行 `http/https`，走系统浏览器，不在应用内打开 |
| 加密/密码保护的 PPT | 库会走 protected view / 密码提示；我们不提供绕过；失败则文本降级 |
| 导出写盘 | 只写「系统保存对话框选定的路径」；`write_file_base64` 复用 `is_path_safe`；不自动写知识库根目录；不覆盖源 PPTX |
| 导出下载捕获 | 只在导出期间替换 `URL.createObjectURL` 并拦截 `a[download]` click；`finally` 恢复，不影响应用其他下载/链接 |
| 导出内容泄露 | 导出路径不写入浏览历史、日志、AI 上下文；成功提示只显示文件名 |
| CSP 收紧（未来） | 当前 `csp:null`。若将来加 CSP，需要 `style-src 'unsafe-inline'`（库注入样式）或改为 `styles.css` `<link>`；实施时在方案里登记 |
| 供应链/升级 | 版本**精确锁定**（`4.8.0`，不带 `^`）；升级必须跑 POC 矩阵并 diff NOTICE/依赖 |

### 6.7 错误与降级矩阵

| 场景 | 判定 | 界面文案 | 动作 |
|---|---|---|---|
| 文件 > 100MB | `get_file_meta.size` | 「文件较大（xx MB），已用文本模式打开」 | 直接 `renderConvertedDocFile` |
| 文件 50–100MB | `get_file_meta.size` | 「文件较大（xx MB），渲染可能较慢」 | 继续渲染 / 文本视图 |
| asset fetch 404/403 | `!res.ok` | 「无法读取文件（可能已被移动或删除）」 | 重试 / 文本视图 |
| fetch 超时 | 30s | 「读取文件超时」 | 重试 / 文本视图 |
| ZIP 损坏 / 非 PPT | `onError` | 「PPT 文件损坏或格式不受支持」 | 文本视图（anydoc 若也失败则显示原错误） |
| 加密 / 需要密码 | `onError` | 「文件已加密，暂不支持预览」 | 文本视图（通常也失败，提示用 PowerPoint 打开） |
| 解析超时 | 90s 看门狗 | 「解析超时，文件可能过大或结构复杂」 | 重试 / 文本视图 |
| 0 页 / 空文件 | `onLoad.slideCount===0` | 「演示文稿没有可显示的幻灯片」 | 文本视图 |
| 部分元素渲染失败 | 库兼容性警告 | 顶部黄色提示条（不阻塞） | 继续显示 + 「文本视图」 |
| 切文件时旧请求返回 | 世代号不匹配 | 无 | 静默丢弃 |
| 导出时没捕获到 Blob | `captureExport` 返回空 | 「导出失败：未捕获到生成文件」 | 重试；仍失败则提示升级适配 |
| 用户在保存对话框取消 | `dialog.save` 返回 null | 无 | 静默返回，保持预览 |
| 写盘失败（权限/磁盘满） | `write_file_base64` 返回 Err | 「导出失败：无法写入所选路径」 | 重试 / 换路径 |
| PDF 矢量导出失败 | `exportPdf` 抛错 | 「矢量导出失败，改用兼容模式…」 | 自动重试 `mode:'pictures'` |
| 导出被用户取消 | `AbortController.abort()` | 「已取消导出」 | 清理遮罩、保留预览 |
| 100MB deck 导出内存不足 | 导出抛错/OOM | 「导出失败：内存不足，建议先关闭其他大文件」 | 提示文本视图或减少页数 |

> 降级不是「失败提示」，而是**功能路径**：文本视图必须始终可用，因为 `CONVERTED_DOC_EXT_SET` 保留 PPT 扩展名。

### 6.8 与索引 / 检索 / AI 的一致性

- **索引/检索/AI 链路零改动**：`DocumentLoader`、anydoc、`document_preview`、`read_document`、转换缓存都不动。
- 导出新增 **1 个写盘命令**（`write_file_base64`），不参与索引、不改变文档内容。
- PPT 仍然按 Markdown 入库，检索/图谱/问答结果不变。
- 文本视图调 `renderConvertedDocFile`，与索引共用同一份转换结果（缓存命中时 0.79µs 级）。
- **禁止**为了「渲染更快」在前端用 JSZip 自己解析 PPT 文本——那会形成第二套文本来源，破坏「唯一入口」契约。

### 6.9 字体与保真度（必须提前对齐预期）

| 项 | 现状 | 处理 |
|---|---|---|
| 中文字体 | PPTX 通常不嵌入中文字体，只记字体名 | 用系统字体（Windows 微软雅黑/等线/宋体；macOS PingFang/黑体）近似；**不联网下载** |
| 嵌入字体 | 库支持 `fonts` 选项传入宿主字体；PPTX 嵌入字体解析待 POC | 首期不传；POC 记录哪些 deck 偏差明显 |
| 动画/切换 | 库做近似或静态呈现 | 文档中注明「动画为近似预览」；兼容性提示保留 |
| 3D / SmartArt / 图表 | 部分近似；无 `three` 时 3D 关闭 | 依赖 `three` 的部分不打包，失败降级为静态近似 |
| 文本换行 / 自动缩放 | 与 PowerPoint 算法有差异 | 接受；在顶栏 tooltip 注明「预览效果以 PowerPoint 为准」 |
| 4:3 / 16:9 / 自定义画布 | 库按 `canvasSize` 适配 | 验证两种比例 + 竖版 |

---

### 6.10 导出 PDF / PNG（落盘）

#### 6.10.1 能力与输出

| 功能 | 库 API | 输出 | 默认文件名 |
|---|---|---|---|
| 导出 PDF（整份） | `viewer.exportPdf({ onProgress, signal, mode, onReport })` | `application/pdf` | `<basename>.pdf` |
| 导出当前页 PNG | `viewer.exportSlidePng(currentIndex)` | `image/png`（2x） | `<basename>-第<N>页.png` |

- PDF 默认 **矢量**（文字可选中、体积小）；`onReport` 会说明哪些效果被近似/字体被替换，界面提示一次。
- 若矢量导出抛错，自动重试 `mode: 'pictures'`（逐页栅格，兼容优先），并提示「已用兼容模式导出」。
- 隐藏页默认不导出（与 PowerPoint「另存为 PDF」默认一致）；「包含隐藏页 / 页码范围」放 Phase 2。
- 当前页 PNG 用库默认 2x；暂不提供 1x/4x UI。
- **全部页 PNG / 页码范围 / 包含隐藏页**：Phase 2（Q7）。首期不做，避免逐页弹保存框；如要做，用 zip 打包或一次目录选择。

#### 6.10.2 为什么需要「受控下载捕获」

`exportPdf` / `exportSlidePng` 都不会返回 Blob，也没有 download hook：PDF 走 jsPDF 的 `saveAs`（blob URL），PNG 走库内 `downloadDataUrl`（**data URL**）。Tauri 主窗口是配置创建，拿不到 `WebviewBuilder::on_download`。因此：

1. 导出期间临时替换 `URL.createObjectURL`，记录生成的 Blob；
2. 在 document 捕获阶段 + `HTMLAnchorElement.prototype.click` 两处拦截 `a[download]` 的 click（`preventDefault + stopPropagation`）；
3. 对 `href` 为 `data:` 的 anchor（PNG 路径），记录 data URL，导出结束后用 `atob` 转回 Blob；
4. 导出结束 `finally` 恢复原函数、移除监听；
5. 按 MIME 选目标（PDF 选 `application/pdf`，PNG 选最后一个 `image/png`）；
6. 没捕获到 → 明确报错「未捕获到生成文件，请重试或升级适配」，**不退回浏览器下载**（Tauri 里会落到默认下载目录且不可控）。

```js
async function captureExport(run, expectType) {
  const captured = [];
  const origCreate = URL.createObjectURL;
  const origAnchorClick = HTMLAnchorElement.prototype.click;
  const onClick = (e) => {
    const a = e.target?.closest?.('a[download]');
    if (a && String(a.href).startsWith('blob:')) { e.preventDefault(); e.stopPropagation(); }
  };
  URL.createObjectURL = function (obj) {
    const url = origCreate.call(URL, obj);
    if (obj instanceof Blob) captured.push({ url, blob: obj, type: obj.type });
    return url;
  };
  HTMLAnchorElement.prototype.click = function () {
    if (this.download && String(this.href).startsWith('blob:')) return;   // 拦 .click()
    return origAnchorClick.call(this);
  };
  document.addEventListener('click', onClick, true);                     // 拦 dispatchEvent
  try {
    await run();
    // jsPDF 的 saveAs 把 a.click() 放进 setTimeout(0)，必须再等一个宏任务，
    // 否则 finally 先恢复补丁 → 拦截失效、真的触发浏览器下载。
    await new Promise(r => setTimeout(r, 80));
  } finally {
    URL.createObjectURL = origCreate;
    HTMLAnchorElement.prototype.click = origAnchorClick;
    document.removeEventListener('click', onClick, true);
  }
  return captured
    .filter(x => (!expectType || x.type === expectType) && x.blob.size > 0)
    .pop();   // 下载 blob 在导出末尾创建，取最后一个匹配项
}
```

> 为什么取「最后一个」而不是「最大」：导出过程中可能为幻灯片里的图片/瓦片创建临时 Blob；最终下载用的 Blob 是最后生成的。若库升级后顺序变化，用「最大体积」兜底并补契约测试。
>
> **延迟恢复**是硬要求：jsPDF 的 `saveAs` 在 `setTimeout(0)` 里才点 anchor；不等待就会漏掉拦截，浏览器真的开始下载（Tauri 下落到默认下载目录，不可控）。

> 这是对 **4.8.0 实现**的适配层，不是稳定契约。升级库必须跑「导出 POC」；若实现改为返回 Blob 或提供 hook，应立刻删掉这层补丁。

#### 6.10.3 落盘

1. `const p = await window.__TAURI__.dialog.save({ defaultPath, filters })`；用户取消 → 静默返回。
2. `const b64 = await blobToBase64(blob)`（`FileReader`，取 `data:*;base64,` 之后的部分；分块避免 `String.fromCharCode.apply` 栈溢出）。
3. `invoke('write_file_base64', { path: p, content: b64 })`（**新增命令**，见 §8）。
4. 成功：`showNotification('✓ 已导出…')` + `invoke('show_file_dir_window', { path: p, isFile: true })`（复用 `export.js` 既有惯例）。
5. 失败：错误提示、保留预览；不写临时文件到知识库根目录。

**为什么新增 `write_file_base64` 而不是复用 `write_file_binary`**：后者参数是 `Vec<u8>`，走 JSON 数组；20MB PDF 会变成约 70MB 字符串。base64 只约 27MB，且 `base64` crate（`0.22`）已是依赖，命令实现约 10 行：`is_path_safe` → `create_dir_all(parent)` → `STANDARD.decode(content)` → `fs::write`。

#### 6.10.4 进度、取消、并发

- PDF：`onProgress(current, total)` 更新遮罩「正在导出 3/24…」；`AbortController` 取消；导出中禁用翻页/导出/切文件（或切文件先取消导出）。
- PNG：通常 <1s；转圈即可。
- 同一时间只允许一个导出任务（`_exporting` 锁）。
- **导出总超时**：PDF 5min、PNG 30s；超时 `abort()` + 强制走 `finally` 恢复下载补丁，避免补丁常驻。
- 导出完成/取消后释放 Blob 引用；blob URL 的 revoke 由库负责，我们只持有 Blob。

#### 6.10.5 性能与体积（预估，POC 校准）

| 场景 | 预估 |
|---|---|
| 10 页纯文字 PDF（矢量） | 1–3s，<1MB |
| 24 页图文 PDF（矢量） | 3–8s，1–5MB |
| 100 页 PDF（矢量） | 30–90s，10–40MB（可取消） |
| 当前页 PNG 2x | 0.3–1.5s，1–8MB |

- 导出是 CPU/内存峰值操作；100MB deck 导出前提示「建议先关闭其他大文件」。
- PDF 页数 >50 时强制显示进度 + 取消，不提供「后台导出」。

#### 6.10.6 安全与只读

- 导出只写「用户通过系统保存对话框选定的路径」；不自动写知识库根目录。
- 不修改源 PPTX；不调用 `save()` / `downloadPptx()`。
- `write_file_base64` 只接受绝对路径且 `is_path_safe`；不做目录遍历。
- 导出内容可能含敏感信息：不把导出路径写入浏览历史/日志。

---

## 7. 打包、依赖与许可证

### 7.1 三种可选路径

| 方案 | 做法 | 优点 | 缺点 | 适用 |
|---|---|---|---|---|
| **A. Vite + npm 依赖（推荐）** | `tauri/package.json` 加 `pptx-vanilla-viewer@4.8.0`；`main.html` 引一个 `type=module` 的 `pptx-preview.mjs`；模块内 `await import('./pptx-preview-engine.mjs')` | 无 13MB 生成物进 git；Vite 自动处理依赖图/CSS/代码分割；版本走 lockfile | 仅 Tauri 主链；`npm install` 多约 90 个包；Vite 需配 external | 首期 |
| **B. 预构建自包含 bundle 提交仓库** | `tools/pptx-viewer/build.mjs`（esbuild）产出 `css_js/vendor/pptx-vanilla-viewer/4.8.0/{viewer.mjs,styles.css,zh-CN.mjs,NOTICE}`；模块用相对路径 import + `<link>` CSS | Tauri/浏览器三份 HTML 都能用；构建目标独立（es2022）；离线最稳 | **+13.1MB 提交物**；升级 diff 不可读；需维护构建脚本 | 若要浏览器模式同步跟进 |
| **C. 运行时 esm.sh（样例做法）** | `import('https://esm.sh/...')` | 0 仓库体积 | 断网不可用；第三方供应链；版本漂移；隐私 | ❌ 不用于产品 |

**为什么不能直接 vendor npm 的 `dist/`**：`pptx-vanilla-viewer/dist/*.js` 把 `ooxml-ui/*`、`ooxml-core/*`、`lucide` 作为**裸模块**外部化（实测 `index.js` 与多个 chunk 均有 `from 'ooxml-ui/pptx'` 等），浏览器直接 `import` 会解析失败。样例之所以能跑，是 esm.sh 在服务端重新打包了依赖图。因此只有「Vite/Rollup 打包」或「预构建 bundle」两种正确姿势。

### 7.2 方案 A 的具体改动

```jsonc
// tauri/package.json（精确版本，不用 ^）
"dependencies": {
  "pptx-vanilla-viewer": "4.8.0"
}
```

```js
// tauri/vite.config.js
build: {
  rollupOptions: {
    // 只排除「不做」的可选能力：协作、3D、AI。
    // 导出依赖 jspdf / html2canvas-pro 必须打包（离线导出要用）。
    external: ['yjs', 'y-websocket', 'y-webrtc', 'three', 'ai'],
  },
},
```

```html
<!-- main.html 末尾，现有 classic script 之后 -->
<script type="module" src="./css_js/modules/pptx-preview.mjs"></script>
```

模块拆成两层，保证 **CSS 和 13MB 引擎只在首次打开 PPT 时加载**：

```js
// css_js/modules/pptx-preview-engine.mjs —— 只做「静态 import」，自身不用被页面直接加载
import 'pptx-vanilla-viewer/styles.css';      // Vite 把这个 async chunk 的 CSS 一并注入
export { createPptxViewer } from 'pptx-vanilla-viewer';
export { translationsZhCN } from 'pptx-vanilla-viewer/i18n/zh-CN';
```

```js
// css_js/modules/pptx-preview.mjs —— 页面启动就加载，但只有几 KB
const { createPptxViewer, translationsZhCN } = await import('./pptx-preview-engine.mjs');
```

> 不要在 `pptx-preview.mjs` 顶层写 `import 'pptx-vanilla-viewer/styles.css'`：那是静态导入，页面一启动就会拉 237KB CSS，违反「首屏 +0」。

**注意事项**：

1. `main.html` 的 classic script 读不到 module 的词法作用域——模块只通过 `window.MdPptxPreview` 暴露，主文件通过全局调用；不要互相引用变量。
2. Vite `build.target` 目前是 `['es2021','chrome105','safari13']`。实测 esbuild 降到 `es2019` 可正常打包（约 13.5MB），无顶层 await 报错；但 **safari13 不是真实运行基线**（库要求 Safari 16.4+）。POC 要在 WebView2 / WKWebView 实机确认。
3. **不能**把 `pptx-vanilla-viewer` 放进 `optimizeDeps.exclude`：它的传递依赖（`jszip`、`@xmldom/xmldom` 等）是 CJS，exclude 后浏览器侧裸 CJS 具名导出会报错（`jszip` 无 default、`xmldom` 无 DOMParser）。实际保留 Vite 默认预构建；dev 首次会预构建约 13MB（启动慢，生产不受影响）。
4. Vite 会把动态 import 拆成独立 chunk；需验证 **启动时没有 modulepreload 该 chunk**（首屏体积不回归）。
5. 包的 `optionalDependencies` 会顺带装 `three` / `y-webrtc` / `y-websocket`（node_modules 体积增加），但都在 `external` 里、不进最终产物。若在意 CI 安装体积，可评估 `npm ci --omit=optional`，但需先确认不影响其他依赖。
6. 包声明 `engines.node >= 22.3`；CI 用的是 `lts/*`（当前满足）。若将来 CI 固定到老 Node，`npm ci` 会告警（默认不阻断），但构建前应先升级。
7. **不要**把 `jspdf` / `html2canvas-pro` 加进 `external`：它们是导出必需依赖，必须随 chunk 打包；实测两项让 bundle 从 12.12MB 增到 13.13MB。
8. 源码在仓库根、依赖装在 `tauri/node_modules`；Vite 默认从 importer 向上找 `node_modules` 会找不到。`vite.config.js` 用精确 alias 把 `pptx-vanilla-viewer` 及子路径指到 `dist/`，并加了 `tauri/pptx-shims/` 把 Node 向 CJS `@xmldom/xmldom` 换成浏览器原生 `DOMParser/XMLSerializer`。

### 7.3 体积预算（实测，esbuild 原型，非 Vite 最终产物）

| 产物 | 原始 | gzip | 时机 |
|---|---|---|---|
| `pptx-vanilla-viewer` + `ooxml-ui/core` bundle | **12.12MB** | **4.04MB** | 首次打开 PPT 才加载 |
| 导出依赖 `jspdf` + `html2canvas-pro` | +1.01MB | +0.32MB | 首次导出才加载（Vite 可拆子 chunk） |
| **合计（含导出）** | **13.13MB** | **4.36MB** | 首次打开 PPT |
| 样式（库的 `styles.css`） | 237KB | ~30KB | 随 chunk/CSS 加载 |
| 中文词典 `zh-CN` | 494KB（4914 键） | ~150KB | 随 chunk 加载 |
| 首屏 | **+0** | +0 | 启动不加载 |

参考：`pptx-viewer-core` 单独 5.47MB min / 1.87MB gzip（无 UI/缩略图/放映/导出）。

> 13.13MB 是「含 jspdf + html2canvas-pro」的实测值；不含导出依赖时约 12.12MB。Vite 通常会把两个导出依赖拆成额外的 async chunk，所以**首次打开**只加载约 12.1MB，**首次导出**再加载约 1MB。对桌面应用是「一次性磁盘读取 + V8 解析」，预计 200–600ms。

### 7.4 许可证与 NOTICE

- `pptx-vanilla-viewer`：**Apache-2.0**，README 明确要求保留 `NOTICE`；
- 其依赖 `ooxml-core` / `ooxml-ui` 同为 Apache-2.0（ooxml 仓库）；
- 导出依赖 `jspdf`（MIT）、`html2canvas-pro`（MIT）；另有 `canvg` / `fast-png` / `utif` 等传递依赖，需一并登记；
- 打包进去的 `lucide`（ISC）、`jszip`（MIT）、`fast-xml-parser`（MIT）、`dompurify`（Apache-2.0/MPL-2.0 双许可）、`opentype.js`（MIT）等，需在 `docs/pptx-viewer/third-party-notices.md` 汇总；
- 实施时新增 `docs/pptx-viewer/third-party-notices.md` 或 `NOTICE-pptx-viewer.txt`，并在构建产物旁保留；
- 不裁剪 license header；Vite 构建保留 legal comments（默认 esbuild 会保留 `@license`）。

---

## 8. 改动清单（文件级）

| 文件 | 改动 | 说明 |
|---|---|---|
| `main.html` | 新增 `PPT_RENDER_EXT_SET`、`PPT_RENDER_ENABLED` | 放在 `CONVERTED_DOC_EXT_SET` 附近；上限常量放模块内，避免两处维护 |
| `main.html` | `renderFile()` 新增 PPT 分支（在 4648 提前 return **之前**） | 只传相对路径；不 `getFile()` |
| `main.html` | `previewFile()` 新增 PPT 分支（约 4781） | 防御性 |
| `main.html` | `renderPptxFile()` + `waitForPptxModule()` 新函数 | 拼绝对路径；等待 deferred module 注册；调模块；控制态；记录浏览 |
| `main.html` | `destroyEverything()` 增加 `Promise.resolve().then(() => MdPptxPreview?.destroy?.())` | 约 5966 的 `Promise.allSettled`；不能用裸调用（同步抛错会打断清理） |
| `main.html` | 末尾新增 `<script type="module" src="./css_js/modules/pptx-preview.mjs">` | Vite 构建入口 |
| `main.html` | 文本预览页对 PPT 扩展名显示「幻灯片视图」按钮 | **已实现**（`renderConvertedDocFile` 末尾） |
| `css_js/modules/pptx-preview.mjs` | **新增** | 数据获取、viewer 生命周期、顶栏、错误面板、导出捕获（blob + data URL）/落盘、`PPT_MAX_BYTES`、`PPT_EXPORT_ENABLED` |
| `css_js/modules/pptx-preview-engine.mjs` | **新增** | 仅供动态 import；静态引入库与 CSS，形成独立 async chunk |
| `css_js/main.css` | 新增 `.pptx-preview-*` 样式 | 宿主/顶栏/加载/错误面板/导出菜单/进度遮罩/文本切换条 |
| `tauri/package.json` / `tauri/package-lock.json` | 新增 `pptx-vanilla-viewer@4.8.0` | 精确版本 |
| `tauri/vite.config.js` | 精确 alias 指向 `tauri/node_modules`；`rollupOptions.external` 排除协作/3D/AI；保留 jspdf/html2canvas-pro | 见 §7.2 |
| `tauri/pptx-shims/xmldom.mjs` / `xmldom-grammar.mjs` | **新增** | 用浏览器原生 `DOMParser/XMLSerializer` 替代 Node 向 CJS `@xmldom/xmldom`，规避 dev 具名导出错误 |
| `tauri/src-tauri/src/commands/fs.rs` | **新增** `write_file_base64(path, content)` + 3 个单测 | base64 解码后二进制写盘；复用 `is_path_safe` + `create_dir_all` |
| `tauri/src-tauri/src/lib.rs` | `invoke_handler` 注册 `write_file_base64` | 与现有命令同处 |
| `tauri/src-tauri/src/core/document/filekind.rs` | 扩展现有测试：解析 `PPT_RENDER_EXT_SET` 并断言子集关系 | 测试已通过 |
| `docs/pptx-viewer/` | 本方案、`third-party-notices.md`、`README.md`、样例 | 评审/归档 |

**不改**：`index.html`、`index_cdn.html`、anydoc、`document_preview`、`support.js`（集合不变）；Rust 侧除新增 `write_file_base64` 外不动。

---

## 9. 测试与验收

### 9.1 自动化

| 测试 | 内容 |
|---|---|
| `cargo test filekind` | `PPT_RENDER_EXT_SET ⊆ CONVERTED_DOC_EXT_SET ⊆ DOC_EXT_SET`；`CONVERTED_DOC_RE` 不变 |
| `cargo test write_file_base64` | base64 解码正确、非法 base64 报错、路径不安全拒绝、父目录自动创建 |
| 构建产物检查 | `npm run build` 后：主 entry 体积不显著增大；存在独立的 PPT chunk；`main.html` 首次加载不 preload 该 chunk |
| 离线请求检查 | 用 WebView2 DevTools / 请求日志确认打开 PPT 时无 `fonts.googleapis.com`、无 `esm.sh` |
| 导出契约测试 | 固定版本下 `captureExport` 能捕获 PDF/PNG Blob；升级库后此测试先失败，强制适配 |
| 模块单元测试（可选） | 抽出「大小格式化 / 错误码映射 / URL 拼接 / base64 分块」纯函数，用 Node test 覆盖 |

### 9.2 手工矩阵（POC 与回归共用）

| # | 样本 | 关注 |
|---|---|---|
| 1 | 5MB / 20 页，文字+图片 | 基准：打开时间、版式、缩略图 |
| 2 | 纯图片型 PPTX（无文本框） | 是否能显示；文本视图是否几乎空白（预期） |
| 3 | 图表 / SmartArt / 表格 | 近似渲染与兼容提示 |
| 4 | 16:9 + 4:3 + 竖版 | 画布适配、缩放 |
| 5 | 中文（微软雅黑/宋体/等线） | 字体替换、换行、截断 |
| 6 | 内嵌视频/音频 | 是否播放、是否阻塞 |
| 7 | 动画 / 切换 | 近似/静态、是否报错 |
| 8 | `.pptm`（宏） | 不执行宏、正常渲染 |
| 9 | `.ppsx` / `.pptm` | 能否打开、只读 |
| 10 | legacy `.ppt` | **POC 关键项**；失败则移出渲染集合 |
| 11 | 加密 / 密码保护 | 提示、不崩溃、文本降级 |
| 12 | 损坏 ZIP / 改后缀 | 错误面板、文本降级 |
| 13 | 30MB / 50MB / 100MB / >100MB | 上限、内存、降级、确认框 |
| 14 | 1 页 / 100+ 页 | 缩略图性能、翻页 |
| 15 | 文件被移动/删除后重开 | 404 文案、重试 |
| 16 | 断网 | 无外部请求、正常渲染 |
| 17 | 加载中快速切文件/切视图 | 无竞态、无残留、无报错 |
| 18 | 同一文件重开 10 次 | 内存稳定、无实例泄漏 |
| 19 | 文本视图 ⇄ 幻灯片视图 | 状态保持、控制按钮正确 |
| 20 | 放映 + Esc + 窗口全屏 | 能进能出、无黑屏 |
| 21 | 文档内超链接 | 系统浏览器打开；`javascript:` 被拒 |
| 22 | 外部链接图片 | 默认阻止、无回连 |
| 23 | 导出 PDF：10 页纯文字 | 页数、体积、可选中文字、字体 |
| 24 | 导出 PDF：24 页图文 / 100 页 | 进度、取消、内存、耗时 |
| 25 | 导出当前页 PNG | 尺寸（2x）、清晰度、透明背景 |
| 26 | 导出时点取消 / 切文件 | 中断干净、无残留遮罩 |
| 27 | 保存对话框取消 | 不写文件、无报错 |
| 28 | 导出到只读目录 / 磁盘满 | 错误文案、可换路径 |
| 29 | 导出前后源 PPTX 哈希 | 源文件 mtime/size/hash 不变 |

### 9.3 性能门槛（参考机：Windows 11 / 16GB）

| 指标 | 门槛 |
|---|---|
| 5MB / 20 页冷打开（含 chunk 加载） | ≤ 1.5s |
| 20MB / 50 页冷打开 | ≤ 3.5s |
| 100MB deck 冷打开 | ≤ 12s（允许更慢，但要有进度/可取消） |
| 首次 chunk 解析+执行 | ≤ 800ms |
| 内存增量（5MB deck） | ≤ 250MB |
| 内存增量（100MB deck） | 实测记录；超过 800MB 标红 |
| 关闭 PPT 后残留 | ≤ 50MB |
| 连续切 10 个文件 | 内存不单调上涨 |
| 导出 10 页 PDF | ≤ 3s |
| 导出 24 页 PDF | ≤ 8s |
| 导出当前页 PNG | ≤ 1.5s |

### 9.4 回归清单

- 启动无新增网络请求、无 console error；
- md / pdf / xlsx / docx / epub 打开与预览不变；
- 搜索/图谱/历史记录里点 PPT，能进幻灯片模式；
- 文件树 active 状态、浏览记录、最后打开文件恢复正常；
- 切换视图后回来，不残留旧幻灯片 DOM；
- 导出后源 PPTX 的 mtime/size/hash 不变；
- 导出失败/取消后仍可继续翻页、切文件；
- `cargo test`、`npm run build`、`npm run tauri build` 全绿。

---

## 10. 风险与未决问题

### 10.1 风险表

| # | 风险 | 概率 | 影响 | 缓解 / POC |
|---|---|---|---|---|
| R1 | asset 协议 `fetch` 被 CORS/Origin 拦截 | 中 | 数据通路不可用 | POC 首项；失败改用 raw IPC 备选（`tauri::ipc::Response` 新命令） |
| R2 | legacy `.ppt` 实际不支持/效果差 | 中 | 老文件仍只能文本 | POC 用真实样本；失败则从渲染集合移除，只保留 OOXML |
| R3 | 中文字体/排版偏差明显 | 高 | 视觉不像 PowerPoint | 系统字体近似；兼容提示；关键客户样本验收 |
| R4 | 大 deck OOM / 卡死 | 中 | 应用假死 | 100MB 上限 + `limits` + 90s 看门狗 + 文本降级；>50MB 先确认 |
| R5 | 13MB chunk 体积 | 低（已接受） | 安装包变大 | Q4 已接受；后续可评估 core 精简方案 |
| R6 | 放映全屏与 Tauri 冲突 | 中 | 无法退出/黑屏 | POC；用 `enterFullscreen/exitFullscreen` 包一层 |
| R7 | 键盘快捷键冲突（翻页翻两次） | 中 | 体验差 | 只绑宿主 keydown；POC 后去重 |
| R8 | CSS 与全局样式冲突 | 低 | 应用其他页面被影响 | 库 CSS 已审计：选择器均为 `.pptxv` / `pptx-ui-*` / `[data-pptx-*]` 前缀（其余是 keyframes 百分比），无 `body/*` 重置、无 `url()`/`@font-face` |
| R9 | 库升级破坏 API/渲染/导出捕获 | 中 | 维护成本 | 精确锁版本；升级跑矩阵 + 导出契约测试；记录 CHANGELOG |
| R10 | 浏览器模式不覆盖 | 低（已确认） | 网页用户无此功能 | Q1 已确认不覆盖；后续若需要，改用预构建 bundle 方案 |
| R11 | macOS WKWebView < 16.4 | 低 | 老系统打不开 | 特性检测 + 自动文本降级 |
| R12 | 加密 deck 触发密码框，用户误以为可解密 | 低 | 困惑 | 文案明确「仅支持未加密预览」 |
| R13 | 导出下载捕获随库升级失效 | 中 | 导出不可用 | 锁版本 + 导出契约测试；失效时回退「自建 SVG→PNG→jsPDF」导出（POC 备选） |
| R14 | 100MB deck 解析/导出内存峰值 | 中 | 卡顿/崩溃 | >50MB 确认；导出前提示；看门狗；失败降级；实测记录内存 |
| R15 | 导出写盘 IPC 体积（base64） | 低 | 导出慢 | 20MB PDF base64≈27MB；测量后若 >3s 改为分块/流式写入 |
| R16 | 矢量 PDF 与屏幕渲染有差异 | 中 | 导出效果不一致 | `onReport` 提示近似；必要时用 `pictures` 兼容模式 |

### 10.2 已确认的决策与会后待定

| # | 问题 | 结论 |
|---|---|---|
| **Q1** | 浏览器模式（`index.html` / `index_cdn.html`）是否跟进？ | ✅ **不跟进**；只改 `main.html` |
| **Q2** | 只读是否确认？是否需要导出？ | ✅ **只读 + 导出 PDF / 当前页 PNG**；不做编辑/保存/GIF/视频 |
| **Q3** | 单文件渲染上限？ | ✅ **100MB**；>50MB 二次确认；>100MB 文本降级 |
| **Q4** | 安装包/仓库 +13MB 是否接受？ | ✅ **接受**；走 Vite 懒加载，不提交生成物 |
| **Q5** | legacy `.ppt` 是否必须？ | ✅ **按建议**：先 POC；不行就只留 OOXML |
| **Q6** | 默认模式与失败降级？ | ✅ **按建议**：默认幻灯片，失败自动文本并提示 |
| **Q7** | 导出范围：PDF 整份 + 当前页 PNG；是否要「全部页 PNG / 页码范围 / 包含隐藏页」？ | 待定（Phase 2）：当前实现只做整份 PDF + 当前页 PNG |
| **Q8** | 导出质量：PDF 默认矢量、PNG 2x；是否需要 1x/4x/自定义 DPI？ | 待定（Phase 2） |

---

## 11. 里程碑与工作量

| 阶段 | 内容 | 产出 | 人日 |
|---|---|---|---|
| **P0 可行性 POC** | 真实 Tauri 窗口内：asset fetch、离线、5/20/50/100MB、`.ppt`、字体、放映、键盘、CSS、**导出捕获 + write_file_base64** | POC 记录（附录 B）、Go/No-Go | 1.0 |
| **P1 MVP** | 路由分支、模块、只读顶栏、缩略图、错误面板、文本降级、销毁钩子、**导出 PDF/PNG + 保存对话框** | 可在 Tauri 打开并导出 PPT | 3.5 |
| **P2 打磨** | 放映/全屏、键盘、缩放记忆、文本⇄幻灯片、加载态、兼容提示、导出进度/取消/兼容模式 | 体验完整 | 2.0 |
| **P3 测试与文档** | 自动化守卫、手工矩阵、离线/安全/导出验收、NOTICE、用户说明 | 可发布 | 1.0 |
| **合计** | | | **7.5 人日**（不含评审与缓冲） |

> P0 不通过（例如 asset fetch 不通且 raw IPC 也不可行、`.ppt` 完全不可用、或导出捕获拿不到 Blob）→ 回到评审，改方案或缩范围，不进入 P1。

---

## 12. 回滚方案

1. **预览开关**：`const PPT_RENDER_ENABLED = true;`。改为 `false` 后，所有 PPT 扩展名回落到现有 `renderConvertedDocFile`，行为与上线前完全一致；模块与依赖可暂留，不影响启动。
2. **导出开关**：`const PPT_EXPORT_ENABLED = true;` 独立控制。导出出问题时只隐藏「导出」菜单，不影响预览。
3. **移除**：删分支 + 删 `<script type=module>` + 删模块文件 + 删 npm 依赖；`write_file_base64` 可保留（无副作用，也可一并删除）；后端无数据迁移。
4. **数据安全**：预览不写文件；导出只写用户选定路径；回滚不涉及用户数据。

---

## 13. 落地记录（2026-12-06）

### 13.1 已实现

| 模块 | 文件 | 说明 |
|---|---|---|
| 路由 | `main.html` | `PPT_RENDER_EXT_SET` / `PPT_RENDER_ENABLED`、`renderFile` / `previewFile` 分支、`renderPptxFile`、文本视图回切、`destroyEverything` 钩子 |
| 预览组件 | `css_js/modules/pptx-preview.mjs` | 只读 viewer、顶栏、错误/自动降级、导出（PDF/PNG）、导出补丁、保存对话框 |
| 引擎入口 | `css_js/modules/pptx-preview-engine.mjs` | 静态引入库 + CSS + 中文词典，形成独立 async chunk |
| 样式 | `css_js/main.css` | `.pptx-preview-*` / `.pptx-text-switch` |
| 构建 | `tauri/vite.config.js` | 精确 alias、`external` 排除协作/3D/AI、保留 jspdf/html2canvas-pro |
| 构建 shim | `tauri/pptx-shims/*.mjs` | 浏览器原生 `DOMParser/XMLSerializer` 替代 CJS xmldom |
| 写盘 | `tauri/src-tauri/src/commands/fs.rs` | `write_file_base64` + 单测；`lib.rs` 注册 |
| 守卫测试 | `tauri/src-tauri/src/core/document/filekind.rs` | `PPT_RENDER_EXT_SET ⊆ CONVERTED_DOC_EXT_SET ⊆ DOC_EXT_SET` |

### 13.2 POC 验证（Edge headless + Vite dev + 3 页 16:9 样本）

| 项 | 结果 |
|---|---|
| 幻灯片渲染 | ✅ 中文、缩略图、备注栏、翻页/缩放顶栏正常 |
| PDF 导出捕获 | ✅ `PDF_DONE`；mock `write_file_base64` 收到 102,112 字符 base64 |
| PNG 导出捕获 | ✅ `PNG_DONE`；mock 收到 178,908 字符 base64（data URL 路径） |
| 中文 locale | ✅ `messages: { 'zh-CN': translationsZhCN }` 后 UI 为中文 |
| 生产构建 | ✅ `npm run build` 通过；主 entry 17.8KB；PPT 引擎独立 chunk 9.1MB；HTML 无 modulepreload |
| Rust 测试 | ✅ `filekind` 15/15；`write_file_base64` 3/3 |

### 13.3 未验证 / 待实机

- **Tauri asset 协议 fetch**（CORS/Origin）——源码证据充分，但需实际启动应用验证；
- legacy `.ppt` 渲染与导出；
- 100MB 大文件内存/耗时；
- 放映全屏、键盘冲突；
- macOS WKWebView（Safari 16.4+）；
- `write_file_base64` 对大 PDF（>20MB）的写盘耗时。

### 13.4 与评审方案的偏差（均为落地必需）

1. **dev 不能 `optimizeDeps.exclude`**：`jszip`/`@xmldom/xmldom` 是 CJS，exclude 后浏览器裸具名导出报错；保留 Vite 默认预构建（dev 启动会预构建约 13MB，生产不受影响）。
2. **`@xmldom/xmldom` 换浏览器原生 shim**：新增 `tauri/pptx-shims/`；PPT 预览不依赖 add-in 清单严格解析。
3. **PNG 导出是 data URL 下载**（`downloadDataUrl`），不是 blob URL；`captureExport` 同时处理 `blob:` 与 `data:`，并把 data URL 转 Blob。
4. **`messages` 是 locale map**：`{ 'zh-CN': translationsZhCN }`，直接传扁平词典会回退英文。
5. **Vite 精确 alias**：源码在仓库根、依赖在 `tauri/node_modules`，需要把包及子路径指向 `dist/`。
6. **`viteStaticCopy` 排除两个 `.mjs`**：否则 dev 中间件把源码当静态文件返回，裸 import 不被重写。
7. **导出依赖不 external**：jspdf + html2canvas-pro 让 bundle 从 12.12MB 增到 13.13MB，Vite 可拆成首次导出才加载的子 chunk。

---

### 13.5 评审后的 UI 调整（2026-12-06）

| 需求 | 实现 |
|---|---|
| 导出遮罩覆盖整个软件界面（含侧栏/顶栏） | `.pptx-preview-export-mask` 从 `position:absolute` 改为 `position:fixed; inset:0; z-index:2147483000`；导出时 body 加 `pptx-exporting`，隐藏库自带 `pptx-ui-export-progress` 与 `pptxv-modal-backdrop`，避免双提示框 |
| 导出成功提示在右侧主界面水平/垂直居中 | 新增 `.pptx-preview-success`（root 内 `inset:0; flex; center`），成功消息含保存路径，2.6s 自动消失 |
| 顶栏按钮复用系统样式；放映橙色并放到文本视图之后 | 非下拉按钮统一 `btn btn-sm btn-primary`；放映用已有 `btn btn-sm btn-orange`；DOM 顺序 导出 → 文本视图 → 放映；不新增颜色 CSS |
| 顶栏 SVG 图标尺寸过大 | 新增 `.pptx-preview-bar .btn svg { width:14px;height:14px }`，翻页箭头 12px，覆盖全局 `.btn svg` 的 18px |`n| 放映模式隐藏底部工具栏的演示者视图图标 | 该工具栏是 Shadow DOM（页面 CSS 选不到），由 `ensurePresentToolbarPatch()` 向 `pptx-ui-present-toolbar` 的 `shadowRoot` 注入 `[data-pptx-present-control="presenter-view"]{display:none}` |

---

## 附录 A：模块骨架（示意，非最终代码）

```js
// css_js/modules/pptx-preview.mjs
const PPT_MAX_BYTES = 100 * 1024 * 1024;
let _gen = 0, _viewer = null, _ctrl = null, _host = null, _ro = null, _exporting = false, _fileName = '', _exportCtrl = null;

async function mount({ container, absPath, fileName, relPath, onTextFallback }) {
  destroy();                       // 先清旧实例（destroy 内部会 ++_gen）
  const gen = ++_gen;              // 本次世代号
  const root = document.createElement('div');
  root.className = 'pptx-preview-root';
  root.innerHTML = `<div class="pptx-preview-bar">…</div><div class="pptx-preview-stage"></div>`;
  container.replaceChildren(root);
  container.style.overflow = 'hidden';
  const stage = root.querySelector('.pptx-preview-stage');
  _host = container;
  _fileName = fileName;

  try {
    const meta = await window.__TAURI__.core.invoke('get_file_meta', { path: absPath });
    if (gen !== _gen) return;
    if (meta.size > PPT_MAX_BYTES) return onTextFallback('文件较大，已用文本模式打开');

    _ctrl = new AbortController();
    const timer = setTimeout(() => _ctrl.abort(), 30_000);
    const enginePromise = import('./pptx-preview-engine.mjs');   // 与 fetch 并行
    const res = await fetch(window.__TAURI__.core.convertFileSrc(absPath), { signal: _ctrl.signal });
    clearTimeout(timer);
    if (gen !== _gen) return;
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const bytes = await res.arrayBuffer();

    const { createPptxViewer, translationsZhCN } = await enginePromise;
    if (gen !== _gen) return;

    _viewer = createPptxViewer(stage, {
      source: bytes,
      editable: false, readOnly: true,
      showToolbar: false, showThumbnails: true,
      locale: 'zh-CN', messages: { 'zh-CN': translationsZhCN },
      googleFonts: false, allowExternalContent: false,
      limits: { maxInputBytes: PPT_MAX_BYTES, maxUncompressedBytes: 500 * 1024 * 1024 },
      onLoad: updateBar, onSlideChange: updateBar, onZoomChange: updateBar,
      onError: (msg) => showError(msg, onTextFallback),
    });
    await _viewer.loadFile(bytes);
  } catch (e) {
    if (gen === _gen) showError(e, onTextFallback);
  }
}

function destroy() {
  _gen++;
  try { _ctrl?.abort(); } catch {}
  try { _exportCtrl?.abort(); } catch {}
  try { _viewer?.destroy(); } catch {}
  _ro?.disconnect();
  _ctrl = _viewer = _host = _ro = _exportCtrl = null;
  _exporting = false;
  // 清 DOM、恢复 contentMain 的 overflow/position
}

async function exportPdf() {
  if (_exporting || !_viewer) return;
  _exporting = true;
  const ctrl = _exportCtrl = new AbortController();
  try {
    const cap = await captureExport(
      () => _viewer.exportPdf({
        mode: 'vector',
        onProgress: (c, t) => updateExportProgress(c, t),
        signal: ctrl.signal,
      }),
      'application/pdf',
    );
    if (!cap) throw new Error('未捕获到生成的 PDF');
    const baseName = (_fileName || '演示文稿').replace(/\.[^.]+$/, '');
    await saveBlob(cap.blob, `${baseName}.pdf`, 'pdf');
  } catch (e) { showExportError(e); }
  finally { _exporting = false; _exportCtrl = null; updateExportProgress(0, 0); }
}

async function exportPng() {
  if (_exporting || !_viewer) return;
  _exporting = true;
  try {
    const index = _viewer.getCurrentSlide?.() ?? 0;
    const cap = await captureExport(
      () => _viewer.exportSlidePng(index),
      'image/png',
    );
    if (!cap) throw new Error('未捕获到生成的 PNG');
    const baseName = (_fileName || '演示文稿').replace(/\.[^.]+$/, '');
    await saveBlob(cap.blob, `${baseName}-第${index + 1}页.png`, 'png');
  } catch (e) { showExportError(e); }
  finally { _exporting = false; }
}

async function saveBlob(blob, defaultName, ext) {
  const p = await window.__TAURI__.dialog.save({
    defaultPath: defaultName,
    filters: [{ name: ext.toUpperCase(), extensions: [ext] }],
  });
  if (!p) return;
  const b64 = await blobToBase64(blob);
  await window.__TAURI__.core.invoke('write_file_base64', { path: p, content: b64 });
  showNotification('✓ 已导出: ' + p, 'success');
  try { await window.__TAURI__.core.invoke('show_file_dir_window', { path: p, isFile: true }); } catch {}
}

window.MdPptxPreview = { mount, destroy, isActive: () => !!_viewer, exportPdf, exportPng };
```

---

## 附录 B：POC 记录

| 项 | 结论 | 证据 |
|---|---|---|
| asset fetch 是否通过（Windows/macOS） | ⏳ 待实机 | 源码证据：asset 协议 ACAO=window_origin；需启动 Tauri 验证 |
| 5MB/20 页冷打开耗时 | ⏳ 待填 | 本次样本 33KB / 3 页 |
| 内存增量 | ⏳ 待填 | 任务管理器/DevTools |
| legacy `.ppt` 是否可渲染 | ⏳ 待填 | 需真实 `.ppt` 样本 |
| 中文排版偏差 | ✅ 基本通过 | 3 页 16:9 样本（微软雅黑/宋体）在 Edge 渲染正常 |
| 离线是否 0 外连 | ✅ 代码/审计通过，抓包待实机 | `googleFonts:false`；库 CSS 0 个 `url()`/`@font-face` |
| 放映/全屏/Esc | ⏳ 待实机 | 代码路径已接 `enterPresentation`/`exitPresentation` |
| 样式是否污染全局 | ✅ 基本通过 | 截图对比：库样式限定 `.pptxv` / `pptx-ui-*` / `[data-pptx-*]` |
| 13MB chunk 首次加载/解析 | ✅ 构建通过，实机耗时待填 | 主 entry 17.8KB；引擎独立 9.1MB chunk；无 modulepreload |
| 文本降级是否一致 | ⏳ 待实机 | 自动降级路径已在错误 POC 触发；未走真实 anydoc |
| 导出捕获 PDF Blob 是否成功 | ✅ 通过 | `PDF_DONE`；mock 写盘 102,112 字符 base64 |
| 导出捕获 PNG Blob 是否成功 | ✅ 通过 | `PNG_DONE`；mock 写盘 178,908 字符 base64（data URL） |
| `write_file_base64` 20MB PDF 写盘耗时 | ⏳ 待填 | 单测覆盖正确性，未测大文件 |
| 100MB deck 打开 + 导出内存峰值 | ⏳ 待填 | 无 100MB 样本 |
| 导出前后源文件 hash | ⏳ 待实机 | mock 未写真实文件；代码不调用 save() |
