# Agent Runtime 可靠性与交互治理实施记录

> 日期：2026-12-28
> 对应设计：[《Agent Runtime 可靠性与交互治理技术设计》](Agent%20Runtime%20可靠性与交互治理技术设计.md) v1.2
> 范围：P0（安全与正确性）与 P1（产品成熟度）的落地；P2 按设计后置，未扩张范围
> 产品决策：D1–D8 全部按设计执行

## 1. 结论

本轮完成 Agent 交互与安全体系的 P0/P1 改造，保持现有居中模态框和右下角待处理通知的产品形态，没有引入 OS 沙箱、ACP、Auto Review、自动 Goal 续行驱动器或独立事件溯源 inbox。

验证结果：

- 后端：`cargo test --lib` — **1156 passed / 0 failed / 3 ignored**（共 1159 项）
- 交互层浏览器回归：`node tests/agent-interaction-ui.mjs` — all checks passed
- 真实入口回归：`node tests/agent-plan-entry-ui.mjs` — all checks passed
- 前端语法：`node --check` 通过；Rust `cargo check --lib` 无警告

浏览器测试使用真实前端脚本（`agent.js`、`main.js`、`agent_global.js` 等）并 mock Tauri IPC/事件；真实桌面端 + 真实 LLM/邮箱账号的在线端到端验收未在本轮执行（需要用户凭证与外部服务，见 §6）。

## 2. P0 完成情况

| 编号 | 内容 | 状态 | 主要落点 |
|---|---|---|---|
| P0-1 | Action 级权限与默认安全 | 已完成 | `core/approval/policy.rs`：`Mandatory`、集中工具/action 判断、`doc_edit`/`delete`/`forget`/`mail_save_draft`/日程/记忆/MCP 等覆盖；未声明的新工具直接按 Mandatory 确认，`allow-all` 也不能静默放行 |
| P0-2 | 硬 deny 优先级与模式语义 | 已完成 | `ApprovalGate::check` 固定序：硬 deny → Mandatory → allow/会话授权 → Conditional；`policies_for_mode` 在三种模式都保留 `DestructiveWritePolicy`；配置 `allow` 不能跳过 Mandatory |
| P0-3 | 审批绑定与执行守卫 | 已完成 | 工具参数解析一次并在 Hook/执行器复用；审批交互记录 `args_hash`；等待期间切换策略/规则会失效；`ApprovalHook` 记录目标文件内容指纹，批准后执行前复检；预览由 `core/approval/preview.rs` 结构化生成 |
| P0-4 | 交互生命周期统一 | 已完成 | 新增 `core/interaction.rs`（轻量注册表，不做完整事件溯源）；三类待处理交互可查询、按 `request_id` 取消、重复决定明确返回“已处理”；停止任务同步取消关联交互；`AgentTaskStore.waiting_on` |
| P0-5 | 取消交互等待超时 | 已完成 | 审批、计划评审、用户提问均无自动超时；模型/工具/MCP 自身超时保持不变 |
| P0-6 | 高危弹窗与审批模态框 | 已完成 | 高危（Mandatory）使用高危样式模态框；普通审批/计划/提问使用居中模态框并进入右下角待处理通知；审批显示 diff/邮件/记忆/参数预览；拒绝可填写原因/替代方案并回传模型 |
| P0-7 | 敏感操作精确授权 | 已完成 | `remember` 由审批策略基于实际参数检测敏感内容并强制确认；`update_memory` 由工具先合并最终 title/body/keywords，再通过 `request_system_confirmation` 展示最终内容并绑定参数摘要；模型 `confirm_sensitive` 不再作为授权依据 |
| P0-8 | 外部结果与幂等 | 已实现核心闭环 | `mail_send` 使用固定 128-bit 操作 ID/Message-ID（同一任务 + 同内容重试复用）；SMTP 错误分“确定未发送”和“结果未知（unknown）”；同一任务内已成功不重复发送，存在未决外发时禁止任何新外发直至用户明确确认；手动 `email_send` 持久化 unknown 记录并提供“核实后重试原邮件（复用原 operationId/Message-ID）/已核实已发送或忽略”入口（2026-12-29 补齐） |
| P0-9 | 审计事件 | 已实现 | 复用 `SessionEvent` 新增 `Governance`；记录 `interaction_requested` / `interaction_decided` / `interaction_cancelled` / `interaction_invalidated` / `tool_execution_finished` / `external_operation`；只保存摘要、哈希、状态，不复制邮件正文/记忆正文；写回会话事件流 |
| P0-10 | 定时任务例外 | 已验证/保持 | 定时任务 runner 在 `allow_writes=true` 时本就不挂交互审批 Hook；只读模式由 `ScheduledReadOnlyHook` 限制；结果通知邮件经 `email_send` 系统路径免审批，并传入稳定 `operation_id` 生成固定 Message-ID；任务配置页已强化“无人值守允许外发邮件”风险文案 |

## 3. P1 完成情况

| 编号 | 内容 | 状态 | 说明 |
|---|---|---|---|
| P1-1 | 普通交互右下角待处理通知 | 已完成 | `agent_global.js` 统一队列；显示数量、条目、类型与高危标记；点击条目打开模态框；收起/关闭通知不调用 respond、不改变交互状态；通知层位于模态框之上以便入口可用 |
| P1-2 | 页面刷新恢复 | 已完成 | `interaction_list_pending` 返回进程内待处理交互；前端刷新后只恢复通知，不自动连续弹窗，点击后恢复模态框；应用重启不恢复、不重放 |
| P1-3 | 本会话允许 | 已完成 | 仅 D5 白名单显示“本会话允许”；后端按 `(session_id, tool)` 显式保存；可在配置栏 chip 撤销；会话删除时由 `revoke_all_session` 清理；隐式审批缓存已移除 |
| P1-4 | 显式计划模式 | 已完成 | 输入框“先规划”按钮 + `/plan` 前缀；默认关闭自动规划；计划模态框支持取消、修改意见并重新规划、确认执行；修改意见回到规划阶段，不执行原计划；评审等待无 60 秒超时；`/plan` 在非 Agent 模式下提示先切换，不误发普通消息 |
| P1-5 | 提问能力 | 已完成 | `ask_user_question` 支持 `questions[]`（1–4）与旧单问题字段；一个模态框逐题单选/多选/自定义/跳过；底部一次提交整组答案；支持全部跳过、取消；未完成禁止提交；无固定超时 |
| P1-6 | 任务等待状态与 UI | 已完成 | `BackgroundAgentTask.waiting_on`（approval / plan_review / question）；任务条显示等待确认/等待计划评审/等待回答；任务结束/取消清理；多交互时仅在无剩余待处理项时清空 |
| P1-7 | 拒绝反馈 | 已完成 | 审批拒绝原因/替代方案进入 `DenialCategory::UserRejected` 与模型反馈；计划修改意见作为 revision 反馈回到规划；前端明确提示模型不能通过换工具/拆步骤绕过授权 |
| P1-8 | 资源控制 | 已完成 | 交互等待与模型/工具执行超时分离；SMTP 错误分级；工具执行结果状态（succeeded/failed/cancelled/rejected/unknown）进入治理审计 |

## 4. 关键实现说明

### 4.1 审批与执行守卫

- `ApprovalPolicy` 新增 `mandatory`；`ApprovalGate` 优先级固定为：硬 deny → Mandatory → allow / 显式会话授权 → Conditional。
- `allow-all`（UI 文案“自动执行”）只跳过普通本地 Conditional 审批；`delete`、`mail_send`、MCP、日程删除、`agent_schedule` 写操作、多文件 `multi_edit`/`apply_patch`、敏感记忆、`forget` 等仍强制确认。
- 文件审批预览由 `preview::build` 生成（2026-12-29 起按 D-10 读取真实盘面）：`edit`/`doc_edit`/`write`/`replace_section`/`insert_after_heading`/`multi_edit`/`apply_patch` 展示当前文件旧内容与新内容 diff；`delete`/`mail_save_to_kb` 展示目标大小、修改时间、覆盖提示与旧内容；`git_commit` 读取暂存区文件列表、`git_checkout` 展示目标路径与工作区状态；邮件显示收件人/主题/正文；记忆显示 kind/scope/pinned/expires_at 等全部最终字段；未知/外部/MCP 工具回退为通用 JSON 参数预览（隐藏内部 `_mdgo_dir`）；超过 160 行或单行 240 字符截断并标记。
- 执行前复检：
  - `Arg` 解析一次，Hook 与执行器共用同一份参数；
  - 审批等待期间权限策略版本变化 → 拒绝并记录 `interaction_invalidated(policy_changed)`；
  - 文件类目标在审批前记录指纹，批准后复检；≤4MB 做内容哈希，大文件退化到大小+修改时间；变化则拒绝并记录 `interaction_invalidated(resource_changed)`；
  - 审批通过后仍会再次执行硬 deny 复检。

### 4.2 前端交互队列

- `agent_global.js` 维护本地待处理队列，但后端挂起表仍是唯一状态源。
- 同一时间只打开一个主模态框；新交互在当前模态框结算后按顺序打开；通知条可收起但不会产生拒绝。
- `approval:request`/`plan:request`/`question:request` 仍兼容旧协议；`interaction:cancelled` 用于任务停止时同步关闭关联模态框。
- 审批、计划、多问题全部使用现有 `.modal-overlay` + `.confirm-modal` 视觉体系，未改为内联卡片。
- 浏览器回归覆盖：审批预览与会话允许、拒绝原因、高危样式、计划修改意见/确认、多题单选/多选/自定义/逐题跳过/全部跳过/旧单题兼容、取消语义、通知收起不等于拒绝、刷新恢复、任务停止取消、会话允许 chip 撤销、任务等待状态。

### 4.3 计划与提问

- 计划：`commands/llm.rs` 在显式 `plan_mode` 下生成计划；评审循环使用 `PlanDecision::{Approved, Revise, Denied}`；`Revise` 不进入执行阶段，而是携带反馈重新生成并再次评审；评审无自动超时，仍保留计划生成 90 秒上限（避免慢端点无限拖住）。
- 提问：后端一次等待、一次回传整组 `UserQuestionAnswerBatch`；前端只发一次 `question_respond`；后端按注册的问题定义校验（selected 必须来自 options、单选最多 1 项、拒绝未知/重复 id 与未跳过但空答案），缺失题补 `skipped=true`；多问题结果返回紧凑 JSON，单问题保持可读文本兼容，且多选 + 自由输入同时保留选项与补充说明（2026-12-29 补齐 R-20）。

### 4.4 任务、审计与恢复

- `AgentTaskStore` 增加 `waiting_on`、`governance_events`；`finish` 清理等待状态。
- 交互请求/决定/取消/失效、外部操作状态、有副作用工具的执行结果进入治理事件；在会话保存路径转换为 `SessionEvent::Governance` 落库（仅摘要/哈希，不进入模型历史）。
- 停止任务：`kb_cancel_task` 清理三类挂起表并广播 `interaction:cancelled`；前端同步关闭模态框/通知。
- 页面刷新：`interaction_list_pending` 恢复通知列表；不重放已决定的交互。

### 4.5 外部操作（邮件）

- `mail_send` 的 Message-ID 由 `request_id + account_id + to + cc + subject + body` 派生（FNV 摘要），同一任务内同内容重试复用同一 Message-ID。
- 任务内记录 `external_operation` 状态：`running → succeeded / failed / unknown`。
- `lettre` 错误分类：永久性 5xx / TLS 握手失败视为确定未发送；连接中断、超时、4xx、网络/客户端错误视为结果未知。
- 同一任务内若之前为 `unknown` 或 `running`：禁止该任务内任何新的 `mail_send`（不限参数），直到用户通过审批弹窗明确确认或服务器核实；用户确认后的重试复用原 operationId/Message-ID；审批弹窗会明确提示已有未决外发；若之前 `succeeded`：同操作不重复发送。
- 定时任务带 `notify_email` 的结果通知仍走系统 `email_send` 路径，不经过 Agent 审批；调度器为每个 `(run_id, recipient)` 传入稳定 `operation_id`，使 `email_send` 生成固定 Message-ID。通知记录表以 `(run_id, channel, target)` 唯一约束避免重复通知。定时任务 Agent 的 `mail_send` 由任务 `allow_writes` 决定是否可用，后台不弹交互审批。

### 4.6 敏感记忆

- `remember`：审批策略在 Hook 阶段检测实际 title/body/keywords，命中敏感规则即为 Mandatory；模型传入任何 `confirm_sensitive` 都不能改变判定。
- `update_memory`：为避免只看到部分参数，工具先按 `expected_revision` 合并出最终 title/body/keywords；内容变化且含敏感字段时，通过 `ApprovalGate::request_system_confirmation` 以最终内容发起强制确认；拒绝/未确认不写入。审批记录保存参数摘要，内容改变会重新确认。

## 5. 代码审查发现与修复

本轮在实现后做了入口/出口闭环审查，重点修复：

1. **配置 allow 规则绕过 Mandatory**：原 `policies_for_mode` 在 `allow-all` 下只加全放行策略；现强制保留 `DestructiveWritePolicy`，并调整 gate 优先级。
2. **审批期间策略变化仍可能执行**：增加 gate 内部策略版本与审批后复检；失效时拒绝。
3. **审批期间文件被外部修改**：增加 `ApprovalHook` 目标文件指纹复检。
4. **隐式审批缓存导致重复放行**：移除缓存，改为显式会话授权 + 撤销接口；会话删除清理授权。
5. **等待状态被过早清空**：多交互并发时改为 `refresh_waiting_on` 按注册表剩余项刷新。
6. **任务停止后前端模态框残留**：后端广播 `interaction:cancelled`，前端本地同步移除；收起通知不改变状态。
7. **计划/提问事件发送失败悬挂**：`app.emit` 失败时立即清理挂起项/交互并返回错误，不再无限等待。
8. **未声明新工具在自动执行下静默运行**：默认归为 Mandatory。
9. **`update_memory` 确认只看部分参数**：改为工具层合并最终内容后系统确认，避免“只改作用域/只改正文”绕过敏感判定。
10. **邮件超时重试重复投递**：固定 Message-ID + Unknown 状态 + 任务内禁止自动重试。
11. **前端 `active` 样式与“先规划”状态**：计划按钮使用 `.active` 且样式已对齐；`/plan` 非 Agent 模式不再误发普通消息。
12. **重复提交幂等提示**：已结算交互返回“已处理/请勿重复提交”，前端将其视为终态清理而非报错悬挂。

## 6. 剩余限制与未做项

### 6.1 按设计后置的 P2

- Steer 队列轻量持久化
- Goal 状态可靠性增强（自动续行驱动器不做）
- 本地文件可逆操作撤销
- MCP 用户可配置信任列表
- 批量操作影响分析
- 独立操作审计查看界面（本轮只写会话事件与任务快照，未做独立 UI）

### 6.2 已知边界（需在后续迭代评估）

1. **真实桌面端在线验收**：本轮浏览器回归 mock 了 Tauri IPC；Rust 命令层通过单元/模块测试覆盖。真实 Tauri 桌面端 + 真实 LLM + 真实 SMTP 断网/超时的在线演练未执行，需要用户提供配置与测试账号；这不影响本轮代码级闭环验证，但发布前建议补一次人工验收。
2. **邮件操作账本持久化范围**：固定 Message-ID 与状态在任务内与治理事件中有效，并随会话事件落库；尚未建立跨应用重启的全局邮件操作账本。应用重启后同一用户新请求会生成新的 request_id 对应新 Message-ID，不会自动重放旧任务；手动邮件页遇到未知结果会显示警告，但没有单独的“结果未知”持久状态列表。
3. **审计事件落库时机**：治理事件在请求结束、会话保存路径写入 `SessionEvent::Governance`；若应用在请求中途崩溃，内存中的治理事件不会落盘（与原任务快照同为进程内状态）。会话/工具结果原有事件语义保持不变。
4. **资源版本粒度**：文件指纹 ≤4MB 读全内容哈希，更大文件使用大小+修改时间；审批预览有行数/字符上限；未对 MCP/外部服务资源做强一致版本锁，按设计以参数摘要、审批绑定与 Unknown 状态处理。
5. **会话授权生命周期**：授权按 session_id 隔离，会话删除/应用退出清理；切换会话再切回同一会话仍有效（“本会话”语义），不写入全局配置。

## 7. 关键文件

后端：

- `tauri/src-tauri/src/core/approval/{mod.rs,policy.rs,preview.rs,transport.rs}`
- `tauri/src-tauri/src/core/interaction.rs`
- `tauri/src-tauri/src/core/loop/{hooks.rs,tool_calls.rs,loop.rs,session.rs}`
- `tauri/src-tauri/src/core/agent/{loop_hooks.rs,loop_tools.rs,task_store.rs,planner.rs,tool_policy.rs}`
- `tauri/src-tauri/src/core/email/provider.rs`
- `tauri/src-tauri/src/commands/{approval.rs,plan.rs,question.rs,interaction.rs,llm.rs,email.rs,chat.rs}`
- `tauri/src-tauri/src/lib.rs`

前端：

- `css_js/modules/js/ai/agent_global.js`
- `css_js/modules/js/ai/agent.js`
- `css_js/modules/css/ai/agent.css`
- `main.html`
- `css_js/main.js`
- `css_js/modules/js/ai/agent-schedule.js`

测试与文档：

- `tauri/tests/agent-interaction-harness.html`
- `tauri/tests/agent-interaction-ui.mjs`
- `tauri/tests/agent-plan-entry-ui.mjs`
- `tauri/package.json`（`test:agent-ui` 聚合脚本）
- 本实施记录与设计文档状态更新

## 12. 全量回归审查修复同步（2026-12-29）

针对《未提交变更全量回归代码审查报告》R-01～R-27 与真实桌面复现发现的问题，按用户确认的 D-01～D-11 口径完成修复。详细逐项状态、修改文件与验证结果见《未提交变更全量回归修复报告》。

- **交互等待与取消**：`ask_user_question`/`update_memory` 不再受 300 秒工具超时截断；审批等待可被取消令牌打断并经 RAII 清理挂起表与注册表；停止任务、同会话替换、会话删除均统一清理并广播 `interaction:cancelled`；删除会话同时取消该会话运行中任务。
- **执行守卫与预览**：授权快照绑定工具/参数摘要、策略版本与目标文件指纹，执行前复核失效则拒绝并记录 `interaction_invalidated`；预览按 D-10 读取真实文件/Git 暂存区并隐藏内部参数；`approval.yaml` 的 deny 永远优先于任何 allow。
- **计划与提问**：显式规划失败 fail-closed（失败/取消终止，不继续无计划执行）；修改意见重规划携带上一版计划；计划阶段耗时只统计生成；计划早退路径持久化治理审计；提问答案按问题定义校验，多选 + 自由输入保留选项与补充。
- **敏感记忆与子代理**：`update_memory` 确认展示全部最终字段；定时任务按 `allow_writes` 决定是否静默允许敏感记忆更新；子代理审批/交互/会话授权/治理审计归属父任务与真实会话，工具事件仍按子请求隔离；续跑 prompt 始终包含原任务/上一轮摘要/新增指令。
- **邮件与定时通知**：`mail_send` 使用 128-bit 摘要 operationId/Message-ID；任务内存在 unknown/running 外发时禁止任何新外发直至用户明确确认（审批弹窗显著提示）；headless 定时运行使用有界治理账本并随 run 持久化；通知发送异常归类为 `unknown`，崩溃恢复把 pending 通知置 `unknown`，前端展示“结果未知/待核实”；手动邮件页持久化 unknown 记录并提供核实后重试原邮件（复用原 operationId/Message-ID）或忽略入口。
- **Workflow**：新增后端权威全局单活跃锁（控制台手动运行与 Agent 工具 `workflow_run` 共用），提供 `workflow_active` 查询；取消/中断未执行任务按 D-11 记为 failed 并计入失败数；全部任务已完成时不再误标已取消。
- **会话授权与通知**：自动删除会话撤销会话授权；`refreshSessionGrants` 校验当前会话与请求序号避免旧响应覆盖；刷新恢复运行中任务与删除最后一个会话时同步刷新 chip；后台续跑/Workflow 完成或失败通知携带源会话并可点击跳回。
- **控制台与运维**：空目标表单轮询保留焦点/草稿；目标编辑保存前复检冲突；隐藏文档暂停轮询；`plan_get` 改为只查询最近一条 `plan_changed`；控制台 CSS 变量/选择器作用域收敛、焦点陷阱与焦点归还；`initAgentGlobalDialogs`/`initAgentTaskObserver` 幂等。
- **交互注册表**：补充 Resolved/Cancelled/Stale 状态、decision、resolved_at、preview_hash、resource_versions 与 call_id 定位；执行点失效会把已批准交互标记 Stale；已结算记录有界保留。
- **右下角通知显示边界（2026-12-29 追加）**：主 Agent/Chat 对话页不显示右下角“待处理”通知与“等待确认”任务条（对话页已有模态框和消息流，重复展示无业务意义）；只在其他页面显示。对话页交互等待的停止入口由模态框内“停止任务”承担；刷新恢复的待处理交互在对话页自动打开队首，在非对话页仍只进入通知。
- **审批结果只约束当次工具调用（2026-12-29 追加）**：`UserRejected`/`Timeout`/`ChannelUnavailable` 的模型反馈明确限定“本轮/本次”，并说明用户后续再次明确要求时必须重新调用工具发起新的审批；`rag_agent.md`、`doc_agent.md` 增加同等系统规则，防止模型引用历史拒绝/弹窗不可用结果而不再尝试编辑。失效授权、邮件结果未知等其余“本轮勿自动重试”文案同步明确后续用户确认后可重新调用工具。

验证（2026-12-29，本工作区）：

- `cargo test --quiet`：lib 1183 项中 1180 passed、3 ignored、0 failed；其余目标 0 tests；
- `npm run test:agent-ui`（`tauri/`）：interaction / plan-entry / console 三组 UI 回归全部通过（console 51 checks passed，无页面错误）；
- `npm run test:office-ui`（`tauri/`）：通过；
- 前端改动文件 `node --check` 全部通过；`git diff --check` 干净；
- 用户未提交的 `css_js/modules/css/ai/agent.css` 字体调整保持不动。

边界：真实 Tauri 窗口 + 真实 LLM/邮箱的在线验收仍未在本轮执行；桌面手工清单见回归测试用例。自动化覆盖的是代码级与浏览器 mock IPC 级行为。
