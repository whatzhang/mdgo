/**
 * tree-completion/adapters/mindmap.js —— 思维导图适配器（jsMind）
 *
 * 实现 TreeReadPort / TreeWritePort；不改动 JsMindHandle 既有方法语义：
 *   - 仅包装 jm 的变更方法以维护 treeRevision，detach 时恢复原方法；
 *   - 仅包装 jm.select_node 以通知选中变化（jsMind 该版本无 remove_event_listener）；
 *   - 接受建议走 jm.add_node + begin_edit（既有路径）。
 */
(function (global) {
    'use strict';

    var MUTATION_METHODS = ['add_node', 'insert_node_after', 'remove_node', 'move_node', 'update_node'];

    /**
     * @param {Object} handle JsMindHandle 实例
     * @param {{ getDocumentId?: () => string, onSelect?: (nodeId: string) => void }} [options]
     */
    function MindMapAdapter(handle, options) {
        this.handle = handle;
        this.jm = handle && handle.jm;
        this._options = options || {};
        this._revision = 0;
        this._saved = {};
        this._selectSaved = null;
        this._beginEditSaved = null;
        this._baseline = null;
        this._forcedDirty = false;
        this._disposed = false;
        this._wrapMutations();
        this._wrapSelection();
        this._wrapEditingStart();
        this.markSaved();
    }

    MindMapAdapter.prototype._wrapMutations = function () {
        var self = this;
        var jm = this.jm;
        if (!jm) return;
        MUTATION_METHODS.forEach(function (name) {
            if (typeof jm[name] !== 'function' || self._saved[name]) return;
            self._saved[name] = jm[name];
            jm[name] = function () {
                var result = self._saved[name].apply(jm, arguments);
                self._revision++;
                return result;
            };
        });
    };

    MindMapAdapter.prototype._wrapSelection = function () {
        var self = this;
        var jm = this.jm;
        if (!jm || typeof jm.select_node !== 'function' || this._selectSaved) return;
        this._selectSaved = jm.select_node;
        jm.select_node = function (node) {
            var result = self._selectSaved.apply(jm, arguments);
            try {
                var id = node && (node.id || (typeof node === 'string' ? node : ''));
                if (id && typeof self._options.onSelect === 'function') self._options.onSelect(id);
            } catch (e) { /* 忽略 */ }
            return result;
        };
    };

    /** 包装 begin_edit：编辑态建立后通知控制器（空节点自动续写的入口）。 */
    MindMapAdapter.prototype._wrapEditingStart = function () {
        var self = this;
        var jm = this.jm;
        if (!jm || typeof jm.begin_edit !== 'function' || this._beginEditSaved) return;
        this._beginEditSaved = jm.begin_edit;
        jm.begin_edit = function (node) {
            var result = self._beginEditSaved.apply(jm, arguments);
            var notify = function () {
                if (self._disposed) return;
                try {
                    if (typeof self._options.onEditingStart === 'function') self._options.onEditingStart();
                } catch (e) { /* 忽略 */ }
            };
            if (result && typeof result.then === 'function') result.then(notify, function () { /* 忽略 */ });
            else notify();
            return result;
        };
    };

    MindMapAdapter.prototype.getSurface = function () { return 'mindmap'; };
    MindMapAdapter.prototype.getDocumentId = function () {
        try { return this._options.getDocumentId ? String(this._options.getDocumentId() || '') : ''; } catch (e) { return ''; }
    };
    MindMapAdapter.prototype.getTreeRevision = function () { return this._revision; };

    /** 当前树内容指纹（用于未保存检测；排除仅视图状态的 expanded 字段）。 */
    MindMapAdapter.prototype._fingerprint = function () {
        try {
            var raw = this.jm.get_data('node_tree');
            var trim = function (node) {
                if (!node) return null;
                return {
                    id: node.id,
                    topic: node.topic,
                    direction: node.direction,
                    data: node.data,
                    children: (node.children || []).map(trim)
                };
            };
            return JSON.stringify(trim(raw && raw.data));
        } catch (e) {
            return null;
        }
    };

    /** 标记为"已保存/干净"：以当前内容作为基线。 */
    MindMapAdapter.prototype.markSaved = function () {
        this._baseline = this._fingerprint();
        this._forcedDirty = false;
    };

    /** 强制标记有未保存修改（用于从 _viewCache 恢复的场景）。 */
    MindMapAdapter.prototype.markDirty = function () {
        this._forcedDirty = true;
    };

    /** 是否有未保存修改。 */
    MindMapAdapter.prototype.isDirty = function () {
        if (this._forcedDirty) return true;
        var fp = this._fingerprint();
        return fp !== null && this._baseline !== null && fp !== this._baseline;
    };

    /** 当前正在编辑的节点 id（双击编辑时 jm 选中态可能未同步，必须以编辑态为准）。 */
    MindMapAdapter.prototype.getEditingNodeId = function () {
        try {
            var handle = this.handle;
            if (!handle || !handle._customEditTA) return null;
            var id = handle._customEditTA.getAttribute('data-node-id');
            return id || handle.editingNodeId || null;
        } catch (e) {
            return null;
        }
    };

    MindMapAdapter.prototype.getSelectedNode = function () {
        try {
            var jm = this.jm;
            var node = null;
            // 编辑态优先取"正在编辑的节点"，避免双击编辑时上下文错位
            var editingId = this.getEditingNodeId();
            if (editingId) node = jm.get_node(editingId);
            if (!node && jm.get_selected_node) node = jm.get_selected_node();
            if (!node) return null;
            var path = this.getPath(node.id);
            return {
                id: node.id,
                text: String(node.topic || ''),
                depth: path.length,
                isRoot: !!node.isroot,
                hasChildren: !!(node.children && node.children.length > 0)
            };
        } catch (e) {
            return null;
        }
    };

    MindMapAdapter.prototype.getPath = function (nodeId) {
        var out = [];
        try {
            var jm = this.jm;
            var node = nodeId ? jm.get_node(nodeId) : null;
            while (node && node.parent) {
                var parent = jm.get_node(node.parent);
                if (!parent) break;
                out.unshift(String(parent.topic || ''));
                node = parent;
                if (out.length > 40) break;
            }
        } catch (e) { /* 忽略 */ }
        return out;
    };

    MindMapAdapter.prototype.getSiblings = function (nodeId) {
        var out = [];
        try {
            var jm = this.jm;
            var node = nodeId ? jm.get_node(nodeId) : null;
            if (!node || !node.parent) return out;
            var parent = jm.get_node(node.parent);
            var list = (parent && parent.children) || [];
            for (var i = 0; i < list.length; i++) {
                if (list[i] && list[i].id !== nodeId) out.push(String(list[i].topic || ''));
            }
        } catch (e) { /* 忽略 */ }
        return out;
    };

    MindMapAdapter.prototype.getChildren = function (nodeId) {
        var out = [];
        try {
            var jm = this.jm;
            var node = nodeId ? jm.get_node(nodeId) : null;
            var list = (node && node.children) || [];
            for (var i = 0; i < list.length; i++) out.push(String(list[i].topic || ''));
        } catch (e) { /* 忽略 */ }
        return out;
    };

    MindMapAdapter.prototype.getNote = function (nodeId) {
        try {
            var jm = this.jm;
            var node = nodeId ? jm.get_node(nodeId) : null;
            var note = node && node.data && node.data.note;
            return (typeof note === 'string' && note.trim()) ? note : null;
        } catch (e) {
            return null;
        }
    };

    MindMapAdapter.prototype.getTreeSize = function () {
        try {
            var nodes = this.jm && this.jm.mind && this.jm.mind.nodes;
            return nodes ? Object.keys(nodes).length : 0;
        } catch (e) {
            return 0;
        }
    };

    MindMapAdapter.prototype.isEditable = function () {
        try {
            var jm = this.jm;
            if (!jm) return false;
            if (typeof jm.get_editable === 'function' && !jm.get_editable()) return false;
            return true;
        } catch (e) {
            return false;
        }
    };

    MindMapAdapter.prototype.isEditingNode = function () {
        try { return !!(this.handle && this.handle._customEditTA); } catch (e) { return false; }
    };

    MindMapAdapter.prototype.getEditingTextarea = function () {
        try { return (this.handle && this.handle._customEditTA) || null; } catch (e) { return null; }
    };

    MindMapAdapter.prototype.applyTextCompletion = function (text) {
        try {
            var ta = this.getEditingTextarea();
            if (!ta || typeof ta.value !== 'string') return false;
            var suggestion = String(text || '');
            if (!suggestion) return false;
            var start = typeof ta.selectionStart === 'number' ? ta.selectionStart : ta.value.length;
            var end = typeof ta.selectionEnd === 'number' ? ta.selectionEnd : start;
            ta.value = ta.value.slice(0, start) + suggestion + ta.value.slice(end);
            var pos = start + suggestion.length;
            try { ta.setSelectionRange(pos, pos); } catch (e) { /* 忽略 */ }
            try {
                ta.dispatchEvent(new global.Event('input', { bubbles: true }));
            } catch (e) {
                try { ta.dispatchEvent(new global.InputEvent('input', { bubbles: true })); } catch (e2) { /* 忽略 */ }
            }
            return true;
        } catch (e) {
            return false;
        }
    };

    /**
     * 插入真实子节点（按顺序），随后选中第一个并进入编辑（PRD：接受后进入编辑）。
     * @param {string[]} texts
     */
    MindMapAdapter.prototype.insertChildNodes = function (texts) {
        try {
            var jm = this.jm;
            var handle = this.handle;
            if (!jm || !this.isEditable()) return false;
            var parent = jm.get_selected_node ? jm.get_selected_node() : null;
            if (!parent) return false;
            var list = Array.isArray(texts) ? texts : [];
            var firstId = null;
            for (var i = 0; i < list.length; i++) {
                var topic = String(list[i] == null ? '' : list[i]).trim();
                if (!topic) continue;
                var id = (handle && typeof handle.getID === 'function')
                    ? handle.getID()
                    : ('n' + Date.now().toString(36) + i);
                jm.add_node(parent, id, topic, { heading: 0, color: '' });
                if (!firstId) firstId = id;
            }
            if (!firstId) return false;
            try { if (parent.expanded === false) jm.expand_node(parent); } catch (e) { /* 忽略 */ }
            jm.select_node(firstId);
            var node = jm.get_node(firstId);
            if (node && !this._disposed) {
                // 接受后自动进入编辑（与 PRD 一致）；AI 文本已作为节点标题，Esc 取消不会删除
                var self = this;
                setTimeout(function () {
                    if (self._disposed) return;
                    try { if (jm.begin_edit) jm.begin_edit(node); } catch (e) { /* 忽略 */ }
                }, 50);
            }
            return true;
        } catch (e) {
            return false;
        }
    };

    MindMapAdapter.prototype.dispose = function () {
        if (this._disposed) return;
        this._disposed = true;
        try {
            var jm = this.jm;
            var self = this;
            if (jm) {
                Object.keys(this._saved).forEach(function (name) {
                    try { jm[name] = self._saved[name]; } catch (e) { /* 忽略 */ }
                });
                if (this._selectSaved) {
                    try { jm.select_node = this._selectSaved; } catch (e) { /* 忽略 */ }
                }
                if (this._beginEditSaved) {
                    try { jm.begin_edit = this._beginEditSaved; } catch (e) { /* 忽略 */ }
                }
            }
        } catch (e) { /* 忽略 */ }
        this._saved = {};
        this._selectSaved = null;
        this._beginEditSaved = null;
    };

    global.MdTreeAdapters = global.MdTreeAdapters || {};
    global.MdTreeAdapters.MindMap = MindMapAdapter;
})(typeof window !== 'undefined' ? window : globalThis);
