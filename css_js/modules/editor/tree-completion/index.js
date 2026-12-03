/**
 * tree-completion/index.js —— 节点补全组装层（依赖注入 + 生命周期）
 *
 * 职责：读设置、创建适配器/控制器/视图、挂载 DOM 监听、对外 API。
 * 不含业务分支（业务在 controller/context/auto-trigger 中）。
 */
(function (global) {
    'use strict';

    var SURFACES = global.MdTreePorts.SURFACES;
    var MODES = global.MdTreePorts.MODES;

    var DEFAULTS = Object.freeze({
        enabled: true,
        autoChild: true,
        debounceMs: 400,
        candidateCount: 2,
        length: 'medium',
        language: 'auto',
        style: 'follow_document'
    });
    var VALID_DEBOUNCE = [200, 300, 400, 600, 800];
    var VALID_LENGTH = { short: true, medium: true, long: true };
    var VALID_LANGUAGE = { auto: true, zh: true, en: true };
    var VALID_STYLE = { follow_document: true, concise: true, formal: true, natural: true };

    var settings = {
        enabled: DEFAULTS.enabled,
        autoChild: DEFAULTS.autoChild,
        debounceMs: DEFAULTS.debounceMs,
        candidateCount: DEFAULTS.candidateCount,
        length: DEFAULTS.length,
        language: DEFAULTS.language,
        style: DEFAULTS.style
    };
    var paused = false;
    var dirPath = '';
    var attachments = new Map(); // surface -> { handle, adapter, controller, view, listeners, container }
    var seq = 0;
    var windowBlurBound = false;

    function getInvoke() {
        try {
            if (global.__TAURI__ && global.__TAURI__.core && typeof global.__TAURI__.core.invoke === 'function') {
                return global.__TAURI__.core.invoke.bind(global.__TAURI__.core);
            }
        } catch (e) { /* 忽略 */ }
        return null;
    }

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

    function getDocumentId() {
        try {
            var name = (typeof currentFileName !== 'undefined') ? String(currentFileName || '') : '';
            var item = (typeof currentActiveItem !== 'undefined' && currentActiveItem) ? currentActiveItem : null;
            return name + '|' + (item ? String(item.dataset.filePath || '') : '');
        } catch (e) {
            return '';
        }
    }

    function emitFor(surface) {
        return function (kind, meta) {
            meta = meta || {};
            try {
                var invoke = getInvoke();
                if (!invoke) return;
                var payload = {
                    kind: kind,
                    surface: surface,
                    mode: meta.mode || '',
                    requestId: meta.requestId || '',
                    latencyMs: meta.latencyMs,
                    textLength: meta.textLength,
                    acceptedLength: meta.acceptedLength,
                    fullOrPartial: meta.fullOrPartial,
                    reason: meta.reason,
                    errorCategory: meta.errorCategory
                };
                var date = todayLocalDate();
                if (date) payload.date = date;
                if (dirPath) payload.dirPath = dirPath;
                Promise.resolve(invoke('markdown_completion_event', { event: payload })).catch(function () { /* 吞错 */ });
            } catch (e) { /* 忽略 */ }
        };
    }

    function transport() {
        return {
            complete: function (request) {
                var invoke = getInvoke();
                if (!invoke) return Promise.reject(new Error('LLM_NOT_CONFIGURED|非 Tauri 环境'));
                return Promise.resolve(invoke('complete_tree_node', { request: request }));
            },
            cancel: function (requestId) {
                var invoke = getInvoke();
                if (!invoke || !requestId) return Promise.resolve();
                return Promise.resolve(invoke('cancel_tree_node_completion', { requestId: requestId }))
                    .catch(function () { /* 吞错 */ });
            }
        };
    }

    function cssEscape(value) {
        var s = String(value == null ? '' : value);
        if (global.CSS && typeof global.CSS.escape === 'function') {
            try { return global.CSS.escape(s); } catch (e) { /* 忽略 */ }
        }
        return s.replace(/["\\]/g, '\\$&');
    }

    /**
     * 视图端口实现：文本灰字（ghost-text）+ 子节点候选（ghost-nodes）。
     */
    function createView(surface, getHandle) {
        var gt = null; // { ta, inst }

        function ensureTextarea(ta) {
            if (!ta) return;
            if (gt && gt.ta === ta) return;
            if (gt) {
                try { gt.inst.dispose(); } catch (e) { /* 忽略 */ }
            }
            gt = { ta: ta, inst: global.MdTreeGhostText.create(ta) };
        }

        return {
            setActiveTextarea: ensureTextarea,
            showTextGhost: function (text) {
                var handle = getHandle();
                var ta = handle && handle._customEditTA;
                if (!ta) return false;
                ensureTextarea(ta);
                try { return gt.inst.update(String(text || '')); } catch (e) { return false; }
            },
            clearTextGhost: function () {
                if (gt) {
                    try { gt.inst.clear(); } catch (e) { /* 忽略 */ }
                }
            },
            showChildCandidates: function (items, activeIndex, nodeId) {
                try {
                    if (surface === SURFACES.MINDMAP) {
                        return global.MdTreeGhostNodes.mountMindMap({
                            container: global.document.getElementById('jsmind_container'),
                            anchorId: nodeId,
                            items: items,
                            activeIndex: activeIndex
                        });
                    }
                    var handle = getHandle();
                    var container = handle && handle._container;
                    if (!container) return false;
                    var nodeEl = container.querySelector('.mindmap-node[data-node-id="' + cssEscape(nodeId) + '"]');
                    return global.MdTreeGhostNodes.mountOutline({
                        nodeEl: nodeEl,
                        nodeId: nodeId,
                        items: items,
                        activeIndex: activeIndex
                    });
                } catch (e) {
                    return false;
                }
            },
            setActiveCandidate: function (index) {
                try {
                    if (surface === SURFACES.MINDMAP) global.MdTreeGhostNodes.setMindMapActive(index);
                    else global.MdTreeGhostNodes.setOutlineActive(index);
                } catch (e) { /* 忽略 */ }
            },
            clearChildCandidates: function () {
                try { global.MdTreeGhostNodes.clearMindMap(); } catch (e) { /* 忽略 */ }
                try { global.MdTreeGhostNodes.clearOutline(); } catch (e) { /* 忽略 */ }
            },
            destroy: function () {
                try { if (gt) gt.inst.dispose(); } catch (e) { /* 忽略 */ }
                gt = null;
                try { global.MdTreeGhostNodes.clearMindMap(); } catch (e) { /* 忽略 */ }
                try { global.MdTreeGhostNodes.clearOutline(); } catch (e) { /* 忽略 */ }
            }
        };
    }

    function resolveContainer(surface, handle) {
        try {
            if (surface === SURFACES.MINDMAP) return global.document.getElementById('jsmind_container');
            return (handle && handle._container) || global.document.getElementById('content-main');
        } catch (e) {
            return null;
        }
    }

    function bindContainer(surface, holder) {
        var container = holder.container;
        if (!container) return;
        var controller = holder.controller;
        var handle = holder.handle;

        var onKeydown = function (e) {
            try {
                if (e.defaultPrevented) return;
                var isEditing = handle._customEditTA && e.target === handle._customEditTA;
                if (!isEditing) return; // 非编辑态由 main.html 的 handleGlobalKeydown 统一路由
                if (controller.handleKeydown(e)) {
                    e.preventDefault();
                    e.stopPropagation();
                }
            } catch (err) { /* 忽略 */ }
        };
        var onInput = function (e) {
            try {
                if (handle._customEditTA && e.target === handle._customEditTA) {
                    holder.view.setActiveTextarea(e.target);
                    controller.onInput();
                }
            } catch (err) { /* 忽略 */ }
        };
        // 兜底：编辑器获得焦点时补一次"空节点自动续写"（覆盖 begin_edit 通知竞态）
        var onFocusIn = function (e) {
            try {
                if (handle._customEditTA && e.target === handle._customEditTA) {
                    setTimeout(function () {
                        try { controller.onEditingStart(); } catch (err) { /* 忽略 */ }
                    }, 30);
                }
            } catch (err) { /* 忽略 */ }
        };
        var onInteract = function () {
            try { controller.onInteracting(); } catch (e2) { /* 忽略 */ }
        };
        var onInteractEnd = function () {
            try { setTimeout(function () { controller.onInteractionEnd(); }, 0); } catch (e2) { /* 忽略 */ }
        };

        container.addEventListener('keydown', onKeydown, true);
        container.addEventListener('input', onInput, true);
        container.addEventListener('focusin', onFocusIn, true);
        container.addEventListener('mousedown', onInteract, true);
        container.addEventListener('wheel', onInteract, { capture: true, passive: true });
        container.addEventListener('dragstart', onInteract, true);
        container.addEventListener('mouseup', onInteractEnd, true);
        holder.listeners.push(function () {
            try { container.removeEventListener('keydown', onKeydown, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('input', onInput, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('focusin', onFocusIn, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('mousedown', onInteract, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('wheel', onInteract, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('dragstart', onInteract, true); } catch (e) { /* 忽略 */ }
            try { container.removeEventListener('mouseup', onInteractEnd, true); } catch (e) { /* 忽略 */ }
        });
    }

    function bindWindowBlur() {
        if (windowBlurBound) return;
        windowBlurBound = true;
        try {
            global.addEventListener('blur', function () {
                attachments.forEach(function (holder) {
                    try { holder.controller.pauseNow(); } catch (e) { /* 忽略 */ }
                });
            });
        } catch (e) { /* 忽略 */ }
    }

    /**
     * @param {'mindmap'|'outline'} surface
     * @param {Object} handle JsMindHandle / OPMLHandle
     */
    function attach(surface, handle) {
        if (!surface || !handle) return false;
        detach(surface);
        var holder = { surface: surface, handle: handle, listeners: [], container: null };
        var AdapterCtor = (surface === SURFACES.MINDMAP)
            ? (global.MdTreeAdapters && global.MdTreeAdapters.MindMap)
            : (global.MdTreeAdapters && global.MdTreeAdapters.Outline);
        if (!AdapterCtor) return false;
        holder.adapter = new AdapterCtor(handle, {
            getDocumentId: getDocumentId,
            onSelect: function (nodeId) {
                if (holder.controller) holder.controller.onSelectionChange(nodeId);
            },
            onEditingStart: function () {
                if (holder.controller) holder.controller.onEditingStart();
            }
        });
        holder.view = createView(surface, function () { return holder.handle; });
        holder.controller = new global.MdTreeController.TreeCompletionController({
            surface: surface,
            adapter: holder.adapter,
            view: holder.view,
            transport: transport(),
            getSettings: getSettings,
            emit: emitFor(surface)
        });
        holder.container = resolveContainer(surface, handle);
        if (holder.controller) holder.controller.selectionNodeId = null;
        bindContainer(surface, holder);
        bindWindowBlur();
        attachments.set(surface, holder);
        return true;
    }

    function attachMindMap(handle) { return attach(SURFACES.MINDMAP, handle); }
    function attachOutline(handle) { return attach(SURFACES.OUTLINE, handle); }

    function detach(surface) {
        var holder = attachments.get(surface);
        if (!holder) return false;
        attachments.delete(surface);
        try { holder.controller && holder.controller.destroy(); } catch (e) { /* 忽略 */ }
        try { holder.adapter && holder.adapter.dispose(); } catch (e) { /* 忽略 */ }
        for (var i = 0; i < holder.listeners.length; i++) {
            try { holder.listeners[i](); } catch (e) { /* 忽略 */ }
        }
        holder.listeners = [];
        return true;
    }

    function detachAll() {
        Array.from(attachments.keys()).forEach(detach);
    }

    /** main.html 的 handleGlobalKeydown 统一路由入口；返回 true 表示已处理 */
    function handleKeydown(e, surface) {
        var holder = attachments.get(surface);
        if (!holder || !holder.controller) return false;
        try {
            if (holder.controller.handleKeydown(e)) {
                e.preventDefault();
                return true;
            }
        } catch (err) { /* 忽略 */ }
        return false;
    }

    function configure(patch) {
        try {
            if (patch && typeof patch === 'object') {
                if (typeof patch.enabled === 'boolean') settings.enabled = patch.enabled;
                if (typeof patch.autoChild === 'boolean') settings.autoChild = patch.autoChild;
                if (VALID_DEBOUNCE.indexOf(patch.debounceMs) >= 0) settings.debounceMs = patch.debounceMs;
                if (typeof patch.candidateCount === 'number' && patch.candidateCount >= 1 && patch.candidateCount <= 3) {
                    settings.candidateCount = Math.floor(patch.candidateCount);
                }
                if (patch.length && VALID_LENGTH[patch.length]) settings.length = patch.length;
                if (patch.language && VALID_LANGUAGE[patch.language]) settings.language = patch.language;
                if (patch.style && VALID_STYLE[patch.style]) settings.style = patch.style;
            }
            if (!settings.enabled) {
                attachments.forEach(function (holder) {
                    try { holder.controller.pauseNow(); } catch (e) { /* 忽略 */ }
                });
            }
        } catch (e) { /* 忽略 */ }
        return getSettings();
    }

    function getSettings() {
        return {
            enabled: settings.enabled,
            autoChild: settings.autoChild,
            debounceMs: settings.debounceMs,
            candidateCount: settings.candidateCount,
            length: settings.length,
            language: settings.language,
            style: settings.style,
            paused: paused
        };
    }

    function pauseCurrentDoc(flag) {
        paused = (flag === undefined) ? true : !!flag;
        if (paused) {
            attachments.forEach(function (holder) {
                try { holder.controller.pauseNow(); } catch (e) { /* 忽略 */ }
            });
        }
        return paused;
    }

    function isPaused() { return paused; }

    function setDirPath(path) {
        dirPath = String(path == null ? '' : path).trim();
        return dirPath;
    }

    function getSnapshot(surface) {
        var holder = attachments.get(surface);
        if (!holder || !holder.controller) return null;
        return holder.controller.getSnapshot();
    }

    /** 当前 surface 是否有未保存修改（无挂载/无适配器视为干净）。 */
    function isDirty(surface) {
        var holder = attachments.get(surface);
        if (!holder || !holder.adapter || typeof holder.adapter.isDirty !== 'function') return false;
        try { return !!holder.adapter.isDirty(); } catch (e) { return false; }
    }

    /** 标记当前 surface 已保存（重置基线）。 */
    function markSaved(surface) {
        var holder = attachments.get(surface);
        if (!holder || !holder.adapter || typeof holder.adapter.markSaved !== 'function') return false;
        try { holder.adapter.markSaved(); return true; } catch (e) { return false; }
    }

    /** 强制标记当前 surface 为脏（从 _viewCache 恢复未保存内容时）。 */
    function markDirty(surface) {
        var holder = attachments.get(surface);
        if (!holder || !holder.adapter || typeof holder.adapter.markDirty !== 'function') return false;
        try { holder.adapter.markDirty(); return true; } catch (e) { return false; }
    }

    global.MdTreeCompletion = {
        DEFAULTS: DEFAULTS,
        configure: configure,
        getSettings: getSettings,
        pauseCurrentDoc: pauseCurrentDoc,
        isPaused: isPaused,
        setDirPath: setDirPath,
        attachMindMap: attachMindMap,
        attachOutline: attachOutline,
        detach: detach,
        detachAll: detachAll,
        handleKeydown: handleKeydown,
        getSnapshot: getSnapshot,
        isDirty: isDirty,
        markSaved: markSaved,
        markDirty: markDirty
    };
})(typeof window !== 'undefined' ? window : globalThis);
