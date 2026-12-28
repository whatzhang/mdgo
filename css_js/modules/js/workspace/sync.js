/**
 * 云同步主页面（系统同步任务 · 前端 UI 骨架）
 *
 * - 一个文档库只对应一个系统同步任务，不支持创建多个；
 * - 同步范围固定为当前知识库根目录（全部文件/文件夹）；
 * - 新建同步任务时，忽略文件夹和忽略文件默认带入设置中的目录/文件黑名单，可在第 3 步增删；
 * - Google Drive / WebDAV 的授权与传输由后续 Rust SyncService 接入。
 */
(function () {
    'use strict';

    const VERSION = '0.2.0';
    const STORE_KEY = 'mdgo.sync.ui.v2';
    const PAGE_TABS = [
        ['overview', '概览'],
        ['history', '历史'],
        ['settings', '同步设置'],
    ];
    const FALLBACK_IGNORE_DIRS = [];
    const FALLBACK_IGNORE_FILES = [];
    // 同步方向：local = 单向同步（本地→云端）；remote = 反向同步（云端→本地）
    const MODE_META = {
        local: {
            label: '单向同步',
            dir: '本地 → 云端',
            short: '单向同步（本地 → 云端）',
            desc: '以本地为准：本地新增/修改上传到云端；本地删除的文件会从云端删除；不会下载云端文件。',
        },
        remote: {
            label: '反向同步',
            dir: '云端 → 本地',
            short: '反向同步（云端 → 本地）',
            desc: '以云端为准：云端新增/修改下载到本地；云端删除的文件会在本地移入应用回收站；不会上传本地文件。',
        },
    };

    function recordSyncOperation(action) {
        try {
            if (typeof recordNonFileOperation === 'function' && typeof OPERATION_TYPES !== 'undefined') {
                recordNonFileOperation(OPERATION_TYPES.SYNC, '云同步', action);
            }
        } catch (e) { /* 操作记录失败不影响同步 */ }
    }
    function normalizeMode(mode) {
        return mode === 'remote' ? 'remote' : 'local';
    }
    function modeShort(mode) {
        return MODE_META[normalizeMode(mode)].short;
    }
    const PROVIDERS = {
        google: {
            name: 'Google Drive',
            desc: '在 mdgo 创建并管理的云端文件夹中同步。',
            note: '使用 drive.file 权限；网页中手动放入该文件夹的文件不会参与同步。',
        },
        webdav: {
            name: 'WebDAV',
            desc: '连接 Nextcloud、坚果云、Synology、AList 等 WebDAV 服务。',
            note: 'WebDAV 没有统一增量接口；服务器不支持增量时会周期性全量扫描。',
        },
    };

    let root = null;
    let mounted = false;
    let unlistenState = null;
    let unlistenProgress = null;
    let syncStarting = false;
    let progressTimer = null;
    let authSeq = 0;
    let execSeq = 0;
    // Tauri v2 默认注入 window.__TAURI__；部分打包配置只暴露 __TAURI_INTERNALS__。
    // 两种入口都探测，避免桌面端被误判成 Web 预览。
    const tauriInvoke =
        (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) ||
        (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke);
    const hasBackend = typeof tauriInvoke === 'function';
    const hasTauriEvents = !!(window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === 'function');
    if (!hasBackend) {
        console.warn('[云同步] 未检测到 Tauri invoke。若这是桌面端，请确认使用最新构建；若这是浏览器页面，云同步不可用。');
    }
    const state = {
        tab: 'overview',
        modal: '',
        modalMode: 'create',
        step: 1,
        task: null,
        rootPath: '',
        backend: null,
        backendStatus: '',
        backendMessage: '',
        progress: null,
        // 当前 Google OAuth 交互会话：{ scope, taskId, state, message, authUrl, timer, token, autoStart }
        auth: null,
        // 向导执行面板：{ token, provider, taskId, stage, saved, authorized, errorStage, error, message }
        exec: null,
        recentFilter: 'all',
        recentSearch: '',
        recentLimit: 20,
        defaults: { dirs: [], files: [] },
        form: {
            provider: 'google',
            account: '',
            url: '',
            username: '',
            password: '',
            googleClientId: '',
            googleClientSecret: '',
            name: '',
            remote: '',
            mode: 'local',
            ignoreDirs: [],
            ignoreFiles: [],
        },
    };

    function invoke(command, args) {
        if (!tauriInvoke) {
            return Promise.reject(new Error('当前为 Web 预览环境，桌面端同步命令不可用'));
        }
        // 所有同步命令都作用于「当前知识库」：统一携带 dirPath，
        // 后端据此读写该库自己的 .mdgo/mdgo.db，切换知识库后数据天然隔离。
        const payload = Object.assign({ dirPath: state.rootPath || '' }, args || {});
        return tauriInvoke(command, payload);
    }

    function normalizeTask(task) {
        if (!task) return null;
        return {
            id: task.id,
            rootPath: task.root_path || '',
            name: task.name || '',
            provider: task.provider || 'google',
            account: task.account || '',
            remote: task.remote_root || '',
            webdavUrl: task.webdav_url || '',
            webdavUsername: task.webdav_username || '',
            googleClientId: task.google_client_id || '',
            ignoreDirs: Array.isArray(task.ignore_dirs) ? task.ignore_dirs : [],
            ignoreFiles: Array.isArray(task.ignore_files) ? task.ignore_files : [],
            mode: normalizeMode(task.mode),
            paused: !!task.paused,
        };
    }

    function applyBackendSnapshot(snap) {
        if (!snap) return;
        // 忽略其它知识库的同步事件（例如切到 B 库后，A 库的后台同步仍在推送）
        if (snap.dir_path && state.rootPath && !sameRoot(snap.dir_path, state.rootPath)) return;
        // 轮询也可能先于事件感知到结束；与全局监听共用去重状态，只记录一次。
        if (typeof observeSyncSnapshotForOperation === 'function') {
            try { observeSyncSnapshotForOperation(snap); } catch (e) { /* 忽略 */ }
        }
        state.backend = snap;
        state.backendStatus = snap.status || 'idle';
        state.backendMessage = snap.message || '';
        state.backendFiles = Number(snap.files_synced) || 0;
        state.backendAuthorized = !!snap.authorized;
        state.progress = snap.progress || state.progress;
        state.task = normalizeTask(snap.task);
        if (state.auth && (!state.task || state.auth.taskId !== state.task.id)) {
            stopAuthTimer(state.auth);
            state.auth = null;
        }
        if (state.exec && state.exec.taskId && (!state.task || state.task.id !== state.exec.taskId)) {
            if (state.auth) stopAuthTimer(state.auth);
            state.auth = null;
            state.exec = null;
            state.modal = '';
        }
        state.backendHistory = (snap.history || []).map((r) => ({
            id: r.id,
            startedAt: r.started_at,
            finishedAt: r.finished_at,
            durationMs: Number(r.duration_ms) || 0,
            status: r.status,
            message: r.message,
            uploaded: r.uploaded,
            downloaded: r.downloaded,
            deleted: r.deleted,
            uploadedFiles: Array.isArray(r.uploaded_files) ? r.uploaded_files : [],
            downloadedFiles: Array.isArray(r.downloaded_files) ? r.downloaded_files : [],
            deletedFiles: Array.isArray(r.deleted_files) ? r.deleted_files : [],
            errors: Array.isArray(r.errors) ? r.errors : [],
        }));
    }

    async function refreshBackend() {
        if (!hasBackend) return;
        try {
            applyBackendSnapshot(await invoke('sync_get_state'));
            render();
        } catch (e) {
            notify('读取同步状态失败：' + (e && e.message ? e.message : e), 'error');
        }
    }

    function authForTask(taskId) {
        return state.auth && state.auth.taskId === taskId ? state.auth : null;
    }

    function stopAuthTimer(auth) {
        if (auth && auth.timer) {
            clearInterval(auth.timer);
            auth.timer = null;
        }
    }

    function clearAuthState() {
        if (state.auth) stopAuthTimer(state.auth);
        state.auth = null;
    }

    function newAuthSession(scope, taskId, autoStart) {
        if (state.auth) stopAuthTimer(state.auth);
        const auth = {
            scope,
            taskId,
            state: 'pending',
            message: '正在打开 Google 授权页面…',
            authUrl: '',
            autoStart: !!autoStart,
            timer: null,
            token: ++authSeq,
            failures: 0,
        };
        state.auth = auth;
        return auth;
    }

    function cancelOrphanAuthSession(taskId) {
        // 同一任务已有新会话时不能按 taskId 取消，否则会误杀新会话。
        if (!taskId || !hasBackend) return;
        if (state.auth && state.auth.taskId === taskId) return;
        invoke('sync_google_auth_cancel', { taskId }).catch(() => {});
    }

    function isGoogleAuthFailure() {
        if (!state.task || state.task.provider !== 'google') return false;
        if (state.backendStatus !== 'error') return false;
        return /Google.*(授权|token)|(授权|token).*Google|Google token/i.test(String(state.backendMessage || ''));
    }

    function startAuthPolling(auth) {
        stopAuthTimer(auth);
        const token = auth.token;
        auth.timer = setInterval(async () => {
            if (!mounted || state.auth !== auth || auth.token !== token || auth.state !== 'pending') {
                stopAuthTimer(auth);
                return;
            }
            try {
                const view = await invoke('sync_google_auth_state', { taskId: auth.taskId });
                if (!mounted || state.auth !== auth || auth.token !== token) {
                    stopAuthTimer(auth);
                    return;
                }
                auth.failures = 0;
                if (view && view.state && view.state !== 'pending') {
                    stopAuthTimer(auth);
                    auth.state = view.state;
                    auth.message = view.message || '';
                    auth.authUrl = view.authUrl || '';
                    await handleAuthTerminal(auth);
                }
            } catch (e) {
                auth.failures = (auth.failures || 0) + 1;
                if (auth.failures >= 3) {
                    stopAuthTimer(auth);
                    auth.state = 'error';
                    auth.message = '读取 Google 授权状态失败：' + errorMessage(e);
                    await handleAuthTerminal(auth);
                }
            }
        }, 700);
    }

    async function handleAuthTerminal(auth) {
        if (state.auth !== auth) return;
        if (auth.scope === 'wizard') {
            await handleWizardAuthResult(auth);
            return;
        }
        if (auth.state === 'success') {
            const autoStart = auth.autoStart;
            clearAuthState();
            await refreshBackend();
            const task = state.task;
            const canAuto = autoStart && task && task.provider === 'google' && !task.paused
                && state.backendStatus !== 'running' && state.backendStatus !== 'cancelling';
            render();
            if (canAuto) {
                await startSyncFromAuth();
            } else {
                notify('Google 授权已更新', 'success');
            }
            return;
        }
        if (auth.state === 'cancelled') {
            clearAuthState();
            render();
            notify('已取消 Google 授权', 'info');
            return;
        }
        // error：保留 state.auth，供页面内联展示错误与重试入口
        render();
    }

    async function startGoogleAuthForTask(taskId, scope, autoStart) {
        if (!hasBackend) {
            notify('未检测到 Tauri 桌面端命令：请从 mdgo 桌面应用运行', 'error');
            return null;
        }
        const auth = newAuthSession(scope, taskId, autoStart);
        render();
        try {
            const view = await invoke('sync_google_auth_start', { taskId });
            if (state.auth !== auth) {
                // 请求返回前用户已取消/关闭：终止刚创建的会话，避免遗留 3 分钟后台等待。
                if (view && view.state === 'pending') {
                    cancelOrphanAuthSession(taskId);
                }
                return null;
            }
            auth.state = view.state || 'pending';
            auth.authUrl = view.authUrl || '';
            if (auth.state === 'pending') {
                const ok = auth.authUrl ? await openExternalUrl(auth.authUrl) : false;
                if (state.auth !== auth) {
                    cancelOrphanAuthSession(taskId);
                    return null;
                }
                auth.message = ok
                    ? '已在系统浏览器打开 Google 授权页面，请登录并允许 mdgo 访问 Google Drive。'
                    : '无法自动打开浏览器，请点击「重新打开授权页面」。';
                render();
                startAuthPolling(auth);
                return auth;
            }
            auth.message = view.message || '';
            await handleAuthTerminal(auth);
            return auth;
        } catch (e) {
            if (state.auth !== auth) return null;
            auth.state = 'error';
            auth.authUrl = '';
            auth.message = '启动 Google 授权失败：' + errorMessage(e);
            if (scope === 'wizard') {
                await handleWizardAuthResult(auth);
            } else {
                render();
            }
            return auth;
        }
    }

    async function reopenGoogleAuth() {
        const auth = state.auth;
        if (!auth) return;
        if (auth.state === 'pending' && auth.authUrl) {
            const ok = await openExternalUrl(auth.authUrl);
            if (!ok) notify('无法打开浏览器，请重试', 'error');
            return;
        }
        if (auth.state === 'error') {
            await startGoogleAuthForTask(auth.taskId, auth.scope, auth.autoStart);
        }
    }

    async function cancelGoogleAuthFlow() {
        const auth = state.auth;
        if (!auth) return;
        stopAuthTimer(auth);
        auth.state = 'cancelled';
        if (hasBackend && auth.taskId) {
            try {
                await invoke('sync_google_auth_cancel', { taskId: auth.taskId });
            } catch (e) {
                console.warn('[云同步] 取消 Google 授权失败:', e);
            }
        }
        if (state.auth === auth) state.auth = null;
        render();
        notify('已取消 Google 授权', 'info');
    }

    function resetTransientFlows() {
        const auth = state.auth;
        if (auth) {
            stopAuthTimer(auth);
            if (auth.state === 'pending' && hasBackend && auth.taskId) {
                invoke('sync_google_auth_cancel', { taskId: auth.taskId }).catch(() => {});
            }
            state.auth = null;
        }
        state.exec = null;
    }

    function scheduleProgressRender() {
        if (progressTimer) return;
        progressTimer = setTimeout(() => {
            progressTimer = null;
            if (mounted && state.tab === 'overview') render();
        }, 150);
    }

    async function setupBackendEvents() {
        if (!hasBackend || !hasTauriEvents) return;
        try {
            unlistenState = await window.__TAURI__.event.listen('sync://state', (event) => {
                applyBackendSnapshot(event.payload);
                render();
            });
            unlistenProgress = await window.__TAURI__.event.listen('sync://progress', (event) => {
                const payload = event.payload || {};
                const dir = payload.dir_path || '';
                if (dir && state.rootPath && !sameRoot(dir, state.rootPath)) return;
                state.progress = payload.progress || payload;
                scheduleProgressRender();
            });
        } catch (e) {
            console.warn('[云同步] 事件监听失败', e);
        }
    }


    // ─────────────────────────── 基础工具 ───────────────────────────

    function esc(value) {
        return String(value == null ? '' : value)
            .replace(/&/g, '&amp;').replace(/</g, '&lt;')
            .replace(/>/g, '&gt;').replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
    }

    function icon(path, size) {
        const s = size || 15;
        return `<svg width="${s}" height="${s}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${path}</svg>`;
    }

    function providerIcon(provider, size) {
        const s = size || 30;
        if (provider === 'webdav') {
            return `<span class="provider-ic webdav" style="width:${s}px;height:${s}px"><svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="#1a7f37" stroke-width="1.7"><rect x="4" y="4" width="16" height="6" rx="1.5"/><rect x="4" y="14" width="16" height="6" rx="1.5"/><circle cx="7" cy="7" r=".8" fill="#1a7f37"/><circle cx="7" cy="17" r=".8" fill="#1a7f37"/></svg></span>`;
        }
        return `<span class="provider-ic google" style="width:${s}px;height:${s}px"><svg width="18" height="18" viewBox="0 0 24 24" fill="none"><path d="M8.5 3h7l5 8.5-5 8.5h-7L3.5 11.5 8.5 3Z" stroke="#34a853" stroke-width="1.6"/><path d="M8.5 3 12 9h9.5M12 9l-8.5 2.5M12 9l-3.5 11M12 9l8.5 2.5" stroke="#4285f4" stroke-width="1.1" opacity=".7"/></svg></span>`;
    }

    function notify(msg, type) {
        if (typeof window.showNotification === 'function') {
            window.showNotification(msg, type || 'info');
        } else {
            console.log('[云同步]', msg);
        }
    }

    function errorMessage(e) {
        if (!e) return '未知错误';
        return String(e.message || e);
    }

    /** 页面级确认框（不调用 window.confirm，避免 Tauri WebView2 弹出系统原生对话框）。 */
    function confirmInPage(title, message, options) {
        return new Promise((resolve) => {
            const modal = window.showConfirmModal;
            if (typeof modal !== 'function') {
                notify('当前环境无法显示确认弹窗，操作已取消', 'error');
                resolve(false);
                return;
            }
            modal(title, message, (confirmed) => resolve(!!confirmed), options || {});
        });
    }

    async function openExternalUrl(url) {
        const target = String(url || '').trim();
        if (!target) return false;
        try {
            if (tauriInvoke) {
                await tauriInvoke('open_url', { url: target });
                return true;
            }
            return !!window.open(target, '_blank', 'noopener,noreferrer');
        } catch (e) {
            console.warn('[云同步] 打开外部链接失败:', e);
            return false;
        }
    }

    function sameRoot(a, b) {
        const norm = (v) => {
            // 后端可能返回 Windows 规范化路径（\\?\ 前缀），比较前去掉
            let s = String(v || '').replace(/\//g, '\\');
            if (s.startsWith('\\\\?\\UNC\\')) s = '\\\\' + s.slice(8);
            else if (s.startsWith('\\\\?\\')) s = s.slice(4);
            return s.replace(/\\+$/, '').toLowerCase();
        };
        return norm(a) === norm(b);
    }

    function baseName(path) {
        const parts = String(path || '').replace(/[\\/]+$/, '').split(/[\\/]/);
        return parts[parts.length - 1] || '当前文档库';
    }

    function uniq(list) {
        return [...new Set((list || []).map((v) => String(v).trim()).filter(Boolean))];
    }

    function loadState() {
        try {
            const raw = localStorage.getItem(STORE_KEY);
            if (!raw) return;
            const saved = JSON.parse(raw);
            if (saved.task && saved.task.provider && saved.task.rootPath) {
                state.task = saved.task;
                state.task.ignoreDirs = uniq(Array.isArray(state.task.ignoreDirs) ? state.task.ignoreDirs : state.defaults.dirs);
                state.task.ignoreFiles = uniq(Array.isArray(state.task.ignoreFiles) ? state.task.ignoreFiles : state.defaults.files);
            }
        } catch (e) {
            console.warn('[云同步] 读取本地配置失败', e);
        }
    }

    function saveState() {
        try {
            localStorage.setItem(STORE_KEY, JSON.stringify({
                task: state.task,
            }));
        } catch (e) {
            console.warn('[云同步] 保存本地配置失败', e);
        }
    }

    function statusOf() {
        if (!state.rootPath) return { cls: 'neutral', text: '未打开文档库' };
        if (!state.task) return { cls: 'neutral', text: '未配置' };
        if (!sameRoot(state.task.rootPath, state.rootPath)) return { cls: 'warn', text: '需重新绑定' };
        if (state.task.paused) return { cls: 'neutral', text: '已暂停' };
        if (state.backendStatus === 'running') return { cls: 'warn', text: '同步中' };
        if (state.backendStatus === 'cancelling') return { cls: 'warn', text: '正在取消' };
        if (state.backendStatus === 'cancelled') return { cls: 'neutral', text: '已取消' };
        if (state.backendStatus === 'error') return { cls: 'danger', text: '同步异常' };
        return state.backendAuthorized ? { cls: 'sync', text: '已连接' } : { cls: 'warn', text: '待授权' };
    }

    // ─────────────────────────── 页面框架 ───────────────────────────

    function pageHeader() {
        const st = statusOf();
        const library = state.rootPath ? esc(baseName(state.rootPath)) : '未打开文档库';
        const provider = state.task ? (PROVIDERS[state.task.provider] || PROVIDERS.google).name : '未配置云盘';
        const extras = state.task && !sameRoot(state.task.rootPath, state.rootPath)
            ? '<span>当前文档库与同步任务不一致</span>'
            : '';
        return `<div class="sync-context">
            <div class="sync-context-main"><span class="pill ${st.cls}">${st.text}</span><span class="sync-context-library">${library}</span><span class="sep">·</span><span>${provider}</span>${extras ? '<span class="sep">·</span>' + extras : ''}</div>
        </div>`;
    }

    function tabs() {
        if (!state.task || !sameRoot(state.task.rootPath, state.rootPath)) return '';
        return `<nav class="sync-page-tabs">
            ${PAGE_TABS.map(([id, label]) => `<button class="sync-page-tab ${state.tab === id ? 'active' : ''}" data-sync-tab="${id}">${label}</button>`).join('')}
        </nav>`;
    }

    function noRootPage() {
        return `<div class="sync-empty-page"><div class="sync-empty-card">
            <div class="sync-empty-art">${icon('<path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z"/>', 30)}</div>
            <h2>请先打开一个文档库</h2>
            <p>云同步以当前打开的文档库为同步范围。打开文档库后，即可配置同步目标。</p>
            <div class="sync-empty-actions"><button class="btn btn-primary btn-sm" disabled>开始设置</button></div>
        </div></div>`;
    }

    function emptyPage() {
        return `<div class="sync-empty-page"><div class="sync-empty-card">
            <div class="sync-empty-art">${icon('<path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z"/><path d="M12 11v5M9.5 13.5 12 11l2.5 2.5"/>', 30)}</div>
            <h2>尚未配置云同步</h2>
            <p>当前文档库还没有同步目标。完成 4 步设置后，回到概览开始同步。</p>
            <div class="sync-root-preview"><span>当前文档库</span><code>${esc(state.rootPath)}</code></div>
            <div class="sync-empty-actions">${hasBackend ? '<button class="btn btn-primary btn-sm" data-sync-act="add">开始设置</button>' : '<button class="btn btn-primary btn-sm" disabled>需要桌面端</button>'}</div>
            ${hasBackend ? '' : '<div class="notice" style="max-width:520px;margin:10px auto 0;text-align:left">当前页面没有检测到 Tauri 桌面端命令。请从 mdgo 桌面应用打开云同步，而不是浏览器预览页面。</div>'}
        </div></div>`;
    }

    function mismatchPage() {
        return `<div class="sync-mismatch">
            <div class="sync-mismatch-icon">${icon('<path d="M12 8v5M12 16.5v.5"/><path d="M10.3 3.9 2.7 17.2A2 2 0 0 0 4.3 20h15.4a2 2 0 0 0 1.6-2.8L13.7 3.9a2 2 0 0 0-3.4 0Z"/>', 25)}</div>
            <h2>同步任务属于另一个文档库</h2>
            <p>系统只允许一个同步任务。当前文档库与已有任务不一致，请先解除旧任务，或将任务重新绑定到当前文档库。</p>
            <div class="sync-root-compare">
                <div><span>任务绑定</span><code>${esc(state.task.rootPath)}</code></div>
                <div><span>当前文档库</span><code>${esc(state.rootPath)}</code></div>
            </div>
            <div class="sync-mismatch-actions">
                <button class="btn btn-danger btn-sm" data-sync-act="remove-task">解除旧任务</button>
                <button class="btn btn-primary btn-sm" data-sync-act="rebind">重新绑定当前文档库</button>
            </div>
        </div>`;
    }

    // ─────────────────────────── 概览 ───────────────────────────

    // ─────────────────────────── 同步方向/历史/设置 ───────────────────────────

    /**
     * 同步方向选择卡片（单向同步 / 反向同步）。
     * @param {string} active 当前方向
     * @param {string} actName 点击动作名（表单内 'mode' / 设置页 'set-mode'）
     */
    function modeCards(active, actName) {
        const act = actName || 'mode';
        const current = normalizeMode(active);
        return `<div class="sync-mode-grid">${Object.entries(MODE_META).map(([id, m]) => `
            <div class="sync-mode-card ${current === id ? 'selected' : ''}" data-sync-act="${act}" data-mode="${id}" role="radio" aria-checked="${current === id}">
                ${current === id ? '<span class="check">✓</span>' : ''}
                <div class="sync-mode-title">${m.label}<span class="sync-mode-dir">${m.dir}</span></div>
                <div class="sync-mode-desc">${m.desc}</div>
            </div>`).join('')}</div>`;
    }

    function durationMsOf(run) {
        const explicit = Number(run.durationMs) || 0;
        if (explicit > 0) return explicit;
        if (run.finishedAt && run.startedAt) {
            return Math.max(0, (Number(run.finishedAt) - Number(run.startedAt)) * 1000);
        }
        return null;
    }

    function formatDuration(ms) {
        if (ms == null) return '—';
        if (ms < 1000) return '<1 秒';
        if (ms < 60000) return `${(ms / 1000).toFixed(1)} 秒`;
        const minutes = Math.floor(ms / 60000);
        const seconds = Math.round((ms % 60000) / 1000);
        return `${minutes} 分 ${seconds} 秒`;
    }

    function historyPage() {
        const list = state.backendHistory || [];
        const cutoff = Date.now() / 1000 - 7 * 86400;
        let uploaded = 0;
        let downloaded = 0;
        let durationTotal = 0;
        let durationCount = 0;
        list.forEach((r) => {
            if (Number(r.finishedAt) >= cutoff) {
                uploaded += Number(r.uploaded) || 0;
                downloaded += Number(r.downloaded) || 0;
                const ms = durationMsOf(r);
                if (ms != null) {
                    durationTotal += ms;
                    durationCount += 1;
                }
            }
        });
        const avg = durationCount ? Math.round(durationTotal / durationCount) : null;
        const statusLabel = (s) => ({ success: '成功', partial: '部分成功', cancelled: '已取消', failed: '失败' }[s] || s);
        const statusClass = (s) => ({ success: 'sync', partial: 'warn', cancelled: 'neutral', failed: 'danger' }[s] || 'neutral');
        const rows = list.map((r) => {
            return `<tr>
                <td>${relativeTime(r.finishedAt)}</td>
                <td><span class="pill ${statusClass(r.status)}">${esc(statusLabel(r.status))}</span></td>
                <td>${r.uploaded}</td><td>${r.downloaded}</td><td>${r.deleted}</td>
                <td class="muted">${formatDuration(durationMsOf(r))}</td>
            </tr>`;
        }).join('');
        return `<div class="sync-overview">
            <section class="sync-week-stats">
                <div class="sync-week-stat"><span>本周上传</span><b>${uploaded}</b><small>个文件</small></div>
                <div class="sync-week-stat"><span>本周下载</span><b>${downloaded}</b><small>个文件</small></div>
                <div class="sync-week-stat"><span>平均耗时</span><b>${formatDuration(avg)}</b><small>最近 7 天</small></div>
            </section>
            <section class="sync-card">
                <div class="sync-card-head"><span class="sync-card-title">同步历史</span><span class="card-sub">最近 50 次</span></div>
                ${rows ? `<table class="sync-history-table"><thead><tr><th>时间</th><th>结果</th><th>上传</th><th>下载</th><th>删除</th><th>耗时</th></tr></thead><tbody>${rows}</tbody></table>` : '<div class="sync-blank-page" style="min-height:260px"><div class="sync-blank-icon">' + icon('<path d="M12 8v5l3 2"/><circle cx="12" cy="12" r="9"/>', 26) + '</div><h2>还没有同步记录</h2><p>点击「立即同步」后，这里会显示每次同步的结果。</p></div>'}
            </section>
        </div>`;
    }

    function ignoreEditor(kind, values, target) {
        const list = uniq(values);
        const isDir = kind === 'dirs';
        const inputId = `sync-ignore-${target}-${kind}-input`;
        return `<div class="sync-ignore-block">
            <div class="sync-ignore-label">${isDir ? '忽略文件夹' : '忽略文件'}<span>${list.length} 条</span></div>
            <div class="setting-tag-list">
                ${list.length ? list.map((v) => `<span class="setting-tag">${esc(v)}<button class="setting-tag-remove" data-sync-act="remove-ignore" data-target="${target}" data-kind="${kind}" data-value="${esc(v)}" aria-label="移除">×</button></span>`).join('') : '<span class="sync-ignore-empty">未设置</span>'}
            </div>
            <div class="setting-tag-add-row">
                <input class="setting-text" id="${inputId}" placeholder="${isDir ? '例如 .obsidian/ 或 attachments/' : '例如 *.psd 或 *.tmp'}">
                <button class="btn btn-primary btn-sm" data-sync-act="add-ignore" data-target="${target}" data-kind="${kind}" data-input="${inputId}">添加</button>
            </div>
        </div>`;
    }

    function googleAuthInline(taskId) {
        const auth = authForTask(taskId);
        if (!auth) return '';
        if (auth.state === 'pending') {
            return `<div class="sync-auth-panel pending">
                <div class="sync-auth-inline"><span class="sync-spinner"></span><span>${esc(auth.message || '等待 Google 授权…')}</span></div>
                <div class="sync-auth-actions">
                    ${auth.authUrl ? '<button class="btn btn-purple btn-sm" data-sync-act="auth-reopen">重新打开授权页面</button>' : ''}
                    <button class="btn btn-sm" data-sync-act="auth-cancel">取消</button>
                </div>
            </div>`;
        }
        if (auth.state === 'error') {
            return `<div class="sync-auth-panel error">
                <div>${esc(auth.message || 'Google 授权失败')}</div>
                <div class="sync-auth-actions">
                    <button class="btn btn-primary btn-sm" data-sync-act="auth-retry">重试授权</button>
                    <button class="btn btn-sm" data-sync-act="auth-cancel">取消</button>
                </div>
            </div>`;
        }
        return '';
    }

    function settingsPage() {
        const task = state.task;
        const google = task.provider === 'google';
        const auth = google ? authForTask(task.id) : null;
        const authBusy = !!(auth && auth.state === 'pending');
        const googleActions = google
            ? `<button class="btn btn-purple btn-sm" data-sync-act="google-auth" ${authBusy ? 'disabled' : ''}>${authBusy ? '等待授权…' : (state.backendAuthorized ? '重新授权' : '授权 Google')}</button>
               <button class="btn btn-sm btn-success" data-sync-act="open-drive" ${!state.backendAuthorized || authBusy ? 'disabled' : ''} title="${state.backendAuthorized ? '在系统浏览器中打开 Google Drive 云端文件夹' : '完成授权后可打开云盘'}" aria-label="打开云盘">打开云盘</button>`
            : '';
        return `<div class="sync-settings-layout">
            <div class="sync-settings-main">
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">云盘连接</span><span class="pill ${state.backendAuthorized ? 'green' : 'warn'}">${state.backendAuthorized ? '已连接' : '待授权'}</span><span class="spacer"></span><span class="card-sub">Google 与 WebDAV 只能选择一个</span></div>
                    <div class="sync-card-body">
                        <div class="sync-provider-row">${providerIcon(task.provider, 34)}<div><div class="sync-provider-name">${PROVIDERS[task.provider].name}</div><div class="sync-provider-sub">${esc(task.account || (state.backendAuthorized ? '已授权' : '待授权'))} · ${esc(task.provider === 'webdav' ? (task.webdavUrl || '未设置') : (task.remote || '待设置'))}</div></div><div class="sync-provider-actions">${googleActions}</div></div>
                        ${google ? googleAuthInline(task.id) : ''}
                        <div class="sync-mutual-note">切换云盘会清除当前授权与连接，需要重新完成 1–4 步设置。</div>
                    </div>
                </section>
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">同步方向</span><span class="pill neutral nodot">单向</span></div>
                    <div class="sync-card-body">
                        ${modeCards(task.mode, 'set-mode')}
                        <div class="hint" style="margin-top:8px">切换方向会重置同步索引；下次同步只复制与更新，不会删除目标端已有文件。</div>
                    </div>
                </section>
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">同步范围</span><span class="pill neutral nodot">固定</span></div>
                    <div class="sync-card-body">
                        <div class="sync-scope"><span>当前文档库</span><code>${esc(task.rootPath)}</code></div>
                        <div class="hint" style="margin-top:8px">同步整个文档库，包含所有文件和文件夹；不能单独选择子目录。</div>
                    </div>
                </section>
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">忽略规则</span><span class="pill neutral nodot">以任务配置为准</span><span class="spacer"></span><button class="btn btn-danger btn-sm" data-sync-act="clear-ignores">清空</button></div>
                    <div class="sync-card-body">
                        <div class="sync-ignore-grid">
                            ${ignoreEditor('dirs', task.ignoreDirs, 'task')}
                            ${ignoreEditor('files', task.ignoreFiles, 'task')}
                        </div>
                        <div class="hint" style="margin-top:8px">忽略规则完全以任务配置为准；未配置时不额外排除。支持类似 .gitignore 的写法，以 / 结尾表示文件夹。</div>
                    </div>
                </section>
                <section class="sync-card sync-danger-card">
                    <div class="sync-card-head"><span class="sync-card-title">解除同步</span></div>
                    <div class="sync-card-body">
                        <div class="safety-line"><span style="color:#cf222e">!</span><span>只删除本机的同步配置和索引，不会删除本地或云端文件。</span></div>
                        <div style="margin-top:9px"><button class="btn btn-danger btn-sm" data-sync-act="remove-task">解除同步任务</button></div>
                    </div>
                </section>
            </div>
            <aside class="sync-settings-side">
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">当前状态</span></div>
                    <div class="sync-card-body">
                        <div class="sync-settings-row"><span>连接</span><span class="${hasBackend ? 'sync-ok' : 'sync-pending'}">${hasBackend ? '正常' : '未接入'}</span></div>
                        <div class="sync-settings-row"><span>索引文件</span><span>${state.backendFiles || 0} 条</span></div>
                        <div class="sync-settings-row"><span>同步方向</span><span>${modeShort(task.mode)}</span></div>
                        <div class="sync-settings-row"><span>上次同步</span><span>${state.backend && state.backend.last_sync_at ? relativeTime(state.backend.last_sync_at) : '—'}</span></div>
                    </div>
                </section>
                <section class="sync-card">
                    <div class="sync-card-head"><span class="sync-card-title">重新设置</span></div>
                    <div class="sync-card-body">
                        <div class="hint">重新选择云盘、账户、文档库和忽略规则，共 4 步。</div>
                        <button class="btn btn-purple btn-sm" style="margin-top:10px" data-sync-act="reset">开始重新设置</button>
                    </div>
                </section>
            </aside>
        </div>`;
    }

    // ─────────────────────────── 添加同步模态框 ───────────────────────────

    function formInput(id, label, value, placeholder, type) {
        return `<div class="field-row"><label>${label}</label><input class="input-modal-input" id="${id}" type="${type || 'text'}" value="${esc(value)}" placeholder="${esc(placeholder || '')}"></div>`;
    }

    function stepHead(title, desc) {
        return `<h2 class="sync-wizard-title">${title}</h2><p class="sync-wizard-desc">${desc}</p>`;
    }

    function providerCards() {
        return `<div class="provider-grid">${Object.entries(PROVIDERS).map(([id, p]) => `
            <div class="provider-card ${state.form.provider === id ? 'selected' : ''}" data-sync-act="pick-provider" data-provider="${id}">
                ${state.form.provider === id ? '<span class="check">✓</span>' : ''}
                <div class="top">${providerIcon(id, 32)}<span class="name">${p.name}</span>${id === 'google' ? '<span class="tag pill neutral nodot">推荐</span>' : ''}</div>
                <div class="desc">${p.desc}</div>
                <div class="note">注意：${p.note}</div>
            </div>`).join('')}</div>
        <div class="notice info" style="margin-top:12px">系统同步任务固定同步当前文档库；不能创建多个任务，也不能挑选子文件夹。</div>`;
    }

    function wizardBody() {
        if (state.step === 1) {
            return `${stepHead('选择要同步到的云盘', '同步整个文档库：全部文件和文件夹，不能单独选择子目录。')}${providerCards()}`;
        }
        if (state.step === 2) {
            if (state.form.provider === 'webdav') {
                return `${stepHead('连接 WebDAV 服务器', '填写服务器地址与凭据。连接测试和授权将在同步服务接入后启用。')}
                    ${formInput('sync-webdav-url', 'WebDAV 文件夹 URL', state.form.url, 'https://cloud.example.com/remote.php/dav/files/me/mdgo')}
                    ${formInput('sync-webdav-user', '用户名', state.form.username, 'me')}
                    ${formInput('sync-webdav-pass', '密码', state.form.password, '••••••••', 'password')}
                    <div class="notice info">URL 指向要同步的云端文件夹（需已存在）；密码保存到系统钥匙串，不写入配置文件。</div>`;
            }
            return `${stepHead('配置 Google OAuth 应用', '填写 Google Cloud 桌面应用凭据。完成后面的范围设置后，点击「授权并开始同步」会自动打开浏览器完成账号授权。')}
                ${formInput('sync-google-client-id', 'OAuth Client ID', state.form.googleClientId, 'xxxxx.apps.googleusercontent.com')}
                ${formInput('sync-google-client-secret', 'OAuth Client Secret', state.form.googleClientSecret, '••••••••', 'password')}
                ${formInput('sync-google-account', '账号标识（可选）', state.form.account, 'me@example.com', 'email')}
                <div class="notice info sync-google-guide">
                    <div class="sync-google-guide-title">如何获取 Client ID 和 Client Secret</div>
                    <ol class="sync-google-guide-steps">
                        <li>打开 <a href="https://console.cloud.google.com/" target="_blank" rel="noopener noreferrer">Google Cloud Console</a>，选择或新建一个项目。</li>
                        <li>进入 <a href="https://console.cloud.google.com/apis/library/drive.googleapis.com" target="_blank" rel="noopener noreferrer">Google Drive API</a> 页面并点击「启用」。</li>
                        <li>在 <a href="https://console.cloud.google.com/apis/credentials/consent" target="_blank" rel="noopener noreferrer">OAuth 同意屏幕</a> 按页面提示完成配置；测试阶段请把自己的 Google 账号加入「测试用户」。</li>
                        <li>打开 <a href="https://console.cloud.google.com/apis/credentials" target="_blank" rel="noopener noreferrer">Google Cloud 凭据页面</a>，点击「创建凭据 → OAuth 客户端 ID」，应用类型选择「桌面应用」。</li>
                        <li>创建后复制生成的 Client ID 和 Client Secret，填入上方输入框。</li>
                    </ol>
                    <div class="sync-google-guide-note">以上链接会在系统浏览器中打开。凭据只保存到系统钥匙串；最后一步点击「授权并开始同步」后，会自动在系统浏览器中完成账号授权。</div>
                </div>`;
        }
        if (state.step === 3) {
            return `${stepHead('确认文档库与忽略规则', '同步范围固定为当前文档库的全部文件和文件夹。你只需要设置云端目标与忽略规则。')}
                <div class="sync-root-box"><span>当前文档库（只读）</span><code>${esc(state.rootPath)}</code><small>同步整个文档库，不能选择子文件夹</small></div>
                ${state.form.provider === 'google'
                    ? formInput('sync-remote', '云端文件夹', state.form.remote, 'mdgo/' + baseName(state.rootPath))
                    : `<div class="sync-root-box"><span>WebDAV 云端目标</span><code>${esc(state.form.url || '请在上一步填写 WebDAV 文件夹 URL')}</code><small>以第二步的文件夹 URL 为准</small></div>`}
                ${formInput('sync-name', '任务名称', state.form.name, baseName(state.rootPath))}
                <div class="sync-mode-block"><div class="sync-mode-label">同步方向</div>${modeCards(state.form.mode, 'mode')}</div>
                <div class="sync-ignore-grid">
                    ${ignoreEditor('dirs', state.form.ignoreDirs, 'form')}
                    ${ignoreEditor('files', state.form.ignoreFiles, 'form')}
                </div>
                <div class="hint" style="margin-top:8px">忽略文件夹和忽略文件默认取自设置中的目录/文件黑名单，可增删。支持类似 .gitignore 的写法，以 / 结尾表示文件夹。</div>`;
        }
        const reset = state.modalMode === 'reset';
        const google = state.form.provider === 'google';
        const googleAuthorized = google && !!(state.task && state.task.provider === 'google' && state.backendAuthorized);
        return `${stepHead(reset ? '确认并保存设置' : '确认创建系统同步任务', reset ? '保存后替换当前同步配置；不会删除本地或云端文件。' : '创建后立即开始同步；同步过程中可以取消。')}
            <div class="preview-pair">
                ${providerIcon(state.form.provider, 28)}
                <div><div style="font-size:12px;font-weight:650">${esc(state.form.name || baseName(state.rootPath))} <span style="color:#9aa4b2">${normalizeMode(state.form.mode) === 'remote' ? '←' : '→'}</span> ${PROVIDERS[state.form.provider].name} · ${esc(state.form.provider === 'webdav' ? (state.form.url || 'WebDAV') : (state.form.remote || 'mdgo/' + baseName(state.rootPath)))}</div><div class="hint" style="margin-top:3px">${esc(state.rootPath)}</div></div>
                <div class="spacer"></div><span class="pill sync">${MODE_META[normalizeMode(state.form.mode)].label}</span>
            </div>
            ${google ? `<div class="sync-google-auth-summary">
                <div><span>Google 账号</span><b>${googleAuthorized ? '已授权' : '尚未授权'}</b></div>
                <small>${googleAuthorized ? '点击后直接开始同步。' : '点击「授权并开始同步」后将在系统浏览器中完成授权。'}</small>
            </div>` : ''}
            <div class="hint" style="margin:8px 0 0">同步方向：<b>${modeShort(state.form.mode)}</b></div>
            <div class="notice">${MODE_META[normalizeMode(state.form.mode)].desc} 同步只以所选方向复制与更新；目标端从未同步过的文件不会被删除（首次同步安全）。</div>
            <div class="sync-exec-note">${google
                ? (googleAuthorized ? '将自动完成：保存配置 → 开始同步，无需再次点击。' : '将自动完成：保存配置 → 打开浏览器授权 → 开始首次同步，无需再次点击。')
                : '点击后保存配置并开始同步。'}</div>`;
    }

    function stepperHtml() {
        const labels = ['选择云盘', state.form.provider === 'webdav' ? '连接 WebDAV' : '配置 Google 应用', '同步范围与规则', '确认并开始'];
        return `<div class="stepper">${labels.map((label, i) => {
            const n = i + 1;
            return `<span class="step ${state.step === n ? 'active' : state.step > n ? 'done' : ''}"><span class="num">${state.step > n ? '✓' : n}</span>${label}</span>${i < labels.length - 1 ? '<span class="step-line"></span>' : ''}`;
        }).join('')}</div>`;
    }

    function primaryActionLabel() {
        const reset = state.modalMode === 'reset';
        const google = state.form.provider === 'google';
        const googleAuthorized = google && !!(state.task && state.task.provider === 'google' && state.backendAuthorized);
        if (google && !googleAuthorized) return '授权并开始同步';
        return reset ? '保存并开始同步' : '开始同步';
    }

    function wizardFooterHtml() {
        return `<button class="btn btn-purple btn-sm" data-sync-act="close">取消</button><div class="spacer"></div>
            ${state.step > 1 ? '<button class="btn btn-purple btn-sm" data-sync-act="step-back">上一步</button>' : ''}
            ${state.step < 4
                ? '<button class="btn btn-primary btn-sm" data-sync-act="step-next">下一步</button>'
                : `<button class="btn btn-primary btn-sm" data-sync-act="create-task">${primaryActionLabel()}</button>`}`;
    }

    function execRow(num, title, stepState, detail) {
        const dot = stepState === 'done' ? '✓'
            : stepState === 'active' ? '<span class="sync-spinner"></span>'
            : stepState === 'error' ? '!' : String(num);
        return `<li class="sync-exec-step ${stepState}">
            <span class="sync-exec-dot">${dot}</span>
            <div class="sync-exec-main">
                <div class="sync-exec-title">${title}</div>
                ${detail ? `<div class="sync-exec-detail">${detail}</div>` : ''}
            </div>
        </li>`;
    }

    function executionBody() {
        const exec = state.exec;
        if (!exec) return '';
        const google = exec.provider === 'google';
        const auth = google && state.auth && state.auth.scope === 'wizard' && state.auth.taskId === exec.taskId
            ? state.auth : null;
        const saveState = exec.stage === 'saving' ? 'active' : (exec.errorStage === 'save' ? 'error' : 'done');
        let authState = 'pending';
        let authDetail = '';
        if (google) {
            if (exec.authorized) {
                authState = 'done';
                authDetail = '已连接 Google 账号';
            } else if (exec.stage === 'authorizing') {
                authState = 'active';
                if (auth && auth.state === 'pending') {
                    authDetail = `<div class="sync-auth-inline"><span class="sync-spinner"></span><span>${esc(auth.message || '等待 Google 授权…')}</span></div>
                        <div class="sync-auth-actions">
                            ${auth.authUrl ? '<button class="btn btn-purple btn-sm" data-sync-act="auth-reopen">重新打开授权页面</button>' : ''}
                            <button class="btn btn-sm" data-sync-act="auth-cancel">取消</button>
                        </div>`;
                } else {
                    authDetail = '<div class="sync-auth-inline"><span class="sync-spinner"></span><span>等待 Google 授权…</span></div>';
                }
            } else if (exec.errorStage === 'auth') {
                authState = 'error';
                authDetail = esc(exec.error || 'Google 授权失败');
            }
        }
        let startState = 'pending';
        let startDetail = '';
        if (exec.stage === 'starting') {
            startState = 'active';
            startDetail = google ? '正在启动首次同步…' : '正在启动同步…';
        } else if (exec.stage === 'success') {
            startState = 'done';
        } else if (exec.errorStage === 'start') {
            startState = 'error';
            startDetail = esc(exec.error || '开始同步失败');
        }

        const rows = [];
        rows.push(execRow(1, '保存同步配置', saveState,
            exec.stage === 'saving' ? '正在保存同步配置…'
                : (exec.errorStage === 'save' ? esc(exec.error || '保存失败') : '配置已保存')));
        if (google) {
            rows.push(execRow(rows.length + 1, '授权 Google 账号', authState,
                authDetail || (authState === 'error' ? esc(exec.error || 'Google 授权失败') : '等待上一步')));
        }
        rows.push(execRow(rows.length + 1, google ? '开始首次同步' : '开始同步', startState,
            startDetail || (startState === 'pending' ? '等待上一步' : '')));

        let errorBox = '';
        if (exec.stage === 'error') {
            if (exec.errorStage === 'save') {
                errorBox = `<div class="sync-exec-error">
                    <div class="sync-exec-error-title">保存失败</div>
                    <div>${esc(exec.error || '请检查配置后重试')}</div>
                    <div class="sync-exec-actions">
                        <button class="btn btn-primary btn-sm" data-sync-act="exec-back-save">返回修改</button>
                        <button class="btn btn-sm" data-sync-act="exec-later">关闭</button>
                    </div>
                </div>`;
            } else if (exec.errorStage === 'auth') {
                errorBox = `<div class="sync-exec-error">
                    <div class="sync-exec-error-title">Google 授权未完成</div>
                    <div>${esc(exec.error || '请重试授权')}</div>
                    <div class="sync-exec-actions">
                        <button class="btn btn-primary btn-sm" data-sync-act="exec-retry-auth">重试授权</button>
                        <button class="btn btn-purple btn-sm" data-sync-act="exec-back-auth">返回修改凭据</button>
                        <button class="btn btn-sm" data-sync-act="exec-later">稍后处理</button>
                    </div>
                </div>`;
            } else {
                errorBox = `<div class="sync-exec-error">
                    <div class="sync-exec-error-title">首次同步未启动</div>
                    <div>${esc(exec.error || '开始同步失败')}</div>
                    <div class="sync-exec-actions">
                        <button class="btn btn-primary btn-sm" data-sync-act="exec-retry-start">重试开始同步</button>
                        <button class="btn btn-sm" data-sync-act="exec-later">稍后处理</button>
                    </div>
                </div>`;
            }
        }
        const title = exec.stage === 'saving' ? '正在完成同步设置'
            : (google && exec.stage === 'authorizing' ? '连接 Google Drive'
                : (exec.stage === 'error' ? '同步设置未完成' : '正在启动同步'));
        const desc = google
            ? (exec.stage === 'authorizing'
                ? '请在系统浏览器中完成 Google 授权，授权成功后会自动继续，无需再次点击。'
                : '正在按顺序完成配置、授权与首次同步。')
            : '正在保存配置并启动同步。';
        return `<div class="sync-exec-panel">
            <h2 class="sync-wizard-title">${title}</h2>
            <p class="sync-wizard-desc">${desc}</p>
            <ol class="sync-exec-steps">${rows.join('')}</ol>
            ${errorBox}
            <div class="sync-exec-note">请保持 mdgo 运行；关闭弹窗后可在云同步页继续未完成的步骤。</div>
        </div>`;
    }

    function dialog() {
        if (state.modal !== 'add') return '';
        const reset = state.modalMode === 'reset';
        if (state.exec) {
            const title = state.exec.provider === 'google' ? '连接 Google Drive'
                : (state.exec.wasReset ? '重新设置同步' : '开始同步');
            return `<div class="sync-dialog-overlay" data-sync-close="1">
                <section class="sync-dialog" role="dialog" aria-modal="true" aria-label="同步设置">
                    <header class="sync-dialog-head"><span>${title}</span><button class="icon-x" data-sync-act="close" aria-label="关闭">×</button></header>
                    <div class="sync-dialog-body">${executionBody()}</div>
                </section>
            </div>`;
        }
        return `<div class="sync-dialog-overlay" data-sync-close="1">
            <section class="sync-dialog" role="dialog" aria-modal="true" aria-label="同步设置">
                <header class="sync-dialog-head"><span>${reset ? '重新设置同步' : '添加同步'}</span><button class="icon-x" data-sync-act="close" aria-label="关闭">×</button></header>
                <div class="sync-dialog-body">
                    ${stepperHtml()}
                    ${wizardBody()}
                </div>
                <footer class="sync-dialog-foot">${wizardFooterHtml()}</footer>
            </section>
        </div>`;
    }

    function updateDialog() {
        if (!root || state.modal !== 'add') return;
        render();
    }

    // ─────────────────────────── 渲染 ───────────────────────────

    function relativeTime(ts) {
        if (!ts) return '—';
        const seconds = Math.max(0, Math.floor(Date.now() / 1000) - Number(ts));
        if (seconds < 60) return '刚刚';
        if (seconds < 3600) return `${Math.floor(seconds / 60)} 分钟前`;
        if (seconds < 86400) return `${Math.floor(seconds / 3600)} 小时前`;
        return `${Math.floor(seconds / 86400)} 天前`;
    }

    function ignoreTags(values) {
        const list = uniq(values);
        if (!list.length) return '<span class="sync-ignore-empty">未设置</span>';
        return list.map((v) => `<span class="setting-tag">${esc(v)}</span>`).join('');
    }

    function recentSummary(run) {
        return `上传 ${run.uploaded} · 下载 ${run.downloaded} · 删除 ${run.deleted}${(run.errors || []).length ? ` · 失败 ${run.errors.length}` : ''}`;
    }

    function recentItems(latest) {
        if (!latest) return [];
        const items = [];
        (latest.uploadedFiles || []).forEach((path) => items.push({ type: 'uploaded', label: '上传', path }));
        (latest.downloadedFiles || []).forEach((path) => items.push({ type: 'downloaded', label: '下载', path }));
        (latest.deletedFiles || []).forEach((path) => items.push({ type: 'deleted', label: '删除', path }));
        (latest.errors || []).forEach((error) => {
            const sep = error.indexOf(': ');
            const path = sep > 0 ? error.slice(0, sep) : error;
            const detail = sep > 0 ? error.slice(sep + 2) : '';
            items.push({ type: 'error', label: '失败', path, detail });
        });
        return items;
    }

    function filterRecentItems(latest) {
        let items = recentItems(latest);
        if (state.recentFilter !== 'all') items = items.filter((i) => i.type === state.recentFilter);
        const q = state.recentSearch.trim().toLowerCase();
        if (q) items = items.filter((i) => i.path.toLowerCase().includes(q) || (i.detail || '').toLowerCase().includes(q));
        return items;
    }

    function recentListHtml(latest) {
        const items = filterRecentItems(latest);
        if (!items.length) {
            return '<div class="sync-recent-empty">没有符合条件的文件记录。</div>';
        }
        const shown = items.slice(0, state.recentLimit);
        const more = items.length > shown.length;
        return `<div class="sync-recent-items">${shown.map((item) => {
            const slash = item.path.lastIndexOf('/');
            const folder = slash > 0 ? item.path.slice(0, slash) : '根目录';
            return `<div class="sync-recent-item">
                <span class="sync-recent-type ${item.type}">${item.label}</span>
                <div class="sync-recent-file"><div class="sync-recent-path">${esc(item.path)}</div><div class="sync-recent-folder">${esc(folder)}${item.detail ? ' · ' + esc(item.detail) : ''}</div></div>
            </div>`;
        }).join('')}</div>
        <div class="sync-recent-footer"><span>显示 ${shown.length} / ${items.length} 条</span>${more ? '<button class="btn btn-primary btn-sm" data-sync-act="recent-more">加载更多</button>' : ''}</div>`;
    }

    function updateRecentList() {
        const el = document.getElementById('sync-recent-list');
        if (!el) return;
        const latest = (state.backendHistory || [])[0];
        el.innerHTML = recentListHtml(latest);
    }

    function overviewPageV2() {
        const task = state.task;
        const paused = task.paused;
        const google = task.provider === 'google';
        const authFailed = google && isGoogleAuthFailure();
        const needsAuth = google && (!state.backendAuthorized || authFailed);
        const authExpired = google && state.backendAuthorized && authFailed;
        const taskAuth = google ? authForTask(task.id) : null;
        const authBusy = !!(taskAuth && taskAuth.state === 'pending');
        const history = state.backendHistory || [];
        const latest = history[0] || null;
        const files = state.backendFiles || 0;
        const running = state.backendStatus === 'running';
        const cancelling = state.backendStatus === 'cancelling';
        const busy = running || cancelling;
        const progress = state.progress || {};
        const total = Number(progress.total) || 0;
        const done = Number(progress.done) || 0;
        const phase = progress.phase || '';
        const percent = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : (busy ? 0 : (files ? 100 : 0));
        const progressText = cancelling
            ? '正在取消同步…'
            : running
                ? (total > 0 ? `${done} / ${total} 个文件` : (phase === 'scan_local' ? '正在扫描本地文档…' : phase === 'scan_remote' ? '正在读取云端列表…' : phase === 'planning' ? '正在准备同步任务…' : '正在准备同步…'))
                : `${files} 个文件`;
        const phaseLabel = cancelling ? '正在取消同步…'
            : phase === 'scan_local' ? '正在扫描本地文档…'
            : phase === 'scan_remote' ? '正在读取云端列表…'
            : phase === 'planning' ? '正在准备同步任务…'
            : phase === 'sync' ? '正在处理文件…'
            : '正在连接云端…';
        const lastAt = (state.backend && state.backend.last_sync_at) || (latest ? latest.finishedAt : 0);
        const summaryTitle = paused ? '同步已暂停' : cancelling ? '正在取消同步' : running ? '正在同步' : (needsAuth ? (authExpired ? 'Google 授权已失效' : '等待 Google 授权') : (latest ? '同步状态正常' : '尚未开始同步'));
        const summarySub = paused ? '继续后才会扫描文档库' : cancelling ? '等待当前文件操作结束并中断同步…' : running ? ((state.progress && state.progress.current) ? `正在处理 ${state.progress.current}` : phaseLabel) : (needsAuth ? (state.backendMessage || '完成 Google 授权后会自动开始同步') : (state.backendMessage || (latest ? `上次同步 ${relativeTime(lastAt)}完成` : '配置已完成，点击「立即同步」开始')));
        const runButton = cancelling
            ? '<button class="btn btn-danger btn-sm" disabled>正在取消…</button>'
            : running
                ? '<button class="btn btn-danger btn-sm" data-sync-act="cancel">取消同步</button>'
                : needsAuth
                    ? `<button class="btn btn-primary btn-sm" data-sync-act="google-auth">${authBusy ? '查看授权' : (authExpired ? '重新授权' : '授权 Google')}</button>`
                    : '<button class="btn btn-primary btn-sm" data-sync-act="run">立即同步</button>';
        const authInline = google ? googleAuthInline(task.id) : '';
        const pendingAuthBanner = needsAuth
            ? `<section class="sync-auth-banner">
                <div class="sync-auth-banner-main">
                    <div class="sync-auth-banner-title">${authExpired ? 'Google 授权已失效，同步已中断' : 'Google Drive 尚未授权，同步尚未开始'}</div>
                    <div class="sync-auth-banner-sub">${authBusy ? '请完成浏览器中的 Google 授权，完成后会自动继续同步。' : (authExpired ? '请重新授权，完成后会自动继续同步。' : '完成 Google 授权后会自动开始同步。')}</div>
                </div>
                ${authInline || `<button class="btn btn-primary btn-sm" data-sync-act="google-auth">${authExpired ? '重新授权' : '授权 Google'}</button>`}
            </section>`
            : '';
        return `<div class="sync-overview">
            ${pendingAuthBanner}
            <section class="sync-summary">
                <div class="sync-summary-main"><span class="sync-health ${paused || (!latest && !running) ? 'muted' : 'ok'}">${icon(running ? '<path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 4v7h-7"/>' : '<path d="m5 12 4 4L19 6"/>', 17)}</span><div><div class="sync-summary-title">${summaryTitle}</div></div></div>
                <div class="sync-summary-facts"><div><span>云盘</span><b>${PROVIDERS[task.provider].name}</b></div><div><span>上次同步</span><b>${relativeTime(lastAt)}</b></div></div>
            </section>
            <section class="sync-metrics">
                <div class="sync-metric"><div class="sync-metric-top"><span>已同步文件</span><span class="sync-metric-ic blue">${icon('<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8l-6-6z"/><path d="M14 2v6h6"/>', 18)}</span></div><div class="sync-metric-value">${files}</div><div class="sync-metric-foot">当前索引中的文件</div></div>
                <div class="sync-metric"><div class="sync-metric-top"><span>上次上传</span><span class="sync-metric-ic green">${icon('<path d="M12 19V5M5 12l7-7 7 7"/>', 18)}</span></div><div class="sync-metric-value">${latest ? latest.uploaded : 0}</div><div class="sync-metric-foot">最近一次同步</div></div>
                <div class="sync-metric"><div class="sync-metric-top"><span>上次下载</span><span class="sync-metric-ic orange">${icon('<path d="M12 5v14M5 12l7 7 7-7"/>', 18)}</span></div><div class="sync-metric-value">${latest ? latest.downloaded : 0}</div><div class="sync-metric-foot">最近一次同步</div></div>
                <div class="sync-metric"><div class="sync-metric-top"><span>同步方向</span><span class="sync-metric-ic amber">${icon('<path d="M4 7h13l-3-3M20 17H7l3 3"/>', 18)}</span></div><div class="sync-metric-value">${MODE_META[normalizeMode(task.mode)].label}</div><div class="sync-metric-foot">${MODE_META[normalizeMode(task.mode)].dir}</div></div>
                </section>
            <div class="sync-columns">
                <div class="sync-col">
                    <section class="sync-card sync-progress-card">
                        <div class="sync-card-head"><span class="sync-card-title">同步进度</span><span class="pill ${busy ? 'warn' : (files ? 'green' : 'neutral')}">${cancelling ? '正在取消' : running ? '同步中' : (files ? '已就绪' : '未同步')}</span><span class="spacer"></span><span class="card-sub">${latest ? '最近一次同步' : '尚未同步'}</span>${runButton}</div>
                        <div class="sync-progress"><div class="sync-progress-track"><div class="sync-progress-fill ${busy && total === 0 ? 'is-indeterminate' : ''}" style="width:${percent}%"></div></div><span>${progressText}</span></div>
                        ${running && progress.current ? `<div class="sync-progress-current">${esc(progress.current)}</div>` : ''}
                        <div class="sync-card-body">
                            <div class="sync-info-row"><span>文档库</span><code>${esc(task.rootPath)}</code></div>
                            <div class="sync-info-row"><span>云盘目标</span><code>${esc(task.provider === 'webdav' ? (task.webdavUrl || '未设置') : (task.remote || '待设置'))}</code></div>
                            <div class="sync-info-row"><span>同步方向</span><b>${modeShort(task.mode)}</b></div>
                            <div class="sync-info-row"><span>忽略规则</span><b>${task.ignoreDirs.length} 个文件夹 · ${task.ignoreFiles.length} 个文件</b></div>
                        </div>
                    </section>
                    <section class="sync-card">
                        <div class="sync-card-head"><span class="sync-card-title">最近同步</span><span class="spacer"></span><button class="btn btn-success btn-sm" data-sync-tab="history">查看历史</button></div>
                        <div class="sync-card-body">
                            ${busy
                                ? `<div class="sync-last-run"><div><b>${done}</b><span>已处理文件</span></div><div class="sync-last-stats"><span>${progress.uploaded || 0}<small>上传</small></span><span>${progress.downloaded || 0}<small>下载</small></span><span>${progress.deleted || 0}<small>删除</small></span></div></div><div class="sync-last-note">${cancelling ? '正在取消同步…' : '同步进行中，完成后会显示具体文件。'}</div>`
                                : latest ? `<div class="sync-last-run"><div><b>${latest.uploaded + latest.downloaded}</b><span>个文件发生变化</span></div><div class="sync-last-stats"><span>${latest.uploaded}<small>上传</small></span><span>${latest.downloaded}<small>下载</small></span><span>${latest.deleted}<small>删除</small></span><span>${(latest.errors || []).length}<small>失败</small></span></div></div><div class="sync-last-note">${esc(recentSummary(latest))} · ${relativeTime(latest.finishedAt)}</div>
                                <div class="sync-recent-toolbar">
                                    <div class="sync-recent-filters">${[['all','全部'],['uploaded','上传'],['downloaded','下载'],['deleted','删除'],['error','失败']].map(([id,label]) => {
                                        const count = id === 'all' ? recentItems(latest).length : recentItems(latest).filter((i) => i.type === id).length;
                                        return `<button class="sync-recent-filter ${state.recentFilter === id ? 'active' : ''}" data-sync-act="recent-filter" data-filter="${id}">${label}${count ? ` <span>${count}</span>` : ''}</button>`;
                                    }).join('')}</div>
                                    <input class="sync-recent-search" id="sync-recent-search" value="${esc(state.recentSearch)}" placeholder="搜索文件或文件夹">
                                </div>
                                <div id="sync-recent-list">${recentListHtml(latest)}</div>`
                                : '<div class="sync-list-empty"><span>还没有同步记录</span><small>点击「立即同步」后，这里会显示结果摘要。</small></div>'}
                        </div>
                    </section>
                </div>
                <aside class="sync-col">
                    <section class="sync-card side-card">
                        <div class="side-title">连接账户 <span class="spacer"></span><button class="btn btn-success btn-sm" data-sync-act="settings">管理</button></div>
                        <div class="connection-row"><span class="ic">${providerIcon(task.provider, 24)}</span><div><div class="name">${PROVIDERS[task.provider].name}</div><div class="sub">${esc(task.account || (state.backendAuthorized ? '已授权' : '待授权'))}</div></div><span class="pill ${state.backendAuthorized ? 'sync' : 'warn'} end">${state.backendAuthorized ? '已授权' : '待授权'}</span></div>
                    </section>
                    <section class="sync-card side-card">
                        <div class="side-title">忽略规则 <span class="spacer"></span><button class="btn btn-success btn-sm" data-sync-act="settings">编辑</button></div>
                        <div class="sync-ignore-summary">
                            <div class="sync-ignore-summary-title">忽略文件夹 <span>${task.ignoreDirs.length}</span></div>
                            <div class="setting-tag-list">${ignoreTags(task.ignoreDirs)}</div>
                            <div class="sync-ignore-summary-title" style="margin-top:9px">忽略文件 <span>${task.ignoreFiles.length}</span></div>
                            <div class="setting-tag-list">${ignoreTags(task.ignoreFiles)}</div>
                        </div>
                        <div class="safety-line" style="margin-top:8px"><span class="ok">✓</span><span>首次同步不会自动删除</span></div>
                    </section>
                </aside>
            </div>
        </div>`;
    }

    function render() {
        if (!mounted || !root) return;
        let body;
        if (!state.rootPath) body = noRootPage();
        else if (!state.task) body = emptyPage();
        else if (!sameRoot(state.task.rootPath, state.rootPath)) body = mismatchPage();
        else if (state.tab === 'history') body = historyPage();
        else if (state.tab === 'settings') body = settingsPage();
        else body = overviewPageV2();
        const previewBanner = hasBackend
            ? ''
            : '<div class="notice info" style="margin:8px 0 0">当前页面没有检测到 Tauri 桌面端命令，云同步仅支持桌面应用。请从 mdgo 桌面端打开，而不是浏览器预览页面。</div>';
        root.innerHTML = `<div class="sync-page">${pageHeader()}${tabs()}${previewBanner}<div class="sync-tab-body">${body}</div></div>${dialog()}`;
    }

    // ─────────────────────────── 交互 ───────────────────────────

    function openAdd() {
        if (state.task) { notify('系统只允许一个同步任务，请编辑或解除现有任务', 'warning'); return; }
        if (!hasBackend) { notify('未检测到 Tauri 桌面端命令，请从 mdgo 桌面应用打开云同步', 'error'); return; }
        if (!state.rootPath) { notify('请先打开一个文档库', 'warning'); return; }
        resetTransientFlows();
        state.form = {
            provider: 'google',
            account: '',
            url: '',
            username: '',
            password: '',
            googleClientId: '',
            googleClientSecret: '',
            name: baseName(state.rootPath),
            remote: 'mdgo/' + baseName(state.rootPath),
            mode: 'local',
            ignoreDirs: state.defaults.dirs.slice(),
            ignoreFiles: state.defaults.files.slice(),
        };
        state.modalMode = 'create';
        state.modal = 'add';
        state.step = 1;
        render();
    }

    function openReset() {
        if (!state.task) { notify('尚未配置同步任务', 'warning'); return; }
        if (!hasBackend) { notify('未检测到 Tauri 桌面端命令，请从 mdgo 桌面应用打开云同步', 'error'); return; }
        if (state.backendStatus === 'running' || state.backendStatus === 'cancelling') {
            notify('同步正在运行，请先取消或等待完成后再修改设置', 'warning');
            return;
        }
        const task = state.task;
        resetTransientFlows();
        state.form = {
            provider: task.provider,
            account: task.account || '',
            url: task.webdavUrl || '',
            username: task.webdavUsername || '',
            password: '',
            googleClientId: task.googleClientId || '',
            googleClientSecret: '',
            name: task.name || baseName(task.rootPath),
            remote: task.remote || 'mdgo/' + baseName(task.rootPath),
            mode: normalizeMode(task.mode),
            ignoreDirs: (task.ignoreDirs || []).slice(),
            ignoreFiles: (task.ignoreFiles || []).slice(),
        };
        state.modalMode = 'reset';
        state.modal = 'add';
        state.step = 1;
        render();
    }

    function clearFormSecrets() {
        state.form.googleClientSecret = '';
        state.form.password = '';
    }

    function currentExec(token) {
        return state.exec && state.exec.token === token ? state.exec : null;
    }

    function closeModal() {
        if (state.exec) {
            abortWizardExecution();
            return;
        }
        clearFormSecrets();
        state.modal = '';
        render();
    }

    async function handleWizardAuthResult(auth) {
        if (auth.scope !== 'wizard') return;
        const exec = state.exec;
        if (!exec) {
            clearAuthState();
            return;
        }
        const token = exec.token;
        if (auth.state === 'success') {
            clearAuthState();
            if (!currentExec(token)) return;
            exec.authorized = true;
            exec.stage = 'starting';
            exec.errorStage = '';
            exec.error = '';
            render();
            await startWizardSync(token);
        } else {
            clearAuthState();
            if (!currentExec(token)) return;
            exec.stage = 'error';
            exec.errorStage = 'auth';
            exec.error = auth.message || 'Google 授权失败';
            render();
        }
    }

    async function startWizardAuth(exec) {
        if (!state.exec || state.exec.token !== exec.token) return;
        exec.authPerformed = true;
        exec.stage = 'authorizing';
        exec.errorStage = '';
        exec.error = '';
        render();
        await startGoogleAuthForTask(exec.taskId, 'wizard', false);
    }

    async function startWizardSync(token) {
        const exec = currentExec(token);
        if (!exec) return;
        if (!hasBackend) {
            exec.stage = 'error';
            exec.errorStage = 'start';
            exec.error = '未检测到 Tauri 桌面端命令';
            render();
            return;
        }
        exec.stage = 'starting';
        exec.errorStage = '';
        exec.error = '';
        render();
        try {
            await refreshBackend();
            if (!currentExec(token)) return;
            if (!state.task) {
                exec.stage = 'error';
                exec.errorStage = 'start';
                exec.error = '尚未创建同步任务';
                render();
                return;
            }
            if (exec.provider === 'google' && !state.backendAuthorized) {
                exec.stage = 'error';
                exec.errorStage = 'auth';
                exec.error = 'Google 授权尚未生效，请重新授权';
                render();
                return;
            }
            if (state.backendStatus === 'running' || state.backendStatus === 'cancelling') {
                finishWizardSuccess(token, false);
                return;
            }
            await invoke('sync_start');
            if (!currentExec(token)) {
                await refreshBackend();
                return;
            }
            finishWizardSuccess(token, true);
        } catch (e) {
            if (!currentExec(token)) return;
            exec.stage = 'error';
            exec.errorStage = 'start';
            exec.error = '开始同步失败：' + errorMessage(e);
            render();
        }
    }

    function finishWizardSuccess(token, notifySuccess) {
        const exec = currentExec(token);
        if (!exec) return;
        clearAuthState();
        state.exec = null;
        clearFormSecrets();
        state.modal = '';
        state.tab = 'overview';
        render();
        if (notifySuccess) {
            if (exec.provider === 'google' && exec.authPerformed) {
                notify(exec.wasReset ? 'Google 账号已连接，已开始同步' : 'Google 账号已连接，首次同步已开始', 'success');
            } else if (exec.wasReset) {
                notify('同步设置已保存，已开始同步', 'success');
            } else {
                notify('同步任务已创建，已开始同步', 'success');
            }
        }
        setTimeout(refreshBackend, 300);
        startSyncPolling();
    }

    function abortWizardExecution() {
        const exec = state.exec;
        if (!exec) return;
        if (exec.stage === 'saving' || exec.stage === 'starting') {
            notify(exec.stage === 'saving' ? '正在保存同步配置，请稍候…' : '正在启动同步，请稍候…', 'info');
            return;
        }
        const provider = exec.provider;
        const saved = exec.saved;
        const authorized = exec.authorized;
        const auth = state.auth && state.auth.scope === 'wizard' ? state.auth : null;
        if (auth) {
            stopAuthTimer(auth);
            if (auth.state === 'pending' && hasBackend && auth.taskId) {
                invoke('sync_google_auth_cancel', { taskId: auth.taskId }).catch(() => {});
            }
            state.auth = null;
        }
        state.exec = null;
        clearFormSecrets();
        state.modal = '';
        render();
        if (saved && provider === 'google' && !authorized) {
            notify('同步配置已保存，稍后可在概览页继续授权', 'info');
        }
    }

    function returnToWizardEdit(step) {
        const exec = state.exec;
        if (!exec || exec.stage === 'saving') return;
        const auth = state.auth && state.auth.scope === 'wizard' ? state.auth : null;
        if (auth) {
            stopAuthTimer(auth);
            if (auth.state === 'pending' && hasBackend && auth.taskId) {
                invoke('sync_google_auth_cancel', { taskId: auth.taskId }).catch(() => {});
            }
            state.auth = null;
        }
        const error = exec.error || '';
        state.exec = null;
        state.step = step || 4;
        render();
        if (error) notify(error, 'error');
    }

    function retryWizardAuth() {
        const exec = state.exec;
        if (!exec || !exec.saved) return;
        if (state.auth) {
            stopAuthTimer(state.auth);
            if (state.auth.state === 'pending' && hasBackend && state.auth.taskId) {
                invoke('sync_google_auth_cancel', { taskId: state.auth.taskId }).catch(() => {});
            }
            state.auth = null;
        }
        startWizardAuth(exec);
    }

    function retryWizardStart() {
        const exec = state.exec;
        if (!exec || !exec.saved) return;
        startWizardSync(exec.token);
    }

    function laterAfterWizardError() {
        const exec = state.exec;
        if (!exec) return;
        if (exec.stage === 'saving') {
            notify('正在保存同步配置，请稍候…', 'info');
            return;
        }
        if (state.auth && state.auth.scope === 'wizard' && state.auth.state === 'pending') return;
        const provider = exec.provider;
        const saved = exec.saved;
        const authorized = exec.authorized || state.backendAuthorized;
        state.exec = null;
        clearAuthState();
        clearFormSecrets();
        state.modal = '';
        render();
        if (saved && provider === 'google' && !authorized) {
            notify('同步配置已保存，稍后可在概览页继续授权', 'info');
        }
    }

    function validateWizardBeforeSave() {
        const f = state.form;
        const isReset = state.modalMode === 'reset';
        if (f.provider === 'google') {
            const id = String(f.googleClientId || '').trim();
            if (!id) {
                notify('请填写 Google OAuth Client ID', 'warning');
                state.step = 2;
                updateDialog();
                return false;
            }
            const secret = String(f.googleClientSecret || '').trim();
            const taskGoogleId = state.task && state.task.provider === 'google'
                ? String(state.task.googleClientId || '').trim() : '';
            const clientChanged = isReset && taskGoogleId !== id;
            if (!secret && (!isReset || clientChanged)) {
                notify('请填写 Google OAuth Client Secret', 'warning');
                state.step = 2;
                updateDialog();
                return false;
            }
        } else {
            if (!String(f.url || '').trim()) {
                notify('请填写 WebDAV 地址', 'warning');
                state.step = 2;
                updateDialog();
                return false;
            }
            if (!String(f.username || '').trim()) {
                notify('请填写 WebDAV 用户名', 'warning');
                state.step = 2;
                updateDialog();
                return false;
            }
            const sameWebdavTask = isReset && state.task && state.task.provider === 'webdav';
            if (!String(f.password || '').trim() && !sameWebdavTask) {
                notify('请填写 WebDAV 密码', 'warning');
                state.step = 2;
                updateDialog();
                return false;
            }
        }
        if (!String(f.remote || '').trim()) {
            notify('请填写云端文件夹', 'warning');
            state.step = 3;
            updateDialog();
            return false;
        }
        return true;
    }

    async function createTask() {
        if (state.modalMode !== 'reset' && state.task) { notify('系统只允许一个同步任务', 'warning'); return; }
        if (!hasBackend) { notify('未检测到 Tauri 桌面端命令，请从 mdgo 桌面应用打开云同步', 'error'); return; }
        if (!state.rootPath) { notify('请先打开一个文档库', 'warning'); return; }
        if (state.exec) return;
        if (!validateWizardBeforeSave()) return;
        const f = state.form;
        const wasReset = state.modalMode === 'reset';
        const token = ++execSeq;
        const exec = {
            token,
            provider: f.provider,
            taskId: wasReset && state.task ? state.task.id : '',
            stage: 'saving',
            saved: false,
            authorized: false,
            authPerformed: false,
            wasReset,
            errorStage: '',
            error: '',
        };
        state.exec = exec;
        render();
        const input = {
            root_path: state.rootPath,
            name: f.name,
            provider: f.provider,
            account: f.provider === 'google' ? f.account : f.username,
            remote_root: f.remote || ('mdgo/' + baseName(state.rootPath)),
            webdav_url: f.url,
            webdav_username: f.username,
            webdav_password: f.password,
            google_client_id: f.googleClientId,
            google_client_secret: f.googleClientSecret,
            ignore_dirs: uniq(f.ignoreDirs),
            ignore_files: uniq(f.ignoreFiles),
            mode: f.mode,
        };
        try {
            const command = wasReset ? 'sync_reconfigure_task' : 'sync_create_task';
            const snapshot = await invoke(command, { input });
            if (!currentExec(token)) {
                if (snapshot) {
                    applyBackendSnapshot(snapshot);
                    render();
                } else {
                    await refreshBackend();
                }
                return;
            }
            if (snapshot) applyBackendSnapshot(snapshot);
            else await refreshBackend();
            if (!currentExec(token)) return;
            const task = state.task;
            if (!task) {
                exec.stage = 'error';
                exec.errorStage = 'save';
                exec.error = '保存后未读取到同步任务';
                render();
                return;
            }
            exec.saved = true;
            exec.taskId = task.id;
            exec.authorized = !!state.backendAuthorized;
            state.modalMode = 'reset';
            if (exec.provider === 'google' && !exec.authorized) {
                await startWizardAuth(exec);
            } else {
                await startWizardSync(token);
            }
        } catch (e) {
            if (!currentExec(token)) {
                await refreshBackend();
                return;
            }
            exec.stage = 'error';
            exec.errorStage = 'save';
            exec.error = '保存同步任务失败：' + errorMessage(e);
            render();
        }
    }

    async function addIgnore(target, kind, inputId) {
        const input = document.getElementById(inputId);
        if (!input) return;
        const value = input.value.trim();
        if (!value) return;
        const source = target === 'form' ? state.form : state.task;
        if (!source) return;
        const key = kind === 'dirs' ? 'ignoreDirs' : 'ignoreFiles';
        source[key] = uniq([...(source[key] || []), value]);
        if (target === 'form') { updateDialog(); return; }
        if (hasBackend) {
            try {
                await invoke('sync_update_task', { input: { ignore_dirs: source.ignoreDirs, ignore_files: source.ignoreFiles } });
                await refreshBackend();
            } catch (e) {
                notify('保存忽略规则失败：' + (e && e.message ? e.message : e), 'error');
            }
            return;
        }
        saveState();
        render();
    }

    async function removeIgnore(target, kind, value) {
        const source = target === 'form' ? state.form : state.task;
        if (!source) return;
        const key = kind === 'dirs' ? 'ignoreDirs' : 'ignoreFiles';
        source[key] = (source[key] || []).filter((v) => v !== value);
        if (target === 'form') { updateDialog(); return; }
        if (hasBackend) {
            try {
                await invoke('sync_update_task', { input: { ignore_dirs: source.ignoreDirs, ignore_files: source.ignoreFiles } });
                await refreshBackend();
            } catch (e) {
                notify('保存忽略规则失败：' + (e && e.message ? e.message : e), 'error');
            }
            return;
        }
        saveState();
        render();
    }

    async function clearIgnores() {
        if (!state.task) return;
        if (!await confirmInPage('清空忽略规则', '清空同步任务的全部忽略规则？之后将按空白规则同步。')) return;
        state.task.ignoreDirs = [];
        state.task.ignoreFiles = [];
        if (hasBackend) {
            try {
                await invoke('sync_update_task', { input: { ignore_dirs: [], ignore_files: [] } });
                await refreshBackend();
                notify('忽略规则已清空', 'success');
            } catch (e) {
                notify('清空忽略规则失败：' + (e && e.message ? e.message : e), 'error');
            }
        } else {
            saveState();
            render();
        }
    }

    async function removeTask() {
        if (!state.task) return;
        if (!await confirmInPage('解除同步任务', '解除同步任务只会删除同步配置，不会删除本地或云端文件。继续？')) return;
        if (hasBackend) {
            try {
                await invoke('sync_remove_task');
                state.modal = '';
                await refreshBackend();
                notify('同步任务已解除');
            } catch (e) {
                notify('解除同步失败：' + (e && e.message ? e.message : e), 'error');
            }
            return;
        }
        state.task = null;
        state.modal = '';
        saveState();
        render();
        notify('同步任务已解除');
    }

    async function rebindTask() {
        if (!state.task || !state.rootPath) return;
        if (!await confirmInPage('重新绑定文档库', '将系统同步任务重新绑定到当前文档库？原文档库的同步配置会被替换，但不会删除任何文件。')) return;
        if (hasBackend) {
            try {
                await invoke('sync_rebind_task', { rootPath: state.rootPath });
                await refreshBackend();
                notify('同步任务已绑定到当前文档库', 'success');
            } catch (e) {
                notify('重新绑定失败：' + (e && e.message ? e.message : e), 'error');
            }
            return;
        }
        state.task.rootPath = state.rootPath;
        state.task.name = baseName(state.rootPath);
        state.task.remote = state.task.remote || ('mdgo/' + baseName(state.rootPath));
        saveState();
        render();
        notify('同步任务已绑定到当前文档库', 'success');
    }

    function startSyncPolling() {
        // 事件监听不可靠时也能刷新进度和历史：轮询到本轮结束（最多 10 分钟）。
        let polls = 0;
        const poll = setInterval(async () => {
            polls += 1;
            if (!mounted || polls > 600) { clearInterval(poll); return; }
            await refreshBackend();
            if (state.backendStatus !== 'running' && state.backendStatus !== 'cancelling' && polls > 3) clearInterval(poll);
        }, 1200);
    }

    async function startSync() {
        if (syncStarting) return;
        if (hasBackend && (state.backendStatus === 'running' || state.backendStatus === 'cancelling')) return;
        if (hasBackend) {
            syncStarting = true;
            console.info('[云同步] 正在请求开始同步');
            state.backendStatus = 'running';
            state.progress = { phase: 'starting', done: 0, total: 0, current: '正在启动同步…' };
            render();
            try {
                if (typeof markSyncOperationRequestedForRecord === 'function') {
                    markSyncOperationRequestedForRecord();
                }
                await invoke('sync_start');
                notify('同步已开始', 'success');
                setTimeout(refreshBackend, 300);
                startSyncPolling();
            } catch (e) {
                console.error('[云同步] 开始同步失败', e);
                if (typeof clearSyncOperationRequestedForRecord === 'function') {
                    clearSyncOperationRequestedForRecord();
                }
                recordSyncOperation('启动失败 · ' + ((e && (e.message || e)) || e || '未知错误'));
                await refreshBackend();
                notify('启动同步失败：' + (e && e.message ? e.message : e), 'error');
            } finally {
                setTimeout(() => { syncStarting = false; }, 800);
            }
            return;
        }
        notify('同步服务尚未接入', 'warning');
    }

    async function startSyncFromAuth() {
        if (!hasBackend || !state.task) return;
        if (state.backendStatus === 'running' || state.backendStatus === 'cancelling') return;
        try {
            if (typeof markSyncOperationRequestedForRecord === 'function') {
                markSyncOperationRequestedForRecord();
            }
            await invoke('sync_start');
            notify('Google 授权成功，已开始同步', 'success');
            setTimeout(refreshBackend, 300);
            startSyncPolling();
        } catch (e) {
            if (typeof clearSyncOperationRequestedForRecord === 'function') {
                clearSyncOperationRequestedForRecord();
            }
            recordSyncOperation('启动失败 · ' + errorMessage(e));
            await refreshBackend();
            notify('Google 授权成功，但开始同步失败：' + errorMessage(e), 'error');
        }
    }

    async function cancelSync() {
        if (!hasBackend) return;
        console.info('[云同步] 正在请求取消同步');
        state.backendStatus = 'cancelling';
        state.backendMessage = '正在取消同步…';
        render();
        try {
            await invoke('sync_cancel');
            notify('正在取消同步…', 'info');
            let polls = 0;
            const poll = setInterval(async () => {
                polls += 1;
                if (!mounted || polls > 60) { clearInterval(poll); return; }
                await refreshBackend();
                if (state.backendStatus !== 'running' && state.backendStatus !== 'cancelling') clearInterval(poll);
            }, 800);
        } catch (e) {
            await refreshBackend();
            notify('取消失败：' + (e && e.message ? e.message : e), 'error');
        }
    }

    async function setPaused(paused) {        if (!state.task) return;
        if (hasBackend) {
            try {
                await invoke('sync_update_task', { input: { paused } });
                await refreshBackend();
            } catch (e) {
                notify('更新同步状态失败：' + (e && e.message ? e.message : e), 'error');
            }
            return;
        }
        state.task.paused = paused;
        saveState();
        render();
    }

    async function authGoogle() {
        const task = state.task;
        if (!task || task.provider !== 'google') return;
        if (!hasBackend) {
            notify('未检测到 Tauri 桌面端命令：请从 mdgo 桌面应用运行，不要使用浏览器预览页面', 'error');
            return;
        }
        const active = authForTask(task.id);
        if (active && active.state === 'pending') {
            await reopenGoogleAuth();
            return;
        }
        const autoStart = (!state.backendAuthorized || isGoogleAuthFailure()) && !task.paused;
        await startGoogleAuthForTask(task.id, 'settings', autoStart);
    }

    async function handleAuthCancel() {
        if (state.exec && state.auth && state.auth.scope === 'wizard') {
            abortWizardExecution();
            return;
        }
        await cancelGoogleAuthFlow();
    }

    async function retryCurrentAuth() {
        const auth = state.auth;
        if (!auth) return;
        if (state.exec && auth.scope === 'wizard') {
            retryWizardAuth();
            return;
        }
        await startGoogleAuthForTask(auth.taskId, 'settings', auth.autoStart);
    }

    async function openGoogleDrive() {
        const task = state.task;
        if (!task || task.provider !== 'google') return;
        if (!hasBackend) {
            notify('未检测到 Tauri 桌面端命令：请从 mdgo 桌面应用运行', 'error');
            return;
        }
        if (!state.backendAuthorized) {
            notify('请先完成 Google 授权', 'warning');
            return;
        }
        const active = authForTask(task.id);
        if (active && active.state === 'pending') return;
        try {
            const link = await invoke('sync_google_drive_link');
            const url = link && link.url;
            if (!url) throw new Error('未获取到 Google Drive 地址');
            const ok = await openExternalUrl(url);
            if (!ok) {
                notify('无法打开浏览器，请重试', 'error');
                return;
            }
            if (link.exact === false) {
                notify('尚未首次同步或无法定位云端文件夹，已打开 Google Drive 首页', 'info');
            }
        } catch (e) {
            notify('打开云盘失败：' + errorMessage(e), 'error');
        }
    }

    /** 设置页：切换同步方向（立即保存；后端会重置同步索引，避免旧方向记录误删） */
    async function setMode(mode) {
        if (!state.task) return;
        const next = normalizeMode(mode);
        if (state.task.mode === next) return;
        if (!hasBackend) {
            state.task.mode = next;
            saveState();
            render();
            notify('同步方向已切换为' + MODE_META[next].label, 'success');
            return;
        }
        try {
            await invoke('sync_update_task', { input: { mode: next } });
            await refreshBackend();
            notify('同步方向已切换为' + MODE_META[next].label + '（已重置同步索引，下次同步只复制不删除）', 'success');
        } catch (e) {
            notify('切换同步方向失败：' + (e && e.message ? e.message : e), 'error');
        }
    }

    function onClick(event) {
        const close = event.target.closest('[data-sync-close]');
        if (close && event.target === close) { closeModal(); return; }
        const tab = event.target.closest('[data-sync-tab]');
        if (tab && root.contains(tab)) {
            state.tab = tab.getAttribute('data-sync-tab');
            render();
            return;
        }
        const action = event.target.closest('[data-sync-act]');
        if (!action || !root.contains(action)) return;
        const act = action.getAttribute('data-sync-act');
        switch (act) {
            case 'add': openAdd(); break;
            case 'reset': openReset(); break;
            case 'close': closeModal(); break;
            case 'pick-provider': state.form.provider = action.getAttribute('data-provider'); updateDialog(); break;
            case 'recent-filter': state.recentFilter = action.getAttribute('data-filter') || 'all'; state.recentLimit = 20; render(); break;
            case 'recent-more': state.recentLimit += 20; updateRecentList(); break;
            case 'step-next': if (state.step < 4) { state.step += 1; updateDialog(); } break;
            case 'step-back': if (state.step > 1) { state.step -= 1; updateDialog(); } break;
            case 'mode': state.form.mode = normalizeMode(action.getAttribute('data-mode')); updateDialog(); break;
            case 'set-mode': setMode(action.getAttribute('data-mode')); break;
            case 'create-task': createTask(); break;
            case 'run': startSync(); break;
            case 'cancel': cancelSync(); break;
            case 'google-auth': authGoogle(); break;
            case 'open-drive': openGoogleDrive(); break;
            case 'auth-reopen': reopenGoogleAuth(); break;
            case 'auth-cancel': handleAuthCancel(); break;
            case 'auth-retry': retryCurrentAuth(); break;
            case 'exec-retry-auth': retryWizardAuth(); break;
            case 'exec-back-auth': returnToWizardEdit(2); break;
            case 'exec-back-save': returnToWizardEdit(4); break;
            case 'exec-retry-start': retryWizardStart(); break;
            case 'exec-later': laterAfterWizardError(); break;
            case 'toggle-pause': if (state.task) setPaused(!state.task.paused); break;
            case 'settings': state.tab = 'settings'; render(); break;
            case 'clear-ignores': clearIgnores(); break;
            case 'remove-task': removeTask(); break;
            case 'rebind': rebindTask(); break;
            case 'add-ignore': addIgnore(action.getAttribute('data-target'), action.getAttribute('data-kind'), action.getAttribute('data-input')); break;
            case 'remove-ignore': removeIgnore(action.getAttribute('data-target'), action.getAttribute('data-kind'), action.getAttribute('data-value')); break;
            default: break;
        }
    }

    function onInput(event) {
        const id = event.target.id;
        if (!id || !root.contains(event.target)) return;
        if (id === 'sync-recent-search') {
            state.recentSearch = event.target.value;
            state.recentLimit = 20;
            updateRecentList();
            return;
        }
        const map = {
            'sync-google-account': 'account',
            'sync-google-client-id': 'googleClientId',
            'sync-google-client-secret': 'googleClientSecret',
            'sync-webdav-url': 'url',
            'sync-webdav-user': 'username',
            'sync-webdav-pass': 'password',
            'sync-remote': 'remote',
            'sync-name': 'name',
        };
        if (map[id]) state.form[map[id]] = event.target.value;
    }

    // ─────────────────────────── 生命周期 ───────────────────────────

    async function mount(container, options) {
        if (!container) return;
        const opts = options || {};
        const nextRoot = String(opts.rootPath || '');
        // 同一页面重复挂载且知识库未变化时直接复用；知识库变化则重建状态
        if (mounted && root === container && sameRoot(state.rootPath, nextRoot)) return;
        destroy();
        root = container;
        mounted = true;
        root.classList.add('sync-view');
        root.style.display = 'block';
        if (!sameRoot(state.rootPath, nextRoot)) {
            // 切换知识库：先清掉上一库的运行时快照，等待后端按新库重新下发
            state.tab = 'overview';
            state.task = null;
            state.backend = null;
            state.backendStatus = '';
            state.backendMessage = '';
            state.backendHistory = [];
            state.backendFiles = 0;
            state.backendAuthorized = false;
            state.progress = null;
            state.modal = '';
        }
        state.rootPath = nextRoot;
        state.defaults.dirs = uniq(Array.isArray(opts.ignoreDirs) && opts.ignoreDirs.length ? opts.ignoreDirs : FALLBACK_IGNORE_DIRS);
        state.defaults.files = uniq(Array.isArray(opts.ignoreFiles) && opts.ignoreFiles.length ? opts.ignoreFiles : FALLBACK_IGNORE_FILES);
        root.addEventListener('click', onClick);
        root.addEventListener('input', onInput);
        if (hasBackend) {
            await setupBackendEvents();
            if (state.rootPath) await refreshBackend();
            else render();
        } else {
            loadState();
            if (state.task) {
                if (!state.task.ignoreDirs || !state.task.ignoreDirs.length) state.task.ignoreDirs = state.defaults.dirs.slice();
                if (!state.task.ignoreFiles || !state.task.ignoreFiles.length) state.task.ignoreFiles = state.defaults.files.slice();
            }
            render();
        }
    }

    function destroy() {
        mounted = false;
        resetTransientFlows();
        if (progressTimer) { clearTimeout(progressTimer); progressTimer = null; }
        if (unlistenState) { try { unlistenState(); } catch (e) {} unlistenState = null; }
        if (unlistenProgress) { try { unlistenProgress(); } catch (e) {} unlistenProgress = null; }
        // 切库时清空运行时状态，避免下次 mount 时短暂显示上一库的路径/任务
        state.task = null;
        state.backend = null;
        state.backendStatus = '';
        state.backendMessage = '';
        state.backendHistory = [];
        state.backendFiles = 0;
        state.backendAuthorized = false;
        state.progress = null;
        state.rootPath = '';
        if (root) {
            root.removeEventListener('click', onClick);
            root.removeEventListener('input', onInput);
            root.innerHTML = '';
        }
        root = null;
    }

    window.syncApp = {
        version: VERSION,
        mount,
        destroy,
        isMounted: () => mounted,
    };
})();
