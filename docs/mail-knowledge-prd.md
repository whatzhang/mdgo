# mdgo Mail · 产品需求与技术方案（提炼版）

> 定位：**邮件不是独立客户端，而是 mdgo 知识库的一个知识数据源。**
> 本文对上一版 B 类功能清单做减法：评估现有架构可复用度，只保留最能形成差异化、且能闭环的 5 项核心能力。

---

## 1. 结论

| 决策 | 内容 |
|---|---|
| 产品定位 | 邮件 = 可检索、可关联、可沉淀、可被 Agent 使用的知识源 |
| 保留 | 邮件/附件统一检索、一键沉淀、双向关联、Agent 邮件工具、决策提取 |
| 合并 | 摘要/标签 → 作为邮件元数据（不单独做页面） |
| 不做 | 人物/联系人图谱、组织信息、项目主题聚合、项目视图、任务中心、跨线程决策链、时间线 |
| 远期可选 | AI 规则、知识缺口、邮件情报中心 |
| 放弃 | 每封邮件自动转 Markdown；自动把邮件请求当用户任务；全量客户端功能复刻 |
| 技术路线 | 协议层复用 `async-imap` / `lettre` / `mail-parser`；检索复用 LanceDB + Tantivy + RRF + Reranker；邮件独立存储、统一检索 |

---

## 2. 需求提炼与取舍

### 2.1 保留（B1，5 项核心）

| # | 能力 | 用户价值 | 复用现有组件 | 闭环 |
|---|---|---|---|---|
| F1 | **邮件与附件统一检索** | 邮件正文、PDF/Office 附件都能被知识库搜到 | LanceDB、Tantivy、RRF、Reranker、anydoc、pdf-inspector | 搜索 → 命中 → 回到原邮件/附件页 |
| F2 | **一键沉淀为知识文档** | 把邮件变成可编辑、可链接的 Markdown | Comrak、htmd、文件写入、Agent | 选模式 → 预览编辑 → 生成文档 → 建立关系 |
| F3 | **邮件 ↔ 文档双向关联** | 读邮件看相关文档；读文档看相关邮件 | 混合检索、`KnowledgeRelation` 新表 | 两侧入口都能跳转 |
| F4 | **Agent 邮件工具** | 用自然语言查历史邮件、找决策、起草回复 | Agent loop、ToolRegistry、Approval | 只读工具直接执行；写操作需审批 |
| F5 | **决策提取与追踪（轻量）** | 从讨论中提取“结论 + 证据 + 关联文档” | LLM、F2 决策模板、关系表 | 提取候选 → 人工确认 → 生成决策记录 |

### 2.2 合并（不单独做功能）

| 原需求 | 处理 |
|---|---|
| 邮件智能摘要 | 作为 `email_analysis.summary` 元数据，展示在阅读器侧栏；不单独做“摘要中心” |

### 2.3 不做（明确删除）

- 人物/联系人识别、联系人知识图谱、组织信息；
- 项目识别、项目主题聚合、项目视图；
- 任务中心联动、任务候选落库、截止日期提醒；
- 跨线程决策链、决策时间线；
- 统一知识时间线。

**原因**：这些能力依赖人物/项目实体与跨源图谱，投入大、误报高，且与当前「邮件→知识」主线弱相关。B1 只做单封/单线程内的决策候选，不做实体图谱。

### 2.4 远期可选（不排期）

- AI 规则引擎；
- 知识缺口发现；
- 邮件情报中心/每日简报。

### 2.5 放弃

- **每封邮件自动转 Markdown**：会污染知识库、产生大量低价值文档；
- **复刻 Outlook/Thunderbird 的全部客户端能力**：投入大、无差异化。

---

## 3. 与现有架构的复用评估

| 现有能力 | 位置 | 复用方式 | 缺口 |
|---|---|---|---|
| 混合检索（BM25+Dense+RRF） | `core/indexer.rs` | 邮件/附件独立索引，查询层合并 | `SearchHit` 缺 `source_type` |
| 查询理解 | `core/search/query_plan.rs` | 增加来源过滤（邮件/文档/附件） | 需扩展 `QueryPlan` |
| 精排 | `core/search/rerank.rs` | 多来源候选合并后统一精排 | 候选池需带来源 |
| 文档解析 | `anydoc` / `pdf-inspector` | 附件抽取文本、页码/页结构 | 需接入邮件附件流 |
| Markdown | `comrak` / `htmd` | 邮件 HTML → Markdown；沉淀文档生成 | 需清洗引用/签名 |
| Agent | `core/loop` + `loop_tools` | 新增邮件工具、审批门 | 需邮件只读/写工具分层 |
| 凭据 | `keyring` | 邮箱密码/OAuth token | 需账号级 service 命名 |
| OAuth | `core/provider.rs` | Gmail/Outlook PKCE | 需 provider 端点配置 |
| 全局搜索 | `global-search.js` | 增加“邮件/知识库”来源分区 | 需后端来源检索 |
| 关系图 | 现有链接图/backlinks | 新增 `knowledge_relations`，统一 source/target | 需迁移/兼容 |
| 数据库 | `rusqlite` | 新增邮件表、FTS5 | 需 schema 版本管理 |

**结论**：现有 RAG/Agent/文档摄取体系复用度约 70%；主要缺口是「来源抽象 + 邮件存储 + 关系表 + 附件管线接入」，不需要重建检索引擎。

---

## 4. 核心功能定义

### F1 邮件与附件统一检索

**范围**
- 邮件主题、发件人、收件人、正文、AI 摘要、标签、附件名、附件抽取文本；
- **附件解析仅限软件当前已支持的文档类型**：Markdown、TXT、PDF、DOC/DOCX、PPT/PPTX、XLS/XLSX、CSV、HTML、EPUB 等；
- 图片、扫描件、压缩包不做 OCR/解压解析（不在本期范围）；
- 检索结果带来源（邮件 / 附件 / 文档），可过滤。

**关键设计**
- 邮件独立向量表 `email_vectors` + 全文索引 `email_fts`（不污染现有 `vectors` 表）；
- 查询时并行检索：
  ```
  markdown/知识库检索 ─┐
  email 正文检索      ─┼─ RRF 合并 → Reranker → 统一结果
  email 附件检索      ─┘
  ```
- `SearchHit` 增加：`source_type`、`source_id`、`thread_id`、`message_id`、`page/sheet/slide`、`is_quoted`。

**验收**
- 搜一个只在邮件正文出现的词，能命中邮件并跳回原邮件；
- 搜一个只在 PDF 附件出现的词，能命中附件并定位页码；
- 搜“只搜知识库”时，不出现邮件结果。

### F2 一键沉淀为知识文档

**交互**
- 阅读器「沉淀到知识库」→ 右侧抽屉：
  - 模式：原始邮件 / 摘要卡片 / 决策记录 / 技术方案 / 学习笔记；
  - 目标目录、文件名、标签；
  - Markdown 预览（可编辑）；
  - 「生成知识文档」。

**关键设计**
- **原始邮件与知识文档是两个独立对象**：
  - 邮件表不因生成文档而删除/覆盖；
  - 文档保存 `email_id` 关系（`derived_from`）；
  - 重新生成 → 新文档或更新草稿，不覆盖用户已编辑内容。
- 文档头保留来源块：邮件主题、发件人、时间、Message-ID。
- 附件可单独“另存为知识文档”，保留来源邮件列表。

**验收**
- 生成后文档出现在目标目录，含来源信息；
- 再次打开邮件，侧栏显示“已沉淀”并跳转文档；
- 修改文档不影响原邮件；删除文档不影响邮件。

### F3 邮件 ↔ 文档双向关联

**模型**
```rust
pub struct KnowledgeRelation {
    pub id: String,
    pub source_type: String, // email | email_attachment | document | github
    pub source_id: String,
    pub target_type: String,
    pub target_id: String,
    pub relation_type: String, // related | derived_from | references | discusses | decides
    pub score: f32,
    pub created_at: i64,
}
```

**入口**
- 邮件阅读器侧栏：相关文档（混合检索 + 关系表）；
- 文档页：关联邮件（反查关系表 + 检索）；
- Markdown 引用：`[[email:<message_id>]]`、`[[doc:<id>]]` 可点击跳转。

**验收**
- 双向跳转可用；
- 关系可手工删除/确认；
- 删除邮件/文档时关系级联清理。

### F4 Agent 邮件工具

**只读工具（默认直接执行）**
- `mail_search(query, filters)`：主题/正文/发件人/时间/附件；
- `mail_get(message_id)`：正文；
- `mail_thread(thread_id)`：会话；
- `mail_related_docs(message_id)`：关联文档；
- `mail_find_decisions(query)`：决策检索；
- `mail_attachments(message_id)`：附件清单/抽取文本。

**写工具（必须审批）**
- `mail_create_draft`：创建草稿（低风险，可预览后确认）；
- `mail_send`：发送（必须二次确认 + 展示收件人/正文）；
- `mail_save_to_kb`：沉淀文档（预览后确认）；
- `mail_link_document`：建立关系（低风险）。

**原则**
- Agent 默认只读；发送/删除/批量归档必须用户确认；
- 所有工具返回带来源（邮件 ID/文档路径），便于引用与追溯；
- 工具调用进入现有事件/轨迹体系，可在 Agent 轨迹中查看。

**验收**
- “上个月关于 RAG 的讨论有哪些？”能列出邮件并引用；
- “帮我回复这封邮件”生成草稿而非直接发送；
- 发送前弹确认，展示收件人/主题/正文。

### F5 决策提取与追踪（轻量）

**B1 范围**
- 单封/单线程内提取：决策句、背景、时间、证据；
- 展示在侧栏“决策”Tab；
- 一键沉淀为「决策记录」文档（含证据邮件链接）；
- 人工确认/编辑后保存。

**不做**
- 跨线程自动串联决策链、推翻关系、决策时间线。

**验收**
- 讨论型邮件能提取 1~3 条决策候选；
- 每条决策可追溯到具体邮件；
- 生成的决策记录含 `[[email:...]]` 证据链接。

---

## 5. UI 与交互（重新设计）

### 5.1 布局

左栏只保留邮件/知识/标签；知识关联入口收进阅读器工具栏，小助手入口放在系统左上角工具栏。

```
┌──────────────────────────────────────────────────────────────┐
│ mdgo Mail  [✦ 小助手]  [账号]  [搜索…]        [同步] [写邮件] │
├──────────┬────────────────────┬──────────────────────────────┤
│ 邮件     │ 收件箱 7           │ [回复][转发]      [☆][归档]  │
│ 收件箱 2 │ [邮件][知识库][全部]│ [删除][沉淀到知识库][知识关联]│
│ 星标   3 │ [全部][未读][星标] │ 主题                         │
│ 已发送 1 │ ───────────────    │ 发件人 · 时间                │
│ 草稿   0 │ ● 王敏 …           │ 正文                         │
│ 归档   0 │ ★ 李思源 …         │ 附件（已索引）                │
│ 知识     │                    │                              │
│ 文档 5   │                    │                              │
│ 已沉淀 4 │                    │                              │
│ 标签     │                    │                              │
│ 设计     │                    │                              │
│ 基础设施 │                    │                              │
└──────────┴────────────────────┴──────────────────────────────┘
```

- **知识关联**：阅读器工具栏「沉淀到知识库」后面的按钮，点击后在右侧吸附 360px 面板，默认相关文档；
- **小助手**：系统左上角工具栏按钮，点击后在右侧吸附 420px 聊天面板；
- 两者互斥，打开一个会收起另一个；均不遮挡左栏。

### 5.2 交互要点
1. 阅读器工具栏顺序：收藏 → 归档 → 删除 → 沉淀到知识库 → **知识关联**；
2. 点击「知识关联」→ 右侧吸附面板，Tab：相关文档 / 附件 / 决策，默认相关文档；
3. 相关文档：混合检索 + 相似度，点击进入文档阅读视图；
4. 附件：显示「已索引」，点击查看抽取内容与来源邮件；
5. 决策：决策候选 + 证据，一键沉淀为决策记录；
6. 「沉淀到知识库」：5 种模式 + 预览编辑 + 生成，原邮件与文档独立；
7. 打开 Markdown 文档后，左上角「小助手」按钮仍可用，右侧显示**同一个**小助手面板，上下文切换为当前文档；
8. 小助手面板结构对齐 doc-qa：头部上下文 + 快捷指令 + 消息流 + 输入区；邮件上下文提供总结/提取决策/找文档/起草回复，文档上下文提供总结/关联邮件/关键结论/生成笔记；
9. 搜索范围：邮件 / 知识库 / 全部，知识库命中作为独立分区；
10. **不支持快捷键**：所有操作均通过按钮/菜单完成。
### 5.3 实现状态

- P0 邮件底座已实现（账号、同步、阅读、发送、附件、三栏 UI）；
- B1 已实现：一键沉淀、邮件↔文档关系、文档反查邮件、全局搜索邮件来源、小助手、决策 Tab；
- 未实现：邮件/附件统一 RAG 索引、Agent 邮件工具、跨线程决策链；
- 实现细节与验证见 [`mail-p0-implementation.md`](./mail-p0-implementation.md)。

---

## 6. 数据模型（增量）

```sql
-- 邮件分析结果（派生数据，不覆盖原始邮件）
CREATE TABLE email_analysis (
  email_id      TEXT PRIMARY KEY,
  summary       TEXT NOT NULL DEFAULT '',
  email_type    TEXT,                -- 工作沟通/技术决策/通知/订单…
  decisions_json TEXT NOT NULL DEFAULT '[]',
  model         TEXT,
  prompt_version TEXT,
  status        TEXT NOT NULL,       -- pending | done | failed
  updated_at    INTEGER NOT NULL
);

-- 统一关系（邮件/附件/文档/GitHub 复用）
CREATE TABLE knowledge_relations (
  id            TEXT PRIMARY KEY,
  source_type   TEXT NOT NULL,
  source_id     TEXT NOT NULL,
  target_type   TEXT NOT NULL,
  target_id     TEXT NOT NULL,
  relation_type TEXT NOT NULL,
  score         REAL NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL,
  UNIQUE(source_type, source_id, target_type, target_id, relation_type)
);
CREATE INDEX idx_rel_source ON knowledge_relations(source_type, source_id);
CREATE INDEX idx_rel_target ON knowledge_relations(target_type, target_id);

-- 附件去重与抽取
CREATE TABLE email_attachments (
  id            TEXT PRIMARY KEY,
  email_id      TEXT NOT NULL,
  filename      TEXT NOT NULL,
  mime          TEXT NOT NULL,
  size          INTEGER NOT NULL,
  sha256        TEXT NOT NULL,
  storage_path  TEXT NOT NULL,
  indexed       INTEGER NOT NULL DEFAULT 0,
  pages         INTEGER,
  content_hash  TEXT
);
CREATE INDEX idx_att_sha ON email_attachments(sha256);
CREATE INDEX idx_att_email ON email_attachments(email_id);

-- 邮件全文/向量（独立索引，避免污染文档表）
-- email_fts(subject, from_text, to_text, body_text, summary, attachment_text)
-- email_vectors(id, email_id, chunk_index, text, page, flags, embedding)
```

**分块与去重**
- 引用历史（`>`、`On ... wrote:`、`原始邮件`）识别后降权/折叠，避免重复索引；
- 签名识别（`-- `、固定行）剥离；
- 同一 `Message-ID` 去重；
- 附件按 SHA-256 去重，多邮件共享同一物理文件。

---

## 7. 技术方案

### 7.1 依赖
```toml
async-imap = { version = "0.11", features = ["runtime-tokio"] }
lettre = { version = "0.11", default-features = false, features = [
  "builder", "smtp-transport", "tokio1", "tokio1-rustls", "pool"
] }
mail-parser = "0.11"
tokio-rustls = "0.26"
rustls = "0.23"
webpki-roots = "1"
```

> 复用现有：`rusqlite`、`keyring`、`ammonia`、`anydoc`、`pdf-inspector`、`comrak`、`htmd`、`tracing`。

### 7.2 模块划分
```
commands/mail.rs            Tauri 命令（账号/列表/正文/发送/搜索/沉淀）
services/mail/
  account.rs                账号与凭据
  provider/
    mod.rs                  MailProvider trait
    imap_smtp.rs            async-imap + lettre 实现
  sync.rs                   同步 worker（增量/IDLE/UIDVALIDITY）
  store.rs                  SQLite 存取
  index.rs                  邮件/附件索引（LanceDB/Tantivy）
  analyze.rs                AI 摘要/决策（异步队列）
  sediment.rs               邮件 → Markdown 沉淀
  relations.rs              统一关系表
core/agent/mail_tools.rs    Agent 工具（只读/写分层）
```

### 7.3 索引策略
- 邮件正文：按段落/引用边界分块，主题/发件人作为结构化字段；
- 附件：复用文档管线，保留 `page/sheet/slide`；
- 查询：
  ```
  Query → RuleQueryPlanner（加 source filter）
        → 并行：markdown index / email index / attachment index
        → RRF → Reranker → 结果（含来源与定位）
  ```
- 结果合并时按来源去重（同一邮件多个 chunk 聚合）。

### 7.4 安全（与 §10 强化项对齐）
- 凭据只进 keyring，日志脱敏；
- HTML `ammonia` 白名单 + 沙箱 iframe，远程图片默认拦截；
- **附件只解析软件已支持的文档类型**，白名单 + 25MB 上限 + 路径净化，不解析压缩包；
- AI 云端分析默认关闭、按账号授权，发送前脱敏；
- 邮件删除 ≠ 知识文档删除，二者独立生命周期；
- Agent 写操作（发送/删除/批量归档）必须审批。

---

## 8. 开发排期

> 假设：1 名 Rust 后端 + 1 名前端（可并行），按 5 个工作日/周。

### P0 邮件底座（2 周）

| 周 | 交付 | 验收 |
|---|---|---|
| W1 | 账号/IMAP 连接、文件夹、列表分页、正文读取、已读/星标 | 能登录并浏览收件箱 |
| W2 | SMTP 发送、回复、附件下载、手动同步、SQLite 缓存 | 能收发并离线浏览 |

### B1 知识层（4 周）

| 周 | 交付 | 验收 |
|---|---|---|
| W3 | 邮件/附件索引（LanceDB+Tantivy）、来源过滤、搜索 API | 搜正文/附件能命中并定位 |
| W4 | 一键沉淀（5 模板）、关系表、文档反查邮件 | 双向跳转、独立对象 |
| W5 | 阅读器知识侧栏、附件抽取预览、决策 Tab | 相关文档/决策可用 |
| W6 | Agent 只读工具 + 发送审批 + 埋点/验收 | Agent 能查邮件并引用 |

### 远期（可选，不排期）
- AI 规则、知识缺口、情报中心/简报。

### 里程碑
- **M0**：P0 完成，邮件可用；
- **M1**：B1 完成，邮件进入知识库检索与 Agent；
- **M2**：远期能力按需评估，不设交付承诺。

---

## 9. 成功指标（B1）

- 邮件/附件检索召回：Top-10 命中率 ≥ 85%（人工标注 50 条 query）；
- 沉淀转化：每周 ≥ 10 封邮件被沉淀为文档（重度用户）；
- 双向关联：文档页关联邮件点击率 ≥ 20%；
- Agent 使用：每周 ≥ 30 次邮件问答/检索；
- 性能：1 万封邮件列表首屏 < 300ms（缓存），搜索 < 800ms。

---

## 10. 风险与强化设计

### 10.1 风险矩阵

| 风险 | 触发场景 | 影响 | 强化措施 | 验收 |
|---|---|---|---|---|
| **索引污染** | 所有邮件/附件默认进入“全部”搜索 | 搜索结果噪音、文档检索被淹没 | 独立 `email_*` 索引；默认范围只搜“邮件”或“知识库”；质量门（正文 < 80 字且无附件不索引；纯引用/纯签名跳过）；结果带来源徽标 | 只搜“知识库”时 0 条邮件结果 |
| **附件安全** | 超大文件、压缩炸弹、路径穿越、恶意文件名 | 资源耗尽、越权写入 | **仅解析软件已支持的文档类型**；单文件 ≤ 25MB；压缩包只存不解析；文件名净化；落盘目录隔离；不自动执行 | 恶意样本不崩溃、不越界 |
| **隐私外泄** | 云端 AI 分析正文/附件 | 邮件内容外发 | 默认关闭；按账号显式授权；发送前脱敏（邮箱/电话/Token）；本地模型优先；调用可审计 | 关闭时无任何外发请求 |
| **凭据泄露** | 密码/OAuth token 落库或进日志 | 账号被盗 | 只进 keyring；OAuth PKCE + state；token 刷新；日志脱敏；删除账号清 keyring + 缓存 | 全盘扫描无明文凭据 |
| **同步错位** | UIDVALIDITY 变化、断线、崩溃 | 邮件重复/丢失/错位 | 原子事务；幂等 upsert；UIDVALIDITY 变更整目录重建（旧缓存保留到成功）；游标持久化；崩溃恢复 | 断网/重启/UIDVALIDITY 变更用例 |
| **AI 误提取** | 决策抽取 | 错误知识进入库 | 候选制 + 置信度阈值 + 证据链接 + 人工确认；不自动落库 | 抽检误报率 ≤ 10% |
| **沉淀污染** | 一键生成低质量文档 | 知识库膨胀 | 必须预览；质量检查清单；生成后标记来源；可撤销；不自动批量生成 | 无预览不可保存 |
| **检索误导** | 语义相似但无关 | 用户不信任结果 | 展示来源、命中片段、分数；支持“为什么匹配”；来源过滤 | Top-10 抽检准确率 |
| **大邮箱卡顿** | 首次同步 1w+ 封 | UI 卡死/超时 | 后台分批；默认只拉最近 90 天；进度/取消；限流退避 | 1w 封压测 UI 可用 |
| **HTML 追踪/XSS** | 远程图片、脚本、表单 | IP 泄露、脚本执行 | `ammonia` 白名单；CSP；沙箱 iframe；远程图片默认拦截，按邮件放行 | XSS 样本不执行 |
| **删除语义混淆** | 删邮件 vs 删知识文档 | 误删知识 | 独立生命周期；删邮件不删文档；删文档需确认；关系级联仅清理关系 | 双向删除用例 |
| **关系表膨胀** | 自动建立大量关系 | 查询变慢 | 只存高置信关系；支持手工删除；定期清理低分关系 | 10w 关系查询 < 200ms |

### 10.2 强化原则

1. **默认安全**：默认不索引全量、不云端分析、不自动生成文档、不自动发信；
2. **可回滚**：沉淀文档可撤销、索引可重建、UIDVALIDITY 重建保留旧缓存；
3. **可观测**：同步、索引、AI 队列均有状态与错误事件，失败可见；
4. **可验证**：每条风险都有对应验收用例（见 10.1 最后一列）；
5. **最小权限**：Agent 只读默认，写操作审批；附件不执行、不解析压缩包。

### 10.3 附件解析边界（明确）

- **支持**：Markdown、TXT、PDF、DOC/DOCX、PPT/PPTX、XLS/XLSX、CSV、HTML、EPUB（与软件现有文档转换能力一致）；
- **不支持**：图片 OCR、扫描件、压缩包解压、音视频、可执行文件；
- 超限/不支持类型：只保存原文件与元数据，不进入索引，UI 标注“未索引”。
