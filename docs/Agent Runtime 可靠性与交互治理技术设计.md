# Agent Runtime 可靠性与交互治理技术设计

> 版本：v1.2（评审定稿稿；同步前端设计稿 v3）
> 日期：2026-12-28
> 状态：P0/P1 已实施（2026-12-28）；P2 按本文后置。实施、验证与剩余限制见 [《Agent Runtime 可靠性与交互治理实施记录》](Agent%20Runtime%20可靠性与交互治理实施记录.md)
> 范围：mdgo 主 Agent、DocAgent、写型子代理、定时 Agent 任务的交互、审批、执行结果与会话审计
> 基线：当前工作区代码（含未提交改动）
> 前端设计稿：`demo.html`（v3：延续现有模态框，多问题在同一模态框内一次提交，右下角保留全局待处理通知）

---

## 0. 评审结论与已确认决策

本稿复评上一版《Agent 交互与安全体系改造方案》，并重新审视 ChatGPT 评审意见，结合当前 mdgo 代码与产品定位收敛形成。总体结论：

- **方向通过**：采用“轻量、可靠、可追溯、复用现有安全能力”的治理体系，不将 mdgo 改造成通用 Agent 平台。
- **不做**：OS 沙箱、ACP/远程/多端应答者、Auto Review、自动 Goal 续行驱动器、完整事件溯源 inbox。
- **不做重造**：文件原子写、路径锁、`expected_version`、批量回滚、写后校验等现有能力直接复用。
- **产品取舍已确认**：见 0.1；本稿不再保留未决产品分叉。

### 0.1 已确认的产品决策

| 编号 | 决策点 | 最终结论 |
|---|---|---|
| D1 | “全放行”的边界 | 自动执行只跳过**普通本地读写**的审批；`approval.yaml` 的硬 `deny`、路径/黑名单限制，以及邮件发送、MCP 外部调用、敏感记忆等强制确认仍生效。代码内部可继续使用 `allow-all` 键，UI 文案应明确说明例外。 |
| D2 | 自动规划触发 | 改为**仅显式触发**：输入框“先规划”或 `/plan`；默认关闭自动规划。普通长问题不再自动弹计划确认。 |
| D3 | 跨页面待处理交互 | **高危操作全局弹窗**；普通审批、计划评审、澄清提问使用居中模态框，同时在右下角进入全局待处理通知，显示数量，点击重新打开对应模态框。不新建独立通知中心。 |
| D4 | 重复审批策略 | 增加低风险工具“**本会话允许**”；**取消隐式审批缓存**（不再按 request_id+工具+参数自动复用批准/拒绝）。 |
| D5 | “本会话允许”的范围 | 仅单文件常规编辑：`write`、`edit`、`move`、`copy`、`mkdir`、`replace_section`、`insert_after_heading`。删除、批量改动、Git、邮件、MCP、日程、敏感记忆不适用。 |
| D6 | 定时任务与邮件 | 定时 Agent 任务**结果通知邮件**自动发送，不经过审批；Agent 在定时任务中调用 `mail_send` 沿用现有“**允许工具写入与外发**”配置即可，后台无人值守运行不弹交互审批。任务配置页需要醒目标示“无人值守外发”风险。 |
| D7 | 现有模态交互延续 | 文件审批、计划评审、澄清提问**继续使用当前系统的居中模态框**，不改造成会话内联卡片；右下角全局待处理通知只作为提醒和入口，关闭通知不等于拒绝，点击后打开对应模态框。 |
| D8 | 多个澄清问题 | 同一个 `ask_user_question` 调用支持多个问题时，使用**一个模态框分组展示全部问题，一次提交整组答案**；每题可多选/单选、自由输入或单独跳过；不采用“提交第一个问题后再弹第二个模态框”。建议每次 1–4 个问题，超过时由模型按逻辑分批。 |

### 0.2 对评审意见的取舍

| 评审建议 | 处理 | 说明 |
|---|---|---|
| 不可变审批快照绑定用户所见内容 | **采纳精神，轻量实现** | 不新增独立快照子系统。授权信息作为 `PendingInteraction` 的字段；参数解析一次复用，并记录参数摘要、预览摘要、策略版本、资源版本。 |
| 审批后参数可能被模型篡改 | **修正前提** | 当前循环 pre 阶段与 `run_one` 使用同一个 `ToolCall.arguments` 字符串，模型无法在同一轮内改参数。真正风险是审批期间文件/外部资源变化、批量预审批后策略变化、工具内部资源漂移。 |
| 执行前再次校验参数、策略、资源 | **采纳** | 执行前复检硬性策略、资源版本、预览/参数摘要；不一致时授权失效并要求重新确认。 |
| Capability / Risk / Approval 三层枚举 | **简化采纳** | 落为集中式 Action 级策略表：`ActionAccess + ApprovalNeed`；风险/弹窗形态由策略表推导，不要求每个工具维护复杂三层声明。 |
| 新增独立 `ToolExecutionRecord` / 操作结果中心数据库 | **不采纳新模块，采纳结果记录** | 复用现有 `SessionEvent::ToolCall/ToolResult` 与 `AgentTaskStore`；扩展事件字段与状态，不新建第二套执行记录库。 |
| 任务生命周期和交互生命周期分离 | **采纳** | 任务保持 `running` 主状态，增加 `waiting_on` 子状态；交互使用独立状态机；停止任务取消全部关联交互。 |
| 前端交互 revision / CAS | **不采纳对外 revision** | 本地单用户 Tauri 进程内由互斥状态机保证“首个决定生效、重复提交幂等”；无需让前端维护版本号。 |
| 审批等待超时不自动拒绝 | **采纳** | 交互等待无自动超时；模型请求、工具/MCP 执行超时保持独立配置。 |
| 敏感记忆确认绑定实际内容 | **采纳** | 不再信任模型传入 `confirm_sensitive=true`；由系统确认模态框展示实际字段并绑定内容哈希。 |
| 邮件/MCP 超时无条件重试风险 | **采纳** | 增加 `Unknown` 执行状态；邮件发送操作使用持久化固定 Message-ID/操作 ID；结果未知时不自动重试。 |
| MCP 多级信任列表 | **P2 后置** | 当前先保持所有 `mcp_*` 默认需要确认；后续再做用户显式配置的服务器/工具授权，绝不信任 Server 自报低风险。 |
| 独立通知中心、全局待处理数量 | **部分采纳** | 复用现有全局任务条和弹窗，增加右下角待处理通知、计数、队列和跳转；高危弹窗、普通交互走模态框。 |
| 可逆操作撤销/恢复 | **P2 后置** | 仅对本地文件可逆操作保留有限恢复信息，不做通用事务回滚系统。 |
| 详细操作审计 | **采纳，但复用会话事件** | 记录请求、决定、执行结果；新增治理事件只存摘要/哈希，不复制敏感正文。 |

---

## 1. 当前实现基线

设计前应承认以下现有能力，避免重复建设：

| 领域 | 已有能力 | 代码位置 |
|---|---|---|
| 审批门 | `ApprovalGate` 策略判定、会话内已决缓存、IPC 挂起表、超时 fail-closed、分类拒绝反馈 | `core/approval/*`、`core/agent/loop_hooks.rs` |
| 权限模式 | `ask` / `read-only` / `allow-all`，持久化模式文件，`approval.yaml` 规则 | `commands/approval.rs`、`core/approval/policy.rs` |
| 文件安全 | 路径锁、原子写、批量回滚、写后回读校验、`expected_version` 版本令牌 | `core/agent/tools/fs_support.rs`、`core/agent/tools/cache.rs`、`core/agent/tools/mod.rs` |
| 任务状态 | `AgentTaskStore` 内存快照、工具轨迹、任务完成后保留 30 分钟 | `core/agent/task_store.rs` |
| 会话事件 | `SessionEvent::ToolCall / ToolResult / PlanChanged / GoalChanged` 等已落会话日志 | `core/loop/session.rs` |
| 全局交互 | 跨页面全局弹窗、全局任务条、停止任务 | `css_js/modules/js/ai/agent_global.js`、`css_js/main.js` |
| 规划 | 规则路由 + 规划 LLM + `plan:request` / `plan_respond`，当前自动触发 | `core/agent/planner.rs`、`commands/llm.rs` |
| 澄清提问 | `ask_user_question` + `question:request` / `question_respond`，当前固定 120 秒 | `core/agent/loop_tools.rs`、`commands/question.rs` |
| 定时任务 | 独立队列/运行/通知存储；结果通知支持应用内与邮件；后台无审批弹窗 | `core/agent_schedule/*`、`core/agent_schedule/scheduler.rs` |

### 1.1 需要解决的主要缺口

1. 审批策略以工具名大 `match` 为主，`doc_edit`、日历写操作、记忆写操作、`mail_save_draft` 等未在默认 `ask` 中覆盖。
2. 审批弹窗只有 `tool / summary / detail`，不能查看真实 diff；没有 `call_id` 绑定。
3. 审批、计划、提问各自维护挂起表和超时；60/120 秒静默拒绝；超时后前端弹窗不关闭。
4. 挂起交互只在内存中，页面刷新/应用重开/重连后没有恢复或“已中断”处理。
5. `ApprovalGate` 对同一请求的批准/拒绝做隐式缓存；用户无法感知复用规则。
6. 任务状态没有“等待用户交互”子状态；没有按请求取消全部交互。
7. 审批决定没有会话级审计，只看到工具结果；外部操作没有“结果未知”状态。
8. 邮件发送每次生成新的 UUID Message-ID；发送超时后重试可能重复投递。
9. 自动规划对长问题产生意外计划弹窗，且计划评审只支持批准/拒绝，无法提交修改意见。
10. 敏感记忆依赖模型 `confirm_sensitive=true` 自证，未绑定用户实际看到的内容。

---

## 2. 目标架构

```text
┌─────────────────────────────────────────────────────┐
│ 前端：现有居中模态框 / 右下角待处理通知 / 高危弹窗     │
└──────────────────────┬──────────────────────────────┘
                       │ Tauri IPC + 事件
┌──────────────────────▼──────────────────────────────┐
│ InteractionRegistry（统一交互状态机、队列、恢复、取消） │
├──────────────────────┬──────────────────────────────┤
│ PermissionPolicy     │ AgentTaskStore               │
│ Action 级权限 / deny │ running + waiting_on 子状态   │
├──────────────────────┴──────────────────────────────┤
│ ApprovalGate + Execution Guard                       │
│ 参数/预览摘要、资源版本、策略复检、会话授权             │
├─────────────────────────────────────────────────────┤
│ Tool Layer                                           │
│ 工具策略元数据 / 预览 / 文件版本 / 执行结果            │
├─────────────────────────────────────────────────────┤
│ SessionEvent 审计与现有 ToolCall/ToolResult 日志       │
└─────────────────────────────────────────────────────┘
```

设计原则：

1. **权限决策、执行保护、审计记录分离**：策略判断能不能做；执行守卫保证做的是被批准的操作；审计记录证明最终做了什么。
2. **复用现有文件安全能力**：原子写、路径锁、`expected_version`、批量回滚、写后校验不重写。
3. **只做本地单用户需要的恢复**：进程内可恢复待处理交互；应用重启后中断并清理，不重放副作用。
4. **产品可预期**：用户能看懂 Agent 请求什么、为什么被拦截、拒绝后 Agent 如何使用反馈、外发超时是否可能已成功。

---

## 3. 详细设计

### 3.1 Action 级权限模型

#### 3.1.1 策略字段

集中策略层维护以下信息，工具可提供参考元数据，但最终裁决不由工具或 MCP Server 自行决定：

```rust
enum ActionAccess {
    Read,             // 只读查询
    ExternalRead,     // 联网读取/抓取
    LocalWrite,       // 本地普通写
    Delete,           // 删除类
    ExternalEffect,   // 外部状态变更/外发
    SensitiveWrite,   // 敏感内容写入
}

enum ApprovalNeed {
    None,        // 不询问
    Conditional, // 按模式/配置/参数决定
    Mandatory,   // 始终需要用户确认
}
```

每个工具动作可推导出：

- `access`：能力类型；
- `approval`：审批要求；
- `high_risk_modal`：是否使用全局高危弹窗；
- `allow_session_grant`：是否允许“本会话允许”；
- `preview_kind`：预览渲染类型（文件 diff、邮件预览、通用摘要等）。

#### 3.1.2 初始策略矩阵

下表是 P0 初始基线；未列出的新工具不得默认静默写，至少按 `Conditional` 处理。完整映射在 `core/approval/policy.rs` 与工具策略层单点维护。

| 操作类别 | 典型工具 / action | Access | ask 模式 | 弹窗形态 | 本会话允许 |
|---|---|---|---|---|---|
| 只读查询 | `read`、`grep`、`ls`、`kb_search`、Git 查询、邮件查询、PDF 读取、`mail_list` 类查询 | Read | 不询问 | — | 否 |
| 单文件常规编辑 | `write`、`edit`、`move`、`copy`、`mkdir`、`replace_section`、`insert_after_heading` | LocalWrite | Conditional | 普通居中模态框 + 右下角通知 | 是 |
| 批量/多文件改动 | `multi_edit`、`apply_patch`（按参数判断多文件）；单文件时与常规编辑一致 | LocalWrite | 单文件 Conditional；多文件/批量 Mandatory | 多文件时高危弹窗 | 否 |
| 删除类 | `delete`、`rmdir` | Delete | Mandatory | 高危全局弹窗 | 否 |
| Git | `git_commit`；`git_checkout` | LocalWrite | commit Conditional；checkout Mandatory | commit 普通模态框；checkout 高危弹窗 | 否 |
| 邮件发送 | `mail_send` | ExternalEffect | Mandatory | 高危全局弹窗 | 否 |
| 邮件草稿/沉淀 | `mail_save_draft`、`mail_save_to_kb` | ExternalEffect / LocalWrite | Conditional | 普通居中模态框 + 右下角通知 | 否 |
| 邮件工具读取 | `mail_accounts/list/search/get/related_docs` | Read | 不询问 | — | 否 |
| 日历写操作 | `schedule` 的 add/update/focus/reminder_add/reminder_update | LocalWrite | Conditional | 普通居中模态框 + 右下角通知 | 否 |
| 日历删除 | `schedule` 的 remove/reminder_remove | Delete | Mandatory | 高危全局弹窗 | 否 |
| 定时任务管理 | `agent_schedule` 非读取动作：create/update/remove/set_enabled/run_now/retry | ExternalEffect（任务配置写） | Mandatory | 高危全局弹窗 | 否 |
| MCP 工具 | 全部 `mcp_*`（未做信任分级前） | ExternalEffect | Mandatory | 高危全局弹窗 | 否 |
| 网络检索/抓取 | `webfetch`、`web_search` | ExternalRead | ask/auto 不询问；read-only 拒绝 | — | 否 |
| 长期记忆普通写入 | `remember`、`update_memory`（非敏感） | LocalWrite | 不询问 | — | 否 |
| 敏感记忆 | 检测到敏感字段的 `remember` / `update_memory`；`forget` | SensitiveWrite / Delete | Mandatory | 高危全局弹窗 | 否 |
| 打开文件预览 | `open-ui` 的 `open_file` | LocalWrite/交互 | Conditional | 普通居中模态框 + 右下角通知 | 否 |
| 计划评审 | 计划模式 `exit_plan_mode` | 交互 | 必选评审动作 | 普通居中模态框 + 右下角通知 | — |
| 澄清提问 | `ask_user_question` | 交互 | 等待用户 | 普通居中模态框 + 右下角通知 | — |

补充约束：

- `ask` 模式下，`Conditional` 需要用户确认，`None` 直接执行；
- `read-only` 模式下，除 `ActionAccess::Read` 外全部拒绝（`ExternalRead` 网络检索/抓取也拒绝），与原只读白名单语义保持一致；
- “自动执行（原全放行）”模式下，跳过 `Conditional` 的普通本地操作审批；`Mandatory`、硬 `deny`、路径/黑名单、`.mdgo` 限制、敏感写入仍生效；
- `approval.yaml` 的 `deny` 必须先于任何 allow 规则生效；allow 只能跳过 `Conditional` 审批，不能绕过硬 `deny` 与 `Mandatory`；
- 新增工具未声明策略时，按不可信处理：`Conditional` 或 `Mandatory`，绝不允许静默默认免审批。
- 定时 Agent 任务是独立的无人值守执行上下文：审批由任务配置（“允许工具写入与外发”及所选工具/技能）在创建任务时确认，后台运行不进入交互式审批弹窗；结果通知邮件按 D6 例外自动发送。详细边界见 3.4.3。

#### 3.1.3 “本会话允许”的范围

仅允许以下单文件常规编辑工具：

```text
write / edit / move / copy / mkdir / replace_section / insert_after_heading
```

规则：

- 用户在审批模态框中显式勾选/点击“本会话允许此工具”后才生效；
- 按会话内工具名授权，例如本会话允许 `edit`；
- 任务停止/会话关闭/应用退出后失效，不写入全局配置；
- 可在会话内撤销；
- 不适用于 `delete`、`rmdir`、`multi_edit`、`apply_patch`、Git、邮件、MCP、日程、`agent_schedule`、敏感记忆；
- 不再保留隐式的“同 request_id + 工具 + 参数”审批结果缓存。

### 3.2 统一交互状态机

#### 3.2.1 数据结构

新增轻量 `core/interaction` 模块，逻辑上使用以下结构（具体字段命名在实现时确定）：

```rust
struct PendingInteraction {
    id: String,
    session_id: String,
    request_id: String,
    call_id: Option<String>,

    kind: InteractionKind,          // Approval | PlanReview | Question
    state: InteractionState,        // Pending | Resolved | Cancelled | Stale
    decision: Option<InteractionDecision>,

    tool_name: Option<String>,
    action: Option<String>,
    payload: serde_json::Value,

    args_hash: Option<String>,
    preview_hash: Option<String>,
    policy_revision: u64,
    resource_versions: Vec<ResourceVersion>,

    feedback: Option<String>,
    created_at: i64,
    resolved_at: Option<i64>,
}

struct ResourceVersion {
    resource: String,  // 文件路径或外部资源标识
    version: String,   // 文件内容版本/哈希/外部版本
}
```

`InteractionDecision` 按类型收敛：

- Approval：`Approved`、`Rejected { feedback }`
- PlanReview：`Approved`、`Revise { feedback }`、`Cancelled`
- Question：`Answered { answers }`、`Skipped`、`Cancelled`

#### 3.2.2 状态迁移

所有状态变更必须经过后端统一 resolve 函数：

```text
Pending
  ├─ Approved / Rejected / Answered / Skipped → Resolved
  ├─ Cancelled（任务停止、用户关闭、应用退出）
  └─ Stale（资源/策略/预览失效，需要重新确认）
```

约束：

- 只允许从 `Pending` 进入终态；
- 重复提交返回“已处理”，不改变第一次决定；
- 任务停止时按 `request_id` 取消全部关联交互；
- 任务完成后拒绝迟到确认；
- 应用退出时清理进程内交互，不恢复、不重放；
- 页面刷新/重连时通过 `interaction_list_pending` 恢复进程内仍有效的交互；
- 同一会话多个待处理交互排队展示，避免多个弹窗互相覆盖。

#### 3.2.3 任务状态关联

现有 `AgentTaskStatus` 保持 `running / done / failed / cancelled`，不轻易增加顶层状态；在 `BackgroundAgentTask` 增加：

```text
waiting_on: None | approval | plan_review | question
```

好处：

- 后台任务条仍能识别运行中任务及停止按钮；
- 前端可显示“等待用户确认 / 等待计划评审 / 等待回答”；
- 不需要改遍所有终态处理逻辑；
- 任务完成时清空 `waiting_on`。

#### 3.2.4 超时与资源释放

| 类型 | 超时策略 |
|---|---|
| 审批等待 | 不自动拒绝，等待用户或任务停止 |
| 计划评审 | 不自动拒绝，等待用户或任务停止 |
| 用户澄清 | 不自动拒绝，等待用户或任务停止 |
| 模型请求 | 保持现有模型请求超时配置 |
| 工具执行 | 保持 `ToolSpec.timeout_ms` 及工具自身超时 |
| MCP/外部调用 | 按工具配置执行超时；超时后标记结果状态 |
| 子代理 | 保持现有 `SubagentSpec.timeout_secs` |
| 应用退出 | 将未完成任务/交互标记为中断并清理 |

**等待用户**和**等待外部服务**是不同状态，不能用一个模糊的 `Running` 表示；模型/工具执行超时不能被取消等待用户超时替代。

### 3.3 审批绑定与执行守卫

#### 3.3.1 执行流程

```text
模型发起工具调用
  → 工具参数解析一次（后续 Hook 与执行器复用同一份参数）
  → 权限策略归类（工具 + action + 参数）
  → 需要审批时生成预览和资源版本快照，创建 PendingInteraction
  → 用户审批 / 拒绝 / 提供反馈 / 会话允许
  → 执行前守卫复检：
       - args_hash 与批准时一致
       - 当前硬性策略仍允许（policy_revision / deny / 模式）
       - 资源版本未变化
  → 不一致：授权失效（Stale），不得执行，返回原因给模型或重新生成预览
  → 一致：执行工具
  → 写执行结果、审批记录和任务快照
  → 返回工具结果给模型
```

#### 3.3.2 参数与授权一致性

- 当前循环在 pre 阶段与 `run_one` 各解析一次 `ToolCall.arguments`。实现时改为解析一次并复用同一份 `Value`，从结构上保证 Hook 与执行器看到相同参数；
- `HookCtx` 增加 `call_id`（或提供等价上下文），使审批请求绑定具体工具调用；
- 审批记录保存 `args_hash`、`preview_hash`；执行前做摘要比对作为防御性校验；
- 文件类操作在审批预览时读取并记录当前文件版本；批准后执行前再次校验；
- 对已有 `expected_version` 的 `write/edit/move/copy`，优先复用并自动注入审批时捕获的版本，不依赖模型主动传入；
- `delete` 等没有 `expected_version` 的工具，记录执行前内容哈希或元数据并复验；版本变化时返回明确“内容已变化，请重新确认/重新读取”；
- 文件执行继续复用 `fs_support` 的路径锁、原子写、批量回滚和写后校验，不另建事务层。

#### 3.3.3 策略复检

审批通过不等于永久授权：

- 执行前重新检查审批硬规则、`approval.yaml deny`、权限模式与工具可用性；
- 审批期间切换为只读，或新增 deny 规则时，执行必须被阻止；
- 同一模型步骤批量预审批多个调用时，后续调用在执行前也必须复检；
- 如果只是普通本地 Conditional 审批已满足且资源未变，不重复弹窗；只有策略/资源/预览失效时才要求重新确认。

#### 3.3.4 外部世界的变化

本地文件可以通过版本令牌和路径锁保证“批准内容与执行内容一致”；邮件、MCP、日历等外部服务无法完全锁住。对这些操作必须：

- 审批预览绑定实际发送/提交的内容摘要；
- 能带幂等键的带幂等键；
- 执行超时或响应异常时标记为 `Unknown`，禁止模型无条件重试；
- 明确告知用户“结果可能已生效”。

### 3.4 外部操作与幂等

#### 3.4.1 执行状态

新增执行结果状态：

```text
Pending → Running → Succeeded / Failed / Cancelled / Unknown
```

- `Succeeded`：确认成功；
- `Failed`：确认未产生副作用或明确失败；
- `Cancelled`：执行前取消；
- `Unknown`：请求可能已到达外部服务但未收到确定响应，如 SMTP/HTTP 超时。

#### 3.4.2 邮件发送

当前 `email_send` 每次调用生成新的 UUID Message-ID 后发送；如果网络超时后模型重试，会产生新的 Message-ID，存在重复发送风险。

改造要求：

- 审批通过后生成并持久化 `operation_id` 与固定 `Message-ID`；
- 同一次授权重试复用同一 `Message-ID`；
- 发送前记录操作状态；收到成功响应后标记 `Succeeded`；
- 超时/连接中断标记 `Unknown`，不自动重发；
- 优先查询 Sent/服务器状态；无法确认时让用户决定是否重试；
- 定时任务的“结果通知邮件”走受信系统发送路径，不经过 Agent 审批，但仍应具备固定 Message-ID/幂等保护。

#### 3.4.3 定时 Agent 任务例外

按 D6：

- 定时任务配置了 `notify_email` 时，调度器完成运行后直接发送结果通知邮件，不经过 ApprovalGate；
- 定时任务 Agent 自身调用 `mail_send` 时，沿用任务配置的“允许工具写入与外发”开关；后台运行不弹交互审批；
- 该行为在任务编辑界面必须明确提示“无人值守允许外发邮件”的风险；
- 定时任务仍然是独立的无交互执行上下文，不能使用 `ask_user_question`、`agent_schedule` 等交互/递归管理工具；系统级路径/黑名单/`.mdgo` 限制仍然生效；
- 现有调度器的“运行结果通知”与“Agent 工具调用邮件”必须在代码和日志中明确区分，避免混淆。

#### 3.4.4 MCP 和外部工具

- 当前阶段全部 `mcp_*` 在 `ask` 模式和自动执行模式均需要确认，`read-only` 模式拒绝（见权限表）；
- 支持幂等键的外部工具透传操作 ID；不支持幂等键的，超时标记 `Unknown`，不自动重试；
- MCP Server 自报的风险等级只作为参考，不能作为免审批依据；
- P2 再增加用户可配置的服务器/工具信任列表和首次发现说明；未授权工具永不免审批。

### 3.5 敏感操作与交互 UI

#### 3.5.1 敏感记忆确认

当前 `remember / update_memory` 检测到敏感字段后只返回错误，模型可以自行设置 `confirm_sensitive=true` 重试，系统无法证明用户看到最终内容。改造为：

- 工具检测到敏感字段时发起系统确认，不信任模型参数；
- 模态框展示实际写入内容：标题、正文、关键词、作用域、是否钉住、过期时间；
- 审批绑定内容哈希；内容改变必须重新确认；
- 确认仅授权本次写入，不形成持久规则；
- 普通偏好/项目记忆仍按低风险处理，不弹确认；敏感类型才进入强制确认。

#### 3.5.2 审批模态框

- 延续当前系统的 `.modal-overlay` + `.confirm-modal` 居中模态框交互；不改成会话内联卡片；
- 审批记录绑定具体工具调用 `call_id`，模态框打开时对应当前等待确认的工具调用；
- 文件操作显示路径、变更摘要、真实 diff 预览（超过上限时截断并提示）；
- 删除显示路径、大小/修改时间、不可恢复提示；
- 邮件发送显示收件人、主题、正文摘要/预览；
- `schedule` / `agent_schedule` 显示目标对象和影响；
- MCP 显示服务器、工具、参数摘要；
- 沿用当前“取消 / 确认”按钮语义；“**本会话允许此工具**”以选项形式仅对 D5 范围内的低风险单文件编辑显示；
- 拒绝时可填写可选原因或替代方案；模型将收到该反馈，并明确不能通过换工具或拆步骤绕过授权；
- 高危操作（Mandatory）使用全局模态框；普通 Conditional 审批、计划评审、澄清提问使用居中模态框，并在右下角显示待处理通知。

#### 3.5.3 计划评审

按 D2、D3 与 D7：

- 默认关闭自动规划；输入框工具栏增加“先规划”或 `/plan` 显式入口；
- Agent 完成计划后沿用当前“AI 任务计划，请确认是否执行”模态框提交评审；
- 模态框内评审动作：确认执行、**修改意见后继续规划**、取消；
- 计划评审不自动超时；离开 Agent 页面时出现在右下角待处理通知，点击重新打开计划模态框；
- 批准后的计划继续沿用现有 `PlanChanged` 事件注入后续执行；反馈修改不进入执行阶段，回到规划。

#### 3.5.4 澄清提问

- 延续当前“AI 需要确认”模态框；单问题保持现有形态，多问题在**同一个模态框**内按题目分组展示：题目编号、题干、选项、自定义输入、逐题“跳过本题”；
- 顶部显示“共 N 个问题 · 已回答 X / N”；全部题目已回答或跳过之前禁用“提交回答”，底部提供“取消 / 全部跳过 / 提交回答”；
- 多问题建议每次 1–4 个问题；超过 4 个时由模型分成逻辑批次，每批一个模态框（禁止在用户点击“提交回答”后再自动弹出下一题）；
- `ask_user_question` 工具新增 `questions[]` 输入，同时兼容旧单问题字段：`questions[]` 每项包含稳定 `id`、`question`、可选 `header/detail/options/multi_select`；旧 `question/options` 自动归一为单元素数组；
- 后端一次等待、一次回传整组答案：`answers: [{ id, selected: string[], custom?: string, skipped?: boolean }]`；单问题可保持现有文本结果兼容，多问题返回紧凑 JSON；前端 `question:respond` 接收 `answers[]`，不再为同一次调用多次弹框；
- 多选答案返回选项标签数组；单选只能选一个；自由输入可以作为单选主答案或多选补充；跳过的题明确返回 `skipped=true`，由模型按“信息不足”处理；
- 待处理交互不自动超时；取消与跳过语义区分：
  - 跳过：工具返回“用户跳过”，模型可继续；
  - 取消/停止任务：任务取消，工具取消；
- 页面刷新后在进程存活时可恢复；应用重启不恢复，旧轮次标记中断；
- 子代理不能直接弹给用户，必须把未决问题带回最终结果。

#### 3.5.5 全局待处理 UI

复用现有全局任务条与全局弹窗，不新建独立通知中心：

- 高危操作：全局模态框，用户必须明确选择取消/确认；
- 普通交互：右下角全局待处理通知（沿用上一版设计稿样式），显示数量与条目，点击打开对应模态框；通知本身不强制覆盖编辑区；
- 同一会话多个待处理交互排队，同一时间只展示一个主模态框；
- 通知条关闭不等于拒绝；只有模态框内的明确操作才改变交互状态；
- 应用内任务条可显示任务主状态 + `waiting_on`（等待审批/计划/回答）。

### 3.6 审计与任务记录

#### 3.6.1 会话事件扩展

复用 `SessionEvent` 与现有会话 SQLite 存储，不新建独立操作中心数据库。新增/扩展治理事件（命名以实现为准）：

```rust
InteractionRequested {
    interaction_id, kind, call_id, tool_name, action,
    args_hash, preview_hash, policy_revision, created_at,
}
InteractionDecided {
    interaction_id, decision, feedback, decided_at,
}
InteractionInvalidated {
    interaction_id, reason, // resource_changed / policy_changed / preview_changed
}
ToolExecutionFinished {
    call_id, approval_id, status, started_at, finished_at,
    result_summary, error_code,
}
```

- `ToolCall / ToolResult` 保留现有会话语义；
- 对只读/无副作用工具不记录详细治理事件，避免数据库膨胀；
- 审批/执行记录只在有副作用的操作上详细记录；
- 审计新增字段只存摘要/哈希，不重复保存邮件正文、完整记忆内容或完整敏感参数；
- 现有会话记录的敏感内容保留策略另行评估，本方案不扩大新增明文存储。

#### 3.6.2 与任务快照的关系

- `AgentTaskStore` 增加 `waiting_on`、等待开始时间、交互 ID 等字段；
- 任务崩溃/应用重启后，恢复流程将会话中未闭合的 turn 记录标记为 interrupted，关闭遗留交互（不重放）；
- 执行记录在任务结束后仍可在会话中查看，用于排障和用户确认“到底做了什么”。

---

## 4. 关键实现影响

| 模块/文件 | 需要的改动 |
|---|---|
| `css_js/modules/js/ai/agent_global.js`、`css_js/main.js`、`css_js/modules/js/ai/agent.js` | 统一交互 store；高危模态框与普通模态框；右下角待处理通知；排队；恢复接口；审批模态框 diff/关键词；本会话允许；拒绝反馈；计划反馈；多问题分组模态框与逐题跳过 |
| `core/approval/policy.rs` | Action 级策略表；默认安全；硬 deny；`allow-all` 语义修订；MCP 默认策略 |
| `core/approval/mod.rs` | 取消隐式结果缓存；保存/校验授权字段；交互状态对接；单一决定结算 |
| `core/approval/transport.rs` | `approval:request` 增加 `call_id`/结构化预览；超时语义改为交互等待不超时 |
| `commands/approval.rs` | 状态/模式语义；`approval_respond` 幂等；本会话授权；硬 deny 优先 |
| `core/loop/hooks.rs`、`core/loop/tool_calls.rs` | `HookCtx`/Hook 接口补 `call_id`；工具参数解析一次复用 |
| `core/agent/loop_hooks.rs` | 审批 Hook 对接执行守卫、过期/复检；拒绝反馈语义 |
| `core/agent/tools/*` | 工具策略元数据、预览生成、资源版本、敏感记忆确认、删除/批量的前置校验 |
| `core/interaction/*`（新增轻量模块） | 统一挂起交互注册表、状态机、队列、取消、恢复、事件 |
| `commands/interaction.rs` 或现有命令适配 | `interaction_list_pending`、统一 resolve；保留 `approval_respond/plan_respond/question_respond` 兼容包装 |
| `core/agent/loop_tools.rs`、`commands/question.rs` | `ask_user_question` 支持 `questions[]` 与旧单问题兼容；`question_respond` 接收 `answers[]`；一次工具调用等待并返回整组答案 |
| `commands/llm.rs` | 移除默认自动规划入口；显式计划；任务 waiting 状态；停止清理交互；任务中断恢复 |
| `core/loop/session.rs`、`core/agent/task_store.rs` | 新增交互/执行治理事件字段；`waiting_on`；执行状态 `Unknown` |
| `commands/email.rs` | 持久化固定 Message-ID/操作 ID；未知结果处理；定时通知走受信路径 |
| `core/agent_schedule/*` | 明确结果通知与 Agent 工具 `mail_send` 的边界；定时任务无审批运行配置；幂等与状态记录 |

---

## 5. 优先级与验收

### P0：安全与正确性（发布前必须完成）

| 编号 | 改造项 | 验收要求 |
|---|---|---|
| P0-1 | Action 级权限与默认安全 | 同一工具不同 action 区分；新增工具不静默默认写入；`doc_edit`、日程、记忆、`mail_save_draft` 等覆盖缺口补齐 |
| P0-2 | 硬 deny 优先级与模式语义 | `allow-all`/自动执行不能绕过硬 deny；`ask` / `read-only` / 自动执行三种模式行为与 D1 一致 |
| P0-3 | 审批绑定与执行守卫 | 参数摘要、预览摘要、策略版本、资源版本可复检；文件在审批期间变化/模式切换后执行被阻止 |
| P0-4 | 交互生命周期统一 | 同一交互只能结算一次；停止任务取消全部关联交互；完成后拒绝迟到决定；应用退出不重放 |
| P0-5 | 取消交互等待超时 | 审批/计划/提问等待超过原 60/120 秒仍有效；模型/工具执行超时保持独立 |
| P0-6 | 高危弹窗与审批模态框 | 高危操作全局弹窗；审批模态框绑定工具调用并展示真实 diff/内容预览；拒绝可提供原因 |
| P0-7 | 敏感操作精确授权 | 敏感记忆确认绑定实际内容哈希；邮件发送预览与实际发送内容绑定 |
| P0-8 | 外部结果与幂等 | 邮件固定 Message-ID/操作 ID，发送超时标记 `Unknown` 不自动重发；MCP 外部调用超时结果可追踪 |
| P0-9 | 审计事件 | 请求、决定、执行成功/失败/取消/未知有对应事件；新增记录脱敏 |
| P0-10 | 定时任务例外 | `notify_email` 结果通知免审批自动发送；Agent 调用 `mail_send` 受任务“允许工具写入与外发”控制；后台不弹交互审批 |

### P1：产品成熟度

| 编号 | 改造项 | 验收要求 |
|---|---|---|
| P1-1 | 普通交互右下角待处理通知 | 普通审批、计划、提问继续以模态框处理，右下角显示待处理通知/计数；点击通知重新打开对应模态框，不打断其他页面编辑 |
| P1-2 | 页面刷新恢复 | 进程存活时 `interaction_list_pending` 恢复未处理交互；任务完成后不恢复 |
| P1-3 | 本会话允许 | 仅 D5 白名单工具可显式允许；本会话内生效、可撤销、会话结束/应用退出失效；隐式缓存已移除 |
| P1-4 | 显式计划模式 | 默认不自动规划；`/plan`/“先规划”触发；支持批准、反馈修改、取消；计划评审无自动超时 |
| P1-5 | 提问能力 | 单问题/多问题均在同一个模态框内处理；支持单选、多选、自由输入、逐题跳过、全部跳过；一次提交整组答案；取消/跳过语义分开；无固定超时 |
| P1-6 | 任务等待状态与 UI | 任务条显示等待审批/计划/回答；状态可恢复、可停止 |
| P1-7 | 拒绝反馈 | 用户可填写拒绝原因/替代方案，模型收到反馈且明确不得绕过授权 |
| P1-8 | 资源控制 | 模型/MCP/文件工具执行超时与交互等待超时完全区分；异常有清晰状态 |

### P2：体验增强

| 编号 | 改造项 | 说明 |
|---|---|---|
| P2-1 | Steer 队列轻量持久化 | 编辑、删除、任务结束后退回未消费消息；不做完整 inbox |
| P2-2 | Goal 状态可靠性 | 维持手动 Goal；完善持久化/恢复/状态显示，不做自动续行驱动器 |
| P2-3 | 可恢复操作 | 本地文件可逆操作的有限恢复信息与撤销入口，不做通用事务回滚 |
| P2-4 | MCP 信任列表 | 用户显式配置的服务器/工具授权；Server 自报信息不能作为低风险依据 |
| P2-5 | 操作影响分析 | 批量操作展示影响数量和范围 |
| P2-6 | 操作审计查看 | 会话详情查看审批、执行结果、失败与未知状态 |

---

## 6. 验收测试清单

1. **权限矩阵**：`schedule.list` 不询问，`schedule.add` 使用普通模态框与待处理通知，`schedule.remove` 走高危模态框；`mail_send` 始终为 Mandatory；`read-only` 拒绝所有写入/外发。
2. **默认安全**：新增一个未声明策略的工具，不得静默写入；`doc_edit`、`forget`、`mail_save_draft`、日历写操作均有明确策略结果。
3. **硬 deny**：自动执行/旧 `allow-all` 模式下，`approval.yaml` 中的 `deny` 和 `.mdgo` 路径限制仍生效。
4. **执行一致性**：审批期间外部修改目标文件，执行前检测版本变化并拒绝；用户切换到只读后，已通过的审批不得继续执行。
5. **批量预审批**：同一模型步骤多个需要审批调用时，前一个批准后、后一个执行前切换权限模式，后一个仍被复检拦截。
6. **单一结算**：同一交互并发提交两次，只有第一次生效，第二次返回已处理；任务完成后迟到确认被拒绝。
7. **停止清理**：任务等待审批/提问/计划时点击停止，所有关联交互被取消，无残留待处理状态；应用重启后未完成任务标记中断，不重放审批。
8. **等待与执行超时分离**：审批等待超过 60 秒仍保持 pending；一个卡住的工具/MCP 调用按其执行超时结束，不会误杀等待用户的任务。
9. **页面恢复**：刷新页面后进程内未处理审批/提问恢复显示；任务完成后不恢复。
10. **本会话允许**：本会话允许 `edit` 后单文件普通编辑不再弹窗；`delete`、`multi_edit`、`apply_patch`、邮件、MCP 不享受该授权；会话结束授权失效。
11. **计划模式**：普通长问题不再自动弹计划；`/plan` 或“先规划”进入计划评审；填写修改意见后回到规划，不执行原计划；评审等待无 60 秒超时。
12. **提问**：单问题与多问题都在一个模态框中处理；多问题逐题单选/多选/自由输入/跳过，底部一次提交整组答案；未回答且未跳过的题阻止提交；等待超过 120 秒仍有效；取消/停止任务时工具取消，不标记为“用户跳过”。
13. **敏感记忆**：系统弹出确认模态框显示实际内容；模型修改内容后旧确认失效；不信任模型自行传入 `confirm_sensitive=true`。
14. **邮件幂等**：`mail_send` 超时或连接中断后状态为 `Unknown`，不自动重发；同一次授权重试使用同一 Message-ID；结果确认后才允许标记成功。
15. **定时任务例外**：定时任务启用 `notify_email` 时结果通知自动发送、无需交互审批；任务未开启“允许工具写入与外发”时 Agent 不得调用 `mail_send`；开启后不弹交互审批且 UI 有风险提示。
16. **审计完整性**：审批通过但执行失败、执行取消、结果未知均有独立记录；审批事件、工具结果、任务快照能通过 `call_id/interaction_id` 关联；审计中不含未脱敏的邮件正文和敏感记忆内容。
17. **模态框与通知一致性**：文件审批、计划评审、澄清提问始终使用居中模态框；右下角待处理通知显示数量与条目，点击可重新打开对应模态框；关闭通知不等于拒绝，不能绕开模态框完成决定。
18. **多问题协议**：`questions[]` 包含 2 个及以上问题时只产生一次 `question:request` 与一次 `question_respond`；提交后不再次弹出第二个框；回答按题目 id 原样返回，跳过的题返回 `skipped=true`；旧单问题调用仍可正常使用。

---

## 7. 风险与实施约束

1. **Diff 预览性能**：文件预览/差异计算必须有限长、截断并异步化，不能阻塞 Agent 循环；大文件/二进制文件走摘要与受限预览。
2. **旧接口兼容**：`approval:request`、`plan:request`、`question:request` 及三个 respond 命令先保持兼容，内部薄适配到统一 `InteractionRegistry`；前端可逐步切换。
3. **定时任务路由必须保持独立**：后台无交互审批是既有产品能力，不能误将交互式审批 hook 挂到定时任务 runner 上；系统结果通知与模型工具 `mail_send` 要分别测试。
4. **外部操作无法强一致**：`Unknown` 是正确状态，不能用本地事务或重试强行“修好”；需要 UI 明确提示。
5. **授权最小化**：本会话允许只覆盖 D5 白名单；不要为了减少弹窗扩大成全局永久授权。
6. **数据最小化**：新增审计只记录摘要/哈希，不复制完整敏感内容；文件备份/撤销信息如后续实现需单独设计存储与保留期。
7. **不做范围蔓延**：不引入 OS 沙箱、ACP、多端应答、Auto Review、自动 Goal 续行或完整事件溯源 inbox；如未来需求出现，另行评估。

---

## 8. 总结

本次改造的重点不是增加更多 Agent 能力，而是建立一条用户可理解、系统可验证、会话可恢复的执行链：

- 用户能看到 Agent 要改什么；
- 系统能保证执行的就是用户批准的；
- 外部操作失败时不会盲目重复；
- 用户离开页面后任务状态与待处理交互可靠；
- 拒绝、失败、结果未知都能被追踪；
- 所有实现复用 mdgo 现有文件安全、会话事件、任务快照和全局 UI 资产。

这层基础设施将同时服务文档编辑、知识库管理、邮件、日历、Git 和 MCP 能力，是后续 Agent 能力扩展的可靠性底座。

## 9. 2026-12-29 回归修复补充约定

本节同步全量回归审查（R-01～R-27）后的实现口径，与上文不冲突处继续沿用上文：

- **计划失败 fail-closed（D-01）**：显式规划/重规划的模型生成失败或超时未得到有效计划时，任务以 `failed` 结束（取消则 `cancelled`），不会无计划继续执行；修改意见重规划始终携带上一版计划与用户反馈。
- **交互等待与取消（D-03）**：等待用户交互无自动超时；任何取消来源（停止、同会话替换、会话删除、子代理父任务停止）均取消关联交互、清理挂起表并广播 `interaction:cancelled`。提问模态框“取消”等同停止任务。
- **敏感记忆（D-04/D-05）**：`update_memory` 只要原记录或最终记录命中敏感判定，任何更新都需确认并展示全部最终字段（title/body/keywords/scope/kind/pinned/expires_at）；定时任务在 `allow_writes=false` 时拒绝敏感记忆更新，`allow_writes=true` 时按既有无人值守口径静默允许。
- **定时通知边界**：只读定时任务的 `notify_email` 结果通知继续允许自动发送（系统受信路径，不经过 Agent 审批），但 UI 明确说明只读限制的是 Agent 工具写入/外发（如 `mail_send`）；收件人区域展示独立风险提示。
- **审批预览与执行守卫（D-10）**：预览读取真实目标（文件旧内容/新内容、删除元数据、Git 暂存区/目标路径、邮件沉淀目标与覆盖提示等）；审批绑定参数摘要、预览摘要、策略版本与资源版本；执行前复核工具/参数/策略/资源，失效则不执行且不自动重试。
- **外部邮件（D-06/D-09）**：任务内出现 `unknown`/`running` 外发后，禁止任何新的外发，直到用户明确确认或服务器核实；审批弹窗显著提示未决外发，用户批准即视为显式确认。手动邮件页持久化 unknown 记录，重试必须复用原 payload 与 operationId/Message-ID，编辑内容后换新 operationId；不自动重试。
- **全局单活跃 Workflow（D-11）**：后端（进程内权威锁）保证控制台手动运行与 Agent 工具 `workflow_run` 跨窗口/刷新仅一个活跃运行，并提供活跃运行查询；取消/中断的子任务按失败计数；全部任务已完成时不因收尾时序残留标成已取消。
- **会话与通知（D-06）**：会话生命周期结束（显式删除或自动淘汰）撤销会话授权并取消该会话运行中任务/待交互；后台任务完成通知携带源会话标识且可点击跳回。
- **跨页自动弹出（D-08）**：仅高危操作在任何页面自动弹出；普通审批/计划/提问在 Agent 对话页自动打开，离开 Agent 页时只进入右下角待处理通知，点击后打开；模态框不默认聚焦危险确认按钮。
- **右下角通知显示边界**：主 Agent/Chat 对话页不显示右下角“待处理”通知与“等待确认”任务条（该页直接展示消息流与交互模态框，重复提示无业务意义），仅在其它页面显示；对话页交互等待的停止入口由模态框内“停止任务”承担；刷新恢复的待处理交互在对话页自动打开队首，在非对话页仍只进入通知。
- **交互注册表**：已结算交互保存 decision、resolved_at、状态（Resolved/Cancelled/Stale）、args_hash、preview_hash、policy_revision、resource_versions；执行前失效的已批准交互标记 Stale，重复提交返回“已处理”。
