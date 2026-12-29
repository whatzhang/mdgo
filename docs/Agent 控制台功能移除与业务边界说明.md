# Agent 控制台功能移除与业务边界说明

> 日期：2026-12-29。按用户要求删除 Agent 控制台的三类功能（目标 / 任务页 / Workflow），并评估业务边界，确保其他业务不受影响。

## 1. 已删除内容（功能专属）

### 1.1 Agent 控制台外壳与界面
- `main.html`：控制台入口按钮 `#agent-console-btn`、目标条 `#agent-goal-bar`、样式引用 `agent-console-v2.css`、脚本引用 `agent_console.js`。
- 删除 `css_js/modules/js/ai/agent_console.js`、`css_js/modules/css/ai/agent-console-v2.css`。
- `css_js/modules/css/ai/agent.css` 中 `.agent-console-*` / `.agent-goal-*` / `.wf-*` 样式（文件尾部整段）。
- `css_js/main.js` 中 8 处 `refreshAgentGoalBar()` 调用；`css_js/modules/js/ai/agent.js` 中 `agent:goal-limit` 通知监听。
- 删除控制台 UI 测试 `tauri/tests/agent-console-ui.mjs` 与夹具 `agent-console-harness.html`，`tauri/package.json` 的 `test:agent-ui` 同步去掉控制台用例。

### 1.2 目标（Goal）
- 删除后端模块 `tauri/src-tauri/src/core/agent/goal.rs` 与模块声明。
- 删除模型工具 `GoalTool`（`goal_create` / `goal_status` / `goal_complete`）及其注册、BASE_TOOLS / 只读白名单 / 审批免确认清单 / 技能工具清单中的条目。
- 删除 Tauri 命令 `goal_get / goal_create / goal_update / goal_pause / goal_resume / goal_complete` 及注册。
- 删除 loop 起始的 goal 轮次封顶逻辑、`TurnOutcome::GoalLimit`；移除 `agent:goal-limit` 事件与 `agent:goal-limit` 通知。
- 删除 `GoalChanged` 的写入（每轮快照）与恢复逻辑、删除会话时清理 goal 的调用；`GoalChanged` 与 `TurnEndReason::GoalLimit` 仅作为**历史会话事件兼容枚举**保留（不再写入/不再生效），避免旧会话日志反序列化失败。

### 1.3 任务页（Agent 控制台内的子代理任务台账 UI）
- 删除控制台内的「任务」视图及其轮询、筛选、搜索、中断、续跑 UI。
- 删除控制台专属 Tauri 命令：`subagent_list`、`subagent_interrupt`、`subagent_followup`（均只有控制台 UI 使用）。
- `todo_get` / `plan_get` 同样只有控制台使用，一并移除（其底层 todo / plan 功能保留，见 §2）。

### 1.4 Workflow
- 删除 `tauri/src-tauri/src/core/agent/workflow.rs` 与模块声明（规格解析、全局单活跃锁、取消注册表）。
- 删除模型工具 `workflow_run`（`WorkflowRunTool`）及其注册、工具白名单 / 只读策略 / 审批免确认 / 技能清单条目。
- 删除 Tauri 命令 `workflow_run_console / workflow_cancel / workflow_active` 及注册、`WorkflowSpec` 校验测试。
- 删除控制台 Workflow 视图、草稿（localStorage 旧键 `mdgo_workflow_draft_v1` 不再读取，不主动清理）、`workflow:progress` / `workflow:done` 前端监听。
- 同步更新定向依赖：审批策略、`tool_policy`、`skill` 工具清单、`agent_schedule` 权限测试（示例工具由 `workflow_run` 改为 `deep_research`）。

### 1.5 其他清理
- 原 `commands/agent_console.rs` 中与三类功能无关的 `agent_eval_history` 命令迁移到 `commands/agent_eval.rs`，功能保留。
- 删除上一轮新增的 `docs/Agent 控制台功能清单指南.md`，并在目录索引中把相关实施文档标为历史归档。

## 2. 明确保留的共享能力（不被本次删除影响）

| 保留项 | 原因 / 影响面 |
|---|---|
| 子代理执行核心（`core/subagent`、`core/agent/tools` 的 `run_subagent_impl` / `followup_subagent_impl`、任务台账持久化） | `deep_research`、`spawn_subagent`、`parallel_research`、DocAgent 以及续跑能力都依赖它；属于正常 Agent 调研/执行业务 |
| 模型工具 `deep_research / spawn_subagent / parallel_research / subagent_followup / subagent_list / subagent_interrupt`、`read_subagent_result` | 模型侧的子代理能力（与控制台 UI 是不同入口）；`subagent_*` 模型工具与控制台同名命令独立，继续可用 |
| 「先规划」/`/plan` 计划功能、计划评审、`PlanChanged` 持久化与后续轮次注入 | 属于正常对话的计划模式；仅移除了控制台里展示计划的卡片与 `plan_get` 命令 |
| `todo_write` 会话待办工具、`TodoChanged` 持久化与恢复 | 属于 Agent 执行中的任务清单；仅移除控制台展示卡片与 `todo_get` 命令 |
| 智能/定时 Agent 任务（`agent_schedule`、全局任务状态条、`task_store`） | 与「Agent 控制台任务页」是两套不同业务，未改动 |
| 审批 / 交互 / 计划评审 / 通知等交互层 | 正常对话业务依赖，未改动 |
| 历史数据库表（子代理任务/事件、会话事件等）与历史事件 | 不做破坏性删表/删数据；旧 `GoalChanged` 事件与旧任务记录保留但不进入任何 UI |
| `agent_eval_history` 命令 | 非控制台功能，移动到 `commands/agent_eval.rs` 保留 |

## 3. 兼容与风险边界

- **旧会话日志**：旧数据中可能存在 `goal_changed` 事件与 `goal_limit` 结束原因，枚举变体保留用于反序列化，加载不改写、不生效；新会话不再产生这些事件。
- **旧前端资源**：旧 Workflow 草稿 localStorage 键保留在用户浏览器内，不再被读取；如需彻底清除可由用户手动清理浏览器存储（未做数据破坏）。
- **数据库**：不删除子代理任务台账表或会话事件；如未来确认无需历史，可另行清理，不影响本次功能下线。
- **API 兼容**：前端已无命令调用方；旧版本前端若与新版后端混用，调用已删除命令会失败（前端与后端同包发布，正常不会出现混用）。
- **撤回范围**：如需继续移除子代理执行能力（包括 `deep_research` 等模型工具与 DocAgent 集成），需另行评估，因会直接影响正常 Agent 调研与文档问答能力。

## 4. 验证

- `cargo check`（后端全量检查）：通过。
- `cargo test --release --lib --no-run`：测试代码可编译。
- 定向 Rust 测试通过：`tool_policy` 3 项、`agent_schedule::permission` 7 项、`allowed_tools_cover_registry` 1 项、`core::agent_schedule` 18 项。
- 前端语法检查：`node --check css_js/main.js`、`node --check css_js/modules/js/ai/agent.js`、`node --check css_js/modules/js/ai/agent_global.js` 通过。
- 剩余 Agent UI 回归：`npm run test:agent-ui`（`agent-interaction-ui`、`agent-plan-entry-ui`）全部通过。
