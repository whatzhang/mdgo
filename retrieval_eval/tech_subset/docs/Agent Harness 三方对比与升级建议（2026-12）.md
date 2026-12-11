# Agent Harness 三方对比与升级建议（mdgo / DeepSeek Harness / Pi）

> 审计日期：2026-12-07
> 主体：mdgo 自研 Agent Harness（`tauri/src-tauri/src/core/loop` + `core/agent` + Rust 工具/会话/安全层）
> 参照：DeepSeek Harness `0.2.2-rc.5`（下文简称 DSH）、Pi `@earendil-works/pi-coding-agent 1.8.0`（下文简称 Pi）
> 方法：只读阅读 mdgo 当前工作区代码、DSH 解包后的 `src` 源码、Pi 官方文档/仓库；未修改任何代码，未在本轮运行测试。
> 说明：本文不把“文档写了”当作“代码实现了”。mdgo 现有几份 Agent 文档中的过时结论，已在第 8 节用代码逐条纠正。
> Pi 版本/命名：当前 npm `@earendil-works/pi-coding-agent` 为 1.8.0；旧 `badlogic/pi-mono`、`@mariozechner/*` 已在 2026-05 迁移，旧资料视为过期。

---

## 0. 结论先行

1. **mdgo 已经不是“缺基础能力”的阶段。** loop、工具契约、并行调度、事件化内存会话、审批、技能、长期记忆、RAG、子代理、计划器都有真实实现；其中 RAG、长期记忆、文档工具、桌面 UI 是明显强于 DSH/Pi 的产品壁垒。
2. **真正的差距集中在三层：事实层、边界层、平台层。**
   - **事实层**：会话日志落盘不是 append-only，而是每请求 `DELETE + 全量 INSERT`；fork 复制的是 `chat_messages`，不是事件流；因此“事件溯源”只在内存成立，崩溃恢复/回放/树查询不成立。
   - **边界层**：没有进程级沙箱、没有网络出口策略；`read-only` 仍允许 `webfetch/web_search`；MCP stdio 子进程继承全权限；本地 WS 工具桥无鉴权。
   - **平台层**：session tree UI/查询、goal/workflow/jobs 等待产品确认；PTC/Codemode、扩展机制可按需后置。Headless/RPC/SDK 经产品评估**暂不做**，不作为缺口。
3. **相对 Pi，mdgo 的功能面更完整**（多代理、记忆、RAG、审批、计划、技能、桌面 UI），但 Pi 在 **provider 广度、会话可移植性、四种运行模式、扩展热重载、上下文编辑** 上更成熟。
4. **相对 DSH，mdgo 的架构方向是对的**（事件化会话、并行工具、工具契约、审批、子代理都与 DSH 同构），但 DSH 把每个接缝都做成了可替换服务；mdgo 目前更像“一个做得不错的一体化实现”，还缺少可替换/可恢复/可观测的底座。
5. **最值得先做的 5 件事**：
   1. 会话日志改成真正 append-only + 启动回放修复；
   2. 透传 `finish_reason`，补齐 `step/end` 与终止语义；
   3. 让 `output_schema`、`timeout_ms`、`on_invalid_tool_call` 真正生效；
   4. 修复 Anthropic Messages API 的 **tool_use/tool_result 协议面**（API 格式本身已支持，缺的是 Agent 工具调用）；
   5. 做“能力 × 权限”矩阵，至少让 read-only 真正禁网络/禁子进程，再谈进程沙箱。
6. **最值得借鉴 DSH 的不是 338 个包，而是“把不确定性关进接缝”**：日志是事实、投影是视图、工具是契约、执行器可替换、策略是管道、权限是三轴。
7. **最值得借鉴 Pi 的不是“极简”，而是“可搬运”**：JSONL 树会话、`context_edit`、结构化 compaction、`agent_settled` 两态、steering/follow-up 双队列、provider 侧 strict schema、Codemode。
8. **最不该照搬的**：DSH 的包数量/HMR/pnpm 插件市场/PTC 复杂度；Pi 的“无沙箱、无审批、扩展即进程内任意代码”。
9. **如果 mdgo 的定位仍是“本地文档/知识库 Agent”而不是通用 Coding Agent**，终端/CUA/远程不是优先级；应优先把“文档长任务”的会话恢复、长任务目标、批量工作流做扎实。
10. **一句话**：mdgo 现在缺的不是更多工具，而是 **可信的事实源 + 可执行的边界 + 可编排的长任务**。

---

## 1. 审计范围与三方定位

### 1.1 三方是什么

| 项目 | 定位 | 形态 | 核心差异 |
|---|---|---|---|
| **mdgo** | 本地优先的文档/知识库桌面 Agent | Tauri 2 + Rust 自研 `core/loop` + SQLite/LanceDB/Tantivy + 本地 ONNX 嵌入 | 领域深、单二进制、离线可用；平台化弱 |
| **DSH** | 插件优先的通用 Agent 运行时/平台 | TypeScript monorepo + Cordis 插件 + 338 个包 + Web/Headless/ACP/SDK | 接缝全、可替换、可多代理；重 |
| **Pi** | 极简、可改造的终端 Agent Harness | TypeScript monorepo（`pi-tui`/`pi-ai`/`pi-agent-core`/`pi-coding-agent`）+ 单代理 | 轻、可扩展、provider 广；安全边界弱 |

### 1.2 审计边界

- mdgo：`core/loop/*`、`core/agent/*`、`core/subagent`、`core/memory`、`core/approval`、`core/security`、`core/skill`、`core/mcp`、`core/eval`、`commands/llm.rs`、`services/chat.rs`。
- DSH：`dsh-agent`、`dsh-agent-loop`、`dsh-session*`、`dsh-tools`、`dsh-tool-executor-*`、`dsh-sandbox*`、`dsh-compaction*`、`dsh-subagent`、`dsh-workflow`、`dsh-goal`、`dsh-jobs`、`dsh-schedule`、`dsh-headless`、`dsh-acp`、`dsh-sdk-*`、Cordis/HMR/Plugin Manager。
- Pi：`docs.pi.dev/latest`、`earendil-works/pi` 的 `packages/agent`、`packages/ai`、`packages/coding-agent` 文档与源码。
- 未覆盖：mdgo 前端全部交互细节、DSH 所有 React 组件、Pi TUI 渲染细节；不影响本文结论。

---

## 2. mdgo 现状：强项与真实短板

### 2.1 已经做对的部分

| 能力 | 现状 | 证据 |
|---|---|---|
| Loop 状态机 | `turn = TurnStart → UserMessage(system_context) → UserMessage(user) → 0..n step → TurnEnd`；每个 step 前 `StepStart`；取消走 biased select | `core/loop/loop.rs:323-354, 373-490` |
| 工具契约 | `ToolSpec{name,description,parameters,output_schema,timeout_ms,concurrency_safe}`；`Tool` trait；`ToolRegistry`；`ToolEventSink` | `core/loop/tool.rs:22-125` |
| 并行调度 | Hook 串行裁决 → exclusive barrier → safe 组有界池（4）→ 模型序回填；取消/超时逐调用 select | `core/loop/tool_calls.rs:44-152` |
| 上下文恢复 | `OverflowRetryHook` + `retry_prepare=Session::emergency_compact`；按 step 边界确定性摘要，不调 LLM | `core/agent/loop_hooks.rs:177-189`；`core/loop/session.rs:366-476` |
| 工具缓存 | 同参数 replay 缓存 + 只读 LRU（mtime 失效）+ 文件列表快照（30min） | `core/loop/loop.rs:600-686`；`core/agent/tools/cache.rs`；`core/agent/tools/mod.rs:376-474` |
| 审批 | `ask / read-only / allow-all` 三档；`approval.yaml` allow/ask/deny；60s fail-closed；MCP/Git/文件写覆盖 | `commands/approval.rs:126-205`；`core/approval/policy.rs:189-295` |
| 子代理 | 只读/写型白名单；写型强制审批；独立 request_id；`spawn_subagent`/`parallel_research`；LRU 结果分页 | `core/subagent/mod.rs:20-73, 134-289` |
| 长期记忆 | `MemoryStore` + FTS5 + 向量 RRF；两级作用域；revision 审计；注入 turn_context（保护前缀缓存） | `core/memory/mod.rs:89-173, 457-542`；`commands/llm.rs:1857-1878` |
| 技能 | L1 目录 + L2 约束摘要 + L3 references 按需读取；三层门禁 | `core/agent/loop_hooks.rs:36-148`；`core/skill/activation.rs` |
| MCP | stdio + streamable HTTP；180s initialize；自动重连；`mcp_<server>_<tool>`；参数/URL 脱敏 | `core/mcp/mod.rs:447-585, 806-1000` |
| 安全细节 | 路径 canonicalize + `.mdgo` 拒绝 + 1MB 写上限；SSRF 防护；注入包裹；API Key 脱敏 | `core/agent/tools/mod.rs:519-560, 3082-3230`；`core/security/mod.rs` |
| 评测素材 | `core/eval` 场景/断言/YAML；`src/bin/benchmark.rs` | `core/eval/mod.rs`；`src/bin/benchmark.rs` |

### 2.2 真实短板（不是“文档没写”，是代码没做到）

| 短板 | 代码事实 | 影响 |
|---|---|---|
| **会话不是真正 append-only** | `upsert_session_events` 每请求 `DELETE FROM session_events` 后全量 INSERT，`seq` 从 0 重排；`load_session_events` 无生产消费者 | 崩溃丢整轮、无法回放/审计、fork 无法基于事件 |
| **fork 不是事件分支** | `fork_session` 复制 `chat_messages` 前 N 条 + `parent_id`/`branch_point`，与 `session_events` 无关 | 分支不可重放，树查询/回滚语义弱 |
| **finish_reason 被丢弃** | `StreamEvent::Finish(_reason) => { finished = true; }`；`Length/ContentFilter` 静默当完成 | 截断无提示、无续写；UI 误判完成 |
| **MaxTurns 语义错** | `steps > max_turns` 时记 `TurnEndReason::MaxTokens`；`StepEnd` 从未 append | 审计口径错误、时间线缺 step 结束 |
| **工具契约空转** | `output_schema` 全仓无读取方；`timeout_ms` 仅 7 个工具；`on_invalid_tool_call` 无调用点 | 输出不可校验、工具可挂死、模型调错工具无自纠 |
| **取消产生未配对 tool_call** | 流中途取消走 `AssistantMessage{interrupted:true}`，已流出的 tool_calls 没有合成 result；`derive_history` 会整段剔除 | 事件日志 call/result 不平衡，回放不可信 |
| **chat/doc 无溢出恢复** | 只有 RAG 路径挂 `OverflowRetryHook` + `retry_prepare`；`kb_llm_query_loop_v2`、`doc_agent_query` 未挂 | 纯对话/文档 Agent 上下文溢出=整轮失败 |
| **Anthropic Messages API 工具协议未接入** | API 格式（`protocol=anthropic`）已支持，但适配器只解析 `text_delta`；`split_system` 丢弃 tool_calls/tool 消息，`CompletionRequest.tools` 不发送，`complete()` 恒空 tool_calls / `Stop` | 纯聊天/规划/摘要可用；**所有需要模型主动调工具的 Agent 路径退化为纯文本**，用户无感知 |
| **无进程沙箱/网络出口策略** | 全仓无 sandbox/JobObject/AppContainer/seccomp 符号；只有工具名级权限模式 | read-only 仍可 `webfetch/web_search` 外发；MCP 子进程全权限 |
| **WS 工具桥无鉴权** | `127.0.0.1:0`，无 token/Origin 校验 | 同机任意进程可连、可伪造工具回执 |
| **token 预算仍是字符近似** | `CHARS_PER_TOKEN=2`；`system_cap/context_cap` 只参与算数，不实际裁剪 | 大检索上下文仍可能撑爆；预算数字不可信 |
| **子代理一次性** | 无续跑、无 list/send/interrupt、无后台执行、无 per-agent token/时长预算 | 长调研无法分段推进/纠偏 |
| **计划/清单不跨轮** | plan 只注入单请求 context；`todo_write` 每请求 `reset_todo` | 多轮长任务丢计划与清单 |
| **评测未闭环** | `core/eval` 零引用、`allow(dead_code)`；无自动化执行器/CI（Headless 已决定不做） | 改动无法量化回归 |
| **单体文件过大** | `loop_tools.rs` 4.8k 行、`tools/mod.rs` 3.8k 行、`commands/llm.rs` 3.5k 行 | 维护/评审成本高，易出单位/路径 bug |

> 这些结论与 mdgo 现有文档的冲突点，见第 8 节。尤其是“`on_invalid_tool_call` 已实现”“fork 基于事件流”“session_events append-only”三处，文档与代码不一致。

---

## 3. DSH 最值得借鉴的机制

DSH 的核心不是“功能多”，而是 **每个不确定点都被做成可替换的接缝**。以下 10 项按借鉴价值排序。

| # | 机制 | DSH 的做法 | 对 mdgo 的价值 |
|---|---|---|---|
| 1 | **append-only 会话 + surface replace** | `Session.append` 单调 seq；消息是 surface 投影；压缩用 `surfaceOp: replace` 遮蔽旧区间，不删除历史 | 直接解决 mdgo“快照式持久化、无法回放/fork”的 P0 |
| 2 | **turn/step + 双边界 inbox** | `next-turn`（followup）与 `next-step`（steer/inject）两个投递边界；`agent/turn-stopping` 可协商是否结束 | 让用户能在工具执行间隙引导，而不是只能整体取消 |
| 3 | **工具 canonical output + render 投影** | `defineTool` 强制声明 `output.schema` 与 `render`；执行返回 canonical JSON，模型看到的是 render 后的内容 | 让 `output_schema` 真正生效；UI/模型/程序调用共享同一契约 |
| 4 | **工具执行管道 + guard** | prepare → pre-execute waterfall → approval → guard → dispatch → post-execute → finalize；guard 只能 deny，不能把 deny 翻回 allow | 把审批、注入防护、输出清洗从工具内部提到统一管道 |
| 5 | **Executor seam（native / PTC）** | Native 直接暴露工具；PTC 只暴露 `run_code`，程序内再调工具，共享策略/审批/日志 | 为“多次工具往返”提供降本路径，但可后置 |
| 6 | **输出保留 + spill locator** | 超预算时保留 head/tail，完整内容写 spill，返回 locator；工具结果可恢复 | 解决 mdgo 12k/24k 硬截断后“信息永久丢失” |
| 7 | **Projection registry** | 每个 committed event 同步折叠到投影；token usage、inbox、goal、todo、approval 都是投影 | 让 UI/统计/恢复不再各自解析事件 |
| 8 | **Subagent provider seam + settlement** | 子代理立即返回 activation，结果自动回父 inbox；spawn/fork/ACP/SDK 可替换 | mdgo 现在子代理只能同步等摘要，长任务体验差 |
| 9 | **Goal 持久目标 + round driver** | 目标跨 turn/resume/fork；CAS revision；round cap（默认 256）；blocked 需连续条件 | 为“多轮长文档任务”提供有界自治，而不是靠聊天历史 |
| 10 | **权限三轴 + 严格更宽 escalation** | sandbox mode（read-only/workspace-write/danger-full-access）× approval policy（ask/never）× permission preset；升级只能更宽且需 justification | 比 mdgo 的“工具名级 ask/read-only/allow-all”更接近真实边界 |

补充值得借鉴、但优先级稍低：

- **Jobs output ring**：后台长任务可增量读、可观察、可 kill；mdgo 只有请求内同步工具。
- **Session query + SQLite FTS**：日志是权威，索引是可丢弃派生；mdgo 目前 `search_sessions` 用 `LIKE`。
- **Compaction 先 prune 再摘要**：先无模型裁剪 tool result，仍超预算才调 LLM；摘要复用原 system/tools/messages 前缀，保护 KV cache。
- **ACP/Headless/JSON-RPC/SDK**：同一内核四种集成面；mdgo 只有 Tauri IPC。
- **条件工具 / tool_search**：按 step 解析可见工具、延迟声明 MCP 工具，控制 prompt 体积。

### 3.1 DSH 自身也不是“无短板”

- **无内置 turn budget**：DSH 把 runaway 控制交给策略扩展；mdgo 有 `max_turns`，这是 mdgo 的优势。
- **root shutdown 持久化缺口**：文档自认根 context 关闭时最后一个 `turn/end` 可能只在内存。
- **分类是单维的**：安全依赖兄弟/资源比较的调用必须 exclusive。
- **338 包 / HMR / pnpm 插件市场**：平台成本高，不适合直接照搬进桌面应用。

---

## 4. Pi 最值得借鉴的机制与边界

Pi 的官方定位是“minimal agent harness，adapt it to your workflow”。它故意不做很多“产品功能”，但把 **可改造性、可搬运性、集成面** 做到了很高。

### 4.1 值得借鉴

| # | 机制 | Pi 的做法 | 对 mdgo 的价值 |
|---|---|---|---|
| 1 | **JSONL 树会话** | 一行一 entry，`id/parentId` 树；`/tree` 原地换分支、`/fork` 新 session、`/clone` 复制；`context_edit` 只改“模型可见上下文”，原文/导出/计费不变 | 直接解决 mdgo 会话树/回放/分享弱 |
| 2 | **结构化 compaction + 分支摘要** | 固定 Goal/Constraints/Progress/Decisions/Next/Critical Context 六段；`firstKeptEntryId`；`<read-files>/<modified-files>`；离开分支时生成 `BranchSummaryEntry` | mdgo 摘要缺文件清单/分支摘要，长文档任务容易丢“改过哪些文件” |
| 3 | **`agent_end` vs `agent_settled`** | 低层 run 结束 ≠ 不会自动继续（重试/恢复/队列）；`agent_settled` 才是终态 | mdgo 前端容易过早显示“完成”；长任务需要两态 |
| 4 | **steering / follow-up 双队列** | Enter 在当前 turn 工具跑完后插入并中断剩余工具；Alt+Enter 等全部结束；abort 把队列退回编辑器 | mdgo 目前只能等整轮结束或整体取消 |
| 5 | **provider 侧 strict JSON Schema** | `constrainedSampling: prefer/require/false`；内置 `read/bash/powershell/edit/write` 默认 strict-prefer；`pi-schema` 做运行时校验 | 降低“模型编造字段/漏必填”；mdgo 可以按 provider 能力渐进启用 |
| 6 | **Codemode 脚本编排** | QuickJS 沙箱里 `tools.xxx()` 并行调工具，只有脚本输出进模型；`ALL_TOOLS`/`searchTools`/`store` | 与 DSH PTC 同类；适合 30+ 工具、多步文件操作 |
| 7 | **延迟工具声明 + tool_search** | 未声明工具不进 prompt，按 BM25 检索后“下一次请求”声明 | mdgo 的 MCP/外部工具一多会撑 prompt |
| 8 | **会话即文件、可导出/分享** | JSONL + HTML 导出 + gist/Radius | 桌面应用做“会话归档/审计/交付”很实用 |
| 9 | **成本旁路记账** | `appendUsage()` 把子代理/缓存预热等非消息用量计入会话账 | mdgo 多子代理/规划/摘要调用容易漏记成本 |
| 10 | **按需技能披露** | 启动只放 name/description/path，命中才读 `SKILL.md` | mdgo 已有类似 L1/L2/L3，可继续压缩目录注入 |

### 4.2 Pi 的明确边界

- **没有内置沙箱/权限系统/逐次审批**；project trust 只控制“加载哪些项目资源”，不限制工具能碰什么。
- **核心不做 sub-agents / plan mode / 内置 todo / 后台 bash**；这些靠 extension/package/多进程。
- **扩展是进程内任意代码**，没有签名/权限清单；供应链风险由用户承担。
- **没有宿主级 UI/产物层**；TUI 文本/图片/Overlay 之外没有审批卡片、富工件预览、可嵌入面板。
- **没有多租户/服务端配额/审计**；RPC 只是 stdio JSONL，没有 HTTP 服务端/多客户端 attach。
- **没有领域知识/RAG**；对 mdgo 的文档库/图谱无原生理解，只能靠 MCP/扩展桥接。

> Pi 的“无沙箱”不适合 mdgo 直接照搬；mdgo 是桌面应用，用户会把它指向本地真实目录。

---

## 5. 三方能力矩阵

图例：✅ 完整；◐ 部分/有但弱；❌ 缺失；— 不适用。

| 维度 | mdgo | DSH | Pi | 结论 |
|---|---|---|---|---|
| Agent loop | ✅ turn/step + hooks + 取消 + 重试 + 溢出恢复 | ✅ 可替换 `AgentFactory`，inbox/step 更细 | ✅ 单代理 turn/run，语义清晰 | 同构；DSH 最可替换，mdgo 功能够用 |
| 输入模型 | ❌ 单请求，无 steer/followup | ✅ next-turn / next-step 双边界 | ✅ steer/follow-up + abort 退队列 | mdgo 明显缺 |
| 工具契约 | ◐ `ToolSpec` 有 output/timeout 字段，但未消费 | ✅ canonical output + render + guard | ✅ JSON Schema 校验 + strict | mdgo 契约“有形无实” |
| 并行工具 | ✅ exclusive barrier + 有界池（4） | ✅ 有界池（默认 10） | ✅ 默认 parallel | mdgo 可调大池 |
| 会话日志 | ◐ 内存事件源；落盘是快照 | ✅ append-only + surface replace | ✅ JSONL 树 + context_edit | mdgo P0 |
| 会话树/fork | ◐ 只有消息表 fork，无树 UI/查询 | ✅ 日志 fork + query | ✅ `/tree` `/fork` `/clone` + 分支摘要 | mdgo P1 |
| 压缩 | ◐ 摘要+滑窗+检查点，无分支摘要/文件清单 | ✅ prune + 摘要 + token meter + 可替换后端 | ✅ 结构化摘要 + 文件清单 + 分支摘要 | mdgo P1 |
| 沙箱/权限 | ❌ 仅审批模式；无进程/网络边界 | ✅ 三轴 + OS 沙箱（可能 partial） | ❌ 无内置，靠容器/扩展 | mdgo P0/P1 |
| 多代理 | ◐ 一次性只读/写子代理 + parallel_research | ✅ subagent + team + workflow + goal + jobs | ❌ 核心不做（扩展/tmux） | mdgo 领先 Pi，落后 DSH |
| 目标/长任务 | ❌ plan/todo 不跨轮；无 goal | ✅ goal CAS + round driver | ❌ 核心不做 | mdgo 缺 |
| 工作流 | ◐ 只有 parallel_research/doc_agent | ✅ JS workflow + pipeline/phase | ❌ 核心不做（Codemode 可编排） | mdgo 缺 |
| 后台任务 | ❌ 请求内同步 | ✅ jobs output ring | ❌ 无后台 bash | mdgo 缺 |
| Provider | ◐ OpenAI/Anthropic；Anthropic 仅文本，工具协议未接入 | ✅ 多 adapter | ✅ 15+ provider/OAuth | mdgo P1 |
| 扩展机制 | ◐ 外部 HTTP 工具/MCP/Bridge；工具硬编码 | ✅ Cordis 插件 + 市场 + HMR | ✅ TS extensions + packages | mdgo P2 |
| 集成面 | ❌ 只有 Tauri GUI；Headless/RPC/SDK 为产品非目标 | ✅ Web/headless/ACP/JSON-RPC/SDK | ✅ TUI/print/JSON/RPC/SDK | mdgo 明确不做，非缺口 |
| 上下文/RAG/记忆 | ✅ 混合检索 + 长期记忆 + 文档工具 | ❌ 无内置知识库；靠 MCP | ❌ 无内置 RAG/记忆 | **mdgo 核心壁垒** |
| 观测/评测 | ◐ TraceBus 内存；eval 零引用 | ✅ session 事件 + token/OTel | ✅ JSON 事件 + cost；无 eval | mdgo P1 |
| 桌面 UI | ✅ 文件树/工具卡/审批/计划/trace | ◐ Web 客户端 | ◐ TUI | **mdgo 产品优势** |

---

## 6. 缺口清单（按优先级）

### 6.1 先分清：哪些是“已有但弱”，哪些是“根本没有”

| 类型 | 项目 | 说明 |
|---|---|---|
| **优化升级（已有）** | 会话持久化 | 已有事件结构，但落盘是快照；改成 append-only 即可质变 |
| | 终止语义 | 已有 `TurnOutcome`，但 `finish_reason` 被丢弃；补透传 |
| | 工具契约 | 已有 `ToolSpec` 字段，但 `output_schema/timeout/invalid hook` 未消费 |
| | 上下文预算 | 已有 token 估算/压缩，但 system/context 段未真实裁剪 |
| | 子代理 | 已有一致性白名单/并行，但缺续跑/控制/预算 |
| | 计划/todo | 已有 planner/todo，但不跨轮 |
| | 评测 | 已有 eval 场景/断言，但零接线 |
| | Provider | 已有 OpenAI/Anthropic 双格式接入，但 Anthropic 仅文本，工具协议/多 provider/OAuth 未做 |
| | 工程结构 | 已有模块边界，但三个 3k–5k 行巨石文件需拆 |
| **缺失（没有）** | 进程沙箱 | 没有 Job Object/AppContainer/seccomp/Landlock 等 |
| | 网络出口策略 | 没有域名/端口 allowlist；read-only 仍可外发 |
| | Headless/RPC/SDK | 已评估，产品决定暂不做；不是缺口，不进入 roadmap |
| | Session tree UI/查询 | fork 仅消息表复制，无树/回放/FTS |
| | Goal/Workflow/Jobs | 只有单请求 planner、parallel_research、日程提醒 |
| | PTC/Codemode | 没有程序化工具编排 |
| | 插件/扩展机制 | 工具硬编码；只有外部 HTTP/MCP/Bridge |
| | CUA/浏览器 | 只有 web_search/webfetch |
| | MCP resources/prompts | 只有 tools |
| | 观测/评测闭环 | TraceBus 内存、eval 零引用、无 OTel |

### P0：正确性与安全，必须先修

| # | 缺口 | 影响 | 代码证据 | 建议 |
|---|---|---|---|---|
| P0-1 | 会话落盘非 append-only | 崩溃丢整轮；无法回放/fork/审计 | `services/chat.rs:925-957`；`core/loop/session.rs:199-211` | 每事件增量 append + `seq` 单调；启动按日志回放，补 synthetic closers；`chat_messages` 只做投影 |
| P0-2 | `finish_reason` 丢弃 / 终止语义错 | 截断无提示、无续写；MaxTurns 记成 MaxTokens | `core/loop/loop.rs:528, 379-382`；`session.rs:105-121` | 透传 `Length/ContentFilter` 到 `TurnOutcome`/前端；补 `StepEnd`；新增 `MaxTurns` reason |
| P0-3 | 工具契约空转 | `output_schema` 不校验；20+ 工具无 timeout；无效工具无自纠 | `tool.rs:29-31`；`tool_calls.rs:125-132`；`hooks.rs:91` | 执行后按 schema 校验；按工具类设默认超时；运行时调用 `on_invalid_tool_call` 回填可用工具 |
| P0-4 | 取消产生未配对 tool_call；chat/doc 无溢出 Hook | 回放不平衡；chat/doc 溢出整轮失败 | `loop.rs:557-566`；`session.rs:320-324`；`llm.rs:2214-2223, 2611-2624` | 取消时给已流出 call 补 `Cancelled` result；三条路径统一挂 `OverflowRetryHook` |
| P0-5 | Anthropic Messages API 工具协议未接入（API 格式已支持） | 选 Anthropic 后，工具型 Agent 退化为纯文本；纯聊天/规划/摘要仍可用 | `core/loop/anthropic.rs:8-9, 45-62, 90, 147`；`core/agent/loop_tools.rs:3305-3315` | 补 `tools` 请求字段、`tool_use/tool_result` 内容块、`stop_reason`、`input_json_delta`；未完成前在工具型 Agent 模式显式拦截 Anthropic 并提示 |
| P0-6 | 权限边界名不副实 | read-only 仍可 webfetch/web_search 外发；WS 桥无鉴权；MCP 子进程全权限 | `commands/approval.rs:126-205`；`subagent/mod.rs:42-54`；`bridge/mod.rs:122-136`；`mcp/client.rs:175-215` | 先做“能力 × 权限”矩阵：read-only 禁网络/禁子进程；WS 加 token；MCP 子进程收紧；再评估 Job Object/AppContainer |

> **关于 Anthropic 的准确表述**：mdgo 已支持 `protocol=openai` 与 `protocol=anthropic` 两种 **API 接入格式**，这点没有问题。问题在于 Anthropic Messages API 的 **工具调用协议面**没有实现：请求未发送 `tools` 数组；`split_system` 把 `LlmMessage` 统一转成 `{role, content: plain_text}`，丢弃 `tool_calls` 与 `tool` 消息；SSE 只解析 `text_delta`，不解析 `content_block_start(tool_use)`/`input_json_delta`；响应恒 `tool_calls=[]`、`finish=Stop`。因此：
> - 纯聊天、规划、摘要等**文本请求**：Anthropic 正常工作；
> - 需要模型主动调用工具的 **Agent/RAG/文档 Agent 路径**：Anthropic 模型看不到工具，只能输出文本，属于“静默降级”；
> - 这不是“Anthropic API 不支持”，而是“Anthropic 工具协议未接入”。

### P1：架构与长任务体验

| # | 缺口 | 影响 | 建议 |
|---|---|---|---|
| P1-1 | 输出无 spill/恢复 | 12k/24k 硬截断后信息永久丢失 | 引入 `OutputRetention` + `SpillStore`：head/tail + 完整文件 locator + 模型提示 |
| P1-2 | 无 steer/followup | 用户只能等整轮或整体取消 | next-step 注入队列 + 下个 step 前 claim；保留 abort 退队列 |
| P1-3 | 子代理一次性 | 长调研无法分段/纠偏/续跑 | 引入 continuable subagent（id + followup/interrupt/list）+ per-agent token/时长预算 |
| P1-4 | plan/todo 不跨轮 | 多轮任务丢计划/清单 | plan/todo 落成会话事件（`plan/change`、`todo/change`），随会话恢复 |
| P1-5 | 无 session tree/query UI | fork 不可见、历史不可检索 | 事件树 + 分支摘要 + FTS 查询 + 前端树视图 |
| ~~P1-6~~ | ~~无 headless/RPC/SDK~~ | 产品决定暂不做，不纳入缺口/路线图 | — | 不实施 |
| P1-7 | Provider 窄 + Anthropic 工具面缺口 | 模型选择受限；Anthropic 工具型 Agent 不可用 | Provider registry + OAuth；先补齐 Anthropic 工具协议 |
| P1-8 | 无 PTC/Codemode | 多步工具调用往返多、token 高 | **暂缓（用户决定先不做）**：轻量 JS/QuickJS 沙箱 `run_code` 暂不实施 |
| P1-9 | 无 workflow/goal | 长文档/批量任务编排弱 | 先做 `goal`（有界轮次）与 `workflow`（pipeline/parallel），agent team 后置 |
| P1-10 | eval/观测不闭环 | 改动无法量化 | 内部 Rust 场景执行器 + 质量计数落库 + TraceBus 持久化；不依赖 Headless CLI |

### P2：平台化（按产品需要）

- 插件/扩展机制（不要直接照搬 Cordis；做 manifest + 受限 JS/HTTP 工具 + UI 扩展点即可）。
- Agent Team 共享任务板（只有在“多子代理协作”成为真实场景时）。
- Jobs 后台任务队列 / 长任务 worker。
- MCP resources/prompts、MCP sampling/elicitation。
- 浏览器/CUA、远程/ACP、Live Share。
- 插件市场、HMR、多租户/配额/审计。

---

## 7. 推荐路线图

### Phase A（1–2 周）：把“事实”和“边界”补正

1. 会话日志真正 append-only + 启动回放修复 + 统一 `chat_messages` 投影。
2. `finish_reason` 透传、`StepEnd`、`MaxTurns` 专用 reason。
3. `output_schema` 校验、工具默认超时、`on_invalid_tool_call` 接线。
4. 取消补合成 result；chat/doc 挂溢出 Hook。
5. Anthropic 工具协议（或 Agent 模式显式禁用）。
6. read-only 禁网络/子进程 + WS 鉴权。

**验收**：回放 100% 可重建、call/result 零不平衡、所有工具有时限、Anthropic 工具调用 e2e 通过、read-only 外发测试被拒。

### Phase B（3–4 周）：长任务体验

1. Output retention + spill。
2. Steering/follow-up 队列。
3. Session tree UI + FTS 查询 + 分支摘要。
4. Provider registry + OAuth + reasoning effort 统一。
5. 子代理续跑/控制 + per-agent 预算。

**验收**：长任务可中途引导；子代理可续跑；会话可导出/分享；内部评测场景可重复执行（不依赖 Headless CLI）。

### Phase C（4–6 周）：编排与平台化

1. Goal + workflow（pipeline/parallel/phase）。
2. ~~PTC/Codemode（先只读工具，再写工具）~~ **暂缓（用户决定先不做）**。
3. Eval CI + 质量指标落库 + OTel/Trace 持久化。
4. 扩展 seam（工具/技能/UI），不做完整插件市场。
5. Agent Team/Jobs 按场景评估。

**验收**：多阶段任务成功率、平均工具往返数、上下文占用、单任务成本可量化。

---

## 7.1 落地状态（2026-12-07）

### 已完成（P0）

- **P0-1**：`session_events` 改为 append-only（`append_session_events`，只追加 `seq > max`，不删除历史）；启动/每轮优先从事件日志恢复会话，`Session::from_events` 补齐未配对 `tool_call`、未关闭 `step/turn`；`seq` 单调。
- **P0-2**：`finish_reason` 透传到 `TurnOutcome`；`Length`/`ContentFilter` 追加用户可见提示；`StepEnd` 真正落事件；新增 `TurnEndReason::MaxTurns`，不再把轮次耗尽记成 `MaxTokens`。
- **P0-3**：`output_schema` 执行后校验（读类工具统一 `string` schema）；`ToolSpec::new` 默认 300s 超时；未知工具调用 `on_invalid_tool_call` 回填可用工具提示。
- **P0-4**：取消时给已流出 `tool_call` 补 `Cancelled` 结果；chat/doc 路径统一挂 `OverflowRetryHook` + `retry_prepare`。
- **P0-5**：Anthropic Messages API 工具协议：请求 `tools`、`tool_use`/`tool_result` 内容块、`input_json_delta`、`stop_reason` → `FinishReason`；`complete()` 返回 `tool_calls`。
- **P0-6**：read-only 禁止网络/子进程工具（webfetch/web_search/deep_research/subagent/MCP）；本地 WS 桥增加每进程随机 token，握手校验失败返回 401；前端自动取 token；MCP 子进程改为最小环境（`env_clear` + 系统变量白名单），不再继承父进程 API Key。

### 已落地的 P1（部分）

- **P1-1**：`read_tool_output` + 进程内 spill（256 条/单条 4M 字符上限），超长工具结果保留 head/tail 并提示 call_id 续读。
- **P1-2**：`agent_steer` 请求级队列；loop 在下一个 step 边界注入 `source=steer` 的 user 消息；聊天流式期间有输入时点击发送改为“加入引导”，停止时 `agent_steer_drain` 把未消费引导退回输入框。
- **P1-4**：todo 按 session 隔离并落 `TodoChanged` 会话事件，恢复时回填；clear 也会记录空快照。已批准 plan 落 `PlanChanged` 事件，并在下一轮无新计划时从事件日志复用 preamble。
- **P1-10（部分）**：新增内部 Rust 会话回放评测 `agent_eval_session`（不调用 LLM，按工具序列/输出正则断言）与 `agent_eval_runs` 落库；`cargo test` 覆盖会话事件回放。新增 trace JSONL 落盘（`agent_trace.jsonl`）与 `trace_recent` 命令。
- **P1-5**：新增 `chat_session_tree` 后端与历史面板「树」视图，按 `parent_id`/`branch_point` 渲染 fork 分支；搜索仍走既有混合检索。
- **P1-7（registry + OAuth）**：新增 `core::provider` 能力矩阵与 `provider_registry`、`provider_for_protocol` 命令；新增通用 OAuth 2.0 Authorization Code + PKCE（loopback 回调、state 校验、180s 超时、`provider_oauth_authorize`）。端点/Client ID 由调用方提供，仓库不硬编码 provider 私有 OAuth 客户端。
- **P1-3（基础）**：子代理记录表（id/原任务/摘要/状态/轮次）+ `subagent_followup` / `subagent_list` / `subagent_interrupt`；`SubagentSpec` 增加 300s 墙钟与 128K token 预算，超时/超限标记 failed。续跑已支持**事件级**：保存子代理完整 `session_events`，续跑时 `Session::from_events` 装回上下文。
- **P1-9（基础）**：`goal_create/goal_status/goal_complete` + 会话级 goal 事件；loop 每轮计数，达到 `max_rounds` 停止并收口。`workflow_run` 支持 phase 顺序执行、phase 内 task 并行（复用只读子代理）。

### 暂缓 / 未做

- **P1-8 PTC/Codemode**：用户决定先不做。
- **P1-10 的 OTel 导出**：eval 回放、指标落库与 trace JSONL 已做；OTel 未接（报告 P1-10 将 OTel 标为可选）。
- **P1-10 的 OTel 导出**：eval 回放、指标落库与 trace JSONL 已做；OTel 未接。
- **P1-4 的 plan 跨轮自动复用**：已从事件日志复用；若需要“计划版本冲突/重新确认”策略仍可增强。
- **P0-6 的 MCP 强隔离**：已做权限矩阵、WS 鉴权、最小环境；Job Object/AppContainer 仍未做。

### 验收基线

- `cargo check --lib` 通过。
- `cargo test --lib`：784 passed / 0 failed / 3 ignored（2026-12-07）。
- `cd tauri && npm run build`：通过（含会话树/引导 UI）。
- `cd tauri && npm run build` 通过。

---

## 8. 现有 mdgo 文档的过时结论（用代码纠正）

| 文档说法 | 当前代码事实 | 处理 |
|---|---|---|
| `on_invalid_tool_call` 已实现无效工具名恢复 | trait 方法存在，但全仓无调用点；未知工具只回“工具不存在” | 文档标过时；补接线 |
| fork 基于事件流 | `fork_session` 复制 `chat_messages`，与 `session_events` 无关 | 文档错误；P1 重做 |
| `session_events` append-only、按 `(session_id,seq)` 幂等覆盖 | 每请求 `DELETE` + 全量 `INSERT`，`seq` 重排 | 文档自相矛盾；P0 重做 |
| 压缩摘要预算 6000 字符 | `SUMMARY_MAX_CHARS = 8_000` | 更新文档 |
| 记忆注入 preamble | 实际注入 turn_context（user 消息），保护 system 前缀缓存 | 文档过时，实现更好 |
| `SkillInstructionHook` 每轮注入基础规约 + L1 目录 | 只注入已激活技能约束摘要（≤800 字符）；目录走 turn_context | 文档部分过时 |
| `SessionEvent` 含 `StepEnd` | 枚举有，运行时从不产生 | 代码缺陷 |
| `MaxTurns` 记 `MaxTokens` | 代码确实如此，但语义错误 | 修代码，不是改文档 |
| `cargo test --lib` 321 passed | 本轮未运行，不复核 | 需要时再跑 |

> 建议：把本文第 2、6、8 节同步回 `docs/Agent 内核架构.md` 和 `docs/Agent 全链路评审与 DSH 对比.md`，避免后续按旧文档做决策。

---

## 9. 不建议照搬的部分

| 来源 | 不建议照搬 | 原因 |
|---|---|---|
| DSH | 338 包、Cordis 全插件化、HMR、pnpm 插件市场 | 平台成本远高于桌面 Agent 收益；供应链/排障复杂 |
| DSH | PTC 完整运行时 | VM/worker、SDK 生成、两套执行语义；先用 native + workflow 验证需求 |
| DSH | Agent Team/多代理 | 没有真实协作场景时只会增加 token/协调成本 |
| Pi | 无沙箱/无审批/进程内扩展 | 桌面应用指向本地真实目录，不能接受 |
| Pi | “核心不做 plan/todo/subagent” | mdgo 的产品定位需要这些；应保留并加固，而不是删掉 |
| 任何一方 | 为了“对齐”而重写全部架构 | mdgo 的 RAG/记忆/文档工具/桌面 UI 是壁垒，不能被平台化稀释 |

---

## 10. 一句话总结

**mdgo 的 Agent Harness 已经过了“能不能跑”的阶段，现在要解决的是“能不能信、能不能长、能不能扩”。**

- **能信**：会话日志、终止语义、工具契约、Anthropic 工具、安全边界。
- **能长**：steering、goal、workflow、continuable subagent、output spill、session tree。
- **能扩**：provider registry、扩展 seam、eval/telemetry、按产品需要的工作流。

把这三层补齐，mdgo 不需要变成 DSH，也不需要变成 Pi；它会成为一个**领域更深、边界更清楚、长任务更可靠的桌面 Agent**。

---

## 11. 附录：Headless / RPC / SDK 到底是什么

> **产品决策：暂不做。** 以下仅用于解释概念与记录评估结论，不纳入 roadmap；不再作为 mdgo 的缺口或优先级。

这三个词经常被混用，其实是三种不同的“使用方式”，共用同一套 Agent 内核。

| 形态 | 一句话解释 | 谁在调用 | 典型场景 |
|---|---|---|---|
| **Headless** | 不要 GUI，一条命令跑完一个 Agent 任务，输出结果/事件后退出 | 终端、脚本、CI、定时任务 | 批量总结文档、每日报告、回归测试 |
| **RPC** | 起一个长期运行的 Agent 进程，外部程序通过协议创建会话、发消息、收流式事件 | IDE、另一个应用、Web 前端、远程客户端 | VS Code 插件、独立聊天 UI、多客户端 |
| **SDK** | 把 Agent 当成一个代码库，直接嵌进你自己的程序里调用 | 你自己的代码（Rust/TS/Python） | 产品内嵌、定制工具、自动化平台 |

### 11.1 类比

- **GUI**：去餐厅坐下点菜，服务员把菜端上来。
- **Headless**：外卖下单，做好打包给你，你拿走结果。
- **RPC**：给餐厅前台打电话，持续下单、改单、问进度。
- **SDK**：把厨房设备买回家，在自己的程序里直接调用。

### 11.2 mdgo 现在有什么

- 只有 **Tauri IPC**：前端网页通过 `invoke('agent_query', ...)` 调 Rust，Rust 通过 Tauri event 把 `rag:delta`、`agent:tool_call` 等事件推回**这个应用窗口**。
- `#[tauri::command]` 的 `agent_query` / `kb_llm_query` / `doc_agent_query` 都依赖 `AppHandle`/`State`，**只能在 mdgo 应用内调用**。
- `Cargo.toml` 只有 `benchmark` 一个 bin（检索基准），没有 Agent CLI。
- 所以：**GUI 能用，外部程序、终端、CI 不能用。**

> 这不等于“mdgo 没有 RPC 能力”。Tauri IPC 本身是一种进程内 RPC，但它是**应用私有、无公开 schema、无鉴权、无多客户端、无 stdout 协议**的，不能当作对外 RPC/SDK。

### 11.3 Headless 具体长什么样

```bash
mdgo-agent --root D:\notes \
  --prompt "把 docs/meeting 下本周会议纪要汇总成周报" \
  --mode json > events.jsonl
```

- `--root`：工作目录；
- `--prompt`：任务；
- `--mode json`：输出 JSONL 事件（delta/tool_call/tool_result/done）；
- 退出码 0/1：CI 可以直接判断成功失败；
- 无人点击审批：需要 `--permission read-only` 或 `--approval auto` 这类非交互策略。

用途：

- 每天定时跑“文档归档/周报/索引”；
- CI 里跑固定 Agent 场景，防止提示词/工具回归；
- 批量处理 1000 个文档，而不是手点 1000 次。

### 11.4 RPC 具体长什么样

```json
// 客户端 -> Agent 进程
{"jsonrpc":"2.0","id":1,"method":"session.create","params":{"cwd":"D:\\notes"}}
{"jsonrpc":"2.0","id":2,"method":"session.prompt","params":{"sessionId":"s1","text":"总结本周会议纪要"}}

// Agent 进程 -> 客户端（流式）
{"jsonrpc":"2.0","method":"event","params":{"type":"assistant.delta","text":"..."}}
{"jsonrpc":"2.0","method":"event","params":{"type":"tool.call","name":"read","args":{...}}}
{"jsonrpc":"2.0","method":"event","params":{"type":"approval.request","id":"a1","tool":"write"}}
```

- 传输可以是 **stdio**（本地子进程）或 **WebSocket/HTTP**（远程）；
- 必须支持：创建/恢复会话、取消、流式事件、审批请求、错误码；
- 必须有：token/Origin 鉴权、单写者、超时、版本化 schema。

### 11.5 SDK 具体长什么样

```ts
const agent = await createAgent({
  cwd: 'D:/notes',
  model: { provider: 'openai', model: 'gpt-4.1' },
  tools: ['read', 'grep', 'write'],
});

const run = await agent.run('把本周会议纪要汇总成周报');
for await (const event of run.events) {
  if (event.type === 'assistant.delta') process.stdout.write(event.text);
}
```

- SDK 不是“再写一套 Agent”，而是把现有 `core/loop` 包成稳定 API；
- 需要：版本号、类型定义、错误类型、取消、事件流、文档、示例；
- Rust 可以先出 `mdgo-agent` crate，再考虑 TS/Python 绑定。

### 11.6 如果未来需要，建议顺序（当前不实施）

| 顺序 | 工作量 | 收益 | 风险 |
|---|---|---|---|
| Headless | 低（1–2 周） | 马上能做 CI、批处理、回归 | 非交互审批/权限要设计好 |
| RPC | 中（2–4 周） | IDE/独立 UI/远程集成 | 协议、鉴权、多会话、取消复杂 |
| SDK | 中高（4–8 周） | 产品内嵌、外部生态 | API 稳定性/语义版本/文档成本 |

> 安全前提：Headless/RPC 必须复用同一套 sandbox/approval；否则就是“把 GUI 里的确认弹窗绕过，直接让模型操作本地文件”。

---

## 附：主要证据索引

### mdgo
- `core/loop/mod.rs`（分层与公开 API）
- `core/loop/loop.rs:38`（LoopConfig）、`:323`（turn）、`:373-490`（step/取消）、`:528`（finish 丢弃）、`:600-686`（replay 缓存）
- `core/loop/tool.rs:22-125`（ToolSpec/Tool/Registry/Sink）
- `core/loop/tool_calls.rs:44-152`（并行调度/超时/取消）
- `core/loop/session.rs:199-211`（事件）、`:320-324`（配对过滤）、`:366-476`（emergency compact）
- `core/loop/anthropic.rs:8-9, 45-62, 90, 147`（无工具协议）
- `core/agent/loop_hooks.rs:36-224`（技能/审批/溢出）
- `core/agent/loop_tools.rs:748-803`（工具注册）
- `core/agent/tools/mod.rs:274`（12k 截断）、`:519-560`（路径校验）
- `core/subagent/mod.rs:20-73, 134-289`（子代理）
- `core/memory/mod.rs:89-173, 457-542`（长期记忆）
- `core/approval/policy.rs:189-295`（approval.yaml）
- `commands/approval.rs:126-205`（三档权限）
- `commands/llm.rs:2214-2223, 2611-2624`（chat/doc 无溢出 Hook）、`:3003-3014`（会话事件落盘）
- `services/chat.rs:925-957`（DELETE+INSERT）、`:755-823`（消息 fork）
- `core/eval/mod.rs:16-18`（dead code）
- `core/bridge/mod.rs:122-136`（WS 无鉴权）

### DSH
- `dsh-agent-loop/src/agent.ts:274-439`（turn/step）、`:662-750`（请求冻结）
- `dsh-agent/src/runtime-types.ts:190-272`（Agent 接口）、`:339-430`（事件）
- `dsh-tools/src/contracts.ts:16-103`（ToolDefinition/output/render）、`:367-379`（allow/deny/ask）
- `dsh-tools/src/pipeline.ts:191-234, 302-371, 440-481`（执行管道/审批）
- `dsh-tool-executor-ptc/src/index.ts:39-49`（PTC 只暴露 run_code）
- `dsh-sandbox/src/index.ts:38-89`（三档）、`escalation.ts:64-98`（严格更宽）
- `dsh-session/src/types.ts:287-529`（事件/surface）、`index.ts:1054-1099`（derive）
- `dsh-session-projection/src/index.ts:75-133`（投影）
- `dsh-compaction-basic/src/index.ts:147-397`（prune→summary→replace）
- `dsh-output-retention/src/index.ts:146-198, 247-387`；`dsh-spill-policy/src/index.ts:92-151`
- `dsh-subagent/src/types.ts:321-364`、`manager.ts:1119-1141`
- `dsh-goal-round-driver/src/index.ts:145-221`
- `dsh-jobs/src/index.ts:51-160`
- `dsh-headless/src/index.ts:1-8`；`dsh-acp/src/index.ts:1-10`；`dsh-sdk-protocol/src/types.ts:17-140`
- `dsh-plugin-manager/src/index.ts:954-1113`；`dsh-hmr/src/index.ts:307-314, 583-675`
- `dsh-agent-loop/README.md`（Known Limitations：无内置 turn budget 等）

### Pi
- <https://pi.dev/>（定位、四种模式、15+ providers、树会话、extensions/skills/packages、What we didn't build）
- <https://docs.pi.dev/latest/how-pi-works>（loop/context/sessions/trust）
- <https://docs.pi.dev/latest/security>（无内置沙箱/审批；project trust 边界）
- <https://docs.pi.dev/latest/sessions>（`/tree` `/fork` `/clone`、导出/分享）
- <https://docs.pi.dev/latest/compaction>（结构化摘要、分支摘要、cut point）
- <https://docs.pi.dev/latest/session-format>（JSONL 树、context_edit）
- <https://docs.pi.dev/latest/codemode>（QuickJS 工具编排）
- <https://docs.pi.dev/latest/compaction>、<https://docs.pi.dev/latest/cli>、<https://docs.pi.dev/latest/json>、<https://docs.pi.dev/latest/rpc>、<https://docs.pi.dev/latest/sdk>
- <https://github.com/earendil-works/pi/blob/main/packages/agent/README.md>（steering/follow-up、并行、hooks）
- <https://github.com/earendil-works/pi/blob/main/packages/ai/README.md>（provider 矩阵、constrained sampling）
- <https://github.com/earendil-works/pi/commit/fcff255b004a6cde812b5b7a714e0bfe9c540986>（内置工具默认 strict）
