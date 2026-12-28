/**
 * ===== 全局搜索页（css_js/modules/js/documents/global-search.js）=====
 *
 * 【定位】Tauri 桌面端（main.html）主内容区的独立视图，入口：
 *   1. 仪表盘工具栏第一格「全局搜索」（DASHBOARD_BUTTON）；
 *   2. 全局快捷键 Ctrl/Cmd + K
 *
 * 【检索分层】渐进增强，避免"输入即卡"：
 *   L1 文件名/路径 —— Rust 后端内存快照检索（scan_search_files），输入即出；
 *   L2 全文 + 语义 —— `kb_search_v2`（向量 + BM25 + 符号 + RRF + 精排），
 *      过滤器（类型/标签/目录）在**召回阶段**生效（分面下推），停顿 350ms 或回车触发；
 *   L3 精确子串 —— 对 L2 结果做二次判定，供「精确」通道过滤；
 *   L4 跨域 —— 会话 / 书签 / GitHub 星标 / Prompt / 技能（按需开启，独立失败降级）。
 *
 * 【结果维度】文件（聚合）× 命中（片段）× 类型 × 通道 × 目录 / 标签 / 时间 / 页码 / 符号。
 * 左侧分面 + 中间分组卡片 + 右侧预览，另有「平铺」视图；结果分页（加载更多）。
 *
 * 【诚实的边界】
 *   - 时间过滤在客户端生效：索引命中若不在当前扫描列表内（无 mtime），网页不静默丢弃，
 *     而是放行并标注"时间未知"，避免"结果凭空消失"；
 *   - `kb_search_v2` 未就绪（旧版本后端）时明确报错，不静默降级为文件名检索；
 *   - 后端会按查询意图收窄文件类型（如"函数/LRUCache"→仅代码）。该收窄在页面顶部显式提示，
 *     并提供「取消类型限定」一键关闭（分面选了类型时自动不生效，避免"意图∩类型=空"）。
 *
 * 【依赖宿主】main.html 注入的 `window.__mdgoHost`（见 main.html「全局搜索/反向链接宿主桥」）。
 */
(function () {
    'use strict';

    const H = () => window.__mdgoHost;
    const RECENT_KEY_PREFIX = 'mdgo_global_search_recent_v2::';

    function normalizeRootKey(root) {
        return String(root || '').replace(/\\/g, '/').replace(/\/+$/, '');
    }
    function currentRootKey() {
        let root = '';
        try {
            root = (H() && typeof H().rootPath === 'function') ? String(H().rootPath() || '') : '';
        } catch (e) { root = ''; }
        return normalizeRootKey(root);
    }

    /** 按知识库隔离最近搜索（D2）；库路径规范化后再分 key。 */
    function recentKey() {
        let root = '';
        try {
            root = (H() && typeof H().rootPath === 'function') ? String(H().rootPath() || '') : '';
        } catch (e) { root = ''; }
        const normalized = normalizeRootKey(root);
        return RECENT_KEY_PREFIX + normalized;
    }
    const DEBOUNCE_HYBRID = 350;
    const DEBOUNCE_CROSS = 700;
    const TOP_K = 120;                // 候选片段集（分面下推后仍是最终上限）
    const MAX_NAME_ROWS = 120;
    const PAGE_FILES = 6;             // 分组视图：每个类型每页文件数（保证各类型都能露头）
    const PAGE_FLAT = 80;             // 平铺视图每页行数
    const CROSS_FETCH = 200;          // 每个跨域域的抓取上限（后端支持，不做 UI 硬上限）
    const CROSS_PAGE = 5;             // 每次"加载更多其他来源"新增的每域展示条数
    const TYPE_ORDER = ['文档', '前端', '后端', '脚本', '数据库', '图表', '媒体', '字体', '压缩文件', '其他'];
    const TYPE_ICON = { 文档: 'MD', 前端: '<>', 后端: '{}', 脚本: '$', 数据库: 'DB', 图表: '图', 媒体: '▶', 字体: 'Aa', 压缩文件: 'ZIP', 其他: '·' };
    const TYPE_CLS = {
        文档: 'gs-ico-doc', 前端: 'gs-ico-code', 后端: 'gs-ico-code', 脚本: 'gs-ico-code',
        数据库: 'gs-ico-chart', 图表: 'gs-ico-chart', 媒体: 'gs-ico-media',
        字体: 'gs-ico-other', 压缩文件: 'gs-ico-other', 其他: 'gs-ico-other',
    };

    // ─────────────────────────── 状态 ───────────────────────────
    const S = {
        q: '',
        mode: 'auto',                 // auto（文件名 + 语义）| name（仅文件名）| hybrid（仅语义）
        view: 'grouped',              // grouped | flat
        sort: 'relevance',            // relevance | time | name
        filters: { type: '', channel: '', dir: '', tag: '', time: 'any' },
        ignoreIntent: false,          // 用户主动关闭"查询意图的类型收窄"
        cross: false,                 // 跨域检索开关
        name: [],
        hits: [],
        groups: [],
        flat: [],
        applied: null,                // 后端回传的生效过滤条件
        status: 'idle',               // idle | loading | done | empty | error | noindex
        errorMsg: '',
        seq: 0,
        sel: '',
        timings: { l1: 0, l2: 0 },
        index: null,
        indexAt: 0,
        indexRoot: '',
        buildingIndex: false,
        recent: [],
        recentLoadedKey: null,
        expanded: new Set(),
        hybridPending: false,
        page: 1,
        flatPage: 1,
        unknownTime: 0,
        crossRows: null,
        crossLoading: false,
        crossShown: 5,
        baseGroups: [],
        hybridError: '',
        crossSeq: 0,
        shell: null,
    };

    // 当前搜索状态所属的知识库；切库后用它和 _rootEpoch 一起丢弃旧库的在途响应。
    let _rootKey = null;
    let _rootEpoch = 0;

    // ─────────────────────────── 工具 ───────────────────────────
    const esc = (s) => H().escapeHtml(String(s === null || s === undefined ? '' : s));
    const lower = (p) => String(p || '').replace(/\\/g, '/').toLowerCase();
    const norm = (p) => String(p || '').replace(/\\/g, '/');
    const extOf = (p) => (H().getExt ? H().getExt(p) : String(p || '').split('.').pop() || '').toLowerCase();
    const baseOf = (p) => (H().basename ? H().basename(p) : String(p || '').split('/').pop());

    function escapeRe(s) {
        return String(s).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    }

    function fmtSize(n) {
        const b = Number(n) || 0;
        if (b < 1024) return b + 'B';
        if (b < 1024 * 1024) return (b / 1024).toFixed(1) + 'KB';
        return (b / 1048576).toFixed(1) + 'MB';
    }

    function fmtTime(sec) {
        const t = Number(sec) || 0;
        if (!t) return '';
        const d = new Date(t * 1000);
        const diff = Date.now() - d.getTime();
        if (diff < 86400e3) return '今天 ' + String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');
        if (diff < 2 * 86400e3) return '昨天';
        if (diff < 7 * 86400e3) return Math.floor(diff / 86400e3) + ' 天前';
        return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0');
    }

    /** 时间过滤（客户端）：`mtime` 未知（0）时放行并计数，避免索引命中凭空消失。 */
    function withinTime(sec) {
        const f = S.filters.time;
        if (f === 'any' || !f) return true;
        const days = Number(f);
        if (!days) return true;
        const t = Number(sec) || 0;
        if (!t) return true;
        return t * 1000 >= Date.now() - days * 86400e3;
    }

    /** 高亮：先转义再包 <mark>（顺序不能反，否则破坏 DOM）。 */
    function markOrigin(text, q) {
        const safe = esc(text);
        const raw = String(q || '').trim();
        if (!raw) return safe;
        const terms = [...new Set(raw.split(/\s+/).filter((t) => t.length >= 2))];
        if (!terms.length) return safe;
        let out = safe;
        for (const t of terms) {
            const re = new RegExp(escapeRe(esc(t)), 'gi');
            out = out.replace(re, (m) => '<mark>' + m + '</mark>');
        }
        return out;
    }

    // ─────────────────────────── 文件名检索（L1，后端）───────────────────────────
    async function searchNames(q) {
        const nq = String(q || '').trim().toLowerCase();
        if (!nq) return [];
        const hits = await H().searchFiles(nq, MAX_NAME_ROWS);
        return (hits || []).map((h) => {
            const path = norm(h.path || '');
            const ext = String(h.ext || extOf(path)).toLowerCase();
            return {
                kind: 'name',
                path,
                name: String(h.name || baseOf(path)),
                ext,
                type: h.typeLabel || H().fileType(ext),
                mtime: (Number(h.mtimeMs) || 0) / 1000,
                size: Number(h.size) || 0,
                sc: Number(h.score) || 0,
            };
        });
    }

    // ─────────────────────────── 混合检索（L2）───────────────────────────
    function parseTagList(raw) {
        if (!raw) return [];
        try {
            const arr = JSON.parse(raw);
            return Array.isArray(arr) ? arr.filter((x) => typeof x === 'string').slice(0, 6) : [];
        } catch (e) {
            return [];
        }
    }

    function channelsOf(h) {
        const ch = [];
        if (h.symbol_name) ch.push('symbol');
        if ((Number(h.score_bm25) || 0) > 0) ch.push('bm25');
        if ((Number(h.score_vec) || 0) > 0) ch.push('dense');
        if (typeof h.score_rerank === 'number') ch.push('rerank');
        return ch;
    }

    function normalizeHits(hits, pathMeta) {
        const out = [];
        for (let i = 0; i < hits.length; i++) {
            const h = hits[i] || {};
            const path = norm(h.doc_name || '');
            if (!path) continue;
            const ext = extOf(path);
            const meta = (pathMeta && pathMeta.get(lower(path))) || {};
            const text = String(h.text || '');
            const ch = channelsOf(h);
            const q = S.q.trim().toLowerCase();
            const exact = q.length >= 2 && text.toLowerCase().includes(q);
            if (exact) ch.push('exact');
            out.push({
                kind: 'hit',
                uid: i,
                chunkIndex: Number(h.chunk_index) || 0,
                path,
                name: meta.name || baseOf(path),
                ext,
                type: meta.type || H().fileType(ext),
                mtime: meta.mtime || 0,
                size: meta.size || 0,
                text,
                pathJson: h.path_json || null,
                ch,
                exact,
                score: typeof h.score_rerank === 'number' ? h.score_rerank : (Number(h.score) || 0),
                symbol: h.symbol_name || '',
                symbolKind: h.symbol_kind || '',
                chunkType: h.chunk_type || '',
                tags: parseTagList(h.tags),
                source: h.source || null,
            });
        }
        return out;
    }

    /** 用户显式过滤 → 后端过滤对象（分面下推）。 */
    function buildFilters() {
        const f = {};
        if (S.filters.type && H().extsForType) {
            f.exts = H().extsForType(S.filters.type) || [];
        }
        if (S.filters.tag) f.tags = [S.filters.tag];
        if (S.filters.dir) f.dir_prefix = S.filters.dir.replace(/^\/+/, '').replace(/\/+$/, '');
        // 选了类型 = 用户显式指定范围，放弃查询意图的类型收窄（否则意图∩类型可能为空）
        f.respect_intent = !S.ignoreIntent && !S.filters.type;
        return f;
    }

    async function runHybrid() {
        if (!hybridReady()) return;
        const q = S.q.trim();
        if (q.length < 2) return;
        const querySeq = S.seq;
        const reqSeq = ++_hybridReqSeq;
        S.hybridPending = true;
        renderMeta();
        const t0 = performance.now();
        try {
            if (!H().searchFiltered) throw new Error('当前宿主未提供分面检索（kb_search_v2）');
            const resp = await H().searchFiltered(q, TOP_K, buildFilters());
            if (reqSeq !== _hybridReqSeq || querySeq !== S.seq) return;                  // 旧响应丢弃
            S.applied = (resp && resp.applied) || null;
            S.hybridError = '';
            const rawHits = (resp && resp.hits) || [];
            const paths = [...new Set(rawHits.map((h) => norm((h && h.doc_name) || '')).filter(Boolean))];
            const pathMeta = new Map();
            try {
                const metas = await H().fileMetas(paths);
                for (const m of (metas || [])) {
                    pathMeta.set(lower(m.path), {
                        name: m.name,
                        type: m.typeLabel || H().fileType(m.ext),
                        mtime: (Number(m.mtimeMs) || 0) / 1000,
                        size: Number(m.size) || 0,
                    });
                }
            } catch (e) { console.warn('[global-search] 文件元数据获取失败:', e); }
            if (reqSeq !== _hybridReqSeq || querySeq !== S.seq) return;
            S.hits = normalizeHits(rawHits, pathMeta);
            S.timings.l2 = Math.round(performance.now() - t0);
            S.status = 'done';
        } catch (e) {
            if (reqSeq !== _hybridReqSeq || querySeq !== S.seq) return;
            S.hits = [];
            S.applied = null;
            S.timings.l2 = Math.round(performance.now() - t0);
            S.status = 'error';
            S.hybridError = (e && (e.message || e)) + '';
            S.errorMsg = S.hybridError;
        } finally {
            if (reqSeq === _hybridReqSeq && querySeq === S.seq) {
                S.hybridPending = false;
                rebuildResults();
                renderAll();
            }
        }
    }

    let _hybridTimer = null;
    let _hybridReqSeq = 0;
    function scheduleHybrid(immediate) {
        clearTimeout(_hybridTimer);
        if (S.mode === 'name') return;
        if (!hybridReady()) return;
        const q = S.q.trim();
        if (q.length < 2) return;
        if (immediate) { runHybrid(); return; }
        _hybridTimer = setTimeout(runHybrid, DEBOUNCE_HYBRID);
    }

    function hybridReady() {
        return !!(S.index && S.index.status === 'indexed' && (Number(S.index.chunk_count) || 0) > 0);
    }

    async function ensureIndexStatus(force) {
        const epoch = _rootEpoch;
        const root = _rootKey;
        if (!force && S.index && S.indexRoot === root && Date.now() - S.indexAt < 60000) return S.index;
        let next;
        try {
            next = await H().kbStatus();
        } catch (e) {
            next = { status: 'unknown', error: String((e && e.message) || e) };
        }
        // 请求返回时如果已经切换了知识库，这个状态属于旧库，直接丢弃。
        if (epoch !== _rootEpoch || root !== _rootKey) return S.index;
        S.index = next;
        S.indexAt = Date.now();
        S.indexRoot = root;
        return S.index;
    }

    // ─────────────────────────── 跨域检索（L4）───────────────────────────
    function textOfPrompt(p) {
        return ((p && (p.name || '')) + '\n' + (p && (p.prompt || '')) + '\n' + (p && (p.keywords || ''))).toLowerCase();
    }
    function textOfSkill(s) {
        return ((s && (s.name || s.id || '')) + '\n' + (s && (s.description || '')) + '\n' + (s && (s.scope || ''))).toLowerCase();
    }

    async function runCross() {
        if (!S.cross) { S.crossRows = null; return; }
        if (!S.shell) return;
        const q = S.q.trim();
        if (q.length < 2) return;
        const seq = ++S.crossSeq;
        const lq = q.toLowerCase();
        S.crossLoading = true;
        renderResults();
        renderMeta();
        const safe = (fn) => Promise.resolve().then(fn).catch(() => null);
        const [sessions, emails, bookmarks, github, prompts, skills] = await Promise.all([
            safe(() => H().chatSearch(q)).then((r) => (r || [])),
            safe(() => H().emailSearch(q, CROSS_FETCH)).then((r) => (r || [])),
            safe(() => H().bookmarkSearch(q, CROSS_FETCH)),
            safe(() => H().githubSearch(q, CROSS_FETCH)),
            safe(() => H().promptList()).then((r) => (r || []).filter((p) => p && p.display !== false && textOfPrompt(p).includes(lq))),
            safe(() => H().skillList()).then((r) => (r || []).filter((s) => textOfSkill(s).includes(lq))),
        ]);
        if (seq !== S.crossSeq) return;
        S.crossLoading = false;
        S.crossRows = {
            sessions: sessions || [],
            emails: emails || [],
            bookmarks: bookmarks || [],
            github: github || [],
            prompts: prompts || [],
            skills: skills || [],
        };
        renderResults();
        renderMeta();
    }

    let _crossTimer = null;
    function scheduleCross() {
        if (!S.shell) return;
        clearTimeout(_crossTimer);
        if (!S.cross) { S.crossRows = null; renderResults(); renderMeta(); return; }
        const q = S.q.trim();
        if (q.length < 2) { S.crossRows = null; return; }
        _crossTimer = setTimeout(runCross, DEBOUNCE_CROSS);
    }

    // ─────────────────────────── 聚合 / 分面 ───────────────────────────
    function rebuildResults() {
        S.unknownTime = 0;
        const tagActive = !!S.filters.tag;
        // 1) 合并：文件名命中（L1）+ 片段命中（L2）
        //    hybrid 模式 = 仅语义（深度），不混入文件名命中；auto = 两者渐进合并。
        const nameRows = S.mode === 'hybrid' ? [] : S.name;
        const hitRows = S.hits;

        const groups = new Map();
        for (const n of nameRows) {
            if (!withinTime(n.mtime)) continue;
            if (!groups.has(n.path)) {
                groups.set(n.path, {
                    path: n.path, name: n.name, ext: n.ext, type: n.type,
                    mtime: n.mtime, size: n.size, hits: [], best: 0, nameScore: n.sc,
                    channels: new Set(['name']), nameHit: true,
                });
            }
        }
        for (const h of hitRows) {
            if (h.mtime === 0 && S.filters.time !== 'any') S.unknownTime++;
            if (!withinTime(h.mtime)) continue;
            let g = groups.get(h.path);
            if (!g) {
                g = {
                    path: h.path, name: h.name, ext: h.ext, type: h.type,
                    mtime: h.mtime, size: h.size, hits: [], best: h.score, nameScore: 0,
                    channels: new Set(), nameHit: false,
                };
                groups.set(h.path, g);
            }
            g.hits.push(h);
            g.best = Math.max(g.best, h.score);
            for (const c of h.ch) g.channels.add(c);
        }

        // 分面统计以"本次查询的全集"为基准（不随已选分面收窄），
        // 否则选中一个类型后其他类型的计数消失，用户无法改选。
        S.baseGroups = [...groups.values()];

        // 2) 过滤（后端已下推 exts/tags/dir_prefix；这里是"同源兜底 + UI 维度"过滤）
        const { type, channel, dir } = S.filters;
        let arr = [...groups.values()];
        if (type) arr = arr.filter((g) => g.type === type);
        if (channel) {
            if (channel === 'name') {
                arr = arr.filter((g) => g.nameHit);
            } else {
                arr = arr.filter((g) => g.hits.some((h) => h.ch.includes(channel)));
                arr = arr.map((g) => ({ ...g, hits: g.hits.filter((h) => h.ch.includes(channel)) }));
            }
        }
        if (dir) arr = arr.filter((g) => g.path.startsWith(dir));
        // 标签是索引侧元数据：纯文件名命中无法证明带标签，不能放行（否则误报）
        if (tagActive) arr = arr.filter((g) => g.hits.length > 0);

        // 3) 排序
        sortGroups(arr, channel);

        // 4) 类型分区（分组视图）
        const sections = new Map(TYPE_ORDER.map((t) => [t, []]));
        for (const g of arr) {
            const t = TYPE_ORDER.includes(g.type) ? g.type : '其他';
            sections.get(t).push(g);
        }
        S.groups = [...sections.entries()].filter(([, list]) => list.length).map(([t, list]) => ({ type: t, list }));

        // 5) 平铺行
        const flat = [];
        for (const g of arr) {
            if (g.nameHit && S.mode !== 'hybrid') {
                flat.push({ kind: 'name', path: g.path, name: g.name, type: g.type, mtime: g.mtime, key: nameKey(g.path) });
            }
            for (const h of g.hits) flat.push(h);
        }
        S.flat = flat;

        // 6) 状态
        if (!S.q.trim()) S.status = 'idle';
        else if (arr.length === 0 && !S.hybridPending) S.status = (S.hits.length || S.name.length) ? 'empty' : (S.status === 'error' ? 'error' : 'empty');
        else S.status = 'done';

        // 7) 选中项校正
        if (S.sel) {
            const fileKey = S.sel.endsWith('#file');
            const ok = fileKey ? !!findGroup(S.sel.slice(0, -5)) : flat.some((r) => rowKey(r) === S.sel);
            if (!ok) S.sel = '';
        }
    }

    /**
     * 相关度排序：文件名命中（52~130）与语义分数（0~1）量纲不可比，
     * 因此**分桶**——文件名命中组在前（桶内按文件名分数），语义命中组在后（桶内按命中分数）。
     * 这样"相关度"可解释，也不会让任一文件名命中无条件压过语义命中。
     */
    function sortGroups(arr, channel) {
        if (S.sort === 'time') {
            arr.sort((a, b) => b.mtime - a.mtime || b.best - a.best || a.path.localeCompare(b.path));
            return;
        }
        if (S.sort === 'name') {
            arr.sort((a, b) => a.name.localeCompare(b.name, 'zh-Hans-CN'));
            return;
        }
        if (channel === 'name') {
            arr.sort((a, b) => b.nameScore - a.nameScore || b.mtime - a.mtime);
            return;
        }
        const bucket = (g) => (g.nameHit ? 0 : 1);
        arr.sort((a, b) => {
            const ba = bucket(a);
            const bb = bucket(b);
            if (ba !== bb) return ba - bb;
            if (ba === 0) return b.nameScore - a.nameScore || b.best - a.best || b.mtime - a.mtime;
            return b.best - a.best || b.hits.length - a.hits.length;
        });
    }

    function nameKey(path) { return path + '#name'; }
    function rowKey(row) {
        if (row.kind === 'name') return row.key || nameKey(row.path);
        return row.path + '#h' + (row.chunkIndex || 0);
    }

    function dirOf(path) {
        const i = String(path || '').lastIndexOf('/');
        if (i <= 0) return '/';
        return path.slice(0, i) + '/';
    }

    function topDirs(limit) {
        const map = new Map();
        for (const g of facetGroups()) {
            const d = dirOf(g.path);
            map.set(d, (map.get(d) || 0) + 1);
        }
        return [...map.entries()].sort((a, b) => b[1] - a[1]).slice(0, limit);
    }

    function allGroups() {
        const out = [];
        for (const sec of S.groups) for (const g of sec.list) out.push(g);
        return out;
    }

    /** 分面基准集合：查询全集（不含已选分面的收窄）。 */
    function facetGroups() {
        return (S.baseGroups && S.baseGroups.length) ? S.baseGroups : allGroups();
    }

    function typeCounts() {
        const map = new Map();
        for (const g of facetGroups()) map.set(g.type, (map.get(g.type) || 0) + 1);
        return map;
    }

    function topTags(limit) {
        const map = new Map();
        for (const g of facetGroups()) {
            for (const h of g.hits) for (const t of h.tags) map.set(t, (map.get(t) || 0) + 1);
        }
        return [...map.entries()].sort((a, b) => b[1] - a[1]).slice(0, limit);
    }

    function facetCounts() {
        const counts = { type: new Map(), channel: new Map() };
        for (const g of facetGroups()) {
            counts.type.set(g.type, (counts.type.get(g.type) || 0) + 1);
            if (g.nameHit) counts.channel.set('name', (counts.channel.get('name') || 0) + 1);
            for (const h of g.hits) for (const c of h.ch) counts.channel.set(c, (counts.channel.get(c) || 0) + 1);
        }
        return counts;
    }

    // ─────────────────────────── 渲染 ───────────────────────────
    function buildShell() {
        const root = H().container();
        if (!root) return false;
        root.innerHTML = `
<div class="gs-wrap">
  <div class="gs-header">
    <div class="gs-input-row">
      <span class="gs-input-ico">
        <svg viewBox="0 0 24 24" width="17" height="17" fill="currentColor"><path d="M15.5 14h-.79l-.28-.27A6.471 6.471 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z"/></svg>
      </span>
      <input id="gs-input" type="text" autocomplete="off" spellcheck="false"
             placeholder="搜索文件名、全文、语义…">
      <button class="gs-clear" id="gs-clear" title="清空">✕</button>
    </div>
    <div class="gs-chips" id="gs-chips"></div>
    <div class="gs-meta" id="gs-meta"></div>
  </div>
  <div class="gs-body">
    <aside class="gs-facets" id="gs-facets"></aside>
    <main class="gs-results" id="gs-results"></main>
    <aside class="gs-preview" id="gs-preview"></aside>
  </div>
  <div class="gs-se-status" id="gs-status"></div>
</div>`;

        S.shell = {
            input: root.querySelector('#gs-input'),
            clear: root.querySelector('#gs-clear'),
            chips: root.querySelector('#gs-chips'),
            meta: root.querySelector('#gs-meta'),
            facets: root.querySelector('#gs-facets'),
            results: root.querySelector('#gs-results'),
            preview: root.querySelector('#gs-preview'),
            status: root.querySelector('#gs-status'),
        };
        bindShellEvents();
        return true;
    }

    function bindShellEvents() {
        const { input, clear, chips, facets, results, status } = S.shell;

        input.addEventListener('input', () => {
            S.q = input.value;
            clear.style.display = S.q ? 'block' : 'none';
            onQueryChanged();
        });

        input.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') {
                e.preventDefault();
                if (S.q) { input.value = ''; S.q = ''; clear.style.display = 'none'; onQueryChanged(); }
                else H().exitSearch();
            }
        });

        clear.addEventListener('click', () => {
            input.value = '';
            S.q = '';
            clear.style.display = 'none';
            input.focus();
            onQueryChanged();
        });

        chips.addEventListener('click', (e) => {
            // 「清除筛选」等动作按钮与 chip 同一容器，先处理动作
            const actBtn = e.target.closest('[data-gs-act]');
            if (actBtn) {
                if (actBtn.getAttribute('data-gs-act') === 'relax') resetFilters();
                input.focus();
                return;
            }
            const chip = e.target.closest('[data-gs-chip]');
            if (!chip) return;
            const group = chip.getAttribute('data-gs-chip');
            const value = chip.getAttribute('data-gs-val') || '';
            if (group === 'mode') {
                S.mode = value;
                S.page = 1;
                if (value !== 'name' && hybridReady()) scheduleHybrid(true);
            } else if (group === 'view') {
                S.view = value;
                S.page = 1;
                S.flatPage = 1;
            } else if (group === 'sort') {
                S.sort = value;
            } else if (group === 'time') {
                S.filters.time = value;
                if (S.hits.length) rebuildResults();
            } else if (group === 'type') {
                S.filters.type = S.filters.type === value ? '' : value;
                S.page = 1;
                if (S.mode !== 'name' && hybridReady()) scheduleHybrid(true);
            } else if (group === 'cross') {
                S.cross = !S.cross;
                S.crossShown = CROSS_PAGE;
                scheduleCross();
            }
            rebuildResults();
            renderAll();
            input.focus();
        });

        facets.addEventListener('click', (e) => {
            const item = e.target.closest('[data-gs-facet]');
            if (!item) return;
            const kind = item.getAttribute('data-gs-facet');
            const value = item.getAttribute('data-gs-val') || '';
            if (kind === 'type') {
                S.filters.type = S.filters.type === value ? '' : value;
                if (S.mode !== 'name' && hybridReady()) scheduleHybrid(true);
            } else if (kind === 'channel') S.filters.channel = S.filters.channel === value ? '' : value;
            else if (kind === 'dir') {
                S.filters.dir = S.filters.dir === value ? '' : value;
                if (S.mode !== 'name' && hybridReady()) scheduleHybrid(true);
            } else if (kind === 'tag') {
                S.filters.tag = S.filters.tag === value ? '' : value;
                if (S.mode !== 'name' && hybridReady()) scheduleHybrid(true);
            }
            S.page = 1;
            rebuildResults();
            renderAll();
            input.focus();
        });

        // 单击 = 选中预览；双击（同一项 400ms 内两次）= 打开。
        let _lastPick = { key: '', at: 0 };
        function selectKey(key) {
            S.sel = key || '';
            const box = S.shell.results;
            const olds = box.querySelectorAll('.sel');
            for (let i = 0; i < olds.length; i++) olds[i].classList.remove('sel');
            if (!key) { renderPreview(); return; }
            const cards = box.querySelectorAll('[data-gs-file]');
            const rows = box.querySelectorAll('[data-gs-row]');
            if (key.endsWith('#file')) {
                const path = key.slice(0, -5);
                for (let i = 0; i < cards.length; i++) {
                    if (cards[i].getAttribute('data-gs-file') === path) { cards[i].classList.add('sel'); break; }
                }
            } else {
                let hit = null;
                for (let i = 0; i < rows.length; i++) {
                    if (rows[i].getAttribute('data-gs-row') === key) {
                        if (!hit) hit = rows[i];
                        rows[i].classList.add('sel');
                    }
                }
                if (hit) {
                    hit.classList.add('sel');
                    const card = hit.closest('.gs-file');
                    if (card) card.classList.add('sel');
                } else {
                    renderResults();
                }
            }
            renderPreview();
        }

        function pick(key, opener) {
            const now = Date.now();
            if (key && _lastPick.key === key && now - _lastPick.at <= 400) {
                _lastPick = { key: '', at: 0 };
                opener();
                return;
            }
            _lastPick = { key: key || '', at: now };
            selectKey(key);
        }

        results.addEventListener('click', (e) => {
            const rel = e.target.closest('[data-gs-act]');
            if (rel) {
                const act = rel.getAttribute('data-gs-act');
                if (act === 'focus-input') { S.shell.input.focus(); return; }
                if (act === 'retry') { runHybrid(); return; }
                if (act === 'build') { startIndexing(); return; }
                if (act === 'recent') {
                    const q = rel.getAttribute('data-gs-q') || '';
                    S.shell.input.value = q;
                    S.q = q;
                    S.shell.clear.style.display = 'block';
                    onQueryChanged();
                    return;
                }
                if (act === 'relax') { resetFilters(); return; }
                if (act === 'more-files') { S.page++; renderResults(); return; }
                if (act === 'more-flat') { S.flatPage++; renderResults(); return; }
                if (act === 'more-cross') { S.crossShown += CROSS_PAGE; renderResults(); return; }
                if (act === 'cancel-intent') {
                    S.ignoreIntent = true;
                    if (hybridReady()) scheduleHybrid(true);
                    return;
                }
            }
            const more = e.target.closest('[data-gs-more]');
            if (more) {
                const key = more.getAttribute('data-gs-more');
                if (S.expanded.has(key)) S.expanded.delete(key); else S.expanded.add(key);
                renderResults();
                return;
            }
            const head = e.target.closest('[data-gs-open]');
            if (head) {
                const path = head.getAttribute('data-gs-open') || '';
                const key = path + '#file';
                pick(key, () => openPath(path));
                return;
            }
            const row = e.target.closest('[data-gs-row]');
            if (row) {
                const key = row.getAttribute('data-gs-row');
                pick(key, () => openRow(findRow(key)));
                return;
            }
        });

        // 键盘：文件头部可聚焦，Enter 直接打开；命中数量按钮使用原生 button 的 Enter/Space 点击。
        results.addEventListener('keydown', (e) => {
            if (e.key !== 'Enter' || !e.target || !e.target.closest) return;
            if (e.target.closest('[data-gs-more]')) return;
            const head = e.target.closest('[data-gs-open]');
            if (head && e.target === head) {
                e.preventDefault();
                openPath(head.getAttribute('data-gs-open') || '');
                return;
            }
            const row = e.target.closest('.gs-file-head[data-gs-row]');
            if (row && e.target === row) {
                e.preventDefault();
                const key = row.getAttribute('data-gs-row') || '';
                openRow(findRow(key));
            }
        });

        S.shell.meta.addEventListener('click', (e) => {
            const btn = e.target.closest('[data-gs-act]');
            if (!btn) return;
            if (btn.getAttribute('data-gs-act') === 'retry') { runHybrid(); return; }
            if (btn.getAttribute('data-gs-act') === 'cancel-intent') {
                S.ignoreIntent = true;
                if (hybridReady()) scheduleHybrid(true);
            }
        });

        status.addEventListener('click', (e) => {
            const btn = e.target.closest('[data-gs-act]');
            if (!btn) return;
            const act = btn.getAttribute('data-gs-act');
            if (act === 'build') startIndexing();
            else if (act === 'refresh') { ensureIndexStatus(true).then(() => { rebuildResults(); renderAll(); }); }
        });



        S.shell.preview.addEventListener('click', (e) => {
            const btn = e.target.closest('[data-gs-act]');
            if (!btn) return;
            const act = btn.getAttribute('data-gs-act');
            const row = findRow(S.sel);
            if (!row) return;
            if (act === 'open') openRow(row);
            else if (act === 'copy-path') {
                H().copyText(row.url || row.path || '');
                H().notify(row.url ? '✓ 已复制链接' : (row.kind === 'cross' ? '✓ 已复制 Prompt' : '✓ 已复制路径'), 'success', 1400);
            }
            else if (act === 'cross-manage') { H().openPromptView(); } else if (act === 'copy-snippet') {
                H().copyText(row.text || row.name || '');
                H().notify('✓ 已复制片段', 'success', 1400);
            } else if (act === 'locate') {
                openRow(row);
            }
        });
    }

    function resetFilters() {
        S.filters = { type: '', channel: '', dir: '', tag: '', time: 'any' };
        S.ignoreIntent = false;
        S.page = 1;
        if (S.mode !== 'name' && hybridReady()) scheduleHybrid(true);
        rebuildResults();
        renderAll();
    }

    async function onQueryChanged() {
        S.seq++;
        S.hybridPending = false;
        S.page = 1;
        S.flatPage = 1;
        S.crossShown = CROSS_PAGE;
        S.expanded.clear();
        const q = S.q.trim();
        if (!q) {
            S.name = []; S.hits = []; S.groups = []; S.flat = []; S.status = 'idle'; S.sel = '';
            S.baseGroups = [];
            S.applied = null;
            S.hybridError = '';
            S.unknownTime = 0;
            S.crossRows = null;
            renderAll();
            return;
        }
        const t0 = performance.now();
        const searchSeq = S.seq;
        clearTimeout(_hybridTimer);
        S.hybridPending = false;
        // 先清空上一查询的可见结果，避免异步 L1 返回前与新媒体结果混用。
        S.name = [];
        S.hits = [];
        S.baseGroups = [];
        S.groups = [];
        S.flat = [];
        S.applied = null;
        S.hybridError = '';
        S.status = 'loading';
        rebuildResults();
        renderAll();
        let nameRows = [];
        try {
            nameRows = await searchNames(q);
        } catch (e) {
            console.warn('[global-search] 文件名检索失败:', e);
            nameRows = [];
        }
        if (searchSeq !== S.seq) return;
        S.name = nameRows;
        S.timings.l1 = Math.round(performance.now() - t0);
        S.timings.l2 = 0;
        S.status = 'loading';
        rebuildResults();
        if (!allGroups().length && hybridReady() && S.mode !== 'name') S.status = 'loading';
        renderAll();
        scheduleHybrid(false);
        scheduleCross();
        if (!hybridReady()) {
            ensureIndexStatus().then(() => {
                renderStatus();
                renderMeta();
                if (hybridReady()) scheduleHybrid(false);
            });
        }
    }

    function renderAll() {
        if (!S.shell) return;
        renderChips();
        renderMeta();
        renderFacets();
        renderResults();
        renderPreview();
        renderStatus();
        scheduleRemember();
    }

    function chip(label, group, value, on, extra) {
        return `<button class="gs-chip${on ? ' on' : ''}" data-gs-chip="${group}" data-gs-val="${esc(value)}">${esc(label)}${extra || ''}</button>`;
    }

    function renderChips() {
        const c = S.shell.chips;
        const hasHybrid = hybridReady();
        const anyFilter = !!(S.filters.type || S.filters.channel || S.filters.dir || S.filters.tag || S.filters.time !== 'any' || S.ignoreIntent);
        c.innerHTML =
            '<span class="gs-chip-group"><span class="gs-chip-label" style="margin-left: 0;">检索</span>' +
            chip('自动', 'mode', 'auto', S.mode === 'auto') +
            chip('仅文件名', 'mode', 'name', S.mode === 'name') +
            chip('仅语义', 'mode', 'hybrid', S.mode === 'hybrid') +
            '</span>' +
            '<span class="gs-chip-group"><span class="gs-chip-label">视图</span>' +
            chip('分组', 'view', 'grouped', S.view === 'grouped') +
            chip('平铺', 'view', 'flat', S.view === 'flat') +
            '</span>' +
            '<span class="gs-chip-group"><span class="gs-chip-label">排序</span>' +
            chip('相关度', 'sort', 'relevance', S.sort === 'relevance') +
            chip('时间', 'sort', 'time', S.sort === 'time') +
            chip('名称', 'sort', 'name', S.sort === 'name') +
            '</span>' +
            '<span class="gs-chip-group"><span class="gs-chip-label">时间</span>' +
            chip('不限', 'time', 'any', S.filters.time === 'any') +
            chip('7 天', 'time', '7', S.filters.time === '7') +
            chip('30 天', 'time', '30', S.filters.time === '30') +
            '</span>' +
            '<span class="gs-chip-group"><span class="gs-chip-label">范围</span>' +
            chip('跨域', 'cross', '1', S.cross, S.cross ? '' : '<span class="gs-chip-hint">(会话/书签/星标/Prompt/技能)</span>') +
            (anyFilter ? '<button class="gs-btn" data-gs-act="relax" style="margin-left:4px">清除筛选</button>' : '') +
            '</span>' +
            (hasHybrid ? '' : '<span class="gs-chip-group"><span class="gs-chip-label gs-meta-warn">语义检索需先建立知识库索引</span></span>');
    }

    function renderMeta() {
        const m = S.shell.meta;
        if (!S.q.trim()) { m.innerHTML = ''; return; }
        const groups = allGroups();
        const hitCount = groups.reduce((n, g) => n + g.hits.length, 0);
        const nameCount = groups.filter((g) => g.nameHit).length;
        const ch = new Set();
        for (const g of groups) for (const c of g.channels) ch.add(c);
        const chLabel = { name: '文件名', dense: '语义', bm25: 'BM25', symbol: '符号', exact: '精确', rerank: '精排' };
        const ms = S.timings.l1 + S.timings.l2;
        const applied = S.applied || {};
        let html = '<span>命中 <b>' + groups.length + '</b> 个文件 / <b>' + hitCount + '</b> 处片段</span>';
        if (nameCount) html += '<span class="gs-dot">文件名 <b>' + nameCount + '</b></span>';
        if (ms) html += '<span class="gs-dot"><b>' + ms + 'ms</b></span>';
        if (S.hybridPending) html += '<span class="gs-dot">语义检索中…</span>';
        if (S.hybridError) {
            html += '<span class="gs-dot gs-meta-warn">语义检索失败：' + esc(S.hybridError) +
                ' <button class="gs-btn gs-btn-mini" data-gs-act="retry">重试</button></span>';
        }
        if (S.cross) {
            if (S.crossLoading) html += '<span class="gs-dot">跨域检索中…</span>';
            else {
                const crossCount = crossItems().length;
                if (crossCount) html += '<span class="gs-dot">其他来源 <b>' + crossCount + '</b></span>';
            }
        }
        if (S.unknownTime > 0) {
            html += '<span class="gs-dot gs-meta-warn">' + S.unknownTime + ' 处时间未知，已放行</span>';
        }

        // 生效范围（意图 / 类型 / 标签 / 目录）
        const scope = [];
        if (applied.intent_applied && applied.intent && applied.intent !== 'general') {
            const label = { code: '代码', document: '文档', outline: '大纲' }[applied.intent] || applied.intent;
            scope.push('意图限定为' + label);
        }
        if (S.filters.type && applied.exts && applied.exts.length) scope.push('类型 ' + S.filters.type);
        if (applied.tags && applied.tags.length) scope.push('标签 ' + applied.tags.join('+'));
        if (applied.dir_prefix) scope.push('目录 ' + applied.dir_prefix);
        if (scope.length) {
            html += '<span class="gs-dot gs-intent">已限定：' + esc(scope.join(' · '));
            if (applied.intent_applied) html += ' <button class="gs-btn gs-btn-mini" data-gs-act="cancel-intent">取消限定</button>';
            html += '</span>';
        }
        m.innerHTML = html;
    }

    function renderFacets() {
        const box = S.shell.facets;
        const counts = facetCounts();
        const chLabel = { name: '文件名', dense: '语义', bm25: 'BM25', symbol: '符号', exact: '精确' };
        let html = '';

        const tMap = typeCounts();
        const typeEntries = TYPE_ORDER.filter((t) => tMap.get(t)).map((t) => [t, tMap.get(t)]);
        if (typeEntries.length) {
            html += '<div class="gs-facet-sec"><div class="gs-facet-title">类型</div>';
            for (const [t, n] of typeEntries) {
                html += `<div class="gs-facet-item${S.filters.type === t ? ' on' : ''}" data-gs-facet="type" data-gs-val="${esc(t)}">
                    <span class="gs-facet-name">${esc(t)}</span><span class="gs-facet-count">${n}</span></div>`;
            }
            html += '</div>';
        }

        const chEntries = [...counts.channel.entries()].filter(([k]) => chLabel[k]);
        if (chEntries.length) {
            html += '<div class="gs-facet-sec"><div class="gs-facet-title">命中通道</div>';
            for (const [k, n] of chEntries) {
                html += `<div class="gs-facet-item${S.filters.channel === k ? ' on' : ''}" data-gs-facet="channel" data-gs-val="${esc(k)}">
                    <span class="gs-facet-name">${esc(chLabel[k])}</span><span class="gs-facet-count">${n}</span></div>`;
            }
            html += '</div>';
        }

        const dirs = topDirs(6);
        if (dirs.length > 1) {
            html += '<div class="gs-facet-sec"><div class="gs-facet-title">目录</div>';
            for (const [d, n] of dirs) {
                html += `<div class="gs-facet-item${S.filters.dir === d ? ' on' : ''}" data-gs-facet="dir" data-gs-val="${esc(d)}" title="${esc(d)}">
                    <span class="gs-facet-name">${esc(d === '/' ? '（根目录）' : d)}</span><span class="gs-facet-count">${n}</span></div>`;
            }
            html += '</div>';
        }

        const tags = topTags(8);
        if (tags.length) {
            html += '<div class="gs-facet-sec"><div class="gs-facet-title">标签</div>';
            for (const [t, n] of tags) {
                html += `<div class="gs-facet-item${S.filters.tag === t ? ' on' : ''}" data-gs-facet="tag" data-gs-val="${esc(t)}" title="${esc(t)}">
                    <span class="gs-facet-name">#${esc(t)}</span><span class="gs-facet-count">${n}</span></div>`;
            }
            html += '</div>';
        }

        box.innerHTML = html || '<div class="gs-facet-title"></div>';
    }

    // ─────────────────────────── 跨域结果（并入主结果列表）───────────────────────────
    const CROSS_DOMAINS = [
        { key: 'sessions', label: '会话', icon: '会', action: 'session' },
        { key: 'email', label: '邮件', icon: '邮', action: 'email' },
        { key: 'bookmarks', label: '书签', icon: '签', action: 'external' },
        { key: 'github', label: '星标', icon: '★', action: 'external' },
        { key: 'prompts', label: 'Prompt', icon: 'P', action: 'prompt' },
        { key: 'skills', label: '技能', icon: '技', action: 'skill' },
    ];

    function crossDomain(key) {
        for (const d of CROSS_DOMAINS) if (d.key === key) return d;
        return { key, label: key, icon: '·', action: 'external' };
    }
    function crossLabel(key) { return crossDomain(key).label; }

    /** 跨域结果归一化为与文件结果同构的行（供分组/平铺/预览共用）。 */
    function crossItems() {
        if (!S.cross || !S.crossRows) return [];
        const out = [];
        for (const s of S.crossRows.sessions || []) {
            const sess = s.session || s;
            const sec = Math.floor((Number(sess.updated_at) || 0) / 1000);
            out.push({
                kind: 'cross', domain: 'sessions',
                key: 'cross#session#' + (sess.id || ''),
                title: sess.title || '（无标题会话）',
                sub: [fmtTime(sec), sess.type === 'rag' ? 'agent' : 'chat'].filter(Boolean).join(' · '),
                text: s.matched_content || '',
                action: 'session', id: sess.id || '',
            });
        }
        for (const em of S.crossRows.emails || []) {
            out.push({
                kind: 'cross', domain: 'email',
                key: 'cross#email#' + (em.id || ''),
                title: em.subject || '（无主题）',
                sub: [(em.from && (em.from.name || em.from.email)) || '', fmtTime(em.date)].filter(Boolean).join(' · '),
                text: em.snippet || '',
                action: 'email', id: em.id || '',
            });
        }
        for (const b of S.crossRows.bookmarks || []) {
            out.push({
                kind: 'cross', domain: 'bookmarks',
                key: 'cross#bookmark#' + (b.id || b.url || ''),
                title: b.title || b.url || '（无标题书签）',
                sub: [b.category, b.url].filter(Boolean).join(' · '),
                text: b.summary || '',
                action: 'external', url: b.url || '',
            });
        }
        for (const g of S.crossRows.github || []) {
            out.push({
                kind: 'cross', domain: 'github',
                key: 'cross#github#' + (g.id || g.full_name || ''),
                title: g.full_name || '（未命名仓库）',
                sub: [g.language, g.stargazers_count ? '★' + g.stargazers_count : ''].filter(Boolean).join(' · '),
                text: g.summary || g.description || '',
                action: 'external', url: g.html_url || '',
            });
        }
        for (const p of S.crossRows.prompts || []) {
            out.push({
                kind: 'cross', domain: 'prompts',
                key: 'cross#prompt#' + (p.id || p.name || ''),
                title: p.name || '（未命名 Prompt）',
                sub: [p.scope, p.keywords].filter(Boolean).join(' · '),
                text: p.prompt || '',
                action: 'prompt', id: p.id || '', url: '',
            });
        }
        for (const sk of S.crossRows.skills || []) {
            out.push({
                kind: 'cross', domain: 'skills',
                key: 'cross#skill#' + (sk.id || sk.name || ''),
                title: sk.name || sk.id || '（未命名技能）',
                sub: String(sk.scope || ''),
                text: sk.description || '',
                action: 'skill', id: sk.id || '',
            });
        }
        return out;
    }

    function crossSections() {
        const map = new Map();
        for (const it of crossItems()) {
            if (!map.has(it.domain)) map.set(it.domain, []);
            map.get(it.domain).push(it);
        }
        return CROSS_DOMAINS.filter((d) => map.get(d.key)).map((d) => ({ domain: d.key, list: map.get(d.key) }));
    }

    /** 每个来源按 `crossShown` 截断（"加载更多其他来源"递增），总量不做硬上限。 */
    function visibleCrossItems() {
        const byDomain = new Map();
        for (const it of crossItems()) {
            if (!byDomain.has(it.domain)) byDomain.set(it.domain, []);
            byDomain.get(it.domain).push(it);
        }
        const shown = [];
        for (const d of CROSS_DOMAINS) {
            const list = byDomain.get(d.key);
            if (!list) continue;
            shown.push(...list.slice(0, S.crossShown));
        }
        return shown;
    }

    function crossHiddenCount() {
        const total = crossItems().length;
        const shown = visibleCrossItems().length;
        return Math.max(0, total - shown);
    }

    function crossMoreButton() {
        const hidden = crossHiddenCount();
        if (hidden <= 0) return '';
        return `<button class="gs-btn gs-more-rows" data-gs-act="more-cross">加载更多其他来源（还有 ${hidden} 条）</button>`;
    }

    function findCrossRow(key) {
        for (const it of crossItems()) if (it.key === key) return it;
        return null;
    }

    function crossCardHtml(it) {
        const sel = S.sel === it.key ? ' sel' : '';
        const d = crossDomain(it.domain);
        const hitHtml = it.text ? `<div class="gs-hits"><div class="gs-hit${sel}" data-gs-row="${esc(it.key)}">
  <span class="gs-hit-body">
    <span class="gs-snippet">${markOrigin(snippetOf(it.text), S.q)}</span>
    <span class="gs-hit-tags"><span class="gs-ch gs-ch-cross">${esc(d.label)}</span></span>
  </span>
</div></div>` : '';
        return `<div class="gs-file gs-file-cross${sel}" data-gs-file="${esc(it.key)}">
  <div class="gs-file-head" data-gs-row="${esc(it.key)}" tabindex="0" title="单击预览，双击或按 Enter 打开">
    <span class="gs-file-ico gs-ico-other">${esc(d.icon)}</span>
    <span class="gs-file-main">
      <span class="gs-file-name" title="${esc(it.title)}">${markOrigin(it.title, S.q)}</span>
      <span class="gs-file-sub"><span class="gs-file-path" title="${esc(it.sub || '')}">${esc(it.sub || '')}</span></span>
      <span class="gs-file-badges"><span class="gs-badge">${esc(d.label)}</span></span>
    </span>
  </div>
  ${hitHtml}
</div>`;
    }

    /** 分组视图：跨域结果以"类型分区"的形式追加在文件分区之后。 */
    function renderCrossSections() {
        if (!S.cross) return '';
        if (S.crossLoading) {
            return '<div class="gs-section-title">其他来源<span class="gs-sec-count">检索中…</span></div>';
        }
        const all = crossItems();
        if (S.crossRows && !all.length) {
            return '<div class="gs-section-title">其他来源<span class="gs-sec-count">无命中</span></div>';
        }
        // 按来源分区，但每个来源只渲染当前已加载的前 N 条
        const byDomain = new Map();
        for (const it of all) {
            if (!byDomain.has(it.domain)) byDomain.set(it.domain, []);
            byDomain.get(it.domain).push(it);
        }
        let html = '';
        for (const d of CROSS_DOMAINS) {
            const list = byDomain.get(d.key);
            if (!list) continue;
            const shown = list.slice(0, S.crossShown);
            html += `<div class="gs-section-title">${esc(d.label)}<span class="gs-sec-count">${list.length}</span></div>`;
            for (const it of shown) html += crossCardHtml(it);
        }
        html += crossMoreButton();
        return html;
    }

    /** 平铺视图：跨域结果追加为平铺行。 */
    function renderCrossFlat() {
        if (!S.cross) { return ''; }
        if (S.crossLoading) {
            return '<div class="gs-section-title">其他来源<span class="gs-sec-count">检索中…</span></div>';
        }
        const items = visibleCrossItems();
        const total = crossItems().length;
        if (!items.length) {
            return S.crossRows ? '<div class="gs-section-title">其他来源<span class="gs-sec-count">无命中</span></div>' : '';
        }
        let html = '<div class="gs-section-title">其他来源<span class="gs-sec-count">' + total + '</span></div>';
        for (const it of items) {
            const d = crossDomain(it.domain);
            html += `<div class="gs-flat-row${S.sel === it.key ? ' sel' : ''}" data-gs-row="${esc(it.key)}">
  <span class="gs-flat-file">${esc(d.label)}</span>
  <span class="gs-flat-text">${markOrigin(it.title + (it.text ? ' — ' + snippetOf(it.text) : ''), S.q)}</span>
</div>`;
        }
        html += crossMoreButton();
        return html;
    }

    function renderResults() {
        const box = S.shell.results;
        const q = S.q.trim();
        if (!q) { box.innerHTML = emptyIdle(); return; }
        if (S.status === 'error') { box.innerHTML = emptyError(); return; }
        if (!allGroups().length) {
            const crossHtml = S.view === 'flat' ? renderCrossFlat() : renderCrossSections();
            if (S.hybridPending || S.status === 'loading') {
                box.innerHTML = '<div class="gs-loading"><span class="gs-spin"></span><span>检索中…</span></div>' + crossHtml;
                return;
            }
            // 文件无命中但跨域有命中：仍然进入主列表（不是下拉浮层）
            box.innerHTML = crossHtml || emptyNoResult();
            return;
        }
        box.innerHTML = S.view === 'flat' ? renderFlat() : renderGrouped();
    }

    /** 分组视图：按类型分页（每个类型各显示前 N 个），保证"后端/脚本"等类型不会被
     *  靠前的"文档"类型挤掉整页。 */
    function renderGrouped() {
        const cap = S.page * PAGE_FILES;
        let html = '';
        let remaining = 0;
        for (const sec of S.groups) {
            const shown = sec.list.slice(0, cap);
            remaining += Math.max(0, sec.list.length - shown.length);
            html += `<div class="gs-section-title">${esc(sec.type)}<span class="gs-sec-count">${sec.list.length}</span></div>`;
            for (const g of shown) html += cardHtml(g);
        }
        if (remaining > 0) {
            html += `<button class="gs-btn gs-more-rows" data-gs-act="more-files">加载更多（还有 ${remaining} 个文件）</button>`;
        }
        // 跨域结果与文件结果同构：以类型分区追加在主列表末尾
        html += renderCrossSections();
        return html;
    }

    function cardHtml(g) {
        const key = g.path + '#name';
        const sel = (S.sel === g.path + '#file' || (S.sel && S.sel.startsWith(g.path + '#'))) ? ' sel' : '';
        const expanded = S.expanded.has(g.path);
        const shown = expanded ? g.hits : g.hits.slice(0, 3);
        const hitBadge = g.hits.length
            ? (g.hits.length > 3
                ? `<button type="button" class="gs-badge gs-badge-hit gs-badge-toggle" data-gs-more="${esc(g.path)}" aria-expanded="${expanded}" title="${expanded ? '收起命中片段' : '展开全部命中片段'}">${g.hits.length} 处</button>`
                : `<span class="gs-badge gs-badge-hit">${g.hits.length} 处</span>`)
            : '';
        const nameBadge = g.nameHit ? '<span class="gs-badge">文件名</span>' : '';
        const chLabel = { dense: '语义', bm25: 'BM25', symbol: '符号', exact: '精确' };
        const chBadges = [...g.channels].filter((c) => chLabel[c]).slice(0, 3)
            .map((c) => '<span class="gs-badge gs-badge-ch gs-badge-ch-' + c + '">' + chLabel[c] + '</span>').join('');
        const timeUnknown = (g.mtime === 0 && S.filters.time !== 'any') ? '<span class="gs-badge gs-badge-warn">时间未知</span>' : '';

        let html = `<div class="gs-file${sel}" data-gs-file="${esc(g.path)}">
  <div class="gs-file-head" data-gs-open="${esc(g.path)}" tabindex="0" title="单击预览，双击或按 Enter 打开">
    <span class="gs-file-ico ${TYPE_CLS[g.type] || 'gs-ico-other'}">${esc(TYPE_ICON[g.type] || '·')}</span>
    <span class="gs-file-main">
      <span class="gs-file-name" title="${esc(g.name)}">${markOrigin(g.name, S.q)}</span>
      <span class="gs-file-sub"><span class="gs-file-path" title="${esc(g.path)}">${esc(g.path)}</span>${g.size ? '<span class="gs-file-meta">' + fmtSize(g.size) + '</span>' : ''}${g.mtime ? '<span class="gs-file-meta">' + fmtTime(g.mtime) + '</span>' : ''}</span>
      <span class="gs-file-badges">${hitBadge}${chBadges}${timeUnknown}${nameBadge}</span>
    </span>
  </div>`;

        if (shown.length) {
            html += '<div class="gs-hits">';
            for (const h of shown) {
                const hk = rowKey(h);
                const sym = h.symbol ? '<span class="gs-ch gs-ch-symbol">' + esc(h.symbol) + (h.symbolKind ? ' · ' + esc(h.symbolKind) : '') + '</span>' : '';
                const tagHtml = h.tags.slice(0, 3).map((t) => '<span class="gs-ch">#' + esc(t) + '</span>').join('');
                html += `<div class="gs-hit${S.sel === hk ? ' sel' : ''}" data-gs-row="${esc(hk)}">
  <span class="gs-hit-body">
    <span class="gs-snippet">${markOrigin(snippetOf(h.text), S.q)}</span>
    <span class="gs-hit-tags">${chBadgesOf(h)}${sym}${tagHtml}</span>
  </span>
</div>`;
            }
            if (g.hits.length > 3) {
                const open = S.expanded.has(g.path);
                html += `<div class="gs-hit-more" data-gs-more="${esc(g.path)}">${open ? '收起' : '展开全部 ' + g.hits.length + ' 处'}</div>`;
            }
            html += '</div>';
        }
        html += '</div>';
        return html;
    }

    function chBadgesOf(h) {
        const map = { dense: ['语义', 'gs-ch-dense'], bm25: ['BM25', 'gs-ch-bm25'], symbol: ['符号', 'gs-ch-symbol'], exact: ['精确', 'gs-ch-exact'] };
        return h.ch.filter((c) => map[c])
            .map((c) => `<span class="gs-ch ${map[c][1]}">${map[c][0]}</span>`)
            .join('');
    }

    function renderFlat() {
        const rows = S.flat;
        if (!rows.length) return emptyNoResult();
        const shown = rows.slice(0, S.flatPage * PAGE_FLAT);
        let html = '<div class="gs-section-title">平铺命中<span class="gs-sec-count">' + rows.length + '</span></div>';
        for (const r of shown) {
            const key = rowKey(r);
            const text = r.kind === 'name' ? '（文件名命中）' : snippetOf(r.text);
            html += `<div class="gs-flat-row${S.sel === key ? ' sel' : ''}" data-gs-row="${esc(key)}">
  <span class="gs-flat-file">${markOrigin(baseOf(r.path), S.q)}</span>
  <span class="gs-flat-text">${markOrigin(text, S.q)}</span>
</div>`;
        }
        if (shown.length < rows.length) {
            html += `<button class="gs-btn gs-more-rows" data-gs-act="more-flat">加载更多（还有 ${rows.length - shown.length} 处）</button>`;
        }
        html += renderCrossFlat();
        return html;
    }

    function snippetOf(text) {
        const t = String(text || '').replace(/\s+/g, ' ').trim();
        return t.length > 220 ? t.slice(0, 220) + '…' : t;
    }

    function crossPreviewHtml(row) {
        const d = crossDomain(row.domain);
        const meta = ['<span class="gs-badge">' + esc(d.label) + '</span>'];
        if (row.sub) meta.push('<span class="gs-badge">' + esc(row.sub) + '</span>');
        const body = row.text
            ? `<div class="gs-pv-text">${markOrigin(row.text, S.q)}</div>`
            : '<div class="gs-pv-text">（无摘要）</div>';
        const copyLabel = row.action === 'prompt' ? '复制 Prompt' : (row.url ? '复制链接' : '');
        return `
<div class="gs-pv-title">${esc(row.title)}</div>
<div class="gs-pv-path">${esc(crossLabel(row.domain))}</div>
<div class="gs-pv-meta">${meta.join('')}</div>
<div class="gs-pv-sec">摘要</div>
${body}
<div class="gs-pv-actions">
  <button class="gs-btn gs-btn-primary" data-gs-act="open">打开</button>
  ${copyLabel ? `<button class="gs-btn" data-gs-act="copy-path">${copyLabel}</button>` : ''}
  ${row.action === 'prompt' ? '<button class="gs-btn" data-gs-act="cross-manage">管理</button>' : ''}
</div>`;
    }

    function renderPreview() {
        const box = S.shell.preview;
        const row = findRow(S.sel);
        if (!row) { box.innerHTML = '<div class="gs-pv-empty"></div>'; return; }
        if (row.kind === 'cross') { box.innerHTML = crossPreviewHtml(row); return; }
        const path = row.path;
        const name = baseOf(path);
        const ext = extOf(path);
        const type = row.type || H().fileType(ext);
        const meta = row;
        const badges = [];
        badges.push('<span class="gs-badge">' + esc(type) + '</span>');
        badges.push('<span class="gs-badge">' + esc(ext || '?') + '</span>');
        if (meta.size) badges.push('<span class="gs-badge">' + fmtSize(meta.size) + '</span>');
        if (meta.mtime) badges.push('<span class="gs-badge">' + fmtTime(meta.mtime) + '</span>');
        if (row.symbol) badges.push('<span class="gs-badge">' + esc(row.symbol) + '</span>');
        if (row.source && row.source.page != null) badges.push('<span class="gs-badge">P' + esc(row.source.page) + '</span>');
        if (row.source && row.source.locator) {
            const locatorLabel = window.describeSourceLocator?.(row.source.locator) || '';
            if (locatorLabel) badges.push('<span class="gs-badge">' + esc(locatorLabel) + '</span>');
        }
        const tags = (row.tags || []).map((t) => '<span class="gs-badge">#' + esc(t) + '</span>').join('');

        const body = row.kind === 'name'
            ? '<div class="gs-pv-text">' + esc('文件名命中，打开后可查看内容。') + '</div>'
            : `<div class="gs-pv-text">${row.text ? markOrigin(row.text, S.q) : '（无片段文本）'}</div>`;

        box.innerHTML = `
<div class="gs-pv-title">${esc(name)}</div>
<div class="gs-pv-path">${esc(path)}</div>
<div class="gs-pv-meta">${badges.join('')}${tags}</div>
<div class="gs-pv-sec">命中片段</div>
${body}
<div class="gs-pv-actions">
  <button class="gs-btn gs-btn-primary" data-gs-act="open">打开文件</button>
  <button class="gs-btn" data-gs-act="locate">打开并定位</button>
  <button class="gs-btn" data-gs-act="copy-path">复制路径</button>
  ${row.kind === 'hit' ? '<button class="gs-btn" data-gs-act="copy-snippet">复制片段</button>' : ''}
</div>`;
    }

    function renderStatus() {
        const box = S.shell.status;
        const st = S.index || {};
        let left = '';
        if (S.buildingIndex) {
            left = '<span>正在建立索引…</span><span class="gs-progress on"><span class="gs-progress-bar" id="gs-bar"></span></span><span id="gs-bar-text"></span>';
        } else if (!st.status || st.status === 'unknown' || !(Number(st.chunk_count) > 0)) {
            left = '<span class="gs-meta-warn">知识库尚未建索引：当前仅文件名检索</span>' +
                '<button class="gs-chip" data-gs-act="build">立即建立索引</button>';
        } else {
            const stale = st.stale ? '<span class="gs-meta-warn">索引已过期' +
                (Array.isArray(st.stale_kinds) && st.stale_kinds.length ? '（' + st.stale_kinds.join('/') + '）' : '') + '</span>' : '';
            left = '<span>索引 <b>' + (st.file_count || 0) + '</b> 文件 / <b>' + (st.chunk_count || 0) + '</b> 文本块</span>' +
                stale + '<button class="gs-chip" data-gs-act="refresh" style="padding: 1px 4px;">刷新状态</button>';
        }
        box.innerHTML = left + '<span class="gs-spacer"></span>';
    }

    function emptyIdle() {
        const recent = S.recent.slice(0, 10);
        return `<div class="gs-empty gs-empty-idle">
  <div class="gs-empty-card">
    <div class="gs-empty-art" aria-hidden="true">
      <div class="gs-empty-icon">
        <svg viewBox="0 0 24 24" width="34" height="34" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="10.5" cy="10.5" r="6.75"></circle>
          <path d="m15.5 15.5 4.5 4.5"></path>
          <path d="M7.8 10.8h5.4M10.5 8.1v5.4"></path>
        </svg>
      </div>
      <span class="gs-empty-spark gs-empty-spark-a"></span>
      <span class="gs-empty-spark gs-empty-spark-b"></span>
    </div>
    <div class="gs-empty-title">全局搜索</div>
    <p class="gs-empty-desc">输入关键词，快速定位文件名、正文与语义内容；<br>也能搜索会话、邮件、书签、Prompt 与技能。</p>
    <div class="gs-empty-features" aria-label="全局搜索范围">
      <span class="gs-badge">文件名与全文</span>
      <span class="gs-badge">语义检索</span>
      <span class="gs-badge">会话、邮件等来源</span>
    </div>
    <div class="gs-empty-actions">
      <button type="button" class="btn btn-primary btn-sm" data-gs-act="focus-input">开始搜索</button>
    </div>
    <div class="gs-empty-kbd gs-tip">按 <kbd>Ctrl</kbd> / <kbd>⌘</kbd> + <kbd>K</kbd> 随时唤起全局搜索</div>
  ${recent.length ? '<div class="gs-empty-recent"><div class="gs-pv-sec">最近搜索</div><div class="gs-recent">' +
            recent.map((r) => `<span class="gs-recent-item" data-gs-act="recent" data-gs-q="${esc(r.q)}">${esc(r.q)}<span class="gs-recent-n">${r.n || 0}</span></span>`).join('') +
            '</div></div>' : ''}
  </div>
</div>`;
    }

    function emptyNoResult() {
        const crossHit = S.crossRows && ((S.crossRows.sessions || []).length || (S.crossRows.bookmarks || []).length ||
            (S.crossRows.github || []).length || (S.crossRows.prompts || []).length || (S.crossRows.skills || []).length);
        const title = crossHit ? '文件里没有匹配结果（其他来源有命中，见上方）' : '没有匹配结果';
        return `<div class="gs-empty">
  <div class="gs-empty-title">${title}</div>
  <div class="gs-empty-actions">
    <button class="gs-btn" data-gs-act="relax">清除过滤条件</button>
    ${hybridReady() ? '' : '<button class="gs-btn" data-gs-act="build">建立索引后可语义检索</button>'}
  </div>
</div>`;
    }

    function emptyError() {
        return `<div class="gs-empty">
  <div class="gs-empty-title">检索失败</div>
  <div>${esc(S.errorMsg || '未知错误')}</div>
  <div class="gs-empty-actions"><button class="gs-btn" data-gs-act="retry">重试</button></div>
</div>`;
    }

    // ─────────────────────────── 选择 / 打开 ───────────────────────────
    function findGroup(path) {
        const list = allGroups();
        for (let i = 0; i < list.length; i++) if (list[i].path === path) return list[i];
        return null;
    }

    function findRow(key) {
        if (!key) return null;
        if (key.startsWith('cross#')) return findCrossRow(key);
        const isFile = key.endsWith('#file');
        const filePath = isFile ? key.slice(0, -5) : '';
        for (const g of allGroups()) {
            if (isFile) {
                if (g.path !== filePath) continue;
                if (g.hits.length) return g.hits[0];
                return { kind: 'name', path: g.path, name: g.name, type: g.type, mtime: g.mtime, size: g.size, tags: [] };
            }
            if (nameKey(g.path) === key) {
                return { kind: 'name', path: g.path, name: g.name, type: g.type, mtime: g.mtime, size: g.size, tags: [] };
            }
            for (const h of g.hits) if (rowKey(h) === key) return h;
        }
        return null;
    }

    /** 打开并把命中位置交给宿主的"溯源定位"管线（Markdown/大纲/代码行/PDF 页）。 */
    /** 跨域条目的打开动作（会话/外链/Prompt/技能）。 */
    function openCrossRow(row) {
        if (!row) return;
        if (row.action === 'session') { H().openChatSession(row.id); return; }
        if (row.action === 'email') { H().openEmailMessage(row.id); return; }
        if (row.action === 'external') {
            if (row.url) H().openExternalUrl(row.url);
            else H().notify('该条目没有可打开的链接', 'warning', 2000);
            return;
        }
        if (row.action === 'prompt') {
            H().copyText(row.text || '');
            H().notify('✓ 已复制 Prompt（可在提示词管理页编辑）', 'success', 1800);
            return;
        }
        if (row.action === 'skill') H().openSkillView();
    }

    async function openRow(row) {
        if (!row) return;
        if (row.kind === 'cross') { openCrossRow(row); return; }
        rememberQuery(S.q.trim());
        // 纯文件名命中：无需定位，直接打开（避免"定位失败 → 再打开一次"的双重渲染）
        if (row.kind !== 'hit') {
            try { await H().openFile(row.path); } catch (e) { /* 忽略 */ }
            return;
        }
        const source = {
            doc_name: row.path,
            text: row.kind === 'hit' ? row.text : '',
            path_json: row.pathJson || undefined,
            source: row.source || null,
        };
        let located = false;
        try {
            located = await H().locateSource(source);
        } catch (e) {
            located = false;
        }
        const hasSourceCheck = !!(row.source && (
            row.source.page != null
            || row.source.locator != null
            || row.source.source_hash
            || row.source.doc_id
            || /^(pdf|docx|docm|xls|xlsx|xlsm)$/i.test(String(row.ext || ''))
        ));
        if (!located && !hasSourceCheck) {
            // 宿主定位管线已负责"打开"；这里只补充提示，避免二次打开造成闪烁。
            // 文件不存在时宿主自身会给出错误提示，不会被静默吞掉。
            H().notify('已打开文件（未定位到精确位置，请手动查找）', 'info', 2600);
        }
    }

    function openPath(path) { openRow({ kind: 'name', path, name: baseOf(path) }); }

    // ─────────────────────────── 索引建立 ───────────────────────────
    async function startIndexing() {
        if (S.buildingIndex) return;
        const epoch = _rootEpoch;
        S.buildingIndex = true;
        renderStatus();
        try {
            const result = await H().kbIndex((percent, message) => {
                if (epoch !== _rootEpoch) return;
                const bar = document.getElementById('gs-bar');
                const txt = document.getElementById('gs-bar-text');
                if (bar) bar.style.width = (percent || 0) + '%';
                if (txt) txt.textContent = message || '';
            });
            if (epoch !== _rootEpoch) return;
            await ensureIndexStatus(true);
            if (epoch !== _rootEpoch) return;
            try {
                if (typeof recordNonFileOperation === 'function' && typeof OPERATION_TYPES !== 'undefined') {
                    const files = Number(result && result.file_count) || 0;
                    const chunks = Number(result && result.chunk_count) || 0;
                    recordNonFileOperation(OPERATION_TYPES.INDEX, '知识库索引', `全量索引 · ${files} 文件 / ${chunks} 块`);
                }
            } catch (e) { /* 操作记录失败不影响索引 */ }
            H().notify('✓ 索引已建立', 'success', 1800);
            if (S.q.trim()) scheduleHybrid(true);
        } catch (e) {
            if (epoch !== _rootEpoch) return;
            try {
                if (typeof recordNonFileOperation === 'function' && typeof OPERATION_TYPES !== 'undefined') {
                    recordNonFileOperation(
                        OPERATION_TYPES.INDEX,
                        '知识库索引',
                        '全量索引失败 · ' + String((e && (e.message || e)) || e || '未知错误')
                    );
                }
            } catch (recordError) { /* 操作记录失败不影响索引 */ }
            H().notify('✗ 建立索引失败: ' + ((e && (e.message || e)) + ''), 'error', 4000);
        } finally {
            if (epoch === _rootEpoch) {
                S.buildingIndex = false;
                rebuildResults();
                renderAll();
            }
        }
    }

    // ─────────────────────────── 最近搜索 ───────────────────────────
    function loadRecent(rootOverride) {
        let key = '';
        try {
            key = rootOverride == null ? recentKey() : (RECENT_KEY_PREFIX + normalizeRootKey(rootOverride));
            const raw = localStorage.getItem(key);
            const arr = raw ? JSON.parse(raw) : [];
            S.recent = Array.isArray(arr)
                ? arr.map((x) => (typeof x === 'string' ? { q: x, n: 0, t: 0 } : x))
                    .filter((x) => x && typeof x.q === 'string' && x.q.length >= 2)
                    .slice(0, 10)
                : [];
        } catch (e) { S.recent = []; }
        S.recentLoadedKey = key;
    }

    /** 记录查询（带结果数）；输入停顿即记录，不要求用户"打开某条结果"。 */
    function rememberQuery(q) {
        const query = String(q || '').trim();
        if (query.length < 2) return;
        const n = allGroups().length;
        const arr = [{ q: query, n, t: Date.now() }, ...S.recent.filter((x) => x.q !== query)].slice(0, 10);
        S.recent = arr;
        try { localStorage.setItem(recentKey(), JSON.stringify(arr)); } catch (e) { /* 忽略配额 */ }
        try { S.recentLoadedKey = recentKey(); } catch (e) { /* 忽略 */ }
        try {
            if (typeof recordNonFileOperation === 'function' && typeof OPERATION_TYPES !== 'undefined') {
                recordNonFileOperation(OPERATION_TYPES.SEARCH, query,  n + ' 条结果');
            }
        } catch (e) { /* 操作记录失败不影响搜索 */ }
    }

    let _recentTimer = null;
    function scheduleRemember() {
        clearTimeout(_recentTimer);
        _recentTimer = setTimeout(() => {
            if (S.q.trim().length >= 2 && S.status === 'done') rememberQuery(S.q.trim());
        }, 900);
    }

    /**
     * 知识库切换：取消/作废上一个库所有在途请求、清空输入与页面数据。
     * 保留最近搜索的“按库隔离”语义，改为载入新库自己的 recent。
     */
    function resetForRoot(rootPath) {
        _rootEpoch++;
        _rootKey = normalizeRootKey(rootPath == null ? currentRootKey() : rootPath);

        // 让旧库尚未返回的 L1 / L2 / L4 响应全部失效，并停掉防抖定时器。
        S.seq++;
        _hybridReqSeq++;
        S.crossSeq++;
        clearTimeout(_hybridTimer); _hybridTimer = null;
        clearTimeout(_crossTimer); _crossTimer = null;
        clearTimeout(_recentTimer); _recentTimer = null;

        S.q = '';
        S.mode = 'auto';
        S.view = 'grouped';
        S.sort = 'relevance';
        S.filters = { type: '', channel: '', dir: '', tag: '', time: 'any' };
        S.ignoreIntent = false;
        S.cross = false;
        S.name = [];
        S.hits = [];
        S.groups = [];
        S.flat = [];
        S.applied = null;
        S.status = 'idle';
        S.errorMsg = '';
        S.hybridError = '';
        S.hybridPending = false;
        S.sel = '';
        S.timings = { l1: 0, l2: 0 };
        S.index = null;
        S.indexAt = 0;
        S.indexRoot = '';
        S.buildingIndex = false;
        S.recent = [];
        S.recentLoadedKey = null;
        S.expanded.clear();
        S.page = 1;
        S.flatPage = 1;
        S.unknownTime = 0;
        S.crossRows = null;
        S.crossLoading = false;
        S.crossShown = CROSS_PAGE;
        S.baseGroups = [];

        if (S.shell && S.shell.input) S.shell.input.value = '';
        if (S.shell && S.shell.clear) S.shell.clear.style.display = 'none';
        loadRecent(_rootKey);
        renderAll();
    }

    /** 供 main.html 的 setCurrentRootPath() 在切库时调用。 */
    function onRootChanged(rootPath) {
        const nextRoot = normalizeRootKey(rootPath == null ? currentRootKey() : rootPath);
        if (nextRoot === _rootKey) return;
        resetForRoot(nextRoot);
    }

    // ─────────────────────────── 入口 ───────────────────────────
    async function openGlobalSearch(query) {
        if (!H() || !H().showSearchView) {
            console.warn('[global-search] 宿主桥缺失，无法打开搜索页');
            return;
        }
        const rootAtOpen = currentRootKey();
        // 双保险：即使切库发生在模块加载前、或 setCurrentRootPath 的钩子没赶上，
        // 进入搜索页时也一定清掉上一个库的输入与结果。
        if (_rootKey !== rootAtOpen) resetForRoot(rootAtOpen);
        await H().showSearchView();
        if (!S.shell) buildShell();
        loadRecent();
        renderAll();
        const q = (typeof query === 'string' ? query : '').trim();
        if (q && S.shell && S.shell.input) {
            S.shell.input.value = q;
            S.q = q;
            if (S.shell.clear) S.shell.clear.style.display = 'block';
            onQueryChanged();
            scheduleRemember();
            S.shell.input.focus();
        } else if (S.shell && S.shell.input) {
            S.shell.input.focus();
            S.shell.input.select();
        }
        ensureIndexStatus().then(() => {
            renderStatus();
            renderChips();
            renderMeta();
            if (hybridReady() && S.q.trim().length >= 2 && !S.hits.length) scheduleHybrid(false);
        });
    }

    window.openGlobalSearch = openGlobalSearch;
    window.mdgoSearch = {
        open: openGlobalSearch,
        onRootChanged: onRootChanged,
        recent: () => {
            let key = '';
            try { key = recentKey(); } catch (e) { /* 忽略 */ }
            if (S.recentLoadedKey !== key) loadRecent();
            return S.recent.slice();
        },
        stats: () => ({
            status: S.status,
            groups: allGroups().length,
            hits: S.hits.length,
            name: S.name.length,
            page: S.page,
            applied: S.applied,
            cross: S.crossRows,
            index: S.index,
        }),
    };

})();
