/**
 * Dashboard 左卡片快捷面板。
 *
 * 数据流（D1）：一次 dashboard_quick_overview IPC 拿全部数据；
 * 全局搜索最近记录来自当前库 localStorage（D2），由本模块合并展示。
 *
 * 生命周期：
 * - renderDashboardLight() → render()
 * - cleanupDashboardData() → destroy()
 */
(function () {
    'use strict';

    if (window.DashboardQuickPanel) return;

    const VERSION = '1.0.0';
    const POLL_INTERVAL_MS = 4000;
    const REFRESH_DEBOUNCE_MS = 200;

    const invokeTauri =
        (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) ||
        (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
        null;
    const hasBackend = typeof invokeTauri === 'function';
    const hasTauriEvents = !!(window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === 'function');

    function recordQuickPanelOperation(typeKey, name, action) {
        try {
            if (typeof recordNonFileOperation === 'function' &&
                typeof OPERATION_TYPES !== 'undefined' && OPERATION_TYPES[typeKey]) {
                recordNonFileOperation(OPERATION_TYPES[typeKey], name, action);
            }
        } catch (e) { /* 操作记录失败不影响快捷面板 */ }
    }

    function githubSyncResultAction(result) {
        if (result && result.not_modified) return '同步成功 · 无变化';
        const inserted = Number(result && result.inserted) || 0;
        const updated = Number(result && result.updated) || 0;
        const archived = Number(result && result.archived) || 0;
        return `同步成功 · 新增 ${inserted} / 更新 ${updated} / 归档 ${archived}`;
    }

    function githubSyncNotification(result) {
        if (result && result.not_modified) return 'GitHub Star 同步完成：星标无变化';
        const inserted = Number(result && result.inserted) || 0;
        const updated = Number(result && result.updated) || 0;
        const archived = Number(result && result.archived) || 0;
        return `GitHub Star 同步完成：新增 ${inserted} · 更新 ${updated} · 归档 ${archived}`;
    }

    // ─── 常量 / 图标 ───

    const CREATION_META = {
        chart: { label: '图表', tone: '#2563eb', bg: '#e8f1ff' },
        whiteboard: { label: '白板', tone: '#7c5cff', bg: '#f0edff' },
        canvas: { label: '画板', tone: '#d9487a', bg: '#ffe9f1' },
        mindmap: { label: '思维导图', tone: '#0f9d8f', bg: '#e3f7f4' },
        outline: { label: '大纲', tone: '#c47a0a', bg: '#fff3df' },
        kanban: { label: '笔记看板', tone: '#1a7f37', bg: '#e7f6ec' },
    };

    const RECORD_META = {
        git: { tone: '#57606a', bg: '#f0f2f5', icon: 'git' },
        search: { tone: '#2563eb', bg: '#e8f1ff', icon: 'search' },
        email: { tone: '#d9487a', bg: '#ffe9f1', icon: 'email' },
        agent: { tone: '#7c5cfc', bg: '#f0edff', icon: 'agent' },
        chat: { tone: '#0f9d8f', bg: '#e3f7f4', icon: 'chat' },
    };

    const SVG_OPEN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">';
    const SVG_OPEN_FILL = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">';

    const ICONS = {
        bolt: SVG_OPEN + '<path d="M13 2 3 14h7l-1 8 10-12h-7l1-8Z" /></svg>',
        grid: SVG_OPEN + '<rect x="3" y="3" width="7" height="7" rx="1" /><rect x="14" y="3" width="7" height="7" rx="1" /><rect x="14" y="14" width="7" height="7" rx="1" /><rect x="3" y="14" width="7" height="7" rx="1" /></svg>',
        clock: SVG_OPEN + '<circle cx="12" cy="12" r="9" /><path d="M12 7v5l3 2" /></svg>',
        vpn: SVG_OPEN + '<path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10Z" /><path d="m9 12 2 2 4-4" /></svg>',
        index: SVG_OPEN + '<ellipse cx="12" cy="5" rx="9" ry="3" /><path d="M3 5v14c0 1.66 4.03 3 9 3s9-1.34 9-3V5" /><path d="M3 12c0 1.66 4.03 3 9 3s9-1.34 9-3" /></svg>',
        sync: SVG_OPEN + '<path d="M17.5 19H7a5 5 0 0 1-.9-9.9A6 6 0 0 1 17.7 8.6 5 5 0 0 1 17.5 19Z" /><path d="M12 12v6" /><path d="m9.5 14.5 2.5-2.5 2.5 2.5" /></svg>',
        stars: SVG_OPEN + '<path d="m12 2.5 2.9 6 6.6.9-4.8 4.7 1.2 6.5L12 17.5 6.1 20.6l1.2-6.5L2.5 9.4l6.6-.9L12 2.5Z" /></svg>',
        chart: SVG_OPEN + '<rect x="3" y="4" width="6" height="5" rx="1.2" /><rect x="15" y="4" width="6" height="5" rx="1.2" /><rect x="9" y="15" width="6" height="5" rx="1.2" /><path d="M6 9v3h12V9" /><path d="M12 12v3" /></svg>',
        whiteboard: SVG_OPEN + '<rect x="3" y="4" width="18" height="13" rx="2" /><path d="m13 13-2.5.8.8-2.5 5-5 1.7 1.7-5 5Z" /><path d="M7 21h10" /></svg>',
        canvas: SVG_OPEN + '<path d="M12 3a9 9 0 1 0 0 18h1.3a2.2 2.2 0 0 0 0-4.4H12a2 2 0 0 1 0-4h4.2A4.8 4.8 0 0 0 21 7.9C21 5.2 17 3 12 3Z" /><circle cx="7.8" cy="11" r="1" /><circle cx="10.5" cy="8" r="1" /><circle cx="14.5" cy="8" r="1" /></svg>',
        mindmap: SVG_OPEN + '<circle cx="12" cy="12" r="2.5" /><circle cx="4" cy="6" r="2" /><circle cx="20" cy="6" r="2" /><circle cx="4" cy="18" r="2" /><circle cx="20" cy="18" r="2" /><path d="M6 7.2 10 11M18 7.2 14 11M6 16.8 10 13M18 16.8 14 13" /></svg>',
        outline: SVG_OPEN + '<path d="M8 6h13M8 12h13M8 18h13" /><circle cx="3.5" cy="6" r="1" /><circle cx="3.5" cy="12" r="1" /><circle cx="3.5" cy="18" r="1" /></svg>',
        kanban: SVG_OPEN + '<rect x="3" y="4" width="5" height="16" rx="1" /><rect x="9.5" y="4" width="5" height="10" rx="1" /><rect x="16" y="4" width="5" height="13" rx="1" /></svg>',
        git: SVG_OPEN_FILL + '<circle cx="12" cy="12" r="3" /><path d="M3 12h6M15 12h6" /></svg>',
        search: SVG_OPEN + '<circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" /></svg>',
        email: SVG_OPEN + '<rect x="3" y="5" width="18" height="14" rx="2" /><path d="m3 7 9 6 9-6" /></svg>',
        agent: SVG_OPEN + '<path d="M12 3l1.9 4.6L18.5 9.5l-4.6 1.9L12 16l-1.9-4.6L5.5 9.5l4.6-1.9L12 3Z" /><path d="M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8L19 15Z" /></svg>',
        chat: SVG_OPEN + '<path d="M21 11.5a8.5 8.5 0 0 1-8.5 8.5H4l-1 2v-6.1A8.5 8.5 0 1 1 21 11.5Z" /></svg>',
        empty: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 20h16" /><path d="M6 16V8l6-4 6 4v8" /><path d="M9 20v-6h6v6" /></svg>',
    };

    const SYNC_ACTION_ICON = SVG_OPEN
        + '<path d="M4 7h15" /><path d="M16 4l3 3-3 3" />'
        + '<path d="M20 17H5" /><path d="M8 14l-3 3 3 3" /></svg>';

    // ─── 状态 ───

    let root = null;
    let mounted = false;
    let currentRoot = '';
    let snapshot = null;
    let loadError = '';
    let flight = null;
    let requestSeq = 0;
    let pollTimer = null;
    let scheduledRefresh = null;
    let mountGen = 0;
    let listeners = [];
    let listenerInit = null;
    let listenerGen = 0;
    let _renderFlushTimer = null;
    const ui = {
        vpnBusy: false,
        indexBusy: false,
        syncBusy: false,
        githubBusy: false,
        tokens: { vpn: 0, index: 0, sync: 0, github: 0 },
    };

    // ─── 小工具 ───

    function esc(value) {
        return String(value === null || value === undefined ? '' : value)
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;')
            .replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
    }

    function errorMessage(error) {
        if (!error) return '未知错误';
        if (typeof error === 'string') return error;
        if (typeof error.message === 'string' && error.message) return error.message;
        try { return JSON.stringify(error); } catch (e) { return String(error); }
    }

    function notify(message, type) {
        const text = String(message || '');
        try {
            if (window.__mdgoHost && typeof window.__mdgoHost.notify === 'function') {
                window.__mdgoHost.notify(text, type || 'info', 4000);
                return;
            }
        } catch (e) { /* 降级 */ }
        if (typeof window.showNotification === 'function') {
            try { window.showNotification(text, type || 'info', 4000); } catch (e) { /* 忽略 */ }
        }
    }

    function pad2(n) {
        return String(n).padStart(2, '0');
    }

    function hhmm(date) {
        return pad2(date.getHours()) + ':' + pad2(date.getMinutes());
    }

    function asMs(value) {
        const n = Number(value);
        return Number.isFinite(n) && n > 0 ? n : 0;
    }

    function optionalMs(value) {
        if (value === null || value === undefined || value === '') return null;
        const n = Number(value);
        return Number.isFinite(n) && n > 0 ? n : null;
    }

    function num(value) {
        const n = Number(value);
        return Number.isFinite(n) ? n : 0;
    }

    function fmtCount(value) {
        const n = Number(value) || 0;
        try { return n.toLocaleString('zh-CN'); } catch (e) { return String(n); }
    }

    function sameDay(a, b) {
        return a.getFullYear() === b.getFullYear()
            && a.getMonth() === b.getMonth()
            && a.getDate() === b.getDate();
    }

    function yesterdayOf(now) {
        return new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
    }

    /** 最近记录 / 创作文件用：分钟 → 小时 → 今天/昨天 → 月-日。 */
    function timeText(ms) {
        const t = asMs(ms);
        if (!t) return '';
        const now = new Date();
        const date = new Date(t);
        const diff = now.getTime() - t;
        if (diff >= 0 && diff < 60 * 1000) return '刚刚';
        if (diff >= 0 && diff < 60 * 60 * 1000) return Math.max(1, Math.floor(diff / 60000)) + ' 分钟前';
        if (diff >= 0 && diff < 3 * 60 * 60 * 1000) return Math.floor(diff / 3600000) + ' 小时前';
        if (sameDay(date, now)) return '今天 ' + hhmm(date);
        if (sameDay(date, yesterdayOf(now))) return '昨天 ' + hhmm(date);
        if (date.getFullYear() === now.getFullYear()) {
            return pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
        }
        return date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
    }

    /** 状态卡用：分钟 → 今天 HH:mm → 昨天 HH:mm → 月-日。 */
    function statusTimeText(ms) {
        const t = asMs(ms);
        if (!t) return '';
        const now = new Date();
        const date = new Date(t);
        const diff = now.getTime() - t;
        if (diff >= 0 && diff < 60 * 1000) return '刚刚';
        if (diff >= 0 && diff < 60 * 60 * 1000) return Math.max(1, Math.floor(diff / 60000)) + ' 分钟前';
        if (sameDay(date, now)) return hhmm(date);
        if (sameDay(date, yesterdayOf(now))) return '昨天 ' + hhmm(date);
        if (date.getFullYear() === now.getFullYear()) {
            return pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
        }
        return date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
    }

    function normalizeRoot(value) {
        return String(value || '')
            .replace(/^\\\\\?\\/, '')
            .replace(/\\/g, '/')
            .replace(/\/+$/, '')
            .toLowerCase();
    }

    function sameRoot(a, b) {
        if (!a || !b) return false;
        return normalizeRoot(a) === normalizeRoot(b);
    }

    function currentRootPathSafe() {
        try {
            if (window.__mdgoHost && typeof window.__mdgoHost.rootPath === 'function') {
                const path = window.__mdgoHost.rootPath();
                if (path) return String(path);
            }
        } catch (e) { /* 降级 */ }
        try {
            if (typeof currentRootPath !== 'undefined' && currentRootPath) {
                return String(currentRootPath);
            }
        } catch (e) { /* 降级 */ }
        return '';
    }

    function currentScanDirBlacklist() {
        try {
            if (typeof DIR_BLACKLIST !== 'undefined' && Array.isArray(DIR_BLACKLIST)) return DIR_BLACKLIST.slice();
        } catch (e) { /* 降级 */ }
        return [];
    }

    function currentFileBlacklist() {
        try {
            if (typeof FILE_BLACKLIST !== 'undefined' && Array.isArray(FILE_BLACKLIST)) return FILE_BLACKLIST.slice();
        } catch (e) { /* 降级 */ }
        return [];
    }

    function indexPathDirBlacklist() {
        try {
            if (typeof window.getIndexDirBlacklist === 'function') return window.getIndexDirBlacklist();
            if (typeof getIndexDirBlacklist === 'function') return getIndexDirBlacklist();
        } catch (e) { /* 降级 */ }
        return currentScanDirBlacklist();
    }

    function isDashboardVisible() {
        if (!mounted) return false;
        if (document.visibilityState && document.visibilityState !== 'visible') return false;
        const container = document.getElementById('dashboard-container');
        if (!container) return false;
        return container.style.display !== 'none';
    }

    // ─── 事件 / 监听 ───

    function ensureListeners() {
        if (!hasTauriEvents) return Promise.resolve(null);
        if (listenerInit) return listenerInit;
        const gen = ++listenerGen;
        const init = (async () => {
            const list = [];
            const entries = [
                ['vpn://state', onVpnState],
                ['sync://state', onSyncState],
                ['sync://progress', onSyncProgress],
                ['kb-progress', onKbProgress],
                ['githubstars://sync-state', onGithubSyncState],
            ];
            for (const [name, handler] of entries) {
                try {
                    const un = await window.__TAURI__.event.listen(name, handler);
                    if (typeof un === 'function') list.push(un);
                } catch (e) {
                    console.warn('[DashboardQuickPanel] 事件监听注册失败:', name, e);
                }
            }
            if (gen !== listenerGen || !mounted) {
                for (const un of list) {
                    try { if (typeof un === 'function') un(); } catch (e) { /* 忽略 */ }
                }
                return;
            }
            listeners = list;
        })().catch((e) => {
            console.warn('[DashboardQuickPanel] 事件监听初始化失败:', e);
        }).finally(() => {
            if (listenerInit === init) listenerInit = null;
        });
        listenerInit = init;
        return init;
    }

    function stopListeners() {
        listenerGen++;
        listenerInit = null;
        for (const un of listeners) {
            try { if (typeof un === 'function') un(); } catch (e) { /* 忽略 */ }
        }
        listeners = [];
    }

    function scheduleRefresh(force, delay) {
        if (!mounted) return;
        if (scheduledRefresh) {
            scheduledRefresh.force = scheduledRefresh.force || !!force;
            return;
        }
        scheduledRefresh = {
            force: !!force,
            timer: setTimeout(() => {
                const pending = scheduledRefresh;
                scheduledRefresh = null;
                if (!pending || !mounted || !isDashboardVisible()) return;
                requestLoad(pending.force);
            }, typeof delay === 'number' ? delay : REFRESH_DEBOUNCE_MS),
        };
    }

    function clearScheduledRefresh() {
        if (scheduledRefresh) {
            clearTimeout(scheduledRefresh.timer);
            scheduledRefresh = null;
        }
    }

    function onVpnState() {
        if (!mounted || !isDashboardVisible()) return;
        scheduleRefresh(false, 120);
    }

    function onSyncState(event) {
        const payload = (event && event.payload) || {};
        if (!payload.dir_path || !sameRoot(payload.dir_path, currentRoot)) return;
        if (!mounted || !isDashboardVisible()) return;
        scheduleRefresh(false, 150);
    }

    function onSyncProgress(event) {
        const payload = (event && event.payload) || {};
        if (!payload.dir_path || !sameRoot(payload.dir_path, currentRoot)) return;
        if (!mounted || !isDashboardVisible() || !snapshot) return;
        const progress = payload.progress || {};
        if (progress.total > 0) {
            snapshot.sync.percent = Math.max(0, Math.min(100, Math.floor((Number(progress.done) || 0) * 100 / Number(progress.total))));
        }
        if (typeof progress.current === 'string' && progress.current.trim()) {
            snapshot.sync.current = progress.current.trim();
        }
        if (snapshot.sync.state !== 'syncing' && snapshot.sync.state !== 'cancelling') {
            snapshot.sync.state = 'syncing';
        }
        refreshStatusTiles();
    }

    function onKbProgress(event) {
        const payload = (event && event.payload) || {};
        if (!payload.dir_path || !sameRoot(payload.dir_path, currentRoot)) return;
        if (!mounted || !isDashboardVisible() || !snapshot) return;
        if (payload.percent !== undefined && payload.percent !== null && Number.isFinite(Number(payload.percent))) {
            snapshot.index.percent = Math.max(0, Math.min(100, Number(payload.percent)));
        }
        if (typeof payload.message === 'string' && payload.message.trim()) {
            snapshot.index.message = payload.message.trim();
        }
        snapshot.index.state = 'indexing';
        refreshStatusTiles();
    }

    function onGithubSyncState(event) {
        const payload = (event && event.payload) || {};
        if (!payload.dir_path || !sameRoot(payload.dir_path, currentRoot)) return;
        if (!mounted || !isDashboardVisible() || !snapshot) return;
        if (payload.syncing) {
            snapshot.github_stars.state = 'syncing';
            snapshot.github_stars.error = null;
        } else if (payload.error) {
            snapshot.github_stars.state = 'failed';
            snapshot.github_stars.error = String(payload.error);
        } else {
            snapshot.github_stars.state = 'synced';
            snapshot.github_stars.error = null;
        }
        refreshStatusTiles();
        if (!payload.syncing) scheduleRefresh(true, 150);
    }

    function onWindowFocus() {
        if (!mounted || !isDashboardVisible()) return;
        scheduleRefresh(false, 300);
    }

    function onVisibilityChange() {
        if (document.visibilityState !== 'visible') {
            stopPolling();
            clearScheduledRefresh();
            return;
        }
        if (!mounted || !isDashboardVisible()) return;
        scheduleRefresh(false, 300);
    }

    // ─── 数据加载 ───

    function normalizeEmailMessage(raw) {
        if (!raw || typeof raw !== 'object') return null;
        return {
            id: String(raw.id || ''),
            subject: String(raw.subject || ''),
            from_name: String(raw.from_name || ''),
            from_email: String(raw.from_email || ''),
            date_ms: num(raw.date_ms),
            unread: !!raw.unread,
        };
    }

    function normalizeConversation(raw) {
        const value = raw && typeof raw === 'object' ? raw : {};
        let session = null;
        if (value.session && typeof value.session === 'object') {
            session = {
                id: String(value.session.id || ''),
                title: String(value.session.title || ''),
                updated_at_ms: num(value.session.updated_at_ms),
                user_message_count: num(value.session.user_message_count),
            };
        }
        return {
            state: typeof value.state === 'string' && value.state ? value.state : 'unconfigured',
            session,
            error: value.error ? String(value.error) : null,
        };
    }

    function normalizeSnapshot(raw, rootPath) {
        const data = raw && typeof raw === 'object' ? raw : {};
        const vpn = data.vpn || {};
        const index = data.index || {};
        const sync = data.sync || {};
        const github = data.github_stars || {};
        const git = data.git || {};
        const email = data.email || {};
        const creations = data.creations || {};
        return {
            dir_path: data.dir_path || rootPath,
            generated_at: num(data.generated_at),
            vpn: {
                state: typeof vpn.state === 'string' && vpn.state ? vpn.state : 'disconnected',
                node: vpn.node ? String(vpn.node) : null,
                delay_ms: vpn.delay_ms === null || vpn.delay_ms === undefined ? null : num(vpn.delay_ms),
                error: vpn.error ? String(vpn.error) : null,
            },
            index: {
                state: typeof index.state === 'string' && index.state ? index.state : 'unindexed',
                indexed_at_ms: num(index.indexed_at_ms),
                file_count: num(index.file_count),
                chunk_count: num(index.chunk_count),
                stale: !!index.stale,
                stale_kinds: Array.isArray(index.stale_kinds) ? index.stale_kinds.slice() : [],
                percent: index.percent === null || index.percent === undefined ? null : num(index.percent),
                message: index.message ? String(index.message) : null,
                error: index.error ? String(index.error) : null,
                last_error_at_ms: num(index.last_error_at_ms),
                last_attempt_at_ms: num(index.last_attempt_at_ms),
            },
            sync: {
                state: typeof sync.state === 'string' && sync.state ? sync.state : 'unconfigured',
                last_sync_at_ms: num(sync.last_sync_at_ms),
                files_synced: num(sync.files_synced),
                percent: sync.percent === null || sync.percent === undefined ? null : num(sync.percent),
                current: sync.current ? String(sync.current) : null,
                message: sync.message ? String(sync.message) : null,
                error: sync.error ? String(sync.error) : null,
            },
            github_stars: {
                state: typeof github.state === 'string' && github.state ? github.state : 'unconfigured',
                last_synced_at_ms: optionalMs(github.last_synced_at_ms),
                last_failed_at_ms: optionalMs(github.last_failed_at_ms),
                total: num(github.total),
                error: github.error ? String(github.error) : null,
            },
            git: {
                state: typeof git.state === 'string' && git.state ? git.state : 'not_repo',
                oid: git.oid ? String(git.oid) : null,
                subject: git.subject ? String(git.subject) : null,
                committed_at_ms: optionalMs(git.committed_at_ms),
                branch: git.branch ? String(git.branch) : null,
                error: git.error ? String(git.error) : null,
            },
            email: {
                state: typeof email.state === 'string' && email.state ? email.state : 'unconfigured',
                message: normalizeEmailMessage(email.message),
                error: email.error ? String(email.error) : null,
            },
            agent: normalizeConversation(data.agent),
            chat: normalizeConversation(data.chat),
            creations: {
                items: Array.isArray(creations.items)
                    ? creations.items
                        .filter((item) => item && typeof item.kind === 'string' && typeof item.path === 'string')
                        .map((item) => ({
                            kind: item.kind,
                            name: typeof item.name === 'string' && item.name ? item.name : item.path,
                            path: item.path,
                            mtime_ms: num(item.mtime_ms),
                        }))
                    : [],
                error: creations.error ? String(creations.error) : null,
            },
        };
    }

    function requestLoad(force) {
        if (!mounted || !currentRoot) return Promise.resolve();
        if (!hasBackend) {
            renderUnavailable();
            return Promise.resolve();
        }
        if (flight && flight.root === currentRoot) {
            if (force) flight.pendingForce = true;
            return flight.promise;
        }
        const rootAtStart = currentRoot;
        const baseForce = !!force;
        if (!snapshot) {
            loadError = '';
            renderSkeleton();
        }
        const seq = ++requestSeq;
        const currentFlight = { root: rootAtStart, pendingForce: false, promise: null };
        currentFlight.promise = (async () => {
            try {
                const data = await invokeTauri('dashboard_quick_overview', {
                    dirPath: rootAtStart,
                    forceRefresh: baseForce,
                    dirBlacklist: currentScanDirBlacklist(),
                    fileBlacklist: currentFileBlacklist(),
                });
                if (!mounted || seq !== requestSeq || currentRoot !== rootAtStart) return;
                const previous = snapshot;
                const next = normalizeSnapshot(data, rootAtStart);
                // 后端 KbStatus 不携带 percent/message；聚合轮询不能让刚由 kb-progress
                // 更新的实时进度闪回空值。索引仍处于 indexing 时保留上一次进度。
                if (previous && previous.index && previous.index.state === 'indexing'
                    && next.index.state === 'indexing') {
                    if (next.index.percent === null) next.index.percent = previous.index.percent;
                    if (!next.index.message) next.index.message = previous.index.message;
                }
                snapshot = next;
                loadError = '';
                renderAll();
            } catch (e) {
                if (!mounted || seq !== requestSeq || currentRoot !== rootAtStart) return;
                const message = errorMessage(e);
                if (!snapshot) {
                    loadError = message;
                    renderLoadError(message);
                } else {
                    console.warn('[DashboardQuickPanel] 刷新失败:', e);
                }
            }
        })();
        flight = currentFlight;
        currentFlight.promise.finally(() => {
            if (flight !== currentFlight) return;
            flight = null;
            if (currentFlight.pendingForce && mounted && currentRoot === rootAtStart) {
                setTimeout(() => {
                    if (mounted && currentRoot === rootAtStart) requestLoad(true);
                }, 0);
            }
        });
        return currentFlight.promise;
    }

    // ─── HTML 渲染 ───

    function sectionHead(title, iconName, hint, id) {
        return '<div class="qp-section-head">'
            + '<div class="qp-section-title"' + (id ? ' id="' + id + '"' : '') + '>' + ICONS[iconName] + esc(title) + '</div>'
            + (hint ? '<span class="qp-section-hint">' + esc(hint) + '</span>' : '')
            + '</div>';
    }

    function renderSkeleton() {
        if (!root) return;
        const tiles = new Array(4).fill('<div class="qp-skeleton qp-skeleton-tile"></div>').join('');
        const creations = new Array(6).fill('<div class="qp-skeleton qp-skeleton-creation"></div>').join('');
        const records = new Array(5).fill('<div class="qp-skeleton qp-skeleton-record"></div>').join('');
        root.innerHTML =
            '<section class="qp-section" aria-labelledby="qp-actions-title">'
            + sectionHead('快捷操作', 'bolt', '', 'qp-actions-title')
            + '<div class="qp-skeleton-grid">' + tiles + '</div>'
            + '</section>'
            + '<section class="qp-section" aria-labelledby="qp-new-title">'
            + sectionHead('最新类型文档', 'grid', '', 'qp-new-title')
            + '<div class="qp-skeleton-creations">' + creations + '</div>'
            + '</section>'
            + '<section class="qp-section" aria-labelledby="qp-record-title">'
            + sectionHead('最近工具记录', 'clock', '', 'qp-record-title')
            + '<div class="qp-skeleton-records">' + records + '</div>'
            + '</section>';
    }

    function renderLoadError(message) {
        if (!root) return;
        const retry = hasBackend
            ? '<button type="button" class="qp-retry-btn" data-qp-act="reload-force">重试</button>'
            : '';
        root.innerHTML = '<div class="qp-load-error">'
            + '<strong>快捷面板加载失败</strong>'
            + '<small>' + esc(message || '未知错误') + '</small>'
            + retry
            + '</div>';
    }

    function renderUnavailable() {
        if (!root) return;
        root.innerHTML = '<div class="qp-load-error">'
            + '<strong>快捷面板仅在桌面应用可用</strong>'
            + '<small>请在 Tauri 桌面端打开本页面</small>'
            + '</div>';
    }

    function renderNoRoot() {
        if (!root) return;
        root.innerHTML = '<div class="qp-load-error">'
            + '<strong>尚未打开知识库</strong>'
            + '<small>请先在左侧选择一个文档库，再查看快捷面板</small>'
            + '</div>';
    }

    function tileHtml(options) {
        const hasCorner = !!(options.vpn || options.syncAction);
        const mainDisabled = options.disabled ? ' disabled' : '';
        const switchDisabled = (options.switchDisabled || options.disabled) ? ' disabled' : '';
        const syncDisabled = (options.syncDisabled || options.disabled) ? ' disabled' : '';
        const switchHtml = options.vpn
            ? '<button type="button" class="qp-switch" data-qp-act="vpn-toggle" role="switch"'
                + ' aria-checked="' + (options.checked ? 'true' : 'false') + '" aria-label="切换 VPN"'
                + ' title="' + esc(options.switchTooltip || '切换 VPN') + '"' + switchDisabled + '></button>'
            : '';
        const syncBtnHtml = options.syncAction
            ? '<button type="button" class="qp-sync-btn' + (options.syncAction==='sync-now' ? ' red' : '') + (options.syncBusy ? ' is-busy' : '') + '"'
                + ' data-qp-act="' + esc(options.syncAction) + '"'
                + ' aria-label="' + esc(options.syncLabel || '立即同步') + '"'
                + ' title="' + esc(options.syncTooltip || '立即同步') + '"'
                + syncDisabled + '>' + SYNC_ACTION_ICON + '</button>'
            : '';
        return '<div class="qp-tile' + (hasCorner ? ' has-corner' : '') + (options.cls ? ' ' + options.cls : '') + '"'
            + ' data-tile="' + esc(options.key) + '">'
            + '<button type="button" class="qp-tile-main" data-qp-act="' + esc(options.action) + '"'
            + ' title="' + esc(options.tooltip || '') + '"' + mainDisabled + '>'
            + '<span class="qp-tile-copy">'
            + '<span class="qp-kicker">' + esc(options.kicker) + '</span>'
            + '<span class="qp-value"><i class="qp-dot ' + esc(options.dot || '') + '"></i><span>' + esc(options.status) + '</span></span>'
            + '<span class="qp-meta">' + esc(options.meta || '') + '</span>'
            + '</span></button>'
            + switchHtml
            + syncBtnHtml
            + '</div>';
    }

    function vpnTileHtml() {
        const vpn = snapshot.vpn;
        const state = vpn.state;
        const busy = ui.vpnBusy;
        let status = '未连接';
        let meta = '右侧开关连接';
        let dot = 'neutral';
        let cls = 'is-off';
        let checked = false;
        let tooltip = '打开 VPN 页面；连接/断开请使用右侧开关';
        if (state === 'connected') {
            status = '已连接';
            meta = [vpn.node, vpn.delay_ms !== null ? vpn.delay_ms + ' ms' : ''].filter(Boolean).join(' · ') || '已连接';
            dot = '';
            cls = '';
            checked = true;
            tooltip = meta === '已连接'
                ? 'VPN 已连接；点击打开 VPN 页面，右侧开关可断开'
                : 'VPN 已连接：' + meta + '；点击打开 VPN 页面，右侧开关可断开';
        } else if (state === 'degraded') {
            status = '已连接';
            meta = vpn.node || (vpn.error ? '部分服务异常' : '部分功能异常');
            dot = 'warn';
            cls = 'is-warn';
            checked = true;
            tooltip = 'VPN 已连接但部分功能异常' + (vpn.error ? '：' + vpn.error : '')
                + '；点击打开 VPN 页面，右侧开关可断开';
        } else if (state === 'connecting') {
            status = '连接中';
            meta = '正在连接…';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = 'VPN 正在连接…；点击打开 VPN 页面';
        } else if (state === 'error') {
            status = '连接失败';
            meta = '右侧开关重连';
            dot = 'err';
            cls = 'is-error';
            tooltip = 'VPN 连接失败' + (vpn.error ? '：' + vpn.error : '')
                + '；点击打开 VPN 页面，右侧开关可重连';
        }
        const switchTooltip = busy
            ? '正在处理…'
            : (state === 'connected' || state === 'degraded'
                ? '断开 VPN'
                : (state === 'connecting' ? 'VPN 连接中' : (state === 'error' ? '重新连接 VPN' : '连接 VPN')));
        return tileHtml({
            key: 'vpn', kicker: 'VPN', status, meta, dot, cls,
            tooltip, vpn: true, checked, action: 'open-vpn', switchTooltip,
            disabled: false, switchDisabled: busy || state === 'connecting',
        });
    }

    function indexTileHtml() {
        const index = snapshot.index;
        const state = index.state;
        let status = '未索引';
        let meta = '尚未建立索引';
        let dot = 'neutral';
        let cls = 'is-muted';
        let action = 'open-knowledge';
        let tooltip = '打开知识库大屏';
        let disabled = false;
        if (state === 'ready') {
            status = '已就绪';
            meta = statusTimeText(index.indexed_at_ms);
            dot = '';
            cls = '';
            tooltip = '索引已就绪：' + fmtCount(index.file_count) + ' 篇文档 · ' + fmtCount(index.chunk_count) + ' 个分块';
        } else if (state === 'indexing') {
            status = '索引中';
            meta = index.percent !== null ? index.percent + '%' : (index.message || '正在建立索引…');
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '正在建立索引' + (index.percent !== null ? '：' + index.percent + '%' : '');
        } else if (state === 'maintaining') {
            status = '整理中';
            meta = '索引可用，后台整理中';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '索引已可用，后台正在整理';
        } else if (state === 'stale') {
            status = '索引过期';
            meta = '点击前往重建';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '索引已过期，打开知识库大屏重建';
        } else if (state === 'error') {
            status = '索引失败';
            meta = '点击重试';
            dot = 'err';
            cls = 'is-error';
            action = 'index-retry';
            const failedAt = statusTimeText(index.last_error_at_ms);
            tooltip = '索引失败' + (index.error ? '：' + index.error : '')
                + (failedAt ? ' · ' + failedAt : '') + '（点击重试）';
            disabled = ui.indexBusy;
        }
        return tileHtml({
            key: 'index', kicker: '知识库索引', status, meta, dot, cls,
            tooltip, action, disabled,
        });
    }

    function syncTileHtml() {
        const sync = snapshot.sync;
        const state = sync.state;
        let status = '未配置';
        let meta = '点击配置';
        let dot = 'neutral';
        let cls = 'is-muted';
        let tooltip = '打开云同步设置';
        if (state === 'unbound') {
            status = '需重新绑定';
            meta = '点击处理';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '同步任务绑定的目录已变更，请打开云同步页处理';
        } else if (state === 'unauthorized') {
            status = '待授权';
            meta = '点击授权';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '云同步尚未授权，点击前往授权';
        } else if (state === 'never') {
            status = '未同步';
            meta = '尚未同步';
            tooltip = '同步任务已创建，尚未同步';
        } else if (state === 'syncing') {
            status = '同步中';
            if (sync.percent !== null) {
                meta = sync.current ? sync.percent + '% · ' + sync.current : sync.percent + '%';
            } else {
                meta = '正在同步…';
            }
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '云同步进行中';
        } else if (state === 'cancelling') {
            status = '取消中';
            meta = '正在取消…';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = '云同步正在取消';
        } else if (state === 'paused') {
            status = '已暂停';
            meta = '点击查看';
            tooltip = '同步任务已暂停，打开云同步页查看';
        } else if (state === 'failed') {
            status = '同步失败';
            meta = '点击查看';
            dot = 'err';
            cls = 'is-error';
            tooltip = '云同步失败' + (sync.error ? '：' + sync.error : '') + '；点击打开云同步页，右上角按钮可重试';
        } else if (state === 'cancelled') {
            status = '已取消';
            meta = '点击查看';
            tooltip = '上次同步已取消，打开云同步页查看';
        } else if (state === 'synced') {
            status = '已同步';
            meta = statusTimeText(sync.last_sync_at_ms);
            dot = '';
            cls = '';
            tooltip = '云同步已同步' + (meta ? '：' + meta : '') + ' · ' + fmtCount(sync.files_synced) + ' 个文件';
        } else if (state === 'error') {
            status = '读取失败';
            meta = '点击查看';
            dot = 'err';
            cls = 'is-error';
            tooltip = '云同步状态读取失败' + (sync.error ? '：' + sync.error : '');
        }
        const syncButtonBlocked = ['unconfigured', 'unbound', 'unauthorized', 'paused'].includes(state);
        const syncButtonBusy = state === 'syncing' || state === 'cancelling' || ui.syncBusy;
        let syncButtonTooltip = '立即同步';
        if (state === 'failed') syncButtonTooltip = '重试同步';
        else if (state === 'syncing') syncButtonTooltip = '同步中…';
        else if (state === 'cancelling') syncButtonTooltip = '正在取消同步…';
        else if (state === 'unconfigured') syncButtonTooltip = '请先进入云同步页配置同步任务';
        else if (state === 'unbound') syncButtonTooltip = '同步任务目录已变更，请进入云同步页处理';
        else if (state === 'unauthorized') syncButtonTooltip = '请先进入云同步页完成授权';
        else if (state === 'paused') syncButtonTooltip = '同步已暂停，请进入云同步页恢复';
        return tileHtml({
            key: 'sync', kicker: '云同步', status, meta, dot, cls,
            tooltip, action: 'open-sync',
            syncAction: 'sync-now',
            syncLabel: '立即同步云同步',
            syncTooltip: syncButtonTooltip,
            syncDisabled: syncButtonBlocked || syncButtonBusy,
            syncBusy: syncButtonBusy,
        });
    }

    function githubTileHtml() {
        const github = snapshot.github_stars;
        const state = github.state;
        let status = '未配置';
        let meta = '点击配置';
        let dot = 'neutral';
        let cls = 'is-muted';
        let tooltip = '打开 GitHub Star 页面配置 Token';
        if (state === 'never') {
            status = '未同步';
            meta = '尚未同步';
            dot = 'neutral';
            cls = 'is-muted';
            tooltip = 'GitHub Star 尚未同步，点击打开页面';
        } else if (state === 'syncing') {
            status = '同步中';
            meta = '正在同步…';
            dot = 'warn';
            cls = 'is-warn';
            tooltip = 'GitHub Star 同步进行中';
        } else if (state === 'failed') {
            status = '同步失败';
            meta = '点击查看';
            dot = 'err';
            cls = 'is-error';
            const failedAt = statusTimeText(github.last_failed_at_ms);
            tooltip = 'GitHub Star 同步失败' + (github.error ? '：' + github.error : '')
                + (failedAt ? ' · ' + failedAt : '') + '；点击打开 GitHub Star 页，右上角按钮可重试';
        } else if (state === 'synced') {
            status = '已同步';
            meta = statusTimeText(github.last_synced_at_ms);
            dot = '';
            cls = '';
            tooltip = 'GitHub Star 已同步' + (meta ? '：' + meta : '') + ' · ' + fmtCount(github.total) + ' 个仓库';
        } else if (state === 'error') {
            status = '读取失败';
            meta = '点击查看';
            dot = 'err';
            cls = 'is-error';
            tooltip = 'GitHub Star 状态读取失败' + (github.error ? '：' + github.error : '');
        }
        const githubButtonBlocked = state === 'unconfigured';
        const githubButtonBusy = state === 'syncing' || ui.githubBusy;
        let githubButtonTooltip = '立即同步';
        if (state === 'failed') githubButtonTooltip = '重试同步';
        else if (state === 'syncing') githubButtonTooltip = '同步中…';
        else if (state === 'unconfigured') githubButtonTooltip = '请先进入 GitHub Star 页配置 Token';
        return tileHtml({
            key: 'stars', kicker: 'GitHub Star', status, meta, dot, cls,
            tooltip, action: 'open-github',
            syncAction: 'github-sync-now',
            syncLabel: '立即同步 GitHub Star',
            syncTooltip: githubButtonTooltip,
            syncDisabled: githubButtonBlocked || githubButtonBusy,
            syncBusy: githubButtonBusy,
        });
    }

    function renderCreations() {
        const items = snapshot.creations.items;
        if (!items.length) {
            const error = snapshot.creations.error;
            if (error) {
                return '<div class="qp-creations"><div class="qp-creations-empty">'
                    + '<strong>最新类型文档读取失败</strong>'
                    + '<small>' + esc(error) + '</small>'
                    + '<button type="button" class="qp-retry-btn" data-qp-act="reload-force">重试</button>'
                    + '</div></div>';
            }
            return '<div class="qp-creations"><div class="qp-creations-empty">'
                + ICONS.empty
                + '<strong>还没有创作类文件</strong>'
                + '<small>新建图表、白板、画板、思维导图、大纲或笔记看板后会显示在这里</small>'
                + '</div></div>';
        }
        const cards = items.map((item) => {
            const type = CREATION_META[item.kind];
            if (!type) return '';
            const label = type.label;
            return '<button type="button" class="qp-creation" data-creation="' + esc(item.kind) + '"'
                + ' data-qp-act="open-file" data-qp-path="' + esc(item.path) + '"'
                + ' style="--tone:' + type.tone + ';--tone-bg:' + type.bg + ';"'
                + ' title="' + esc(item.name) + '">'
                + '<span class="qp-creation-icon" aria-hidden="true">' + ICONS[item.kind] + '</span>'
                + '<span class="qp-creation-body">'
                + '<span class="qp-creation-name">' + esc(item.name) + '</span>'
                + '<span class="qp-creation-meta">' + esc(label) + (item.mtime_ms ? ' · ' + esc(timeText(item.mtime_ms)) : '') + '</span>'
                + '</span>'
                + '</button>';
        }).join('');
        return '<div class="qp-creations">' + cards + '</div>';
    }

    function recordHtml(options) {
        const meta = RECORD_META[options.key];
        const wide = options.key === 'git' ? ' is-wide' : '';
        const cls = options.cls ? ' ' + options.cls : '';
        const data = options.data || '';
        return '<button type="button" class="qp-record' + wide + cls + '" data-record="' + esc(options.key) + '"'
            + ' data-qp-act="' + esc(options.action) + '"' + (data ? ' ' + data : '')
            + ' title="' + esc(options.tooltip || '') + '">'
            + '<span class="qp-record-icon" style="--tone:' + meta.tone + ';--tone-bg:' + meta.bg + ';" aria-hidden="true">' + ICONS[meta.icon] + '</span>'
            + '<span class="qp-record-body">'
            + '<span class="qp-record-title">' + options.titleHtml + '</span>'
            + '<span class="qp-record-meta">' + options.metaHtml + '</span>'
            + '</span>'
            + '<span class="qp-record-side"><span>' + esc(options.time || '') + '</span></span>'
            + '</button>';
    }

    function readSearchInfo() {
        try {
            if (window.mdgoSearch && typeof window.mdgoSearch.recent === 'function') {
                const recent = window.mdgoSearch.recent();
                if (Array.isArray(recent) && recent.length) {
                    const first = recent[0];
                    if (first && typeof first.q === 'string' && first.q) {
                        return {
                            state: 'ok',
                            query: first.q,
                            count: num(first.n),
                            at_ms: num(first.t),
                        };
                    }
                }
            }
            return { state: 'empty' };
        } catch (e) {
            return { state: 'error' };
        }
    }

    function gitRecordHtml() {
        const git = snapshot.git;
        const state = git.state;
        let title = '';
        let metaHtml = '';
        let time = '';
        let cls = '';
        let tooltip = '查看 Git 提交记录';
        if (state === 'ok') {
            title = git.subject || '(无提交信息)';
            const oid = git.oid ? git.oid.slice(0, 7) : '';
            metaHtml = '<span>git commit</span>'
                + (oid ? '<code class="qp-code">' + esc(oid) + '</code>' : '')
                + (git.branch ? '<span>' + esc(git.branch) + '</span>' : '');
            time = timeText(git.committed_at_ms);
            tooltip = '查看 Git 提交记录：' + title;
        } else if (state === 'not_repo') {
            title = '未检测到 Git 仓库';
            metaHtml = '<span>当前目录尚未初始化 Git</span>';
            cls = ' is-muted';
            tooltip = '打开 Git 记录页';
        } else if (state === 'unborn') {
            title = 'Git 仓库暂无提交';
            metaHtml = '<span>创建首个提交后会显示在这里</span>';
            cls = ' is-muted';
            tooltip = '打开 Git 记录页';
        } else {
            title = 'Git 仓库读取失败';
            metaHtml = '<span>查看详情</span>';
            cls = ' is-error';
            tooltip = 'Git 仓库读取失败' + (git.error ? '：' + git.error : '');
        }
        return recordHtml({
            key: 'git', action: 'open-git', titleHtml: '<span>' + esc(title) + '</span>',
            metaHtml, time, cls, tooltip,
        });
    }

    function searchRecordHtml() {
        const info = readSearchInfo();
        let title = '暂无搜索记录';
        let metaHtml = '<span>在全局搜索中查找文档</span>';
        let time = '';
        let cls = ' is-muted';
        let tooltip = '打开全局搜索';
        let data = '';
        if (info.state === 'ok') {
            title = info.query;
            metaHtml = '<span>全局搜索 · ' + fmtCount(info.count) + ' 条结果</span>';
            time = timeText(info.at_ms);
            cls = '';
            tooltip = '在全局搜索中打开：' + info.query;
            data = 'data-qp-query="' + esc(info.query) + '"';
        } else if (info.state === 'error') {
            title = '搜索记录读取失败';
            metaHtml = '<span>查看详情</span>';
            cls = ' is-error';
            tooltip = '全局搜索记录读取失败，点击打开搜索页';
        }
        return recordHtml({
            key: 'search', action: 'open-search', titleHtml: '<span>' + esc(title) + '</span>',
            metaHtml, time, cls, tooltip, data,
        });
    }

    function emailRecordHtml() {
        const email = snapshot.email;
        const state = email.state;
        let title = '未配置邮箱';
        let titleHtml = '<span>' + esc(title) + '</span>';
        let metaHtml = '<span>前往配置邮箱账号</span>';
        let time = '';
        let cls = ' is-muted';
        let tooltip = '打开邮件页';
        let action = 'open-email-page';
        let data = '';
        if (state === 'ok' && email.message) {
            const message = email.message;
            title = message.subject || '(无主题)';
            titleHtml = '<span>' + esc(title) + '</span>' + (message.unread ? '<i class="qp-unread" title="未读"></i>' : '');
            const sender = message.from_name && message.from_email
                ? message.from_name + ' · ' + message.from_email
                : (message.from_name || message.from_email || '未知发件人');
            metaHtml = '<span>' + esc(sender) + '</span>';
            time = timeText(message.date_ms);
            cls = '';
            tooltip = '打开邮件：' + title;
            action = 'open-email-message';
            data = 'data-qp-id="' + esc(message.id) + '"';
        } else if (state === 'empty') {
            title = '收件箱暂无邮件';
            titleHtml = '<span>' + esc(title) + '</span>';
            metaHtml = '<span>收到新邮件后会显示在这里</span>';
            tooltip = '打开邮件页';
        } else if (state === 'error') {
            title = '邮件读取失败';
            titleHtml = '<span>' + esc(title) + '</span>';
            metaHtml = '<span>查看详情</span>';
            cls = ' is-error';
            tooltip = '邮件读取失败' + (email.error ? '：' + email.error : '');
        }
        return recordHtml({
            key: 'email', action, titleHtml, metaHtml, time, cls, tooltip, data,
        });
    }

    function conversationRecordHtml(key, conversation, label) {
        const isAgent = key === 'agent';
        const state = conversation.state;
        let title = isAgent ? '未配置 Agent' : '未配置对话模型';
        let metaHtml = '<span>前往配置模型</span>';
        let time = '';
        let cls = ' is-muted';
        let tooltip = isAgent ? '打开 Agent 页面' : '打开 Chat 页面';
        let action = isAgent ? 'open-agent-page' : 'open-chat-page';
        let data = '';
        if (state === 'ok' && conversation.session) {
            const session = conversation.session;
            title = session.title || '新对话';
            metaHtml = '<span>' + esc(label) + ' · ' + fmtCount(session.user_message_count) + ' 轮对话</span>';
            time = timeText(session.updated_at_ms);
            cls = '';
            tooltip = (isAgent ? '恢复 Agent 会话：' : '恢复 Chat 会话：') + title;
            action = isAgent ? 'open-agent-session' : 'open-chat-session';
            data = 'data-qp-id="' + esc(session.id) + '"';
        } else if (state === 'empty') {
            title = isAgent ? '暂无 Agent 对话' : '暂无 Chat 对话';
            metaHtml = '<span>' + (isAgent ? '开始一次 Agent 对话' : '开始一次普通对话') + '</span>';
            tooltip = isAgent ? '打开 Agent 页面' : '打开 Chat 页面';
        } else if (state === 'error') {
            title = isAgent ? 'Agent 对话读取失败' : 'Chat 对话读取失败';
            metaHtml = '<span>查看详情</span>';
            cls = ' is-error';
            tooltip = title + (conversation.error ? '：' + conversation.error : '');
        }
        return recordHtml({
            key, action, titleHtml: '<span>' + esc(title) + '</span>', metaHtml, time, cls, tooltip, data,
        });
    }

    function panelHtml() {
        const hasCreations = snapshot.creations.items.length > 0;
        return '<section class="qp-section" aria-labelledby="qp-actions-title">'
            + sectionHead('快捷操作', 'bolt', '', 'qp-actions-title')
            + '<div class="qp-status-grid">' + vpnTileHtml() + indexTileHtml() + syncTileHtml() + githubTileHtml() + '</div>'
            + '</section>'
            + '<section class="qp-section" aria-labelledby="qp-new-title">'
            + sectionHead('最新类型文档', 'grid', hasCreations ? '每类最新一条' : '', 'qp-new-title')
            + renderCreations()
            + '</section>'
            + '<section class="qp-section" aria-labelledby="qp-record-title">'
            + sectionHead('最近工具记录', 'clock', '', 'qp-record-title')
            + '<div class="qp-records">'
            + gitRecordHtml()
            + searchRecordHtml()
            + emailRecordHtml()
            + conversationRecordHtml('agent', snapshot.agent, 'Agent')
            + conversationRecordHtml('chat', snapshot.chat, 'Chat')
            + '</div>'
            + '</section>';
    }

    /** 只刷新 4 个状态卡片的内部内容，保留卡片节点本身，避免 hover/焦点状态被重建。 */
    function refreshStatusTilesInPlace() {
        if (!root || !snapshot) return false;
        const grid = root.querySelector('.qp-status-grid');
        if (!grid) return false;
        const holder = document.createElement('div');
        holder.innerHTML = vpnTileHtml() + indexTileHtml() + syncTileHtml() + githubTileHtml();
        const freshTiles = holder.querySelectorAll('.qp-tile');
        freshTiles.forEach((fresh) => {
            const key = fresh.getAttribute('data-tile');
            if (!key) return;
            const current = grid.querySelector('.qp-tile[data-tile="' + CSS.escape(key) + '"]');
            if (!current) return;
            if (current.className !== fresh.className) current.className = fresh.className;
            if (current.innerHTML !== fresh.innerHTML) current.innerHTML = fresh.innerHTML;
        });
        return true;
    }

    /** 高频进度事件走状态卡片原地更新；面板尚未渲染时回退到完整渲染。 */
    function refreshStatusTiles() {
        if (!refreshStatusTilesInPlace()) {
            renderAll();
            return;
        }
        updatePolling();
    }

    function renderAll() {
        if (!mounted || !root) return;
        if (!snapshot) {
            if (loadError) renderLoadError(loadError);
            else renderSkeleton();
            return;
        }
        if (_renderFlushTimer) clearTimeout(_renderFlushTimer);
        root.classList.add('qp-render-flush');
        root.innerHTML = panelHtml();
        _renderFlushTimer = setTimeout(() => {
            _renderFlushTimer = null;
            if (root) root.classList.remove('qp-render-flush');
        }, 160);
        updatePolling();
    }

    // ─── 轮询 ───

    function hasActiveState() {
        if (!snapshot) return false;
        const vpn = snapshot.vpn.state;
        const index = snapshot.index.state;
        const sync = snapshot.sync.state;
        const github = snapshot.github_stars.state;
        return vpn === 'connecting'
            || index === 'indexing'
            || index === 'maintaining'
            || sync === 'syncing'
            || sync === 'cancelling'
            || github === 'syncing';
    }

    function stopPolling() {
        if (pollTimer) {
            clearInterval(pollTimer);
            pollTimer = null;
        }
    }

    function updatePolling() {
        if (!mounted || !snapshot || !hasActiveState() || !isDashboardVisible()) {
            stopPolling();
            return;
        }
        if (pollTimer) return;
        pollTimer = setInterval(() => {
            if (!mounted || !isDashboardVisible() || !hasActiveState()) {
                stopPolling();
                return;
            }
            requestLoad(false);
        }, POLL_INTERVAL_MS);
    }

    // ─── 点击动作 ───

    function notifyActionError(prefix, error) {
        notify(prefix + '：' + errorMessage(error), 'error');
    }

    async function openView(type) {
        const toggle = window.toggleFile || (typeof toggleFile === 'function' ? toggleFile : null);
        if (typeof toggle !== 'function') {
            notify('无法打开对应页面：入口缺失', 'error');
            return;
        }
        await toggle(type);
    }

    async function openGithubSettings() {
        await openView('githubStars');
        const app = window.githubStarsApp;
        if (app && typeof app.openSettings === 'function') {
            app.openSettings();
        }
    }

    async function openAgentPage() {
        await openView('aiChat');
    }

    async function openChatPage() {
        await openView('aiChat');
        const setMode = window.setChatMode || (typeof setChatMode === 'function' ? setChatMode : null);
        if (typeof setMode === 'function') {
            await setMode('normal');
        }
    }

    async function openSearch(query) {
        const search = window.mdgoSearch;
        if (search && typeof search.open === 'function') {
            await search.open(typeof query === 'string' ? query : '');
            return;
        }
        if (typeof window.openGlobalSearch === 'function') {
            await window.openGlobalSearch(typeof query === 'string' ? query : '');
            return;
        }
        notify('无法打开全局搜索：入口缺失', 'error');
    }

    async function openEmailMessage(id) {
        const email = window.MdEmail;
        if (email && typeof email.openMessage === 'function') {
            await email.openMessage(id);
            return;
        }
        notify('无法打开邮件：入口缺失', 'error');
    }

    async function openEmailPage() {
        const email = window.MdEmail;
        if (email && typeof email.open === 'function') {
            await email.open();
            return;
        }
        notify('无法打开邮件页：入口缺失', 'error');
    }

    function openFile(path) {
        const open = window.openFileFromPath || (typeof openFileFromPath === 'function' ? openFileFromPath : null);
        if (typeof open !== 'function') {
            notify('无法打开文件：入口缺失', 'error');
            return;
        }
        const result = open(path);
        if (result && typeof result.catch === 'function') {
            result.catch((e) => console.warn('[DashboardQuickPanel] 打开文件失败:', e));
        }
    }

    async function openSession(sessionId) {
        if (!sessionId) return;
        const host = window.__mdgoHost;
        if (host && typeof host.openChatSession === 'function') {
            const ok = await host.openChatSession(sessionId);
            if (ok === false) notify('恢复会话失败：未找到会话', 'warning');
            return;
        }
        notify('无法恢复会话：宿主入口缺失', 'error');
    }

    async function refreshAfterAction(rootAtStart) {
        if (!mounted || currentRoot !== rootAtStart) return;
        await requestLoad(true);
    }

    function isStillCurrent(rootAtStart, generation) {
        return mounted && currentRoot === rootAtStart && mountGen === generation;
    }

    async function handleVpnToggle() {
        if (!snapshot || ui.vpnBusy) return;
        if (snapshot.vpn.state === 'connecting') return;
        const rootAtStart = currentRoot;
        const generation = mountGen;
        const token = ++ui.tokens.vpn;
        ui.vpnBusy = true;
        const state = snapshot.vpn.state;
        const command = state === 'connected' || state === 'degraded' ? 'vpn_disconnect' : 'vpn_connect';
        renderAll();
        try {
            await invokeTauri(command, {});
            recordQuickPanelOperation('VPN', 'VPN', command === 'vpn_disconnect' ? '断开成功' : '连接成功');
            if (isStillCurrent(rootAtStart, generation)) {
                await requestLoad(true);
            }
        } catch (e) {
            recordQuickPanelOperation(
                'VPN',
                'VPN',
                (command === 'vpn_disconnect' ? '断开失败' : '连接失败') + ' · ' + errorMessage(e)
            );
            if (isStillCurrent(rootAtStart, generation)) {
                snapshot.vpn = {
                    state: 'error',
                    node: null,
                    delay_ms: null,
                    error: errorMessage(e),
                };
                notifyActionError('VPN 操作失败', e);
            }
        } finally {
            if (ui.tokens.vpn === token) ui.vpnBusy = false;
            if (isStillCurrent(rootAtStart, generation)) renderAll();
        }
    }

    async function handleIndexRetry() {
        if (!snapshot || ui.indexBusy || !currentRoot) return;
        const rootAtStart = currentRoot;
        const generation = mountGen;
        const token = ++ui.tokens.index;
        ui.indexBusy = true;
        snapshot.index = {
            ...snapshot.index,
            state: 'indexing',
            percent: null,
            message: '正在建立索引…',
            error: null,
        };
        renderAll();
        try {
            await ensureListeners();
            const result = await invokeTauri('kb_index', {
                dirPath: rootAtStart,
                dirBlacklist: indexPathDirBlacklist(),
                fileBlacklist: currentFileBlacklist(),
            });
            const files = Number(result && result.file_count) || 0;
            const chunks = Number(result && result.chunk_count) || 0;
            recordQuickPanelOperation('INDEX', '知识库索引', `全量索引 · ${files} 文件 / ${chunks} 块`);
        } catch (e) {
            recordQuickPanelOperation('INDEX', '知识库索引', '全量索引失败 · ' + errorMessage(e));
            if (isStillCurrent(rootAtStart, generation)) {
                notifyActionError('索引失败', e);
            }
        } finally {
            if (ui.tokens.index === token) ui.indexBusy = false;
            if (isStillCurrent(rootAtStart, generation)) {
                renderAll();
                await refreshAfterAction(rootAtStart);
            }
        }
    }

    async function handleSyncRetry() {
        if (!snapshot || ui.syncBusy || !currentRoot) return;
        const rootAtStart = currentRoot;
        const generation = mountGen;
        const token = ++ui.tokens.sync;
        ui.syncBusy = true;
        snapshot.sync = {
            ...snapshot.sync,
            state: 'syncing',
            percent: null,
            current: null,
            message: '正在同步…',
            error: null,
        };
        renderAll();
        try {
            await ensureListeners();
            if (typeof markSyncOperationRequestedForRecord === 'function') {
                markSyncOperationRequestedForRecord();
            }
            await invokeTauri('sync_start', { dirPath: rootAtStart });
        } catch (e) {
            if (typeof clearSyncOperationRequestedForRecord === 'function') {
                clearSyncOperationRequestedForRecord();
            }
            const message = errorMessage(e);
            recordQuickPanelOperation('SYNC', '云同步', '启动失败 · ' + message);
            notify('云同步失败：' + message, 'error');
            if (isStillCurrent(rootAtStart, generation)) {
                snapshot.sync = {
                    ...snapshot.sync,
                    state: 'failed',
                    error: message,
                };
            }
        } finally {
            if (ui.tokens.sync === token) ui.syncBusy = false;
            if (isStillCurrent(rootAtStart, generation)) {
                renderAll();
                await refreshAfterAction(rootAtStart);
            }
        }
    }

    async function handleGithubRetry() {
        if (!snapshot || ui.githubBusy || !currentRoot) return;
        const rootAtStart = currentRoot;
        const generation = mountGen;
        const token = ++ui.tokens.github;
        ui.githubBusy = true;
        snapshot.github_stars = {
            ...snapshot.github_stars,
            state: 'syncing',
            error: null,
        };
        renderAll();
        try {
            await ensureListeners();
            const result = await invokeTauri('githubstars_sync', { dirPath: rootAtStart, mode: null });
            recordQuickPanelOperation('GITHUB_STAR', 'GitHub Star', githubSyncResultAction(result));
            notify(githubSyncNotification(result), 'success');
        } catch (e) {
            const message = errorMessage(e);
            recordQuickPanelOperation('GITHUB_STAR', 'GitHub Star', '同步失败 · ' + message);
            notify('GitHub Star 同步失败：' + message, 'error');
            if (isStillCurrent(rootAtStart, generation)) {
                snapshot.github_stars = {
                    ...snapshot.github_stars,
                    state: 'failed',
                    error: message,
                };
            }
        } finally {
            if (ui.tokens.github === token) ui.githubBusy = false;
            if (isStillCurrent(rootAtStart, generation)) {
                renderAll();
                await refreshAfterAction(rootAtStart);
            }
        }
    }

    function handleAction(act, element) {
        switch (act) {
            case 'vpn-toggle':
                return handleVpnToggle();
            case 'open-vpn':
                return openView('vpn');
            case 'index-retry':
                return handleIndexRetry();
            case 'sync-retry':
                return handleSyncRetry();
            case 'github-retry':
                return handleGithubRetry();
            case 'sync-now':
                return handleSyncRetry();
            case 'github-sync-now':
                return handleGithubRetry();
            case 'reload-force':
                return requestLoad(true);
            case 'open-knowledge':
                return openView('knowledge');
            case 'open-sync':
                return openView('sync');
            case 'open-github':
                return openView('githubStars');
            case 'open-github-settings':
                return openGithubSettings();
            case 'open-git':
                return openView('gitRecords');
            case 'open-search':
                return openSearch(element.getAttribute('data-qp-query') || '');
            case 'open-email-page':
                return openEmailPage();
            case 'open-email-message':
                return openEmailMessage(element.getAttribute('data-qp-id') || '');
            case 'open-agent-page':
                return openAgentPage();
            case 'open-chat-page':
                return openChatPage();
            case 'open-agent-session':
            case 'open-chat-session':
                return openSession(element.getAttribute('data-qp-id') || '');
            case 'open-file':
                openFile(element.getAttribute('data-qp-path') || '');
                return;
            default:
                return;
        }
    }

    function onRootClick(event) {
        const target = event && event.target;
        if (!target || typeof target.closest !== 'function') return;
        const button = target.closest('[data-qp-act]');
        if (!button || !root || !root.contains(button)) return;
        if (button.disabled) return;
        const act = button.getAttribute('data-qp-act') || '';
        try {
            const result = handleAction(act, button);
            if (result && typeof result.catch === 'function') {
                result.catch((e) => {
                    console.warn('[DashboardQuickPanel] 操作失败:', e);
                    notify('操作失败：' + errorMessage(e), 'error');
                });
            }
        } catch (e) {
            console.warn('[DashboardQuickPanel] 操作失败:', e);
            notify('操作失败：' + errorMessage(e), 'error');
        }
    }

    // ─── 生命周期 ───

    function mount(element) {
        if (mounted && root === element) return;
        if (mounted) {
            window.removeEventListener('focus', onWindowFocus);
            document.removeEventListener('visibilitychange', onVisibilityChange);
        }
        if (root) {
            try { root.removeEventListener('click', onRootClick); } catch (e) { /* 忽略 */ }
        }
        root = element;
        root.classList.add('chart-card', 'qp-panel');
        root.addEventListener('click', onRootClick);
        window.addEventListener('focus', onWindowFocus);
        document.addEventListener('visibilitychange', onVisibilityChange);
        mountGen++;
        mounted = true;
    }

    function resetBusy() {
        ui.vpnBusy = false;
        ui.indexBusy = false;
        ui.syncBusy = false;
        ui.githubBusy = false;
        ui.tokens.vpn++;
        ui.tokens.index++;
        ui.tokens.sync++;
        ui.tokens.github++;
    }

    function destroy() {
        mounted = false;
        mountGen++;
        clearScheduledRefresh();
        stopPolling();
        stopListeners();
        window.removeEventListener('focus', onWindowFocus);
        document.removeEventListener('visibilitychange', onVisibilityChange);
        if (_renderFlushTimer) {
            clearTimeout(_renderFlushTimer);
            _renderFlushTimer = null;
        }
        if (root) {
            try { root.removeEventListener('click', onRootClick); } catch (e) { /* 忽略 */ }
            try { root.classList.remove('qp-render-flush'); } catch (e) { /* 忽略 */ }
            try { root.innerHTML = ''; } catch (e) { /* 忽略 */ }
        }
        root = null;
        currentRoot = '';
        snapshot = null;
        loadError = '';
        flight = null;
        requestSeq++;
        resetBusy();
    }

    function render(opts) {
        const element = document.getElementById('dashboard-info-left');
        if (!element) return;
        if (!mounted || root !== element) {
            mount(element);
        }
        const rootNow = currentRootPathSafe();
        if (!sameRoot(rootNow, currentRoot)) {
            currentRoot = rootNow;
            snapshot = null;
            loadError = '';
            mountGen++;
            clearScheduledRefresh();
            stopPolling();
            flight = null;
            requestSeq++;
            resetBusy();
        }
        if (!hasBackend) {
            renderUnavailable();
            return;
        }
        if (!currentRoot) {
            renderNoRoot();
            return;
        }
        ensureListeners();
        requestLoad(!!(opts && opts.force));
    }

    /**
     * 在 Dashboard 全量扫描开始前先挂载骨架屏，避免左卡片在扫描期间空白；
     * 真正的数据请求仍由随后的 render()/refresh() 发起。
     */
    function prepare() {
        const element = document.getElementById('dashboard-info-left');
        if (!element) return;
        if (!mounted || root !== element) {
            mount(element);
        }
        const rootNow = currentRootPathSafe();
        if (!sameRoot(rootNow, currentRoot)) {
            currentRoot = rootNow;
            snapshot = null;
            loadError = '';
            mountGen++;
            clearScheduledRefresh();
            stopPolling();
            flight = null;
            requestSeq++;
            resetBusy();
        }
        if (!hasBackend) {
            renderUnavailable();
            return;
        }
        if (!currentRoot) {
            renderNoRoot();
            return;
        }
        if (snapshot) {
            renderAll();
        } else if (!loadError) {
            renderSkeleton();
        }
    }

    function refresh(opts) {
        if (!mounted || !root || !document.body.contains(root)) {
            render(opts);
            return;
        }
        const rootNow = currentRootPathSafe();
        if (!sameRoot(rootNow, currentRoot)) {
            render(opts);
            return;
        }
        return requestLoad(!!(opts && opts.force));
    }

    window.DashboardQuickPanel = {
        version: VERSION,
        prepare: prepare,
        render: render,
        refresh: refresh,
        destroy: destroy,
        isMounted: function () { return mounted && !!root && document.body.contains(root); },
    };
})();
