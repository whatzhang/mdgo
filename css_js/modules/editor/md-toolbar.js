/**
 * md-toolbar.js —— Markdown 编辑器格式工具栏（第二行，位于 editor-header 下方）
 *
 * 对外：window.MdToolbar.mount(editor, { slotEl, notify?, floatbar? }) -> { dispose() }
 *
 * 设计：
 *   - 纯文本变换函数独立（MdToolbar._pure），可脱离 DOM 单测；
 *   - UI 在 mount 时构建：分组按钮 + 下拉菜单（document.body 上的 fixed 浮层）+ 对话框；
 *   - 所有编辑统一走 Monaco executeEdits + pushUndoStop，一次 Ctrl+Z 可撤销；
 *   - 光标状态同步（rAF 节流）驱动按钮高亮与段落样式标签；
 *   - 轻量选区浮动条（可关）复用同一套命令。
 */
(function (global) {
    'use strict';

    /* ========================================================================
     * 图标（Lucide 风格线性 SVG）
     * ======================================================================== */
    var ICONS = {
        undo: '<path d="M9 14 4 9l5-5"/><path d="M4 9h10a6 6 0 0 1 0 12h-3"/>',
        redo: '<path d="m15 14 5-5-5-5"/><path d="M20 9H10a6 6 0 0 0 0 12h3"/>',
        bold: '<path d="M6 5h7a3.5 3.5 0 0 1 0 7H6z"/><path d="M6 12h8a3.5 3.5 0 0 1 0 7H6z"/>',
        italic: '<line x1="19" y1="4" x2="10" y2="4"/><line x1="14" y1="20" x2="5" y2="20"/><line x1="15" y1="4" x2="9" y2="20"/>',
        underline: '<path d="M6 4v6a6 6 0 0 0 12 0V4"/><line x1="4" y1="20" x2="20" y2="20"/>',
        strike: '<path d="M16 4H9a3 3 0 0 0-2.83 4"/><path d="M14 12a4 4 0 0 1 0 8H6"/><line x1="4" y1="12" x2="20" y2="12"/>',
        highlight: '<path d="m9 11-6 6v3h9l3-3"/><path d="m22 12-4.6 4.6a2 2 0 0 1-2.8 0l-5.2-5.2a2 2 0 0 1 0-2.8L14 4"/>',
        code: '<polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/>',
        quote: '<path d="M3 21c3 0 7-1 7-8V5c0-1.25-.756-2.017-2-2H4c-1.25 0-2 .75-2 1.972V11c0 1.25.75 2 2 2 1 0 1 0 1 1v1c0 1-1 2-2 2s-1 .008-1 1.031V20c0 1 0 1 1 1z"/><path d="M15 21c3 0 7-1 7-8V5c0-1.25-.757-2.017-2-2h-4c-1.25 0-2 .75-2 1.972V11c0 1.25.75 2 2 2h.75c0 2.25.25 4-2.75 4v3c0 1 0 1 1 1z"/>',
        list: '<line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><line x1="3" y1="6" x2="3.01" y2="6"/><line x1="3" y1="12" x2="3.01" y2="12"/><line x1="3" y1="18" x2="3.01" y2="18"/>',
        ol: '<line x1="10" y1="6" x2="21" y2="6"/><line x1="10" y1="12" x2="21" y2="12"/><line x1="10" y1="18" x2="21" y2="18"/><path d="M4 6h1v4"/><path d="M4 10h2"/><path d="M6 18H4c0-1 2-2 2-3s-1-1.5-2-1"/>',
        task: '<rect x="3" y="5" width="6" height="6" rx="1"/><path d="m3 17 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/>',
        indent: '<polyline points="3 8 7 12 3 16"/><line x1="21" y1="12" x2="7" y2="12"/><line x1="21" y1="6" x2="11" y2="6"/><line x1="21" y1="18" x2="11" y2="18"/>',
        outdent: '<polyline points="7 8 3 12 7 16"/><line x1="21" y1="12" x2="7" y2="12"/><line x1="21" y1="6" x2="11" y2="6"/><line x1="21" y1="18" x2="11" y2="18"/>',
        link: '<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>',
        image: '<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>',
        table: '<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M3 9h18"/><path d="M3 15h18"/><path d="M9 3v18"/><path d="M15 3v18"/>',
        codeBlock: '<rect x="2" y="4" width="20" height="16" rx="2"/><path d="m8 10-2 2 2 2"/><path d="m16 10 2 2-2 2"/>',
        callout: '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>',
        more: '<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>',
        brush: '<path d="M4 20h4L19 9l-4-4L4 16v4z"/><path d="m13.5 6.5 4 4"/>',
        eraser: '<path d="m7 21-4.3-4.3c-1-1-1-2.5 0-3.4l9.6-9.6c1-1 2.5-1 3.4 0l5.6 5.6c1 1 1 2.5 0 3.4L13 21"/><path d="M22 21H7"/><path d="m5 11 9 9"/>',
        search: '<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>',
        wrap: '<line x1="3" y1="6" x2="21" y2="6"/><path d="M3 12h15a3 3 0 1 1 0 6h-4"/><polyline points="16 16 14 18 16 20"/><line x1="3" y1="18" x2="10" y2="18"/>',
        fullscreen: '<path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/>',
        help: '<circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><line x1="12" y1="17" x2="12.01" y2="17"/>',
        chevron: '<polyline points="6 9 12 15 18 9"/>',
        palette: '<circle cx="13.5" cy="6.5" r=".5"/><circle cx="17.5" cy="10.5" r=".5"/><circle cx="8.5" cy="7.5" r=".5"/><circle cx="6.5" cy="12.5" r=".5"/><path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z"/>'
    };

    function iconSvg(name) {
        return '<svg class="md-tb-ico" viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + (ICONS[name] || '') + '</svg>';
    }

    /* ========================================================================
     * 纯文本变换（可单测）—— MdToolbar._pure
     * ======================================================================== */

    function applyHeading(lines, level) {
        var re = /^( {0,3})(#{1,6})([ \t]+)/;
        var cur = lines.map(function (l) { var m = re.exec(l); return m ? m[2].length : 0; });
        var allSame = cur.length > 0 && cur.every(function (h) { return h === level; });
        return lines.map(function (l) {
            var stripped = l.replace(re, '$1');
            if (level === 0 || allSame) return stripped;
            return '########'.slice(0, level) + ' ' + stripped;
        });
    }

    function lineListKind(line) {
        if (/^\s*[-*+]\s+\[[ xX]\]\s+/.test(line)) return 'task';
        if (/^\s*[-*+]\s+/.test(line)) return 'ul';
        if (/^\s*\d+[.)]\s+/.test(line)) return 'ol';
        return null;
    }

    function applyList(lines, kind) {
        var nonEmpty = lines.filter(function (l) { return l.trim() !== ''; });
        var allKind = nonEmpty.length > 0 && nonEmpty.every(function (l) { return lineListKind(l) === kind; });
        var out = [];
        var n = 0;
        for (var i = 0; i < lines.length; i++) {
            var line = lines[i];
            if (line.trim() === '' && lines.length > 1) { out.push(line); continue; }
            var indent = (/^\s*/.exec(line) || [''])[0];
            var body = line.slice(indent.length);
            body = body.replace(/^(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?/, '');
            if (allKind) { out.push(indent + body); continue; }
            n++;
            if (kind === 'ul') out.push(indent + '- ' + body);
            else if (kind === 'ol') out.push(indent + n + '. ' + body);
            else out.push(indent + '- [ ] ' + body);
        }
        return out;
    }

    function applyQuote(lines) {
        var nonEmpty = lines.filter(function (l) { return l.trim() !== ''; });
        var quoted = nonEmpty.length > 0 && nonEmpty.every(function (l) { return /^\s{0,3}>\s?/.test(l); });
        return lines.map(function (l) {
            if (l.trim() === '') return l;
            if (quoted) return l.replace(/^(\s{0,3})>\s?/, '$1');
            return '> ' + l;
        });
    }

    function applyIndent(lines, delta) {
        return lines.map(function (l) {
            if (delta > 0) return '  ' + l;
            return l.replace(/^( {1,2}| {1}\t|\t)/, '');
        });
    }

    function buildTable(rows, cols) {
        rows = Math.max(1, Math.min(20, parseInt(rows, 10) || 3));
        cols = Math.max(1, Math.min(12, parseInt(cols, 10) || 3));
        var arr = function (n, fn) { var a = []; for (var i = 0; i < n; i++) a.push(fn(i)); return a; };
        var head = '| ' + arr(cols, function (i) { return '列 ' + (i + 1); }).join(' | ') + ' |';
        var sep = '| ' + arr(cols, function () { return '---'; }).join(' | ') + ' |';
        var body = arr(rows, function () { return '| ' + arr(cols, function () { return '   '; }).join(' | ') + ' |'; });
        return [head, sep].concat(body).join('\n');
    }

    /* ========================================================================
     * 工具栏 UI 模板
     * ======================================================================== */

    function escAttr(s) {
        return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    }

    function btnSvg(cmd, iconName, title) {
        return '<button type="button" class="md-tb-btn" data-cmd="' + cmd + '" title="' + escAttr(title) + '" aria-label="' + escAttr(title) + '">' + iconSvg(iconName) + '</button>';
    }

    function btnGlyph(cmd, glyph, title) {
        return '<button type="button" class="md-tb-btn" data-cmd="' + cmd + '" title="' + escAttr(title) + '" aria-label="' + escAttr(title) + '"><span class="md-tb-glyph">' + glyph + '</span></button>';
    }

    function ddBtn(kind, inner, title) {
        return '<button type="button" class="md-tb-btn md-tb-dd" data-dd="' + kind + '" title="' + escAttr(title) + '" aria-label="' + escAttr(title) + '" aria-haspopup="menu" aria-expanded="false">' + inner + iconSvg('chevron') + '</button>';
    }

    function buildTemplate() {
        return ''
            + '<div class="md-tb-group">'
            + btnSvg('help', 'help', '快捷键与用法')
            + btnSvg('undo', 'undo', '撤销（Ctrl+Z）')
            + btnSvg('redo', 'redo', '重做（Ctrl+Y）')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + ddBtn('style', '<span class="md-tb-dd-text" data-style-label>正文</span>', '段落样式：正文 / 标题 1–6')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + btnSvg('bold', 'bold', '加粗  **文本**')
            + btnSvg('italic', 'italic', '斜体  *文本*')
            + btnSvg('underline', 'underline', '下划线  <u>文本</u>')
            + btnSvg('strike', 'strike', '删除线  ~~文本~~')
            + btnSvg('highlight', 'highlight', '高亮  ==文本==')
            + btnSvg('code', 'code', '行内代码  `文本`')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + ddBtn('color', '<span class="md-tb-dd-text md-tb-swatch" data-color-preview>A</span>', '文字颜色')
            + ddBtn('bg', '<span class="md-tb-dd-text md-tb-swatch md-tb-swatch-bg" data-bg-preview>A</span>', '背景色')
            + ddBtn('size', '<span class="md-tb-dd-text" style="font-weight:600">A</span>', '字号')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + btnSvg('quote', 'quote', '引用  > 文本')
            + btnSvg('ul', 'list', '无序列表  - 文本')
            + btnSvg('ol', 'ol', '有序列表  1. 文本')
            + btnSvg('task', 'task', '任务列表  - [ ] 文本')
            + btnSvg('indent', 'indent', '增加缩进')
            + btnSvg('outdent', 'outdent', '减少缩进')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + ddBtn('link', iconSvg('link'), '链接 / 双链')
            + ddBtn('image', iconSvg('image'), '插入图片（上传 / 图片链接）')
            + btnSvg('table', 'table', '插入表格')
            + ddBtn('codeblock', iconSvg('codeBlock'), '插入代码块（选择语言）')
            + ddBtn('math', '<span class="md-tb-glyph">∑</span>', '插入数学公式（行内 / 块）')
            + ddBtn('callout', iconSvg('callout'), '插入提示框 Callout')
            + ddBtn('more', iconSvg('more'), '更多：分割线 / 脚注 / 日期 / 表情 / 注释 / 标签 / 上下标 / 对齐')
            + '</div>'
            + '<span class="md-tb-sep"></span>'
            + '<div class="md-tb-group">'
            + btnSvg('formatPainter', 'brush', '格式刷：先选中带格式的文字，再选中目标文字')
            + btnSvg('clearFormat', 'eraser', '清除格式')
            + btnSvg('find', 'search', '查找 / 替换（Ctrl+F）')
            + btnSvg('wordWrap', 'wrap', '自动换行 开/关')
            + btnSvg('fullscreen', 'fullscreen', '全屏专注（Esc 退出）')
            + '</div>';
    }

    /* ========================================================================
     * 颜色 / 表情数据
     * ======================================================================== */

    var TEXT_COLORS = [
        ['#e5484d', '红'], ['#f76b15', '橙'], ['#d97706', '琥珀'], ['#eab308', '黄'],
        ['#65a30d', '青柠'], ['#16a34a', '绿'], ['#0d9488', '青'], ['#0891b2', '蓝绿'],
        ['#0284c7', '天蓝'], ['#165bfa', '蓝'], ['#6366f1', '靛'], ['#8b5cf6', '紫'],
        ['#c026d3', '洋红'], ['#db2777', '粉'], ['#6b7280', '灰'], ['#111827', '黑']
    ];
    var BG_COLORS = [
        ['#fde2e1', '浅红'], ['#ffedd5', '浅橙'], ['#fef3c7', '浅黄'], ['#ecfccb', '浅青柠'],
        ['#dcfce7', '浅绿'], ['#ccfbf1', '浅青'], ['#e0f2fe', '浅天蓝'], ['#dbeafe', '浅蓝'],
        ['#e0e7ff', '浅靛'], ['#ede9fe', '浅紫'], ['#fae8ff', '浅洋红'], ['#fce7f3', '浅粉']
    ];
    var EMOJIS = ['😀', '😁', '😂', '😊', '😍', '🤔', '👍', '👎', '👏', '🙏', '🎉', '🔥', '💡', '✅', '❌', '⚠️', '⭐', '❤️', '📌', '📝', '🚀', '✨', '🐛', '🔧', '📚', '📅', '⏰', '🎯', '💰', '🔗', '📣', '🙂'];
    var CALLOUT_TYPES = [
        ['note', '笔记 NOTE'], ['info', '信息 INFO'], ['tip', '提示 TIP'], ['warning', '警告 WARNING'],
        ['danger', '危险 DANGER'], ['error', '错误 ERROR'], ['success', '成功 SUCCESS'],
        ['question', '问题 QUESTION'], ['abstract', '摘要 ABSTRACT'], ['quote', '引用 QUOTE']
    ];
    var CODE_LANGS = [
        ['plaintext', '纯文本'], ['javascript', 'JavaScript'], ['typescript', 'TypeScript'], ['python', 'Python'],
        ['bash', 'Bash'], ['json', 'JSON'], ['html', 'HTML'], ['css', 'CSS'], ['sql', 'SQL'],
        ['yaml', 'YAML'], ['markdown', 'Markdown'], ['cpp', 'C++'], ['java', 'Java'], ['go', 'Go'], ['rust', 'Rust']
    ];
    var FONT_SIZES = [12, 14, 16, 18, 20, 24, 28];
    var ALIGNS = [['left', '左对齐'], ['center', '居中'], ['right', '右对齐'], ['justify', '两端对齐']];

    /* ========================================================================
     * mount
     * ======================================================================== */

    function mount(editor, opts) {
        opts = opts || {};
        var slotEl = opts.slotEl;
        if (!slotEl || !editor) return null;

        var disposed = false;
        var disposables = [];
        var activeMenu = null;       // { el, cleanup }
        var activeDialog = null;
        var floatbarEl = null;
        var floatbarTimer = 0;
        var painter = null;          // { wraps: [{before, after}], srcRange }
        var escListener = null;
        var root = null;

        function notify(text, type, duration) {
            try {
                if (typeof opts.notify === 'function') opts.notify(text, type, duration);
                else if (typeof global.showNotification === 'function') global.showNotification(text, type, duration);
            } catch (e) { }
        }

        function focusEditor() {
            try { editor.focus(); } catch (e) { }
        }

        /** 触发 Monaco 内置 action（优先 getAction，回退 editor.trigger） */
        function runEditorAction(id) {
            try {
                var act = typeof editor.getAction === 'function' ? editor.getAction(id) : null;
                if (act && typeof act.run === 'function') { act.run(); return; }
            } catch (e) { }
            try { editor.trigger('mdgo-toolbar', id, null); } catch (e2) { }
        }

        /* ------------------------------- 低层编辑原语 ------------------------------- */

        function replaceRange(range, text) {
            editor.pushUndoStop();
            editor.executeEdits('mdgo-toolbar', [{ range: range, text: text, forceMoveMarkers: true }]);
            editor.pushUndoStop();
        }

        function getSel() {
            try { return editor.getSelection(); } catch (e) { return null; }
        }

        function selectOffsets(startOff, endOff) {
            var model = editor.getModel();
            if (!model) return;
            var s = model.getPositionAt(startOff);
            var e = model.getPositionAt(endOff);
            editor.setSelection(new global.monaco.Selection(s.lineNumber, s.column, e.lineNumber, e.column));
        }

        /* ------------------------------- 行内标记 ------------------------------- */

        function toggleInline(before, after) {
            after = after || before;
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            if (sel.isEmpty()) {
                var pos = sel.getStartPosition();
                var ins = before + after;
                editor.pushUndoStop();
                editor.executeEdits('mdgo-toolbar', [{ range: sel, text: ins, forceMoveMarkers: true }]);
                editor.pushUndoStop();
                editor.setPosition({ lineNumber: pos.lineNumber, column: pos.column + before.length });
                focusEditor();
                return;
            }
            var text = model.getValueInRange(sel);
            var startOff = model.getOffsetAt(sel.getStartPosition());
            var endOff = model.getOffsetAt(sel.getEndPosition());
            if (before === '`') { toggleInlineCode(); return; }
            // 1) 选区自身包裹 → 去包裹
            if (text.length >= before.length + after.length &&
                text.slice(0, before.length) === before &&
                text.slice(text.length - after.length) === after) {
                var inner = text.slice(before.length, text.length - after.length);
                replaceRange(sel, inner);
                selectOffsets(startOff, startOff + inner.length);
                focusEditor();
                return;
            }
            // 2) 选区外侧紧邻包裹 → 去包裹
            var full = model.getValue();
            var pre = full.slice(Math.max(0, startOff - before.length), startOff);
            var post = full.slice(endOff, endOff + after.length);
            if (pre === before && post === after) {
                var sPos = model.getPositionAt(startOff - before.length);
                var ePos = model.getPositionAt(endOff + after.length);
                var outerRange = new global.monaco.Range(sPos.lineNumber, sPos.column, ePos.lineNumber, ePos.column);
                replaceRange(outerRange, text);
                selectOffsets(startOff - before.length, startOff - before.length + text.length);
                focusEditor();
                return;
            }
            // 3) 包裹
            replaceRange(sel, before + text + after);
            selectOffsets(startOff + before.length, startOff + before.length + text.length);
            focusEditor();
        }

        /** 行内代码：按内容最长反引号串选定界符；支持选区自身/上下文去包裹 */
        function toggleInlineCode() {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            if (sel.isEmpty()) {
                var pos = sel.getStartPosition();
                editor.pushUndoStop();
                editor.executeEdits('mdgo-toolbar', [{ range: sel, text: '``', forceMoveMarkers: true }]);
                editor.pushUndoStop();
                editor.setPosition({ lineNumber: pos.lineNumber, column: pos.column + 1 });
                focusEditor();
                return;
            }
            var full = model.getValue();
            var so = model.getOffsetAt(sel.getStartPosition());
            var eo = model.getOffsetAt(sel.getEndPosition());
            var text = full.slice(so, eo);
            // 1) 选区自身被反引号包裹
            var m = /^(`+)([\s\S]*?)\1$/.exec(text);
            if (m) {
                var inner = m[2];
                if (m[1].length > 1) inner = inner.replace(/^ /, '').replace(/ $/, '');
                replaceRange(sel, inner);
                selectOffsets(so, so + inner.length);
                focusEditor();
                return;
            }
            // 2) 选区外侧紧邻同长度反引号 → 去包裹
            var nBefore = 0;
            while (so - nBefore - 1 >= 0 && full.charAt(so - nBefore - 1) === '`') nBefore++;
            var nAfter = 0;
            while (eo + nAfter < full.length && full.charAt(eo + nAfter) === '`') nAfter++;
            if (nBefore > 0 && nBefore === nAfter) {
                var s2 = model.getPositionAt(so - nBefore);
                var e2 = model.getPositionAt(eo + nAfter);
                var outerRange = new global.monaco.Range(s2.lineNumber, s2.column, e2.lineNumber, e2.column);
                replaceRange(outerRange, text);
                selectOffsets(so - nBefore, so - nBefore + text.length);
                focusEditor();
                return;
            }
            // 3) 包裹：定界符长度 = 内容最长反引号串 + 1
            var run = 1, bt = /`+/g, mm;
            while ((mm = bt.exec(text)) !== null) {
                if (mm[0].length >= run) run = mm[0].length + 1;
            }
            var fence = '`'.repeat(run);
            var pad = run > 1 ? ' ' : '';
            var out = fence + pad + text + pad + fence;
            replaceRange(sel, out);
            selectOffsets(so + fence.length + pad.length, so + fence.length + pad.length + text.length);
            focusEditor();
        }

        /** 包裹 HTML 标签 / span 样式（不做上下文判断，简单可预期） */
        function wrapMarkup(open, close) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            if (sel.isEmpty()) {
                var pos = sel.getStartPosition();
                editor.pushUndoStop();
                editor.executeEdits('mdgo-toolbar', [{ range: sel, text: open + close, forceMoveMarkers: true }]);
                editor.pushUndoStop();
                editor.setPosition({ lineNumber: pos.lineNumber, column: pos.column + open.length });
                focusEditor();
                return;
            }
            var text = model.getValueInRange(sel);
            var startOff = model.getOffsetAt(sel.getStartPosition());
            // 若选区恰好已带同款包裹（或同前缀 span） → 去掉
            if (text.length >= open.length + close.length && text.slice(0, open.length) === open && text.slice(text.length - close.length) === close) {
                var inner = text.slice(open.length, text.length - close.length);
                replaceRange(sel, inner);
                selectOffsets(startOff, startOff + inner.length);
                focusEditor();
                return;
            }
            replaceRange(sel, open + text + close);
            selectOffsets(startOff + open.length, startOff + open.length + text.length);
            focusEditor();
        }

        function applySpanStyle(prop, value) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            if (sel.isEmpty()) {
                if (!value) return;
                var pos = sel.getStartPosition();
                var openEmpty = '<span style="' + prop + ':' + value + '">';
                editor.pushUndoStop();
                editor.executeEdits('mdgo-toolbar', [{ range: sel, text: openEmpty + '</span>', forceMoveMarkers: true }]);
                editor.pushUndoStop();
                editor.setPosition({ lineNumber: pos.lineNumber, column: pos.column + openEmpty.length });
                focusEditor();
                return;
            }
            var full = model.getValue();
            var so = model.getOffsetAt(sel.getStartPosition());
            var eo = model.getOffsetAt(sel.getEndPosition());
            var t = full.slice(so, eo);
            // 选区处于某个 span 内部（如刚上色后选中的是内容）→ 扩展到整个 span
            if (full.slice(eo).startsWith('</span>')) {
                var lastOpen = full.lastIndexOf('<span', so);
                if (lastOpen >= 0 && lastOpen < so && full.slice(lastOpen, so).indexOf('</span>') === -1 &&
                    /^<span\s+style="[^"]*"\s*>$/i.test(full.slice(lastOpen, so))) {
                    so = lastOpen;
                    eo = eo + '</span>'.length;
                    t = full.slice(so, eo);
                    var pA = model.getPositionAt(so), pB = model.getPositionAt(eo);
                    sel = new global.monaco.Range(pA.lineNumber, pA.column, pB.lineNumber, pB.column);
                }
            }
            // 选区恰好是一个 span：改属性 / 清除（避免嵌套后旧样式盖住新样式）
            var m = /^<span\s+style="([^"]*)"[^>]*>([\s\S]*?)<\/span>$/i.exec(t);
            if (m) {
                var inner = m[2];
                if (!value) {
                    replaceRange(sel, inner);
                    selectOffsets(so, so + inner.length);
                    focusEditor();
                    return;
                }
                var parts = String(m[1]).split(';').map(function (s) { return s.trim(); }).filter(function (s) { return s; })
                    .filter(function (p) { return p.split(':')[0].trim().toLowerCase() !== prop.toLowerCase(); });
                parts.push(prop + ':' + value);
                var out = '<span style="' + parts.join(';') + '">' + inner + '</span>';
                replaceRange(sel, out);
                selectOffsets(so + out.length - inner.length - '</span>'.length, so + out.length - '</span>'.length);
                focusEditor();
                return;
            }
            if (!value) {
                // 清除：选区中包含 span → 去标签
                var stripped = t.replace(/<span\s+style="[^"]*"[^>]*>([\s\S]*?)<\/span>/gi, '$1');
                if (stripped !== t) {
                    replaceRange(sel, stripped);
                    selectOffsets(so, so + stripped.length);
                    focusEditor();
                }
                return;
            }
            var open = '<span style="' + prop + ':' + value + '">';
            replaceRange(sel, open + t + '</span>');
            selectOffsets(so + open.length, so + open.length + t.length);
            focusEditor();
        }

        /* ------------------------------- 块级变换 ------------------------------- */

        function applyLineTransform(transformFn) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var startLine = sel.startLineNumber;
            var endLine = sel.endLineNumber;
            var lines = [];
            for (var ln = startLine; ln <= endLine; ln++) lines.push(model.getLineContent(ln));
            var next = transformFn(lines);
            var text = next.join('\n');
            var range = new global.monaco.Range(startLine, 1, endLine, model.getLineMaxColumn(endLine));
            replaceRange(range, text);
            var multi = startLine !== endLine || !sel.isEmpty();
            if (multi) {
                var endLineNew = startLine + next.length - 1;
                var endCol = next[next.length - 1].length + 1;
                editor.setSelection(new global.monaco.Selection(startLine, 1, endLineNew, endCol));
            } else {
                var delta = next[0].length - lines[0].length;
                var col = Math.max(1, Math.min(next[0].length + 1, sel.startColumn + delta));
                editor.setPosition({ lineNumber: startLine, column: col });
            }
            focusEditor();
        }

        /** 在光标处插入块文本（自动保证前后换行；返回插入文本在文档中的起始 offset） */
        function insertBlockText(text, opts) {
            opts = opts || {};
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return -1;
            var line = model.getLineContent(sel.startLineNumber);
            var atLineStart = sel.startColumn === 1;
            var needsPrefix = line.trim() !== '' && !atLineStart ? '\n\n' : (atLineStart && sel.startLineNumber > 1 && model.getLineContent(sel.startLineNumber - 1).trim() !== '' ? '\n' : '');
            var payload = needsPrefix + text;
            var startOff = model.getOffsetAt(sel.getStartPosition());
            replaceRange(sel, payload);
            var textStartOff = startOff + needsPrefix.length;
            // 默认光标停在插入文本末尾（去掉末尾空行）
            var cursorRel = (opts.cursorOffset != null) ? opts.cursorOffset : text.replace(/\n+$/, '').length;
            var pos = model.getPositionAt(textStartOff + Math.max(0, Math.min(cursorRel, text.length)));
            editor.setPosition(pos);
            focusEditor();
            return textStartOff;
        }

        function insertCodeBlock(lang) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var body = model.getValueInRange(sel);
            var startOff = model.getOffsetAt(sel.getStartPosition());
            var needNl = body && !/\n$/.test(body);
            var text = '```' + (lang || '') + '\n' + body + (needNl ? '\n' : '') + '```\n';
            replaceRange(sel, text);
            var off = startOff + ('```' + (lang || '') + '\n').length + body.length + (needNl ? 1 : 0);
            editor.setPosition(model.getPositionAt(off));
            focusEditor();
        }

        function insertMathBlock() {
            insertBlockText('$$\n\n$$\n', { cursorOffset: 3 });
        }

        function insertCallout(type) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var body = model.getValueInRange(sel);
            var startOff = model.getOffsetAt(sel.getStartPosition());
            var lines = body ? body.split('\n') : [''];
            var content = lines.map(function (l) { return '> ' + l; }).join('\n');
            var text = '> [!' + String(type).toUpperCase() + ']\n' + content + '\n';
            replaceRange(sel, text);
            var cursorOff = startOff + ('> [!' + String(type).toUpperCase() + ']\n').length + 2;
            editor.setPosition(model.getPositionAt(cursorOff));
            focusEditor();
        }

        function insertHr() {
            insertBlockText('---\n', { cursorOffset: 4 });
        }

        function insertFootnote() {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var doc = model.getValue();
            var re = /\[\^(\d+)\]/g, m, max = 0;
            while ((m = re.exec(doc)) !== null) {
                var n = parseInt(m[1], 10) || 0;
                if (n > max) max = n;
            }
            var id = max + 1;
            var startOff = model.getOffsetAt(sel.getStartPosition());
            var marker = '[^' + id + ']';
            replaceRange(sel, marker);
            // 文末追加定义
            var doc2 = model.getValue();
            var tail = '';
            if (doc2.length && !/\n$/.test(doc2)) tail += '\n';
            if (doc2.length && !/(^|\n)([ \t]*\n)$/.test(doc2)) tail += '\n';
            var defText = tail + '[^' + id + ']: ';
            var endPos = model.getPositionAt(model.getValueLength ? model.getValueLength() : doc2.length);
            var endRange = new global.monaco.Range(endPos.lineNumber, endPos.column, endPos.lineNumber, endPos.column);
            editor.pushUndoStop();
            editor.executeEdits('mdgo-toolbar', [{ range: endRange, text: defText, forceMoveMarkers: true }]);
            editor.pushUndoStop();
            var totalLen = (model.getValueLength ? model.getValueLength() : model.getValue().length);
            editor.setPosition(model.getPositionAt(totalLen));
            focusEditor();
        }

        function insertDate(withTime) {
            var d = new Date();
            var pad = function (x) { return (x < 10 ? '0' : '') + x; };
            var s = d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate());
            if (withTime) s += ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes());
            var sel = getSel();
            if (!sel) return;
            replaceRange(sel, s);
            focusEditor();
        }

        function insertEmoji(emoji) {
            var sel = getSel();
            if (!sel) return;
            replaceRange(sel, emoji);
            focusEditor();
        }

        function insertTag(tag) {
            var t = String(tag || '').trim().replace(/^#+/, '').replace(/[\s#]+/g, '-');
            if (!t) return;
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var line = model.getLineContent(sel.startLineNumber);
            var before = line.charAt(sel.startColumn - 2);
            var prefix = (sel.startColumn > 1 && before && !/\s/.test(before)) ? ' ' : '';
            replaceRange(sel, prefix + '#' + t + ' ');
            focusEditor();
        }

        function insertAlign(kind) {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var text = model.getValueInRange(sel);
            var isEmpty = sel.isEmpty();
            if (isEmpty) {
                var ln = sel.startLineNumber;
                text = model.getLineContent(ln);
                sel = new global.monaco.Selection(ln, 1, ln, model.getLineMaxColumn(ln));
            }
            var m = /^<p\s+align="(left|center|right|justify)">([\s\S]*?)<\/p>\s*$/i.exec(text);
            var out;
            if (m && m[1].toLowerCase() === kind) out = m[2]; // toggle off
            else if (m) out = '<p align="' + kind + '">' + m[2] + '</p>';
            else out = '<p align="' + kind + '">' + text + '</p>';
            var startOff = model.getOffsetAt(sel.getStartPosition());
            replaceRange(sel, out);
            selectOffsets(startOff, startOff + out.length);
            focusEditor();
        }

        function removeLinks() {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var range = sel;
            var text = model.getValueInRange(sel);
            if (!text) {
                var ln = sel.startLineNumber;
                range = new global.monaco.Range(ln, 1, ln, model.getLineMaxColumn(ln));
                text = model.getLineContent(ln);
            }
            var out = text
                .replace(/\[([^\]]*)\]\([^)\s]*(?:\s+"[^"]*")?\)/g, '$1')
                .replace(/\[\[[^\]|]+\|([^\]]+)\]\]/g, '$1')
                .replace(/\[\[([^\]]+)\]\]/g, '$1');
            if (out !== text) {
                var so = model.getOffsetAt(range.getStartPosition());
                replaceRange(range, out);
                selectOffsets(so, so + out.length);
                focusEditor();
            } else {
                notify('选区（或当前行）没有可移除的链接', 'info', 2000);
            }
        }

        /* ------------------------------- 对话框 ------------------------------- */

        function closeDialog() {
            if (!activeDialog) return;
            try { activeDialog.cleanup(); } catch (e) { }
            activeDialog = null;
        }

        /**
         * @param title string
         * @param fields [{key,label,type:'text'|'number'|'select',value?,options?:[{value,label}],placeholder?,min?,max?}]
         * @param onSubmit function(values)
         */
        function openDialog(title, fields, onSubmit) {
            closeDialog();
            closeMenu();
            var overlay = document.createElement('div');
            overlay.className = 'md-tb-dialog-overlay';
            var box = document.createElement('div');
            box.className = 'md-tb-dialog';
            box.setAttribute('role', 'dialog');
            box.setAttribute('aria-label', title);
            var h = document.createElement('div');
            h.className = 'md-tb-dialog-title';
            h.textContent = title;
            box.appendChild(h);
            var body = document.createElement('div');
            body.className = 'md-tb-dialog-body';
            var inputs = {};
            fields.forEach(function (f, idx) {
                var row = document.createElement('label');
                row.className = 'md-tb-dialog-row';
                var lab = document.createElement('span');
                lab.className = 'md-tb-dialog-label';
                lab.textContent = f.label;
                row.appendChild(lab);
                var inp;
                if (f.type === 'select') {
                    inp = document.createElement('select');
                    inp.className = 'md-tb-dialog-input';
                    (f.options || []).forEach(function (o) {
                        var op = document.createElement('option');
                        op.value = o.value; op.textContent = o.label;
                        inp.appendChild(op);
                    });
                    if (f.value != null) inp.value = f.value;
                } else {
                    inp = document.createElement('input');
                    inp.className = 'md-tb-dialog-input';
                    inp.type = f.type === 'number' ? 'number' : 'text';
                    if (f.type === 'number') {
                        if (f.min != null) inp.min = f.min;
                        if (f.max != null) inp.max = f.max;
                    }
                    if (f.value != null) inp.value = f.value;
                    if (f.placeholder) inp.placeholder = f.placeholder;
                }
                row.appendChild(inp);
                body.appendChild(row);
                inputs[f.key] = { el: inp, field: f };
                if (idx === 0) setTimeout(function () { try { inp.focus(); if (inp.select) inp.select(); } catch (e) { } }, 0);
            });
            box.appendChild(body);
            var foot = document.createElement('div');
            foot.className = 'md-tb-dialog-buttons';
            var cancel = document.createElement('button');
            cancel.type = 'button'; cancel.className = 'btn btn-sm'; cancel.textContent = '取消';
            var ok = document.createElement('button');
            ok.type = 'button'; ok.className = 'btn btn-sm btn-primary'; ok.textContent = '确定';
            foot.appendChild(cancel); foot.appendChild(ok);
            box.appendChild(foot);
            overlay.appendChild(box);
            document.body.appendChild(overlay);

            function collect() {
                var v = {};
                fields.forEach(function (f) {
                    var it = inputs[f.key];
                    if (!it) return;
                    var val = it.el.value;
                    if (f.type === 'number') val = parseInt(val, 10);
                    v[f.key] = val;
                });
                return v;
            }
            function cleanup() {
                try { overlay.remove(); } catch (e) { }
                try { document.removeEventListener('keydown', onKey, true); } catch (e) { }
            }
            function onKey(e) {
                if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); cleanup(); activeDialog = null; focusEditor(); }
                else if (e.key === 'Enter' && (e.target && e.target.tagName === 'INPUT')) {
                    e.preventDefault(); e.stopPropagation();
                    var v = collect(); cleanup(); activeDialog = null; onSubmit(v);
                }
            }
            document.addEventListener('keydown', onKey, true);
            overlay.addEventListener('mousedown', function (e) {
                if (e.target === overlay) { cleanup(); activeDialog = null; focusEditor(); }
            });
            cancel.addEventListener('click', function () { cleanup(); activeDialog = null; focusEditor(); });
            ok.addEventListener('click', function () {
                var v = collect(); cleanup(); activeDialog = null; onSubmit(v);
            });
            activeDialog = { cleanup: cleanup, el: overlay };
        }

        /* ------------------------------- 菜单 ------------------------------- */

        function closeMenu() {
            if (!activeMenu) return;
            try { activeMenu.cleanup(); } catch (e) { }
            activeMenu = null;
        }

        function buildMenuItem(item) {
            var b = document.createElement('button');
            b.type = 'button';
            b.className = 'md-tb-mi';
            b.setAttribute('role', 'menuitem');
            if (item.hint) {
                var h = document.createElement('span');
                h.className = 'md-tb-mi-hint';
                h.textContent = item.hint;
                b.appendChild(h);
            }
            var sp = document.createElement('span');
            sp.className = 'md-tb-mi-label';
            sp.textContent = item.label;
            b.appendChild(sp);
            if (item.checked) { b.classList.add('is-checked'); }
            if (item.cmd) b.setAttribute('data-mc', item.cmd + (item.arg != null ? ':' + item.arg : ''));
            return b;
        }

        function showMenuEl(anchor, el, onPick) {
            closeMenu();
            document.body.appendChild(el);
            var r = anchor.getBoundingClientRect();
            var mw = el.offsetWidth, mh = el.offsetHeight;
            var left = Math.min(Math.max(4, r.left), Math.max(4, window.innerWidth - mw - 4));
            var top = r.bottom + 4;
            if (top + mh > window.innerHeight - 4) top = Math.max(4, r.top - mh - 4);
            el.style.left = left + 'px';
            el.style.top = top + 'px';
            anchor.setAttribute('aria-expanded', 'true');

            function onDocDown(e) {
                if (!el.contains(e.target) && e.target !== anchor && !anchor.contains(e.target)) {
                    closeMenu();
                }
            }
            function onKey(e) {
                if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeMenu(); focusEditor(); }
            }
            function onScroll() { closeMenu(); }
            function onResize() { closeMenu(); }
            setTimeout(function () {
                document.addEventListener('mousedown', onDocDown, true);
                document.addEventListener('keydown', onKey, true);
                window.addEventListener('scroll', onScroll, true);
                window.addEventListener('resize', onResize);
            }, 0);

            el.addEventListener('click', function (e) {
                var tgt = e.target;
                if (tgt && tgt.tagName === 'INPUT') return; // 自定义颜色输入：等 change 再执行
                var b = tgt && tgt.closest ? tgt.closest('[data-mc]') : null;
                if (!b) return;
                var mc = b.getAttribute('data-mc');
                var idx = mc.indexOf(':');
                var name = idx >= 0 ? mc.slice(0, idx) : mc;
                var arg = idx >= 0 ? mc.slice(idx + 1) : undefined;
                closeMenu();
                executeCmd(name, arg);
            });

            // 自定义颜色：<input type=color> 选色完成（change）后应用
            el.addEventListener('change', function (e) {
                var tgt = e.target;
                if (!tgt || tgt.tagName !== 'INPUT' || tgt.type !== 'color') return;
                var mc = tgt.getAttribute('data-mc') || '';
                var idx = mc.indexOf(':');
                var name = idx >= 0 ? mc.slice(0, idx) : mc;
                var val = tgt.value || '';
                closeMenu();
                if (name) executeCmd(name, val);
            });

            activeMenu = {
                el: el,
                cleanup: function () {
                    try { document.removeEventListener('mousedown', onDocDown, true); } catch (e) { }
                    try { document.removeEventListener('keydown', onKey, true); } catch (e) { }
                    try { window.removeEventListener('scroll', onScroll, true); } catch (e) { }
                    try { window.removeEventListener('resize', onResize); } catch (e) { }
                    try { anchor.setAttribute('aria-expanded', 'false'); } catch (e) { }
                    try { el.remove(); } catch (e) { }
                }
            };
        }

        function openItemsMenu(anchor, items) {
            var el = document.createElement('div');
            el.className = 'md-tb-menu';
            el.setAttribute('role', 'menu');
            items.forEach(function (item) {
                if (item.type === 'sep') {
                    var sp = document.createElement('div');
                    sp.className = 'md-tb-menu-sep';
                    el.appendChild(sp);
                } else {
                    el.appendChild(buildMenuItem(item));
                }
            });
            showMenuEl(anchor, el);
        }

        function openPaletteMenu(anchor, kind) {
            var colors = kind === 'bg' ? BG_COLORS : TEXT_COLORS;
            var el = document.createElement('div');
            el.className = 'md-tb-menu md-tb-palette-menu';
            el.setAttribute('role', 'menu');
            var grid = document.createElement('div');
            grid.className = 'md-tb-palette';
            colors.forEach(function (c) {
                var b = document.createElement('button');
                b.type = 'button';
                b.className = 'md-tb-color-cell';
                b.title = c[1];
                b.setAttribute('data-mc', (kind === 'bg' ? 'bgcolor' : 'color') + ':' + c[0]);
                if (kind === 'bg') {
                    b.style.background = c[0];
                } else {
                    b.style.color = c[0];
                    b.textContent = 'A';
                }
                grid.appendChild(b);
            });
            el.appendChild(grid);
            var row = document.createElement('div');
            row.className = 'md-tb-palette-row';
            var custom = document.createElement('input');
            custom.type = 'color';
            custom.className = 'md-tb-color-input';
            custom.title = '自定义颜色';
            custom.value = kind === 'bg' ? '#fef3c7' : '#165bfa';
            custom.setAttribute('data-mc', (kind === 'bg' ? 'bgcolor' : 'color') + ':' + (kind === 'bg' ? '#fef3c7' : '#165bfa'));
            row.appendChild(custom);
            var lab = document.createElement('span');
            lab.className = 'md-tb-palette-custom-label';
            lab.textContent = '自定义';
            row.appendChild(lab);
            var clearBtn = document.createElement('button');
            clearBtn.type = 'button';
            clearBtn.className = 'md-tb-mi md-tb-mi-inline';
            clearBtn.textContent = '清除';
            clearBtn.setAttribute('data-mc', (kind === 'bg' ? 'bgcolor' : 'color') + ':');
            row.appendChild(clearBtn);
            el.appendChild(row);
            custom.addEventListener('input', function () {
                custom.setAttribute('data-mc', (kind === 'bg' ? 'bgcolor' : 'color') + ':' + custom.value);
                var pv = root ? root.querySelector(kind === 'bg' ? '[data-bg-preview]' : '[data-color-preview]') : null;
                if (pv) { if (kind === 'bg') pv.style.background = custom.value; else pv.style.color = custom.value; }
            });
            showMenuEl(anchor, el);
        }

        function openEmojiMenu(anchor) {
            var el = document.createElement('div');
            el.className = 'md-tb-menu md-tb-emoji-menu';
            el.setAttribute('role', 'menu');
            var grid = document.createElement('div');
            grid.className = 'md-tb-emoji-grid';
            EMOJIS.forEach(function (em) {
                var b = document.createElement('button');
                b.type = 'button';
                b.className = 'md-tb-emoji';
                b.textContent = em;
                b.setAttribute('data-mc', 'emoji:' + em);
                grid.appendChild(b);
            });
            el.appendChild(grid);
            showMenuEl(anchor, el);
        }

        function openDropdown(kind, anchor) {
            switch (kind) {
                case 'style': {
                    var cur = (computeState() || {}).headingLevel || 0;
                    var items = [{ label: '正文', cmd: 'heading', arg: '0', checked: cur === 0 }];
                    for (var i = 1; i <= 6; i++) {
                        items.push({
                            label: '标题 ' + i, cmd: 'heading', arg: String(i),
                            hint: '########'.slice(0, i), checked: cur === i
                        });
                    }
                    openItemsMenu(anchor, items);
                    break;
                }
                case 'color': openPaletteMenu(anchor, 'color'); break;
                case 'bg': openPaletteMenu(anchor, 'bg'); break;
                case 'size': {
                    var it = [{ label: '默认字号', cmd: 'fontsize', arg: '' }];
                    FONT_SIZES.forEach(function (s) { it.push({ label: s + ' px', cmd: 'fontsize', arg: s + 'px' }); });
                    openItemsMenu(anchor, it);
                    break;
                }
                case 'link':
                    openItemsMenu(anchor, [
                        { label: '插入链接…', cmd: 'link' },
                        { label: '插入双链 [[…]]…', cmd: 'wikilink' },
                        { type: 'sep' },
                        { label: '移除链接', cmd: 'unlink' }
                    ]);
                    break;
                case 'image':
                    openItemsMenu(anchor, [
                        { label: '上传图片…（Ctrl+V 可粘贴、可拖拽）', cmd: 'imageUpload' },
                        { label: '图片链接…（插入 ![](url)）', cmd: 'imageUrl' }
                    ]);
                    break;
                case 'codeblock':
                    openItemsMenu(anchor, CODE_LANGS.map(function (c) {
                        return { label: c[1], hint: c[0], cmd: 'codeblock', arg: c[0] };
                    }));
                    break;
                case 'math':
                    openItemsMenu(anchor, [
                        { label: '行内公式  $…$', cmd: 'mathInline' },
                        { label: '块公式  $$…$$', cmd: 'mathBlock' }
                    ]);
                    break;
                case 'callout':
                    openItemsMenu(anchor, CALLOUT_TYPES.map(function (c) {
                        return { label: c[1], cmd: 'callout', arg: c[0] };
                    }));
                    break;
                case 'more':
                    openItemsMenu(anchor, [
                        { label: '分割线  ---', cmd: 'hr' },
                        { label: '脚注（自动编号）', cmd: 'footnote' },
                        { label: '日期  YYYY-MM-DD', cmd: 'date' },
                        { label: '日期时间  YYYY-MM-DD HH:mm', cmd: 'datetime' },
                        { type: 'sep' },
                        { label: '表情…', cmd: 'emojiMenu' },
                        { label: '注释  %%…%%', cmd: 'comment' },
                        { label: '标签  #tag…', cmd: 'tag' },
                        { type: 'sep' },
                        { label: '上标  <sup>…</sup>', cmd: 'sup' },
                        { label: '下标  <sub>…</sub>', cmd: 'sub' },
                        { type: 'sep' }
                    ].concat(ALIGNS.map(function (a) { return { label: a[1] + '  <p align="' + a[0] + '">', cmd: 'align', arg: a[0] }; })));
                    break;
                default:
                    break;
            }
        }

        /* ------------------------------- 命令执行 ------------------------------- */

        function computeState() {
            var model;
            try { model = editor.getModel(); } catch (e) { return null; }
            if (!model) return null;
            var sel = getSel();
            if (!sel) return null;
            var line = '';
            try { line = model.getLineContent(sel.startLineNumber) || ''; } catch (e) { return null; }
            var col = Math.max(0, (sel.startColumn || 1) - 1);
            var text = sel.isEmpty() ? '' : model.getValueInRange(sel);
            var hm = /^ {0,3}(#{1,6})[ \t]+/.exec(line);
            var headingLevel = hm ? hm[1].length : 0;
            var task = /^\s*[-*+]\s+\[[ xX]\]\s+/.test(line);
            var ul = !task && /^\s*[-*+]\s+/.test(line);
            var ol = /^\s*\d+[.)]\s+/.test(line);
            var quote = /^\s{0,3}>\s?/.test(line);

            function inMarker(marker) {
                if (sel.isEmpty()) {
                    var head = line.slice(0, col);
                    if (marker === '*') {
                        var stripped = head.replace(/\*\*/g, '');
                        var c = 0, i = 0;
                        while ((i = stripped.indexOf('*', i)) !== -1) { c++; i++; }
                        return c % 2 === 1;
                    }
                    var n = 0, j = 0;
                    while ((j = head.indexOf(marker, j)) !== -1) { n++; j += marker.length; }
                    return n % 2 === 1;
                }
                if (marker === '*') {
                    return text.length > 2 && text.charAt(0) === '*' && text.charAt(text.length - 1) === '*' &&
                        text.slice(0, 2) !== '**' && text.slice(-2) !== '**';
                }
                return text.length >= marker.length * 2 &&
                    text.slice(0, marker.length) === marker &&
                    text.slice(text.length - marker.length) === marker;
            }

            return {
                headingLevel: headingLevel, quote: quote, task: task, ul: ul, ol: ol,
                bold: inMarker('**'), italic: inMarker('*'), strike: inMarker('~~'),
                highlight: inMarker('=='), code: inMarker('`')
            };
        }

        function updateState() {
            if (disposed || !root) return;
            var st = computeState();
            if (!st) return;
            var map = {
                bold: st.bold, italic: st.italic, strike: st.strike,
                highlight: st.highlight, code: st.code,
                quote: st.quote, ul: st.ul, ol: st.ol, task: st.task
            };
            for (var k in map) {
                if (!Object.prototype.hasOwnProperty.call(map, k)) continue;
                var b = root.querySelector('[data-cmd="' + k + '"]');
                if (b) {
                    if (map[k]) b.classList.add('is-active'); else b.classList.remove('is-active');
                    try { b.setAttribute('aria-pressed', map[k] ? 'true' : 'false'); } catch (e) { }
                }
            }
            var label = root.querySelector('[data-style-label]');
            if (label) label.textContent = st.headingLevel ? ('H' + st.headingLevel) : '正文';
        }

        function executeCmd(name, arg) {
            if (disposed) return;
            var sel = getSel();
            switch (name) {
                case 'undo':
                    runEditorAction('undo');
                    focusEditor();
                    break;
                case 'redo':
                    runEditorAction('redo');
                    focusEditor();
                    break;
                case 'heading':
                    applyLineTransform(function (lines) { return applyHeading(lines, parseInt(arg, 10) || 0); });
                    break;
                case 'bold': toggleInline('**', '**'); break;
                case 'italic': toggleInline('*', '*'); break;
                case 'underline': toggleInline('<u>', '</u>'); break;
                case 'strike': toggleInline('~~', '~~'); break;
                case 'highlight': toggleInline('==', '=='); break;
                case 'code': toggleInline('`', '`'); break;
                case 'sup': toggleInline('<sup>', '</sup>'); break;
                case 'sub': toggleInline('<sub>', '</sub>'); break;
                case 'color': applySpanStyle('color', arg || ''); break;
                case 'bgcolor': applySpanStyle('background-color', arg || ''); break;
                case 'fontsize': applySpanStyle('font-size', arg || ''); break;
                case 'quote':
                    applyLineTransform(applyQuote);
                    break;
                case 'ul': applyLineTransform(function (ls) { return applyList(ls, 'ul'); }); break;
                case 'ol': applyLineTransform(function (ls) { return applyList(ls, 'ol'); }); break;
                case 'task': applyLineTransform(function (ls) { return applyList(ls, 'task'); }); break;
                case 'indent': applyLineTransform(function (ls) { return applyIndent(ls, 1); }); break;
                case 'outdent': applyLineTransform(function (ls) { return applyIndent(ls, -1); }); break;
                case 'line': break;
                case 'table': {
                    var curSel = sel;
                    var curModel = editor.getModel();
                    var selText = curSel && curModel ? curModel.getValueInRange(curSel) : '';
                    var preRows = selText && /\n/.test(selText) ? selText.split('\n').length : 3;
                    openDialog('插入表格', [
                        { key: 'cols', label: '列数', type: 'number', value: 3, min: 1, max: 12 },
                        { key: 'rows', label: '数据行数', type: 'number', value: Math.min(20, Math.max(1, preRows)), min: 1, max: 20 }
                    ], function (v) {
                        var text = buildTable(v.rows, v.cols);
                        insertBlockText(text + '\n', { cursorOffset: text.length });
                    });
                    break;
                }
                case 'codeblock': insertCodeBlock(arg || ''); break;
                case 'mathInline': toggleInline('$', '$'); break;
                case 'mathBlock': insertMathBlock(); break;
                case 'callout': insertCallout(arg || 'note'); break;
                case 'hr': insertHr(); break;
                case 'footnote': insertFootnote(); break;
                case 'date': insertDate(false); break;
                case 'datetime': insertDate(true); break;
                case 'emoji': insertEmoji(arg || ''); break;
                case 'emojiMenu': {
                    var anchor = root ? root.querySelector('[data-dd="more"]') : null;
                    if (anchor) openEmojiMenu(anchor);
                    break;
                }
                case 'comment': toggleInline('%%', '%%'); break;
                case 'tag': {
                    openDialog('插入标签', [{ key: 'tag', label: '标签名', type: 'text', placeholder: '例如：项目/计划' }], function (v) {
                        insertTag(v.tag);
                    });
                    break;
                }
                case 'align': insertAlign(arg || 'center'); break;
                case 'link': {
                    var prefill = '';
                    var m = editor.getModel();
                    if (sel && m && !sel.isEmpty()) prefill = m.getValueInRange(sel).replace(/\s+/g, ' ').slice(0, 200);
                    openDialog('插入链接', [
                        { key: 'text', label: '链接文本', type: 'text', value: prefill, placeholder: '显示文字（留空则用 URL）' },
                        { key: 'url', label: '链接地址', type: 'text', placeholder: 'https://… 或相对路径' }
                    ], function (v) {
                        var url = String(v.url || '').trim();
                        if (!url) return;
                        var txt = String(v.text || '').trim() || url;
                        var s = getSel();
                        if (!s) return;
                        replaceRange(s, '[' + txt + '](' + url + ')');
                        focusEditor();
                    });
                    break;
                }
                case 'wikilink': {
                    var prefill2 = '';
                    var m2 = editor.getModel();
                    if (sel && m2 && !sel.isEmpty()) prefill2 = m2.getValueInRange(sel).replace(/\s+/g, ' ').slice(0, 200);
                    openDialog('插入双链', [
                        { key: 'target', label: '链接目标', type: 'text', placeholder: '笔记名或路径' },
                        { key: 'alias', label: '显示别名（可选）', type: 'text', value: prefill2, placeholder: '留空则显示目标名' }
                    ], function (v) {
                        var target = String(v.target || '').trim();
                        if (!target) return;
                        var alias = String(v.alias || '').trim();
                        var s = getSel();
                        if (!s) return;
                        replaceRange(s, '[[' + target + (alias ? '|' + alias : '') + ']]');
                        focusEditor();
                    });
                    break;
                }
                case 'unlink': removeLinks(); break;
                case 'imageUpload':
                    if (editor.__mdImageInsert && typeof editor.__mdImageInsert.pick === 'function') editor.__mdImageInsert.pick();
                    else notify('图片插入模块未加载', 'error', 2000);
                    break;
                case 'imageUrl': {
                    openDialog('插入图片链接', [
                        { key: 'alt', label: '图片说明（alt）', type: 'text', value: '图片' },
                        { key: 'url', label: '图片地址', type: 'text', placeholder: 'https://… 或相对路径' }
                    ], function (v) {
                        var url = String(v.url || '').trim();
                        if (!url) return;
                        var alt = String(v.alt || '').trim() || '图片';
                        var s = getSel();
                        if (!s) return;
                        replaceRange(s, '![' + alt + '](' + url + ')');
                        focusEditor();
                    });
                    break;
                }
                case 'formatPainter': onFormatPainterClick(); break;
                case 'clearFormat': clearFormat(); break;
                case 'find':
                    try {
                        var act = typeof editor.getAction === 'function' ? editor.getAction('actions.find') : null;
                        if (act && typeof act.run === 'function') act.run();
                        else editor.trigger('mdgo-toolbar', 'actions.find', null);
                    } catch (e) { }
                    break;
                case 'wordWrap': toggleWordWrap(); break;
                case 'fullscreen': toggleFullscreen(); break;
                case 'help': openHelp(); break;
                default: break;
            }
            scheduleState();
        }

        /* ------------------------------- 特殊命令 ------------------------------- */

        function clearFormat() {
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel) return;
            var full = model.getValue();
            var so, eo, text;
            if (sel.isEmpty()) {
                var ln = sel.startLineNumber;
                so = model.getOffsetAt({ lineNumber: ln, column: 1 });
                eo = model.getOffsetAt({ lineNumber: ln, column: model.getLineMaxColumn(ln) });
                text = full.slice(so, eo);
            } else {
                so = model.getOffsetAt(sel.getStartPosition());
                eo = model.getOffsetAt(sel.getEndPosition());
                text = full.slice(so, eo);
                // 选区处于行内标记内部 → 扩展到标记外侧，一次清除
                var pairs = [['**', '**'], ['~~', '~~'], ['==', '=='], ['`', '`'], ['<u>', '</u>'], ['<sup>', '</sup>'], ['<sub>', '</sub>'], ['*', '*']];
                for (var pi = 0; pi < pairs.length; pi++) {
                    var a = pairs[pi][0], b = pairs[pi][1];
                    if (so - a.length < 0) continue;
                    if (full.slice(so - a.length, so) !== a || full.slice(eo, eo + b.length) !== b) continue;
                    if (a === '*' && (full.charAt(so - 2) === '*' || full.charAt(eo + 1) === '*')) continue;
                    so -= a.length;
                    eo += b.length;
                    text = full.slice(so, eo);
                    break;
                }
                // 选区处于 <span style> 内部 → 扩展到整个 span
                if (full.slice(eo).startsWith('</span>')) {
                    var lastOpen = full.lastIndexOf('<span', so);
                    if (lastOpen >= 0 && lastOpen < so && full.slice(lastOpen, so).indexOf('</span>') === -1 &&
                        /^<span\s+style="[^"]*"\s*>$/i.test(full.slice(lastOpen, so))) {
                        so = lastOpen;
                        eo = eo + '</span>'.length;
                        text = full.slice(so, eo);
                    }
                }
            }
            var out = text
                .replace(/\*\*([^*\n]+)\*\*/g, '$1')
                .replace(/~~([^~\n]+)~~/g, '$1')
                .replace(/==([^=\n]+)==/g, '$1')
                .replace(/`([^`\n]+)`/g, '$1')
                .replace(/<\/?(u|sup|sub|mark|b|i|strong|em)>/gi, '')
                .replace(/<span\s+style="[^"]*"[^>]*>([\s\S]*?)<\/span>/gi, '$1')
                .replace(/(^|[^*])\*([^*\n]+)\*(?!\*)/g, '$1$2')
                .replace(/^ {0,3}#{1,6}[ \t]+/gm, '')
                .replace(/^\s{0,3}>\s?/gm, '')
                .replace(/^(\s*)[-*+]\s+(\[[ xX]\]\s+)?/gm, '$1')
                .replace(/^(\s*)\d+[.)]\s+/gm, '$1');
            if (out !== text) {
                var p1 = model.getPositionAt(so), p2 = model.getPositionAt(eo);
                var range = new global.monaco.Range(p1.lineNumber, p1.column, p2.lineNumber, p2.column);
                replaceRange(range, out);
                selectOffsets(so, so + out.length);
                focusEditor();
            }
        }

        function onFormatPainterClick() {
            var sel = getSel();
            if (!sel) return;
            if (painter) { // 取消（再点一次）
                painter = null;
                updatePainterButton();
                notify('已取消格式刷', 'info', 1500);
                return;
            }
            if (sel.isEmpty()) {
                notify('请先选中一段带格式的文字，再点格式刷', 'info', 2200);
                return;
            }
            var st = computeState();
            var wraps = [];
            if (st) {
                if (st.bold) wraps.push(['**', '**']);
                if (st.italic) wraps.push(['*', '*']);
                if (st.strike) wraps.push(['~~', '~~']);
                if (st.highlight) wraps.push(['==', '==']);
                if (st.code) wraps.push(['`', '`']);
            }
            painter = { wraps: wraps, srcText: editor.getModel().getValueInRange(sel) };
            updatePainterButton();
            notify('格式刷已开启：请选中目标文本', 'info', 1800);
        }

        function updatePainterButton() {
            if (!root) return;
            var b = root.querySelector('[data-cmd="formatPainter"]');
            if (b) { if (painter) b.classList.add('is-active'); else b.classList.remove('is-active'); }
        }

        function applyPainterToSelection() {
            if (!painter) return;
            var model = editor.getModel();
            var sel = getSel();
            if (!model || !sel || sel.isEmpty()) return;
            var text = model.getValueInRange(sel);
            if (text === painter.srcText) return; // 还是原选区
            var wraps = painter.wraps || [];
            painter = null;
            updatePainterButton();
            if (!wraps.length) { notify('已应用格式刷（无行内格式）', 'info', 1500); return; }
            // 依次包裹
            var cur = text;
            var startOff = model.getOffsetAt(sel.getStartPosition());
            for (var i = 0; i < wraps.length; i++) {
                cur = wraps[i][0] + cur + wraps[i][1];
            }
            replaceRange(sel, cur);
            selectOffsets(startOff + wraps[0][0].length, startOff + cur.length - wraps[wraps.length - 1][1].length);
            focusEditor();
            notify('已应用格式刷', 'success', 1500);
        }

        function toggleWordWrap() {
            var cur = null;
            try {
                if (typeof editor.getRawOptions === 'function') {
                    var raw = editor.getRawOptions();
                    if (raw) cur = raw.wordWrap;
                }
                if (!cur && global.monaco && global.monaco.editor && global.monaco.editor.EditorOption) {
                    cur = editor.getOption(global.monaco.editor.EditorOption.wordWrap);
                }
            } catch (e) { }
            var isOn = (cur === 'on' || cur === true);
            try {
                editor.updateOptions({ wordWrap: isOn ? 'off' : 'on' });
            } catch (e) { }
            var b = root ? root.querySelector('[data-cmd="wordWrap"]') : null;
            if (b) { if (!isOn) b.classList.add('is-active'); else b.classList.remove('is-active'); }
            notify(isOn ? '自动换行：关' : '自动换行：开', 'info', 1500);
        }

        function toggleFullscreen(forceOff) {
            var container = slotEl.closest ? slotEl.closest('.editor-container') : null;
            if (!container) return;
            var on = forceOff ? false : !container.classList.contains('md-tb-fullscreen');
            if (on) container.classList.add('md-tb-fullscreen');
            else container.classList.remove('md-tb-fullscreen');
            var b = root ? root.querySelector('[data-cmd="fullscreen"]') : null;
            if (b) { if (on) b.classList.add('is-active'); else b.classList.remove('is-active'); }
            if (on && !escListener) {
                escListener = function (e) {
                    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); toggleFullscreen(true); }
                };
                document.addEventListener('keydown', escListener, true);
            } else if (!on && escListener) {
                document.removeEventListener('keydown', escListener, true);
                escListener = null;
            }
            // 让 Monaco 重新测量
            setTimeout(function () { try { editor.layout(); } catch (e) { } }, 30);
            window.dispatchEvent(new Event('resize'));
            focusEditor();
        }

        function openHelp() {
            closeDialog();
            closeMenu();
            var overlay = document.createElement('div');
            overlay.className = 'md-tb-dialog-overlay';
            var box = document.createElement('div');
            box.className = 'md-tb-dialog md-tb-help';
            box.setAttribute('role', 'dialog');
            box.setAttribute('aria-label', '快捷键与用法');
            var sections = [
                {
                    title: '编辑与导航',
                    items: [
                        { desc: '保存当前文档', keys: ['Ctrl/Cmd + S'] },
                        { desc: '完成当前块编辑（即时编辑）', keys: ['Esc', 'Ctrl + Enter'] },
                        { desc: '撤销 / 重做', keys: ['Ctrl/Cmd + Z', 'Ctrl/Cmd + Y'] },
                        { desc: '上一块 / 下一块（即时编辑，光标在首行 / 末行）', keys: ['↑', '↓'] },
                        { desc: '查找 / 替换（当前块）', keys: ['Ctrl + F'] }
                    ]
                },
                {
                    title: '格式（先选中文字，再点工具栏按钮）',
                    items: [
                        { desc: '段落样式：正文 / 标题 1–6', keys: ['段落 ▾'] },
                        { desc: '加粗 · 斜体 · 删除线', keys: ['B', 'I', 'S'] },
                        { desc: '下划线 · 高亮 · 行内代码', keys: ['U', '==', '</>'] },
                        { desc: '文字颜色 · 背景色 · 字号', keys: ['A ▾', '底色 ▾', '字号'] },
                        { desc: '清除格式', keys: ['橡皮擦'] },
                        { desc: '格式刷：先选带格式文字 → 点格式刷 → 再选目标文字', keys: ['🖌'] }
                    ]
                },
                {
                    title: '结构',
                    items: [
                        { desc: '引用 · 无序列表 · 有序列表 · 任务列表', keys: ['❝', '•', '1.', '☑'] },
                        { desc: '缩进 / 反缩进（对选区多行生效）', keys: ['⇥', '⇤'] },
                        { desc: '上标 · 下标 · 左 / 中 / 右 / 两端对齐', keys: ['更多 ▾'] }
                    ]
                },
                {
                    title: '插入',
                    items: [
                        { desc: '链接 · 双链 · 移除链接', keys: ['🔗 ▾'] },
                        { desc: '图片：按钮上传 · 图片链接', keys: ['图片 ▾'] },
                        { desc: '粘贴截图 / 拖入图片文件', keys: ['Ctrl + V', '拖拽'] },
                        { desc: '表格（列数 / 数据行数）· 分割线', keys: ['表格', '更多 ▾'] },
                        { desc: '代码块（选语言）· 数学公式（行内 / 块）', keys: ['代码块 ▾', '∑ ▾'] },
                        { desc: '提示框 Callout（10 种类型）· 脚注 · 日期时间 · 表情 · 注释 · 标签', keys: ['💬 ▾', '更多 ▾'] }
                    ]
                },
                {
                    title: '视图与效率',
                    items: [
                        { desc: '全屏专注：再点一次或按 Esc 退出', keys: ['⛶'] },
                        { desc: '自动换行 开 / 关', keys: ['换行'] },
                        { desc: '选区浮动工具条：选中文字后自动出现', keys: ['加粗 / 斜体 / 链接 / 清除'] },
                        { desc: '即时编辑：点击任意段落原地编辑，Esc 完成；底部「＋ 添加段落」新建段落', keys: ['即时编辑'] },
                        { desc: '即时编辑：点击任务复选框直接切换 [ ] / [x]', keys: ['☑'] }
                    ]
                }
            ];

            var html = '<button type="button" class="md-tb-help-x" aria-label="关闭">×</button>'
                + '<div class="md-tb-help-title">快捷键与用法</div>'
                + '<div class="md-tb-help-scroll">';
            for (var si = 0; si < sections.length; si++) {
                var sec = sections[si];
                html += '<div class="md-tb-help-section"><h3>' + escAttr(sec.title) + '</h3>';
                for (var ii = 0; ii < sec.items.length; ii++) {
                    var it = sec.items[ii];
                    var keysHtml = '';
                    for (var ki = 0; ki < it.keys.length; ki++) {
                        if (ki) keysHtml += '<span class="md-tb-help-or">/</span>';
                        keysHtml += '<kbd>' + escAttr(it.keys[ki]) + '</kbd>';
                    }
                    html += '<div class="md-tb-help-item"><span class="md-tb-help-desc">' + escAttr(it.desc)
                        + '</span><span class="md-tb-help-keys">' + keysHtml + '</span></div>';
                }
                html += '</div>';
            }
            html += '</div>';
            box.innerHTML = html;
            overlay.appendChild(box);
            document.body.appendChild(overlay);
            function cleanup() {
                try { overlay.remove(); } catch (e) { }
                try { document.removeEventListener('keydown', onKey, true); } catch (e) { }
                activeDialog = null;
            }
            function onKey(e) {
                if (e.key === 'Escape' || e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); cleanup(); focusEditor(); }
            }
            document.addEventListener('keydown', onKey, true);
            overlay.addEventListener('mousedown', function (e) { if (e.target === overlay) { cleanup(); focusEditor(); } });
            var xBtn = box.querySelector('.md-tb-help-x');
            if (xBtn) xBtn.addEventListener('click', function () { cleanup(); focusEditor(); });
            activeDialog = { cleanup: cleanup, el: overlay };
        }

        /* ------------------------------- 浮动选区条 ------------------------------- */

        function ensureFloatbar() {
            if (floatbarEl || opts.floatbar === false) return floatbarEl;
            floatbarEl = document.createElement('div');
            floatbarEl.className = 'md-tb-floatbar';
            floatbarEl.setAttribute('role', 'toolbar');
            floatbarEl.setAttribute('aria-label', '选中文本快捷格式');
            floatbarEl.innerHTML = ''
                + '<button type="button" class="md-tb-fb-btn" data-cmd="bold" title="加粗">B</button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="italic" title="斜体"><i>I</i></button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="underline" title="下划线"><u>U</u></button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="strike" title="删除线"><s>S</s></button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="highlight" title="高亮">==</button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="code" title="行内代码">&lt;/&gt;</button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="link" title="插入链接">🔗</button>'
                + '<button type="button" class="md-tb-fb-btn" data-cmd="clearFormat" title="清除格式">🧹</button>';
            floatbarEl.addEventListener('mousedown', function (e) { e.preventDefault(); }); // 保持编辑器选区
            floatbarEl.addEventListener('click', function (e) {
                var b = e.target.closest ? e.target.closest('button') : null;
                if (!b) return;
                e.preventDefault();
                var cmd = b.getAttribute('data-cmd');
                hideFloatbar();
                executeCmd(cmd);
            });
            document.body.appendChild(floatbarEl);
            disposables.push(function () { try { floatbarEl.remove(); } catch (e) { } });
            return floatbarEl;
        }

        function hideFloatbar() {
            if (floatbarEl) floatbarEl.classList.remove('is-visible');
        }

        function updateFloatbar() {
            if (disposed || opts.floatbar === false) return;
            var sel = getSel();
            if (!sel || sel.isEmpty()) { hideFloatbar(); return; }
            try { if (typeof editor.hasTextFocus === 'function' && !editor.hasTextFocus()) { hideFloatbar(); return; } } catch (e) { }
            var model = editor.getModel();
            if (!model) { hideFloatbar(); return; }
            // 不遮挡：避免选中整篇大文档时浮动条乱飞
            try {
                if (sel.startLineNumber === sel.endLineNumber && (sel.endColumn - sel.startColumn) === 0) { hideFloatbar(); return; }
            } catch (e) { }
            var fb = ensureFloatbar();
            if (!fb) return;
            var vp = null;
            try { vp = editor.getScrolledVisiblePosition(sel.getStartPosition()); } catch (e) { vp = null; }
            var dom = null;
            try { dom = editor.getDomNode(); } catch (e) { dom = null; }
            if (!vp || !dom) { hideFloatbar(); return; }
            var rect = dom.getBoundingClientRect();
            var fw = fb.offsetWidth || 220;
            var left = rect.left + vp.left;
            var top = rect.top + vp.top - 40;
            left = Math.min(Math.max(8, left), Math.max(8, window.innerWidth - fw - 8));
            if (top < 8) top = rect.top + vp.top + vp.height + 8;
            fb.style.left = left + 'px';
            fb.style.top = top + 'px';
            fb.classList.add('is-visible');
        }

        function scheduleFloatbar() {
            if (opts.floatbar === false) return;
            clearTimeout(floatbarTimer);
            floatbarTimer = setTimeout(function () {
                if (!disposed) updateFloatbar();
            }, 160);
        }

        /* ------------------------------- DOM 构建与事件 ------------------------------- */

        root = document.createElement('div');
        root.className = 'md-toolbar';
        root.setAttribute('role', 'toolbar');
        root.setAttribute('aria-label', 'Markdown 格式工具栏');
        var inner = document.createElement('div');
        inner.className = 'md-tb-inner';
        inner.innerHTML = buildTemplate();
        root.appendChild(inner);
        slotEl.appendChild(root);

        root.addEventListener('click', function (e) {
            var b = e.target.closest ? e.target.closest('button') : null;
            if (!b || !root.contains(b)) return;
            var cmd = b.getAttribute('data-cmd');
            if (cmd) { e.preventDefault(); executeCmd(cmd); return; }
            var ddKind = b.getAttribute('data-dd');
            if (ddKind) { e.preventDefault(); openDropdown(ddKind, b); return; }
        });

        // 滚轮横向滚动
        root.addEventListener('wheel', function (e) {
            if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
                inner.scrollLeft += e.deltaY;
                e.preventDefault();
            }
        }, { passive: false });

        // 鼠标移出时清掉自定义色预览（可选，忽略）

        // Monaco 事件 → 状态
        var rafPending = false;
        function scheduleState() {
            if (rafPending || disposed) return;
            rafPending = true;
            var run = function () {
                rafPending = false;
                if (disposed) return;
                updateState();
            };
            if (typeof requestAnimationFrame === 'function') requestAnimationFrame(run);
            else setTimeout(run, 16);
        }

        try {
            if (typeof editor.onDidChangeCursorSelection === 'function') {
                var d1 = editor.onDidChangeCursorSelection(function (e) {
                    scheduleState();
                    scheduleFloatbar();
                    // 格式刷：用户在产生了新的非空选区后自动应用
                    if (painter) {
                        try {
                            var sel = getSel();
                            if (sel && !sel.isEmpty()) {
                                var t = editor.getModel().getValueInRange(sel);
                                if (t !== painter.srcText) applyPainterToSelection();
                            }
                        } catch (err) { }
                    }
                });
                if (d1 && typeof d1.dispose === 'function') disposables.push(function () { try { d1.dispose(); } catch (e) { } });
            }
            if (typeof editor.onDidChangeModelContent === 'function') {
                var d2 = editor.onDidChangeModelContent(function () { scheduleState(); });
                if (d2 && typeof d2.dispose === 'function') disposables.push(function () { try { d2.dispose(); } catch (e) { } });
            }
            if (typeof editor.onDidScrollChange === 'function') {
                var d3 = editor.onDidScrollChange(function () { hideFloatbar(); });
                if (d3 && typeof d3.dispose === 'function') disposables.push(function () { try { d3.dispose(); } catch (e) { } });
            }
            if (typeof editor.onDidBlurEditorText === 'function') {
                var d4 = editor.onDidBlurEditorText(function () { hideFloatbar(); });
                if (d4 && typeof d4.dispose === 'function') disposables.push(function () { try { d4.dispose(); } catch (e) { } });
            }
        } catch (e) { }

        updateState();
        scheduleState();

        function dispose() {
            if (disposed) return;
            disposed = true;
            closeMenu();
            closeDialog();
            clearTimeout(floatbarTimer);
            if (escListener) { try { document.removeEventListener('keydown', escListener, true); } catch (e) { } escListener = null; }
            for (var i = 0; i < disposables.length; i++) {
                try { disposables[i](); } catch (e) { }
            }
            disposables = [];
            if (floatbarEl) { try { floatbarEl.remove(); } catch (e) { } floatbarEl = null; }
            try { if (root && root.parentNode) root.parentNode.removeChild(root); } catch (e) { }
            try { if (editor.__mdToolbar === handle) delete editor.__mdToolbar; } catch (e) { }
        }

        var handle = { dispose: dispose, executeCmd: executeCmd, el: root };
        try { editor.__mdToolbar = handle; } catch (e) { }
        return handle;
    }

    var api = {
        mount: mount,
        _pure: {
            applyHeading: applyHeading,
            applyList: applyList,
            applyQuote: applyQuote,
            applyIndent: applyIndent,
            buildTable: buildTable,
            lineListKind: lineListKind
        }
    };

    global.MdToolbar = api;
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : globalThis);
