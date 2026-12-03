/**
 * tree-completion/controller.js —— 节点补全控制器（状态机 + 请求治理）
 *
 * 只依赖端口（Read/Write/View/Transport）与纯逻辑模块，不感知 jsMind/OPML/DOM。
 * 状态：idle → requesting → suggesting；任何输入/选中/交互/销毁都会收敛回 idle。
 * 请求结果需通过 requestId/documentId/treeRevision/nodeId/nodeText 快照校验。
 */
(function (global) {
    'use strict';

    var MODES = global.MdTreePorts.MODES;
    var SURFACES = global.MdTreePorts.SURFACES;
    var TRIGGERS = global.MdTreePorts.TRIGGERS;

    var REQUEST_TIMEOUT_MS = 12000;
    var ACCEPT_SUPPRESS_MS = 1000;

    function now() { return Date.now(); }

    /**
     * @param {Object} opts
     * @param {'mindmap'|'outline'} opts.surface
     * @param {Object} opts.adapter TreeReadPort & TreeWritePort
     * @param {Object} opts.view TreeViewPort
     * @param {{complete: Function, cancel: Function}} opts.transport
     * @param {() => Object} opts.getSettings
     * @param {(kind: string, meta: Object) => void} opts.emit
     */
    function TreeCompletionController(opts) {
        opts = opts || {};
        this.surface = opts.surface;
        this.adapter = opts.adapter;
        this.view = opts.view;
        this.transport = opts.transport;
        this.getSettings = opts.getSettings || function () { return {}; };
        this.emit = opts.emit || function () { };

        this.cache = new global.MdTreeCache.TreeCompletionCache(100, 60000);
        this.telemetry = new global.MdTreeTelemetry.TreeCompletionTelemetry();

        this.state = 'idle';
        this.mode = null;
        this.requestId = null;
        this.seq = 0;
        this.generation = 0;
        this.textTimer = 0;
        this.autoTimer = 0;
        this.timeoutTimer = 0;
        this.editWatchTimer = 0;
        this.selectionNodeId = null;
        this.selectionStableAt = 0;
        this.suggestion = null; // { mode, texts, active, nodeId, nodeText, revision }
        this.interacting = false;
        this._applying = false;
        this.lastInteractionAt = 0;
        this.suppressUntil = 0;
        this.dismissedNodes = new Set();
        this.lastAutoAtByNode = new Map();
        this.disposed = false;
    }

    TreeCompletionController.prototype._settings = function () {
        try { return this.getSettings() || {}; } catch (e) { return {}; }
    };

    TreeCompletionController.prototype._isEnabled = function () {
        var s = this._settings();
        return !!s.enabled;
    };

    TreeCompletionController.prototype._delay = function () {
        var s = this._settings();
        var v = parseInt(s.debounceMs, 10);
        return isNaN(v) ? 400 : Math.max(100, Math.min(2000, v));
    };

    TreeCompletionController.prototype._clearTimers = function () {
        if (this.textTimer) { clearTimeout(this.textTimer); this.textTimer = 0; }
        if (this.autoTimer) { clearTimeout(this.autoTimer); this.autoTimer = 0; }
        if (this.timeoutTimer) { clearTimeout(this.timeoutTimer); this.timeoutTimer = 0; }
    };

    TreeCompletionController.prototype.destroy = function () {
        this.disposed = true;
        this._clearTimers();
        if (this.editWatchTimer) { clearTimeout(this.editWatchTimer); this.editWatchTimer = 0; }
        this._cancelInflight();
        this._clearSuggestion(false);
        this.state = 'idle';
        this.suggestion = null;
        try { this.view.destroy(); } catch (e) { /* 忽略 */ }
    };

    TreeCompletionController.prototype._cancelInflight = function () {
        var id = this.requestId;
        this.requestId = null;
        this.generation++;
        if (id && this.transport && typeof this.transport.cancel === 'function') {
            try { this.transport.cancel(id); } catch (e) { /* 忽略 */ }
        }
    };

    TreeCompletionController.prototype._clearSuggestion = function (toIdle) {
        try {
            this.view.clearTextGhost();
            this.view.clearChildCandidates();
        } catch (e) { /* 忽略 */ }
        this.suggestion = null;
        if (toIdle !== false) this.state = 'idle';
    };

    TreeCompletionController.prototype._emit = function (kind, meta) {
        try {
            var m = meta || {};
            if (!m.surface) m.surface = this.surface;
            if (!m.mode) m.mode = this.mode || '';
            this.emit(kind, m);
        } catch (e) { /* 忽略 */ }
    };

    /** 立即静默（不结算事件）：用于禁用/暂停/窗口失焦时清屏 */
    TreeCompletionController.prototype.pauseNow = function () {
        this._clearTimers();
        this._cancelInflight();
        this._clearSuggestion();
        this.state = 'idle';
        this.suggestion = null;
    };

    // ─── 自动触发 ───

    TreeCompletionController.prototype.onSelectionChange = function (nodeId) {
        if (this.disposed) return;
        this._clearTimers();
        this._cancelInflight();
        this._clearSuggestion();
        this.selectionNodeId = nodeId || null;
        this.selectionStableAt = now();
        // 兜底观察：新建节点可能在 50ms 后才进入编辑；若 begin_edit 通知因竞态丢失，
        // 这里在编辑器出现时补一次空节点自动续写。
        this._armEditingWatch();
        if (!nodeId) return;
        var self = this;
        var s = this._settings();
        if (!s.enabled || !s.autoChild || s.paused) return;
        var delay = 600;
        this.autoTimer = setTimeout(function () {
            self.autoTimer = 0;
            self._maybeAutoTrigger(nodeId);
        }, delay + 40);
    };

    /** 观察节点编辑态出现（最多约 2s），仅对空文本补触发一次。 */
    TreeCompletionController.prototype._armEditingWatch = function () {
        if (this.disposed) return;
        if (this.editWatchTimer) { clearTimeout(this.editWatchTimer); this.editWatchTimer = 0; }
        var self = this;
        var tries = 0;
        var tick = function () {
            self.editWatchTimer = 0;
            if (self.disposed) return;
            if (self.adapter.isEditingNode()) {
                var ta = self.adapter.getEditingTextarea();
                if (ta) {
                    if (String(ta.value == null ? '' : ta.value).trim() === '') self.onEditingStart();
                    return;
                }
            }
            if (++tries < 20) self.editWatchTimer = setTimeout(tick, 100);
        };
        this.editWatchTimer = setTimeout(tick, 80);
    };

    TreeCompletionController.prototype._maybeAutoTrigger = function (nodeId) {
        if (this.disposed || this.state !== 'idle') return;
        if (this.selectionNodeId !== nodeId) return;
        var s = this._settings();
        var node = null;
        try { node = this.adapter.getSelectedNode(); } catch (e) { node = null; }
        if (!node || node.id !== nodeId) return;
        var decision = global.MdTreeAutoTrigger.decide({
            enabled: !!s.enabled,
            autoChildEnabled: !!s.autoChild,
            paused: !!s.paused,
            editable: this.adapter.isEditable(),
            editing: this.adapter.isEditingNode(),
            interacting: this.interacting,
            hasVisibleSuggestion: this.state === 'suggesting',
            hasInFlight: this.state === 'requesting',
            nodeId: nodeId,
            hasChildren: node.hasChildren,
            selectionStableMs: now() - this.selectionStableAt,
            now: now(),
            lastAutoAtByNode: this.lastAutoAtByNode,
            dismissedNodes: this.dismissedNodes,
            selectionDelayMs: 600,
            cooldownMs: 20000
        });
        if (!decision.trigger) return;
        this.lastAutoAtByNode.set(nodeId, now());
        this.request(MODES.CHILD_NODES, TRIGGERS.AUTO);
    };

    // ─── 输入/交互 ───

    TreeCompletionController.prototype.onInput = function () {        if (this.disposed) return;
        // 程序化写入（接受建议）会触发 input 事件，不能当作"用户继续输入"
        if (this._applying) return;
        if (this.state === 'suggesting') {
            this._emit('suggestion_rejected', { reason: 'continued_typing' });
            this.telemetry.record('rejected', {});
            this._clearSuggestion();
        }
        this._cancelInflight();
        this._scheduleText();
    };

    /**
     * 进入节点编辑态（含新建空节点）。
     *
     * PRD §4.1：新建空节点进入编辑后，即使尚未输入，停顿也应给出续写候选。
     * 仅对**空文本**节点自动触发，避免双击已有内容节点时立即弹建议造成打扰。
     */
    TreeCompletionController.prototype.onEditingStart = function () {
        if (this.disposed) return;
        var s = this._settings();
        if (!s.enabled || s.paused) return;
        if (!this.adapter.isEditable() || !this.adapter.isEditingNode()) return;
        var ta = this.adapter.getEditingTextarea();
        if (!ta) return;
        if (String(ta.value == null ? '' : ta.value).trim() !== '') return;
        // 编辑开始时清掉可能残留的旧建议，再按输入同样的去抖排队
        this._clearSuggestion();
        this._scheduleText();
    };

    TreeCompletionController.prototype._scheduleText = function () {
        this._clearTimers();
        var s = this._settings();
        if (!s.enabled || s.paused) return;
        if (!this.adapter.isEditable() || !this.adapter.isEditingNode()) return;
        var self = this;
        this.textTimer = setTimeout(function () {
            self.textTimer = 0;
            self.request(MODES.NODE_TEXT, TRIGGERS.AUTO);
        }, this._delay());
    };

    TreeCompletionController.prototype.onInteracting = function () {
        if (this.disposed) return;
        this.interacting = true;
        this.lastInteractionAt = now();
        this._clearTimers();
        this._cancelInflight();
        this._clearSuggestion();
    };

    TreeCompletionController.prototype.onInteractionEnd = function () {
        if (this.disposed) return;
        this.interacting = false;
        this.selectionStableAt = now();
        var nodeId = this.selectionNodeId;
        if (!nodeId) return;
        var self = this;
        var s = this._settings();
        if (!s.enabled || !s.autoChild || s.paused) return;
        this.autoTimer = setTimeout(function () {
            self.autoTimer = 0;
            self._maybeAutoTrigger(nodeId);
        }, 640);
    };

    // ─── 键盘 ───

    TreeCompletionController.prototype._isManualKey = function (e) {
        if (!e || !e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return false;
        var code = e.code || '';
        var key = e.key || '';
        return code === 'Backslash' || code === 'IntlBackslash' || key === '\\' || key === '|';
    };

    /**
     * 返回 true 表示事件已被补全接管（调用方应 preventDefault 并停止后续处理）。
     * 无建议时手动触发 Alt+\；否则返回 false，保持既有快捷键行为。
     */
    TreeCompletionController.prototype.handleKeydown = function (e) {
        if (this.disposed || !e) return false;
        if (e.defaultPrevented) return false;
        var s = this._settings();
        if (!s.enabled || s.paused) return false;

        if (this.state === 'suggesting' && this.suggestion) {
            var mode = this.suggestion.mode;
            if (mode === MODES.NODE_TEXT) {
                if (e.key === 'Tab' && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
                    if (this.accept()) { e.preventDefault(); return true; }
                }
                if (e.key === 'Escape') {
                    this.dismiss('escape');
                    e.preventDefault();
                    return true;
                }
                return false;
            }
            if (mode === MODES.CHILD_NODES) {
                if ((e.key === 'Tab' || e.key === 'Enter') && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
                    if (this.accept()) { e.preventDefault(); return true; }
                }
                if (e.key === 'ArrowDown') { this.navigate(1); e.preventDefault(); return true; }
                if (e.key === 'ArrowUp') { this.navigate(-1); e.preventDefault(); return true; }
                if (e.key === 'Escape') { this.dismiss('escape'); e.preventDefault(); return true; }
                return false;
            }
        }

        if (this._isManualKey(e)) {
            var manualMode = this.adapter.isEditingNode() ? MODES.NODE_TEXT : MODES.CHILD_NODES;
            var ok = this.request(manualMode, TRIGGERS.MANUAL);
            if (ok) { e.preventDefault(); return true; }
        }
        return false;
    };

    TreeCompletionController.prototype.navigate = function (delta) {
        if (this.state !== 'suggesting' || !this.suggestion || this.suggestion.mode !== MODES.CHILD_NODES) return;
        var total = this.suggestion.texts.length;
        if (!total) return;
        this.suggestion.active = ((this.suggestion.active + delta) % total + total) % total;
        try { this.view.setActiveCandidate(this.suggestion.active); } catch (e) { /* 忽略 */ }
    };

    // ─── 请求 ───

    TreeCompletionController.prototype._buildRequest = function (mode) {
        var adapter = this.adapter;
        var node = adapter.getSelectedNode();
        if (!node) return null;
        var settings = this._settings();
        var nodeText = node.text;
        if (mode === MODES.NODE_TEXT) {
            var ta = adapter.getEditingTextarea();
            if (!ta) return null;
            nodeText = String(ta.value || '');
        }
        var ctx = global.MdTreeContext.build({
            surface: this.surface,
            mode: mode,
            node: { id: node.id, text: nodeText, depth: node.depth, isRoot: node.isRoot, hasChildren: node.hasChildren },
            path: adapter.getPath(node.id),
            siblings: adapter.getSiblings(node.id),
            children: adapter.getChildren(node.id),
            note: adapter.getNote(node.id),
            treeSize: adapter.getTreeSize(),
            language: settings.language,
            style: settings.style,
            length: settings.length,
            candidateCount: settings.candidateCount
        });
        if (!ctx) return null;
        ctx.documentId = String(adapter.getDocumentId() || '');
        ctx.editorId = this.surface + ':' + ctx.documentId;
        ctx.treeRevision = adapter.getTreeRevision();
        ctx.nodeSnapshot = { nodeId: node.id, nodeText: nodeText, revision: ctx.treeRevision };
        return ctx;
    };

    TreeCompletionController.prototype._cacheKey = function (ctx) {
        return global.MdTreeCache.TreeCompletionCache.keyFrom([
            ctx.surface, ctx.mode, ctx.documentId, ctx.nodeId,
            global.MdTreeContext.cleanup(ctx.nodeText, 2000),
            JSON.stringify(ctx.nodePath || []),
            JSON.stringify(ctx.siblings || []),
            JSON.stringify(ctx.children || []),
            ctx.language || '', ctx.stylePreference || '', ctx.maxSuggestionLength || '',
            String(ctx.candidateCount || 2)
        ]);
    };

    TreeCompletionController.prototype.request = function (mode, trigger) {
        if (this.disposed) return false;
        var s = this._settings();
        if (!s.enabled || s.paused) return false;
        if (!this.adapter.isEditable()) return false;
        if (mode === MODES.NODE_TEXT && !this.adapter.isEditingNode()) return false;
        if (mode === MODES.CHILD_NODES && !this.adapter.getSelectedNode()) return false;

        this._clearTimers();
        this._cancelInflight();
        this._clearSuggestion();

        var ctx = this._buildRequest(mode);
        if (!ctx) return false;

        var requestId = 'tree-' + this.surface + '-' + now() + '-' + (++this.seq);
        var key = this._cacheKey(ctx);
        var cached = this.cache.get(key);
        if (cached && cached.length) {
            this._present(cached, mode, ctx, 0, trigger);
            this.telemetry.record('shown', { latencyMs: 0 });
            this._emit('suggestion_shown', { latencyMs: 0, textLength: String(cached[0] || '').length, requestId: '', trigger: trigger, cacheHit: true });
            return true;
        }

        var payload = {
            requestId: requestId,
            surface: this.surface,
            mode: mode,
            editorId: ctx.editorId,
            documentId: ctx.documentId,
            treeRevision: ctx.treeRevision,
            nodeId: ctx.nodeId,
            nodeText: ctx.nodeText,
            nodeDepth: ctx.nodeDepth,
            nodePath: ctx.nodePath,
            siblings: ctx.siblings,
            children: ctx.children,
            note: ctx.note,
            treeSize: ctx.treeSize,
            language: ctx.language,
            stylePreference: ctx.stylePreference,
            maxSuggestionLength: ctx.maxSuggestionLength,
            candidateCount: ctx.candidateCount
        };

        var self = this;
        var gen = ++this.generation;
        this.state = 'requesting';
        this.mode = mode;
        this.requestId = requestId;
        this.telemetry.record('requested', {});
        var startedAt = now();
        var snapshot = ctx.nodeSnapshot;

        this.timeoutTimer = setTimeout(function () {
            if (self.disposed || gen !== self.generation) return;
            self.timeoutTimer = 0;
            self._cancelInflight();
            self.state = 'idle';
            self._emit('suggestion_expired', { reason: 'timeout', requestId: requestId });
            self.telemetry.record('expired', { reason: 'timeout' });
        }, REQUEST_TIMEOUT_MS);

        Promise.resolve().then(function () {
            return self.transport.complete(payload);
        }).then(function (resp) {
            if (self.disposed || gen !== self.generation) return;
            if (self.timeoutTimer) { clearTimeout(self.timeoutTimer); self.timeoutTimer = 0; }
            self.requestId = null;
            self.state = 'idle';
            var ok = resp &&
                resp.requestId === requestId &&
                resp.documentId === ctx.documentId &&
                resp.treeRevision === snapshot.revision;
            var current = null;
            try { current = self.adapter.getSelectedNode(); } catch (e) { current = null; }
            if (!ok || !current || current.id !== snapshot.nodeId) {
                self.telemetry.record('expired', { reason: 'stale_response' });
                self._emit('suggestion_expired', { reason: 'stale_response', requestId: requestId });
                return;
            }
            var texts = [];
            if (Array.isArray(resp.candidates) && resp.candidates.length) texts = resp.candidates;
            else if (typeof resp.text === 'string' && resp.text) texts = [resp.text];
            texts = texts.filter(function (t) { return typeof t === 'string' && t.trim(); });
            if (!texts.length) {
                self.telemetry.record('expired', { reason: 'empty' });
                return;
            }
            self.cache.set(key, texts);
            self._present(texts, mode, ctx, now() - startedAt, trigger);
        }).catch(function (err) {
            if (self.disposed || gen !== self.generation) return;
            if (self.timeoutTimer) { clearTimeout(self.timeoutTimer); self.timeoutTimer = 0; }
            self.requestId = null;
            self.state = 'idle';
            var category = 'UNKNOWN';
            try {
                var msg = err && err.message ? err.message : String(err || '');
                var idx = msg.indexOf('|');
                if (idx > 0) category = msg.slice(0, idx).trim();
            } catch (e) { /* 忽略 */ }
            self.telemetry.record('errors', { errorCategory: category });
            self._emit('suggestion_error', { errorCategory: category, requestId: requestId });
        });
        return true;
    };

    TreeCompletionController.prototype._present = function (texts, mode, ctx, latencyMs, trigger) {
        if (this.disposed) return;
        var shown = false;
        if (mode === MODES.NODE_TEXT) {
            var ta = this.adapter.getEditingTextarea();
            if (ta) {
                try { this.view.setActiveTextarea(ta); } catch (e) { /* 忽略 */ }
            }
            shown = this.view.showTextGhost(String(texts[0] || ''));
        } else {
            shown = this.view.showChildCandidates(texts, 0, ctx.nodeId);
        }
        if (!shown) {
            this.state = 'idle';
            this.suggestion = null;
            return;
        }
        this.suggestion = {
            mode: mode,
            texts: texts.slice(),
            active: 0,
            nodeId: ctx.nodeId,
            nodeText: ctx.nodeText,
            revision: ctx.treeRevision
        };
        this.state = 'suggesting';
        this.mode = mode;
        this.telemetry.record('shown', { latencyMs: latencyMs });
        this._emit('suggestion_shown', {
            latencyMs: latencyMs,
            textLength: String(texts[0] || '').length,
            requestId: '',
            trigger: trigger || 'auto'
        });
    };

    // ─── 接受 / 拒绝 ───

    TreeCompletionController.prototype.accept = function () {
        if (this.state !== 'suggesting' || !this.suggestion) return false;
        var suggestion = this.suggestion;
        // 先移除建议 UI：大纲的幽灵行会临时占用/创建 children 容器，若先插入真实节点，
        // 渲染会落进幽灵容器并在清理时被一起移除（表现为"没有生成子节点但图标变三角"）。
        this._clearSuggestion();
        this.state = 'idle';
        var ok = false;
        this._applying = true;
        try {
            if (suggestion.mode === MODES.NODE_TEXT) {
                ok = this.adapter.applyTextCompletion(String(suggestion.texts[0] || ''));
            } else {
                var text = String(suggestion.texts[suggestion.active] || '');
                ok = this.adapter.insertChildNodes([text]);
            }
        } catch (e) {
            ok = false;
        } finally {
            this._applying = false;
        }
        if (!ok) return false;
        var acceptedLength = suggestion.mode === MODES.NODE_TEXT
            ? String(suggestion.texts[0] || '').length
            : String(suggestion.texts[suggestion.active] || '').length;
        this.telemetry.record('accepted', {});
        this._emit('suggestion_accepted', {
            fullOrPartial: 'full',
            acceptedLength: acceptedLength,
            candidateIndex: suggestion.active
        });
        this.suppressUntil = now() + ACCEPT_SUPPRESS_MS;
        return true;
    };

    TreeCompletionController.prototype.dismiss = function (reason) {
        if (this.state !== 'suggesting' || !this.suggestion) return false;
        var suggestion = this.suggestion;
        this.telemetry.record('rejected', { reason: reason });
        this._emit('suggestion_rejected', { reason: reason || 'dismissed' });
        if (suggestion.mode === MODES.CHILD_NODES && reason === 'escape') {
            this.dismissedNodes.add(suggestion.nodeId);
        }
        this._clearSuggestion();
        this.state = 'idle';
        return true;
    };

    TreeCompletionController.prototype.getSnapshot = function () {
        return {
            state: this.state,
            mode: this.mode,
            telemetry: this.telemetry.snapshot()
        };
    };

    global.MdTreeController = {
        TreeCompletionController: TreeCompletionController
    };
})(typeof window !== 'undefined' ? window : globalThis);
