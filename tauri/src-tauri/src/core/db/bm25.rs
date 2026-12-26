use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    BooleanQuery, BoostQuery, Occur, Query, QueryParser, TermQuery,
};
use tantivy::schema::*;
use tantivy::tokenizer::{
    LowerCaser, RemoveLongFilter, TextAnalyzer, Token, TokenStream, Tokenizer,
};
use tantivy::{
    doc, Index, IndexReader, IndexWriter, ReloadPolicy, Searcher, TantivyDocument, Term,
};

use super::lance::{DocumentChunk, SearchHit};

/// Jieba 中文分词器（替换简单 Bigram 2-gram）。
///
/// 使用 jieba-rs 进行真正的词法切分，"机器学习" → ["机器", "学习"] 而非 ["机器", "器学", "学习"]。
/// 英文/数字保持原有按字母数字 token 的处理。
/// Jieba 实例通过 OnceLock 全局缓存，首次使用时加载词典（约 1-2 秒）。
/// 按 2026-12-14 内存评审决策（D2）：**不再启动时预热**，首次 BM25 检索/索引时惰性加载。
#[derive(Clone)]
struct JiebaTokenizer;

/// 全局 Jieba 实例（词典加载成本高，仅初始化一次）
static JIEBA: std::sync::OnceLock<jieba_rs::Jieba> = std::sync::OnceLock::new();

struct JiebaTokenStream {
    tokens: Vec<(String, usize, usize)>, // (text, offset_from, offset_to)
    pos: usize,
    current_token: Token,
}

impl Tokenizer for JiebaTokenizer {
    type TokenStream<'a> = JiebaTokenStream;

    fn token_stream<'a>(&mut self, text: &'a str) -> JiebaTokenStream {
        let jieba = JIEBA.get_or_init(|| {
            log::info!("[bm25] 初始化 Jieba 中文分词...");
            jieba_rs::Jieba::new()
        });
        JiebaTokenStream {
            tokens: segment_text(text, jieba),
            pos: 0,
            current_token: Token::default(),
        }
    }
}

/// 对文本做 Jieba 中文分词 + 英文数字 token 化，返回 (text, byte_offset_from, byte_offset_to)。
///
/// # 复杂度（P0 性能修复，2026-12-11）
///
/// 旧实现用 `chars: Vec<char>` + `char_offset_to_byte(text, i)`（内部
/// `text.char_indices().nth(i)`）为每个 token 求字节偏移 —— 每个 token 都从文本
/// 开头扫描一遍，整函数退化为 **O(T×N)**（T=token 数，N=字符数）。实测 4KB 文本
/// 2.43ms、30KB 文本 168ms（吞吐随文本变长崩塌），而 BM25 是全量索引每 chunk
/// 必走的热路径。
///
/// 现实现只遍历一遍 `char_indices()`：字节偏移由迭代器直接给出，CJK 段与
/// ASCII 段取的都是 `&text[start..end]` 切片（不再额外 `Vec<char>`/`String` 拷贝），
/// 整体为 **O(N)**，且 token 文本与偏移语义与旧实现逐字节一致。
fn segment_text(text: &str, jieba: &jieba_rs::Jieba) -> Vec<(String, usize, usize)> {
    let mut results = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((b, c)) = iter.next() {
        // CJK 段：收集连续 CJK 字符，用 Jieba 分词
        if is_cjk(c) {
            let start = b;
            let mut end = b + c.len_utf8();
            while let Some(&(nb, nc)) = iter.peek() {
                if is_cjk(nc) {
                    end = nb + nc.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            let cjk_text = &text[start..end];
            // hmm=true 开启隐马尔可夫未知词识别：词典未收录的新词（人名、技术术语等）
            // 通过 Viterbi 动态规划切出，提升 BM25 对新词的召回；已收录词典词的切分不受影响
            for token in jieba.cut(cjk_text, true) {
                let word = token.word;
                // 跳过空白分词结果
                if word.trim().is_empty() {
                    continue;
                }
                // jieba 的 byte_start/byte_end 相对 cjk_text，叠加段起始字节即原文偏移
                results.push((
                    word.to_string(),
                    start + token.byte_start,
                    start + token.byte_end,
                ));
            }
            continue;
        }
        // 英文/数字：收集连续的字母数字
        if c.is_alphanumeric() {
            let start = b;
            let mut end = b + c.len_utf8();
            while let Some(&(nb, nc)) = iter.peek() {
                if nc.is_alphanumeric() {
                    end = nb + nc.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            // Phase 2a：折叠全角字母数字 → 半角（IME 真实场景：输入 `ＡＩ` 须命中 `AI`）。
            // ⚠ 只折叠 FF10-FF19/FF21-FF3A/FF41-FF5A，**不做 NFKC**——
            // NFKC 会把 ²→2、①→1、ﬁ→fi 等一并改写，对技术 Identifier/数学符号有害
            // （评估文档 §Phase 2 修订）。中文标点 `：（）` 不在折叠范围且本就被跳过。
            results.push((fold_fullwidth_alnum(&text[start..end]), start, end));
            continue;
        }
        // 标点/空白：跳过
    }
    results
}

/// 把单个全角 ASCII 字符折叠为半角（非全角字符原样返回）。
///
/// 覆盖 FF10-FF19 数字、FF21-FF3A 大写、FF41-FF5A 小写，偏移固定 `0xFEE0`。
/// **只做定向折叠，不做 NFKC**（避免 ²→2、①→1、ﬁ→fi 破坏技术标识符）。
fn fold_fullwidth_char(c: char) -> char {
    let u = c as u32;
    match u {
        0xFF10..=0xFF19 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A => {
            char::from_u32(u - 0xFEE0).unwrap_or(c)
        }
        _ => c,
    }
}

/// 把整串中的全角 ASCII 折叠为半角（`segment_text` 路径用）。
///
/// 偏移量为固定的 `0xFEE0`（全角区段与对应 ASCII 区段的差值）。
/// 非全角字符原样返回；无全角时走快速路径直接返回借用值。
///
/// **只做定向折叠，不做 NFKC**：NFKC 的兼容分解会改写上标/带圈数字/连字，
/// 对技术文档的标识符与数学符号是破坏性的（评估文档 Phase 2 修订结论）。
fn fold_fullwidth_alnum(s: &str) -> String {
    // 快速路径：不含全角 ASCII 时零开销返回
    if !s.chars().any(|c| {
        let u = c as u32;
        (0xFF10..=0xFF19).contains(&u)
            || (0xFF21..=0xFF3A).contains(&u)
            || (0xFF41..=0xFF5A).contains(&u)
    }) {
        return s.to_string();
    }
    s.chars().map(fold_fullwidth_char).collect()
}

/// 快速判断 CJK 字符
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF   // CJK Unified Ideographs
        | 0x3400..=0x4DBF   // CJK Unified Ideographs Extension A
        | 0x3040..=0x309F   // Hiragana
        | 0x30A0..=0x30FF   // Katakana
        | 0xAC00..=0xD7AF   // Hangul Syllables
    )
}

impl JiebaTokenStream {
    fn fill_current_token(&mut self) {
        if let Some((text, offset_from, offset_to)) = self.tokens.get(self.pos) {
            self.current_token = Token {
                offset_from: *offset_from,
                offset_to: *offset_to,
                position: self.pos,
                text: text.clone(),
                ..Default::default()
            };
        }
    }
}

impl TokenStream for JiebaTokenStream {
    fn advance(&mut self) -> bool {
        if self.pos >= self.tokens.len() {
            return false;
        }
        self.fill_current_token();
        self.pos += 1;
        true
    }

    fn token(&self) -> &Token {
        &self.current_token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current_token
    }
}

/// 构建中文 + 英文混合的文本分词器（Jieba 分词 + 小写化 + 长词过滤）
///
/// ⚠ 长度上限单位是 **UTF-8 字节**（tantivy `RemoveLongFilter` 语义，
/// `remove_long.rs:28` "limit in bytes of the UTF-8 representation"），
/// 不是字符数——40 字节约等于 13 个汉字。查询端 `analyze_for_field`
/// 必须用同一常量，否则索引端丢弃的超长 token 查询端仍会去查（必然 miss）。
const JIEBA_MAX_TOKEN_BYTES: usize = 40;
const IDENT_MAX_TOKEN_BYTES: usize = 120;

fn chinese_text_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(JiebaTokenizer)
        .filter(RemoveLongFilter::limit(JIEBA_MAX_TOKEN_BYTES))
        .filter(LowerCaser)
        .build()
}

/// 标识符分词器：把 `字母/数字/_` 连续段视为一个 token。
///
/// 用于 `symbol_name` 字段（Field BM25 升级）：
/// - `lru_cache` → 单个 token，而非 jieba 切出的 ["lru", "cache"]
/// - `parseJSON` → 单个 token（经 LowerCaser 后为 `parsejson`），
///   代码问答"parseJSON 在哪里定义"可直接命中
#[derive(Clone)]
struct IdentifierTokenizer;

struct IdentifierTokenStream {
    tokens: Vec<(String, usize, usize)>, // (text, offset_from, offset_to)
    pos: usize,
    current_token: Token,
}

impl Tokenizer for IdentifierTokenizer {
    type TokenStream<'a> = IdentifierTokenStream;

    fn token_stream<'a>(&mut self, text: &'a str) -> IdentifierTokenStream {
        IdentifierTokenStream {
            tokens: segment_identifiers(text),
            pos: 0,
            current_token: Token::default(),
        }
    }
}

/// 将文本按 `字母/数字/_` 连续段切分为标识符 token。
///
/// CJK 表意文字（汉字等）属于 `is_alphanumeric()` 但**语义上每个字是独立词元**：
/// 若与 ASCII 拼进同一 token（如 `文档介绍`），BM25 单字查询"介绍"将无法命中。
/// 因此 CJK 字符各自成为独立单字 token，ASCII 标识符仍保持整体（C2）。
fn segment_identifiers(text: &str) -> Vec<(String, usize, usize)> {
    let mut tokens = Vec::new();
    let mut current: Option<(String, usize)> = None; // (token 文本, 起始字节)
    for (i, c) in text.char_indices() {
        // Phase 2a：先折叠全角字母数字，再判 ASCII —— 与 segment_text 行为一致。
        // 否则全角目录/文件名（如 `ＡＩ/notes.md`）进 file_path 后，
        // 半角查询 `AI` 匹配不到，而 title/text 字段却能命中 → 同文档字段间行为不一致。
        let fc = fold_fullwidth_char(c);
        if fc.is_ascii_alphanumeric() || fc == '_' {
            match &mut current {
                Some((s, _)) => s.push(fc),
                None => current = Some((fc.to_string(), i)),
            }
        } else {
            // 分隔符（含中文标点、/、. 等）：结束当前 ASCII token
            if let Some((s, start)) = current.take() {
                tokens.push((s, start, i));
            }
            // CJK 等非 ASCII 字母：独立单字 token，保证单字/双字查询可命中
            if fc.is_alphabetic() {
                // 偏移仍指向原文位置（含全角原字节宽度），供高亮回溯原文
                tokens.push((fc.to_string(), i, i + c.len_utf8()));
            }
        }
    }
    if let Some((s, start)) = current.take() {
        tokens.push((s, start, text.len()));
    }
    tokens
}

impl IdentifierTokenStream {
    fn fill_current_token(&mut self) {
        if let Some((text, offset_from, offset_to)) = self.tokens.get(self.pos) {
            self.current_token = Token {
                offset_from: *offset_from,
                offset_to: *offset_to,
                position: self.pos,
                text: text.clone(),
                ..Default::default()
            };
        }
    }
}

impl TokenStream for IdentifierTokenStream {
    fn advance(&mut self) -> bool {
        if self.pos >= self.tokens.len() {
            return false;
        }
        self.fill_current_token();
        self.pos += 1;
        true
    }

    fn token(&self) -> &Token {
        &self.current_token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current_token
    }
}

/// 构建标识符分词器（小写化，便于大小写不敏感匹配）
fn identifier_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(IdentifierTokenizer)
        .filter(RemoveLongFilter::limit(IDENT_MAX_TOKEN_BYTES))
        .filter(LowerCaser)
        .build()
}

// ─── 字段级 Analyzer 契约（Phase 1A）───
//
// 问题：`build_msm_query` 旧实现用 `Term::from_field_text(field, term)` 直接构造
// 原始 term，**绕过字段 analyzer**；而 `term` 来自 `segment_query_terms`（始终走
// jieba 路径）。于是 `symbol_name`/`file_path`（identifier 分词）收到的是 jieba
// 切分结果——查询 `lru_cache` 被拆成 `lru`/`cache`，永远匹配不到索引里的 `lru_cache`。
//
// 修复原则（方案 §2.2）：**查询端对某字段生成 term 时，必须遵循该字段索引时的
// analyzer 规则**——不是让所有字段共用一个 analyzer，而是按字段类别分派。

/// 字段分词类别（决定用哪套规则）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FieldKind {
    /// `text` / `title` / `heading` / `tags`：jieba 中文分词
    Jieba,
    /// `symbol_name` / `file_path`：标识符分词（`字母/数字/_` 连续段整体）
    Identifier,
}

/// 字段 boost 与分词类别的唯一定义点（Phase 1C-b 修复的漂移 bug）。
///
/// 旧实现把这 6 个字段的 boost 散落在 **4 处**独立硬编码：
/// `build_query_parser` / `build_msm_query` / IdentClause / `build_loose_or_query`。
/// 改一个权重必须同步改 4 处，漏一处即产生**行为漂移**——
/// 例如 QueryParser 路径（单词查询）与 msm 路径（多词查询）对同一字段
/// 使用不同 boost，导致两种查询路径排序不一致且难以察觉。
///
/// 现收敛到本常量，4 处统一读取。**Boost A/B 实验只改这里**。
///
/// ⚠ **数组顺序即字段分组索引**：`build_msm_query` 的
/// `core_range = 0..3`（text/title/heading）与 `meta_range = 3..6`
/// （tags/symbol_name/file_path）依赖本数组顺序，调整顺序必须同步改 range。
const FIELD_BOOSTS: [(&str, f32, FieldKind); 6] = [
    // ── 核心组（索引 0..3）：正文语义，决定 msm 配额 ──
    ("text", 1.0, FieldKind::Jieba),
    ("title", 3.0, FieldKind::Jieba),
    ("heading", 2.5, FieldKind::Jieba),
    // ── 元数据组（索引 3..6）：辅助信号，独立 msm ──
    ("tags", 2.0, FieldKind::Jieba),
    ("symbol_name", 2.0, FieldKind::Identifier),
    ("file_path", 1.0, FieldKind::Identifier),
];

// ── Boost A/B 实验记录（2026-12-10，已回退）──
//
// 评估文档 §3.4 提出的实验起点值曾实测为**净退化**，按"无收益不保留"纪律回退：
//
// | 字段 | 实验值 | 原值 | 结果 |
// |---|---|---|---|
// | title | 4.0 | 3.0 | 技术 Recall@10 −0.8pp、MRR −1.3pp、NDCG −1.1pp；通用 MRR −1.7pp |
// | heading | 3.0 | 2.5 | 同上（同批变更，无法单独归因） |
// | tags | 2.5 | 2.0 | |
// | symbol_name | 3.0 | 2.0 | |
// | file_path | 1.5 | 1.0 | |
//
// 两套语料（技术/通用）指标**一致退化**，Zero-hit 与 Strict-hit 持平
// → 提升 title/符号权重并未改善排序，反而让高权重字段的噪声压过正文信号。
// 结论：**当前 boost 分布已接近最优，不再凭经验调参**；
// 若未来要重开，须先有更大语料（Phase 3 扩充）避免过拟合本基准。

/// 查询类型（Phase 1B）——**与 `RetrievalIntent` 正交，不可互相替代**。
///
/// - `RetrievalIntent`（`search::query_plan`）说的是"用户想查什么"：Code/Document/Outline/General
/// - `QueryType` 说的是"查询长什么样"，决定 **msm 匹配策略**：
///
/// | QueryType | 示例 | msm 策略 |
/// |---|---|---|
/// | Keyword | `缓存雪崩` | 保持 `ceil(n×0.6)`——**护栏组（keyword/navigation/tag）全在此类，不动** |
/// | NaturalLanguage | `如何做好时间管理有什么实用的技巧` | 动态表（词数越多比例越低）← 本批次唯一行为改动 |
/// | Identifier | `SCHEMA_VERSION 常量在哪` | `ceil(n×0.5)` 略放宽（整体匹配由 IdentClause 负责） |
/// | Phrase | `"机器学习模型训练"` | 暂按 Keyword（严格）；短语加权属 1D |
///
/// 同一 Intent 可对应多种 QueryType，反之亦然（`Redis` = Keyword+General；
/// `Redis 缓存击穿如何解决` = NaturalLanguage+Document）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QueryType {
    Keyword,
    NaturalLanguage,
    Identifier,
    Phrase,
}

/// 分类查询类型（纯规则，不引入 LLM）。
///
/// `term_count` 传**存活 term 数**（`build_msm_query` 剔除死 term 之后），
/// 保证 msm 分母与分类依据一致。
fn classify_query_type(raw_query: &str, term_count: usize) -> QueryType {
    // 显式短语（ASCII 双引号）——1D 才做短语加权，此处按严格处理
    if raw_query.contains('"') {
        return QueryType::Phrase;
    }
    // 标识符特征：含下划线的 ASCII 串，或 camelCase（大写后接小写）
    if has_identifier_pattern(raw_query) {
        return QueryType::Identifier;
    }
    // 词数是区分自然语言与关键词的主信号——`segment_query_terms` 已滤掉虚词，
    // 无法再从 terms 检测"的/了/如何"类虚词，只能用长度（≥4 词视为自然语言）
    if term_count >= 4 {
        QueryType::NaturalLanguage
    } else {
        QueryType::Keyword
    }
}

/// 检测 ASCII 标识符形态：含 `_`，或 camelCase（如 `parseJSONResponse`）。
fn has_identifier_pattern(query: &str) -> bool {
    let has_underscore = query.contains('_');
    // camelCase：小写字母后紧跟大写字母
    let bytes = query.as_bytes();
    let has_camel = bytes.windows(2).any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase());
    has_underscore || has_camel
}

/// 动态 MSM：按查询类型与存活词数给出最低命中数。
///
/// # 为什么需要它（strict-hit 基线）
///
/// 固定 `ceil(n×0.6)` 对长查询过严：11 词需命中 7 词，小语料必然凑不齐 →
/// 通用语料 10/30 条严格落空、全靠宽松 OR 兜底（strict-hit 0.667）。
/// 兜底能救回召回，但**兜底结果无 msm 过滤、精度弱于严格路径**——
/// 让更多查询走严格路径本身就有价值。
///
/// # 各类型策略（v2：经技术语料退化实测修正）
///
/// 首版对 Identifier 用 `ceil(n×0.5)`、NaturalLanguage `n>=4` 即放宽，
/// 实测技术语料 Recall@10 0.601→0.573、Zero-hit +2——
/// **放宽引入噪声文档挤出真答案**（`diagnose_degraded_queries_classification` 实证）：
///
/// | 退化查询 | n | 类型 | new_ms | old_ms |
/// |---|---|---|---|---|
/// | q023/q026/q027 | 4 | Identifier | 2 | 3 |
/// | q010 | 6 | NaturalLanguage | 3 | 4 |
/// | （改善）q001 | 8 | NaturalLanguage | 4 | 5 |
///
/// **分界线在 n≥7**：n=4/6 放宽有害，n=8 放宽有益。故 v2：
///
/// - **Keyword / Phrase / Identifier**：一律保持原 `ceil(n×0.6)`——
///   Identifier 放宽已被数据证伪（3/4 退化查询源于此），整体匹配本就由
///   `IdentClause`（不参与 msm）负责，CoreClause 无需再松。
/// - **NaturalLanguage 且 n≥7**：动态表放宽。这才是真正的长自然语言查询。
/// - **NaturalLanguage 且 n<7**：保持原比例（q010 n=6 即此列）。
fn dynamic_min_should(term_count: usize, qt: QueryType) -> u32 {
    let old = ((term_count as f32) * 0.6).ceil().max(1.0) as u32;
    match qt {
        QueryType::Keyword | QueryType::Phrase | QueryType::Identifier => old,
        QueryType::NaturalLanguage => {
            // n<7 一律保持原比例（实测 n=6 放宽会导致退化）
            if term_count < 7 {
                return old;
            }
            // 动态表：词数越多比例从 0.6 递减到约 0.4
            // 7→4, 8→4, 9→4, 10→5, 11→5, 12→5, 13→6, 14→6, 15→6
            let t = match term_count {
                7 => 4.0,
                8 => 4.0,
                9 => 4.0,
                10 => 5.0,
                11 => 5.0,
                12 => 5.0,
                13 => 6.0,
                14 => 6.0,
                15 => 6.0,
                _ => (term_count as f32) * 0.4, // >15 线性外推
            };
            (t.max(1.0) as u32)
                .min(term_count as u32)
                .max(1)
                .min(old) // 只放宽、绝不比原比例更严
        }
    }
}

/// 索引端与查询端**共享**的分词入口：给定字段类别与文本，返回该字段的 token 序列。
///
/// 实现必须与索引端 `TextAnalyzer` 链**逐 token 等价**（顺序：切分 → 长度过滤 → 小写），
/// 由测试 `analyze_for_field_matches_index_side` 钉死。今后任一端改动都必须同步另一端。
fn analyze_for_field(kind: FieldKind, text: &str) -> Vec<String> {
    match kind {
        FieldKind::Jieba => {
            let jieba = JIEBA.get_or_init(|| {
                log::info!("[bm25] 初始化 Jieba 中文分词...");
                jieba_rs::Jieba::new()
            });
            segment_text(text, jieba)
                .into_iter()
                // 与索引端一致：先按字节长度过滤（RemoveLongFilter），再小写
                .filter(|(t, _, _)| t.len() < JIEBA_MAX_TOKEN_BYTES)
                .map(|(t, _, _)| t.to_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        }
        FieldKind::Identifier => segment_identifiers(text)
            .into_iter()
            .filter(|(t, _, _)| t.len() < IDENT_MAX_TOKEN_BYTES)
            .map(|(t, _, _)| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect(),
    }
}

/// 从**整串查询**中提取 ASCII 标识符形态 token（`IdentClause` 用）。
///
/// 三重守卫：
/// 1. **长度 ≥2**：单字符（含单个汉字拆出的 char）无区分度
/// 2. **纯 `[A-Za-z0-9_]`**：必须过滤 CJK——`segment_identifiers` 对汉字**逐字**成 token
///    （见 `segment_identifiers` 注释），不过滤会让任何含"如"字的文档被召回，引入海量噪声
/// 3. **停用词过滤**：与 `segment_query_terms` 同口径。否则 "how does rrf work" 会让
///    `how`/`does` 去匹配 `file_path`，把 `how_to.md` 之类无关文档召进来
///
/// 去重：同一标识符重复出现只保留一次（避免 IdentClause 重复计分）。
fn identifier_query_tokens(raw_query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in analyze_for_field(FieldKind::Identifier, raw_query) {
        if t.len() < 2 {
            continue;
        }
        if !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if is_stopword(&t) {
            continue;
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// BM25 索引 schema 版本号（v5：新增 tags 字段 + title 优先 frontmatter）。
///
/// tantivy 的 schema 变更后旧索引目录无法复用，开发阶段直接删除重建；
/// `open()` 读取标记文件内容，与当前版本不符即自动重建，避免旧目录报错阻断启动。
/// 标记文件名与版本号保持一致（C1）。
/// 🟠 L19：**版本重建只覆盖 BM25 目录**——本批次同时改了 chunk id 生成规则
/// （UUID→内容哈希），LanceDB 主键与 BM25 doc_id 也随之变化；升级部署后
/// 必须对每个知识库执行一次全量重建（`kb_index`），否则新旧主键混存
/// （LanceDB 按 doc_name 先删后写不去重旧 id）。
/// BM25 索引 **schema 版本**（字段结构变更时递增）。
const SCHEMA_VERSION: &str = "6";
/// BM25 **分词器版本**（analyzer 规则变更时递增）。
///
/// 演进：
/// - 1 → 2：2a 全角字母数字折叠（`fold_fullwidth_alnum`，jieba 路径 `segment_text`）
/// - 2 → 3：2a 补齐 identifier 路径（`segment_identifiers` 也折叠）——
///   code review 发现只改 `segment_text` 导致**同文档字段间行为不一致**：
///   全角目录名进 `file_path` 后半角查询匹配不到，而 title/text 却能命中。
///
/// **改此值即触发全量重建**——索引里的旧 token 与新查询端不一致会导致漏召回。
const ANALYZER_VERSION: &str = "3";
/// Jieba **词典版本**（词典内容变更时递增）。
const DICTIONARY_VERSION: &str = "1";
/// 索引版本标记文件名。
///
/// 旧名 `.schema_v5` 已弃用（内容从单一 schema 号变为三组件）；
/// 文件名变更本身也会让旧标记读不到 → 触发一次重建，而 2a 本就需要重建。
const INDEX_MARKER: &str = ".index_version";

/// 索引版本标记内容：`schema=X;analyzer=Y;dict=Z`。
///
/// # 为什么分离三个版本（Phase 2d）
///
/// 旧实现只有单一 `SCHEMA_VERSION`，无法区分**重建原因**：
/// - 升 `SCHEMA_VERSION` = 字段增删（结构变更）
/// - 升 `ANALYZER_VERSION` = 分词规则变化（token 变了，如 2a 全角折叠）
/// - 升 `DICTIONARY_VERSION` = jieba 词典内容变化
///
/// 三者都需要重建，但归因不同——分离后日志能直接指出是哪个组件变了，
/// 排查"为什么我的索引被重建了"从猜测变成读日志。
///
/// ⚠ **纯查询端改动（QueryType/动态 MSM/Boost/Phrase/slop）不写入本标记**
/// → 不触发重建。这是 1A~1D 全程零重建的机制保障。
fn index_version() -> String {
    format!(
        "schema={};analyzer={};dict={}",
        SCHEMA_VERSION, ANALYZER_VERSION, DICTIONARY_VERSION
    )
}

/// 比较两个版本标记，返回发生变化的组件名（用于日志归因）。
fn changed_components(old: &str, new: &str) -> Vec<&'static str> {
    let get = |s: &str, key: &str| -> String {
        s.split(';')
            .find(|p| p.starts_with(&format!("{}=", key)))
            .map(|p| p.split('=').nth(1).unwrap_or("").to_string())
            .unwrap_or_default()
    };
    ["schema", "analyzer", "dict"]
        .iter()
        .filter(|k| get(old, k) != get(new, k))
        .copied()
        .collect()
}

/// Windows 下 tantivy commit/merge 偶发 `PermissionDenied`（Defender 实时扫描刚创建的
/// segment 文件；或后台 merge 与下一次 commit 竞争 `.managed.json` 重命名）。
///
/// 结构性修复（见 [`Bm25Index`] 的字段注释）已把并发源头收敛为「单 Index + 单 writer」，
/// 但文件系统扫描/同步盘仍可能瞬时占用文件，因此保留退避重试作为兜底。
/// COMMIT_MAX_ATTEMPTS 含首次尝试。
const COMMIT_MAX_ATTEMPTS: usize = 5;
const COMMIT_RETRY_BACKOFF_MS: u64 = 150;

/// 索引 writer 的内存预算（tantivy 按线程均分）。
const WRITER_MEMORY_BUDGET: usize = 50_000_000;

/// 单进程内、同一索引目录共享的写锁。
///
/// 为什么需要：知识库切换时 [`Bm25Index`] 缓存可能被替换，旧实例仍被后台任务持有；
/// 两个实例各自持有一份 tantivy `ManagedDirectory`，并发写会让 `.managed.json`
/// 互相覆盖（Windows 上是 rename 冲突 → PermissionDenied）。按目录共享同一把锁，
/// 保证同一路径永远只有一个写入者。
fn path_write_lock(path: &str) -> Arc<Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::OnceLock;

    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    // 规范化 key：绝对化 + 统一分隔符 + Windows 小写（避免大小写差异导致两把锁）
    let key = {
        let p = Path::new(path);
        let canonical = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let s = canonical.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    let mut map = registry.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry(key).or_default())
}

/// 删除目录并退避重试（Windows 上刚关闭/正被扫描的文件会短暂不可删除）。
fn remove_dir_all_with_retry(path: &Path) -> std::io::Result<()> {
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..COMMIT_MAX_ATTEMPTS {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < COMMIT_MAX_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(
                        COMMIT_RETRY_BACKOFF_MS * (1 << attempt),
                    ));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("remove_dir_all 未知失败")))
}

/// 索引版本标记原子写入：避免半截文件被误判为「版本不符/缺失」而触发误重建。
///
/// 内容为 [`index_version`]（`schema=X;analyzer=Y;dict=Z`），文件名为 [`INDEX_MARKER`]。
fn write_schema_marker(dir: &Path) -> Result<(), String> {
    let target = dir.join(INDEX_MARKER);
    let tmp = dir.join(format!("{}.tmp", INDEX_MARKER));
    fs::write(&tmp, index_version())
        .map_err(|e| format!("写入 BM25 索引版本标记失败: {}", e))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("写入 BM25 索引版本标记失败: {}", e)
    })
}

/// 索引字段句柄（一次解析，写入时复用，避免每次 `get_field`）。
struct Fields {
    chunk_id: Field,
    doc_id: Field,
    version_id: Field,
    doc_name: Field,
    file_path: Field,
    chunk_index: Field,
    text: Field,
    display_text: Field,
    title: Field,
    heading: Field,
    tags: Field,
    symbol_name: Field,
    symbol_kind: Field,
    chunk_type: Field,
}

impl Fields {
    fn from_schema(schema: &Schema) -> Self {
        let f = |name: &str| schema.get_field(name).expect("BM25 schema 字段缺失");
        Self {
            chunk_id: f("chunk_id"),
            doc_id: f("doc_id"),
            version_id: f("version_id"),
            doc_name: f("doc_name"),
            file_path: f("file_path"),
            chunk_index: f("chunk_index"),
            text: f("text"),
            display_text: f("display_text"),
            title: f("title"),
            heading: f("heading"),
            tags: f("tags"),
            symbol_name: f("symbol_name"),
            symbol_kind: f("symbol_kind"),
            chunk_type: f("chunk_type"),
        }
    }
}

/// 依据 doc_name 提取文件名主干（title 字段）：`src/tools/parse_json.rs` → `parse_json`
fn file_title(doc_name: &str) -> String {
    Path::new(doc_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| doc_name.to_string())
}

/// 一次解析 `path_json`，同时产出 **正文（text 字段）** 与 **标题路径（heading 字段）**。
///
/// 旧实现 `add_chunk` 里 `body_text(chunk)` 与 `heading_text(&chunk.path_json)` 各
/// 反序列化一次同一段 JSON —— 每个 chunk 两次 serde 解析 + 两次 join。合并为一次后
/// 语义逐字节不变（同路径/同剥离规则/同回退），十万级 chunk 可省 10 万次 JSON 解析。
///
/// AST 语义分块产物的 `embedding_text` = 紧凑标题路径（= heading_text）+ 正文，
/// 剥离该前缀即得纯正文；无路径或无法剥离时回退到 `chunk.text`（保持原行为，
/// 避免 text 字段重复索引标题词导致 heading 字段 boost 失效）。
fn body_and_heading(chunk: &DocumentChunk) -> (String, String) {
    let path: Vec<String> = chunk
        .path_json
        .as_deref()
        .and_then(|pj| serde_json::from_str::<Vec<String>>(pj).ok())
        .unwrap_or_default();
    let heading = path.join(" ");
    let body = if path.is_empty() {
        chunk.text.clone()
    } else if let Some(emb) = chunk.embedding_text.as_deref() {
        let mark = format!("{}\n", heading);
        match emb.strip_prefix(&mark) {
            Some(rest) => rest.to_string(),
            None => chunk.text.clone(),
        }
    } else {
        chunk.text.clone()
    };
    (body, heading)
}

/// BM25 全文索引。
///
/// # 并发模型（本模块最关键的设计约束）
///
/// - **单 `Index`**：构造时打开一次并长驻。tantivy 的 `ManagedDirectory` 在内存里
///   维护一份 `.managed.json` 视图，每次 commit/merge 都要整体重写；如果每次写入都
///   `Index::open_in_dir`，就会同时存在多份视图 → 互相覆盖（Windows 上 rename 冲突
///   直接 `PermissionDenied`，正是历史日志里 `.fast/.store` 打不开的根因）。
/// - **单 `IndexWriter`**：批量写入复用同一个 writer，减少 commit 次数与后台 merge
///   风暴；commit 失败时丢弃 writer 重建（此时 commit 未发布 meta，重新 add 安全）。
/// - **路径级写锁**：同一目录的所有实例共享（知识库切换时可能出现两个实例）。
/// - **reader**：查询用的缓存 reader，写入前失效；写入期间的 mmap 不影响 commit，
///   仅可能让后台 merge 的旧文件删除延后（tantivy 会在后续 GC 重试）。
pub struct Bm25Index {
    index_path: String,
    /// 长驻 Index（共享同一个 ManagedDirectory 实例）
    index: RwLock<Index>,
    reader: Mutex<Option<IndexReader>>,
    /// 长驻 writer（懒创建；`clear`/重试/Drop 时丢弃并等待 merge 收敛）
    writer: Mutex<Option<IndexWriter<TantivyDocument>>>,
    /// 目录级写锁（同一路径的多个实例共享）
    write_lock: Arc<Mutex<()>>,
}

impl Drop for Bm25Index {
    fn drop(&mut self) {
        // 必须等后台 merge 收敛后再还目录锁：否则 merge 线程可能在下一个实例
        // 打开目录后继续写 `.managed.json`，重新引入并发。
        if let Some(writer) = self.writer.get_mut().ok().and_then(|g| g.take()) {
            if let Err(e) = writer.wait_merging_threads() {
                log::warn!("[bm25] 关闭时等待后台 merge 失败（忽略）: {}", e);
            }
        }
    }
}

/// 单个查询词的字段级 token 映射：`(term, [(字段索引, 该字段的 token 列表)])`。
///
/// 引入别名是为了让 `per_term` / `build_group` 签名可读
/// （clippy `type_complexity`：裸写 `Vec<(String, Vec<(usize, Vec<String>)>)>` 过深）。
/// 字段索引指向 `FIELD_BOOSTS` 的位置（0..3 核心组 / 3..6 元数据组）。
type TermFieldTokens = (String, Vec<(usize, Vec<String>)>);

/// 查询结果的**路径来源**（strict-hit 指标归因用）。
///
/// 三态而非 `bool`：`bool` 无法区分"单 term 查询不适用 msm"与"严格 msm 命中"，
/// 两者都返回 `false` 会让 benchmark 把单 term 查询计为严格命中 → **虚高指标**
/// （code review 发现的指标准确性 bug）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryPath {
    /// 单/零词查询：走 QueryParser，**完全不经 msm** → 应排除出 strict-hit 分母
    SingleTerm,
    /// 多词查询，严格 msm 直接产出结果（未触发兜底）
    StrictMsm,
    /// 严格 msm 落空，由宽松 OR 兜底召回
    LooseFallback,
}

impl QueryPath {
    /// 是否**经过 msm 路径**（strict-hit 的有效分母 = StrictMsm + LooseFallback）。
    pub fn is_msm_path(self) -> bool {
        matches!(self, Self::StrictMsm | Self::LooseFallback)
    }
    /// 是否严格 msm 直接命中。
    pub fn is_strict(self) -> bool {
        matches!(self, Self::StrictMsm)
    }
}

/// `build_group` 的返回：`(该字段组的子句列表, 该组存活 term 数)`。
///
/// 子句列表供 `BooleanQuery` 组装，term 数作为该组 `min_should` 的分母
/// （两组分母独立，见 `group_min_should`）。别名同样为消解 clippy `type_complexity`。
type GroupClauses = (Vec<(Occur, Box<dyn Query>)>, usize);

impl Bm25Index {
    fn schema() -> Schema {
        let mut builder = Schema::builder();
        builder.add_text_field("chunk_id", STRING | STORED);
        builder.add_text_field("doc_id", STRING | STORED);
        builder.add_text_field("version_id", STRING | STORED);
        // 完整相对路径：doc_name 保持 STRING（delete_document 依赖整串 term 精确删除），
        // file_path 为分词字段（标识符分词，下划线整体匹配）用于路径模糊检索
        builder.add_text_field("doc_name", STRING | STORED);
        let file_path_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("identifier")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("file_path", file_path_options);
        builder.add_u64_field("chunk_index", STORED);
        // 正文（jieba 分词），权重 1.0。
        // v4 起仅索引**纯正文**（剥离标题前缀），标题词只经 heading 字段（boost 2.5）加权，
        // 消除 text + heading 双重计数导致的标题词过度加权（B5）
        let text_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("jieba_chinese")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("text", text_options);
        // 展示文本（仅存储）：上下文文本（含 Markdown 标题渲染），供检索结果展示/回传 LLM
        builder.add_text_field("display_text", STORED);
        // 文件名主干（jieba 分词），权重 3.0（文档主题的最强单点信号）
        let title_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("jieba_chinese")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("title", title_options);
        // 标题层级路径（jieba 分词），权重 2.5（heading_path → path_json）
        let heading_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("jieba_chinese")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("heading", heading_options);
        // 文档标签（P0-1：frontmatter tags + aliases，jieba 分词），权重 2.0
        // ——"按标签检索"的轻量实现（BM25 加权而非结构化过滤）
        let tags_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("jieba_chinese")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("tags", tags_options);
        // 代码符号名（标识符分词，整体匹配），权重 2.0
        let symbol_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("identifier")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        builder.add_text_field("symbol_name", symbol_options);
        // 代码符号类型（仅存储）
        builder.add_text_field("symbol_kind", STORED);
        // 分块类型（仅存储，供前端/未来 GraphRAG 使用）
        builder.add_text_field("chunk_type", STORED);
        builder.build()
    }

    /// 在 Index 上注册分词器（text/heading/title 用 jieba，symbol_name 用 identifier）
    fn register_tokenizers(index: &Index) {
        index
            .tokenizers()
            .register("jieba_chinese", chinese_text_analyzer());
        index
            .tokenizers()
            .register("identifier", identifier_analyzer());
    }

    /// 打开已有索引。
    ///
    /// 索引版本不匹配（schema/analyzer/dictionary 任一变更）时自动删除重建，不做数据迁移。
    /// 旧标记文件名 `.schema_v5` 已弃用 → 读不到即视为不匹配 → 触发一次重建。
    pub fn open(path: &str) -> Result<Self, String> {
        if !Path::new(path).exists() {
            return Err(format!("BM25 索引目录不存在: {}", path));
        }
        // 标记缺失或版本不符 → 重建
        let marker_path = Path::new(path).join(INDEX_MARKER);
        let version = fs::read_to_string(&marker_path).unwrap_or_default();
        let expected = index_version();
        if version.trim() != expected {
            // 2d：日志直接指出**哪个组件**变了（schema/analyzer/dict），
            // 把"为什么我的索引被重建了"从猜测变成读日志。
            let changed = changed_components(version.trim(), &expected);
            log::warn!(
                "[bm25] 索引版本不匹配（变更组件: {:?}，期望 {}，实际 {:?}），自动重建",
                if changed.is_empty() { vec!["标记缺失或格式旧版"] } else { changed },
                expected,
                version.trim()
            );
            // 旧目录删除失败时中止重建：在残留文件上 Index::create_in_dir 可能产生
            // 半新半旧的不一致索引（C1）
            let p = Path::new(path);
            remove_dir_all_with_retry(p)
                .map_err(|e| format!("删除旧 BM25 索引目录失败（无法重建）: {}", e))?;
            return Self::create(path);
        }
        let index =
            Index::open_in_dir(path).map_err(|e| format!("打开 BM25 索引失败: {}", e))?;
        Self::register_tokenizers(&index);
        Ok(Self::from_index(path, index))
    }

    /// 创建新索引（若目录不存在则创建）
    pub fn create(path: &str) -> Result<Self, String> {
        let p = Path::new(path);
        if !p.exists() {
            fs::create_dir_all(p).map_err(|e| format!("创建 BM25 索引目录失败: {}", e))?;
        }
        let schema = Self::schema();
        let index = Index::create_in_dir(path, schema)
            .map_err(|e| format!("创建 BM25 索引失败: {}", e))?;
        Self::register_tokenizers(&index);
        // 原子写版本标记：半截标记会被误判为版本不符而丢库
        write_schema_marker(p)?;
        Ok(Self::from_index(path, index))
    }

    fn from_index(path: &str, index: Index) -> Self {
        Self {
            index_path: path.to_string(),
            index: RwLock::new(index),
            reader: Mutex::new(None),
            writer: Mutex::new(None),
            write_lock: path_write_lock(path),
        }
    }

    /// 取（克隆）长驻 Index 句柄。
    fn index(&self) -> Index {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 获取缓存的 reader（首次调用时创建，写入后需手动清理缓存）
    fn get_reader(&self) -> Result<IndexReader, String> {
        let mut reader_guard = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref reader) = *reader_guard {
            return Ok(reader.clone());
        }
        let index = self.index();
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::OnCommitWithDelay)
            .try_into()
            .map_err(|e| format!("创建 BM25 reader 失败: {}", e))?;
        *reader_guard = Some(reader.clone());
        Ok(reader)
    }

    /// 释放 reader mmap 缓存（索引结束后调用）。
    ///
    /// 公开给 Indexer::invalidate_cache：索引结束后释放 reader 占用的 mmap 内存。
    pub fn invalidate_reader(&self) {
        let mut reader_guard = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        *reader_guard = None;
    }

    /// 取（或懒创建）长驻 writer。
    ///
    /// 调用方必须先持有 `write_lock`（保证同一时刻只有一个写入者）。
    fn writer_slot(&self) -> Result<MutexGuard<'_, Option<IndexWriter<TantivyDocument>>>, String> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let index = self.index();
            let writer = index
                .writer::<TantivyDocument>(WRITER_MEMORY_BUDGET)
                .map_err(|e| format!("创建 BM25 writer 失败: {}", e))?;
            *guard = Some(writer);
        }
        Ok(guard)
    }

    /// 丢弃 writer 并等待后台 merge 收敛（重试 / clear / Drop / 索引结束后调用）。
    ///
    /// 公开给 Indexer::invalidate_cache：索引结束后释放 writer 持有的 MB 级缓冲区，
    /// 避免 RSS 只升不降。writer 是懒创建的，下次 add_documents 会自动重建。
    pub fn reset_writer(&self) {
        let taken = {
            let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(writer) = taken {
            if let Err(e) = writer.wait_merging_threads() {
                log::warn!("[bm25] 等待后台 merge 收敛失败（忽略）: {}", e);
            }
        }
    }

    /// 带退避重试的写入入口。
    ///
    /// `fill` 负责「重新灌入本批次文档」——commit 失败后 writer 会整体丢弃重建，
    /// 因此每次尝试都必须完整重放（不会重复：上一次 commit 未发布 meta）。
    fn write_with_retry<F>(&self, what: &str, mut fill: F) -> Result<(), String>
    where
        F: FnMut(&mut IndexWriter<TantivyDocument>) -> Result<(), String>,
    {
        // 写入前释放 reader 缓存的 mmap（Windows 下 merge 删除旧 segment 需要）
        self.invalidate_reader();
        let mut last_err = String::new();
        for attempt in 0..COMMIT_MAX_ATTEMPTS {
            match self.try_write(&mut fill) {
                Ok(()) => {
                    self.invalidate_reader();
                    return Ok(());
                }
                Err(e) => {
                    last_err = e;
                    // commit 失败后 writer 内部状态不可信：丢弃重建再重试
                    self.reset_writer();
                    self.invalidate_reader();
                    if attempt + 1 < COMMIT_MAX_ATTEMPTS {
                        log::warn!(
                            "[bm25] {}失败（第 {} 次，重建 writer 后重试）: {}",
                            what,
                            attempt + 1,
                            last_err
                        );
                        std::thread::sleep(std::time::Duration::from_millis(
                            COMMIT_RETRY_BACKOFF_MS * (1 << attempt),
                        ));
                    }
                }
            }
        }
        Err(format!(
            "BM25 {}失败（重试 {} 次后仍失败）: {}",
            what, COMMIT_MAX_ATTEMPTS, last_err
        ))
    }

    /// 单次写入 + commit。
    fn try_write<F>(&self, fill: &mut F) -> Result<(), String>
    where
        F: FnMut(&mut IndexWriter<TantivyDocument>) -> Result<(), String>,
    {
        let mut guard = self.writer_slot()?;
        let writer = guard.as_mut().expect("writer 已确保存在");
        fill(writer)?;
        writer
            .commit()
            .map(|_| ())
            .map_err(|e| format!("commit: {}", e))
    }

    /// 把一个 chunk 追加进 writer。
    fn add_chunk(
        writer: &mut IndexWriter<TantivyDocument>,
        fields: &Fields,
        chunk: &DocumentChunk,
    ) -> Result<(), String> {
        // text 仅索引纯正文（B5），display_text 单独存展示文本；
        // body/heading 由**同一次** path_json 解析产出（旧实现各解析一次）
        let (body, heading) = body_and_heading(chunk);
        // P0-1：title 优先使用 frontmatter title（缺失回退文件名主干）
        let title = chunk
            .doc_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.to_string())
            .unwrap_or_else(|| file_title(&chunk.doc_name));
        // P0-1：tags 字段（frontmatter tags + aliases，JSON 数组字符串）
        let tags = chunk.tags.as_deref().unwrap_or("");
        writer
            .add_document(doc!(
                fields.chunk_id => chunk.id.as_str(),
                fields.doc_id => chunk.doc_id.as_deref().unwrap_or(""),
                fields.version_id => chunk.version_id.as_deref().unwrap_or(""),
                fields.doc_name => chunk.doc_name.as_str(),
                fields.file_path => chunk.doc_name.as_str(),
                fields.chunk_index => chunk.chunk_index as u64,
                fields.text => body.as_str(),
                fields.display_text => chunk.text.as_str(),
                fields.title => title.as_str(),
                fields.heading => heading.as_str(),
                fields.tags => tags,
                fields.symbol_name => chunk.symbol_name.as_deref().unwrap_or(""),
                fields.symbol_kind => chunk.symbol_kind.as_deref().unwrap_or(""),
                fields.chunk_type => chunk.chunk_type.as_deref().unwrap_or(""),
            ))
            .map(|_| ())
            .map_err(|e| format!("添加文档到 BM25 失败: {}", e))
    }

    /// 批量追加文档（不删除旧数据；全量索引清空后使用）。
    pub fn add_documents(&self, chunks: &[DocumentChunk]) -> Result<(), String> {
        if chunks.is_empty() {
            return Ok(());
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let fields = Fields::from_schema(&Self::schema());
        self.write_with_retry("提交", move |writer| {
            for chunk in chunks {
                Self::add_chunk(writer, &fields, chunk)?;
            }
            Ok(())
        })
    }

    /// 整篇替换一个文档（delete_term + add + **一次** commit）。
    ///
    /// 相比旧实现的 delete/add 两次提交：提交次数减半、重试天然幂等
    /// （重试时先删再加，不会出现重复 chunk），也不会出现「删完还没加」的空窗。
    pub fn replace_documents(&self, doc_name: &str, chunks: &[DocumentChunk]) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let fields = Fields::from_schema(&Self::schema());
        let term = Term::from_field_text(fields.doc_name, doc_name);
        self.write_with_retry("替换提交", move |writer| {
            writer.delete_term(term.clone());
            for chunk in chunks {
                Self::add_chunk(writer, &fields, chunk)?;
            }
            Ok(())
        })
    }

    /// 批量整篇替换（多个文档一次 commit）。
    ///
    /// 增量批处理的关键优化：一批 N 个文件 → **1 次提交**，把 writer/merge 次数
    /// 从 2N 降到 1，避免 commit 风暴放大的文件锁竞争。
    pub fn replace_documents_batch(
        &self,
        items: &[(String, Vec<DocumentChunk>)],
    ) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let fields = Fields::from_schema(&Self::schema());
        let terms: Vec<Term> = items
            .iter()
            .map(|(doc_name, _)| Term::from_field_text(fields.doc_name, doc_name))
            .collect();
        self.write_with_retry("批量替换提交", move |writer| {
            for term in &terms {
                writer.delete_term(term.clone());
            }
            for (_, chunks) in items {
                for chunk in chunks {
                    Self::add_chunk(writer, &fields, chunk)?;
                }
            }
            Ok(())
        })
    }

    /// 关键词检索（BM25 分数，**minimum_should_match 严格语义**，供混合检索管线使用）。
    ///
    /// 解决"查询出许多不相关文档"的核心缺陷：QueryParser 默认词间 OR，
    /// 长查询只命中一个词的低相关文档也会被召回。本方法改为：
    /// - 查询词经 jieba（中文）+ 标识符（英文/下划线）分词、停用词过滤
    /// - 每个词在 text/title/heading/symbol/file_path 字段任一命中即算该词命中（保留 Field Boost）
    /// - 词间必须满足 `msm_ratio` 比例的词命中（默认 0.6）才进入候选
    /// - 查询词过少（≤1）或分词为空时退化为宽松 OR（QueryParser），避免收窄过度
    /// - 多词 msm 严格检索**空结果**时，宽松 OR 兜底重试一次（有界例外——
    ///   仅当严格检索一无所获才触发，避免"RrfConfig 结构体定义"类查询因类型名/专名
    ///   无法凑够 msm 词数而被整体漏召回；不影响严格语义正常工作的查询）
    pub fn search_with_plan(
        &self,
        query_str: &str,
        top_k: u32,
        msm_ratio: f32,
    ) -> Result<Vec<SearchHit>, String> {
        self.search_with_plan_detailed(query_str, top_k, msm_ratio)
            .map(|(hits, _)| hits)
    }

    /// 同 [`Self::search_with_plan`]，额外返回**查询路径来源**。
    ///
    /// # 为什么需要这个信号（1B 归因 + 指标准确性）
    ///
    /// 宽松 OR 兜底修复后（长中文查询从必然零命中 → 可召回），
    /// `semantic` 组 Recall 已被兜底推到 1.000——**总 Recall 再也无法反映 msm 的效果**。
    /// 若 1B 动态 MSM 让严格路径直接命中，总 Recall 不变（兜底本来也能救回），
    /// 但路径会从 `LooseFallback` 变为 `StrictMsm`。
    ///
    /// ⚠ **code review 修正**：旧签名返回 `bool used_fallback`，导致
    /// 单 term 查询（`terms.len() <= 1` 走 QueryParser、**完全不经 msm**）
    /// 也返回 `false` → 被 benchmark 计为"由严格 msm 直接命中"，
    /// **与标签语义不符、虚高 strict-hit**。枚举把"不适用"与"严格命中"区分开。
    ///
    /// 因此 **strict 命中率**（`StrictMsm / (StrictMsm + LooseFallback)`，
    /// 分母排除 `SingleTerm`）才是动态 MSM 的核心观测指标；
    /// 总 Recall/Zero-hit 退化为护栏。
    pub fn search_with_plan_detailed(
        &self,
        query_str: &str,
        top_k: u32,
        msm_ratio: f32,
    ) -> Result<(Vec<SearchHit>, QueryPath), String> {
        let index = self.index();
        let reader = self.get_reader()?;
        let searcher = reader.searcher();

        let terms = segment_query_terms(query_str);
        let query: Box<dyn Query> = if terms.len() <= 1 {
            // 单/零词：退化 OR，避免 msm 导致"仅有的一个词"反而被过滤
            // （QueryParser 会正确调用字段 analyzer，无需 IdentClause）
            let parser = Self::build_query_parser(&index);
            let q = parser
                .parse_query(&escape_query(query_str))
                .map_err(|e| format!("解析 BM25 查询失败: {}", e))?;
            let hits = Self::collect_hits(&searcher, q, top_k)?;
            // 单 term 不经 msm → 显式标记，benchmark 应将其排除出 strict-hit 分母
            return Ok((hits, QueryPath::SingleTerm));
        } else {
            // Phase 1A：传入整串查询，供 IdentClause 做 identifier 分析
            Self::build_msm_query(&terms, msm_ratio, query_str)
        };

        let hits = Self::collect_hits(&searcher, query, top_k)?;
        // msm 空结果 → 宽松 OR 兜底（多词且严格无命中时才触发）
        //
        // ⚠ 兜底用 `build_loose_or_query`（基于已分词 terms 的真 OR），
        // **不能用 QueryParser 解析原始串**——中文查询无空格会被构建成
        // slop=0 的 PhraseQuery，导致长中文查询兜底必然零命中（1B 调查发现的既有 bug，
        // 由 `long_chinese_query_should_recall_via_fallback` 钉死）。
        //
        // ⚠ 兜底是**尽力而为**，收集失败不得让整个查询报错：
        // 严格路径已给出结果（此处为空），兜底失败时应原样返回它。
        if hits.is_empty() && terms.len() >= 2 {
            let loose = Self::build_loose_or_query(&terms);
            match Self::collect_hits(&searcher, loose, top_k) {
                Ok(loose_hits) if !loose_hits.is_empty() => {
                    log::info!(
                        "[bm25] msm 严格检索空结果（terms={:?}, msm_ratio={}）→ 宽松 OR 兜底召回 {} 条",
                        terms,
                        msm_ratio,
                        loose_hits.len()
                    );
                    // LooseFallback：严格 msm 落空，结果来自宽松 OR
                    return Ok((loose_hits, QueryPath::LooseFallback));
                }
                Ok(_) => {} // 兜底也是空 → 保持严格结果（空）
                Err(e) => {
                    log::warn!("[bm25] 宽松兜底收集结果失败（忽略，返回严格结果）: {}", e)
                }
            }
        }
        // StrictMsm：结果由严格 msm 路径产出
        Ok((hits, QueryPath::StrictMsm))
    }

    /// 构建带 Field Boost 的 QueryParser。
    ///
    /// boost 统一读 [`FIELD_BOOSTS`]（1C-b：旧实现在此硬编码 6 个 `set_field_boost`，
    /// 与 msm 路径各自维护，改一处漏一处即产生两条查询路径排序不一致的漂移）。
    /// 🟠 L20：旧注释"tags = title"与 boost 值不符。
    fn build_query_parser(index: &Index) -> QueryParser {
        let schema = Self::schema();
        // 先收集全部默认字段（QueryParser::for_index 需要），再逐字段设 boost
        let default_fields: Vec<Field> = FIELD_BOOSTS
            .iter()
            .map(|(name, _, _)| schema.get_field(name).expect("BM25 schema 字段缺失"))
            .collect();
        let mut parser = QueryParser::for_index(index, default_fields);
        for (name, boost, _kind) in FIELD_BOOSTS.iter() {
            let f = schema.get_field(name).expect("BM25 schema 字段缺失");
            parser.set_field_boost(f, *boost);
        }
        parser
    }

/// 构建 minimum_should_match 语义的查询（Phase 1A：核心子句 + 标识符子句）。
    ///
    /// ```text
    /// outer = BooleanQuery（无 msm，纯 OR）
    /// ├── SHOULD: CoreClause   —— 词间 msm 照旧（比例、单位、boost 全部不动）
    /// │     每个词 = OR(6 字段)，但 term 按**字段类别**经 analyze_for_field 生成
    /// └── SHOULD: IdentClause  —— 新增，纯增量召回（不参与 msm）
    ///       整串查询的 ASCII 标识符 token → symbol_name / file_path
    /// ```
    ///
    /// # 为什么需要 IdentClause
    ///
    /// 旧实现用 `Term::from_field_text(field, term)` 直接构造 term（绕过字段 analyzer），
    /// 而 `term` 来自 `segment_query_terms`（始终 jieba 路径）→ `symbol_name`/`file_path`
    /// （identifier 分词）收到的是 jieba 切分结果：查询 `lru_cache` 被拆成 `lru`/`cache`，
    /// 永远匹配不到索引里的 `lru_cache`。
    ///
    /// `CoreClause` 内按字段类别分派 `analyze_for_field`，已修正**单个 term** 的
    /// 字段适配；但 `segment_query_terms` 在进入本函数前就已把 `lru_cache` 拆开，
    /// 信息无法恢复——故需要 `IdentClause` 用**整串查询**重新做一次 identifier 分析。
    ///
    /// # 已知取舍（记录在案，供 1C 复核）
    ///
    /// - IdentClause 不参与 msm → 纯标识符命中可能召入"只有文件名相关"的文档。
    ///   这是有意的：先保证召回，精度由后续 RRF/精排与 1C 字段分组处理。
    /// - 若基线显示该子句引入明显噪声，可降权或改为仅在 QueryType=Identifier
    ///   时启用——属 1B/1C 调参范畴，1A 不做。
    fn build_msm_query(terms: &[String], msm_ratio: f32, raw_query: &str) -> Box<dyn Query> {
        let schema = Self::schema();
        // (字段, boost, 分词类别) —— 统一读 FIELD_BOOSTS（1C-b：消除 4 处硬编码漂移）。
        // 数组顺序即 core_range/meta_range 的分组依据，不可随意调整。
        let fields: Vec<(Field, f32, FieldKind)> = FIELD_BOOSTS
            .iter()
            .map(|(name, boost, kind)| {
                (schema.get_field(name).expect("BM25 schema 字段缺失"), *boost, *kind)
            })
            .collect();

        // ── 1. 为每个 term 生成各字段 token（**按 FieldKind 只算一次**）──
        //
        // jieba 字段：`term` 本身已是 jieba token（来自 `segment_query_terms`），
        //   **直接使用、不二次切分**——① 二次切分有 HMM 发散风险（未知词在孤立串与
        //   原查询上下文中切法可能不同，一旦拆开就与索引端的整体 token 永久失配）；
        //   ② 4 个 jieba 字段各切一次是纯冗余（jieba 是本链路最贵操作）。
        //   仅需对齐索引端 `RemoveLongFilter(40)`：超长 token 索引端已丢弃，
        //   查询端继续查必然落空，还会白占 msm 配额。
        //
        // identifier 字段：`term` 是 jieba token，必须转成 identifier token 才可能命中
        //   （如 term "缓存" → identifier 切成 ["缓","存"]，才能匹配索引端逐字存储的中文符号名）。
        let mut per_term: Vec<TermFieldTokens> = Vec::with_capacity(terms.len());
        for term in terms {
            // 每个 term 只做一次 identifier 分析（2 个 identifier 字段复用同一结果）
            let ident_toks = analyze_for_field(FieldKind::Identifier, term);
            let jieba_alive = term.len() < JIEBA_MAX_TOKEN_BYTES;

            let mut field_tokens: Vec<(usize, Vec<String>)> = Vec::with_capacity(fields.len());
            for (fi, (_field, _boost, kind)) in fields.iter().enumerate() {
                let toks: Vec<String> = match kind {
                    FieldKind::Jieba => {
                        if jieba_alive {
                            vec![term.clone()]
                        } else {
                            Vec::new()
                        }
                    }
                    FieldKind::Identifier => ident_toks.clone(),
                };
                if !toks.is_empty() {
                    field_tokens.push((fi, toks));
                }
            }
            // 该 term 在**所有**字段都无 token（索引端已丢弃的超长 token）
            // → 丢弃该 term，避免死子句白占 msm 配额导致 min_should 永不可达
            if !field_tokens.is_empty() {
                per_term.push((term.clone(), field_tokens));
            }
        }

        if per_term.is_empty() {
            // 所有 term 均不可索引（全部超长）→ 返回空查询。
            // ⚠ 必须是**零文档**语义：tantivy 对空 BooleanQuery（无子句、msm=0）
            // 走 `Ignored` + 空 must → `EmptyScorer`（已核对 boolean_weight.rs），
            // 即匹配 0 篇而非全部。若误为"匹配全部"，垃圾查询会返回随机 top-k
            // 且不触发下方宽松兜底——由 `all_oversized_terms_return_no_docs` 钉死。
            // 随后 search_with_plan 的 `hits.is_empty() && terms.len() >= 2`
            // 会接管，转宽松 OR 兜底。
            log::info!(
                "[bm25] msm 查询构建: {} 个 term 均无法生成 token（超长），退化宽松 OR",
                terms.len()
            );
            return Box::new(BooleanQuery::new(vec![]));
        }

        // 查询类型（1B 引入）：决定各字段组的 msm 策略。
        //
        // 1C 起 min_should 不再全局计算——改为按字段组分别计算，
        // 因为核心组/元数据组的**存活 term 数不同**，分母必须与本组
        // 实际子句数一致；否则 min_should 可能超过组内子句数 →
        // msm 永不可达 → 该分支退化为 EmptyScorer（匹配零文档）。
        let qt = classify_query_type(raw_query, per_term.len());

        // ── 2. 字段分组 MSM（1C）：核心组 vs 元数据组 ──
        //
        // 消除**跨组拼凑**：旧实现只有一条 MSM，允许
        //   title 命中词1 + tags 命中词2 + text 命中词3 凑满配额，
        //   而文档正文可能并未同时讨论这些词（元数据冒充正文命中）。
        // 分组后两组各自独立 MSM、互不计数：
        //   CoreClause（text/title/heading）——正文语义，主要召回
        //   MetadataClause（tags/symbol_name/file_path）——辅助信号，独立召回分支
        // 外层仍是纯 OR（1A 纪律：只增召回不减召回）。

        /// 构建某字段组的 msm 子句，返回 `(子句列表, 该组存活 term 数)`。
        ///
        /// 只有在该组字段上产出 token 的 term 才计入本组分母——否则
        /// min_should 可能超过组内实际子句数 → msm 永不可达 →
        /// 该分支退化为 EmptyScorer（匹配零文档）。
        fn build_group(
            fields: &[(Field, f32, FieldKind)],
            per_term: &[TermFieldTokens],
            range: std::ops::Range<usize>,
        ) -> GroupClauses {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(per_term.len());
            let mut n = 0usize;
            for (_term, field_tokens) in per_term {
                let mut sub: Vec<(Occur, Box<dyn Query>)> = Vec::new();
                for (fi, toks) in field_tokens {
                    if !range.contains(fi) {
                        continue;
                    }
                    let (field, boost, _kind) = &fields[*fi];
                    let mut field_clauses: Vec<(Occur, Box<dyn Query>)> =
                        Vec::with_capacity(toks.len());
                    for tok in toks {
                        let tq = TermQuery::new(
                            Term::from_field_text(*field, tok),
                            IndexRecordOption::WithFreqsAndPositions,
                        );
                        field_clauses.push((Occur::Should, Box::new(tq)));
                    }
                    let field_q: Box<dyn Query> = if field_clauses.len() == 1 {
                        field_clauses.pop().unwrap().1
                    } else {
                        Box::new(BooleanQuery::new(field_clauses))
                    };
                    sub.push((Occur::Should, Box::new(BoostQuery::new(field_q, *boost))));
                }
                if sub.is_empty() {
                    continue;
                }
                n += 1;
                clauses.push((Occur::Should, Box::new(BooleanQuery::new(sub))));
            }
            (clauses, n)
        }

        /// 某字段组的 min_should：沿用 1B 的 QueryType 策略，分母为**本组**存活 term 数。
        fn group_min_should(n: usize, qt: QueryType, msm_ratio: f32) -> u32 {
            if n == 0 {
                return 0; // 空组 → msm=0 → 空 BooleanQuery = EmptyScorer（零文档）
            }
            let m = match qt {
                QueryType::Keyword | QueryType::Phrase => {
                    ((n as f32) * msm_ratio.max(0.0)).ceil().max(1.0) as u32
                }
                _ => dynamic_min_should(n, qt),
            };
            m.min(n as u32).max(1)
        }

        // 字段索引分组——**必须与上方 `fields` 声明顺序一致**，改动顺序需同步
        let core_range = 0..3; // text, title, heading
        let meta_range = 3..6; // tags, symbol_name, file_path

        let (core_clauses, core_n) = build_group(&fields, &per_term, core_range);
        let (meta_clauses, meta_n) = build_group(&fields, &per_term, meta_range);
        let core_min = group_min_should(core_n, qt, msm_ratio);
        let meta_min = group_min_should(meta_n, qt, msm_ratio);

        let mut core = BooleanQuery::new(core_clauses);
        core.set_minimum_number_should_match(core_min as usize);
        let mut meta = BooleanQuery::new(meta_clauses);
        meta.set_minimum_number_should_match(meta_min as usize);

        // ── 3. IdentClause（1A 保留）：整串查询 ASCII 标识符 → symbol_name/file_path ──
        // 用**整串查询**做 identifier 分析，补救 segment_query_terms
        // 已把 `lru_cache` 拆成 `lru`/`cache` 的信息损失。
        let ident_tokens = identifier_query_tokens(raw_query);
        let ident: Option<Box<dyn Query>> = if ident_tokens.is_empty() {
            None
        } else {
            // boost 统一读 FIELD_BOOSTS（1C-b：此处原硬编码 2.0/1.0，是第 4 处漂移点）
            // 只取 Identifier 类别的字段（symbol_name / file_path）
            let ident_fields: Vec<(Field, f32)> = FIELD_BOOSTS
                .iter()
                .filter(|(_, _, kind)| *kind == FieldKind::Identifier)
                .map(|(name, boost, _)| {
                    (schema.get_field(name).expect("BM25 schema 字段缺失"), *boost)
                })
                .collect();
            let mut ident_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for (field, boost) in &ident_fields {
                for tok in &ident_tokens {
                    let tq = TermQuery::new(
                        Term::from_field_text(*field, tok),
                        IndexRecordOption::WithFreqsAndPositions,
                    );
                    ident_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(Box::new(tq), *boost)),
                    ));
                }
            }
            Some(Box::new(BooleanQuery::new(ident_clauses)))
        };

        // ── 5. PhraseClause（1D）：显式引号短语，**增量 SHOULD 分支** ──
        //
        // 仅当用户明确输入双引号时启用（`classify_query_type` → Phrase）。
        // 评估文档 §3.5 修正结论：slop 用**绝对距离**（`phrase_scorer.rs` 的
        // `abs_diff`），slop≥2 即接受词序调换——对中文（jieba 切分顺序本就不稳定）
        // 会引入语义不相关召回。故：
        //   - 默认 slop=0（严格连续）
        //   - slop 由 `PHRASE_SLOP` 常量控制，A/B 独立测 0/1/2
        //   - **只加不减**：作为外层 OR 的一个 SHOULD，不满足也不排除文档
        //
        // ⚠ PhraseQuery 强制同字段（`phrase_query.rs:55-57` debug_assert，
        // 跨字段直接 panic），故**逐字段单独构建**，绝不跨字段拼接。
        let phrase: Option<Box<dyn Query>> = if qt == QueryType::Phrase {
            Self::build_phrase_clause(raw_query, &schema)
        } else {
            None
        };

        log::info!(
            "[bm25] msm 查询构建: qt={:?} terms={} core(n={},min={}) meta(n={},min={}) ident={:?} phrase={}",
            qt,
            per_term.len(),
            core_n,
            core_min,
            meta_n,
            meta_min,
            ident_tokens,
            phrase.is_some()
        );

        // ── 6. 外层纯 OR（无 msm）：各分支任一命中即召回 ──
        // 只增召回不减召回（1A 纪律）。分支语义正交：
        //   core   —— 正文语义（text/title/heading），主力召回
        //   meta   —— 元数据信号（tags/symbol_name/file_path），1C 独立分支
        //   ident  —— 整串标识符匹配，补救 term 级拆分损失
        //   phrase —— 显式引号短语，1D 增量增强
        let mut outer: Vec<(Occur, Box<dyn Query>)> = vec![
            (Occur::Should, Box::new(core)),
            (Occur::Should, Box::new(meta)),
        ];
        if let Some(i) = ident {
            outer.push((Occur::Should, i));
        }
        if let Some(p) = phrase {
            outer.push((Occur::Should, p));
        }
        Box::new(BooleanQuery::new(outer))
    }

/// PhraseClause 的 slop 值（1D A/B 实验点：0 / 1 / 2）。
///
/// # 为什么默认 0，而非评估文档初稿的 1~2
///
/// tantivy 的 slop 用**绝对距离**（`phrase_scorer.rs` 的 `left.abs_diff(right)`，
/// 不校验方向）→ slop≥2 即接受**词序调换**。中文 jieba 对查询与文档的切分顺序
/// 本就不保证一致，slop 放宽会召回"词序不同但语义无关"的文档。
///
/// 实测依据（评估文档 §3.5 源码核验）：官方测试 `test_phrase_slop` 中
/// 文档 `"a b"`、查询 `["b","a"]` → **slop=1 不命中、slop=2 命中**。
///
/// 故默认 0（严格连续）；若 A/B 显示 1/2 有净收益再调。**只改此常量即可重测**。
const PHRASE_SLOP: u32 = 0;

/// 从原始查询提取**显式双引号短语**并构建 PhraseClause。
///
/// 仅处理 ASCII 双引号 `"..."`（`classify_query_type` 据此判为 Phrase）。
/// 返回 `None` 表示无可构建的短语（无引号 / 引号内不足 2 token / 全部超长）。
///
/// # 关键约束
///
/// - **逐字段单独构建**：`PhraseQuery` 强制同字段（`phrase_query.rs:55-57`
///   `debug_assert`，跨字段直接 panic），绝不把 title 的词和 text 的词拼一起。
/// - **token 来自字段 analyzer**：短语内 token 必须与索引端一致，
///   否则 `TermQuery` 永久失配（同 1A 修的 `Term::from_field_text` 缺陷）。
/// - **只加不减**：作为外层 OR 的 SHOULD 分支，不满足也不排除文档。
fn build_phrase_clause(raw_query: &str, schema: &tantivy::schema::Schema) -> Option<Box<dyn Query>> {
    // 提取第一对双引号内的内容
    let start = raw_query.find('"')?;
    let rest = &raw_query[start + 1..];
    let end = rest.find('"')?;
    let phrase = rest[..end].trim();
    if phrase.is_empty() {
        return None;
    }

    // 核心组（FIELD_BOOSTS 索引 0..3）：text/title/heading，boost 单点读取
    let boosts: Vec<(&str, f32)> = FIELD_BOOSTS
        .iter()
        .take(3)
        .map(|(n, b, _)| (*n, *b))
        .collect();

    let mut field_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for (name, boost) in boosts {
        let field = schema.get_field(name).ok()?;
        // 短语按该字段的 analyzer 切分（jieba 路径），保证与索引端 token 一致
        let tokens = analyze_for_field(FieldKind::Jieba, phrase);
        // PhraseQuery 需 ≥2 个 term（tantivy 断言），且 token 需在该字段可达
        if tokens.len() < 2 {
            continue;
        }
        let terms: Vec<Term> = tokens
            .iter()
            .map(|t| Term::from_field_text(field, t))
            .collect();
        let mut pq = tantivy::query::PhraseQuery::new(terms);
        pq.set_slop(Self::PHRASE_SLOP);
        field_clauses.push((Occur::Should, Box::new(BoostQuery::new(Box::new(pq), boost))));
    }

    if field_clauses.is_empty() {
        None
    } else {
        Some(Box::new(BooleanQuery::new(field_clauses)))
    }
}

    /// 构建**宽松 OR** 兜底查询：所有 term × 所有字段，纯 OR，无 msm。
    ///
    /// # 为什么不能用 QueryParser（1B 调查发现的既有 bug）
    ///
    /// 旧实现把**原始查询串**交给 `QueryParser`。中文查询通常无空格，
    /// QueryParser 将其视为**单个词** → 字段 analyzer 切出 N 个 token →
    /// tantivy 对"单个查询词产出的多 token"构建 **`PhraseQuery` slop=0**
    /// （要求全部 token 按原序连续出现）→ 长中文查询几乎必然零命中。
    ///
    /// 实测（`long_chinese_query_should_recall_via_fallback`）：
    /// 查询「缓存击穿和缓存穿透这两个概念有什么区别分别怎么解决」→
    /// 兜底产出 `PhraseQuery[缓存,击穿,和,缓存,穿透,...,解决] slop=0`，
    /// 而文档只含"缓存击穿"连续 → `hits=[]`，兜底形同虚设。
    /// 这正是通用语料 `semantic` 组 8/10 零召回的主要成因。
    ///
    /// 本函数直接用**已分词的 terms**（来自 `segment_query_terms`）构建 OR，
    /// 语义才是真正的"宽松 OR"：命中任一词即召回。
    fn build_loose_or_query(terms: &[String]) -> Box<dyn Query> {
        let schema = Self::schema();
        // boost/类别统一读 FIELD_BOOSTS（1C-b：消除 4 处硬编码漂移）
        let fields: Vec<(Field, f32, FieldKind)> = FIELD_BOOSTS
            .iter()
            .map(|(name, boost, kind)| {
                (schema.get_field(name).expect("BM25 schema 字段缺失"), *boost, *kind)
            })
            .collect();

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for term in terms {
            let ident_toks = analyze_for_field(FieldKind::Identifier, term);
            let jieba_alive = term.len() < JIEBA_MAX_TOKEN_BYTES;
            for (field, boost, kind) in &fields {
                let toks: Vec<String> = match kind {
                    FieldKind::Jieba => {
                        if jieba_alive {
                            vec![term.clone()]
                        } else {
                            Vec::new()
                        }
                    }
                    FieldKind::Identifier => ident_toks.clone(),
                };
                if toks.is_empty() {
                    continue;
                }
                let mut field_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(toks.len());
                for tok in &toks {
                    let tq = TermQuery::new(
                        Term::from_field_text(*field, tok),
                        IndexRecordOption::WithFreqsAndPositions,
                    );
                    field_clauses.push((Occur::Should, Box::new(tq)));
                }
                let field_q: Box<dyn Query> = if field_clauses.len() == 1 {
                    field_clauses.pop().unwrap().1
                } else {
                    Box::new(BooleanQuery::new(field_clauses))
                };
                clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(field_q, *boost)),
                ));
            }
        }

        if clauses.is_empty() {
            // 全部 term 均不可索引 → 零文档语义（与 build_msm_query 一致）
            return Box::new(BooleanQuery::new(vec![]));
        }
        // 纯 OR：BooleanQuery 默认 msm=1（纯 SHOULD）→ 命中任一子句即召回
        Box::new(BooleanQuery::new(clauses))
    }

    /// 执行查询并收集结果（公共逻辑：读取 doc 字段 + BM25 分数归一化到 [0,1]）。
    fn collect_hits(
        searcher: &Searcher,
        query: Box<dyn Query>,
        top_k: u32,
    ) -> Result<Vec<SearchHit>, String> {
        let schema = Self::schema();
        let text_field = schema.get_field("text").unwrap();
        let display_text_field = schema.get_field("display_text").unwrap();
        let doc_name_field = schema.get_field("doc_name").unwrap();
        let chunk_index_field = schema.get_field("chunk_index").unwrap();
        let symbol_name_field = schema.get_field("symbol_name").unwrap();
        let symbol_kind_field = schema.get_field("symbol_kind").unwrap();
        let chunk_type_field = schema.get_field("chunk_type").unwrap();
        let tags_field = schema.get_field("tags").unwrap();
        let chunk_id_field = schema.get_field("chunk_id").unwrap();
        let doc_id_field = schema.get_field("doc_id").unwrap();
        let version_id_field = schema.get_field("version_id").unwrap();

        let collector = TopDocs::with_limit(top_k as usize).order_by_score();
        let top_docs = searcher
            .search(&query, &collector)
            .map_err(|e| format!("BM25 检索失败: {}", e))?;

        let mut hits = Vec::with_capacity(top_docs.len());
        let mut raw_scores: Vec<f32> = Vec::with_capacity(top_docs.len());

        // 第一遍：收集原始分数和文档数据
        for (score, doc_address) in &top_docs {
            let doc = searcher
                .doc::<TantivyDocument>(*doc_address)
                .map_err(|e| format!("读取 BM25 文档失败: {}", e))?;

            let doc_name = doc
                .get_first(doc_name_field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let text = doc
                .get_first(display_text_field)
                .and_then(|v| v.as_str())
                .or_else(|| {
                    // 旧索引（无 display_text）回退到 text 字段，避免读到纯正文而丢失标题上下文
                    doc.get_first(text_field).and_then(|v| v.as_str())
                })
                .unwrap_or("")
                .to_string();
            let chunk_index = doc
                .get_first(chunk_index_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let symbol_name = doc
                .get_first(symbol_name_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let symbol_kind = doc
                .get_first(symbol_kind_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let chunk_type = doc
                .get_first(chunk_type_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            // 🟠 M9：tags 字段（schema v5 起存在；JSON 数组字符串）
            let tags = doc
                .get_first(tags_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let chunk_id = doc
                .get_first(chunk_id_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let doc_id = doc
                .get_first(doc_id_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let version_id = doc
                .get_first(version_id_field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());

            raw_scores.push(*score as f32);
            hits.push(SearchHit {
                text,
                doc_name,
                doc_id,
                version_id,
                chunk_id,
                chunk_index,
                score: 0.0, // 占位，第二遍归一化后填入
                score_vec: 0.0,
                score_bm25: 0.0,
                path_json: None,
                sentence_window: None,
                symbol_name,
                symbol_kind,
                chunk_type,
                tags,
                // Phase 0C：BM25 schema 不存 provenance（省索引体积）；融合时以向量路为准
                source_kind: None,
                converter: None,
                page_start: None,
                page_end: None,
                source_spans: None,
                // 同上：BM25 schema 不存表头列名（表头本就在 text 中，BM25 已可命中列名）
                table_headers: None,
                score_rerank: None,
                query_sources: Vec::new(),
            });
        }

        // 第二遍：将 BM25 分数归一化到 [0, 1]，基于最高分动态缩放
        let max_score = raw_scores.iter().cloned().fold(0.0f32, f32::max);
        let normalize_factor = if max_score > 0.0 { 1.0 / max_score } else { 0.0 };
        for (i, hit) in hits.iter_mut().enumerate() {
            let normalized = (raw_scores[i] * normalize_factor).min(1.0);
            hit.score = normalized;
            hit.score_bm25 = normalized;
        }

        Ok(hits)
    }

    /// 删除指定文档的所有块（解决 C3：通过 doc_name 精确删除）
    ///
    /// 返回实际删除的文档（chunk）数，调用方可据此判断是否真的删除了数据，
    /// 避免对从未索引的文档误更新元数据。
    pub fn delete_document(&self, doc_name: &str) -> Result<usize, String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        // 先统计真实匹配数（`writer.delete_term()` 返回的是 Opstamp，不是删除条数）
        let matched = self.count_documents(doc_name)?;
        let fields = Fields::from_schema(&Self::schema());
        let term = Term::from_field_text(fields.doc_name, doc_name);
        self.write_with_retry("删除提交", move |writer| {
            writer.delete_term(term.clone());
            Ok(())
        })?;
        if matched > 0 {
            log::info!("[bm25] 删除文档 '{}': 删除了 {} 条", doc_name, matched);
        }
        Ok(matched)
    }

    /// **批量**删除多个文档（**一次 commit**）。
    ///
    /// 对账式全量里"已删除文件 / 内容变为 0 chunk / 整文件跳过"可能成批出现；
    /// 逐个 `delete_document` 会变成 N 次 commit（Windows 上文件锁竞争放大），
    /// 这里把所有 `delete_term` 合并进同一次提交。返回值为匹配到的文档数（尽力而为，
    /// 不逐个 count —— 调用方只需"已删除"的语义，计数由文件清单维护）。
    pub fn delete_documents_batch(&self, doc_names: &[String]) -> Result<(), String> {
        if doc_names.is_empty() {
            return Ok(());
        }
        let fields = Fields::from_schema(&Self::schema());
        let terms: Vec<Term> = doc_names
            .iter()
            .map(|name| Term::from_field_text(fields.doc_name, name))
            .collect();
        self.write_with_retry("批量删除提交", move |writer| {
            for term in &terms {
                writer.delete_term(term.clone());
            }
            Ok(())
        })
    }

    /// 统计某个 doc_name 下的 chunk 数（只读，用缓存 reader，调用后即释放）。
    fn count_documents(&self, doc_name: &str) -> Result<usize, String> {
        let schema = Self::schema();
        let field = schema.get_field("doc_name").expect("BM25 schema 字段缺失");
        let query = TermQuery::new(
            Term::from_field_text(field, doc_name),
            IndexRecordOption::Basic,
        );
        let reader = self.get_reader()?;
        // searcher 只在本函数内使用，返回前随 reader clone 一并释放，
        // 避免把 mmap 句柄带进随后的写入/merge。
        let searcher = reader.searcher();
        searcher
            .search(&query, &Count)
            .map_err(|e| format!("统计 BM25 待删除文档数失败: {}", e))
    }

    /// 清空索引
    ///
    /// 直接删除整个目录再重建，比逐文件删除快得多。
    ///
    /// 失败必须向上传播（调用方据此中止全量重建）：旧实现调用方 `let _ = clear()`
    /// 吞掉错误，残留的旧索引会被后续 add 叠加，导致同一文件重复入库。
    pub fn clear(&self) -> Result<(), String> {
        // 串行化写入：防止与 add_documents / delete_document 并发操作同一索引目录
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        // 1) 先丢弃 writer 并等后台 merge 收敛：否则它持有目录句柄、
        //    且可能在删除后继续写 `.managed.json`
        self.invalidate_reader();
        self.reset_writer();
        // 2) 删除目录（带重试：Windows 上刚关闭的 mmap 文件会短暂不可删）
        let path = Path::new(&self.index_path);
        if path.exists() {
            remove_dir_all_with_retry(path)
                .map_err(|e| format!("删除 BM25 目录失败: {}", e))?;
        }
        fs::create_dir_all(path).map_err(|e| format!("重建 BM25 目录失败: {}", e))?;
        // 3) 重建 Index 并原子写版本标记，最后替换长驻句柄
        let index = Index::create_in_dir(&self.index_path, Self::schema())
            .map_err(|e| format!("重建 BM25 索引失败: {}", e))?;
        Self::register_tokenizers(&index);
        write_schema_marker(path)?;
        *self.index.write().unwrap_or_else(|e| e.into_inner()) = index;
        self.invalidate_reader();
        Ok(())
    }
}

/// 查询词切分：jieba 中文切词 + 英文/数字 token 化 + 停用词过滤 + 去重。
///
/// 供 [`Bm25Index::search_with_plan`] 使用，与索引侧分词器对齐：
/// - CJK 文本 → jieba 词（与 text/title/heading 字段一致）
/// - ASCII 连续字母数字 → 单个 token（与 text 字段及 symbol 字段小写化一致）
/// - 过滤中英文常见停用词，避免"的/是/the/and"等虚词占据 msm 命中配额
///
/// 下划线标识符（如 `lru_cache`）会被拆为 `lru`/`cache`：符号名整体匹配
/// 由符号路召回（`QueryPlan.symbols`）兜底，此处保持与 text 字段切分一致。
fn segment_query_terms(query: &str) -> Vec<String> {
    let jieba = JIEBA.get_or_init(|| {
        log::info!("[bm25] 初始化 Jieba 中文分词...");
        jieba_rs::Jieba::new()
    });
    let mut terms: Vec<String> = Vec::new();
    for (text, _, _) in segment_text(query, jieba) {
        let t = text.trim();
        if t.is_empty() || is_stopword(t) {
            continue;
        }
        // 索引侧分词器（chinese_text_analyzer / identifier_analyzer）均挂 LowerCaser，
        // TermQuery 必须用小写词才能命中（如 "ParseJSON" → "parsejson"）；CJK 词不受影响。
        let lower = t.to_lowercase();
        if !terms.iter().any(|s| s == &lower) {
            terms.push(lower);
        }
    }
    terms
}

/// 中英文常见停用词（保守清单：仅过滤无实义的虚词，避免误伤技术词汇）。
fn is_stopword(term: &str) -> bool {
    const STOPWORDS: &[&str] = &[
        // 中文虚词
        "的", "了", "是", "在", "和", "与", "及", "或", "并", "这", "那", "而", "之", "也", "都",
        "就", "很", "又", "被", "把", "对", "为", "于", "以", "其", "如", "若",
        // 英文虚词（小写化后比较）
        "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "is", "are", "was", "were",
        "be", "been", "with", "as", "at", "by", "it", "its", "this", "that", "these", "those",
        "from", "into", "about", "which", "what", "how", "when", "where", "why", "who",
        "can", "could", "will", "would", "should", "may", "might", "must", "not", "no", "yes",
    ];
    STOPWORDS.contains(&term.to_lowercase().as_str())
}

/// 转义 Tantivy QueryParser 特殊字符，防止用户输入含特殊符号时解析失败。
fn escape_query(input: &str) -> String {
    let special_chars = [
        '+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '"', '~', '*', '?', ':', '\\',
        '/',
    ];
    let mut output = String::with_capacity(input.len());
    for c in input.chars() {
        if special_chars.contains(&c) {
            output.push('\\');
        }
        output.push(c);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &str, doc_name: &str, idx: u32, text: &str) -> DocumentChunk {
        DocumentChunk {
            id: id.to_string(),
            doc_id: None,
            version_id: None,
            doc_name: doc_name.to_string(),
            chunk_index: idx,
            text: text.to_string(),
            path_depth: None,
            path_json: None,
            sentence_window: None,
            symbol_name: None,
            symbol_kind: None,
            embedding_text: None,
            chunk_type: None,
            source_kind: None,
            converter: None,
            page_start: None,
            page_end: None,
            source_spans: None,
            table_headers: None,
            doc_title: None,
            tags: None,
        }
    }

    /// P1 回归：`delete_document` 必须返回**真实删除的文档（chunk）数**，
    /// 而非 `writer.delete_term()` 的 Opstamp（操作戳）——原实现把操作戳当
    /// 「删除条数」返回，导致单文件删除时 chunk_delta 元数据被扣成 0、
    /// 整个知识库显示被清空。
    #[test]
    fn delete_document_returns_real_count_not_opstamp() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建 BM25 索引失败");

        // 两个文档：a.txt 3 个 chunk、b.txt 2 个 chunk
        let chunks = vec![
            chunk("a1", "a.txt", 0, "Alpha 第一段内容"),
            chunk("a2", "a.txt", 1, "Alpha 第二段内容"),
            chunk("a3", "a.txt", 2, "Alpha 第三段内容"),
            chunk("b1", "b.txt", 0, "Beta 唯一段"),
            chunk("b2", "b.txt", 1, "Beta 第二段"),
        ];
        idx.add_documents(&chunks).expect("写入 BM25 失败");

        // 删除 a.txt：必须只返回 3（a.txt 的 chunk 数），绝不是索引操作戳（≥5）
        let deleted = idx.delete_document("a.txt").expect("删除 a.txt 失败");
        assert_eq!(deleted, 3, "delete_document 应返回该文档的真实 chunk 数，而非操作戳");

        // b.txt 不受影响：仍可精确删除，返回 2
        let deleted_b = idx.delete_document("b.txt").expect("删除 b.txt 失败");
        assert_eq!(deleted_b, 2, "b.txt 的 chunk 应完整保留并可精确删除");

        // 已删除/不存在的文档返回 0（幂等，不污染元数据）
        let again = idx.delete_document("a.txt").expect("重复删除应成功");
        assert_eq!(again, 0, "已删除文档再次删除应返回 0");
        let missing = idx.delete_document("never-existed.txt").expect("删除不存在文档应成功");
        assert_eq!(missing, 0, "不存在文档删除应返回 0");
    }

    /// 删除只影响目标文档：同库其他文档的检索仍命中（doc_name 精确匹配语义）。
    #[test]
    fn delete_document_leaves_other_docs_searchable() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建 BM25 索引失败");
        idx.add_documents(&[
            chunk("x1", "keep.txt", 0, "保留文档内容 独特词汇甲"),
            chunk("y1", "drop.txt", 0, "被删文档内容 独特词汇乙"),
        ])
        .expect("写入 BM25 失败");

        assert_eq!(idx.delete_document("drop.txt").unwrap(), 1);
        // 删除后 keep.txt 仍可检索
        let hits = idx
            .search_with_plan("独特词汇甲", 5, 0.6)
            .expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "keep.txt"),
            "删除 drop.txt 后 keep.txt 必须仍可检索（不能被连带删除）"
        );
        assert!(
            !hits.iter().any(|h| h.doc_name == "drop.txt"),
            "drop.txt 的 chunk 必须已被删除"
        );
    }

    // ─── 阶段 A/B 回归：整篇替换 / 批量替换 / 长驻 writer / 路径锁 ───

    /// `replace_documents` 必须「先删后加」一次完成：重复调用不产生重复 chunk。
    /// （旧实现 delete+add 两次提交，重试/失败窗口里会出现重复或缺失）
    #[test]
    fn replace_documents_is_idempotent() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建 BM25 索引失败");

        let v1 = vec![chunk("a1", "a.txt", 0, "第一版 苹果 香蕉")];
        idx.replace_documents("a.txt", &v1).expect("首次替换失败");
        assert_eq!(idx.count_documents("a.txt").unwrap(), 1);

        // 重放同一批（模拟 commit 失败后的重试）：不能变成 2 条
        idx.replace_documents("a.txt", &v1).expect("重放替换失败");
        assert_eq!(idx.count_documents("a.txt").unwrap(), 1, "重放后不应重复入库");

        // 换成 3 条：旧内容必须消失，只剩新内容
        let v2 = vec![
            chunk("a2", "a.txt", 0, "第二版 苹果"),
            chunk("a3", "a.txt", 1, "第二版 香蕉"),
            chunk("a4", "a.txt", 2, "第二版 樱桃"),
        ];
        idx.replace_documents("a.txt", &v2).expect("替换失败");
        assert_eq!(idx.count_documents("a.txt").unwrap(), 3);
    }

    /// 批量替换：多个文档一次 commit，互不串数据。
    #[test]
    fn replace_documents_batch_replaces_each_doc() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建 BM25 索引失败");

        idx.add_documents(&[
            chunk("a1", "a.txt", 0, "旧内容 A"),
            chunk("b1", "b.txt", 0, "旧内容 B"),
            chunk("c1", "c.txt", 0, "不该被动的 C"),
        ])
        .expect("写入失败");

        let items = vec![
            ("a.txt".to_string(), vec![chunk("a2", "a.txt", 0, "新内容 A")]),
            (
                "b.txt".to_string(),
                vec![chunk("b2", "b.txt", 0, "新内容 B1"), chunk("b3", "b.txt", 1, "新内容 B2")],
            ),
        ];
        idx.replace_documents_batch(&items).expect("批量替换失败");

        assert_eq!(idx.count_documents("a.txt").unwrap(), 1);
        assert_eq!(idx.count_documents("b.txt").unwrap(), 2);
        assert_eq!(idx.count_documents("c.txt").unwrap(), 1, "未参与替换的文档不能被删除");

        let hits = idx.search_with_plan("新内容", 10, 0.6).expect("检索失败");
        assert!(hits.iter().any(|h| h.doc_name == "a.txt"));
        assert!(hits.iter().any(|h| h.doc_name == "b.txt"));
    }

    /// 关闭后重新打开必须能看到已提交数据（`.managed.json` 持久化正确）。
    /// 这直接覆盖「commit 后 writer 被丢弃、merge 未收敛」的历史问题。
    #[test]
    fn reopen_sees_committed_documents() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().to_string_lossy().to_string();
        {
            let idx = Bm25Index::create(&path).expect("创建失败");
            idx.replace_documents("doc.txt", &[chunk("d1", "doc.txt", 0, "持久化验证关键词")])
                .expect("写入失败");
        } // drop：等待 merge 收敛
        let idx = Bm25Index::open(&path).expect("重新打开失败");
        assert_eq!(idx.count_documents("doc.txt").unwrap(), 1, "重新打开后数据应仍在");
        let hits = idx.search_with_plan("持久化验证关键词", 5, 0.6).expect("检索失败");
        assert!(hits.iter().any(|h| h.doc_name == "doc.txt"));
    }

    /// clear 后再写入必须可用（目录被重建、长驻 Index 被替换）。
    #[test]
    fn clear_then_write_works() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk("x1", "x.txt", 0, "清理前内容")]).expect("写入失败");
        idx.clear().expect("清空失败");
        assert_eq!(idx.count_documents("x.txt").unwrap(), 0, "清空后不应有数据");

        idx.replace_documents("y.txt", &[chunk("y1", "y.txt", 0, "清空后新内容")])
            .expect("清空后写入失败");
        assert_eq!(idx.count_documents("y.txt").unwrap(), 1);
    }

    /// 同一实例被多线程并发写入时，write_lock 必须串行化（不丢 data、不重复）。
    #[test]
    fn concurrent_writes_on_same_instance_are_serialized() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Arc::new(Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败"));

        let mut handles = Vec::new();
        for tid in 0..4 {
            let idx = Arc::clone(&idx);
            handles.push(std::thread::spawn(move || {
                for round in 0..5 {
                    let doc = format!("doc-{}.txt", tid);
                    let chunks = vec![
                        chunk(&format!("{}-{}-0", doc, round), &doc, 0, "并发写入内容"),
                        chunk(&format!("{}-{}-1", doc, round), &doc, 1, "并发写入内容二"),
                    ];
                    idx.replace_documents(&doc, &chunks).expect("并发替换失败");
                }
            }));
        }
        for h in handles {
            h.join().expect("线程 panic");
        }
        // 每个 doc 无论写了几轮，最终都只保留最后一轮的 2 条
        for tid in 0..4 {
            let doc = format!("doc-{}.txt", tid);
            assert_eq!(idx.count_documents(&doc).unwrap(), 2, "{} 的 chunk 数异常", doc);
        }
    }

    /// 路径写锁必须按目录共享（大小写/尾斜杠不同也命中同一把锁）。
    #[test]
    fn path_write_lock_is_shared_per_directory() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let p1 = dir.path().to_string_lossy().to_string();
        let p2 = format!("{}{}", p1, std::path::MAIN_SEPARATOR);
        let a = path_write_lock(&p1);
        let b = path_write_lock(&p2);
        assert!(Arc::ptr_eq(&a, &b), "同一目录必须共享写锁");
    }

    // ─── Phase 1A 测试：字段 Analyzer 契约与 IdentClause ───

    /// 构造带 `symbol_name` 的代码 chunk（`chunk()` 默认 None）。
    fn code_chunk(id: &str, doc_name: &str, symbol: &str, text: &str) -> DocumentChunk {
        let mut c = chunk(id, doc_name, 0, text);
        c.symbol_name = Some(symbol.to_string());
        c.symbol_kind = Some("function".to_string());
        c
    }

    /// 用真实 `TextAnalyzer` 提取 token（与索引端完全同链路），供契约对比。
    fn analyzer_tokens(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().text.clone());
        }
        out
    }

    /// **契约钉死**：`analyze_for_field` 必须与索引端 `TextAnalyzer` 逐 token 等价。
    ///
    /// 这是 Phase 1A 的核心不变式——查询端与索引端分词规则一旦漂移，
    /// `TermQuery` 就永远匹配不到已索引的 token（且不会报错，只是静默漏召回）。
    #[test]
    fn analyze_for_field_matches_index_side() {
        // 覆盖中英混合、下划线、超长 token（触发 RemoveLongFilter）、大小写
        let cases = [
            "如何使用 Spring Boot 集成 Redis 缓存",
            "lru_cache 与 knowledge_base 的区别",
            "parseJSONResponse 在哪定义",
            "这是一个非常长的中文词组用于测试长度过滤是否生效的场景说明文字啊", // >40 字节
            "Mixed 中英文 TOKEN Case 2024 处理",
        ];
        for text in cases {
            let mine = analyze_for_field(FieldKind::Jieba, text);
            let theirs = analyzer_tokens(&mut chinese_text_analyzer(), text);
            assert_eq!(mine, theirs, "Jieba 契约漂移: {:?}", text);

            let mine_id = analyze_for_field(FieldKind::Identifier, text);
            let theirs_id = analyzer_tokens(&mut identifier_analyzer(), text);
            assert_eq!(mine_id, theirs_id, "Identifier 契约漂移: {:?}", text);
        }
    }

    /// identifier 分词必须把下划线标识符保留为**单个 token**。
    #[test]
    fn analyze_for_field_identifier_keeps_underscore() {
        assert_eq!(
            analyze_for_field(FieldKind::Identifier, "lru_cache"),
            vec!["lru_cache"]
        );
        assert_eq!(
            analyze_for_field(FieldKind::Identifier, "knowledge_base"),
            vec!["knowledge_base"]
        );
        // 对照：jieba 路径会拆开（这正是旧实现的缺陷来源）
        assert_eq!(
            analyze_for_field(FieldKind::Jieba, "lru_cache"),
            vec!["lru", "cache"]
        );
    }

    /// **IdentClause 的 CJK 守卫**：汉字在 identifier 分词下逐字成 token，
    /// 不过滤会让任何含"如"字的文档被召回（海量噪声）。
    #[test]
    fn ident_clause_ignores_cjk_single_chars() {
        // 纯中文查询 → 无 ASCII 标识符 → IdentClause 不启用
        assert!(identifier_query_tokens("如何解决缓存击穿问题").is_empty());
        assert!(identifier_query_tokens("机器学习模型训练").is_empty());
        // 混合查询 → 只保留 ASCII 标识符，CJK 单字全部被过滤
        assert_eq!(
            identifier_query_tokens("lru_cache 如何用"),
            vec!["lru_cache"]
        );
        assert_eq!(
            identifier_query_tokens("使用 knowledge_base 做笔记"),
            vec!["knowledge_base"]
        );
        // 单字符 ASCII 也不保留（长度 ≥2 守卫）
        assert!(identifier_query_tokens("a 如何").is_empty());
    }

    /// **IdentClause 停用词守卫**（code review 修复）：与 `segment_query_terms` 同口径。
    ///
    /// 否则 `how` 会让 IdentClause 去匹配 `file_path`，把 `how_to.md` 之类无关文档召进来。
    /// 注意停用词表是**保守清单**（`is_stopword`）：只滤无实义虚词，
    /// `does`/`work` 不在表内 → 保留，测试不得臆造表外词。
    #[test]
    fn ident_clause_filters_stopwords() {
        // 表内停用词必须被剔除（how/the/is 均在 STOPWORDS 中）
        let toks = identifier_query_tokens("how does rrf work");
        assert!(!toks.contains(&"how".to_string()), "how 是停用词应被剔除: {:?}", toks);
        assert!(!toks.contains(&"the".to_string()), "the 是停用词应被剔除");
        // 表外的实义/半实义词保留（does/work 不在保守清单中）
        assert!(toks.contains(&"rrf".to_string()), "实词 rrf 应保留: {:?}", toks);
        // 与 CoreClause 口径一致：segment_query_terms 也会滤掉 how
        let core_terms = segment_query_terms("how does rrf work");
        assert!(!core_terms.iter().any(|t| t == "how"), "CoreClause 同样滤 how");
        // 两端停用词过滤结果必须一致（口径统一是本次修复的目的）
        assert_eq!(
            toks,
            vec!["does", "rrf", "work"],
            "IdentClause 停用词过滤应与 segment_query_terms 同口径"
        );
        // 中文停用词（的/了/是）本就被 CJK 过滤，双重保险
        assert!(identifier_query_tokens("的知识").is_empty());
    }

    /// **IdentClause 去重**（code review 修复）：重复标识符只保留一次，
    /// 避免 IdentClause 对同一 token 重复计分抬高其权重。
    #[test]
    fn ident_clause_dedups_repeated_tokens() {
        let toks = identifier_query_tokens("lru_cache 和 lru_cache 的区别");
        assert_eq!(toks, vec!["lru_cache"], "重复 token 应去重: {:?}", toks);
    }

    /// **超长 term 不得使正常词的召回失效**（code review 修复）。
    ///
    /// 索引端 `RemoveLongFilter` 已丢弃超长 token（jieba 字段 40 字节 /
    /// identifier 字段 120 字节）。若查询端仍把死 term 算进 `min_should` 分母，
    /// 严格 msm 会永不可达 → 只能靠宽松兜底，精度退化。
    ///
    /// ⚠ 用 **>120 字节** 的 term（两种 analyzer 都会丢弃），而不是 50 字节——
    /// 50 字节 term 仍会被 identifier 字段保留（上限 120），根本进不了"剔除"分支，
    /// 测试会靠宽松兜底**误通过**（review 发现原测试即为此缺陷）。
    #[test]
    fn oversized_terms_are_dropped_from_msm_denominator() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk(
            "o1",
            "o.md",
            0,
            "缓存击穿的处理方案与实践",
        )])
        .expect("写入失败");

        let long_term = "a".repeat(130); // > IDENT_MAX_TOKEN_BYTES(120)，两种 analyzer 均丢弃
        let query = format!("{} 缓存击穿", long_term);
        let hits = idx.search_with_plan(&query, 10, 0.6).expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "o.md"),
            "死 term 不应使正常词的 msm 配额失效（召回归零说明分母未剔除），hits={:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **关键边界：全部 term 超长 → 必须匹配零文档，绝不能匹配全部**。
    ///
    /// `build_msm_query` 在 `per_term` 为空时返回空 `BooleanQuery`。
    /// 若 tantivy 对其返回"匹配所有文档"，垃圾查询会拿到随机 top-k
    /// **且不触发宽松兜底**（hits 非空）——这是最危险的静默错误。
    /// 已核对 `boolean_weight.rs`：空子句 + msm=0 → `Ignored` + 空 must → `EmptyScorer`。
    #[test]
    fn all_oversized_terms_return_no_docs_not_all_docs() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[
            chunk("x1", "alpha.md", 0, "缓存击穿的处理方案"),
            chunk("x2", "beta.md", 0, "索引元数据的持久化方式"),
        ])
        .expect("写入失败");

        // 两个 term 都 >120 字节 → 全部死掉 → per_term 为空
        let q = format!("{} {}", "b".repeat(130), "c".repeat(130));
        let hits = idx.search_with_plan(&q, 10, 0.6).expect("检索失败");
        assert!(
            hits.is_empty(),
            "全部 term 超长时应返回零文档（空 BooleanQuery 语义），\
             若返回 {} 条说明匹配了全部文档——垃圾查询会拿到随机结果",
            hits.len()
        );
    }

    /// **超长 term 触发宽松兜底后仍能召回**（端到端：死 term 不应让查询彻底落空）。
    #[test]
    fn oversized_query_still_recovers_via_loose_fallback() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk("r1", "rec.md", 0, "向量检索与关键词检索的融合方式")])
            .expect("写入失败");

        let q = format!("{} 向量检索", "d".repeat(130));
        let hits = idx.search_with_plan(&q, 10, 0.6).expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "rec.md"),
            "含死 term 的查询应通过宽松 OR 兜底召回正常词，hits={:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **1B 调查：长中文自然语言查询为何零召回**（通用语料 qg002 复现）。
    ///
    /// qg002「缓存击穿和缓存穿透这两个概念有什么区别分别怎么解决」在通用语料上
    /// `hits=0`，但文档含"缓存击穿"，宽松 OR 兜底理应命中——本测试定位断在哪一环。
    #[test]
    fn long_chinese_query_should_recall_via_fallback() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk(
            "x1",
            "tech/Redis缓存设计指南.md",
            0,
            "缓存击穿是某个热点 key 过期的瞬间，大量并发请求同时打到数据库。应对方式是互斥锁和逻辑过期。",
        )])
        .expect("写入失败");

        // 与 qg002 同形：多词长中文自然语言查询
        let q = "缓存击穿和缓存穿透这两个概念有什么区别分别怎么解决";
        let terms = segment_query_terms(q);
        println!("[debug] terms({}) = {:?}", terms.len(), terms);

        // 直接暴露兜底解析错误（1A 的"静默返回"会掩盖真实失败原因）
        let index = idx.index();
        let parser = Bm25Index::build_query_parser(&index);
        match parser.parse_query(&escape_query(q)) {
            Ok(lq) => println!("[debug] 兜底解析 OK: {:?}", lq),
            Err(e) => println!("[debug] ❌ 兜底解析失败: {}", e),
        }

        let hits = idx.search_with_plan(q, 10, 0.6).expect("检索失败");
        println!("[debug] hits = {:?}", hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>());
        assert!(
            hits.iter().any(|h| h.doc_name == "tech/Redis缓存设计指南.md"),
            "含'缓存击穿'的文档必须被长中文查询召回（严格或兜底任一路径），\
             terms={:?} hits={:?}",
            terms,
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **Phase 1A 核心修复**：含下划线标识符的多词查询必须命中 identifier 字段。
    ///
    /// 旧实现：`segment_query_terms` 把 `lru_cache` 拆成 `lru`/`cache`，
    /// `TermQuery(symbol_name, "lru")` 永远匹配不到索引里的 `lru_cache` → 漏召回。
    /// 新实现：IdentClause 用整串查询重新做 identifier 分析 → 命中。
    #[test]
    fn msm_path_matches_underscore_identifier() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");

        // 正文刻意不含任何查询词 → CoreClause 必然不满足 msm（min_should=2），
        // 命中只能来自 IdentClause，从而证明修复生效
        idx.add_documents(&[code_chunk(
            "c1",
            "src/cache_utils.rs",
            "lru_cache",
            "这是一个关于缓存机制的说明文档",
        )])
        .expect("写入失败");

        // ≥2 词 → 走 msm 路径（单/零词走 QueryParser，本测试不覆盖）
        let hits = idx
            .search_with_plan("lru_cache 用法", 10, 0.6)
            .expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "src/cache_utils.rs"),
            "含下划线标识符的查询必须命中 symbol_name 字段（Phase 1A 修复），实际: {:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// `file_path` 字段同样受益于 IdentClause（路径含下划线标识符）。
    #[test]
    fn msm_path_matches_identifier_field() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");

        idx.add_documents(&[chunk(
            "n1",
            "notes/knowledge_base.md",
            0,
            "这是一篇读书笔记",
        )])
        .expect("写入失败");

        let hits = idx
            .search_with_plan("knowledge_base 笔记", 10, 0.6)
            .expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "notes/knowledge_base.md"),
            "含下划线的路径查询必须命中 file_path 字段，实际: {:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **回归保护**：纯中文查询不启用 IdentClause（`identifier_query_tokens` 为空
    /// → `build_msm_query` 走早返回分支，结构与旧实现完全一致），msm 行为不变。
    #[test]
    fn core_clause_behavior_unchanged_for_chinese_query() {
        // 纯中文 → IdentClause 关闭（早返回，外层无 OR 包装）
        assert!(identifier_query_tokens("缓存击穿 如何解决").is_empty());

        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[
            chunk("d1", "a.md", 0, "缓存击穿的原因与解决方案详解"),
            chunk("d2", "b.md", 0, "完全无关的其他主题内容"),
        ])
        .expect("写入失败");

        // 2 词查询 → msm min_should = ceil(2*0.6) = 2，两词须同时命中
        let hits = idx
            .search_with_plan("缓存击穿 解决", 10, 0.6)
            .expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "a.md"),
            "纯中文查询的 msm 行为必须保持不变，实际: {:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
        // 只命中一个词的文档不应进入（msm=2 仍生效）
        assert!(
            !hits.iter().any(|h| h.doc_name == "b.md"),
            "无关文档不应被召回"
        );
    }

    /// **二次分词发散检测**（code review 发现的潜在召回 bug）：
    /// `CoreClause` 对 jieba 字段调用 `analyze_for_field(Jieba, term)`，
    /// 而 `term` 本身已是 jieba token（来自 `segment_query_terms`）。
    ///
    /// 若 jieba 对**孤立 term** 的切分与**原查询上下文**中不同（HMM 未知词场景），
    /// term 会被二次拆开 → `TermQuery` 查的是子词，而索引端存的是整体 token → **永久漏召回**。
    /// 本测试用真实语料词钉死：`analyze_for_field(Jieba, t)` 必须等于 `[t]`。
    #[test]
    fn jieba_terms_are_idempotent_under_reanalysis() {
        // 覆盖：常用词、HMM 可能切分的未知词、英文标识符、混合、长词
        let cases = [
            "缓存击穿",
            "机器学习",
            "深度学习框架",
            "杭研大厦",
            "tokenbudgetvalidator",
            "embedding",
            "索引元数据",
            "分块预算",
            "rrf",
            "跨页语义",
        ];
        for q in cases {
            // 模拟真实查询：先经 segment_query_terms 拿到 term
            let terms = segment_query_terms(q);
            for t in &terms {
                let re = analyze_for_field(FieldKind::Jieba, t);
                assert_eq!(
                    re,
                    vec![t.clone()],
                    "term {:?}（来自查询 {:?}）被二次分词为 {:?} —— \
                     索引端存的是整体 token，二次拆分会导致 TermQuery 永久漏召回",
                    t,
                    q,
                    re
                );
            }
        }
    }

    /// **P0 回归：`segment_text` 的字节偏移必须精确指向原文切片**。
    ///
    /// 旧实现用 `char_indices().nth(i)` 求每个 token 的偏移（O(T×N)），现改为单次
    /// `char_indices()` 游标。本测试把「偏移 → 原文切片」逐 token 钉死：任何越界、
    /// 错位（Format/高亮回溯依赖 from/to）都会在这里失败。
    #[test]
    fn segment_text_offsets_point_at_source_slice() {
        let jieba = JIEBA.get_or_init(jieba_rs::Jieba::new);
        let cases = [
            "函数 parse_json 负责将 JSON 解析为树结构，调用 lru_cache 做缓存。",
            "HashMap<String, Vec<u8>> 与 ＡＩ 混合 文本 12345",
            "no-cjk-pure-ascii: foo_bar(1) => baz",
        ];
        for text in cases {
            let tokens = segment_text(text, jieba);
            assert!(!tokens.is_empty(), "应产出 token: {}", text);
            let mut prev_from = 0usize;
            for (word, from, to) in &tokens {
                assert!(*from < *to, "空区间 token {:?} [{}..{}]", word, from, to);
                assert!(*to <= text.len(), "越界 token {:?} [{}..{}]", word, from, to);
                assert!(
                    text.is_char_boundary(*from) && text.is_char_boundary(*to),
                    "偏移不在字符边界: {:?} [{}..{}]",
                    word,
                    from,
                    to
                );
                // 偏移区间必须落在原文内，且切片非空（全角折叠后 token 文本可能不同，
                // 但区间始终指向原文）
                let slice = &text[*from..*to];
                assert!(!slice.is_empty(), "切片为空: {:?}", word);
                assert!(*from >= prev_from, "token 偏移应单调前进: {:?}", word);
                prev_from = *from;
                // 纯 ASCII 原文段：非全角折叠路径会原样返回 token（LowerCaser 是后续
                // analyzer filter，不在 segment_text 内），因此必须逐字节一致
                if slice.is_ascii() {
                    assert_eq!(word, slice, "ASCII token 应与原文逐字节一致");
                }
            }
        }
    }


    ///
    /// 1B 动态 MSM 后技术语料 Recall@10 0.601→0.573、Zero-hit +2，
    /// 退化查询 q010/q023/q026/q027 从 1.00→0.00。本测试打印它们的
    /// terms 数、QueryType 与 min_should，验证假设：**短查询（n<=5）
    /// 被误判为 NaturalLanguage/Identifier 而走动态表放宽**。
    #[test]
    fn diagnose_degraded_queries_classification() {
        let cases = [
            ("索引元数据是怎么持久化的", "q010 1.00→0.00"),
            ("aggregate_hits 聚合逻辑", "q023 1.00→0.00"),
            ("SCHEMA_VERSION 常量在哪", "q026 1.00→0.00"),
            ("RrfConfig 结构体定义", "q027 1.00→0.00"),
            ("为什么 embedding 后英文 chunk 数量特别多", "q001 0.00→0.50 改善"),
        ];
        for (q, note) in cases {
            let terms = segment_query_terms(q);
            let qt = classify_query_type(q, terms.len());
            let new_ms = dynamic_min_should(terms.len(), qt);
            let old_ms = ((terms.len() as f32) * 0.6).ceil().max(1.0) as u32;
            println!(
                "[diag] n={:<2} qt={:<17} new_ms={} old_ms={} | {} | {:?}",
                terms.len(),
                format!("{:?}", qt),
                new_ms,
                old_ms,
                note,
                q
            );
        }
        // 退化查询的共同点不是"短"，而是**被放宽了**（new_ms < old_ms）——
        // q010 n=6 也退化，故断言"放宽"而非"短"（v1 假设 n<=5 已被证伪）
        for q in [
            "索引元数据是怎么持久化的",
            "aggregate_hits 聚合逻辑",
            "SCHEMA_VERSION 常量在哪",
            "RrfConfig 结构体定义",
        ] {
            let terms = segment_query_terms(q);
            let qt = classify_query_type(q, terms.len());
            let new_ms = dynamic_min_should(terms.len(), qt);
            let old_ms = ((terms.len() as f32) * 0.6).ceil().max(1.0) as u32;
            // 修复后：这些查询必须回到原比例（不再放宽）
            assert_eq!(
                new_ms, old_ms,
                "退化查询 {:?}（n={}, qt={:?}）修复后不得放宽（new={} old={}）",
                q,
                terms.len(),
                qt,
                new_ms,
                old_ms
            );
        }
    }

    /// **1D：显式引号短语启用 PhraseClause，且只增不减**。
    ///
    /// PhraseQuery 强制同字段（跨字段 panic），且 slop 用绝对距离（slop≥2 接受换序），
    /// 故只对**显式双引号**查询启用、逐字段单独构建、作为外层 OR 的 SHOULD 分支。
    #[test]
    fn phrase_clause_enables_for_quoted_query_and_only_adds() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[
            chunk("p1", "a.md", 0, "机器学习模型的训练方法与实践"),
            // 只含部分词、非连续 → 短语不命中，但 core 应仍能召回（只加不减）
            chunk("p2", "b.md", 0, "机器学习的发展历史以及模型压缩技术"),
        ])
        .expect("写入失败");

        // 显式引号 → QueryType::Phrase → PhraseClause 启用
        let quoted = "\"机器学习模型\"";
        assert_eq!(
            classify_query_type(quoted, 4),
            QueryType::Phrase,
            "含双引号应判为 Phrase"
        );
        let hits = idx.search_with_plan(quoted, 10, 0.6).expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "a.md"),
            "连续短语必须命中，hits={:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
        // 只加不减：b.md 虽不满足短语，但 core 分支可召回 → 不因短语被排除
        assert!(
            hits.iter().any(|h| h.doc_name == "b.md"),
            "PhraseClause 是增量分支，不得排除本可由 core 召回的文档，hits={:?}",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **1D：无引号查询不得触发 PhraseClause**（避免普通查询被误加短语约束）。
    #[test]
    fn phrase_clause_not_enabled_without_quotes() {
        assert_ne!(
            classify_query_type("机器学习模型训练", 4),
            QueryType::Phrase,
            "无引号不应判为 Phrase"
        );
        // 引号内不足 2 token → 无法构建 PhraseQuery（tantivy 要求 ≥2 term）
        assert!(
            Bm25Index::build_phrase_clause("\"单\"", &Bm25Index::schema()).is_none(),
            "单 token 短语不应构建 PhraseClause"
        );
        // 无引号 → None
        assert!(
            Bm25Index::build_phrase_clause("机器学习模型", &Bm25Index::schema()).is_none(),
            "无引号不应构建 PhraseClause"
        );
    }

    /// **1D：slop 常量锚点**——默认 0（严格连续）。
    ///
    /// tantivy slop 用绝对距离，slop≥2 即接受词序调换（源码核验
    /// `test_phrase_slop`：文档 "a b" 查询 ["b","a"] slop=1 不中、slop=2 中）。
    /// 中文 jieba 切分顺序不稳定，放宽会引入语义无关召回，故默认 0。
    #[test]
    fn phrase_slop_defaults_to_strict() {
        assert_eq!(
            Bm25Index::PHRASE_SLOP,
            0,
            "slop 默认应为 0（严格连续）；调整须先跑 slop=0/1/2 A/B"
        );
    }

    /// **1D 负例：不存在/畸形短语不得报错或 panic**。
    ///
    /// benchmark 的 qp007 因 `relevant_documents` 为空被 `continue` 跳过
    /// （搜索根本未执行），负例只能由本测试覆盖。风险点：
    /// `PhraseQuery` 跨字段 panic、不足 2 term 断言 panic、未闭合引号解析 panic。
    #[test]
    fn non_existent_and_malformed_phrase_never_panics() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk("n1", "a.md", 0, "缓存击穿的处理方案与实践")])
            .expect("写入失败");

        // 三类风险路径必须全程 Ok（不 panic、不 Err）
        for q in [
            "\"完全不存在的短语词组\"", // 不存在
            "\"单\"",                   // <2 token（PhraseQuery 断言）
            "\"未闭合的引号",            // 未闭合引号
            "\"缓存 击穿\"",             // 短语内含空格
        ] {
            let res = idx.search_with_plan(q, 10, 0.6);
            assert!(
                res.is_ok(),
                "短语查询 {:?} 必须返回 Ok（不得 panic/Err），实际: {:?}",
                q,
                res.err()
            );
        }
    }

    /// **Phase 2 证据测试：全角/连字符是否真的产生索引-查询失配**。
    ///
    /// 调查发现：语料 35352 个全角字符**全是中文标点 `：（）`**，而 `segment_text`
    /// 对标点直接跳过（不产生 token）→ 折叠标点对 BM25 零影响；
    /// 全角字母数字仅 2 处（且在评估文档内）。本测试用具体用例取证，
    /// **避免为不存在的问题做全量重建**。
    #[test]
    fn phase2_fullwidth_and_hyphen_have_no_real_mismatch() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");

        // 场景1：中文标点——索引端跳过标点，查询端也跳过 → 两侧一致
        idx.add_documents(&[chunk("w1", "a.md", 0, "缓存击穿：原因与解决方案（含互斥锁）")])
            .expect("写入失败");
        for q in ["缓存击穿 原因", "缓存击穿：原因", "缓存击穿:原因"] {
            let hits = idx.search_with_plan(q, 10, 0.6).expect("检索失败");
            assert!(
                hits.iter().any(|h| h.doc_name == "a.md"),
                "标点差异不应影响召回（标点不产生 token）: query={:?}",
                q
            );
        }

        // 场景2：连字符词——索引端与查询端共用 segment_text，应一致
        idx.add_documents(&[chunk("w2", "b.md", 0, "使用 bge-small-zh 模型与 src-tauri 构建")])
            .expect("写入失败");
        for q in ["bge-small-zh 模型", "bge small zh", "src-tauri 构建"] {
            let hits = idx.search_with_plan(q, 10, 0.6).expect("检索失败");
            assert!(
                hits.iter().any(|h| h.doc_name == "b.md"),
                "连字符词索引/查询两端应一致（共用 segment_text）: query={:?}",
                q
            );
        }

        // 场景3：全角字母数字——取证（LowerCaser 不折叠宽度，可能失配）
        let idx_tokens = analyze_for_field(FieldKind::Jieba, "ＡＩ 人工智能的发展");
        let half_tokens = analyze_for_field(FieldKind::Jieba, "AI 人工智能");
        println!("[phase2] 全角索引 tokens = {:?}", idx_tokens);
        println!("[phase2] 半角查询 tokens = {:?}", half_tokens);
        let has_full = idx_tokens.iter().any(|t| t.contains('Ａ') || t.contains('ａ'));
        let has_half = half_tokens.iter().any(|t| t == "ai");
        if has_full && has_half {
            println!("[phase2] ⚠ 确认失配：全角 'ＡＩ' 与半角 'AI' 产生不同 token → 2a 有真实价值");
        } else {
            println!("[phase2] ✅ 未观察到全角/半角失配");
        }
        // 本测试目的是取证，不断言失配必然存在
    }

    /// **2d：版本标记必须三组件齐全，且能归因变更组件**。
    ///
    /// 旧实现只有单一 `SCHEMA_VERSION`，无法区分重建原因（schema/analyzer/dict）。
    /// 分离后：升 `ANALYZER_VERSION`（如 2a 全角折叠）即可触发重建且日志指出原因；
    /// **纯查询端改动不写入标记 → 不触发重建**（1A~1D 零重建的机制保障）。
    #[test]
    fn index_version_separates_components_and_attributes_change() {
        let v = index_version();
        // 三组件齐全
        for key in ["schema=", "analyzer=", "dict="] {
            assert!(v.contains(key), "版本标记缺 {} 组件: {}", key, v);
        }
        // 2a 全角折叠已升 analyzer 版本（v3 = 补齐 identifier 路径）
        assert_eq!(
            ANALYZER_VERSION, "3",
            "2a 全角折叠（jieba + identifier 两路径）后 ANALYZER_VERSION 应为 3"
        );

        // 归因：只改 analyzer → 只报 analyzer
        let old = "schema=6;analyzer=1;dict=1";
        let new = index_version();
        assert_eq!(
            changed_components(old, &new),
            vec!["analyzer"],
            "analyzer 升级应只归因到 analyzer"
        );
        // 三组件全不同 → 全部报出
        assert_eq!(
            changed_components("schema=4;analyzer=1;dict=1", "schema=5;analyzer=2;dict=1"),
            vec!["schema", "analyzer"],
            "应报出所有变更组件"
        );
        // 完全一致 → 无变更
        assert!(
            changed_components(&new, &new).is_empty(),
            "版本一致时不应报变更"
        );
        // 旧格式（单一数字）→ schema 变更（格式不兼容触发重建）
        assert!(
            changed_components("5", &new).contains(&"schema"),
            "旧格式标记应被识别为不兼容"
        );
    }

    /// **2d：版本标记文件名变更后，旧索引必须触发重建而非报错**。
    ///
    /// 旧标记 `.schema_v5` 不存在于新代码 → 读不到 → 视为不匹配 → 自动重建。
    /// 这是 2a（analyzer 变更）需要重建的机制路径，必须可用。
    #[test]
    fn old_schema_marker_triggers_rebuild_not_error() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().to_string_lossy().to_string();

        // 模拟旧版索引：有数据但**只有旧标记文件名**
        {
            let idx = Bm25Index::create(&path).expect("创建失败");
            idx.add_documents(&[chunk("old1", "a.md", 0, "旧版本内容")])
                .expect("写入失败");
        } // drop → 释放
        let old_marker = Path::new(&path).join(".schema_v5");
        let new_marker = Path::new(&path).join(INDEX_MARKER);
        // create 已写入新标记 → 删掉它，构造"只有旧标记"的旧版索引现场
        std::fs::remove_file(&new_marker).expect("删除新标记失败");
        std::fs::write(&old_marker, "5").expect("写旧标记失败");
        assert!(
            !new_marker.exists() && old_marker.exists(),
            "测试前提：应只有旧标记 .schema_v5"
        );

        // 打开 → 应自动重建（而非报错），且旧数据被清空
        let idx = Bm25Index::open(&path).expect("旧标记应触发重建而非报错");
        assert!(
            !old_marker.exists(),
            "重建应删除旧标记文件（目录被整体清除）"
        );
        assert!(
            new_marker.exists(),
            "重建后应写入新格式标记 {}",
            INDEX_MARKER
        );
        let written = std::fs::read_to_string(&new_marker).expect("读新标记失败");
        assert_eq!(written.trim(), index_version(), "新标记内容应为当前版本");
        assert_eq!(
            idx.count_documents("a.md").unwrap(),
            0,
            "版本重建后旧数据应被清空（不做迁移）"
        );
    }

    /// **2a 覆盖缺口：identifier 路径也必须折叠全角**（code review 发现）。
    ///
    /// `fold_fullwidth_alnum` 只加在 `segment_text`（jieba 字段），
    /// 而 `symbol_name`/`file_path` 走 `segment_identifiers`——
    /// 若不折叠，**半角查询无法命中全角文件名**（与 2a 要修的是同一类失配）：
    ///   索引 `ＡＩ笔记.md` → segment_identifiers → [`Ａ`,`Ｉ`,...]（全角单字）
    ///   查询 `AI`        → 经 segment_query_terms 折叠为 `ai` → identifier 分析 → `ai`
    ///   → TermQuery(file_path, "ai") 匹配不到 `Ａ`/`Ｉ` → 漏召回
    #[test]
    fn fullwidth_query_matches_halfwidth_identifier_field() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        // 文件名含全角字母（IME 真实场景）
        idx.add_documents(&[chunk("u1", "ＡＩ笔记.md", 0, "关于人工智能的学习笔记")])
            .expect("写入失败");

        // 半角查询必须命中全角文件名（file_path 字段）
        let hits = idx.search_with_plan("AI 笔记", 10, 0.6).expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "ＡＩ笔记.md"),
            "半角查询 'AI' 应命中全角文件名 'ＡＩ笔记.md'（file_path 字段），\
             实际 hits={:?}——segment_identifiers 未折叠全角",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **2a 覆盖缺口：`segment_identifiers` 未折叠全角**（code review 发现）。
    ///
    /// `fold_fullwidth_alnum` 只加在 `segment_text`（jieba 字段 text/title/heading/tags），
    /// 而 `symbol_name`/`file_path` 走 `segment_identifiers`——**同一文档的不同字段
    /// 对全角字符行为不一致**：全角目录名进 file_path 后，半角查询匹配不到。
    ///
    /// 精确隔离：`doc_name = "ＡＩ/notes.md"` → `file_title` 取 `notes`（不含全角）
    /// → title 字段无法掩盖缺口；正文也不含 "ai" → 只有 file_path 能命中。
    #[test]
    fn segment_identifiers_folds_fullwidth_like_segment_text() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        // 全角目录 + ASCII 文件名；正文不含 "ai"
        idx.add_documents(&[chunk("g1", "ＡＩ/notes.md", 0, "这是一个关于笔记的文档")])
            .expect("写入失败");

        // 半角查询必须命中（title=notes 不含 "ai"，正文也不含 → 只可能靠 file_path）
        let hits = idx.search_with_plan("AI", 10, 0.6).expect("检索失败");
        assert!(
            hits.iter().any(|h| h.doc_name == "ＡＩ/notes.md"),
            "半角 'AI' 应命中全角目录 'ＡＩ/notes.md'（file_path 字段），\
             实际 hits={:?}——segment_identifiers 未折叠全角，与 segment_text 行为不一致",
            hits.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **2a 核心证据：全角查询命中半角文档（TDD —— 修复前必须失败）**。
    ///
    /// 真实场景：中文 IME 输入全角 `ＡＩ`，文档写半角 `AI`。
    /// 单 term 查询走 QueryParser 路径（`terms.len()<=1` **不触发宽松兜底**），
    /// 故失配时**彻底零召回**、无任何补救——这是 2a 最严重的失败形态。
    ///
    /// 修复：`segment_text` 的 ASCII 分支折叠全角字母数字（FF10-FF19/FF21-FF3A/FF41-FF5A）。
    #[test]
    fn fullwidth_query_matches_halfwidth_document() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        idx.add_documents(&[chunk("f1", "ai.md", 0, "AI 技术的发展与应用")])
            .expect("写入失败");

        // 对照：半角查询必然命中
        let half = idx.search_with_plan("AI", 10, 0.6).expect("检索失败");
        assert!(
            half.iter().any(|h| h.doc_name == "ai.md"),
            "半角查询应命中（对照组）"
        );

        // 全角查询必须同样命中（修复前此处失败）
        let full = idx.search_with_plan("ＡＩ", 10, 0.6).expect("检索失败");
        assert!(
            full.iter().any(|h| h.doc_name == "ai.md"),
            "全角查询 'ＡＩ' 应命中半角文档 'AI'（IME 真实场景），实际 hits={:?}——\
             说明 segment_text 未折叠全角字母数字",
            full.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );

        // 多词场景：全角标识符 + 中文词（走 msm 路径）
        idx.add_documents(&[chunk("f2", "b.md", 0, "Redis 缓存击穿的处理")])
            .expect("写入失败");
        let mixed = idx
            .search_with_plan("Ｒｅｄｉｓ 缓存击穿", 10, 0.6)
            .expect("检索失败");
        assert!(
            mixed.iter().any(|h| h.doc_name == "b.md"),
            "全角 'ＲｅｄｉＳ' 应与半角 'Redis' 等价命中，hits={:?}",
            mixed.iter().map(|h| &h.doc_name).collect::<Vec<_>>()
        );
    }

    /// **1B 核心不变式：只有 NaturalLanguage 且 n≥7 才允许放宽**。
    ///
    /// v1 实测：Identifier 放宽（0.5）导致 3/4 退化查询，NaturalLanguage n=6 放宽也退化，
    /// 而 n=8 改善——**分界线在 n≥7**。本测试钉死该边界。
    #[test]
    fn dynamic_msm_only_loosens_long_natural_language() {
        // n<7：任何类型都不得偏离原比例
        for n in 1..7usize {
            let old = ((n as f32) * 0.6).ceil().max(1.0) as u32;
            for qt in [
                QueryType::Keyword,
                QueryType::Phrase,
                QueryType::Identifier,
                QueryType::NaturalLanguage,
            ] {
                assert_eq!(
                    dynamic_min_should(n, qt),
                    old,
                    "n={} qt={:?} 不得偏离原比例",
                    n,
                    qt
                );
            }
        }
        // n≥7：NaturalLanguage 放宽，其他类型保持
        for n in 7..=20usize {
            let old = ((n as f32) * 0.6).ceil().max(1.0) as u32;
            let nl = dynamic_min_should(n, QueryType::NaturalLanguage);
            assert!(
                nl <= old,
                "NaturalLanguage n={} 应放宽或持平（new={} old={}）",
                n,
                nl,
                old
            );
            for qt in [QueryType::Keyword, QueryType::Phrase, QueryType::Identifier] {
                assert_eq!(
                    dynamic_min_should(n, qt),
                    old,
                    "n={} qt={:?} 即使长查询也不得放宽",
                    n,
                    qt
                );
            }
        }
        // 关键锚点：q001（n=8）必须比原比例宽松，否则 1B 无效果
        assert!(
            dynamic_min_should(8, QueryType::NaturalLanguage) < ((8.0f32) * 0.6).ceil() as u32,
            "n=8 NaturalLanguage 应放宽"
        );
    }

    #[test]
    fn provenance_fields_round_trip_through_bm25() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let idx = Bm25Index::create(&dir.path().to_string_lossy()).expect("创建失败");
        let mut c = chunk("chunk-provenance-1", "notes.pdf", 0, "索引来源标识 roundtrip");
        c.doc_id = Some("doc-provenance".to_string());
        c.version_id = Some("ver-provenance".to_string());
        idx.add_documents(&[c]).expect("写入失败");
        let hits = idx.search_with_plan("索引来源标识", 10, 0.6).expect("检索失败");
        let hit = hits.iter().find(|h| h.doc_name == "notes.pdf").expect("应命中");
        assert_eq!(hit.chunk_id.as_deref(), Some("chunk-provenance-1"));
        assert_eq!(hit.doc_id.as_deref(), Some("doc-provenance"));
        assert_eq!(hit.version_id.as_deref(), Some("ver-provenance"));
    }
}
