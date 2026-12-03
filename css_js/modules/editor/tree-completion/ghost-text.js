/**
 * tree-completion/ghost-text.js —— 节点编辑 textarea 的内联灰字（视图层）
 *
 * 方案：镜像层（透明前缀 + 灰色建议后缀 + 透明剩余文本），绝对定位覆盖在
 * textarea 上方；不改变 textarea 与节点尺寸，不引起画布/布局跳动。
 * 失败降级：在 textarea 下方显示候选条（仍可用 Tab 接受）。
 * 不修改模型、不发起请求。
 */
(function (global) {
    'use strict';

    var GHOST_COLOR = 'var(--color-text-tertiary, #8a94a6)';

    function copyTextStyles(fromEl, toEl) {
        var cs = global.getComputedStyle(fromEl);
        var props = [
            'fontFamily', 'fontSize', 'fontWeight', 'fontStyle', 'fontVariant',
            'letterSpacing', 'wordSpacing', 'lineHeight', 'textTransform',
            'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft',
            'textIndent'
        ];
        for (var i = 0; i < props.length; i++) {
            if (cs[props[i]]) toEl.style[props[i]] = cs[props[i]];
        }
    }

    /**
     * @param {HTMLTextAreaElement} textarea
     */
    function TreeGhostText(textarea) {
        this.textarea = textarea;
        this.layer = null;
        this.pill = null;
        this.visible = false;
        this.fallback = false;
        this._patchedParent = null;
        this._onScroll = this._syncScroll.bind(this);
    }

    TreeGhostText.prototype._ensureLayer = function () {
        if (this.layer) return true;
        var parent = this.textarea && this.textarea.parentElement;
        if (!parent) return false;
        try {
            var cs = global.getComputedStyle(parent);
            if (cs.position === 'static') {
                this._patchedParent = { el: parent, prev: parent.style.position };
                parent.style.position = 'relative';
            }
            var layer = global.document.createElement('div');
            layer.className = 'tree-ghost-layer';
            copyTextStyles(this.textarea, layer);
            var tcs = global.getComputedStyle(this.textarea);
            layer.style.position = 'absolute';
            layer.style.left = this.textarea.offsetLeft + 'px';
            layer.style.top = this.textarea.offsetTop + 'px';
            layer.style.width = this.textarea.offsetWidth + 'px';
            layer.style.height = this.textarea.offsetHeight + 'px';
            layer.style.boxSizing = 'border-box';
            layer.style.border = (parseFloat(tcs.borderTopWidth) || 0) + 'px solid transparent';
            layer.style.background = 'transparent';
            layer.style.color = 'transparent';
            layer.style.overflow = 'hidden';
            layer.style.whiteSpace = 'pre-wrap';
            layer.style.wordBreak = 'break-word';
            layer.style.pointerEvents = 'none';
            // 必须高于 jsMind 自定义 textarea（zIndex:1000），否则不透明背景会遮住灰字
            layer.style.zIndex = '1001';
            layer.style.display = 'none';
            parent.appendChild(layer);
            this.layer = layer;
            this.textarea.addEventListener('scroll', this._onScroll, { passive: true });
            return true;
        } catch (e) {
            this.layer = null;
            return false;
        }
    };

    TreeGhostText.prototype._ensurePill = function () {
        if (this.pill) return true;
        var parent = this.textarea && this.textarea.parentElement;
        if (!parent) return false;
        try {
            var pill = global.document.createElement('div');
            pill.className = 'tree-ghost-pill';
            pill.style.display = 'none';
            parent.appendChild(pill);
            this.pill = pill;
            return true;
        } catch (e) {
            return false;
        }
    };

    TreeGhostText.prototype._syncScroll = function () {
        if (!this.layer || !this.textarea) return;
        this.layer.scrollTop = this.textarea.scrollTop;
        this.layer.scrollLeft = this.textarea.scrollLeft;
    };

    /**
     * 显示建议。
     * @param {string} suggestion 建议后缀（不含已输入内容）
     * @param {number} [caret] 光标位置，默认 textarea.selectionStart
     * @returns {boolean} 是否成功展示
     */
    TreeGhostText.prototype.update = function (suggestion, caret) {
        if (!this.textarea || !suggestion) return false;
        var doc = global.document;
        var value = String(this.textarea.value == null ? '' : this.textarea.value);
        var pos = (typeof caret === 'number') ? caret : this.textarea.selectionStart;
        if (typeof pos !== 'number' || pos < 0) pos = value.length;
        if (pos > value.length) pos = value.length;
        var before = value.slice(0, pos);
        var after = value.slice(pos);

        if (!this.fallback && this._ensureLayer()) {
            try {
                var layer = this.layer;
                while (layer.firstChild) layer.removeChild(layer.firstChild);
                var s1 = doc.createElement('span');
                s1.style.color = 'transparent';
                s1.textContent = before;
                var s2 = doc.createElement('span');
                s2.style.color = GHOST_COLOR;
                s2.textContent = suggestion;
                var s3 = doc.createElement('span');
                s3.style.color = 'transparent';
                s3.textContent = after || '\u200b';
                layer.appendChild(s1);
                layer.appendChild(s2);
                layer.appendChild(s3);
                layer.style.display = 'block';
                layer.style.width = this.textarea.offsetWidth + 'px';
                layer.style.height = Math.max(this.textarea.offsetHeight, layer.scrollHeight) + 'px';
                layer.style.left = this.textarea.offsetLeft + 'px';
                layer.style.top = this.textarea.offsetTop + 'px';
                this._syncScroll();
                this.visible = true;
                return true;
            } catch (e) {
                // 落回候选条
                this.fallback = true;
                if (this.layer) this.layer.style.display = 'none';
            }
        }

        if (this._ensurePill()) {
            this.pill.textContent = suggestion + ' · Tab 采纳';
            this.pill.style.display = 'block';
            this.visible = true;
            return true;
        }
        return false;
    };

    TreeGhostText.prototype.clear = function () {
        this.visible = false;
        try {
            if (this.layer) {
                this.layer.style.display = 'none';
                while (this.layer.firstChild) this.layer.removeChild(this.layer.firstChild);
            }
            if (this.pill) {
                this.pill.style.display = 'none';
                this.pill.textContent = '';
            }
        } catch (e) { /* 忽略 */ }
    };

    TreeGhostText.prototype.dispose = function () {
        this.clear();
        try {
            if (this.textarea) this.textarea.removeEventListener('scroll', this._onScroll);
            if (this.layer && this.layer.parentElement) this.layer.parentElement.removeChild(this.layer);
            if (this.pill && this.pill.parentElement) this.pill.parentElement.removeChild(this.pill);
            if (this._patchedParent && this._patchedParent.el) {
                this._patchedParent.el.style.position = this._patchedParent.prev || '';
            }
        } catch (e) { /* 忽略 */ }
        this.layer = null;
        this.pill = null;
        this._patchedParent = null;
    };

    global.MdTreeGhostText = {
        create: function (textarea) { return new TreeGhostText(textarea); },
        TreeGhostText: TreeGhostText
    };
})(typeof window !== 'undefined' ? window : globalThis);
