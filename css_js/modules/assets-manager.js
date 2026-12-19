/* ============================================================
 * MDGO · 资源附件分析（嵌入式主页面模块）
 * 数据来源：Rust 命令 assets_scan / assets_cleanup_* / assets_repair_reference。
 * 本模块只做展示、筛选、排序、分页和交互状态，不负责扫描/解析/统计/文件移动。
 * ============================================================ */
(function () {
    'use strict';

    // 由 demo.html 原型提取的页面外壳，挂载时写入宿主 #content-common-container。
const PAGE_SHELL = `
  <div id="app" class="am-app gs-view">
    <div class="am-page">
      <main class="am-main ftd-page" id="mainView" tabindex="-1">
        <nav class="am-nav-shell" aria-label="资源附件管理中心模块">
          <div class="am-nav-inner">
            <div class="am-top-tabs gs-page-tabs" id="primaryTabs" role="tablist" aria-label="资源管理模块"></div>
            <span class="am-path-chip">
                  <svg class="am-icon" xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/>
                  </svg>
                  mdgo_assets/
                </span>
            <div class="am-nav-actions" id="navActions"></div>
          </div>
        </nav>
        <div class="am-page-content" id="pageContent" role="tabpanel" aria-labelledby="amtab-overview" tabindex="0"></div>
      </main>
      <div class="am-selection-dock" id="selectionDock" aria-live="polite"></div>
    </div>
    <div id="drawerRoot"></div>
    <div id="modalRoot"></div>
    <div id="previewRoot"></div>
  </div>
`;

    /* ────────────────────────────── 基础工具 ────────────────────────────── */
    const $ = (sel, root = document) => root.querySelector(sel);
    const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));

    function esc(value) {
        return String(value == null ? '' : value).replace(/[&<>"']/g, (ch) => ({
            '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
        }[ch]));
    }

    function fmtInt(n) {
        return Math.round(Number(n) || 0).toLocaleString('en-US');
    }

    function fmtPct(n, digits = 1) {
        if (!Number.isFinite(n)) return '0%';
        return n.toFixed(digits).replace(/\.0$/, '') + '%';
    }

    // 大数总量：MB → GB，保留两位；否则显示 MB 一位小数
    function fmtBig(mb) {
        const n = Number(mb) || 0;
        if (n >= 1024) return (n / 1024).toFixed(2) + ' GB';
        if (n >= 100) return n.toFixed(1) + ' MB';
        if (n >= 10) return n.toFixed(1) + ' MB';
        return n.toFixed(2) + ' MB';
    }

    // 单个文件大小：小文件用 KB，更符合资源管理习惯
    function fmtFileSize(mb) {
        const n = Number(mb) || 0;
        if (n < 1) return Math.max(1, Math.round(n * 1024)) + ' KB';
        if (n < 10) return n.toFixed(n < 1.1 ? 2 : 1) + ' MB';
        if (n < 1024) return n.toFixed(1) + ' MB';
        return (n / 1024).toFixed(2) + ' GB';
    }

    function clamp(n, min, max) { return Math.max(min, Math.min(max, n)); }

    /* ────────────────────────────── 图标 ────────────────────────────── */
    const ICONS = {
        menu: '<line x1="4" y1="7" x2="20" y2="7"/><line x1="4" y1="12" x2="20" y2="12"/><line x1="4" y1="17" x2="20" y2="17"/>',
        grid: '<rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/>',
        pie: '<path d="M21.21 15.89A10 10 0 1 1 8 2.83"/><path d="M22 12A10 10 0 0 0 12 2v10z"/>',
        link: '<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>',
        book: '<path d="M2 3h6a4 4 0 0 1 4 4v14a3 3 0 0 0-3-3H2z"/><path d="M22 3h-6a4 4 0 0 0-4 4v14a3 3 0 0 1 3-3h7z"/>',
        trash: '<polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6M14 11v6"/><path d="M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2"/>',
        clock: '<circle cx="12" cy="12" r="9"/><polyline points="12 7 12 12 15.5 14"/>',
        refresh: '<polyline points="23 4 23 10 17 10"/><polyline points="1 20 1 14 7 14"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/>',
        folder: '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/>',
        folderOpen: '<path d="M2 8V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2v1"/><path d="M2 8h20l-2 11a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2z"/>',
        files: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="8" y1="13" x2="16" y2="13"/><line x1="8" y1="17" x2="14" y2="17"/>',
        hardDrive: '<rect x="3" y="4" width="18" height="16" rx="2"/><line x1="3" y1="10" x2="21" y2="10"/><line x1="7" y1="15" x2="7.01" y2="15"/><line x1="11" y1="15" x2="17" y2="15"/>',
        target: '<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="5"/><circle cx="12" cy="12" r="1.4"/>',
        shield: '<path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/><polyline points="9 12 11 14 15 10"/>',
        shieldAlert: '<path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/><line x1="12" y1="8" x2="12" y2="13"/><line x1="12" y1="16.5" x2="12.01" y2="16.5"/>',
        arrowRight: '<line x1="5" y1="12" x2="19" y2="12"/><polyline points="12 5 19 12 12 19"/>',
        chevronRight: '<polyline points="9 18 15 12 9 6"/>',
        chevronDown: '<polyline points="6 9 12 15 18 9"/>',
        arrowUp: '<line x1="12" y1="19" x2="12" y2="5"/><polyline points="6 11 12 5 18 11"/>',
        arrowDown: '<line x1="12" y1="5" x2="12" y2="19"/><polyline points="18 13 12 19 6 13"/>',
        search: '<circle cx="11" cy="11" r="7"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>',
        copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>',
        check: '<polyline points="20 6 9 17 4 12"/>',
        checkCircle: '<path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/>',
        alertTriangle: '<path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/>',
        info: '<circle cx="12" cy="12" r="10"/><line x1="12" y1="11" x2="12" y2="17"/><line x1="12" y1="7.5" x2="12.01" y2="7.5"/>',
        eye: '<path d="M1 12s4-7 11-7 11 7 11 7-4 7-11 7S1 12 1 12z"/><circle cx="12" cy="12" r="3"/>',
        x: '<line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/>',
        rotateCcw: '<polyline points="1 4 1 10 7 10"/><path d="M3.51 15a9 9 0 1 0 2.13-9.36L1 10"/>',
        externalLink: '<path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/>',
        filePlus: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="12" y1="18" x2="12" y2="12"/><line x1="9" y1="15" x2="15" y2="15"/>',
        stack: '<polygon points="12 2 22 7 12 12 2 7 12 2"/><polyline points="2 12 12 17 22 12"/><polyline points="2 17 12 22 22 17"/>',
        help: '<circle cx="12" cy="12" r="10"/><path d="M9.1 9a3 3 0 0 1 5.8 1c0 2-3 2.4-3 4"/><line x1="12" y1="17.5" x2="12.01" y2="17.5"/>',
        compare: '<rect x="3" y="4" width="7" height="16" rx="1.5"/><rect x="14" y="4" width="7" height="16" rx="1.5"/><line x1="10" y1="9" x2="14" y2="9"/><line x1="10" y1="15" x2="14" y2="15"/>'
    };
    function icon(name, size = 18, className = '') {
        if(!name) return '';
        const body = ICONS[name] || ICONS.info;
        return `<svg class="am-icon ${className}" xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;
    }

    /* ────────────────────────────── 领域显示元数据 ──────────────────────────────
     * 统计、引用解析、哈希、清理与状态持久化全部由 Rust 后端完成；
     * 前端只保留类型标签、配色和纯展示格式化。
     * ──────────────────────────────────────────────────────────────────────── */
    const VISUAL_EXT = new Set(['png', 'jpg', 'jpeg', 'webp', 'gif', 'svg', 'bmp', 'tif', 'tiff', 'ico', 'avif']);
    const IMAGE_EXT = VISUAL_EXT;
    const EXT_STYLE = {
        png: ['#165bfa', '#eaf1ff'], jpg: ['#d67224', '#fff2e4'], jpeg: ['#b9632c', '#fff3e9'],
        svg: ['#0d9488', '#e7f7f4'], pdf: ['#d14343', '#ffeded'], webp: ['#0f9f8c', '#e7f8f4'],
        gif: ['#8461d8', '#f2edff'], zip: ['#687386', '#eff2f6'], mp4: ['#af59c4', '#faefff'],
        json: ['#16808c', '#e8f6f8'], none: ['#7b8695', '#f0f2f5'],
        bmp: ['#b9632c', '#fff3e9'], tiff: ['#0d9488', '#e7f7f4'], ico: ['#d67224', '#fff2e4'],
        avif: ['#0f9f8c', '#e7f8f4'], md: ['#165bfa', '#eaf1ff'], txt: ['#687386', '#eff2f6'],
        doc: ['#2b5fa8', '#eaf2fd'], docx: ['#2b5fa8', '#eaf2fd'], xls: ['#1f7a45', '#eaf7ef'],
        xlsx: ['#1f7a45', '#eaf7ef'], ppt: ['#c1582a', '#fff0e7'], pptx: ['#c1582a', '#fff0e7']
    };
    const EXT_PALETTE = [
        ['#165bfa', '#eaf1ff'], ['#d67224', '#fff2e4'], ['#0d9488', '#e7f7f4'], ['#d14343', '#ffeded'],
        ['#8461d8', '#f2edff'], ['#af59c4', '#faefff'], ['#16808c', '#e8f6f8'], ['#687386', '#eff2f6'],
        ['#b9632c', '#fff3e9'], ['#1f7a45', '#eaf7ef'], ['#2b5fa8', '#eaf2fd'], ['#c1582a', '#fff0e7']
    ];
    const DOC_TYPE_META = {
        'Markdown':   { abbr: 'MD',  color: '#165bfa', soft: '#eaf1ff' },
        'HTML':       { abbr: '<>',  color: '#d67224', soft: '#fff1e3' },
        '文本':       { abbr: 'TXT', color: '#16808c', soft: '#e8f6f8' },
        '大纲笔记':   { abbr: 'OPML', color: '#6d42c9', soft: '#f2edff' },
        '思维导图':   { abbr: 'MM',   color: '#0f766e', soft: '#e7f7f4' },
        'PDF':        { abbr: 'PDF', color: '#d14343', soft: '#ffeded' },
        'Word':       { abbr: 'W',   color: '#2b5fa8', soft: '#eaf2fd' },
        'PowerPoint': { abbr: 'P',   color: '#c1582a', soft: '#fff0e7' },
        '其他':       { abbr: '…',   color: '#6f7b8e', soft: '#f0f3f7' }
    };
    function docTypeMeta(type) { return DOC_TYPE_META[type] || DOC_TYPE_META['其他']; }

    // 由后端快照写入；页面只读取，不在前端做扫描或统计。
    let DOCS = [];
    let DOC_TYPES = [];

    /* ────────────────────────────── 状态与查询 ────────────────────────────── */
    let mountContainer = null;
    let isMounted = false;
    let hostEnv = null;

    const emptyAggregate = () => ({
        totalFiles: 0, totalMB: 0, refFiles: 0, refMB: 0,
        unrefFiles: 0, unrefMB: 0, rate: 0, exts: []
    });

    const state = {
        tab: 'overview',
        files: [],
        documents: [],
        docTypes: [],
        aggregate: emptyAggregate(),
        selected: new Set(),
        brokenRefs: [],
        duplicates: [],
        duplicateSummary: { groups: 0, redundant: 0, releaseMB: 0, occupiedMB: 0 },
        bin: [],
        records: [],
        restores: [],
        lastScan: {
            id: '', at: '', duration: '0.0', files: 0, docs: 0,
            parsed: 0, failed: 0, unsupported: 0, invalidRefs: 0
        },
        scan: { status: 'idle' },
        brokenChecking: false,
        loading: true,
        assetsMissing: false,
        loadError: '',
        fileView: {
            mode: 'count', extSort: 'count', extDir: 'desc',
            ext: 'all', refFilter: 'all', search: '',
            sortBy: 'modified', sortDir: 'desc', page: 1, pageSize: 12, bigOnly: false
        },
        refKind: 'referenced',
        refView: { search: '', ext: 'all', sortBy: 'refCount', sortDir: 'desc', page: 1, pageSize: 12 },
        docView: { metric: 'refs', rank: 'refs' },
        cleanup: { sub: 'orphans', search: '', ext: 'all', sortBy: 'size', sortDir: 'desc', page: 1, pageSize: 12 },
        recordView: 'cleanup',
        binSelected: new Set(),
        drawer: null,
        modal: null,
        previewId: null,
        wizard: null
    };

    /** 所有统计字段来自 Rust 快照；这里仅返回已装饰的展示对象。 */
    function aggregateFiles() {
        return state.aggregate || emptyAggregate();
    }

    function extMeta(ext) {
        const key = ext || 'none';
        let style = EXT_STYLE[key];
        if (!style) {
            let hash = 0;
            for (let i = 0; i < key.length; i++) hash = ((hash * 31) + key.charCodeAt(i)) >>> 0;
            style = EXT_PALETTE[hash % EXT_PALETTE.length];
        }
        return {
            key, ext: key, label: key === 'none' ? '无扩展名' : key,
            color: style[0], soft: style[1],
            abbr: key === 'none' ? 'FILE' : (key.replace(/[^a-z0-9]/gi, '').toUpperCase().slice(0, 4) || 'FILE')
        };
    }
    function extBadge(ext, extra = '') {
        const cfg = extMeta(ext);
        return `<span class="am-ext ${ext === 'none' ? 'wide' : ''} ${extra}" style="--ext-color:${cfg.color};--ext-soft:${cfg.soft}">${esc(cfg.label)}</span>`;
    }
    function docBadge(type) {
        const m = docTypeMeta(type);
        return `<span class="am-doc-badge" style="--dt-color:${m.color};--dt-soft:${m.soft}">${esc(m.abbr)}</span>`;
    }

    /**
     * 附件缩略图：真实图片读取 Tauri asset 协议 URL；非图片用类型色块。
     * 没有可展示图像时绝不使用假缩略图，而是回退为文件类型块。
     */
    function thumbHtml(ext, previewUrl, title = '') {
        const cfg = extMeta(ext);
        if (previewUrl) {
            return `<span class="am-file-thumb" title="${esc(title)}"><img src="${esc(previewUrl)}" alt="" loading="lazy" onerror="this.remove()"></span>`;
        }
        return `<span class="am-file-thumb" title="${esc(title)}"><span class="am-file-tile" style="color:${cfg.color};background:${cfg.soft}">${esc(cfg.abbr)}</span></span>`;
    }
    function fileThumbHtml(f, title = f.name) { return thumbHtml(f.ext, f.previewUrl || '', title); }

    function sortExts(exts, metric, dir) {
        const mul = dir === 'asc' ? 1 : -1;
        const key = {
            count: (e) => e.count, size: (e) => e.sizeMB, avg: (e) => e.avg,
            rate: (e) => e.rate, unref: (e) => e.unrefCount
        }[metric] || ((e) => e.count);
        return [...exts].sort((a, b) => (key(a) - key(b)) * mul || b.count - a.count);
    }
    const EXT_METRIC_LABEL = { count: '文件数量', size: '文件总大小', avg: '平均文件大小', rate: '引用率', unref: '未引用数量' };

    function sortFiles(arr, by, dir) {
        const mul = dir === 'asc' ? 1 : -1;
        const getKey = {
            size: (f) => f.sizeMB,
            modified: (f) => f.modified,
            refDocs: (f) => f.refDocs,
            refCount: (f) => f.refCount,
            name: (f) => f.name.toLowerCase()
        }[by] || ((f) => f.modified);
        return arr.sort((a, b) => {
            let va = getKey(a), vb = getKey(b);
            if (typeof va === 'string') return va.localeCompare(vb, 'zh-CN') * mul || a.name.localeCompare(b.name, 'zh-CN');
            return (va - vb) * mul || a.name.localeCompare(b.name, 'zh-CN');
        });
    }

    function viewQuery(view, baseFilter, resetPage = false) {
        if (resetPage) view.page = 1;
        const q = String(view.search || '').trim().toLowerCase();
        let arr = state.files.filter((f) => {
            if (baseFilter === 'referenced' && !(f.refDocs > 0)) return false;
            if (baseFilter === 'unreferenced' && f.refDocs > 0) return false;
            if (baseFilter == null) {
                if (view.refFilter === 'referenced' && !(f.refDocs > 0)) return false;
                if (view.refFilter === 'unreferenced' && f.refDocs > 0) return false;
            }
            if (view.bigOnly && !(f.sizeMB > 50)) return false;
            if (view.ext && view.ext !== 'all' && f.ext !== view.ext) return false;
            if (q && !(f.name.toLowerCase().includes(q) || f.path.toLowerCase().includes(q))) return false;
            return true;
        });
        sortFiles(arr, view.sortBy, view.sortDir);
        const total = arr.length;
        const pages = Math.max(1, Math.ceil(total / view.pageSize));
        view.page = clamp(Number(view.page) || 1, 1, pages);
        const start = (view.page - 1) * view.pageSize;
        return {
            all: arr, items: arr.slice(start, start + view.pageSize), total, pages,
            page: view.page, pageSize: view.pageSize, start, end: Math.min(total, start + view.pageSize)
        };
    }

    function contextForPrefix(prefix) {
        if (prefix === 'file') return { view: state.fileView, baseFilter: null, query: () => viewQuery(state.fileView, null) };
        if (prefix === 'ref') {
            const baseFilter = state.refKind === 'unreferenced' ? 'unreferenced' : 'referenced';
            return { view: state.refView, baseFilter, query: () => viewQuery(state.refView, baseFilter) };
        }
        if (prefix === 'clean') return { view: state.cleanup, baseFilter: 'unreferenced', query: () => viewQuery(state.cleanup, 'unreferenced') };
        return null;
    }
    function selectedIdsInfo(ids = Array.from(state.selected)) {
        const set = new Set(ids);
        const files = state.files.filter((f) => set.has(f.id) && f.refDocs === 0);
        return { files, count: files.length, sizeMB: Math.round(files.reduce((s, f) => s + f.sizeMB, 0) * 100) / 100 };
    }

    function sizeParts(mb) {
        const n = Number(mb) || 0;
        if (n >= 1024) return { num: (n / 1024).toFixed(2), unit: 'GB' };
        return { num: n.toFixed(1), unit: 'MB' };
    }

    /* ────────────────────────────── Toast / 剪贴板 ────────────────────────────── */
    function toast(message, type = 'success', timeout = 2800) {
        const host = window.__mdgoHost;
        if (host && typeof host.notify === 'function') {
            host.notify(String(message), type, timeout);
            return;
        }
        if (window.Notify && typeof window.Notify.show === 'function') {
            window.Notify.show(String(message), type, timeout);
        } else {
            console.info(`[assets] ${message}`);
        }
    }

    function copyText(text) {
        const msg = '已复制' + (text.length > 46 ? '：' + text.slice(0, 44) + '…' : '：' + text);
        const fallback = () => {
            try {
                const ta = document.createElement('textarea');
                ta.value = text;
                ta.setAttribute('readonly', '');
                ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0';
                document.body.appendChild(ta);
                ta.select();
                document.execCommand('copy');
                ta.remove();
                toast(msg, 'success', 1800);
            } catch (err) {
                toast('复制失败，请手动选择文本复制', 'error');
            }
        };
        // 统一走主程序剪贴板通道（Tauri 原生剪贴板 → Clipboard API 降级在宿主内完成）。
        if (window.__mdgoHost && typeof window.__mdgoHost.copyText === 'function') {
            try {
                const pending = window.__mdgoHost.copyText(text);
                if (pending && typeof pending.then === 'function') {
                    pending.then(() => toast(msg, 'success', 1800)).catch(fallback);
                } else {
                    toast(msg, 'success', 1800);
                }
                return;
            } catch (err) {
                // 继续尝试浏览器剪贴板
            }
        }
        if (navigator.clipboard && window.isSecureContext) {
            navigator.clipboard.writeText(text).then(() => toast(msg, 'success', 1800)).catch(fallback);
        } else {
            fallback();
        }
    }

    const PRIMARY_TAB_DEFS = [
        { key: 'overview', label: '总览', icon: 'grid' },
        { key: 'files', label: '文件分析', icon: '' },
        { key: 'refs', label: '引用分析', icon: '' },
        { key: 'docs', label: '文档分析', icon: '' },
        { key: 'cleanup', label: '清理与回收', icon: '' }
    ];

    function primaryTabsHtml() {
        const broken = state.brokenRefs.length;
        return PRIMARY_TAB_DEFS.map((tab) => {
            const active = state.tab === tab.key;
            const alert = tab.key === 'refs' && broken > 0
                ? `<span class="am-tab-alert"><i></i>${broken}</span>`
                : '';
            const ariaLabel = alert ? `${tab.label}，${broken} 处失效引用` : tab.label;
            return `<button type="button" class="gs-page-tab${active ? ' active' : ''}" id="amtab-${tab.key}" role="tab" aria-selected="${active}" aria-controls="pageContent" aria-label="${esc(ariaLabel)}" tabindex="${active ? 0 : -1}" data-action="goto" data-tab="${tab.key}" title="${esc(tab.label)}">${icon(tab.icon, 15)}<span>${esc(tab.label)}</span>${alert}</button>`;
        }).join('');
    }

    function navActionsHtml() {
        const running = state.loading || state.scan.status === 'running';
        const last = state.lastScan || {};
        const status = running
            ? `<span class="am-snapshot scanning"><span class="am-snapshot-dot"></span>正在扫描知识库…</span>`
            : last.at
                ? `<span class="am-snapshot" title="上一次成功扫描：${esc(last.id || '')}"><span class="am-snapshot-dot"></span><span class="am-snapshot-label">上次扫描 · </span>${esc(String(last.at).slice(5, 16))}</span>`
                : `<span class="am-snapshot"><span class="am-snapshot-dot"></span>尚未扫描</span>`;
        return `
            ${status}
            <button type="button" id="scanBtn" class="btn btn-primary btn-sm" data-action="scan" title="${running ? '正在扫描' : '开始完整扫描'}" ${running ? 'disabled' : ''}>
                <span>${running ? '扫描中…' : '开始扫描'}</span>
            </button>
        `;
    }

    function renderSelectionDock() {
        const dock = document.getElementById('selectionDock');
        if (!dock) return;
        const info = selectedIdsInfo();
        if (!info.count) {
            dock.classList.remove('show');
            dock.innerHTML = '';
            return;
        }
        dock.innerHTML = `
            <div class="am-selection-inner">
                <div class="am-selection-info">
                    <span class="am-selection-count">${info.count}</span>
                    <span class="am-selection-copy"><b>已选择 ${info.count} 个未引用附件${state.cleanupBlocked ? '（待检查）' : ''}</b><small>${state.cleanupBlocked ? '扫描范围不完整，自动清理已暂停' : `预计可释放 ${fmtBig(info.sizeMB)} · 清理前将重新校验`}</small></span>
                </div>
                <button type="button" class="btn no-shadow" data-action="clear-selection">清空</button>
                <button type="button" class="btn btn-warning" data-action="cleanup-preview" ${state.cleanupBlocked ? 'disabled' : ''}>生成清理预览</button>
            </div>
        `;
        requestAnimationFrame(() => dock.classList.add('show'));
    }

    function renderChrome() {
        const tabs = document.getElementById('primaryTabs');
        const actions = document.getElementById('navActions');
        const content = document.getElementById('pageContent');
        if (tabs) tabs.innerHTML = primaryTabsHtml();
        if (actions) actions.innerHTML = navActionsHtml();
        if (content) content.setAttribute('aria-labelledby', 'amtab-' + state.tab);
        renderSelectionDock();
    } 

    /* ────────────────────────────── 总览 ────────────────────────────── */
    function kpiHtml(target, iconName, accent, soft, label, valueHtml, foot) {
        return `
            <button type="button" class="ftd-kpi am-kpi" data-action="kpi" data-target="${target}" aria-label="${esc(label)}，点击查看详情">
                <span class="am-kpi-top">
                    <span class="ftd-kpi-icon" style="--ftd-accent:${accent};--ftd-accent-soft:${soft}">${icon(iconName, 17)}</span>
                    <span class="ftd-kpi-label">${esc(label)}</span>
                    ${icon('chevronRight', 14, 'am-kpi-arrow')}
                </span>
                <span class="ftd-kpi-value">${valueHtml}</span>
                <span class="ftd-kpi-foot">${foot}</span>
            </button>
        `;
    }

    function donutSvg(rate) {
        const r = 64;
        const dash = clamp(rate, 0, 100).toFixed(2);
        return `
            <svg viewBox="0 0 164 164" role="img" aria-label="附件引用率 ${fmtPct(rate)}">
                <circle cx="82" cy="82" r="${r}" fill="none" stroke="#f1f3f7" stroke-width="17"></circle>
                <circle cx="82" cy="82" r="${r}" fill="none" stroke="#e9a13a" stroke-width="17"></circle>
                <circle cx="82" cy="82" r="${r}" fill="none" stroke="#4c7ff5" stroke-width="17" pathLength="100" stroke-dasharray="${dash} ${(100 - Number(dash)).toFixed(2)}"></circle>
                <circle cx="82" cy="82" r="50" fill="none" stroke="#eef1f5" stroke-width="1"></circle>
            </svg>
        `;
    }

    function renderOverview() {
        const a = aggregateFiles();
        const last = state.lastScan;
        const broken = state.brokenRefs.length;
        const brokenDocs = new Set(state.brokenRefs.map((b) => b.docIndex)).size;
        const failedCount = last.failed + last.unsupported;
        const dup = duplicateSummary();
        const bigFiles = state.files.filter((f) => f.sizeMB > 50);
        const bigMB = bigFiles.reduce((s, f) => s + f.sizeMB, 0);
        const countRate = a.rate;
        const sizeRate = a.totalMB ? a.refMB / a.totalMB * 100 : 0;
        const unrefRate = 100 - countRate;
        const spaceUnrefRate = 100 - sizeRate;
        const unrefPart = sizeParts(a.unrefMB);
        const refPart = sizeParts(a.refMB);
        const totalPart = sizeParts(a.totalMB);
        const typeCount = a.exts.filter((e) => e.count > 0).length;
        const covPct = last.docs ? last.parsed / last.docs * 100 : 0;
        const hasAttention = broken > 0 || failedCount > 0;
        const reclaimLabel = state.cleanupBlocked ? '未引用附件空间' : '潜在可释放空间';
        const reclaimFoot = state.cleanupBlocked
            ? `${fmtInt(a.unrefFiles)} 个未引用附件 · 自动清理已暂停`
            : `${fmtInt(a.unrefFiles)} 个未引用附件 · 可恢复`;

        let banner = '';
        if (hasAttention) {
            banner = `
                <div class="am-banner warning">
                    <span class="am-banner-icon">${icon('shieldAlert', 18)}</span>
                    <div class="am-banner-copy">
                        <strong>${broken ? `${broken} 处失效引用，涉及 ${brokenDocs} 篇文档` : '扫描范围尚不完整'}${failedCount ? `；另有 ${last.failed} 篇解析失败、${last.unsupported} 篇不支持解析` : ''}</strong>
                        <p>${state.cleanupBlocked ? esc(state.cleanupBlockReason || '扫描范围不完整，自动清理已暂停。') : '清理前会重新校验引用关系；任何未确认的范围都不会进入自动清理。'}</p>
                    </div>
                    <div class="am-banner-actions">
                        <button type="button" class="am-link-btn" data-action="goto" data-tab="refs" data-ref-kind="broken">查看失效引用 ${icon('arrowRight', 12)}</button>
                        <button type="button" class="am-link-btn" data-action="open-scan-drawer">扫描范围</button>
                    </div>
                </div>
            `;
        } else {
            banner = `
                <div class="am-banner success">
                    <span class="am-banner-icon">${icon('checkCircle', 18)}</span>
                    <div class="am-banner-copy"><strong>引用完整性检查通过</strong><p>本次扫描未发现失效引用；已解析文档范围内可安全识别未引用附件。</p></div>
                </div>
            `;
        }

        const distBlock = (label, totalLabel, refLabel, refPct, unrefLabel, unrefPct) => `
            <div class="am-dist-block">
                <div class="am-dist-head"><b>${label}</b><span>${totalLabel}</span></div>
                <div class="am-track">
                    <span class="am-fill ref" style="width:${refPct.toFixed(2)}%"></span>
                    <span class="am-fill unref" style="width:${Math.max(0, 100 - refPct).toFixed(2)}%"></span>
                </div>
                <div class="am-dist-labels">
                    <span><i class="am-dot ref"></i>已引用 <b>${refLabel}</b> · ${fmtPct(refPct)}</span>
                    <span><i class="am-dot unref"></i>未引用 <b>${unrefLabel}</b> · ${fmtPct(unrefPct)}</span>
                </div>
            </div>
        `;

        const issues = `
            <div class="am-issue-grid">
                <button type="button" class="am-issue" data-action="goto" data-tab="refs" data-ref-kind="broken">
                    <span class="am-issue-icon red">${icon('alertTriangle', 16)}</span>
                    <span class="am-issue-body"><span class="am-issue-title">失效引用 <b>${broken}</b> 处</span><span class="am-issue-sub">涉及 ${brokenDocs} 篇文档 · 待定位</span></span>
                    ${icon('chevronRight', 15, 'am-issue-arrow')}
                </button>
                <button type="button" class="am-issue" data-action="open-scan-drawer">
                    <span class="am-issue-icon amber">${icon('alertTriangle', 16)}</span>
                    <span class="am-issue-body"><span class="am-issue-title">解析失败文档 <b>${last.failed}</b> 篇</span><span class="am-issue-sub">另有 ${last.unsupported} 篇格式不支持 · 不自动判定</span></span>
                    ${icon('chevronRight', 15, 'am-issue-arrow')}
                </button>
                <button type="button" class="am-issue" data-action="goto" data-tab="cleanup" data-sub="duplicates">
                    <span class="am-issue-icon purple">${icon('copy', 16)}</span>
                    <span class="am-issue-body"><span class="am-issue-title">重复冗余副本 <b>${dup.redundant}</b> 个</span><span class="am-issue-sub">${dup.groups} 组 · 理论可释放 ${fmtBig(dup.releaseMB)}</span></span>
                    ${icon('chevronRight', 15, 'am-issue-arrow')}
                </button>
                <button type="button" class="am-issue" data-action="goto" data-tab="files" data-big="1">
                    <span class="am-issue-icon blue">${icon('hardDrive', 16)}</span>
                    <span class="am-issue-body"><span class="am-issue-title">大文件 <b>${bigFiles.length}</b> 个</span><span class="am-issue-sub">超过 50 MB · 合计 ${fmtBig(bigMB)}</span></span>
                    ${icon('chevronRight', 15, 'am-issue-arrow')}
                </button>
            </div>
        `;

        return `
            <div class="am-main-inner">

                <section class="am-kpis" aria-label="核心指标">
                    ${kpiHtml('total', 'files', '#165bfa', '#eaf1ff', '附件总数', `${fmtInt(a.totalFiles)}<small>个</small>`, `${typeCount} 种文件类型 · 含无扩展名`)}
                    ${kpiHtml('space', 'hardDrive', '#0e8f88', '#e7f7f5', '总占用空间', `${totalPart.num}<small>${totalPart.unit}</small>`, `全部有效附件 · 去重累计`)}
                    ${kpiHtml('referenced', 'link', '#1a7f37', '#eaf6ee', '已引用附件', `${fmtInt(a.refFiles)}<small>个</small>`, `${refPart.num} ${refPart.unit} · 占 ${fmtPct(countRate)}`)}
                    ${kpiHtml('unreferenced', 'filePlus', '#b56512', '#fff3e2', '未引用附件', `${fmtInt(a.unrefFiles)}<small>个</small>`, `${unrefPart.num} ${unrefPart.unit} · 占 ${fmtPct(unrefRate)}`)}
                    ${kpiHtml('reclaim', 'stack', '#c4671d', '#fff0e3', reclaimLabel, `${unrefPart.num}<small>${unrefPart.unit}</small>`, reclaimFoot)}
                    ${kpiHtml('rate', 'target', '#5b5bd6', '#eff0ff', '资源引用率', `${countRate.toFixed(1)}<small>%</small>`, `已引用 ${fmtInt(a.refFiles)} / 共 ${fmtInt(a.totalFiles)} 个`)}
                </section>

                ${banner}

                <div class="am-two wide-left">
                    <section class="ftd-card am-card" aria-label="资源引用分布">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">资源引用分布</div>
                                <div class="ftd-card-sub">同时查看数量与空间；两种口径互斥，各自合计 100%</div>
                            </div>
                            <div class="am-card-head-side">
                                <span class="am-status-text"><i class="am-dot ref"></i>已引用</span>
                                <span class="am-status-text"><i class="am-dot unref"></i>未引用</span>
                            </div>
                        </div>
                        <div class="am-dist-layout">
                            <div class="am-donut">
                                ${donutSvg(countRate)}
                                <div class="am-donut-center"><span class="am-donut-value">${countRate.toFixed(1)}%</span><span class="am-donut-label">附件引用率</span></div>
                            </div>
                            <div class="am-dist-body">
                                ${distBlock('按文件数量', `共 ${fmtInt(a.totalFiles)} 个`, `${fmtInt(a.refFiles)} 个`, countRate, `${fmtInt(a.unrefFiles)} 个`, unrefRate)}
                                ${distBlock('按存储空间', `共 ${totalPart.num} ${totalPart.unit}`, `${fmtBig(a.refMB)}`, sizeRate, `${fmtBig(a.unrefMB)}`, spaceUnrefRate)}
                            </div>
                        </div>
                    </section>

                    <section class="ftd-card am-card am-clean-card" aria-label="快速清理">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">${state.cleanupBlocked ? '未引用附件占用' : '可释放空间'}</div>
                                <div class="ftd-card-sub">${state.cleanupBlocked ? '扫描范围不完整，暂时无法估算可安全释放的空间' : '建议先重新校验，再移入回收站'}</div>
                            </div>
                        </div>
                        <div class="am-clean-figure">${unrefPart.num}<small>${unrefPart.unit}</small></div>
                        <div class="am-clean-meta"><b>${fmtInt(a.unrefFiles)}</b> 个未引用附件 · 占全部附件 <b>${fmtPct(unrefRate)}</b></div>
                        <div class="am-clean-steps">
                            <span class="am-clean-step"><em>01</em>重新校验</span>
                            <span class="am-clean-step"><em>02</em>预览确认</span>
                            <span class="am-clean-step"><em>03</em>移入回收站</span>
                        </div>
                        <div class="am-clean-actions">
                            <button type="button" class="btn btn-primary btn-sm" data-action="cleanup-preview-all" ${(state.cleanupBlocked || !a.unrefFiles) ? 'disabled' : ''}>生成清理预览</button>
                            <button type="button" class="am-link-btn" data-action="goto" data-tab="refs" data-ref-kind="unreferenced">查看未引用附件 </button>
                        </div>
                    </section>
                </div>

                <div class="am-two">
                    <section class="ftd-card am-card" aria-label="需要关注">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">需要关注</div>
                                <div class="ftd-card-sub">异常项不会自动处理，确认后再执行</div>
                            </div>
                            <span class="am-chip ${hasAttention ? 'amber' : 'green'}">${hasAttention ? '有 ' + (broken + failedCount) + ' 项待确认' : '未发现异常'}</span>
                        </div>
                        ${issues}
                    </section>
                    <section class="ftd-card am-card" aria-label="本次扫描">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">本次扫描</div>
                                <div class="ftd-card-sub">${esc(last.at)} · 耗时 ${esc(last.duration)} 秒</div>
                            </div>
                            <span class="am-chip ${state.cleanupBlocked ? 'amber' : 'green'}">${icon(state.cleanupBlocked ? 'alertTriangle' : 'check', 11)} ${state.cleanupBlocked ? '部分解析' : '完整完成'}</span>
                        </div>
                        <div class="am-scan-scope">
                            <div class="am-scan-scope-head"><b>文档解析覆盖</b><span>${last.parsed} / ${last.docs} 篇 <strong>${fmtPct(covPct)}</strong></span></div>
                            <div class="am-track"><span class="am-fill green" style="width:${clamp(covPct, 0, 100).toFixed(2)}%"></span></div>
                            <div class="am-scan-pills">
                                <span class="am-chip green">成功解析 ${last.parsed}</span>
                                <span class="am-chip red">解析失败 ${last.failed}</span>
                                <span class="am-chip">不支持 ${last.unsupported}</span>
                            </div>
                        </div>
                        <div class="am-scan-stats">
                            <div class="am-scan-stat"><span>扫描时附件</span><b>${fmtInt(last.files)} 个</b></div>
                            <div class="am-scan-stat"><span>扫描文档</span><b>${fmtInt(last.docs)} 篇</b></div>
                            <div class="am-scan-stat"><span>引用异常</span><b>${fmtInt(last.invalidRefs)} 处</b></div>
                        </div>
                        <div class="am-scan-foot">
                            <div class="am-scan-foot-links">
                                <button type="button" class="am-link-btn" data-action="open-scan-drawer">扫描详情 ${icon('arrowRight', 12)}</button>
                            </div>
                            <span class="am-mono am-soft">${esc(last.id)}</span>
                        </div>
                    </section>
                </div>
            </div>
        `;
    }

    /* ────────────────────────────── 通用列表：排序 / 筛选 / 表格 / 分页 ────────────────────────────── */
    const SORT_OPTIONS = {
        file: [
            ['modified-desc', '最近修改'], ['modified-asc', '最早修改'],
            ['size-desc', '大小：从大到小'], ['size-asc', '大小：从小到大'],
            ['refDocs-desc', '引用文档最多'], ['refDocs-asc', '引用文档最少'],
            ['refCount-desc', '总引用次数最多'], ['refCount-asc', '总引用次数最少'],
            ['name-asc', '文件名 A–Z']
        ],
        ref: [
            ['refCount-desc', '总引用次数最多'], ['refDocs-desc', '引用文档最多'],
            ['refCount-asc', '总引用次数最少'], ['refDocs-asc', '引用文档最少'],
            ['size-desc', '大小：从大到小'], ['size-asc', '大小：从小到大'],
            ['modified-desc', '最近修改'], ['modified-asc', '最早修改'], ['name-asc', '文件名 A–Z']
        ],
        clean: [
            ['size-desc', '大小：从大到小'], ['size-asc', '大小：从小到大'],
            ['modified-desc', '最近修改'], ['modified-asc', '最早修改'], ['name-asc', '文件名 A–Z']
        ]
    };
    function sortSelectHtml(id, kind, by, dir) {
        const cur = `${by}-${dir}`;
        const opts = SORT_OPTIONS[kind].map(([val, label]) => `<option value="${val}" ${val === cur ? 'selected' : ''}>${esc(label)}</option>`).join('');
        return `<select id="${id}" class="gs-select am-filter" data-change="${id === 'fileSort' ? 'file-sort' : id === 'refSort' ? 'ref-sort' : 'clean-sort'}" aria-label="排序方式">${opts}</select>`;
    }
    function extOptionsHtml(agg, selected, mode = 'all') {
        const rows = agg.exts.filter((e) => (mode === 'unref' ? e.unrefCount > 0 : mode === 'ref' ? e.refCount > 0 : true)).map((e) => {
            const count = mode === 'unref' ? e.unrefCount : mode === 'ref' ? e.refCount : e.count;
            return `<option value="${e.ext}" ${selected === e.ext ? 'selected' : ''}>${esc(e.label)}（${fmtInt(count)}）</option>`;
        }).join('');
        return `<option value="all" ${selected === 'all' ? 'selected' : ''}>全部扩展名</option>${rows}`;
    }
    function emptyState(title, desc, resetAction = '') {
        return `<div class="gs-state-box">
            <div class="am-empty-icon">${icon('search', 28)}</div>
            <b>${esc(title)}</b>
            <span>${esc(desc)}</span>
            ${resetAction ? `<div><button type="button" class="gs-btn am-reset-btn" data-action="${resetAction}">清空筛选条件</button></div>` : ''}
        </div>`;
    }
    function pagerHtml(q, prefix) {
        if (!q.total) return '';
        return `<div class="am-pager">
            <span>显示第 <b>${q.start + 1}–${q.end}</b> 条，共 <b>${fmtInt(q.total)}</b> 条</span>
            <div class="am-pager-controls">
                <button type="button" class="gs-btn" data-action="${prefix}-page" data-page="${q.page - 1}" ${q.page <= 1 ? 'disabled' : ''}>${icon('chevronRight', 12)} 上一页</button>
                <span class="am-pager-page">${q.page} / ${q.pages}</span>
                <button type="button" class="gs-btn" data-action="${prefix}-page" data-page="${q.page + 1}" ${q.page >= q.pages ? 'disabled' : ''}>下一页 ${icon('chevronRight', 12)}</button>
            </div>
        </div>`;
    }
    function sortTh(label, key, cls, opts) {
        const active = opts.view.sortBy === key;
        const dir = active ? opts.view.sortDir : 'desc';
        const arrowCls = active ? ' active' : '';
        return `<th class="${cls || ''} am-clickable${arrowCls}" data-action="${opts.prefix}-sort-head" data-key="${key}" title="点击按${esc(label)}排序">
            <span class="am-th-inner">${esc(label)}${icon(dir === 'asc' ? 'arrowUp' : 'arrowDown', 12, 'am-sort-arrow')}</span>
        </th>`;
    }
    function applyIndeterminates(root = document) {
        $$('input[type="checkbox"][data-indeterminate="1"]', root).forEach((el) => { el.indeterminate = true; });
    }

    function fileTableHtml(q, prefix, opts = {}) {
        const { selectable = true, showRefCols = false, view = null } = opts;
        if (!q.total) return '';
        const selectableAll = selectable ? q.all.filter((f) => f.refDocs === 0) : [];
        const selectedVisible = selectableAll.filter((f) => state.selected.has(f.id)).length;
        const allSelected = selectableAll.length > 0 && selectedVisible === selectableAll.length;
        const indeterminate = selectedVisible > 0 && selectedVisible < selectableAll.length;
        const arrowHead = `<th class="check">${selectable ? `<input type="checkbox" class="am-check" data-check="page" data-prefix="${prefix}" aria-label="全选当前筛选下的未引用附件" title="全选当前筛选下的未引用附件" ${allSelected ? 'checked' : ''} ${selectableAll.length ? '' : 'disabled'} ${indeterminate ? 'data-indeterminate="1"' : ''}>` : ''}</th>`;

        let headCols = `<th>附件</th><th>类型</th>`;
        if (showRefCols) {
            headCols += view
                ? sortTh('引用文档', 'refDocs', 'num', { view, prefix }) + sortTh('总引用次数', 'refCount', 'num', { view, prefix })
                : '<th class="num">引用文档</th><th class="num">总引用次数</th>';
        } else {
            headCols += `<th>引用状态</th>`;
        }
        headCols += view ? sortTh('大小', 'size', 'num', { view, prefix }) : '<th class="num">大小</th>';
        headCols += (view ? sortTh('修改时间', 'modified', '', { view, prefix }) : '<th>修改时间</th>') + '<th class="center">操作</th>';

        const rows = q.items.map((f) => {
            const isSelected = state.selected.has(f.id) && f.refDocs === 0;
            const check = selectable
                ? `<input type="checkbox" class="am-check" data-check="file" data-prefix="${prefix}" data-id="${f.id}" aria-label="选择 ${esc(f.name)}" ${isSelected ? 'checked' : ''} ${f.refDocs > 0 ? 'disabled title="已被文档引用的附件不可清理"' : ''}>`
                : '';
            const refCols = showRefCols
                ? `<td class="num">${f.refDocs > 0 ? f.refDocs : '<span class="am-soft">—</span>'}</td>
                   <td class="num">${f.refCount > 0 ? f.refCount : '<span class="am-soft">—</span>'}</td>`
                : `<td>${f.refDocs > 0 ? `<span class="am-chip green">${f.refDocs} 篇文档</span>` : '<span class="am-chip amber">未发现引用</span>'}</td>`;
            return `
                <tr class="am-row am-click-row${isSelected ? ' is-selected' : ''}" data-file-row="${f.id}">
                    ${selectable ? `<td class="check">${check}</td>` : ''}
                    <td class="file-col">
                        <div class="am-file-cell">
                            ${fileThumbHtml(f)}
                            <span class="am-file-info">
                                <button type="button" class="am-file-link" data-action="open-file" data-id="${f.id}" title="${esc(f.name)}">${esc(f.name)}</button>
                                <span class="am-file-path" title="mdgo_assets/${esc(f.path)}">mdgo_assets/${esc(f.path)}</span>
                            </span>
                        </div>
                    </td>
                    <td>${extBadge(f.ext)}</td>
                    ${refCols}
                    <td class="num">${fmtFileSize(f.sizeMB)}</td>
                    <td class="am-soft">${esc(f.modified)}</td>
                    <td class="center">
                        <div class="am-cell-actions">
                            <button type="button" class="am-icon-btn" data-action="copy" data-copy="mdgo_assets/${esc(f.path)}" title="复制相对路径" aria-label="复制相对路径">${icon('copy', 14)}</button>
                            <button type="button" class="am-icon-btn" data-action="open-file" data-id="${f.id}" title="${f.refDocs ? '查看引用详情' : '查看附件详情'}" aria-label="查看附件详情">${icon('eye', 15)}</button>
                        </div>
                    </td>
                </tr>
            `;
        }).join('');

        return `<div class="am-table-wrap">
            <table class="am-table"><thead><tr>${selectable ? arrowHead : ''}${headCols}</tr></thead><tbody>${rows}</tbody></table>
        </div>`;
    }

    function sortExtIcon(activeKey, key, dir) {
        if (activeKey !== key) return '';
        return icon(dir === 'asc' ? 'arrowUp' : 'arrowDown', 12, 'am-sort-arrow');
    }

    /* ────────────────────────────── 文件分析 ────────────────────────────── */
    function renderFiles() {
        const a = aggregateFiles();
        const v = state.fileView;
        const exts = sortExts(a.exts, v.extSort, v.extDir);
        const curSortLabel = EXT_METRIC_LABEL[v.extSort] || '文件数量';

        const extSortOptions = Object.entries(EXT_METRIC_LABEL).map(([key, label]) =>
            `<option value="${key}" ${v.extSort === key ? 'selected' : ''}>${esc(label)}</option>`).join('');

        const bars = exts.map((e) => {
            const isCount = v.mode === 'count';
            const share = isCount ? e.countShare : e.sizeShare;
            const refPct = isCount ? (e.count ? e.refCount / e.count * 100 : 0) : (e.sizeMB ? e.refMB / e.sizeMB * 100 : 0);
            const mainLabel = isCount ? `${fmtInt(e.count)} 个` : fmtBig(e.sizeMB);
            const unrefLabel = isCount ? `${fmtInt(e.unrefCount)} 个` : fmtBig(e.unrefMB);
            return `
                <button type="button" class="am-ext-row" data-action="filter-ext" data-ext="${e.ext}" title="查看 ${esc(e.label)} 类型附件">
                    ${extBadge(e.ext)}
                    <span class="am-ext-row-main">
                        <span class="am-ext-row-head"><b>${mainLabel}</b><span>占 ${fmtPct(share)}</span></span>
                        <span class="am-track am-ext-track"><span class="am-fill ref" style="width:${clamp(refPct, 0, 100).toFixed(2)}%"></span><span class="am-fill unref" style="width:${clamp(100 - refPct, 0, 100).toFixed(2)}%"></span></span>
                    </span>
                    <span class="am-ext-row-value" title="未引用数量 / 空间"><i class="am-dot unref"></i>${unrefLabel}</span>
                </button>
            `;
        }).join('');

        const extHead = (key, label, cls = 'num') => {
            const active = v.extSort === key;
            const dir = active ? v.extDir : 'desc';
            return `<th class="${cls} am-clickable${active ? ' active' : ''}" data-action="ext-sort-head" data-key="${key}" title="点击按${esc(label)}排序">
                <span class="am-th-inner">${esc(label)}${icon(dir === 'asc' ? 'arrowUp' : 'arrowDown', 12, 'am-sort-arrow')}</span>
            </th>`;
        };
        const extRows = exts.map((e) => `
            <tr class="am-click-row" data-ext-row="${e.ext}">
                <td><button type="button" class="am-ext ${e.ext === 'none' ? 'wide' : ''}" style="--ext-color:${e.color};--ext-soft:${e.soft}" data-action="filter-ext" data-ext="${e.ext}">${esc(e.label)}</button></td>
                <td class="num">${fmtInt(e.count)}</td>
                <td class="num">${fmtBig(e.sizeMB)}</td>
                <td class="num">${fmtBig(e.avg)}</td>
                <td class="num">${fmtPct(e.rate)}</td>
                <td class="num">${fmtInt(e.unrefCount)}</td>
            </tr>
        `).join('');

        const q = viewQuery(v, null);
        const showRefCols = true;
        const hasFileFilter = !!(v.search || v.ext !== 'all' || v.refFilter !== 'all' || v.bigOnly);
        const filterNote = hasFileFilter
            ? `<div class="am-filter-note">
                    ${v.bigOnly ? `<span class="am-filter-chip">${icon('hardDrive', 12)} 大文件 &gt; 50 MB<button type="button" data-action="clear-big-only" aria-label="移除大文件筛选" title="移除筛选">${icon('x', 11)}</button></span>` : ''}
                    <button type="button" class="am-link-btn" data-action="reset-file-filters">清空全部筛选</button>
                </div>`
            : '';

        let tableHtml;
        if (!q.total) {
            tableHtml = emptyState('没有找到匹配的附件', '可以尝试更换关键词，或清空筛选条件后重新浏览。', 'reset-file-filters');
        } else {
            tableHtml = fileTableHtml(q, 'file', { selectable: true, showRefCols: true, view: v }) + pagerHtml(q, 'file');
        }

        return `
            <div class="am-main-inner">
                <div class="am-controls-row">
                    <div class="gs-seg am-seg-text" role="group" aria-label="分布视图">
                        <button type="button" class="${v.mode === 'count' ? 'on' : ''}" data-action="set-ext-view" data-mode="count">按文件数量</button>
                        <button type="button" class="${v.mode === 'size' ? 'on' : ''}" data-action="set-ext-view" data-mode="size">按占用空间</button>
                    </div>
                    <div class="am-controls-right">
                        <span class="am-label">排序</span>
                        <select id="extSort" class="gs-select am-filter" data-change="ext-sort" aria-label="类型排序指标">${extSortOptions}</select>
                        <button type="button" class="gs-btn gs-btn-icon" data-action="ext-dir" title="切换${v.extDir === 'desc' ? '升序' : '降序'}" aria-label="切换升序或降序">${icon(v.extDir === 'desc' ? 'arrowDown' : 'arrowUp', 15)}</button>
                        <span class="am-muted">当前按「${esc(curSortLabel)}」${v.extDir === 'desc' ? '从高到低' : '从低到高'}</span>
                    </div>
                </div>

                <div class="am-two wide-left">
                    <section class="ftd-card am-card" id="extChartCard" aria-label="扩展名分布">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">${v.mode === 'count' ? '文件数量分布' : '空间占用分布'}</div>
                            </div>
                            <div class="am-card-head-side">
                                <span class="am-status-text"><i class="am-dot ref"></i>已引用</span>
                                <span class="am-status-text"><i class="am-dot unref"></i>未引用</span>
                            </div>
                        </div>
                        <div class="am-ext-bars">${bars}</div>
                    </section>

                    <section class="ftd-card am-card" aria-label="类型指标">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">类型指标</div>
                            </div>
                            <span class="am-chip">${exts.length} 种类型</span>
                        </div>
                        <div class="am-table-wrap am-ext-table-wrap">
                            <table class="am-table mini am-ext-table">
                                <thead><tr>
                                    <th>类型</th>${extHead('count', '数量')}${extHead('size', '总大小')}${extHead('avg', '平均')}${extHead('rate', '引用率')}${extHead('unref', '未引用')}
                                </tr></thead>
                                <tbody>${extRows}</tbody>
                            </table>
                        </div>
                    </section>
                </div>

                <section class="ftd-card am-card" id="fileListCard" aria-label="附件明细">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">附件明细</div>
                        </div>
                        <span class="am-chip blue">${fmtInt(q.total)} 条结果</span>
                    </div>
                    <div class="am-toolbar">
                        <label class="ftd-search am-search">${icon('search', 14)}<input id="fileSearch" data-search="file" type="search" value="${esc(v.search)}" placeholder="搜索文件名或相对路径…" autocomplete="off" spellcheck="false" aria-label="搜索附件"></label>
                        <select id="fileExt" class="gs-select am-filter" data-change="file-ext" aria-label="按扩展名筛选">${extOptionsHtml(a, v.ext, 'all')}</select>
                        ${sortSelectHtml('fileSort', 'file', v.sortBy, v.sortDir)}
                        <div class="gs-seg am-seg-text" role="group" aria-label="按引用状态筛选">
                            <button type="button" class="${v.refFilter === 'all' ? 'on' : ''}" data-action="file-ref-filter" data-value="all">全部</button>
                            <button type="button" class="${v.refFilter === 'referenced' ? 'on' : ''}" data-action="file-ref-filter" data-value="referenced">已引用</button>
                            <button type="button" class="${v.refFilter === 'unreferenced' ? 'on' : ''}" data-action="file-ref-filter" data-value="unreferenced">未引用</button>
                        </div>
                    </div>
                    ${filterNote}
                    ${tableHtml}
                </section>
            </div>
        `;
    }

    /* ────────────────────────────── 引用分析 ────────────────────────────── */
    function refCardHtml(kind, iconName, tone, label, value, sub) {
        return `
            <button type="button" class="am-ref-card ${tone || ''} ${state.refKind === kind ? 'active' : ''}" data-action="set-ref-kind" data-kind="${kind}" aria-pressed="${state.refKind === kind}">
                <span class="am-ref-icon">${icon(iconName, 18)}</span>
                <span class="am-ref-body"><span class="am-ref-label">${esc(label)}</span><span class="am-ref-value">${value}</span><span class="am-ref-sub">${sub}</span></span>
                ${icon('chevronRight', 16, 'am-ref-arrow')}
            </button>
        `;
    }

    function brokenRowHtml(b) {
        const doc = DOCS[b.docIndex];
        if (!doc) return '';
        const loc = b.loc || `第 ${b.line} 行`;
        const tone = b.tone || 'red';
        return `
            <div class="am-broken-row">
                <div class="am-broken-top">
                    <span class="am-broken-doc">
                        ${docBadge(doc.type)}
                        <button type="button" class="am-doc-link" data-action="open-doc" data-doc-index="${doc.index}" title="打开引用文档（只读预览）">${esc(doc.name)}</button>
                    </span>
                    <span class="am-broken-path-mini" title="${esc(doc.path)}">${esc(doc.path)}</span>
                    <span class="am-chip ${tone}">${esc(b.reason)}</span>
                    <span class="am-status-text">${esc(b.type)} · ${esc(loc)}</span>
                    <div class="am-broken-actions">
                        <button type="button" class="gs-btn" data-action="locate-broken" data-id="${b.id}">${icon('eye', 12)}定位引用</button>
                        <button type="button" class="gs-btn" data-action="repair-broken" data-id="${b.id}">修复引用</button>
                        <button type="button" class="am-icon-btn" data-action="copy" data-copy="${esc(b.original)}" title="复制失效路径" aria-label="复制失效路径">${icon('copy', 14)}</button>
                    </div>
                </div>
                <div class="am-broken-paths">
                    <span class="am-path-bubble origin" title="文档中的原始引用路径">${esc(b.original)}</span>
                    ${icon('arrowRight', 13, 'am-broken-sep')}
                    <span class="am-path-bubble target" title="解析器尝试访问的目标路径">${esc(b.target)}</span>
                </div>
            </div>
        `;
    }

    function renderRefs() {
        const a = aggregateFiles();
        const broken = state.brokenRefs;
        const brokenDocs = new Set(broken.map((b) => b.docIndex)).size;
        const kind = state.refKind;
        const countRate = a.rate;

        const cards = `
            <div class="am-ref-cards" role="group" aria-label="引用关系分类">
                ${refCardHtml('referenced', 'link', '', '已引用附件', `${fmtInt(a.refFiles)}<small style="font-size:11px;font-weight:500;color:#95a0af"> 个</small>`, `${fmtBig(a.refMB)} 占用 · 占全部附件 ${fmtPct(countRate)}`)}
                ${refCardHtml('unreferenced', 'filePlus', 'tone-amber', '未引用附件', `${fmtInt(a.unrefFiles)}<small style="font-size:11px;font-weight:500;color:#95a0af"> 个</small>`, `${fmtBig(a.unrefMB)} · 需重新校验后清理`)}
                ${refCardHtml('broken', 'alertTriangle', 'tone-red', '失效引用', `${broken.length}<small style="font-size:11px;font-weight:500;color:#95a0af"> 处</small>`, `${brokenDocs} 篇文档 · 待处理`)}
            </div>
        `;

        let body = '';
        if (kind === 'broken') {
            const list = broken.length
                ? broken.map(brokenRowHtml).join('')
                : `<div class="gs-state-box"><div class="am-empty-icon" style="color:#3d9461">${icon('checkCircle', 28)}</div><b>未发现失效引用</b><span>当前已解析文档中的附件引用均能解析到有效路径。</span></div>`;
            body = `
                <section class="ftd-card am-card" aria-label="失效引用列表">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">失效引用</div>
                            <div class="ftd-card-sub">文档中写有引用，但解析后的目标路径下没有可用附件 · 修复前不会修改任何文档内容</div>
                        </div>
                        <div class="am-card-head-side">
                            <span class="am-chip red">${broken.length} 处 · ${brokenDocs} 篇文档</span>
                            <button type="button" class="gs-btn" data-action="broken-recheck" ${state.brokenChecking ? 'disabled' : ''}>${icon('refresh', 13, state.brokenChecking ? 'am-spin' : '')}${state.brokenChecking ? '检查中…' : '重新检查'}</button>
                        </div>
                    </div>
                    ${broken.length ? `<div class="am-broken-list">${list}</div>` : list}
                </section>
            `;
        } else {
            const isUnref = kind === 'unreferenced';
            const baseFilter = isUnref ? 'unreferenced' : 'referenced';
            const v = state.refView;
            const q = viewQuery(v, baseFilter);
            const title = isUnref ? '未引用附件' : '已引用附件';
            const sub = isUnref
                ? (state.cleanupBlocked ? '在已解析文档范围内未发现有效引用；扫描范围不完整，自动清理已暂停' : '在本次扫描覆盖的已解析文档范围内未发现有效引用；勾选后可生成清理预览')
                : '至少被一篇已解析文档引用；同一附件被多篇文档引用时，文件大小只计一次';
            const extraBanner = isUnref ? `
                <div class="am-banner warning">
                    <span class="am-banner-icon">${icon('shieldAlert', 18)}</span>
                    <div class="am-banner-copy"><strong>未引用不等于无用</strong><p>${state.cleanupBlocked ? esc(state.cleanupBlockReason || '扫描范围不完整，自动清理已暂停。') : `本次只有 ${state.lastScan.parsed} / ${state.lastScan.docs} 篇文档成功解析；解析失败或不支持解析的文档可能引用的附件，不会进入可清理建议。`}</p></div>
                    <div class="am-banner-actions"><button type="button" class="am-link-btn" data-action="open-scan-drawer">查看判定范围 ${icon('arrowRight', 12)}</button></div>
                </div>` : '';
            const table = q.total
                ? fileTableHtml(q, 'ref', { selectable: isUnref, showRefCols: !isUnref, view: v }) + pagerHtml(q, 'ref')
                : emptyState('没有找到匹配的附件', '可以尝试更换关键词，或清空筛选条件后重新浏览。', 'reset-ref-filters');
            body = `
                ${extraBanner}
                <section class="ftd-card am-card" aria-label="${esc(title)}列表">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">${title}</div>
                            <div class="ftd-card-sub">${sub}</div>
                        </div>
                        <span class="am-chip ${isUnref ? 'amber' : 'green'}">${fmtInt(q.total)} 个</span>
                    </div>
                    <div class="am-toolbar">
                        <label class="ftd-search am-search">${icon('search', 14)}<input id="refSearch" data-search="ref" type="search" value="${esc(v.search)}" placeholder="搜索文件名或相对路径…" autocomplete="off" spellcheck="false" aria-label="搜索附件"></label>
                        <select id="refExt" class="gs-select am-filter" data-change="ref-ext" aria-label="按扩展名筛选">${extOptionsHtml(a, v.ext, isUnref ? 'unref' : 'ref')}</select>
                        ${sortSelectHtml('refSort', 'ref', v.sortBy, v.sortDir)}
                        ${(v.search || v.ext !== 'all') ? `<button type="button" class="am-link-btn" data-action="reset-ref-filters">清空筛选</button>` : ''}
                    </div>
                    ${table}
                </section>
            `;
        }

        return `
            <div class="am-main-inner">
                ${cards}
                ${body}
            </div>
        `;
    }

    /* ────────────────────────────── 文档分析 ────────────────────────────── */
    function renderDocs() {
        const a = aggregateFiles();
        const sums = DOC_TYPES.reduce((acc, t) => {
            acc.docs += t.docs; acc.assets += t.assets; acc.refs += t.refs; acc.sizeMB += t.sizeMB;
            acc.images += t.images; acc.others += t.others;
            return acc;
        }, { docs: 0, assets: 0, refs: 0, sizeMB: 0, images: 0, others: 0 });
        const metric = state.docView.metric;
        const metricConfig = {
            refs: { field: 'refs', format: (v) => fmtInt(v), totalLabel: '引用次数' },
            assets: { field: 'assets', format: (v) => fmtInt(v), totalLabel: '引用附件数' },
            sizeMB: { field: 'sizeMB', format: (v) => fmtBig(v), totalLabel: '附件占用空间' }
        }[metric];
        const metricTotal = sums[metricConfig.field];
        const bars = DOC_TYPES.map((t) => {
            const val = t[metricConfig.field];
            const share = metricTotal ? val / metricTotal * 100 : 0;
            const meta = docTypeMeta(t.type);
            return `
                <div class="am-doc-bar-row">
                    <div class="am-doc-bar-label">
                        ${docBadge(t.type)}
                        <div><b>${esc(t.type)}</b><span>${fmtInt(t.docs)} 篇文档</span></div>
                    </div>
                    <div class="am-doc-bar-track" title="${esc(t.type)} ${metricConfig.totalLabel}：${metricConfig.format(val)}（${fmtPct(share)}）">
                        <span class="am-doc-bar-fill" style="--dt-color:${meta.color};width:${clamp(share, 0, 100).toFixed(2)}%"></span>
                    </div>
                    <div class="am-doc-bar-value"><b>${metricConfig.format(val)}</b><small>${fmtPct(share)}</small></div>
                </div>
            `;
        }).join('');

        const typeRows = DOC_TYPES.map((t) => {
            const meta = docTypeMeta(t.type);
            return `
                <tr>
                    <td><span class="am-broken-doc">${docBadge(t.type)}<b>${esc(t.type)}</b></span></td>
                    <td class="num">${fmtInt(t.docs)}</td>
                    <td class="num">${fmtInt(t.assets)}</td>
                    <td class="num">${fmtInt(t.refs)}</td>
                    <td class="num">${fmtBig(t.sizeMB)}</td>
                    <td class="num">${(t.refs / t.docs).toFixed(1)} 次</td>
                    <td class="num">${fmtInt(t.images)}</td>
                    <td class="num">${fmtInt(t.others)}</td>
                </tr>
            `;
        }).join('');

        const ranked = [...DOCS].sort((x, y) => {
            if (state.docView.rank === 'size') return y.sizeMB - x.sizeMB || y.refs - x.refs;
            return y.refs - x.refs || y.sizeMB - x.sizeMB;
        }).slice(0, 10);
        const rankRows = ranked.map((d, i) => {
            const activeRefs = state.docView.rank === 'refs';
            return `
                <tr>
                    <td class="rank">${String(i + 1).padStart(2, '0')}</td>
                    <td class="file-col-mini">
                        <button type="button" class="am-file-link" data-action="open-doc" data-doc-index="${d.index}" title="${esc(d.name)}">${esc(d.name)}</button>
                        <span class="am-file-path" title="${esc(d.path)}">${esc(d.path)}</span>
                    </td>
                    <td><span class="am-broken-doc">${docBadge(d.type)}<span>${esc(d.type)}</span></span></td>
                    <td class="num">${fmtInt(d.assets)}</td>
                    <td class="num ${activeRefs ? 'rank-col-active' : ''}"><b>${fmtInt(d.refs)}</b></td>
                    <td class="num ${activeRefs ? '' : 'rank-col-active'}"><b>${fmtBig(d.sizeMB)}</b></td>
                </tr>
            `;
        }).join('');

        const cumulative = Math.round(sums.sizeMB * 100) / 100;
        const actual = a.totalMB;
        const over = Math.round((cumulative - actual) * 100) / 100;
        const actualRatio = cumulative ? actual / cumulative * 100 : 0;

        return `
            <div class="am-main-inner">
                <section class="ftd-card am-card" aria-label="文档分析概览">
                    <div class="am-inline-stats">
                        <div class="am-inline-stat"><span>已解析文档</span><b>${fmtInt(sums.docs)}<small>篇</small></b><em>成功解析范围，纳入本次引用判定</em></div>
                        <div class="am-inline-stat"><span>文档类型</span><b>${DOC_TYPES.length}<small>种</small></b><em>Markdown / HTML / 文本 / 大纲笔记 / 思维导图</em></div>
                        <div class="am-inline-stat"><span>引用附件数（按类型累计）</span><b>${fmtInt(sums.assets)}<small>个</small></b><em>同一附件可在多类型中分别计入</em></div>
                        <div class="am-inline-stat"><span>附件引用总次数</span><b>${fmtInt(sums.refs)}<small>次</small></b><em>同一文档内重复引用累加次数</em></div>
                    </div>
                </section>

                <div class="am-two wide-left">
                    <section class="ftd-card am-card" aria-label="文档类型引用分布">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">文档类型引用分布</div>
                                <div class="ftd-card-sub">切换指标，查看各文档类型的引用规模</div>
                            </div>
                            <div class="gs-seg am-seg-text" role="group" aria-label="文档类型统计指标">
                                <button type="button" class="${metric === 'refs' ? 'on' : ''}" data-action="doc-metric" data-metric="refs">引用次数</button>
                                <button type="button" class="${metric === 'assets' ? 'on' : ''}" data-action="doc-metric" data-metric="assets">引用附件数</button>
                                <button type="button" class="${metric === 'sizeMB' ? 'on' : ''}" data-action="doc-metric" data-metric="sizeMB">占用空间</button>
                            </div>
                        </div>
                        <div class="am-doc-bars">${bars}</div>
                    </section>

                    <section class="ftd-card am-card" aria-label="统计口径说明">
                        <div class="ftd-card-head">
                            <div>
                                <div class="ftd-card-title">统计口径说明</div>
                                <div class="ftd-card-sub">按文档类型累计的空间，可能大于文件系统里的实际占用</div>
                            </div>
                            <span class="am-chip outline">${icon('info', 12)} 避免误读</span>
                        </div>
                        <div class="am-compare">
                            <div class="am-compare-row">
                                <div class="am-compare-head"><span>mdgo_assets 物理附件实际占用</span><b>${fmtBig(actual)}</b></div>
                                <div class="am-compare-track"><span class="am-compare-fill actual" style="width:${clamp(actualRatio, 0, 100).toFixed(2)}%"></span></div>
                            </div>
                            <div class="am-compare-row">
                                <div class="am-compare-head"><span>按文档类型分别计入的附件占用之和</span><b>${fmtBig(cumulative)}</b></div>
                                <div class="am-compare-track"><span class="am-compare-fill total" style="width:100%"></span></div>
                            </div>
                            <div class="am-compare-delta">
                                ${icon('info', 15)}
                            <div>两者相差 <b>${fmtBig(over)}</b>，来自同一附件被 Markdown、HTML、大纲笔记、思维导图等不同类型的文档共同引用。<b>这不是实际新增的空间。</b></div>
                            </div>
                        </div>
                        <div class="am-scan-pills">
                            <span class="am-chip green">成功解析 ${state.lastScan.parsed}</span>
                            <span class="am-chip red">解析失败 ${state.lastScan.failed}</span>
                            <span class="am-chip">不支持解析 ${state.lastScan.unsupported}</span>
                        </div>
                    </section>
                </div>

                <section class="ftd-card am-card" aria-label="文档类型指标">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">文档类型指标</div>
                            <div class="ftd-card-sub">附件总大小为该类型文档引用附件的去重后大小；同一附件可在多个类型中计入</div>
                        </div>
                        <span class="am-chip">${fmtInt(sums.docs)} 篇已解析文档</span>
                    </div>
                    <div class="am-table-wrap">
                        <table class="am-table">
                            <thead><tr>
                                <th>文档类型</th><th class="num">文档数</th><th class="num">引用附件数</th><th class="num">引用次数</th>
                                <th class="num">附件总大小</th><th class="num">篇均引用次数</th><th class="num">图片数量</th><th class="num">其他附件</th>
                            </tr></thead>
                            <tbody>${typeRows}</tbody>
                        </table>
                    </div>
                </section>

                <section class="ftd-card am-card" aria-label="文档排行">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">文档排行 TOP 10</div>
                            <div class="ftd-card-sub">${state.docView.rank === 'refs' ? '按附件引用次数排序 · 点击文档可查看引用定位预览' : '按引用的附件占用空间排序 · 同一附件在单篇文档内只计一次大小'}</div>
                        </div>
                        <div class="gs-seg am-seg-text" role="group" aria-label="文档排行指标">
                            <button type="button" class="${state.docView.rank === 'refs' ? 'on' : ''}" data-action="doc-rank" data-rank="refs">按引用次数</button>
                            <button type="button" class="${state.docView.rank === 'size' ? 'on' : ''}" data-action="doc-rank" data-rank="size">按占用空间</button>
                        </div>
                    </div>
                    <div class="am-table-wrap">
                        <table class="am-table mini am-rank-table">
                            <thead><tr>
                                <th>#</th><th>文档</th><th>类型</th><th class="num">引用附件数</th>
                                <th class="num ${state.docView.rank === 'refs' ? 'active' : ''}">引用次数</th>
                                <th class="num ${state.docView.rank === 'size' ? 'active' : ''}">附件占用</th>
                            </tr></thead>
                            <tbody>${rankRows}</tbody>
                        </table>
                    </div>
                </section>
            </div>
        `;
    }

    /* ────────────────────────────── 清理与回收 ────────────────────────────── */
    function duplicateSummary() {
        const s = state.duplicateSummary || {};
        return {
            groups: Number.isFinite(s.groups) ? s.groups : state.duplicates.length,
            redundant: s.redundant || 0,
            releaseMB: s.releaseMB || 0,
            occupiedMB: s.occupiedMB || 0
        };
    }

    function recordReleased(rec) {
        return Math.round(rec.files.filter((f) => f.status === 'moved').reduce((s, f) => s + f.sizeMB, 0) * 100) / 100;
    }

    function cleanupBannerHtml() {
        const blocked = !!state.cleanupBlocked;
        const detail = blocked
            ? (state.cleanupBlockReason || '扫描范围不完整，自动清理已暂停。')
            : `只有本次成功解析的 ${state.lastScan.parsed} / ${state.lastScan.docs} 篇文档纳入引用判定；${state.lastScan.failed} 篇解析失败、${state.lastScan.unsupported} 篇不支持解析。相关附件不会进入自动清理建议。`;
        return `<div class="am-banner warning">
            <span class="am-banner-icon">${icon('shieldAlert', 18)}</span>
            <div class="am-banner-copy">
                <strong>${blocked ? '扫描范围不完整，自动清理已暂停' : '未引用不等于无用，清理前会重新校验'}</strong>
                <p>${esc(detail)}</p>
            </div>
            <div class="am-banner-actions"><button type="button" class="am-link-btn" data-action="open-scan-drawer">查看扫描范围 ${icon('arrowRight', 12)}</button></div>
        </div>`;
    }

    function cleanupOrphansHtml() {
        const a = aggregateFiles();
        const v = state.cleanup;
        const blocked = !!state.cleanupBlocked;
        const q = viewQuery(v, 'unreferenced');
        const qMB = Math.round(q.all.reduce((s, f) => s + f.sizeMB, 0) * 100) / 100;
        const selectableIds = q.all.map((f) => f.id);
        const allSelected = selectableIds.length > 0 && selectableIds.every((id) => state.selected.has(id));
        const typeChips = a.exts.filter((e) => e.unrefCount > 0).map((e) =>
            `<button type="button" class="gs-quick ${v.ext === e.ext ? 'on' : ''}" data-action="clean-ext" data-ext="${e.ext}">${esc(e.label)} <span class="am-quick-n">${fmtInt(e.unrefCount)}</span></button>`
        ).join('');
        const tableHtml = q.total
            ? fileTableHtml(q, 'clean', { selectable: true, showRefCols: false, view: v }) + pagerHtml(q, 'clean')
            : emptyState(a.unrefFiles && (v.search || v.ext !== 'all') ? '没有找到匹配的可清理附件' : '当前没有可清理的未引用附件', v.search || v.ext !== 'all' ? '可以尝试更换关键词，或查看全部类型。' : '本次扫描没有发现可以进入清理流程的未引用附件。', v.search || v.ext !== 'all' ? 'reset-clean-filters' : '');

        return `
            ${cleanupBannerHtml()}
            <section class="ftd-card am-card" id="cleanupListCard" aria-label="${blocked ? '未引用附件（待确认）' : '可清理附件'}">
                <div class="ftd-card-head">
                    <div>
                        <div class="ftd-card-title">${blocked ? '未引用附件（待确认）' : '可清理附件'}</div>
                        <div class="ftd-card-sub">${blocked ? '仅在已解析文档中未发现引用，不能确认可安全清理；自动清理已暂停。可搜索、筛选并查看详情。' : '仅包含在已解析文档范围内未发现引用的附件 · 点击类型筛选，或直接搜索文件名'}</div>
                    </div>
                    <span class="am-chip amber">${fmtInt(q.total)} 个 · ${fmtBig(qMB)}</span>
                </div>
                <div class="gs-quick-row am-ext-quick">
                    <span class="gs-quick-label">按类型</span>
                    <button type="button" class="gs-quick ${v.ext === 'all' ? 'on' : ''}" data-action="clean-ext" data-ext="all">全部 <span class="am-quick-n">${fmtInt(a.unrefFiles)}</span></button>
                    ${typeChips}
                </div>
                <div class="am-toolbar">
                    <label class="ftd-search am-search">${icon('search', 14)}<input id="cleanSearch" data-search="clean" type="search" value="${esc(v.search)}" placeholder="搜索未引用附件…" autocomplete="off" spellcheck="false" aria-label="搜索未引用附件"></label>
                    ${sortSelectHtml('cleanSort', 'clean', v.sortBy, v.sortDir)}
                    ${(v.search || v.ext !== 'all') ? `<button type="button" class="am-link-btn" data-action="reset-clean-filters">清空筛选</button>` : ''}
                    <span class="am-toolbar-spacer"></span>
                    <button type="button" class="gs-btn am-select-all" data-action="select-all-filter" data-prefix="clean" ${(q.total && !blocked) ? '' : 'disabled'}>${icon(allSelected ? 'check' : 'checkCircle', 13)}${allSelected ? '取消全选' : '全选筛选结果'}</button>
                </div>
                ${tableHtml}
            </section>
        `;
    }

    function cleanupDuplicatesHtml() {
        const dup = duplicateSummary();
        const cards = state.duplicates.map((g) => {
            const copies = g.copies.length;
            const refCopies = g.copies.filter((c) => c.refDocs > 0).length;
            const referencedDocs = g.copies.reduce((s, c) => s + c.refDocs, 0);
            const statusChip = refCopies > 1
                ? `<span class="am-chip amber">需先合并引用</span>`
                : referencedDocs > 0
                    ? `<span class="am-chip teal">${referencedDocs} 篇文档引用</span>`
                    : `<span class="am-chip green">未被引用</span>`;
            const thumbCount = Math.min(3, copies);
            return `
                <article class="ftd-card am-card am-dup-card">
                    <div class="am-dup-head">
                        <div class="am-dup-thumbs">${Array.from({ length: thumbCount }, () => thumbHtml(g.ext, g.previewUrl, g.name)).join('')}</div>
                        <div class="am-dup-titlebox">
                            <div class="am-dup-name" title="${esc(g.name)}">${esc(g.name)}</div>
                            <div class="am-dup-meta"><span>${copies} 个相同内容副本</span><span>·</span><span>SHA-256 <code title="${esc(g.hash)}">${esc(g.hash.slice(0, 10))}…</code></span></div>
                        </div>
                        ${statusChip}
                    </div>
                    <div class="am-dup-metrics">
                        <div class="am-dup-metric"><span>单文件大小</span><b>${fmtFileSize(g.sizeMB)}</b></div>
                        <div class="am-dup-metric"><span>冗余副本</span><b>${copies - 1} 个</b></div>
                        <div class="am-dup-metric"><span>理论可释放</span><b>${fmtFileSize(g.sizeMB * (copies - 1))}</b></div>
                    </div>
                    <div class="am-dup-foot">
                        <span class="am-muted">${refCopies} 个副本被引用 · ${copies - refCopies} 个未引用</span>
                        <button type="button" class="btn btn-primary btn-sm" data-action="dup-process" data-id="${g.id}">处理</button>
                    </div>
                </article>
            `;
        }).join('');
        return `
            <div class="am-banner info">
                <span class="am-banner-icon">${icon('info', 18)}</span>
                <div class="am-banner-copy">
                    <strong>重复文件 ≠ 可以直接删除</strong>
                    <p>内容哈希一致只代表内容相同。若不同副本分别被不同文档引用，必须先合并引用路径、确认文档解析正常，再把冗余副本移入回收站。</p>
                </div>
                <span class="am-chip blue">P1 增强能力预览</span>
            </div>
            <div class="am-mini-metrics">
                <div class="am-mini-metric"><span>重复文件组</span><b>${dup.groups} 组</b></div>
                <div class="am-mini-metric"><span>冗余副本</span><b>${dup.redundant} 个</b></div>
                <div class="am-mini-metric"><span>理论可释放空间</span><b>${fmtBig(dup.releaseMB)}</b></div>
                <div class="am-mini-metric"><span>重复文件总占用</span><b>${fmtBig(dup.occupiedMB)}</b></div>
            </div>
            <div class="am-dup-grid">${cards}</div>
        `;
    }

    function cleanupBinHtml() {
        const items = state.bin;
        const totalMB = Math.round(items.reduce((s, b) => s + b.sizeMB, 0) * 100) / 100;
        const selectedIds = state.binSelected;
        const allSelected = items.length > 0 && items.every((b) => selectedIds.has(b.id));
        const selectedCount = items.filter((b) => selectedIds.has(b.id)).length;
        const selectedMB = Math.round(
            items.filter((b) => selectedIds.has(b.id)).reduce((s, b) => s + b.sizeMB, 0) * 100
        ) / 100;
        let content;
        if (!items.length) {
            content = `<div class="gs-state-box"><div class="am-empty-icon" style="color:#3d9461">${icon('rotateCcw', 28)}</div><b>回收站是空的</b><span>从可清理附件移入回收站的文件会出现在这里，并可随时恢复。</span></div>`;
        } else {
            const rows = items.map((b) => `
                <tr>
                    <td class="check"><input type="checkbox" class="am-check" data-check="bin" data-id="${b.id}" ${selectedIds.has(b.id) ? 'checked' : ''} aria-label="选择 ${esc(b.name)}"></td>
                    <td class="file-col">
                        <div class="am-file-cell">
                            ${thumbHtml(b.ext, b.previewUrl || '', b.name)}
                            <span class="am-file-info"><span class="am-dup-name" title="${esc(b.name)}">${esc(b.name)}</span><span class="am-file-path">${esc(extMeta(b.ext).label)} · ${fmtFileSize(b.sizeMB)}</span></span>
                        </div>
                    </td>
                    <td><span class="am-file-path" style="display:block;max-width:270px" title="mdgo_assets/${esc(b.path)}">mdgo_assets/${esc(b.path)}</span></td>
                    <td class="num">${fmtFileSize(b.sizeMB)}</td>
                    <td><span>${esc(b.deletedAt)}</span><span class="am-sub-line am-mono">${esc(b.task)}</span></td>
                    <td>${b.conflict ? `<span class="am-chip amber" title="原路径已存在同名文件，恢复时不会覆盖">原路径被占用</span>` : `<span class="am-chip green">可恢复</span>`}</td>
                    <td>
                        <div class="am-bin-actions">
                            <button type="button" class="am-icon-btn" data-action="restore-bin" data-id="${b.id}" title="恢复" aria-label="恢复">${icon('rotateCcw', 12)}</button>
                            <button type="button" class="am-icon-btn" data-action="copy" data-copy="mdgo_assets/${esc(b.path)}" title="复制原路径" aria-label="复制原路径">${icon('copy', 14)}</button>
                        </div>
                    </td>
                </tr>
            `).join('');
            content = `<div class="am-table-wrap"><table class="am-table">
                <thead><tr><th class="check"><input type="checkbox" class="am-check" data-check="bin" data-id="__all__" ${allSelected ? 'checked' : ''} aria-label="全选回收站"></th><th>文件</th><th>原路径</th><th class="num">大小</th><th>删除时间 / 清理任务</th><th>恢复状态</th><th>操作</th></tr></thead>
                <tbody>${rows}</tbody>
            </table></div>`;
        }
        const actions = items.length ? `
            <div class="am-toolbar am-bin-toolbar">
                <span class="am-muted">已选 ${selectedCount} 个 · ${fmtBig(selectedMB)}</span>
                <span class="am-toolbar-spacer"></span>
                <button type="button" class="btn btn-sm btn-success" data-action="restore-batch" ${selectedCount ? '' : 'disabled'}>批量恢复</button>
                <button type="button" class="btn btn-sm btn-danger" data-action="purge-batch" ${selectedCount ? '' : 'disabled'}>批量永久删除</button>
                <button type="button" class="btn btn-danger btn-sm" data-action="purge-all">永久删除所有</button>
            </div>` : '';
        return `
            <div class="am-banner success">
                <span class="am-banner-icon">${icon('rotateCcw', 18)}</span>
                <div class="am-banner-copy"><strong>回收站是清理的安全缓冲</strong><p>移入回收站的文件不再参与正常资源统计。恢复前会检查原路径；如果已有同名文件，将使用新名称恢复，不会覆盖。</p></div>
            </div>
            <section class="ftd-card am-card" aria-label="回收站">
                <div class="ftd-card-head">
                    <div>
                        <div class="ftd-card-title">回收站</div>
                        <div class="ftd-card-sub">支持单条 / 批量恢复，以及批量 / 全部永久删除；永久删除后不可恢复</div>
                    </div>
                    <span class="am-chip outline">${fmtInt(items.length)} 个文件 · ${fmtBig(totalMB)}</span>
                </div>
                ${actions}
                ${content}
            </section>
        `;
    }

    function cleanupMovedHtml() {
        const moved = state.pathMovedRefs || [];
        let content;
        if (!moved.length) {
            content = `<div class="gs-state-box"><div class="am-empty-icon" style="color:#3d9461">${icon('checkCircle', 28)}</div><b>未发现需要变更路径的引用</b><span>文档位置未发生变化时，所有附件引用路径都保持有效。</span></div>`;
        } else {
            // 按文档分组：同一文档下的多条路径变更归为一组，方便逐条查看。
            const byDoc = new Map();
            for (const m of moved) {
                if (!byDoc.has(m.docIndex)) byDoc.set(m.docIndex, { doc: m, rows: [] });
                byDoc.get(m.docIndex).rows.push(m);
            }
            const cards = Array.from(byDoc.values()).map(({ doc, rows }) => `
                <article class="ftd-card am-card">
                    <div class="ftd-card-head">
                        <div>
                            <div class="ftd-card-title">${esc(doc.doc)}</div>
                            <div class="ftd-card-sub"><span class="am-mono">${esc(doc.doc_path)}</span> · ${esc(doc.doc_type)} · 第 ${fmtInt(doc.line)} 行起</div>
                        </div>
                        <div style="gap:6px">
                            <span class="am-chip amber">${rows.length} 处路径漂移</span>
                            <button type="button" class="btn btn-primary btn-sm" data-action="fix-path-doc" data-doc-index="${doc.docIndex}">处理</button>
                        </div>
                    </div>
                    <div class="am-table-wrap" style="margin-top:4px">
                        <table class="am-table">
                            <thead><tr><th>文档中原始写法</th><th>文档当前正确相对路径</th><th>附件实际位置</th><th>状态</th></tr></thead>
                            <tbody>
                                ${rows.map((r) => `
                                    <tr>
                                        <td><span class="am-path-bubble origin" title="${esc(r.original)}">${esc(r.original)}</span></td>
                                        <td><span class="am-file-path am-mono" title="${esc(r.expectedRel || r.expected)}">${esc(r.expectedRel || r.expected)}</span></td>
                                        <td><span class="am-file-path am-mono" title="${esc(r.actual)}">${esc(r.actual)}</span></td>
                                        <td><span class="am-chip amber">位置已变更</span></td>
                                    </tr>
                                `).join('')}
                            </tbody>
                        </table>
                    </div>
                </article>
            `).join('');
            content = `<div>${cards}</div>`;
        }
        return `
            <div class="am-banner warning">
                <span class="am-banner-icon">${icon('alertTriangle', 18)}</span>
                <div class="am-banner-copy"><strong>这些文件仍然存在，但文档里的引用路径已经不准</strong><p>通常发生在文档被移动到其它目录后，相对路径仍指向旧位置。附件实际未被删除；建议把这条路径替换为“文档当前正确相对路径”列显示的路径。</p></div>
            </div>
            <section class="ftd-card am-card" aria-label="路径变更">
                <div class="ftd-card-head">
                    <div>
                        <div class="ftd-card-title">路径变更</div>
                        <div class="ftd-card-sub">按文档分组展示；仅列出“文件仍存在但引用路径已漂移”的附件</div>
                    </div>
                    <div style="gap:6px">
                        <span class="am-chip outline">${fmtInt(moved.length)} 处 · ${fmtInt(new Set(moved.map((m) => m.docIndex)).size)} 篇文档</span>
                        <button type="button" class="btn btn-primary btn-sm" data-action="fix-path-all" ${moved.length ? '' : 'disabled'}>一键处理所有</button>
                    </div>
                </div>
                ${content}
            </section>
        `;
    }

    function cleanupRecordsHtml() {
        const view = state.recordView;
        let content;
        if (view === 'restore') {
            if (!state.restores.length) {
                content = `<div class="gs-state-box"><div class="am-empty-icon">${icon('rotateCcw', 28)}</div><b>暂无恢复记录</b><span>从回收站恢复附件后，恢复记录会出现在这里。</span></div>`;
            } else {
                const rows = state.restores.map((r) => `
                    <tr>
                        <td><span class="am-record-id">${esc(r.id)}</span></td>
                        <td>${esc(r.at)}</td>
                        <td>${esc(r.fileName)}</td>
                        <td><span class="am-file-path" style="display:block;max-width:270px" title="${esc(r.path)}">${esc(r.path)}</span></td>
                        <td><span class="am-file-path" style="display:inline">${esc(r.task)}</span></td>
                    </tr>
                `).join('');
                content = `<div class="am-table-wrap"><table class="am-table">
                    <thead><tr><th>恢复 ID</th><th>恢复时间</th><th>恢复文件</th><th>恢复后的路径</th><th>来源清理任务</th></tr></thead>
                    <tbody>${rows}</tbody>
                </table></div>`;
            }
        } else {
            if (!state.records.length) {
                content = `<div class="gs-state-box"><div class="am-empty-icon">${icon('clock', 28)}</div><b>暂无清理记录</b><span>完成一次清理后，任务记录会出现在这里。</span></div>`;
            } else {
                const rows = state.records.map((r) => `
                    <tr>
                        <td><span class="am-record-id">${esc(r.id)}</span></td>
                        <td>${esc(r.at.slice(0, 16))}</td>
                        <td class="num">${fmtInt(r.fileCount)} 个</td>
                        <td class="num">${fmtBig(recordReleased(r))}</td>
                        <td>${r.failed > 0 ? `<span class="am-chip amber">部分失败 · ${r.failed}</span>` : `<span class="am-chip green">全部成功</span>`}</td>
                        <td><button type="button" class="btn btn-sm no-shadow" data-action="open-record" data-id="${esc(r.id)}">查看详情</button></td>
                    </tr>
                `).join('');
                content = `<div class="am-table-wrap"><table class="am-table">
                    <thead><tr><th>清理任务 ID</th><th>执行时间</th><th class="num">清理文件数</th><th class="num">实际释放</th><th>结果</th><th>操作</th></tr></thead>
                    <tbody>${rows}</tbody>
                </table></div>`;
            }
        }
        return `
            <section class="ftd-card am-card" aria-label="清理记录">
                <div class="ftd-card-head">
                    <div>
                        <div class="ftd-card-title">${view === 'restore' ? '恢复记录' : '清理任务记录'}</div>
                        <div class="ftd-card-sub">${view === 'restore' ? '每次从回收站恢复附件都会留痕，便于追踪资源去向' : '每次资源清理都会生成任务 ID，可追溯移入回收站的文件与失败原因'}</div>
                    </div>
                    <span class="am-chip outline">${icon('clock', 12)} ${fmtInt(view === 'restore' ? state.restores.length : state.records.length)} 条记录</span>
                </div>
                <div class="am-records-toggle">
                    <div class="gs-seg am-seg-text" role="group" aria-label="记录类型">
                        <button type="button" class="${view === 'cleanup' ? 'on' : ''}" data-action="record-view" data-value="cleanup">清理任务</button>
                        <button type="button" class="${view === 'restore' ? 'on' : ''}" data-action="record-view" data-value="restore">恢复记录</button>
                    </div>
                    <span class="am-muted">清理任务会保留成功、失败与跳过信息</span>
                </div>
                ${content}
            </section>
        `;
    }

    function renderCleanup() {
        const a = aggregateFiles();
        const sub = state.cleanup.sub;
        const moved = state.pathMovedRefs || [];
        const countMap = {
            orphans: a.unrefFiles,
            duplicates: state.duplicates.length,
            moved: moved.length,
            bin: state.bin.length,
            records: state.records.length,
        };
        const subDefs = [
            ['orphans', state.cleanupBlocked ? '未引用附件' : '可清理附件'],
            ['duplicates', '重复文件'],
            ['moved', '路径变更'],
            ['bin', '回收站'],
            ['records', '清理记录'],
        ];
        const subnav = `<div class="am-subtabs" role="tablist" aria-label="清理与回收视图">
            ${subDefs.map(([key, label]) => `<button type="button" role="tab" aria-selected="${sub === key}" class="am-subtab ${sub === key ? 'active' : ''}" data-action="cleanup-sub" data-sub="${key}">${label}<span class="am-subtab-count">${fmtInt(countMap[key])}</span></button>`).join('')}
        </div>`;
        const body = sub === 'duplicates' ? cleanupDuplicatesHtml()
            : sub === 'moved' ? cleanupMovedHtml()
            : sub === 'bin' ? cleanupBinHtml()
                : sub === 'records' ? cleanupRecordsHtml()
                    : cleanupOrphansHtml();
        return `
            <div class="am-main-inner">
                ${subnav}
                ${body}
            </div>
        `;
    }

    /* ────────────────────────────── 后端快照与页面状态 ────────────────────────────── */
    function invokeCommand(command, args = {}) {
        const core = window.__TAURI__ && window.__TAURI__.core;
        if (!core || typeof core.invoke !== 'function') {
            return Promise.reject(new Error('请从 MDGO 桌面应用打开资源附件分析'));
        }
        return core.invoke(command, args);
    }

    function readHostEnv() {
        let rootPath = '';
        let cfg = {};
        try {
            rootPath = window.__mdgoHost && typeof window.__mdgoHost.rootPath === 'function'
                ? String(window.__mdgoHost.rootPath() || '') : '';
        } catch (e) { rootPath = ''; }
        try {
            cfg = window.__mdgoHost && typeof window.__mdgoHost.assetsScanConfig === 'function'
                ? (window.__mdgoHost.assetsScanConfig() || {}) : {};
        } catch (e) { cfg = {}; }
        return {
            rootPath: String(cfg.rootPath || rootPath || ''),
            dirBlacklist: Array.isArray(cfg.dirBlacklist) ? cfg.dirBlacklist : [],
            fileBlacklist: Array.isArray(cfg.fileBlacklist) ? cfg.fileBlacklist : [],
            maxDepth: Number.isFinite(cfg.maxDepth) ? cfg.maxDepth : null
        };
    }

    function scanArgs() {
        return {
            rootDir: hostEnv.rootPath,
            dirBlacklist: hostEnv.dirBlacklist,
            fileBlacklist: hostEnv.fileBlacklist,
            maxDepth: hostEnv.maxDepth
        };
    }

    function joinFs(base, rel) {
        if (!base) return rel || '';
        const sep = base.includes('\\') && !base.includes('/') ? '\\' : '/';
        const cleanBase = base.replace(/[\\/]+$/, '');
        const cleanRel = String(rel || '').replace(/^[\\/]+/, '').split('/').join(sep);
        return cleanBase + sep + cleanRel;
    }

    function previewUrlForPath(path) {
        if (!hostEnv || !hostEnv.rootPath) return '';
        try {
            const core = window.__TAURI__ && window.__TAURI__.core;
            if (core && typeof core.convertFileSrc === 'function') {
                return core.convertFileSrc(joinFs(joinFs(hostEnv.rootPath, 'mdgo_assets'), path)) || '';
            }
        } catch (e) { /* 预览 URL 失败不影响数据展示 */ }
        return '';
    }

    /** 后端快照 → 页面展示模型；前端不再计算任何资源/引用统计。 */
    function applySnapshot(snapshot) {
        const s = snapshot || {};
        const aggregate = s.aggregate || emptyAggregate();
        aggregate.exts = (aggregate.exts || []).map((e) => {
            const meta = extMeta(e.ext);
            return { ...e, ...meta, label: e.label || meta.label };
        });
        state.aggregate = aggregate;
        state.files = Array.isArray(s.files) ? s.files : [];
        state.documents = Array.isArray(s.documents) ? s.documents : [];
        state.docTypes = Array.isArray(s.docTypes) ? s.docTypes : [];
        DOCS = state.documents;
        DOC_TYPES = state.docTypes;
        state.brokenRefs = Array.isArray(s.brokenRefs) ? s.brokenRefs : [];
        state.pathMovedRefs = Array.isArray(s.pathMovedRefs) ? s.pathMovedRefs : [];
        state.duplicates = Array.isArray(s.duplicateGroups) ? s.duplicateGroups : [];
        state.duplicateSummary = s.duplicateSummary || { groups: 0, redundant: 0, releaseMB: 0, occupiedMB: 0 };
        state.bin = Array.isArray(s.bin) ? s.bin : [];
        state.records = Array.isArray(s.records) ? s.records : [];
        state.restores = Array.isArray(s.restores) ? s.restores : [];
        const sc = s.scan || {};
        state.lastScan = {
            ...sc,
            duration: ((Number(sc.durationMs) || 0) / 1000).toFixed(1),
            invalidRefs: Number(sc.invalidRefs) || 0
        };
        state.assetsMissing = !!sc.assetsMissing;
        state.cleanupBlocked = !!sc.cleanupBlocked;
        state.cleanupBlockReason = sc.cleanupBlockReason || '';
        state.loading = false;
        state.loadError = '';

        // 预览 URL 只负责显示：把真实绝对路径映射为 Tauri asset 协议。
        const byPath = new Map();
        for (const f of state.files) {
            f.previewUrl = VISUAL_EXT.has(f.ext) ? previewUrlForPath(f.path) : '';
            byPath.set(f.path, f.previewUrl);
        }
        for (const g of state.duplicates) {
            for (const c of (g.copies || [])) c.previewUrl = byPath.get(c.path) || '';
            g.previewUrl = (g.copies && g.copies[0] && g.copies[0].previewUrl) || '';
        }
        const existingIds = new Set(state.files.map((f) => f.id));
        for (const id of Array.from(state.selected)) {
            if (!existingIds.has(id)) state.selected.delete(id);
        }
        const binIds = new Set(state.bin.map((b) => b.id));
        for (const id of Array.from(state.binSelected)) {
            if (!binIds.has(id)) state.binSelected.delete(id);
        }
    }

    /** 初次进入/清理后刷新：唯一数据来源是 Rust assets_scan。 */
    async function loadSnapshot(options = {}) {
        const showLoading = options.showLoading !== false;
        const seq = Number.isFinite(options.mountSeq) ? options.mountSeq : mountSeq;
        if (showLoading) {
            state.loading = true;
            state.loadError = '';
            state.assetsMissing = false;
            renderChrome();
            renderMain({ resetScroll: true });
        }
        hostEnv = readHostEnv();
        try {
            const snapshot = await invokeCommand('assets_scan', { ...scanArgs(), requestId: null });
            if (!isMounted || seq !== mountSeq) return null;
            applySnapshot(snapshot);
            renderChrome();
            renderMain({ resetScroll: false });
            return snapshot;
        } catch (err) {
            if (!isMounted || seq !== mountSeq) return null;
            state.loading = false;
            state.loadError = String((err && err.message) || err || '扫描失败');
            state.files = [];
            state.aggregate = emptyAggregate();
            state.lastScan = { id: '', at: '', duration: '0.0', files: 0, docs: 0, parsed: 0, failed: 0, unsupported: 0, invalidRefs: 0 };
            DOCS = [];
            DOC_TYPES = [];
            renderChrome();
            renderMain({ resetScroll: false });
            return null;
        }
    }

    function renderStatusView() {
        if (state.loading) {
            return `<div class="am-main-inner"><div class="ftd-card am-card am-blank-state">
                <div class="am-blank-icon">${icon('refresh', 28, 'am-spin')}</div>
                <h2>正在分析知识库附件…</h2>
                <p>并行读取 mdgo_assets、解析文档引用、校验失效引用与重复文件。</p>
                <div class="am-progress-track am-indeterminate am-blank-progress"><span class="am-progress-fill"></span></div>
            </div></div>`;
        }
        if (state.loadError) {
            return `<div class="am-main-inner"><div class="ftd-card am-card am-blank-state">
                <div class="am-blank-icon error">${icon('alertTriangle', 28)}</div>
                <h2>资源附件分析暂时不可用</h2>
                <p class="am-blank-detail">${esc(state.loadError)}</p>
                <div class="am-blank-actions"><button type="button" class="btn btn-primary btn-sm" data-action="scan">重新扫描</button></div>
                <p class="am-foot-hint">不会修改任何附件或文档；请确认已打开知识库并重试。</p>
            </div></div>`;
        }
        if (state.assetsMissing || state.files.length === 0) {
            const emptyDir = !state.assetsMissing && !!state.lastScan.at;
            return `<div class="am-main-inner"><div class="ftd-card am-card am-blank-state">
                <div class="am-blank-icon">${icon('folderOpen', 28)}</div>
                <h2>${emptyDir ? 'mdgo_assets 目录里还没有附件' : '还没有可以分析的附件'}</h2>
                <p>${emptyDir ? '把文档引用的图片、PDF 等附件放入知识库根目录的 mdgo_assets/ 后，重新扫描即可分析。' : '当前知识库未找到 mdgo_assets/ 目录。请创建该目录并放入文档引用的附件，或切换到已有附件的知识库。'}</p>
                <div class="am-blank-actions"><button type="button" class="btn btn-primary btn-sm" data-action="scan">重新扫描</button></div>
                <p class="am-foot-hint">扫描只读取当前知识库；支持 Markdown / HTML / 文本 / 大纲笔记 / 思维导图引用解析，其余格式会列入“不支持解析”。</p>
            </div></div>`;
        }
        return '';
    }

    /* ────────────────────────────── 主区域渲染与导航 ────────────────────────────── */
    function renderMain(options = {}) {
        const main = document.getElementById('mainView');
        const content = document.getElementById('pageContent');
        if (!main || !content) return;
        const top = options.resetScroll ? 0 : main.scrollTop;
        let html = '';
        if (state.loading || state.loadError || state.assetsMissing || state.files.length === 0) {
            html = renderStatusView();
        } else {
            switch (state.tab) {
                case 'files': html = renderFiles(); break;
                case 'refs': html = renderRefs(); break;
                case 'docs': html = renderDocs(); break;
                case 'cleanup': html = renderCleanup(); break;
                case 'overview':
                default: html = renderOverview();
            }
        }
        content.innerHTML = html;
        main.scrollTop = top;
        applyIndeterminates(content);
    }

    function setRefKind(kind, options = {}) {
        const valid = ['referenced', 'unreferenced', 'broken'];
        if (!valid.includes(kind)) return;
        state.refKind = kind;
        if (options.resetFilters !== false) {
            state.refView.search = '';
            state.refView.ext = 'all';
            state.refView.page = 1;
            if (kind === 'referenced') { state.refView.sortBy = 'refCount'; state.refView.sortDir = 'desc'; }
            if (kind === 'unreferenced') { state.refView.sortBy = 'size'; state.refView.sortDir = 'desc'; }
        }
    }

    function goToTab(tab, options = {}) {
        if (!['overview', 'files', 'refs', 'docs', 'cleanup'].includes(tab)) return;
        if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
        if (tab === 'refs' && options.refKind) setRefKind(options.refKind);
        if (tab === 'cleanup' && options.sub) state.cleanup.sub = options.sub;
        state.tab = tab;
        renderChrome();
        renderMain({ resetScroll: true });
    }

    /* ────────────────────────────── 抽屉 ────────────────────────────── */
    function drawerShell({ label, leading, title, sub, body, footer }) {
        return `
            <div class="gs-overlay gs-show" data-drawer-mask></div>
            <aside class="gs-drawer am-drawer gs-open" role="dialog" aria-modal="true" aria-label="${esc(label)}">
                <div class="gs-drawer-head">
                    <div class="gs-drawer-id">
                        ${leading || ''}
                        <div class="am-drawer-title"><h2>${title}</h2><div class="am-drawer-sub">${sub || ''}</div></div>
                    </div>
                    <button type="button" class="gs-btn gs-btn-icon gs-drawer-close" data-action="close-drawer" aria-label="关闭抽屉" title="关闭">${icon('x', 16)}</button>
                </div>
                <div class="gs-drawer-body am-drawer-body">${body}</div>
                <div class="am-drawer-footer">${footer}</div>
            </aside>
        `;
    }

    function docSheetHtml(f) {
        const cfg = extMeta(f.ext);
        return `<div class="am-preview-doc">
            <div class="am-doc-sheet" style="--ext-color:${cfg.color};--ext-soft:${cfg.soft}">
                <div class="am-doc-sheet-head"><b>MDGO ASSET</b>${extBadge(f.ext)}</div>
                <div class="am-doc-sheet-lines"><i></i><i></i><i></i><i></i><i></i><i></i></div>
                <span class="am-doc-sheet-stamp">${esc(f.name)}</span>
            </div>
        </div>`;
    }
    function previewArtHtml(f) {
        if (VISUAL_EXT.has(f.ext) && f.previewUrl) {
            const cfg = extMeta(f.ext);
            return `<div class="am-preview-art"><img src="${esc(f.previewUrl)}" alt="${esc(f.name)} 的预览图"><span class="am-preview-art-cap">${esc(cfg.label)} · ${fmtFileSize(f.sizeMB)}</span></div>`;
        }
        return docSheetHtml(f);
    }

    function fileDrawerHtml(f) {
        const isRef = f.refDocs > 0;
        const cfg = extMeta(f.ext);
        let refsHtml;
        if (isRef) {
            refsHtml = `<div class="gs-d-section">
                <div class="gs-d-title">引用关系 <span class="gs-d-hint">${f.refDocs} 篇文档 · 共 ${f.refCount} 次引用</span></div>
                <div class="am-ref-list">
                    ${f.refs.map((r) => `<div class="am-ref-item">
                        ${docBadge(r.docType || '其他')}
                        <div class="am-ref-item-info">
                            <button type="button" class="am-doc-link" data-action="open-doc" data-doc-index="${r.docIndex}">${esc(r.doc)}</button>
                            <span class="am-ref-item-meta">${esc(r.docPath)} · ${esc(r.type)} · 第 ${r.line} 行</span>
                        </div>
                        <span class="am-ref-item-count" title="该文档中的引用次数">×${r.count}</span>
                    </div>`).join('')}
                </div>
            </div>`;
        } else {
            refsHtml = `<div class="am-banner warning">
                <span class="am-banner-icon">${icon('shieldAlert', 18)}</span>
                <div class="am-banner-copy"><strong>在已解析的 ${state.lastScan.parsed} 篇文档中未发现引用</strong><p>${state.cleanupBlocked ? esc(state.cleanupBlockReason || '扫描范围不完整，自动清理已暂停。') : '未引用不等于无用：它仍可能被插件、脚本或非标准格式使用。清理前会再次校验，并只移入回收站。'}</p></div>
            </div>`;
        }
        const body = `
            ${previewArtHtml(f)}
            <div class="gs-d-section">
                <div class="gs-d-title">基本信息</div>
                <div class="am-info-grid">
                    <div class="am-info-item"><span class="am-info-k">文件大小</span><span class="am-info-v">${fmtFileSize(f.sizeMB)} <span class="am-soft">(${f.sizeMB.toFixed(2)} MB)</span></span></div>
                    <div class="am-info-item"><span class="am-info-k">文件类型</span><span class="am-info-v">${extBadge(f.ext)}</span></div>
                    <div class="am-info-item"><span class="am-info-k">修改时间</span><span class="am-info-v">${esc(f.modified)}</span></div>
                    <div class="am-info-item"><span class="am-info-k">创建时间</span><span class="am-info-v">${esc(f.created)}</span></div>
                    <div class="am-info-item full"><span class="am-info-k">SHA-256</span><span class="am-info-v am-mono" title="${esc(f.hash)}">${esc(f.hash.slice(0, 24))}…</span></div>
                </div>
                <div class="am-code-row" style="margin-top:8px">
                    ${icon('folder', 14)}
                    <code>mdgo_assets/${esc(f.path)}</code>
                    <button type="button" class="am-icon-btn" data-action="copy" data-copy="mdgo_assets/${esc(f.path)}" title="复制相对路径" aria-label="复制相对路径">${icon('copy', 14)}</button>
                </div>
            </div>
            ${refsHtml}
            ${isRef ? `<p class="am-foot-hint">同一附件被同一文档重复引用时，引用次数增加，引用文档数不变。文件大小只在资源总量中计一次。</p>` : ''}
        `;
        const footer = `
            <span class="am-foot-hint">${isRef ? '引用数据来自 ' + esc(state.lastScan.id) : '清理前将重新校验引用关系'}</span>
            <button type="button" class="btn btn-primary " data-action="copy" data-copy="mdgo_assets/${esc(f.path)}">复制路径</button>
            <button type="button" class="btn btn-primary " data-action="open-location" data-path="${esc(f.path)}">打开位置</button>
            ${!isRef ? `<button type="button" class="btn btn-primary btn-sm" data-action="drawer-clean" data-id="${f.id}" ${state.cleanupBlocked ? 'disabled' : ''}>${state.cleanupBlocked ? '自动清理已暂停' : '清理此附件…'}</button>` : ''}
        `;
        return drawerShell({
            label: '附件详情',
            leading: fileThumbHtml(f),
            title: esc(f.name),
            sub: `${extBadge(f.ext)} <span>${fmtFileSize(f.sizeMB)}</span><span>·</span><span>${isRef ? `已引用 · ${f.refDocs} 篇文档` : '未发现引用'}</span>`,
            body, footer
        });
    }

    function scanDrawerHtml() {
        const l = state.lastScan;
        const pct = l.docs ? l.parsed / l.docs * 100 : 0;
        const body = `
            <div class="am-result-grid">
                <div class="am-result-cell"><span>扫描附件</span><b>${fmtInt(l.files)} 个</b></div>
                <div class="am-result-cell"><span>扫描文档</span><b>${fmtInt(l.docs)} 篇</b></div>
                <div class="am-result-cell"><span>扫描耗时</span><b>${esc(l.duration)} 秒</b></div>
            </div>
            <div class="gs-d-section">
                <div class="gs-d-title">解析覆盖 <span class="gs-d-hint">${l.parsed} / ${l.docs} 篇成功解析</span></div>
                <div class="am-scan-scope">
                    <div class="am-scan-scope-head"><b>文档解析覆盖率</b><strong>${fmtPct(pct)}</strong></div>
                    <div class="am-track"><span class="am-fill green" style="width:${clamp(pct, 0, 100).toFixed(2)}%"></span></div>
                    <div class="am-scan-pills">
                        <span class="am-chip green">成功解析 ${l.parsed}</span>
                        <span class="am-chip red">解析失败 ${l.failed}</span>
                        <span class="am-chip">不支持 ${l.unsupported}</span>
                    </div>
                </div>
                <div class="am-banner warning" style="margin-top:11px">
                    <span class="am-banner-icon">${icon('alertTriangle', 17)}</span>
                    <div class="am-banner-copy"><strong>${l.cleanupBlocked ? '扫描范围不完整，自动清理已暂停' : '已发现的文档均已纳入引用判定'}</strong><p>${(l.failed + l.unsupported) > 0
                        ? `${l.failed} 篇解析失败、${l.unsupported} 篇不支持解析。存在未解析文档时自动清理整体暂停，避免误删仍可能被它们引用的附件。`
                        : 'Markdown / HTML / 文本 / 大纲笔记 / 思维导图引用均已解析；插件、脚本等非标准引用仍无法完全覆盖，清理前仍会重新校验。'}</p></div>
                </div>
            </div>
            <div class="gs-d-section">
                <div class="gs-d-title">扫描范围与排除规则</div>
                <div class="am-scan-steps">
                    <div class="am-scan-step done"><span class="am-step-dot">${icon('check', 11)}</span><span>递归扫描当前 mdgo_assets/ 根目录下的有效普通文件</span></div>
                    <div class="am-scan-step done"><span class="am-step-dot">${icon('check', 11)}</span><span>排除 MDGO 管理的回收站、临时文件与无法安全访问的路径</span></div>
                    <div class="am-scan-step done"><span class="am-step-dot">${icon('check', 11)}</span><span>不跟随指向 mdgo_assets/ 外部的符号链接，拒绝路径穿越</span></div>
                    <div class="am-scan-step done"><span class="am-step-dot">${icon('check', 11)}</span><span>引用分析解析 Markdown、HTML、文本、大纲笔记（.opml）、思维导图（.mm）的实际内容；PDF、Word、PowerPoint 等当前计入“不支持解析”</span></div>
                </div>
            </div>
            <div class="gs-d-section">
                <div class="gs-d-title">快照信息</div>
                <div class="am-info-grid">
                    <div class="am-info-item"><span class="am-info-k">扫描任务</span><span class="am-info-v am-mono">${esc(l.id)}</span></div>
                    <div class="am-info-item"><span class="am-info-k">完成时间</span><span class="am-info-v">${esc(l.at)}</span></div>
                    <div class="am-info-item"><span class="am-info-k">扫描状态</span><span class="am-info-v"><span class="am-chip ${l.cleanupBlocked ? 'amber' : 'green'}">${l.cleanupBlocked ? '部分解析' : '完整完成'}</span></span></div>
                    <div class="am-info-item"><span class="am-info-k">失效引用</span><span class="am-info-v">${fmtInt(l.invalidRefs)} 处</span></div>
                </div>
            </div>
        `;
        return drawerShell({
            label: '扫描详情',
            leading: `<span class="am-modal-icon">${icon('refresh', 17)}</span>`,
            title: '扫描详情',
            sub: `${esc(l.at)} · ${esc(l.id)}`,
            body,
            footer: `<span class="am-foot-hint">扫描结果带有任务标识，不会混合不同批次的数据</span>
                <button type="button" class="btn btn-sm no-shadow" data-action="close-drawer">关闭</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="drawer-rescan">重新扫描</button>`
        });
    }

    function recordDrawerHtml(rec) {
        const released = recordReleased(rec);
        const rows = rec.files.map((f) => `<div class="am-wizard-row">
            ${thumbHtml(f.ext || 'none', f.previewUrl || '', f.name)}
            <div class="am-wizard-name"><b>${esc(f.name)}</b><span>mdgo_assets/${esc(f.path)}</span></div>
            <span class="am-wizard-size">${fmtFileSize(f.sizeMB)}</span>
            ${f.status === 'failed'
                ? `<span class="am-chip red" title="${esc(f.reason || '清理失败')}">已跳过</span>`
                : `<span class="am-chip green">已移入回收站</span>`}
        </div>${f.status === 'failed' ? `<div class="am-foot-hint" style="padding:0 10px 8px 44px;color:#a26013">失败原因：${esc(f.reason || '清理前校验未通过')}。文件已保留在原位置。</div>` : ''}`).join('');
        const hiddenCount = rec.fileCount - rec.files.length;
        const body = `
            <div class="am-result-grid">
                <div class="am-result-cell"><span>计划清理</span><b>${fmtInt(rec.fileCount)} 个</b></div>
                <div class="am-result-cell"><span>实际释放</span><b class="green">${fmtBig(released)}</b></div>
                <div class="am-result-cell"><span>成功 / 失败</span><b>${fmtInt(rec.success)} / ${fmtInt(rec.failed)}</b></div>
            </div>
            <div class="gs-d-section">
                <div class="gs-d-title">任务信息</div>
                <div class="am-info-grid">
                    <div class="am-info-item"><span class="am-info-k">任务 ID</span><span class="am-info-v am-mono">${esc(rec.id)}</span></div>
                    <div class="am-info-item"><span class="am-info-k">执行时间</span><span class="am-info-v">${esc(rec.at)}</span></div>
                    <div class="am-info-item full"><span class="am-info-k">执行说明</span><span class="am-info-v">${esc(rec.note || '清理前已重新校验引用关系。')}</span></div>
                </div>
            </div>
            <div class="gs-d-section">
                <div class="gs-d-title">文件明细 <span class="gs-d-hint">${rec.files.length} 条示例明细</span></div>
                <div class="am-wizard-list" style="max-height:280px">${rows}</div>
                ${hiddenCount > 0 ? `<p class="am-foot-hint" style="margin:8px 0 0">仅展示关键文件；该任务共记录 ${fmtInt(rec.fileCount)} 个文件。</p>` : ''}
            </div>
            <div class="am-banner info">
                <span class="am-banner-icon">${icon('rotateCcw', 17)}</span>
                <div class="am-banner-copy"><strong>成功清理的文件仍在回收站</strong><p>需要时可在「清理与回收 → 回收站」中恢复；恢复路径冲突时会自动使用新名称，不会覆盖。</p></div>
            </div>
        `;
        return drawerShell({
            label: '清理任务详情',
            leading: `<span class="am-modal-icon green">${icon('trash', 17)}</span>`,
            title: '清理任务详情',
            sub: `${esc(rec.id)} · ${esc(rec.at)}`,
            body,
            footer: `<span class="am-foot-hint">清理记录支持追踪成功、失败与恢复</span>
                <button type="button" class="btn btn-primary btn-sm" data-action="copy" data-copy="${esc(rec.id)}">复制任务 ID</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="close-drawer">完成</button>`
        });
    }

    function renderDrawer() {
        const root = document.getElementById('drawerRoot');
        if (!state.drawer) { root.innerHTML = ''; return; }
        let html = '';
        if (state.drawer.type === 'file') {
            const f = state.files.find((x) => x.id === state.drawer.id);
            if (!f) { state.drawer = null; root.innerHTML = ''; return; }
            html = fileDrawerHtml(f);
        } else if (state.drawer.type === 'scan') {
            html = scanDrawerHtml();
        } else if (state.drawer.type === 'record') {
            const rec = state.records.find((x) => x.id === state.drawer.id);
            if (!rec) { state.drawer = null; root.innerHTML = ''; return; }
            html = recordDrawerHtml(rec);
        }
        root.innerHTML = html;
    }
    function openDrawer(drawer) {
        state.drawer = drawer;
        renderDrawer();
    }
    function closeDrawer() {
        state.drawer = null;
        const root = document.getElementById('drawerRoot');
        if (root) root.innerHTML = '';
    }

    /* ────────────────────────────── 模态框通用外壳 ────────────────────────────── */
    function modalShell(options) {
        const cls = ['am-modal', options.size || ''].filter(Boolean).join(' ');
        const overlayClass = options.preview ? 'modal-overlay am-overlay-top' : 'modal-overlay am-overlay';
        const overlayAttr = options.preview ? 'data-preview-overlay' : 'data-modal-overlay';
        const closeBtn = options.showClose === false ? '' : `<button type="button" class="am-modal-close" data-action="${options.closeAction || 'close-modal'}" aria-label="关闭" title="关闭">${icon('x', 16)}</button>`;
        return `<div class="${overlayClass}" ${overlayAttr}>
            <section class="${cls}" role="dialog" aria-modal="true" aria-label="${esc(options.label || '对话框')}" tabindex="-1">
                <div class="am-modal-head">
                    ${options.iconHtml || ''}
                    <div class="am-modal-head-copy"><h2>${options.title}</h2>${options.sub ? `<p>${options.sub}</p>` : ''}</div>
                    ${closeBtn}
                </div>
                <div class="am-modal-body"${options.bodyId ? ` id="${options.bodyId}"` : ''}>${options.body || ''}</div>
                ${options.foot ? `<div class="am-modal-foot">${options.foot}</div>` : ''}
            </section>
        </div>`;
    }

    /**
     * 通用确认弹窗（替代 Tauri 禁用的 window.confirm）。
     * 返回 Promise<boolean>：用户点确认 true，取消/关闭 false。
     */
    function confirmModal({ title = '请确认', sub = '', body = '', danger = false, confirmText = '确认执行' }) {
        return new Promise((resolve) => {
            const token = Symbol('confirm-token');
            state.confirmResolver = (ok) => {
                if (state.confirmToken !== token) return;
                state.confirmToken = null;
                state.modal = null;
                const root = document.getElementById('modalRoot');
                if (root) root.innerHTML = '';
                resolve(ok);
            };
            state.confirmToken = token;
            state.modal = { type: 'confirm' };
            state.modal._title = title;
            state.modal._sub = sub;
            state.modal._body = body;
            state.modal._danger = danger;
            state.modal._confirmText = confirmText;
            renderModal();
        });
    }

    /* ────────────────────────────── 扫描进度 / 结果 ────────────────────────────── */
    function scanBodyRunningHtml() {
        return `
            <div class="am-scan-progress"><strong>正在扫描…</strong><span>读取 mdgo_assets、并行计算哈希并解析文档引用</span></div>
            <div class="am-progress-track am-indeterminate"><span class="am-progress-fill"></span></div>
            <div class="am-banner info">
                <span class="am-banner-icon">${icon('info', 17)}</span>
                <div class="am-banner-copy"><strong>扫描全部在 Rust 后端完成</strong><p>附件哈希与文档解析并行执行；统计只读，不会修改或移动原始文档与附件。取消仅放弃等待本次结果，继续展示上一次成功快照。</p></div>
            </div>
        `;
    }

    function scanBodyDoneHtml() {
        const l = state.lastScan;
        return `
            <div class="am-result-hero">
                <div class="am-result-icon">${icon('checkCircle', 27)}</div>
                <div class="am-result-copy"><h3>扫描完成，快照已更新</h3><p>${esc(l.at)} · 耗时 ${esc(l.duration)} 秒 · ${esc(l.id)}</p></div>
            </div>
            <div class="am-result-grid">
                <div class="am-result-cell"><span>扫描附件</span><b>${fmtInt(l.files)} 个</b></div>
                <div class="am-result-cell"><span>扫描文档</span><b>${fmtInt(l.docs)} 篇</b></div>
                <div class="am-result-cell"><span>失效引用</span><b>${fmtInt(l.invalidRefs)} 处</b></div>
            </div>
            <div class="am-banner info">
                <span class="am-banner-icon">${icon('info', 17)}</span>
                <div class="am-banner-copy"><strong>解析覆盖 ${l.parsed} / ${l.docs} 篇，扫描已完成</strong><p>${l.cleanupBlocked
                    ? '仍存在解析失败或不支持的文档，自动清理已暂停。可在「查看扫描详情」中核对范围与排除规则。'
                    : '已发现的文档均已纳入引用判定。可在「查看扫描详情」中核对范围与排除规则。'}</p></div>
            </div>
        `;
    }

    function scanModalHtml() {
        const running = state.scan.status === 'running';
        if (running) {
            return modalShell({
                label: '扫描知识库', size: 'am-modal-lg',
                iconHtml: `<span class="am-modal-icon">${icon('refresh', 17, 'am-spin')}</span>`,
                title: '正在扫描知识库',
                sub: '递归读取 mdgo_assets/，解析文档引用并校验资源完整性',
                closeAction: 'scan-cancel',
                bodyId: 'scanBody',
                body: scanBodyRunningHtml(),
                foot: `<span class="am-foot-left">扫描期间仍可查看上一次成功快照</span>
                    <button type="button" class="btn btn-sm no-shadow" data-action="scan-cancel">取消扫描</button>`
            });
        }
        return modalShell({
            label: '扫描完成', size: 'am-modal',
            iconHtml: `<span class="am-modal-icon green">${icon('checkCircle', 18)}</span>`,
            title: '扫描完成',
            sub: '已生成新的资源统计与引用关系快照',
            body: scanBodyDoneHtml(),
            foot: `<span class="am-foot-left">新的快照已应用于资源管理中心</span>
                <button type="button" class="btn btn-primary btn-sm" data-action="scan-open-details">查看扫描详情</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="close-modal">完成</button>`
        });
    }

    /* ────────────────────────────── 附件大图预览（位于向导之上） ────────────────────────────── */
    function previewModalHtml(f) {
        const cfg = extMeta(f.ext);
        const body = (VISUAL_EXT.has(f.ext) && f.previewUrl)
            ? `<div class="am-preview-large"><img src="${esc(f.previewUrl)}" alt="${esc(f.name)} 的预览图"></div>
               <div class="am-preview-modal-meta">${extBadge(f.ext)}<span><b>${esc(f.name)}</b></span><span>·</span><span>${fmtFileSize(f.sizeMB)}</span></div>`
            : `<div class="am-preview-art" style="height:300px">${docSheetHtml(f).replace('class="am-preview-doc"', 'class="am-preview-doc" style="height:300px"')}</div>
               <div class="am-preview-modal-meta">${extBadge(f.ext)}<span><b>${esc(f.name)}</b></span><span>·</span><span>${fmtFileSize(f.sizeMB)}</span></div>`;
        return modalShell({
            label: '附件预览', preview: true, size: 'am-modal-preview',
            iconHtml: `<span class="am-modal-icon">${icon('eye', 17)}</span>`,
            title: '附件预览', sub: esc(cfg.label) + ' · 仅预览，不会修改文件',
            closeAction: 'preview-close',
            body,
            foot: `<span class="am-foot-left am-mono">mdgo_assets/${esc(f.path)}</span>
                <button type="button" class="btn btn-primary btn-sm" data-action="preview-copy" data-id="${f.id}">复制路径</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="preview-close">关闭预览</button>`
        });
    }
    function renderPreview() {
        const root = document.getElementById('previewRoot');
        if (!root) return;
        if (!state.previewId) { root.innerHTML = ''; return; }
        const f = findPreviewTarget(state.previewId);
        if (!f) { state.previewId = null; root.innerHTML = ''; return; }
        root.innerHTML = previewModalHtml(f);
    }
    function findPreviewTarget(id) {
        const inFiles = state.files.find((x) => x.id === id);
        if (inFiles) return inFiles;
        const items = state.wizard && Array.isArray(state.wizard.items) ? state.wizard.items : [];
        return items.find((x) => x.id === id) || null;
    }
    function openPreview(id) {
        state.previewId = id;
        renderPreview();
    }
    function closePreview() {
        state.previewId = null;
        const root = document.getElementById('previewRoot');
        if (root) root.innerHTML = '';
    }

    /* ────────────────────────────── 清理预览向导 ────────────────────────────── */
    let scanRequestSeq = 0;
    let searchTimer = null;

    function wizardStepbar(stage) {
        const states = stage === 'done' ? ['done', 'done', 'done'] : stage === 'running' ? ['done', 'done', 'active'] : ['done', 'active', 'todo'];
        const labels = ['重新校验', '预览确认', '移入回收站'];
        return `<div class="am-stepbar" aria-label="清理步骤">
            ${labels.map((label, i) => {
                const st = states[i];
                const dot = st === 'done' ? icon('check', 11) : i + 1;
                return `<div class="am-step ${st}"><span class="am-step-dot">${dot}</span><span>${label}</span></div>${i < labels.length - 1 ? `<span class="am-step-line ${states[i + 1] !== 'todo' ? 'done' : ''}"></span>` : ''}`;
            }).join('')}
        </div>`;
    }
    function wizardFiles() {
        if (!state.wizard) return [];
        const set = state.wizard.selection || new Set();
        const items = Array.isArray(state.wizard.items) ? state.wizard.items : [];
        return items.filter((f) => set.has(f.id)).sort((a, b) => b.sizeMB - a.sizeMB);
    }
    function wizardPreviewHtml() {
        const w = state.wizard;
        const files = wizardFiles();
        const count = files.length;
        const sizeMB = Math.round(files.reduce((s, f) => s + f.sizeMB, 0) * 100) / 100;
        const extCounts = new Map();
        for (const f of files) extCounts.set(f.ext, (extCounts.get(f.ext) || 0) + 1);
        const chips = Array.from(extCounts.entries()).sort((a, b) => b[1] - a[1]).map(([ext, n]) => `<span class="am-chip outline">${esc(extMeta(ext).label)} × ${n}</span>`).join('');
        const latest = files.reduce((m, f) => (f.modified || '') > m ? (f.modified || '') : m, '') || '—';
        const rows = count ? files.map((f) => `
            <div class="am-wizard-row">
                <input type="checkbox" class="am-check" data-check="wizard" data-id="${f.id}" checked aria-label="保留 ${esc(f.name)} 在清理清单中">
                ${fileThumbHtml(f)}
                <div class="am-wizard-name"><b title="${esc(f.name)}">${esc(f.name)}</b><span title="mdgo_assets/${esc(f.path)}">mdgo_assets/${esc(f.path)}</span></div>
                ${extBadge(f.ext)}
                <span class="am-wizard-size">${fmtFileSize(f.sizeMB)}</span>
                <button type="button" class="am-icon-btn" data-action="preview-file" data-id="${f.id}" title="单独查看附件" aria-label="单独查看附件">${icon('eye', 15)}</button>
            </div>
        `).join('') : `<div class="gs-state-box" style="border:0;border-radius:0;background:#fff"><b>清理清单为空</b><span>请关闭预览后重新选择未引用附件。</span></div>`;
        return `
            ${wizardStepbar('preview')}
            <div class="am-summary-hero">
                <div class="am-summary-main">
                    <div class="am-summary-kicker">待清理文件</div>
                    <div class="am-summary-value">${fmtInt(count)}<small>个</small> · ${fmtBig(sizeMB)}</div>
                    <div class="am-summary-meta">预计释放 ${fmtBig(sizeMB)} · 最近修改 ${esc(latest)} · 文件将移入回收站</div>
                </div>
                <div class="am-summary-side">${chips || '<span class="am-chip outline">暂无文件</span>'}</div>
            </div>
            <div class="am-verify-row">${icon('checkCircle', 15)}<span>刚刚已重新校验引用关系：所选文件在 ${state.lastScan.parsed} 篇已解析文档中仍未发现引用。</span></div>
            ${(w.skipped && w.skipped.length) ? `<div class="am-banner warning">
                <span class="am-banner-icon">${icon('alertTriangle', 17)}</span>
                <div class="am-banner-copy"><strong>${w.skipped.length} 个文件已跳过清理</strong><p>${w.skipped.slice(0, 3).map((s) => esc(s.name || s.path) + '：' + esc(s.reason)).join('；')}${w.skipped.length > 3 ? ' 等' : ''}</p></div>
            </div>` : ''}
            <div class="am-wizard-list-head">
                <b>清理清单 <span class="am-muted">（${fmtInt(count)} 个）</span></b>
                <div>
                    <button type="button" class="am-link-btn" data-action="wizard-select-all" data-value="all">全选</button>
                    <button type="button" class="am-link-btn" data-action="wizard-select-all" data-value="none">清空</button>
                </div>
            </div>
            <div class="am-wizard-list" id="wizardList">${rows}</div>
            <div class="am-banner warning">
                <span class="am-banner-icon">${icon('shieldAlert', 18)}</span>
                <div class="am-banner-copy">
                    <strong>可能存在未被扫描识别的引用方式</strong>
                    <p>未引用不等于无用。附件可能被插件、脚本或非标准格式引用；本次只保证在已解析的 ${state.lastScan.parsed} / ${state.lastScan.docs} 篇文档范围内未发现引用。${state.lastScan.failed} 篇解析失败、${state.lastScan.unsupported} 篇不支持解析，相关附件不会进入自动清理建议。</p>
                </div>
            </div>
        `;
    }
    function wizardRunningHtml() {
        const w = state.wizard;
        return `
            ${wizardStepbar('running')}
            <div class="am-scan-progress"><strong>正在安全清理…</strong><span>正在重新校验引用关系并移动到 MDGO 管理的回收站</span></div>
            <div class="am-progress-track am-indeterminate"><span class="am-progress-fill"></span></div>
            <div class="am-scan-steps">
                <div class="am-scan-step active"><span class="am-step-dot">${icon('shield', 11)}</span><span>再次校验引用关系</span><small>只读校验</small></div>
                <div class="am-scan-step"><span class="am-step-dot">2</span><span>移动到 MDGO 管理的回收站</span><small>不永久删除</small></div>
                <div class="am-scan-step"><span class="am-step-dot">3</span><span>写入清理记录</span><small>可追踪、可恢复</small></div>
            </div>
            <div class="am-foot-hint">正在处理 ${fmtInt(w.total || 0)} 个文件 · 预计释放 ${fmtBig(w.sizeMB || 0)}。请稍候，不要关闭窗口。</div>
        `;
    }
    function wizardValidatingHtml() {
        return `
            ${wizardStepbar('preview')}
            <div class="am-scan-progress"><strong>正在重新校验…</strong><span>读取当前磁盘上的引用关系，确认哪些附件仍可安全清理</span></div>
            <div class="am-progress-track am-indeterminate"><span class="am-progress-fill"></span></div>
            <div class="am-foot-hint">预览只展示重新校验通过的文件；已被引用或不存在的附件会自动跳过并说明原因。</div>
        `;
    }
    function wizardDoneHtml() {
        const r = state.wizard.result || { count: 0, sizeMB: 0, taskId: '', success: 0, failed: 0 };
        return `
            ${wizardStepbar('done')}
            <div class="am-result-hero">
                <div class="am-result-icon">${icon('checkCircle', 27)}</div>
                <div class="am-result-copy"><h3>已移入回收站 ${fmtInt(r.count)} 个文件</h3><p>本次实际释放 ${fmtBig(r.sizeMB)}。源文件未被永久删除，可在「清理与回收 → 回收站」中恢复。</p></div>
            </div>
            <div class="am-result-grid">
                <div class="am-result-cell"><span>成功清理</span><b class="green">${fmtInt(r.success)} 个</b></div>
                <div class="am-result-cell"><span>失败</span><b>${fmtInt(r.failed)} 个</b></div>
                <div class="am-result-cell"><span>实际释放空间</span><b class="green">${fmtBig(r.sizeMB)}</b></div>
            </div>
            <div class="am-banner success">
                <span class="am-banner-icon">${icon('checkCircle', 17)}</span>
                <div class="am-banner-copy"><strong>清理任务 ${esc(r.taskId)} 已完成</strong><p>清理记录已保存成功数量、释放空间与文件明细；可在「回收站」中恢复。</p></div>
            </div>
        `;
    }
    function wizardModalHtml() {
        const phase = state.wizard.phase;
        if (phase === 'validating') {
            return modalShell({
                label: '正在重新校验', size: 'am-modal-lg', showClose: false,
                iconHtml: `<span class="am-modal-icon">${icon('refresh', 17, 'am-spin')}</span>`,
                title: '正在重新校验清理范围',
                sub: '清理之前，先确认所选文件当前是否仍未引用',
                body: wizardValidatingHtml(),
                foot: `<span class="am-foot-left">重新校验由 Rust 后端基于当前磁盘内容执行</span>`
            });
        }
        if (phase === 'running') {
            return modalShell({
                label: '正在移入回收站', size: 'am-modal-lg', showClose: false,
                iconHtml: `<span class="am-modal-icon">${icon('refresh', 17, 'am-spin')}</span>`,
                title: '正在移入回收站',
                sub: '正在重新校验引用关系，确认没有新增引用后再移动文件',
                body: wizardRunningHtml(),
                foot: `<span class="am-foot-left">正在安全执行清理，请稍候…</span>`
            });
        }
        if (phase === 'done') {
            const r = state.wizard.result || { taskId: '' };
            return modalShell({
                label: '清理完成', size: 'am-modal-lg',
                iconHtml: `<span class="am-modal-icon green">${icon('checkCircle', 18)}</span>`,
                title: '清理完成',
                sub: `任务 ${esc(r.taskId || '')} 已结束`,
                body: wizardDoneHtml(),
                foot: `<span class="am-foot-left">后续可在「清理记录」查看任务详情</span>
                    <button type="button" class="btn btn-primary btn-sm" data-action="wizard-view-record">查看清理记录</button>
                    <button type="button" class="btn btn-primary btn-sm" data-action="close-modal">完成</button>`
            });
        }
        const files = wizardFiles();
        return modalShell({
            label: '清理预览', size: 'am-modal-lg',
            iconHtml: `<span class="am-modal-icon amber">${icon('trash', 17)}</span>`,
            title: '清理预览',
            sub: '先确认范围与风险，再将文件移入回收站',
            body: wizardPreviewHtml(),
            foot: `<span class="am-foot-left">${files.length ? '移入回收站后仍可恢复，不会永久删除' : '请选择至少一个文件'}</span>
                <button type="button" class="btn btn-sm no-shadow" data-action="close-modal">取消</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="wizard-execute" ${files.length ? '' : 'disabled'}>移入回收站（${files.length}）</button>`
        });
    }
    async function openCleanupWizard(ids) {
        const valid = new Set(state.files.filter((f) => f.refDocs === 0).map((f) => f.id));
        const chosen = state.files.filter((f) => ids.includes(f.id) && valid.has(f.id));
        if (!chosen.length) {
            toast('请先选择未引用附件', 'warning');
            return;
        }
        const paths = Array.from(new Set(chosen.map((f) => f.path)));
        state.wizard = { phase: 'validating', selection: new Set(), items: [], skipped: [], result: null };
        state.modal = { type: 'wizard' };
        renderModal();
        hostEnv = hostEnv || readHostEnv();
        try {
            const preview = await invokeCommand('assets_cleanup_preview', { ...scanArgs(), paths });
            if (!state.wizard || state.wizard.phase !== 'validating') return;
            const items = (preview.items || []).map((it) => ({
                ...it,
                id: 'preview:' + it.path,
                previewUrl: VISUAL_EXT.has(it.ext) ? previewUrlForPath(it.path) : ''
            }));
            state.wizard = {
                phase: 'preview',
                selection: new Set(items.map((f) => f.id)),
                items,
                skipped: preview.skipped || [],
                result: null,
                total: items.length,
                sizeMB: preview.totalMB || 0
            };
            renderModal();
        } catch (err) {
            if (state.modal && state.modal.type === 'wizard') {
                state.modal = null;
                state.wizard = null;
                renderModal();
            }
            toast('重新校验失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4500);
        }
    }
    function toggleWizardSelection(id, checked) {
        if (!state.wizard) return;
        if (checked) state.wizard.selection.add(id); else state.wizard.selection.delete(id);
    }
    function rerenderWizardPreview(preserveScroll = true) {
        const list = document.getElementById('wizardList');
        const top = preserveScroll && list ? list.scrollTop : 0;
        renderModal();
        const next = document.getElementById('wizardList');
        if (next) next.scrollTop = top;
    }
    async function executeCleanup() {
        const w = state.wizard;
        if (!w || w.phase !== 'preview') return;
        const files = wizardFiles();
        if (!files.length) { toast('清理清单为空', 'warning'); return; }
        const paths = files.map((f) => f.path);
        w.phase = 'running';
        w.total = files.length;
        w.sizeMB = Math.round(files.reduce((s, f) => s + f.sizeMB, 0) * 100) / 100;
        renderModal();
        hostEnv = hostEnv || readHostEnv();
        try {
            const res = await invokeCommand('assets_cleanup_execute', { ...scanArgs(), paths });
            applySnapshot(res.snapshot);
            state.selected.clear();
            state.wizard = {
                phase: 'done', selection: new Set(), items: [], skipped: res.skipped || [],
                result: {
                    count: res.successCount || 0, success: res.successCount || 0,
                    failed: res.failedCount || 0, skipped: res.skippedCount || 0,
                    sizeMB: res.actualMB || 0, taskId: res.taskId || ''
                }
            };
            // 清理后当前类型可能已无更多未引用附件，自动回到“全部”避免空列表。
            if (state.cleanup.ext !== 'all' && !state.files.some((f) => f.refDocs === 0 && f.ext === state.cleanup.ext)) {
                state.cleanup.ext = 'all';
            }
            renderChrome();
            renderMain({ resetScroll: false });
            renderModal();
        } catch (err) {
            // 后端校验错误可能发生在移动之前：回到预览，让用户调整或重试。
            if (state.wizard && state.wizard.phase === 'running') {
                state.wizard.phase = 'preview';
                renderModal();
            }
            toast('清理未完成：' + ((err && err.message) || err || '请稍后重试'), 'error', 5000);
        }
    }

    /* ────────────────────────────── 修复引用 / 文档预览 ────────────────────────────── */


    function findBroken(id) { return state.brokenRefs.find((b) => b.id === id); }
    function repairModalHtml(b) {
        const doc = DOCS[b.docIndex];
        if (!doc) return '';
        const loc = b.loc || `第 ${b.line} 行`;
        const body = `
            <div class="am-banner info">
                <span class="am-banner-icon">${icon('info', 17)}</span>
                <div class="am-banner-copy">修复只针对当前这一条引用。保存后由后端校验目标附件、原子改写文档的指定行并重新扫描；不会改动其他内容。</div>
            </div>
            <div class="am-info-grid">
                <div class="am-info-item"><span class="am-info-k">引用文档</span><span class="am-info-v">${esc(doc.name)}</span></div>
                <div class="am-info-item"><span class="am-info-k">引用类型</span><span class="am-info-v">${esc(b.type)}</span></div>
                <div class="am-info-item"><span class="am-info-k">引用位置</span><span class="am-info-v">${esc(loc)}</span></div>
                <div class="am-info-item"><span class="am-info-k">错误原因</span><span class="am-info-v"><span class="am-chip ${b.tone || 'red'}">${esc(b.reason)}</span></span></div>
            </div>
            <div>
                <div class="am-label" style="margin-bottom:5px">原始引用路径</div>
                <div class="am-code-row"><code>${esc(b.original)}</code></div>
            </div>
            <label class="am-form-field" for="repairInput">
                <span>修复后的引用路径</span>
                <input id="repairInput" class="setting-text am-form-input" type="text" value="${esc(b.target)}" autocomplete="off" spellcheck="false" placeholder="mdgo_assets/…">
            </label>
            <p class="am-foot-hint">可以填写目标附件的相对路径或 mdgo_assets/ 开头的路径。若文件仍不存在，重新校验会给出提示。</p>
        `;
        return modalShell({
            label: '修复引用', iconHtml: `<span class="am-modal-icon amber">${icon('alertTriangle', 17)}</span>`,
            title: '修复引用', sub: `${esc(doc.name)} · ${esc(b.type)} · ${esc(loc)}`,
            body,
            foot: `<span class="am-foot-left">保存后立即重新校验这条引用</span>
                <button type="button" class="btn btn-sm no-shadow" data-action="close-modal">取消</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="repair-save" data-id="${b.id}">保存并重新校验</button>`
        });
    }
    async function saveRepair(id) {
        const input = document.getElementById('repairInput');
        const value = (input ? input.value : '').trim();
        if (!value) { toast('请输入修复后的引用路径', 'warning'); if (input) input.focus(); return; }
        const b = findBroken(id);
        if (!b) { closeModal(true); return; }
        const doc = DOCS[b.docIndex];
        if (!doc) { toast('引用文档已不在当前扫描结果中，请重新扫描', 'warning'); return; }
        if (state.repairBusy) return;
        state.repairBusy = true;
        try {
            const snapshot = await invokeCommand('assets_repair_reference', {
                ...scanArgs(),
                docPath: doc.path,
                line: b.line,
                original: b.original,
                newReference: value
            });
            applySnapshot(snapshot);
            closeModal(true);
            renderChrome();
            renderMain({ resetScroll: false });
            toast('引用已修复，重新校验通过', 'success', 3200);
        } catch (err) {
            toast('修复失败：' + ((err && err.message) || err || '请重新扫描后重试'), 'error', 4500);
        } finally {
            state.repairBusy = false;
        }
    }

    function docModalHtml(docIndex, brokenId) {
        const doc = DOCS[docIndex];
        if (!doc) return '';
        const b = brokenId ? findBroken(brokenId) : null;
        const titleText = doc.name.replace(/\.[^.]+$/, '');
        const loc = b ? (b.loc || `第 ${b.line} 行`) : '';
        const inner = b ? `
            <h3>${esc(titleText)}</h3>
            <div class="am-doc-view-path">${esc(doc.path)}</div>
            <div class="am-doc-find">
                <span class="am-chip ${b.tone || 'red'}">${icon('alertTriangle', 11)} ${esc(b.reason)}</span>
                <span class="am-muted">${esc(b.type)} · ${esc(loc)}</span>
            </div>
            <p>解析器在文档中定位到以下附件引用，但解析后的目标无法读取：</p>
            <pre><span class="am-missing-line">${esc(b.original)}</span></pre>
            <p>解析后的目标路径为 <code>${esc(b.target)}</code>。错误原因：<b>${esc(b.reason)}</b>。</p>
            <p>这是只读片段预览，展示的是引用定位所需的最小上下文。</p>
        ` : `
            <h3>${esc(titleText)}</h3>
            <div class="am-doc-view-path">${esc(doc.path)}</div>
            <p>这是一篇 <b>${esc(doc.type)}</b> 文档。当前快照中，它引用了 <b>${fmtInt(doc.assets)}</b> 个有效附件，共出现 <b>${fmtInt(doc.refs)}</b> 次可解析的附件引用。</p>
            <p>具体的引用位置由后端解析器在扫描时记录。若需要修复失效引用，请从「引用分析 → 失效引用」进入对应条目定位到行。</p>
        `;
        const body = `
            <div class="am-doc-view">${inner}</div>
            <p class="am-foot-hint">只读信息：文档与引用的对应关系来自最近一次后端扫描快照。</p>
        `;
        const foot = b
            ? `<span class="am-foot-left">${esc(doc.name)} · ${esc(loc)}</span>
                <button type="button" class="btn btn-primary btn-sm" data-action="copy" data-copy="${esc(doc.path)}">复制文档路径</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="repair-broken" data-id="${b.id}">修复引用</button>`
            : `<span class="am-foot-left">${esc(doc.path)}</span>
                <button type="button" class="btn btn-primary btn-sm" data-action="copy" data-copy="${esc(doc.path)}">复制路径</button>
                <button type="button" class="btn btn-sm no-shadow" data-action="close-modal">关闭</button>`;
        return modalShell({
            label: b ? '定位引用' : '文档预览',
            iconHtml: `<span class="am-modal-icon">${icon('book', 17)}</span>`,
            title: b ? '定位引用' : '文档预览',
            sub: b ? '文档引用片段，仅用于只读定位' : '只读预览，不会修改文档',
            body, foot
        });
    }

    /* ────────────────────────────── 回收站恢复 / 重复文件处理方案 ────────────────────────────── */
    function findBinItem(id) { return state.bin.find((b) => b.id === id); }
    function suggestRestorePath(item) {
        const slash = item.path.lastIndexOf('/');
        const dir = slash >= 0 ? item.path.slice(0, slash + 1) : '';
        const filename = slash >= 0 ? item.path.slice(slash + 1) : item.path;
        const dot = filename.lastIndexOf('.');
        const nextName = dot > 0 ? `${filename.slice(0, dot)}（回收站恢复）${filename.slice(dot)}` : `${filename}（回收站恢复）`;
        return dir + nextName;
    }
    function restoreConflictModalHtml(item) {
        const target = suggestRestorePath(item);
        const body = `
            <div class="am-confirm-illustration">${icon('alertTriangle', 24)}</div>
            <h3 class="am-confirm-title">原路径已有同名文件</h3>
            <p class="am-confirm-text">为保护当前知识库中的文件，恢复不会覆盖已有内容。<br>你可以用新名称恢复到同一目录。</p>
            <div class="am-confirm-compare">
                <div><span>原路径</span><code>mdgo_assets/${esc(item.path)}</code></div>
                <div><span>恢复为</span><code class="new">mdgo_assets/${esc(target)}</code></div>
            </div>
        `;
        return modalShell({
            label: '恢复路径冲突', size: 'am-modal-sm',
            iconHtml: `<span class="am-modal-icon amber">${icon('alertTriangle', 17)}</span>`,
            title: '恢复路径冲突', sub: '不会覆盖同名文件',
            body,
            foot: `<button type="button" class="btn btn-sm no-shadow" data-action="close-modal">取消</button>
                <button type="button" class="btn btn-primary btn-sm" data-action="restore-conflict-confirm" data-id="${item.id}">以新名称恢复</button>`
        });
    }
    async function performRestore(item) {
        if (!item) return;
        if (state.restoreBusy) return;
        state.restoreBusy = true;
        try {
            const res = await invokeCommand('assets_cleanup_restore', { ...scanArgs(), itemId: item.id });
            applySnapshot(res.snapshot);
            closeModal(true);
            renderChrome();
            renderMain({ resetScroll: false });
            toast(
                `已恢复到 mdgo_assets/${res.path}${res.wasConflict ? '（原路径已存在，已用新名称恢复，未覆盖原文件）' : ''}`,
                'success', 4200
            );
        } catch (err) {
            toast('恢复失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4500);
        } finally {
            state.restoreBusy = false;
        }
    }

    /** 批量恢复已勾选的回收站附件。 */
    async function performBatchRestore() {
        if (state.restoreBusy) return;
        const ids = Array.from(state.binSelected);
        if (!ids.length) { toast('请先在回收站中勾选要恢复的附件', 'warning'); return; }
        state.restoreBusy = true;
        try {
            const res = await invokeCommand('assets_cleanup_restore_many', { ...scanArgs(), itemIds: ids });
            state.binSelected = new Set();
            applySnapshot(res.snapshot);
            renderChrome();
            renderMain({ resetScroll: false });
            const ok = res.successCount || 0;
            const bad = res.failedCount || 0;
            if (bad === 0) {
                toast(`已批量恢复 ${ok} 个附件${ok > 1 ? '（原路径冲突的已自动换名，未覆盖）' : ''}`, 'success', 4200);
            } else {
                toast(`批量恢复完成：成功 ${ok} 个，失败 ${bad} 个`, bad ? 'warning' : 'success', 4500);
            }
        } catch (err) {
            toast('批量恢复失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4500);
        } finally {
            state.restoreBusy = false;
        }
    }

    /** 自动修复路径变更。docIndex 为空时修复全部文档。 */
    async function fixPathMoved(docIndex) {
        if (state.restoreBusy) return;
        state.restoreBusy = true;
        try {
            const res = await invokeCommand('assets_fix_path_moved', { ...scanArgs(), docIndex: docIndex == null ? null : Number(docIndex) });
            applySnapshot(res.snapshot);
            renderChrome();
            renderMain({ resetScroll: false });
            toast(`已修复：${res.refsFixed} 处引用 / ${res.docsRewritten} 篇文档`, 'success', 4200);
        } catch (err) {
            toast('修复路径失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4500);
        } finally {
            state.restoreBusy = false;
        }
    }

    async function handleDupProcess(groupId) {
        const group = state.duplicates.find((g) => g.id === groupId);
        if (!group) return;
        const ok = await confirmModal({
            title: '自动处理重复文件组',
            sub: group.name,
            body: `<p>将按后端最优策略自动处理：</p>
                <ul style="margin:6px 0 0 18px;padding:0">
                    <li>保留被引用最多 / 路径最短的一份副本</li>
                    <li>其他副本的引用自动改写为保留副本</li>
                    <li>冗余副本移入 MDGO 回收站（可恢复，不永久删除）</li>
                </ul>`,
            confirmText: '自动处理',
        });
        if (ok) await processDuplicateGroup(groupId);
    }

    async function handleFixPathAll() {
        const moved = state.pathMovedRefs || [];
        if (!moved.length) return;
        const docs = new Set(moved.map((m) => m.docIndex)).size;
        const ok = await confirmModal({
            title: '一键修复所有路径变更',
            sub: `${moved.length} 处引用 · ${docs} 篇文档`,
            body: '每条引用会被改写为当前文档目录到附件的正确相对路径，随后自动重新扫描。',
            confirmText: '一键修复',
        });
        if (ok) await fixPathMoved(null);
    }

    async function handleFixPathDoc(docIndexRaw) {
        const docIndex = docIndexRaw == null ? null : Number(docIndexRaw);
        const doc = (state.pathMovedRefs || []).find((m) => m.docIndex === docIndex);
        if (!doc) return;
        const rows = (state.pathMovedRefs || []).filter((m) => m.docIndex === docIndex);
        const ok = await confirmModal({
            title: `修复《${doc.doc}》`,
            sub: `${doc.doc_path} · ${rows.length} 处路径漂移`,
            body: '该文档中的所有路径漂移引用都会被改写为当前正确相对路径。',
            confirmText: '修复此文档',
        });
        if (ok) await fixPathMoved(docIndex);
    }

    /** 自动处理一组重复文件：后端决定保留最优副本、改写引用、移走冗余副本。 */
    async function processDuplicateGroup(groupId) {
        if (state.restoreBusy) return;
        state.restoreBusy = true;
        try {
            const res = await invokeCommand('assets_deduplicate_group', { ...scanArgs(), groupId });
            applySnapshot(res.snapshot);
            state.modal = null;
            renderChrome();
            renderMain({ resetScroll: false });
            const msg = `已保留：mdgo_assets/${res.keptPath}\n改写引用：${res.docsRewritten} 篇文档 / ${res.refsRewritten} 处\n移入回收站：${res.movedPaths.length} 个冗余副本`;
            toast(msg, 'success', 5000);
        } catch (err) {
            toast('处理重复文件失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 5000);
        } finally {
            state.restoreBusy = false;
        }
    }

    /** 永久删除勾选的回收站附件；confirmAll=true 时清空整个回收站。 */
    async function performPurge(confirmAll) {
        if (state.restoreBusy) return;
        let ids = [];
        let label = '批量永久删除';
        if (confirmAll) {
            ids = state.bin.map((b) => b.id);
            if (!ids.length) { toast('回收站已经是空的', 'info', 2400); return; }
            label = '清空回收站';
        } else {
            ids = Array.from(state.binSelected);
            if (!ids.length) { toast('请先在回收站中勾选要永久删除的附件', 'warning'); return; }
        }
        const ok = await confirmModal({
            title: confirmAll ? '清空回收站' : '批量永久删除',
            sub: confirmAll ? `共 ${ids.length} 个附件待删除` : `共 ${ids.length} 个勾选附件`,
            body: '永久删除后无法从回收站恢复。建议先确认没有仍被文档引用，再执行。',
            danger: true,
            confirmText: '永久删除',
        });
        if (!ok) return;
        state.restoreBusy = true;
        try {
            const res = await invokeCommand('assets_cleanup_purge_many', { ...scanArgs(), itemIds: ids, emptyAll: !!confirmAll });
            state.binSelected = new Set();
            applySnapshot(res.snapshot);
            renderChrome();
            renderMain({ resetScroll: false });
            const okCount = res.successCount || 0;
            const bad = res.failedCount || 0;
            const msg = `${label}完成：永久删除 ${okCount} 个，释放 ${fmtBig(res.releaseMB || 0)}${bad ? `，失败 ${bad} 个` : ''}`;
            toast(msg, bad ? 'warning' : 'success', 4500);
        } catch (err) {
            toast(label + '失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4500);
        } finally {
            state.restoreBusy = false;
        }
    }

    /* ────────────────────────────── 模态框调度 ────────────────────────────── */
    function renderModal() {
        const root = document.getElementById('modalRoot');
        if (!root) return;
        if (!state.modal) { root.innerHTML = ''; return; }
        let html = '';
        const type = state.modal.type;
        if (type === 'scan') {
            html = scanModalHtml();
        } else if (type === 'wizard') {
            html = wizardModalHtml();
        } else if (type === 'repair') {
            const b = findBroken(state.modal.brokenId);
            if (!b) { state.modal = null; root.innerHTML = ''; return; }
            html = repairModalHtml(b);
        } else if (type === 'doc') {
            html = docModalHtml(state.modal.docIndex, state.modal.brokenId || null);
        } else if (type === 'restore-conflict') {
            const item = findBinItem(state.modal.binId);
            if (!item) { state.modal = null; root.innerHTML = ''; return; }
            html = restoreConflictModalHtml(item);
        } else if (type === 'confirm') {
            const danger = !!state.modal._danger;
            html = modalShell({
                label: '确认操作',
                size: 'am-modal-sm',
                iconHtml: `<span class="am-modal-icon ${danger ? 'red' : 'amber'}">${icon(danger ? 'alertTriangle' : 'shieldAlert', 17)}</span>`,
                title: state.modal._title || '请确认',
                sub: state.modal._sub || '',
                body: state.modal._body
                    ? `<div class="am-confirm-body">${state.modal._body}</div>`
                    : '',
                foot: `<button type="button" class="btn btn-sm no-shadow" data-action="confirm-cancel">取消</button>
                       <button type="button" class="btn btn-sm ${danger ? 'btn-danger' : 'btn-primary'}" data-action="confirm-ok">${esc(state.modal._confirmText || '确认执行')}</button>`,
            });
        }
        root.innerHTML = html;
        applyIndeterminates(root);
        const modal = root.querySelector('.am-modal');
        if (modal) {
            const input = root.querySelector('#repairInput');
            if (input) { input.focus(); input.setSelectionRange(input.value.length, input.value.length); }
            else modal.focus({ preventScroll: true });
        }
    }
    function closeModal(force = false) {
        if (!state.modal) return;
        if (!force && state.modal.type === 'scan' && state.scan.status === 'running') { cancelScan(); return; }
        if (!force && state.modal.type === 'wizard' && state.wizard && state.wizard.phase === 'running') {
            toast('清理正在安全执行，请稍候…', 'info', 1500);
            return;
        }
        if (state.modal.type === 'confirm' && state.confirmResolver) {
            const resolver = state.confirmResolver;
            state.confirmResolver = null;
            state.confirmToken = null;
            state.modal = null;
            const root = document.getElementById('modalRoot');
            if (root) root.innerHTML = '';
            resolver(false);
            return;
        }
        state.modal = null;
        const root = document.getElementById('modalRoot');
        if (root) root.innerHTML = '';
    }

    /* ────────────────────────────── 扫描调度 ────────────────────────────── */
    async function startScan() {
        if (state.loading || state.scan.status === 'running') return;
        if (state.modal && state.modal.type === 'wizard' && state.wizard && state.wizard.phase === 'running') return;
        const seq = ++scanRequestSeq;
        const requestId = `asset-scan-${Date.now()}-${seq}`;
        state.scan = { status: 'running', requestId };
        state.modal = { type: 'scan' };
        renderChrome();
        renderModal();
        hostEnv = readHostEnv();
        try {
            const snapshot = await invokeCommand('assets_scan', { ...scanArgs(), requestId });
            if (seq !== scanRequestSeq || state.scan.status !== 'running') return;
            applySnapshot(snapshot);
            state.scan = { status: 'done' };
            renderChrome();
            renderMain({ resetScroll: false });
            renderModal();
        } catch (err) {
            if (seq !== scanRequestSeq) return;
            state.scan = { status: 'error', error: String((err && err.message) || err) };
            state.modal = null;
            renderChrome();
            renderModal();
            toast('扫描失败：' + state.scan.error, 'error', 4500);
        }
    }
    function cancelScan() {
        const requestId = state.scan && state.scan.requestId;
        scanRequestSeq++;
        if (requestId) invokeCommand('assets_cancel_scan', { requestId }).catch(() => {});
        state.scan = { status: 'cancelled' };
        state.modal = null;
        renderModal();
        renderChrome();
        toast('已取消等待本次扫描，继续显示上一次成功快照', 'warning', 3200);
    }

    /* ────────────────────────────── 交互动作 ────────────────────────────── */
    function openFileDrawer(id) {
        const f = state.files.find((x) => x.id === id);
        if (!f) return;
        if (state.modal) return;
        openDrawer({ type: 'file', id });
    }
    function rerenderDrawerPreserveScroll() {
        const body = document.querySelector('#drawerRoot .gs-drawer-body');
        const top = body ? body.scrollTop : 0;
        renderDrawer();
        const next = document.querySelector('#drawerRoot .gs-drawer-body');
        if (next) next.scrollTop = top;
    }
    function handleGoto(el) {
        const tab = el.dataset.tab;
        if (!tab) return;
        if (tab === 'refs' && el.dataset.refKind) setRefKind(el.dataset.refKind);
        if (tab === 'files' && el.dataset.big === '1') {
            const v = state.fileView;
            v.bigOnly = true; v.ext = 'all'; v.refFilter = 'all'; v.search = ''; v.page = 1;
        }
        if (tab === 'cleanup' && el.dataset.sub) {
            state.cleanup.sub = el.dataset.sub;
            if (el.dataset.sub === 'records') state.recordView = 'cleanup';
        }
        goToTab(tab);
    }
    function handleKpi(target) {
        const v = state.fileView;
        if (target === 'total' || target === 'space') {
            v.ext = 'all'; v.refFilter = 'all'; v.search = ''; v.bigOnly = false; v.page = 1;
            if (target === 'space') { v.mode = 'size'; v.extSort = 'size'; v.extDir = 'desc'; }
            else { v.mode = 'count'; v.extSort = 'count'; v.extDir = 'desc'; }
            goToTab('files');
        } else if (target === 'referenced' || target === 'rate') {
            setRefKind('referenced');
            goToTab('refs');
        } else if (target === 'unreferenced') {
            setRefKind('unreferenced');
            goToTab('refs');
        } else if (target === 'reclaim') {
            state.cleanup.ext = 'all'; state.cleanup.search = ''; state.cleanup.page = 1;
            goToTab('cleanup', { sub: 'orphans' });
        }
    }
    function filterByExt(ext) {
        const v = state.fileView;
        v.ext = ext; v.refFilter = 'all'; v.search = ''; v.bigOnly = false; v.page = 1;
        if (state.tab !== 'files') {
            goToTab('files');
        } else {
            renderMain({ resetScroll: false });
        }
        requestAnimationFrame(() => {
            const card = document.getElementById('fileListCard');
            if (card) card.scrollIntoView({ behavior: 'smooth', block: 'start' });
        });
    }
    function updateSelectionUI() {
        renderMain({ resetScroll: false });
        renderSelectionDock();
    }
    function toggleAllFiltered(prefix) {
        const ctx = contextForPrefix(prefix);
        if (!ctx) return;
        const q = ctx.query();
        const ids = q.all.filter((f) => f.refDocs === 0).map((f) => f.id);
        if (!ids.length) return;
        const allSelected = ids.every((id) => state.selected.has(id));
        if (allSelected) ids.forEach((id) => state.selected.delete(id));
        else ids.forEach((id) => state.selected.add(id));
        updateSelectionUI();
    }
    function parseSortValue(value) {
        const i = String(value).lastIndexOf('-');
        return [value.slice(0, i), value.slice(i + 1)];
    }
    function handleSortHead(prefix, key) {
        const ctx = contextForPrefix(prefix);
        if (!ctx) return;
        const v = ctx.view;
        if (v.sortBy === key) v.sortDir = v.sortDir === 'desc' ? 'asc' : 'desc';
        else { v.sortBy = key; v.sortDir = 'desc'; }
        v.page = 1;
        renderMain({ resetScroll: false });
    }
    function closePreviewOrDrawer() {
        if (state.previewId) { closePreview(); return; }
        if (state.modal) { closeModal(); return; }
        if (state.drawer) { closeDrawer(); }
    }

    function handleAction(action, el) {
        const d = el.dataset;
        switch (action) {
            case 'goto': handleGoto(el); break;
            case 'kpi': handleKpi(d.target); break;
            case 'scan': startScan(); break;
            case 'scan-cancel': cancelScan(); break;
            case 'dup-process': void handleDupProcess(d.id); break;
            case 'fix-path-all': void handleFixPathAll(); break;
            case 'fix-path-doc': void handleFixPathDoc(d.docIndex); break;
            case 'scan-open-details':
                closeModal(true);
                openDrawer({ type: 'scan' });
                break;
            case 'open-scan-drawer': openDrawer({ type: 'scan' }); break;
            case 'drawer-rescan':
                closeDrawer();
                startScan();
                break;
            case 'cleanup-preview-all':
                openCleanupWizard(state.files.filter((f) => f.refDocs === 0).map((f) => f.id));
                break;
            case 'cleanup-preview':
                openCleanupWizard(Array.from(state.selected));
                break;
            case 'clear-selection':
                state.selected.clear();
                updateSelectionUI();
                break;
            case 'select-all-filter': toggleAllFiltered(d.prefix || 'clean'); break;
            case 'set-ext-view':
                state.fileView.mode = d.mode;
                state.fileView.extSort = d.mode;
                state.fileView.extDir = 'desc';
                renderMain({ resetScroll: false });
                break;
            case 'ext-dir':
                state.fileView.extDir = state.fileView.extDir === 'desc' ? 'asc' : 'desc';
                renderMain({ resetScroll: false });
                break;
            case 'ext-sort-head':
                if (state.fileView.extSort === d.key) state.fileView.extDir = state.fileView.extDir === 'desc' ? 'asc' : 'desc';
                else { state.fileView.extSort = d.key; state.fileView.extDir = 'desc'; }
                renderMain({ resetScroll: false });
                break;
            case 'filter-ext': filterByExt(d.ext); break;
            case 'clear-big-only':
                state.fileView.bigOnly = false; state.fileView.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'file-ref-filter':
                state.fileView.refFilter = d.value;
                state.fileView.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'file-page':
                state.fileView.page = Number(d.page) || 1;
                renderMain({ resetScroll: false });
                break;
            case 'ref-page':
                state.refView.page = Number(d.page) || 1;
                renderMain({ resetScroll: false });
                break;
            case 'clean-page':
                state.cleanup.page = Number(d.page) || 1;
                renderMain({ resetScroll: false });
                break;
            case 'reset-file-filters':
                state.fileView.ext = 'all'; state.fileView.refFilter = 'all'; state.fileView.search = '';
                state.fileView.bigOnly = false; state.fileView.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'reset-ref-filters':
                state.refView.search = ''; state.refView.ext = 'all'; state.refView.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'reset-clean-filters':
                state.cleanup.search = ''; state.cleanup.ext = 'all'; state.cleanup.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'set-ref-kind':
                setRefKind(d.kind);
                renderMain({ resetScroll: true });
                break;
            case 'broken-recheck': {
                if (state.brokenChecking) break;
                state.brokenChecking = true;
                hostEnv = hostEnv || readHostEnv();
                renderChrome();
                renderMain({ resetScroll: false });
                invokeCommand('assets_scan', { ...scanArgs(), requestId: null }).then((snapshot) => {
                    applySnapshot(snapshot);
                    state.brokenChecking = false;
                    renderChrome();
                    renderMain({ resetScroll: false });
                    toast(`重新检查完成：仍有 ${state.brokenRefs.length} 处失效引用`, state.brokenRefs.length ? 'warning' : 'success', 2800);
                }).catch((err) => {
                    state.brokenChecking = false;
                    renderChrome();
                    renderMain({ resetScroll: false });
                    toast('重新检查失败：' + ((err && err.message) || err || '请稍后重试'), 'error', 4200);
                });
                break;
            }
            case 'locate-broken': {
                const b = findBroken(d.id);
                if (b) { state.modal = { type: 'doc', docIndex: b.docIndex, brokenId: b.id }; renderModal(); }
                break;
            }
            case 'repair-broken': {
                const b = findBroken(d.id);
                if (!b) break;
                if (d.fromDoc) closeModal(true);
                state.modal = { type: 'repair', brokenId: b.id };
                renderModal();
                break;
            }
            case 'repair-save': saveRepair(d.id); break;
            case 'open-doc':
                state.modal = { type: 'doc', docIndex: Number(d.docIndex), brokenId: null };
                renderModal();
                break;
            case 'doc-metric':
                state.docView.metric = d.metric;
                renderMain({ resetScroll: false });
                break;
            case 'doc-rank':
                state.docView.rank = d.rank;
                renderMain({ resetScroll: false });
                break;
            case 'cleanup-sub':
                state.cleanup.sub = d.sub;
                renderChrome();
                renderMain({ resetScroll: true });
                break;
            case 'clean-ext':
                state.cleanup.ext = d.ext; state.cleanup.page = 1;
                renderMain({ resetScroll: false });
                break;
            case 'record-view':
                state.recordView = d.value;
                renderMain({ resetScroll: false });
                break;
            case 'open-record':
                openDrawer({ type: 'record', id: d.id });
                break;
            case 'dup-process': {
                const group = state.duplicates.find((g) => g.id === d.id);
                if (!group) break;
                break;
            }
            case 'restore-bin': {
                const item = findBinItem(d.id);
                if (!item) break;
                if (item.conflict) {
                    state.modal = { type: 'restore-conflict', binId: item.id };
                    renderModal();
                } else {
                    performRestore(item);
                }
                break;
            }
            case 'restore-conflict-confirm': {
                const item = findBinItem(d.id);
                if (item) performRestore(item);
                break;
            }
            case 'restore-batch': performBatchRestore(); break;
            case 'purge-batch': performPurge(false); break;
            case 'purge-all': performPurge(true); break;
            case 'open-file': openFileDrawer(d.id); break;
            case 'drawer-clean': {
                const f = state.files.find((x) => x.id === d.id);
                if (!f || f.refDocs > 0) break;
                closeDrawer();
                openCleanupWizard([f.id]);
                break;
            }
            case 'copy': copyText(d.copy || ''); break;
            case 'open-location':
                invokeCommand('show_file_dir_window', { path: 'mdgo_assets/' + (d.path || ''), isFile: true })
                    .catch((err) => toast('打开位置失败：' + ((err && err.message) || err || '请检查该附件是否仍然存在'), 'error', 3800));
                break;
            case 'file-sort-head': handleSortHead('file', d.key); break;
            case 'ref-sort-head': handleSortHead('ref', d.key); break;
            case 'clean-sort-head': handleSortHead('clean', d.key); break;
            case 'close-drawer': closeDrawer(); break;
            case 'close-modal': closeModal(); break;
            case 'confirm-ok':
                if (state.confirmResolver) state.confirmResolver(true);
                break;
            case 'confirm-cancel':
                if (state.confirmResolver) state.confirmResolver(false);
                else closeModal();
                break;
            case 'preview-close': closePreview(); break;
            case 'preview-file': openPreview(d.id); break;
            case 'preview-copy': {
                const f = findPreviewTarget(d.id);
                if (f) copyText('mdgo_assets/' + f.path);
                break;
            }
            case 'wizard-select-all': {
                if (!state.wizard) break;
                if (d.value === 'all') state.wizard.selection = new Set((state.wizard.items || []).map((f) => f.id));
                else state.wizard.selection.clear();
                rerenderWizardPreview(true);
                break;
            }
            case 'wizard-execute': executeCleanup(); break;
            case 'wizard-view-record':
                state.recordView = 'cleanup';
                closeModal(true);
                goToTab('cleanup', { sub: 'records' });
                break;
            default:
                console.warn('[assets] 未处理的 data-action:', action);
        }
    }

    function handleChange(event) {
        const t = event.target;
        if (!(t instanceof Element)) return;
        if (t.matches('select[data-change]')) {
            const kind = t.dataset.change;
            const value = t.value;
            if (kind === 'ext-sort') {
                state.fileView.extSort = value; state.fileView.extDir = 'desc';
                renderMain({ resetScroll: false });
            } else if (kind === 'file-ext') {
                state.fileView.ext = value; state.fileView.page = 1;
                renderMain({ resetScroll: false });
            } else if (kind === 'file-sort') {
                const [by, dir] = parseSortValue(value);
                state.fileView.sortBy = by; state.fileView.sortDir = dir; state.fileView.page = 1;
                renderMain({ resetScroll: false });
            } else if (kind === 'ref-ext') {
                state.refView.ext = value; state.refView.page = 1;
                renderMain({ resetScroll: false });
            } else if (kind === 'ref-sort') {
                const [by, dir] = parseSortValue(value);
                state.refView.sortBy = by; state.refView.sortDir = dir; state.refView.page = 1;
                renderMain({ resetScroll: false });
            } else if (kind === 'clean-sort') {
                const [by, dir] = parseSortValue(value);
                state.cleanup.sortBy = by; state.cleanup.sortDir = dir; state.cleanup.page = 1;
                renderMain({ resetScroll: false });
            }
            return;
        }
        if (t.matches('input[type="checkbox"][data-check]')) {
            const kind = t.dataset.check;
            if (kind === 'file') {
                const id = t.dataset.id;
                if (t.checked) state.selected.add(id); else state.selected.delete(id);
                updateSelectionUI();
            } else if (kind === 'page') {
                toggleAllFiltered(t.dataset.prefix || 'file');
            } else if (kind === 'wizard') {
                toggleWizardSelection(t.dataset.id, t.checked);
                rerenderWizardPreview(true);
            } else if (kind === 'bin') {
                const id = t.dataset.id;
                if (id === '__all__') {
                    state.binSelected = new Set(t.checked ? state.bin.map((b) => b.id) : []);
                } else if (id) {
                    if (t.checked) state.binSelected.add(id); else state.binSelected.delete(id);
                }
                renderMain({ resetScroll: false });
            }
        }
    }

    function setSearchValueFromInput(input) {
        const map = { file: 'fileView', ref: 'refView', clean: 'cleanup' };
        const key = map[input.dataset.search];
        if (!key) return;
        state[key].search = input.value;
        state[key].page = 1;
    }
    function queueSearchRender(inputId) {
        if (searchTimer) clearTimeout(searchTimer);
        searchTimer = setTimeout(() => {
            searchTimer = null;
            renderMain({ resetScroll: false });
            const input = document.getElementById(inputId);
            if (input) {
                input.focus({ preventScroll: true });
                try { input.setSelectionRange(input.value.length, input.value.length); } catch (err) { /* search input 可能不支持 */ }
            }
        }, 180);
    }
    /* ────────────────────────────── 事件绑定、挂载与卸载 ────────────────────────────── */
    let keydownHandler = null;
    let beforeUnloadHandler = null;
    let mountSeq = 0;
    let isComposingSearch = false;

    function bindEvents() {
        const app = document.getElementById('app');
        if (!app) return;
        app.addEventListener('click', (event) => {
            const target = event.target;
            if (!(target instanceof Element)) return;
            if (target.matches('[data-modal-overlay]')) { closeModal(); return; }
            if (target.matches('[data-preview-overlay]')) { closePreview(); return; }
            if (target.matches('[data-drawer-mask]')) { closeDrawer(); return; }
            const actionEl = target.closest('[data-action]');
            if (actionEl) {
                handleAction(actionEl.dataset.action, actionEl);
                return;
            }
            const extRow = target.closest('[data-ext-row]');
            if (extRow) { filterByExt(extRow.dataset.extRow); return; }
            if (target.closest('input,button,select,label,a')) return;
            const fileRow = target.closest('[data-file-row]');
            if (fileRow) openFileDrawer(fileRow.dataset.fileRow);
        });
        app.addEventListener('change', handleChange);
        app.addEventListener('input', (event) => {
            const t = event.target;
            if (!(t instanceof Element) || !t.matches('input[data-search]')) return;
            setSearchValueFromInput(t);
            if (event.isComposing || isComposingSearch) return;
            queueSearchRender(t.id);
        });
        app.addEventListener('compositionstart', (event) => {
            if (event.target instanceof Element && event.target.matches('input[data-search]')) isComposingSearch = true;
        });
        app.addEventListener('compositionend', (event) => {
            const t = event.target;
            if (!(t instanceof Element) || !t.matches('input[data-search]')) return;
            isComposingSearch = false;
            setSearchValueFromInput(t);
            queueSearchRender(t.id);
        });

        keydownHandler = (event) => {
            if (!isMounted) return;
            if (event.key === 'Escape' && !event.isComposing) {
                closePreviewOrDrawer();
                return;
            }
            if (!(event.target instanceof Element)) return;
            const tabEl = event.target.closest('#primaryTabs [role="tab"]');
            if (!tabEl || !['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
            event.preventDefault();
            const tabs = Array.from(document.querySelectorAll('#primaryTabs [role="tab"]'));
            let index = tabs.indexOf(tabEl);
            if (index < 0) return;
            if (event.key === 'ArrowLeft') index = (index - 1 + tabs.length) % tabs.length;
            if (event.key === 'ArrowRight') index = (index + 1) % tabs.length;
            if (event.key === 'Home') index = 0;
            if (event.key === 'End') index = tabs.length - 1;
            const nextTab = tabs[index].dataset.tab;
            goToTab(nextTab);
            requestAnimationFrame(() => {
                const nextEl = document.getElementById('amtab-' + nextTab);
                if (nextEl) nextEl.focus();
            });
        };
        beforeUnloadHandler = () => {
            scanRequestSeq++;
            if (searchTimer) clearTimeout(searchTimer);
        };
        window.addEventListener('keydown', keydownHandler);
        window.addEventListener('beforeunload', beforeUnloadHandler);
    }

    function unbindGlobalEvents() {
        if (keydownHandler) window.removeEventListener('keydown', keydownHandler);
        if (beforeUnloadHandler) window.removeEventListener('beforeunload', beforeUnloadHandler);
        keydownHandler = null;
        beforeUnloadHandler = null;
    }

    function resetForMount() {
        state.tab = 'overview';
        state.files = [];
        state.documents = [];
        state.docTypes = [];
        state.aggregate = emptyAggregate();
        DOCS = [];
        DOC_TYPES = [];
        state.selected = new Set();
        state.brokenRefs = [];
        state.pathMovedRefs = [];
        state.duplicates = [];
        state.duplicateSummary = { groups: 0, redundant: 0, releaseMB: 0, occupiedMB: 0 };
        state.bin = [];
        state.records = [];
        state.restores = [];
        state.lastScan = { id: '', at: '', duration: '0.0', files: 0, docs: 0, parsed: 0, failed: 0, unsupported: 0, invalidRefs: 0 };
        state.scan = { status: 'idle' };
        state.brokenChecking = false;
        state.repairBusy = false;
        state.restoreBusy = false;
        state.loading = true;
        state.assetsMissing = false;
        state.loadError = '';
        state.cleanupBlocked = false;
        state.cleanupBlockReason = '';
        state.fileView = {
            mode: 'count', extSort: 'count', extDir: 'desc',
            ext: 'all', refFilter: 'all', search: '',
            sortBy: 'modified', sortDir: 'desc', page: 1, pageSize: 12, bigOnly: false
        };
        state.refKind = 'referenced';
        state.refView = { search: '', ext: 'all', sortBy: 'refCount', sortDir: 'desc', page: 1, pageSize: 12 };
        state.docView = { metric: 'refs', rank: 'refs' };
        state.cleanup = { sub: 'orphans', search: '', ext: 'all', sortBy: 'size', sortDir: 'desc', page: 1, pageSize: 12 };
        state.recordView = 'cleanup';
        state.binSelected = new Set();
        state.drawer = null;
        state.modal = null;
        state.previewId = null;
        state.wizard = null;
    }

    /** 主程序通过 window.AssetsManagerApp.mount(container) 挂载；本模块不创建全局页面外壳。 */
    async function mount(container, options = {}) {
        if (!container) return;
        if (isMounted) unmount();
        const seq = ++mountSeq;
        resetForMount();
        state.options = options || {};
        hostEnv = readHostEnv();
        mountContainer = container;
        container.classList.add('assets-manager-active');
        container.innerHTML = PAGE_SHELL;
        isMounted = true;
        bindEvents();
        renderChrome();
        renderMain({ resetScroll: true });
        await loadSnapshot({ showLoading: false, mountSeq: seq });
    }

    function unmount() {
        mountSeq++;
        scanRequestSeq++;
        if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
        unbindGlobalEvents();
        if (state.confirmResolver) {
            const resolver = state.confirmResolver;
            state.confirmResolver = null;
            state.confirmToken = null;
            resolver(false);
        }
        state.drawer = null;
        state.modal = null;
        state.previewId = null;
        state.wizard = null;
        state.selected.clear();
        if (mountContainer) {
            mountContainer.classList.remove('assets-manager-active');
            mountContainer.innerHTML = '';
        }
        mountContainer = null;
        isMounted = false;
        hostEnv = null;
    }

    function refresh() {
        return loadSnapshot({ showLoading: true, mountSeq });
    }

    // 供宿主视图切换与自动化验收调用；不暴露任何写文件捷径。
    window.AssetsManagerApp = { mount, unmount, refresh };
})();
