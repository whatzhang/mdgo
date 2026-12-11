# 流水线基线语料（入口 → 切分）

用于量化"流水线入口到 trunk 切分"这一段的质量，与检索评测集（queries/expected）**用途不同**：

- 本目录只跑 **document → chunk**（不建索引、不做 embedding），指标见 `benchmark --audit-chunks`；
- 检索质量仍用 `queries*.jsonl` + `expected*.jsonl` 评测。

## 文件与验证点

| 文件 | 验证点 |
|---|---|
| `01-笔记-多级标题与列表.md` | frontmatter title/tags、H1–H4、嵌套列表、代码块、引用、表格 |
| `02-长章节-单节超长.md` | 单节超预算 → 必须切分（无标题边界时的兜底） |
| `03-表格-宽表与多行.md` | 22 行宽表 → 按行分组，每片重复表头 |
| `04-代码-函数与常量.rs` | 代码符号提取（函数/常量/结构体）、代码块完整性 |
| `05-网页-列表与摘要.html` | HTML 清洗、标题/列表/表格转可检索文本 |
| `06-中英混合-Spring配置.md` | 中英混排、大小写、YAML 代码块 |
| `07-短笔记-只有标题.md` | 极短块是否保留 |
| `08-空白文档.md` | 空内容必须在入口被拒绝并记账（不得产生空块） |
| `09-重复段落-去重观察.md` | 近重复段落的切分与聚簇 |

## 运行

```text
cd tauri/src-tauri
cargo build --bin benchmark --features bench
.\target\debug\benchmark.exe --kb ..\..\retrieval_eval\pipeline_corpus ^
  --audit-chunks --json ..\..\retrieval_eval\pipeline_corpus\audit.json
```

输出指标：文件扫描/入库/跳过、chunk 数、token mean/p50/p95/max、空块数、
无 embedding_text 数、截断/重切、字符覆盖率、chunk 类型直方图、跳过原因。

## 门槛（建议）

| 指标 | 门槛 |
|---|---|
| 空块 | 0 |
| 截断 / 重切 | 0（健康语料） |
| token p95 | ≤ 目标块大小（448） |
| 字符覆盖率 | 0.9 ~ 1.15（overlap 导致略 >1） |
| 跳过 | 仅空白/损坏样本，且原因可见 |

> 口径说明：HTML 的覆盖率以"清洗后正文"为分母才准确；当前报表用原始文件字符数，
> 因此 HTML 样本覆盖率偏低属**报表口径问题**，不是切分缺陷。
