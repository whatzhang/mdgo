/**
 * inline-suggest.js —— Markdown 编辑器 AI 内联建议（Ghost Text）前端引擎
 *
 * 对应文档：
 *   docs/Markdown 编辑器 AI 内联建议功能 PRD.md（V1.1：P0 + P1）
 *   docs/Markdown 编辑器 AI 内联建议技术方案.md
 *
 * 【职责边界】
 *   - 纯逻辑（MdInlineContext / MdInlineCache / MdInlineTelemetry / MdInlineCore）
 *     不接触 window / monaco / document，Node 下可被 tests/inline-suggest.test.mjs 直接加载；
 *   - 浏览器外观（MdInlineSuggest）负责 Monaco Inline Completions 接入、自动触发调度、
 *     快捷键、Tauri IPC；所有 monaco / __TAURI__ 访问均 try/catch，任何异常不影响编辑。
 *   - 模块自身不持久化设置（main.html 的 setting.json 负责）；不记录文档正文。
 *
 * 【Monaco 事实（捆绑版 css_js/cdn/monaco-editor 实测）】
 *   - registerInlineCompletionsProvider('markdown', provider) 存在，
 *     provider 可提供 provideInlineCompletions / handlePartialAccept / handleEndOfLifetime；
 *   - 命令 id：editor.action.inlineSuggest.commit / .hide / .trigger /
 *     .showNext / .showPrevious / .acceptNextWord / .acceptNextLine；
 *     上下文键：inlineSuggestionVisible；
 *   - 没有默认键位绑定、没有 debounceDelayMs → 去抖与自动触发调度由本模块负责；
 *   - 绑键用 editor.addAction({ keybindings, precondition })，带 precondition 才不无条件劫持
 *     Tab/Esc（PRD 硬性要求：无建议时保留原生行为）；
 *   - 快捷键平台化：部分接受用 Ctrl/⌘ + →；候选切换与手动触发用 Alt（macOS = Option），
 *     提示文案由 getShortcutHints() 按平台生成。
 *
 * 【IPC 契约（与 tauri/src-tauri/src/commands/inline_completion.rs 对应）】
 *   complete_markdown_inline(request) -> { requestId, documentId, documentVersion, text, candidates, ... }
 *   cancel_markdown_completion({ requestId })
 *   markdown_completion_event({ kind, ... }) / markdown_completion_stats()
 *   Rust 端 Err("CATEGORY|消息")，CATEGORY ∈ INVALID|LLM_NOT_CONFIGURED|TIMEOUT|CANCELLED|LLM_CALL|INTERNAL
 */
(function (global, factory) {
    'use strict';
    var api = factory(global);
    if (typeof module !== 'undefined' && module.exports) {
        module.exports = api;
    }
    if (global) {
        global.MdInlineContext = api.MdInlineContext;
        global.MdInlineCache = api.MdInlineCache;
        global.MdInlineTelemetry = api.MdInlineTelemetry;
        global.MdInlineCore = api.MdInlineCore;
        global.MdInlineSuggest = api.MdInlineSuggest;
    }
    return api;
})(typeof window !== 'undefined' ? window : (typeof globalThis !== 'undefined' ? globalThis : this), function (global) {
    'use strict';

    /* ================================================================
     * 一、纯逻辑：Markdown 区域识别与上下文构建
     * ================================================================ */

    var RE_FRONTMATTER_OPEN = /^-{3}\s*$/;                      // 首行 --- 分隔线
    var RE_FRONTMATTER_CLOSE = /^(?:-{3}|\.{3})\s*$/;           // --- 或 ... 闭合行
    var RE_TABLE_ROW = /^\s*\|.*\|/;                            // 表格行：以 | 开头且含第二个 |
    var RE_TABLE_SEP = /^\s*\|?[\s:|-]*-[\s:|-]*\|?\s*$/;       // 表格分隔行
    var RE_HTML = /^\s*<(?:\/?[a-zA-Z][\w-]*|!--)/;             // HTML 行（标签/注释）
    var RE_HEADING = /^\s{0,3}#{1,6}(?:\s|$)/;                  // ATX 标题行
    var RE_LIST = /^\s*(?:[-*+]|\d+[.)])(?:\s|$)/;              // 列表项行
    var RE_LIST_CONT = /^\s{2,}\S/;                             // 列表项续行（缩进 ≥2 且非空）
    var RE_QUOTE = /^\s*>+\s?/;                                 // 引用行
    var RE_FENCE_OPEN = /^(`{3,}|~{3,})/;                       // 围栏开（trim 后判断，允许 info string）
    var RE_FENCE_ONLY = /^(`{3,}|~{3,})$/;                      // 围栏闭（trim 后判断，无 info string）
    var RE_HEADING_LINE = /^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*$/;  // 提取标题层级与文本
    var RE_CJK = /[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\u3007]/g; // CJK 统一表意文字

    // 禁用区域 → 原因码（eligible=false 时给出）
    var DISABLED_REASONS = {
        frontmatter: 'frontmatter_region',
        code: 'fenced_code_block',
        inline_code: 'inline_code_span',
        table: 'table_row',
        html: 'html_block',
        heading: 'heading_line'
    };

    /** 按 \n 切行（Monaco model.getValue() 恒为 \n 换行） */
    function splitLines(text) {
        return text.split('\n');
    }

    /** 每行起始偏移（UTF-16 code unit，等价 Monaco offset） */
    function lineStarts(lines) {
        var starts = new Array(lines.length);
        var pos = 0;
        for (var i = 0; i < lines.length; i++) {
            starts[i] = pos;
            pos += lines[i].length + 1; // +1 = 被切掉的 \n
        }
        return starts;
    }

    /** 光标所在行号（0 基）：最后一个 lineStart <= offset 的行 */
    function findCursorLine(starts, offset, lineCount) {
        var lo = 0, hi = lineCount - 1, ans = 0;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (starts[mid] <= offset) { ans = mid; lo = mid + 1; }
            else { hi = mid - 1; }
        }
        return ans;
    }

    /** frontmatter 区间 [startLine, endLine]（含闭合行）；无 frontmatter 返回 null */
    function findFrontmatter(lines) {
        if (!lines.length || !RE_FRONTMATTER_OPEN.test(lines[0])) return null;
        for (var j = 1; j < lines.length; j++) {
            if (RE_FRONTMATTER_CLOSE.test(lines[j])) return { start: 0, end: j };
        }
        return { start: 0, end: lines.length - 1 }; // 未闭合：整篇视为 frontmatter
    }

    /**
     * 围栏代码扫描：光标行是否位于围栏代码块内（含开/闭围栏行本身）。
     * 从 scanFrom 行开始向前扫描，跟踪 ``` / ~~~ 的开闭状态（未闭合围栏内视为代码）。
     */
    function insideFencedCode(lines, cursorLine, scanFrom) {
        var open = null;
        for (var i = scanFrom; i <= cursorLine; i++) {
            var t = (lines[i] || '').trim();
            if (!open) {
                var mo = RE_FENCE_OPEN.exec(t);
                if (mo) {
                    open = { ch: mo[1].charAt(0), len: mo[1].length };
                    if (i === cursorLine) return true; // 开围栏行本身属于代码块
                    continue;
                }
            } else {
                var mc = RE_FENCE_ONLY.exec(t);
                if (mc && mc[1].charAt(0) === open.ch && mc[1].length >= open.len) {
                    open = null;                         // 合法闭围栏
                    if (i === cursorLine) return true;   // 闭围栏行本身亦属于代码块
                    continue;
                }
                if (i === cursorLine) return true;       // 围栏内容行
            }
        }
        return false;
    }

    /** 光标前（当前行内）未转义反引号数量：前置奇数个 \ 视为转义 */
    function countUnescapedBackticks(seg) {
        var count = 0, slashes = 0;
        for (var i = 0; i < seg.length; i++) {
            var ch = seg.charAt(i);
            if (ch === '\\') { slashes++; continue; }
            if (ch === '`') {
                if (slashes % 2 === 0) count++;
                slashes = 0;
                continue;
            }
            slashes = 0;
        }
        return count;
    }

    /** 单行归组类型（供 localBlock 判定"同类型连续行"） */
    function classifyLine(line) {
        if (!line || !line.trim()) return 'blank';
        if (RE_TABLE_ROW.test(line) || RE_TABLE_SEP.test(line)) return 'table';
        if (RE_HTML.test(line)) return 'html';
        if (RE_HEADING.test(line)) return 'heading';
        if (RE_LIST.test(line)) return 'list';
        if (RE_LIST_CONT.test(line)) return 'list_cont';
        if (RE_QUOTE.test(line)) return 'blockquote';
        if (RE_FENCE_OPEN.test(line.trim())) return 'fence';
        return 'paragraph';
    }

    /** 标题路径：光标行之前所有 ATX 标题按层级栈展开（同级或更深出栈） */
    function buildHeadingPath(lines, cursorLine) {
        var stack = [];
        for (var i = 0; i < cursorLine; i++) {
            var line = lines[i];
            var m = RE_HEADING_LINE.exec(line);
            if (!m || !RE_HEADING.test(line)) continue;
            var level = m[1].length;
            var text = (m[2] || '').replace(/\s+#+\s*$/, '').trim(); // 去掉闭合 #
            while (stack.length && stack[stack.length - 1].level >= level) stack.pop();
            stack.push({ level: level, text: text });
        }
        var out = [];
        for (var k = 0; k < stack.length && k < 6; k++) out.push(stack[k].text);
        return out;
    }

    /** localBlock：与光标行同类型的连续上下行拼接（列表项含续行） */
    function buildLocalBlock(lines, cursorLine, blockType) {
        var start = cursorLine, end = cursorLine;
        var kind = classifyLine(lines[cursorLine]);
        if (blockType === 'list') {
            while (start > 0 && classifyLine(lines[start]) === 'list_cont') start--;
            while (end + 1 < lines.length && classifyLine(lines[end + 1]) === 'list_cont') end++;
        } else if (kind !== 'blank') {
            while (start > 0 && classifyLine(lines[start - 1]) === kind) start--;
            while (end + 1 < lines.length && classifyLine(lines[end + 1]) === kind) end++;
        }
        var parts = [];
        for (var i = start; i <= end; i++) parts.push(lines[i]);
        return parts.join('\n');
    }

    /** prefix 裁剪：起点在行中间 → 丢弃首个不完整行 */
    function trimPrefixHead(prefix, startedAt) {
        if (startedAt <= 0 || prefix.length === 0) return prefix;
        var nl = prefix.indexOf('\n');
        if (nl < 0) return '';
        return prefix.slice(nl + 1);
    }

    /** suffix 裁剪：尾部截断在行中间 → 丢弃最后不完整行 */
    function trimSuffixTail(suffix, truncated) {
        if (!truncated || suffix.length === 0) return suffix;
        if (suffix.charAt(suffix.length - 1) === '\n') return suffix;
        var nl = suffix.lastIndexOf('\n');
        if (nl < 0) return '';
        return suffix.slice(0, nl);
    }

    /** 语言检测：localBlock+prefix 尾部 1500 字符内 CJK 占比 > 0.05 → zh-CN */
    function detectLanguage(localBlock, prefix) {
        var seg = String(localBlock == null ? '' : localBlock) + String(prefix == null ? '' : prefix);
        if (seg.length > 1500) seg = seg.slice(seg.length - 1500);
        if (!seg.length) return 'en';
        var cjk = seg.match(RE_CJK);
        var ratio = (cjk ? cjk.length : 0) / seg.length;
        return ratio > 0.05 ? 'zh-CN' : 'en';
    }

    /** 列表续行判定：向上跳过续行，是否落在列表项中 */
    function inListItemAbove(lines, cursorLine) {
        var i = cursorLine - 1;
        while (i >= 0 && RE_LIST_CONT.test(lines[i])) i--;
        return i >= 0 && RE_LIST.test(lines[i]);
    }

    /**
     * MdInlineContext.build(text, offset, opts)
     *   opts（可选）：{ prefixMaxChars=3000, suffixMaxChars=1200, language='auto' }
     *   offset：字符串索引（UTF-16 code unit，等价 Monaco offset），越界自动夹取。
     * 返回：{ blockType, headingPath, localBlock, prefix, suffix, language, eligible, disabledReason }
     */
    function buildContext(text, offset, opts) {
        opts = opts || {};
        var prefixMaxChars = (typeof opts.prefixMaxChars === 'number' && opts.prefixMaxChars > 0)
            ? Math.floor(opts.prefixMaxChars) : 3000;
        var suffixMaxChars = (typeof opts.suffixMaxChars === 'number' && opts.suffixMaxChars > 0)
            ? Math.floor(opts.suffixMaxChars) : 1200;
        var languageOpt = opts.language == null ? 'auto' : String(opts.language);

        text = String(text == null ? '' : text);
        offset = Number(offset);
        if (!isFinite(offset)) offset = 0;
        offset = Math.floor(offset);
        if (offset < 0) offset = 0;
        if (offset > text.length) offset = text.length;

        var lines = splitLines(text);
        var starts = lineStarts(lines);
        var cursorLine = findCursorLine(starts, offset, lines.length);
        var colInLine = offset - starts[cursorLine];

        // ---- 1. 块类型（多行状态：frontmatter / 围栏代码跨行跟踪）----
        var blockType = 'paragraph';
        var fm = findFrontmatter(lines);
        if (!text.trim()) {
            // PRD §6.2：空文档（无可用主题上下文）不触发建议
            return {
                blockType: 'paragraph',
                headingPath: [],
                localBlock: '',
                prefix: '',
                suffix: '',
                language: languageOpt === 'zh' ? 'zh-CN' : (languageOpt === 'en' ? 'en' : 'en'),
                eligible: false,
                disabledReason: 'empty_document'
            };
        }
        if (fm && cursorLine >= fm.start && cursorLine <= fm.end) {
            blockType = 'frontmatter';
        } else {
            var scanFrom = fm ? fm.end + 1 : 0;
            if (scanFrom <= cursorLine && insideFencedCode(lines, cursorLine, scanFrom)) {
                blockType = 'code';
            } else {
                var line = lines[cursorLine];
                var ticks = countUnescapedBackticks(line.slice(0, colInLine));
                if (ticks % 2 === 1) {
                    blockType = 'inline_code';
                } else if (RE_TABLE_ROW.test(line) || (RE_TABLE_SEP.test(line) && /[|-]/.test(line))) {
                    blockType = 'table';
                } else if (RE_HTML.test(line)) {
                    blockType = 'html';
                } else if (RE_HEADING.test(line)) {
                    blockType = 'heading';
                } else if (RE_LIST.test(line)) {
                    blockType = 'list';
                } else if (RE_LIST_CONT.test(line) && inListItemAbove(lines, cursorLine)) {
                    blockType = 'list';
                } else if (RE_QUOTE.test(line)) {
                    blockType = 'blockquote';
                }
            }
        }

        var eligible = !DISABLED_REASONS[blockType];
        var disabledReason = eligible ? null : DISABLED_REASONS[blockType];

        // ---- 2. 标题路径 ----
        var headingPath = buildHeadingPath(lines, cursorLine);

        // ---- 3. 当前逻辑块 ----
        var localBlock = buildLocalBlock(lines, cursorLine, blockType);

        // ---- 4. prefix / suffix（预算裁剪 + 行边界对齐；不默认发送整篇）----
        var preStart = Math.max(0, offset - prefixMaxChars);
        var rawPrefix = text.slice(preStart, offset);
        var prefix = trimPrefixHead(rawPrefix, preStart);
        var sufEnd = Math.min(text.length, offset + suffixMaxChars);
        var rawSuffix = text.slice(offset, sufEnd);
        var suffix = trimSuffixTail(rawSuffix, sufEnd < text.length);

        // ---- 5. 语言（显式设置优先，否则按 CJK 占比检测）----
        var language;
        if (languageOpt === 'zh' || languageOpt === 'zh-CN') language = 'zh-CN';
        else if (languageOpt === 'en') language = 'en';
        else language = detectLanguage(localBlock, prefix);

        return {
            blockType: blockType,
            headingPath: headingPath,
            localBlock: localBlock,
            prefix: prefix,
            suffix: suffix,
            language: language,
            eligible: eligible,
            disabledReason: disabledReason
        };
    }

    var MdInlineContext = { build: buildContext };

    /* ================================================================
     * 二、纯逻辑：MdInlineCache —— 会话内 LRU + TTL 缓存
     * ================================================================ */

    function MdInlineCache(capacity, ttlMs) {
        this.capacity = (typeof capacity === 'number' && capacity > 0) ? Math.floor(capacity) : 100;
        this.ttlMs = (typeof ttlMs === 'number' && ttlMs >= 0) ? ttlMs : 60000;
        this.map = new Map(); // key -> { value, ts }；Map 迭代序 = 最旧在前
    }

    MdInlineCache.prototype.get = function (key) {
        var entry = this.map.get(key);
        if (entry === undefined) return undefined;
        if (Date.now() - entry.ts >= this.ttlMs) {
            this.map.delete(key); // 过期：删除并返回 undefined
            return undefined;
        }
        this.map.delete(key);   // 命中：移到最新
        this.map.set(key, entry);
        return entry.value;
    };

    MdInlineCache.prototype.set = function (key, value) {
        if (this.map.has(key)) this.map.delete(key);
        this.map.set(key, { value: value, ts: Date.now() });
        while (this.map.size > this.capacity) {
            var oldest = this.map.keys().next().value;
            this.map.delete(oldest);
        }
        return value;
    };

    MdInlineCache.prototype.clear = function () { this.map.clear(); };
    MdInlineCache.prototype.size = function () { return this.map.size; };

    /** djb2：相同 parts 恒等、不同 parts 稳定相异 */
    MdInlineCache.keyFrom = function (parts) {
        var list = Array.isArray(parts) ? parts : [];
        var s = list.map(function (p) { return String(p == null ? '' : p); }).join('\u0001');
        var h = 5381;
        for (var i = 0; i < s.length; i++) {
            h = ((h << 5) + h + s.charCodeAt(i)) | 0;
        }
        return (h >>> 0).toString(16);
    };

    /* ================================================================
     * 三、纯逻辑：MdInlineTelemetry —— 本地统计（元数据，不含正文）
     * ================================================================ */

    var TELEMETRY_KINDS = ['requested', 'shown', 'acceptedFull', 'acceptedPartial', 'rejected', 'expired', 'errors'];

    function MdInlineTelemetry() {
        this.counters = {};
        for (var i = 0; i < TELEMETRY_KINDS.length; i++) this.counters[TELEMETRY_KINDS[i]] = 0;
        this.latencies = [];  // 环形延迟样本
        this.ringSize = 200;
    }

    MdInlineTelemetry.prototype.record = function (kind, meta) {
        if (Object.prototype.hasOwnProperty.call(this.counters, kind)) this.counters[kind]++;
        if (meta && typeof meta.latencyMs === 'number' && isFinite(meta.latencyMs)) {
            this.latencies.push(meta.latencyMs);
            while (this.latencies.length > this.ringSize) this.latencies.shift();
        }
    };

    /** 最近秩百分位 */
    function percentile(samples, p) {
        if (!samples.length) return 0;
        var sorted = samples.slice().sort(function (a, b) { return a - b; });
        var idx = Math.ceil(p * sorted.length) - 1;
        if (idx < 0) idx = 0;
        if (idx > sorted.length - 1) idx = sorted.length - 1;
        return sorted[idx];
    }

    MdInlineTelemetry.prototype.snapshot = function () {
        var out = {};
        for (var i = 0; i < TELEMETRY_KINDS.length; i++) out[TELEMETRY_KINDS[i]] = this.counters[TELEMETRY_KINDS[i]];
        out.p50LatencyMs = percentile(this.latencies, 0.5);
        out.p90LatencyMs = percentile(this.latencies, 0.9);
        return out;
    };

    /* ================================================================
     * 四、纯逻辑：MdInlineCore.suggest —— 请求流水线（缓存/校验/容错）
     * ================================================================ */

    function normalizeTail(s, n) {
        var t = String(s == null ? '' : s).replace(/\r\n?/g, '\n').trim();
        return t.length > n ? t.slice(t.length - n) : t;
    }

    function normalizeHead(s, n) {
        var t = String(s == null ? '' : s).replace(/\r\n?/g, '\n').trim();
        return t.length > n ? t.slice(0, n) : t;
    }

    /** 缓存 key：不含 requestId/documentVersion/cursorOffset；含内容稳定的上下文指纹 */
    function cacheKeyOf(request) {
        request = request || {};
        return MdInlineCache.keyFrom([
            String(request.blockType == null ? '' : request.blockType),
            JSON.stringify(request.headingPath || []),
            String(request.stylePreference == null ? '' : request.stylePreference),
            String(request.maxSuggestionLength == null ? '' : request.maxSuggestionLength),
            normalizeTail(request.prefix, 800),
            normalizeHead(request.suffix, 300),
            String(request.language == null ? '' : request.language)
        ]);
    }

    /** 从 Err("CATEGORY|消息") 提取 category */
    function errorCategory(err) {
        var msg;
        if (err && typeof err.message === 'string') msg = err.message;
        else if (typeof err === 'string') msg = err;
        else if (err && typeof err.category === 'string') return err.category;
        else msg = String(err == null ? '' : err);
        var idx = msg.indexOf('|');
        if (idx > 0) {
            var head = msg.slice(0, idx).trim();
            if (head) return head;
        }
        return 'UNKNOWN';
    }

    /** 候选归一：resp.candidates（非空数组）优先，resp.text 兜底 */
    function candidatesOf(resp) {
        if (resp && Array.isArray(resp.candidates) && resp.candidates.length > 0) return resp.candidates;
        if (resp && typeof resp.text === 'string' && resp.text.length > 0) return [resp.text];
        return [];
    }

    /**
     * MdInlineCore.suggest({ transport, settings, cache, telemetry, request })
     *   查缓存 → 发起请求 → 响应校验 → 缓存 + 遥测。
     *   任何异常绝不抛出：transport 抛错 → { items: [], error: category }。
     * 返回：{ items, cacheHit?, stale?, error?, latencyMs? }
     *
     * 注意：shown（展示）计数不在此处，由外观层在通过"版本/偏移"二次校验真正展示时记录，
     * 避免过期结果把展示量抬高。
     */
    async function suggest(opts) {
        opts = opts || {};
        var transport = opts.transport;
        var cache = opts.cache;
        var telemetry = (opts.telemetry && typeof opts.telemetry.record === 'function') ? opts.telemetry : null;
        var request = opts.request || {};
        try {
            var key = cacheKeyOf(request);
            if (cache && typeof cache.get === 'function') {
                var hit = cache.get(key);
                if (hit !== undefined) return { items: hit, cacheHit: true };
            }
            // 只有真正发起请求才计 requested（缓存命中不计）
            if (telemetry) telemetry.record('requested', { requestId: request.requestId });

            var t0 = Date.now();
            var resp = await transport(request);
            var latencyMs = Date.now() - t0;

            // 响应校验：requestId 与 documentVersion 必须与请求一致，否则视为过期
            if (!resp || resp.requestId !== request.requestId ||
                resp.documentVersion !== request.documentVersion) {
                if (telemetry) telemetry.record('expired', { reason: 'stale_response' });
                return { items: [], stale: true };
            }

            var items = candidatesOf(resp);
            if (!items.length) return { items: [] }; // 空候选：不缓存，静默

            if (cache && typeof cache.set === 'function') cache.set(key, items);
            return { items: items, latencyMs: latencyMs };
        } catch (err) {
            var category = errorCategory(err);
            if (telemetry) telemetry.record('errors', { errorCategory: category });
            return { items: [], error: category };
        }
    }

    var MdInlineCore = { suggest: suggest, cacheKeyOf: cacheKeyOf };

    /* ================================================================
     * 五、浏览器外观：MdInlineSuggest（Monaco Inline Completions + Tauri）
     * ================================================================ */

    var CANDIDATE_COUNT = 3;      // 一次请求 3 候选（P1 多候选切换）
    var VALID_DEBOUNCE = [200, 300, 500, 800];
    var VALID_LENGTH = { short: true, medium: true, long: true };
    var VALID_LANGUAGE = { auto: true, zh: true, en: true };
    var VALID_STYLE = { follow_document: true, concise: true, formal: true, natural: true };
    var CONTEXT_VISIBLE = 'inlineSuggestionVisible';

    var settings = {
        enabled: true,
        autoTrigger: true,
        debounceMs: 300,
        length: 'medium',
        language: 'auto',
        style: 'follow_document'
    };

    var paused = false;                              // 当前文档会话级暂停（P1）
    var dirPath = '';                                // 当前知识库目录（落库统计用，由 main.html 注入）
    // 平台判定：macOS 用 ⌘ / Option，Windows/Linux 用 Ctrl / Alt
    var IS_MAC = (function () {
        try {
            var nav = global && global.navigator ? global.navigator : null;
            var ua = (nav && (nav.platform || nav.userAgent)) || '';
            return /Mac|iPhone|iPad|iPod/i.test(String(ua));
        } catch (e) {
            return false;
        }
    })();
    var telemetry = new MdInlineTelemetry();
    var cache = new MdInlineCache(100, 60000);
    var seq = 0;                                     // requestId 自增
    var editorSeq = 0;                               // editorId 自增
    var providerRegistered = false;
    var cancellationGuardInstalled = false;
    var attachedEditors = new WeakSet();
    var states = new Map();                          // editor -> state
    var modelStates = new Map();                     // model -> state（provider 回调按 model 反查）

    function getMonaco() {
        try {
            if (global && global.monaco) return global.monaco;
        } catch (e) { /* 忽略 */ }
        return null;
    }

    function getInvoke() {
        try {
            if (global && global.__TAURI__ && global.__TAURI__.core &&
                typeof global.__TAURI__.core.invoke === 'function') {
                return global.__TAURI__.core.invoke.bind(global.__TAURI__.core);
            }
        } catch (e) { /* 忽略 */ }
        return null;
    }

    function triggerCommand(editor, commandId, args) {
        try {
            if (editor && typeof editor.trigger === 'function') {
                editor.trigger('mdgo-inline', commandId, args || null);
                return true;
            }
        } catch (e) { /* 忽略 */ }
        return false;
    }

    /** 事件 → 遥测计数键 */
    function counterFor(kind, meta) {
        if (kind === 'suggestion_accepted') {
            return (meta && meta.fullOrPartial === 'partial') ? 'acceptedPartial' : 'acceptedFull';
        }
        if (kind === 'suggestion_rejected') return 'rejected';
        if (kind === 'suggestion_expired') return 'expired';
        if (kind === 'suggestion_error') return 'errors';
        if (kind === 'suggestion_shown') return 'shown';
        return null;
    }

    /** 本地日期 YYYY-MM-DD（供后端按日聚合；时区语义由前端本地日历保证） */
    function todayLocalDate() {
        try {
            var d = new Date();
            var m = String(d.getMonth() + 1).padStart(2, '0');
            var day = String(d.getDate()).padStart(2, '0');
            return d.getFullYear() + '-' + m + '-' + day;
        } catch (e) {
            return '';
        }
    }

    /**
     * emit(kind, meta, opts)：本地 telemetry.record + Tauri 埋点 fire-and-forget。
     * opts.counted = true：该计数已由 MdInlineCore.suggest 记录，跳过本地计数（防重复）。
     * 埋点携带 dirPath + 本地日期：后端据此把元数据落库到 `{dir}/.mdgo/mdgo.db`，
     * 供知识库大屏做历史图形化统计（不记录正文，PRD §9.3）。
     */
    function emit(kind, meta, opts) {
        meta = meta || {};
        try {
            var counter = counterFor(kind, meta);
            if (counter && !(opts && opts.counted)) telemetry.record(counter, meta);
        } catch (e) { /* 忽略 */ }
        try {
            var invoke = getInvoke();
            if (invoke) {
                var payload = { kind: kind };
                for (var k in meta) {
                    if (Object.prototype.hasOwnProperty.call(meta, k) && meta[k] !== undefined) payload[k] = meta[k];
                }
                var date = todayLocalDate();
                if (date) payload.date = date;
                if (dirPath) payload.dirPath = dirPath;
                Promise.resolve(invoke('markdown_completion_event', { event: payload })).catch(function () { /* 吞错 */ });
            }
        } catch (e) { /* 忽略 */ }
    }

    /** 注入/更新当前知识库目录（main.html 在根目录变化时调用；空串 = 不入库） */
    function setDirPath(path) {
        dirPath = String(path == null ? '' : path).trim();
        return dirPath;
    }

    /** 平台化快捷键提示（设置页 tooltip / 文档使用，避免写死 Alt） */
    function getShortcutHints() {
        var mod = IS_MAC ? '⌘' : 'Ctrl';
        var alt = IS_MAC ? 'Option' : 'Alt';
        return {
            platform: IS_MAC ? 'mac' : 'windows',
            accept: 'Tab',
            dismiss: 'Esc',
            acceptWord: mod + '+→',
            acceptLine: mod + '+Shift+→',
            nextCandidate: alt + '+]',
            prevCandidate: alt + '+[',
            manual: alt + '+\\'
        };
    }

    /** 设置：校验合并；关闭时清理所有可见建议与在途请求 */
    function configure(patch) {
        try {
            if (patch && typeof patch === 'object') {
                if (typeof patch.enabled === 'boolean') settings.enabled = patch.enabled;
                if (typeof patch.autoTrigger === 'boolean') settings.autoTrigger = patch.autoTrigger;
                if (VALID_DEBOUNCE.indexOf(patch.debounceMs) >= 0) settings.debounceMs = patch.debounceMs;
                if (patch.length && VALID_LENGTH[patch.length]) settings.length = patch.length;
                if (patch.language && VALID_LANGUAGE[patch.language]) settings.language = patch.language;
                if (patch.style && VALID_STYLE[patch.style]) settings.style = patch.style;
            }
            // 关闭功能：立即隐藏建议并取消在途请求（PRD：关闭后不再发起自动请求）
            if (!settings.enabled) {
                states.forEach(function (st) {
                    try {
                        st.generation++;
                        clearTimer(st);
                        hideSuggestion(st);
                        cancelInflight(st);
                    } catch (e) { /* 忽略 */ }
                });
            }
        } catch (e) { /* 忽略 */ }
        return getSettings();
    }

    function getSettings() {
        return {
            enabled: settings.enabled,
            autoTrigger: settings.autoTrigger,
            debounceMs: settings.debounceMs,
            length: settings.length,
            language: settings.language,
            style: settings.style
        };
    }

    function pauseCurrentDoc(flag) {
        paused = (flag === undefined) ? true : !!flag;
        if (paused) {
            states.forEach(function (st) {
                try {
                    clearTimer(st);
                    hideSuggestion(st);
                } catch (e) { /* 忽略 */ }
            });
        }
        return paused;
    }

    function isPaused() { return paused; }

    function clearTimer(state) {
        try {
            if (state.timer) { clearTimeout(state.timer); state.timer = 0; }
            state.timerGen++;
        } catch (e) { /* 忽略 */ }
    }

    /** 自动触发去抖：抑制窗口内顺延到窗口结束 */
    function scheduleTrigger(state, delayMs) {
        try {
            clearTimer(state);
            if (!settings.enabled || !settings.autoTrigger || paused) return;
            var gen = ++state.timerGen;
            state.timer = setTimeout(function () {
                state.timer = 0;
                if (gen !== state.timerGen) return;
                var remain = state.suppressUntil - Date.now();
                if (remain > 0) { scheduleTrigger(state, remain); return; }
                fireTrigger(state);
            }, Math.max(0, delayMs));
        } catch (e) { /* 忽略 */ }
    }

    function scheduleDebounce(state) {
        scheduleTrigger(state, settings.debounceMs);
    }

    function fireTrigger(state) {
        try {
            if (!settings.enabled || paused) return;
            // 部分接受窗口内剩余 ghost text 仍在显示：不触发新请求（避免抖动/打断逐词接受）
            if (state.suggestionVisible && Date.now() < state.acceptGuardUntil) return;
            var sel = state.editor && state.editor.getSelection && state.editor.getSelection();
            if (sel && typeof sel.isEmpty === 'function' && !sel.isEmpty()) return; // 有选区不自动建议
            if (state.model && !isMarkdownModel(state.model)) return;
            state.manualArmed = false;    // 自动触发不得复用上一次手动触发标记
            state.schedulerFired = true;  // 放行标记：provider 只接受本模块调度的触发
            if (!triggerCommand(state.editor, 'editor.action.inlineSuggest.trigger')) {
                state.schedulerFired = false;
            }
        } catch (e) { /* 忽略 */ }
    }

    function isMarkdownModel(model) {
        try {
            if (!model) return false;
            if (typeof model.getLanguageId === 'function' && model.getLanguageId() === 'markdown') return true;
            if (typeof model.getModeId === 'function' && model.getModeId() === 'markdown') return true;
        } catch (e) { /* 忽略 */ }
        return false;
    }

    function hideSuggestion(state) {
        try {
            state.suggestionVisible = false;
            state.lastShownText = null;
            state.schedulerFired = false;
            triggerCommand(state.editor, 'editor.action.inlineSuggest.hide');
        } catch (e) { /* 忽略 */ }
    }

    /**
     * 建议生命周期编号（建议级事件去重）：
     *   每次展示 beginSuggestion → shownSeq++；接受/拒绝/过期三选一结算时 endSuggestion，
     *   同一建议只结算一次（Tab 接受与 handleEndOfLifetime 的时序不确定，互为兜底）。
     */
    function beginSuggestion(state) {
        try {
            state.shownSeq++;
            state.endedSeq = -1;
        } catch (e) { /* 忽略 */ }
    }

    function endSuggestion(state) {
        try {
            if (!state || state.shownSeq <= 0) return false;
            if (state.endedSeq === state.shownSeq) return false;
            state.endedSeq = state.shownSeq;
            return true;
        } catch (e) { /* 忽略 */ }
        return false;
    }

    function cancelInflight(state) {
        try {
            var invoke = getInvoke();
            for (var id in state.inflight) {
                if (Object.prototype.hasOwnProperty.call(state.inflight, id)) {
                    if (invoke) {
                        Promise.resolve(invoke('cancel_markdown_completion', { requestId: id })).catch(function () { /* 吞错 */ });
                    }
                }
            }
            state.inflight = Object.create(null);
        } catch (e) { /* 忽略 */ }
    }

    function documentIdOf(model) {
        try {
            if (model && model.uri && typeof model.uri.toString === 'function') return model.uri.toString();
            if (model && model.id != null) return String(model.id);
        } catch (e) { /* 忽略 */ }
        return 'unknown-doc';
    }

    // ---- 自动触发事件处理 ----

    function onContentChange(state, ev) {
        try {
            state.generation++;          // 在途结果立即失效（响应到达时校验 generation/版本/偏移）
            state.schedulerFired = false; // 旧调度标记作废
            state.skipNextPosition = true;
            var changes = (ev && ev.changes) || [];
            var single = changes.length === 1;
            var totalLen = 0;
            for (var i = 0; i < changes.length; i++) totalLen += (changes[i] && changes[i].text || '').length;

            // 1) 接受判定：单 change 的文本恰好等于上次展示的建议全文
            if (single && state.lastShownText && changes[0].text === state.lastShownText) {
                state.lastShownText = null;
                state.suggestionVisible = false;
                state.suppressUntil = Date.now() + 1000;
                if (endSuggestion(state)) {
                    emit('suggestion_accepted', { fullOrPartial: 'full', acceptedLength: totalLen });
                }
                scheduleDebounce(state);
                return;
            }
            // 2) 大段粘贴 / 撤销重做：抑制 800ms 并隐藏
            if (totalLen > 40 || (ev && (ev.isUndoing || ev.isRedoing))) {
                hideSuggestion(state);
                state.suppressUntil = Date.now() + 800;
                scheduleDebounce(state);
                return;
            }
            // 3) 部分接受窗口内继续变化：不判拒绝；否则视为"继续输入"而拒绝
            if (state.suggestionVisible && Date.now() >= state.acceptGuardUntil) {
                state.suggestionVisible = false;
                state.lastShownText = null;
                hideSuggestion(state);
                if (endSuggestion(state)) emit('suggestion_rejected', { reason: 'continued_typing' });
            }
            scheduleDebounce(state);
        } catch (e) { /* 忽略 */ }
    }

    function onCursorMove(state, ev) {
        try {
            state.schedulerFired = false;
            if (ev && typeof ev.reason === 'number') {
                // reason === 1（ContentFlush）：内容变更带动的光标位移，不算实质移动
                if (ev.reason === 1) { state.skipNextPosition = false; return; }
            } else if (state.skipNextPosition) {
                state.skipNextPosition = false;
                return;
            }
            state.skipNextPosition = false;
            hideSuggestion(state);    // 光标实质移动 → 当前建议失效
            scheduleDebounce(state);  // 并按新位置重判
        } catch (e) { /* 忽略 */ }
    }

    function onBlur(state) {
        try {
            state.generation++;
            state.manualArmed = false;
            clearTimer(state);
            hideSuggestion(state);
            cancelInflight(state);
        } catch (e) { /* 忽略 */ }
    }

    function onModelChange(state) {
        try {
            state.generation++;
            state.manualArmed = false;
            clearTimer(state);
            hideSuggestion(state);   // 切换文档 → 建议即失效
            cancelInflight(state);
            state.suppressUntil = 0;
            state.acceptGuardUntil = 0;
            if (state.model) modelStates.delete(state.model);
            state.model = (state.editor && state.editor.getModel) ? state.editor.getModel() : null;
            if (state.model) modelStates.set(state.model, state);
        } catch (e) { /* 忽略 */ }
    }

    function detach(state) {
        try {
            clearTimer(state);
            cancelInflight(state);
            hideSuggestion(state);
            for (var i = 0; i < state.disposables.length; i++) {
                try {
                    if (state.disposables[i] && state.disposables[i].dispose) state.disposables[i].dispose();
                } catch (e) { /* 忽略 */ }
            }
            state.disposables.length = 0;
            if (state.model) modelStates.delete(state.model);
            states.delete(state.editor);
            attachedEditors.delete(state.editor);
        } catch (e) { /* 忽略 */ }
    }

    // ---- Monaco provider ----

    function isEligible(state, model, manual) {
        try {
            if (!settings.enabled || paused) return false;
            // 自动触发受设置约束；手动触发（Alt+\）不受 autoTrigger 影响
            if (!manual && !settings.autoTrigger) return false;
            var sel = state.editor && state.editor.getSelection && state.editor.getSelection();
            if (sel && typeof sel.isEmpty === 'function' && !sel.isEmpty()) return false; // 有选区不自动建议
            if (!isMarkdownModel(model)) return false;
            return true;
        } catch (e) {
            return false;
        }
    }

    var EMPTY_RESULT = function () { return { items: [] }; };

    function provideInlineCompletions(model, position, context, token) {
        return provideInner(model, position, context, token).catch(EMPTY_RESULT);
    }

    async function provideInner(model, position, context, token) {
        try {
            var state = modelStates.get(model);
            if (!state || !states.has(state.editor)) return EMPTY_RESULT();
            // 调度权单一化：只有本模块的自动调度 / 手动触发可命中 provider；
            // Monaco 自身的逐键自动触发直接忽略（去抖与请求治理统一由 TriggerManager 负责）
            var manual = !!state.manualArmed;
            var armed = manual || !!state.schedulerFired;
            state.manualArmed = false;
            state.schedulerFired = false;
            if (!armed) return EMPTY_RESULT();
            if (!isEligible(state, model, manual)) return EMPTY_RESULT();

            var monaco = getMonaco();
            if (!monaco || typeof monaco.Range !== 'function') return EMPTY_RESULT();

            var text, offset, version;
            try {
                text = model.getValue();
                offset = model.getOffsetAt(position);
                version = model.getVersionId();
            } catch (e) {
                return EMPTY_RESULT();
            }
            if (typeof offset !== 'number' || offset < 0 || offset > text.length) return EMPTY_RESULT();

            var ctx = buildContext(text, offset, {
                prefixMaxChars: 3000,
                suffixMaxChars: 1200,
                language: settings.language
            });
            if (!ctx || !ctx.eligible) return EMPTY_RESULT();

            // 无 Tauri 环境：静默无建议（浏览器版不影响编辑）
            var invoke = getInvoke();
            if (!invoke) return EMPTY_RESULT();

            var requestId = 'ins-' + Date.now() + '-' + (++seq);
            var genAtStart = state.generation;
            var startedAt = Date.now();
            state.inflight[requestId] = true;

            // Monaco token 取消 → 通知 Rust 取消（节省网络与算力）+ 使在途结果失效
            var cancelSub = null;
            try {
                if (token && typeof token.onCancellationRequested === 'function') {
                    cancelSub = token.onCancellationRequested(function () {
                        try {
                            Promise.resolve(invoke('cancel_markdown_completion', { requestId: requestId })).catch(function () { /* 吞错 */ });
                        } catch (e) { /* 忽略 */ }
                        state.generation++;
                    });
                }
            } catch (e) { /* 忽略 */ }

            var request = {
                requestId: requestId,
                editorId: state.id,
                documentId: documentIdOf(model),
                documentVersion: version,
                cursorOffset: offset,
                language: ctx.language,
                blockType: ctx.blockType,
                headingPath: ctx.headingPath,
                prefix: ctx.prefix,
                suffix: ctx.suffix,
                localBlock: ctx.localBlock,
                stylePreference: settings.style,
                maxSuggestionLength: settings.length, // 契约：字符串 short|medium|long
                candidateCount: CANDIDATE_COUNT
            };

            var result;
            try {
                result = await MdInlineCore.suggest({
                    transport: function (req) {
                        // Tauri 命令参数按形参名包装（Rust: request: MarkdownCompletionRequest）
                        return Promise.resolve(invoke('complete_markdown_inline', { request: req }));
                    },
                    settings: settings,
                    cache: cache,
                    telemetry: telemetry,
                    request: request
                });
            } finally {
                delete state.inflight[requestId];
                try { if (cancelSub && cancelSub.dispose) cancelSub.dispose(); } catch (e) { /* 忽略 */ }
            }

            try { if (token && token.isCancellationRequested) return EMPTY_RESULT(); } catch (e) { /* 忽略 */ }
            if (state.generation !== genAtStart) return EMPTY_RESULT();

            if (result.error) {
                emit('suggestion_error', { errorCategory: result.error, requestId: requestId }, { counted: true });
                return EMPTY_RESULT();
            }
            if (result.stale) {
                emit('suggestion_expired', { reason: 'stale_response', requestId: requestId }, { counted: true });
                return EMPTY_RESULT();
            }
            if (!result.items || !result.items.length) return EMPTY_RESULT();

            // 响应到达时再校验一次文档版本与光标偏移（防止过期结果覆盖新内容）
            try {
                if (model.getVersionId() !== version) {
                    emit('suggestion_expired', { reason: 'document_changed', requestId: requestId });
                    return EMPTY_RESULT();
                }
                if (model.getOffsetAt(position) !== offset) {
                    emit('suggestion_expired', { reason: 'cursor_moved', requestId: requestId });
                    return EMPTY_RESULT();
                }
            } catch (e) {
                return EMPTY_RESULT();
            }

            // 组装 Monaco items（range 为光标点；Ghost Text 不写入真实文档）
            var items = [];
            for (var i = 0; i < result.items.length; i++) {
                var raw = result.items[i];
                var insertText = typeof raw === 'string' ? raw
                    : (raw && typeof raw.insertText === 'string' ? raw.insertText
                        : (raw && typeof raw.text === 'string' ? raw.text : ''));
                if (!insertText) continue;
                items.push({
                    insertText: insertText,
                    range: new monaco.Range(position.lineNumber, position.column, position.lineNumber, position.column)
                });
            }
            if (!items.length) return EMPTY_RESULT();

            state.lastShownText = items[0].insertText; // 供接受检测（Tab 插入文本匹配）
            state.suggestionVisible = true;
            beginSuggestion(state);
            // 通过版本/偏移校验、真正展示时才计 shown（本地 + 后端埋点各一次）
            emit('suggestion_shown', {
                latencyMs: Date.now() - startedAt,
                textLength: items[0].insertText.length,
                requestId: requestId
            });

            // completions 挂内部句柄，供 handlePartialAccept / freeInlineCompletions 反查
            var resultObj = { items: items, _mdgo: { state: state, requestId: requestId } };
            state.currentCompletions = resultObj; // 身份标记：释放旧结果时不误伤当前建议
            return resultObj;
        } catch (e) {
            return EMPTY_RESULT();
        }
    }

    var provider = {
        provideInlineCompletions: function (model, position, context, token) {
            return provideInlineCompletions(model, position, context, token);
        },
        /**
         * Monaco 生命周期：释放一次内联补全结果。
         *
         * 本版本 `InlineCompletionList.removeRef()` **无条件**调用该方法（无存在性判断），
         * 缺失会抛 `this.provider.freeInlineCompletions is not a function` 并中断
         * `triggerExplicitly`（自动/手动触发都会走这里）；同样本版本没有
         * `handleEndOfLifetime`，因此"建议结束"的兜底由本方法承担。
         *
         * 只处理"当前结果"：旧结果被释放时不能清掉正在展示的新建议状态。
         */
        freeInlineCompletions: function (completions) {
            try {
                var st = completions && completions._mdgo && completions._mdgo.state;
                if (!st) return;
                if (st.currentCompletions !== completions) return; // 过期结果释放：勿动当前建议
                st.currentCompletions = null;
                var wasVisible = st.suggestionVisible;
                st.suggestionVisible = false;
                st.lastShownText = null;
                // 建议在展示态被释放（编辑器换值/切换/被新结果替代）→ 计一次过期；只结算一次
                if (wasVisible && endSuggestion(st)) {
                    emit('suggestion_expired', { reason: 'disposed' });
                }
            } catch (e) { /* 忽略 */ }
        },
        /** P1：逐词/逐行部分接受（本地计数由 emit 统一，避免重复计数） */
        handlePartialAccept: function (completions, item, acceptedLength) {
            try {
                var st = completions && completions._mdgo && completions._mdgo.state;
                if (st && st.currentCompletions && completions !== st.currentCompletions) return; // 旧结果
                emit('suggestion_accepted', { fullOrPartial: 'partial', acceptedLength: acceptedLength });
                if (st) {
                    // 部分接受后剩余 Ghost Text 仍在显示：短窗内继续变化不判拒绝、也不重新触发
                    st.lastShownText = null;
                    st.acceptGuardUntil = Date.now() + 600;
                }
            } catch (e) { /* 忽略 */ }
        },
        /** 建议生命周期结束：接受 / 过期二选一结算（新版 Monaco 才有；与内容变更路径互为兜底） */
        handleEndOfLifetime: function (completions, item, reason) {
            try {
                var r = reason;
                var isAccepted = (r === 'accepted') ||
                    (r && typeof r === 'object' &&
                        (r.kind === 'accepted' || r.reason === 'accepted' || r.value === 'accepted'));
                var st = completions && completions._mdgo && completions._mdgo.state;
                if (!st) return;
                if (st.currentCompletions && completions !== st.currentCompletions) return; // 旧结果
                if (isAccepted) {
                    // Tab 全量接受：若 onDidChangeModelContent 尚未结算 → 兜底计一次
                    if (endSuggestion(st)) {
                        st.suppressUntil = Date.now() + 1000;
                        emit('suggestion_accepted', { fullOrPartial: 'full' });
                    }
                } else if (endSuggestion(st)) {
                    var reasonText = (typeof r === 'string') ? r : (r && (r.kind || r.reason || r.value)) || 'end_of_lifetime';
                    emit('suggestion_expired', { reason: String(reasonText) });
                }
                st.suggestionVisible = false;
                st.lastShownText = null;
            } catch (e) { /* 忽略 */ }
        }
    };

    /**
     * Monaco 内部取消拒绝的精准抑制（仅 CancellationError）。
     *
     * 触发场景：InlineCompletionsController 的 accessibility-signal autorun 使用
     * `timeout(50, cancelOnDispose(store))` 等待无障碍提示；当建议在窗口内被快速替换
     * （连续触发 / 快速输入 / Esc）时，`DisposableStore.clear()` 会 cancel 内部 token，
     * `timeout` 以 `CancellationError('Canceled')` 拒绝，而 Monaco 未 catch →
     * 控制台出现 `Uncaught (in promise) Canceled`。这是上游已知形态，属正常取消而非故障。
     *
     * 只吞 name/message 为 Canceled 的未处理拒绝，其余错误保持原样上报（不掩盖真实问题）。
     */
    function installCancellationGuard() {
        if (cancellationGuardInstalled) return;
        try {
            if (!global || typeof global.addEventListener !== 'function') return;
            global.addEventListener('unhandledrejection', function (ev) {
                try {
                    var r = ev && ev.reason;
                    if (!r) return;
                    var name = (r && r.name) || '';
                    var msg = (r && r.message) || (typeof r === 'string' ? r : '');
                    if (name === 'Canceled' || name === 'CancellationError' || msg === 'Canceled') {
                        if (typeof ev.preventDefault === 'function') ev.preventDefault();
                    }
                } catch (e) { /* 忽略 */ }
            });
            cancellationGuardInstalled = true;
        } catch (e) { /* 忽略 */ }
    }

    /** 首次 attach 时注册全局 markdown provider（幂等） */
    function ensureProvider() {
        if (providerRegistered) return true;
        try {
            var monaco = getMonaco();
            if (monaco && monaco.languages && typeof monaco.languages.registerInlineCompletionsProvider === 'function') {
                monaco.languages.registerInlineCompletionsProvider('markdown', provider);
                providerRegistered = true;
                installCancellationGuard();
            }
        } catch (e) { /* 忽略 */ }
        return providerRegistered;
    }

    /** addAction 包装：带 precondition 才不会无条件劫持键 */
    function addAction(editor, id, label, keybindings, precondition, run) {
        try {
            editor.addAction({
                id: id,
                label: label,
                keybindings: keybindings,
                precondition: precondition,
                run: run
            });
        } catch (e) { /* 忽略 */ }
    }

    function bindActions(editor, state) {
        var monaco = getMonaco();
        if (!monaco || !monaco.KeyCode || !monaco.KeyMod || typeof editor.addAction !== 'function') return;
        var KC = monaco.KeyCode;
        var KM = monaco.KeyMod;
        var Alt = (KM.Alt | 0);          // macOS = Option
        var Shift = (KM.Shift | 0);
        var CtrlCmd = (KM.CtrlCmd | 0);  // macOS = ⌘ / Windows·Linux = Ctrl

        // KeyCode 枚举兼容：不同 Monaco 版本命名不同——本仓捆绑版本为
        // Backslash=93 / BracketLeft=92 / BracketRight=94（旧版才是 US_BACKSLASH 等）。
        // 取不到时**必须**回落到 monaco 稳定数值：`Alt | undefined` 会静默退化成
        // 「Alt 单键」绑定，导致 Alt+\ 与 Alt+]/Alt+[ 完全无响应（V1.1 回归 bug）。
        var keyCodeNum = function (preferred, legacy, fallback) {
            if (typeof preferred === 'number') return preferred;
            if (typeof legacy === 'number') return legacy;
            return fallback;
        };
        var KC_BACKSLASH = keyCodeNum(KC.Backslash, KC.US_BACKSLASH, 93);
        var KC_BRACKET_LEFT = keyCodeNum(KC.BracketLeft, KC.US_OPEN_SQUARE_BRACKET, 92);
        var KC_BRACKET_RIGHT = keyCodeNum(KC.BracketRight, KC.US_CLOSE_SQUARE_BRACKET, 94);

        /** 手动触发统一入口（Action 键位与 DOM 兜底共用，300ms 去重防双触发） */
        var startManualRequest = function (ed) {
            try {
                if (!states.has(ed)) return; // 编辑器已销毁
                state.manualArmed = true;
                if (!triggerCommand(ed, 'editor.action.inlineSuggest.trigger')) {
                    state.manualArmed = false;
                }
            } catch (e) { /* 忽略 */ }
        };
        var fireManual = function (ed) {
            try {
                var now = Date.now();
                if (now - (state.lastManualTriggerAt || 0) < 300) return;
                state.lastManualTriggerAt = now;
                // 已有可见建议：先收起再触发——Monaco 在建议可见且上下文未变时
                // triggerExplicitly 会复用缓存结果、不会重新请求（PRD 要求手动触发一次请求）
                if (state.suggestionVisible) {
                    state.suggestionVisible = false;
                    state.lastShownText = null;
                    triggerCommand(ed, 'editor.action.inlineSuggest.hide');
                    setTimeout(function () { startManualRequest(ed); }, 0);
                    return;
                }
                startManualRequest(ed);
            } catch (e) { /* 忽略 */ }
        };

        // Tab：全量接受（precondition：有建议时才接管，否则走原生 Tab 行为）
        addAction(editor, 'mdgo.inlineSuggest.commit', 'MDGO: 接受内联建议',
            [KC.Tab], CONTEXT_VISIBLE,
            function (ed) { triggerCommand(ed, 'editor.action.inlineSuggest.commit'); });

        // Esc：忽略建议（确有建议可见 → 记 rejected）
        addAction(editor, 'mdgo.inlineSuggest.hide', 'MDGO: 忽略内联建议',
            [KC.Escape], CONTEXT_VISIBLE,
            function (ed) {
                try {
                    if (state.suggestionVisible && endSuggestion(state)) {
                        emit('suggestion_rejected', { reason: 'escape' });
                    }
                    state.suggestionVisible = false;
                    state.lastShownText = null;
                } catch (e) { /* 忽略 */ }
                triggerCommand(ed, 'editor.action.inlineSuggest.hide');
            });

        // P1 多候选切换：Alt+] / Alt+[
        addAction(editor, 'mdgo.inlineSuggest.showNext', 'MDGO: 下一个内联建议候选',
            [Alt | KC_BRACKET_RIGHT], CONTEXT_VISIBLE,
            function (ed) { triggerCommand(ed, 'editor.action.inlineSuggest.showNext'); });
        addAction(editor, 'mdgo.inlineSuggest.showPrevious', 'MDGO: 上一个内联建议候选',
            [Alt | KC_BRACKET_LEFT], CONTEXT_VISIBLE,
            function (ed) { triggerCommand(ed, 'editor.action.inlineSuggest.showPrevious'); });

        // P1 部分接受：⌘→ / Ctrl+→（逐词）、⌘Shift→ / Ctrl+Shift+→（逐行）
        // macOS 的 Option+→ 是系统级"按词移动"，因此逐词/逐行接受统一用 CtrlCmd
        addAction(editor, 'mdgo.inlineSuggest.acceptNextWord', 'MDGO: 接受下一个词',
            [CtrlCmd | KC.RightArrow], CONTEXT_VISIBLE,
            function (ed) { triggerCommand(ed, 'editor.action.inlineSuggest.acceptNextWord'); });
        addAction(editor, 'mdgo.inlineSuggest.acceptNextLine', 'MDGO: 接受下一行',
            [CtrlCmd | Shift | KC.RightArrow], CONTEXT_VISIBLE,
            function (ed) { triggerCommand(ed, 'editor.action.inlineSuggest.acceptNextLine'); });

        // 手动触发：Alt+\（autoTrigger 关闭时仍可用；precondition 限定编辑器聚焦）
        addAction(editor, 'mdgo.inlineSuggest.trigger', 'MDGO: 手动触发内联建议',
            [Alt | KC_BACKSLASH], 'editorTextFocus',
            function (ed) { fireManual(ed); });

        // 手动触发 DOM 兜底：不同键盘布局下 `Alt+\` 的 event.key 可能不是 '\'（如 '|'），
        // 且部分环境会先被系统/框架消费；这里按 `event.code === 'Backslash'` 再兜一层。
        // 与上面的 Action 键位共用 fireManual 去重，不会重复请求。
        try {
            var dom = editor.getDomNode ? editor.getDomNode() : null;
            if (dom && typeof dom.addEventListener === 'function') {
                var onKeyDown = function (e) {
                    try {
                        if (!e || !e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
                        if (!settings.enabled || paused) return;
                        var code = e.code || '';
                        var key = e.key || '';
                        if (code !== 'Backslash' && code !== 'IntlBackslash' && key !== '\\' && key !== '|') return;
                        if (state.model && !isMarkdownModel(state.model)) return;
                        e.preventDefault();
                        e.stopPropagation();
                        fireManual(state.editor);
                    } catch (err) { /* 忽略 */ }
                };
                dom.addEventListener('keydown', onKeyDown, true);
                state.disposables.push({
                    dispose: function () {
                        try { dom.removeEventListener('keydown', onKeyDown, true); } catch (err) { /* 忽略 */ }
                    }
                });
            }
        } catch (e) { /* 忽略 */ }
    }

    /**
     * attach(editor)：幂等（WeakSet）。
     * 注册 provider + 记录 editor/model 映射 + 绑快捷键 + 挂自动触发调度监听。
     */
    function attach(editor) {
        try {
            if (!editor) return false;
            if (attachedEditors.has(editor)) return true;
            attachedEditors.add(editor);
            ensureProvider();

            var state = {
                editor: editor,
                id: 'ed-' + (++editorSeq),
                model: (editor.getModel ? editor.getModel() : null),
                generation: 0,
                timer: 0,
                timerGen: 0,
                manualArmed: false,
                schedulerFired: false,
                lastManualTriggerAt: 0,
                currentCompletions: null,
                suppressUntil: 0,
                acceptGuardUntil: 0,
                lastShownText: null,
                suggestionVisible: false,
                shownSeq: 0,
                endedSeq: -1,
                skipNextPosition: false,
                inflight: Object.create(null),
                disposables: []
            };
            states.set(editor, state);
            if (state.model) modelStates.set(state.model, state);

            if (editor.onDidChangeModel) state.disposables.push(editor.onDidChangeModel(function () { onModelChange(state); }));
            if (editor.onDidChangeModelContent) state.disposables.push(editor.onDidChangeModelContent(function (ev) { onContentChange(state, ev); }));
            if (editor.onDidChangeCursorPosition) state.disposables.push(editor.onDidChangeCursorPosition(function (ev) { onCursorMove(state, ev); }));
            if (editor.onDidBlurEditorWidget) state.disposables.push(editor.onDidBlurEditorWidget(function () { onBlur(state); }));
            if (editor.onDispose) state.disposables.push(editor.onDispose(function () { detach(state); }));

            bindActions(editor, state);
            return true;
        } catch (e) {
            return false;
        }
    }

    /** 统计：本地快照 + 后端聚合（吞错） */
    async function getStats() {
        var out = { local: telemetry.snapshot(), backend: null };
        try {
            var invoke = getInvoke();
            if (invoke) out.backend = (await Promise.resolve(invoke('markdown_completion_stats'))) || null;
        } catch (e) {
            out.backend = null;
        }
        return out;
    }

    var MdInlineSuggest = {
        configure: configure,
        getSettings: getSettings,
        pauseCurrentDoc: pauseCurrentDoc,
        isPaused: isPaused,
        attach: attach,
        getStats: getStats,
        setDirPath: setDirPath,
        getShortcutHints: getShortcutHints,
        emit: function (kind, meta) { emit(kind, meta); }
    };

    return {
        MdInlineContext: MdInlineContext,
        MdInlineCache: MdInlineCache,
        MdInlineTelemetry: MdInlineTelemetry,
        MdInlineCore: MdInlineCore,
        MdInlineSuggest: MdInlineSuggest
    };
});
