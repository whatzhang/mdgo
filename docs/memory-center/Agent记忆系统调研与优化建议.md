# Agent 记忆系统调研与 mdgo 优化建议

> 调研日期：2026-12-16
> 范围：6 个开源 Agent/记忆框架、6 个商用 Agent 产品、2 个平台级记忆服务
> 方法：阅读官方文档、帮助中心、产品公告；mdgo 现状基于当前工作区代码（含最近的 Chat 记忆注入改动）。
> 说明：商用功能受套餐、地区、版本、管理员策略影响；本文描述公开文档中的机制，不代表实际召回质量。
> 引用编号见文末「参考来源」。
> 实施进展：P0、P1 及 P2 选定范围已落地，见 [记忆系统优化实施记录](记忆系统优化实施记录.md)。

---

## 0. 核心结论

1. **行业已经不只是「存一条、搜出来」**。主流系统普遍在补完整生命周期：写入/抽取 → 去重、合并、冲突、失效 → 分层存储 → 检索/排序 → 注入或工具调用 → 来源、反馈、开关、删除。
2. **存在两条明显路线**：
   - **产品型对话记忆**：ChatGPT、Claude、Gemini、Copilot 等会从对话自动保存/更新记忆；Cursor、Windsurf 在编码会话中保存项目事实/记忆，并与 Rules/AGENTS.md 分工。用户可在设置里看、改、关。
   - **基础设施型确定性记忆**：LangGraph、LlamaIndex 提供短/长期记忆原语；Mem0 v3 当前更强调可预测的单次写入和显式更新/删除。它们不替应用武断改写事实。
3. **mdgo 的优势是「可控、本地、可管理」**：项目/全局两级作用域、可视化管理页、作用域切换二次确认、revision 乐观锁、过期、去重提示、混合检索、工具写权限限制。这些比很多开源框架更接近「产品」。
4. **mdgo 最大的差距在生命周期而非存储**：
   - 没有从对话自动抽取/审阅记忆；
   - 没有写入时去重、语义冲突检测、合并或失效；
   - Agent 只能新建/删除，**不能原地更新一条已有记忆**；
   - 自动注入没有相关性阈值，检索命中即注入 top-3；
   - 缺少「为什么用了这条记忆」的来源与使用反馈；
   - 检索口径分裂：Agent/Chat 用混合检索，管理页与 DocAgent 只走关键词。
5. **工程上还有三个直接问题**：更新记忆后向量索引不会失效重建；FTS5 用 `unicode61` 没有中文分词，中文命中可能退化成全量扫描；管理页搜索与 Agent 搜索使用的不是同一检索函数。
6. **入口/出口覆盖不完整**：Chat 现在已自动注入；DocAgent 仍需手工勾选；子代理和定时任务只有显式工具，没有自动注入；全局开关不在对话页展示；记忆中心的唯一 UI 入口仍是 Dashboard 按钮。
7. **建议顺序**：先做 **P0 正确性与可观测性**（索引一致性、检索阈值、统一搜索、来源/使用记录），再做 **P1 写入治理**（去重、更新工具、每会话开关、入口整合、评测），最后再考虑 **P2 自动抽取、后台整合、时序/图记忆**。对 local-first 产品，不建议第一步就上云端式全自动记忆。

---

## 1. 调研对象

| 类别 | 对象 | 为什么选它 |
|---|---|---|
| 开源框架 | LangGraph / LangChain | 短/长期记忆的通用原语：checkpointer + Store |
| 开源记忆层 | Mem0 | 专门做 Agent memory 的代表，当前 v3 算法有明确取舍 |
| 开源图记忆 | Zep / Graphiti | 时序知识图谱、事实失效、混合图检索 |
| 开源 Agent | Letta | 自编辑记忆、MemFS、dreaming 后台整合 |
| 开源多 Agent | CrewAI | 统一 Memory、LLM 分类、复合评分 |
| 开源 Agent 框架 | LlamaIndex | 短期 token 记忆 + 长期记忆块（static/fact/vector） |
| 商用产品 | ChatGPT | 已保存记忆 + 过去聊天 + 来源/反馈/临时聊天 |
| 商用产品 | Claude | 话题式记忆、后台整理、项目记忆、每会话开关 |
| 商用产品 | Gemini | 过去聊天偏好个性化与用户控制 |
| 商用产品 | Microsoft 365 Copilot | Saved memories、推断细节、合并/更新/删除 |
| 商用编码 Agent | Cursor | 按项目存储的 Memories，与 Rules 分离 |
| 商用编码 Agent | Windsurf | Cascade 自动生成/自动调用 Memories，与 Rules/AGENTS.md 分工 |
| 平台记忆服务 | Google Vertex AI Agent Engine Memory Bank | 从会话/事件生成事实记忆，平台托管 |
| 平台 API 模式 | Anthropic Claude API Memory Tool | 客户端文件式记忆工具，存储由应用控制 |

---

## 2. 横向对比

### 2.1 开源框架/记忆层

| 系统 | 记忆形态 | 写入/整合 | 检索与注入 | 对 mdgo 的启示 |
|---|---|---|---|---|
| **LangGraph** | 短期的线程状态（checkpointer）+ 跨线程长期 Store（命名空间 + key-value） | 由开发者在图中显式写入；Store 支持语义检索索引 | 图节点按需读取；Store 支持语义检索 | 「短期会话状态」和「长期跨会话记忆」应是两层；mdgo 现在只做了长期层，短期由对话历史/压缩另行处理 [S8][S9] |
| **Mem0** | 事实条目、metadata；Platform 另有内建图记忆 | 当前 OSS v3：单次 LLM 抽取，**ADD-only**（不做隐式 UPDATE/DELETE）；写入前查相关记忆避免重复；更新/删除是显式操作；Platform 单次抽取 + 自动图记忆 | 检索可用关键词/向量/混合；Platform 为多信号混合 | 不自动改写旧记忆也能是可接受的工程选择；关键是要有查重和显式更新入口 [S10][S11][S12] |
| **Zep / Graphiti** | 时序 Context Graph：实体、关系、事实（边）、episode（来源） | 从 episode 抽取实体和关系；事实有有效期；新事实可使旧事实失效 | 时间 + BM25 + 语义 + 图遍历混合检索；支持时间点查询 | 记忆不只是文本条目，还有「何时为真」「与谁相关」「来自哪次交互」；mdgo 目前只有 `expires_at` [S13][S14] |
| **Letta** | 当前主推 git-backed MemFS（可检查、可编辑、可版本化）；历史/兼容概念包括 memory blocks、archival memory | Agent 自编辑；`/remember`；后台 dreaming 子代理复看对话、整合经验、更新记忆 | 记忆作为上下文/工具的一部分；可检查 memory graph、文件与 Git diff | 「记忆可审计、可回滚」很值得借鉴；后台整合适合长生命周期 Agent [S15][S16] |
| **CrewAI** | 单一统一 Memory，替代旧的多类记忆 | 写入时 LLM 分析内容，推断 scope、categories、importance | 自适应深度召回；语义相似度 + 新近度 + 重要性复合评分；结果带 `match_reasons` | 记忆排序不应只用相似度；应展示命中的原因，便于调试与用户理解 [S17] |
| **LlamaIndex** | 短期：token 限制的消息记忆；长期：StaticMemoryBlock、FactExtractionMemoryBlock、VectorMemoryBlock | 短期达到 token 上限后 flush 到长期块；fact block 用 LLM 抽取；vector block 存历史对话 | 块按优先级/语义检索；记忆可作为长期块合并进上下文 | 记忆块可以有明确角色：静态资料、事实抽取、历史向量；mdgo 的 `kind` 目前只是标签，没有不同行为 [S18] |

### 2.2 商用 Agent 产品

| 产品 | 记忆形态 | 写入/整理 | 检索/使用 | 治理与差异化 |
|---|---|---|---|---|
| **ChatGPT** | 已保存记忆、过去聊天、自定义指令、可用的文件/连接应用；改进版记忆摘要 [S1] | 用户要求记住，或系统自行保存有用上下文；改进版会持续更新摘要 | 只在相关信息可能改善回复时查找；回复可显示「来源」；支持「为什么记得」、纠正、标记相关/不相关 [S1] | 临时聊天不创建/更新记忆；锁定聊天、项目级记忆；可关闭「引用聊天记录」；隐私与工作区管理员控制 [S1] |
| **Claude** | 以「话题」保存的独立记忆；项目记忆；过去聊天检索是另一条 RAG 工具路径 [S2] | 对话中自动保存话题，不是对话结束后做总结；用户可说“记住这个”；后台会链接相关笔记、合并重复、把过时内容移入 History；不会自动新增事实 [S2] | 发消息时自动查找相关记忆；过去聊天由用户调用检索，并显示为工具调用和引用 [S2] | 每个聊天可在开始前关闭 Memory；项目 memory 可继承/隔离；敏感主题默认不存；账号级/组织级控制；可编辑/删除/重置 [S2] |
| **Gemini** | 从过往聊天中学习关键细节和偏好 [S3] | 自动学习；设置中有「Personal context → Your past chats with Gemini / Memory」 | 在后续对话中用于个性化回复 | 默认开启，可随时关闭；用户可在 Gemini Apps Activity 中管理/删除聊天 [S3][S4] |
| **Microsoft 365 Copilot** | Saved memories + 从聊天推断的细节（如角色、常见任务、想提升的技能） [S5] | 自动保存或询问是否保存；会合并相关内容、更新过时信息、按要求移除 [S5] | 作为生成回复的上下文；结合 Copilot Chat / M365 工作数据、使用信号、个人资料 [S5] | Copilot Memory 默认开启；可逐条或全部删除；可关闭保存；企业/个人控制 [S5] |
| **Cursor** | 按项目存储的 Memories [S6] | 从对话中记住事实；用户可显式要求记住 | 未来对话引用；与 Rules 分开 | 可在 Settings 管理；1.0 时期为 beta [S6] |
| **Windsurf** | Cascade 自动生成、按相关性自动取回的 Memories [S7] | 对话中遇到值得记住的上下文时自动生成；也可要求它创建 | 认为相关时自动召回 | 文档明确把「持久知识/规则」交给 Rules 或 AGENTS.md，Memories 更适合一次性上下文 [S7] |
| **Vertex AI Agent Engine Memory Bank** | 从会话/事件生成的事实记忆 [S19] | 写入 session/events，再触发 memory generation；范围为同一 scope 的 consolidation | 平台托管检索/使用 | 面向生产 Agent 的托管记忆服务；显式 scope 与 consolidation 边界 |
| **Claude API Memory Tool** | 由应用实现存储的文件式记忆工具 [S20] | Claude 只发出文件操作请求；应用实际执行并返回 tool_result | Claude 在对话中按需读写文件 | 存储与合规留在应用；适合希望完全控制 memory 后端的开发者 |

### 2.3 共同点

- **记忆与会话历史分开**：短期上下文靠滑窗/压缩，长期记忆靠 Store、memory block、图或独立服务。
- **写入权限和记忆质量是产品问题**：自动保存能提升体验，但必须有「可见、可改、可关、可删」。
- **检索质量比容量重要**：主流系统要么按相关性按需检索，要么分层（常驻核心 + 可检索长期），而不是把最像的全部塞进去。
- **用户可见性是分水岭**：来源、为什么记得、相关/不相关反馈、每会话开关，这些是产品能力，不是纯后端优化。
- **不同系统对「自动改写」的答案不同**：Claude/Copilot 会后台整理，Mem0 v3 更偏向累积 + 显式更新，Zep 用事实失效保留历史。三者都成立，关键是选择可解释的模型。

---

## 3. 记忆机制拆解

### 3.1 写入：谁决定「值得记」

| 模式 | 代表 | 特点 |
|---|---|---|
| 手动/显式工具 | 早期 ChatGPT、mdgo 当前、LangGraph/LlamaIndex 的开发者写入 | 准确、可解释；依赖用户或模型主动调用 |
| 自动抽取 | ChatGPT、Claude、Gemini、Copilot、Cursor、Windsurf、Mem0 | 体验好；需要控制、审阅、去重和隐私策略 |
| Agent 自编辑 | Letta（MemFS/记忆块）、Claude API Memory Tool | Agent 拥有写能力，适合长期/自主 Agent；需要审计/回滚 |
| 后台整理 | Letta dreaming、Claude 后台 review | 不阻塞主回复，可合并/降优先级/过期；会增加后台计算与调试复杂度 |

**对 mdgo 的启示**：当前是「显式 + Agent 工具」模式，准确但用户需要知道要主动说“记住”。下一步不必直接做全自动抽取；更稳妥的是**可选自动抽取 + 审阅/确认队列**，或低成本的“记住这个”快捷操作。

### 3.2 整合：去重、合并、冲突

- **Claude**：后台链接相关笔记、合并重复、把过时行放入 History，但不新增事实 [S2]。
- **Copilot**：合并相关记忆、更新过时信息、按要求删除 [S5]。
- **Mem0 当前 v3**：写入前查相关记忆避免重复；当前 OSS 倾向 ADD-only，更正/删除显式执行 [S10][S11]；Platform 有自动图记忆 [S12]。
- **Zep/Graphiti**：不删除旧事实，而是用时间区间让旧事实失效，保留历史 [S13]。
- **CrewAI**：写入时由 LLM 推断 scope/类别/重要性 [S17]。
- **mdgo**：写入直接插入；编辑页有前端相似记忆提示；没有服务端去重、冲突判断或合并 [代码：`memory-center.js` 的 `updateSimilarHint`]。

### 3.3 存储与表示

主流有四类：
1. **关系表 + 关键词/向量**：LangGraph Store、LlamaIndex、mdgo。
2. **图谱 + 时序**：Zep/Graphiti、Mem0 Platform。
3. **文件式/块式**：Letta MemFS、LlamaIndex memory blocks、Claude API Memory Tool。
4. **托管记忆服务**：Vertex Memory Bank、Mem0 Platform。

没有一种表示适用于所有场景：
- 低数量、偏好/约定为主：关系表 + 混合检索足够；
- 关系/时序/来源重要：图与时序更有价值；
- 需要人工审计/编辑：文件或话题式 UI 更直观。

### 3.4 检索与注入

- **分层检索**：LangGraph 区分 checkpointer 和 Store [S8][S9]；ChatGPT/Claude 的记忆不是每次全部带入。
- **按需/相关性门控**：ChatGPT 表示只在相关上下文可能有帮助时查找 [S1]；Claude 自动查找相关记忆 [S2]。
- **多信号排序**：CrewAI 的语义相似度 + 新近度 + 重要性复合评分，并给出命中原因 [S17]。
- **图 + 时间 + 语义 + 关键词**：Graphiti 的混合检索 [S13]。
- **核心/常驻与可检索分开**：Letta 的 memory blocks 是模型可编辑的常驻核心；ChatGPT 的自定义指令也是常驻类；LlamaIndex 支持静态块 [S1][S15][S16][S18]。
- **工具检索**：Claude 的过去聊天检索以 RAG 工具调用出现 [S2]；mdgo 的 `search_memory` 也是显式工具。

### 3.5 控制与透明

- **来源与反馈**：ChatGPT 的 Sources 面板可查看来源、纠正、标记相关/不相关、问“为什么记得” [S1]。
- **可编辑与重置**：Claude 的 Topics 编辑/删除/重置；Gemini 可关闭和删除历史；Copilot 可逐条/全部删除 [S2][S3][S5]。
- **粒度**：Claude 支持每会话开关 [S2]；Cursor 按项目 [S6]；Claude 有项目记忆 [S2]。
- **敏感/隐私**：Claude 默认不存敏感主题，可显式开启 [S2]；ChatGPT 有临时聊天、锁定聊天、工作区控制 [S1]。
- **合规**：Copilot 的工作区/企业控制、Claude 的组织级控制，说明 memory 已不只是 UX，而是数据治理对象 [S1][S2][S5]。

---

## 4. mdgo 当前记忆链路

### 4.1 总链路

```text
用户输入
  ├─ Agent 模式（agent_query）
  │    └─ search_hybrid(query, dir_path, 3)
  │         └─ 追加到生成上下文（preamble）
  │              └─ LLM
  ├─ Chat 模式（kb_llm_query）
  │    └─ search_hybrid(query, dir_path, 3)
  │         ├─ v3/OpenAI 兼容：LoopAgent turn context（保持 system 静态）
  │         └─ Anthropic：追加到 system message
  │              └─ LLM
  ├─ DocAgent（doc_agent_query）
  │    └─ include_memory && 全局开关
  │         └─ MemoryStore::search（关键词，非 hybrid）top 5
  │              └─ 追加到 system prompt
  ├─ search_memory 工具（主 Agent / 子代理 / 定时任务可选）
  │    └─ search_hybrid(query, dir_path, limit=5/最大20)
  ├─ remember / forget 工具
  │    └─ MemoryStore::create / delete
  └─ 记忆中心 UI（Dashboard 入口）
       ├─ memory_list / memory_search / memory_get
       ├─ memory_create / memory_update / memory_delete
       └─ memory_settings_get / memory_settings_set
            └─ MemoryStore（SQLite memory.db）
```

### 4.2 入口与写入

| 写入入口 | 当前行为 | 备注 |
|---|---|---|
| 记忆中心新建/编辑 | 表单：标题/正文/类型/作用域/标签关键词/有效期；相似记忆仅提示 | 唯一完整的手工编辑 UI |
| `remember` 工具 | Main Agent 的 BASE_TOOLS；可写 project/global、kind、keywords、expires_in_days | 无 update 工具；定时任务中取决于任务工具勾选；子代理明确不可写 |
| `forget` 工具 | 按 id 删除 | 只按 id，不检查语义 |
| Agent 自动写入 | 无 | 不会从对话/任务自动抽取 |
| 外部导入/同步 | 无 | 没有 import/export |
| 记忆中心入口 | Dashboard 快捷菜单 → 记忆中心 | Agent 聊天工具栏没有「记忆」按钮；remember 工具事件没有专用「查看/管理」卡片（以当前代码为准） |
| DocAgent 的 `include_memory` | 只影响注入，不构成写入 | 默认未开启；全局开关关闭时无效 |
| 定时任务/子代理 | 可在工具白名单中显式调用 memory 工具 | 没有自动注入；`remember`/`forget` 在子代理中被明确排除 |

### 4.3 存储与检索

- **数据库**：系统级 SQLite `memory.db`；`memory_items` 字段包含 `id/scope/dir_path/kind/title/body/keywords/source_ref/expires_at/created_at/updated_at/revision`。
- **作用域**：`project` 按 `dir_path` 归属当前知识库；`global` 的 `dir_path=''`；可见域为「当前知识库 ∪ 全局」。
- **全文索引**：`memory_fts` FTS5，`tokenize='unicode61'`；write 后全量重建。
- **向量索引**：内存中的 `MemoryVectorIndex`；惰性 `sync`，只给缺失的 id 补 embedding；`prune` 删除已删 id；没有按内容变化重建。
- **融合**：`search_hybrid` 用关键词（FTS/降级扫描）∪ 向量，RRF 融合；权重 0.4/0.6，k=60；无相关性阈值。
- **管理页搜索**：`memory_search` 命令调用 `MemoryStore::search`（FTS5/关键词），不是 `search_hybrid`；limit 20。
- **DocAgent 检索**：`MemoryStore::search`（关键词）top 5。
- **Agent/Chat 注入**：`search_hybrid` top 3。
- **search_memory 工具**：`search_hybrid`，默认 5、最大 20。

### 4.4 管理页面与设置

- 概览 5 项：可用/项目/全局/30 天内到期/自动参考状态。
- 管理清单：浏览、搜索（最多 20 条）、作用域筛选、类型筛选、30 天内到期、排序、分页 50、详情、编辑、删除。
- 设置：全局「回答时参考长期记忆」开关；可见范围说明；帮助弹层。
- 开关：`app_settings.json` 的 `memory.reference_enabled`，默认 true；只控制自动注入，不控制 memory 工具。

### 4.5 当前优势

- **本地优先**：SQLite + 本地 embedding，隐私边界清晰。
- **作用域明确**：项目/全局两级，切换作用域有二次确认；比很多框架的“全局 user_id”更贴近知识库产品。
- **管理页面完整**：概览、列表、筛选、详情、编辑、删除、设置已有可用的产品化界面。
- **写入安全**：子代理不能 `remember`/`forget`；工具写权限与 UI 管理分离。
- **并发/过期**：`expected_revision` 乐观锁、`expires_at` 过期过滤，超出多数开源框架的默认能力。
- **检索已有混合化基础**：FTS5 + 向量 + RRF；失败自动降级。

---

## 5. 可优化点与差异清单

### 5.1 写入与生命周期

| 编号 | 问题/差异 | 现状证据 | 行业参考 | 建议 | 优先级 |
|---|---|---|---|---|---|
| A1 | 没有自动记忆抽取 | 只有手动 UI 和 `remember` 工具；没有 conversation→memory 流水线 | ChatGPT/Claude/Gemini/Copilot/Cursor/Windsurf 自动保存或建议保存 [S1][S2][S3][S5][S6][S7] | **可选**自动抽取 + 审阅队列；默认不要静默写入 | P2 |
| A2 | 写入无去重 | `MemoryStore::create` 直接 INSERT；UI 只在编辑时有相似提示 | Mem0 写入前查相关记忆避免重复 [S10]；Claude/Copilot 会合并 [S2][S5] | 写入前用关键词/向量相似度查重；返回 `similar[]`，让调用方选择跳过/更新 | P1 |
| A3 | Agent 不能更新已有记忆 | 工具只有 remember/forget/search_memory；更新只在记忆中心 UI | OpenAI/Copilot 等支持记得/更正；Mem0 显式 update [S11][S5] | 增加 `update_memory` 工具或 `remember` 带 id/expected_revision；保留 revision 乐观锁 | P1 |
| A4 | 冲突/时序处理弱 | 只有 `expires_at`；`revision` 不保存旧版本；Zep 式“事实失效”没有 | Zep 的周期/有效期/事实失效 [S13]；Claude 后台将过时内容移入 History [S2] | 先做“过时/冲突标记 + 手工确认”；有需求再引入 valid_from/valid_to 或历史版本 | P2 |
| A5 | 无后台整合 | 没有 dreaming/consolidation 流程 | Letta dreaming、Claude 后台 review [S2][S15] | 可选后台任务：合并重复、降权陈旧、归档；必须可回滚/可关闭 | P2 |
| A6 | 无导入/导出/迁移 | 记忆只在本机库中 | 部分产品支持导入/导出（如 Claude 的实验性导入导出）[S2] | 至少做 JSON 导入/导出；再考虑跨设备同步 | P2 |
| A7 | 来源字段没有落地 | `source_ref` 字段存在，但命令层恒定 `None`；UI 不展示 | ChatGPT 的 Sources、Claude 的引用、Zep 的 episode provenance [S1][S2][S13] | 写入时自动填 `source_ref`（会话 id/消息 id/工具调用 id/UI 来源），写入与展示同步 | P0 |
| A8 | 无删除/遗忘审计 | `delete` 是硬删除；无操作日志 | ChatGPT/Claude 有删除、重置、保留说明 [S1][S2] | 至少记录“谁在何时修正/删除”；是否保留 tombstone 另评估 | P1 |

### 5.2 检索、排序与注入

| 编号 | 问题/差异 | 现状证据 | 行业参考 | 建议 | 优先级 |
|---|---|---|---|---|---|
| B1 | 没有相关性阈值 | `search_hybrid` 只要有关键词/向量命中就返回；`agent_query/kb_llm_query` 取 top 3 自动注入 | ChatGPT 只在相关上下文可能有帮助时查找 [S1]；Claude 自动查找但会消费记忆与上下文 | 给向量、BM25、RRF 设阈值；无命中不注入；增加可配置的“最大字符/Token 预算” | P0 |
| B2 | 检索口径分裂 | Agent/Chat/`search_memory` 用 `search_hybrid`；管理页 `memory_search` 和 DocAgent 用 `MemoryStore::search` | 产品通常有统一检索策略，或明确区分 UI 搜索/注入检索 [S2] | 统一成 `search_hybrid`（或至少文档/UI 明示差异）；DocAgent 再提供“关键词/混合”选择 | P0 |
| B3 | 更新后向量陈旧 | `MemoryVectorIndex::sync` 只检查 id 是否已存在；更新内容不会重新 embedding | Mem0/LlamaIndex/Graphiti 等都会随内容更新索引 | id→内容哈希/版本；revision 变化时重建该条向量；提供测试 | P0 |
| B4 | 中文 FTS 召回弱 | FTS5 `unicode61` 不做中文分词；中文子串常无法在 FTS 命中，随后退到可见域全量扫描（10k 上限） | 行业常用多语言 embedding/分词/trigram/搜索引擎 | 引入 trigram/中文分词/双语 embedding 策略；明确 FTS 与降级路径的测试 | P1 |
| B5 | 排序信号单一 | RRF 权重固定，无新近度、重要性、使用反馈 | CrewAI 复合评分 `semantic + recency + importance` [S17] | 增加 recency/importance/usage 的轻量信号；排序可配置；UI 展示命中原因 | P1 |
| B6 | 检索查询只用当前一句 | Agent/Chat 用当前用户输入检索记忆，未使用对话上文/查询改写/意图扩展 | 主流系统通常结合会话上下文或使用查询改写；Claude 自动找相关记忆 [S2] | 对检索 query 做轻量上下文拼接/改写；避免把过多上下文带进检索 | P2 |
| B7 | 没有“常驻核心记忆” | 所谓 global 只是作用域，不是每次常驻；所有记忆都靠检索命中 | ChatGPT 的自定义指令、Letta 的 memory blocks/MemFS、LlamaIndex 静态块 [S1][S15][S18] | 增加“常驻/钉住”标志，单独 Token 预算；优先用于用户偏好、身份、固定约束 | P1 |
| B8 | `search_memory` 返回不含分数/作用域/来源 | 只返回 kind/title/body/id | ChatGPT/Claude 会把来源与相关性信号暴露给用户 [S1][S2] | 工具结果补充 score/scope/source；至少给 id/score 供 Agent 自我判断 | P1 |

### 5.3 控制、入口与覆盖

| 编号 | 问题/差异 | 现状证据 | 行业参考 | 建议 | 优先级 |
|---|---|---|---|---|---|
| C1 | 缺“为什么用了这条记忆” | 注入是静默的；没有 memory id 事件、来源或引用回执 | ChatGPT 的 Sources、Claude 的引用、CrewAI 的 `match_reasons` [S1][S2][S17] | 生成请求时记录 injected memory ids；UI 可折叠展示“参考了哪些记忆”；后续再做回答引用 | P0 |
| C2 | 缺使用反馈 | 没有 last_used/use_count/用户反馈 | ChatGPT 可标记相关/不相关、问“为什么记得” [S1] | 先记录 `last_used`/`use_count`/注入次数；UI 可标记有用/无用 | P1 |
| C3 | 开关粒度只有全局 | `memory.reference_enabled` 只控制全局；Chat/Agent 页面看不到状态；无每会话/每项目/每类型开关 | Claude 每会话 Memory 开关、项目内存；ChatGPT 项目级；Gemini/Copilot 账号/工作区控制 [S1][S2][S3][S5] | 至少增加：对话页显示全局状态 + 当前会话临时关闭；后续再做项目/类型级 | P1 |
| C4 | 入口太靠后 | 唯一 UI 入口是 Dashboard；Agent 工具栏/remember 卡片入口未实现 | ChatGPT/Claude/Cursor 都能在对话内管理/查看记忆 [S1][S2][S6] | 在 Agent/Chat 工具栏加“记忆”入口；remember 工具卡提供查看/编辑/忘掉；设置页显示开关 | P1 |
| C5 | 子代理/定时任务的 memory 覆盖不一致 | 子代理仅 `search_memory` 工具；定时任务无自动注入，但可选 memory 工具；全局开关不约束工具 | Letta 共享/模型间记忆；Claude 在项目/任务间共享账户记忆 [S2][S15] | 明确策略：子代理默认是否获得当前记忆上下文；定时任务是否受开关约束；在 UI 显示 | P1 |
| C6 | 评测覆盖浅 | 内置 `memory_recall` 场景仅断言 `search_memory` 工具调用；没有召回率/精度/冲突/删除测试集 | 行业关注 memory evaluation（Mem0 有专门 Memory Evaluation 文档）[S21] | 建立离线评测：recall@k、注入前阈值、过期过滤、scope 隔离、冲突/重复、删除生效 | P1 |
| C7 | 敏感内容/隐私控制弱 | 没有敏感记忆过滤、隐私级别或“勿记”开关 | Claude 敏感主题默认不存；ChatGPT 临时/锁定聊天、工作区控制 [S1][S2] | 新增记忆时敏感信息提示（UI 已有警示）；可在 Agent 工具层做拒写/脱敏；临时会话不写记忆 | P2 |
| C8 | 无跨设备/共享/团队能力 | memory.db 本机；无导入导出/同步 | ChatGPT 工作场所控制、Copilot 企业控制、Claude 组织级控制 [S1][S2][S5] | 作为差异点保留 local-first；若未来要多人使用，再设计共享与审计 | P2 |

### 5.4 现有实现与文档口径不一致

| 项目 | 现状 | 文档/产品口径 |
|---|---|---|
| 管理页搜索 | `memory_search` 走 `MemoryStore::search`（FTS/关键词） | PRD §6.2.2 写的是与 Agent 同源的 `search_hybrid`；技术方案 §0 又写 `MemoryStore::search`，两处口径不一致 |
| Agent 工具栏「记忆」按钮 | 当前未实现 | PRD §5.2 列为入口 |
| remember 工具卡 | 当前是通用工具轨迹卡片，没有专用「查看/忘掉」记忆卡 | PRD §6.6 规划了 remember 工具卡 |
| `source_ref` | 命令层恒为 `None`，UI 不展示 | PRD §6.3 要求展示已有来源/「未记录」 |
| 相似记忆阈值 | 前端使用 Jaccard ≥ 0.18 | PRD §6.3 写的是 ≥ 0.42 |
| revision 语义 | 只保存版本号，不保存历史内容 | PRD 不承诺历史版本；代码注释里“旧版可追溯”的表述需要修正 |

这些不是都需要立刻补；但它们会造成“文档说 / 代码做 / 用户看到”三者不一致，建议至少先统一口径。

---

## 6. 建议路线图

### P0：先修正确性与可观测性（建议下一批就做）

1. **向量索引随内容更新失效**
   - `MemoryVectorIndex::sync` 从“只补缺失 id”升级为“按内容/revision 哈希校验”；update 时删除该 id 的旧向量或标记 dirty。
   - 补测试：更新后语义检索命中新内容、删除后不再命中、重启后惰性重建。
2. **补检索阈值与注入预算**
   - 向量、BM25、RRF 至少设置一个可配置最低分或相对阈值；无命中时**不注入**。
   - top-3 之外增加总字符/Token 预算；低相关命中不应挤占上下文。
3. **统一检索口径**
   - 管理页 `memory_search`、DocAgent、Agent/Chat/工具至少共享同一套 hybrid 策略；如 UI 搜索要保留纯关键词，需要在 UI 和文档中明确说明。
   - 解决中文 FTS 的降级路径，至少让测试能区分“FTS 命中”与“扫描兜底”。
4. **建立注入审计与来源**
   - 每次注入记录 `memory_id`、score、命中路径（keyword/vector）、目标（Agent/Chat/DocAgent）。
   - `source_ref` 自动写会话/消息/UI 来源；记忆中心展示来源。
   - 对用户提供“本次回答参考了哪些记忆”的可折叠信息，或至少在调试日志可查。

### P1：写入治理与产品闭环

1. `remember`/`memory_create` 写入前去重（可返回相似候选，由 Agent 或 UI 决定跳过/更新）。
2. 增加 `update_memory` 工具；未必要时允许 `remember` 带 `id + expected_revision`，保持并发安全。
3. 增加每会话临时关闭记忆、对话页可见的全局开关状态；全局开关与 DocAgent 复选框的 disabled 提示同步。
4. 聊天/Agent 工具栏增加记忆入口；remember 工具卡增加“查看/编辑/忘掉”；记忆中心作为详情页跳转。
5. 记录 `last_used`/`use_count`/注入次数；引入“有用/无用”反馈或至少可标错的来源面板。
6. 建立记忆评测集：偏好召回、项目隔离、过期、删除、冲突、重复、无命中。现有一个 `memory_recall` 场景仅检查工具调用，不足以评估质量。
7. 明确子代理与定时任务的记忆策略：是否自动注入、是否继承当前项目、是否受全局开关/工具白名单影响。

### P2：能力跃迁（按产品定位取舍）

1. **可选自动抽取 + 审阅队列**：从对话里抽候选记忆，用户确认或可一键撤销；本地模型/本地规则优先。
2. **后台整合（sleep-time/dreaming 式）**：纠错、合并重复、降低陈旧记忆权重、归档；支持关闭和回滚。
3. **时序与图记忆**：当实体关系、历史决策、项目演进成为核心场景时，再评估 Graphiti 式时序图；不要为了“对齐”提前引入。
4. **跨设备/团队/导入导出**：如果 mdgo 走向多人/多端，再处理同步、权限、审计与保留策略。
5. **规则/技能与记忆的边界**：参考 Windsurf（Memories vs Rules/AGENTS.md）[S7]，把“可变的经历/偏好”与“稳定的行为约束”分开，不要让记忆库膨胀成规则库。

---

## 7. 对 mdgo 的设计建议（一句话版）

> **记忆不是“更多检索”，而是“可解释的写入 + 可控制的检索 + 可追溯的使用 + 可撤销的生命周期”。**

对 mdgo 最划算的下一步不是马上模仿 ChatGPT/Claude 的自动抽取，而是：

1. 先做 **检索正确性**（阈值、统一搜索、向量失效、中文检索）；
2. 再把 **记忆的来源、使用记录、反馈** 做出来；
3. 然后补 **写入去重、更新工具、每会话开关、入口整合**；
4. 最后在本地-first、用户可控的前提下，再考虑自动抽取、后台整合和时序图。

---

## 参考来源

- [S1] OpenAI Help Center：ChatGPT 中的记忆（重新获取于 2026-12-16）— <https://help.openai.com/zh-hans-cn/articles/8590148-memory-in-chatgpt>
- [S2] Claude Help Center：Use Claude’s chat search and memory to build on previous context（重新获取于 2026-12-16）— <https://support.claude.com/en/articles/11817273-use-claude-s-chat-search-and-memory-to-build-on-previous-context>
- [S3] Google Blog：Use past chats to get more personalized responses（2026-02-26）— <https://blog.google/intl/en-ca/feed/use-past-chats-to-get-more-personalized-responses/>
- [S4] Google Gemini Help：根据过往 Gemini 对话的记忆取得个人化体验 — <https://support.google.com/gemini/answer/16598469>
- [S5] Microsoft Support：Manage Copilot Memory in Microsoft Copilot（updated 2026-02）— <https://support.microsoft.com/en-us/microsoft-365-copilot/manage-copilot-memory-in-microsoft-365-copilot>
- [S6] Cursor Changelog 1.0：Bugbot, Background Agent access to everyone, and one-click MCP install（2025-06-04）— <https://cursor.com/en-US/changelog/1-0>
- [S7] Windsurf Docs：Cascade Memories — <https://docs.windsurf.com/windsurf/cascade/memories>
- [S8] LangGraph Docs：Stores — <https://docs.langchain.com/oss/python/langgraph/stores>
- [S9] LangGraph Docs：Memory（short-term / long-term）— <https://docs.langchain.com/oss/python/langgraph/add-memory>
- [S10] Mem0 Docs：How Mem0 Works — <https://docs.mem0.ai/core-concepts/how-it-works>
- [S11] Mem0 Docs：Open Source — Migrating to the New Memory Algorithm（v2→v3）— <https://docs.mem0.ai/migration/oss-v2-to-v3>
- [S12] Mem0 Docs：Platform — Migrating to the New Memory Algorithm（v2→v3）— <https://docs.mem0.ai/migration/platform-v2-to-v3>
- [S13] Zep Docs / Graphiti Overview — <https://help.getzep.com/v2/graphiti/getting-started/overview>
- [S14] Zep Docs：Key Concepts — <https://help.getzep.com/v2/concepts>
- [S15] Letta Docs：Memory & dreaming — <https://docs.letta.com/configuration/memory>
- [S16] Letta Docs：Context hierarchy（Memory Blocks / Archival Memory）— <https://docs.letta.com/v1-sdk/memory/context-hierarchy>
- [S17] CrewAI Docs：Memory — <https://docs.crewai.com/v1.15.52/en/concepts/memory>
- [S18] LlamaIndex Blog：Improved Long & Short-Term Memory for LlamaIndex Agents（2025-05-13）— <https://www.llamaindex.ai/blog/improved-long-and-short-term-memory-for-llamaindex-agents>
- [S19] Google Cloud Docs：Quickstart with Vertex AI Agent Engine SDK / Memory Bank — <https://docs.cloud.google.com/agent-builder/agent-engine/memory-bank/quickstart-api>
- [S20] Anthropic Docs：Memory tool（Claude API）— <https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool>
- [S21] Mem0 Docs：Memory Evaluation — <https://docs.mem0.ai/core-concepts/memory-evaluation>

### mdgo 代码依据

- `tauri/src-tauri/src/core/memory/mod.rs`
- `tauri/src-tauri/src/core/memory/vector.rs`
- `tauri/src-tauri/src/commands/memory.rs`
- `tauri/src-tauri/src/commands/llm.rs`
- `tauri/src-tauri/src/core/agent/loop_tools.rs`
- `tauri/src-tauri/src/core/agent/mod.rs`
- `tauri/src-tauri/src/core/subagent/mod.rs`
- `tauri/src-tauri/src/core/agent_schedule/runner.rs`
- `tauri/src-tauri/src/core/eval/mod.rs`
- `css_js/modules/memory-center.js`
- `main.html`
- `docs/memory-center/PRD-Agent记忆中心.md`
- `docs/memory-center/技术方案.md`
