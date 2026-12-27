/**
 * markdown-pipeline.js —— Markdown 语法层 + 块级增量渲染管线（P0/P1）
 *
 * 对应方案：docs/Markdown 编辑渲染一体化方案.md
 *   P0：语法层从 main.html 内联正则迁出为独立可测试模块（保真实现，
 *       仅修复“占位符可与用户文本冲突”的缺陷，其余输出与旧实现回归等价；
 *       tests/legacy-fns.js 为冻结基线）；
 *   P1：块级增量渲染（BlockRenderer）、双向滚动同步（ScrollSync）、
 *       IME 组合输入门闩（ImeGate）。
 *
 * 【全局出口（兼容旧调用方，链路闭合）】
 *   parseObsidianToHTML(text)  —— 语法层（原 main.html 内联实现）
 *   parseWiki(text)            —— [[双链]]（AI 聊天链路使用）
 *   markedMd(str)              —— marked.parse 包装
 *   window.MdSyntax / MdBlocks / MdScrollSync / MdIme —— 模块 API
 *
 * 【设计约定】
 *   - 本模块不依赖 main.html 的任何全局；渲染与后处理通过回调注入，
 *     Node 环境可加载纯函数部分（MdSyntax / MdBlocks.splitBlocks）做回归测试。
 *   - 块划分以 marked.lexer 顶层 token 为准（token.raw 拼接必须还原原文，
 *     否则整体降级为单块——宁可放弃增量性，不产生错误渲染）；
 *     %%注释%% / $$数学$$ / $行内数学$ / [[双链]] / ![[嵌入]] / `反引号串`
 *     等可跨行的语法区间标记为“不可分割”，落在其内部的块边界会被合并，
 *     保证逐块渲染 ≡ 整体渲染。
 *   - 脚注编号是全文累计计数：按块渲染时由外部传入 refIdStart 累计偏移，
 *     保证与整体渲染逐字一致。
 */
(function (global, factory) {
    'use strict';
    var api = factory(global);
    if (typeof module !== 'undefined' && module.exports) {
        module.exports = api;
    }
    if (global) {
        global.MdSyntax = api.MdSyntax;
        global.MdBlocks = api.MdBlocks;
        global.MdScrollSync = api.MdScrollSync;
        global.MdIme = api.MdIme;
        // 兼容旧全局入口：外部模块（canvas.js / slides.js / export.js / doc-qa.js 等）
        // 通过 window.parseObsidianToHTML / window.parseWiki / window.markedMd 调用。
        global.parseObsidianToHTML = api.MdSyntax.transform;
        global.parseWiki = api.MdSyntax.parseWiki;
        global.markedMd = api.MdSyntax.markedMd;
    }
    return api;
})(typeof window !== 'undefined' ? window : (typeof globalThis !== 'undefined' ? globalThis : this), function (global) {
    'use strict';

    /* ================================================================
     * MdSyntax —— 语法层（P0）
     * 与旧实现（tests/legacy-fns.js 冻结基线）逐行对应：
     *   1) 代码块/行内代码遮蔽（哨兵含 \u0000，杜绝与用户文本冲突）
     *   2) 依次转换：注释 / 高亮 / 嵌入 / 双链 / callout / 块ID /
     *      脚注 / 数学 / 标签
     *   3) 还原行内代码、代码块
     * 转换顺序与正则与旧实现严格一致（含旧实现的已知怪癖，
     * 例如脚注定义行会被先行的脚注引用正则消费——保持行为等价）。
     * ================================================================ */
    var _marked = null;
    function setMarked(m) { _marked = m; }
    function getMarked() {
        if (_marked && _marked.parse) return _marked;
        if (global && global.marked && global.marked.parse) return global.marked;
        if (typeof marked !== 'undefined' && marked && marked.parse) return marked;
        return null;
    }

    var SB_INLINE = '\u0000MDGO-INLINECODE-';
    var SB_BLOCK = '\u0000MDGO-CODEBLOCK-';
    var SB_END = '\u0000';

    /** [[双链]]（供 transform 与 AI 聊天链路共用） */
    function parseWiki(html) {
        return String(html == null ? '' : html).replace(/\[\[([^\|#\]]+)(?:\|([^\]]+))?\]\]([\r\n]*)/g, function (match, link, alias, newlines) {
            var displayText = alias || link;
            return '<a href="' + link + '" target="_blank" class="ob-internal-link">' + displayText + '</a>' + newlines;
        });
    }

    /** 步骤 1：遮蔽代码块与行内代码（与旧实现同正则；哨兵升级为 \u0000 包裹） */
    function maskCode(text, codeBlocks, inlineCodes) {
        var html = String(text).replace(/```[\s\S]*?```/g, function (match) {
            codeBlocks.push(match);
            return SB_BLOCK + (codeBlocks.length - 1) + SB_END;
        });
        html = html.replace(/`[^`]+`/g, function (match) {
            inlineCodes.push(match);
            return SB_INLINE + (inlineCodes.length - 1) + SB_END;
        });
        return html;
    }

    /**
     * 脚注引用计数：与 transform 第 8 步的正则命中集合一致
     * （先遮蔽代码、再删注释——引用正则运行时这些区域已不可见）。
     * 按块渲染时用于计算全文累计偏移 refIdStart。
     */
    function countFootnoteRefs(text) {
        var masked = maskCode(String(text == null ? '' : text), [], []);
        masked = masked.replace(/%%(.+?)%%/gs, '');
        var m = masked.match(/\[\^([^\]]+)\]/g);
        return m ? m.length : 0;
    }

    /**
     * 语法层主入口：Obsidian 方言 → HTML 片段（交给 marked 之前）。
     * @param opts.refIdStart 脚注编号起始值（按块渲染的累计偏移；默认 0）
     */
    function transform(text, opts) {
        if (text == null) return '';
        var refIdStart = (opts && opts.refIdStart) || 0;
        // —— 1. 保护代码块与行内代码 ——
        var codeBlocks = [];
        var inlineCodes = [];
        var html = maskCode(text, codeBlocks, inlineCodes);

        // —— 2. 行内注释 (Comments) ——
        html = html.replace(/%%(.+?)%%/gs, '');
        // —— 3. 高亮 (Highlight) ——
        html = html.replace(/==(.+?)==/g, '<span class="ob-highlight">$1</span>');
        // —— 4. 嵌入资源 (Embeds)：![[文件名|宽度]] ——
        html = html.replace(/\!\[\[([^\|#\]]+)(?:\|([^\]]+))?\]\]/g, function (match, fileName, width) {
            var style = width ? 'style="width: ' + width + 'px;"' : '';
            if (/\.(jpg|jpeg|png|gif|svg|webp)$/i.test(fileName)) {
                return '<img src="' + fileName + '" alt="' + fileName + '" ' + style + ' />';
            }
            return '<div class="ob-embedded-note" data-source="' + fileName + '">[Embedded: ' + fileName + ']</div>';
        });
        // —— 5. 双链 (WikiLinks) ——
        html = parseWiki(html);
        // —— 6. 标注 (Callouts) ——
        var calloutClasses = {
            note: 'ob-callout-note',
            info: 'ob-callout-info',
            tip: 'ob-callout-tip',
            warning: 'ob-callout-warning',
            danger: 'ob-callout-danger',
            error: 'ob-callout-error',
            success: 'ob-callout-success',
            question: 'ob-callout-question',
            abstract: 'ob-callout-abstract',
            quote: 'ob-callout-quote'
        };
        html = html.replace(/^>\s*\[!(\w+)\]\s*([^\n]*)((?:\n>.*)*)/gm, function (match, type, title, contentBlock) {
            var lowerType = type.toLowerCase();
            var className = calloutClasses[lowerType] || calloutClasses.note;
            var processedContent = contentBlock ? contentBlock.replace(/^>\s*/gm, '') : '';
            return '<div class="ob-callout ' + className + '"><div class="ob-callout-title">' + (title || type) + '</div>\n<div class="ob-callout-content">' + processedContent + '\n</div></div>';
        });
        // —— 7. 块 ID (Block identifiers) ——
        html = html.replace(/\s\^([a-zA-Z0-9\-]+)$/gm, ' <a target="_blank" name="$1" id="$1" class="ob-block-ref"></a>');
        // —— 8. 脚注 (Footnotes)：引用正则先行（与旧实现同序，行为等价）；
        //      编号为全文累计（按块渲染时由 refIdStart 续接）——
        var footnoteRefId = refIdStart;
        html = html.replace(/\[\^([^\]]+)\]/g, function (match, id) {
            footnoteRefId++;
            return '<sup class="ob-footnote-ref"><a target="_blank" href="#fn:' + id + '" class="ob-internal-link">' + footnoteRefId + '</a></sup>';
        });
        html = html.replace(/^\s*\[\^([^\]]+)\]:\s*(.*)$/gm, function (match, id, text) {
            return '<div class="ob-footnote" id="fn:' + id + '">' + id + ': ' + text + ' <a target="_blank" href="#fnref:' + id + '" class="ob-internal-link">↩</a></div>';
        });
        // —— 9. 数学公式 ——
        html = html.replace(/\$\$([\s\S]*?)\$\$/g, '<div class="ob-math-block">\\[$1\\]</div>');
        html = html.replace(/\$([^\$]+)\$/g, '\\($1\\)');
        // —— 10. 标签 (Tags) ——
        var parseTags = function (tags) {
            return tags.split(',').map(function (tag) { return tag.trim(); })
                .filter(function (tag) { return tag.length > 0; })
                .map(function (tag) { return '<span class="ob-tag">' + tag + '</span>'; }).join(' ');
        };
        html = html.replace(/tags:\s*\[([^\]]+)\]/g, function (match, tags) { return parseTags(tags); });
        html = html.replace(/tags:\s*(#\S+(?:\s*,\s*#\S+)*)/g, function (match, tags) { return parseTags(tags); });
        html = html.replace(/(<[^>]+>)|(^|\s)#([\w\/\-]+)/g, function (match, htmlTag, prefix, tag) {
            if (htmlTag) return htmlTag;
            return prefix + '<span class="ob-tag">#' + tag + '</span>';
        });

        // —— 11. 还原行内代码、代码块（顺序与旧实现一致）——
        html = html.replace(/\u0000MDGO-INLINECODE-(\d+)\u0000/g, function (match, index) {
            return inlineCodes[parseInt(index)] || match;
        });
        html = html.replace(/\u0000MDGO-CODEBLOCK-(\d+)\u0000/g, function (match, index) {
            return codeBlocks[parseInt(index)] || match;
        });
        return html;
    }

    /** marked.parse 包装（与旧实现一致：出错回退原文） */
    function markedMd(str) {
        if (!str) return '';
        function escapedFallback(text) {
            return String(text).replace(/[&<>"']/g, function (ch) {
                return ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch];
            }).replace(/\n/g, '<br>');
        }
        var m = getMarked();
        // 本函数会被直接插入 innerHTML/模板；解析器缺失或异常时只能返回安全文本，
        // 不能把原始 HTML 当“回退”交给 DOM。
        if (!m) return escapedFallback(str);
        try {
            return m.parse(str);
        } catch (error) {
            console.error('Markdown 解析错误:', error);
            return escapedFallback(str);
        }
    }

    /* ================================================================
     * MdBlocks —— 块划分与增量渲染（P1）
     * ================================================================ */

    /**
     * 可跨行、吞并块边界语法的“不可分割区间”。
     * 与 transform 中可跨行的正则一一对应（过近似安全：只会少切，不会错切）：
     *   %%注释%%（/gs）、$$数学$$、$行内数学$（[^$]+ 可跨行）、
     *   ![[嵌入]] / [[双链]]（[^] 可跨行）、`反引号串`（[^`] 可跨行——
     *   奇数反引号的病态输入会被遮蔽正则跨段配对，必须保持同块）。
     */
    function findUnbreakableSpans(src) {
        var spans = [];
        // 块级构造（注释 / 块级数学）允许跨空行；行内构造（$…$、反引号、[[]]、![[]]）
        // 不能跨空行——否则两个相邻段落里各有一个未配对的 "$"（如货币 $5 / $10）会被
        // 配成跨段 span，把块边界误判为“不可分割”，两个块被合并成一个（即时编辑点 B 显示 A+B）。
        function collect(re, allowBlankLine) {
            var m;
            re.lastIndex = 0;
            while ((m = re.exec(src)) !== null) {
                if (allowBlankLine || !/\n[ \t]*\n/.test(m[0])) {
                    spans.push([m.index, m.index + m[0].length]);
                }
                if (m[0].length === 0) re.lastIndex++;
            }
        }
        collect(/%%[\s\S]*?%%/g, true);          // %%注释%%（块级，可跨空行）
        collect(/\$\$[\s\S]*?\$\$/g, true);      // $$块级数学$$
        collect(/\$[^$]+\$/g, false);            // $行内数学$（不跨空行）
        collect(/\!\[\[[\s\S]*?\]\]/g, false);   // ![[嵌入]]
        collect(/\[\[[\s\S]*?\]\]/g, false);     // [[双链]]
        collect(/`[^`]+`/g, false);              // `行内代码`（不跨空行）
        return spans;
    }

    /** 行数占用语义：以 \n 结尾 → 占用换行数；否则占用换行数 + 1 */
    function linesOccupied(raw) {
        var n = 1;
        for (var i = 0; i < raw.length; i++) if (raw.charCodeAt(i) === 10) n++;
        return raw.length > 0 && raw.charCodeAt(raw.length - 1) === 10 ? n - 1 : n;
    }

    /**
     * 文本 → 块列表（每块携带 1 基闭区间行号 [startLine, endLine]）。
     * 失败或原文无法由 token.raw 还原时，降级为单块（保正确性）。
     * 返回：[{ raw, startLine, endLine }]
     */
    function splitBlocks(text) {
        var src = String(text == null ? '' : text);
        if (!src) return [];
        // 行尾归一化：marked.lexer 会把 CRLF 归一成 LF（token.raw 变短），
        // 若不归一化，offset !== src.length 会触发「整体降级为单块」——
        // 表现就是即时编辑点任意段落都显示整篇源码 / 分屏预览只有一个块。
        // CRLF/CR → LF 不改变行数，startLine/endLine 仍一一对应。
        src = src.replace(/\r\n?/g, '\n');
        var m = getMarked();
        var blocks = [];
        var offset = 0;
        if (m && typeof m.lexer === 'function') {
            try {
                var tokens = m.lexer(src);
                for (var i = 0; i < tokens.length; i++) {
                    var raw = tokens[i].raw != null ? String(tokens[i].raw) : '';
                    // 空白 token（块间空行）并入前一块，避免产生空块
                    if (tokens[i].type === 'space' && blocks.length > 0 && !blocks[blocks.length - 1].forcedOwn) {
                        blocks[blocks.length - 1].raw += raw;
                        offset += raw.length;
                        continue;
                    }
                    blocks.push({ raw: raw, start: offset, end: offset + raw.length });
                    offset += raw.length;
                }
            } catch (e) {
                blocks = [];
            }
        }
        if (offset !== src.length || blocks.length === 0) {
            return [{ raw: src, startLine: 1, endLine: countLinesTotal(src) }];
        }

        // 不可分割区间内的块边界 → 合并相邻块
        var spans = findUnbreakableSpans(src);
        var merged = [blocks[0]];
        for (var b = 1; b < blocks.length; b++) {
            var boundary = blocks[b].start;
            var inside = false;
            for (var s = 0; s < spans.length; s++) {
                if (boundary > spans[s][0] && boundary < spans[s][1]) { inside = true; break; }
            }
            if (inside) {
                var last = merged[merged.length - 1];
                last.raw += blocks[b].raw;
                last.end = blocks[b].end;
            } else {
                merged.push(blocks[b]);
            }
        }

        // 行号累计（1 基闭区间，连续覆盖全文）
        var line = 1;
        for (var k = 0; k < merged.length; k++) {
            var occ = linesOccupied(merged[k].raw);
            merged[k].startLine = line;
            merged[k].endLine = line + occ - 1;
            line += occ;
            delete merged[k].start;
            delete merged[k].end;
        }
        return merged;
    }

    function countLinesTotal(s) {
        var n = 1;
        for (var i = 0; i < s.length; i++) if (s.charCodeAt(i) === 10) n++;
        return s.length > 0 && s.charCodeAt(s.length - 1) === 10 ? n - 1 : n;
    }

    /**
     * 块级增量渲染器（DOM）。
     * @param opts {
     *   container: Element           —— 渲染根（.markdown-body）
     *   scrollEl: Element            —— 滚动容器（锚点校正用）
     *   renderHtml: async (md, refIdStart)=>html —— 单块渲染
     *                （注入 markedParse(parseObsidianToHTML(md, {refIdStart})))
     *   postProcess: async (container, {mathRoots}) —— 后处理（注入 postProcessMarkdown）
     * }
     */
    function BlockRenderer(opts) {
        this.container = opts.container;
        this.scrollEl = opts.scrollEl || opts.container;
        this.renderHtml = opts.renderHtml;
        this.postProcess = opts.postProcess || function () { };
        this.blocks = [];          // [{raw,startLine,endLine}]
        this.blockNodes = [];      // [[Node,...]] 内容节点（不含哨兵），与 blocks 对齐
        this.blockSentinels = [];  // [Comment] 每块一个哨兵注释节点，定位/替换用
        this.htmlCache = new Map(); // raw + refIdStart → html（LRU）
        this.cacheCap = opts.cacheCap || 400;
        this._seq = 0;
        this.onProgrammaticScroll = opts.onProgrammaticScroll || null; // (top)=>{} 程序化滚动登记（防回灌编辑器）
        this._layouts = null;   // 布局缓存：滚动同步只读，仅渲染/尺寸变化后重测（滚动事件零强制回流）
        this._layoutDirty = true;
    }

    BlockRenderer.prototype.reset = function () {
        this.blocks = [];
        this.blockNodes = [];
        this.blockSentinels = [];
        this.invalidateLayouts();
        if (this.container) this.container.textContent = '';
    };

    /** 渲染入口：增量更新到与 text 一致 */
    BlockRenderer.prototype.update = async function (text) {
        if (!this.container) return;
        // 后处理（mermaid/公式等）可能替换过块根节点：先刷新 blockNodes 的真实 DOM 引用
        try { this.syncNodesFromDom(); } catch (e) { }
        var seq = ++this._seq;
        var newBlocks = splitBlocks(text);
        // —— 最长公共前缀 / 后缀裁剪 ——
        var old = this.blocks;
        var lo = 0;
        var maxLo = Math.min(old.length, newBlocks.length);
        while (lo < maxLo && old[lo].raw === newBlocks[lo].raw) lo++;
        var hiOld = old.length, hiNew = newBlocks.length;
        while (hiOld > lo && hiNew > lo && old[hiOld - 1].raw === newBlocks[hiNew - 1].raw) { hiOld--; hiNew--; }

        // 全同：无 DOM 操作
        if (lo === old.length && lo === newBlocks.length) return;

        // —— 脚注编号累计偏移（与整体渲染逐字一致的关键）——
        var refStarts = this._computeRefStarts(newBlocks);

        // —— 渲染变更区间的新块 HTML ——
        var renderFns = [];
        for (var i = lo; i < hiNew; i++) {
            renderFns.push(this._renderBlockHtml(newBlocks[i].raw, refStarts[i]));
        }
        var htmls = await Promise.all(renderFns);
        if (seq !== this._seq) return; // 已被更新的更新覆盖，放弃落盘

        // —— 锚点捕获：渲染完成、DOM 替换前（异步渲染期间的用户滚动不丢失）——
        var anchor = this._captureAnchor(lo, hiOld);

        // —— 构建节点（每块：哨兵注释 + 内容节点）——
        var doc = this.container.ownerDocument || document;
        var newNodesByBlock = [];
        var newSentinels = [];
        var newRoots = [];
        for (var j = 0; j < htmls.length; j++) {
            var tpl = doc.createElement('template');
            tpl.innerHTML = htmls[j];
            var nodes = Array.prototype.slice.call(tpl.content.childNodes);
            newNodesByBlock.push(nodes);
            newSentinels.push(doc.createComment('mdgo-blk:' + (lo + j)));
            // 行号锚点属性：块级 data-md-line（调试/外部定位；同步走缓存布局，不依赖它）
            var blkInfo = newBlocks[lo + j];
            var lineAttr = blkInfo.startLine + '-' + blkInfo.endLine;
            for (var n = 0; n < nodes.length; n++) {
                if (nodes[n].nodeType === 1) {
                    try { nodes[n].setAttribute('data-md-line', lineAttr); } catch (e) { /* 容错 */ }
                    newRoots.push(nodes[n]);
                }
            }
        }

        // —— DOM 局部替换 ——
        this._replaceRange(lo, hiOld, newNodesByBlock, newSentinels);

        // —— 维护块表 ——
        Array.prototype.splice.apply(this.blocks, [lo, hiOld - lo].concat(newBlocks.slice(lo, hiNew)));
        Array.prototype.splice.apply(this.blockNodes, [lo, hiOld - lo].concat(newNodesByBlock));
        Array.prototype.splice.apply(this.blockSentinels, [lo, hiOld - lo].concat(newSentinels));
        // 未变更的后缀块复用旧对象：上方编辑导致行号变化时须同步刷新 startLine/endLine，
        // 否则布局/锚点/子锚点缓存的块行号与源码脱节（滚动同步、即时编辑点击映射都会错位）
        for (var sync = 0; sync < this.blocks.length && sync < newBlocks.length; sync++) {
            var sb = this.blocks[sync];
            var nb = newBlocks[sync];
            if (sb && nb && (sb.startLine !== nb.startLine || sb.endLine !== nb.endLine)) {
                sb.startLine = nb.startLine;
                sb.endLine = nb.endLine;
                sb._subLines = undefined; // 列表/表格子锚点行号需按新 startLine 重算
            }
        }

        this.invalidateLayouts(); // DOM 已变更：下方锚点恢复需按新布局重测一次
        this._restoreAnchor(anchor, lo, hiOld, hiNew);
        this.snapshotLayouts();

        // —— 后处理（一次调用；mathRoots 限定 KaTeX 仅扫描新块，其余绑定幂等）——
        if (newRoots.length && this.postProcess) {
            try {
                await this.postProcess(this.container, { mathRoots: newRoots });
            } catch (e) {
                console.error('块后处理失败:', e);
            }
        }
        // 后处理（KaTeX/出图等）可能再改高度；ResizeObserver 也会兜底失效，此处双保险
        this.invalidateLayouts();
    };

    /** 全文脚注编号累计：refStarts[i] = 第 i 块之前的引用总数（Map 缓存计数） */
    BlockRenderer.prototype._computeRefStarts = function (blocks) {
        if (!this._refCountCache) this._refCountCache = new Map();
        var cache = this._refCountCache;
        var starts = [];
        var acc = 0;
        for (var i = 0; i < blocks.length; i++) {
            var raw = blocks[i].raw;
            var c = cache.get(raw);
            if (c === undefined) {
                c = countFootnoteRefs(raw);
                cache.set(raw, c);
                if (cache.size > this.cacheCap * 2) {
                    cache.clear();
                }
            }
            starts.push(acc);
            acc += c;
        }
        return starts;
    };

    BlockRenderer.prototype._renderBlockHtml = function (raw, refIdStart) {
        var key = raw + '\u0000R' + refIdStart;
        var cached = this.htmlCache.get(key);
        if (cached !== undefined) {
            this.htmlCache.delete(key);
            this.htmlCache.set(key, cached); // LRU：命中后重插
            return Promise.resolve(cached);
        }
        var self = this;
        return Promise.resolve(this.renderHtml(raw, refIdStart)).then(function (html) {
            self.htmlCache.set(key, html);
            if (self.htmlCache.size > self.cacheCap) {
                var firstKey = self.htmlCache.keys().next().value;
                self.htmlCache.delete(firstKey);
            }
            return html;
        });
    };

    /** 哨兵定位的区间替换：旧 [lo,hiOld) 的哨兵+内容节点 → 新节点 */
    /**
     * 按注释哨兵顺序重新归集每块的当前 DOM 元素。
     * postProcess 会把部分块根节点替换成新元素（mermaid -> div.mermaid-output、
     * drawio -> iframe、公式 -> 渲染容器等），this.blockNodes 里的旧引用会脱离 DOM，
     * 导致布局测量为 0 / 再次更新时删不掉旧节点而出现重复内容。
     */
    BlockRenderer.prototype.syncNodesFromDom = function () {
        try {
            var els = [];
            var idx = -1;
            var child = this.container.firstChild;
            while (child) {
                if (child.nodeType === 8) {
                    if (child.nodeValue && String(child.nodeValue).indexOf('mdgo-blk:') === 0) idx++;
                } else if (child.nodeType === 1) {
                    if (child.classList && child.classList.contains('md-instant-editor-host')) { child = child.nextSibling; continue; }
                    if (idx >= 0) { if (!els[idx]) els[idx] = []; els[idx].push(child); }
                }
                child = child.nextSibling;
            }
            for (var i = 0; i < this.blocks.length; i++) {
                if (els[i] && els[i].length) this.blockNodes[i] = els[i].slice();
            }
        } catch (e) { }
    };

    BlockRenderer.prototype._replaceRange = function (lo, hiOld, newNodesByBlock, newSentinels) {
        var doc = this.container.ownerDocument || document;
        var frag = doc.createDocumentFragment();
        for (var i = 0; i < newNodesByBlock.length; i++) {
            frag.appendChild(newSentinels[i]);
            for (var j = 0; j < newNodesByBlock[i].length; j++) {
                frag.appendChild(newNodesByBlock[i][j]);
            }
        }
        // 插入锚点：旧区间之后的第一个哨兵；不存在则追加
        var endAnchor = (hiOld < this.blockSentinels.length && this.blockSentinels[hiOld])
            ? this.blockSentinels[hiOld]
            : (hiOld < this.blockNodes.length ? findFirstNode(this.blockNodes[hiOld]) : null);
        if (endAnchor && endAnchor.parentNode === this.container) {
            this.container.insertBefore(frag, endAnchor);
        } else {
            this.container.appendChild(frag);
        }
        // 移除旧节点（哨兵 + 内容；顺带销毁 tippy 实例，防止长会话泄漏）
        for (var k = lo; k < hiOld; k++) {
            var nodes = (this.blockNodes[k] || []).slice();
            if (this.blockSentinels[k]) nodes.unshift(this.blockSentinels[k]);
            for (var o = 0; o < nodes.length; o++) {
                var node = nodes[o];
                try {
                    if (node.nodeType === 1) {
                        if (node._tippy && node._tippy.destroy) node._tippy.destroy();
                        var all = node.querySelectorAll ? node.querySelectorAll('*') : [];
                        for (var q = 0; q < all.length; q++) {
                            if (all[q]._tippy && all[q]._tippy.destroy) all[q]._tippy.destroy();
                        }
                    }
                    if (node.parentNode) node.parentNode.removeChild(node);
                } catch (e) { /* 清理容错 */ }
            }
        }
    };

    function findFirstNode(nodes) {
        if (!nodes) return null;
        for (var i = 0; i < nodes.length; i++) if (nodes[i].nodeType === 1) return nodes[i];
        return nodes.length ? nodes[0] : null;
    }

    /** 块布局（相对滚动内容）：[{startLine,endLine,top,height}] */
    BlockRenderer.prototype.getBlockLayouts = function () {
        if (!this._layoutDirty && this._layouts) return this._layouts;
        try { this.syncNodesFromDom(); } catch (e) { }
        var out = [];
        if (!this.scrollEl) return out;
        var scrollRect = this.scrollEl.getBoundingClientRect();
        var base = scrollRect.top - this.scrollEl.scrollTop;
        var lastBottom = 0;
        for (var i = 0; i < this.blocks.length; i++) {
            var b = this.blocks[i];
            var nodes = this.blockNodes[i];
            var first = null, last = null;
            if (nodes) {
                for (var j = 0; j < nodes.length; j++) {
                    if (nodes[j].nodeType !== 1) continue;
                    if (!first) first = nodes[j];
                    last = nodes[j];
                }
            }
            if (!first) {
                // 无元素节点的块（空白/纯注释）：占位保持行号区间连续，二分查找不错位
                out.push({ startLine: b.startLine, endLine: b.endLine, top: lastBottom, height: 1, subs: null });
                lastBottom += 1;
                continue;
            }
            var r1 = first.getBoundingClientRect();
            var r2 = last.getBoundingClientRect();
            var top = r1.top - base;
            var bottom = r2.bottom - base;
            var entry = {
                startLine: b.startLine,
                endLine: b.endLine,
                top: top,
                height: Math.max(1, bottom - top),
                subs: null
            };
            var subs = this._measureSubs(b, first, base);
            if (subs) entry.subs = subs;
            out.push(entry);
            if (bottom > lastBottom) lastBottom = bottom;
        }
        this._layouts = out;
        this._layoutDirty = false;
        return out;
    };

    /**
     * 布局缓存失效：DOM 替换 / 后处理 / 容器尺寸变化后调用。
     * 缓存命中时滚动同步不触发任何 getBoundingClientRect（零强制回流）。
     */
    BlockRenderer.prototype.invalidateLayouts = function () {
        this._layoutDirty = true;
        this._layouts = null;
    };

    /**
     * 子锚点测量：列表按顶层 item、表格按渲染行，行号由源码推导。
     * 元素数与推导行数不一致（结构意外）→ 返回 null，退回块级线性插值（安全降级）。
     */
    BlockRenderer.prototype._measureSubs = function (b, root, base) {
        var tag = root.tagName;
        var subLines = null;
        var els = null;
        var i;
        if (tag === 'UL' || tag === 'OL') {
            if (b._subLines === undefined) b._subLines = computeListItemLines(b.raw, b.startLine);
            subLines = b._subLines;
            if (!subLines) return null;
            els = [];
            for (i = 0; i < root.children.length; i++) {
                if (root.children[i].tagName === 'LI') els.push(root.children[i]);
            }
        } else if (tag === 'TABLE') {
            if (b._subLines === undefined) b._subLines = computeTableRowLines(b.raw, b.startLine);
            subLines = b._subLines;
            if (!subLines) return null;
            els = Array.prototype.slice.call(root.querySelectorAll('tr'));
        } else {
            return null;
        }
        if (!els || els.length !== subLines.length) return null;
        var subs = [];
        for (i = 0; i < els.length; i++) {
            var r = els[i].getBoundingClientRect();
            var t = r.top - base;
            var endLine = (i + 1 < subLines.length) ? subLines[i + 1] - 1 : b.endLine;
            subs.push({
                line: subLines[i],
                endLine: Math.max(subLines[i], endLine),
                top: t,
                height: Math.max(1, (r.bottom - base) - t)
            });
        }
        return subs;
    };

    /** 列表块：顶层 item 标记行 → 子锚点行号（嵌套行归属父 item 区间） */
    function computeListItemLines(raw, startLine) {
        var lines = String(raw == null ? '' : raw).split('\n');
        while (lines.length && lines[lines.length - 1] === '') lines.pop();
        var marker = /^([ \t]*)(?:[-*+]|\d+[.)])[ \t]+/;
        var indent = null;
        var out = [];
        for (var i = 0; i < lines.length; i++) {
            var m = marker.exec(lines[i]);
            if (!m) continue;
            var ind = m[1].replace(/\t/g, '  ').length;
            if (indent === null) indent = ind;
            if (ind === indent) out.push(startLine + i);
        }
        return out.length > 0 ? out : null;
    }

    /** 表格块：源码行 → 渲染 tr 行号（header=首行，分隔行不渲染，数据行顺序对应） */
    function computeTableRowLines(raw, startLine) {
        var lines = String(raw == null ? '' : raw).split('\n');
        while (lines.length && lines[lines.length - 1] === '') lines.pop();
        if (lines.length < 2) return null;
        var out = [startLine];
        for (var i = 2; i < lines.length; i++) out.push(startLine + i);
        return out;
    }

    /** 二分：首个 endLine >= line 的块（layouts 按文档序、行号连续） */
    function findBlockIndexByLine(layouts, line) {
        var lo = 0, hi = layouts.length - 1, res = layouts.length - 1;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (layouts[mid].endLine >= line) { res = mid; hi = mid - 1; } else lo = mid + 1;
        }
        return res;
    }

    /** 二分：首个 bottom > y 的块 */
    function findBlockIndexByY(layouts, y) {
        var lo = 0, hi = layouts.length - 1, res = layouts.length - 1;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (layouts[mid].top + layouts[mid].height > y) { res = mid; hi = mid - 1; } else lo = mid + 1;
        }
        return res;
    }

    /** 二分：包含 line 的子锚点（返回最后一个 line <= 目标的项） */
    function findSubIndexByLine(subs, line) {
        var lo = 0, hi = subs.length - 1, res = 0;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (subs[mid].line <= line) { res = mid; lo = mid + 1; } else hi = mid - 1;
        }
        return res;
    }

    /** 二分：首个 bottom > y 的子锚点 */
    function findSubIndexByY(subs, y) {
        var lo = 0, hi = subs.length - 1, res = 0;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (subs[mid].top + subs[mid].height > y) { res = mid; hi = mid - 1; } else lo = mid + 1;
        }
        return res;
    }

    /** 布局快照：记录当前块布局，供异步高度变化（Mermaid 出图等）后的锚定校正 */
    BlockRenderer.prototype.snapshotLayouts = function () {
        this._lastLayouts = this.getBlockLayouts();
    };

    /**
     * 异步高度变化后的滚动锚定校正：
     * 以快照（变化前）的锚块 + 块内偏移为准，在新布局中恢复阅读位置。
     * 锚块自身长高时其 top 不变 → 无跳动。
     */
    BlockRenderer.prototype.realignToSnapshot = function () {
        if (!this.scrollEl || !this._lastLayouts || !this._lastLayouts.length) return;
        var oldLayouts = this._lastLayouts;
        var scrollTop = this.scrollEl.scrollTop;
        var idx = findBlockIndexByY(oldLayouts, scrollTop);
        var offset = scrollTop - oldLayouts[idx].top;
        this.invalidateLayouts(); // 出图/尺寸变化后强制重测，不吃陈旧缓存
        var newLayouts = this.getBlockLayouts();
        if (!newLayouts.length) return;
        if (idx >= newLayouts.length) idx = newLayouts.length - 1;
        var target = Math.max(0, newLayouts[idx].top + offset);
        if (Math.abs(scrollTop - target) > 1) {
            this._writeScrollTop(target);
        }
        this._lastLayouts = newLayouts;
    };

    /** 程序化滚动：写入并登记给同步器（回声抑制），杜绝锚点校正反向拖动编辑器 */
    BlockRenderer.prototype._writeScrollTop = function (target) {
        if (!this.scrollEl) return;
        this.scrollEl.scrollTop = target;
        var actual = this.scrollEl.scrollTop; // 读回实际落点（含边界钳制）
        if (typeof this.onProgrammaticScroll === 'function') {
            try { this.onProgrammaticScroll(actual); } catch (e) { /* 同步器容错 */ }
        }
    };

    BlockRenderer.prototype._captureAnchor = function (lo, hiOld) {
        if (!this.scrollEl) return null;
        var scrollTop = this.scrollEl.scrollTop;
        var layouts = this.getBlockLayouts();
        var idx = -1;
        for (var i = 0; i < layouts.length; i++) {
            if (layouts[i].top + layouts[i].height > scrollTop) { idx = i; break; }
        }
        if (idx < 0) return null;
        return {
            index: idx,
            offset: scrollTop - layouts[idx].top,
            lo: lo,
            hiOld: hiOld
        };
    };

    BlockRenderer.prototype._restoreAnchor = function (anchor, lo, hiOld, hiNew) {
        if (!anchor || !this.scrollEl) return;
        // 旧索引 → 新索引（变更区间内退到区间起点）
        var idx = anchor.index;
        if (idx >= hiOld) idx = idx + (hiNew - hiOld);
        else if (idx >= lo) idx = lo;
        var layouts = this.getBlockLayouts();
        if (!layouts.length) return;
        idx = Math.min(idx, layouts.length - 1);
        var target = Math.max(0, layouts[idx].top + anchor.offset);
        if (Math.abs(this.scrollEl.scrollTop - target) > 1) {
            this._writeScrollTop(target);
        }
    };

    /* ================================================================
     * MdScrollSync —— 双向滚动同步（P1 / B 方案）
     * 编辑器 ⇄ 预览共用同一条“分段线性映射”，两方向互为逆映射（无累积漂移）：
     *   锚点 = 块 → 块内子锚点（列表 item / 表格行，渲染后实测）；
     *   编辑器像素区间由 getTopForLineNumber 求取（亚行精度、适配折行）；
     *   布局读 BlockRenderer 缓存，滚动事件零强制回流。
     * 防振荡 = 短锁（下一帧释放）+ 写穿值比对；渲染器程序化滚动经
     *   noteProgrammaticPreviewScroll 登记后不再回灌编辑器。
     * ================================================================ */
    function ScrollSync(opts) {
        this.editor = opts.editor;
        // previewEl 支持单个元素或数组（防御：多层容器都可能承载滚动）
        this.previewEls = Array.isArray(opts.previewEl) ? opts.previewEl.filter(Boolean) : [opts.previewEl].filter(Boolean);
        this.previewEl = this.previewEls[0] || null;
        this.renderer = opts.renderer;
        this.offset = opts.offset || 0;
        this._lock = false;
        this._disposed = false;
        this._disposables = [];
        this._lastPreviewTop = this.previewEl ? this.previewEl.scrollTop : 0;
        this._setEditorTop = 0; // 最近一次程序化写入编辑器的 scrollTop（回声比对）
        try {
            if (this.editor && typeof this.editor.getScrollTop === 'function') this._setEditorTop = this.editor.getScrollTop();
        } catch (e) { /* 容错 */ }
        var self = this;

        if (this.editor && typeof this.editor.onDidScrollChange === 'function') {
            this._disposables.push(this.editor.onDidScrollChange(function (e) {
                if (self._disposed || self._lock) return;
                // 写穿值比对：自己 setScrollTop 触发的回声直接忽略（不依赖时序）
                if (e && typeof e.scrollTop === 'number' && Math.abs(e.scrollTop - self._setEditorTop) < 1) return;
                self._fromEditor();
            }));
        }
        for (var e = 0; e < this.previewEls.length; e++) {
            (function (el) {
                if (!el.addEventListener) return;
                var handler = function () {
                    if (self._disposed || self._lock) return;
                    var delta = Math.abs(el.scrollTop - self._lastPreviewTop);
                    if (delta < 2) return;
                    self._fromPreview(el);
                };
                el.addEventListener('scroll', handler, { passive: true });
                self._disposables.push({ dispose: function () { el.removeEventListener('scroll', handler); } });
            })(this.previewEls[e]);
        }
    }

    ScrollSync.prototype._lockBriefly = function () {
        var self = this;
        this._lock = true;
        if (typeof requestAnimationFrame === 'function') {
            requestAnimationFrame(function () { self._lock = false; });
        } else {
            setTimeout(function () { self._lock = false; }, 16);
        }
    };

    /** 渲染器程序化滚动登记（锚点恢复/出图校正）：更新写穿值 + 短锁，不回灌编辑器 */
    ScrollSync.prototype.noteProgrammaticPreviewScroll = function (top) {
        if (this._disposed) return;
        this._lastPreviewTop = top;
        this._lockBriefly();
    };

    /** 编辑器行区间 → 编辑器像素区间（亚行精度；不支持的环境返回 null 走行数回退） */
    ScrollSync.prototype._editorRange = function (startLine, endLine) {
        var ed = this.editor;
        if (!ed || typeof ed.getTopForLineNumber !== 'function' || typeof ed.getScrollTop !== 'function') return null;
        try {
            var lineCount = 1;
            if (typeof ed.getModel === 'function') {
                var model = ed.getModel();
                if (model && typeof model.getLineCount === 'function') lineCount = model.getLineCount();
            }
            var top = ed.getTopForLineNumber(startLine);
            if (!(top >= 0)) return null;
            var bottom;
            if (endLine < lineCount) {
                bottom = ed.getTopForLineNumber(endLine + 1); // 下一行行顶 = 本行行底
            } else {
                // 末块：越界行会被钳制，用末行 + 行高估算
                bottom = ed.getTopForLineNumber(endLine);
                var prev = endLine > 1 ? ed.getTopForLineNumber(endLine - 1) : top;
                bottom = bottom + Math.max(1, bottom - prev);
            }
            if (!(bottom > top)) bottom = top + 1;
            return { top: top, bottom: bottom };
        } catch (err) { return null; }
    };

    ScrollSync.prototype._fromEditor = function () {
        if (!this.previewEls.length || !this.renderer) return;
        var ed = this.editor;
        var ranges = ed.getVisibleRanges ? ed.getVisibleRanges() : null;
        if (!ranges || !ranges.length) return;
        var line = ranges[0].startLineNumber;
        var layouts = this.renderer.getBlockLayouts();
        if (!layouts.length) return;
        var block = layouts[findBlockIndexByLine(layouts, line)];
        var anchor = block;
        if (block.subs && block.subs.length) {
            anchor = block.subs[findSubIndexByLine(block.subs, line)];
        }
        // 块级锚点字段为 startLine，子锚点为 line —— 统一取行区间
        var anchorLine = anchor.line != null ? anchor.line : anchor.startLine;
        var anchorEnd = anchor.endLine;
        var frac;
        var rng = this._editorRange(anchorLine, anchorEnd);
        if (rng) {
            // 视口顶在锚点像素区间中的比例（亚行精度、适配折行）
            frac = (ed.getScrollTop() - rng.top) / (rng.bottom - rng.top);
        } else {
            var lineCount = Math.max(1, anchorEnd - anchorLine + 1);
            frac = (line - anchorLine) / lineCount;
        }
        frac = Math.min(1, Math.max(0, frac));
        var target = Math.max(0, anchor.top + frac * anchor.height + this.offset);
        this._lockBriefly();
        for (var i = 0; i < this.previewEls.length; i++) {
            this.previewEls[i].scrollTop = target;
        }
        // 写穿值：记录预览实际落点（含边界钳制），供预览 scroll 回声比对
        this._lastPreviewTop = this.previewEl ? this.previewEl.scrollTop : target;
    };

    ScrollSync.prototype._fromPreview = function (srcEl) {
        var ed = this.editor;
        if (!ed || !this.renderer) return;
        var el = srcEl || this.previewEl;
        var y = el.scrollTop;
        this._lastPreviewTop = y;
        var layouts = this.renderer.getBlockLayouts();
        if (!layouts.length) return;
        var block = layouts[findBlockIndexByY(layouts, y)];
        var anchor = block;
        if (block.subs && block.subs.length) {
            anchor = block.subs[findSubIndexByY(block.subs, y)];
        }
        // 块级锚点字段为 startLine，子锚点为 line —— 统一取行区间
        var anchorLine = anchor.line != null ? anchor.line : anchor.startLine;
        var anchorEnd = anchor.endLine;
        var frac = Math.min(1, Math.max(0, (y - anchor.top) / Math.max(1, anchor.height)));
        this._lockBriefly();
        // 主路径：与 _fromEditor 同一条映射的逆向 —— 锚点像素区间 → 编辑器像素 scrollTop
        var rng = this._editorRange(anchorLine, anchorEnd);
        if (rng && typeof ed.setScrollTop === 'function') {
            this._setEditorTop = Math.max(0, rng.top + frac * (rng.bottom - rng.top) + this.offset);
            ed.setScrollTop(this._setEditorTop);
            try { this._setEditorTop = ed.getScrollTop(); } catch (e) { /* 读回实际落点 */ }
            return;
        }
        // 回退：行顶对齐（缺像素 API 的环境）
        var lineCount = Math.max(1, anchorEnd - anchorLine + 1);
        var lineNo = Math.max(1, Math.round(anchorLine + frac * (lineCount - 1)));
        if (typeof ed.getScrolledVisiblePosition === 'function' && typeof ed.setScrollTop === 'function') {
            try {
                var pos = ed.getScrolledVisiblePosition({ lineNumber: lineNo, column: 1 });
                if (pos && typeof pos.top === 'number') {
                    this._setEditorTop = Math.max(0, pos.top + this.offset);
                    ed.setScrollTop(this._setEditorTop);
                    try { this._setEditorTop = ed.getScrollTop(); } catch (e) { /* 读回实际落点 */ }
                    return;
                }
            } catch (e) { /* 回退 */ }
        }
        if (typeof ed.revealLine === 'function') {
            ed.revealLine(lineNo);
        }
    };

    ScrollSync.prototype.dispose = function () {
        this._disposed = true;
        for (var i = 0; i < this._disposables.length; i++) {
            try { this._disposables[i].dispose(); } catch (e) { }
        }
        this._disposables = [];
    };

    /* ================================================================
     * MdIme —— IME 组合输入门闩（P1）
     * 组合输入期间冻结预览更新（compositionend 后补一次），
     * 避免拼音/假名输入过程中反复渲染与无谓重排。
     * ================================================================ */
    function ImeGate(domNode, onCompositionEnd) {
        this.composing = false;
        this._onEnd = onCompositionEnd || null;
        this._node = domNode || null;
        if (!domNode || typeof domNode.addEventListener !== 'function') return;
        var self = this;
        this._start = function () { self.composing = true; };
        this._end = function () {
            self.composing = false;
            if (self._onEnd) self._onEnd();
        };
        domNode.addEventListener('compositionstart', this._start, true);
        domNode.addEventListener('compositionend', this._end, true);
    }

    ImeGate.prototype.dispose = function () {
        if (!this._node || !this._start) return;
        try {
            this._node.removeEventListener('compositionstart', this._start, true);
            this._node.removeEventListener('compositionend', this._end, true);
        } catch (e) { }
        this._node = null;
    };

    return {
        MdSyntax: {
            transform: transform,
            parseWiki: parseWiki,
            markedMd: markedMd,
            setMarked: setMarked,
            maskCode: maskCode,
            countFootnoteRefs: countFootnoteRefs
        },
        MdBlocks: {
            splitBlocks: splitBlocks,
            findUnbreakableSpans: findUnbreakableSpans,
            BlockRenderer: BlockRenderer
        },
        MdScrollSync: { ScrollSync: ScrollSync },
        MdIme: { ImeGate: ImeGate }
    };
});
