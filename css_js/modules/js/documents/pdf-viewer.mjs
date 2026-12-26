/**
 * MDGO PDF 页面：只做官方 PDF.js viewer 的宿主桥接。
 *
 * 页面渲染、工具栏、侧栏、查找、缩放、下载/打印、官方批注编辑与表单
 * 全部由项目内同版本的 pdfjs-viewer/web/viewer.html 提供，本模块不再实现
 * 自建 PDF 工具栏、批注层或人工批注 UI。
 *
 * 桥接职责仅包括：
 * - 把当前文件以同源 Blob URL 交给官方 viewer（官方 viewer 会校验 file origin）；
 * - 提供 MDGO 现有的页面定位 / 选区追问 / 文件小助手上下文入口；
 * - 为内部 PDF 调用文档注册/变更接口，保留 Citation 文档身份。
 */
const VIEWER_PATH = './pdfjs-viewer/web/viewer.html';

const state = {
    host: null,
    iframe: null,
    stage: null,
    loadingEl: null,
    blobUrl: null,
    fileName: '',
    relPath: '',
    absPath: '',
    rootPath: '',
    isExternal: false,
    doc: null,
    page: 1,
    openSeq: 0,
    docRegistrationSeq: 0,
    annotationBusy: false,
    selection: null,
    boundWindow: null,
    pageListenerCleanup: null,
};

function delay(ms) {
    return new Promise(resolve => setTimeout(resolve, ms));
}

function toast(message, type) {
    try { window.showNotification?.(message, type || 'info'); } catch (_) { /* ignore */ }
}

function basename(path) {
    return String(path || '').replace(/\\/g, '/').split('/').pop() || 'PDF';
}

function createPdfLoading() {
    const loading = document.createElement('div');
    loading.className = 'mdgo-pdf-loading';
    loading.setAttribute('role', 'status');
    loading.setAttribute('aria-live', 'polite');
    const spinner = document.createElement('span');
    spinner.className = 'mdgo-pdf-spinner';
    spinner.setAttribute('aria-hidden', 'true');
    const text = document.createElement('span');
    text.textContent = '正在加载中…';
    loading.append(spinner, text);
    return loading;
}

function showHostLoading(host) {
    if (!host) return;
    host.innerHTML = '';
    host.appendChild(createPdfLoading());
}

function tauriInvoke(cmd, args) {
    const fn = window.__TAURI__?.core?.invoke;
    if (typeof fn !== 'function') return Promise.reject(new Error('当前环境未连接到 Tauri'));
    return fn(cmd, args);
}

function getHost() {
    return document.getElementById('content-main') || document.querySelector('.content-main');
}

function getApp() {
    try {
        return state.iframe?.contentWindow?.PDFViewerApplication || null;
    } catch (_) {
        return null;
    }
}

function currentPage() {
    try {
        const app = getApp();
        const page = Number(app?.page);
        if (Number.isInteger(page) && page > 0) return page;
    } catch (_) { /* ignore */ }
    return Number(state.page) || 1;
}

function getSelectionInfo() {
    if (!state.iframe) return null;
    try {
        const win = state.iframe.contentWindow;
        const sel = win?.getSelection?.();
        const text = String(sel?.toString?.() || '').replace(/\r\n/g, '\n').trim();
        if (!text) return null;
        const app = getApp();
        let page = 0;
        let node = sel.anchorNode;
        if (node?.nodeType === Node.TEXT_NODE) node = node.parentElement;
        try {
            if (node?.closest?.('input, textarea, select, [contenteditable="true"]')) return null;
        } catch (_) { /* ignore */ }
        try {
            const pageEl = node?.closest?.('.page');
            page = Number(pageEl?.dataset?.pageNumber) || 0;
        } catch (_) { /* ignore */ }
        if (!page) page = Number(app?.page) || Number(state.page) || 1;
        let rect = null;
        let range = null;
        try {
            range = sel.rangeCount ? sel.getRangeAt(0) : null;
            const rects = range ? Array.from(range.getClientRects()).filter(r => r.width > 0 && r.height > 0) : [];
            rect = rects[rects.length - 1] || (range ? range.getBoundingClientRect() : null);
        } catch (_) { /* ignore */ }
        return { text, page, rect, range: range ? range.cloneRange() : null };
    } catch (_) {
        return null;
    }
}

function getAgentContext() {
    if (!window.__mdgoPdfViewerActive || !state.doc) return null;
    const app = getApp();
    const sel = getSelectionInfo();
    const page = currentPage();
    return {
        relPath: state.relPath,
        docId: state.doc.doc_id,
        versionId: state.doc.current_version_id,
        fileHash: state.doc.current_file_hash,
        contentFingerprint: state.doc.current_content_fingerprint,
        page,
        pageCount: Number(state.doc.page_count) || Number(app?.pagesCount) || 0,
        selection: sel ? { text: sel.text, page: sel.page } : null,
    };
}

function hideSelectionToolbar() {
    try { window.MdgoPdfSelectionToolbar?.hide?.(); } catch (_) { /* ignore */ }
}

function refreshAssistantSelectionHint() {
    const ctx = getAgentContext();
    window.__mdgoCurrentPdfAgentContext = ctx;
    try {
        if (typeof window.refreshDocQaSelectionHint === 'function') window.refreshDocQaSelectionHint();
    } catch (_) { /* ignore */ }
}

function updateSelectionToolbar() {
    if (!state.iframe || state.annotationBusy) {
        hideSelectionToolbar();
        return;
    }
    if (state.isExternal) {
        state.selection = null;
        hideSelectionToolbar();
        return;
    }
    const sel = getSelectionInfo();
    if (!sel || !sel.range) {
        state.selection = null;
        hideSelectionToolbar();
        return;
    }
    state.selection = { text: sel.text, page: sel.page, range: sel.range };
    try { window.MdgoPdfSelectionToolbar?.show?.(sel.range, sel.text); } catch (_) { /* ignore */ }
    refreshAssistantSelectionHint();
}

function installSelectionToolbar() {
    const iframe = state.iframe;
    let win;
    let doc;
    try {
        win = iframe.contentWindow;
        doc = iframe.contentDocument;
    } catch (_) {
        return;
    }
    if (!win || !doc || state.boundWindow === win) return;
    state.boundWindow = win;

    // iframe 文档允许自身滚动会在选区/浮层变化时出现外层滚动条并挤压页面宽度；
    // 真正的滚动只交给 PDF.js 内部的 #viewerContainer。
    const style = doc.createElement('style');
    style.id = 'mdgo-pdf-selection-style';
    style.textContent = 'html, body { overflow: hidden !important; }';
    doc.head.appendChild(style);
    state.selection = null;

    let timer = 0;
    const schedule = () => {
        clearTimeout(timer);
        timer = setTimeout(updateSelectionToolbar, 80);
    };
    doc.addEventListener('mouseup', () => setTimeout(schedule, 0), true);
    doc.addEventListener('keyup', schedule, true);
    doc.addEventListener('selectionchange', schedule, true);
    doc.addEventListener('mousedown', hideSelectionToolbar, true);
    // PDF 位于 iframe 中，主页面全局的 contextmenu 拦截不会作用于这里；
    // 与 Markdown 保持一致，禁用浏览器默认右键菜单并保留当前选区工具栏。
    doc.addEventListener('contextmenu', (e) => {
        e.preventDefault();
        e.stopPropagation();
        updateSelectionToolbar();
    }, true);
    win.addEventListener('scroll', hideSelectionToolbar, true);

    // 通知文件小助手：当前页/选区已改变，刷新选区提示。
    try {
        const app = getApp();
        const cleanup = app?.eventBus?.on?.('pagechanging', () => {
            state.page = currentPage();
            state.selection = null;
            refreshAssistantSelectionHint();
            hideSelectionToolbar();
        });
        if (typeof cleanup === 'function') state.pageListenerCleanup = cleanup;
    } catch (_) { /* ignore */ }

    schedule();
}

/* ===== PDF.js 原生高亮 / 评论（标注） / 清除 ===== */

const PDF_ANNOTATION_MODE = { NONE: 0, HIGHLIGHT: 9 };

function getAnnotationManager() {
    try {
        return getApp()?.pdfViewer?._layerProperties?.annotationEditorUIManager || null;
    } catch (_) {
        return null;
    }
}

function listAnnotationEditors(uiManager) {
    const app = getApp();
    const count = Number(app?.pagesCount) || 0;
    const editors = [];
    if (!uiManager || typeof uiManager.getEditors !== 'function') return editors;
    for (let pageIndex = 0; pageIndex < count; pageIndex++) {
        try {
            for (const editor of uiManager.getEditors(pageIndex)) editors.push(editor);
        } catch (_) { /* ignore */ }
    }
    return editors;
}

function annotationEditorKey(editor) {
    return String(editor?.uid ?? editor?.id ?? '');
}

function restorePdfSelection(snapshot) {
    const win = state.iframe?.contentWindow;
    const range = snapshot?.range;
    if (!win || !range || !range.commonAncestorContainer?.isConnected) return false;
    try {
        const nextRange = range.cloneRange();
        const selection = win.getSelection();
        selection.removeAllRanges();
        selection.addRange(nextRange);
        return !selection.isCollapsed;
    } catch (_) {
        return false;
    }
}

async function waitForPdfEditor(uiManager, beforeIds, timeoutMs = 2500) {
    const start = Date.now();
    while (Date.now() - start < timeoutMs) {
        const editor = listAnnotationEditors(uiManager).find(item => !beforeIds.has(annotationEditorKey(item)));
        if (editor) return editor;
        await delay(30);
    }
    return null;
}

async function setPdfAnnotationMode(uiManager, mode, timeoutMs = 2000) {
    if (uiManager?.getMode?.() === mode) return;
    const app = getApp();
    if (!app?.eventBus || !uiManager) throw new Error('PDF 标注组件不可用');
    await new Promise((resolve, reject) => {
        let settled = false;
        let cleanup = null;
        let timer = 0;
        const finish = (error) => {
            if (settled) return;
            settled = true;
            if (typeof cleanup === 'function') cleanup();
            clearTimeout(timer);
            if (error) reject(error);
            else resolve();
        };
        try {
            cleanup = app.eventBus.on?.('annotationeditormodechanged', (evt) => {
                if (Number(evt?.mode) === mode) finish();
            });
        } catch (_) { /* ignore */ }
        timer = setTimeout(() => {
            finish(new Error(mode === PDF_ANNOTATION_MODE.HIGHLIGHT ? '无法进入 PDF 高亮模式' : '无法退出 PDF 高亮模式'));
        }, timeoutMs);
        app.eventBus.dispatch('switchannotationeditormode', { source: app, mode });
    });
}

async function deletePdfEditor(uiManager, editor) {
    try {
        uiManager.unselectAll?.();
        uiManager.setSelected(editor);
        // setSelected() 会异步创建编辑工具条；立即 delete 会让其回调落在已移除的工具栏上。
        await delay(320);
        uiManager.delete();
        await delay(40);
        return true;
    } catch (e) {
        console.warn('[mdgo-pdf] 删除 PDF 标注失败', e);
        return false;
    }
}

function getPdfHighlightEditorsInSelection(uiManager, range) {
    let rects = [];
    try {
        rects = Array.from(range.getClientRects()).filter(r => r.width > 0 && r.height > 0);
    } catch (_) { /* ignore */ }
    if (!rects.length) return [];
    return listAnnotationEditors(uiManager).filter((editor) => {
        const type = editor?.editorType;
        if (type !== 'highlight' && type !== PDF_ANNOTATION_MODE.HIGHLIGHT) return false;
        const divRect = editor?.div?.getBoundingClientRect?.();
        if (!divRect || divRect.width <= 0 || divRect.height <= 0) return false;
        return rects.some(r => r.left < divRect.right && r.right > divRect.left
            && r.top < divRect.bottom && r.bottom > divRect.top);
    });
}

function recordPdfAnnotationChange() {
    try {
        window.recordOperation?.(state.fileName, state.relPath, { key: '文本标注', color: '#6f25d7ff' });
    } catch (_) { /* ignore */ }
}

async function persistPdfAnnotations(serial = state.openSeq) {
    if (serial !== state.openSeq) throw new Error('PDF 已切换，已取消保存');
    const app = getApp();
    if (!app?.pdfDocument) throw new Error('PDF 文档未就绪');
    const absPath = state.absPath;
    if (!absPath) throw new Error('无法定位 PDF 源文件路径');
    // 清空本会话新建的标注后 annotationStorage 会为空，此时 PDF.js 推荐直接取
    // 原文档数据（saveDocument 会报警告）。原文件中的已有标注被清除时 storage 会
    // 保留 deleted 记录，仍走 saveDocument 写增量更新。
    const data = (app.pdfDocument.annotationStorage?.size || 0) === 0
        ? await app.pdfDocument.getData()
        : await app.pdfDocument.saveDocument();
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data || []);
    if (!bytes.length) throw new Error('PDF 保存结果为空');
    // saveDocument 期间用户可能切换文件：不能拿旧文档的字节写回新文件的路径。
    if (serial !== state.openSeq || state.absPath !== absPath) {
        throw new Error('PDF 已切换，已取消保存');
    }
    await tauriInvoke('write_file_binary', { path: absPath, content: Array.from(bytes) });
    if (serial !== state.openSeq) return;
    await startPdfDocumentRegistration(serial);
}

async function addPdfHighlight(snapshot, serial, uiManager) {
    if (!restorePdfSelection(snapshot)) throw new Error('选区已失效，请重新选择文本');
    // 让恢复选区产生的 selectionchange 在当前 NONE 模式下完成；否则切到高亮模式时
    // PDF.js 会把该选区当作“高亮工具下的新选择”自动落成一个普通高亮。
    await delay(120);
    if (serial !== state.openSeq) return false;
    let modeChanged = false;
    try {
        await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.HIGHLIGHT);
        modeChanged = true;
        if (serial !== state.openSeq) return false;
        // 进入编辑模式后 PDF.js 才会把原 PDF 已有的高亮反序列化为可编辑 editor；
        // 新 editor 的基线要在模式切换完成之后再取。
        const beforeIds = new Set(listAnnotationEditors(uiManager).map(annotationEditorKey));
        uiManager.highlightSelection('mdgo_selection_toolbar');
        const editor = await waitForPdfEditor(uiManager, beforeIds);
        if (!editor) throw new Error('未能创建高亮');
        await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE);
        modeChanged = false;
        await persistPdfAnnotations(serial);
        if (serial === state.openSeq) {
            toast('✓ 高亮已添加', 'success');
            recordPdfAnnotationChange();
        }
        return true;
    } finally {
        if (modeChanged && serial === state.openSeq) {
            try { await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE); } catch (_) { /* ignore */ }
        }
    }
}

async function addPdfAnnotation(snapshot, serial, uiManager) {
    if (!restorePdfSelection(snapshot)) throw new Error('选区已失效，请重新选择文本');
    await delay(120);
    if (serial !== state.openSeq) return false;
    const doc = state.iframe?.contentDocument;
    const dialog = doc?.getElementById('commentManagerDialog');
    let dialogClosed = false;
    const onDialogClosed = () => { dialogClosed = true; };
    dialog?.addEventListener?.('close', onDialogClosed, { once: true });
    let modeChanged = false;
    try {
        await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.HIGHLIGHT);
        modeChanged = true;
        if (serial !== state.openSeq) return false;
        const beforeIds = new Set(listAnnotationEditors(uiManager).map(annotationEditorKey));
        uiManager.commentSelection('mdgo_selection_toolbar');
        const editor = await waitForPdfEditor(uiManager, beforeIds);
        if (!editor) throw new Error('未能创建批注');
        // 等待 PDF.js 原生评论弹窗打开（用户也可能很快按 Ctrl+Enter 保存并关闭）。
        const start = Date.now();
        while (!dialogClosed && !dialog?.open && Date.now() - start < 3000) {
            if (serial !== state.openSeq) return false;
            await delay(40);
        }
        if (serial !== state.openSeq) return false;
        if (!dialogClosed && !dialog?.open) throw new Error('无法打开标注输入框');
        while (!dialogClosed && dialog?.open && serial === state.openSeq) await delay(80);
        dialog?.removeEventListener?.('close', onDialogClosed);
        if (serial !== state.openSeq) return false;
        await delay(80);
        const commentText = String(editor.comment?.text || '').trim();
        await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE);
        modeChanged = false;
        if (!commentText) {
            // 与 Markdown 的输入弹窗行为一致：取消输入时不留下标记。
            await deletePdfEditor(uiManager, editor);
            return false;
        }
        await persistPdfAnnotations(serial);
        if (serial === state.openSeq) {
            toast('✓ 批注已添加', 'success');
            recordPdfAnnotationChange();
        }
        return true;
    } finally {
        dialog?.removeEventListener?.('close', onDialogClosed);
        if (modeChanged && serial === state.openSeq) {
            try { await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE); } catch (_) { /* ignore */ }
        }
    }
}

async function clearPdfAnnotations(snapshot, serial, uiManager) {
    if (!restorePdfSelection(snapshot)) throw new Error('选区已失效，请重新选择文本');
    await delay(100);
    if (serial !== state.openSeq) return false;
    let modeChanged = false;
    try {
        // 原 PDF 中已保存的高亮只有在 annotation editor 启用后才会变成 editor。
        await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.HIGHLIGHT);
        modeChanged = true;
        if (serial !== state.openSeq) return false;
        const matches = getPdfHighlightEditorsInSelection(uiManager, snapshot.range);
        if (!matches.length) {
            toast('所选文本中未发现可清除的标记', 'info');
            return false;
        }
        let removed = 0;
        for (const editor of matches) {
            if (serial !== state.openSeq) return false;
            const exists = listAnnotationEditors(uiManager).includes(editor);
            if (exists && await deletePdfEditor(uiManager, editor)) removed++;
        }
        if (!removed) throw new Error('未能清除所选标注');
        await persistPdfAnnotations(serial);
        if (serial === state.openSeq) {
            toast(`✓ 已清除 ${removed} 处高亮/标注`, 'success');
            recordPdfAnnotationChange();
        }
        return true;
    } finally {
        if (modeChanged && serial === state.openSeq) {
            try { await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE); } catch (_) { /* ignore */ }
        }
    }
}

async function runSelectionAction(action) {
    if (!window.__mdgoPdfViewerActive) return false;
    if (!['highlight', 'annotation', 'clear'].includes(action)) return false;
    if (state.annotationBusy) {
        toast('正在保存 PDF 标注，请稍候…', 'info');
        return false;
    }
    const snapshot = state.selection;
    if (!snapshot?.text || !snapshot?.range) {
        toast('选区已失效，请重新选择文本', 'error');
        return false;
    }
    const uiManager = getAnnotationManager();
    if (!uiManager) {
        toast('PDF 标注组件不可用，请重新加载 PDF', 'error');
        return false;
    }
    const serial = state.openSeq;
    state.annotationBusy = true;
    hideSelectionToolbar();
    try {
        if (action === 'highlight') return await addPdfHighlight(snapshot, serial, uiManager);
        if (action === 'annotation') return await addPdfAnnotation(snapshot, serial, uiManager);
        return await clearPdfAnnotations(snapshot, serial, uiManager);
    } catch (e) {
        if (serial !== state.openSeq) return false;
        console.error('[mdgo-pdf] PDF 标注操作失败', e);
        toast('PDF 标注操作失败：' + (e?.message || e), 'error');
        return false;
    } finally {
        if (serial === state.openSeq) {
            try {
                if (uiManager.getMode?.() !== PDF_ANNOTATION_MODE.NONE) {
                    await setPdfAnnotationMode(uiManager, PDF_ANNOTATION_MODE.NONE);
                }
            } catch (_) { /* ignore */ }
            state.annotationBusy = false;
            state.selection = null;
            try {
                state.iframe?.contentWindow?.getSelection?.()?.removeAllRanges?.();
            } catch (_) { /* ignore */ }
            hideSelectionToolbar();
        }
    }
}

async function waitUntilReady(timeoutMs = 20000) {
    const start = Date.now();
    while (state.iframe && Date.now() - start < timeoutMs) {
        try {
            const app = getApp();
            if (app?.pdfDocument && app?.pdfViewer && Number(app.pdfViewer.pagesCount) > 0) {
                state.page = currentPage();
                installSelectionToolbar();
                return true;
            }
        } catch (_) { /* ignore */ }
        await delay(60);
    }
    return false;
}

async function waitForFirstPageRendered(timeoutMs = 3000) {
    const start = Date.now();
    while (state.iframe && Date.now() - start < timeoutMs) {
        try {
            const pageView = getApp()?.pdfViewer?.getPageView?.(0);
            // PDFPageView.renderingState: 0 INITIAL / 1 RUNNING / 2 PAUSED / 3 FINISHED
            if (pageView?.renderingState === 3) return true;
        } catch (_) { /* ignore */ }
        await delay(30);
    }
    return false;
}

function resetInitialViewerScroll() {
    try {
        const doc = state.iframe?.contentDocument;
        const container = doc?.getElementById('viewerContainer');
        if (!container) return;
        container.scrollTop = 0;
        container.scrollLeft = 0;
        const raf = state.iframe?.contentWindow?.requestAnimationFrame;
        if (typeof raf === 'function') {
            raf(() => {
                try {
                    if (state.iframe?.contentDocument === doc) container.scrollTop = 0;
                } catch (_) { /* ignore */ }
            });
        }
    } catch (_) { /* ignore */ }
}

async function closeViewerNow() {
    state.openSeq++;
    state.docRegistrationSeq++;
    state.annotationBusy = false;
    state.pageListenerCleanup = null;
    try { window.MdgoPdfSelectionToolbar?.hide?.(); } catch (_) { /* ignore */ }
    try {
        const app = getApp();
        if (app && typeof app.close === 'function') try { await app.close(); } catch (_) { /* ignore */ }
    } catch (_) { /* ignore */ }
    try {
        const stage = state.stage || state.iframe?.closest('.mdgo-pdf-stage');
        if (stage) stage.remove();
        else state.iframe?.remove();
        if (stage && state.host) state.host.classList.remove('mdgo-pdf-host');
    } catch (_) { /* ignore */ }
    if (state.blobUrl) {
        try { URL.revokeObjectURL(state.blobUrl); } catch (_) { /* ignore */ }
        state.blobUrl = null;
    }
    state.iframe = null;
    state.stage = null;
    state.loadingEl = null;
    state.boundWindow = null;
    state.selection = null;
    state.doc = null;
    state.fileName = '';
    state.relPath = '';
    state.absPath = '';
    state.rootPath = '';
    state.isExternal = false;
    window.__mdgoPdfViewerActive = false;
    window.__mdgoCurrentPdfAgentContext = null;
}

async function startPdfDocumentRegistration(serial) {
    if (state.isExternal || !state.relPath || !state.rootPath) return;
    const dirPath = state.rootPath;
    const relPath = state.relPath;
    const registrationSerial = ++state.docRegistrationSeq;
    // 打开时只做后台登记，不阻塞首屏；标注保存后会等待它完成，确保随后马上向小助手提问时版本已同步。
    try {
        let opened = await tauriInvoke('pdf_document_open', { dirPath, relPath });
        let doc = opened?.document || null;
        if (opened?.pending_change) {
            try {
                const applied = await tauriInvoke('pdf_document_apply_change', { dirPath, relPath });
                if (applied?.document) doc = applied.document;
            } catch (e) {
                console.warn('[mdgo-pdf] 自动确认文档变更失败（不影响 PDF 查看）', e);
            }
        }
        if (serial !== state.openSeq || registrationSerial !== state.docRegistrationSeq) return;
        state.doc = doc;
        refreshAssistantSelectionHint();
    } catch (e) {
        console.warn('[mdgo-pdf] 文档注册失败（不阻断官方 PDF 查看）', e);
    }
}

async function openViewer(args = {}) {
    await closeViewerNow();
    const serial = ++state.openSeq;
    const host = getHost();
    if (!host) throw new Error('找不到 PDF 挂载容器 #content-main');

    state.host = host;
    state.fileName = args.fileName || basename(args.relPath) || 'PDF';
    state.relPath = args.relPath || '';
    state.absPath = args.absPath || '';
    state.rootPath = args.rootPath || '';
    state.isExternal = !!args.isExternal;
    state.page = 1;
    state.doc = null;

    // 先挂加载过渡层：后续 PDF 读取/解析与查看器初始化都在其下方进行。
    host.classList.add('mdgo-pdf-host');
    host.scrollTop = 0;
    host.innerHTML = '';
    const stage = document.createElement('div');
    stage.className = 'mdgo-pdf-stage';
    stage.dataset.mdgoPdfStage = '1';
    const loading = createPdfLoading();
    stage.appendChild(loading);
    host.appendChild(stage);
    state.stage = stage;
    state.loadingEl = loading;

    // PDF 小助手的变更校验与按页读取依赖文档身份；打开时后台登记，不阻塞首屏。
    void startPdfDocumentRegistration(serial);

    let fileUrl = '';
    const assetUrl = typeof args.assetUrl === 'string' ? args.assetUrl.trim() : '';
    const canUseAssetUrl = /^(?:asset:\/\/localhost\/|https?:\/\/asset\.localhost\/)/.test(assetUrl);
    if (canUseAssetUrl) {
        // Tauri asset 地址直接交给 PDF.js 读取，避免整份文件经 IPC 传输并创建 Blob。
        fileUrl = assetUrl;
    } else {
        let blob;
        try {
            if (args.fallbackFile && typeof args.fallbackFile.arrayBuffer === 'function') {
                blob = args.fallbackFile;
            } else {
                if (!state.absPath) throw new Error('无法定位 PDF 源文件路径');
                const raw = await tauriInvoke('read_file_binary', { path: state.absPath });
                blob = new Blob([new Uint8Array(raw || [])], { type: 'application/pdf' });
            }
        } catch (e) {
            throw new Error('读取 PDF 文件失败：' + (e?.message || e));
        }
        if (serial !== state.openSeq) return false;
        state.blobUrl = URL.createObjectURL(blob);
        fileUrl = state.blobUrl;
    }
    if (serial !== state.openSeq) return false;

    const viewerUrl = new URL(VIEWER_PATH, document.baseURI).href;
    const src = `${viewerUrl}?file=${encodeURIComponent(fileUrl)}#page=1`;

    const iframe = document.createElement('iframe');
    iframe.id = 'mdgo-pdf-official-viewer';
    iframe.className = 'mdgo-pdf-official-viewer';
    iframe.title = state.fileName;
    iframe.style.cssText = 'display:block;width:100%;height:100%;border:0;background:#f1f3f5;';
    stage.insertBefore(iframe, loading);
    state.iframe = iframe;
    window.__mdgoPdfViewerActive = true;
    iframe.src = src;

    const ready = await waitUntilReady(25000);
    if (serial !== state.openSeq) return false;
    if (!ready) {
        await closeViewerNow();
        throw new Error('PDF 查看器加载超时');
    }
    await waitForFirstPageRendered(3000);
    if (serial !== state.openSeq) return false;
    installSelectionToolbar();
    resetInitialViewerScroll();
    if (state.loadingEl) {
        state.loadingEl.remove();
        state.loadingEl = null;
    }
    return true;
}

async function closeViewer() {
    await closeViewerNow();
}

async function waitForFileName(fileName, timeoutMs = 15000) {
    if (!fileName) return await waitUntilReady(timeoutMs);
    const target = String(fileName).replace(/\\/g, '/').split('/').pop().toLowerCase();
    const start = Date.now();
    while (true) {
        const current = String(state.fileName || '').replace(/\\/g, '/').split('/').pop().toLowerCase();
        if (window.__mdgoPdfViewerActive && current === target && await waitUntilReady(timeoutMs)) return true;
        if (Date.now() - start > timeoutMs) return false;
        await delay(60);
    }
}

function gotoPage(page) {
    const app = getApp();
    if (!app?.pdfDocument) return false;
    const n = Number(page);
    const total = Number(app.pagesCount) || 0;
    if (!Number.isInteger(n) || n < 1 || (total && n > total)) return false;
    try {
        app.page = n;
        state.page = n;
        installSelectionToolbar();
        return true;
    } catch (_) {
        return false;
    }
}

async function locate({ page, quote, fileName } = {}) {
    const ready = fileName ? await waitForFileName(fileName) : await waitUntilReady();
    if (!ready) return false;
    if (!gotoPage(page || 1)) return false;
    const query = String(quote || '').replace(/\s+/g, ' ').trim().slice(0, 500);
    if (query) {
        try {
            const app = getApp();
            app?.eventBus?.dispatch?.('find', {
                source: window,
                type: '',
                query,
                caseSensitive: false,
                entireWord: false,
                highlightAll: true,
                findPrevious: false,
                matchDiacritics: false,
            });
        } catch (e) {
            console.warn('[mdgo-pdf] 引用文本定位失败', e);
        }
    }
    return true;
}

window.MdPdfViewer = {
    open: openViewer,
    close: closeViewer,
    locate,
    waitUntilReady,
    waitForFileName,
    gotoPage,
    getAgentContext,
    runSelectionAction,
    isActive: () => !!window.__mdgoPdfViewerActive,
};
