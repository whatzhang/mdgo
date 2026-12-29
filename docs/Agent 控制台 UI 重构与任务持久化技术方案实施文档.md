# Agent 控制台 UI 重构与任务持久化技术方案实施文档

> 状态：已实施（评审稿保留为设计与验收依据；实际落地差异、测试结果见 §11）  
> 日期：2026-12-29  
> 实施日期：2026-12-29  
> 评审对象：`demo.html` 中的「目标 / 任务 / Workflow」控制台重构  
> 审核视角：现有业务逻辑、后端数据契约、生命周期、持久化、前后端集成  
> 评审结论：**可落地；但必须以本方案 §4 的后端契约为前提，不能只替换前端页面。**

## 0. 审核结论

### 0.1 两个问题的直接回答

| 问题 | 结论 |
|---|---|
| 这版 UI 和功能是否可落地？ | **可以落地。** 现有后端已经覆盖目标、计划/任务清单、子代理任务列表/中断/续跑、Workflow 运行/取消/进度/结果等核心能力；不需要重写 Agent 内核、目标状态机或 Workflow 编排引擎。主要工作是控制台前端重写、少量后端元数据补齐，以及本次确认的任务持久化。 |
| 是否能“完美”与现有业务逻辑整合？ | **不能在不改后端的前提下做到。** 当前至少存在任务作用域、续跑展示标题/父子关系、任务持久化三处硬差距，另有异步续跑和轮询渲染的前端差距。按 §4～§7 实施并满足 §7 的验收标准后，可以做到业务语义自洽、跨会话不串数据、重启不丢记录、异步操作不靠假数据。 |

### 0.2 判定依据

- 现有控制台入口、模态框和顶部 Tab 已经是「头部 → Tab → 内容区」结构，见 `css_js/modules/js/ai/agent_console.js` 的 `ensureModal()`；本次设计稿沿用该真实壳层，不是另造一套控制台。
- `commands/agent_console.rs` 已注册：
  - 目标：`goal_get / goal_create / goal_update / goal_pause / goal_resume / goal_complete`
  - 计划与清单：`plan_get / todo_get`
  - 子代理任务：`subagent_list / subagent_interrupt / subagent_followup`
  - Workflow：`workflow_run_console / workflow_cancel`
- Workflow 进度与终态通过 `workflow:progress` / `workflow:done` 事件推送；子代理任务由 `core/subagent/mod.rs` 的 `SubagentRecord` 记录。
- 当前任务记录实际是**进程级全局内存态**：`subagent_list()` 不接收会话/目录参数，`SubagentRecord` 无 `session_id / dir_path`，记录最多 32 条，事件日志最多 32 个记录，应用重启全部清空。
- 当前 `followup_subagent_impl()` 生成的新记录，`task` 是「原任务 + 上一轮摘要/事件 + 新增指令」拼装后的长提示词，不适合作为任务页标题；也没有 `parent_id` 或展示标题。
- 这些差距直接影响新版设计的「当前会话」上下文、「续跑 · 追加指令」标题、会话隔离和重启恢复，属于方案前置条件，不是样式问题。

## 1. 已确认决策

以下决策已由需求方确认，作为本方案的范围基线：

| 编号 | 决策项 | 确认结果 | 技术影响 |
|---|---|---|---|
| D1 | 任务作用域 | **按当前项目 + 会话隔离** | 子代理记录补 `session_id / dir_path`；控制台列表按当前项目、当前会话过滤；续跑、中断校验归属；当前会话的 Workflow 子任务也会出现在任务页。 |
| D2 | 任务记录持久化 | **本次同时做持久化** | 在项目级 `mdgo.db` 新增子代理任务/续跑事件表；重启恢复；启动时处理未完成任务；随会话删除清理；记录和事件均有上限。 |
| D3 | 背景目标条 | **目标条保持原行为** | 不把目标条「编辑」改为打开控制台弹窗；完成后目标条仍保留现有编辑/完成按钮；`agentGoalBarEdit` 继续走 `inputInPage`。控制台内目标页仍用自己的编辑弹窗。 |
| D4 | 目标替换 | **允许替换目标** | 目标页在已有目标时提供「新建目标」入口；用户二次确认后调用现有 `goal_create` 替换当前目标。无需新增后端命令。 |

> 设计稿已按 D3 / D4 同步：目标条恢复原行为（编辑仍走 in-page input，完成态按钮保留），目标页已补「新建目标」+ 二次确认入口；续跑与 Workflow 的状态文案也已按异步业务节奏调整。本文仍以 D3 / D4 作为实现验收依据。

## 2. 现有实现核对

### 2.1 页面与入口

| 位置 | 事实 | 对实施的要求 |
|---|---|---|
| `main.html` `.chat-config-bar` | `#agent-console-btn` 通过 `onclick="openAgentConsole()"` 打开控制台。 | 保留入口和全局函数名，不改配置栏。 |
| `main.html` `#agent-goal-bar` | 有目标条暂停/继续/编辑/完成按钮；目标条由 `refreshAgentGoalBar()` 更新。 | 不改按钮显隐规则和编辑方式；控制台执行目标操作后继续调用 `refreshAgentGoalBar()`。 |
| `agent_console.js` | 动态创建 `#agent-console-modal.agent-console-mask`，内为「头部 + Tab + body」。 | 重写内容和状态管理，但保留该 ID、遮罩类名、全局 API 与事件监听器生命周期。 |
| `agent_console.js` | `ensureModal()` 监听遮罩点击关闭；同时维护任务轮询、Workflow 事件监听、`refreshAgentGoalBar()`。 | 重写时不能丢失遮罩关闭、事件监听、轮询清理和定时器互斥。 |

**必须保留的全局契约**（`main.html` 或其他模块直接调用）：

- `window.openAgentConsole`
- `window.closeAgentConsole`
- `window.refreshAgentGoalBar`
- `window.agentGoalBarToggle`
- `window.agentGoalBarEdit`
- `window.agentGoalBarComplete`

`window.agentGoalBarEdit` 在本次范围中**不改变行为**：继续调用 `window.agentGoalEdit()`，由 `inputInPage` 收参。控制台内的新目标编辑弹窗是控制台自己的编辑路径，两者不强行统一。

### 2.2 后端能力与 UI 映射

| 领域 | 现有命令/来源 | 现有字段/语义 | 新版 UI 需要 | 结论 |
|---|---|---|---|---|
| 目标 | `goal_get`、`goal_create`、`goal_update`、`goal_pause`、`goal_resume`、`goal_complete` | 会话级单目标；`max_rounds` 1–100；每轮开始消耗 1；达到上限转 `blocked`；`paused` 可恢复；`completed` 不自动重开。 | 目标卡、状态、轮次预算、暂停/继续/编辑/完成、替换目标。 | 命令已够用；只需补替换入口和前端状态。 |
| 计划/待办 | `plan_get(dir_path, session_id)`、`todo_get(session_id)` | 最近一次已批准计划（来自会话事件）、当前会话待办快照。 | 目标页并列展示。 | 字段够用；读取失败/为空要有空态，不得伪造。 |
| 任务列表 | `subagent_list()` | 进程级全局内存列表，最多 32 条；无会话/目录过滤。 | 当前项目+会话的任务列表、筛选、搜索、顶部运行中数量。 | **必须改契约并持久化**。 |
| 任务中断 | `subagent_interrupt(subagent_id)` | 按 id 标中断并取消 token；不校验会话归属、不区分是否运行中。 | 详情内中断当前会话的运行中任务。 | 增加归属/状态校验；同步 DB。 |
| 任务续跑 | `subagent_followup(dir_path, session_id, subagent_id, message, max_turns)` | 源状态为 `interrupted` 或 `running` 时拒绝；否则启动新子代理；命令完成时才返回完整结果字符串。 | 详情内联输入；新任务立即以 `running` 出现在列表；完成后更新；原任务保留。 | 需要标题/父子元数据、持久化和前端“提交中 + 轮询”流程。 |
| Workflow | `workflow_run_console`、`workflow_cancel`，事件 `workflow:progress` / `workflow:done` | 阶段顺序执行、同阶段任务并行；每任务复用只读子代理；取消由 token 传播；最终事件含输出、取消标记、失败数。 | 阶段/Task 实时状态、进度、取消、结果汇总。 | 命令够用；前端需按 `run_id` 绑定事件并派生状态；后端有两个已知契约瑕疵，见 §2.5。 |
| Agent 工具 | `SubagentListTool / SubagentInterruptTool / SubagentFollowupTool` | 列表/中断当前无 cfg 作用域；续跑已有 cfg。 | 任务隔离语义应与控制台一致，避免 Agent 工具看到/操作其他会话任务。 | 注入当前 cfg 作用域，列表仍限定“当前进程当前会话”（不读取历史 DB），见 §4.7。 |
| 模态入口 | `openAgentConsole / closeAgentConsole` | 控制台在当前会话上下文中按需 `invoke`。 | 打开时刷新上下文、徽标和当前 Tab；关闭时停止模态内轮询。 | 保留并增强数据刷新。 |

> 口径说明：本文的“任务”特指进入 `SubagentRecord` 的子代理任务（`deep_research / spawn_subagent / parallel_research / workflow_run 内任务 / 续跑`）。DocAgent 等不注册 `SubagentRecord` 的子代理不在当前任务页口径内，本期不扩大范围。另：Tauri command `subagent_list` 与模型工具 `SubagentListTool` 同名但互不调用，前者服务控制台，后者服务 Agent；两者的改动分别见 §4.3 与 §4.7。

### 2.3 关键生命周期事实

**目标**

- `Goal { id, objective, max_rounds, rounds_used, status, updated_at }`；状态为 `active / paused / completed / blocked`。
- `goal_create` 会创建并**替换**当前会话的目标，轮次从 0 开始；`goal_update` 不自动重开 `completed`，仅在原 `blocked` 且还有余量时恢复 `active`。
- 目标变更通过 `SessionEvent::GoalChanged` 追加到会话事件；`goal_create` 不清理会话已有计划事件，也不清理会话 todo 快照。

**子代理任务**

- 状态 `running / completed / failed / interrupted`；写型模式仍有审批门控；`interrupted` 任务不能续跑；运行中任务不能续跑。
- 续跑会生成新的 `SubagentRecord`，原记录保留；新任务的内部 prompt 是复合上下文，不是用户看到的追加指令。
- 当前记录和事件缓存都是静态内存结构；`remember()` 达到 32 条时按 `updated_at` 最旧淘汰，**没有保护 running**，存在运行中记录被淘汰而导致无法中断的风险。
- 完整输出仍在 `AppState.subagent_results` 的内存 LRU（最多 16 条），不是 `SubagentRecord` 的一部分。

**Workflow**

- `WorkflowSpec { name, phases[{name, tasks[]}] }`，后端硬限制 5 个阶段、每阶段 4 个任务。
- 前端草稿存在 `localStorage['mdgo_workflow_draft_v1']`，当前是全局单草稿；运行态 `_workflowRun` 只在前端内存，不是持久化运行记录。
- `workflow:progress` 会发送 `phase_started / task_running / task_completed / task_failed / phase_completed`，但任务状态计数在并发任务中由按值捕获的局部变量产生，不能作为精确进度；`workflow:done` 的 `failed_tasks / cancelled / output` 才是终态信息。
- 后端 `WorkflowSpec::parse` 对空 task 是“静默过滤”，控制台必须在前端阻止空任务，并建议控制台命令层再做一次严格拒绝，避免索引错位。

### 2.4 设计稿所示但当前实现尚未具备的能力

- 任务按当前项目+会话隔离；
- 续跑任务标题「续跑 · 用户追加指令」与父子关系；
- 重启后保留任务列表、摘要和续跑快照；
- 目标完成后在同会话替换目标；
- 从顶栏徽标持续表达目标/任务/Workflow 状态；
- 断线/失败/空态/加载态的真实处理。

这些不能靠前端 mock 补齐，均列入 §4。

### 2.5 现有缺陷与契约漂移（需在本期一并处理或明确记录）

| 编号 | 问题 | 严重性 | 处理 |
|---|---|---|---|
| B1 | 任务记录无 session/dir，列表全局 | 高：跨会话混用/泄露 | D1 要求本次修复，见 §4.1～§4.5。 |
| B2 | 续跑新记录 `task` 是复合 prompt，无展示标题/父子关系 | 高：新版 UI 无法如实显示，且无法可靠定位新任务 | 新增 `title / parent_id`，记录元数据持久化。 |
| B3 | 任务记录/事件仅内存、32 条上限、running 可被淘汰 | 高：重启丢失、运行中不可中断 | D2 持久化；内存淘汰改为不淘汰 running。 |
| B4 | 续跑命令仅在全部完成时返回，新版设计要立即出现运行中新行 | 中：不能靠返回值即时插入 | 前端提交态 + 加速轮询；新记录带 `parent_id` 供识别。 |
| B5 | `workflow:progress` 的任务计数字段在并发任务下不准确 | 中：若 UI 直接使用会冻结进度 | UI 从任务状态派生进度；建议修后端计数，至少不得依赖该字段。 |
| B6 | `WorkflowSpec::parse` 静默丢弃空 task | 中：索引错位风险 | 前端校验；控制台命令层严格拒绝空 task；保持既有 Agent 工具解析路径不扩大改动。 |
| B7 | 控制台没有替换已完成目标的入口，而 `goal_create` 支持替换 | 高：同会话无法再开新目标 | D4：新增替换入口 + 二次确认。 |
| B8 | 当前草稿修改后，部分字段变更不清空旧运行结果 | 中：旧结果与新草稿错配 | 前端不变量：任何草稿变更都清空旧运行结果和 Workflow 徽标（回到草稿）。 |
| B9 | 任务页“任务”与目标页“任务清单”是两套数据 | 中：用户易混淆 | UI 上明确区分：顶部“任务”= 子代理任务；目标页清单=会话待办/todo。不可合并数据源。 |

### 2.6 对 UI 各区域的可行性判断

| UI 区域 | 现有支撑 | 可行性 | 必要条件 |
|---|---|---|---|
| 头部上下文（会话名 / Agent 模式） | `currentSessionId`、`chatSessions`、`chatMode` 在主脚本中可读。 | 可做；无会话/非 Agent 时降级。 | 不把当前会话名写死；避免在会话切换后使用旧名字。 |
| 顶部三 Tab 与徽标 | 当前 `agent_console.js` 已有顶部 Tab；目标/Workflow 状态可查询/派生；任务数量需按新作用域。 | 可做。 | 任务接口改为当前项目+会话；模态打开期间刷新元数据。 |
| 目标卡/计划/todo/编辑弹窗 | `goal_* / plan_get / todo_get` 已具备。 | 可做。 | 新增替换目标入口；完成态无替换入口的问题需按 D4 修正。 |
| 任务列表 + 详情 + 续跑/中断 | 记录字段和命令齐，但当前全局、无标题/父子元数据、无持久化。 | 可做，依赖后端改造。 | §4.1～§4.5 全部完成；真实异步与轮询；不伪造新任务。 |
| Workflow 阶段管线 | 命令、事件、模板、草稿、上限均存在。 | 可做。 | 从任务状态派生进度、严格空任务校验、事件与 invoke 的终态收敛、草稿变更清旧结果。 |
| 背景目标条 | 现有 `.agent-goal-bar` 和 `refreshAgentGoalBar()`。 | 不改。 | 按 D3 保持原行为；只做同步刷新。 |

## 3. 目标架构

```text
main.html
  #agent-console-btn ──openAgentConsole()──┐
  #agent-goal-bar   ──agentGoalBar*()──────┤
                                           ▼
agent_console.js（IIFE，改写内容/状态管理）
  ├─ 模态壳：agent-console-mask / agent-console-v2
  ├─ Tab 徽标：目标 / 任务 / Workflow
  ├─ 目标控制器：goal_* + plan_get + todo_get
  ├─ 任务控制器：subagent_list / interrupt / followup + 轮询
  └─ Workflow 控制器：草稿 + run/cancel + workflow:* 事件
          │  Tauri invoke / event
          ▼
commands/agent_console.rs
  ├─ goal_* / plan_get / todo_get（保持既有语义）
  ├─ subagent_list / subagent_interrupt / subagent_followup（补作用域/校验）
  └─ workflow_run_console / workflow_cancel（保持；控制台严格校验）
          │
          ├─ core/agent/goal.rs         目标内存态 + SessionEvent 持久化
          ├─ core/agent/tools/mod.rs    子代理运行、续跑、记录写入
          ├─ core/agent/loop_tools.rs   Agent 工具：按 cfg 作用域收敛
          ├─ core/agent/workflow.rs     Workflow 解析/执行
          └─ services/chat.rs           项目级 SQLite：
                                           session_events（已有）
                                           agent_subagent_tasks（新增）
                                           agent_subagent_events（新增）
```

职责边界：

- **Agent 内核 / 子代理执行器**：不感知 UI；只负责执行、取消、产出摘要与事件。
- **任务账本**：项目级 SQLite 保存任务记录与续跑事件快照；是控制台历史展示和跨重启恢复的来源。
- **运行时注册表**：`SUBAGENT_RECORDS` / `SUBAGENT_CANCELS` / `SUBAGENT_EVENTS` 继续承担当前进程的快速路径、取消、Agent 工具的当前运行态视图。
- **控制台前端**：只展示真实命令/事件结果，不创建或模拟业务状态。演示数据、场景切换、评审说明抽屉全部不属于产品代码。

## 4. 后端详细设计

### 4.1 作用域与记录扩展

作用域统一为：

```text
(项目规范路径, session_id)
```

项目规范路径使用现有 `sanitize_kb_dir(dir_path)`（与 `AppState.get_chat_store` 一致），避免大小写、相对路径、符号链接等写法导致同项目多套缓存。任务保存在当前项目的 `.mdgo/mdgo.db`；命令和工具列表还必须校验 `session_id`。

`SubagentRecord` 从当前字段：

```text
id, task, mode, summary, turns_used, status, updated_at
```

扩展为内部记录：

```text
id                 任务 id（沿用 sub-...）
title              展示标题（普通任务=task；续跑=“续跑 · 追加指令”）
task               执行/续跑提示词种子（内部用，不直接作为任务页标题）
mode               readonly | write
summary            当前摘要
turns_used         已用轮次
status             running | completed | failed | interrupted
session_id         所属会话（新增）
dir_path           所属项目规范路径（新增）
parent_id          续跑来源任务 id（新增，可空）
created_at         创建时间（新增）
updated_at         最近更新时间（新增）
finished_at        终态时间（新增，可空）
```

说明：

- 普通子代理的 `title = task`；续跑任务的 `title = "续跑 · " + message`（保留完整文本，列表用 CSS 截断，搜索可搜全）。内部 `task` 仍保存复合 prompt，供摘要降级续跑使用。
- `parent_id` 用于前端识别新续跑任务、后续关联展示和调试；与原任务保留语义一致。
- 控制台列表使用独立 DTO，不把内部 `task` 大提示词、`dir_path` 暴露给前端：

```rust
#[derive(Debug, Clone, serde::Serialize)]
pub struct SubagentTaskView {
    pub id: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub turns_used: u32,
    pub summary: String,
    pub updated_at: u64,
}
```

- 模型工具 `SubagentListTool` 仍读取内部记录，但只列当前运行态的当前作用域记录（见 §4.7）。

### 4.2 任务账本（持久化）

任务账本放入 `services/chat.rs` 的 `ChatStore`，与 `session_events / agent_eval_runs` 同表空间，原因是：

1. 每个项目天然对应一个 `ChatStore`（`.mdgo/mdgo.db`），正好满足“按当前项目隔离”；
2. 删除会话时可以在同一事务里清理任务记录，避免孤儿数据；
3. 不新增 AppState 存储单例、不新增独立 DB 文件。

> 实现时可将子代理 SQL 封装在 `ChatStore` 的新方法里，或抽成仅供 `ChatStore` 使用的内部 helper；对外仍通过 `ChatStore` 暴露窄接口，避免把子代理 SQL 散落到 command。

#### 4.2.1 表结构

```sql
CREATE TABLE IF NOT EXISTS agent_subagent_tasks (
    id                TEXT PRIMARY KEY,
    session_id        TEXT NOT NULL,
    dir_path          TEXT NOT NULL,
    parent_id         TEXT,
    title             TEXT NOT NULL,
    task_prompt       TEXT NOT NULL,
    mode              TEXT NOT NULL,
    status            TEXT NOT NULL,
    summary           TEXT NOT NULL DEFAULT '',
    turns_used        INTEGER NOT NULL DEFAULT 0,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    finished_at       INTEGER,
    continuation_mode TEXT NOT NULL DEFAULT 'summary' -- events | summary
);
CREATE INDEX IF NOT EXISTS idx_agent_subagent_tasks_scope
    ON agent_subagent_tasks(session_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_agent_subagent_tasks_status
    ON agent_subagent_tasks(session_id, status);

CREATE TABLE IF NOT EXISTS agent_subagent_events (
    subagent_id   TEXT PRIMARY KEY,
    encoding      TEXT NOT NULL,          -- 当前：gzip+json
    payload       BLOB NOT NULL,
    raw_bytes     INTEGER NOT NULL,
    gzip_bytes    INTEGER NOT NULL,
    created_at    INTEGER NOT NULL
);
```

不建外键级联，原因是任务记录可能属于空 session / 迁移场景，且现有仓库的表间约束风格更偏向显式事务清理；由 `delete_session` 显式删除两张表中的对应行。

#### 4.2.2 写入时机

所有进入任务页的路径（Agent 工具 `deep_research / spawn_subagent / parallel_research`、控制台续跑、Workflow 任务及 Workflow 内 task）都经过 `run_subagent_with_prior`，在此单一入口挂账本。DocAgent 不在该入口的任务页口径内。

元数据传递：`run_subagent_impl()` 保持现有调用签名（不向现有工具/Workflow 扩散改动），内部调用 `run_subagent_with_prior` 时传空元数据；`followup_subagent_impl` 传入 `{ title, parent_id }`。`run_subagent_with_prior` 使用该元数据构造每次写入的记录。

1. 开始执行时先 `remember` 内存记录，再 `upsert_subagent_task` 写入 `running` 初始记录；记录包含 scope、title、parent_id、created_at 等。
2. 执行完成（含失败、被中断）时：
   - 更新内存 `SubagentRecord` 与事件缓存；
   - 在**一个 SQLite 事务**中写入最终任务记录（`status / summary / turns_used / updated_at / finished_at`）和可选事件快照，并设置 `continuation_mode`。
3. `subagent_followup` 启动新记录时同样写初始 running 行，完成时按上一条收尾；原记录不修改。
4. 启动时 `running` 的旧记录与当前用户主动中断区分，见 §4.2.4。

持久化错误策略：

- 记录是控制台可观测性数据，**不应因为账本写入失败而使实际 Agent 执行失败**；写入失败记录 `log::warn!`，当前进程仍可凭内存记录展示。
- 控制台列表采用“DB 行 + 内存行按 id 合并，内存优先”的口径，保证当前进程可见；
- 收尾事务失败时，下一条重启清理把该记录的 `running` 改为 `interrupted`，不会伪装为成功。

#### 4.2.3 事件快照持久化、上限与降级

`SubagentRecord` 之外，续跑还需要事件上下文（现有 `SUBAGENT_EVENTS`）。本期一并持久化，但设置明确上限，避免项目 DB 无界增长：

- 序列化 `Vec<PersistedEvent>` 为 JSON 后用现有依赖 `flate2` 做 gzip；`PersistedEvent` 需补 `Serialize / Deserialize`（`SessionEvent` 已有）。
- 单任务原始事件 JSON 超过 `8 MiB`，或 gzip 后超过 `2 MiB`，不写事件快照，`continuation_mode = 'summary'`。
- 单会话事件快照压缩总量上限 `32 MiB`。超限时优先清理本会话“最旧的终态任务”的事件 blob，将其降为 `summary`；**绝不驱逐 running 任务**。
- 没有事件快照或读取/解压失败时，续跑走现有降级路径：用记录的原始 `task` + `summary` 构造续跑上下文。
- 完整输出仍留在 `AppState.subagent_results` 的内存 LRU（16 条），**本次不持久化完整输出**；任务页只需要摘要。重启后无法再通过 `read_subagent_result` 读取历史任务的完整输出，这是明确限制。
- 压缩大小与记录大小阈值应定义为常量并写单元测试覆盖边界，不散落魔法数。

建议常量（实现可按测试结果调整）：

```text
MAX_SUBAGENT_TASKS_PER_SESSION   = 200
SUBAGENT_EVENT_RAW_CAP           = 8 MiB
SUBAGENT_EVENT_GZIP_CAP          = 2 MiB
SUBAGENT_EVENT_SESSION_CAP       = 32 MiB
```

#### 4.2.4 启动清理、运行中语义与删除

- **启动清理**：`ChatStore::new` 初始化完表后，将当前项目数据库中仍为 `running` 的记录统一改为 `interrupted`，并写 `finished_at`。理由：进程已不在，任务不可能继续；并保持“已中断任务不可续跑”的既有规则。若产品未来希望支持崩溃恢复续跑，再单独设计为 `failed`/可恢复状态，不属于本期。前端必须如实显示为已中断。
- **记录保留**：每个会话最多保留 `MAX_SUBAGENT_TASKS_PER_SESSION = 200` 条；新写入时淘汰最旧的终态记录及事件 blob，running 不淘汰。
- **删除会话**：`ChatStore::delete_session` 在同一事务中删除 `agent_subagent_tasks / agent_subagent_events` 的该会话行；`commands/chat.rs` 同时清理内存注册表中该会话的记录。持久化收尾写入前检查父 `chat_sessions` 行存在，若会话已删则跳过，防止运行中的任务结束后重新“复活”孤儿行。
- **清空对话消息**：不删除任务记录（沿用现有会话生命周期：消息清空 ≠ 会话删除）；这一点需在任务页空态/文档中说明，避免用户误解。若产品要求“清空对话也清空任务”，需要追加产品决策与清理逻辑，本方案默认不做。
- **内存注册表**：`remember()` 的淘汰策略改为优先淘汰最旧的**终态**记录；如果全部是 running，则允许暂时超过 32 条，不淘汰运行中任务。模型工具仍只看到当前进程当前的会话运行态记录。

#### 4.2.5 读取、排序与合并

新增的账本读取方法至少包括：

```text
upsert_subagent_task(record)
finalize_subagent_task(record, events: Option<&[PersistedEvent]>)
list_subagent_tasks(session_id, limit) -> Vec<SubagentRecord>
get_subagent_task(session_id, id) -> Option<SubagentRecord>
load_subagent_events(id) -> Option<Vec<PersistedEvent>>
mark_stale_running_interrupted()
prune_subagent_tasks(session_id, limit)
```

控制台 `subagent_list` 的合并规则：

1. 读取当前项目 DB 中当前 `session_id` 的行；
2. 用当前内存注册表中同项目、同会话的记录覆盖面相同 `id` 的 DB 行（内存更新鲜）；
3. 按 `updated_at DESC` 排序，截断到 200 条，映射为 `SubagentTaskView`。

### 4.3 命令契约调整

#### 4.3.1 `subagent_list`

由：

```rust
pub fn subagent_list() -> Vec<SubagentRecord>
```

改为：

```rust
#[tauri::command]
pub async fn subagent_list(
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
) -> Result<Vec<SubagentTaskView>, String>
```

- 项目由 `dir_path` 规范路径决定，会话由 `session_id` 决定；必须二者同时提供。
- 该项目 DB 的读取在阻塞线程池执行（`spawn_blocking` 或复用现有 DB polling 约定），不要把 SQLite 读压到 async 工作线程。
- 前端调用时参数名使用 camelCase：`{ dirPath, sessionId }`。
- 模型工具 `SubagentListTool` 与 Tauri command 同名但互不调用；本次不要把模型工具的全局内存列表误接到这个 command 上。模型工具按 §4.7 单独改为作用域内运行态列表。
- 旧 UI 无参调用会失效；本次发布是前端与后端同包，JS 调用点唯一在 `agent_console.js`，实施时一并更新。
- 模型侧工具 `SubagentListTool` **不走这个 Tauri command**，见 §4.7，避免两者语义混淆。

#### 4.3.2 `subagent_interrupt`

建议签名：

```rust
#[tauri::command]
pub fn subagent_interrupt(
    state: State<'_, AppState>,
    dir_path: String,
    session_id: String,
    subagent_id: String,
) -> Result<bool, String>
```

逻辑：

1. 在当前项目/当前会话范围查找记录（内存优先，DB 补充）；
2. 记录不存在返回 `Ok(false)` 或明确错误，由 UI 刷新后提示；
3. 仅 `running` 可中断；非 running 不做状态篡改；
4. 调用 `mark_interrupted` 触发取消 token，并更新 DB 行的 `status / updated_at / finished_at`；
5. 取消后的最终收尾由子代理执行器完成，仍走 §4.2.2 的正常 finalize，不在 command 内杜撰摘要。

#### 4.3.3 `subagent_followup`

参数保持不变（已有 `dir_path / session_id / subagent_id / message / max_turns`），返回值保持 `Result<String, String>`，减少 UI 和测试改动面。

内部变化：

1. 源记录在当前项目/当前会话中解析（内存缺失时从 DB 加载，并校验 `session_id` 与规范化的 `dir_path` 均一致）；
2. 状态校验沿用业务规则：`running` 先等待或中断；`interrupted` 不可续跑；
3. 事件优先从内存取，缺失时从 DB 解压恢复；恢复失败/不存在则走摘要降级；
4. 构造新记录时传入：
   - `title = "续跑 · " + message`；
   - `parent_id = source.id`；
   - `task_prompt =` 现有的原任务/上一轮摘要/新增指令拼装结果；
   - 作用域取当前 `cfg.session_id / cfg.dir_path`；
5. 新记录在“开始执行”时即写入内存 + DB（running），执行完再 finalize；原记录不变；
6. 最终返回字符串保留现有格式，兼容 Agent 工具；控制台**不依赖返回值**判断任务是否开始，而用 `parent_id` + 轮询识别新记录。

#### 4.3.4 目标与 Workflow 命令

- `goal_* / plan_get / todo_get`：**不新增、不改变字段/状态机**。新 UI 只改展示和触发时机。
- `workflow_cancel`：参数与返回保持不变。
- `workflow_run_console`：**参数不变**；实施中将返回值从纯字符串升级为结构化 `WorkflowRunResult`（`run_id / output / cancelled / failed_tasks / total_tasks / tasks[]`），用于前端终态收敛兜底。`workflow:progress / workflow:done` 实时事件同时保留。
  - 在 `workflow_run_console` 的命令入口增加严格校验：任一 task 为空直接返回错误（控制台前端也会先校验）；`WorkflowSpec::parse` 原用于 Agent 工具的宽容过滤语义可暂不动，避免扩大回归面。
  - 事件计数 B5 已按“原子计数”修复；新 UI 无论如何以任务状态映射进度，不直接信任 `task_completed` 里的 `completed_tasks / failed_tasks`。
- `workflow:done` 中的 `cancelled / failed_tasks / output` 继续作为实时终态事件；结构化返回值中的逐任务终态是事件丢失时的兜底。2026-12-29 起后端按 D-11 把取消/中断未执行的任务返回为 `failed`（附“已取消/工作流中断”摘要）并计入 `failed_tasks`；若所有任务均已完成，即使取消令牌在收尾时到达也不再标 `cancelled`。

### 4.4 异步续跑的控制流

推荐流程（`P` 表示轮询，`I` 表示 invoke）：

```text
[前端] 点击“开始续跑”
  ├─ 校验非空、源任务非 running/interrupted
  ├─ 进入 submitting 态，禁用重复提交
  └─ I(subagent_followup)：不 await 后续行；发起后进入加速轮询
[后端] 校验 scope/status；取事件；创建新记录（title=续跑·..., parent_id=source）
  └─ 先写 running 快照，再异步执行 LLM
[前端] P(subagent_list) 发现 parent_id=source 的新 running 记录
  ├─ 选中新任务，详情显示 running
  └─ 每 500ms 轮询直至终态（同时保留任务 Tab 每 2s 的常规轮询）
[后端] 执行结束 → finalize DB/内存 → followup invoke 返回
[前端] 收到返回后，无论是否已由轮询看到终态，都做一次列表刷新并收敛状态
```

必须满足：

- 不能在前端本地伪造“续跑任务已完成”；不能使用 demo 的 `setTimeout` 模拟。
- 用户切走 Tab / 关闭模态，续跑仍在后端继续；重新打开后列表状态来自后端。
- 源任务正在运行或 already interrupted 时，不发起 invoke（UI disabled）；后端仍需复验。
- 新任务识别失败（如 DB/列表延迟）时，至少显示提交态和“刷新任务”提示，不回退为假记录。
- invoke 失败：解除 submitting，提示具体错误，保留输入（或按设计保留草稿）；列表以最新查询为准。
- 会话/项目在请求期间变化：旧请求结果必须丢弃，不得写入新会话的界面状态。

### 4.5 Workflow 事件与状态

前端维护 `run = { runId, running, cancelRequested, cancelled, statuses, results, failedTasks, output, ... }`：

- 每个 `workflow:progress` 仅接受 `p.run_id === run.runId` 的事件；根据 `phase_index/task_index` 更新状态。
- 进度条与“已完成 n/m”使用 `statuses` 中的 `completed/failed` 计算，不用事件里的累计字段。
- `task_failed` 的摘要回填对应任务；`task_completed` 同理。
- `workflow:done`：
- `cancelled = true`：运行结束且存在未完成任务；后端已把未执行任务标为 failed 并按 D-11 计入失败数，前端徽标显示“已取消”，阶段/任务保留后端终态；
  - `failed_tasks > 0`：徽标“有失败”；
  - 正常：徽标“已运行”；
  - 保存 output，用于结果面板。
- 用户点击取消后：
  - 调用 `workflow_cancel(runId)`；无论返回 true/false，都保持“取消中”直到 done 或 invoke 返回；
  - 不立刻把整个 run 标为 cancelled，避免后端仍在跑时 UI 先宣告结束。
- invoke 自身 reject（解析/参数/执行失败）：设置本地错误态、清 running、徽标按失败处理；toast 呈现错误，不吞掉。
- `workflow:done` 与 invoke 返回共同收敛终态（实施调整）：`done` 先到可立即结束“取消中”并解锁；随后到达的结构化返回值可补齐/校正逐任务状态。invoke 先返回时也可仅凭结构化结果收敛，不依赖事件必达，避免界面永久停在“运行中”。最终化逻辑幂等，完成通知只发一次。若只拿到旧式字符串返回，才需要在事件缺失时保守降级。
- 事件监听只注册一次（保留现有 `workflow:progress / workflow:done` 监听与重试逻辑）；关闭控制台不注销（后台运行），但重渲染要遵守 §5.3。
- **草稿与运行结果的关联**：任何对 `_workflowSpec` 的有效修改（任务、阶段名、Workflow 名、增删、模板）都要将 `_workflowRun = null` 并清空结果面板、徽标回到“草稿”；避免旧运行结果与新草稿错配。运行中禁止修改，见校验。
- 草稿 localStorage：沿用现有 key 和单草稿语义，保存采用短防抖或现有同步写方式均可，但切换模板、增删任务和关闭控制台前必须落盘；解析失败时回退默认模板。**草稿全局共享本身是现有行为，本期不改为按项目隔离**。

### 4.6 目标与计划/待办

- 目标编辑弹窗调用 `goal_update`，成功后：
  - 用返回值或重新 `goal_get` 更新目标页；
  - `refreshAgentGoalBar()`，保证背景目标条与模态同步；
  - 刷新目标 Tab 徽标。
- 目标状态动作（暂停/继续/完成）同样走现有 command，成功后刷新目标页、徽标和目标条；失败时回滚 UI 状态或重新拉取，不做乐观假成功。
- 目标替换（D4 新增 UI）：
  - 有目标时在目标页头部提供「新建目标」按钮；
  - 点击后打开与无目标状态相同的目标创建表单/弹窗；
  - 提交时先用 `showConfirmModalAsync` 二次确认，确认文案必须说明：**将替换当前目标，轮次从 0 开始；会话已有已批准计划和 todo 不会自动清空**；
  - 调用现有 `goal_create`，成功后刷新 `goal_get / plan_get / todo_get`、目标条和徽标；
  - 不新增后端命令，不自动删除 plan/todo（保持现有 `goal_create` 语义）。
- `plan_get / todo_get` 读取失败或为空时展示对应空态，不得让整个目标页失败。
- 目标创建/更新轮次范围：后端 1–100。前端可以按 UI 设计限制为 `max(1, rounds_used)`，但这会阻止用户主动把上限下调到已用轮次以下；本方案**建议保持后端允许的 1–100 范围**（仅显示“达到上限后自动阻塞”的提示），除非产品明确要求禁止下调。该差异不阻断开发，实施时以评审确认的控件规则为准。
- 目标条保持 D3；控制台内目标卡片仍按现有控制台语义在 `completed` 时隐藏编辑/完成入口；目标条不隐藏。

### 4.7 Agent 工具与持久化的边界

为让“按当前项目+会话隔离”在所有入口成立，本期同时收敛 Agent 侧工具：

- `SubagentListTool`：注入 `cfg`，只列出 `cfg.session_id + cfg.dir_path` 的当前进程内存记录；不读取历史 DB。描述由“当前进程内”改为“当前会话（本次运行）”。
- `SubagentInterruptTool`：注入 `cfg`，只能中断当前作用域的 running 记录。
- `SubagentFollowupTool`：已有 `cfg`；`followup_subagent_impl` 增加作用域校验与持久化事件加载，源记录可在重启后通过 ID 恢复。
- **历史任务只对控制台可见**：控制台任务列表读取 DB，Agent 的 `subagent_list` 工具不把历史记录暴露给模型。这样也避免模型调用 `read_subagent_result` 读取已不在 LRU 的历史完整输出。
- `subagent_followup_impl` 的校验统一用于控制台和 Agent 工具：记录必须属于当前会话/项目，源状态合法。
- 现有作用域内部仍保留全局 `SUBAGENT_RECORDS` 供运行时按 id 查找，但任何列表/中断入口必须先经作用域过滤；不能把全局 `list_records()` 直接暴露给前端。

### 4.8 错误、并发与可观测性

- 数据库写失败：`log::warn!`，不阻断任务；任务页仍可通过内存读取当前进程数据。
- SQLite 争用：沿用 `core::db::with_busy_retry` 或池层重试；async 上下文使用阻塞线程池。
- 启动清理将 `running → interrupted`：只做一次属于该项目的 store 初始化；不得在服务运行中对正在任务的记录反复扫描。
- 任务列表查询按 `session_id` 过滤，覆盖内存中同 ID 记录；不使用无界全表扫描。
- DB 文件保留上限见 §4.2；会话删除清理。对超限清理、gzip 失败、事件反序列化失败要有日志，禁止静默丢任务。
- 取消/完成事件乱序：以 `run_id`/任务 id 为准；终态写入必须幂等，重复 finalize 不改变终态语义。
- 任何 command 返回错误给前端时保留可读消息；不要在轮询失败时每 2 秒弹 toast。

## 5. 前端实现设计

### 5.1 文件与命名

- **重写** `css_js/modules/js/ai/agent_console.js`（保留 IIFE、Tauri invoke、全局函数与事件监听）。
- **新增** `css_js/modules/css/ai/agent-console-v2.css`，在 `main.html` 中于 `agent.css` 之后加载；全部样式限定在 `.agent-console-v2` 根下，不污染全局 `.ac-*`。
- `main.html` 只增加样式表引用；**不修改** `#agent-goal-bar` 的按钮、`onclick`、显隐行为或 `#agent-console-btn` 结构。
- 不引入 React/Vue 或打包器；沿用当前可维护的 vanilla JS + 现有 Tauri invoke/event。
- ID 保留：模态根必须是 `#agent-console-modal`；保留 `#agent-console-body` 等现有选择器或同步迁移所有引用。demo 中的 `#acConsoleModal`、评审场景 dock、说明抽屉、toast 栈不进入产品。
- 样式不得直接使用 demo 的无作用域色值；将设计 token 映射到现有 `--color-* / --t* / --radius-* / shadow` 等变量，保留 demo 的布局尺寸；若系统将来支持深色主题，token 层可以接入覆盖，不在组件内写死白色背景。
- 不加载 demo 的模拟数据、场景切换器和随机 id/定时模拟逻辑。

### 5.2 状态模型

建议一个模块级 `consoleState`：

```text
open: boolean
tab: goal | tasks | workflow            // 打开时保留上次 Tab（沿用现行为）
scope: { dirPath, sessionId, generation } // 每次打开/会话切换递增 generation
meta: { goal, goalLoaded, taskItems, taskLoaded, workflowBadge, loading, error }
goal: { data, plan, todo, editOpen, creating, operationPending }
tasks: { items, filter, query, selectedId, followupOpen, followupDraft,
         submitting, pendingSourceId, pendingSince, lastLoadedAt }
workflow: { spec, templateKey, run, result, cancelPending, draftTimer }
```

- 数据来源于真实 invoke/event，不保留 demo 的 `baseGoal` / `baseTasks` 等假数据。
- 目标/任务列表都带 scope；异步结果返回前校验 `generation`/scope 未变，否则丢弃。
- 目标对象可能为 null；task 列表可能为空；Workflow 未运行/完成/失败/取消都要有明确状态。

### 5.3 刷新、轮询与渲染粒度（关键）

这是前端实现最容易出错、也是最影响体验的部分。

**轮询：**

- 模态打开且 `document.visibilityState === 'visible'` 时：
  - 打开/切换 Tab 立即刷新一次；
  - 每 2s 刷新 `goal_get` 和当前 scope 的 `subagent_list`，更新顶部徽标；停止关闭模态后的轮询；
  - 任务 Tab 处于前台时，用同一份列表更新任务列表；不重复启动第二个任务 timer；
  - 存在 pending follow-up 时，任务查询可缩短为 ~500ms，直到新记录出现或 invoke 结束；
  - 请求在进行中时跳过下一拍，避免堆积；失败不频繁弹 toast，保留旧数据并减少频率重试。
- `refreshAgentGoalBar` 已有自己的刷新触发（主流程 turn 结束等）；控制台不应复制一个无限增长的 timer。关闭模态后后台任务/Workflow 任务继续，由主流程触发目标条刷新。

**渲染粒度：**

- `ensureModal()` 只创建一次稳定 DOM（头部、Tab 容器、body 及三个视图容器）。
- 轮询只更新徽标文本/样式，不整体重建 body。
- 任务列表轮询：只更新 `#任务列表` 和必要时的详情；**不得替换 `#任务搜索框`**，否则输入焦点/光标会丢失。
- 续跑输入框打开时，轮询不得替换详情区；用户点取消/提交后再重绘。
- 目标页处于“创建表单”输入中、或目标编辑子弹窗打开时，轮询不得重建目标表单/弹窗。
- Workflow 运行中重绘时，文本域本来已 disabled；仍应尽量对阶段/任务状态节点做定点更新，保留滚动位置和当前按钮焦点。若首版做局部整块刷新，至少必须保证输入域 disabled、滚动位置保留且事件处理程序不重复绑定。
- 选中任务被删除/被过滤掉时，选中项回退到第一个可见任务；没有任务则清空详情并显示空态。
- 异步每次渲染前确认当前 Tab 与 scope；错误不能把上一个会话的数据画到当前会话。

### 5.4 各 Tab 的交互实现

**顶部 Tab / 徽标**

- 目标：`进行中 / 已暂停 / 已完成 / 已阻塞 / 未设置`。
- 任务：运行中数量大于 0 时显示 `N 运行中`，否则显示任务总数（仅当前项目+会话的记录；上限 200）。
- Workflow：`草稿 / 运行中 / 已取消 / 有失败 / 已运行`。
- 点击 Tab 更新激活态和内容；保留现有打开时上次 Tab 的行为。若用户在运行中切换 Tab，Workflow 状态和事件绑定不能丢。

**目标**

- 加载中/失败/无会话/非 Agent 模式/无目标/有目标分别处理；沿用现有 `goal_get` 的门禁（无 session、`chatMode !== 'rag'`）。
- 目标卡：状态、轮次分段（最多 20 段避免 100 轮时过密）、已用/剩余、操作按钮：
  - `active`：暂停、编辑、完成；
  - `paused`：继续、编辑、完成；
  - `blocked`：编辑、完成（不显示继续；点击编辑改上限后按返回状态恢复）；
  - `completed`：动作区不显示编辑/完成，保留「新建目标」入口（D4）；
  - 编辑/创建用控制台内弹窗（不是 `inputInPage`）；表单提交期间禁用，成功后关闭并刷新。
- 计划与待办：按钮/链接、加载失败和空态；展示前转义文本，长内容滚动。
- 目标替换入口（D4）：视图头部在已有目标时显示「新建目标」，二次确认后 `goal_create`；结果刷新目标、计划、待办、目标和目标条。不要自动清理 plan/todo。
- 目标条（D3）：不改变其 DOM/逻辑；控制台目标动作后继续调用 `refreshAgentGoalBar`。

**任务**

- 列表：筛选（全部/运行中/已完成/需处理）、搜索（标题/摘要/ID）、按 `updated_at` 倒序；显示状态、标题、摘要、模式、轮次、更新时间、ID 复制。
- 列表上的“需处理”= failed + interrupted（沿用现有语义）；运行中任务显示进度提示；空的搜索结果与没有任何任务用不同空态。
- 详情：完整摘要、模式、ID、轮次、更新时间；`completed/failed` 可续跑，`running` 可中断，`interrupted` 续跑按钮禁用并解释；只读/写型标识沿用现有审批规则。
- 续跑：内联输入；非空校验；提交后进入 submitting 并按 §4.4 轮询；后端拒绝（running/interrupted）时提示并刷新；不生成假的任务行。
- 中断：点击后调用 `subagent_interrupt(dirPath, sessionId, id)`；成功后刷新列表/徽标/详情，由真实终态决定最终状态。
- 任务页标题/工具栏与目标页 todo 不要共用同一存储或同一“任务”文案：建议顶部仍为「任务」，目标页卡片可标「会话待办」或加“不同于顶部任务”的说明（B9）。
- 空态：无当前会话、无任务、无匹配、读取错误分别处理。

**Workflow**

- 草稿加载、编辑、模板切换、增删阶段/任务、阶段名/Task 文本框自动增高、上限禁用态；所有状态保存到既有 `localStorage` key。
- 运行前校验：至少一个非空任务；阶段 1–5、每阶段任务 1–4；空任务高亮并拒绝提交，不静默过滤；空阶段名在运行前补默认名或由后端补。
- 运行/取消：按 §4.5；运行中所有表单禁用；取消按钮进入“取消中”，等待真实终态。
- 结果：执行状态、阶段摘要 chips、失败/取消文案、逐任务结果、完整输出折叠、复制输出；结论只能来自后端结果/各任务摘要推导，不得捏造。
- 任何草稿编辑都清空旧结果与徽标为「草稿」；模板切换/增删同样清理。`localStorage` 中的全局草稿严格按现有 key 读写，不误改成按会话隔离。
- 运行中的 Workflow 由 `workflow_run_console` 启动的每个任务都会进入当前会话任务账本，因此任务页会看到这些子代理记录；这是正确且需要测试的跨 Tab 关系。

### 5.5 交互与可访问性

- `role="dialog"` / 遮罩关闭 / Escape 关闭（正在目标编辑弹窗或输入中时先关闭最上层弹窗）；打开时记住原焦点，关闭后归还。焦点陷阱和 aria 属性可在本轮顺带补齐，但不能破坏现有关闭路径。
- 数据文本经 `esc()` 或 `textContent` 输出；任务 ID/摘要/输出不得拼入未转义 HTML。
- 按钮在 pending 时 disabled，防重复提交；Tooltip/禁用原因可读。
- 1280×800 及更窄窗口下工作流阶段区内部横向滚动，不撑破 body；不遮挡关键操作。演示用评审 dock 不进入产品。
- 目标编辑弹窗/任务续跑表单的 z-index 要位于控制台模态之上，但不得覆盖现有审批/提问等系统级交互（需在相关样式层核对）。

### 5.6 全局 API 与兼容

保留：

```text
openAgentConsole()
closeAgentConsole()
refreshAgentGoalBar()
agentGoalBarToggle()
agentGoalBarEdit()   // 仍走 inputInPage（D3）
agentGoalBarComplete()
```

- `openAgentConsole` 仍可从 `#agent-console-btn` 调用，成功返回后显示模态并按当前 scope 加载。
- `closeAgentConsole` 只隐藏模态并停止模态内轮询；不得停止 Workflow 运行、续跑命令或后台目标条刷新。
- 控制台内部的旧 window 函数（`agentGoalPause` 等）在无外部调用者可移除；若实施成本低可保留兼容别名，但不得让旧 DOM 触发。实施前用全局检索确认（当前 main.html 只直接调用目标条相关函数）。

### 5.7 相对 demo 的变化

| demo 行为 | 产品实现 |
|---|---|
| 场景切换、说明抽屉、演示数据、toast 栈 | 不进入产品；使用真实状态与 `notify`。 |
| 目标条：本版已还原编辑走 in-page input、完成态保留编辑/完成按钮 | 产品实现保持原样；不得改回“编辑进入控制台/完成后隐藏”。 |
| 已有目标时「新建目标」+ 二次确认 | 产品保留该入口与确认流程（D4），调用现有 `goal_create`。 |
| 续跑用延迟模拟“等待创建 → running → completed” | 产品使用真实 invoke + 轮询/事件；不乐观插入假任务，不伪造终态。 |
| Workflow 模拟 run/cancel，但已保留「取消中」与终态边界 | 产品使用真实 `workflow_run_console`、`workflow_cancel` 和事件；任何草稿修改清空旧结果。 |
| 草稿 “已自动保存”但实际未写本地 | 真正落盘到既有 localStorage key。 |
| 静态 header 会话名/模式 | 读取真实 `currentSessionId / chatSessions / chatMode`，不可用则隐藏/降级。 |
| demo 的 `.ac-*` 无作用域 CSS / 硬编码白色 | 迁移到 `.agent-console-v2` 作用域与系统主题 token。 |
| 任务页与目标 todo 已改为「任务」与「会话待办」 | 产品保持两个数据源和文案边界（B9），不合并。 |

## 6. 实施步骤与工作量

### 6.1 建议顺序

| 阶段 | 内容 | 前置 | 退出门槛 |
|---|---|---|---|
| P0-1 | `SubagentRecord` 扩展、作用域 helper、内存淘汰修复；`PersistedEvent` 可序列化。 | 无 | 现有 Rust 单测通过；作用域过滤测试。 |
| P0-2 | `ChatStore` 新表/新方法；任务及 gzip 事件写入、启动清理、保留策略、会话删除清理。 | P0-1 | 新表单测；会话删除清理测试；重启恢复测试。 |
| P0-3 | 执行链挂账本：开始/收尾写入、续跑标题+parent、事件恢复/降级、启动前旧 running 清理；`subagent_list/interrupt/followup` 新契约；控制台严格校验空 task；Agent 工具作用域化。 | P0-2 | Rust 命令/工具测试；作用域/跨会话拒绝测试。 |
| P0-4 | 前端重写：模态壳/头部/Tab 徽标 → 状态与轮询/取消 → 目标（含替换）→ 任务 → Workflow；接入全局 API。 | P0-3（可先 mock） | 新 Playwright UI 用例全部通过；现有 UI 回归不坏。 |
| P0-5 | CSS 迁移与主题 token、响应式；移除 demo 脚手架；更新文档/索引。 | P0-4 | 视觉验收与文档可复现。 |
| P0-6 | 真实 Tauri 手工验收、回归、修复。 | 以上 | §7 验收清单全部通过。 |

### 6.2 大致工作量（非承诺）

| 部分 | 粗估 |
|---|---|
| 后端元数据、权限/作用域、持久化、命令与工具改造、单测 | 约 3–5 个工作日 |
| 前端控制台重写、CSS/主题、异步状态与轮询、自测 | 约 5–8 个工作日 |
| 端到端/重启/多会话验收、修复 | 约 2–3 个工作日 |

关键路径是后端账本与续跑元数据，前端可在契约冻结后并行 mock 开发。

### 6.3 涉及文件

**修改**

- `css_js/modules/js/ai/agent_console.js`
- `main.html`（仅新增样式表引用）
- `tauri/src-tauri/src/core/subagent/mod.rs`
- `tauri/src-tauri/src/core/agent/tools/mod.rs`
- `tauri/src-tauri/src/core/agent/loop_tools.rs`
- `tauri/src-tauri/src/core/loop/session.rs`（`PersistedEvent` 序列化）
- `tauri/src-tauri/src/services/chat.rs`
- `tauri/src-tauri/src/commands/agent_console.rs`
- `tauri/src-tauri/src/commands/chat.rs`
- `tauri/src-tauri/src/core/agent/workflow.rs`（仅如控制台严格校验的辅助解析需要扩展）
- `tauri/src-tauri/src/lib.rs`（如需注册新 command；本方案无新增业务 command）
- `docs/目录索引.md`（注册本文档）

**新增**

- `css_js/modules/css/ai/agent-console-v2.css`
- `tauri/tests/agent-console-ui.mjs`（及必要的 harness 文件）
- 本文件

> 不修改 `goal.rs` 的目标状态机、不改 `workflow_run` 的核心执行语义、不改 Agent 审批/工具白名单、不改 `main.css` 全局规则、不改背景目标条 DOM/行为。

## 7. 测试与验收

### 7.1 基线

实施前记录当前基线：最近一次后端 `cargo test --lib` 为 1156 passed / 3 ignored；现有 `tauri/tests/agent-interaction-ui.mjs`、`agent-plan-entry-ui.mjs` 需继续通过。新增用例不得破坏既有审批、计划、提问、会话边栏与目标条用例。

### 7.2 后端测试清单

**作用域与元数据**

- 项目 A 会话 X 创建的任务，不会出现在项目 A 会话 Y 或项目 B 会话 X 的列表中。
- 续跑新记录 `title` 正确、`parent_id` 指向源记录；原记录内容不变。
- Agent 工具列表/中断仅作用于当前 `cfg.session_id + dir_path`；不同作用域 ID 不能操作。
- 跨会话/跨项目调用 `subagent_interrupt/followup` 被拒绝或返回不可操作。
- 非 running 任务不允许中断；running 记录不会因列表扩容被淘汰。

**持久化**

- 任务开始后 DB 有 running 行；结束后状态、摘要、轮次、时间、标题、parent 完整落库。
- `ChatStore` 重新打开（模拟重启）后可以读取记录；`running` 旧行变为 `interrupted`。
- 续跑事件 gzip 正常往返；超单任务/单会话上限时降级 `summary`，不破坏记录。
- 会话删除后任务/事件行删除；删除后运行中的任务结束不能重新写入孤儿记录。
- 每会话 200 条保留上限按终态淘汰；running 不淘汰。
- 内存记录优先于 DB 同 id 行时合并结果正确；排序和 limit 正确。
- 旧 `SubagentRecord` 测试夹具更新后，模型工具的 `SubagentListTool` 行为符合新作用域说明。
- `cargo test --lib` 退出码 0；`cargo check --lib --quiet` 无 warning（实施结果见 §11）。

**命令**

- `subagent_list` 参数缺失/空 session 的错误行为；前端传入 `dirPath/sessionId` 的 camelCase 绑定正确。
- `subagent_followup` 对 running/interrupted/不存在/跨作用的错误信息；合法源成功创建新记录。
- `goal_* / plan_get / todo_get` 不因前端改动发生行为变化。
- （B5 已修）并发任务下 progress 计数单调正确；取消后的 done 计数与 UI 派生值一致。

### 7.3 前端 Playwright 用例

用现有 `playwright-core` + 夹具 mock `window.__TAURI__.core.invoke` / `event.listen`，至少覆盖：

1. **入口与壳层**：`#agent-console-btn` 打开；遮罩点击/关闭按钮隐藏；`#agent-console-modal` 的上下结构、Tab 激活、上次 Tab 保留；关闭后 `refreshAgentGoalBar` 等全局 API 还在。
2. **目标**：active/paused/blocked/completed 操作按钮与状态映射；编辑弹窗成功/失败；`plan_get / todo_get` 空态；完成态仍能通过「新建目标」+确认调用 `goal_create`（D4）。
3. **任务**：筛选/搜索/空结果/选择回退；轮询更新时搜索框焦点和续跑输入不丢；中断只对 running 发起并携带 scope；拦截重复点击。
4. **续跑**：invoke 延迟返回期间显示提交态；mock 列表先出现带 `parent_id` 的 running 新记录，UI 选中并最终收敛；invoke 失败提示且不伪造任务。
5. **轮询**：关闭模态后无 request 增长；重新打开立即刷新；Tab 切换不重复 timer；请求溢出/乱序时旧 scope 响应被丢弃。
6. **Workflow**：模板/增删/上限/空任务校验；运行启动；按 run_id 过滤进度；done 的完成/失败/取消三态；取消中不提前改终态；编辑草稿清空旧结果；输出折叠和复制。
7. **跨 Tab**：运行 Workflow 时任务 Tab 收到其子代理记录；徽标更新正确；关闭再打开后本地运行态仍在。
8. **全局行为回归**：背景目标条编辑仍调用 `inputInPage`；完成后目标条编辑/完成按钮仍存在（D3）；控制台目标动作仍同步目标条。
9. **视觉/响应式**：1440×1000、1280×800；阶段数 5 时阶段区横向滚动、body 不横向溢出；焦点/空态/错误态。
10. **兼容**：`node --check agent_console.js`，现有 UI 回归脚本通过；无页面 console error / unhandled rejection。

### 7.4 真实桌面端手工验收（不可省略）

- 真实配置 LLM 后执行一次 `deep_research` / `spawn_subagent`，任务页出现 running → completed；中断一个运行中任务，变为 interrupted 且不能续跑。
- 续跑 completed 任务：新行标题为「续跑 · …」、`parent_id` 正确、运行中可见、最终结果正确；原任务还在。
- 真实运行 Workflow：5 阶段/4 任务上限、空任务拒绝、失败路径、取消路径；各任务记录出现在当前会话任务页；阶段内并行、阶段间顺序。
- 运行中退出应用后重启：任务状态为已中断而非永久 running；已完成的旧任务仍可浏览、可续跑（事件快照存在时事件级续跑，缺失时摘要续跑）。
- 切换项目、切换会话、删除会话、新建会话：任务列表不串；删除后不复活。
- 验证目标条旧行为：目标条编辑仍用原输入弹窗；完成后仍可见编辑/完成按钮（D3）；目标操作与新建目标替换行为正确。
- 目标替换确认后，轮次归零、旧 plan/todo 仍可见且确认文案已提示（或按后续产品决策调整）。
- 关掉控制台后任务/Workflow 继续，重新打开可恢复当前 Workflow 运行显示；结束后徽标/结果正确。

## 8. 风险与回滚

| 风险 | 影响 | 缓解 |
|---|---|---|
| 任务作用域校验遗漏 | 跨会话数据/操作混用 | 统一 scope helper；命令/工具/续跑都测试；日志带 session 前缀。 |
| DB 双写不一致 | 当前内存与持久化状态不同 | 内存优先合并；收尾单事务；启动将 stale running 置 interrupted；失败降级日志。 |
| DB 体积增长 | 项目数据库膨胀 | 每会话 200 条、事件单条/总会话上限、gzip、会话删除清理、终态淘汰。 |
| 轮询整体重绘 | 搜索/编辑输入焦点丢失 | 稳定壳层、分区渲染、编辑中冻结区域、仅更新徽标/列表；测试 focus。 |
| 续跑即时性不达预期 | 用户看不到新任务 | `parent_id` 识别、pending 期间加速轮询、提交态与刷新兜底；不改写为假成功。 |
| Workflow 事件/命令竞争 | 徽标/结果状态错乱 | 以 run_id 绑定、done 为终态权威、派生进度、取消中状态；清理旧 run。 |
| 旧 Agent 工具仍全局 | 作用域泄露 | 给 `SubagentListTool / SubagentInterruptTool` 注入 cfg，统一作用域过滤；测试覆盖。 |
| 历史完整输出不可读 | Agent 工具 `read_subagent_result` 对旧任务失效 | 本期控制台不展示完整输出；文档限制明确。后续可做专门的大型产物持久化。 |
| CSS 泄漏/主题不一致 | 影响主页面样式 | 新样式仅作用域 `.agent-console-v2`，主题 token 化；不动全局 `.ac-*`。 |
| command 签名变更 | 旧 UI 调用失败 | 前后端同包发布；唯一调用点更新；全量回归；回滚用完整版本。 |

回滚：

- 数据库变更均为**新增表**，不破坏已有表结构；回滚二进制后旧代码可忽略新表。
- 前端/CSS 与 command 同时随版本发布；回滚应整体回退，而不是只回退 JS。
- 内存在进程重启后清空；回滚不会留下 UI 必须依赖的临时运行态。

## 9. 本方案采用但未单独提问的默认值

以下不影响主体结论；若与产品预期不符，可在实施前调整：

1. **启动时未完成的任务**按 `interrupted` 处理（遵循“已中断不可续跑”现有规则），不做自动恢复续跑。
2. **事件快照纳入本期持久化**（有大小/会话预算），但**完整输出**和 **Workflow 运行历史**不持久化；只保留草稿和任务账本。
3. **替换目标不自动清空 plan/todo**，沿用 `goal_create` 当前语义；替换确认文案明确告知，避免静默数据变化。
4. **Agent 的 `subagent_list` 工具只列当前进程作用域内的任务**，不列历史 DB；历史任务只在控制台管理面可见。
5. **目标轮次控件**在控制台编辑弹窗中按设计稿将下限设为 `max(1, rounds_used)`（已实施）；上限仍为 100，后端 `goal_update` 最终 clamp 到 1–100。背景目标条编辑沿用原页面内输入行为，只校验 1–100，不强制已用轮次下限。
6. **Workflow 草稿继续全局单草稿**，不按会话/项目隔离；不新增草稿历史。
7. **任务页与目标页 todo 不使用同一数据源/文案**；顶部“任务”专指子代理任务。
8. **清空对话消息不清理任务账本**，只有删除会话才清理；与现有会话/子代理生命周期保持一致。

### 9.1 待产品确认但不阻断的界面补充

- D4 的「新建目标」入口已按设计稿放在目标页视图头部，对已有目标的所有终态可见；确认使用控制台内二次确认子弹窗（表单 → 确认页），未调用 `showConfirmModalAsync`，与设计稿保持一致。
- 目标条行为已在当前 demo 中还原；后续改版若再次触碰目标条，必须回归 D3 验收（编辑走 in-page input、完成态按钮保留）。
- 如需在目标完成后阻止误操作，背景目标条仍保留编辑/完成按钮会与“控制台完成态隐藏按钮”不完全一致；这是 D3 的直接结果，需接受。

## 10. 最终判定

- **可落地性：通过。** 前提是按 §4 补齐任务作用域、标题/父子元数据、任务账本与续跑事件持久化、命令/工具校验。现有 Goal / Workflow 状态机与子代理执行管线不需要重写。
- **与现有业务逻辑整合：通过（在本方案验收标准下）。** 目标仍遵守 1–100 轮、`blocked` 阻塞和完成不可自动重开；任务仍遵守只读/写型、运行中不可续跑、中断不可续跑、续跑生成新记录；Workflow 仍遵守 5×4、阶段顺序、阶段内并行、取消与终态事件。
- **实施状态**：P0-1～P0-5 的代码与自动化验证已在本次完成（见 §11）；P0-6 中需要真实 LLM/Tauri 桌面的端到端手工验收仍未在本环境执行，发布前需按 §7.4 补齐。演示脚本中的静态数据、定时模拟、评审脚手架没有进入产品实现。

## 11. 实施记录

### 11.1 实际完成内容

**后端**

- `core/subagent/mod.rs`：`SubagentRecord` 增加 `title / session_id / dir_path / parent_id / created_at / finished_at`；新增 `normalize_scope_dir / list_records_for_scope / get_record_for_scope / forget_session`；内存记录 32 条上限只淘汰最旧终态，`running` 不淘汰；`mark_interrupted` 仅接受 `running`；滚动写入更新 `updated_at / finished_at`。
- `core/loop/session.rs`：`PersistedEvent` 支持 serde，事件快照可落库并恢复。
- `services/chat.rs`：在项目级 `mdgo.db` 新增 `agent_subagent_tasks / agent_subagent_events`；实现 running 快照写入、终态与事件快照同事务收尾、gzip 编解码与单任务/单会话大小上限、每会话 200 条终态保留、`running` 不淘汰、会话删除清理、启动时残留 `running → interrupted`。
- `core/agent/tools/mod.rs`：普通子代理与续跑均写入内存记录和 DB；续跑先按当前作用域从内存/DB 找回源任务和事件，缺失事件时降级摘要；续跑标题单行化为 `续跑 · 追加指令`，`parent_id` 指向源任务；账本写入为旁路，失败只告警不阻断执行。
- `core/agent/loop_tools.rs`：Agent 侧 `subagent_list / subagent_interrupt` 工具注入配置，只操作当前项目/会话。
- `commands/agent_console.rs`：`subagent_list` 接收 `dirPath/sessionId`，合并 DB 与当前进程内存记录（内存优先）；`subagent_interrupt` 接收作用域三元组并只中断当前会话运行中任务；Workflow 入口增加严格校验（空/空白/非字符串 task、阶段与任务上限），进度计数改为原子计数，新增结构化 `WorkflowRunResult / WorkflowTaskResult` 作为终态兜底。
- `commands/chat.rs`：删除会话时同步清理子代理内存记录/事件/取消令牌。

**前端**

- 重写 `css_js/modules/js/ai/agent_console.js`：保留 `openAgentConsole / closeAgentConsole / refreshAgentGoalBar / agentGoalBar*` 等全局入口与 `#agent-console-modal`、`#agent-console-body`；目标、任务、Workflow 三视图全部走真实 `invoke` 与真实数据，不包含评审 dock、说明抽屉、演示数据或模拟定时器。
- 新增 `css_js/modules/css/ai/agent-console-v2.css` 并在 `main.html` 的 `agent.css` 之后引入，全部规则限定在 `.ac-console-v2 / .ac-submodal`；补齐输入框/可复制文本的 `user-select:text !important` 覆盖。
- 目标：加载 `goal_get / plan_get / todo_get`，目标操作经真实命令；已有目标时「新建目标」两步确认后调用 `goal_create`，确认前重新读取目标避免误替换；替换仅重置目标与轮次，不清空计划/待办；编辑使用控制台子弹窗。
- 任务：列表/详情、状态筛选、搜索、复制 ID、中断、详内联续跑；所有列表参数都带当前作用域。轮询只局部更新列表/详情/徽标，不重建搜索框和续跑输入框；续跑提交后先等待轮询发现 `parent_id` 对应的新记录，再选中并更新状态，不做乐观插行。
- Workflow：真实运行/取消与事件回填；取消后先进入“取消中”直到终态；进度由任务状态派生；任何有效草稿修改立即清空旧运行结果并回写既有 `localStorage['mdgo_workflow_draft_v1']`；运行中全局锁定（2026-12-29 起由后端进程内权威锁强制，控制台 `workflow_run_console` 与 Agent 工具 `workflow_run` 共用，并提供 `workflow_active` 查询），跨会话不展示旧会话的结果，只显示全局锁提示。
- 异步一致性与防陈旧：所有请求带 generation / scope / 请求序号校验，关闭重开、切换项目/会话、延迟返回的旧响应不会写入新界面。续跑完成通知、状态刷新与发现新记录的所有回调都做了当前令牌校验。

### 11.2 实施中确认的细节与相对方案的调整

1. `workflow_run_console` 的返回由 `String` 升级为结构化结果（§4.3.4 已同步），以解决“事件丢失导致界面停在运行中”的低层可靠性问题。Agent 工具 `workflow_run` 未改。
2. 目标编辑弹窗按设计稿使用 `min = max(1, rounds_used)`；背景目标条编辑仍按 D3 走原页面内输入弹窗，完成为止仍保留编辑/完成按钮。
3. 目标确认与编辑弹窗均使用控制台内 `.ac-submodal`，不调用全局 `showConfirmModalAsync`。
4. Workflow 进度事件之外的 done 事件与结构化返回值合并处理；当另一会话运行 Workflow 时，当前会话不显示其阶段或结果，只显示全局锁定提示。
5. 续跑/中断/列表请求统一携带 `dirPath + sessionId`；DB 读取按当前项目打开，续跑 DB 回源时额外校验记录自身的项目路径。

### 11.3 测试结果（2026-12-29）

| 检查 | 结果 |
|---|---|
| `cargo check --lib --quiet` | 通过，无 warning |
| `cargo test --lib --quiet` | 1169 passed / 0 failed / 3 ignored（新增 13 项） |
| `node --check css_js/modules/js/ai/agent_console.js` | 通过 |
| `node tauri/tests/agent-console-ui.mjs` | 39 项检查通过，无页面 error / console error |
| `node tauri/tests/agent-interaction-ui.mjs` | 通过 |
| `node tauri/tests/agent-plan-entry-ui.mjs` | 通过 |
| `npm run build`（tauri 目录） | 通过（仅有项目原有的 external script / zod 注释等构建警告） |
| 1440×1000、1280×800 | 控制台完整位于视口内；5 阶段时仅阶段管线横向滚动，页面无横向溢出 |

新增 Rust 单测覆盖：任务账本 running 快照/终态收尾、DB 作用域读写、事件 gzip 往返、无事件降级、会话删除清理及晚到收尾不复活、重启 `running → interrupted`、200 条终态保留与事件清理、`running` 不淘汰、仅 `running` 可中断；子代理作用域过滤、`forget_session` 只清理本会话、内存淘汰策略、续跑标题单行化；Workflow 严格校验的空任务/非字符串/阶段与任务上限。

新增前端测试 `tauri/tests/agent-console-ui.mjs`（夹具 `agent-console-harness.html`，加载真实三份 CSS，mock Tauri IPC/事件），覆盖：目标操作/编辑/新建替换的二次确认与外部替换保护、计划/待办保留、D3 背景目标条编辑与完成态按钮、任务筛选/搜索/焦点保持/作用域参数/中断、续跑“等待 → 发现新 running → 完成”链路与失败恢复、关闭重开及延迟旧请求丢弃、Workflow 草稿/校验/运行/取消/终态兜底/失败/跨会话锁/草稿持久化与响应式布局。已在 `tauri/package.json` 的 `test:agent-ui` 中加入该用例。

### 11.4 测试中发现并修复的低级 bug

- **现象**：续跑完成后，任务摘要可能由下一个轮询刷新出来，但完成通知不出现，任务一度停在“运行中”。根因是 `followupTokenCurrent()` 误写 `state.scope.key`（`state` 上没有 `scope`，应为模块内的 `scope.key`），回调抛出 `Cannot read properties of undefined (reading 'key')` 的未处理 Promise 异常，导致完成回调在通知和终态收敛前中断。已修正并加入“完成通知/状态刷新”断言；同一轮检查也把续跑回调的当前性校验扩展为同时核对令牌、generation 与源任务，避免用户在旧续跑结束前打开另一个续跑表单时被旧结果抢占。
- **预防**：Workflow 终态改为事件 + 结构化 invoke 返回值双通道，避免单靠事件丢失后永久卡在运行中；所有异步写回都校验作用域与请求序号。
- **另一个低级竞态**：目标编辑/续跑弹窗原先用 `setTimeout(..., 20)` 延迟聚焦并把光标移到末尾。自动化填充、快速粘贴或输入法在定时器触发前进入输入框时，延迟的 `setSelectionRange` 会把光标挪到旧文本末尾，导致“新内容拼在旧值后面”。改为 `renderSubmodal` 后同步聚焦；测试用精确值断言覆盖了首轮输入、校验失败重绘、后端失败保留草稿再重试的完整路径。

### 11.5 未完成/边界

- 本次未启动真实 Tauri + 真实 LLM 做端到端手工验收（无真实模型与桌面窗口环境）；§7.4 的手工清单仍需发布前执行。
- 任务完整输出与 Workflow 运行历史仍不持久化；应用重启后仅恢复任务元数据与有界事件快照，重启前中断的 running 任务按 `interrupted` 展示且不可续跑。
- 子代理仍在运行时会话被删除：DB 不会复活，但当前进程内存里可能短暂保留一个已结束记录，直到后续会话清理/容量淘汰；不影响任何有效会话的界面与操作。
