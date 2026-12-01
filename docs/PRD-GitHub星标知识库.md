# PRD：GitHub 星标知识库（Star 仓库卡片管理 · 知识化入库 · 小助手问答）

> **状态**：草案 v0.2（待评审）　**最后更新**：2026-12
> **目标版本**：mdgo v1.2
> **产品负责人 / 评审人**：（待填）
> **关联文档**：`docs/目录索引.md`（本文档已登记为「产品与规划」分类）、`docs/书签导入与富化设计.md`、`docs/PRD-小助手文档Agent.md`、`docs/Agent Git 只读能力重构方案.md`、`docs/混合检索技术设计.md`、`docs/云盘同步可行性与产品需求调研.md`
>
> **一句话定义**：关联 GitHub 账号，把用户 star 的仓库同步为可浏览、可分类、可搜索的**卡片列表**，并作为继「书签」之后**第二个非文件 Knowledge Asset** 入库（README/深度文档知识化），让**主 Agent 通过 `search_github_stars / get_github_star` 检索使用**；星标页本身只做同步、整理与知识化，**不设页内问答入口**（2026-12 修订）。

---

## 0. 评审要点（Checklist）

- [ ] 定位：GitHub Stars = 第二个非文件 Knowledge Asset，端到端复刻书签六挂接点，**不进**文件 `source_kind`/文档索引管线（§4）
- [ ] 账号安全：PAT/OAuth token 只进 Rust 侧系统钥匙串（keyring），不落前端、不入知识库目录（§9）
- [ ] 知识化范围分级：元数据摘要 → README → 深度文档，默认只做前两级，成本可控（§7.1 P0-5）
- [ ] 右侧小助手：**复用 DocAgent 停靠栏** + 新增「GitHub Stars」检索开关，不在卡片页再造一个问答框；三处硬假设放行不破坏文件视图既有行为（§6、§6.4）
- [ ] 检索增强（书签 + Stars 双工具）与 **SOLID 开发要求**确认（§5.2、§7.2 P1-8）
- [ ] P0 范围与验收标准可执行（§7）
- [ ] Web/Tauri 功能分级与降级策略明确（§8）

---

## 1. 背景与目标

### 1.1 背景

1. **GitHub star 是开发者最重的知识收藏，却是"死数据"**。数百上千个 star 散落在 GitHub 列表页：无法本地检索、无法语义问答、无法与笔记知识库互通、无法沉淀为自己的知识资产。
2. **市面产品解决了"管理"，没解决"知识化"**。对标产品（GitHub Stars Manager，见 §15 截图拆解）做到了卡片列表 + AI 分析摘要 + 分类，但停留在"管理工具"层面：不入库、不可被 AI 问答引用、与个人知识库割裂。
3. **mdgo 已具备全部底层能力**。书签已走通"导入 → LLM 富化 → 向量化 → 混合检索 → Agent 只读工具 → 小助手检索开关"的完整链路（`core/knowledge/bookmark/`，被定位为"第一个非文件 Knowledge Asset"）；RAG 问答、DocAgent 停靠栏、Skill 引擎、本地嵌入模型均为现成资产。GitHub Stars 是这条链路的**天然第二个接入源**。
4. **用户原始诉求**：关联 GitHub 账号 → star 仓库像对标产品那样列出来 → 作为知识库新类别关联入库 → 在 Agent 中查看使用 → 主页面卡片列表右侧激活已有 Agent 小助手问答，"就像书签一样"。

### 1.2 目标

1. **星标资产化**：一键关联 GitHub 账号，同步全部 star 仓库为卡片列表，支持分类、筛选、搜索、整理。
2. **知识化入库**：抓取仓库 README/文档摘要，复用解析→分块→向量+BM25 管线入库，成为知识库**新类别「GitHub Stars」**，进入知识库大屏统计。
3. **Agent/小助手可用**：小助手（DocAgent）与主 Agent 均可检索星标知识并**引用溯源**到具体仓库。
4. **卡片列表右侧激活小助手**：在星标卡片页就地唤起既有小助手停靠栏问答，支持"选中卡片作为上下文"。

### 1.3 非目标（v1.2）

- **不做 GitHub 客户端**：不实现 Issue/PR 管理、完整 star/unstar 管理工具（仅保留"从链接批量 Star"轻量动作）。
- **不做代码级深度问答**：浅克隆仓库 + 代码索引 + `git_*` 工具问答列为 P2 探索项，v1 只做 README/文档级知识化。
- **不做多平台**（GitLab/Gitee/OSChina）：架构上 Provider 化留口，v1 只接 GitHub。
- **不做推荐/发现/社交**：不引入"发现好仓库"等外部推荐流，保持本地优先。
- **不做 Release 订阅提醒**（2026-12 评审裁剪）：仅保留 Release Notes 入库（P1-6），不做订阅列表与更新通知。

### 1.4 需求挖掘地图（增值点）

> 用户诉求之外，从对标产品 + 现有能力复用角度挖掘出的增值需求，已折算进 §7 各优先级：

| # | 挖掘点 | 价值 | 落点 |
|---|---|---|---|
| M1 | **AI 富化管线复用**（对标"AI已分析"徽标）：一次 LLM 调用产出 `summary/category/tags`，"AI 分析内容/原始描述"双视图 | 列表可扫读性与分类自动化 | P1-1 |
| M2 | **待整理收件箱**：新 star 默认进「待整理」，富化后归类，解决"star 完就忘" | 整理工作流闭环 | P1-2 |
| M3 | **三级知识化**：元数据摘要 → README → docs/Release Notes 深度文档，按需升级 | 1500 仓库全量索引成本可控 | P0-5 / P2-3 |
| M4 | **引用溯源**：小助手回答附"仓库卡片引用"，点击跳卡片/仓库 | 问答可信度（对齐 DocAgent 溯源设计） | P1-5 |
| M5 | **Release Notes 入库 + 增量保鲜**：仓库发新版 → Release Notes 入库、重新富化（订阅提醒已评审裁剪） | 星标知识"活"起来 | P1-6 / P1-7 |
| M6 | **增量同步与失效**：`starred_at` 增量 + README 变更检测（ETag/commit SHA）→ 只重建受影响条目 | 持续保鲜、降低索引成本 | P1-7 |
| M7 | **跨来源统一问答**：书签 + Stars + 文件文档混合检索（复用 DocAgent-P2 多源聚合模式） | 知识库一体化体验 | P2-5 |
| M8 | **离线可用**：列表与摘要缓存在本地 SQLite，断网可浏览可问答（基于已入库内容） | 本地优先承诺 | §10 |
| M9 | **检索能力增强**：书签 + Stars 双工具混合检索、查询理解、结构化过滤/facet、高亮溯源 | 搜索"更强大、全面" | P1-8 |

---

## 2. 术语表

| 术语 | 定义 |
|---|---|
| 星标仓库（Star Repo） | 用户在 GitHub 上 star 过的仓库，本功能的知识单元 |
| Knowledge Asset（知识资产） | 不以"文件"形态存在、但可向量化并被检索的知识实体（现有：书签；新增：星标仓库） |
| 富化（Enrichment） | LLM 从原始内容生成 `summary/category/tags` 的流水线（沿用书签三阶段：抓取→总结→向量化） |
| 三级知识化 | 仓库知识深度分级：L1 元数据摘要 / L2 README / L3 深度文档（docs/、CHANGELOG、Release Notes） |
| 待整理（Inbox） | 新同步且未归类的星标仓库收件箱 |
| 小助手（DocAgent） | 右侧停靠栏文档问答组件（见 `docs/PRD-小助手文档Agent.md`），本功能复用其宿主 |
| 溯源（Citation） | 问答答案附带来源仓库/文档定位，可点击跳转 |
| 同步游标 | 上次成功同步时间/ETag 集合，用于增量同步 |
| SearchService | 书签/Stars 共享的统一检索服务（单一事实源），见 §5.2、P1-8 |

---

## 3. 用户与场景

### 3.1 目标用户

- **主力**：开发者/研究者，GitHub star 数百到数千，用 mdgo 管理本地笔记与文档，希望"star 过的仓库能被问出来、用起来"。
- **次要**：技术管理者/AI 从业者，需要快速盘点"我收藏过哪些 MCP/Agent/效率工具类仓库"并横向比较。

### 3.2 场景表

| # | 场景 | 描述 |
|---|---|---|
| S1 | 首次关联与同步 | 设置页粘贴 PAT（或 OAuth 授权）→ 连接测试 → 首次同步 1286 个仓库元数据 → 卡片列表呈现，同步状态"星标已同步" |
| S2 | 浏览与筛选 | 按分类/语言/标签/排序浏览卡片；关键词实时搜索；语义搜索"离线优先的笔记应用" |
| S3 | 新 star 整理 | 新 star 进「待整理」→ 后台 AI 富化出摘要/标签/建议分类 → 批量确认归类 |
| S4 | 小助手问答（全局） | 打开小助手，勾选「GitHub Stars」检索开关，问"我 star 过哪些 MCP 相关仓库？各适合什么场景？"→ 答案带仓库引用 |
| S5 | 卡片页就地问答 | 星标卡片页右侧激活小助手，选中 2-3 张卡片 → "这几个仓库哪个更适合做 XX？"→ 以选中卡片为上下文回答 |
| S6 | 仓库更新 | 同步检测到仓库发新版/有更新 → Release Notes 入库并重新富化 → 详情抽屉版本时间线可查，小助手可回答"X 最近有什么变化" |
| S7 | 知识库大屏 | 知识库总览出现「GitHub Stars」资产卡（条目数、向量数、待整理数） |
| S8 | 网页版降级 | 网页版可浏览本地缓存的卡片列表与详情，同步/入库/问答按钮置灰并提示"桌面版可用" |

---

## 4. 与现有功能的分工与护栏

### 4.1 一句话分工

**书签 = 网页知识资产；GitHub Stars = 代码仓库知识资产；文件文档 = 本地文档知识资产。** 三者互不替代，检索层聚合。

### 4.2 差异对照表

| 维度 | 书签 | **GitHub Stars（新）** | 文件文档 | Git 记录 |
|---|---|---|---|---|
| 形态 | URL | 仓库（元数据+README） | 文件 | 本地仓库历史 |
| 存储 | SQLite `bookmarks` | SQLite `github_stars`（新） | 文件系统 | 不入库 |
| 向量化 | `bookmark_vectors` | `github_star_vectors`（新） | `vectors` | 无 |
| 富化 | 抓网页→LLM 总结 | GitHub API→LLM 总结 | 无（原生内容） | 无 |
| Agent 工具 | `search_bookmarks`/`get_bookmark` | `search_github_stars`/`get_github_star`（新） | `kb_search`/`code_lookup` | `git_log` 等只读 |
| 小助手开关 | doc-qa「书签」 | doc-qa「GitHub Stars」（新） | 默认主检索 | 无 |

### 4.3 护栏

1. **不进文件索引管线**：星标仓库走独立表 + 独立向量表（沿用 `bookmark/vector.rs:3-4` 的决策——独立建表避免被文档扩展名过滤误伤），不改 `filekind.rs` 注册表，不占 `source_kind`。
2. **token 不出 Rust**：GitHub PAT/OAuth token 只存系统钥匙串（keyring，service 建议 `mdgo-github`），GitHub API 调用全部在 Rust 侧 `reqwest` 完成（对齐云同步"网络请求全在 Rust 侧"惯例）。
3. **Agent 只读**：Agent 侧 GitHub 工具只读不写；star/unstar 等写操作仅存在于 UI 层且需显式确认。
4. **LLM 富化成本闸门**：富化只对「待整理/新增」条目自动触发，全量重富化需手动；单条富化失败进入 `failed` 终态不重试风暴。
5. **内容可信边界**：README/描述为不可信外部文本，进入 prompt 时按数据区标注隔离，防提示注入（对齐 DocAgent 安全边界）。
6. **不污染用户笔记目录**：仓库正文快照默认只存 `.mdgo/` 内部（DB/向量库）；若实现"生成 Markdown 快照"选项，落独立虚拟目录并默认排除在文件索引外（决策点见 §14-D1）。

---

## 5. 总体架构（组件化）

```mermaid
flowchart LR
  subgraph Rust侧["Rust 侧（Tauri commands）"]
    GH[GitHub API Provider<br/>REST/GraphQL · ETag · 限流退避] --> SYNC[githubstars_sync<br/>增量同步]
    SYNC --> DB[("SQLite github_stars<br/>{dir}/.mdgo/mdgo.db")]
    EN[富化 Worker<br/>抓取README→LLM总结→向量化] --> DB
    EN --> VDB[("LanceDB github_star_vectors")]
    KEY[(keyring<br/>mdgo-github token)]
    GH -.token.-> KEY
  end
  subgraph 前端["前端"]
    UI[星标卡片页<br/>分类栏+卡片列表+筛选] --> ADP[window.__mdgoGithubStars<br/>adapters/githubstars.js]
    QA[DocAgent 小助手停靠栏<br/>「GitHub Stars」检索开关] --> ADP
    AG[主 Agent 页] --> T1[search_github_stars<br/>get_github_star]
  end
  ADP <--> SYNC
  ADP <--> EN
  QA --> SEARCH[SearchService<br/>关键词+向量+BM25 混合]
  T1 --> SEARCH
  SEARCH --> DB & VDB
```

**分层职责**：

1. **同步层** `core/knowledge/githubstars/sync.rs`：GitHub REST（`/user/starred`，100/页）或 GraphQL（`starredRepositories` connection）拉取；`If-None-Match`/`starred_at` 增量；限流感知（`X-RateLimit-Remaining`）+ 指数退避；unstar 条目软删归档。
2. **资产层** `core/knowledge/githubstars/mod.rs`：实体 + Store + 建表（字段见 §8 数据模型），镜像 `bookmark/` 模块布局（`mod.rs/importer.rs/enrichment.rs/search.rs/vector.rs`）。
3. **知识化层** `enrichment.rs`：三阶段流水线沿用 `core/knowledge/bookmark/enrichment.rs`（并发抓取→LLM 一次调用产出 summary/category/tags→批量向量化 upsert）；抓取源改为 GitHub API（README endpoint `repos/{owner}/{repo}/readme`，Accept raw）。
4. **检索层** `search.rs`：接入统一 **SearchService**（书签/Stars 共享，能力见 P1-8：关键词 + 向量 + BM25 混合、过滤、facet）；跨源聚合沿用 DocAgent-P2"检索层聚合"模式。
5. **命令/适配层**：命令族 `githubstars_*`（镜像 `commands/bookmark.rs`：`_sync/_list/_search/_stat/_get/_enrich_start/_settings`）+ 前端适配 `tauri/src/adapters/githubstars.js` 暴露 `window.__mdgoGithubStars`。
6. **展示层**：`toggleDashboardGithubStarsView` 卡片页（镜像书签页 `main.html:18092/18207/18234`）+ 菜单 `type:'C'` 登记 + `toggleFile` 路由 + Agent `open-ui` 页面枚举追加。

### 5.1 Agent 工具/技能接入（三条路径，按成本排序）

| 路径 | 方式 | 成本 | 适用 |
|---|---|---|---|
| A. ExternalHttpTool | `%APPDATA%/com.mdgo/agent_tools.yaml` 配置 `ExternalToolDef` 直连 GitHub REST（`core/agent/external_tools.rs`），零 Rust 代码 | 极低 | P0 快速验证 |
| B. MCP | 接现成 GitHub MCP server（`mcp_<server>_<tool>` 注册） | 低 | 用户已有 MCP 生态 |
| C. 原生 Rust 工具 | `loop_tools.rs` 新增 `search_github_stars`/`get_github_star` → `build_loop_tool_registry` 注册 → 同步 `BASE_TOOLS`/`ALLOWED_TOOLS`/`read_only_tool_set` → 新建 `skills/github-stars/SKILL.md`（`tools:[...]` + `triggers:[星标, star, GitHub 收藏]` 关键词自动激活） | 中 | **P0 正式能力**（推荐） |

- 路径 C 的接线清单直接照抄 `docs/Agent Git 只读能力重构方案.md` §7.2/§7.3（`git_*` 五工具就是这条流水线加的），工具契约对齐：`concurrency_safe=true`、25s 超时、只读。
- P0-6 交付以路径 C 为准；路径 A 可作为零代码先行验证手段（注意其鉴权头不落盘明文）。
- **明确不走**"克隆 star 仓库再本地问答"：Agent Git 只读方案明确排除网络操作（fetch/pull/push），克隆需新增网络能力（见 P2-3），v1 以 GitHub API 取内容入库 + RAG 问答为现实路线。

### 5.2 技术方案与开发要求（SOLID）

> **评审要求：本功能开发全程遵循 SOLID 原则。** 落到本模块的具体约束如下，实现评审时逐条对照：

| 原则 | 落地要求 |
|---|---|
| **S** 单一职责 | `githubstars/` 模块拆分 sync / asset(mod) / enrichment / search / vector 五个单元，各自单一职责（镜像 `bookmark/`）；页面渲染、检索服务、Agent 工具三者不互相混杂；书签与 Stars 的**检索逻辑收敛到统一 SearchService**，各自只保留数据访问差异 |
| **O** 开闭 | GitHub 接入走 `GitHubProvider` trait（REST/GraphQL 为两个实现；未来 GitLab/Gitee 只加实现、不改调用方）；检索策略（关键词/向量/混合）注册式扩展；新增过滤器/字段走参数对象化，不改既有函数签名 |
| **L** 里氏替换 | `SearchProvider`/`Enricher`/`VectorStore` 各实现满足同一契约：`search_bookmarks` 与 `search_github_stars` 输入输出 schema 同构，可互换被上层聚合（跨来源统一问答 P2-5 依赖此性质） |
| **I** 接口隔离 | Agent 工具 schema 精简分组（query/filters/sort/page），不暴露内部大对象；`githubstars_*` 命令按 sync/list/search/enrich/settings 分组，前端适配器只依赖所需方法；doc-qa 注入只接收"标题+摘要+URL"窄接口 |
| **D** 依赖倒置 | 业务逻辑依赖 `GitHubApi`/`Embedder`/`LlmClient`/`VectorStore`/`Clock` 抽象 trait，实现注入；前端依赖 `window.__mdgoGithubStars` 适配层接口而非具体命令名，便于 mock 测试与网页版降级实现 |

工程规范补充：

1. 目录结构与测试镜像 `bookmark/`（单元测试 + 契约测试，如 `allowed_tools_cover_registry` 式编译期断言）；工具注册同步 `BASE_TOOLS`/`ALLOWED_TOOLS`/`read_only_tool_set` 清单。
2. 错误类型化（thiserror），核心路径无 panic；网络/LLM/向量化全程可超时可取消。
3. 触及检索链路改动前对照 `混合检索逻辑契约.md`；新增文档按 `docs/目录索引.md` 维护约定登记。
4. P0-6 工具契约按 P1-8 增强 schema 设计（向前兼容，避免二次破坏性变更）；SearchService 是书签/Stars/后续知识资产的统一检索入口，不为单个资产复制检索实现。

---

## 6. 交互与信息架构

### 6.1 页面布局（对标截图 §15；入口与风格对齐主程序）

**入口**：与「云同步」一致的工具按钮方式——Dashboard 工具按钮行（`.tool-button`，`main.html:17975` 渲染）在**云同步按钮右侧新增「GitHub Star」按钮**，点击经 `toggleFile("githubStars")` 进入星标主界面（复用云同步页路由模式）。**全页复用主程序视觉**：`--color-*` 设计变量、`.tool-button`/`.doc-qa-mini-btn`/`.doc-qa-primary`/`.doc-qa-chip` 既有组件、doc-qa 停靠栏原样式，不引入新视觉语言。

```
┌──────────────────────────────────────────────────────────────┐
│ 工具入口行：[书签][git记录][知识库大屏][云同步][⭐GitHub Star] ← 新增 │
├───────────────────────────────────────────┬──────────────────┤
│ 主内容区（页签：[⭐星标仓库][⚙同步与设置]） │ 右：小助手        │
│ 左上：[🤖 Agent 小助手] 标题 · N 个仓库     │ （doc-qa 停靠栏,  │
│ 搜索框 ＋ AI搜索                            │  40%, 可折叠）    │
│ 筛选行：[过滤器]│快速访问[全部][待整理]      │ [GitHub Stars     │
│        │分类[全部][AI/机器学习][Agent]…→    │  检索开关 chip]   │
│ 已选筛选汇总条（可单条移除·清空全部）       │ [选中卡片→上下文] │
│ 视图行：网格/列表切换 · 分页信息            │ 问答流+来源跳转   │
│ 卡片网格（分页 50/页，描述=AI 总结）        │ 圆角卡片输入区    │
│ [⚙同步与设置]tab：账号卡＋同步卡＋知识化卡  │                   │
└───────────────────────────────────────────┴──────────────────┘
```

- **筛选逻辑（三层正交 + 关键词，替代原左侧栏）**：① **过滤器**（浮层多选：语言/License/平台/Star 区间/富化状态/加星时间）→ ② **快速访问**（范围单选：全部/待整理/已分析/失败）→ ③ **分类**（单选按钮带计数，分类来自实际数据）；搜索框为主搜索（本地实时过滤 + 300ms 后后端混合检索），**不并入过滤器浮层**；**已选筛选汇总条**实时展示所有激活条件（单条 ✕ 移除 + 清空全部），筛选按钮带条件计数角标。
- **中栏卡片**：owner 头像 + `name/owner` + 分类标签 + 描述 + 徽标（已分析/L3 深度/失败）+ 标签 + 语言色点 + Star 数 + License + 最近提交。**描述直接显示 AI 总结产物**（富化 `summary`）；**待整理条目不显示总结**（富化完成后再显示）。**2026-12 修订：不设复选框与批量操作**（分类/标签/知识化统一在详情抽屉逐条完成，避免"勾选→批量→问小助手"的隐藏动线）。
- **「同步与设置」tab**（与云同步页同款页签样式）：四段式——① 账号与连接（PAT/测试连接/断开、keyring 说明）；② **同步（仅手动）**：立即同步、同步方式（全量/增量）、上次同步时间、**每次同步结果数字面板**（新增/更新/未变/归档/页数/耗时/配额，按知识库持久化）；③ **知识化分级（L1/L2/L3）**：L1 恒开、L2/L3 开关、等级计数与成本说明；④ AI 分析与富化（同步后自动分析开关、待处理队列、开始分析）。**自动同步已删除**。
- **无页内 Agent 对话**：不设左上角「Agent 小助手」按钮，也没有右侧问答区与「问答历史」入口（2026-12 修订）。Agent 侧统一回主 Agent（Alt+Q）通过 `search_github_stars / get_github_star` 检索星标知识，用法与树下（知识库文件树）一致。
- **详情抽屉**：点卡片展开——分类下拉、标签编辑、知识化阶梯（L1/L2/L3）、「重新分析（L2）」与「深度知识化（L3）」、AI 摘要、原始元数据（license/language/Star/最近提交/加星时间）。L3 = README 全文分块入库（docs/CHANGELOG/Release Notes 抓取为后续版本扩展）。

### 6.2 关键交互流

| 流程 | 步骤 |
|---|---|
| 入口进入 | Dashboard 工具按钮行 → 点「GitHub Star」（云同步右侧）→ `toggleFile("githubStars")` → 星标主界面呈现全部仓库 |
| 首次同步 | 设置 → GitHub 账号 → 粘贴 PAT → 连接测试（校验 scope/配额）→ 全量同步（进度条）→ 自动进入卡片页 |
| 新 star 整理 | 同步发现新条目 → 范围「待整理」→ 后台富化（AI 分析）→ 卡片出现分类/摘要 → 点卡片在详情抽屉里改分类/标签、按需「重新分析」 |
| 深度知识化 | 详情抽屉 → 「深度知识化（L3）」→ 二次确认 → README 全文分块入库 → 等级升为 L3（Agent 可检索 README 内部段落） |
| 同步与设置 | 点「⚙ 同步与设置」tab → ①账号与连接 ②同步（仅手动，含每次结果面板）③知识化分级（L1/L2/L3）④AI 分析与富化 |
| 关键词/语义搜索 | 搜索框输入关键词或自然语言 → 本地实时过滤 → 停顿 300ms 后走后端混合检索（LIKE ∪ 向量）→ 卡片列表更新 |
| 组合筛选 | 过滤器浮层多选属性（语言/License/平台/星数/状态/加星时间）→ 叠加范围与分类 → 已选汇总条实时更新、可单条移除/一键清空 |

### 6.3 溯源与引用

- 小助手回答中的引用统一为**仓库引用卡片**（owner/name + 摘要 + 跳转按钮），与 DocAgent 现有文件级溯源组件同层。
- P1-5：README 级回答可引用"仓库内文档片段"（标题锚点）。
- P1-8：检索结果命中高亮 snippet 与 score 同步展示在卡片/引用卡片上。

### 6.4 小助手集成改造点（三处硬假设）

> 现状：小助手停靠栏（`#doc-qa-overlay`，40% flex 停靠列，`placeDocQaNode()` 挂在 TOC 后）目前只服务**文件视图**；书签的问答形态是"全局停靠栏 + 「书签」检索开关 + `search_bookmarks` 工具"，卡片/工具页点小助手会被 `isNonFileView()` 路由到主 Agent 对话（`goAgentChat()`）。本功能要在卡片页右侧**直接停靠**小助手，需放行三处：

| # | 硬假设 | 改造 |
|---|---|---|
| 1 | `isNonFileView()`/`__mdgoHost.isFileView` 只认 `renderFile/randomOpen`（`main.html:39757`、`doc-qa.js:52-60`） | 把星标卡片视图注册为合法宿主（放行该路由护栏） |
| 2 | `openDocQA()` 假设"当前文件"存在（无文件即提示） | 增加**卡片对象上下文**入参（选中卡片的元数据+摘要注入）；轻量替代：卡片内容映射为虚拟 `filePath` 走既有通道 |
| 3 | 后端问答入口按"文件"建模（`doc_agent_query`） | 数据已入库的跨仓库问答走 `agent_query`（整库 RAG）；单仓库精读可 P1 新增 `repo_agent_query`（仿 `doc_agent_query`，`commands/llm.rs:2377`） |

- 布局与消息/流式/会话逻辑**直接复用** `doc-qa.js`（1505 行独立模块）与 `#doc-qa-panel` DOM；停靠列宽/折叠行为与文件视图一致（ResizeObserver 联动清单追加卡片容器）。
- 此改造与 `docs/PRD-小助手文档Agent.md` P2-3「全局唤起 DocAgent」方向一致，可顺势落地。

---

## 7. 功能需求

### 7.1 P0（首个可用版本）

| # | 需求 | 验收标准 |
|---|---|---|
| P0-1 | **GitHub 账号关联**：「同步与设置」tab 新增「GitHub 账号」卡。支持 PAT 粘贴（fine-grained 只读推荐）；连接测试显示登录名、scope 校验、剩余配额；token 存 keyring；断开/重连 | 粘贴无效 PAT 报错且不落盘；有效 PAT 显示登录名；重启应用无须重输；token 不出现在任何前端日志/导出文件 |
| P0-2 | **星标同步**：全量同步（分页拉取）+ 增量同步（`starred_at` 游标/ETag）；unstar 条目移入归档；底部/侧栏同步状态徽标（"星标已同步 N 个仓库"）；「同步与设置」tab"立即同步"按钮 + 同步中/失败态 | 1000 仓库全量 < 60s；二次同步只拉增量；中断可重入；限流时不重试风暴并提示恢复时间 |
| P0-3 | **卡片列表**：网格/列表双视图；分页（50/页，对标"第 1-50 / 共 N"）；排序（加星时间/名称/Star 数/最近提交，升降序）；卡片信息结构见 §6.1 | 1500 条数据滚动流畅；视图/排序/分页状态刷新后保持 |
| P0-4 | **基础搜索与筛选**：关键词实时搜索（名称/描述/标签/语言）；三层筛选（过滤器属性多选：语言/License/分类/有无 AI 分析 + 快速访问范围 + 分类 chips）+ 已选筛选汇总条（单条移除/清空） | 输入即过滤 <50ms；三层条件正交叠加生效；清空一步到位 |
| P0-5 | **知识化入库（L1+L2）**：每仓库生成 `embedding_text`（Tags→Category→Name→Summary）；抓取 README（2MB/10s 上限，沿用书签富化防护）；解析分块后 upsert `github_star_vectors`；条目三态 `pending/ready/failed`；「GitHub Stars」进入知识库大屏统计卡 | 新同步条目可被 `githubstars_search` 检索命中；`kb_dashboard_stats` 显示 Stars 资产计数；README 抓取失败仅该条 `failed` 不阻塞批次 |
| P0-6 | **Agent/小助手检索**：Agent 只读工具 `search_github_stars`（关键词+过滤）/`get_github_star`（详情），按 §5.1 路径 C 注册（含 `skills/github-stars/SKILL.md`，`triggers:[星标, star, GitHub 收藏]` 自动激活）；doc-qa 停靠栏新增「GitHub Stars」检索开关，提问时 `collectGithubStars`（镜像 `collectBookmarks` `doc-qa.js:565`）注入 top-N（名称+摘要+URL） | 主 Agent 与小助手均可回答"我 star 过哪些 X 类仓库"；关闭开关后不注入；工具登记进 `SKILL_GATED_VISIBLE_TOOLS` 并通过 Skill 门禁测试 |
| P0-7 | **卡片页右侧激活小助手**：按 §6.4 放行三处硬假设，卡片页直接停靠 DocAgent 面板；多选卡片 → "问小助手"把选中卡片摘要注入上下文；引用卡片可跳回详情 | S5 场景端到端可走通；折叠/展开不遮挡卡片操作；文件视图小助手行为不回归 |

### 7.2 P1

| # | 需求 | 说明 |
|---|---|---|
| P1-1 | **AI 富化**：LLM 一次调用产出 `summary/category/tags`；卡片"AI已分析/已自定义"徽标；**卡片描述直接显示 AI 总结，待整理条目不显示描述**（双视图切换已裁剪）；手动"分析扫描"批量按钮 | 镜像书签 enrichment Worker；category 建议沿用/扩展枚举（见 §14-D2） |
| P1-2 | **分类整理**：「待整理」收件箱视图；批量采纳建议分类/手动归类；自定义分类增删改（左栏"+"）；"已自定义"标记（用户改过则 AI 不再覆盖） | |
| P1-3 | **语义搜索**：搜索框"AI搜索"走向量补位/混合检索；自然语言问句式查询 | 复用 SearchService 向量路 |
| P1-4 | **问答历史**：复用 `chat_sessions`（`type='github'`，`file_key`=repo 全名，`chat_sessions_by_file` 按卡片聚类 + 历史下拉 + 续聊，`session_events` 事件溯源），需要可检索时接 `chat_session_index_current`，用量统计记 `ai_history`；卡片页提供"问答历史"入口（对标截图） | 机制全部现成，`set_file_key/list_sessions_by_file` 直接复用 |
| P1-5 | **引用溯源增强**：回答引用可定位到 README 小节/文档片段；引用可复制为 Markdown 链接 | |
| P1-6 | **Release Notes 入库**：抓取最近 Release Notes 列 L3 知识化；详情抽屉展示版本时间线（订阅提醒已裁剪，不做通知） | |
| P1-7 | **增量保鲜**：README 变更检测（`pushed_at`/ETag/commit SHA）→ 只重建变化条目向量；"重新富化"单条按钮 | |
| P1-8 | **检索能力增强（书签 + GitHub Stars 双工具）**：`search_bookmarks`/`search_github_stars` 升级并共享统一 SearchService（检索逻辑单一事实源）：① 混合检索——关键词（LIKE/FTS）+ 向量语义 +（Tauri）BM25，RRF 融合、可选精排（复用 `kb_search_hybrid` 模式）；② 查询理解——同义词/别名扩展、中英混合、拼写容错、可选 LLM 查询改写；③ 结构化过滤——Stars 侧：分类/标签/语言/License/星数区间/starred_at 与最近提交时间区间/平台/富化状态，书签侧：folder/category/tags/status/dead/时间；④ 排序与分页——相关度/时间/星数/名称 + topK/offset；⑤ 结果增强——命中高亮 snippet、score、facet 聚合计数（分类/语言分布）、去重（canonical_url/full_name）；⑥ 工具契约升级——参数 schema 分组（query/filters/sort/page），返回结构化 JSON（items+facets）；⑦ 建立检索评测集与回归基线（复用 `retrieval_eval` 先例） | 本地 1500 条 P95 <300ms；评测基线不回退；页面搜索与 Agent 工具共用同一 SearchService（SOLID-DIP，见 §5.2） |

### 7.3 P2

| # | 需求 | 说明 |
|---|---|---|
| P2-1 | **OAuth 授权 + 多账号**：复用 Google Drive OAuth loopback+PKCE 模式做 GitHub OAuth App 授权；多账号按 profile 隔离 | PAT 已覆盖多数场景，OAuth 降低使用门槛 |
| P2-2 | **从链接批量 Star**：粘贴链接列表 → 校验 → 批量 star（写操作，二次确认） | 唯一的 GitHub 写操作 |
| P2-3 | **深度知识化（L3）**：docs/ 子目录、CHANGELOG 拉取；可选浅克隆 + 复用 Agent Git 只读工具（`git_log/git_show/...`）做代码级问答 | 成本高，按仓库手动触发"深度入库"；注意：Agent Git 现行方案明确排除网络操作，克隆需新增网络/clone 能力并过安全评审 |
| P2-4 | **对比与统计**：选中多卡片生成对比表（语言/License/活跃度/定位差异）；分类统计图 | |
| P2-5 | **跨来源统一问答**：书签+Stars+文件文档多源召回聚合（DocAgent-P2 模式） | 依赖 P1-8 SearchService 同构契约（SOLID-LSP） |

---

## 8. 数据模型与平台分级

### 8.1 `github_stars` 表（SQLite，字段对齐 `bookmarks` 表设计）

```text
id, node_id, full_name(UNIQUE 去重键), owner, name, html_url, description,
topics(JSON), language, stargazers_count, forks_count, license, homepage,
owner_avatar, platform_hints(JSON), starred_at, pushed_at,
category, summary, tags(JSON), embedding_text,
knowledge_level(L1/L2/L3), readme_path, readme_sha,
status(pending/ready/failed), archived, last_error, revision,
last_synced_at, created_at, updated_at
-- 索引：status / category / language / starred_at / archived
```

向量表 `github_star_vectors`（LanceDB，列照抄 `bookmark/vector.rs`）：`id / star_id / text / vector`，按 `star_id` 删旧插新增量 upsert。

### 8.2 Web / Tauri 功能分级

| 能力 | Tauri 桌面版 | 网页版 |
|---|---|---|
| GitHub 同步/API 调用 | ✅ Rust reqwest + keyring | ❌（无安全 token 载体，不做） |
| 卡片列表/分类/筛选 | ✅ | ⚠️ 只读本地缓存（若有） |
| 知识化入库/向量化 | ✅ | ❌ |
| 小助手星标问答 | ✅ | ❌（降级为普通对话，不勾选星标源） |
| 环境探测 | `isTauriVisit()===true` | 同左为 false，入口按钮置灰+tooltip"桌面版可用" |

---

## 9. 安全与隐私边界

1. **token 存储**：keyring（service=`mdgo-github`）；前端只拿"已连接/登录名/配额"状态；回显掩码（对齐 `web_search.json` 的 `****` 防覆盖模式）。
2. **最小权限**：PAT 推荐 fine-grained 只读（metadata/contents:read）；`public_repo` 写 scope 仅 P2-2（从链接批量 Star）需要且显式提示。
3. **网络边界**：GitHub API 调用全在 Rust 侧；SSRF 校验、2MB/10s、超时取消沿用书签富化防护；私有仓库 README 不落日志。
4. **提示注入防御**：README/描述/Release Notes 均按"外部不可信数据"注入 prompt（数据区分隔 + 指令优先级声明），不执行其中指令。
5. **数据归属**：全部数据存 `{dir}/.mdgo/`（SQLite/LanceDB）与 keyring；不上传任何遥测；删除账号关联时清 token + 可选清星标知识数据。
6. **Agent 护栏**：`search_github_stars/get_github_star` 只读、concurrency_safe、超时 25s（对齐 `git_*` 工具规范）；不暴露 token。

---

## 10. 非功能需求

| 维度 | 要求 |
|---|---|
| 性能 | 1500 卡片列表滚动 60fps（分页 50/页，必要时虚拟滚动）；关键词过滤 <50ms；首次同步 1000 仓库 <60s；增量同步 <5s；检索 1500 条 P95 <300ms |
| 成本 | 向量化用本地 `bge-small-zh-v1.5`（免费）；LLM 富化仅新增条目自动触发，可全局关闭；单条富化 token 预算对齐书签（300 字摘要上限） |
| 限流 | 遵守 GitHub API 配额（认证 5000/h）；`X-RateLimit-Remaining<10` 时暂停并展示恢复时间；全量同步串行分页 + 退避 |
| 可靠性 | 同步/富化可中断可重入；三态状态机不丢条目；失败条目支持手动重试 |
| 离线 | 断网可浏览已同步列表与详情、可基于已入库内容问答；联网恢复后增量补齐 |
| 兼容 | main.html（Tauri）先行；index.html/index_cdn.html 跟随（P0 允许滞后，见 §13-R3） |
| 可观测 | 本地统计：同步耗时/条数、富化成功率、检索命中率、引用点击（对齐知识库大屏既有指标风格） |
| 可维护 | 遵循 SOLID 开发要求（§5.2）；契约测试与检索评测基线随功能交付 |

---

## 11. 埋点与指标（本地）

- 同步：每次同步条数/新增/归档/耗时/限流次数。
- 知识化：L1/L2/L3 覆盖率、富化成功率、平均 token 消耗。
- 检索：SearchService 调用数、命中率、空结果率、平均时延。
- 问答：含星标引用的问答占比、引用卡片点击率。

---

## 12. 里程碑

| 里程碑 | 内容 | 出口标准 |
|---|---|---|
| M1 | P0-1 账号关联 + P0-2 同步 + P0-3/P0-4 卡片列表 | S1/S2/S8 走通；1000 仓库同步达标 |
| M2 | P0-5 知识化入库 + P0-6 Agent/小助手检索 + P0-7 右侧小助手 | S4/S5/S7 走通；引用可跳转 |
| M3 | P1 全量：富化与整理（P1-1/2）、搜索与问答（P1-3/4/5）、保鲜（P1-6/7）、检索增强（P1-8） | S3/S6 走通；"AI已分析"覆盖新增条目；检索评测基线建立 |
| M4 | P2 按评审结论排期 | — |

---

## 13. 风险与对策

| # | 风险 | 对策 |
|---|---|---|
| R1 | GitHub API 限流/接口变更 | 限流感知 + 退避；Provider 接口隔离 REST/GraphQL；ETag 缓存降请求 |
| R2 | 1500 仓库全量知识化成本与体积 | 默认 L1+L2（摘要+README），L3 按需；embedding 走本地模型；富化限速可关 |
| R3 | 三入口文件（main.html/index.html/index_cdn.html）需分别维护 | P0 仅 main.html（Tauri）落地，网页版仅跟随列表只读能力；长期回归"构建生成"议题 |
| R4 | README 提示注入 | §9-4 数据区隔离 + 安全评审用例 |
| R5 | token 泄露 | keyring + Rust 侧调用 + 掩码回显 + 渗透用例（导出/日志扫描） |
| R6 | 短文本（摘要/标签）embedding 检索质量不足 | `embedding_text` 组合策略沿用书签（Tags→Category→Name→Summary）；混合检索双轨 + 查询理解（P1-8）兜底 |
| R7 | 私有仓库权限边界 | v1 明确仅同步可见仓库；私有仓库内容不出本地，文档标注 |
| R8 | 检索增强改造波及书签既有工具 | 书签/Stars 共享 SearchService 但保留各自适配层；先建评测基线再切换（P1-8 ⑦ 前置），回归不达标可回退旧实现 |

---

## 14. 待评审决策点

| # | 决策点 | 选项 |
|---|---|---|
| D1 | 知识正文落盘形式 | A. 仅 DB+向量库（默认，零污染）；B. 可选生成 `_github_stars/*.md` 快照（可读可编辑，但需隔离出文件索引） |
| D2 | category 枚举 | A. 沿用书签 14 类；B. 新建仓库分类体系（对标截图 22 类：AI/Agent/MCP/效率工具…）；C. 14 类为纲 + topics 细分 |
| D3 | 首版授权方式 | A. 仅 PAT（简单可控）；B. PAT + OAuth（体验好，需注册 GitHub OAuth App） |
| D4 | 私有仓库 | A. 仅公开仓库；B. 支持私有（PAT scope 扩大，注意泄露面） |
| D5 | 主页面入口位置 | ✅ 已定（2026-12）：Dashboard 工具按钮行，云同步按钮右侧新增「GitHub Star」按钮（与云同步同方式进入） |

---

## 15. 附录：对标结论摘要（GitHub Stars Manager 截图）

| 截图功能 | 采纳 | 落点 |
|---|---|---|
| 仓库卡片列表（头像/描述/语言/Star/License/最近提交/平台徽标） | ✅ 全采纳 | P0-3 |
| 左侧分类 + 快速访问（全部/待整理） | ✅ 采纳内容、重构位置：并入主界面筛选行（过滤器右侧），取消左侧栏（2026-12 评审） | P0-3 / P0-4 / P1-2 |
| AI 分析摘要 + "AI已分析/已自定义"徽标 | ✅（描述直显 AI 总结、待整理不显示；"AI分析/原始描述"双视图切换裁剪 2026-12） | P1-1 |
| 关键词实时搜索 + AI 语义搜索 + 问答历史 | ✅（并按 P1-8 增强为混合检索 + 查询理解） | P0-4 / P1-3 / P1-4 / P1-8 |
| 过滤器、排序、同步按钮、分页、网格/列表切换 | ✅ | P0-2/3/4 |
| 从链接批量 Star | ⏳ 后置 | P2-2 |
| 已订阅 Release（189） | ❌ 评审裁剪（2026-12）：仅保留 Release Notes 入库 | P1-6 |
| 发现/Gist/复刻/统计 | ❌ 不做（非知识化主线） | — |
| **本产品独有增值**：知识化入库、小助手/Agent 问答、引用溯源、与笔记知识库互通 | ✅ | P0-5/6/7、P1-5 |

---

## 16. 实现状态（滚动）

| 项 | 状态 |
|---|---|
| 需求文档 v0.2 | ✅ 2026-12 完成（裁剪 P2-2 订阅提醒；新增 P1-8 检索增强、§5.2 SOLID 开发要求） |
| UI/交互实现 | ✅ 直接实现于 `css_js/modules/githubstars.{js,css}`（无独立 Demo 文件）：页签[星标仓库/同步与设置] + 动态分类 + 可用筛选浮层 + 详情抽屉（L3 深度知识化）|
| P0 后端（Rust） | ✅ `core/knowledge/githubstars/{mod,sync,enrichment,search,vector}.rs` + `commands/githubstars.rs`（10 命令，keyring token / 同步 / 富化 / LanceDB 向量 / 混合检索）；`cargo test` 661 绿（32 个 githubstars 用例） |
| P0-6 Agent 工具 | ✅ `search_github_stars` / `get_github_star` 只读工具 + `resources/skills/github-stars/SKILL.md` + 四张注册清单（registry/技能披露/ALLOWED_TOOLS/只读集） |
| P0 前端 | ✅ `adapters/githubstars.js`（configure 注入 dirPath）+ `css_js/modules/githubstars.{js,css}`（页签/三层筛选/卡片/详情抽屉/同步与设置 tab）+ main.html 集成（云同步旁入口/路由/容器/视图互斥） |
| P0-7 页内小助手 | ❌ 已移除（2026-12 修订）：不再有页内问答/问答历史/勾选批问；Agent 侧统一回主 Agent 用 `search_github_stars / get_github_star` |
| P0-5 大屏统计卡 | ✅ 知识库大屏「GitHub Stars」分布卡（环形已入库率 + 状态构成） |
| 对抗性审查 | ✅ 全链路闭合复核（入口→路由→挂载→适配层→命令→存储→检索→Agent 工具→小助手）；7 项问题已修复或记录 |
| 待实现 | ⬜ P1/P2 各项；已知限制：批量分析按选中粒度弱化（P1-1 精化）、关键词搜索 limit 200、`rag_agent.md` 未引导子代理主动使用星标工具 |
