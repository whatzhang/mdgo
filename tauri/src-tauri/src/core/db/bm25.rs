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
/// Jieba 实例通过 OnceLock 全局缓存，首次使用时加载词典（约 1-2 秒），
/// 应用启动时通过 [warmup] 后台预热，避免阻塞首个检索/索引请求。
#[derive(Clone)]
struct JiebaTokenizer;

/// 全局 Jieba 实例（词典加载成本高，仅初始化一次）
static JIEBA: std::sync::OnceLock<jieba_rs::Jieba> = std::sync::OnceLock::new();

/// 预热 Jieba 中文分词器（线程安全幂等，可在应用启动时后台调用）。
pub fn warmup() {
    let _ = JIEBA.get_or_init(|| {
        log::info!("[bm25] 初始化 Jieba 中文分词...");
        jieba_rs::Jieba::new()
    });
}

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
fn segment_text(text: &str, jieba: &jieba_rs::Jieba) -> Vec<(String, usize, usize)> {
    let mut results = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // CJK 段：收集连续 CJK 字符，用 Jieba 分词
        if is_cjk(c) {
            let start = i;
            while i < chars.len() && is_cjk(chars[i]) {
                i += 1;
            }
            let cjk_text: String = chars[start..i].iter().collect();
            let cjk_base_offset = char_offset_to_byte(text, start); // CJK 段在原始文本中的字节起始
            // hmm=true 开启隐马尔可夫未知词识别：词典未收录的新词（人名、技术术语等）
            // 通过 Viterbi 动态规划切出，提升 BM25 对新词的召回；已收录词典词的切分不受影响
            for token in jieba.cut(&cjk_text, true) {
                let word = token.word;
                // 跳过空白分词结果
                if word.trim().is_empty() {
                    continue;
                }
                // 使用 jieba 返回的字节偏移（byte_start/byte_end 相对 cjk_text），
                // 叠加 CJK 段在原始文本中的起始偏移，避免指针算术（空词时可能产生无效偏移）
                let offset_from = cjk_base_offset + token.byte_start;
                let offset_to = cjk_base_offset + token.byte_end;
                results.push((word.to_string(), offset_from, offset_to));
            }
            continue;
        }
        // 英文/数字：收集连续的字母数字
        if c.is_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            let offset_from = char_offset_to_byte(text, start);
            let offset_to = char_offset_to_byte(text, i);
            results.push((token, offset_from, offset_to));
            continue;
        }
        // 标点/空白：跳过
        i += 1;
    }
    results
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

/// 将 char 索引转换为字节偏移
fn char_offset_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(text.len())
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
fn chinese_text_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(JiebaTokenizer)
        .filter(RemoveLongFilter::limit(40))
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
        if c.is_ascii_alphanumeric() || c == '_' {
            match &mut current {
                Some((s, _)) => s.push(c),
                None => current = Some((c.to_string(), i)),
            }
        } else {
            // 分隔符（含中文标点、/、. 等）：结束当前 ASCII token
            if let Some((s, start)) = current.take() {
                tokens.push((s, start, i));
            }
            // CJK 等非 ASCII 字母：独立单字 token，保证单字/双字查询可命中
            if c.is_alphabetic() {
                tokens.push((c.to_string(), i, i + c.len_utf8()));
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
        .filter(RemoveLongFilter::limit(120))
        .filter(LowerCaser)
        .build()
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
const SCHEMA_VERSION: &str = "5";
const SCHEMA_MARKER: &str = ".schema_v5";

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

/// schema 版本标记原子写入：避免半截文件被误判为「版本不符/缺失」而触发误重建。
fn write_schema_marker(dir: &Path) -> Result<(), String> {
    let target = dir.join(SCHEMA_MARKER);
    let tmp = dir.join(format!("{}.tmp", SCHEMA_MARKER));
    fs::write(&tmp, SCHEMA_VERSION)
        .map_err(|e| format!("写入 BM25 schema 版本标记失败: {}", e))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("写入 BM25 schema 版本标记失败: {}", e)
    })
}

/// 索引字段句柄（一次解析，写入时复用，避免每次 `get_field`）。
struct Fields {
    doc_id: Field,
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
            doc_id: f("doc_id"),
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

/// 从 path_json（JSON 数组，如 `["Kubernetes","Network","Calico"]`）提取标题层级文本
/// （heading 字段）：解析失败或为空时返回空串。
fn heading_text(path_json: &Option<String>) -> String {
    let arr: Vec<String> = match path_json.as_deref().map(serde_json::from_str) {
        Some(Ok(v)) => v,
        _ => return String::new(),
    };
    arr.join(" ")
}

/// 提取 chunk 的纯正文（供 text 字段索引，B5）。
///
/// AST 语义分块产物的 `embedding_text` = 紧凑标题路径（= heading_text(path_json)）+ 正文，
/// 剥离该前缀即得纯正文；无路径或无法剥离时回退到 `chunk.text`（保持原行为，
/// 避免 text 字段重复索引标题词导致 heading 字段 boost 失效）。
fn body_text(chunk: &DocumentChunk) -> String {
    if let Some(prefix) = chunk
        .path_json
        .as_deref()
        .and_then(|pj| serde_json::from_str::<Vec<String>>(pj).ok())
        .filter(|arr| !arr.is_empty())
        .map(|arr| arr.join(" "))
    {
        if let Some(emb) = chunk.embedding_text.as_deref() {
            let mark = format!("{}\n", prefix);
            if let Some(rest) = emb.strip_prefix(&mark) {
                return rest.to_string();
            }
        }
    }
    chunk.text.clone()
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

impl Bm25Index {
    fn schema() -> Schema {
        let mut builder = Schema::builder();
        builder.add_text_field("doc_id", STRING | STORED);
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
    /// schema 版本不匹配（开发阶段升级）时自动删除重建，不做数据迁移。
    pub fn open(path: &str) -> Result<Self, String> {
        if !Path::new(path).exists() {
            return Err(format!("BM25 索引目录不存在: {}", path));
        }
        // 标记缺失或版本不符（schema 变更）→ 重建
        let marker_path = Path::new(path).join(SCHEMA_MARKER);
        let version = fs::read_to_string(&marker_path).unwrap_or_default();
        if version.trim() != SCHEMA_VERSION {
            log::warn!(
                "[bm25] 检测到 schema 版本不匹配（期望 {}，实际 {:?}），自动重建",
                SCHEMA_VERSION,
                version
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

    /// 写入数据后调用，使下一次查询时重建 reader
    fn invalidate_reader(&self) {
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

    /// 丢弃 writer 并等待后台 merge 收敛（重试 / clear / Drop 前调用）。
    fn reset_writer(&self) {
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
        // text 仅索引纯正文（B5），展示文本单独存 display_text
        let body = body_text(chunk);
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
                fields.doc_id => chunk.id.as_str(),
                fields.doc_name => chunk.doc_name.as_str(),
                fields.file_path => chunk.doc_name.as_str(),
                fields.chunk_index => chunk.chunk_index as u64,
                fields.text => body.as_str(),
                fields.display_text => chunk.text.as_str(),
                fields.title => title.as_str(),
                fields.heading => heading_text(&chunk.path_json).as_str(),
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
        let index = self.index();
        let reader = self.get_reader()?;
        let searcher = reader.searcher();

        let terms = segment_query_terms(query_str);
        let query: Box<dyn Query> = if terms.len() <= 1 {
            // 单/零词：退化 OR，避免 msm 导致"仅有的一个词"反而被过滤
            let parser = Self::build_query_parser(&index);
            parser
                .parse_query(&escape_query(query_str))
                .map_err(|e| format!("解析 BM25 查询失败: {}", e))?
        } else {
            Self::build_msm_query(&terms, msm_ratio)
        };

        let hits = Self::collect_hits(&searcher, query, top_k)?;
        // msm 空结果 → 宽松 OR 兜底（多词且严格无命中时才触发）
        if hits.is_empty() && terms.len() >= 2 {
            let parser = Self::build_query_parser(&index);
            let loose = parser
                .parse_query(&escape_query(query_str))
                .map_err(|e| format!("解析 BM25 宽松查询失败: {}", e))?;
            let loose_hits = Self::collect_hits(&searcher, loose, top_k)?;
            if !loose_hits.is_empty() {
                log::info!(
                    "[bm25] msm 严格检索空结果（terms={:?}, msm_ratio={}）→ 宽松 OR 兜底召回 {} 条",
                    terms,
                    msm_ratio,
                    loose_hits.len()
                );
                return Ok(loose_hits);
            }
        }
        Ok(hits)
    }

    /// 构建带 Field Boost 的 QueryParser（title 3.0 > heading 2.5 > tags 2.0 =
    /// symbol 2.0 > text/file_path 1.0）。🟠 L20：旧注释"tags = title"与 boost 值不符。
    fn build_query_parser(index: &Index) -> QueryParser {
        let schema = Self::schema();
        let text_field = schema.get_field("text").unwrap();
        let title_field = schema.get_field("title").unwrap();
        let heading_field = schema.get_field("heading").unwrap();
        let tags_field = schema.get_field("tags").unwrap();
        let symbol_name_field = schema.get_field("symbol_name").unwrap();
        let file_path_field = schema.get_field("file_path").unwrap();

        let mut parser = QueryParser::for_index(
            index,
            vec![
                text_field,
                title_field,
                heading_field,
                tags_field,
                symbol_name_field,
                file_path_field,
            ],
        );
        parser.set_field_boost(text_field, 1.0);
        parser.set_field_boost(title_field, 3.0);
        parser.set_field_boost(heading_field, 2.5);
        parser.set_field_boost(tags_field, 2.0);
        parser.set_field_boost(symbol_name_field, 2.0);
        parser.set_field_boost(file_path_field, 1.0);
        parser
    }

    /// 构建 minimum_should_match 语义的 BooleanQuery。
    ///
    /// 结构：`OR(词1, 词2, ..., 词n)`，其中每个词 = `OR(text/title/heading/symbol/path 的 TermQuery)`
    /// 且任一字段命中即算该词命中；词间最低命中数 = `ceil(n * msm_ratio)`。
    fn build_msm_query(terms: &[String], msm_ratio: f32) -> Box<dyn Query> {
        let schema = Self::schema();
        let fields_with_boost: Vec<(Field, f32)> = vec![
            (schema.get_field("text").unwrap(), 1.0),
            (schema.get_field("title").unwrap(), 3.0),
            (schema.get_field("heading").unwrap(), 2.5),
            (schema.get_field("tags").unwrap(), 2.0),
            (schema.get_field("symbol_name").unwrap(), 2.0),
            (schema.get_field("file_path").unwrap(), 1.0),
        ];

        // 词间最低命中数（1..=n，避免 msm_ratio=0 时仍要求 0 个词导致全召回）
        let min_should = ((terms.len() as f32) * msm_ratio.max(0.0)).ceil().max(1.0) as u32;

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(terms.len());
        for term in terms {
            let mut sub: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(fields_with_boost.len());
            for (field, boost) in &fields_with_boost {
                let tq = TermQuery::new(
                    Term::from_field_text(*field, term),
                    IndexRecordOption::WithFreqsAndPositions,
                );
                sub.push((Occur::Should, Box::new(BoostQuery::new(Box::new(tq), *boost))));
            }
            clauses.push((Occur::Should, Box::new(BooleanQuery::new(sub))));
        }

        log::info!(
            "[bm25] msm 查询构建: terms={:?} min_should={}",
            terms,
            min_should
        );
        let mut bq = BooleanQuery::new(clauses);
        bq.set_minimum_number_should_match(min_should as usize);
        Box::new(bq)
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

            raw_scores.push(*score as f32);
            hits.push(SearchHit {
                text,
                doc_name,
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
}

