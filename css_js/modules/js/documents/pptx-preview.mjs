/**
 * ===== PPT 只读预览（css_js/modules/js/documents/pptx-preview.mjs） =====
 *
 * 【职责】
 *   1. 按文件路径读取 .pptx/.pptm/.ppsx/.ppt，交给 pptx-vanilla-viewer 渲染；
 *   2. 自建极简顶栏（翻页/缩放/放映/导出/文本视图），不暴露库的编辑/保存/协作 UI；
 *   3. 导出 PDF（整份）与当前页 PNG：捕获库的浏览器下载 Blob，走 Tauri 保存对话框 + 写盘；
 *   4. 渲染失败/超大文件降级到现有 anydoc 文本预览（由 main.html 传入 onTextFallback）。
 *
 * 【约束】
 *   - 只在 Tauri 主链使用；不依赖 index.html / index_cdn.html。
 *   - 引擎/样式通过 `pptx-preview-engine.mjs` 动态 import，首屏不加载。
 *   - 不调用 viewer 的 save()/downloadPptx()；源文件永远只读。
 *
 * 【对外 API】window.MdPptxPreview = { mount, destroy, isActive, isExporting, showText, exportPdf, exportPng }
 */
const PPT_MAX_BYTES = 100 * 1024 * 1024;   // 与 MAX_FILE_SIZE 对齐
const PPT_WARN_BYTES = 50 * 1024 * 1024;   // 超过先二次确认
const PPT_EXPORT_ENABLED = true;           // 导出 kill switch：false 时只保留预览
const FETCH_TIMEOUT_MS = 30_000;
const EXPORT_PDF_TIMEOUT_MS = 5 * 60 * 1000;
const EXPORT_PNG_TIMEOUT_MS = 30_000;

let _gen = 0;
let _viewer = null;
let _host = null;
let _root = null;
let _stage = null;
let _ctrl = null;
let _exportCtrl = null;
let _fileName = '';
let _slideCount = 0;
let _current = 0;
let _zoom = 1;
let _ready = false;
let _exporting = false;
let _presenting = false;
let _textFallback = null;
let _lastArgs = null;
let _prevStyle = null;
let _successTimer = null;
let _presentObserver = null;
let _inkGuardDown = null;
let _inkGuardUp = null;
let _inkActive = false;
let _inkCooldownUntil = 0;
let _inkLastPos = null;
let _inkResetTimer = null;

/* ───────────────────────── 通用小工具 ───────────────────────── */

function notify(message, type = 'info') {
    try {
        if (typeof window.showNotification === 'function') {
            window.showNotification(message, type);
            return;
        }
    } catch (e) { /* 忽略 */ }
    console.log('[PPT]', message);
}

function baseName(name) {
    return String(name || '演示文稿').replace(/\.[^.]+$/, '');
}

function qs(selector) {
    return _root ? _root.querySelector(selector) : null;
}

/* ───────────────────────── 消息 / 错误面板 ───────────────────────── */

function setLoading(flag, text) {
    const el = qs('.pptx-preview-loading');
    if (!el) return;
    el.hidden = !flag;
    if (text) {
        const label = el.querySelector('.pptx-preview-loading-text');
        if (label) label.textContent = text;
    }
}

function setError(message) {
    const el = qs('.pptx-preview-error');
    if (!el) return;
    el.hidden = false;
    const msg = el.querySelector('.pptx-preview-error-msg');
    if (msg) msg.textContent = String(message || '未知错误');
    setLoading(false, '');
}

function clearError() {
    const el = qs('.pptx-preview-error');
    if (el) el.hidden = true;
}

function setExportMask(visible, text, cancellable = true) {
    const el = qs('.pptx-preview-export-mask');
    if (!el) return;
    el.hidden = !visible;
    // 库导出时会自己开一个“正在捕获幻灯片”的 modal + 进度元素；
    // 加 body class 让 CSS 在导出期间隐藏它们，避免与我们的全屏遮罩重叠。
    document.body.classList.toggle('pptx-exporting', !!visible);
    const label = el.querySelector('.pptx-preview-export-text');
    if (label && text) label.textContent = text;
    const cancel = el.querySelector('.pptx-preview-export-cancel');
    if (cancel) cancel.hidden = !cancellable;
    if (!visible) {
        const bar = el.querySelector('.pptx-preview-export-bar');
        if (bar) bar.style.width = '0%';
    }
}

function updateExportProgress(current, total) {
    const el = qs('.pptx-preview-export-mask');
    if (!el || el.hidden) return;
    const label = el.querySelector('.pptx-preview-export-text');
    const bar = el.querySelector('.pptx-preview-export-bar');
    if (total && total > 0) {
        if (label) label.textContent = `正在导出 ${Math.min(current + 1, total)} / ${total}…`;
        if (bar) bar.style.width = `${Math.round(((current + 1) / total) * 100)}%`;
    }
}

/** 导出成功：在右侧正文区正中显示一个轻量提示（不抢占侧栏/顶栏位置）。 */
function showSuccess(message) {
    const el = qs('.pptx-preview-success');
    if (!el) return;
    const text = el.querySelector('.pptx-preview-success-text');
    if (text) text.textContent = String(message || '导出成功');
    el.hidden = false;
    if (_successTimer) clearTimeout(_successTimer);
    _successTimer = setTimeout(() => {
        el.hidden = true;
        _successTimer = null;
    }, 2600);
}

/**
 * Windows Ink / 手写笔在部分 WebView2 环境会同时产生 pen + 兼容 mouse 两套 pointerdown，
 * 导致一次落笔画出两条偏移的墨迹。这里只在放映注释层上做一次窄范围防抖：
 * - 第一笔未抬起时，丢弃后续 pointerdown；
 * - 抬笔后 150ms 内、落点相近的重复 pointerdown 也丢弃。
 * 不影响激光笔/翻页/正常连续书写（连续书写落点通常会移动）。
 */
function ensureInkPointerGuard() {
    if (_inkGuardDown) return;
    _inkGuardDown = (event) => {
        if (!_presenting) return;
        const target = event.target;
        if (!(target instanceof Element) || !target.closest('.pptxv-presentation-annotations')) return;
        const now = performance.now();
        const pos = { x: event.clientX, y: event.clientY };
        const near = _inkLastPos && Math.hypot(pos.x - _inkLastPos.x, pos.y - _inkLastPos.y) < 24;
        if (_inkActive || (now < _inkCooldownUntil && near)) {
            event.preventDefault();
            event.stopImmediatePropagation();
            return;
        }
        _inkActive = true;
        _inkLastPos = pos;
        clearTimeout(_inkResetTimer);
        _inkResetTimer = setTimeout(() => { _inkActive = false; }, 1500);
    };
    _inkGuardUp = () => {
        _inkActive = false;
        _inkCooldownUntil = performance.now() + 150;
        clearTimeout(_inkResetTimer);
    };
    document.addEventListener('pointerdown', _inkGuardDown, true);
    document.addEventListener('pointerup', _inkGuardUp, true);
    document.addEventListener('pointercancel', _inkGuardUp, true);
}

function disposeInkPointerGuard() {
    if (_inkGuardDown) document.removeEventListener('pointerdown', _inkGuardDown, true);
    if (_inkGuardUp) {
        document.removeEventListener('pointerup', _inkGuardUp, true);
        document.removeEventListener('pointercancel', _inkGuardUp, true);
    }
    _inkGuardDown = null;
    _inkGuardUp = null;
    _inkActive = false;
    _inkLastPos = null;
    clearTimeout(_inkResetTimer);
    _inkResetTimer = null;
}

/**
 * 放映工具栏是 `pptx-ui-present-toolbar` 自定义元素，内部用 Shadow DOM；
 * 页面 CSS 选不到，只能在 shadowRoot 里注入一条规则隐藏“演示者视图”按钮。
 */
function ensurePresentToolbarPatch() {
    const apply = () => {
        document.querySelectorAll('pptx-ui-present-toolbar').forEach((el) => {
            const root = el.shadowRoot;
            if (!root || root.querySelector('#mdgo-pptx-present-hide')) return;
            const style = document.createElement('style');
            style.id = 'mdgo-pptx-present-hide';
            style.textContent = '[data-pptx-present-control="presenter-view"]{display:none !important;}';
            root.appendChild(style);
        });
    };
    apply();
    if (!_presentObserver) {
        _presentObserver = new MutationObserver((records) => {
            for (const record of records) {
                for (const node of record.addedNodes) {
                    if (node.nodeType !== 1) continue;
                    if (node.matches?.('pptx-ui-present-toolbar') || node.querySelector?.('pptx-ui-present-toolbar')) {
                        apply();
                        return;
                    }
                }
            }
        });
        _presentObserver.observe(document.body, { childList: true, subtree: true });
    }
}

/* ───────────────────────── 顶栏状态 ───────────────────────── */

function updateBar() {
    const counter = qs('.pptx-preview-counter');
    const prev = qs('[data-act="prev"]');
    const next = qs('[data-act="next"]');
    const zoomLabel = qs('.pptx-preview-zoom-label');
    const present = qs('[data-act="present"]');
    const exportBtn = qs('[data-act="export"]');
    const pdfBtn = qs('[data-act="export-pdf"]');
    const pngBtn = qs('[data-act="export-png"]');

    const exportWrap = qs('.pptx-preview-menu-wrap');
    if (exportWrap) exportWrap.hidden = !PPT_EXPORT_ENABLED;
    if (counter) counter.textContent = _slideCount ? `${_current + 1} / ${_slideCount}` : '0 / 0';
    if (prev) prev.disabled = !_ready || _current <= 0;
    if (next) next.disabled = !_ready || _current >= _slideCount - 1;
    if (zoomLabel) zoomLabel.textContent = `${Math.round((_zoom || 1) * 100)}%`;
    if (present) present.textContent = _presenting ? '退出放映' : '放映';
    if (exportBtn) exportBtn.disabled = !PPT_EXPORT_ENABLED || !_ready || _exporting;
    if (pdfBtn) pdfBtn.disabled = !PPT_EXPORT_ENABLED || !_ready || _exporting;
    if (pngBtn) pngBtn.disabled = !PPT_EXPORT_ENABLED || !_ready || _exporting;
}

/* ───────────────────────── 文本降级 ───────────────────────── */

/** 销毁当前 viewer 并交回 main.html 的文本预览。cb 必须在 destroy 前取出。 */
function switchToText(reason) {
    const cb = _textFallback;
    destroy();
    if (typeof cb === 'function') {
        try {
            cb(reason || '');
        } catch (e) {
            console.error('[PPT] 文本降级失败:', e);
        }
    }
}

/** 渲染失败：先展示错误面板，短暂延迟后自动降级（用户可重试）。 */
function fail(message, gen) {
    clearError();
    setError(message);
    updateBar();
    const g = gen == null ? _gen : gen;
    setTimeout(() => {
        if (g !== _gen) return;
        if (_ready) return;       // 已经加载成功，不因后续错误（如导出）降级
        switchToText('幻灯片渲染失败，已切换文本视图');
    }, 1200);
}

/* ───────────────────────── 尺寸确认 ───────────────────────── */

async function confirmLarge(size) {
    const mb = (size / 1024 / 1024).toFixed(1);
    const message = `该文件 ${mb} MB，渲染可能较慢并占用较多内存，是否继续显示幻灯片？`;
    try {
        if (typeof window.showConfirmModalAsync === 'function') {
            return !!(await window.showConfirmModalAsync('文件较大', message));
        }
    } catch (e) { /* 回退原生 confirm */ }
    try {
        return !!window.confirm(message);
    } catch (e) {
        return true;
    }
}

/* ───────────────────────── 打开 / 渲染 ───────────────────────── */

export async function mount(args) {
    const { container, absPath, fileName, relPath, onTextFallback } = args || {};
    destroy();

    if (!container || !absPath) {
        notify('无法解析 PPT 文件路径', 'error');
        return;
    }

    _lastArgs = args;
    _textFallback = typeof onTextFallback === 'function' ? onTextFallback : null;
    _fileName = fileName || '演示文稿.pptx';
    _slideCount = 0;
    _current = 0;
    _zoom = 1;
    _ready = false;
    _presenting = false;

    const gen = ++_gen;
    _host = container;
    _prevStyle = { position: container.style.position, overflow: container.style.overflow };
    container.style.position = 'relative';
    container.style.overflow = 'hidden';

    _root = document.createElement('div');
    _root.className = 'pptx-preview-root';
    _root.innerHTML = `
        <div class="pptx-preview-bar">
            <div class="pptx-preview-nav">
                <button type="button" class="btn btn-sm" data-act="prev" title="上一页"><svg xmlns="http://www.w3.org/2000/svg" style="transform: rotate(180deg);" width="10" height="10" fill="currentColor" aria-label="chevron" viewBox="-30.0 -0.0 201.1 201.1">
                                        <g transform="translate(0.000000,201.000000) scale(0.100000,-0.100000)">
                                            <path d="M332 1821 c-84 -21 -144 -97 -145 -185 -1 -85 -21 -62 421 -489 72
                                        -70 132 -136 132 -145 0 -9 -117 -133 -261 -276 -156 -154 -267 -272 -275
                                        -292 -28 -67 -9 -160 42 -205 59 -51 155 -64 222 -30 66 34 700 651 732 711
                                        27 53 32 92 19 146 -11 43 -27 63 -128 165 -227 227 -590 566 -623 582 -44 21
                                        -96 27 -136 18z"></path>
                                        </g>
                                    </svg></button>
                <span class="pptx-preview-counter">0 / 0</span>
                <button type="button" class="btn btn-sm" data-act="next" title="下一页"><svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" fill="currentColor" aria-label="chevron" viewBox="-30.0 -0.0 201.1 201.1">
                                        <g transform="translate(0.000000,201.000000) scale(0.100000,-0.100000)">
                                            <path d="M332 1821 c-84 -21 -144 -97 -145 -185 -1 -85 -21 -62 421 -489 72
                                        -70 132 -136 132 -145 0 -9 -117 -133 -261 -276 -156 -154 -267 -272 -275
                                        -292 -28 -67 -9 -160 42 -205 59 -51 155 -64 222 -30 66 34 700 651 732 711
                                        27 53 32 92 19 146 -11 43 -27 63 -128 165 -227 227 -590 566 -623 582 -44 21
                                        -96 27 -136 18z"></path>
                                        </g>
                                    </svg></button>
            </div>
            <div class="pptx-preview-zoom">
                <button type="button" class="btn btn-sm" data-act="zoom-out" title="缩小"><svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                                    <line x1="5" y1="12" x2="19" y2="12"></line>
                                </svg></button>
                <button type="button" class="btn btn-sm" data-act="zoom-fit" title="适应窗口">适应</button>
                <button type="button" class="btn btn-sm" data-act="zoom-in" title="放大"><svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                                    <line x1="12" y1="5" x2="12" y2="19"></line>
                                    <line x1="5" y1="12" x2="19" y2="12"></line>
                                </svg></button>
                <span class="pptx-preview-zoom-label">100%</span>
            </div>
            <div class="pptx-preview-spacer"></div>
            <div class="pptx-preview-actions">
                <div class="pptx-preview-menu-wrap">
                    <button type="button" class="btn btn-sm" data-act="export" title="导出 PDF 或当前页图片">导出 ▾</button>
                    <div class="pptx-preview-menu" hidden>
                        <button type="button" data-act="export-pdf">导出 PDF（整份）</button>
                        <button type="button" data-act="export-png">导出当前页 PNG</button>
                    </div>
                </div>
                <button type="button" class="btn btn-sm btn-primary" data-act="text">文本视图</button>
                <button type="button" class="btn btn-sm btn-orange" data-act="present">放映</button>
            </div>
        </div>
        <div class="pptx-preview-stage"></div>
        <div class="pptx-preview-loading">
            <span class="pptx-preview-spinner"></span>
            <span class="pptx-preview-loading-text">正在读取演示文稿…</span>
        </div>
        <div class="pptx-preview-error" hidden>
            <div class="pptx-preview-error-title">无法显示幻灯片</div>
            <div class="pptx-preview-error-msg"></div>
            <div class="pptx-preview-error-actions">
                <button type="button" class="btn btn-sm" data-act="retry">重试</button>
                <button type="button" class="btn btn-sm btn-primary" data-act="text">文本视图</button>
            </div>
        </div>
        <div class="pptx-preview-export-mask" hidden>
            <div class="pptx-preview-export-box">
                <div class="pptx-preview-export-text">正在导出…</div>
                <div class="pptx-preview-export-track"><div class="pptx-preview-export-bar"></div></div>
                <button type="button" class="btn btn-sm pptx-preview-export-cancel" data-act="export-cancel">取消导出</button>
            </div>
        </div>
        <div class="pptx-preview-success" hidden>
            <div class="pptx-preview-success-box">
                <span class="pptx-preview-success-icon">✓</span>
                <span class="pptx-preview-success-text"></span>
            </div>
        </div>`;
    container.replaceChildren(_root);
    _stage = qs('.pptx-preview-stage');

    _root.addEventListener('click', (event) => {
        const target = event.target;
        if (!target || !target.closest) return;
        const act = target.closest('[data-act]');
        if (act) {
            const action = act.getAttribute('data-act');
            if (action !== 'export') {
                const menu = qs('.pptx-preview-menu');
                if (menu) menu.hidden = true;
            }
            handleAction(action);
            return;
        }
        const menu = qs('.pptx-preview-menu');
        if (menu && !target.closest('.pptx-preview-menu-wrap')) menu.hidden = true;
    });

    updateBar();
    setLoading(true, '正在读取演示文稿…');

    try {
        const meta = await window.__TAURI__.core.invoke('get_file_meta', { path: absPath });
        if (gen !== _gen) return;
        if (!meta || typeof meta.size !== 'number') throw new Error('无法读取文件信息');

        if (meta.size > PPT_MAX_BYTES) {
            switchToText(`文件较大（${(meta.size / 1024 / 1024).toFixed(1)} MB），已用文本模式打开`);
            return;
        }
        if (meta.size > PPT_WARN_BYTES) {
            const ok = await confirmLarge(meta.size);
            if (gen !== _gen) return;
            if (!ok) {
                switchToText('已取消渲染，使用文本视图');
                return;
            }
        }

        setLoading(true, '正在加载幻灯片引擎…');
        const enginePromise = import('./pptx-preview-engine.mjs');
        enginePromise.catch(() => {});   // fetch 先失败时避免 unhandled rejection

        setLoading(true, '正在读取演示文稿…');
        _ctrl = new AbortController();
        const timer = setTimeout(() => {
            try { _ctrl.abort(); } catch (e) { /* 忽略 */ }
        }, FETCH_TIMEOUT_MS);

        let bytes = null;
        try {
            const res = await fetch(window.__TAURI__.core.convertFileSrc(absPath), { signal: _ctrl.signal });
            if (!res.ok) throw new Error(`读取文件失败（HTTP ${res.status}）`);
            bytes = await res.arrayBuffer();
        } catch (e) {
            if (gen !== _gen) return;
            if (e && e.name === 'AbortError') throw e;
            // asset 协议不可用（CORS/协议差异）时的小文件兜底：走 read_file_binary。
            // 它返回 JSON 数字数组，20MB 以上会明显卡顿，所以只对小文件降级。
            if (meta.size <= 20 * 1024 * 1024) {
                console.warn('[PPT] asset fetch 失败，回退 read_file_binary:', e);
                const raw = await window.__TAURI__.core.invoke('read_file_binary', { path: absPath });
                if (gen !== _gen) return;
                bytes = new Uint8Array(raw).buffer;
            } else {
                throw e;
            }
        } finally {
            clearTimeout(timer);
        }
        if (gen !== _gen) return;
        if (!bytes || bytes.byteLength === 0) throw new Error('文件内容为空');

        setLoading(true, '正在解析幻灯片…');
        const { createPptxViewer, translationsZhCN } = await enginePromise;
        if (gen !== _gen) return;

        const viewer = createPptxViewer(_stage, {
            source: undefined,
            editable: false,
            readOnly: true,
            showToolbar: false,
            showThumbnails: true,
            showInspector: false,
            showCompatibilityToasts: true,
            locale: 'zh-CN',
            // TranslationMessages 是「locale -> 扁平词典」的映射；直接传扁平词典
            // 会被当成 messages['zh-CN']（string），从而回退英文。
            messages: { 'zh-CN': translationsZhCN },
            googleFonts: false,
            allowExternalContent: false,
            fitPadding: 8,
            limits: {
                maxInputBytes: PPT_MAX_BYTES,
                maxUncompressedBytes: 500 * 1024 * 1024,
                maxEntries: 65536,
            },
            onLoad: ({ slideCount }) => {
                if (gen !== _gen) return;
                _ready = true;
                _slideCount = Number(slideCount) || 0;
                _current = 0;
                _zoom = 1;
                clearError();
                setLoading(false, '');
                updateBar();
            },
            onSlideChange: (index) => {
                if (gen !== _gen) return;
                _current = Number(index) || 0;
                updateBar();
            },
            onZoomChange: (zoom) => {
                if (gen !== _gen) return;
                _zoom = typeof zoom === 'number' && zoom > 0 ? zoom : 1;
                updateBar();
            },
            onModeChange: (mode) => {
                if (gen !== _gen) return;
                _presenting = mode === 'present';
                if (_presenting) { ensurePresentToolbarPatch(); ensureInkPointerGuard(); }
                updateBar();
            },
            onError: (message) => {
                if (gen !== _gen) return;
                console.warn('[PPT] viewer error:', message);
                fail(String(message || '渲染失败'), gen);
            },
            onHyperlinkClick: (link) => {
                // 内部跳页交给库；外部链接交给系统浏览器，禁止 javascript:/file:。
                if (link && typeof link.targetSlideIndex === 'number') return;
                const url = link && link.url ? String(link.url) : '';
                if (/^https?:\/\//i.test(url)) {
                    try {
                        if (typeof window.__tauriOpenUrl === 'function') {
                            window.__tauriOpenUrl(url);
                        } else {
                            window.open(url, '_blank', 'noopener,noreferrer');
                        }
                    } catch (e) { /* 忽略 */ }
                }
                return false;
            },
        });

        _viewer = viewer;
        _ready = false;
        updateBar();

        try {
            await viewer.loadFile(bytes);
        } finally {
            // 允许 GC 回收原始字节；viewer 内部只保留解析结果
            // （这里显式置空局部引用，避免闭包长期持有）
        }
        if (gen !== _gen) {
            try { viewer.destroy(); } catch (e) { /* 忽略 */ }
            if (_viewer === viewer) _viewer = null;
        }
    } catch (e) {
        if (gen !== _gen) return;
        const message = e && e.name === 'AbortError'
            ? '读取文件超时'
            : (e && e.message ? e.message : String(e));
        console.warn('[PPT] load failed:', e);
        fail(message, gen);
    }
}

/* ───────────────────────── 顶栏动作 ───────────────────────── */

function handleAction(action) {
    // retry/text 在「viewer 还没创建」时也必须可用（例如 fetch/引擎加载失败）。
    if (!_viewer && action !== 'text' && action !== 'retry') return;
    switch (action) {
        case 'prev':
            try { _viewer.prev(); } catch (e) { /* 忽略 */ }
            break;
        case 'next':
            try { _viewer.next(); } catch (e) { /* 忽略 */ }
            break;
        case 'zoom-in':
            try { _viewer.zoomIn(); } catch (e) { /* 忽略 */ }
            break;
        case 'zoom-out':
            try { _viewer.zoomOut(); } catch (e) { /* 忽略 */ }
            break;
        case 'zoom-fit':
            try { _viewer.zoomToFit(); } catch (e) { /* 忽略 */ }
            break;
        case 'export': {
            if (!PPT_EXPORT_ENABLED) break;
            const menu = qs('.pptx-preview-menu');
            if (menu) menu.hidden = !menu.hidden;
            break;
        }
        case 'export-pdf':
            exportPdf();
            break;
        case 'export-png':
            exportPng();
            break;
        case 'export-cancel':
            try { _exportCtrl?.abort(); } catch (e) { /* 忽略 */ }
            break;
        case 'present':
            togglePresent();
            break;
        case 'text':
            switchToText('已切换到文本视图');
            break;
        case 'retry':
            if (_lastArgs) mount(_lastArgs);
            break;
        default:
            break;
    }
}

async function togglePresent() {
    if (!_viewer || !_ready) return;
    try {
        if (_presenting) {
            await _viewer.exitPresentation();
        } else {
            await _viewer.enterPresentation();
            ensurePresentToolbarPatch();
            ensureInkPointerGuard();
        }
    } catch (e) {
        notify('放映失败: ' + (e && e.message ? e.message : e), 'error');
    }
}

/* ───────────────────────── 导出捕获 / 落盘 ───────────────────────── */

/**
 * 库的 exportPdf/exportSlidePng 只会触发浏览器下载（blob URL + <a download> + click）。
 * 这里在导出期间临时接管 URL.createObjectURL / anchor click，把生成的 Blob 截下来，
 * 交给 Tauri 的保存对话框 + write_file_base64 落盘。
 *
 * 注意：jsPDF 的 saveAs 把 a.click() 放在 setTimeout(0)，所以 run() 返回后必须再等
 * 一个宏任务才恢复补丁，否则会漏拦截、真的触发下载。
 */
async function captureExport(run, expectType) {
    const captured = [];
    const origCreate = URL.createObjectURL;
    const origAnchorClick = HTMLAnchorElement.prototype.click;
    let dataDownload = null;

    const rememberDataUrl = (href, name) => {
        if (!href || !href.startsWith('data:')) return;
        const mimeMatch = /^data:([^;,]*)/i.exec(href);
        dataDownload = { dataUrl: href, type: mimeMatch ? mimeMatch[1] : '', name: name || '' };
    };

    const onClick = (event) => {
        const target = event.target;
        const anchor = target && target.closest ? target.closest('a[download]') : null;
        if (!anchor) return;
        const href = String(anchor.href || '');
        if (href.startsWith('blob:') || href.startsWith('data:')) {
            event.preventDefault();
            event.stopPropagation();
            rememberDataUrl(href, anchor.download);
        }
    };

    URL.createObjectURL = function (obj) {
        const url = origCreate.call(URL, obj);
        if (obj instanceof Blob) captured.push({ url, blob: obj, type: obj.type });
        return url;
    };
    HTMLAnchorElement.prototype.click = function () {
        const href = String(this.href || '');
        if (this.download && (href.startsWith('blob:') || href.startsWith('data:'))) {
            // 库的 PNG 导出走 downloadDataUrl（data URL），不会触发 createObjectURL；
            // 这里把 data URL 记下来，稍后转成 Blob。
            rememberDataUrl(href, this.download);
            return;
        }
        return origAnchorClick.call(this);
    };
    document.addEventListener('click', onClick, true);

    try {
        await run();
        await new Promise((resolve) => setTimeout(resolve, 80));
    } finally {
        URL.createObjectURL = origCreate;
        HTMLAnchorElement.prototype.click = origAnchorClick;
        document.removeEventListener('click', onClick, true);
    }

    if (dataDownload) {
        const blob = dataUrlToBlob(dataDownload.dataUrl);
        if (blob) captured.push({ blob, type: blob.type || dataDownload.type, name: dataDownload.name });
    }

    return captured
        .filter((item) => (!expectType || item.type === expectType) && item.blob.size > 0)
        .pop();
}

function dataUrlToBlob(dataUrl) {
    const match = /^data:([^;,]*)(;base64)?,([\s\S]*)$/i.exec(String(dataUrl || ''));
    if (!match) return null;
    const mime = match[1] || 'application/octet-stream';
    const payload = match[3] || '';
    try {
        if (match[2]) {
            const binary = atob(payload);
            const bytes = new Uint8Array(binary.length);
            for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
            return new Blob([bytes], { type: mime });
        }
        return new Blob([decodeURIComponent(payload)], { type: mime });
    } catch (e) {
        console.warn('[PPT] data URL 转 Blob 失败:', e);
        return null;
    }
}

function blobToBase64(blob) {
    return new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => {
            const result = String(reader.result || '');
            const comma = result.indexOf(',');
            resolve(comma >= 0 ? result.slice(comma + 1) : result);
        };
        reader.onerror = () => reject(reader.error || new Error('读取导出文件失败'));
        reader.readAsDataURL(blob);
    });
}

async function saveBlob(blob, defaultName, ext) {
    if (!blob || blob.size === 0) throw new Error('导出文件为空');
    const dialog = window.__TAURI__ && window.__TAURI__.dialog;
    if (!dialog || typeof dialog.save !== 'function') throw new Error('保存对话框不可用');

    const path = await dialog.save({
        defaultPath: defaultName,
        filters: [{ name: ext.toUpperCase(), extensions: [ext] }],
    });
    if (!path) return null;

    const content = await blobToBase64(blob);
    await window.__TAURI__.core.invoke('write_file_base64', { path, content });
    try {
        await window.__TAURI__.core.invoke('show_file_dir_window', { path, isFile: true });
    } catch (e) { /* 显示目录失败不影响导出 */ }
    return path;
}

export async function exportPdf() {
    if (!PPT_EXPORT_ENABLED || _exporting || !_viewer || !_ready) return;
    _exporting = true;
    updateBar();
    const menu = qs('.pptx-preview-menu');
    if (menu) menu.hidden = true;
    setExportMask(true, '正在导出 PDF…', true);

    const ctrl = _exportCtrl = new AbortController();
    const timer = setTimeout(() => {
        try { ctrl.abort(); } catch (e) { /* 忽略 */ }
    }, EXPORT_PDF_TIMEOUT_MS);

    let captured = null;
    let compatible = false;
    let lastError = null;
    let successMessage = '';

    try {
        try {
            captured = await captureExport(
                () => _viewer.exportPdf({
                    mode: 'vector',
                    onProgress: (current, total) => updateExportProgress(current, total),
                    signal: ctrl.signal,
                }),
                'application/pdf',
            );
        } catch (e) {
            lastError = e;
        }

        if (!captured && !ctrl.signal.aborted) {
            compatible = true;
            setExportMask(true, '矢量导出失败，正在用兼容模式…', true);
            try {
                captured = await captureExport(
                    () => _viewer.exportPdf({
                        mode: 'pictures',
                        onProgress: (current, total) => updateExportProgress(current, total),
                        signal: ctrl.signal,
                    }),
                    'application/pdf',
                );
            } catch (e) {
                lastError = e;
            }
        }

        if (ctrl.signal.aborted) {
            notify('已取消导出', 'warning');
            return;
        }
        if (!captured) throw lastError || new Error('未捕获到生成的 PDF');

        const savedPath = await saveBlob(captured.blob, `${baseName(_fileName)}.pdf`, 'pdf');
        if (savedPath) successMessage = '✓ 已导出: ' + savedPath + (compatible ? '（兼容模式）' : '');
    } catch (e) {
        if (!ctrl.signal.aborted) {
            console.error('[PPT] 导出 PDF 失败:', e);
            notify('导出失败: ' + (e && e.message ? e.message : e), 'error');
        }
    } finally {
        clearTimeout(timer);
        _exporting = false;
        _exportCtrl = null;
        setExportMask(false);
        if (successMessage) showSuccess(successMessage);
        updateBar();
    }
}

export async function exportPng() {
    if (!PPT_EXPORT_ENABLED || _exporting || !_viewer || !_ready) return;
    _exporting = true;
    updateBar();
    const menu = qs('.pptx-preview-menu');
    if (menu) menu.hidden = true;
    setExportMask(true, '正在导出当前页…', false);

    const timer = setTimeout(() => {
        setExportMask(false);
    }, EXPORT_PNG_TIMEOUT_MS);

    let successMessage = '';
    try {
        const index = typeof _viewer.getCurrentSlide === 'function' ? _viewer.getCurrentSlide() : _current;
        const captured = await captureExport(
            () => _viewer.exportSlidePng(index),
            'image/png',
        );
        if (!captured) throw new Error('未捕获到生成的 PNG');
        const savedPath = await saveBlob(captured.blob, `${baseName(_fileName)}-第${Number(index) + 1}页.png`, 'png');
        if (savedPath) successMessage = '✓ 已导出: ' + savedPath;
    } catch (e) {
        console.error('[PPT] 导出 PNG 失败:', e);
        notify('导出失败: ' + (e && e.message ? e.message : e), 'error');
    } finally {
        clearTimeout(timer);
        _exporting = false;
        setExportMask(false);
        if (successMessage) showSuccess(successMessage);
        updateBar();
    }
}

/* ───────────────────────── 销毁 ───────────────────────── */

export function destroy() {
    _gen++;
    if (_successTimer) {
        clearTimeout(_successTimer);
        _successTimer = null;
    }
    if (_presentObserver) {
        _presentObserver.disconnect();
        _presentObserver = null;
    }
    disposeInkPointerGuard();
    try { document.body.classList.remove('pptx-exporting'); } catch (e) { /* 忽略 */ }
    try { _ctrl?.abort(); } catch (e) { /* 忽略 */ }
    try { _exportCtrl?.abort(); } catch (e) { /* 忽略 */ }
    _ctrl = null;
    _exportCtrl = null;
    _exporting = false;

    try { _viewer?.destroy(); } catch (e) { /* 忽略 */ }
    _viewer = null;
    _ready = false;
    _slideCount = 0;
    _current = 0;
    _zoom = 1;
    _presenting = false;

    if (_host) {
        try {
            _host.replaceChildren();
            if (_prevStyle) {
                _host.style.position = _prevStyle.position || '';
                _host.style.overflow = _prevStyle.overflow || '';
            }
        } catch (e) { /* 忽略 */ }
    }

    _host = null;
    _root = null;
    _stage = null;
    _prevStyle = null;
    _fileName = '';
    _textFallback = null;
    _lastArgs = null;
}

export function isActive() {
    return !!_viewer;
}

export function isExporting() {
    return _exporting;
}

export function showText() {
    switchToText('已切换到文本视图');
}

/* 供 main.html 的 classic script 访问 */
window.MdPptxPreview = {
    mount,
    destroy,
    isActive,
    isExporting,
    showText,
    exportPdf,
    exportPng,
};
