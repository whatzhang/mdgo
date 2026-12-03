# Markdown 编辑器 AI 内联建议技术方案

> 文档版本：1.0  
> 状态：待评审  
> 适用技术栈：Tauri 2 + Rust + Monaco Editor + Markdown  
> 功能边界：自然语言 Markdown 写作建议，不包含任何代码补全能力

---

## 1. 设计目标与约束

### 1.1 设计目标

建设一套独立的 Markdown Inline Suggestion Engine，满足以下要求：

1. 使用 Monaco 原生 Inline Completion 能力展示 Ghost Text。
2. 通过自然语言模型在当前光标位置生成续写建议。
3. 感知 Markdown 文档结构，正确处理段落、标题、列表和引用。
4. 使用请求去抖、取消、版本校验和缓存，避免过期建议与无效推理。
5. 复用现有 Tauri/Rust AI 服务、模型配置和鉴权能力。
6. 前端编辑器与具体模型 Provider 解耦。
7. 模型请求异常不能影响编辑器正常工作。

### 1.2 明确不做

- 不实现代码补全、代码理解、代码生成和代码块续写。
- 不使用 FIM 作为系统强制前提；模型是否使用 FIM 由 Provider 决定。
- 不接入 LSP、代码符号、代码仓库搜索或源码 RAG。
- 不使用模型修改光标以外的文本。
- 不实现多位置 Diff、Next Edit 或自动应用多段编辑。
- 不把整篇文档默认发送给模型。

### 1.3 架构原则

- **编辑器渲染与模型生成分离**：Monaco 只负责建议展示和编辑事务，Rust 负责模型请求与结果治理。
- **前端掌握编辑器状态**：文档版本、光标位置、Markdown 区域和建议生命周期由前端协调。
- **后端掌握模型服务**：Provider、Prompt、鉴权、请求取消、超时、输出清洗由 Rust 管理。
- **用户确认后才写入**：生成阶段绝不改动真实文档。
- **默认局部上下文**：最小化发送内容和模型消耗。
- **失败静默降级**：写作辅助失败不能影响正常编辑。

---

## 2. 总体架构

```mermaid
flowchart TD
    A[Monaco Editor] --> B[Inline Suggestion Provider]
    B --> C[Suggestion Controller]
    C --> D[Trigger & Scheduler]
    C --> E[Markdown Context Builder]
    E --> F[Completion Request]
    D --> F
    F --> G[Tauri IPC]
    G --> H[Rust Completion Service]
    H --> I[Prompt Builder]
    H --> J[Provider Registry]
    J --> K[Text Generation Provider]
    K --> L[LLM Service]
    L --> M[Output Processor]
    M --> N[Response / Tauri Channel]
    N --> C
    C --> O[Monaco Ghost Text]
    O --> P{User Action}
    P -->|Tab| Q[Apply Edit]
    P -->|Esc / Continue Typing| R[Dismiss]
```

### 2.1 前端模块

| 模块 | 职责 |
|---|---|
| InlineCompletionProvider | 接入 Monaco 原生内联建议 API，返回候选文本 |
| SuggestionController | 管理当前建议、请求状态和生命周期 |
| TriggerManager | 判断自动触发、手动触发和禁用条件 |
| RequestScheduler | Debounce、请求合并、过期请求控制 |
| MarkdownContextBuilder | 提取 Prefix、Suffix、标题路径及 Markdown 区域类型 |
| CompletionCache | 内存缓存最近的上下文结果 |
| SuggestionTelemetry | 记录展示、接受、拒绝、超时等元数据 |

### 2.2 Rust 后端模块

| 模块 | 职责 |
|---|---|
| CompletionCommand | 暴露 Tauri 命令，接收请求并返回结果/流 |
| CompletionService | 统一编排超时、取消、模型调用和结果校验 |
| PromptBuilder | 构建 Markdown 自然语言续写 Prompt |
| ProviderRegistry | 按模型配置选择 Provider |
| TextGenerationProvider | 对接已有 AI 服务或外部模型 API |
| OutputProcessor | 清理模型前言、重复内容和无效输出 |
| RequestRegistry | 保存 requestId 与取消句柄的映射 |
| CompletionTelemetry | 记录不含正文的运行指标 |

建议优先复用项目现有的 AI Provider、模型配置、鉴权、网络请求和日志设施，不要建立第二套模型配置系统。

---

## 3. Monaco 接入方案

### 3.1 使用原生 API

通过 `monaco.languages.registerInlineCompletionsProvider` 注册 Markdown Provider。Monaco 官方 API 为 InlineCompletionsProvider 提供 `provideInlineCompletions`、`disposeInlineCompletions`、`handlePartialAccept`、`handleEndOfLifetime` 等生命周期方法，并允许配置 `debounceDelayMs`。

参考：

- https://microsoft.github.io/monaco-editor/typedoc/functions/editor_editor_api.languages.registerInlineCompletionsProvider.html
- https://microsoft.github.io/monaco-editor/typedoc/interfaces/editor_editor_api.languages.InlineCompletionsProvider.html

### 3.2 Provider 职责

Provider 只做以下工作：

1. 判断当前 model 是否为 Markdown 文档。
2. 读取当前 position 和上下文。
3. 从 SuggestionController 获取或请求当前建议。
4. 将结果转换为 Monaco InlineCompletionItem。
5. 将生命周期事件转发给统计模块和缓存模块。

Provider 不应该直接实现模型 HTTP 请求、Prompt 拼接或 Markdown 文本生成。

### 3.3 建议展示

首期使用单条建议：

- `insertText`：模型返回的建议文本。
- `range`：首期优先采用光标处插入，只有确实需要替换当前输入片段时才指定 Range。
- 不创建独立 DOM Overlay。
- 不使用 Decorations/ContentWidget 自行绘制幽灵文本。
- 不在建议展示期间改变真实 model 内容。

### 3.4 Tab 与快捷键冲突

Tab 只在当前存在有效内联建议且编辑器焦点有效时接受建议。无建议时必须保留 Monaco 原来的 Tab、缩进和其他快捷键行为。

若项目已有快捷键管理层，应在该层处理冲突，不要多处重复注册 Tab 监听器。

---

## 4. 触发与请求调度

### 4.1 自动触发时机

建议监听以下事件：

- `onDidChangeModelContent`
- `onDidChangeCursorPosition`
- `onDidChangeModel`
- 编辑器焦点变化
- 选区变化

自动触发建议采用以下流程：

```text
用户输入
  -> 隐藏当前幽灵文本
  -> 递增 requestGeneration
  -> 取消旧请求
  -> 检查 Markdown 区域
  -> 启动 debounce timer
  -> 时间到期后再次校验文档版本和光标位置
  -> 构建上下文
  -> 检查缓存
  -> 发起模型请求
  -> 收到结果后再次校验上下文
  -> 展示建议
```

### 4.2 参数建议

| 参数 | 首期建议值 | 说明 |
|---|---:|---|
| debounceMs | 300ms | 停止输入后触发；最终按模型延迟调优 |
| maxInFlightPerEditor | 1 | 每个编辑器实例最多一个有效请求 |
| requestTimeoutMs | 8～15s | 作为兜底超时，需结合模型部署环境配置 |
| prefixMaxChars | 2,000～4,000 | 光标前局部文本上限，按 Token 预算裁剪 |
| suffixMaxChars | 500～1,500 | 光标后局部文本上限 |
| maxSuggestionChars | 300～800 | 首期建议最大文本长度，最终结合模型输出调优 |
| cacheCapacity | 100 条 | 单会话内存缓存初值 |
| cacheTtl | 30～120s | 短期复用，避免缓存长期陈旧 |

这些是工程初始配置，不是模型性能承诺。应通过 P50/P90、Token 消耗和有效接受率调整。

### 4.3 取消与过期请求

建议采用双层控制：

**前端逻辑取消**

- 每次请求分配 requestId 和递增 generation。
- 文档变化、光标变化、失焦、切换文档时递增 generation。
- 旧请求返回时，发现 generation 不匹配则直接丢弃。

**后端资源取消**

- Rust 使用 `tokio_util::sync::CancellationToken` 管理模型请求取消。
- 通过 RequestRegistry 保存 `requestId -> CancellationToken`。
- 新请求可取消当前编辑器旧请求。
- 前端通过 `cancel_markdown_completion(requestId)` 命令通知 Rust。
- 请求结束、超时或取消后，清理 RequestRegistry。

前端逻辑取消是正确性的最后防线；后端取消用于节省 Token、网络和推理资源。即使部分第三方模型 API 无法真正中止推理，也必须保证其返回结果不会显示。

### 4.4 防止重复触发

- 对相同 editorId、documentId、documentVersion、cursorOffset 和上下文指纹的请求去重。
- 相同请求正在运行时，复用其结果或等待其完成，不重复请求。
- 大段粘贴、撤销/重做、批量编辑期间不自动触发。
- 接受建议后设置短暂抑制窗口，避免立即生成相同建议。

---

## 5. Markdown 上下文构建

### 5.1 上下文目标

模型需要知道：

- 用户正在写什么主题。
- 光标处于哪个章节和哪种 Markdown 结构。
- 光标前已经写了什么。
- 光标后还有什么内容（用于中间插入时的衔接与去重）。
- 文档整体使用什么语言和表达方式。

不需要任何代码符号、类型、函数或仓库信息。

### 5.2 建议的上下文结构

```json
{
  "documentId": "doc-123",
  "documentVersion": 42,
  "cursorOffset": 1280,
  "language": "zh-CN",
  "blockType": "paragraph",
  "headingPath": ["产品设计", "核心交互"],
  "prefix": "光标之前的 Markdown 文本",
  "suffix": "光标之后的 Markdown 文本",
  "localBlock": "当前段落或列表项",
  "stylePreference": "follow_document",
  "maxSuggestionLength": "medium"
}
```

字段说明：

| 字段 | 说明 |
|---|---|
| documentId | 当前文档稳定标识，不以文件名作为唯一标识 |
| documentVersion | Monaco model version，用于请求结果校验 |
| cursorOffset | 文档绝对偏移量，需明确统一 UTF-16 或 UTF-8 语义；建议前端统一使用 Monaco offset，后端只把它作为标识字段 |
| language | 用户配置或轻量检测得到的文档主语言 |
| blockType | paragraph、heading、list、blockquote、table、code、frontmatter 等 |
| headingPath | 当前章节标题路径 |
| prefix / suffix | 光标前后局部 Markdown 文本 |
| localBlock | 当前逻辑块的文本 |
| stylePreference | 文档原风格或用户设置 |
| maxSuggestionLength | 建议长度档位 |

### 5.3 Markdown 区域识别

首期只需要解决建议是否适合出现，以及如何保持 Markdown 格式，不需要构建复杂的全文 AST 服务。

建议识别以下类型：

- 普通段落。
- ATX 标题（`#` 至 `######`）。
- 无序列表和有序列表。
- 引用块（`>`）。
- 表格。
- fenced code block（``` 或 ~~~）。
- 行内代码（反引号包围的片段）。
- YAML Frontmatter。
- HTML 原始块。

**实现策略：**

1. 复用当前 Markdown 解析器能够提供的结构信息。
2. 如果 Marked 渲染链路没有稳定的源位置映射，不要为了每个按键完整解析整篇文档；可用增量扫描或轻量 Markdown 状态识别确定当前块类型。
3. 对 fenced code、行内代码和 Frontmatter，首期直接禁用建议。
4. 段落、列表和引用允许建议，但必须将结构信息传入 Prompt。
5. 表格首期可禁用；后续单独评估单元格建议策略。

不要仅凭当前行是否包含反引号判断代码块状态；必须考虑围栏开始与结束状态以及未闭合围栏。

### 5.4 上下文裁剪策略

建议上下文优先级：

1. 当前段落/列表项/引用块。
2. 光标前相邻一至两个段落。
3. 当前章节标题路径。
4. 光标后必要文本。
5. 文档开头或结尾的少量全局背景（只有在局部上下文不足时启用）。

不要默认把整篇长文发送给模型。可以按 Token 预算动态裁剪，并优先保留完整段落边界，避免从句子中间截断。

---

## 6. Prompt 与模型策略

### 6.1 模型选择原则

本功能是自然语言写作续写，不需要专用代码补全模型。

建议优先使用：

- 中文/英文自然语言能力较强的通用文本生成模型。
- 支持较低首 Token 延迟的模型。
- 支持流式响应的模型（首期可以非流式上线）。
- 支持通过现有模型 Provider 统一调用的本地或云端模型。

不要将“支持 FIM”设为所有模型的必备条件。对于支持自然语言 FIM 的模型，可以在 Provider 内部采用 Prefix/Suffix/Middle 模式；对普通 Chat/Completion 模型，采用明确的续写 Prompt 即可。

### 6.2 Prompt 输入结构

System Prompt 示例：

```text
你是 Markdown 文档写作续写助手。你的任务是根据用户当前文档上下文，生成光标位置之后最自然的一小段续写文本。

规则：
1. 只输出可以直接插入文档的正文，不要解释，不要使用“以下是建议”等前言。
2. 不重复光标前已经存在的文本。
3. 如果光标后还有内容，必须与后文自然衔接，不得重复后文。
4. 保持文档当前使用的语言、术语、人称和表达风格。
5. 保持当前 Markdown 结构。当前为列表时继续列表语义；当前为引用时保持引用语义。
6. 不要擅自新增标题、章节或总结。
7. 不要编造数据、事实、出处或具体结论；上下文不足时返回空内容。
8. 不生成代码、代码块或编程内容。
9. 建议保持简短，优先续写当前句子或段落。
```

User Prompt 示例：

```text
文档语言：简体中文
当前区域：普通段落
当前章节：产品设计 > 核心交互
建议长度：中

光标前内容：
{prefix}

光标后内容：
{suffix}

请只生成光标处应插入的续写文本。
```

### 6.3 模型参数建议

- Temperature：先从 0.3～0.6 之间进行评测，不应固定所有模型相同参数。
- Max output tokens：按短/中/长档位设置上限。
- Stop condition：可限制连续输出过长、重复段落或越界结构。
- Streaming：首期可先等待完整结果；后续如需逐步显示，可使用 Tauri Channel 传递分片。

模型参数应按 Provider 能力配置。不要假设不同模型对 Temperature、Stop、Token 参数的语义完全一致。

### 6.4 Provider 抽象

建议抽象自然语言文本生成 Provider：

```rust
#[async_trait]
pub trait TextGenerationProvider: Send + Sync {
    async fn generate(
        &self,
        request: TextGenerationRequest,
        cancel: CancellationToken,
    ) -> Result<TextGenerationResponse>;
}
```

该接口是逻辑示意，实际类型应复用现有项目的模型请求、错误类型和 Provider 定义。

不建议新增 `CodeFimProvider` 等代码业务抽象。本功能只需要 `TextGenerationProvider` 或复用现有通用文本模型接口。

---

## 7. 输出后处理

模型输出不能直接无条件展示。建议经过以下处理：

1. 去除模型特殊结束标记和明显的角色前缀。
2. 去除“好的”“以下是续写”等非正文前言。
3. 检查是否重复 Prefix 末尾内容。
4. 检查是否与 Suffix 开头重复。
5. 检查是否意外输出代码围栏或明显代码片段；发现后首期直接丢弃。
6. 检查输出是否过长，超过限制时按句子边界截断。
7. 保留正确的中文标点、换行和 Markdown 列表/引用结构。
8. 空字符串、纯解释、重复文本或结构明显错误时不展示建议。

### 7.1 Prefix/Suffix 去重

中间光标场景尤其需要防止模型把已有后文重新生成一遍。

建议先尝试精确重叠检测，再使用有限长度的归一化文本匹配：

- 对 Prefix 尾部与候选开头做最长公共重叠检测。
- 对候选结尾与 Suffix 开头做重叠检测。
- 不应对整段中文做激进的模糊去重，以免误删合法内容。
- 保留空格、换行和 Markdown 结构符号的语义。

### 7.2 Markdown 前缀归属

必须明确由谁添加结构前缀：

- 若 Monaco/编辑器已自动补充列表或引用前缀，模型只生成正文。
- 若当前插入位置需要新建列表项，模型可生成符合约定的列表项内容。
- 绝不能由编辑器和模型同时补充 `-`、`1.` 或 `>`。

建议首期优先采用“编辑器负责结构符号，模型负责自然语言正文”的简单规则。

---

## 8. Tauri 2 IPC 设计

### 8.1 通信方式

- 普通请求/响应：使用 Tauri Command。
- 流式文本片段：若后续启用，使用 Tauri `Channel<T>`。
- 不建议用全局 Event 逐 Token 推送建议文本；Tauri 官方将 Channel 定位为有序、高效的流式传输方式，Event 更适合轻量广播。

参考：

- https://v2.tauri.app/develop/calling-rust/
- https://v2.tauri.app/develop/calling-frontend/

首期建议先采用完整响应 Command，减少流式建议与 Monaco Provider 生命周期之间的复杂度。确认模型和 UI 体验后，再引入 Channel。

### 8.2 命令定义建议

```text
start_markdown_completion(request, channel?) -> CompletionStartResponse
cancel_markdown_completion(request_id) -> void
```

首期非流式可简化为：

```text
complete_markdown_inline(request) -> CompletionResponse
cancel_markdown_completion(request_id) -> void
```

不要同时维护两套不同业务接口；流式启用后在同一个请求模型中扩展输出通道即可。

### 8.3 请求 DTO

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownCompletionRequest {
    pub request_id: String,
    pub editor_id: String,
    pub document_id: String,
    pub document_version: u32,
    pub cursor_offset: u32,
    pub language: String,
    pub block_type: String,
    pub heading_path: Vec<String>,
    pub prefix: String,
    pub suffix: String,
    pub local_block: Option<String>,
    pub style_preference: Option<String>,
    pub max_output_tokens: Option<u32>,
}
```

字段类型和命名以项目既有 DTO 规范为准。`cursor_offset` 仅用于诊断和前后端上下文校验，不应直接在 Rust 端拿 UTF-8 字节索引去切分 JavaScript UTF-16 字符串。

### 8.4 响应 DTO

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownCompletionResponse {
    pub request_id: String,
    pub document_id: String,
    pub document_version: u32,
    pub text: String,
    pub finish_reason: Option<String>,
    pub usage: Option<CompletionUsage>,
}
```

响应不需要包含代码补全专属字段。Monaco `range` 可由前端根据返回文本和当前光标策略决定，避免后端耦合 Monaco API。

---

## 9. 缓存策略

### 9.1 缓存范围

首期仅使用内存缓存，不写入 LanceDB、BM25 或文档持久化数据。

### 9.2 Cache Key

建议由以下内容生成稳定指纹：

```text
hash(
  providerId + modelId + promptVersion +
  normalizedPrefix + normalizedSuffix +
  blockType + headingPath + stylePreference +
  maxSuggestionLength
)
```

不应只用 cursorOffset 作为缓存键，因为同一偏移可能对应不同文档内容或不同模型设置。

### 9.3 缓存失效

- 模型或 Provider 配置变更。
- Prompt 版本变更。
- 写作语言或风格偏好变更。
- 文档上下文指纹变化。
- TTL 到期。
- 用户接受建议后，针对已变化上下文的缓存自然失效。

缓存应限制容量并采用 LRU；原始上下文只保存在进程内存中，不落盘。

---

## 10. Tauri/Rust 后端实现细节

### 10.1 CompletionService 流程

```text
receive request
  -> validate request size and required fields
  -> register requestId + CancellationToken
  -> resolve model/provider config
  -> build prompt
  -> invoke text generation provider
  -> check cancellation and timeout
  -> post-process output
  -> build response
  -> remove request registry entry
  -> return response
```

### 10.2 并发管理

- 每个 editorId 只允许一个当前有效请求。
- 全局模型并发遵循现有 AI 服务的并发限制。
- 本地模型应考虑推理服务的实际并发能力，避免自动建议挤占用户主动对话任务。
- 可以为内联建议设置较低优先级；用户主动对话或显式 AI 操作优先级更高。

### 10.3 超时与重试

- 首次请求超时后不自动连续重试，避免输入过程中扩大请求量。
- 用户再次输入或手动触发时再产生新请求。
- 对可恢复的网络错误可以在 Provider 层按现有策略处理，但内联建议应保持短请求路径。
- 取消错误不作为用户可见错误展示。

### 10.4 错误分类

```text
InvalidRequest
UnsupportedContext
ProviderNotConfigured
AuthenticationFailed
RateLimited
NetworkError
ProviderTimeout
ProviderUnavailable
GenerationFailed
OutputRejected
Cancelled
```

对 UI 只需要区分：无建议、服务暂不可用、配置未完成。详细错误写入本地诊断日志，但不得记录密钥或默认记录文档内容。

---

## 11. 前端状态机

建议使用显式状态，避免散落的布尔变量：

```text
Idle
  ├─ eligible edit -> Debouncing
  ├─ manual trigger -> Requesting
  └─ disabled/ineligible -> Idle

Debouncing
  ├─ new edit -> Debouncing (restart)
  ├─ timeout -> Requesting
  └─ cursor/context invalid -> Idle

Requesting
  ├─ valid response -> Visible
  ├─ new edit/cursor move/blur -> Cancelled -> Idle
  ├─ error/timeout -> Idle
  └─ empty or rejected output -> Idle

Visible
  ├─ Tab -> Accepted -> Idle
  ├─ Esc -> Dismissed -> Idle
  ├─ new edit -> Dismissed -> Debouncing
  ├─ cursor move -> Dismissed -> Idle/Debouncing
  └─ document switch -> Disposed
```

状态必须以 editorId 和 documentId 隔离，避免多个编辑器标签页之间相互覆盖。

---

## 12. 安全、隐私与成本

### 12.1 最小化上下文

- 默认发送当前段落及必要相邻段落，不默认发送整篇文档。
- 可配置最大上下文字符数或 Token 数。
- Frontmatter、代码围栏等禁用区域内容不应作为局部续写目标；除非后续明确论证有必要，否则不发送其内容。

### 12.2 Provider 隔离

- 仅使用用户当前选择的模型 Provider。
- 本地模型配置必须保持本地链路，不得静默 fallback 到云端。
- 云端 Provider 使用已有鉴权配置。
- API Key 不进入前端请求 DTO、日志或埋点。

### 12.3 费用控制

- Debounce。
- 最大输出 Token。
- 上下文长度预算。
- 内存缓存。
- 单编辑器并发限制。
- 用户暂停和自动建议开关。

---

## 13. 观测指标

首期只记录元数据：

- requestId、editorId（匿名或会话级）、providerId、modelId。
- 触发方式（automatic/manual）。
- blockType。
- 请求延迟、生成 Token、返回长度。
- 是否展示、完整接受、部分接受、拒绝、过期或错误。
- 错误类别和取消原因。

默认不记录 prefix、suffix、localBlock 或完整生成文本。

核心指标：

- P50/P90 请求延迟。
- 有效建议展示率。
- 完整/部分接受率。
- 接受后立即删除/撤销比例（可以通过编辑事件窗口估算，注意隐私）。
- 取消率、超时率和失败率。
- 平均每次建议 Token 消耗。

---

## 14. 测试方案

### 14.1 单元测试

- Markdown 区域识别：段落、标题、列表、引用、表格、Frontmatter、代码围栏、行内代码。
- Prefix/Suffix 裁剪和边界处理。
- 中英文混排和 Unicode 字符位置。
- Prefix/Suffix 重叠去重。
- 列表和引用前缀归属。
- Cache Key 稳定性及失效。
- Prompt 版本切换。
- 输出过长、空内容、解释性前言和代码输出过滤。

### 14.2 集成测试

- Monaco Provider 注册与销毁。
- 请求取消后旧结果不显示。
- 文档版本变化后旧结果不显示。
- 光标移动后旧结果不显示。
- 多文档、多编辑器实例隔离。
- Tab 接受后撤销栈正常。
- 无建议时 Tab 原有行为正常。
- 模型超时、断网、鉴权失败时编辑器正常。
- 本地模型和云端模型配置切换。

### 14.3 体验测试样例

至少覆盖：

1. 中文普通段落续写。
2. 英文普通段落续写。
3. 中英文混排与术语。
4. 中文标点和括号。
5. 无序列表连续写作。
6. 有序列表连续写作。
7. 多层引用块。
8. 文档中间插入，光标后有文本。
9. 长文档中间位置续写。
10. 快速输入后停顿。
11. 大段粘贴。
12. 撤销/重做后请求过期。
13. 代码围栏内不触发。
14. Frontmatter 内不触发。

---

## 15. 推荐实施顺序

### 阶段一：编辑器交互闭环

- 注册 Monaco Inline Completion Provider。
- 单条 Ghost Text 展示。
- Tab 接受、Esc 拒绝。
- 输入、移动光标和切换文档时清理建议。
- 不连接真实模型，先用 Mock Provider 验证编辑器生命周期。

### 阶段二：接入 Rust 模型服务

- 定义 MarkdownCompletionRequest/Response。
- 复用现有 AI Provider。
- 构建自然语言续写 Prompt。
- 接入请求去抖、取消、超时、版本校验。
- 增加最小上下文裁剪与输出后处理。

### 阶段三：Markdown 结构与质量优化

- 实现 Markdown 区域识别。
- 支持段落、列表和引用。
- 禁用代码围栏、行内代码、Frontmatter。
- 建立中英文测试集和质量评价。
- 优化缓存、上下文和输出过滤。

### 阶段四：体验增强

- 部分接受。
- 多候选切换。
- 触发延迟、建议长度、语言和风格设置。
- 基础数据统计。
- 评估是否引入 Tauri Channel 流式响应。

---

## 16. 技术决策总结

| 领域 | 推荐方案 | 不采用的方案 |
|---|---|---|
| Ghost Text | Monaco 原生 Inline Completion API | 自己维护 DOM Overlay |
| 模型任务 | 自然语言文本续写 | 代码 FIM / 代码补全模型 |
| 上下文 | Prefix + Suffix + Markdown 块类型 + 标题路径 | 代码符号、LSP、仓库检索 |
| Markdown 识别 | 复用现有 Markdown 解析能力 + 轻量局部状态识别 | 每次输入完整解析长文 |
| 后端 | 复用 Rust AI Provider，增加 Completion Service | 前端直连多个模型供应商 |
| IPC | Tauri Command；流式时使用 Channel | 高频 Token 使用全局 Event |
| 并发 | Debounce + CancellationToken + Request ID | 每次输入都新建不可取消请求 |
| 缓存 | 进程内 LRU + TTL | 持久化原始文档内容作为缓存 |
| 结果处理 | 去重、格式校验、长度控制 | 模型输出不经处理直接显示 |
| 编辑应用 | 用户按 Tab 后单次插入并进入撤销栈 | 模型自动修改真实文档 |

**最终建议：先把它做成可靠、安静、可忽略的 Markdown 写作续写能力。首期不追求复杂的智能体行为，也不需要引入代码相关基础设施。核心竞争力应放在上下文准确性、建议自然度、低延迟和不打扰用户的交互上。**

---

## 17. 参考资料

1. Monaco Editor `registerInlineCompletionsProvider` API：  
   https://microsoft.github.io/monaco-editor/typedoc/functions/editor_editor_api.languages.registerInlineCompletionsProvider.html
2. Monaco Editor `InlineCompletionsProvider` 接口：  
   https://microsoft.github.io/monaco-editor/typedoc/interfaces/editor_editor_api.languages.InlineCompletionsProvider.html
3. Tauri 2 Calling Rust：  
   https://v2.tauri.app/develop/calling-rust/
4. Tauri 2 Calling Frontend：  
   https://v2.tauri.app/develop/calling-frontend/
5. Continue Autocomplete implementation notes（仅参考 debounce、cache、output post-processing 等通用工程思路；其代码语义相关上下文不纳入本项目）：  
   https://docs.continue.dev/ide-extensions/autocomplete/how-it-works

---

## 18. V1.1 落地实现说明

> 状态：**已实现并验证**（P0 + P1，2026-12）  
> 验证基线：`cargo check` 0 error；`cargo test --lib inline_completion` 20/20；`node tests/inline-suggest.test.mjs` 40/40；Monaco 无头冒烟 8/8（胶水链路）+ 3/3（Tab/Esc 键位与无建议回退）。

### 18.1 文件与职责

| 文件 | 职责 |
|---|---|
| `tauri/src-tauri/src/commands/inline_completion.rs` | IPC DTO、`InlineCompletionState`（请求注册表 + 取消令牌 + 遥测）、PromptBuilder、OutputProcessor（去前言/尾部客套、代码围栏丢弃、Prefix/Suffix 重叠去重、列表/引用前缀归属、句边界截断、`<MDGO_SEP>` 多候选切分）、`complete_markdown_inline` / `cancel_markdown_completion` / `markdown_completion_event` / `markdown_completion_stats` 四个命令 |
| `css_js/modules/editor/inline-suggest.js` | 纯逻辑（`MdInlineContext` 区域识别与上下文构建 / `MdInlineCache` LRU+TTL / `MdInlineTelemetry` / `MdInlineCore` 请求流水线）+ 浏览器外观（`MdInlineSuggest`：Monaco Inline Completions 接入、去抖调度、快捷键、Tauri IPC） |
| `main.html` | `createMonacoEditor` 对文档级 Markdown 编辑器自动挂载（嵌入式 `skipCtrlS` 与看板排除）；系统设置「AI 内联建议」区块；`setting.json` 的 `inlineSuggest` 字段持久化与回灌 |
| `tests/inline-suggest.test.mjs` | 纯逻辑回归（区域识别、上下文裁剪、语言、缓存、请求流水线、统计、设置 API） |

### 18.2 与本文档 §8 契约的差异（已固化）

1. 响应在 §8.4 的 `text` 之外增加 `candidates: string[]`（多候选切换需要）；`text` 仍为首选候选，保持向后兼容。
2. 新增 `markdown_completion_event`（前端埋点上报）与 `markdown_completion_stats`（聚合快照）两个命令。
3. Tauri 参数包装方式：`invoke('complete_markdown_inline', { request })`、`invoke('markdown_completion_event', { event })`（与仓库 `schedule_add({ dirPath, input })` 惯例一致）。
4. 错误统一为 `Err("CATEGORY|消息")`，CATEGORY ∈ `INVALID | LLM_NOT_CONFIGURED | TIMEOUT | CANCELLED | LLM_CALL | INTERNAL`；前端按类别降级，不弹阻断式错误。
5. 模型调用走 `core/loop` 的 `LlmAdapter::complete`（单次尝试）按协议选择 `OpenAiAdapter` / `AnthropicAdapter`，符合 §10.3「内联建议不自动重试」。

### 18.3 前端关键设计取舍

- **调度权单一化**：去抖、自动触发、手动触发全部由本模块的 TriggerManager 决策；Monaco 自身的逐键自动触发在 provider 入口直接忽略（`schedulerFired` / `manualArmed` 放行标记），避免每键请求风暴与「自动触发关闭仍被劫持」。
- **建议级事件去重**：每次展示分配 `shownSeq`，接受/拒绝/过期三选一结算（`endSuggestion`），Tab 接受（内容变更匹配）与 `handleEndOfLifetime` 互为兜底，不重复计数。
- **响应三重校验**：`requestId` + `documentVersion`（Core 层）+ 展示前的 `model.getVersionId()` / 光标偏移复查（外观层）；任一不符即丢弃并记 `expired`。
- **上下文预算**：prefix 3000 字符、suffix 1200 字符，按行边界裁剪（不从句中断开）；frontmatter / 围栏代码 / 行内代码 / 表格 / 标题行 / HTML 块 / 空文档不触发；kanban 文档不挂载。
- **展示计数口径**：`shown` 只在通过二次校验真正展示时记录（本地与后端同一口径），过期结果不会抬高展示率。
- **多候选**：一次请求 `candidateCount=3`（Rust 端 clamp 1..=3 并按 `<MDGO_SEP>` 切分），Monaco 原生 `showNext/showPrevious` 切换。

### 18.4 快捷键（平台化）

| 键 | 行为（均带 `inlineSuggestionVisible` 前置条件，无建议时保持原生行为） |
|---|---|
| `Tab` | 接受全部建议（单次编辑事务，可一次撤销，光标落在插入文本末尾） |
| `Esc` | 忽略建议（记 `suggestion_rejected / escape`） |
| `Ctrl + →`（macOS `⌘ + →`） | 逐词接受（`acceptNextWord`） |
| `Ctrl + Shift + →`（macOS `⌘ + Shift + →`） | 逐行接受（`acceptNextLine`） |
| `Alt + ]` / `Alt + [`（macOS `Option`） | 下一个 / 上一个候选 |
| `Alt + \`（macOS `Option + \`） | 手动触发（自动触发关闭时仍可用） |

> 提示文案由 `MdInlineSuggest.getShortcutHints()` 按平台生成（macOS 显示 `⌘` / `Option`，
> Windows·Linux 显示 `Ctrl` / `Alt`），设置页帮助浮层与本文档保持一致。macOS 的
> `Option + →` 是系统级按词移动，因此部分接受统一使用 `CtrlCmd`（macOS = ⌘）。

### 18.5 设置项（持久化于 `setting.json` 的 `inlineSuggest`）

`enabled`（启用）、`autoTrigger`（自动触发）、`debounceMs`（200/300/500/800）、`length`（short/medium/long）、`language`（auto/zh/en）、`style`（follow_document/concise/formal/natural）；「临时暂停」为本次会话状态，不落盘。

### 18.6 已知边界与后续（P2 及以后）

- 首期非流式（一次性返回），未启用 Tauri Channel 分片；后续可在同一请求模型内扩展。
- 统计为进程内会话级聚合（含 p50/p90 延迟、接受/拒绝/过期/错误计数），不落盘、不含正文。
- 手动触发快捷键固定为 `Alt+\`；未做快捷键自定义 UI。
- 未实现：知识库上下文检索、文档级写作偏好、有用/无用反馈、个性化偏好（P2 范围）。
- 预览→编辑器方向无内联建议入口（仅编辑区触发，符合产品范围）。

### 18.7 UI 与统计入库增强（V1.1 交互完善）

**设置面板**
- 开关类设置（启用 / 自动触发 / 临时暂停）改为蓝色开关按钮，复用 VPN 视图样式
  `.vpn-switch.vpn-switch-sm`（开启态取 `--color-primary`），右侧文字说明当前状态；
- 「AI 内联建议」帮助浮层改为**分段多行**（独立 tippy 主题 `mdgo-inline-help` +
  `white-space: pre-line`），固定按「用途 / 快捷键 / 不触发区域 / 隐私 / 统计」分段；
- 快捷键提示平台化：`MdInlineSuggest.getShortcutHints()` 按平台输出
  （macOS：`⌘` / `Option`；Windows·Linux：`Ctrl` / `Alt`）。部分接受改为
  `Ctrl/⌘ + →`（逐词）与 `Ctrl/⌘ + Shift + →`（逐行）——macOS 的 `Option+→` 是系统级
  "按词移动"，不宜占用；候选切换与手动触发保留 `Alt/Option`。

**统计入库（按知识库目录持久化）**
- 新表 `inline_suggest_events`（`{dir}/.mdgo/mdgo.db`，`services/inline_suggest.rs`）：
  `ts / day / kind / latency_ms / text_length / accepted_length / full_or_partial / reason / error_category`，
  只存元数据、不存正文；`day` 由前端按本地日历提供，后端仅做形状校验（与 usage 统计同策略）。
- `markdown_completion_event` 在事件携带 `dirPath` 时同步写入该表（失败只告警，绝不影响编辑）；
  前端 `MdInlineSuggest.setDirPath()` 由 `main.html::setCurrentRootPath` 注入当前知识库目录。
- 新命令 `inline_suggest_stats(dirPath)`：聚合总量、接受率、P50/P90/平均时延，
  以及最近 60 天按日序列（升序），供大屏图表使用。

**知识库大屏面板（UI 设计）**
- 位置：知识库视图「技能执行统计」卡片下方，与索引状态解耦、始终展示。
- 视觉结构（三栏 + 趋势）：左侧**接受率环**（`conic-gradient` 环形，中心显示百分比）；
  中部上方 **6 项 KPI**（展示 / 完整接受 / 部分接受 / 忽略 / 过期 / P50-P90），
  下方**构成条**（完整接受 / 部分接受 / 忽略 / 过期 / 错误 五色分段 + 图例与计数）；
  右侧**近 7 天趋势**（ECharts 双折线：展示 / 接受），与「AI 使用统计」保持同一视觉语言。
- 空态：无数据时隐藏图表区，提示"在 Markdown 编辑区使用内联建议后自动统计（仅记录元数据）"。
- 响应式：宽度 ≤900px 时环与 KPI 同排，构成条与趋势整行堆叠。
- 生命周期：随知识库面板刷新并行拉取；ECharts 实例纳入 `kbCharts` 池，统一 resize / dispose。

### 18.8 Monaco 生命周期契约（排查记录）

本仓捆绑的 Monaco 版本与新版 API 存在差异，实现时必须按**实际版本**验证：

1. **`freeInlineCompletions` 为必需方法**：`InlineCompletionList.removeRef()` 会**无条件**调用
   `provider.freeInlineCompletions(completions)`。缺少该方法会抛
   `this.provider.freeInlineCompletions is not a function`，并中断
   `triggerExplicitly`（自动/手动触发均走此路径，表现为"按了没反应"）。
   实现要求：按"当前结果身份"（`state.currentCompletions`）处理，旧结果被释放时
   不得清掉正在展示的新建议状态；仅在结果仍处于展示态时兜底结算一次 `expired`。
2. **该版本没有 `handleEndOfLifetime`**：建议结束的兜底结算由
   `freeInlineCompletions` 承担；接受（Tab）与拒绝（Esc / 继续输入）仍由
   内容变更匹配与快捷键路径结算（`endSuggestion` 保证同一建议只结算一次）。
3. **`triggerExplicitly` 会复用缓存**：若上下文（位置 + 版本）未变且已有结果，
   Monaco 不会重新请求。因此手动触发在"建议可见"时先收起再触发；若上下文未变，
   前端语义缓存（`MdInlineCore`）命中后直接再展示，不重复消耗模型 token。
4. **`KeyCode` 枚举名**：为 `Backslash`(93) / `BracketLeft`(92) / `BracketRight`(94)，
   不存在旧版 `US_BACKSLASH` 等；绑定前需做兼容解析，否则 `Alt | undefined`
   会退化为"Alt 单键"绑定（快捷键静默失效，详见 §18.4）。
5. **回归验证方式**：无头 Monaco 中注册 `window.onerror` / `unhandledrejection` 捕获，
   覆盖"建议展示后重复触发 / setValue 换值 / 快速连续输入"等 dispose 路径，
   断言 0 未捕获异常且遥测只结算一次。
6. **取消类未处理拒绝的收纳**：`InlineCompletionsController` 的 accessibility-signal autorun
   用 `timeout(50, cancelOnDispose(store))` 等待无障碍提示；建议在窗口内被快速替换时，
   `DisposableStore.clear()` 会 cancel 内部 token，`timeout` 以
   `CancellationError('Canceled')` 拒绝且 Monaco 未 catch → 控制台出现
   `Uncaught (in promise) Canceled`。本模块在注册 provider 时安装一次性
   `unhandledrejection` 兜底：**仅**对 name/message 为 `Canceled` 的拒绝调用
   `preventDefault()`（属正常取消，不是故障）；其余未处理拒绝保持原样上报，不掩盖真实问题。

