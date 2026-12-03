/**
 * tree-completion/adapters/outline.js —— 大纲笔记适配器（OPMLHandle）
 *
 * 实现 TreeReadPort / TreeWritePort；不改动 OPMLHandle 既有方法语义：
 *   - 仅包装变更方法维护 treeRevision，detach 时恢复；
 *   - 仅包装 _selectNode 通知选中变化；
 *   - 接受子节点复用 `_addChild(nodeId, { text })`（main.html 仅追加可选参数，默认行为不变）。
 */
(function (global) {
    'use strict';

    var MUTATION_METHODS = [
        '_addChild', '_addSibling', '_insertParent', '_deleteNode', '_duplicateNode',
        '_moveUp', '_moveDown', '_endEdit', '_setNodeColor'
    ];

    /**
     * @param {Object} handle OPMLHandle 实例
     * @param {{ getDocumentId?: () => string, onSelect?: (nodeId: string) => void }} [options]
     */
    function OutlineAdapter(handle, options) {
        this.handle = handle;
        this._options = options || {};
        this._revision = 0;
        this._saved = {};
        this._selectSaved = null;
        this._startEditSaved = null;
        this._baseline = null;
        this._forcedDirty = false;
        this._disposed = false;
        this._wrapMutations();
        this._wrapSelection();
        this._wrapEditingStart();
        this.markSaved();
    }

    OutlineAdapter.prototype._wrapMutations = function () {
        var self = this;
        var handle = this.handle;
        if (!handle) return;
        MUTATION_METHODS.forEach(function (name) {
            if (typeof handle[name] !== 'function' || self._saved[name]) return;
            self._saved[name] = handle[name];
            handle[name] = function () {
                var result = self._saved[name].apply(handle, arguments);
                self._revision++;
                return result;
            };
        });
    };

    OutlineAdapter.prototype._wrapSelection = function () {
        var self = this;
        var handle = this.handle;
        if (!handle || typeof handle._selectNode !== 'function' || this._selectSaved) return;
        this._selectSaved = handle._selectNode;
        handle._selectNode = function (nodeId) {
            var result = self._selectSaved.apply(handle, arguments);
            try {
                if (nodeId && typeof self._options.onSelect === 'function') self._options.onSelect(nodeId);
            } catch (e) { /* 忽略 */ }
            return result;
        };
    };

    /** 包装 _startEdit：编辑态建立后通知控制器（空节点自动续写的入口）。 */
    OutlineAdapter.prototype._wrapEditingStart = function () {
        var self = this;
        var handle = this.handle;
        if (!handle || typeof handle._startEdit !== 'function' || this._startEditSaved) return;
        this._startEditSaved = handle._startEdit;
        handle._startEdit = function () {
            var result = self._startEditSaved.apply(handle, arguments);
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

    OutlineAdapter.prototype.getSurface = function () { return 'outline'; };
    OutlineAdapter.prototype.getDocumentId = function () {
        try { return this._options.getDocumentId ? String(this._options.getDocumentId() || '') : ''; } catch (e) { return ''; }
    };
    OutlineAdapter.prototype.getTreeRevision = function () { return this._revision; };

    /** 当前树内容指纹（规范化 JSON，排除 _parent 循环引用与序列化日期）。 */
    OutlineAdapter.prototype._fingerprint = function () {
        function canon(node) {
            if (!node) return null;
            return {
                h: String(node.head || ''),
                n: String(node.note || ''),
                i: String(node.images || ''),
                li: String(node.local_images || ''),
                c: String(node.color || ''),
                ch: (node.children || []).map(canon)
            };
        }
        try {
            return JSON.stringify(canon(this.handle && this.handle._root));
        } catch (e) {
            return null;
        }
    };

    /** 标记为"已保存/干净"：以当前内容作为基线。 */
    OutlineAdapter.prototype.markSaved = function () {
        this._baseline = this._fingerprint();
        this._forcedDirty = false;
    };

    /** 强制标记有未保存修改（用于从 _viewCache 恢复的场景）。 */
    OutlineAdapter.prototype.markDirty = function () {
        this._forcedDirty = true;
    };

    /** 是否有未保存修改。 */
    OutlineAdapter.prototype.isDirty = function () {
        if (this._forcedDirty) return true;
        var fp = this._fingerprint();
        return fp !== null && this._baseline !== null && fp !== this._baseline;
    };

    OutlineAdapter.prototype._selectedNode = function () {
        try {
            var handle = this.handle;
            if (!handle || !handle._selectedNodeId || typeof handle._findNode !== 'function') return null;
            return handle._findNode(handle._selectedNodeId) || null;
        } catch (e) {
            return null;
        }
    };

    OutlineAdapter.prototype.getSelectedNode = function () {
        var node = this._selectedNode();
        if (!node) return null;
        var path = this.getPath(node.id);
        return {
            id: node.id,
            text: String(node.head || ''),
            depth: path.length,
            isRoot: !node._parent,
            hasChildren: !!(node.children && node.children.length > 0)
        };
    };

    OutlineAdapter.prototype.getPath = function (nodeId) {
        var out = [];
        try {
            var node = nodeId ? this.handle._findNode(nodeId) : null;
            var cur = node && node._parent;
            while (cur) {
                out.unshift(String(cur.head || ''));
                cur = cur._parent;
                if (out.length > 40) break;
            }
        } catch (e) { /* 忽略 */ }
        return out;
    };

    OutlineAdapter.prototype.getSiblings = function (nodeId) {
        var out = [];
        try {
            var node = nodeId ? this.handle._findNode(nodeId) : null;
            var parent = node && node._parent;
            var list = (parent && parent.children) || [];
            for (var i = 0; i < list.length; i++) {
                if (list[i] && list[i].id !== nodeId) out.push(String(list[i].head || ''));
            }
        } catch (e) { /* 忽略 */ }
        return out;
    };

    OutlineAdapter.prototype.getChildren = function (nodeId) {
        var out = [];
        try {
            var node = nodeId ? this.handle._findNode(nodeId) : null;
            var list = (node && node.children) || [];
            for (var i = 0; i < list.length; i++) out.push(String(list[i].head || ''));
        } catch (e) { /* 忽略 */ }
        return out;
    };

    OutlineAdapter.prototype.getNote = function (nodeId) {
        try {
            var node = nodeId ? this.handle._findNode(nodeId) : null;
            var note = node && node.note;
            return (typeof note === 'string' && note.trim()) ? note : null;
        } catch (e) {
            return null;
        }
    };

    OutlineAdapter.prototype.getTreeSize = function () {
        try {
            var root = this.handle && this.handle._root;
            if (!root) return 0;
            var count = 0;
            var walk = function (node) {
                if (!node) return;
                count++;
                var kids = node.children || [];
                for (var i = 0; i < kids.length; i++) walk(kids[i]);
            };
            walk(root);
            return count;
        } catch (e) {
            return 0;
        }
    };

    OutlineAdapter.prototype.isEditable = function () {
        try { return !!(this.handle && !this.handle._readonly); } catch (e) { return false; }
    };

    OutlineAdapter.prototype.isEditingNode = function () {
        try { return !!(this.handle && this.handle._customEditTA); } catch (e) { return false; }
    };

    OutlineAdapter.prototype.getEditingTextarea = function () {
        try { return (this.handle && this.handle._customEditTA) || null; } catch (e) { return null; }
    };

    OutlineAdapter.prototype.applyTextCompletion = function (text) {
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
     * 插入一个真实子节点（接受当前高亮候选），随后由 `_addChild` 选中并进入编辑。
     * @param {string[]} texts
     */
    OutlineAdapter.prototype.insertChildNodes = function (texts) {
        try {
            var handle = this.handle;
            if (!handle || !this.isEditable()) return false;
            var node = this._selectedNode();
            if (!node) return false;
            var text = '';
            if (Array.isArray(texts)) {
                for (var i = 0; i < texts.length; i++) {
                    var t = String(texts[i] == null ? '' : texts[i]).trim();
                    if (t) { text = t; break; }
                }
            }
            if (!text) return false;
            var newId = (typeof handle._newId === 'function')
                ? handle._newId()
                : ('opml_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 8));
            var child = {
                id: newId, head: text, note: '', images: '', local_images: '', color: '',
                children: [], _parent: node
            };
            node.children.push(child);
            this._revision++;
            // 直接改模型后整体重绘：避免 _addChild 的异步局部渲染与幽灵行/折叠图标互相干扰
            var self = this;
            Promise.resolve(handle._rebuildDOM()).then(function () {
                if (self._disposed) return;
                try { handle._selectNode(child.id); } catch (e) { /* 忽略 */ }
                setTimeout(function () {
                    if (self._disposed) return;
                    try { handle._startEdit(child.id); } catch (e) { /* 忽略 */ }
                }, 40);
            }).catch(function (e) {
                console.warn('大纲插入子节点后重绘失败:', e);
            });
            return true;
        } catch (e) {
            return false;
        }
    };

    OutlineAdapter.prototype.dispose = function () {
        if (this._disposed) return;
        this._disposed = true;
        try {
            var handle = this.handle;
            var self = this;
            if (handle) {
                Object.keys(this._saved).forEach(function (name) {
                    try { handle[name] = self._saved[name]; } catch (e) { /* 忽略 */ }
                });
                if (this._selectSaved) {
                    try { handle._selectNode = this._selectSaved; } catch (e) { /* 忽略 */ }
                }
                if (this._startEditSaved) {
                    try { handle._startEdit = this._startEditSaved; } catch (e) { /* 忽略 */ }
                }
            }
        } catch (e) { /* 忽略 */ }
        this._saved = {};
        this._selectSaved = null;
        this._startEditSaved = null;
    };

    global.MdTreeAdapters = global.MdTreeAdapters || {};
    global.MdTreeAdapters.Outline = OutlineAdapter;
})(typeof window !== 'undefined' ? window : globalThis);
