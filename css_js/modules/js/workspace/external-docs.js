/**
 * 库外文档：系统打开队列、原生拖放路由、库外编辑入口、历史批次和“另存入文档库”。
 *
 * 边界：
 * - 不创建第二个历史列表；库外记录直接进入 openHistory 的原数组并按批次聚合渲染。
 * - 不改 currentRootPath，不把库外路径伪装成库内相对路径；上下文放在 currentExternalDoc。
 * - 所有写回原文件/另存入库都经 Rust 文档网关；这里只协调 UI 和生命周期。
 */
(function () {
    'use strict';

    const IS_WIN = /Windows/i.test(navigator.userAgent || '');
    const APP_TONES = 4;
    const EDITABLE_EXCALIDRAW = 'excalidraw';
    const DROP_OVERLAY_ID = 'mdgo-external-drop-overlay';
    const SAVE_TO_LIBRARY_BTN_ID = 'external-save-to-library-btn';

    let started = false;
    let appReady = false;
    let historyPatched = false;
    let patchedHistoryRef = null;
    let origCreateHistoryElement = null;
    let origAddHistoryItem = null;
    let intakeChain = Promise.resolve();
    let pendingForLibrary = [];
    let drainTimer = null;
    let unlistenOpenAvailable = null;
    let dragUnlisten = null;
    let overlayKind = '';
    let overlayPaths = [];
    let externalConflictResolver = null;
    let reloadingAfterConflict = false;

    function invoke(command, args) {
        return window.__TAURI__.core.invoke(command, args);
    }
    function notify(text, type, duration) {
        try { showNotification(text, type || 'info', duration || 3000); } catch (_) { }
    }
    function toSlash(p) {
        return String(p == null ? '' : p).replace(/\\/g, '/');
    }
    function pathBase(p) {
        const s = toSlash(p).replace(/\/+$/, '');
        return s.slice(s.lastIndexOf('/') + 1);
    }
    function extOfPath(p) {
        const name = pathBase(p).toLowerCase();
        if (!name) return '';
        const dot = name.lastIndexOf('.');
        return dot >= 0 ? name.slice(dot + 1) : name;
    }
    function normCompare(p) {
        const s = toSlash(p).replace(/\/+$/, '');
        return IS_WIN ? s.toLowerCase() : s;
    }
    function samePath(a, b) {
        return !!a && !!b && normCompare(a) === normCompare(b);
    }
    function activeInfo() {
        try { return currentExternalDoc || null; } catch (_) { return null; }
    }
    function isSupportedExt(ext) {
        const e = String(ext || '').toLowerCase();
        if (!e) return false;
        try { return isDoc(e) || isCode(e) || isVideoFile(e) || isImage(e) || isRaw(e); } catch (_) { return false; }
    }
    function isEditableExternal(info) {
        if (!info) return false;
        const name = info.name || pathBase(info.path);
        const ext = (info.extension || extOfPath(name)).toLowerCase();
        if (ext === EDITABLE_EXCALIDRAW || ext === 'mmd') return true;
        try { return supportsEdit(name) || isMarkdownDoc(name); } catch (_) { return false; }
    }

    // 供 main 的图片/导图路径解析使用：只做路径解析，不读写文件。
    function resolveAssetPath(rawSrc, docPath) {
        if (!rawSrc || !docPath) return null;
        let s = String(rawSrc).trim();
        if (s.startsWith('<') && s.endsWith('>')) s = s.slice(1, -1).trim();
        if (!s || s.startsWith('#') || s.startsWith('//')) return null;
        const hashIndex = s.search(/[?#]/);
        if (hashIndex >= 0) s = s.slice(0, hashIndex);
        let lower = s.toLowerCase();
        if (lower.startsWith('data:') || lower.startsWith('blob:') || lower.startsWith('http:') ||
            lower.startsWith('https:') || lower.startsWith('mailto:')) return null;
        if (lower.startsWith('file:')) {
            s = s.replace(/^file:\/\//i, '').replace(/^file:/i, '');
            if (/^\/[A-Za-z]:\//.test(s)) s = s.slice(1);
        } else if (/^[A-Za-z][A-Za-z0-9+.-]+:/.test(s) && !/^[A-Za-z]:[\\/]/.test(s)) {
            return null;
        }
        try { s = decodeURIComponent(s); } catch (_) { }
        s = toSlash(s);
        if (/^(?:[A-Za-z]:\/|\/|\/\/)/.test(s)) return s;
        const base = toSlash(docPath);
        const dir = base.slice(0, base.lastIndexOf('/'));
        const absolute = /^\//.test(dir);
        const drive = (dir.match(/^[A-Za-z]:/) || [''])[0];
        const rest = dir.replace(/^[A-Za-z]:/, '').replace(/^\/+/, '');
        const parts = rest.split('/').filter(Boolean);
        for (const seg of s.split('/')) {
            if (!seg || seg === '.') continue;
            if (seg === '..') {
                if (parts.length) parts.pop();
            } else {
                parts.push(seg);
            }
        }
        if (drive) return drive + '/' + parts.join('/');
        return (absolute ? '/' : '') + parts.join('/');
    }

    function relativeToLibrary(absPath) {
        let root = '';
        try { root = toSlash(currentRootPath || '').replace(/\/+$/, ''); } catch (_) { return null; }
        if (!root) return null;
        const p = toSlash(absPath);
        const pc = IS_WIN ? p.toLowerCase() : p;
        const rc = IS_WIN ? root.toLowerCase() : root;
        if (!pc.startsWith(rc + '/')) return null;
        return p.slice(root.length + 1);
    }
    function libraryVisibility(rel) {
        if (!rel) return false;
        try {
            if (typeof isSkipFile === 'function' && isSkipFile(rel)) return false;
            if (typeof isSkipDir === 'function') {
                const segs = rel.split('/');
                segs.pop();
                let prefix = '';
                for (const s of segs) {
                    prefix = prefix ? prefix + '/' + s : s;
                    if (isSkipDir(prefix + '/')) return false;
                }
            }
        } catch (_) { return false; }
        return true;
    }
    function hasUsableLibrary() {
        try {
            return !!(currentRootPath && typeof getRootHandle === 'function' && getRootHandle());
        } catch (_) { return false; }
    }

    /* -------------------- 历史记录（并入现有 OpenHistory） -------------------- */

    function isActiveExternalItem(item) {
        const info = activeInfo();
        return !!(info && item && item.kind === 'external' && samePath(info.path, item.filePath));
    }
    function makeExternalItem(info, batch, order) {
        return {
            id: (crypto.randomUUID ? crypto.randomUUID() : ('ext-' + Date.now() + '-' + Math.random().toString(36).slice(2))),
            action: 'externalFile',
            kind: 'external',
            title: '',
            filePath: info.path,
            params: { path: info.path },
            targetName: '',
            date: formatDateTimeNoYear(new Date()),
            batchId: batch.batchId,
            batchOrder: order,
            tone: batch.tone
        };
    }
    function buildExternalElement(item) {
        const row = document.createElement('div');
        row.className = 'file-item open-history-item external-history-item external-tone-' + (Number(item.tone) || 0) % APP_TONES;
        row.id = `open-history-${item.id}`;
        row.dataset.historyId = item.id;
        row.dataset.externalPath = item.filePath;
        row.setAttribute('role', 'button');
        row.tabIndex = 0;
        const active = isActiveExternalItem(item);
        if (active) {
            row.setAttribute('aria-current', 'true');
        }
        const name = pathBase(item.filePath);
        const ext = extOfPath(name);
        let iconType = 'outfile';
        const text = document.createElement('span');
        text.className = 'file-item-text open-history-item external-history-text';
        try { if (typeof _fileIcon === 'function') text.appendChild(_fileIcon(name, iconType)); } catch (_) { }
        const nameEl = document.createElement('span');
        nameEl.className = 'file-name';
        nameEl.textContent = name;
        nameEl.title = item.filePath;
        text.appendChild(nameEl);
        row.appendChild(text);
        if (!active) {
            const rm = document.createElement('button');
            rm.type = 'button';
            rm.className = 'external-history-remove';
            rm.title = '从历史移除（不会删除原文件）';
            rm.setAttribute('aria-label', `从历史移除 ${name}，不会删除原文件`);
            rm.textContent = '×';
            rm.addEventListener('click', (e) => {
                e.preventDefault();
                e.stopPropagation();
                removeExternalHistoryItem(item.id);
            });
            row.appendChild(rm);
        }
        const open = () => openFromHistory(item);
        row.addEventListener('click', open);
        row.addEventListener('keydown', (e) => {
            if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                open();
            }
        });
        return row;
    }
    function buildExternalGroup(members) {
        const wrap = document.createElement('div');
        const tone = (Number(members[0].tone) || 0) % APP_TONES;
        wrap.className = 'external-history-batch external-tone-' + tone;
        if (members.some(isActiveExternalItem)) wrap.classList.add('has-active');
        const head = document.createElement('div');
        head.className = 'external-history-batch-header';
        head.textContent = `库外 · 同批打开 ${members.length} 个`;
        wrap.appendChild(head);
        const body = document.createElement('div');
        body.className = 'external-history-batch-body';
        members.forEach(m => body.appendChild(buildExternalElement(m)));
        wrap.appendChild(body);
        return wrap;
    }
    function renderHistory() {
        if (!openHistory || !historyPatched) return;
        const c = document.getElementById('open-history');
        if (!c) return;
        c.textContent = '';
        const list = Array.isArray(openHistory.openHistory) ? openHistory.openHistory : [];
        const shownBatches = new Set();
        for (const item of list) {
            if (!item) continue;
            if (item.kind === 'external') {
                if (item.batchId) {
                    // 同一批次的后续成员已经在 buildExternalGroup() 中渲染过，
                    // 必须跳过，否则会额外生成一个“单独文件”的历史条目。
                    if (shownBatches.has(item.batchId)) continue;
                    shownBatches.add(item.batchId);
                    const members = list.filter(it => it && it.kind === 'external' && it.batchId === item.batchId);
                    c.appendChild(members.length > 1 ? buildExternalGroup(members) : buildExternalElement(item));
                } else {
                    c.appendChild(buildExternalElement(item));
                }
            } else if (typeof origCreateHistoryElement === 'function') {
                c.appendChild(origCreateHistoryElement(item));
            }
        }
    }
    function patchHistory() {
        let oh = null;
        try { oh = openHistory; } catch (_) { oh = null; }
        if (!oh || typeof oh.createHistoryElement !== 'function') return;
        if (patchedHistoryRef === oh) return;
        patchedHistoryRef = oh;
        origCreateHistoryElement = oh.createHistoryElement.bind(oh);
        origAddHistoryItem = oh.addItem.bind(oh);
        oh.createHistoryElement = function (item) {
            return item && item.kind === 'external' ? buildExternalElement(item) : origCreateHistoryElement(item);
        };
        // 原实现在达到 30 条时按“最后一个 DOM 子节点”删一项。若末尾是包含多行的库外
        // 批次块，直接删整个节点会与数组不一致；这里在原事务后统一按数组重绘。
        oh.addItem = function () {
            const result = origAddHistoryItem.apply(oh, arguments);
            renderHistory();
            return result;
        };
        oh.renderHistory = renderHistory;
        historyPatched = true;
        renderHistory();
    }
    function storeAndRenderHistory() {
        if (!openHistory) return;
        try { openHistory.storeHistory(); } catch (e) { console.warn('[external] 保存历史失败:', e); }
        renderHistory();
    }
    /** 批次成员路径集合的签名：与顺序无关，用于判断是否重复打开同一批文件。 */
    function externalBatchSignature(paths) {
        const keys = new Set();
        for (const p of paths) {
            if (p) keys.add(normCompare(p));
        }
        return Array.from(keys).sort().join('\n');
    }
    function addExternalRecords(items, batch) {
        if (!openHistory || !items.length) return;
        const newSignature = externalBatchSignature(items.map(x => x.path));
        const oldList = openHistory.openHistory;
        const oldGroups = new Map();
        for (const it of oldList) {
            if (!it || it.kind !== 'external' || !it.filePath) continue;
            // 同一批次的记录归属同一个分组；历史版本里可能没有 batchId，则按单条独立记录处理。
            const key = it.batchId ? 'batch:' + it.batchId : 'item:' + it.id;
            if (!oldGroups.has(key)) oldGroups.set(key, []);
            oldGroups.get(key).push(it);
        }
        const removeIds = new Set();
        for (const group of oldGroups.values()) {
            // 只有“成员集合完全相同”的历史批次才被替换：A+B 重复拖入不会多出一份；
            // 但批次之前单独打开过的 A（成员集合只有 A）必须保留，批次和单独记录相互隔离。
            if (externalBatchSignature(group.map(it => it.filePath)) === newSignature) {
                for (const it of group) removeIds.add(it.id);
            }
        }
        openHistory.openHistory = removeIds.size
            ? oldList.filter(it => !it || !removeIds.has(it.id))
            : oldList;
        const records = items.map((info, idx) => makeExternalItem(info, batch, idx));
        openHistory.openHistory.unshift(...records);
        if (openHistory.openHistory.length > 30) openHistory.openHistory.splice(30);
        storeAndRenderHistory();
    }
    function addLibraryRecords(rels) {
        if (!openHistory || !rels.length) return;
        // addItem 每次都插到最前；倒序添加后得到原批次相对顺序。
        for (let i = rels.length - 1; i >= 0; i--) {
            openHistory.addItem('renderFile', '', rels[i], { relativePath: rels[i] });
        }
    }
    function removeExternalHistoryItem(id) {
        if (!openHistory || !id) return;
        const item = openHistory.openHistory.find(it => it && it.id === id && it.kind === 'external');
        if (!item) return;
        if (isActiveExternalItem(item)) return; // 当前项先切走，再移除
        openHistory.openHistory = openHistory.openHistory.filter(it => !it || it.id !== id);
        storeAndRenderHistory();
        notify('已从历史移除（原文件未删除）', 'info', 1800);
    }
    function promoteHistoryItem(item) {
        if (!openHistory || !item) return;
        const list = openHistory.openHistory;
        let moving;
        if (item.batchId) {
            moving = list.filter(it => it && it.kind === 'external' && it.batchId === item.batchId);
        } else {
            moving = list.filter(it => it && it.id === item.id);
        }
        if (!moving.length) return;
        const ids = new Set(moving.map(it => it.id));
        const rest = list.filter(it => !it || !ids.has(it.id));
        openHistory.openHistory = moving.concat(rest);
        storeAndRenderHistory();
    }
    async function openFromHistory(item) {
        if (!item || item.kind !== 'external' || !item.filePath) return;
        const cur = activeInfo();
        if (cur && samePath(cur.path, item.filePath)) {
            promoteHistoryItem(item);
            return;
        }
        let reg;
        try {
            const list = await invoke('external_docs_register', { paths: [item.filePath] });
            reg = list && list[0];
        } catch (e) {
            notify('打开库外文档失败：' + (e && e.message ? e.message : e), 'error', 4000);
            return;
        }
        if (!reg || !reg.doc) {
            notify('无法重新打开：' + ((reg && reg.error) || '原文件不可访问'), 'error', 4000);
            return;
        }
        const ok = await openExternalInfo(reg.doc, { fromHistory: true });
        if (ok) promoteHistoryItem(item);
    }

    /* -------------------- 打开库外文档 / 写回 / 当前上下文 -------------------- */

    async function reconnectInfo(info) {
        try {
            const list = await invoke('external_docs_register', { paths: [info.path] });
            if (list && list[0] && list[0].doc) return list[0].doc;
            notify('无法打开：' + ((list && list[0] && list[0].error) || '原文件不可访问'), 'error', 4000);
        } catch (e) {
            notify('无法打开：' + (e && e.message ? e.message : e), 'error', 4000);
        }
        return null;
    }
    function hasUnsavedExternalChanges() {
        const info = activeInfo();
        if (!info) return false;
        try {
            if (currentEditor && currentEditor.getValue() !== originalContent) return true;
            if (typeof _currentTreeSurface === 'function' && _currentTreeSurface()) {
                if (typeof MdTreeCompletion !== 'undefined' && MdTreeCompletion.isDirty) {
                    const s = _currentTreeSurface();
                    if (MdTreeCompletion.isDirty(s)) return true;
                }
                if (typeof _viewCache !== 'undefined' && _viewCache && _viewCache.dirty) return true;
            }
            if (info._nonEditorBaseline != null) {
                const cur = comparableNonEditor(info, snapshotNonEditor(info));
                if (cur != null && cur !== info._nonEditorBaseline) return true;
            }
        } catch (_) { }
        return false;
    }
    function snapshotNonEditor(info) {
        if (!info) return null;
        const ext = info.extension;
        try {
            if (ext === 'mmd' && typeof monacoEditorMermaid !== 'undefined' && monacoEditorMermaid) {
                return monacoEditorMermaid.getValue();
            }
            if (ext === 'excalidraw' && window.MdExcalidrawViewer && window.MdExcalidrawViewer.getSerializedScene) {
                return window.MdExcalidrawViewer.getSerializedScene();
            }
            if (ext === 'canvas' && typeof _canvasObject !== 'undefined' && _canvasObject && _canvasObject.canvasData) {
                return JSON.stringify(_canvasObject.canvasData);
            }
        } catch (_) { }
        return null;
    }
    function comparableNonEditor(info, value) {
        if (value == null) return null;
        try {
            if (info.extension === 'excalidraw') {
                const obj = JSON.parse(value);
                return JSON.stringify({ elements: obj.elements || [], files: obj.files || {} });
            }
            if (info.extension === 'canvas') {
                const obj = JSON.parse(value);
                delete obj._dirty;
                return JSON.stringify(obj);
            }
        } catch (_) { }
        return value;
    }
    function captureNonEditorBaseline(info) {
        if (!info || !['mmd', 'excalidraw', 'canvas'].includes(info.extension)) return;
        const v = snapshotNonEditor(info);
        info._nonEditorBaseline = comparableNonEditor(info, v);
    }
    async function saveNonEditorBuffer(info) {
        const content = snapshotNonEditor(info);
        if (content == null) return false;
        const saved = await saveExistFileContent(content, true, currentFileHandle);
        if (saved && targetIsActive(info)) {
            info._nonEditorBaseline = comparableNonEditor(info, content);
            return true;
        }
        return false;
    }
    function targetIsActive(info) {
        const cur = activeInfo();
        return !!(cur && info && cur.docId === info.docId);
    }
    /** 非 Monaco / 非树视图（Mermaid、Excalidraw、Canvas）的切换前保护。 */
    async function guardUnsavedBeforeLeave() {
        const info = activeInfo();
        if (!info || !['mmd', 'excalidraw', 'canvas'].includes(info.extension)) return true;
        if (info._nonEditorBaseline == null) return true;
        const cur = comparableNonEditor(info, snapshotNonEditor(info));
        if (cur == null || cur === info._nonEditorBaseline) return true;
        const confirmed = await showConfirmModalAsync('确认保存', '当前库外文档有未保存修改，是否保存到原文件？');
        if (!confirmed) return true;
        try {
            return await saveNonEditorBuffer(info);
        } catch (e) {
            if (e && (e.__mdgoSaveCancelled || e.__mdgoConflictReload)) return false;
            notify('保存库外文档失败：' + (e && e.message ? e.message : e), 'error', 4000);
            return false;
        }
    }
    async function openExternalInfo(info, opts) {
        opts = opts || {};
        if (!info || !info.path) return false;
        const current = activeInfo();
        if (current && samePath(current.path, info.path) && !opts.forceReload) {
            if (hasUnsavedExternalChanges()) {
                notify('该库外文档正在编辑且有未保存修改，未重新读盘', 'info', 2500);
                return true;
            }
            if (opts.fromHistory || !opts.fromBatch) return true;
            // 新的拖放/系统打开事件：即使当前是同一路径，也从磁盘重读一次。
        }
        if (!info.readOnly && isEditableExternal(info)) {
            try {
                const st = await invoke('external_docs_begin_edit', { docId: info.docId });
                info.digest = st.digest;
                info.size = st.size;
                info.modifiedMs = st.modifiedMs;
            } catch (e) {
                const msg = String(e && e.message ? e.message : e);
                if (/只读/.test(msg)) {
                    info.readOnly = true;
                } else {
                    console.warn('[external] 建立写回基线失败:', e);
                }
            }
        }
        info.extension = (info.extension || extOfPath(info.name || info.path)).toLowerCase();
        let ok = false;
        try {
            ok = await window.openExternalDocument(info);
        } catch (e) {
            console.error('[external] 打开库外文档失败:', e);
            notify('打开库外文档失败：' + (e && e.message ? e.message : e), 'error', 4000);
            return false;
        }
        if (ok) {
            afterExternalOpened(info);
        }
        return !!ok;
    }
    function afterExternalOpened(info) {
        captureNonEditorBaseline(info);
        syncControls();
        try { renderHistory(); } catch (_) { }
    }
    function deactivateContext(toggleType) {
        try {
            if (currentExternalDoc) currentExternalDoc = null;
            // 从库外文件切到工具页时，原树节点本来就不应继续作为库内路径来用。
            if (toggleType && toggleType !== 'renderFile') {
                if (currentActiveItem && currentActiveItem.classList && currentActiveItem.classList.contains('external-active-anchor')) {
                    currentActiveItem = null;
                }
                currentFileHandle = null;
            }
        } catch (_) { }
        syncControls();
        renderHistory();
    }
    function markBufferCleanBecauseSavedElsewhere() {
        try {
            if (currentEditor) {
                originalContent = currentEditor.getValue();
            }
            if (typeof _currentTreeSurface === 'function' && _currentTreeSurface()) {
                if (typeof _markTreeSaved === 'function') _markTreeSaved(_currentTreeSurface());
            }
            if (typeof _viewCache !== 'undefined' && _viewCache) _viewCache.dirty = false;
            const info = activeInfo();
            if (info && ['mmd', 'excalidraw', 'canvas'].includes(info.extension)) {
                info._nonEditorBaseline = comparableNonEditor(info, snapshotNonEditor(info));
            }
        } catch (e) { console.warn('[external] 标记另存缓冲失败:', e); }
    }
    function makeCancelError(msg) {
        const err = new Error(msg || 'cancel');
        err.__mdgoSaveCancelled = true;
        return err;
    }
    function showConflictDialog() {
        return new Promise((resolve) => {
            externalConflictResolver = resolve;
            let modal = document.getElementById('mdgo-external-conflict-modal');
            if (modal) modal.remove();
            modal = document.createElement('div');
            modal.id = 'mdgo-external-conflict-modal';
            modal.className = 'modal-overlay mdgo-external-conflict';
            modal.innerHTML = `<div class="mdgo-external-conflict-card" role="dialog" aria-modal="true" aria-label="原文件已修改">
                <div class="mdgo-external-conflict-title">原文件已被其他程序修改</div>
                <div class="mdgo-external-conflict-desc">直接保存会覆盖磁盘上的外部修改。可以重新载入磁盘版本、明确覆盖保存，或取消本次保存。</div>
                <div class="mdgo-external-conflict-actions">
                    <button type="button" class="btn btn-sm" data-choice="reload">重新载入</button>
                    <button type="button" class="btn btn-sm" data-choice="cancel">取消</button>
                    <button type="button" class="btn btn-sm btn-warning" data-choice="overwrite">覆盖保存</button>
                </div></div>`;
            document.body.appendChild(modal);
            const finish = (choice) => {
                modal.remove();
                externalConflictResolver = null;
                resolve(choice);
            };
            modal.addEventListener('click', (e) => {
                if (e.target === modal) return finish('cancel');
                const b = e.target.closest('[data-choice]');
                if (b) finish(b.dataset.choice);
            });
            modal.addEventListener('keydown', (e) => { if (e.key === 'Escape') finish('cancel'); });
            setTimeout(() => { const c = modal.querySelector('[data-choice="cancel"]'); if (c) c.focus(); }, 0);
        });
    }
    async function saveHandle(handle, content) {
        const info = activeInfo();
        if (!info || !info.docId || !handle || handle.__mdgoExternalDocId !== info.docId) {
            throw new Error('当前库外文档上下文已变化，请重新打开后保存');
        }
        if (info.readOnly) throw new Error('原文件为只读，不能保存');
        if (!info.digest) {
            const st = await invoke('external_docs_begin_edit', { docId: info.docId });
            info.digest = st.digest;
            info.size = st.size;
            info.modifiedMs = st.modifiedMs;
        }
        let out = await invoke('external_docs_write', {
            docId: info.docId, content: String(content), expectedDigest: info.digest, overwrite: false
        });
        if (out.conflict) {
            const choice = await showConflictDialog();
            if (choice === 'overwrite') {
                out = await invoke('external_docs_write', {
                    docId: info.docId, content: String(content), expectedDigest: info.digest, overwrite: true
                });
            } else if (choice === 'reload') {
                const err = makeCancelError('reload');
                err.__mdgoConflictReload = true;
                throw err;
            } else {
                throw makeCancelError('用户取消保存');
            }
        }
        if (!out || !out.written) {
            throw new Error((out && out.error) || '保存原文件失败');
        }
        info.digest = out.digest || info.digest;
        info.size = out.size != null ? out.size : info.size;
        info.modifiedMs = out.modifiedMs != null ? out.modifiedMs : info.modifiedMs;
        if (['mmd', 'excalidraw', 'canvas'].includes(info.extension)) {
            info._nonEditorBaseline = comparableNonEditor(info, content);
        }
        return true;
    }
    async function reloadActiveDocumentAfterConflict() {
        const info = activeInfo();
        if (!info || reloadingAfterConflict) return;
        reloadingAfterConflict = true;
        try {
            markBufferCleanBecauseSavedElsewhere();
            const fresh = await reconnectInfo(info);
            if (fresh) await openExternalInfo(fresh, { forceReload: true });
        } finally {
            reloadingAfterConflict = false;
        }
    }

    /* -------------------- “另存入文档库” -------------------- */

    async function refreshTreeAfterImport(report) {
        const prevToggle = lastToggle;
        lastToggle = 'externalImport';
        try {
            await scanDashboardData(true);
            if (window.__exitTreeSearchIfActive && await window.__exitTreeSearchIfActive()) return;
            const rel = report && report.relativePath ? String(report.relativePath) : '';
            const parent = rel.includes('/') ? rel.slice(0, rel.lastIndexOf('/')) : '';
            if (window.TreeView) await window.TreeView.reconcileDirectory(parent);
        } finally {
            lastToggle = prevToggle;
        }
    }
    async function openSaveToLibrary() {
        const info = activeInfo();
        if (!info) return;
        if (!hasUsableLibrary()) {
            notify('请先打开文档库，再另存入库', 'warning', 3000);
            return;
        }
        if (typeof showSaveModal !== 'function') return;
        const sourceDocId = info.docId;
        const defaultName = info.name || pathBase(info.path);
        await showSaveModal({
            title: '另存入文档库',
            getDefaultFileName: () => defaultName,
            // 旧模态框会在点击目录时调用一次；真正落盘时 onSave 会重新取快照并覆盖这个占位值。
            getContent: () => {
                const snap = window.getExternalDocumentSnapshot ? window.getExternalDocumentSnapshot() : null;
                return snap == null ? '' : snap;
            },
            onSave: async (_dirHandle, dirPath, fileName) => {
                const cur = activeInfo();
                if (!cur || cur.docId !== sourceDocId) {
                    notify('当前文档已切换，请重新点击“另存入文档库”', 'warning', 3500);
                    return;
                }
                if (!fileName || !hasUsableLibrary()) {
                    notify('只能另存入当前已打开的文档库', 'warning', 3500);
                    return;
                }
                const content = window.getExternalDocumentSnapshot ? window.getExternalDocumentSnapshot() : null;
                let report = null;
                try {
                    report = await invoke('external_docs_import_to_library', {
                        docId: cur.docId,
                        libraryRoot: currentRootPath,
                        targetDir: dirPath || '',
                        fileName,
                        content: content,
                        overwrite: false
                    });
                } catch (e) {
                    const msg = String(e && e.message ? e.message : e);
                    if (/TARGET_EXISTS/.test(msg)) {
                        const ok = await showConfirmModalAsync('文件冲突', `目标位置已存在同名文件“${fileName}”，是否覆盖？`);
                        if (!ok) return;
                        try {
                            report = await invoke('external_docs_import_to_library', {
                                docId: cur.docId,
                                libraryRoot: currentRootPath,
                                targetDir: dirPath || '',
                                fileName,
                                content: content,
                                overwrite: true
                            });
                        } catch (e2) {
                            notify('✗ 另存入文档库失败：' + (e2 && e2.message ? e2.message : e2), 'error', 4500);
                            return;
                        }
                    } else {
                        notify('✗ 另存入文档库失败：' + msg, 'error', 4500);
                        return;
                    }
                }
                if (!report || !report.relativePath) return;
                notify(`✓ 已存入文档库：${report.relativePath}`, 'success', 3000);
                if (report.skippedAssets && report.skippedAssets.length && typeof console !== 'undefined') {
                    console.info('[external] 另存时未导入的引用资源:', report.skippedAssets);
                }
                // 用户已经确认把当前内容保存成了库内副本：切换时不再把外部缓冲当作“丢失的修改”。
                markBufferCleanBecauseSavedElsewhere();
                try {
                    await refreshTreeAfterImport(report);
                } catch (e) {
                    console.warn('[external] 另存后刷新文件树失败:', e);
                }
                try {
                    const opened = await openFileByPath(report.relativePath);
                    if (!opened) {
                        notify('库内副本已保存，但未能在文件树中定位到它，请手动刷新后打开', 'warning', 4500);
                    }
                } catch (e) {
                    notify('库内副本已保存，但打开失败：' + (e && e.message ? e.message : e), 'warning', 4500);
                }
            }
        });
    }

    /* -------------------- 入口：系统打开/拖到图标/拖入窗口 -------------------- */

    async function processPaths(paths) {
        if (!Array.isArray(paths) || !paths.length) return false;
        const unique = [];
        const seen = new Set();
        for (const p of paths) {
            if (!p) continue;
            const k = normCompare(p);
            if (seen.has(k)) continue;
            seen.add(k);
            unique.push(String(p));
        }
        const supported = [];
        let unsupportedCount = 0;
        for (const p of unique) {
            if (isSupportedExt(extOfPath(p))) supported.push(p);
            else unsupportedCount++;
        }
        if (!supported.length) {
            notify(`暂不支持打开这些文件（跳过 ${unique.length} 个）`, 'warning', 3500);
            return false;
        }
        let libraryOk = hasUsableLibrary();
        if (libraryOk) {
            try { libraryOk = await invoke('exists', { path: currentRootPath }); }
            catch (_) { libraryOk = false; }
        }
        if (!libraryOk) {
            pendingForLibrary.push(...supported);
            notify('请先打开一个文档库，打开后会自动继续本次打开', 'info', 4500);
            if (!document.querySelector('.open-panel')) {
                try { if (typeof openDir === 'function') openDir(); } catch (_) { }
            }
            return true;
        }
        let regs;
        try {
            regs = await invoke('external_docs_register', { paths: supported });
        } catch (e) {
            notify('登记文件失败：' + (e && e.message ? e.message : e), 'error', 4000);
            return false;
        }
        const entries = [];
        const skipErrors = [];
        for (let i = 0; i < supported.length; i++) {
            const reg = regs && regs[i];
            if (!reg || !reg.doc) {
                skipErrors.push((reg && reg.error) || '文件不可访问');
                continue;
            }
            const info = reg.doc;
            const rel = relativeToLibrary(info.path);
            if (rel && libraryVisibility(rel)) {
                entries.push({ info, libraryRel: rel });
            } else {
                entries.push({ info, libraryRel: null });
            }
        }
        if (!entries.length) {
            notify('未能打开：' + (skipErrors[0] || '文件不可访问'), 'warning', 3500);
            return false;
        }
        const first = entries[0];
        const libRels = entries.filter(x => x.libraryRel).map(x => x.libraryRel);
        const extInfos = entries.filter(x => !x.libraryRel).map(x => x.info);
        if (libRels.length) addLibraryRecords(libRels);
        const batch = {
            batchId: 'b-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8),
            tone: Math.floor(Math.random() * APP_TONES)
        };
        if (extInfos.length) addExternalRecords(extInfos, batch);
        const skipped = unsupportedCount + skipErrors.length;
        showOpenSummary(skipped, skipErrors);
        if (first.libraryRel) {
            try {
                const opened = await openFileByPath(first.libraryRel);
                if (!opened) notify('未能定位到文件：' + first.libraryRel, 'error', 3500);
                return !!opened;
            } catch (e) {
                notify('打开文件失败：' + (e && e.message ? e.message : e), 'error', 3500);
                return false;
            }
        }
        return await openExternalInfo(first.info, { fromBatch: true });
    }
    function showOpenSummary(skipped, errors) {
        if (!skipped) return;
        let reason = '';
        if (errors && errors.length) reason = '；' + errors[0];
        notify(`已打开受支持的文件，跳过 ${skipped} 个${reason}`, 'warning', 4200);
    }
    function queuePaths(paths) {
        intakeChain = intakeChain.then(() => processPaths(paths)).catch((e) => {
            console.error('[external] 处理打开请求失败:', e);
            notify('处理打开请求失败：' + (e && e.message ? e.message : e), 'error', 4000);
        });
        return intakeChain;
    }
    async function drainPending() {
        if (!appReady) return;
        let batches = [];
        try { batches = await invoke('external_docs_take_pending'); } catch (e) { console.warn('[external] 拉取待打开队列失败:', e); return; }
        if (!Array.isArray(batches) || !batches.length) return;
        const paths = [];
        for (const b of batches) if (b && Array.isArray(b.paths)) paths.push(...b.paths);
        if (paths.length) await queuePaths(paths);
    }
    function scheduleDrain(delay) {
        if (!appReady) return;
        clearTimeout(drainTimer);
        drainTimer = setTimeout(() => { drainTimer = null; drainPending(); }, delay == null ? 140 : delay);
    }
    function onLibraryReady() {
        patchHistory();
        if (!appReady) return;
        if (pendingForLibrary.length && hasUsableLibrary()) {
            const pending = pendingForLibrary.splice(0);
            queuePaths(pending);
        }
    }

    /* -------------------- 原生拖放 + 遮罩 + 专用接收区 -------------------- */

    function ensureOverlay() {
        let el = document.getElementById(DROP_OVERLAY_ID);
        if (el) return el;
        el = document.createElement('div');
        el.id = DROP_OVERLAY_ID;
        el.className = 'mdgo-external-drop-overlay';
        el.setAttribute('aria-hidden', 'true');
        el.innerHTML = '<div class="mdgo-external-drop-card"><div class="mdgo-external-drop-icon">⇩</div><div class="mdgo-external-drop-title"></div><div class="mdgo-external-drop-desc"></div></div>';
        document.body.appendChild(el);
        return el;
    }
    function hideDropOverlay() {
        const el = document.getElementById(DROP_OVERLAY_ID);
        if (el) el.classList.remove('is-visible', 'is-unsupported');
        overlayKind = '';
        overlayPaths = [];
    }
    function classifyDrop(paths, clientX, clientY) {
        let el = null;
        try { el = document.elementFromPoint(clientX, clientY); } catch (_) { }
        const supported = (paths || []).filter(p => isSupportedExt(extOfPath(p)));
        if (!supported.length) return 'unsupported';
        const allImages = supported.length === paths.length && paths.every(p => /\.(png|jpe?g|gif|webp|bmp|svg|avif)$/i.test(p));
        if (!activeInfo() && allImages && el && el.closest('.monaco-editor') && currentEditor) return 'insert-images';
        const allRaw = supported.length === paths.length && paths.every(p => isRaw(extOfPath(p)));
        if (allRaw && paths.length === 1 && el && el.closest('#raw-dropzone') && typeof window.__mdgoRawAcceptFile === 'function') return 'raw';
        return 'open';
    }
    function showDropOverlay(kind, paths) {
        const el = ensureOverlay();
        const title = el.querySelector('.mdgo-external-drop-title');
        const desc = el.querySelector('.mdgo-external-drop-desc');
        overlayKind = kind;
        overlayPaths = paths || [];
        el.classList.toggle('is-unsupported', kind === 'unsupported');
        if (kind === 'unsupported') {
            title.textContent = '这些文件暂不支持打开';
            desc.textContent = '松开不会打开；请选择当前 mdgo 支持的文件类型';
        } else if (kind === 'insert-images') {
            title.textContent = `松开以插入 ${paths.length} 张图片`;
            desc.textContent = '使用编辑器原有的图片插入动作，不改变当前文档类型';
        } else if (kind === 'raw') {
            title.textContent = '松开以在 RAW 工具中查看';
            desc.textContent = '交给 RAW 工具箱处理，不加入文档历史';
        } else {
            title.textContent = `松开以打开 ${paths.length} 个文件`;
            desc.textContent = allLookLibrary(paths) ? '已在文档库中的文件按库内逻辑打开，只显示第一个' : '库外文件从原位置读写；修改写回原文件，不进入知识库索引';
        }
        el.classList.add('is-visible');
    }
    function allLookLibrary(paths) {
        if (!hasUsableLibrary()) return false;
        return paths.every(p => { const r = relativeToLibrary(p); return !!(r && libraryVisibility(r)); });
    }
    function handleDragPayload(payload, fallbackPaths) {
        if (!payload || !payload.type) return;
        const dpr = window.devicePixelRatio || 1;
        const pos = payload.position || {};
        const x = (pos.x != null ? pos.x : -1) / dpr;
        const y = (pos.y != null ? pos.y : -1) / dpr;
        if (payload.type === 'enter') {
            const paths = payload.paths || fallbackPaths || [];
            showDropOverlay(classifyDrop(paths, x, y), paths);
        } else if (payload.type === 'over') {
            if (!overlayKind) return;
            const kind = classifyDrop(overlayPaths, x, y);
            if (kind !== overlayKind) showDropOverlay(kind, overlayPaths);
        } else if (payload.type === 'leave') {
            hideDropOverlay();
        } else if (payload.type === 'drop') {
            const paths = payload.paths || overlayPaths || [];
            const kind = classifyDrop(paths, x, y);
            hideDropOverlay();
            if (kind === 'unsupported') {
                notify(`暂不支持拖入的文件（${paths.length} 个）`, 'warning', 3000);
                return;
            }
            if (kind === 'insert-images') {
                insertImagePaths(paths);
                return;
            }
            if (kind === 'raw') {
                acceptRawPath(paths[0]);
                return;
            }
            queuePaths(paths);
        }
    }
    async function fileFromLocalPath(path) {
        const raw = await invoke('read_file_binary', { path });
        const name = pathBase(path);
        const ext = extOfPath(name);
        const mime = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp', svg: 'image/svg+xml', avif: 'image/avif' }[ext] || '';
        return new File([new Uint8Array(raw)], name, mime ? { type: mime } : undefined);
    }
    async function insertImagePaths(paths) {
        try {
            if (!currentEditor || !currentEditor.__mdImageInsert) {
                notify('当前编辑器不支持图片插入，文件将按普通方式打开', 'info', 2500);
                queuePaths(paths);
                return;
            }
            const files = [];
            for (const p of paths) files.push(await fileFromLocalPath(p));
            await currentEditor.__mdImageInsert.insertFiles(files, { source: 'drop' });
        } catch (e) {
            notify('插入图片失败：' + (e && e.message ? e.message : e), 'error', 3500);
        }
    }
    async function acceptRawPath(path) {
        try {
            if (typeof window.__mdgoRawAcceptFile !== 'function') {
                notify('RAW 工具入口未就绪，已按普通库外文档处理', 'info', 2500);
                queuePaths([path]);
                return;
            }
            window.__mdgoRawAcceptFile(await fileFromLocalPath(path));
        } catch (e) {
            notify('打开 RAW 文件失败：' + (e && e.message ? e.message : e), 'error', 3500);
        }
    }
    function installNativeDrag() {
        const tauri = window.__TAURI__;
        if (!tauri) return;
        try {
            const win = tauri.webviewWindow && tauri.webviewWindow.getCurrentWebviewWindow
                ? tauri.webviewWindow.getCurrentWebviewWindow() : null;
            if (win && typeof win.onDragDropEvent === 'function') {
                Promise.resolve(win.onDragDropEvent((event) => {
                    handleDragPayload(event && event.payload, event && event.payload && event.payload.paths);
                })).then(fn => { dragUnlisten = fn; }).catch(err => console.warn('[external] 原生拖放监听失败:', err));
                return;
            }
        } catch (e) {
            console.warn('[external] 获取当前 WebviewWindow 失败:', e);
        }
        try {
            const listen = tauri.event && tauri.event.listen;
            if (!listen) return;
            Promise.all([
                listen('tauri://drag-enter', e => handleDragPayload({ type: 'enter', ...(e.payload || {}) })),
                listen('tauri://drag-over', e => handleDragPayload({ type: 'over', ...(e.payload || {}) })),
                listen('tauri://drag-leave', () => handleDragPayload({ type: 'leave' })),
                listen('tauri://drag-drop', e => handleDragPayload({ type: 'drop', ...(e.payload || {}) }))
            ]).then(fns => { dragUnlisten = () => fns.forEach(fn => { try { fn(); } catch (_) { } }); });
        } catch (e) {
            console.warn('[external] 注册拖放事件失败:', e);
        }
    }

    /* -------------------- 按钮和初始化 -------------------- */

    function ensureSaveToLibraryButton() {
        let btn = document.getElementById(SAVE_TO_LIBRARY_BTN_ID);
        if (btn) return btn;
        const host = document.getElementById('external-doc-controls') || document.getElementById('top-right-controls');
        if (!host) return null;
        btn = document.createElement('button');
        btn.id = SAVE_TO_LIBRARY_BTN_ID;
        btn.type = 'button';
        btn.className = 'btn btn-success btn-sm';
        btn.textContent = '另存入文档库';
        btn.title = '把当前库外文档另存为文档库内副本（不移动原文件）';
        btn.style.display = 'none';
        btn.addEventListener('click', () => { openSaveToLibrary().catch(err => notify('另存入文档库失败：' + (err && err.message ? err.message : err), 'error', 4000)); });
        host.appendChild(btn);
        return btn;
    }
    function syncControls() {
        const btn = ensureSaveToLibraryButton();
        const info = activeInfo();
        if (!btn) return;
        const host = document.getElementById('external-doc-controls');
        if (!host) {
            btn.style.display = 'none';
            return;
        }
        // 已知自带按钮行的查看器：把按钮接在该行末尾（当前为 MMD 的 Mermaid 工具栏，
        // 排在“演示”按钮之后）。其余情况统一放入右上角按钮栏末尾的独立槽位；
        // 绝不把整个 #top-right-controls 强行设为可见，否则会带出上一个视图遗留的按钮。
        let targetHost = host;
        let inViewerToolbar = false;
        if (info) {
            const ext = String(info.extension || extOfPath(info.name || info.path) || '').toLowerCase();
            const mermaidToolbar = document.querySelector('#mermaid-toolbar .mermaid-toolbar-right');
            const mermaidView = document.getElementById('mermaid-app-container');
            if (ext === 'mmd' && mermaidToolbar && mermaidView && mermaidView.style.display !== 'none') {
                targetHost = mermaidToolbar;
                inViewerToolbar = true;
            }
        }
        if (btn.parentElement !== targetHost) targetHost.appendChild(btn);
        btn.style.display = info ? 'inline-flex' : 'none';
        btn.classList.toggle('external-doc-save-in-toolbar', !!(info && inViewerToolbar));
        host.style.display = (info && !inViewerToolbar) ? 'inline-flex' : 'none';
    }
    async function onAppReady() {
        appReady = true;
        patchHistory();
        syncControls();
        scheduleDrain(0);
    }
    function listenOpenAvailable() {
        try {
            const listen = window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen;
            if (!listen) return;
            listen('external-docs:open-available', () => {
                scheduleDrain(140);
            }).then(fn => { unlistenOpenAvailable = fn; }).catch(() => { });
        } catch (_) { }
    }
    function start() {
        if (started) return;
        started = true;
        ensureSaveToLibraryButton();
        installNativeDrag();
        listenOpenAvailable();
        if (window.__mdgoAppReady) { appReady = true; patchHistory(); scheduleDrain(0); }
        else window.addEventListener('mdgo:app-ready', onAppReady, { once: true });
    }
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
    else start();

    window.__mdgoExternalDocs = {
        getActiveInfo: activeInfo,
        resolveAssetPath: resolveAssetPath,
        saveHandle: saveHandle,
        afterExternalOpened: afterExternalOpened,
        deactivateContext: deactivateContext,
        syncControls: syncControls,
        reloadActiveDocumentAfterConflict: reloadActiveDocumentAfterConflict,
        guardUnsavedBeforeLeave: guardUnsavedBeforeLeave,
        hasUnsavedExternalChanges: hasUnsavedExternalChanges,
        onLibraryReady: onLibraryReady,
        processPaths: (paths) => queuePaths(paths),
        isEditableExternal: isEditableExternal,
        _test: {
            extOfPath, normCompare, resolveAssetPath, isSupportedExt, relativeToLibrary, libraryVisibility
        }
    };
})();
