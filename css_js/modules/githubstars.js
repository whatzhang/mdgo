/**
 * GitHub 星标知识库 · 页面模块（UI 重做版）
 *
 * 设计原则（本轮重做）：
 *  1. 本页**只做知识库浏览与管理**，不提供任何对话能力——Agent 对话统一走主 Agent
 *     （Alt+Q）；本页只负责把仓库整理成可被 `search_github_stars / get_github_star`
 *     检索的知识（摘要 / 分类 / 标签 / 知识化等级）。
 *  2. 不做勾选与批量操作：分类、标签、知识化都在「详情抽屉」里逐条完成，
 *     避免「先勾选再归入分类/批量分析/问小助手」的隐藏动线。
 *  3. 同步只允许手动触发；每次同步结果（新增/更新/未变/归档/耗时/配额）
 *     在设置页与页头同时可见，并持久化到 localStorage 供下次打开查看。
 *  4. 分类 chips 由**实际数据**动态生成（不再依赖写死的 14 类枚举，AI 产出的
 *     任意分类词都能出现），并带计数；「未分类」也作为一个分类展示。
 *  5. 搜索走后端混合检索（LIKE ∪ 向量）；检索结果不再被前端二次子串过滤，
 *     避免「有命中却显示 0 条」。关键词为空时回到本地列表 + 本地筛选。
 *
 * 数据经 window.__mdgoGithubStars（tauri/src/adapters/githubstars.js）。
 */
(function () {
    'use strict';

    // ═══════════════════════════ 常量 ═══════════════════════════

    const VERSION = '0.2.0';
    const PAGE_SIZE = 20;
    const SEARCH_DEBOUNCE = 320;
    const UNSET_CATEGORY = '未分类';

    const LANG_COLORS = {
        Go: '#00ADD8', TypeScript: '#3178C6', JavaScript: '#F1E05A', Swift: '#F05138',
        Rust: '#DEA584', Python: '#3572A5', Java: '#B07219', 'C++': '#F34B7D',
        'C#': '#178600', C: '#555555', Ruby: '#701516', PHP: '#4F5D95',
        Kotlin: '#A97BFF', Dart: '#00B4AB', Shell: '#89E051', HTML: '#E34C26', CSS: '#563d7c',
    };

    /** 分类建议词表（仅作为下拉与筛选的候选补充；实际分类以数据为准） */
    const CATEGORY_SUGGESTIONS = [
        'AI/机器学习', 'Agent', 'MCP', '知识管理', '效率工具', '开发工具',
        '设计工具', '安全工具', '科学上网', '移动应用', '桌面应用', 'Web应用',
    ];

    const SORT_LABELS = {
        starred: '按加星时间',
        pushed: '按最近提交',
        stars: '按 Star 数',
        name: '按名称',
    };

    // ═══════════════════════════ state ═══════════════════════════

    let root = null;
    let mounted = false;
    let searchTimer = null;

    const state = {
        rootPath: '',
        tab: 'repos',
        // 列表
        loading: false,
        error: '',
        repos: [],
        q: '',
        serverSearch: false,          // 当前 repos 是否来自后端检索
        scope: 'all',                 // all | pending | ready | failed
        category: 'all',
        sort: 'starred',
        order: 'desc',
        view: 'grid',                 // grid | list
        page: 1,
        filters: { langs: [], lics: [], stars: '', time: '' },
        filterOpen: false,
        drawerId: null,
        // 详情抽屉内的进行态
        enrichBusy: {},
        deepBusy: {},
        deepConfirm: false,
        // 设置
        settings: defaultSettings(),
        stats: { total: 0, ready: 0, pending: 0, failed: 0, archived: 0 },
        settingsLoading: false,
        settingsError: '',
        lastSyncedAt: 0,
        syncResult: null,             // { at, durationMs, mode, pages, fetched, inserted, updated, unchanged, archived, notModified, rate }
        // 账号
        testInfo: null,
        testing: false,
        syncing: false,
        tokenEditing: false,
        tokenStatus: null,            // { connected, masked } —— keyring 中是否已有 Token（脱敏回显）
        connStatus: null,             // { ok, login, remaining, limit, at, error } —— 上次连接测试结果（持久化）
        tokenDraft: '',
        pendingEnriching: false,
    };

    function defaultSettings() {
        return {
            syncMode: 'full',
            enrichOnSync: true,
            levelL1: true,
            levelL2: true,
            levelL3: false,
        };
    }

    // ═══════════════════════════ 工具 ═══════════════════════════

    function q(sel) { return root ? root.querySelector(sel) : null; }
    function qa(sel) { return root ? Array.prototype.slice.call(root.querySelectorAll(sel)) : []; }

    function esc(value) {
        return String(value === null || value === undefined ? '' : value)
            .replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
    }

    function str(v, fallback) {
        return v === null || v === undefined ? (fallback === undefined ? '' : fallback) : String(v);
    }

    function num(v, fallback) {
        const n = Number(v);
        return isFinite(n) ? n : (fallback === undefined ? 0 : fallback);
    }

    function bool(v, fallback) {
        if (v === undefined || v === null) return fallback === undefined ? false : fallback;
        return v === true || v === 'true' || v === 1 || v === '1';
    }

    /** 兼容 camelCase / snake_case 返回值 */
    function pick(raw, names) {
        if (!raw || typeof raw !== 'object') return undefined;
        for (let i = 0; i < names.length; i++) {
            if (raw[names[i]] !== undefined && raw[names[i]] !== null) return raw[names[i]];
        }
        return undefined;
    }

    /** tags / topics 既可能是数组、JSON 字符串，也可能是逗号分隔串 */
    function parseTags(v) {
        if (Array.isArray(v)) return v.map((x) => str(x).trim()).filter(Boolean);
        if (typeof v === 'string' && v.trim()) {
            const s = v.trim();
            if (s[0] === '[') {
                try {
                    const arr = JSON.parse(s);
                    if (Array.isArray(arr)) return arr.map((x) => str(x).trim()).filter(Boolean);
                } catch (e) { /* 按逗号串处理 */ }
            }
            return s.split(/[,，;；\s]+/).map((x) => x.trim()).filter(Boolean);
        }
        return [];
    }

    function toTime(v) {
        if (!v) return 0;
        if (typeof v === 'number') return v < 1e12 ? v * 1000 : v;   // 兼容秒级时间戳
        const t = new Date(v).getTime();
        return isFinite(t) ? t : 0;
    }

    function avatarColor(s) {
        let h = 0;
        const text = String(s || '?');
        for (let i = 0; i < text.length; i++) h = (h * 31 + text.charCodeAt(i)) >>> 0;
        return 'hsl(' + (h % 360) + ' 55% 52%)';
    }

    function formatStars(n) {
        n = num(n);
        if (n >= 10000) return (Math.round(n / 1000) / 10).toFixed(1).replace(/\.0$/, '') + 'w';
        if (n >= 1000) return (Math.round(n / 100) / 10).toFixed(1).replace(/\.0$/, '') + 'K';
        return String(n);
    }

    function relTime(ts) {
        if (!ts) return '—';
        const diff = Date.now() - ts;
        if (diff < 0) return '刚刚';
        const min = Math.floor(diff / 60000);
        if (min < 1) return '刚刚';
        if (min < 60) return min + ' 分钟前';
        const hr = Math.floor(min / 60);
        if (hr < 24) return hr + ' 小时前';
        const day = Math.floor(hr / 24);
        if (day < 30) return day + ' 天前';
        if (day < 365) return Math.floor(day / 30) + ' 个月前';
        return Math.floor(day / 365) + ' 年前';
    }

    function fmtDateTime(ts) {
        if (!ts) return '—';
        const d = new Date(ts);
        const p = (n) => ('0' + n).slice(-2);
        return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate())
            + ' ' + p(d.getHours()) + ':' + p(d.getMinutes());
    }

    function fmtDuration(ms) {
        const s = Math.max(0, num(ms)) / 1000;
        if (s < 60) return s.toFixed(1) + ' 秒';
        return Math.floor(s / 60) + ' 分 ' + Math.round(s % 60) + ' 秒';
    }

    function notify(msg, type) {
        if (typeof window.showNotification === 'function') {
            try { window.showNotification(msg, type || 'info'); return; } catch (e) { /* 回落本地 toast */ }
        }
        const box = q('#gs-toasts');
        if (!box) { console.log('[GitHubStars]', msg); return; }
        const t = document.createElement('div');
        t.className = 'gs-toast gs-toast-' + (type || 'info');
        t.textContent = msg;
        box.appendChild(t);
        requestAnimationFrame(() => t.classList.add('gs-show'));
        setTimeout(() => {
            t.classList.remove('gs-show');
            setTimeout(() => { if (t.parentNode) t.parentNode.removeChild(t); }, 300);
        }, 3200);
    }

    // ═══════════════════════ 数据访问 ═══════════════════════

    function adapter() { return window.__mdgoGithubStars || null; }

    function backendAvailable() {
        const a = adapter();
        return !!(a && (typeof a.isAvailable !== 'function' || a.isAvailable()));
    }

    function call(method) {
        const a = adapter();
        if (!a || typeof a[method] !== 'function') {
            return Promise.reject(new Error('GitHub 星标适配层未加载（window.__mdgoGithubStars.' + method + '）'));
        }
        const args = Array.prototype.slice.call(arguments, 1);
        try {
            return Promise.resolve(a[method].apply(a, args));
        } catch (e) {
            return Promise.reject(e instanceof Error ? e : new Error(String(e)));
        }
    }

    function safe(p) {
        return Promise.resolve(p).then(
            (data) => ({ ok: true, data: data }),
            (err) => ({ ok: false, err: err })
        );
    }

    function errText(err) {
        if (!err) return '未知错误';
        if (typeof err === 'string') return err;
        if (err.message) return err.message;
        return String(err);
    }

    // ── 归一化 ──

    function normalizeLevel(raw, rawLevel3, hasReadme, hasSummary) {
        const v = str(raw).toUpperCase();
        if (v === 'L1' || v === 'L2' || v === 'L3') return v;
        if (bool(rawLevel3)) return 'L3';
        if (hasReadme) return 'L2';
        return hasSummary ? 'L1' : 'L1';
    }

    /** 统一列表项与检索命中两种返回形状（检索命中只有 full_name / html_url） */
    function normalizeRepo(raw) {
        if (!raw || typeof raw !== 'object') return null;
        const fullName = str(pick(raw, ['full_name', 'fullName']));
        let owner = str(pick(raw, ['owner', 'owner_login', 'login']));
        let name = str(pick(raw, ['name', 'repo_name']));
        if ((!owner || !name) && fullName.indexOf('/') > 0) {
            const parts = fullName.split('/');
            owner = owner || parts[0];
            name = name || parts.slice(1).join('/');
        }
        if (!owner && !name) return null;

        const licenseRaw = pick(raw, ['license', 'license_spdx', 'spdx']);
        let license = '';
        if (typeof licenseRaw === 'string') license = licenseRaw;
        else if (licenseRaw && typeof licenseRaw === 'object') {
            license = str(licenseRaw.spdx_id || licenseRaw.key || licenseRaw.name);
        }

        const stars = num(pick(raw, ['stars', 'stargazers_count', 'star_count']));
        const summary = str(pick(raw, ['summary', 'ai_summary', 'aiSummary']));
        const readmePath = str(pick(raw, ['readme_path', 'readmePath', 'readme']));
        const starredAt = toTime(pick(raw, ['starred_at', 'starredAt', 'starred']));
        const pushedAt = toTime(pick(raw, ['pushed_at', 'pushedAt', 'pushed']));
        let status = str(pick(raw, ['status']), 'ready').toLowerCase();
        if (status === 'analyzed' || status === 'ok' || status === 'done') status = 'ready';
        if (status === 'inbox') status = 'pending';
        if (status === 'error') status = 'failed';
        const id = pick(raw, ['id', 'repo_id']);
        const platformHints = pick(raw, ['platforms', 'plats', 'platform_hints']);
        const level = normalizeLevel(pick(raw, ['knowledge_level', 'knowledgeLevel']),
            pick(raw, ['level3', 'l3']), !!readmePath, !!summary);
        return {
            id: id !== undefined ? str(id) : (owner + '/' + name),
            owner, name,
            fullName: fullName || (owner + '/' + name),
            url: str(pick(raw, ['url', 'html_url', 'htmlUrl'])) || ('https://github.com/' + owner + '/' + name),
            summary,
            rawDesc: str(pick(raw, ['description', 'raw_desc', 'rawDesc'])),
            language: str(pick(raw, ['language', 'lang'])) || '—',
            stars,
            starsText: str(pick(raw, ['stars_text', 'starsText'])) || formatStars(stars),
            license: license || '—',
            pushedAt,
            pushedText: str(pick(raw, ['pushed_text', 'pushedText'])) || relTime(pushedAt),
            starredAt,
            starredDays: starredAt ? Math.max(0, Math.floor((Date.now() - starredAt) / 86400000)) : 0,
            tags: parseTags(pick(raw, ['tags', 'topics'])),
            platforms: parseTags(platformHints),
            category: str(pick(raw, ['category'])).trim() || UNSET_CATEGORY,
            status,
            level,
            hasReadme: !!readmePath || level === 'L2' || level === 'L3',
            analyzed: status === 'ready' && !!summary,
            lastError: str(pick(raw, ['last_error', 'lastError'])),
            archived: bool(pick(raw, ['archived'])),
        };
    }

    function normalizeList(res) {
        const items = Array.isArray(res) ? res : (res && (res.items || res.repos || res.list || res.data)) || [];
        return items.map(normalizeRepo).filter(Boolean);
    }

    function normalizeSettings(raw) {
        raw = raw || {};
        const s = raw.settings && typeof raw.settings === 'object' ? raw.settings : raw;
        return {
            syncMode: str(pick(s, ['sync_mode', 'syncMode']), 'full') === 'incremental' ? 'incremental' : 'full',
            enrichOnSync: bool(pick(s, ['enrich_on_sync', 'enrichOnSync']), true),
            levelL1: bool(pick(s, ['level_l1', 'levelL1']), true),
            levelL2: bool(pick(s, ['level_l2', 'levelL2']), true),
            levelL3: bool(pick(s, ['level_l3', 'levelL3'])),
        };
    }

    function normalizeStats(raw) {
        return {
            total: num(pick(raw, ['total']), 0),
            ready: num(pick(raw, ['ready']), 0),
            pending: num(pick(raw, ['pending']), 0),
            failed: num(pick(raw, ['failed']), 0),
            archived: num(pick(raw, ['archived']), 0),
        };
    }

    function normalizeTest(raw) {
        raw = raw || {};
        const rl = pick(raw, ['rateLimit', 'rate_limit']) || raw;
        return {
            login: str(pick(raw, ['login', 'user', 'username'])),
            scopes: parseTags(pick(raw, ['scopes', 'scope'])).join(' · '),
            remaining: pick(rl, ['remaining', 'rate_limit_remaining']) !== undefined
                ? num(pick(rl, ['remaining', 'rate_limit_remaining'])) : null,
            limit: pick(rl, ['limit', 'rate_limit_limit']) !== undefined
                ? num(pick(rl, ['limit', 'rate_limit_limit'])) : null,
            ok: pick(raw, ['ok', 'success']) !== undefined ? bool(pick(raw, ['ok', 'success']), true) : true,
        };
    }

    function normalizeSync(raw) {
        raw = raw || {};
        const rate = pick(raw, ['rate']) || {};
        return {
            notModified: bool(pick(raw, ['not_modified', 'notModified'])),
            mode: str(pick(raw, ['mode']), 'full'),
            pages: num(pick(raw, ['pages'])),
            fetched: num(pick(raw, ['fetched'])),
            inserted: num(pick(raw, ['inserted'])),
            updated: num(pick(raw, ['updated'])),
            unchanged: num(pick(raw, ['unchanged'])),
            archived: num(pick(raw, ['archived'])),
            rateRemaining: pick(rate, ['remaining']) !== undefined ? num(pick(rate, ['remaining'])) : null,
            rateLimit: pick(rate, ['limit']) !== undefined ? num(pick(rate, ['limit'])) : null,
            lastSyncedAt: toTime(pick(raw, ['last_synced_at', 'lastSyncedAt'])),
        };
    }

    function recordGithubSyncOperation(action) {
        try {
            if (typeof recordNonFileOperation === 'function' && typeof OPERATION_TYPES !== 'undefined') {
                recordNonFileOperation(OPERATION_TYPES.GITHUB_STAR, 'GitHub Star', action);
            }
        } catch (e) { /* 操作记录失败不影响星标同步 */ }
    }

    function githubSyncOutcomeAction(outcome) {
        if (!outcome) return '同步成功';
        if (outcome.notModified) return '同步成功 · 无变化';
        return `同步成功 · 新增 ${outcome.inserted} / 更新 ${outcome.updated} / 归档 ${outcome.archived}`;
    }

    // ── 本地持久化：上次同步结果（每知识库一份） ──

    function syncStoreKey() {
        return 'mdgo.githubstars.lastSync:' + (state.rootPath || '_');
    }

    function loadSyncResult() {
        try {
            const raw = window.localStorage.getItem(syncStoreKey());
            if (!raw) return null;
            const parsed = JSON.parse(raw);
            return parsed && typeof parsed === 'object' ? parsed : null;
        } catch (e) { return null; }
    }

    function persistSyncResult(res, durationMs) {
        const record = Object.assign({}, res, { at: Date.now(), durationMs: durationMs });
        state.syncResult = record;
        try { window.localStorage.setItem(syncStoreKey(), JSON.stringify(record)); } catch (e) { /* 忽略配额 */ }
    }

    // ── 本地持久化：上次连接测试结果（每知识库一份，进入设置页即可回显状态） ──

    function connStoreKey() {
        return 'mdgo.githubstars.conn:' + (state.rootPath || '_');
    }

    function loadConnStatus() {
        try {
            const raw = window.localStorage.getItem(connStoreKey());
            if (!raw) return null;
            const parsed = JSON.parse(raw);
            return parsed && typeof parsed === 'object' ? parsed : null;
        } catch (e) { return null; }
    }

    function persistConnStatus(record) {
        state.connStatus = record;
        try { window.localStorage.setItem(connStoreKey(), JSON.stringify(record)); } catch (e) { /* 忽略配额 */ }
    }

    function clearConnStatus() {
        state.connStatus = null;
        try { window.localStorage.removeItem(connStoreKey()); } catch (e) { /* 忽略 */ }
    }

    // ── 数据加载 ──

    /** 全量分页拉取（PRD：1500 条规模；逐页 500，防御上限 10000 条） */
    async function fetchAllRepos() {
        const pageSize = 500;
        let page = 1;
        let all = [];
        for (; ;) {
            const res = await safe(call('list', { page: page, pageSize: pageSize, sort: state.sort, order: state.order }));
            if (!res.ok) return res;
            const batch = Array.isArray(res.data) ? res.data : [];
            all = all.concat(batch);
            if (batch.length < pageSize) break;
            page += 1;
            if (page > 20) break;
        }
        return { ok: true, data: all };
    }

    async function loadRepos() {
        state.loading = true;
        state.error = '';
        renderList();
        const query = state.q.trim();
        const res = query
            ? await safe(call('search', query, { limit: 50 }))
            : await fetchAllRepos();
        if (!mounted) return;
        state.loading = false;
        if (!res.ok) {
            state.error = errText(res.err);
            state.repos = [];
            state.serverSearch = false;
        } else {
            state.repos = normalizeList(res.data);
            state.serverSearch = !!query;
        }
        state.page = 1;
        renderList();
    }

    async function loadSettings() {
        state.settingsLoading = true;
        state.settingsError = '';
        renderSettings();
        const res = await safe(call('getSettings'));
        if (!mounted) return;
        state.settingsLoading = false;
        if (!res.ok) {
            state.settingsError = errText(res.err);
        } else {
            const d = res.data || {};
            state.settings = normalizeSettings(d);
            state.stats = normalizeStats(pick(d, ['stats']) || {});
            state.lastSyncedAt = toTime(pick(d, ['last_synced_at', 'lastSyncedAt']));
        }
        // keyring 中是否已有 Token（只读本地凭据库，无网络）：用于回显「已设置 + 脱敏 Token」
        const ts = await safe(call('tokenStatus'));
        if (!mounted) return;
        if (ts.ok) {
            state.tokenStatus = {
                connected: bool(pick(ts.data, ['connected'])),
                masked: str(pick(ts.data, ['masked'])),
            };
        } else {
            state.tokenStatus = { connected: false, masked: '', error: errText(ts.err) };
        }
        renderHero();
        renderSettings();
    }

    async function refreshStats() {
        const res = await safe(call('stat'));
        if (!mounted || !res.ok) return;
        state.stats = normalizeStats(res.data || {});
        renderHero();
    }

    async function refreshRepo(id) {
        const res = await safe(call('get', id));
        if (!mounted || !res.ok) return null;
        const repo = normalizeRepo(res.data);
        if (!repo) return null;
        const idx = state.repos.findIndex((r) => String(r.id) === String(id));
        if (idx >= 0) state.repos[idx] = repo;
        return repo;
    }

    // ═══════════════════════════ 骨架渲染 ═══════════════════════════

    function render() {
        if (!mounted || !root) return;
        const offline = backendAvailable()
            ? ''
            : '<div class="gs-notice gs-notice-error">未检测到桌面端命令：星标数据不可用。请从 mdgo 桌面端打开（浏览器预览仅展示界面）。</div>';
        root.innerHTML =
            '<div class="gs-page">' +
                '<div class="gs-hero" id="gs-hero"></div>' +
                '<nav class="gs-page-tabs">' +
                    tabBtn('repos', '星标仓库') +
                    tabBtn('settings', '同步与设置') +
                '</nav>' +
                '<div class="gs-tab-body">' +
                    (state.tab === 'settings' ? settingsShell() : reposShell()) +
                '</div>' +
            '</div>' +
            filterPanel() +
            drawerHtml() +
            '<div class="gs-toasts" id="gs-toasts"></div>' +
            offline;
        renderHero();
        if (state.tab === 'settings') renderSettings();
        else renderList();
    }

    function tabBtn(tab, label) {
        return '<button class="gs-page-tab' + (state.tab === tab ? ' active' : '') + '" data-gs-tab="' + tab + '">' + label + '</button>';
    }

    function renderHero() {
        const box = q('#gs-hero');
        if (!box) return;
        const s = state.stats;
        const analyzed = s.ready || 0;
        const lastSync = state.syncResult || loadSyncResult();
        const lastAt = lastSync && lastSync.at ? lastSync.at : state.lastSyncedAt;
        box.innerHTML =
            '<div class="gs-hero-main">' +
                '<div class="gs-hero-title">GitHub Stars</div>' +
                '<div class="gs-hero-sub">本地索引 · 主 Agent 可检索 · 只读同步 GitHub Stars</div>' +
                '<div class="gs-hero-flow">' +
                    '<span>手动同步</span><i>→</i><span>AI 分析（摘要/分类/标签）</span><i>→</i><span>知识化（L1/L2/L3）</span>' +
                '</div>' +
            '</div>' +
            '<div class="gs-hero-stats">' +
                statCard('仓库', s.total, '总') +
                statCard('已分析', analyzed, '可检索') +
                statCard('待整理', s.pending, '待分析') +
                statCard('上次同步', lastAt ? relTime(lastAt) : '—', lastAt ? fmtDateTime(lastAt) : '未同步') +
            '</div>';
    }

    function statCard(label, value, hint) {
        return '<div class="gs-stat"><div class="gs-stat-v">' + esc(value) + '</div>' +
            '<div class="gs-stat-l">' + esc(label) + '</div>' +
            '<div class="gs-stat-h">' + esc(hint) + '</div></div>';
    }

    // ── 星标仓库 shell ──

    function reposShell() {
        return '<div class="gs-repos">' +
            '<div class="gs-toolbar">' +
                '<div class="gs-search">' +
                    '<span class="gs-search-icon">🔍</span>' +
                    '<input id="gs-q" data-gs-input="q" autocomplete="off" placeholder="搜索仓库名 / 摘要 / 分类 / 标签（回车立即搜索）" value="' + esc(state.q) + '">' +
                    '<button class="gs-search-clear" id="gs-search-clear" data-gs-act="clear-search" title="清空">✕</button>' +
                '</div>' +
                '<button class="gs-btn" data-gs-act="toggle-filters">☰ 筛选<span class="gs-filter-count" id="gs-filter-count"></span></button>' +
                '<div class="gs-toolbar-right">' +
                    '<select class="gs-select" id="gs-sort" data-gs-change="sort">' +
                        Object.keys(SORT_LABELS).map((k) => '<option value="' + k + '">' + SORT_LABELS[k] + '</option>').join('') +
                    '</select>' +
                    '<button class="gs-btn gs-btn-icon" id="gs-order" data-gs-act="order" title="切换升降序">↓</button>' +
                    '<div class="gs-seg">' +
                        '<button data-gs-act="view" data-view="grid" title="网格视图">▦</button>' +
                        '<button data-gs-act="view" data-view="list" title="列表视图">☰</button>' +
                    '</div>' +
                    '<button class="gs-btn gs-btn-icon" data-gs-act="refresh" title="刷新列表">⟳</button>' +
                '</div>' +
            '</div>' +
            '<div class="gs-quick-row">' +
                '<span class="gs-quick-label">范围</span>' +
                '<button class="gs-quick' + (state.scope === 'all' ? ' on' : '') + '" data-gs-act="scope" data-scope="all">全部</button>' +
                '<button class="gs-quick' + (state.scope === 'pending' ? ' on' : '') + '" data-gs-act="scope" data-scope="pending">待整理</button>' +
                '<button class="gs-quick' + (state.scope === 'ready' ? ' on' : '') + '" data-gs-act="scope" data-scope="ready">已分析</button>' +
                '<button class="gs-quick' + (state.scope === 'failed' ? ' on' : '') + '" data-gs-act="scope" data-scope="failed">失败</button>' +
            '</div>' +
            '<div class="gs-cat-row" id="gs-cat-row"></div>' +
            '<div class="gs-active-bar" id="gs-active-bar"></div>' +
            '<div class="gs-list-meta" id="gs-list-meta"></div>' +
            '<div class="gs-cards" id="gs-cards"></div>' +
            '<div class="gs-pager" id="gs-pager"></div>' +
        '</div>';
    }

    function filterPanel() {
        return '<div class="gs-filter-panel" id="gs-filter-panel" role="dialog" aria-label="筛选">' +
                '<div class="gs-fp-head"><span>筛选条件</span>' +
                    '<button class="btn btn-ss gs-fp-close" data-gs-act="toggle-filters" title="关闭">✕</button></div>' +
                '<div class="gs-fp-body">' +
                    '<div class="gs-fp-section"><div class="gs-fp-title">语言</div><div class="gs-fp-opts" id="gs-fp-langs"></div></div>' +
                    '<div class="gs-fp-section"><div class="gs-fp-title">License</div><div class="gs-fp-opts" id="gs-fp-lics"></div></div>' +
                    '<div class="gs-fp-section"><div class="gs-fp-title">Star 数</div>' +
                        '<select class="setting-text" id="gs-fp-stars">' +
                            '<option value="">不限</option><option value="100">≥ 100</option>' +
                            '<option value="1000">≥ 1K</option><option value="10000">≥ 10K</option>' +
                        '</select></div>' +
                    '<div class="gs-fp-section"><div class="gs-fp-title">加星时间</div>' +
                        '<select class="setting-text" id="gs-fp-time">' +
                            '<option value="">不限</option><option value="7">近 7 天</option>' +
                            '<option value="30">近 30 天</option><option value="90">近 90 天</option>' +
                        '</select></div>' +
                '</div>' +
                '<div class="gs-fp-foot">' +
                    '<button class="btn btn-sm" data-gs-act="reset-filters">重置</button>' +
                    '<button class="btn btn-primary btn-sm" data-gs-act="apply-filters">应用筛选</button>' +
                '</div>' +
            '</div>';
    }

    function drawerHtml() {
        return '<div class="gs-overlay" id="gs-overlay" data-gs-act="drawer-close"></div>' +
            '<aside class="gs-drawer" id="gs-drawer" aria-label="仓库详情">' +
                '<div class="gs-drawer-head">' +
                    '<div class="gs-drawer-id">' +
                        '<div class="gs-avatar" id="gs-d-avatar">?</div>' +
                        '<div class="gs-drawer-name-box"><h2 id="gs-d-name">—</h2><div id="gs-d-owner" class="gs-drawer-owner">—</div></div>' +
                    '</div>' +
                    '<button class="btn btn-ss gs-drawer-close" data-gs-act="drawer-close" title="关闭">✕</button>' +
                '</div>' +
                '<div class="gs-drawer-body" id="gs-drawer-body"></div>' +
            '</aside>';
    }

    // ── 细节抽屉（按需重建 body，避免整页重排） ──

    function renderDrawer() {
        const overlay = q('#gs-overlay');
        const drawer = q('#gs-drawer');
        const body = q('#gs-drawer-body');
        if (!overlay || !drawer || !body) return;
        const r = findRepo(state.drawerId);
        if (!r) {
            overlay.classList.remove('gs-show');
            drawer.classList.remove('gs-open');
            return;
        }
        const av = q('#gs-d-avatar');
        if (av) { av.textContent = (r.name[0] || '?').toUpperCase(); av.style.background = avatarColor(r.owner); }
        const name = q('#gs-d-name');
        if (name) name.textContent = r.name;
        const owner = q('#gs-d-owner');
        if (owner) owner.textContent = r.owner + ' · ' + (r.category || UNSET_CATEGORY);

        body.innerHTML = drawerBody(r);
        overlay.classList.add('gs-show');
        drawer.classList.add('gs-open');
    }

    function drawerBody(r) {
        const busyDeep = !!state.deepBusy[r.id];
        const busyEnrich = !!state.enrichBusy[r.id];
        const levelSteps = [
            ['L1', '元数据', r.level === 'L1' || r.level === 'L2' || r.level === 'L3' || true],
            ['L2', 'README 分析', r.level === 'L2' || r.level === 'L3'],
            ['L3', '深度文档', r.level === 'L3'],
        ];
        const ladder = levelSteps.map(([code, label, on]) =>
            '<div class="gs-ladder-step' + (on ? ' on' : '') + '">' +
                '<span class="gs-ladder-code">' + code + '</span>' +
                '<span class="gs-ladder-label">' + esc(label) + '</span>' +
                '<span class="gs-ladder-state">' + (on ? '已完成' : '未开始') + '</span>' +
            '</div>').join('');

        const deepRow = !r.hasReadme
            ? '<div class="gs-drawer-actions">' +
                    '<button class="btn btn-primary btn-sm" data-gs-act="reanalyze" data-id="' + esc(r.id) + '"' + (busyEnrich ? ' disabled' : '') + '>' + (busyEnrich ? '已加入队列' : '重新分析（L2）') + '</button>' +
                    '<button class="btn btn-primary btn-sm" disabled title="需要先抓取 README">深度知识化（L3）</button>' +
                '</div>' +
                '<div class="gs-drawer-hint">该仓库还没有 README：先点「重新分析（L2）」完成 README 抓取与摘要，之后才能执行 L3 深度知识化。</div>'
            : (state.deepConfirm
                ? '<div class="gs-confirm">' +
                        '<div class="gs-confirm-text">将对 README 全文分块并写入向量库（约 3~60 个知识块，耗时数秒）。确认？</div>' +
                        '<div class="gs-confirm-actions">' +
                            '<button class="btn btn-sm" data-gs-act="deep-cancel" data-id="' + esc(r.id) + '">取消</button>' +
                            '<button class="btn btn-primary btn-sm" data-gs-act="deep-run" data-id="' + esc(r.id) + '"' + (busyDeep ? ' disabled' : '') + '>' + (busyDeep ? '处理中…' : '确认深度知识化') + '</button>' +
                        '</div>' +
                    '</div>'
                : '<div class="gs-drawer-actions">' +
                        '<button class="btn btn-primary btn-sm" data-gs-act="reanalyze" data-id="' + esc(r.id) + '"' + (busyEnrich ? ' disabled' : '') + '>' + (busyEnrich ? '已加入队列' : '重新分析（L2）') + '</button>' +
                        '<button class="btn btn-primary btn-sm" data-gs-act="deep-prepare" data-id="' + esc(r.id) + '"' + (busyDeep ? ' disabled' : '') + '>' + (busyDeep ? '深度处理中…' : '深度知识化（L3）') + '</button>' +
                    '</div>' +
                    '<div class="gs-drawer-hint">L3 会把 README 全文分块入库，Agent 可检索到 README 内部段落；成本高于 L2，建议只对常用仓库执行' +
                    (state.settings.levelL3 ? '' : '（设置中 L3 开关当前关闭，仍可单独执行）') + '。</div>');

        return '' +
            '<div class="gs-d-section">' +
                '<div class="gs-d-actions">' +
                    '<button class="btn btn-success btn-sm" data-gs-act="open-link" data-id="' + esc(r.id) + '">打开 GitHub</button>' +
                    '<button class="btn btn-success btn-sm" data-gs-act="copy-link" data-id="' + esc(r.id) + '">复制链接</button>' +
                '</div>' +
            '</div>' +
            '<div class="gs-d-section">' +
                '<div class="gs-d-title">知识化等级</div>' +
                '<div class="gs-ladder">' + ladder + '</div>' +
                deepRow +
            '</div>' +
            '<div class="gs-d-section">' +
                '<div class="gs-d-field"><span class="gs-d-field-k">分类</span>' +
                    '<select class="setting-text" id="gs-d-cat" data-gs-change="drawer-cat">' +
                        categoryOptions(r.category) +
                    '</select>' +
                '</div>' +
            '</div>' +
            '<div class="gs-d-section">' +
                '<div class="gs-d-title">标签 <span class="gs-d-hint">自定义后 AI 不再覆盖</span></div>' +
                '<div class="gs-tag-edit">' +
                    r.tags.map((t) => '<span class="gs-tag">' + esc(t) +
                        '<button class="gs-tag-x" data-gs-act="tag-remove" data-id="' + esc(r.id) + '" data-v="' + esc(t) + '" title="移除">✕</button></span>').join('') +
                    '<button class="gs-tag-add" data-gs-act="tag-add" data-id="' + esc(r.id) + '">＋ 添加标签</button>' +
                '</div>' +
            '</div>' +
            '<div class="gs-d-section">' +
                '<div class="gs-d-title">AI 摘要</div>' +
                '<div class="gs-readme-box">' + esc(r.summary || (r.status === 'pending' ? '（待分析）' : '（暂无摘要）')) + '</div>' +
            '</div>' +
            (r.lastError ? '<div class="gs-d-section"><div class="gs-d-title">最近错误</div><div class="gs-error-box">' + esc(r.lastError) + '</div></div>' : '') +
            '<div class="gs-d-section">' +
                '<div class="gs-d-title">元数据</div>' +
                '<div class="gs-meta-grid">' +
                    metaRow('仓库', r.owner + '/' + r.name) +
                    metaRow('语言', r.language) +
                    metaRow('Star', r.starsText) +
                    metaRow('License', r.license) +
                    metaRow('最近提交', r.pushedText) +
                    metaRow('加星时间', r.starredAt ? fmtDateTime(r.starredAt) : '—') +
                    metaRow('分析状态', r.status === 'ready' ? '已分析' : (r.status === 'pending' ? '待整理' : '失败')) +
                    metaRow('README', r.hasReadme ? '已抓取' : '未抓取') +
                '</div>' +
            '</div>';
    }

    function metaRow(k, v) {
        return '<div class="gs-meta-kv"><span class="gs-meta-k">' + esc(k) + '</span><span class="gs-meta-v">' + esc(v) + '</span></div>';
    }

    function categoryOptions(current) {
        const cats = allCategories();
        const list = cats.indexOf(current) < 0 && current ? cats.concat([current]) : cats;
        return '<option value="">选择分类…</option>' + list.map((c) =>
            '<option value="' + esc(c) + '"' + (c === current ? ' selected' : '') + '>' + esc(c) + '</option>').join('');
    }

    function allCategories() {
        const set = new Set();
        state.repos.forEach((r) => { if (r.category) set.add(r.category); });
        CATEGORY_SUGGESTIONS.forEach((c) => set.add(c));
        return Array.from(set).sort((a, b) => a.localeCompare(b, 'zh-Hans-CN'));
    }

    // ═══════════════════════════ 列表渲染 ═══════════════════════════

    function scopedRepos() {
        return state.repos.filter((r) => {
            if (state.scope === 'pending' && r.status !== 'pending') return false;
            if (state.scope === 'ready' && r.status !== 'ready') return false;
            if (state.scope === 'failed' && r.status !== 'failed') return false;
            return true;
        });
    }

    /** 分类计数：在「范围 + 其他筛选」基础上统计（不含分类自身，便于切换） */
    function categoryCounts() {
        const f = state.filters;
        const counts = {};
        scopedRepos().forEach((r) => {
            if (f.langs.length && f.langs.indexOf(r.language) < 0) return;
            if (f.lics.length && f.lics.indexOf(r.license) < 0) return;
            if (f.stars && r.stars < num(f.stars)) return;
            if (f.time && r.starredDays > num(f.time)) return;
            const c = r.category || UNSET_CATEGORY;
            counts[c] = (counts[c] || 0) + 1;
        });
        return counts;
    }

    function computeList() {
        const f = state.filters;
        const list = scopedRepos().filter((r) => {
            const cat = r.category || UNSET_CATEGORY;
            if (state.category !== 'all' && cat !== state.category) return false;
            if (f.langs.length && f.langs.indexOf(r.language) < 0) return false;
            if (f.lics.length && f.lics.indexOf(r.license) < 0) return false;
            if (f.stars && r.stars < num(f.stars)) return false;
            if (f.time && r.starredDays > num(f.time)) return false;
            // 后端检索结果不再做本地子串过滤（否则 README 级命中会被误杀）
            if (state.q && !state.serverSearch) {
                const kw = state.q.trim().toLowerCase();
                const hay = [r.name, r.owner, r.summary, r.rawDesc, r.language, r.license, r.category]
                    .concat(r.tags).join(' ').toLowerCase();
                if (kw && hay.indexOf(kw) < 0) return false;
            }
            return true;
        });
        const dir = state.order === 'desc' ? -1 : 1;
        list.sort((a, b) => {
            let cmp;
            if (state.sort === 'name') cmp = a.name.toLowerCase() < b.name.toLowerCase() ? -1 : (a.name.toLowerCase() > b.name.toLowerCase() ? 1 : 0);
            else if (state.sort === 'stars') cmp = a.stars - b.stars;
            else if (state.sort === 'pushed') cmp = a.pushedAt - b.pushedAt;
            else cmp = a.starredAt - b.starredAt;
            return cmp * dir;
        });
        return list;
    }

    function renderList() {
        if (!mounted || !root) return;
        const list = computeList();
        const pages = Math.max(1, Math.ceil(list.length / PAGE_SIZE));
        if (state.page > pages) state.page = pages;
        const start = (state.page - 1) * PAGE_SIZE;
        const pageItems = list.slice(start, start + PAGE_SIZE);

        // 工具条状态
        qa('[data-gs-act="scope"]').forEach((el) => {
            el.classList.toggle('on', el.getAttribute('data-scope') === state.scope);
        });
        const vg = q('[data-gs-act="view"][data-view="grid"]');
        const vl = q('[data-gs-act="view"][data-view="list"]');
        if (vg) vg.classList.toggle('on', state.view === 'grid');
        if (vl) vl.classList.toggle('on', state.view === 'list');
        const sortSel = q('#gs-sort');
        if (sortSel && sortSel.value !== state.sort) sortSel.value = state.sort;
        const orderBtn = q('#gs-order');
        if (orderBtn) orderBtn.textContent = state.order === 'desc' ? '↓' : '↑';
        const clearBtn = q('#gs-search-clear');
        if (clearBtn) clearBtn.style.display = state.q ? 'flex' : 'none';

        // 分类 chips（动态 + 计数）
        renderCategoryRow();

        // 已选筛选条
        renderActiveFilters();

        // 列表元信息
        const meta = q('#gs-list-meta');
        if (meta) {
            const analyzed = list.filter((r) => r.analyzed).length;
            meta.innerHTML = state.loading
                ? '<span class="gs-meta-loading">⟳ 正在加载…</span>'
                : '<span>共 <b>' + list.length + '</b> 个仓库</span>' +
                    '<span class="gs-sep-dot">·</span><span>已分析 ' + analyzed + '</span>' +
                    '<span class="gs-sep-dot">·</span><span>待整理 ' + list.filter((r) => r.status === 'pending').length + '</span>' +
                    (state.q ? '<span class="gs-sep-dot">·</span><span>检索「' + esc(state.q) + '」</span>' : '');
        }

        // 卡片区
        const box = q('#gs-cards');
        if (box) {
            box.className = 'gs-cards' + (state.view === 'list' ? ' gs-cards-list' : '');
            if (state.loading) {
                box.innerHTML = '<div class="gs-state-box">⟳ 正在加载星标仓库…</div>';
            } else if (state.error) {
                box.innerHTML = '<div class="gs-state-box gs-error">⚠ 加载失败：' + esc(state.error) +
                    '<div class="gs-state-actions"><button class="btn btn-sm json-btn" data-gs-act="refresh">重试</button></div></div>';
            } else if (!pageItems.length) {
                box.innerHTML = state.repos.length
                    ? '<div class="gs-state-box">没有匹配的仓库。' +
                        (state.q ? '试试清空搜索关键词，' : '') + '或放宽筛选条件。</div>'
                    : '<div class="gs-state-box">暂无星标仓库。<br>请到「⚙ 同步与设置」配置 Token 并点击「立即同步」。' +
                        '<div class="gs-state-actions"><button class="btn btn-primary btn-sm" data-gs-act="go-settings">前往设置</button></div></div>';
            } else {
                box.innerHTML = pageItems.map(cardHtml).join('');
            }
        }

        // 分页：每页 40 条；按钮沿用主程序 git diff 导航样式
        const pager = q('#gs-pager');
        if (pager) {
            pager.innerHTML =
                '<button class="git-diff-nav-btn" data-gs-act="page-prev"' + (state.page <= 1 ? ' disabled' : '') + '>上一页</button>' +
                '<span class="gs-pager-info">共 <b>' + list.length + '</b> 个 · 第 <b>' + state.page + '</b> / ' + pages + ' 页</span>' +
                '<button class="git-diff-nav-btn" data-gs-act="page-next"' + (state.page >= pages ? ' disabled' : '') + '>下一页</button>';
        }
    }

    function renderCategoryRow() {
        const box = q('#gs-cat-row');
        if (!box) return;
        const counts = categoryCounts();
        const cats = Object.keys(counts).sort((a, b) => counts[b] - counts[a] || a.localeCompare(b, 'zh-Hans-CN'));
        const total = Object.keys(counts).reduce((acc, k) => acc + counts[k], 0);
        const chip = (cat, label, count) =>
            '<button class="gs-cat-chip' + (state.category === cat ? ' on' : '') + '" data-gs-act="category" data-cat="' + esc(cat) + '">' +
                esc(label) + '<span class="gs-cat-n">' + count + '</span></button>';
        let html = '<span class="gs-quick-label">分类</span>' + chip('all', '全部', total);
        cats.forEach((c) => { html += chip(c, c, counts[c]); });
        if (!cats.length) html += '<span class="gs-cat-empty">（同步并分析后，这里会出现 AI 分类）</span>';
        box.innerHTML = html;
    }

    function activeFilterChips() {
        const f = state.filters;
        const chips = [];
        f.langs.forEach((v) => chips.push({ label: '语言:' + v, g: 'langs', v: v }));
        f.lics.forEach((v) => chips.push({ label: 'License:' + v, g: 'lics', v: v }));
        if (f.stars) chips.push({ label: 'Star ≥ ' + f.stars, g: 'stars', v: '' });
        if (f.time) chips.push({ label: '近 ' + f.time + ' 天加星', g: 'time', v: '' });
        return chips;
    }

    function renderActiveFilters() {
        const chips = activeFilterChips();
        const bar = q('#gs-active-bar');
        const cnt = q('#gs-filter-count');
        if (bar) {
            if (!chips.length) {
                bar.innerHTML = '';
                bar.classList.remove('show');
            } else {
                bar.innerHTML = '<span class="gs-active-label">已选筛选</span>' +
                    chips.map((c) => '<button class="gs-x-chip" data-gs-act="rm-filter" data-g="' + c.g + '" data-v="' + esc(c.v) + '">' +
                        esc(c.label) + ' <b>✕</b></button>').join('') +
                    '<button class="gs-x-clear" data-gs-act="reset-filters">清空全部</button>';
                bar.classList.add('show');
            }
        }
        if (cnt) cnt.textContent = chips.length ? String(chips.length) : '';
    }

    function cardHtml(r) {
        const badges = [];
        if (r.status === 'pending') badges.push('<span class="gs-badge gs-badge-pending">待整理</span>');
        if (r.status === 'failed') badges.push('<span class="gs-badge gs-badge-failed">分析失败</span>');
        if (r.analyzed) badges.push('<span class="gs-badge gs-badge-ok">已分析</span>');
        if (r.level === 'L3') badges.push('<span class="gs-badge gs-badge-l3">L3 深度</span>');
        const desc = r.status === 'pending'
            ? '<p class="gs-card-desc gs-muted">' + esc(r.rawDesc || '等待 AI 分析…') + '</p>'
            : '<p class="gs-card-desc">' + esc(r.summary || r.rawDesc || '（暂无摘要）') + '</p>';
        return '<article class="gs-card" data-gs-act="open-drawer" data-id="' + esc(r.id) + '" tabindex="0">' +
            '<div class="gs-card-head">' +
                '<div class="gs-avatar" style="background:' + avatarColor(r.owner) + '">' + esc((r.name[0] || '?').toUpperCase()) + '</div>' +
                '<div class="gs-card-id">' +
                    '<div class="gs-card-name" title="' + esc(r.fullName) + '">' + esc(r.name) + '</div>' +
                    '<div class="gs-card-owner">' + esc(r.owner) + '</div>' +
                '</div>' +
                '<span class="gs-card-cat">' + esc(r.category) + '</span>' +
            '</div>' +
            desc +
            '<div class="gs-card-bottom">' +
                (r.tags.length ? '<div class="gs-card-tags">' + r.tags.slice(0, 4).map((t) =>
                    '<span class="gs-tag gs-tag-sm" title="' + esc(t) + '">' + esc(t) + '</span>').join('') +
                    (r.tags.length > 4 ? '<span class="gs-tag-more" title="' + esc(r.tags.slice(4).join('、')) + '">…</span>' : '') +
                    '</div>' : '') +
                '<div class="gs-card-meta">' +
                    '<span><i class="gs-lang-dot" style="background:' + (LANG_COLORS[r.language] || '#999') + '"></i>' + esc(r.language) + '</span>' +
                    '<span>⭐ ' + esc(r.starsText) + '</span>' +
                    '<span>' + esc(r.license) + '</span>' +
                    '<span class="gs-card-pushed">' + esc(r.pushedText) + '</span>' +
                '</div>' +
                '<div class="gs-card-foot">' + badges.join('') +
                    '<span class="gs-card-link" style="margin-left: 2px;" data-gs-act="card-open" data-id="' + esc(r.id) + '" title="打开仓库">打开</span>' +
                    '<span class="gs-card-link" data-gs-act="card-copy" data-id="' + esc(r.id) + '" title="复制链接">复制</span>' +
                '</div>' +
            '</div>' +
        '</article>';
    }

    // ═══════════════════════════ 同步与设置 ═══════════════════════════

    function settingsShell() {
        return '<div id="gs-settings-body"></div>';
    }

    function renderSettings() {
        if (!mounted || !root) return;
        const box = q('#gs-settings-body');
        if (!box) return;
        if (state.settingsLoading) {
            box.innerHTML = '<div class="gs-state-box">⟳ 正在加载设置…</div>';
            return;
        }
        box.innerHTML = settingsBody();
    }

    function settingsBody() {
        const s = state.settings;
        const errLine = state.settingsError
            ? '<div class="gs-notice gs-notice-error">⚠ ' + esc(state.settingsError) + '</div>' : '';
        return errLine +
            sectionAccount() +
            sectionSync() +
            sectionKnowledge() +
            sectionEnrich();
    }

    function sectionHead(no, title, desc) {
        return '<div class="gs-sec-head"><span class="gs-sec-no">' + no + '</span>' +
            '<div><div class="gs-sec-title">' + esc(title) + '</div>' +
            '<div class="gs-sec-desc">' + esc(desc) + '</div></div></div>';
    }

    // ① 账号
    function sectionAccount() {
        const tokenRow = state.tokenEditing
            ? '<div class="gs-row gs-row-input">' +
                    '<input class="setting-text" id="gs-token-input" type="password" data-gs-input="token" autocomplete="off" placeholder="粘贴 GitHub Token（ghp_… 或 fine-grained，只需只读权限）" value="' + esc(state.tokenDraft) + '">' +
                    '<button class="btn btn-primary btn-sm" data-gs-act="save-token">保存到钥匙串</button>' +
                    '<button class="btn btn-sm" data-gs-act="cancel-token">取消</button>' +
                '</div>'
            : '';
        const ts = state.tokenStatus;          // keyring 状态（是否已设置 + 脱敏串）
        const conn = state.connStatus;         // 上次连接测试结果（本地持久化）
        let statusHtml;
        if (state.testing) {
            statusHtml = '<span class="gs-status gs-status-warn">正在测试连接…</span>';
        } else if (!ts) {
            statusHtml = '<span class="gs-status gs-status-muted">正在检测 Token…</span>';
        } else if (!ts.connected) {
            statusHtml = '<span class="gs-status gs-status-err">未设置 Token</span>' +
                '<span class="gs-muted"> · 点「设置 / 更换 Token」粘贴，或点「新建 Token」去 GitHub 创建</span>';
        } else if (conn && conn.ok) {
            statusHtml = '<span class="gs-status gs-status-ok">连接正常</span>' +
                '<span class="gs-muted"> · ' + esc(conn.login || 'GitHub') +
                (conn.remaining !== null && conn.remaining !== undefined
                    ? ' · 配额 ' + conn.remaining + '/' + conn.limit : '') +
                (conn.at ? ' · 上次测试 ' + esc(relTime(conn.at)) : '') + '</span>';
        } else if (conn && conn.ok === false) {
            statusHtml = '<span class="gs-status gs-status-err">连接失败</span>' +
                '<span class="gs-muted"> · ' + esc(conn.error || '未知错误') +
                (conn.at ? ' · 上次测试 ' + esc(relTime(conn.at)) : '') + '</span>';
        } else {
            statusHtml = '<span class="gs-status gs-status-warn">已设置 Token，尚未验证</span>' +
                '<span class="gs-muted"> · 点「测试连接」检查是否可用</span>';
        }
        const tokenLine = '<div class="gs-row"><span class="gs-row-k">Token</span>' +
            '<span class="gs-row-v">' + (ts && ts.connected
                ? '<code class="gs-token-mask">' + esc(ts.masked || '****') + '</code>' +
                    ' <span class="gs-muted"></span>'
                : '<span class="gs-muted">未设置</span>') + '</span></div>';
        return '<section class="gs-set-card">' +
            sectionHead('1', '账号与连接', 'Token 只存系统钥匙串；GitHub API 全部在桌面端完成，不经过前端。') +
            '<div class="gs-rows">' +
                '<div class="gs-row"><span class="gs-row-k">连接状态</span>' +
                    '<span class="gs-row-v">' + statusHtml + '</span>' +
                    '<span class="gs-row-actions">' +
                        '<button class="btn btn-warning btn-sm" data-gs-act="test-conn"' + (state.testing ? ' disabled' : '') + '>测试连接</button>' +
                        '<button class="btn btn-warning btn-sm" data-gs-act="edit-token">设置 / 更换 Token</button>' +
                        '<button class="btn btn-warning btn-sm" data-gs-act="new-token">新建 Token</button>' +
                        '<button class="btn btn-danger btn-sm" data-gs-act="disconnect">断开</button>' +
                    '</span>' +
                '</div>' +
                tokenLine +
                tokenRow +
            '</div>' +
        '</section>';
    }

    // ② 同步（仅手动）
    function sectionSync() {
        const res = state.syncResult || loadSyncResult();
        const lastAt = res && res.at ? res.at : state.lastSyncedAt;
        const resultPanel = res ? syncResultHtml(res) : '<div class="gs-empty-hint">本次会话还没有同步记录；点「立即同步」后这里会显示新增/更新/归档明细（上次同步时间见上）。</div>';
        const modeSelect = '<select class="setting-text" id="gs-sync-mode" data-gs-change="sync-mode">' +
            '<option value="full"' + (state.settings.syncMode === 'full' ? ' selected' : '') + '>全量（顺带检测 unstar 归档）</option>' +
            '<option value="incremental"' + (state.settings.syncMode === 'incremental' ? ' selected' : '') + '>增量（游标早停，更快）</option>' +
            '</select>';
        return '<section class="gs-set-card">' +
            sectionHead('2', '同步（仅手动）', '已移除自动同步：只有点击「立即同步」才会访问 GitHub；每次结果都会记录在下方。') +
            '<div class="gs-rows">' +
                '<div class="gs-row"><span class="gs-row-k">同步方式</span><span class="gs-row-v">' + modeSelect + '</span></div>' +
                '<div class="gs-row"><span class="gs-row-k">上次同步</span>' +
                    '<span class="gs-row-v">' + (lastAt ? esc(fmtDateTime(lastAt)) + ' <span class="gs-muted">(' + esc(relTime(lastAt)) + ')</span>' : '从未同步') + '</span>' +
                    '<span class="gs-row-actions">' +
                        '<button class="btn btn-primary btn-sm" data-gs-act="sync-now"' + (state.syncing ? ' disabled' : '') + '>' +
                            (state.syncing ? '⟳ 同步中…' : '⟳ 立即同步') + '</button>' +
                    '</span>' +
                '</div>' +
                '<div class="gs-row gs-row-col"><span class="gs-row-k">同步结果</span>' +
                    '<div class="gs-row-v gs-w-full">' + resultPanel + '</div></div>' +
                '<div class="gs-row"><span class="gs-row-k">unstar 处理</span>' +
                    '<span class="gs-row-v gs-muted">取消 star 的仓库会被软删归档（不删数据，列表默认不展示，Agent 检索同样跳过）。</span></div>' +
            '</div>' +
        '</section>';
    }

    function syncResultHtml(res) {
        const cells = [];
        const push = (label, value, tone) =>
            cells.push('<div class="gs-sync-cell' + (tone ? ' ' + tone : '') + '"><span class="gs-sync-k">' + label + '</span><span class="gs-sync-v">' + value + '</span></div>');
        if (res.notModified) {
            push('结果', '无变化（ETag 命中）', 'ok');
        } else {
            push('新增', res.inserted, 'ok');
            push('更新', res.updated, '');
            push('未变', res.unchanged, 'muted');
            push('归档', res.archived, res.archived ? 'warn' : 'muted');
            push('拉取', res.fetched, 'muted');
            push('页数', res.pages, 'muted');
        }
        if (res.durationMs) push('耗时', fmtDuration(res.durationMs), 'muted');
        if (res.rateRemaining !== null && res.rateRemaining !== undefined) push('配额', res.rateRemaining + '/' + res.rateLimit, 'muted');
        return '<div class="gs-sync-result">' + cells.join('') + '</div>';
    }

    // ③ 知识化分级
    function sectionKnowledge() {
        const s = state.settings;
        const st = state.stats;
        const l3Count = state.repos.filter((r) => r.level === 'L3').length;
        const levelRow = (code, title, on, desc, cost, toggleId) =>
            '<div class="gs-level-row' + (on ? ' on' : '') + '">' +
                '<div class="gs-level-head"><span class="gs-level-code">' + code + '</span>' +
                    '<span class="gs-level-title">' + esc(title) + '</span>' +
                    (toggleId
                        ? '<label class="gs-switch"><input type="checkbox" data-gs-check="' + toggleId + '"' + (on ? ' checked' : '') + '><span></span></label>'
                        : '<span class="gs-level-fixed">恒开</span>') +
                '</div>' +
                '<div class="gs-level-desc">' + esc(desc) + '</div>' +
                '<div class="gs-level-cost">' + esc(cost) + '</div>' +
            '</div>';
        return '<section class="gs-set-card">' +
            sectionHead('3', '知识化分级（L1 / L2 / L3）', '等级越高，Agent 能检索到的内容越深，代价也越高。默认只开 L1+L2；L3 按仓库手动触发。') +
            '<div class="gs-levels">' +
                levelRow('L1', '元数据摘要', true, '同步即得：名称、语言、Star、License、描述。', '零额外成本', null) +
                levelRow('L2', 'README 分析', s.levelL2, '抓取 README + AI 摘要 / 分类 / 标签 + 一条摘要向量（Agent 可按主题检索）。', '每仓库 1 次抓取 + 1 次 LLM + 1 次 embedding', 'level-l2') +
                levelRow('L3', '深度文档', s.levelL3, '把 README 全文分块入库（可检索 README 内部段落）；docs/CHANGELOG/Release Notes 抓取为后续版本扩展。', '每仓库数十个知识块 embedding，建议只对常用仓库执行', 'level-l3') +
            '</div>' +
            '<div class="gs-level-stats">' +
                '<span>L3 深度 <b>' + l3Count + '</b></span>' +
                '<span>已分析（L2）<b>' + num(st.ready) + '</b></span>' +
                '<span>待整理 <b>' + num(st.pending) + '</b></span>' +
                '<span>失败 <b>' + num(st.failed) + '</b></span>' +
            '</div>' +
            '<div class="gs-hint">提示：L3 入口在仓库详情抽屉里（点卡片 →「深度知识化（L3）」）。</div>' +
        '</section>';
    }

    // ④ AI 富化
    function sectionEnrich() {
        return '<section class="gs-set-card">' +
            sectionHead('4', 'AI 分析与富化', '分析任务在后台串行执行；完成后列表自动可检索。') +
            '<div class="gs-rows">' +
                '<div class="gs-row"><span class="gs-row-k">同步后自动分析</span>' +
                    '<span class="gs-row-v">' + (state.settings.enrichOnSync ? '开启：同步完成即启动分析队列' : '关闭：只在手动点击「开始分析」时执行') + '</span>' +
                    '<label class="gs-switch"><input type="checkbox" data-gs-check="enrich-on-sync"' + (state.settings.enrichOnSync ? ' checked' : '') + '><span></span></label>' +
                '</div>' +
                '<div class="gs-row"><span class="gs-row-k">待处理队列</span>' +
                    '<span class="gs-row-v">' + num(state.stats.pending) + ' 个仓库等待分析</span>' +
                    '<span class="gs-row-actions">' +
                        '<button class="btn btn-primary btn-sm" data-gs-act="start-enrich"' + (state.pendingEnriching ? ' disabled' : '') + '>' +
                            (state.pendingEnriching ? '已提交…' : '开始分析') + '</button>' +
                    '</span>' +
                '</div>' +
            '</div>' +
        '</section>';
    }

    // ═══════════════════════════ 交互 ═══════════════════════════

    function findRepo(id) {
        if (id === null || id === undefined) return null;
        const key = String(id);
        for (let i = 0; i < state.repos.length; i++) {
            if (String(state.repos[i].id) === key) return state.repos[i];
        }
        return null;
    }

    function switchTab(tab) {
        if (state.tab === tab) return;
        state.tab = tab === 'settings' ? 'settings' : 'repos';
        render();
        if (state.tab === 'settings') loadSettings();
    }

    /** 供 Dashboard 快捷面板直达设置 tab（未挂载时由调用方先打开页面）。 */
    function openSettings() {
        if (!mounted) return false;
        if (state.tab !== 'settings') {
            state.tab = 'settings';
            render();
            loadSettings();
        }
        return true;
    }

    function setScope(scope) {
        state.scope = ['pending', 'ready', 'failed'].indexOf(scope) >= 0 ? scope : 'all';
        state.page = 1;
        renderList();
    }

    function setCategory(cat) {
        state.category = cat || 'all';
        state.page = 1;
        renderList();
    }

    function setView(view) {
        state.view = view === 'list' ? 'list' : 'grid';
        renderList();
    }

    function toggleOrder() {
        state.order = state.order === 'desc' ? 'asc' : 'desc';
        renderList();
    }

    function removeFilter(g, v) {
        const f = state.filters;
        if (g === 'langs' || g === 'lics') f[g] = f[g].filter((x) => x !== v);
        else if (g === 'stars' || g === 'time') f[g] = '';
        state.page = 1;
        renderList();
    }

    function resetFilters() {
        state.filters = { langs: [], lics: [], stars: '', time: '' };
        state.category = 'all';
        state.page = 1;
        renderList();
    }

    // ── 搜索 ──

    function onSearchInput(value) {
        state.q = value;
        const clearBtn = q('#gs-search-clear');
        if (clearBtn) clearBtn.style.display = value ? 'flex' : 'none';
        state.page = 1;
        if (state.q.trim()) {
            // 先本地过滤，避免每次按键都打后端
            state.serverSearch = false;
            renderList();
            if (searchTimer) clearTimeout(searchTimer);
            searchTimer = setTimeout(() => { loadRepos(); }, SEARCH_DEBOUNCE);
        } else {
            if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
            loadRepos();
        }
    }

    function clearSearch() {
        state.q = '';
        state.serverSearch = false;
        if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
        const input = q('#gs-q');
        if (input) input.value = '';
        loadRepos();
    }

    // ── 筛选面板 ──

    function toggleFilters(event) {
        const panel = q('#gs-filter-panel');
        if (!panel) return;
        if (panel.classList.contains('show')) { closeFilters(); return; }
        fillFilterPanel();
        // 锚定到「筛选」按钮；clamp 到视口内（旧版用 event.currentTarget=root，
        // 定位到整页底部导致面板跑到屏幕外 → 看起来「点击无反应」）
        const btn = event && event.target && event.target.closest
            ? event.target.closest('[data-gs-act="toggle-filters"]') : null;
        const rect = btn && btn.getBoundingClientRect ? btn.getBoundingClientRect() : null;
        panel.classList.add('show');
        if (rect) {
            const pw = panel.offsetWidth || 340;
            const ph = panel.offsetHeight || 420;
            let left = rect.left;
            let top = rect.bottom + 8;
            if (left + pw > window.innerWidth - 12) left = Math.max(12, window.innerWidth - pw - 12);
            if (top + ph > window.innerHeight - 12) top = Math.max(12, rect.top - ph - 8);
            panel.style.left = left + 'px';
            panel.style.top = top + 'px';
            // 二次校正：面板内容/字体布局稳定后按真实尺寸再钳制一次，
            // 避免矮窗口或内容变高时面板底部溢出视口。
            const clampOnce = () => {
                if (!panel.classList.contains('show')) return;
                const r2 = panel.getBoundingClientRect();
                if (!r2.height) return;
                if (r2.bottom > window.innerHeight - 8) {
                    panel.style.top = Math.max(8, window.innerHeight - r2.height - 8) + 'px';
                }
                if (r2.right > window.innerWidth - 8) {
                    panel.style.left = Math.max(8, window.innerWidth - r2.width - 8) + 'px';
                }
            };
            if (typeof requestAnimationFrame === 'function') requestAnimationFrame(clampOnce);
            setTimeout(clampOnce, 60);   // rAF 之外的兜底（字体/布局稳定后）
        } else {
            panel.style.left = '24px';
            panel.style.top = '90px';
        }
    }

    function closeFilters() {
        const panel = q('#gs-filter-panel');
        if (panel) panel.classList.remove('show');
        state.filterOpen = false;
    }

    function fillFilterPanel() {
        const f = state.filters;
        const uniq = (arr) => Array.from(new Set(arr.filter(Boolean))).sort();
        const langBox = q('#gs-fp-langs');
        if (langBox) {
            const langs = uniq(scopedRepos().map((r) => r.language).filter((l) => l && l !== '—'));
            langBox.innerHTML = langs.length
                ? langs.map((l) => '<label class="gs-check"><input type="checkbox" data-g="langs" value="' + esc(l) + '"' +
                    (f.langs.indexOf(l) >= 0 ? ' checked' : '') + '><span>' + esc(l) + '</span></label>').join('')
                : '<span class="gs-empty-hint">暂无可选语言</span>';
        }
        const licBox = q('#gs-fp-lics');
        if (licBox) {
            const lics = uniq(scopedRepos().map((r) => r.license).filter((l) => l && l !== '—'));
            licBox.innerHTML = lics.length
                ? lics.map((l) => '<label class="gs-check"><input type="checkbox" data-g="lics" value="' + esc(l) + '"' +
                    (f.lics.indexOf(l) >= 0 ? ' checked' : '') + '><span>' + esc(l) + '</span></label>').join('')
                : '<span class="gs-empty-hint">暂无可选 License</span>';
        }
        const starsSel = q('#gs-fp-stars');
        if (starsSel) starsSel.value = f.stars;
        const timeSel = q('#gs-fp-time');
        if (timeSel) timeSel.value = f.time;
    }

    function applyFilters() {
        const f = state.filters;
        f.langs = qa('#gs-fp-langs input:checked').map((i) => i.value);
        f.lics = qa('#gs-fp-lics input:checked').map((i) => i.value);
        const starsSel = q('#gs-fp-stars');
        f.stars = starsSel ? starsSel.value : '';
        const timeSel = q('#gs-fp-time');
        f.time = timeSel ? timeSel.value : '';
        state.page = 1;
        closeFilters();
        renderList();
        notify('筛选已应用');
    }

    // ── 设置动作 ──

    function patchSettings(patch) {
        const res = safe(call('saveSettings', patch));
        return res.then((r) => {
            if (!r.ok) { notify('保存设置失败：' + errText(r.err), 'error'); return false; }
            state.settings = normalizeSettings(r.data || {});
            renderSettings();
            return true;
        });
    }

    async function setSyncMode(mode) {
        const ok = await patchSettings({ sync_mode: mode === 'incremental' ? 'incremental' : 'full' });
        if (ok) notify('同步方式已保存');
    }

    async function setLevel(key, value) {
        const map = { 'level-l2': 'level_l2', 'level-l3': 'level_l3' };
        const patch = {};
        patch[map[key] || key] = !!value;
        const ok = await patchSettings(patch);
        if (ok) notify('设置已保存', 'success');
    }

    async function setEnrichOnSync(value) {
        const ok = await patchSettings({ enrich_on_sync: !!value });
        if (ok) notify('设置已保存', 'success');
    }

    async function editToken() {
        state.tokenEditing = true;
        renderSettings();
        const input = q('#gs-token-input');
        if (input && input.focus) input.focus();
    }

    async function saveToken() {
        const token = state.tokenDraft.trim();
        if (!token) { notify('请粘贴 GitHub Token', 'warning'); return; }
        const res = await safe(call('setToken', token));
        if (!res.ok) { notify('保存 Token 失败：' + errText(res.err), 'error'); return; }
        state.tokenEditing = false;
        state.tokenDraft = '';
        // 后端回传 { connected, masked }：立即回显脱敏 Token，无需等下一次进入设置页
        const st = res.data || {};
        state.tokenStatus = {
            connected: bool(pick(st, ['connected'])),
            masked: str(pick(st, ['masked'])),
        };
        clearConnStatus();
        notify('Token 已保存到系统钥匙串');
        await testConnection();
    }

    async function disconnect() {
        const res = await safe(call('setToken', null));
        if (!res.ok) { notify('断开失败：' + errText(res.err), 'error'); return; }
        state.testInfo = null;
        state.tokenStatus = { connected: false, masked: '' };
        clearConnStatus();
        notify('已断开连接，钥匙串凭据已清除');
        renderSettings();
    }

    async function testConnection() {
        state.testing = true;
        renderSettings();
        const res = await safe(call('testConnection'));
        if (!mounted) return;
        state.testing = false;
        if (!res.ok) {
            state.testInfo = null;
            // 持久化失败状态：下次进入设置页仍能看到「连接失败 + 原因」，而不是「未测试」
            persistConnStatus({ ok: false, error: errText(res.err), at: Date.now() });
            notify('连接测试失败：' + errText(res.err), 'error');
        } else {
            const info = normalizeTest(res.data);
            state.testInfo = info;
            persistConnStatus({
                ok: true,
                login: info.login || '',
                remaining: info.remaining,
                limit: info.limit,
                at: Date.now(),
            });
            notify('连接成功：' + (info.login || 'GitHub'), 'success');
        }
        renderSettings();
    }

    async function syncNow() {
        if (state.syncing) return;
        state.syncing = true;
        renderSettings();
        const started = Date.now();
        const res = await safe(call('sync', { force: state.settings.syncMode === 'full' }));
        const outcome = res.ok ? normalizeSync(res.data) : null;
        if (res.ok) {
            recordGithubSyncOperation(githubSyncOutcomeAction(outcome));
            notify(
                outcome.notModified
                    ? 'GitHub Star 同步完成：星标无变化'
                    : ('GitHub Star 同步完成：新增 ' + outcome.inserted + ' · 更新 ' + outcome.updated + ' · 归档 ' + outcome.archived),
                'success'
            );
        } else {
            recordGithubSyncOperation('同步失败 · ' + errText(res.err));
            notify('GitHub Star 同步失败：' + errText(res.err), 'error');
        }
        state.syncing = false;
        if (!mounted) return;
        if (res.ok) {
            persistSyncResult(outcome, Date.now() - started);
            state.lastSyncedAt = outcome.lastSyncedAt || Date.now();
        }
        renderHero();
        renderSettings();
        await loadRepos();
        await loadSettings();
    }

    async function startEnrich() {
        if (state.pendingEnriching) return;
        state.pendingEnriching = true;
        renderSettings();
        const res = await safe(call('enrichStart', {}));
        state.pendingEnriching = false;
        if (!res.ok) notify('启动分析失败：' + errText(res.err), 'error');
        else {
            notify('已启动 AI 分析队列，稍后自动刷新进度', 'success');
            // 后台富化异步执行：延迟刷新一次让「待整理」计数动起来
            setTimeout(() => {
                if (!mounted) return;
                loadSettings();
                loadRepos();
            }, 4000);
        }
        renderSettings();
    }

    // ── 抽屉动作 ──

    function openDrawer(id) {
        state.drawerId = id;
        state.deepConfirm = false;
        renderDrawer();
    }

    function closeDrawer() {
        state.drawerId = null;
        state.deepConfirm = false;
        renderDrawer();
    }

    /** 通过主程序的 openUrlInBrowser 打开外部链接（Tauri 下是系统浏览器；
     *  浏览器预览环境该函数为 window.open）。直接 window.open/超链接在
     *  Tauri WebView 内会被拦截，表现为「点击无反应」。 */
    function openExternal(url) {
        if (!url) return;
        // 1) 优先使用主程序已有的 openUrlInBrowser（Tauri 下委托 __tauriOpenUrl；
        //    浏览器预览环境为 window.open）
        try {
            if (typeof openUrlInBrowser === 'function') { openUrlInBrowser(url); return; }
        } catch (e) { /* 继续尝试 */ }
        // 2) 直接调用 Tauri 适配层（避免个别打包/作用域下拿不到上面的绑定）
        try {
            if (typeof window.__tauriOpenUrl === 'function') { window.__tauriOpenUrl(url); return; }
        } catch (e) { /* 继续尝试 */ }
        // 3) 最后回落到浏览器原生
        try { window.open(url, '_blank'); } catch (e) { notify('无法打开链接：' + url, 'error'); }
    }

    function openRepo(id) {
        const r = findRepo(id);
        if (!r) return;
        openExternal(r.url);
    }

    function copyLink(id) {
        const r = findRepo(id);
        if (!r) return;
        const done = () => notify('已复制仓库链接');
        try {
            if (navigator.clipboard && navigator.clipboard.writeText) {
                navigator.clipboard.writeText(r.url).then(done, () => notify('复制失败：' + r.url, 'error'));
                return;
            }
        } catch (e) { /* 回落提示 */ }
        notify('仓库链接：' + r.url);
    }

    async function reanalyze(id) {
        if (state.enrichBusy[id]) return;
        state.enrichBusy[id] = true;
        renderDrawer();
        const before = findRepo(id);
        const beforeSummary = before ? before.summary : '';
        const beforeStatus = before ? before.status : '';
        const res = await safe(call('enrichStart', { ids: [id] }));
        if (!res.ok) {
            state.enrichBusy[id] = false;
            renderDrawer();
            notify('加入分析队列失败：' + errText(res.err), 'error');
            return;
        }
        notify('已加入分析队列（L2），完成后自动更新', 'success');
        // 后台富化是异步的（抓 README + LLM 摘要，常见 3~20s），固定 4s 单次刷新经常
        // 赶不上：用户看到仍是旧摘要，只能去点主页面「刷新」。改为**轮询直到摘要变化**，
        // 最多 ~15s；仍未变化时提示"稍后点刷新"，不再假装已完成。
        await pollEnriched(id, beforeSummary, beforeStatus);
    }

    /// 轮询富化结果：摘要变化、或"进入 pending 后重新落定（ready/failed）"即视为完成。
    ///
    /// 为什么不能只看"状态变了"：`enrichStart({ids})` 会先把这些条目重置为 `pending`，
    /// 那是"开始"信号不是"完成"信号，第一轮就会误判成已完成、把 pending 当结果显示。
    /// 另外轮询期间**不重渲染抽屉**——每 3s 重建 DOM 会打断用户正在编辑的分类输入框。
    async function pollEnriched(id, beforeSummary, beforeStatus) {
        const MAX_TICKS = 5;
        const INTERVAL = 3000;
        let sawPending = false;
        for (let tick = 1; tick <= MAX_TICKS; tick++) {
            await sleep(INTERVAL);
            if (!mounted) {
                state.enrichBusy[id] = false;
                return;
            }
            const repo = await refreshRepo(id);
            if (!repo) continue;
            if (repo.status === 'pending') {
                sawPending = true;   // 已入队/进行中：继续等，别当成结果
                continue;
            }
            const settled = repo.status === 'ready' || repo.status === 'failed';
            const changed = repo.summary !== beforeSummary
                || (settled && (sawPending || repo.status !== beforeStatus));
            if (changed) {
                state.enrichBusy[id] = false;
                renderDrawer();
                renderList();
                if (repo.summary !== beforeSummary) notify('AI 摘要已更新', 'success');
                else if (repo.status === 'failed') notify('分析失败：' + (repo.lastError || '详见日志'), 'error');
                return;
            }
        }
        state.enrichBusy[id] = false;
        renderDrawer();
        notify('分析仍在后台进行，稍后点「刷新」查看结果', 'info');
    }

    function sleep(ms) {
        return new Promise((resolve) => setTimeout(resolve, ms));
    }

    async function runDeepIngest(id) {
        if (state.deepBusy[id]) return;
        state.deepConfirm = false;
        state.deepBusy[id] = true;
        renderDrawer();
        const res = await safe(call('deepIngest', [id]));
        state.deepBusy[id] = false;
        if (!res.ok) {
            renderDrawer();
            notify('深度知识化失败：' + errText(res.err), 'error');
            return;
        }
        const d = res.data || {};
        if (num(d.done) > 0) {
            notify('深度知识化完成：' + d.chunks + ' 个知识块已入库（L3）', 'success');
            await refreshRepo(id);
            renderDrawer();
            renderList();
            await refreshStats();
        } else {
            const reason = (d.skipped && d.skipped[0]) || (d.failed && d.failed[0]) || '没有可入库的内容';
            renderDrawer();
            notify('未完成：' + reason, 'warning');
        }
    }

    async function saveCategory(id, category) {
        if (!category) return;
        const r = findRepo(id);
        if (!r || r.category === category) return;
        const res = await safe(call('updateMeta', id, { category: category }));
        if (!res.ok) { notify('保存分类失败：' + errText(res.err), 'error'); return; }
        const updated = normalizeRepo(res.data);
        if (updated) {
            const idx = state.repos.findIndex((x) => String(x.id) === String(id));
            if (idx >= 0) state.repos[idx] = updated;
        } else if (r) {
            r.category = category;
        }
        renderDrawer();
        renderList();
        notify('分类已更新：' + category, 'success');
    }

    async function persistTags(id, tags) {
        const res = await safe(call('updateMeta', id, { tags: tags }));
        if (!res.ok) { notify('保存标签失败：' + errText(res.err), 'error'); return false; }
        const updated = normalizeRepo(res.data);
        if (updated) {
            const idx = state.repos.findIndex((x) => String(x.id) === String(id));
            if (idx >= 0) state.repos[idx] = updated;
        }
        renderDrawer();
        renderList();
        return true;
    }

    async function addTag(id) {
        const r = findRepo(id);
        if (!r) return;
        const submit = async (val) => {
            const tags = parseTags(val);
            if (!tags.length) return;
            const next = r.tags.slice();
            tags.forEach((t) => { if (next.indexOf(t) < 0) next.push(t); });
            if (await persistTags(id, next)) notify('标签已保存');
        };
        // 使用主程序统一的输入模态框（showInputModal），与系统风格一致
        if (typeof window.showInputModal === 'function') {
            window.showInputModal('添加标签（逗号分隔可一次多个）', '', submit);
            return;
        }
        let val = null;
        try { val = window.prompt('添加标签（逗号分隔可一次多个）：'); } catch (e) { val = null; }
        if (val !== null) submit(val);
    }

    async function removeTag(id, tag) {
        const r = findRepo(id);
        if (!r) return;
        const next = r.tags.filter((t) => t !== tag);
        if (await persistTags(id, next)) notify('标签已移除');
    }

    // ═══════════════════════════ 事件 ═══════════════════════════

    function onClick(event) {
        const tab = event.target.closest('[data-gs-tab]');
        if (tab && root.contains(tab)) { switchTab(tab.getAttribute('data-gs-tab')); return; }

        const action = event.target.closest('[data-gs-act]');
        if (!action || !root.contains(action)) return;
        const act = action.getAttribute('data-gs-act');
        const id = action.getAttribute('data-id');
        switch (act) {
            case 'refresh': refresh(); break;   // 统一走 refresh()：列表 + 统计 + 已开抽屉
            case 'go-settings': switchTab('settings'); break;
            case 'toggle-filters': event.stopPropagation(); toggleFilters(event); break;
            case 'apply-filters': applyFilters(); break;
            case 'reset-filters': resetFilters(); closeFilters(); break;
            case 'rm-filter': removeFilter(action.getAttribute('data-g'), action.getAttribute('data-v')); break;
            case 'scope': setScope(action.getAttribute('data-scope')); break;
            case 'category': setCategory(action.getAttribute('data-cat')); break;
            case 'order': toggleOrder(); break;
            case 'view': setView(action.getAttribute('data-view')); break;
            case 'clear-search': clearSearch(); break;
            case 'page-prev': if (state.page > 1) { state.page -= 1; renderList(); } break;
            case 'page-next': state.page += 1; renderList(); break;
            // 卡片
            case 'open-drawer': openDrawer(id); break;
            case 'card-open': event.stopPropagation(); openRepo(id); break;
            case 'card-copy': event.stopPropagation(); copyLink(id); break;
            // 抽屉
            case 'drawer-close': closeDrawer(); break;
            case 'open-link': openRepo(id); break;
            case 'copy-link': copyLink(id); break;
            case 'reanalyze': reanalyze(id); break;
            case 'deep-prepare': state.deepConfirm = true; renderDrawer(); break;
            case 'deep-cancel': state.deepConfirm = false; renderDrawer(); break;
            case 'deep-run': runDeepIngest(id); break;
            case 'tag-add': addTag(id); break;
            case 'tag-remove': removeTag(id, action.getAttribute('data-v')); break;
            // 设置
            case 'edit-token': editToken(); break;
            case 'new-token': openExternal('https://github.com/settings/tokens'); break;
            case 'cancel-token': state.tokenEditing = false; state.tokenDraft = ''; renderSettings(); break;
            case 'save-token': saveToken(); break;
            case 'disconnect': disconnect(); break;
            case 'test-conn': testConnection(); break;
            case 'sync-now': syncNow(); break;
            case 'start-enrich': startEnrich(); break;
            default: break;
        }
    }

    function onInput(event) {
        const target = event.target;
        if (!root.contains(target)) return;
        const kind = target.getAttribute && target.getAttribute('data-gs-input');
        if (kind === 'q') { onSearchInput(target.value); return; }
        if (kind === 'token') { state.tokenDraft = target.value; return; }
    }

    function onChange(event) {
        const target = event.target;
        if (!root.contains(target)) return;
        const check = target.getAttribute && target.getAttribute('data-gs-check');
        if (check) {
            if (check === 'level-l2') { setLevel('level-l2', target.checked); return; }
            if (check === 'level-l3') { setLevel('level-l3', target.checked); return; }
            if (check === 'enrich-on-sync') { setEnrichOnSync(target.checked); return; }
        }
        const change = target.getAttribute && target.getAttribute('data-gs-change');
        if (change === 'sort') {
            state.sort = target.value || 'starred';
            state.page = 1;
            renderList();
            return;
        }
        if (change === 'sync-mode') { setSyncMode(target.value); return; }
        if (change === 'drawer-cat') {
            const id = state.drawerId;
            if (id !== null && id !== undefined) saveCategory(id, target.value);
            return;
        }
    }

    function onKeyDown(event) {
        if (!mounted) return;
        if (event.key === 'Escape') {
            closeDrawer();
            closeFilters();
            return;
        }
        const target = event.target;
        if (target && target.id === 'gs-q' && event.key === 'Enter') {
            event.preventDefault();
            if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
            loadRepos();
            return;
        }
        // 卡片支持键盘打开（Enter / Space）
        if (event.key === 'Enter' || event.key === ' ') {
            const card = target && target.closest ? target.closest('.gs-card[data-gs-act="open-drawer"]') : null;
            if (card && root.contains(card)) {
                event.preventDefault();
                openDrawer(card.getAttribute('data-id'));
            }
        }
    }

    function onDocClick(event) {
        const panel = q('#gs-filter-panel');
        if (!panel || !panel.classList.contains('show')) return;
        if (panel.contains(event.target)) return;
        if (event.target.closest && event.target.closest('[data-gs-act="toggle-filters"]')) return;
        closeFilters();
    }

    // ═══════════════════════════ 生命周期 ═══════════════════════════

    /// 主动刷新（主页面「刷新」按钮 / 外部触发调用）。
    ///
    /// 为什么必须有：`mount()` 在「已挂载且容器相同」时是幂等的（早退，不重拉数据），
    /// 而主页面刷新只重扫文件树、不会重拉本模块数据。于是「重新分析后点刷新」
    /// 列表仍是旧摘要，必须切到 Dashboard 再进来（走 unmount→mount）才看到新内容。
    /// 这里显式重拉列表 + 统计，并同步刷新已打开的抽屉。
    async function refresh() {
        if (!mounted) return false;
        await loadRepos();
        if (!mounted) return false;
        if (state.tab === 'settings') {
            // 设置页：重拉同步/Token/统计状态（用户未保存的表单编辑会被覆盖，
            // 与「刷新」语义一致——想保留编辑就先别刷新）
            await loadSettings();
        } else {
            // 列表页：只重拉统计，不必触碰设置页表单
            await refreshStats();
        }
        if (!mounted) return false;
        // 抽屉若打开：当前仓库的摘要/状态可能已变，重新取一次并重渲染
        if (state.drawerId) {
            await refreshRepo(state.drawerId);
            renderDrawer();
        }
        renderList();
        renderHero();
        return true;
    }

    function mount(container, opts) {
        if (!container) return;
        if (mounted && root === container) return;
        unmount();
        root = container;
        mounted = true;
        state.rootPath = (opts && opts.rootPath) || '';
        state.tab = 'repos';
        state.page = 1;
        state.drawerId = null;
        state.deepConfirm = false;
        state.syncResult = loadSyncResult();
        state.connStatus = loadConnStatus();
        state.tokenStatus = null;
        const a0 = adapter();
        if (a0 && typeof a0.configure === 'function') a0.configure({ dirPath: state.rootPath });
        root.classList.add('gs-view');
        // 必须是 flex 列布局：主页面固定、卡片列表内部滚动（内联样式优先级高于 CSS）
        root.style.display = 'flex';
        root.style.flexDirection = 'column';
        root.style.height = '100%';
        root.style.overflow = 'hidden';
        root.addEventListener('click', onClick);
        root.addEventListener('input', onInput);
        root.addEventListener('change', onChange);
        root.addEventListener('keydown', onKeyDown);
        document.addEventListener('click', onDocClick);
        render();
        loadRepos();
        loadSettings();
    }

    function unmount() {
        mounted = false;
        if (searchTimer) { clearTimeout(searchTimer); searchTimer = null; }
        // 切库时清空运行时状态，避免下次 mount 时残留上一库的列表/设置
        state.repos = [];
        state.settings = null;
        state.stats = {};
        state.settingsError = '';
        state.rootPath = '';
        if (root) {
            root.removeEventListener('click', onClick);
            root.removeEventListener('input', onInput);
            root.removeEventListener('change', onChange);
            root.removeEventListener('keydown', onKeyDown);
            root.classList.remove('gs-view');
            root.innerHTML = '';
        }
        document.removeEventListener('click', onDocClick);
        root = null;
    }

    window.githubStarsApp = {
        version: VERSION,
        mount: mount,
        unmount: unmount,
        destroy: unmount,
        refresh: refresh,
        openSettings: openSettings,
        isMounted: function () { return mounted; },
    };
})();
