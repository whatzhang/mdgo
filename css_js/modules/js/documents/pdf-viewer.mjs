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
    selection: null,
    selectionToolbar: null,
    selectionStyle: null,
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
        try {
            const range = sel.rangeCount ? sel.getRangeAt(0) : null;
            const rects = range ? Array.from(range.getClientRects()).filter(r => r.width > 0 && r.height > 0) : [];
            rect = rects[rects.length - 1] || (range ? range.getBoundingClientRect() : null);
        } catch (_) { /* ignore */ }
        return { text, page, rect };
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
    if (state.selectionToolbar) state.selectionToolbar.style.display = 'none';
}

function refreshAssistantSelectionHint() {
    const ctx = getAgentContext();
    window.__mdgoCurrentPdfAgentContext = ctx;
    try {
        if (typeof window.refreshDocQaSelectionHint === 'function') window.refreshDocQaSelectionHint();
    } catch (_) { /* ignore */ }
}

function updateSelectionToolbar() {
    const toolbar = state.selectionToolbar;
    if (!toolbar || !state.iframe) return;
    if (state.isExternal) {
        state.selection = null;
        hideSelectionToolbar();
        return;
    }
    const sel = getSelectionInfo();
    if (!sel) {
        state.selection = null;
        hideSelectionToolbar();
        return;
    }
    state.selection = { text: sel.text, page: sel.page };
    toolbar.style.display = 'flex';
    const rect = sel.rect;
    if (rect) {
        const tw = toolbar.offsetWidth || 236;
        const th = toolbar.offsetHeight || 32;
        const win = state.iframe.contentWindow;
        const vw = Number(win?.innerWidth) || 900;
        const vh = Number(win?.innerHeight) || 600;
        let left = rect.left + rect.width / 2 - tw / 2;
        left = Math.max(8, Math.min(left, vw - tw - 8));
        let top = rect.top - th - 8;
        if (top < 8) top = rect.bottom + 8;
        top = Math.max(8, Math.min(top, vh - th - 8));
        toolbar.style.left = `${Math.round(left)}px`;
        toolbar.style.top = `${Math.round(top)}px`;
    }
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

    const style = doc.createElement('style');
    style.id = 'mdgo-pdf-selection-style';
    style.textContent = `
      .mdgo-pdf-selection-toolbar { position:fixed; z-index:2147483646; display:none; align-items:center; gap:5px;
        padding:5px; border-radius:8px; background:#0f172a; color:#fff; box-shadow:0 8px 24px rgba(15,23,42,.3);
        font-family: system-ui, -apple-system, "Segoe UI", sans-serif; font-size:12px; line-height:1.3; }
      .mdgo-pdf-selection-toolbar button { border:1px solid rgba(255,255,255,.2); background:#fff; color:#1f2937;
        border-radius:6px; padding:5px 9px; cursor:pointer; font:inherit; white-space:nowrap; }
      .mdgo-pdf-selection-toolbar button:hover { background:#e8f0fe; color:#1d4ed8; }
      .mdgo-pdf-selection-toolbar button.primary { background:#2563eb; border-color:#2563eb; color:#fff; }
      .mdgo-pdf-selection-toolbar button.primary:hover { background:#1d4ed8; color:#fff; }
    `;
    doc.head.appendChild(style);
    state.selectionStyle = style;

    const toolbar = doc.createElement('div');
    toolbar.className = 'mdgo-pdf-selection-toolbar';
    toolbar.setAttribute('role', 'toolbar');
    toolbar.setAttribute('aria-label', 'PDF 选区操作');
    const mk = (act, label, cls) => {
        const b = doc.createElement('button');
        b.type = 'button';
        b.dataset.mdgoPdfSelection = act;
        if (cls) b.className = cls;
        b.textContent = label;
        toolbar.appendChild(b);
    };
    mk('ask', '问小助手');
    mk('agent', '问主 Agent');
    mk('copy', '复制');
    toolbar.addEventListener('mousedown', e => e.preventDefault());
    toolbar.addEventListener('click', async e => {
        const btn = e.target.closest?.('button[data-mdgo-pdf-selection]');
        if (!btn) return;
        const sel = state.selection || getSelectionInfo();
        if (!sel) { toast('没有可用的选区', 'info'); return; }
        const act = btn.dataset.mdgoPdfSelection;
        if (act === 'ask') {
            try {
                hideSelectionToolbar();
                if (typeof window.openDocQA === 'function') await window.openDocQA(sel.text);
            } catch (err) { console.warn('[mdgo-pdf] 打开文件小助手失败', err); }
            return;
        }
        if (act === 'agent') {
            const snapshot = getAgentContext();
            hideSelectionToolbar();
            try {
                if (typeof window.openAiChat === 'function') await window.openAiChat();
                const input = document.getElementById('chat-input');
                if (input) {
                    input.value = `关于当前 PDF 第 ${sel.page} 页的这段内容：\n> ${sel.text.replace(/\n/g, '\n> ')}\n\n`;
                    input.focus();
                    input.setSelectionRange(input.value.length, input.value.length);
                    input.dispatchEvent(new Event('input', { bubbles: true }));
                    if (snapshot) window.__mdgoCurrentPdfAgentContext = snapshot;
                    toast('已填入主 Agent 输入框，发送后主 Agent 将自动绑定当前 PDF', 'info');
                }
            } catch (err) { toast('打开主 Agent 失败：' + (err?.message || err), 'error'); }
            return;
        }
        if (act === 'copy') {
            try {
                await navigator.clipboard.writeText(sel.text);
                toast('已复制', 'success');
            } catch (_) { toast('复制失败', 'error'); }
        }
    });
    doc.body.appendChild(toolbar);
    state.selectionToolbar = toolbar;
    state.selection = null;

    let timer = 0;
    const schedule = () => {
        clearTimeout(timer);
        timer = setTimeout(updateSelectionToolbar, 80);
    };
    doc.addEventListener('mouseup', () => setTimeout(schedule, 0), true);
    doc.addEventListener('keyup', schedule, true);
    doc.addEventListener('selectionchange', schedule, true);
    win.addEventListener('scroll', hideSelectionToolbar, true);

    // 通知文件小助手：当前页/选区已改变，刷新选区提示。
    try {
        const app = getApp();
        const cleanup = app?.eventBus?.on?.('pagechanging', () => {
            state.page = currentPage();
            refreshAssistantSelectionHint();
            hideSelectionToolbar();
        });
        if (typeof cleanup === 'function') state.pageListenerCleanup = cleanup;
    } catch (_) { /* ignore */ }

    schedule();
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
    state.pageListenerCleanup = null;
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
    state.selectionToolbar = null;
    state.selectionStyle = null;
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

function startPdfDocumentRegistration(serial) {
    if (state.isExternal || !state.relPath || !state.rootPath) return;
    const dirPath = state.rootPath;
    const relPath = state.relPath;
    // 文档身份/引用元数据不参与首屏展示，后台登记，避免阻塞查看器加载。
    void (async () => {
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
            if (serial !== state.openSeq) return;
            state.doc = doc;
            refreshAssistantSelectionHint();
        } catch (e) {
            console.warn('[mdgo-pdf] 文档注册失败（不阻断官方 PDF 查看）', e);
        }
    })();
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

    // 文件小助手 Citations 依赖文档身份；内部 PDF 打开时后台登记，不阻塞首屏。
    startPdfDocumentRegistration(serial);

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
    isActive: () => !!window.__mdgoPdfViewerActive,
};
