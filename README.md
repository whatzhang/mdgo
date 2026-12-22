<div align="center">
<img src="tauri/src-tauri/icons/icon.png" width="96" alt="mdgo 应用图标" />

**一个文件夹，一座会思考的本地知识库。**

<img src="css_js/snipaste.png" alt="mdgo 预览" width="90%" />
</div>

---

## mdgo 是什么

mdgo 是一款基于 **Tauri 2** 构建的本地优先桌面应用，采用 **HTML + Rust** 技术栈。

只需选择一个普通文件夹，即可将 Markdown、PDF、思维导图、大纲笔记等资料转化为可搜索、可问答、可创作的智能知识库。

内置 AI Agent，将知识检索、文档创作、文件管理、邮件、日程与自动化任务融为一体，让知识从存储走向理解与应用。

**无需注册账号，无需迁移文件，也无需绑定特定云服务。**

原始文件始终保留在本地目录，索引、会话与记忆默认存储在本机。模型和外部服务均由你自主选择。

## 快速开始

1. 下载使用[GitHub Releases](https://github.com/whatzhang/mdgo/releases) 
2. 直接访问（仅支持简单功能）：[https://whatzhang.github.io/mdgo/](https://whatzhang.github.io/mdgo/)
3. 直接本地浏览器打开  
   - `index.html` → 依赖本地 js/css 文件
   - `index_cdn.html` → 依赖网络 CDN
4. 本地打包 
    - Linux/macOS: `tauri/build.sh build`  
    - Windows: `tauri/build.bat build`

## 核心特性

### 01. 本地优先的智能知识库

- 直接接入现有文件夹，无需改变原有文件组织方式。
- 支持 Markdown、PDF、思维导图、大纲笔记、EPUB、HTML、代码及纯文本等格式。
- 自动监听文件变化，支持全量与增量索引。
- 提供全局搜索、反向链接、文档图谱和文件时间线。
- 支持将 GitHub Stars、书签、邮件及附件纳入知识库。

### 02. 高精度混合检索与 RAG

- **混合检索**：BM25 全文检索与向量语义检索相结合。
- **结果融合**：通过 RRF 融合多路召回结果，并使用 Cross-Encoder 精排。
- **本地推理**：基于 ONNX Runtime 运行 Embedding 与 Reranker。
- **来源追溯**：回答关联原始文档与内容位置，让知识有据可查。

### 03. 能够执行任务的 AI Agent

- 兼容 OpenAI / Anthropic API 协议，支持云端模型及 Ollama、LM Studio 等本地模型。
- 内置知识库检索、文件读写、Git、邮件等工具。
- 支持 Skills、MCP、Prompt 模板、长期记忆与子代理。
- 支持工具权限控制、写操作审批及定时 Agent 任务。
- 深度集成编辑器，支持 AI 内联建议、文档问答与智能内容生成。

### 04. 一体化知识创作与表达

- Markdown 编辑器，支持即时预览、目录、大纲与 AI 辅助写作。
- 支持 Mermaid、Excalidraw、自由画布、思维导图、OPML、看板及 draw.io预览。
- 内置 PDF、Office、PPTX、EPUB、图片、视频等文件阅读能力。
- 支持文档结构化整理、总结与内容分析。

### 05. 连接外部知识与工作流

- **邮件管理**：支持 IMAP / SMTP，邮件搜索、附件管理及 AI 辅助处理。
- **知识沉淀**：将邮件整理为 Markdown 文档，并保留原始邮件关联。
- **收藏管理**：接入浏览器书签与 GitHub Stars，统一管理和检索。
- **云盘同步**：支持 WebDAV、Google Drive，提供单向镜像同步。
- **效率工具**：日历、定时任务、Git、番茄钟、系统监控及资源分析。

## 技术栈

| 层次 | 技术 |
|---|---|
| 桌面应用 | Tauri 2、Rust 2024、原生 HTML / CSS / JavaScript |
| 本地数据库 | SQLite |
| 向量检索 | LanceDB |
| 全文检索 | Tantivy、BM25、Jieba |
| 检索增强 | RRF、Cross-Encoder |
| 本地推理 | ONNX Runtime、DirectML |
| AI Agent | 自研 Agent Loop、Skills、MCP、子代理 |
| 文档解析 | Comrak、pdf-inspector、anydoc 等 |
| 网络与同步 | Tokio、reqwest、WebDAV、Google Drive |
  
## 设计原则

| 原则 | 说明 |
|---|---|
| 本地优先 | 文档、索引、会话与记忆默认保存在本机。 |
| 文件开放 | 不锁定专有格式，不改变原始文档目录结构。 |
| 模型自由 | 支持云端 API 与本地模型，不强制绑定特定供应商。 |
| 数据自主 | 只有使用云端模型、云盘同步或邮件服务时，相关数据才会发送至对应服务。 |
| 可控同步 | 云盘采用单向镜像，不提供多端双向合并；同步由用户手动触发。 |
| 安全可控 | Agent 工具调用支持权限策略与写操作审批。 |
