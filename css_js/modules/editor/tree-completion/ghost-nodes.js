/**
 * tree-completion/ghost-nodes.js —— 子节点候选展示（视图层）
 *
 * 思维导图：`#jsmind_container` 内的绝对定位浮层，锚定选中节点 DOM，
 *           定时重算位置以跟随画布平移/缩放（不写入 jsMind 模型）。
 * 大纲笔记：在选中节点的 `.mindmap-children` 下插入幽灵行（DOM，不可点击）。
 * 只负责展示与高亮，不插入真实节点。
 */
(function (global) {
    'use strict';

    var mm = {
        container: null,
        anchorId: '',
        el: null,
        timer: 0,
        items: [],
        active: 0
    };

    var ol = {
        nodeEl: null,
        host: null,
        createdHost: false,
        el: null,
        items: [],
        active: 0
    };

    function clamp(v, min, max) {
        return Math.max(min, Math.min(max, v));
    }

    function buildCandidateCard(text, index, active) {
        var card = global.document.createElement('div');
        card.className = 'tree-ghost-child' + (active ? ' active' : '');
        card.setAttribute('data-index', String(index));
        var badge = global.document.createElement('span');
        badge.className = 'tree-ghost-child-index';
        badge.textContent = String(index + 1);
        var body = global.document.createElement('span');
        body.className = 'tree-ghost-child-text';
        body.textContent = text;
        card.appendChild(badge);
        card.appendChild(body);
        return card;
    }

    function buildHint() {
        var hint = global.document.createElement('div');
        hint.className = 'tree-ghost-hint';
        hint.textContent = 'Tab 采纳 · ↑↓ 切换 · Esc 关闭';
        return hint;
    }

    // ─── 思维导图浮层 ───

    function mountMindMap(options) {
        options = options || {};
        clearMindMap();
        var container = options.container;
        if (!container) return false;
        try {
            var cs = global.getComputedStyle(container);
            if (cs.position === 'static') container.style.position = 'relative';
            var el = global.document.createElement('div');
            el.className = 'tree-ghost-children';
            for (var i = 0; i < options.items.length; i++) {
                el.appendChild(buildCandidateCard(options.items[i], i, i === (options.activeIndex || 0)));
            }
            el.appendChild(buildHint());
            container.appendChild(el);
            mm.container = container;
            mm.anchorId = options.anchorId || '';
            mm.el = el;
            mm.items = options.items.slice();
            mm.active = options.activeIndex || 0;
            repositionMindMap();
            // 定时跟随画布平移/缩放（浮层不可见时自动停止）
            mm.timer = setInterval(repositionMindMap, 120);
            return true;
        } catch (e) {
            return false;
        }
    }

    function repositionMindMap() {
        if (!mm.el || !mm.container || !mm.anchorId) return;
        try {
            var anchor = mm.container.querySelector('jmnode[nodeid="' + cssEscape(mm.anchorId) + '"]');
            if (!anchor) return;
            var ar = anchor.getBoundingClientRect();
            var cr = mm.container.getBoundingClientRect();
            var width = mm.el.offsetWidth || 220;
            var height = mm.el.offsetHeight || 120;
            var left = (ar.right - cr.left) + 10;
            if (left + width > cr.width - 8) left = (ar.left - cr.left) - width - 10;
            left = clamp(left, 4, Math.max(4, cr.width - width - 4));
            var top = clamp((ar.top - cr.top) - 4, 4, Math.max(4, cr.height - height - 4));
            mm.el.style.left = left + 'px';
            mm.el.style.top = top + 'px';
        } catch (e) { /* 忽略 */ }
    }

    function setMindMapActive(index) {
        if (!mm.el) return;
        mm.active = index;
        var cards = mm.el.querySelectorAll('.tree-ghost-child');
        for (var i = 0; i < cards.length; i++) {
            cards[i].classList.toggle('active', i === index);
        }
    }

    function clearMindMap() {
        if (mm.timer) {
            clearInterval(mm.timer);
            mm.timer = 0;
        }
        try {
            if (mm.el && mm.el.parentElement) mm.el.parentElement.removeChild(mm.el);
        } catch (e) { /* 忽略 */ }
        mm.el = null;
        mm.container = null;
        mm.anchorId = '';
        mm.items = [];
        mm.active = 0;
    }

    // ─── 大纲幽灵行 ───

    function mountOutline(options) {
        options = options || {};
        clearOutline();
        var nodeEl = options.nodeEl;
        if (!nodeEl) return false;
        try {
            var nodeId = options.nodeId || nodeEl.getAttribute('data-node-id');
            // 使用独立的幽灵宿容器（不是 .mindmap-children）：避免被真实节点的
            // children 容器复用，进而干扰 _addChild 的渲染与折叠图标状态。
            var host = global.document.createElement('div');
            host.className = 'tree-ghost-host';
            host.setAttribute('data-node-id', nodeId);
            nodeEl.appendChild(host);
            var wrap = global.document.createElement('div');
            wrap.className = 'tree-ghost-outline';
            for (var i = 0; i < options.items.length; i++) {
                var row = global.document.createElement('div');
                row.className = 'mindmap-node mindmap-child tree-ghost-node' + (i === (options.activeIndex || 0) ? ' active' : '');
                row.setAttribute('data-index', String(i));
                row.innerHTML = '<div class="mindmap-main-row"><div class="mindmap-symbol-column"><span class="mindmap-collapse-child"></span></div>' +
                    '<div class="mindmap-content-column"><div class="mindmap-head-row">' +
                    '<span class="tree-ghost-child-index">' + (i + 1) + '</span>' +
                    '<span class="tree-ghost-node-text"></span></div></div></div>';
                row.querySelector('.tree-ghost-node-text').textContent = options.items[i];
                wrap.appendChild(row);
            }
            wrap.appendChild(buildHint());
            host.appendChild(wrap);
            ol.nodeEl = nodeEl;
            ol.host = host;
            ol.createdHost = true;
            ol.el = wrap;
            ol.items = options.items.slice();
            ol.active = options.activeIndex || 0;
            return true;
        } catch (e) {
            return false;
        }
    }

    function setOutlineActive(index) {
        if (!ol.el) return;
        ol.active = index;
        var rows = ol.el.querySelectorAll('.tree-ghost-node');
        for (var i = 0; i < rows.length; i++) rows[i].classList.toggle('active', i === index);
    }

    function clearOutline() {
        try {
            if (ol.el && ol.el.parentElement) ol.el.parentElement.removeChild(ol.el);
            // 幽灵宿容器始终由本模块创建，清理时直接移除；不触碰真实 children/折叠图标
            if (ol.host && ol.host.parentElement) ol.host.parentElement.removeChild(ol.host);
        } catch (e) { /* 忽略 */ }
        ol.nodeEl = null;
        ol.host = null;
        ol.createdHost = false;
        ol.el = null;
        ol.items = [];
        ol.active = 0;
    }

    function cssEscape(value) {
        var s = String(value == null ? '' : value);
        if (global.CSS && typeof global.CSS.escape === 'function') {
            try { return global.CSS.escape(s); } catch (e) { /* 忽略 */ }
        }
        return s.replace(/["\\]/g, '\\$&');
    }

    global.MdTreeGhostNodes = {
        mountMindMap: mountMindMap,
        repositionMindMap: repositionMindMap,
        setMindMapActive: setMindMapActive,
        clearMindMap: clearMindMap,
        mountOutline: mountOutline,
        setOutlineActive: setOutlineActive,
        clearOutline: clearOutline
    };
})(typeof window !== 'undefined' ? window : globalThis);
