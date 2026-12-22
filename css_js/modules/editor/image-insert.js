/**
 * image-insert.js —— Markdown 编辑器图片插入模块（粘贴 / 拖拽 / 按钮 / 右键菜单）
 *
 * 功能：
 *   - Ctrl+V 粘贴剪贴板图片（含 Windows 截图工具）→ 保存到 mdgo_assets/md/<uuid>.<ext>
 *   - 拖入图片文件（可多张）→ 同上
 *   - 工具栏 / 右键菜单调用 pick() / insertFiles()
 *   - >10MB 图片自动压缩（Canvas + WebP 自适应质量/尺寸阶梯，无第三方依赖）
 *   - 以标准 Markdown ![alt](相对路径) 插入到当前光标处（一次 Ctrl+Z 可撤销）
 *   - 右下角 Notify 提示（保存位置 / 压缩前后大小 / Ctrl+S 保存提醒）
 *
 * 依赖（由 main.html attach 时注入的 ctx）：
 *   getContext() -> { rootPath, fileRelPath } | null
 *   notify(text, type, duration)
 *   toRelative(targetRelPath) -> string（相对当前 md 文件）
 *   saveAsset(relPath, bytes, base64) -> Promise
 *   uuid() -> string（可选，默认 crypto.randomUUID）
 */
(function (global) {
    'use strict';

    var MAX_BYTES_FREE = 10 * 1024 * 1024;   // > 10MB 才压缩
    var MAX_FILE_BYTES = 64 * 1024 * 1024;  // 单文件硬上限
    var MAX_EDGE = 4096;                    // 压缩时最大长边
    var MAX_OUTPUT = 5 * 1024 * 1024;       // 压缩目标上限
    var ASSET_DIR = 'mdgo_assets/md/';

    var MIME_TO_EXT = {
        'image/png': 'png', 'image/jpeg': 'jpg', 'image/jpg': 'jpg',
        'image/gif': 'gif', 'image/webp': 'webp', 'image/bmp': 'bmp',
        'image/svg+xml': 'svg', 'image/avif': 'avif'
    };
    var EXT_TO_MIME = {
        png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg',
        gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp',
        svg: 'image/svg+xml', avif: 'image/avif'
    };
    // 可以安全用 Canvas 重编码的格式（gif 可能为动图、svg 为矢量，不压缩）
    var COMPRESSIBLE = { png: 1, jpg: 1, jpeg: 1, webp: 1, bmp: 1, avif: 1 };

    /* ---------------------------- 纯函数（可单测） ---------------------------- */

    function resolveType(file) {
        if (!file) return null;
        var mime = String(file.type || '').toLowerCase().trim();
        var name = String(file.name || '').toLowerCase();
        var dot = name.lastIndexOf('.');
        var ext = dot >= 0 ? name.slice(dot + 1) : '';
        if (mime && MIME_TO_EXT[mime]) {
            return { mime: mime, ext: MIME_TO_EXT[mime] };
        }
        if (ext && EXT_TO_MIME[ext]) {
            return { mime: EXT_TO_MIME[ext], ext: ext === 'jpeg' ? 'jpg' : ext };
        }
        return null;
    }

    function isImageFile(file) {
        return !!resolveType(file);
    }

    function altFromFile(file, ext) {
        var name = String((file && file.name) || '');
        var dot = name.lastIndexOf('.');
        var stem = dot > 0 ? name.slice(0, dot) : name;
        stem = stem.replace(/[[\]\\\r\n]/g, ' ').replace(/\s+/g, ' ').trim();
        if (!stem || /^image$/i.test(stem) || /^untitled$/i.test(stem)) return '图片';
        return stem.slice(0, 120);
    }

    function fmtSize(n) {
        if (!(n >= 0)) return '?';
        if (n < 1024) return n + 'B';
        if (n < 1024 * 1024) return (n / 1024).toFixed(1) + 'KB';
        return (n / 1024 / 1024).toFixed(2) + 'MB';
    }

    /** Uint8Array → base64（分块，避免 apply 参数过多栈溢出） */
    function toBase64(bytes) {
        var arr = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
        var CHUNK = 0x8000;
        var parts = [];
        for (var i = 0; i < arr.length; i += CHUNK) {
            var sub = arr.subarray ? arr.subarray(i, i + CHUNK) : arr.slice(i, i + CHUNK);
            parts.push(String.fromCharCode.apply(null, sub));
        }
        return btoa(parts.join(''));
    }

    function sanitizeExt(ext) {
        return /^[a-z0-9]{2,5}$/.test(ext) ? ext : 'png';
    }

    function newUuid() {
        try {
            if (global.crypto && typeof global.crypto.randomUUID === 'function') return global.crypto.randomUUID();
        } catch (e) { /* ignore */ }
        var s = 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, function (c) {
            var r = Math.random() * 16 | 0;
            var v = c === 'x' ? r : (r & 0x3 | 0x8);
            return v.toString(16);
        });
        return s;
    }

    /** 从 text/html 剪贴板内容中提取 <img> 的 src / data-src（复制网页图片时剪贴板常只有 HTML 片段） */
    function extractImageSrcs(html) {
        var srcs = [];
        if (!html) return srcs;
        var tagRe = /<img\b[^>]*>/gi;
        var m;
        while ((m = tagRe.exec(html)) !== null) {
            var sm = /(?:src|data-src)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'`>]+))/i.exec(m[0]);
            if (sm) {
                var src = (sm[1] || sm[2] || sm[3] || '').trim();
                if (src && srcs.indexOf(src) < 0) srcs.push(src);
            }
        }
        return srcs;
    }

    /** data:image/... URI → File（base64 为主，非 base64 尽力按 URL 解码；零第三方依赖） */
    function dataUriToFile(uri) {
        uri = String(uri || '').trim();
        if (!uri || uri.slice(0, 5).toLowerCase() !== 'data:') return null;
        var comma = uri.indexOf(',');
        if (comma < 0) return null;
        var meta = uri.slice(5, comma).toLowerCase();
        var payload = uri.slice(comma + 1);
        var mimeMatch = /^image\/[a-z0-9.+-]+/.exec(meta);
        if (!mimeMatch) return null;
        var mime = mimeMatch[0];
        var ext = MIME_TO_EXT[mime] || 'png';
        var bin = null;
        if (/;base64/i.test(meta)) {
            try { bin = atob(payload.replace(/\s+/g, '')); } catch (e) { bin = null; }
        } else {
            try { bin = decodeURIComponent(payload); } catch (e) { bin = null; }
        }
        if (!bin) return null;
        var bytes = new Uint8Array(bin.length);
        for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        var name = '粘贴图片.' + (ext === 'jpeg' ? 'jpg' : ext);
        try {
            return new File([bytes], name, { type: mime });
        } catch (e) {
            try {
                var blob = new Blob([bytes], { type: mime });
                try { blob.name = name; } catch (e2) { /* ignore */ }
                return blob;
            } catch (e3) { return null; }
        }
    }

    /* ------------------------------- 压缩 ---------------------------------- */

    function decodeImage(file) {
        return new Promise(function (resolve, reject) {
            if (typeof createImageBitmap === 'function') {
                var p;
                try {
                    p = createImageBitmap(file, { imageOrientation: 'from-image' });
                } catch (e) {
                    p = createImageBitmap(file);
                }
                if (p && typeof p.then === 'function') {
                    p.then(function (bmp) { resolve(bmp); })
                        .catch(function () {
                            // 回退到 <img> 解码
                            decodeWithImg(file, resolve, reject);
                        });
                    return;
                }
            }
            decodeWithImg(file, resolve, reject);
        });
    }

    function decodeWithImg(file, resolve, reject) {
        var url;
        try { url = URL.createObjectURL(file); } catch (e) { reject(new Error('无法读取图片')); return; }
        var img = new Image();
        img.onload = function () {
            try { URL.revokeObjectURL(url); } catch (e) { }
            resolve(img);
        };
        img.onerror = function () {
            try { URL.revokeObjectURL(url); } catch (e) { }
            reject(new Error('图片解码失败（格式不受支持或文件已损坏）'));
        };
        img.src = url;
    }

    function canvasToBlob(canvas, mime, quality) {
        return new Promise(function (resolve) {
            try {
                canvas.toBlob(function (blob) { resolve(blob || null); }, mime, quality);
            } catch (e) { resolve(null); }
        });
    }

    /**
     * >10MB 压缩主流程：
     *   质量阶梯 [0.9, 0.7, 0.5]（先试高质量，命中目标即停）
     *   质量下限仍超标 → 长宽 ×0.8 再来一轮（最多 3 轮）
     *   全部不达标 → 取尝试中最小结果；若仍大于原文件 → 回退原文件
     * 输出统一 WebP（保留透明）；不支持 WebP 编码时回退原文件。
     */
    async function compressImage(file, originalExt) {
        var bitmap = await decodeImage(file);
        var w0 = bitmap.width || bitmap.naturalWidth || 0;
        var h0 = bitmap.height || bitmap.naturalHeight || 0;
        if (!w0 || !h0) throw new Error('无法读取图片尺寸');
        var baseScale = Math.min(1, MAX_EDGE / Math.max(w0, h0));
        var w = Math.max(1, Math.round(w0 * baseScale));
        var h = Math.max(1, Math.round(h0 * baseScale));
        // 目标：尽量压到原大小一半且不超过 5MB；但至少要比原图小才叫“压缩”
        var target = Math.min(MAX_OUTPUT, Math.max(256 * 1024, Math.round(file.size * 0.5)));
        var qualities = [0.9, 0.7, 0.5];
        var best = null; // { blob, w, h, q }
        var webpUnsupported = false;

        for (var round = 0; round < 3; round++) {
            var canvas = document.createElement('canvas');
            canvas.width = w;
            canvas.height = h;
            var ctx2d = null;
            try { ctx2d = canvas.getContext('2d'); } catch (e) { }
            if (!ctx2d) throw new Error('无法创建画布');
            ctx2d.imageSmoothingEnabled = true;
            ctx2d.imageSmoothingQuality = 'high';
            ctx2d.drawImage(bitmap, 0, 0, w, h);

            for (var qi = 0; qi < qualities.length; qi++) {
                var blob = await canvasToBlob(canvas, 'image/webp', qualities[qi]);
                if (!blob) continue;
                if (blob.type && blob.type !== 'image/webp') { webpUnsupported = true; break; }
                if (!best || blob.size < best.blob.size) {
                    best = { blob: blob, w: w, h: h, q: qualities[qi] };
                }
                if (blob.size <= target) break; // 该轮已达标
            }
            if (webpUnsupported) break;
            if (best && best.blob.size <= target) break;
            if (w <= 32 || h <= 32) break;
            w = Math.max(1, Math.round(w * 0.8));
            h = Math.max(1, Math.round(h * 0.8));
        }

        try { if (bitmap && typeof bitmap.close === 'function') bitmap.close(); } catch (e) { }

        if (best && !webpUnsupported && best.blob.size < file.size) {
            return { blob: best.blob, ext: 'webp', compressed: true, width: best.w, height: best.h };
        }
        // 回退：保留原文件
        return { blob: file, ext: originalExt, compressed: false };
    }

    /* ------------------------------- attach --------------------------------- */

    function attach(editor, ctx) {
        ctx = ctx || {};
        var disposed = false;
        var disposables = [];
        var dom = null;
        var domSource = 'none';
        try { dom = editor.getDomNode ? editor.getDomNode() : null; if (dom) domSource = 'getDomNode'; } catch (e) { dom = null; }
        if (!dom) {
            try { dom = editor.getContainerDomNode ? editor.getContainerDomNode() : null; if (dom) domSource = 'getContainerDomNode'; } catch (e) { dom = null; }
        }
        if (!dom) {
            try {
                var _cnode = editor.getContainerDomNode ? editor.getContainerDomNode() : null;
                dom = (_cnode && _cnode.parentElement) || null;
                if (dom) domSource = 'containerParent';
            } catch (e) { dom = null; }
        }
        console.log('[md-image-insert] attach: dom=' + (dom ? (dom.tagName || dom.nodeName || 'node') : 'null') +
            ' id=' + (dom && dom.id ? dom.id : '') +
            ' class=' + (dom && dom.className && typeof dom.className === 'string' ? dom.className : '') +
            ' source=' + domSource +
            ' hasGetDomNode=' + (editor ? typeof editor.getDomNode : 'null') +
            ' hasGetContainerDomNode=' + (editor ? typeof editor.getContainerDomNode : 'null'));
        var overlay = null;
        var dragDepth = 0;

        function notify(text, type, duration) {
            try {
                if (typeof ctx.notify === 'function') ctx.notify(text, type, duration);
                else if (global.Notify && typeof global.Notify.show === 'function') global.Notify.show(text, type, duration);
            } catch (e) { /* 通知失败不影响主流程 */ }
        }

        function getContext() {
            try { return typeof ctx.getContext === 'function' ? ctx.getContext() : null; } catch (e) { return null; }
        }

        /** 事件 target 是否落在当前编辑器 DOM 内（window 级监听需自过滤，避免误拦侧栏/其它区域的粘贴与拖拽） */
        function isTargetInEditor(e) {
            try {
                var t = e && e.target;
                return !!(dom && t && (t === dom || dom.contains(t)));
            } catch (err) { return false; }
        }

        function collectImageFilesFromClipboard(cd) {
            var out = [];
            if (!cd) return out;
            var items = cd.items;
            if (items && items.length) {
                for (var i = 0; i < items.length; i++) {
                    var it = items[i];
                    if (!it || it.kind !== 'file') continue;
                    if (!it.type || String(it.type).toLowerCase().indexOf('image/') !== 0) continue;
                    var f = null;
                    try { f = it.getAsFile(); } catch (e) { f = null; }
                    if (f) out.push(f);
                }
            }
            if (!out.length && cd.files && cd.files.length) {
                for (var j = 0; j < cd.files.length; j++) {
                    if (isImageFile(cd.files[j])) out.push(cd.files[j]);
                }
            }
            if (!out.length) {
                var htmlText = null;
                try { if (typeof cd.getData === 'function') htmlText = cd.getData('text/html'); } catch (e) { htmlText = null; }
                if (htmlText) {
                    var srcs = extractImageSrcs(htmlText);
                    for (var s = 0; s < srcs.length; s++) {
                        var f2 = dataUriToFile(srcs[s]);
                        if (f2) {
                            console.log('[md-image-insert] 从 text/html 解析出剪贴板图片 data URI: ' + String(srcs[s]).slice(0, 40) + '…');
                            out.push(f2);
                        }
                    }
                }
            }
            return out;
        }

        async function insertFiles(files, opts) {
            if (typeof currentExternalDoc !== 'undefined' && currentExternalDoc) {
                notify('库外文档不支持把图片写入当前文档库资产目录', 'info', 2800);
                return;
            }
            opts = opts || {};
            if (disposed) return;
            var list = [];
            for (var i = 0; i < files.length; i++) {
                if (isImageFile(files[i])) list.push(files[i]);
            }
            if (!list.length) {
                notify('未检测到可插入的图片文件', 'warning', 3000);
                return;
            }
            if (list.length > 50) list = list.slice(0, 50);

            var c = getContext();
            if (!c || !c.rootPath) {
                console.warn('[md-image-insert] 图片插入被拒：上下文无效（' + (c ? 'rootPath 为空' : 'getContext() 返回 null') + '）；请确认已打开工作区且文件已保存');
                notify('请先打开工作区并保存当前文件，再插入图片', 'warning', 3500);
                return;
            }

            var model = editor.getModel();
            if (!model) return;
            var capturedSel = editor.getSelection();
            var capturedVersion = model.getVersionId();
            var results = [];
            var successCount = 0;

            for (var k = 0; k < list.length; k++) {
                var file = list[k];
                try {
                    var typeInfo = resolveType(file);
                    if (!typeInfo) throw new Error('不支持的图片格式');
                    if (file.size <= 0) throw new Error('图片文件为空');
                    if (file.size > MAX_FILE_BYTES) throw new Error('图片过大（' + fmtSize(file.size) + '），上限 64MB');

                    var originalSize = file.size;
                    var prepared = { blob: file, ext: typeInfo.ext, compressed: false };

                    if (file.size > MAX_BYTES_FREE && COMPRESSIBLE[typeInfo.ext]) {
                        notify('正在压缩图片（' + fmtSize(file.size) + '）…', 'info', 1200);
                        prepared = await compressImage(file, typeInfo.ext);
                        if (!prepared || !prepared.blob) throw new Error('图片压缩失败');
                        if (disposed) return;
                    }

                    var extName = sanitizeExt(prepared.ext || typeInfo.ext);
                    var uid = (typeof ctx.uuid === 'function' ? ctx.uuid() : null) || newUuid();
                    var fileName = uid + '.' + extName;
                    var relPath = ASSET_DIR + fileName;
                    var buffer = await prepared.blob.arrayBuffer();
                    var bytes = new Uint8Array(buffer);
                    var b64 = toBase64(bytes);
                    if (typeof ctx.saveAsset !== 'function') throw new Error('未配置文件写入通道');
                    await ctx.saveAsset(relPath, bytes, b64);
                    if (disposed) return;

                    var toRel = typeof ctx.toRelative === 'function' ? ctx.toRelative(relPath) : './' + relPath;
                    var alt = altFromFile(file, extName);
                    var md = '![' + alt + '](' + toRel + ')';
                    results.push({
                        ok: true, text: md, relPath: relPath,
                        originalSize: originalSize, finalSize: prepared.blob.size,
                        compressed: !!prepared.compressed
                    });
                    successCount++;
                } catch (err) {
                    var msg = (err && err.message) ? err.message : String(err);
                    console.error('[md-image-insert] 图片插入失败:', err);
                    results.push({ ok: false, error: msg, name: (file && file.name) || '' });
                }
            }

            var okItems = results.filter(function (r) { return r.ok; });
            var failItems = results.filter(function (r) { return !r.ok; });

            if (okItems.length) {
                var text = okItems.map(function (r) { return r.text; }).join('\n');
                var insertSel = capturedSel;
                try {
                    if (model.getVersionId() !== capturedVersion) insertSel = editor.getSelection();
                } catch (e) { insertSel = capturedSel; }
                var startOffset = model.getOffsetAt(insertSel.getStartPosition());
                try {
                    editor.pushUndoStop();
                    editor.executeEdits('mdgo-image-insert', [{
                        range: insertSel,
                        text: text,
                        forceMoveMarkers: true
                    }]);
                    editor.pushUndoStop();
                    var endPos = model.getPositionAt(startOffset + text.length);
                    editor.setPosition(endPos);
                    if (typeof editor.revealPositionInCenterIfOutsideViewport === 'function') {
                        editor.revealPositionInCenterIfOutsideViewport(endPos);
                    }
                } catch (e2) {
                    console.error('[md-image-insert] 写入编辑器失败:', e2);
                    notify('✗ 图片文本写入编辑器失败', 'error', 3500);
                    return;
                }

                var first = okItems[0];
                var msg2 = '已插入 ' + okItems.length + ' 张图片 → ' + first.relPath +
                    (okItems.length > 1 ? ' 等' : '');
                var compressedItems = okItems.filter(function (r) { return r.compressed; });
                if (compressedItems.length) {
                    var cs = compressedItems[0];
                    msg2 += '（已压缩 ' + fmtSize(cs.originalSize) + ' → ' + fmtSize(cs.finalSize) + '）';
                }
                msg2 += ' · Ctrl+S 保存';
                notify(msg2, 'success', 4200);
            }

            if (failItems.length) {
                var fe = failItems[0];
                notify('✗ 图片插入失败：' + (fe.name ? fe.name + ' - ' : '') + fe.error, 'error', 4500);
            }
        }

        /* ---------------------------- 事件：粘贴 ---------------------------- */

        function onPaste(e) {
            if (disposed) return;
            if (!isTargetInEditor(e)) return;
            if (e.__mdgoImagePasteHandled) return;
            var cd = e.clipboardData || global.clipboardData;
            if (!cd) {
                console.warn('[md-image-insert] onPaste: 无 clipboardData');
                return;
            }
            var images = collectImageFilesFromClipboard(cd);
            console.log('[md-image-insert] onPaste: items=' + (cd.items ? cd.items.length : 0) +
                ' files=' + (cd.files ? cd.files.length : 0) +
                ' images=' + images.length);
            if (!images.length) return; // 纯文本粘贴 → 交给 Monaco 默认处理
            // 关键：window 捕获阶段先于 Monaco 容器级 paste 监听（它会 stopImmediatePropagation）
            e.__mdgoImagePasteHandled = true;
            e.preventDefault();
            e.stopPropagation();
            if (typeof e.stopImmediatePropagation === 'function') e.stopImmediatePropagation();
            insertFiles(images, { source: 'paste' });
        }

        /* ---------------------------- 事件：拖拽 ---------------------------- */

        function ensureOverlay() {
            if (overlay) return overlay;
            try {
                var host = (dom && dom.parentElement) || dom;
                if (!host) return null;
                overlay = document.createElement('div');
                overlay.className = 'md-image-drop-overlay';
                overlay.innerHTML = '<div class="md-image-drop-hint"><svg viewBox="0 0 24 24" width="28" height="28" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><path d="m21 15-5-5L5 21"/></svg><span>松开以插入图片</span></div>';
                host.appendChild(overlay);
                return overlay;
            } catch (e) { return null; }
        }

        function showOverlay() {
            var ov = ensureOverlay();
            if (!ov) return;
            try {
                var host = (dom && dom.parentElement) || dom;
                if (host && host.style) {
                    var pos = global.getComputedStyle ? global.getComputedStyle(host).position : '';
                    if (!pos || pos === 'static') host.style.position = 'relative';
                }
                ov.classList.add('is-active');
            } catch (e) { }
        }

        function hideOverlay() {
            if (!overlay) return;
            try { overlay.classList.remove('is-active'); } catch (e) { }
            dragDepth = 0;
        }

        function hasFiles(dt) {
            if (!dt) return false;
            var types = dt.types;
            if (!types) return false;
            for (var i = 0; i < types.length; i++) {
                if (types[i] === 'Files') return true;
            }
            return false;
        }

        function onDragEnter(e) {
            if (disposed) return;
            if (!hasFiles(e.dataTransfer)) return;
            if (!isTargetInEditor(e)) return;
            dragDepth++;
            e.preventDefault();
            e.stopPropagation();
            if (typeof e.stopImmediatePropagation === 'function') e.stopImmediatePropagation();
            showOverlay();
        }

        function onDragOver(e) {
            if (disposed) return;
            if (!hasFiles(e.dataTransfer)) return;
            if (!isTargetInEditor(e)) return;
            e.preventDefault(); // 允许 drop
            e.stopPropagation();
            if (typeof e.stopImmediatePropagation === 'function') e.stopImmediatePropagation();
            try { e.dataTransfer.dropEffect = 'copy'; } catch (err) { }
            showOverlay();
        }

        function onDragLeave(e) {
            if (disposed) return;
            if (!dragDepth) return;
            if (!isTargetInEditor(e)) return;
            dragDepth--;
            if (dragDepth <= 0) hideOverlay();
        }

        function onDrop(e) {
            if (disposed) return;
            if (e.__mdgoImageDropHandled) return;
            if (!isTargetInEditor(e)) return;
            var dt = e.dataTransfer;
            if (!dt) return;
            var files = [];
            try {
                if (dt.files && dt.files.length) {
                    for (var i = 0; i < dt.files.length; i++) files.push(dt.files[i]);
                }
            } catch (err) { }
            console.log('[md-image-insert] onDrop: files=' + files.length +
                ' types=' + (dt.types ? dt.types.join(',') : ''));
            if (!files.length && !hasFiles(dt)) return; // 不是文件拖拽（如文本拖拽）→ 放行
            e.__mdgoImageDropHandled = true;
            e.preventDefault();
            e.stopPropagation();
            if (typeof e.stopImmediatePropagation === 'function') e.stopImmediatePropagation();
            hideOverlay();
            var images = files.filter(isImageFile);
            if (!images.length) {
                notify('仅支持拖入图片文件（png / jpg / gif / webp / bmp / svg / avif）', 'warning', 3000);
                return;
            }
            insertFiles(images, { source: 'drop' });
        }

        // 监听统一挂在 window 的捕获阶段：
        //   - Monaco 在编辑器容器（getContainerDomNode，dom 的父节点）上注册了 paste 捕获监听，
        //     命中时同步 stopImmediatePropagation()，挂在 .monaco-editor 上的监听收不到事件；
        //   - 窗口级捕获先于 document/容器/listener 执行，能抢在 Monaco 之前处理图片粘贴与拖放。
        if (global && typeof global.addEventListener === 'function') {
            global.addEventListener('paste', onPaste, true);
            // Tauri 桌面端由 external-docs.js 的统一原生文件投放路由接管文件拖放；
            // 这里不再并行挂网页 drop，避免 Windows/macOS 上同一次拖入被处理两次。
            var useNativeDrop = !!(global.__TAURI__ && global.__TAURI__.core);
            if (!useNativeDrop) {
                global.addEventListener('dragenter', onDragEnter, true);
                global.addEventListener('dragover', onDragOver, true);
                global.addEventListener('dragleave', onDragLeave, true);
                global.addEventListener('drop', onDrop, true);
            }
            disposables.push(function () {
                try { global.removeEventListener('paste', onPaste, true); } catch (e) { }
                if (!useNativeDrop) {
                    try { global.removeEventListener('dragenter', onDragEnter, true); } catch (e) { }
                    try { global.removeEventListener('dragover', onDragOver, true); } catch (e) { }
                    try { global.removeEventListener('dragleave', onDragLeave, true); } catch (e) { }
                    try { global.removeEventListener('drop', onDrop, true); } catch (e) { }
                }
            });
            console.log('[md-image-insert] 已在 window 捕获阶段挂载 paste/drop 监听（早于 Monaco 容器监听）');
        } else {
            console.warn('[md-image-insert] 未能挂载 paste/drop 监听：window 缺少 addEventListener');
        }

        /* --------------------------- 文件选择 / 右键 --------------------------- */

        function pick() {
            if (disposed) return;
            var input = document.createElement('input');
            input.type = 'file';
            input.accept = 'image/*';
            input.multiple = true;
            input.style.display = 'none';
            input.addEventListener('change', function () {
                var files = [];
                try {
                    if (input.files) for (var i = 0; i < input.files.length; i++) files.push(input.files[i]);
                } catch (e) { }
                try { if (input.parentNode) input.parentNode.removeChild(input); } catch (e) { }
                if (files.length) insertFiles(files, { source: 'picker' });
            });
            document.body.appendChild(input);
            input.click();
        }

        // 编辑器右键菜单：插入图片…
        try {
            if (editor && typeof editor.addAction === 'function') {
                var actDisposable = editor.addAction({
                    id: 'mdgo.insertImage',
                    label: '插入图片…',
                    contextMenuGroupId: 'navigation',
                    contextMenuOrder: 1.5,
                    run: function () { pick(); }
                });
                if (actDisposable && typeof actDisposable.dispose === 'function') {
                    disposables.push(function () { try { actDisposable.dispose(); } catch (e) { } });
                }
            }
        } catch (e) { /* 老版本 Monaco 无 addAction 时忽略 */ }

        function dispose() {
            if (disposed) return;
            disposed = true;
            for (var i = 0; i < disposables.length; i++) {
                try { disposables[i](); } catch (e) { }
            }
            disposables = [];
            try { if (overlay && overlay.parentNode) overlay.parentNode.removeChild(overlay); } catch (e) { }
            overlay = null;
            if (editor.__mdImageInsert === handle) {
                try { delete editor.__mdImageInsert; } catch (e) { editor.__mdImageInsert = null; }
            }
        }

        var handle = {
            pick: pick,
            insertFiles: insertFiles,
            compressImage: compressImage,
            dispose: dispose
        };

        try { editor.__mdImageInsert = handle; } catch (e) { }
        return handle;
    }

    // Tauri 关闭原生拖放拦截（dragDropEnabled:false）后，文件拖到编辑区以外时 WebView
    // 默认会导航/打开该文件；这里在非编辑区阻止文件拖放的默认行为（编辑区内由 attach 的
    // window 捕获监听处理，同样会 preventDefault）。
    (function installGlobalFileDropGuard() {
        if (typeof global.addEventListener !== 'function') return;
        var guard = function (e) {
            var dt = e && e.dataTransfer;
            if (!dt) return;
            var types = dt.types, has = false;
            if (types) {
                for (var i = 0; i < types.length; i++) {
                    if (types[i] === 'Files') { has = true; break; }
                }
            }
            if (has) e.preventDefault();
        };
        global.addEventListener('dragover', guard, false);
        global.addEventListener('drop', guard, false);
    })();

    var api = {
        attach: attach,
        _pure: {
            resolveType: resolveType,
            isImageFile: isImageFile,
            altFromFile: altFromFile,
            fmtSize: fmtSize,
            toBase64: toBase64,
            sanitizeExt: sanitizeExt,
            newUuid: newUuid,
            extractImageSrcs: extractImageSrcs,
            dataUriToFile: dataUriToFile
        }
    };

    global.MdImageInsert = api;
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : globalThis);
