/**
 * live-edit.js —— 「即时编辑」模式控制器（块聚焦即时编辑 / Typora-like single pane）
 *
 * 设计（可行方案 A）：
 *   - 整篇文档用现有 MdBlocks.BlockRenderer 渲染为块（非活跃块 = 渲染态）；
 *   - 点击某个块 → 该块的 DOM 暂时隐藏，原地插入一个 Monaco 编辑器宿主（只承载该块源码），
 *     用原生编辑器能力（IME / 选区 / 撤销 / AI 内联建议 / 工具栏 / 图片插入）编辑该块源码；
 *   - 输入实时回写内存中的整篇 Markdown（sourceText 仍是唯一真相）；
 *   - 提交（Esc / Ctrl+Enter / 点击其它块 / 添加段落）→ BlockRenderer.update 局部重渲染；
 *   - 额外：任务复选框点击反写源码、↑↓ 跨块导航、底部「添加段落」、历史快照 undo/redo。
 *
 * API：window.MdLiveEdit.mount(opts) -> controller
 *   opts: {
 *     scrollEl, container, editor, editorHost,
 *     initialText,
 *     renderHtml(md, refIdStart), postProcess(dom, opts),
 *     onTextChange(text), notify(text, type, duration)
 *   }
 */
(function (global) {
    'use strict';

    function mount(opts) {
        opts = opts || {};
        var editor = opts.editor;
        var scrollEl = opts.scrollEl;
        var container = opts.container;
        var editorHost = opts.editorHost;
        if (!editor || !scrollEl || !container || !editorHost) {
            throw new Error('MdLiveEdit.mount 缺少必要参数');
        }

        var blockRenderer = new global.MdBlocks.BlockRenderer({
            container: container,
            scrollEl: scrollEl,
            renderHtml: opts.renderHtml,
            postProcess: opts.postProcess
        });

        var disposed = false;
        // 行尾保留：内部统一用 LF 行数组，getText() 时按原文 EOL 重新拼接（CRLF 文档不被悄悄改行尾）
        var initialRaw = String(opts.initialText == null ? '' : opts.initialText);
        var eol = /\r\n/.test(initialRaw) ? '\r\n' : (/\r/.test(initialRaw) ? '\r' : '\n');
        var lines = initialRaw.replace(/\r\n?/g, '\n').split('\n');
        var activeIndex = -1;      // -1 = 无；>= blocks.length = 虚拟新块
        var activeRange = null;    // { startLine, endLine } 1-based，指向 lines
        var activeVirtual = false; // 是否在末尾临时追加了空行（新建段落）
        var activeAdded = 0;       // 新建段落时临时追加的空行数量（0 / 1 / 2），取消时回滚
        var activeOrigText = '';
        var settingValue = false;
        var metaBlocks = [];
        var elIndexMap = new Map();
        var blockElements = [];    // 块索引 → 当前 DOM 中属于该块的直接子元素（后处理可能替换根节点）
        var history = [];
        var historyIndex = -1;
        var heightTimer = 0;
        var domListeners = [];
        var editorDisposables = [];

        /* ----------------------------- 基础工具 ----------------------------- */

        function getText() { return lines.join(eol); }

        function getEOL() { return eol; }

        function splitToLines(t) {
            return String(t == null ? '' : t).replace(/\r\n?/g, '\n').split('\n');
        }

        function notify(text, type, duration) {
            try {
                if (typeof opts.notify === 'function') opts.notify(text, type, duration);
                else if (typeof global.showNotification === 'function') global.showNotification(text, type, duration);
            } catch (e) { }
        }

        function emitTextChange() {
            try {
                if (typeof opts.onTextChange === 'function') opts.onTextChange(getText());
            } catch (e) { }
        }

        function getEditorModel() {
            try { return editor.getModel(); } catch (e) { return null; }
        }

        function isEditing() { return activeRange !== null; }

        function getActiveStartLine() {
            return activeRange ? activeRange.startLine : 0;
        }

        /* ----------------------------- 历史（undo/redo） ----------------------------- */

        function pushHistory(text) {
            if (historyIndex >= 0 && history[historyIndex] === text) return;
            history = history.slice(0, historyIndex + 1);
            history.push(text);
            if (history.length > 200) history.shift();
            historyIndex = history.length - 1;
        }

        /* ----------------------------- 块元数据 & 映射 ----------------------------- */

        function rebuildElMap() {
            elIndexMap = new Map();
            blockElements = [];
            try {
                // 容器直接子节点顺序：每个块以注释哨兵 'mdgo-blk:…' 开头，其后是该块的元素节点。
                // 这样即使 postProcess 替换了块根节点（mermaid/公式/iframe 等），映射依然正确。
                var idx = -1;
                var child = container.firstChild;
                while (child) {
                    if (child.nodeType === 8) {
                        if (child.nodeValue && String(child.nodeValue).indexOf('mdgo-blk:') === 0) idx++;
                    } else if (child.nodeType === 1) {
                        if (idx >= 0 && child !== editorHost) {
                            if (!blockElements[idx]) blockElements[idx] = [];
                            blockElements[idx].push(child);
                            elIndexMap.set(child, idx);
                        }
                    }
                    child = child.nextSibling;
                }
            } catch (e) { }
        }

        /**
         * 用最新 splitBlocks 校正 renderer.blocks 的行号（BlockRenderer 对未变化的
         * 后缀块复用旧对象，其 startLine/endLine 在上方编辑后会过期），并同步 DOM 锚点。
         */
        function refreshMeta() {
            try {
                metaBlocks = global.MdBlocks.splitBlocks(getText());
            } catch (e) { metaBlocks = []; }
            try {
                rebuildElMap();
                for (var i = 0; i < blockRenderer.blocks.length && i < metaBlocks.length; i++) {
                    var b = blockRenderer.blocks[i];
                    var m = metaBlocks[i];
                    if (!b || !m) continue;
                    if (b.startLine !== m.startLine || b.endLine !== m.endLine) b._subLines = undefined;
                    b.startLine = m.startLine;
                    b.endLine = m.endLine;
                    var nodes = blockElements[i] || [];
                    var attr = m.startLine + '-' + m.endLine;
                    for (var j = 0; j < nodes.length; j++) {
                        try { nodes[j].setAttribute('data-md-line', attr); } catch (e) { }
                        try { nodes[j].classList.add('md-instant-block'); } catch (e) { }
                    }
                }
                // 若 metaBlocks 比 renderer.blocks 多（理论不应发生）也无需处理
                enableTaskCheckboxes();
                blockRenderer.invalidateLayouts();
            } catch (e) { }
        }

        /**
         * marked 的任务清单输出是 <input disabled type="checkbox">：disabled 的表单控件
         * 在浏览器里不会派发 click 事件。这里去掉 disabled，让点击能到达捕获处理器
         * （处理器里 preventDefault，统一走源码回写 + 重渲染，不依赖原生勾选状态）。
         */
        function enableTaskCheckboxes() {
            try {
                var boxes = container.querySelectorAll('input[type="checkbox"]');
                for (var i = 0; i < boxes.length; i++) {
                    var b = boxes[i];
                    if (b.disabled) {
                        b.disabled = false;
                        try { b.removeAttribute('disabled'); } catch (e) { }
                    }
                    try { b.style.cursor = 'pointer'; } catch (e2) { }
                }
            } catch (e) { }
        }

        function findBlockIndex(target) {
            function lookup() {
                var el = target;
                while (el && el !== container) {
                    if (elIndexMap && elIndexMap.has(el)) return elIndexMap.get(el);
                    el = el.parentElement;
                }
                return -1;
            }
            var idx = lookup();
            if (idx < 0) {
                // 映射可能因后处理替换 DOM 而过期 → 重建一次再试
                try { rebuildElMap(); } catch (e) { }
                idx = lookup();
            }
            return idx;
        }

        function resolveIndexByPoint(x, y) {
            try {
                var el = document.elementFromPoint(x, y);
                if (!el) return -1;
                if (el !== container && !container.contains(el)) return -1;
                var idx = findBlockIndex(el);
                return idx;
            } catch (e) { return -1; }
        }

        /* ----------------------------- 编辑器高度 ----------------------------- */

        function layoutEditorHeight() {
            if (disposed) return;
            if (!isEditing()) return;
            try {
                var model = getEditorModel();
                if (!model) return;
                var lh = 20;
                try {
                    if (global.monaco && global.monaco.editor && global.monaco.editor.EditorOption) {
                        lh = editor.getOption(global.monaco.editor.EditorOption.lineHeight) || 20;
                    }
                } catch (e) { }
                // 宿主含 6px 内边距（上下共 12px）+ 1px 边框（上下共 2px）
                var estimated = Math.max(1, model.getLineCount()) * lh + 16;
                editorHost.style.height = estimated + 'px';
                try { editor.layout(); } catch (e) { }
                var h = 0;
                try { h = editor.getContentHeight(); } catch (e) { }
                if (h && h > 0) {
                    editorHost.style.height = (h + 14) + 'px';
                    try { editor.layout(); } catch (e) { }
                }
            } catch (e) { }
        }

        function scheduleHeight() {
            clearTimeout(heightTimer);
            heightTimer = setTimeout(function () {
                if (!disposed) layoutEditorHeight();
            }, 16);
        }

        /* ----------------------------- 激活 / 提交 ----------------------------- */

        function hideBlockNodes(idx, hide) {
            var nodes = blockElements[idx] || [];
            for (var i = 0; i < nodes.length; i++) {
                try {
                    if (hide) nodes[i].classList.add('md-instant-hidden');
                    else nodes[i].classList.remove('md-instant-hidden');
                } catch (e) { }
            }
        }

        /** 上次激活/提交后恢复宿主。 */
        function restoreHost() {
            try {
                editorHost.style.display = 'none';
                editorHost.style.height = '';
                editorHost.classList.remove('md-instant-editor-host-active');
                if (editorHost.parentNode) editorHost.parentNode.removeChild(editorHost);
                container.appendChild(editorHost);
            } catch (e) { }
        }

        /**
         * 激活某个块进入源码编辑。
         * @param index 块索引（>= blocks.length 时视为在末尾新建段落）
         * @param options { clickX, clickY, newBlock }
         */
        async function activate(index, options) {
            options = options || {};
            if (disposed) return;
            if (index < 0) return;
            try { rebuildElMap(); } catch (e) { } // 后处理可能替换过块根节点：激活前刷新块元素映射
            var blockCount = blockRenderer.blocks.length;
            var isVirtual = index >= blockCount;
            if (!isVirtual && activeIndex === index && isEditing()) {
                try { editor.focus(); } catch (e) { }
                return;
            }
            if (isEditing()) {
                await commitActive();
            }
            if (disposed) return;
            blockCount = blockRenderer.blocks.length;
            isVirtual = index >= blockCount;

            var startLine, endLine, blockText;
            if (isVirtual) {
                // 末尾新建段落：复用文末空行，否则追加一个空行
                var last = lines[lines.length - 1];
                activeAdded = 0;
                if (!(lines.length === 1 && lines[0] === '')) {
                    if (last.trim() !== '') {
                        lines.push('');
                        lines.push('');
                        activeAdded = 2;
                    } else {
                        lines.push('');
                        activeAdded = 1;
                    }
                }
                activeVirtual = activeAdded > 0;
                activeRange = { startLine: lines.length, endLine: lines.length };
                activeIndex = blockCount;
                blockText = '';
            } else {
                activeVirtual = false;
                var meta = metaBlocks[index] || blockRenderer.blocks[index];
                if (!meta) return;
                startLine = meta.startLine;
                endLine = meta.endLine;
                activeIndex = index;
                activeRange = { startLine: startLine, endLine: endLine };
                blockText = lines.slice(startLine - 1, endLine).join('\n');
            }

            hideBlockNodes(activeIndex, true);
            if (activeIndex >= 0 && activeIndex < blockCount) {
                var firstEl = (blockElements[activeIndex] && blockElements[activeIndex][0]) || null;
                if (firstEl && firstEl.parentNode === container) container.insertBefore(editorHost, firstEl);
                else container.appendChild(editorHost);
            } else {
                container.appendChild(editorHost);
            }
            editorHost.style.display = 'block';
            editorHost.classList.add('md-instant-editor-host-active');

            activeOrigText = blockText;
            settingValue = true;
            try {
                var model = getEditorModel();
                if (model) model.setValue(blockText);
            } catch (e) { } finally { settingValue = false; }

            layoutEditorHeight();
            try { if (editorHost.scrollIntoView) editorHost.scrollIntoView({ block: 'nearest' }); } catch (e) { }

            // 光标定位（点击坐标 → 行/列 近似映射）
            try {
                var model2 = getEditorModel();
                if (model2) {
                    var lineCount = model2.getLineCount();
                    var targetLine = lineCount;
                    if (options.clickY != null && lineCount > 1) {
                        var box = null;
                        try { box = editorHost.getBoundingClientRect(); } catch (e) { }
                        if (box && box.height > 0) {
                            var ratio = (options.clickY - box.top) / box.height;
                            targetLine = Math.max(1, Math.min(lineCount, Math.round(ratio * (lineCount - 1)) + 1));
                        }
                    }
                    var col = model2.getLineMaxColumn(targetLine);
                    if (options.clickX != null) {
                        /* 按块宽度比例粗略估算列位置 */
                        try {
                            var rect2 = blockElements[activeIndex] && blockElements[activeIndex][0]
                                ? blockElements[activeIndex][0].getBoundingClientRect() : null;
                            if (rect2 && rect2.width > 0) {
                                var r = (options.clickX - rect2.left) / rect2.width;
                                var len = model2.getLineMaxColumn(targetLine) - 1;
                                col = Math.max(1, Math.min(len + 1, Math.round(r * len) + 1));
                            }
                        } catch (e) { }
                    }
                    var pos = { lineNumber: targetLine, column: col };
                    if (options.newBlock || options.clickY == null) pos = { lineNumber: targetLine, column: model2.getLineMaxColumn(targetLine) };
                    editor.setPosition(pos);
                    try { editor.revealPositionInCenterIfOutsideViewport(pos); } catch (e) { }
                }
            } catch (e) { }
            try { editor.focus(); } catch (e) { }
        }

        /** 提交当前活跃块（如无活跃块则无操作）。 */
        async function commitActive() {
            if (disposed || !isEditing()) return false;
            var idx = activeIndex;
            var wasVirtual = activeVirtual;
            var model = getEditorModel();
            var curText = '';
            try { curText = model ? model.getValue() : ''; } catch (e) { }
            if (wasVirtual && curText === '' && activeAdded > 0) {
                // 新建块但未输入任何内容：撤销临时追加的空行
                var cut = Math.min(activeAdded, lines.length);
                lines.splice(lines.length - cut, cut);
            }
            pushHistory(getText());

            if (idx >= 0) hideBlockNodes(idx, false);
            activeIndex = -1;
            activeRange = null;
            activeVirtual = false;
            activeAdded = 0;
            activeOrigText = '';

            settingValue = true;
            try { if (model) model.setValue(''); } catch (e) { } finally { settingValue = false; }

            restoreHost();
            try {
                blockRenderer.invalidateLayouts();
                await blockRenderer.update(getText());
            } catch (e) { console.error('[MdLiveEdit] 重渲染失败:', e); }
            refreshMeta();
            emitTextChange();
            return true;
        }

        /** 外部整体替换文本（模式切换/格式刷等）。 */
        async function setText(newText, optsSet) {
            var wasEditing = isEditing();
            if (wasEditing) {
                // 丢弃当前正在编辑的块（文本已经实时同步进 lines），直接退出编辑态
                var idx = activeIndex;
                if (idx >= 0) hideBlockNodes(idx, false);
                activeIndex = -1;
                activeRange = null;
                activeVirtual = false;
                activeAdded = 0;
                activeOrigText = '';
                settingValue = true;
                try { var m = getEditorModel(); if (m) m.setValue(''); } catch (e) { } finally { settingValue = false; }
                restoreHost();
            }
            lines = splitToLines(newText);
            if (!optsSet || optsSet.history !== false) pushHistory(getText());
            try {
                blockRenderer.invalidateLayouts();
                await blockRenderer.update(getText());
            } catch (e) { }
            refreshMeta();
            emitTextChange();
        }

        /* ----------------------------- 编辑事件同步 ----------------------------- */

        function onModelContentChange() {
            if (disposed || settingValue || !activeRange) return;
            var model = getEditorModel();
            if (!model) return;
            var newText = model.getValue();
            var newLines = newText.split('\n');
            var startIdx = activeRange.startLine - 1;
            var oldCount = activeRange.endLine - activeRange.startLine + 1;
            if (startIdx < 0 || startIdx > lines.length) return;
            lines.splice.apply(lines, [startIdx, oldCount].concat(newLines));
            activeRange.endLine = activeRange.startLine + newLines.length - 1;
            emitTextChange();
            scheduleHeight();
        }

        /* ----------------------------- 任务复选框 / 链接 / 其他交互 ----------------------------- */

        function taskRegex() { return /^(\s*)([-*+]|\d+[.)])\s+\[([ xX])\]\s+(.*)$/; }

        function toggleTaskAt(checkboxEl) {
            try {
                var idx = findBlockIndex(checkboxEl);
                if (idx < 0) idx = -1;
                var rootNodes = idx >= 0 ? (blockElements[idx] || []) : [];
                var rootEl = null;
                for (var i = 0; i < rootNodes.length; i++) { if (rootNodes[i].nodeType === 1) { rootEl = rootNodes[i]; break; } }
                if (!rootEl || !rootEl.contains(checkboxEl)) { rootEl = checkboxEl.closest('[data-md-line]'); }
                if (!rootEl) return;
                var all = rootEl.querySelectorAll('input[type="checkbox"]');
                var which = 0;
                for (var k = 0; k < all.length; k++) { if (all[k] === checkboxEl) { which = k; break; } }
                // 找块内对应的第 which 个任务行
                var meta = metaBlocks[idx];
                if (!meta) return;
                var slice = lines.slice(meta.startLine - 1, meta.endLine);
                var re = taskRegex();
                var count = 0;
                for (var li = 0; li < slice.length; li++) {
                    var m = re.exec(slice[li]);
                    if (!m) continue;
                    if (count === which) {
                        var ch = (m[3] === ' ') ? 'x' : ' ';
                        slice[li] = slice[li].replace(/^(\s*)([-*+]|\d+[.)])\s+\[[ xX]\]/, function (_, ind, bullet) {
                            return ind + bullet + ' [' + ch + ']';
                        });
                        break;
                    }
                    count++;
                }
                Array.prototype.splice.apply(lines, [meta.startLine - 1, slice.length].concat(slice));
                emitTextChange();
                pushHistory(getText());
                commitAndRerender();
            } catch (e) { console.warn('[MdLiveEdit] 切换任务失败:', e); }
        }

        async function commitAndRerender() {
            try {
                blockRenderer.invalidateLayouts();
                await blockRenderer.update(getText());
            } catch (e) { }
            refreshMeta();
        }

        function onScrollClick(e) {
            if (disposed) return;
            var t = e.target;
            if (!t) return;
            // 任务复选框：直接切换源码
            if (t.tagName === 'INPUT' && t.type === 'checkbox') {
                var li = t.closest ? t.closest('li') : null;
                if (li) {
                    e.preventDefault();
                    e.stopPropagation();
                    toggleTaskAt(t);
                }
            }
        }

        function isInteractiveTarget(t) {
            if (!t || !t.closest) return false;
            return !!t.closest('a, button, img, input, select, textarea, label, summary, .mdgo-db-btn, .code-copy-btn, .mermaid-output, svg, .md-instant-tail');
        }

        async function onScrollMouseDown(e) {
            if (disposed) return;
            if (e.button !== 0 || e.shiftKey || e.altKey || e.ctrlKey || e.metaKey) return;
            var t = e.target;
            if (editorHost && (t === editorHost || editorHost.contains(t))) return;
            if (isInteractiveTarget(t)) return;

            var idx = findBlockIndex(t);
            if (idx < 0) {
                // 点在空白区域（或滚动条）：提交当前编辑（不 preventDefault，避免破坏滚动条拖动）
                if (isEditing()) { await commitActive(); }
                return;
            }
            if (idx === activeIndex && isEditing()) return;
            e.preventDefault();
            var cx = e.clientX, cy = e.clientY;
            if (isEditing()) {
                await commitActive();
                var nidx = resolveIndexByPoint(cx, cy);
                if (nidx < 0) nidx = Math.min(idx, Math.max(0, blockRenderer.blocks.length - 1));
                if (nidx >= 0 && nidx < blockRenderer.blocks.length) await activate(nidx, { clickX: cx, clickY: cy });
            } else {
                await activate(idx, { clickX: cx, clickY: cy });
            }
        }

        async function onScrollDblClick(e) {
            if (disposed) return;
            var t = e.target;
            if (!t || !t.closest) return;
            if (!t.closest('img, svg, .mermaid-output, .katex-display, .mdgo-db-wrap')) return;
            var idx = findBlockIndex(t);
            if (idx < 0) return;
            e.preventDefault();
            if (isEditing()) await commitActive();
            await activate(idx, {});
        }

        /* ----------------------------- 键盘：跨块导航 ----------------------------- */

        function bindEditorKeys() {
            var domNode = null;
            try { domNode = editor.getDomNode ? editor.getDomNode() : null; } catch (e) { domNode = null; }
            if (!domNode || !domNode.addEventListener) return;

            function handler(e) {
                if (disposed || !isEditing()) return;
                if (e.altKey || e.ctrlKey || e.metaKey) {
                    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                        e.preventDefault();
                        e.stopPropagation();
                        commitActive();
                    }
                    return;
                }
                if (e.key === 'Escape' && !e.shiftKey) {
                    e.preventDefault();
                    e.stopPropagation();
                    commitActive();
                    return;
                }
                if (e.isComposing) return;
                var model = getEditorModel();
                if (!model) return;
                var pos = null;
                try { pos = editor.getPosition(); } catch (err) { }
                if (!pos) return;
                if (e.key === 'ArrowDown' && !e.shiftKey) {
                    if (pos.lineNumber === model.getLineCount()) {
                        var curEnd = activeRange.endLine;
                        e.preventDefault();
                        e.stopPropagation();
                        var wasVirtual = activeVirtual;
                        commitActive().then(function () {
                            if (wasVirtual) return;
                            var nextIdx = -1;
                            for (var i = 0; i < metaBlocks.length; i++) {
                                if (metaBlocks[i].startLine > curEnd) { nextIdx = i; break; }
                            }
                            if (nextIdx >= 0) {
                                activate(nextIdx, {});
                                try {
                                    var m2 = getEditorModel();
                                    if (m2) editor.setPosition({ lineNumber: 1, column: 1 });
                                } catch (err2) { }
                            }
                        });
                    }
                    return;
                }
                if (e.key === 'ArrowUp' && !e.shiftKey) {
                    if (pos.lineNumber === 1) {
                        var curStart = activeRange.startLine;
                        e.preventDefault();
                        e.stopPropagation();
                        commitActive().then(function () {
                            var prevIdx = -1;
                            for (var i = 0; i < metaBlocks.length; i++) {
                                if (metaBlocks[i].endLine < curStart) prevIdx = i;
                            }
                            if (prevIdx >= 0) {
                                activate(prevIdx, {});
                                try {
                                    var m2 = getEditorModel();
                                    if (m2) {
                                        var lastLine = m2.getLineCount();
                                        editor.setPosition({ lineNumber: lastLine, column: m2.getLineMaxColumn(lastLine) });
                                    }
                                } catch (err2) { }
                            }
                        });
                    }
                    return;
                }
            }
            domNode.addEventListener('keydown', handler, true);
            domListeners.push(function () { try { domNode.removeEventListener('keydown', handler, true); } catch (e) { } });
        }

        /* ----------------------------- 初始渲染 & 生命周期 ----------------------------- */

        async function render() {
            try {
                blockRenderer.invalidateLayouts();
                await blockRenderer.update(getText());
            } catch (e) { console.error('[MdLiveEdit] 初始渲染失败:', e); }
            refreshMeta();
            pushHistory(getText());
            // 标记块元素可点击样式
            try {
                for (var i = 0; i < blockRenderer.blocks.length; i++) {
                    var nodes = blockRenderer.blockNodes[i] || [];
                    for (var j = 0; j < nodes.length; j++) {
                        if (nodes[j].nodeType === 1) nodes[j].classList.add('md-instant-block');
                    }
                }
            } catch (e) { }
        }

        function bindEvents() {
            scrollEl.addEventListener('click', onScrollClick, true);
            domListeners.push(function () { try { scrollEl.removeEventListener('click', onScrollClick, true); } catch (e) { } });
            scrollEl.addEventListener('mousedown', onScrollMouseDown, true);
            domListeners.push(function () { try { scrollEl.removeEventListener('mousedown', onScrollMouseDown, true); } catch (e) { } });
            scrollEl.addEventListener('dblclick', onScrollDblClick, true);
            domListeners.push(function () { try { scrollEl.removeEventListener('dblclick', onScrollDblClick, true); } catch (e) { } });

            try {
                var d1 = editor.onDidChangeModelContent(onModelContentChange);
                if (d1 && d1.dispose) editorDisposables.push(function () { try { d1.dispose(); } catch (e) { } });
            } catch (e) { }

            var onResize = function () { if (isEditing()) layoutEditorHeight(); };
            global.addEventListener('resize', onResize);
            domListeners.push(function () { try { global.removeEventListener('resize', onResize); } catch (e) { } });

            // 后处理（mermaid/公式/iframe 替换根节点、表格包装等）会改动容器子节点 → 防抖重建映射
            try {
                if (typeof MutationObserver !== 'undefined') {
                    var mapTimer = 0;
                    var mo = new MutationObserver(function () {
                        clearTimeout(mapTimer);
                        mapTimer = setTimeout(function () {
                            if (!disposed) {
                                try { rebuildElMap(); } catch (e) { }
                                try { enableTaskCheckboxes(); } catch (e2) { }
                            }
                        }, 60);
                    });
                    // 只观察容器直接子节点：块根节点替换 / 表格包装均发生在这一层；
                    // 不打散到 Monaco 编辑器内部（其每次输入都会大量改 DOM）
                    mo.observe(container, { childList: true });
                    domListeners.push(function () { try { clearTimeout(mapTimer); mo.disconnect(); } catch (e) { } });
                }
            } catch (e) { }

            bindEditorKeys();
        }

        /* ----------------------------- undo / redo ----------------------------- */

        function undo() {
            if (disposed) return;
            if (isEditing()) {
                var mv = '';
                try { mv = getEditorModel().getValue(); } catch (e) { }
                if (mv !== activeOrigText) {
                    try { editor.trigger('mdgo-instant', 'undo', null); } catch (e) { }
                    return;
                }
            }
            (async function () {
                if (isEditing()) await commitActive();
                if (historyIndex > 0) {
                    historyIndex--;
                    await applySnapshot(history[historyIndex]);
                }
            })();
        }

        function redo() {
            if (disposed) return;
            if (isEditing()) {
                var mv = '';
                try { mv = getEditorModel().getValue(); } catch (e) { }
                if (mv !== activeOrigText) {
                    try { editor.trigger('mdgo-instant', 'redo', null); } catch (e) { }
                    return;
                }
            }
            (async function () {
                if (isEditing()) await commitActive();
                if (historyIndex < history.length - 1) {
                    historyIndex++;
                    await applySnapshot(history[historyIndex]);
                }
            })();
        }

        async function applySnapshot(text) {
            lines = splitToLines(text);
            try {
                blockRenderer.invalidateLayouts();
                await blockRenderer.update(getText());
            } catch (e) { }
            refreshMeta();
            emitTextChange();
        }

        /* ----------------------------- 添加段落 ----------------------------- */

        async function beginNewBlockAtEnd() {
            if (disposed) return;
            if (isEditing()) await commitActive();
            await activate(blockRenderer.blocks.length, { newBlock: true });
        }

        /* ----------------------------- 清理 ----------------------------- */

        function dispose() {
            if (disposed) return;
            disposed = true;
            clearTimeout(heightTimer);
            for (var i = 0; i < domListeners.length; i++) { try { domListeners[i](); } catch (e) { } }
            domListeners = [];
            for (var j = 0; j < editorDisposables.length; j++) { try { editorDisposables[j](); } catch (e) { } }
            editorDisposables = [];
            try { restoreHost(); } catch (e) { }
            if (typeof opts.onDispose === 'function') { try { opts.onDispose(); } catch (e) { } }
        }

        /* ----------------------------- 对外 API ----------------------------- */

        var controller = {
            render: render,
            getText: getText,
            getEOL: getEOL,
            setText: setText,
            activate: activate,
            commitActive: commitActive,
            beginNewBlockAtEnd: beginNewBlockAtEnd,
            isEditing: isEditing,
            getActiveStartLine: getActiveStartLine,
            getActiveIndex: function () { return activeIndex; },
            undo: undo,
            redo: redo,
            dispose: dispose,
            _debug: function () {
                return { lines: lines.slice(), activeIndex: activeIndex, activeRange: activeRange, metaBlocks: metaBlocks };
            }
        };

        bindEvents();
        return controller;
    }

    global.MdLiveEdit = { mount: mount };
    if (typeof module !== 'undefined' && module.exports) module.exports = global.MdLiveEdit;
})(typeof window !== 'undefined' ? window : globalThis);
