/**
 * doc-search.js —— 文档内搜索
 *
 * 支持：
 * - Markdown：阅读预览、即时编辑（渲染块）、分屏编辑的右侧渲染内容；普通 Monaco 源码编辑不显示
 * - 思维导图（.mm，以及 .md/.opml 的思维导图视图）
 * - 大纲笔记（.opml，以及 .mm 的大纲视图）
 *
 * 快捷键：
 * - Ctrl/Cmd+F：Monaco 编辑器内保留 Monaco 自带查找；其它位置打开顶部搜索框（受支持视图）
 *   或仅阻止浏览器页面查找（其它视图）。
 */
(function () {
    'use strict';

    const BOX_ID = 'doc-search-box';
    const INPUT_ID = 'doc-search-input';
    const CLEAR_ID = 'doc-search-clear';
    const RICH_HIT_CLASS = 'md-doc-search-hit';
    const CURRENT_CLASS = 'is-current';

    // 搜索时跳过不可见/非正文节点。即时编辑正在编辑的块与 Monaco 宿主不算“渲染内容”。
    const SKIP_SELECTOR = [
        'script', 'style', 'noscript', 'template', 'textarea', 'input', 'select', 'option', 'button',
        '.md-instant-hidden', '.md-instant-editor-host', '.md-instant-tail',
        '.katex-mathml', '.code-copy-btn', '.mermaid-view-btn', '[data-doc-search-ignore]',
        'jmexpander', '.mindmap-symbol-column', '.mindmap-collapse', '.mindmap-collapse-child'
    ].join(', ');

    // 参与“行内连续文本”拼接的 display 值之外的块级 display 会切断匹配，避免跨段落/跨单元格误命中。
    const BLOCK_DISPLAYS = new Set([
        'block', 'flow-root', 'flex', 'grid', 'list-item',
        'table', 'table-row', 'table-row-group', 'table-header-group', 'table-footer-group',
        'table-cell', 'table-caption'
    ]);

    const state = {
        ctx: null,          // { kind: 'rich'|'mindmap'|'outline', root: Element }
        kind: '',           // 当前高亮类型：rich | mindmap | outline
        query: '',
        results: [],        // rich: [{ marks: [mark...] }]；node: [{ el, target }]
        index: -1
    };

    let ui = null;
    let initialized = false;

    /* ----------------------------- 小工具 ----------------------------- */

    function trimQuery(value) {
        return String(value == null ? '' : value).trim();
    }

    function escapeRegExp(value) {
        return String(value).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    }

    function makeRegex(query, flags) {
        const source = escapeRegExp(query);
        try { return new RegExp(source, flags + 'u'); } catch (e) { return new RegExp(source, flags); }
    }

    function notifyNoResult() {
        try {
            if (typeof showNotification === 'function') showNotification('未找到匹配内容', 'info', 1500);
        } catch (e) { /* 通知失败不影响搜索 */ }
    }

    function getCurrentDocName() {
        try {
            if (typeof currentFileName !== 'undefined' && currentFileName) return String(currentFileName);
        } catch (e) { /* ignore */ }
        try {
            if (typeof currentFileHandle !== 'undefined' && currentFileHandle && currentFileHandle.name) {
                return String(currentFileHandle.name);
            }
        } catch (e) { /* ignore */ }
        return '';
    }

    function isSupportedDocType() {
        return /\.(md|markdown|mm|opml)$/i.test(getCurrentDocName());
    }

    function isDisplayed(el) {
        if (!el || !el.isConnected) return false;
        try {
            const cs = window.getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        } catch (e) { return false; }
        return el.getClientRects().length > 0;
    }

    /* ----------------------------- 当前搜索上下文 ----------------------------- */

    /**
     * 判断当前可见内容是否属于可搜索的“文档正文”。
     * 只读 DOM；不依赖各视图的加载时序状态，因此 setControlsState()/switchToView() 后可随时校正。
     */
    function getSearchContext() {
        const main = document.getElementById('content-main');
        const edit = document.getElementById('content-main-edit');

        if (edit && isDisplayed(edit)) {
            // 即时编辑：只搜渲染后的块内容，正在编辑的 Monaco 块（隐藏/宿主）不参与。
            const instantRoot = document.getElementById('md-instant-content');
            if (instantRoot && edit.contains(instantRoot) && isDisplayed(instantRoot)) {
                return { kind: 'rich', root: instantRoot };
            }
            // 分屏编辑：只搜右侧渲染预览，绝不搜左侧 Monaco 源内容。
            const liveRoot = document.getElementById('live-preview-content');
            if (liveRoot && edit.contains(liveRoot) && isDisplayed(liveRoot)) {
                return { kind: 'rich', root: liveRoot };
            }
            // 普通 Monaco 源码编辑模式不支持；Monaco 自带 Ctrl+F 保留。
            return null;
        }

        if (main && isDisplayed(main)) {
            const jsMindRoot = main.querySelector('#jsmind_container');
            if (jsMindRoot) return { kind: 'mindmap', root: jsMindRoot };

            const outlineRoot = main.querySelector('.mindmap-container');
            if (outlineRoot && outlineRoot.querySelector('.mindmap-node')) {
                return { kind: 'outline', root: outlineRoot };
            }

            const kanban = main.querySelector('#kanban-container');
            // 看板属于 Markdown；演示看板可能没有 .md 后缀，所以同时以 DOM 为准。
            if (!isSupportedDocType() && !kanban) return null;

            if (kanban) return { kind: 'rich', root: kanban };

            // Markdown 渲染正文。看板/普通 Markdown 都被这里覆盖。
            const article = main.querySelector('#content-article');
            if (article) return { kind: 'rich', root: article };
        }

        return null;
    }

    /* ----------------------------- 渲染文本搜索 ----------------------------- */

    function isBlockElement(el) {
        try {
            return BLOCK_DISPLAYS.has(window.getComputedStyle(el).display);
        } catch (e) {
            return false;
        }
    }

    /**
     * 把 root 拆成若干“连续可见文本 run”。
     * 同一个 run 内即使文字被 <strong>/<a>/<code>/字体颜色 span 拆成多个文本节点，
     * 仍能匹配跨节点的短语；块级元素（段落、标题、列表项、表格单元格等）之间不会串词。
     */
    function collectSearchRuns(root) {
        const runs = [];
        let run = [];
        const flush = () => {
            if (run.length) {
                runs.push(run);
                run = [];
            }
        };

        function walk(node) {
            if (node.nodeType === 3) {
                if (node.nodeValue && node.nodeValue.length) run.push(node);
                return;
            }
            if (node.nodeType !== 1) return;
            const el = node;
            try {
                if (el.matches && el.matches(SKIP_SELECTOR)) return;
            } catch (e) { /* 非标准节点忽略 */ }

            let cs;
            try { cs = window.getComputedStyle(el); } catch (e) { cs = null; }
            if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse')) return;
            if (el.tagName === 'BR') {
                flush();
                return;
            }
            if (cs && BLOCK_DISPLAYS.has(cs.display)) {
                flush();
                const children = el.childNodes;
                for (let i = 0; i < children.length; i++) walk(children[i]);
                flush();
                return;
            }
            const children = el.childNodes;
            for (let i = 0; i < children.length; i++) walk(children[i]);
        }

        const top = root.childNodes;
        for (let i = 0; i < top.length; i++) walk(top[i]);
        flush();
        return runs;
    }

    /**
     * 在 root 内标记全部匹配。返回 [{ marks: [mark...] }]，每个匹配一个 result；
     * 跨多个内联文本节点的匹配会由同一 result 的多个 mark 组成，跳转时一起高亮。
     */
    function searchRich(root, query) {
        const runs = collectSearchRuns(root);
        const results = [];
        const intervalsByNode = new Map();
        const orderedNodes = [];

        for (const nodes of runs) {
            let text = '';
            const spans = [];
            for (const node of nodes) {
                const start = text.length;
                text += node.nodeValue;
                spans.push({ node, start, end: text.length });
                orderedNodes.push(node);
            }
            if (!text) continue;

            const re = makeRegex(query, 'gi');
            let match;
            while ((match = re.exec(text)) !== null) {
                if (!match[0].length) {
                    re.lastIndex++;
                    continue;
                }
                const start = match.index;
                const end = start + match[0].length;
                const result = { marks: [] };
                results.push(result);
                for (const span of spans) {
                    const from = Math.max(start, span.start);
                    const to = Math.min(end, span.end);
                    if (to <= from) continue;
                    let intervals = intervalsByNode.get(span.node);
                    if (!intervals) {
                        intervals = [];
                        intervalsByNode.set(span.node, intervals);
                    }
                    // 同一匹配跨多个文本节点时，每个节点只保留自己覆盖的一段。
                    intervals.push({ start: from - span.start, end: to - span.start, result });
                }
            }
        }

        if (!results.length) return results;

        for (const node of orderedNodes) {
            const intervals = intervalsByNode.get(node);
            if (!intervals || !intervals.length) continue;
            intervals.sort((a, b) => a.start - b.start);
            const text = node.nodeValue;
            const frag = document.createDocumentFragment();
            let last = 0;
            for (const interval of intervals) {
                if (interval.start > last) {
                    frag.appendChild(document.createTextNode(text.slice(last, interval.start)));
                }
                const mark = document.createElement('mark');
                mark.className = RICH_HIT_CLASS;
                mark.textContent = text.slice(interval.start, interval.end);
                interval.result.marks.push(mark);
                frag.appendChild(mark);
                last = interval.end;
            }
            if (last < text.length) {
                frag.appendChild(document.createTextNode(text.slice(last)));
            }
            node.parentNode.replaceChild(frag, node);
        }

        return results.filter(result => result.marks.length > 0);
    }

    /* ----------------------------- 思维导图搜索 ----------------------------- */

    function getJsMindHandle() {
        try {
            if (typeof jsMindHandle !== 'undefined' && jsMindHandle && jsMindHandle.jm) return jsMindHandle;
        } catch (e) { /* ignore */ }
        return null;
    }

    function mindmapNodeText(node) {
        let text = String(node && node.topic != null ? node.topic : '');
        if (node && node.data) {
            if (node.data.note) text += '\n' + String(node.data.note);
        }
        return text;
    }

    function expandMindmapPath(jm, id) {
        let node = jm && typeof jm.get_node === 'function' ? jm.get_node(id) : null;
        while (node && !node.isroot) {
            if (!node.expanded) {
                try { jm.expand_node(node); } catch (e) { /* ignore */ }
            }
            node = node.parent ? jm.get_node(node.parent) : null;
        }
    }

    function searchMindmap(root, query) {
        const handle = getJsMindHandle();
        const jm = handle ? handle.jm : null;
        const re = makeRegex(query, 'i');

        const matchedIds = new Set();
        // jmnode 即使处于折叠分支也保留在 DOM 中；用渲染后的 textContent 判断，
        // 这样带 Markdown 格式、备注内容的节点也能按实际可见文字命中。
        for (const el of root.querySelectorAll('jmnode')) {
            if (re.test(el.textContent || '')) {
                const id = el.getAttribute('nodeid');
                if (id) matchedIds.add(id);
            }
        }
        if (jm && jm.mind && jm.mind.nodes) {
            // DOM 不可用时的兜底：按模型里的 topic / note 判定并展开路径。
            for (const id of Object.keys(jm.mind.nodes)) {
                if (matchedIds.has(id)) continue;
                const node = jm.mind.nodes[id];
                if (node && re.test(mindmapNodeText(node))) matchedIds.add(id);
            }
        }
        if (!matchedIds.size) return [];

        // 自动展开所有匹配节点的祖先（含节点自身，保证其下被匹配的子节点也能出现）。
        if (jm) for (const id of matchedIds) expandMindmapPath(jm, id);

        // 只高亮节点里的命中文字；不再给整个节点描边/铺背景。
        return searchRich(root.querySelector('jmnodes') || root, query);
    }

    /* ----------------------------- 大纲笔记搜索 ----------------------------- */

    function getOutlineOwnRow(nodeEl) {
        const children = nodeEl.children || [];
        for (let i = 0; i < children.length; i++) {
            if (children[i].classList && children[i].classList.contains('mindmap-main-row')) return children[i];
        }
        return nodeEl;
    }

    function findOutlineCollapse(root, id) {
        const nodes = root.querySelectorAll('.mindmap-collapse');
        for (const node of nodes) {
            if (node.getAttribute('data-node-id') === id || node.id === 'mindmap-collapse-' + id) return node;
        }
        return null;
    }

    function revealOutlineNode(nodeEl, root) {
        let ancestor = nodeEl.parentElement;
        while (ancestor && ancestor !== root) {
            if (ancestor.classList && ancestor.classList.contains('mindmap-children')) {
                ancestor.style.display = 'block';
                const id = ancestor.getAttribute('data-node-id') || ancestor.id || '';
                if (id) {
                    const symbol = findOutlineCollapse(root, id);
                    if (symbol) {
                        symbol.setAttribute('data-expanded', 'true');
                        symbol.textContent = '▼';
                    }
                }
            }
            ancestor = ancestor.parentElement;
        }
    }

    function searchOutline(root, query) {
        const re = makeRegex(query, 'i');
        const allNodes = root.querySelectorAll('.mindmap-node');
        for (const nodeEl of allNodes) {
            const row = getOutlineOwnRow(nodeEl);
            // 只取节点自己的 main-row（标题 + 备注），不取嵌套的 .mindmap-children，
            // 否则父节点会因包含子节点文字被误判为命中。
            if (re.test((row || nodeEl).textContent || '')) {
                revealOutlineNode(nodeEl, root);
            }
        }
        return searchRich(root, query);
    }

    /* ----------------------------- 高亮清理 / 激活 ----------------------------- */

    function clearHighlightDom() {
        const ctx = state.ctx;
        const root = ctx && ctx.root;
        if (root) {
            const marks = root.querySelectorAll('mark.' + RICH_HIT_CLASS);
            for (const mark of marks) {
                if (mark.parentNode) mark.parentNode.replaceChild(document.createTextNode(mark.textContent || ''), mark);
            }
            if (marks.length) {
                try { root.normalize(); } catch (e) { /* ignore */ }
            }
        }
        state.results = [];
        state.index = -1;
        state.kind = '';
    }

    function clearActiveSearch(clearInput) {
        clearHighlightDom();
        state.query = '';
        if (clearInput && ui) ui.input.value = '';
        if (ui) {
            ui.input.classList.remove('is-no-result');
            ui.input.title = '';
            updateClearVisibility();
        }
    }

    function updateClearVisibility() {
        if (!ui) return;
        ui.clear.style.display = ui.input.value ? 'flex' : 'none';
    }

    function updateSearchStatus() {
        if (!ui) return;
        if (state.results.length) {
            const current = state.index >= 0 ? state.index + 1 : 0;
            ui.input.title = '共 ' + state.results.length + ' 处匹配，当前第 ' + current + ' 处（Enter 下一个，Shift+Enter 上一个）';
            ui.input.classList.remove('is-no-result');
        } else if (state.query) {
            ui.input.title = '未找到匹配内容';
            ui.input.classList.add('is-no-result');
        } else {
            ui.input.title = '';
            ui.input.classList.remove('is-no-result');
        }
    }

    function resultsStillValid() {
        if (!state.results.length) return false;
        return state.results.every(result =>
            result.marks && result.marks.length > 0 && result.marks.every(mark => {
                if (!mark.isConnected) return false;
                // 搜索后用户点了「1 级 / 2 级」折叠按钮：mark 仍挂在 DOM 上但已不可见。
                // 这时必须视为失效，下一次 Enter 会重新搜索并自动展开命中路径。
                try {
                    if (mark.getClientRects().length === 0) return false;
                } catch (e) { /* ignore */ }
                return true;
            })
        );
    }

    function activateResult(index) {
        if (!state.results.length) return;
        const total = state.results.length;
        const next = ((index % total) + total) % total;
        if (state.index >= 0 && state.results[state.index]) {
            const prev = state.results[state.index];
            for (const mark of prev.marks) mark.classList.remove(CURRENT_CLASS);
        }
        state.index = next;
        const result = state.results[next];
        for (const mark of result.marks) mark.classList.add(CURRENT_CLASS);
        const target = result.marks[0] || null;
        let centeredByMindmap = false;
        if (state.kind === 'mindmap' && target) {
            try {
                const nodeEl = target.closest ? target.closest('jmnode') : null;
                const nodeId = nodeEl && nodeEl.getAttribute('nodeid');
                const handle = getJsMindHandle();
                if (handle && handle.jm && nodeId) {
                    // 即使结果之前有效，折叠后也要先展开路径再选中/居中。
                    expandMindmapPath(handle.jm, nodeId);
                    handle.jm.select_node(nodeId);
                    // 思维导图按“节点”居中，而不是把命中文字滚到中心：
                    // center_node 以 jsMind 自己的画布视口为基准计算 scrollTop/scrollLeft。
                    const node = typeof handle.jm.get_node === 'function' ? handle.jm.get_node(nodeId) : null;
                    if (node && handle.jm.view && typeof handle.jm.view.center_node === 'function') {
                        centeredByMindmap = handle.jm.view.center_node(node) === true;
                    }
                }
            } catch (e) { /* ignore */ }
        } else if (state.kind === 'outline' && target) {
            try {
                const nodeEl = target.closest ? target.closest('.mindmap-node') : null;
                if (nodeEl && state.ctx && state.ctx.root) revealOutlineNode(nodeEl, state.ctx.root);
            } catch (e) { /* ignore */ }
        }
        // 思维导图已由 center_node 居中节点；其它类型（或居中失败）仍以命中文字为目标滚动。
        if (!centeredByMindmap && target && target.isConnected && typeof target.scrollIntoView === 'function') {
            target.scrollIntoView({ behavior: 'smooth', block: 'center', inline: 'nearest' });
        }
        updateSearchStatus();
    }

    /* ----------------------------- 执行搜索 / 输入框交互 ----------------------------- */

    function runSearch(query) {
        const ctx = getSearchContext();
        if (!ctx) {
            clearActiveSearch(false);
            refresh();
            return;
        }
        // 上下文可能刚变化（例如刷新时机稍有滞后）：先清掉旧上下文里的高亮。
        if (!state.ctx || state.ctx.kind !== ctx.kind || state.ctx.root !== ctx.root) {
            clearActiveSearch(false);
            state.ctx = ctx;
        } else {
            clearHighlightDom();
        }

        state.query = query;
        state.index = -1;

        let results = [];
        if (ctx.kind === 'rich') {
            state.kind = 'rich';
            results = searchRich(ctx.root, query);
        } else if (ctx.kind === 'mindmap') {
            state.kind = 'mindmap';
            results = searchMindmap(ctx.root, query);
        } else {
            state.kind = 'outline';
            results = searchOutline(ctx.root, query);
        }
        state.results = results;

        if (results.length) {
            activateResult(0);
        } else {
            updateSearchStatus();
            notifyNoResult();
        }
    }

    function handleEnter(backwards) {
        const query = trimQuery(ui.input.value);
        if (!query) {
            clearActiveSearch(false);
            return;
        }
        // 同一查询且结果仍有效：Enter 下一个（循环）；否则重新搜索。
        if (state.query === query && state.results.length && resultsStillValid()) {
            activateResult(state.index + (backwards ? -1 : 1));
            return;
        }
        // 内容被重新渲染（例如分屏右侧、即时编辑提交）后旧 mark 已脱离文档：
        // 清掉旧状态并就地按新 DOM 重新搜索。
        if (state.query === query && !resultsStillValid()) {
            clearActiveSearch(false);
        }
        runSearch(query);
    }

    function refresh() {
        if (!ui) return;
        const ctx = getSearchContext();
        if (!ctx) {
            if (state.ctx || state.results.length) clearActiveSearch(true);
            state.ctx = null;
            if (ui.box.style.display !== 'none') ui.box.style.display = 'none';
            return;
        }

        const changed = !state.ctx || state.ctx.kind !== ctx.kind || state.ctx.root !== ctx.root;
        if (changed) {
            clearActiveSearch(true);
            state.ctx = ctx;
        } else if (state.results.length && !resultsStillValid()) {
            // DOM 被视图自身重新渲染：移除已失效的状态，保留输入内容，下一次 Enter 按新 DOM 重搜。
            clearActiveSearch(false);
            if (ui.input.value) ui.input.classList.remove('is-no-result');
        }
        if (ui.box.style.display !== 'flex') ui.box.style.display = 'flex';
    }

    function onInputChanged() {
        updateClearVisibility();
        ui.input.classList.remove('is-no-result');
        if (ui.input.value !== state.query) {
            // 查询词已改：移除旧高亮，但保留用户正在输入的文本。
            clearActiveSearch(false);
        }
    }

    function onInputKeydown(e) {
        if (e.isComposing || e.keyCode === 229) return;
        if (e.key === 'Enter') {
            e.preventDefault();
            e.stopPropagation();
            handleEnter(!!e.shiftKey);
        } else if (e.key === 'Escape') {
            if (ui.input.value) {
                e.preventDefault();
                e.stopPropagation();
                clearActiveSearch(true);
                updateClearVisibility();
            }
        }
    }

    function onClearClick() {
        ui.input.value = '';
        clearActiveSearch(false);
        updateClearVisibility();
        try { ui.input.focus(); } catch (e) { /* ignore */ }
    }

    /* ----------------------------- 全局 Ctrl+F ----------------------------- */

    function isInMonaco(target) {
        try {
            if (target && target.closest && target.closest('.monaco-editor')) return true;
            const active = document.activeElement;
            // 切走编辑模式后旧 Monaco 可能还占着 activeElement（已脱离可见区域）；
            // 只有仍在页面上可见的 Monaco 才保留它自己的 Ctrl+F。
            return !!(active && active.closest && active.closest('.monaco-editor') && isDisplayed(active));
        } catch (e) { return false; }
    }

    function onGlobalKeydown(e) {
        if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return;
        if (String(e.key || '').toLowerCase() !== 'f') return;

        // Monaco 编辑器（普通源码编辑、即时编辑的当前块、分屏左侧）保留自带查找；
        // 不 preventDefault，让 Monaco 自己处理该按键。
        if (isInMonaco(e.target)) return;

        // 其它所有场景都不允许浏览器页面查找。
        e.preventDefault();
        e.stopPropagation();

        // 受支持的文档视图：Ctrl+F 聚焦顶部搜索框（已聚焦时选中已有文本）。
        const ctx = getSearchContext();
        if (!ctx) return;
        refresh();
        try {
            ui.input.focus();
            ui.input.select();
        } catch (err) { /* ignore */ }
    }

    /* ----------------------------- 初始化 ----------------------------- */

    function init() {
        if (initialized) return;
        const box = document.getElementById(BOX_ID);
        const input = document.getElementById(INPUT_ID);
        const clear = document.getElementById(CLEAR_ID);
        if (!box || !input || !clear) return;
        ui = { box, input, clear };
        initialized = true;

        input.addEventListener('input', onInputChanged);
        input.addEventListener('keydown', onInputKeydown);
        clear.addEventListener('click', onClearClick);
        window.addEventListener('keydown', onGlobalKeydown, true);

        refresh();
    }

    window.MdDocSearch = {
        init: init,
        refresh: refresh,
        /**
         * 视图在自身重新渲染正文后调用：清掉已脱离 DOM 的旧高亮，但保留查询词。
         * （事件驱动，不依赖 MutationObserver，避免大文档/即时编辑输入时额外开销。）
         */
        onContentChanged: function () {
            if (!ui) return;
            if (state.results.length && !resultsStillValid()) clearActiveSearch(false);
        }
    };

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', init);
    } else {
        init();
    }
})();
