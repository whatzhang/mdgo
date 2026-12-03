/**
 * tree-completion/context.js —— 节点补全上下文构建（纯逻辑）
 *
 * 输入适配器提供的节点快照，输出请求上下文（预算裁剪 + 语言检测）。
 * 不访问 DOM / 不发起请求，Node 与浏览器均可加载（UMD）。
 *
 * 预算（超限按优先级裁剪）：
 *   当前节点文本 > 父链末尾 > 兄弟 > 子节点 > 备注；
 *   父链 ≤ 6 段（每段 ≤ 60 字）、兄弟 ≤ 7、子节点 ≤ 8、备注 ≤ 200、总计 ≤ 2000 字符。
 */
(function (global, factory) {
    'use strict';
    var api = factory();
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
    if (global) global.MdTreeContext = api;
    return api;
})(typeof window !== 'undefined' ? window : globalThis, function () {
    'use strict';

    var BUDGET = Object.freeze({
        pathSegments: 6,
        pathSegmentChars: 60,
        siblings: 7,
        children: 8,
        noteChars: 200,
        totalChars: 2000
    });

    var RE_CJK = /[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\u3007]/g;

    /** 各编辑器新建文档时的根节点默认标题：这类"占位根节点"不触发 AI 建议。 */
    var DEFAULT_ROOT_TEXT = Object.freeze({
        mindmap: '思维导图',
        outline: '大纲笔记'
    });

    /** 归一化单段文本：换行折叠为空格、去首尾空白、按字符上限截断 */
    function cleanSegment(value, maxChars) {
        var s = String(value == null ? '' : value).replace(/\r\n?/g, '\n').replace(/\s+/g, ' ').trim();
        return s.length > maxChars ? s.slice(0, maxChars) : s;
    }

    function cleanList(list, maxChars, limit) {
        var out = [];
        if (!Array.isArray(list)) return out;
        for (var i = 0; i < list.length && out.length < limit; i++) {
            var s = cleanSegment(list[i], maxChars);
            if (s) out.push(s);
        }
        return out;
    }

    /** 兄弟：前 5 + 后 2（保持上下文顺序，去重） */
    function pickSiblings(list) {
        var all = cleanList(list, BUDGET.pathSegmentChars, 64);
        if (all.length <= BUDGET.siblings) return all;
        var head = all.slice(0, 5);
        var tail = all.slice(-2);
        var out = head.slice();
        for (var i = 0; i < tail.length; i++) {
            if (out.indexOf(tail[i]) < 0) out.push(tail[i]);
        }
        return out.slice(0, BUDGET.siblings);
    }

    function detectLanguage(parts) {
        var seg = parts.join('\n');
        if (seg.length > 1500) seg = seg.slice(seg.length - 1500);
        if (!seg.length) return 'en';
        var cjk = seg.match(RE_CJK);
        var ratio = (cjk ? cjk.length : 0) / seg.length;
        return ratio > 0.05 ? 'zh-CN' : 'en';
    }

    function totalLength(fields) {
        var total = 0;
        total += String(fields.nodeText || '').length;
        total += fields.note ? fields.note.length : 0;
        for (var i = 0; i < fields.nodePath.length; i++) total += fields.nodePath[i].length + 3;
        for (var j = 0; j < fields.siblings.length; j++) total += fields.siblings[j].length + 3;
        for (var k = 0; k < fields.children.length; k++) total += fields.children[k].length + 3;
        return total;
    }

    /**
     * 构建请求上下文；上下文不足（空树且无结构信息）返回 null。
     * @param {Object} input
     * @param {'mindmap'|'outline'} input.surface
     * @param {'node_text'|'child_nodes'} input.mode
     * @param {{id:string,text:string,depth:number,isRoot:boolean,hasChildren:boolean}} input.node
     * @param {string[]} [input.path] 根→父
     * @param {string[]} [input.siblings]
     * @param {string[]} [input.children]
     * @param {string|null} [input.note]
     * @param {number} [input.treeSize]
     * @param {'auto'|'zh'|'en'} [input.language]
     * @param {string} [input.style]
     * @param {string} [input.length]
     * @param {number} [input.candidateCount]
     */
    function build(input) {
        if (!input || !input.node || !input.node.id) return null;

        var nodeText = cleanSegment(input.node.text, BUDGET.totalChars);
        // 根节点仍是新建文档的默认占位文字（思维导图 / 大纲笔记）时，不触发任何补全
        if (input.node.isRoot) {
            var defaultRoot = DEFAULT_ROOT_TEXT[input.surface];
            if (defaultRoot && String(input.node.text == null ? '' : input.node.text).trim() === defaultRoot) {
                return null;
            }
        }
        var nodePath = cleanList(input.path, BUDGET.pathSegmentChars, 64).slice(-BUDGET.pathSegments);
        var siblings = pickSiblings(input.siblings);
        var children = cleanList(input.children, BUDGET.pathSegmentChars, BUDGET.children);
        var note = input.note ? cleanSegment(input.note, BUDGET.noteChars) : null;
        var treeSize = typeof input.treeSize === 'number' && input.treeSize >= 0 ? Math.floor(input.treeSize) : 0;

        var hasContext = !!(nodeText || nodePath.length || siblings.length || children.length || note);
        // 空树/孤立根节点：无任何结构上下文 → 不建议
        if (!hasContext && treeSize <= 1) return null;
        if (!hasContext) return null;

        var fields = { nodeText: nodeText, nodePath: nodePath, siblings: siblings, children: children, note: note };
        // 预算裁剪：子节点 → 兄弟 → 备注 → 父链（从最上层丢弃）
        while (totalLength(fields) > BUDGET.totalChars && fields.children.length) fields.children.pop();
        while (totalLength(fields) > BUDGET.totalChars && fields.siblings.length) fields.siblings.pop();
        while (totalLength(fields) > BUDGET.totalChars && fields.note && fields.note.length > 80) {
            fields.note = fields.note.slice(0, fields.note.length - 40);
        }
        while (totalLength(fields) > BUDGET.totalChars && fields.nodePath.length) fields.nodePath.shift();
        if (totalLength(fields) > BUDGET.totalChars) {
            fields.note = null;
            fields.children = [];
            fields.siblings = [];
        }

        // 语言：显式指定优先，否则按"当前文本 + 父链 + 兄弟"的 CJK 占比检测
        var languageOpt = input.language == null ? 'auto' : String(input.language);
        var language;
        if (languageOpt === 'zh' || languageOpt === 'zh-CN') language = 'zh-CN';
        else if (languageOpt === 'en') language = 'en';
        else language = detectLanguage([fields.nodeText].concat(fields.nodePath.slice(-2), fields.siblings));

        var candidateCount = (typeof input.candidateCount === 'number' && isFinite(input.candidateCount))
            ? Math.max(1, Math.min(3, Math.floor(input.candidateCount))) : 2;

        return {
            surface: input.surface,
            mode: input.mode,
            nodeId: input.node.id,
            nodeText: fields.nodeText,
            nodeDepth: Math.max(0, Math.floor(input.node.depth || 0)),
            nodePath: fields.nodePath,
            siblings: fields.siblings,
            children: fields.children,
            note: fields.note,
            treeSize: treeSize,
            language: language,
            stylePreference: input.style || 'follow_document',
            maxSuggestionLength: input.length || 'medium',
            candidateCount: candidateCount
        };
    }

    return {
        BUDGET: BUDGET,
        DEFAULT_ROOT_TEXT: DEFAULT_ROOT_TEXT,
        build: build,
        cleanup: cleanSegment,
        detectLanguage: detectLanguage
    };
});
