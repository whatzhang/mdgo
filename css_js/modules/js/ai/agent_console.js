/**
 * Agent 控制台 v2：目标 / 任务 / Workflow。
 *
 * 约定：
 * - 所有业务读写都通过 Tauri invoke 完成，本文件不直接改后端状态。
 * - 目标、任务都绑定“当前项目 + 当前会话”；Workflow 草稿是本地全局草稿，运行绑定当前会话。
 * - 每次异步结果写回前都校验 generation / scope / 请求序号，避免关闭重开或切换会话时旧结果污染界面。
 * - 任务列表轮询只做局部更新，不重建搜索框、筛选按钮或续跑输入框；续跑不乐观插入假任务。
 * - 背景会话目标条保持原行为：编辑走页面内输入框（inputInPage），完成态按钮不隐藏。
 */
(function () {
    'use strict';

    const GOAL_STATUS = {
        active: '进行中',
        paused: '已暂停',
        completed: '已完成',
        blocked: '已阻塞',
    };
    const TASK_STATUS = {
        running: '运行中',
        completed: '已完成',
        failed: '失败',
        interrupted: '已中断',
        pending: '等待',
        cancelled: '已取消',
    };
    const WF_STATUS = {
        running: '运行中',
        completed: '完成',
        failed: '失败',
        pending: '等待',
        cancelled: '已取消',
    };
    const ICONS = {
        goal: '<circle cx="12" cy="12" r="7"/><circle cx="12" cy="12" r="2.2"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3"/>',
        tasks: '<rect x="4" y="4" width="16" height="16" rx="3"/><path d="m8 9 1.6 1.6L13 7.8M8 15l1.6 1.6L13 13.8"/>',
        workflow: '<circle cx="5" cy="6" r="2"/><circle cx="19" cy="6" r="2"/><circle cx="12" cy="18" r="2"/><path d="M7 6h10M6.7 7.7 10.6 16M17.3 7.7 13.4 16"/>',
        x: '<path d="m6 6 12 12M18 6 6 18"/>',
        check: '<path d="m5 12 4 4L19 6"/>',
        alert: '<path d="M12 4 3.5 19h17z"/><path d="M12 9v4M12 16.6v.4"/>',
        arrowRight: '<path d="M4 12h15M14 7l5 5-5 5"/>',
        play: '<path d="M8 5.5v13l10-6.5z"/>',
        stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
        pause: '<path d="M9 5v14M15 5v14"/>',
        edit: '<path d="M4 20h4l10.5-10.5a2.1 2.1 0 0 0-3-3L5 17z"/><path d="m13 7 4 4"/>',
        plus: '<path d="M12 5v14M5 12h14"/>',
        search: '<circle cx="11" cy="11" r="6.5"/><path d="m16 16 4 4"/>',
        copy: '<rect x="8" y="8" width="11" height="11" rx="2"/><path d="M16 8V5a1 1 0 0 0-1-1H5a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h3"/>',
        shield: '<path d="M12 3 5 6v5c0 4.4 2.9 8.2 7 10 4.1-1.8 7-5.6 7-10V6z"/><path d="m9 12 2 2 4-4"/>',
        parallel: '<path d="M5 6h6M5 12h10M5 18h6"/><path d="m16 5 3 3-3 3M18 14l3 3-3 3"/>',
        message: '<path d="M4 5h16v11H8l-4 3z"/>',
        clock: '<circle cx="12" cy="12" r="8"/><path d="M12 7v5l3 2"/>',
        session: '<rect x="4" y="5" width="16" height="14" rx="3"/><path d="M8 10h8M8 14h5"/>',
        agent: '<path d="M12 3 5 6v5c0 4.4 2.9 8.2 7 10 4.1-1.8 7-5.6 7-10V6z"/><path d="M9 12h6M12 9v6"/>',
        file: '<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v5h5"/>',
    };

    const TASK_POLL_MS = 2000;
    const FOLLOWUP_POLL_MS = 450;
    const MAX_TASK_ROWS = 200;
    const WORKFLOW_DRAFT_KEY = 'mdgo_workflow_draft_v1';
    const WORKFLOW_TEMPLATES = {
        research: {
            name: '资料调研',
            phases: [
                { name: '并行收集', tasks: ['收集主题背景与关键事实', '收集反方观点与风险'] },
                { name: '交叉验证', tasks: ['核对关键事实与来源', '补充遗漏信息'] },
                { name: '汇总', tasks: ['输出结构化调研结论'] },
            ],
        },
        review: {
            name: '代码审查',
            phases: [
                { name: '并行检查', tasks: ['检查逻辑与边界条件', '检查错误处理与资源释放'] },
                { name: '汇总', tasks: ['按严重级别输出审查意见'] },
            ],
        },
        compare: {
            name: '方案对比',
            phases: [
                { name: '并行评估', tasks: ['评估方案 A', '评估方案 B'] },
                { name: '汇总', tasks: ['对比优缺点并给出建议'] },
            ],
        },
    };

    function clone(value) { return JSON.parse(JSON.stringify(value)); }
    function icon(name, cls) {
        return '<svg class="' + (cls || '') + '" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + (ICONS[name] || ICONS.message) + '</svg>';
    }
    function esc(value) {
        return String(value == null ? '' : value).replace(/[&<>"']/g, (m) => ({
            '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
        }[m]));
    }
    function fmtTime(sec) {
        if (!sec) return '';
        const d = new Date(Number(sec) * 1000);
        const pad = (n) => String(n).padStart(2, '0');
        return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
    }
    function shortId(id) {
        const s = String(id || '');
        return s.length > 20 ? s.slice(0, 18) + '…' : s;
    }
    function clamp(n, min, max) { return Math.min(max, Math.max(min, n)); }
    function errText(err) {
        if (err == null) return '未知错误';
        if (typeof err === 'string') return err;
        if (err.message) return String(err.message);
        try { return JSON.stringify(err); } catch (_) { return String(err); }
    }
    function notify(text, type, duration, options) {
        const t = type || 'info';
        try {
            if (window.Notify && typeof window.Notify.show === 'function') {
                window.Notify.show(text, t, duration || 3500, options || {});
                return;
            }
            if (typeof window.showNotification === 'function') {
                window.showNotification(text, t, duration || 3500);
                return;
            }
        } catch (_) { /* 通知失败不影响业务 */ }
        console.log('[agent-console]', text);
    }

    // ── Workflow 草稿 ────────────────────────────────────────────────
    function defaultWorkflowSpec() { return clone(WORKFLOW_TEMPLATES.research); }
    function normalizeWorkflowSpec(raw) {
        if (!raw || typeof raw !== 'object' || !Array.isArray(raw.phases)) return null;
        const phases = raw.phases.slice(0, 5).map((p, i) => {
            if (!p || typeof p !== 'object') return { name: `阶段 ${i + 1}`, tasks: [''] };
            let tasks = [];
            if (Array.isArray(p.tasks)) {
                tasks = p.tasks.slice(0, 4).map((t) => (t == null ? '' : String(t)));
            }
            if (!tasks.length) tasks = [''];
            return {
                name: typeof p.name === 'string' ? p.name : String(p.name || ''),
                tasks,
            };
        });
        if (!phases.length) return null;
        return { name: typeof raw.name === 'string' ? raw.name : String(raw.name || ''), phases };
    }
    function loadWorkflowDraft() {
        try {
            const rawText = localStorage.getItem(WORKFLOW_DRAFT_KEY);
            if (!rawText) return defaultWorkflowSpec();
            const spec = normalizeWorkflowSpec(JSON.parse(rawText));
            if (spec) return spec;
        } catch (_) { /* 损坏或无权访问时回退默认模板 */ }
        return defaultWorkflowSpec();
    }
    function saveWorkflowDraft() {
        let ok = true;
        try {
            localStorage.setItem(WORKFLOW_DRAFT_KEY, JSON.stringify(state.workflow));
        } catch (_) {
            ok = false;
        }
        state.workflowSaveOk = ok;
        updateWorkflowSavedIndicator();
        return ok;
    }
    function updateWorkflowSavedIndicator() {
        const el = document.getElementById('acWfSaved');
        if (!el) return;
        if (state.workflowSaveOk) {
            el.className = 'ac-wf-saved';
            el.title = '草稿保存在本地，跨会话沿用；运行任务作用于当前会话';
            el.innerHTML = icon('check') + '草稿已自动保存';
        } else {
            el.className = 'ac-wf-saved bad';
            el.title = '浏览器本地存储不可用，草稿不会在重启后保留';
            el.innerHTML = icon('alert') + '草稿未能保存到本地';
        }
    }
    function freshFollowup() {
        return {
            open: false,
            draft: '',
            submitting: false,
            sourceId: null,
            childId: null,
            pending: new Set(),
            token: 0,
            waitingAfterResult: false,
            resultNotified: false,
            listFailures: 0,
        };
    }

    const state = {
        view: 'goal',
        modalOpen: false,
        returnFocusEl: null,
        generation: 0,
        reqSeq: { goal: 0, tasks: 0 },
        // 目标
        goal: null,
        plan: null,
        todo: [],
        goalLoaded: false,
        planLoaded: false,
        todoLoaded: false,
        goalError: '',
        planError: '',
        todoError: '',
        goalBusy: '',
        goalActionBusy: '',
        goalCreateDraft: { objective: '', rounds: '10' },
        goalEditDraft: null,
        goalCreateFlow: null,
        goalViewSig: '',
        // 任务
        tasks: [],
        tasksLoaded: false,
        tasksError: '',
        taskFilter: 'all',
        taskQuery: '',
        selectedTaskId: null,
        taskListSig: '',
        taskDetailSig: '',
        taskFilterSig: '',
        followup: freshFollowup(),
        followupSeq: 0,
        interruptingId: null,
        // Workflow
        workflow: loadWorkflowDraft(),
        workflowTemplateKey: '',
        workflowSaveOk: true,
        // UI / 轮询
        tabsSig: '',
        contextSig: '',
        pollTimer: null,
        polling: false,
        pollAgain: false,
    };

    // 当前运行中的 Workflow（全局单活跃运行；终止后保留结果直到草稿被编辑）
    let activeRun = null;

    // ── 基础环境访问 ────────────────────────────────────────────────
    const scope = { key: '', sid: '', dir: '', agent: false };

    function currentSid() {
        try {
            if (typeof currentSessionId !== 'undefined' && currentSessionId) return String(currentSessionId);
        } catch (_) { /* ignore */ }
        return typeof window.currentSessionId === 'string' ? window.currentSessionId : '';
    }
    function currentDir() {
        try {
            if (typeof currentRootPath !== 'undefined' && currentRootPath) return String(currentRootPath);
        } catch (_) { /* ignore */ }
        return typeof window.currentRootPath === 'string' ? window.currentRootPath : '';
    }
    function isAgentMode() {
        try {
            return typeof chatMode === 'undefined' || chatMode === 'rag';
        } catch (_) { return true; }
    }
    function scopeKeyOf(s) {
        return String(s.sid || '') + '\u0000' + String(s.dir || '') + '\u0000' + (s.agent ? 'agent' : 'chat');
    }
    function captureScope() {
        const s = { sid: currentSid(), dir: currentDir(), agent: isAgentMode() };
        s.key = scopeKeyOf(s);
        return s;
    }
    function applyScopeFromContext() {
        const s = captureScope();
        scope.key = s.key;
        scope.sid = s.sid;
        scope.dir = s.dir;
        scope.agent = s.agent;
    }
    function isTauriRuntime() {
        return !!(window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function');
    }
    function invoke(cmd, args) {
        if (!isTauriRuntime()) return Promise.reject(new Error('当前环境不支持 Tauri 调用'));
        return window.__TAURI__.core.invoke(cmd, args || {});
    }
    function inputInPage(title, defaultValue) {
        return new Promise((resolve) => {
            if (typeof window.showInputModal !== 'function') {
                notify('当前环境无法显示输入弹窗', 'error');
                resolve(null);
                return;
            }
            window.showInputModal(title, defaultValue == null ? '' : String(defaultValue),
                (value) => resolve(value), () => resolve(null));
        });
    }
    function sessionTitleById(sid) {
        if (!sid) return '';
        try {
            if (typeof chatSessions !== 'undefined' && Array.isArray(chatSessions)) {
                const found = chatSessions.find((s) => s && s.id === sid);
                if (found && found.title) return String(found.title);
            }
        } catch (_) { /* ignore */ }
        return '';
    }
    function sessionDisplayName(sid) {
        if (!sid) return '原会话';
        return sessionTitleById(sid) || ('会话 ' + shortId(String(sid)));
    }
    function switchToSourceSession(sid) {
        if (!sid) return;
        try {
            if (typeof window.switchChatSession === 'function') {
                const result = window.switchChatSession(sid);
                if (result && typeof result.catch === 'function') result.catch(() => {});
                return;
            }
        } catch (_) { /* 回落到宿主入口 */ }
        try {
            if (window.__mdgoHost && typeof window.__mdgoHost.openChatSession === 'function') {
                const result = window.__mdgoHost.openChatSession(sid);
                if (result && typeof result.catch === 'function') result.catch(() => {});
            }
        } catch (_) { /* 通知点击失败不影响业务 */ }
    }
    // 后台结果通知：当前会话直接显示；切到其它会话或关闭控制台后必须标明来源会话，
    // 并允许点击通知切回发起任务的会话，避免把旧会话结果误报成当前会话任务。
    function notifySessionResult(sid, text, type) {
        const sameContext = !!sid && state.modalOpen && currentSid() === sid;
        const label = sessionDisplayName(sid);
        const finalText = sameContext ? text : `来源会话「${label}」：${text}`;
        const options = sid ? {
            sourceSessionId: sid,
            sourceSessionTitle: label,
            onClick: () => switchToSourceSession(sid),
        } : null;
        notify(finalText, type, sameContext ? undefined : 6000, options || undefined);
    }

    function beginRequest(kind) {
        state.reqSeq[kind] = (state.reqSeq[kind] || 0) + 1;
        return { seq: state.reqSeq[kind], gen: state.generation, scopeKey: scope.key };
    }
    function isLatestRequest(kind, req) {
        return state.modalOpen
            && req.gen === state.generation
            && req.scopeKey === scope.key
            && req.seq === state.reqSeq[kind];
    }
    function captureOp() {
        return { gen: state.generation, scopeKey: scope.key, sid: scope.sid, dir: scope.dir };
    }
    function isCurrentOp(op) {
        return state.modalOpen && op.gen === state.generation && op.scopeKey === scope.key;
    }
    function currentScopeRun() {
        return activeRun && activeRun.scopeKey === scope.key ? activeRun : null;
    }

    // ── 壳层与事件绑定 ──────────────────────────────────────────────
    let _bound = false;
    function ensureChrome() {
        let root = document.getElementById('agent-console-modal');
        if (!root) {
            root = document.createElement('div');
            root.id = 'agent-console-modal';
            root.className = 'agent-console-mask';
            root.style.display = 'none';
            root.innerHTML = `
                <div class="agent-console ac-console-v2" role="dialog" aria-modal="true" aria-label="Agent 控制台" tabindex="-1">
                    <div class="agent-console-head ac-console-head-v2">
                        <div class="ac-console-title">
                            <strong>Agent 控制台</strong>
                            <span class="ac-console-sub">目标 · 任务 · Workflow</span>
                        </div>
                        <div class="ac-console-context" id="acConsoleContext"></div>
                        <button type="button" class="agent-console-close" data-action="close-console" aria-label="关闭控制台">✕</button>
                    </div>
                    <div class="agent-console-tabs ac-console-tabs-v2" id="acConsoleTabs" role="tablist" aria-label="控制台视图"></div>
                    <div class="agent-console-body ac-console-body-v2" id="agent-console-body">
                        <div class="ac-view" data-view="goal" id="acViewGoal"></div>
                        <div class="ac-view" data-view="tasks" id="acViewTasks" hidden></div>
                        <div class="ac-view" data-view="workflow" id="acViewWorkflow" hidden></div>
                    </div>
                </div>`;
            document.body.appendChild(root);
        }
        if (!document.getElementById('agent-console-submodal-root')) {
            const sub = document.createElement('div');
            sub.id = 'agent-console-submodal-root';
            document.body.appendChild(sub);
        }
        if (!_bound) {
            _bound = true;
            root.addEventListener('click', onRootClick);
            root.addEventListener('input', onRootInput);
            root.addEventListener('change', onRootChange);
            root.addEventListener('keydown', onRootKeydown);
            const sub = document.getElementById('agent-console-submodal-root');
            if (sub) {
                sub.addEventListener('click', onSubmodalClick);
                sub.addEventListener('input', onSubmodalInput);
                sub.addEventListener('keydown', onSubmodalKeydown);
            }
            document.addEventListener('keydown', onDocumentKeydown);
            document.addEventListener('visibilitychange', onDocumentVisibilityChange);
        }
        return root;
    }
    function rootEl() { return document.getElementById('agent-console-modal'); }
    function submodalEl() { return document.getElementById('agent-console-submodal-root'); }
    function viewEl(name) { return document.getElementById('acView' + name); }

    // ── 通用 HTML 片段 ──────────────────────────────────────────────
    function viewHead(title, desc, actionsHtml) {
        return `<div class="ac-view-head">
            <div class="ac-view-title"><h2>${esc(title)}</h2><p>${esc(desc)}</p></div>
            <div class="ac-view-actions">${actionsHtml || ''}</div>
        </div>`;
    }
    function loadingHtml(text) {
        return `<div class="ac-task-empty"><div class="ac-empty-icon"><span class="ac-spinner"></span></div><h3>${esc(text)}</h3></div>`;
    }
    function errorBoxHtml(message) {
        return `<div class="ac-error-box"><span class="ac-error-icon">${icon('alert')}</span><div class="ac-error-text">${esc(message)}</div></div>`;
    }
    function actionErrorHtml(message, label, action) {
        return `<div class="ac-error-box"><span class="ac-error-icon">${icon('alert')}</span><div class="ac-error-text">${esc(message)}</div><button type="button" class="ac-btn sm" data-action="${esc(action)}">${esc(label)}</button></div>`;
    }
    function emptyStateHtml(iconName, title, text, actionsHtml) {
        return `<div class="ac-task-empty">
            <div class="ac-empty-icon">${icon(iconName)}</div>
            <h3>${esc(title)}</h3>
            <p>${esc(text)}</p>
            ${actionsHtml ? `<div class="ac-task-empty-actions">${actionsHtml}</div>` : ''}
        </div>`;
    }
    function closeConsoleButton(label) {
        return `<button type="button" class="ac-btn" data-action="close-console">${esc(label || '返回对话')}</button>`;
    }

    // ── 顶部 Tab 与上下文 ──────────────────────────────────────────
    function goalBadge() {
        if (!scope.sid) return { text: '—', cls: '', title: '未选择会话' };
        if (!scope.agent) return { text: '不可用', cls: '', title: '目标仅在 Agent 模式可用' };
        if (!state.goalLoaded) {
            return { text: state.goalError ? '!' : '…', cls: '', title: state.goalError ? ('目标读取失败：' + state.goalError) : '正在加载目标' };
        }
        if (!state.goal) return { text: '未设置', cls: '', title: '当前会话没有目标' };
        const map = {
            active: { text: '进行中', cls: 'blue' },
            paused: { text: '已暂停', cls: 'amber' },
            completed: { text: '已完成', cls: 'green' },
            blocked: { text: '已阻塞', cls: 'red' },
        };
        return map[state.goal.status] || { text: GOAL_STATUS[state.goal.status] || state.goal.status || '未知', cls: '', title: '当前目标状态' };
    }
    function tasksBadge() {
        if (!scope.sid || !scope.dir) return { text: '—', cls: '', title: '需要当前会话与项目目录' };
        if (!state.tasksLoaded) return { text: state.tasksError ? '!' : '…', cls: '', title: state.tasksError ? ('任务读取失败：' + state.tasksError) : '正在加载任务' };
        const running = state.tasks.filter((t) => t.status === 'running').length;
        return {
            text: running ? `${running} 运行中` : String(state.tasks.length),
            cls: running ? 'blue' : '',
            title: `当前项目、当前会话内的子代理任务（最多显示 ${MAX_TASK_ROWS} 条）`,
        };
    }
    function workflowBadge() {
        const own = currentScopeRun();
        if (activeRun && activeRun.running) {
            return {
                text: '运行中',
                cls: 'blue',
                title: own ? (own.cancelRequested ? 'Workflow 正在取消，等待当前任务收尾' : 'Workflow 正在运行') : '另一个会话的 Workflow 正在运行',
            };
        }
        if (!own) return { text: '草稿', cls: '', title: '草稿保存在本地；尚未在当前会话运行' };
        if (own.error) return { text: '失败', cls: 'red', title: own.error };
        if (own.cancelled) return { text: '已取消', cls: 'amber', title: '最近一次运行已取消' };
        if ((own.failedTasks || 0) > 0) return { text: '有失败', cls: 'red', title: '最近一次运行有失败任务' };
        return { text: '已运行', cls: 'green', title: '最近一次运行已完成' };
    }
    function renderTabs(force) {
        if (!state.modalOpen) return;
        const tabs = document.getElementById('acConsoleTabs');
        if (!tabs) return;
        const defs = [
            { view: 'goal', label: '目标', iconName: 'goal', badge: goalBadge() },
            { view: 'tasks', label: '任务', iconName: 'tasks', badge: tasksBadge() },
            { view: 'workflow', label: 'Workflow', iconName: 'workflow', badge: workflowBadge() },
        ];
        const sig = state.view + '|' + defs.map((d) => d.view + ':' + d.badge.text + ':' + d.badge.cls + ':' + d.badge.title).join('|');
        if (!force && sig === state.tabsSig) return;
        state.tabsSig = sig;
        tabs.innerHTML = defs.map((d) => `
            <button type="button" role="tab" aria-selected="${state.view === d.view}" class="${state.view === d.view ? 'active' : ''}" data-view="${d.view}" title="${esc(d.badge.title || d.label)}">
                ${icon(d.iconName)}<span>${esc(d.label)}</span><span class="ac-tab-badge ${d.badge.cls}">${esc(d.badge.text)}</span>
            </button>`).join('');
    }
    function renderContext(force) {
        if (!state.modalOpen) return;
        const el = document.getElementById('acConsoleContext');
        if (!el) return;
        const title = scope.sid ? (sessionTitleById(scope.sid) || '当前会话') : '未选择会话';
        const mode = scope.agent ? 'Agent 模式' : 'Chat 模式';
        const sig = title + '|' + mode;
        if (!force && sig === state.contextSig) return;
        state.contextSig = sig;
        el.innerHTML = `<span class="ac-context-pill" title="${esc(scope.sid ? '当前会话：' + title : '尚未选择会话')}">${icon('session')}<span>${esc(title)}</span></span>
            <span class="ac-context-pill${scope.agent ? ' blue' : ''}" title="当前对话模式">${icon('agent')}<span>${esc(mode)}</span></span>`;
    }

    function updateViewVisibility() {
        document.querySelectorAll('#agent-console-body .ac-view').forEach((v) => {
            v.hidden = v.getAttribute('data-view') !== state.view;
        });
    }
    function renderCurrentView(force) {
        if (state.view === 'goal') renderGoalView(force);
        else if (state.view === 'tasks') renderTasksView();
        else renderWorkflowView();
    }

    // ── 目标 ───────────────────────────────────────────────────────
    function goalStatusPill(status) {
        return `<span class="ac-status ${esc(status || '')}">${esc(GOAL_STATUS[status] || status || '未知')}</span>`;
    }
    function buildGoalViewHTML() {
        const head = viewHead('目标', '为当前 Agent 会话设定可验收的目标与轮次预算；已批准计划与会话待办来自当前会话。');
        if (!scope.sid) {
            return head + emptyStateHtml('goal', '需要先打开一个会话', 'Agent 目标绑定当前会话。请先选择或新建一个 Agent 对话，再回到控制台。', closeConsoleButton());
        }
        if (!scope.agent) {
            return head + emptyStateHtml('goal', '目标仅 Agent 模式可用', '当前是 Chat 模式。切换到 Agent 模式后，才能为会话设定目标。', closeConsoleButton());
        }
        if (!state.goalLoaded) {
            if (state.goalError) {
                return head + actionErrorHtml('读取目标失败：' + state.goalError, '重新加载', 'retry-goal');
            }
            return head + loadingHtml('正在加载目标与计划…');
        }
        const g = state.goal;
        if (!g) {
            const busy = state.goalBusy === 'create';
            return head + `<div class="ac-goal-empty-card">
                <div class="ac-empty-icon">${icon('goal')}</div>
                <h3>为当前会话设定一个目标</h3>
                <p>目标会跨轮次保留；Agent 每开始一轮对话消耗 1 次预算，达到上限后会自动阻塞。一个会话只有一个目标，创建后可通过编辑调整，也可新建目标替换当前目标。</p>
                <div class="ac-goal-create-form">
                    <label class="ac-field-label" for="acGoalObjectiveInput">目标描述</label>
                    <textarea id="acGoalObjectiveInput" placeholder="例如：在 10 轮内完成 Q4 产品路线图调研，并输出一页决策稿。">${esc(state.goalCreateDraft.objective)}</textarea>
                    <div class="ac-form-row">
                        <div class="ac-goal-field">
                            <label class="ac-field-label" for="acGoalRoundsInput">最大轮次</label>
                            <input class="ac-input ac-number" id="acGoalRoundsInput" type="number" min="1" max="100" value="${esc(state.goalCreateDraft.rounds)}">
                        </div>
                        <div class="ac-goal-form-hint">1–100 轮；每轮对话消耗 1 次预算，达到上限后自动阻塞。</div>
                        <button type="button" class="ac-btn primary" data-action="create-goal" ${busy ? 'disabled' : ''}>${busy ? '<span class="ac-spinner"></span>正在创建…' : icon('plus') + '创建目标'}</button>
                    </div>
                </div>
            </div>` + buildGoalCardsHTML();
        }
        const total = Math.max(1, g.max_rounds || 1);
        const segmentCount = Math.min(total, 20);
        const usedSegments = Math.min(segmentCount, Math.round((g.rounds_used || 0) / total * segmentCount));
        const segments = Array.from({ length: segmentCount }, (_, i) => `<span class="ac-round-seg${i < usedSegments ? ' used' : ''}"></span>`).join('');
        const remaining = Math.max(0, (g.max_rounds || 0) - (g.rounds_used || 0));
        const actionBusy = state.goalActionBusy;
        const busyAttr = actionBusy ? 'disabled' : '';
        const actionHtml = (() => {
            if (g.status === 'active') {
                return `<button type="button" class="ac-btn" data-action="pause-goal" ${busyAttr}>${actionBusy === 'pause' ? '<span class="ac-spinner"></span>暂停中…' : icon('pause') + '暂停目标'}</button>
                    <button type="button" class="ac-btn" data-action="edit-goal" ${busyAttr}>${icon('edit')}编辑目标</button>
                    <button type="button" class="ac-btn primary" data-action="complete-goal" ${busyAttr}>${actionBusy === 'complete' ? '<span class="ac-spinner"></span>完成中…' : icon('check') + '标记完成'}</button>`;
            }
            if (g.status === 'paused') {
                return `<button type="button" class="ac-btn primary" data-action="resume-goal" ${busyAttr}>${actionBusy === 'resume' ? '<span class="ac-spinner"></span>继续中…' : icon('play') + '继续目标'}</button>
                    <button type="button" class="ac-btn" data-action="edit-goal" ${busyAttr}>${icon('edit')}编辑目标</button>
                    <button type="button" class="ac-btn" data-action="complete-goal" ${busyAttr}>${actionBusy === 'complete' ? '<span class="ac-spinner"></span>完成中…' : icon('check') + '标记完成'}</button>`;
            }
            if (g.status === 'blocked') {
                return `<button type="button" class="ac-btn primary" data-action="edit-goal" ${busyAttr}>${icon('edit')}编辑目标</button>
                    <button type="button" class="ac-btn" data-action="complete-goal" ${busyAttr}>${actionBusy === 'complete' ? '<span class="ac-spinner"></span>完成中…' : icon('check') + '标记完成'}</button>`;
            }
            return '';
        })();
        const createAction = `<button type="button" class="ac-btn" data-action="open-goal-create" ${busyAttr}>${icon('plus')}新建目标</button>`;
        let html = viewHead('目标', '为当前 Agent 会话设定可验收的目标与轮次预算；已批准计划与会话待办来自当前会话。', createAction);
        html += `<div class="ac-goal-card">
            <div class="ac-goal-top">
                <span class="ac-section-label">${icon('goal')}当前目标</span>
                ${goalStatusPill(g.status)}
            </div>
            <div class="ac-goal-objective">${esc(g.objective)}</div>
            <div class="ac-goal-progress ${esc(g.status || '')}">
                <div class="ac-progress-head"><span>轮次预算</span><span><strong>${g.rounds_used || 0}</strong> / ${g.max_rounds || 0} 轮</span></div>
                <div class="ac-round-bar">${segments}</div>
                <div class="ac-progress-foot"><span>每轮对话消耗 1 次预算；达到上限后自动阻塞。</span><span>剩余 ${remaining} 轮</span></div>
            </div>
            ${actionHtml ? `<div class="ac-goal-actions">${actionHtml}</div>` : ''}
        </div>`;
        html += buildGoalCardsHTML();
        return html;
    }
    function buildGoalCardsHTML() {
        return `<div class="ac-goal-grid" id="acGoalGrid">${buildPlanCard()}${buildTodoCard()}</div>`;
    }
    function buildPlanCard() {
        const plan = state.plan;
        let body = '';
        let meta = '未规划';
        if (state.planError) {
            meta = '读取失败';
            body = `<div class="ac-placeholder">${esc(state.planError)}</div>`;
        } else if (!plan) {
            body = '<div class="ac-placeholder">本会话还没有已批准的计划。可在对话输入框使用「先规划」，确认后计划会显示在这里。</div>';
        } else {
            const steps = Array.isArray(plan.steps) ? plan.steps : [];
            meta = `${steps.length} 个步骤`;
            if (!steps.length) {
                body = '<div class="ac-placeholder">当前计划没有步骤。</div>';
            } else {
                body = `${plan.goal ? `<div class="ac-plan-goal">${esc(plan.goal)}</div>` : ''}
                    <ol class="ac-plan-steps">${steps.map((step, i) => `<li class="ac-plan-step"><span class="ac-step-num">${i + 1}</span><span class="ac-step-text">${esc(step)}</span></li>`).join('')}</ol>`;
            }
        }
        return `<div class="ac-card">
            <div class="ac-card-head">
                <span class="ac-card-head-icon">${icon('file')}</span>
                <span class="ac-card-title">已批准的执行计划</span>
                <span class="ac-card-meta">${esc(meta)}</span>
            </div>
            <div class="ac-card-body">${body}</div>
        </div>`;
    }
    function buildTodoCard() {
        const todo = Array.isArray(state.todo) ? state.todo : [];
        const done = todo.filter((x) => x.done).length;
        const pct = todo.length ? Math.round(done / todo.length * 100) : 0;
        let body = '';
        if (state.todoError) {
            body = `<div class="ac-placeholder">${esc(state.todoError)}</div>`;
        } else if (!todo.length) {
            body = '<div class="ac-placeholder">当前会话还没有待办事项。</div>';
        } else {
            body = `<div class="ac-todo-progress"><span class="ac-todo-bar"><i style="width:${pct}%"></i></span><span class="ac-todo-count">${done} / ${todo.length} 已完成</span></div>
                <ul class="ac-todo-list">${todo.map((item) => `<li class="ac-todo-item ${item.done ? 'done' : ''}"><span class="ac-todo-check">${icon('check')}</span><span class="ac-todo-text">${esc(item.text)}</span></li>`).join('')}</ul>
                <div class="ac-card-foot">由 Agent 在执行过程中更新；这是会话级待办，不等同于顶部「任务」中的子代理记录。</div>`;
        }
        return `<div class="ac-card">
            <div class="ac-card-head">
                <span class="ac-card-head-icon">${icon('tasks')}</span>
                <span class="ac-card-title">会话待办</span>
                <span class="ac-card-meta">${state.todoError ? '读取失败' : (todo.length ? done + ' / ' + todo.length : '未开始')}</span>
            </div>
            <div class="ac-card-body">${body}</div>
        </div>`;
    }
    function renderGoalView(force) {
        if (!state.modalOpen) return;
        const el = viewEl('Goal');
        if (!el) return;
        const html = buildGoalViewHTML();
        if (!force && html === state.goalViewSig) return;
        state.goalViewSig = html;
        if (!force && state.goal === null) {
            // 空目标表单输入期间轮询不得重建 textarea/input（否则焦点、光标与后续按键丢失）。
            // 只局部刷新表单之外的执行计划/会话待办区域，签名仍更新以避免重复重绘。
            const active = document.activeElement;
            const form = el.querySelector('.ac-goal-create-form');
            if (form && active && form.contains(active)) {
                const grid = el.querySelector('#acGoalGrid');
                if (grid) grid.outerHTML = buildGoalCardsHTML();
                return;
            }
        }
        el.innerHTML = html;
    }

    function parseTodo(raw) {
        if (raw == null || raw === '') return [];
        const data = typeof raw === 'string' ? JSON.parse(raw) : raw;
        if (!Array.isArray(data)) throw new Error('待办数据格式无效');
        return data.filter((row) => Array.isArray(row)).map((row) => ({
            done: !!row[0],
            text: row[1] == null ? '' : String(row[1]),
        }));
    }
    async function fetchGoalData() {
        if (!state.modalOpen || !scope.sid || !scope.agent) return;
        const req = beginRequest('goal');
        const sid = scope.sid;
        const dir = scope.dir;
        const results = await Promise.allSettled([
            invoke('goal_get', { sessionId: sid }),
            dir ? invoke('plan_get', { dirPath: dir, sessionId: sid }) : Promise.reject(new Error('尚未打开项目目录')),
            invoke('todo_get', { sessionId: sid }),
        ]);
        if (!isLatestRequest('goal', req)) return;
        const [gRes, pRes, tRes] = results;
        if (gRes.status === 'rejected') {
            if (!state.goalLoaded) {
                state.goalError = errText(gRes.reason);
                renderGoalView();
                renderTabs();
            }
            return;
        }
        state.goal = gRes.value || null;
        state.goalLoaded = true;
        state.goalError = '';
        if (pRes.status === 'fulfilled') {
            state.plan = pRes.value || null;
            state.planLoaded = true;
            state.planError = '';
        } else if (!state.planLoaded) {
            state.plan = null;
            state.planError = '读取已批准计划失败：' + errText(pRes.reason);
        }
        if (tRes.status === 'fulfilled') {
            try {
                state.todo = parseTodo(tRes.value);
                state.todoLoaded = true;
                state.todoError = '';
            } catch (e) {
                if (!state.todoLoaded) {
                    state.todo = [];
                    state.todoError = '读取会话待办失败：' + errText(e);
                }
            }
        } else if (!state.todoLoaded) {
            state.todo = [];
            state.todoError = '读取会话待办失败：' + errText(tRes.reason);
        }
        syncGoalModalsWithState();
        renderGoalView();
        renderTabs();
    }
    function applyGoalResult(goal) {
        if (!goal) return;
        state.goal = goal;
        state.goalLoaded = true;
        state.goalError = '';
        syncGoalModalsWithState();
        if (state.modalOpen) {
            renderGoalView(true);
            renderTabs();
        }
    }
    function syncGoalModalsWithState() {
        if (state.goalEditDraft && !state.goalEditDraft.busy) {
            if (!state.goal || state.goal.id !== state.goalEditDraft.goalId) {
                state.goalEditDraft = null;
                if (submodalEl()) renderSubmodal();
                notify('当前目标已被替换或删除，未保存的编辑已取消', 'warning');
            }
        }
        if (state.goalCreateFlow && !state.goalCreateFlow.busy) {
            const curId = state.goal ? state.goal.id : null;
            if (curId !== state.goalCreateFlow.currentGoalId) {
                state.goalCreateFlow.currentGoalId = curId;
                if (state.goalCreateFlow.step === 'confirm') {
                    state.goalCreateFlow.error = '当前目标已发生变化，请确认下方新的当前目标后再替换。';
                    renderSubmodal();
                }
            }
        }
    }
    async function afterGoalChanged() {
        // 目标条与目标页都刷新；失败由各自函数处理。
        refreshAgentGoalBar();
        await fetchGoalData();
    }

    function openGoalEditor() {
        const g = state.goal;
        if (!g) { notify('当前没有目标', 'warning'); return; }
        if (state.goalActionBusy) return;
        state.goalCreateFlow = null;
        state.goalEditDraft = {
            goalId: g.id,
            objective: g.objective,
            maxRounds: String(g.max_rounds),
            baseObjective: g.objective,
            baseMaxRounds: String(g.max_rounds),
            roundsUsed: g.rounds_used || 0,
            busy: false,
            error: '',
        };
        renderSubmodal();
        focusSubmodalInput('acGoalEditObjective', true);
    }
    function openGoalCreate() {
        if (!state.goal) return;
        if (state.goalActionBusy) return;
        state.goalEditDraft = null;
        state.goalCreateFlow = {
            step: 'form',
            objective: '',
            rounds: '10',
            currentGoalId: state.goal.id,
            busy: false,
            error: '',
        };
        renderSubmodal();
        focusSubmodalInput('acGoalCreateObjective', false);
    }
    function closeGoalSubmodal() {
        if (state.goalCreateFlow) {
            if (state.goalCreateFlow.busy) return;
            state.goalCreateFlow = null;
        } else if (state.goalEditDraft) {
            if (state.goalEditDraft.busy) return;
            state.goalEditDraft = null;
        }
        renderSubmodal();
    }
    function focusSubmodalInput(id, atEnd) {
        // 同步聚焦：若延迟到定时器里再改光标，快速粘贴/自动填充可能被挪到末尾，
        // 把新内容拼到旧值后面。renderSubmodal 是同步写入，这里直接取节点即可。
        const el = document.getElementById(id);
        if (!el) return;
        el.focus();
        if (atEnd && typeof el.setSelectionRange === 'function') {
            try { el.setSelectionRange(el.value.length, el.value.length); } catch (_) { /* ignore */ }
        }
    }
    function renderSubmodal() {
        const root = submodalEl();
        if (!root) return;
        if (state.goalCreateFlow) root.innerHTML = buildGoalCreateModalHTML();
        else if (state.goalEditDraft) root.innerHTML = buildGoalModalHTML();
        else root.innerHTML = '';
    }
    function editRoundsMin() {
        const draft = state.goalEditDraft;
        if (!draft) return 1;
        return Math.max(1, state.goal ? (state.goal.rounds_used || 0) : (draft.roundsUsed || 0));
    }
    function buildGoalModalHTML() {
        const draft = state.goalEditDraft;
        if (!draft || !state.goal) return '';
        const min = editRoundsMin();
        return `<div class="ac-submodal-backdrop" data-submodal-backdrop="goal">
            <div class="ac-submodal" role="dialog" aria-modal="true" aria-label="编辑目标">
                <div class="ac-submodal-head">
                    <div class="ac-submodal-title">编辑目标</div>
                    <button type="button" class="ac-close-btn" data-action="goal-modal-cancel" aria-label="关闭" ${draft.busy ? 'disabled' : ''}>${icon('x')}</button>
                </div>
                <div class="ac-submodal-body">
                    ${draft.error ? errorBoxHtml(draft.error) : ''}
                    <label class="ac-field-label" for="acGoalEditObjective">目标描述</label>
                    <textarea id="acGoalEditObjective" placeholder="目标描述" ${draft.busy ? 'disabled' : ''}>${esc(draft.objective)}</textarea>
                    <div class="ac-form-hint">目标应可验收；建议写清范围、交付物和限制条件。</div>
                    <div class="ac-form-row" style="margin-top:14px; align-items:flex-start;">
                        <div class="ac-goal-field">
                            <label class="ac-field-label" for="acGoalEditRounds">最大轮次</label>
                            <div class="ac-stepper">
                                <button type="button" data-action="goal-rounds-dec" aria-label="减少轮次" ${draft.busy ? 'disabled' : ''}>−</button>
                                <input class="ac-input ac-number" id="acGoalEditRounds" type="number" min="${min}" max="100" value="${esc(draft.maxRounds)}" ${draft.busy ? 'disabled' : ''}>
                                <button type="button" data-action="goal-rounds-inc" aria-label="增加轮次" ${draft.busy ? 'disabled' : ''}>+</button>
                            </div>
                        </div>
                        <div class="ac-goal-form-hint">范围 1–100；已使用 ${state.goal.rounds_used || 0} 轮，因此当前最少为 ${min} 轮。</div>
                    </div>
                </div>
                <div class="ac-submodal-foot">
                    <button type="button" class="ac-btn" data-action="goal-modal-cancel" ${draft.busy ? 'disabled' : ''}>取消</button>
                    <button type="button" class="ac-btn primary" data-action="goal-modal-save" ${draft.busy ? 'disabled' : ''}>${draft.busy ? '<span class="ac-spinner"></span>保存中…' : icon('check') + '保存目标'}</button>
                </div>
            </div>
        </div>`;
    }
    function buildGoalCreateModalHTML() {
        const flow = state.goalCreateFlow;
        if (!flow) return '';
        if (flow.step === 'confirm') return buildGoalReplaceConfirmHTML();
        const hasGoal = !!state.goal;
        return `<div class="ac-submodal-backdrop" data-submodal-backdrop="goal-create">
            <div class="ac-submodal" role="dialog" aria-modal="true" aria-label="新建目标">
                <div class="ac-submodal-head">
                    <div class="ac-submodal-title">新建目标</div>
                    <button type="button" class="ac-close-btn" data-action="goal-create-cancel" aria-label="关闭" ${flow.busy ? 'disabled' : ''}>${icon('x')}</button>
                </div>
                <div class="ac-submodal-body">
                    ${flow.error ? errorBoxHtml(flow.error) : ''}
                    <div class="ac-warning-box">${icon('alert')}<span>${hasGoal
                        ? `当前会话已有目标。提交后会替换当前目标，轮次从 0 重新计算；已批准计划和会话待办不会自动清空。当前已使用 ${state.goal.rounds_used || 0} 轮。`
                        : '当前没有目标，将直接创建新目标；已批准计划和会话待办不会自动清空。'}</span></div>
                    <label class="ac-field-label" for="acGoalCreateObjective">目标描述</label>
                    <textarea id="acGoalCreateObjective" placeholder="例如：在 10 轮内完成 Q4 产品路线图调研，并输出一页决策稿。" ${flow.busy ? 'disabled' : ''}>${esc(flow.objective)}</textarea>
                    <div class="ac-form-row" style="margin-top:12px; align-items:flex-start;">
                        <div class="ac-goal-field">
                            <label class="ac-field-label" for="acGoalCreateRounds">最大轮次</label>
                            <input class="ac-input ac-number" id="acGoalCreateRounds" type="number" min="1" max="100" value="${esc(flow.rounds)}" ${flow.busy ? 'disabled' : ''}>
                        </div>
                        <div class="ac-goal-form-hint">1–100 轮；每轮对话开始消耗 1 次预算；达到上限后自动阻塞。</div>
                    </div>
                </div>
                <div class="ac-submodal-foot">
                    <button type="button" class="ac-btn" data-action="goal-create-cancel" ${flow.busy ? 'disabled' : ''}>取消</button>
                    <button type="button" class="ac-btn primary" data-action="goal-create-next" ${flow.busy ? 'disabled' : ''}>${icon('arrowRight')}下一步</button>
                </div>
            </div>
        </div>`;
    }
    function buildGoalReplaceConfirmHTML() {
        const flow = state.goalCreateFlow;
        if (!flow) return '';
        const g = state.goal;
        const title = g ? '确认替换目标？' : '确认创建新目标？';
        const confirmLabel = g ? '确认替换' : '确认创建';
        return `<div class="ac-submodal-backdrop" data-submodal-backdrop="goal-create">
            <div class="ac-submodal" role="dialog" aria-modal="true" aria-label="${title}">
                <div class="ac-submodal-head">
                    <div class="ac-submodal-title">${title}</div>
                    <button type="button" class="ac-close-btn" data-action="goal-create-cancel" aria-label="关闭" ${flow.busy ? 'disabled' : ''}>${icon('x')}</button>
                </div>
                <div class="ac-submodal-body">
                    ${flow.error ? errorBoxHtml(flow.error) : ''}
                    <div class="ac-confirm-center">
                        <div class="ac-confirm-icon">${icon('alert')}</div>
                        <p class="ac-confirm-copy">将用下面的新目标${g ? '替换当前目标；旧目标会被覆盖，轮次从 0 重新计算。' : '创建当前会话的目标。'}</p>
                    </div>
                    ${g ? `<div class="ac-confirm-summary current">
                        <span class="ac-confirm-summary-label">当前目标</span>
                        <b>${esc(g.objective)}</b>
                        <div class="ac-confirm-meta">${esc(GOAL_STATUS[g.status] || g.status)} · 已用 ${g.rounds_used || 0}/${g.max_rounds || 0} 轮</div>
                    </div>` : ''}
                    <div class="ac-confirm-summary">
                        <span class="ac-confirm-summary-label">新目标</span>
                        <b>${esc(flow.objective)}</b>
                        <div class="ac-confirm-meta">轮次从 0 开始 · 上限 ${esc(flow.rounds)} 轮</div>
                    </div>
                    <p class="ac-confirm-note">已批准计划和会话待办会保留，不会随目标替换自动清空；如需重新规划，请在对话中再次使用「先规划」。</p>
                </div>
                <div class="ac-submodal-foot">
                    <button type="button" class="ac-btn" data-action="goal-create-back" ${flow.busy ? 'disabled' : ''}>返回修改</button>
                    <button type="button" class="ac-btn danger" data-action="goal-create-confirm" ${flow.busy ? 'disabled' : ''}>${flow.busy ? '<span class="ac-spinner"></span>提交中…' : icon('check') + confirmLabel}</button>
                </div>
            </div>
        </div>`;
    }
    function validateRoundsValue(raw) {
        const text = String(raw == null ? '' : raw).trim();
        if (!/^\d+$/.test(text)) return null;
        const n = parseInt(text, 10);
        if (!Number.isFinite(n) || n < 1 || n > 100) return null;
        return n;
    }

    async function createGoalFromEmptyForm() {
        if (state.goalBusy) return;
        if (!scope.sid || !scope.agent) { notify('需要打开一个 Agent 会话', 'warning'); return; }
        const objective = String((document.getElementById('acGoalObjectiveInput') || {}).value || state.goalCreateDraft.objective || '').trim();
        const rounds = validateRoundsValue((document.getElementById('acGoalRoundsInput') || {}).value || state.goalCreateDraft.rounds);
        if (!objective) { notify('请输入目标描述', 'warning'); return; }
        if (rounds == null) { notify('最大轮次需为 1–100 的整数', 'warning'); return; }
        if (state.goal) {
            notify('当前会话已有目标，请使用「新建目标」并确认替换', 'warning');
            await fetchGoalData();
            return;
        }
        const op = captureOp();
        state.goalBusy = 'create';
        state.goalCreateDraft.objective = objective;
        state.goalCreateDraft.rounds = String(rounds);
        renderGoalView(true);
        try {
            // 防止表单打开期间目标被其它入口创建，导致未确认就替换。
            const latest = await invoke('goal_get', { sessionId: op.sid });
            if (!isCurrentOp(op)) return;
            if (latest) {
                state.goalBusy = '';
                state.goal = latest;
                state.goalLoaded = true;
                state.goalViewSig = '';
                renderGoalView(true);
                renderTabs();
                notify('当前会话已有目标，请使用「新建目标」并确认替换', 'warning');
                refreshAgentGoalBar();
                return;
            }
            const created = await invoke('goal_create', {
                sessionId: op.sid,
                objective,
                maxRounds: rounds,
                dirPath: op.dir || null,
            });
            if (!isCurrentOp(op)) return;
            state.goalBusy = '';
            state.goalCreateDraft = { objective: '', rounds: '10' };
            if (created) applyGoalResult(created);
            else await fetchGoalData();
            notify('目标已创建', 'success');
            refreshAgentGoalBar();
            await afterGoalChanged();
        } catch (e) {
            if (!isCurrentOp(op)) return;
            state.goalBusy = '';
            state.goalCreateDraft.objective = objective;
            state.goalCreateDraft.rounds = String(rounds);
            renderGoalView(true);
            notify('创建目标失败：' + errText(e), 'error');
        }
    }
    async function saveGoalModal() {
        const draft = state.goalEditDraft;
        if (!draft || draft.busy) return;
        if (!isCurrentOp(captureOp())) return;
        if (!state.goal || state.goal.id !== draft.goalId) {
            draft.error = '目标已被替换或删除，无法保存本次编辑；请关闭后重新编辑当前目标。';
            renderSubmodal();
            return;
        }
        const objective = String((document.getElementById('acGoalEditObjective') || {}).value || draft.objective || '').trim();
        const rawRounds = (document.getElementById('acGoalEditRounds') || {}).value;
        const rounds = validateRoundsValue(rawRounds);
        const min = editRoundsMin();
        if (!objective) {
            draft.error = '目标描述不能为空。';
            renderSubmodal();
            focusSubmodalInput('acGoalEditObjective', true);
            return;
        }
        if (rounds == null) {
            draft.error = '最大轮次需为 1–100 的整数。';
            renderSubmodal();
            return;
        }
        if (rounds < min) {
            draft.error = `最大轮次不能小于已使用的 ${min} 轮。`;
            renderSubmodal();
            return;
        }
        const op = captureOp();
        draft.objective = objective;
        draft.maxRounds = String(rounds);
        draft.error = '';
        draft.busy = true;
        renderSubmodal();
        try {
            // 保存前重新读取目标并与打开弹窗时的快照比较；同一目标被其它入口改了
            // objective/max_rounds 时不得静默 last-write-wins，先提示并让用户再次确认。
            let latest;
            try {
                latest = await invoke('goal_get', { sessionId: op.sid });
            } catch (e) {
                throw new Error('无法确认当前目标状态：' + errText(e));
            }
            if (!isCurrentOp(op)) return;
            if (!latest || latest.id !== draft.goalId) {
                draft.busy = false;
                draft.error = '目标已被替换或删除，本次编辑未保存；请关闭后重新编辑当前目标。';
                state.goal = latest || null;
                state.goalLoaded = true;
                renderSubmodal();
                renderGoalView(true);
                renderTabs();
                refreshAgentGoalBar();
                notify('目标已被替换或删除，本次编辑未保存', 'warning');
                return;
            }
            const latestObjective = latest.objective == null ? '' : String(latest.objective);
            const latestMaxRounds = String(latest.max_rounds);
            if (latestObjective !== draft.baseObjective || latestMaxRounds !== draft.baseMaxRounds) {
                draft.busy = false;
                draft.baseObjective = latestObjective;
                draft.baseMaxRounds = latestMaxRounds;
                draft.error = `目标在编辑期间已被其它入口修改，本次未保存。最新目标：「${latestObjective}」（最大轮次 ${latestMaxRounds} 轮）。请确认最新内容后再次保存，或取消后重新编辑。`;
                state.goal = latest;
                state.goalLoaded = true;
                state.goalError = '';
                renderSubmodal();
                renderGoalView(true);
                renderTabs();
                refreshAgentGoalBar();
                notify('目标已被其它入口修改，请确认最新内容后再保存', 'warning');
                return;
            }
            const updated = await invoke('goal_update', {
                sessionId: op.sid,
                objective,
                maxRounds: rounds,
                dirPath: op.dir || null,
            });
            if (!isCurrentOp(op)) { refreshAgentGoalBar(); return; }
            if (!updated) throw new Error('目标不存在或已被替换');
            state.goalEditDraft = null;
            renderSubmodal();
            applyGoalResult(updated);
            notify('目标已更新', 'success');
            refreshAgentGoalBar();
            await afterGoalChanged();
        } catch (e) {
            refreshAgentGoalBar();
            if (!isCurrentOp(op)) return;
            if (state.goalEditDraft) {
                state.goalEditDraft.busy = false;
                state.goalEditDraft.error = '保存失败：' + errText(e);
                renderSubmodal();
            }
            notify('编辑目标失败：' + errText(e), 'error');
        }
    }
    function goalCreateNext() {
        const flow = state.goalCreateFlow;
        if (!flow || flow.busy) return;
        const objective = String((document.getElementById('acGoalCreateObjective') || {}).value || flow.objective || '').trim();
        const rounds = validateRoundsValue((document.getElementById('acGoalCreateRounds') || {}).value || flow.rounds);
        if (!objective) {
            flow.error = '请输入目标描述。';
            renderSubmodal();
            focusSubmodalInput('acGoalCreateObjective', false);
            return;
        }
        if (rounds == null) {
            flow.error = '最大轮次需为 1–100 的整数。';
            renderSubmodal();
            return;
        }
        flow.objective = objective;
        flow.rounds = String(rounds);
        flow.error = '';
        flow.step = 'confirm';
        flow.currentGoalId = state.goal ? state.goal.id : null;
        renderSubmodal();
        const confirmBtn = document.querySelector('#agent-console-submodal-root [data-action="goal-create-confirm"]');
        if (confirmBtn) confirmBtn.focus();
    }
    function goalCreateBack() {
        const flow = state.goalCreateFlow;
        if (!flow || flow.busy) return;
        flow.step = 'form';
        flow.error = '';
        renderSubmodal();
        focusSubmodalInput('acGoalCreateObjective', false);
    }
    async function goalCreateConfirm() {
        const flow = state.goalCreateFlow;
        if (!flow || flow.busy || flow.step !== 'confirm') return;
        if (!scope.sid || !scope.agent) { notify('需要打开一个 Agent 会话', 'warning'); return; }
        flow.error = '';
        flow.busy = true;
        renderSubmodal();
        const op = captureOp();
        const hadGoal = !!state.goal;
        try {
            // 确认前再次核对当前目标，目标被其它入口替换时先更新确认信息，避免替换错对象。
            let latest;
            try {
                latest = await invoke('goal_get', { sessionId: op.sid });
            } catch (e) {
                throw new Error('无法确认当前目标状态：' + errText(e));
            }
            if (!isCurrentOp(op)) return;
            const latestId = latest ? latest.id : null;
            if (latestId !== flow.currentGoalId) {
                state.goal = latest || null;
                state.goalLoaded = true;
                flow.currentGoalId = latestId;
                flow.busy = false;
                flow.error = '当前目标已发生变化，请确认下方新的当前目标后再提交。';
                renderSubmodal();
                renderGoalView(true);
                renderTabs();
                refreshAgentGoalBar();
                notify('当前目标已变化，请重新确认', 'warning');
                return;
            }
            const rounds = validateRoundsValue(flow.rounds);
            if (rounds == null) throw new Error('最大轮次需为 1–100 的整数');
            const created = await invoke('goal_create', {
                sessionId: op.sid,
                objective: flow.objective,
                maxRounds: rounds,
                dirPath: op.dir || null,
            });
            if (!isCurrentOp(op)) { refreshAgentGoalBar(); return; }
            if (!created) throw new Error('创建目标失败：未返回目标');
            state.goalCreateFlow = null;
            renderSubmodal();
            applyGoalResult(created);
            notify(hadGoal ? '已新建目标，并替换原目标' : '目标已创建', 'success');
            refreshAgentGoalBar();
            await afterGoalChanged();
        } catch (e) {
            refreshAgentGoalBar();
            if (!isCurrentOp(op)) return;
            if (state.goalCreateFlow) {
                state.goalCreateFlow.busy = false;
                state.goalCreateFlow.error = '提交失败：' + errText(e);
                renderSubmodal();
            }
            notify('新建目标失败：' + errText(e), 'error');
        }
    }
    async function adjustGoalAction(action) {
        if (!state.goal || state.goalActionBusy) return;
        if (!scope.sid || !scope.agent) return;
        if (action === 'pause' && state.goal.status !== 'active') return;
        if (action === 'resume' && state.goal.status !== 'paused' && !(state.goal.status === 'blocked' && state.goal.rounds_used < state.goal.max_rounds)) return;
        if (action === 'complete' && state.goal.status === 'completed') return;
        const command = { pause: 'goal_pause', resume: 'goal_resume', complete: 'goal_complete' }[action];
        if (!command) return;
        const op = captureOp();
        state.goalActionBusy = action;
        renderGoalView(true);
        try {
            const updated = await invoke(command, { sessionId: op.sid, dirPath: op.dir || null });
            if (!isCurrentOp(op)) { refreshAgentGoalBar(); return; }
            state.goalActionBusy = '';
            if (!updated) throw new Error('目标不存在或已被替换');
            applyGoalResult(updated);
            const label = { pause: '目标已暂停', resume: '目标已继续', complete: '目标已标记完成' }[action];
            notify(label, action === 'pause' ? 'warning' : 'success');
            refreshAgentGoalBar();
            await afterGoalChanged();
        } catch (e) {
            refreshAgentGoalBar();
            if (!isCurrentOp(op)) return;
            state.goalActionBusy = '';
            renderGoalView(true);
            notify((action === 'pause' ? '暂停失败：' : action === 'resume' ? '继续失败：' : '完成目标失败：') + errText(e), 'error');
        }
    }

    // ── 任务 ───────────────────────────────────────────────────────
    function taskStatusLabel(status) { return TASK_STATUS[status] || status || '未知'; }
    function statusIcon(status) {
        if (status === 'running') return '<span class="ac-spinner"></span>';
        if (status === 'completed') return icon('check');
        if (status === 'failed') return icon('x');
        if (status === 'interrupted') return icon('pause');
        return icon('clock');
    }
    function modeBadge(mode) {
        const write = mode === 'write';
        return `<span class="ac-mode-badge${write ? ' write' : ''}">${icon(write ? 'shield' : 'search')}${write ? '写型执行' : '只读调研'}</span>`;
    }
    function normalizeTask(t) {
        if (!t || typeof t !== 'object') return null;
        const id = t.id == null ? '' : String(t.id);
        if (!id) return null;
        const title = t.title != null && String(t.title).trim() ? String(t.title) : (t.task != null && String(t.task).trim() ? String(t.task) : '未命名任务');
        return {
            id,
            parent_id: t.parent_id ? String(t.parent_id) : null,
            title,
            mode: t.mode === 'write' ? 'write' : 'readonly',
            status: t.status ? String(t.status) : 'unknown',
            turns_used: Number(t.turns_used) || 0,
            summary: t.summary == null ? '' : String(t.summary),
            updated_at: Number(t.updated_at) || 0,
        };
    }
    function visibleTasks() {
        const q = state.taskQuery.trim().toLowerCase();
        return state.tasks.filter((t) => {
            const statusOk = state.taskFilter === 'all'
                || (state.taskFilter === 'attention'
                    ? (t.status === 'failed' || t.status === 'interrupted')
                    : t.status === state.taskFilter);
            const queryOk = !q
                || String(t.title || '').toLowerCase().includes(q)
                || String(t.summary || '').toLowerCase().includes(q)
                || String(t.id || '').toLowerCase().includes(q);
            return statusOk && queryOk;
        });
    }
    function resetFollowupFormUnlessSubmitting() {
        if (state.followup.submitting) return;
        state.followup.open = false;
        state.followup.draft = '';
    }
    function ensureTaskSelection() {
        const list = visibleTasks();
        const old = state.selectedTaskId;
        if (!list.some((t) => t.id === old)) {
            state.selectedTaskId = list.length ? list[0].id : null;
            if (state.selectedTaskId !== old) resetFollowupFormUnlessSubmitting();
        }
    }
    function taskCounts() {
        return {
            all: state.tasks.length,
            running: state.tasks.filter((t) => t.status === 'running').length,
            completed: state.tasks.filter((t) => t.status === 'completed').length,
            attention: state.tasks.filter((t) => t.status === 'failed' || t.status === 'interrupted').length,
        };
    }
    function buildTasksSkeletonHTML() {
        const filters = [['all', '全部'], ['running', '运行中'], ['completed', '已完成'], ['attention', '需处理']];
        return `<div class="ac-task-toolbar">
            <div class="ac-seg" role="tablist" aria-label="任务筛选">
                ${filters.map(([key, label]) => `<button type="button" data-action="task-filter" data-filter="${key}" class="${state.taskFilter === key ? 'active' : ''}">${label}<b data-count="${key}">0</b></button>`).join('')}
            </div>
            <div class="ac-search">
                ${icon('search')}
                <input id="acTaskSearch" type="search" placeholder="搜索任务、摘要或 ID" value="${esc(state.taskQuery)}" autocomplete="off" aria-label="搜索当前会话任务">
            </div>
        </div>
        <div class="ac-task-layout">
            <div class="ac-task-list-panel">
                <div class="ac-task-list-head"><b>当前会话任务</b><span title="任务按当前项目 + 当前会话持久化；应用重启时运行中的任务会标记为已中断">按最近更新排序 · 最多 200 条</span></div>
                <div class="ac-task-list" id="acTaskList"></div>
            </div>
            <div class="ac-task-detail" id="acTaskDetail"></div>
        </div>`;
    }
    function buildTasksHeadHTML() {
        return viewHead('任务', '当前项目、当前会话内的子代理任务（Workflow 内任务也在这里）。运行中可中断，结束后可追加指令继续。');
    }
    function renderTasksEmptyOrLoading() {
        const el = viewEl('Tasks');
        if (!el) return;
        if (!scope.sid || !scope.dir) {
            el.innerHTML = buildTasksHeadHTML() + emptyStateHtml('tasks', '需要当前会话与项目目录', '任务按当前项目 + 当前会话隔离。请先打开一个项目中的会话，再查看子代理任务。', closeConsoleButton());
            state.taskListSig = '';
            state.taskDetailSig = '';
            return true;
        }
        if (!state.tasksLoaded) {
            if (state.tasksError) {
                el.innerHTML = buildTasksHeadHTML() + actionErrorHtml('读取任务失败：' + state.tasksError, '重试', 'retry-tasks');
            } else {
                el.innerHTML = buildTasksHeadHTML() + loadingHtml('正在加载任务…');
            }
            state.taskListSig = '';
            state.taskDetailSig = '';
            return true;
        }
        if (!state.tasks.length) {
            el.innerHTML = buildTasksHeadHTML() + emptyStateHtml(
                'tasks',
                '当前会话还没有子代理任务',
                '当 Agent 在本会话中进行深度调研、派生写型子代理，或运行 Workflow 后，任务会出现在这里。你可以先运行一个 Workflow 体验阶段化并行能力。',
                `<button type="button" class="ac-btn primary" data-action="go-workflow">${icon('workflow')}去 Workflow</button>${closeConsoleButton()}`
            );
            state.taskListSig = '';
            state.taskDetailSig = '';
            return true;
        }
        return false;
    }
    function renderTasksView() {
        if (!state.modalOpen) return;
        const el = viewEl('Tasks');
        if (!el) return;
        if (renderTasksEmptyOrLoading()) return;
        let listEl = document.getElementById('acTaskList');
        if (!listEl) {
            el.innerHTML = buildTasksHeadHTML() + buildTasksSkeletonHTML();
            listEl = document.getElementById('acTaskList');
            state.taskListSig = '';
            state.taskDetailSig = '';
            state.taskFilterSig = '';
        }
        ensureTaskSelection();
        updateTaskFilterButtons();
        renderTaskList();
        renderTaskDetailIfNeeded();
    }
    function updateTaskFilterButtons() {
        const counts = taskCounts();
        const sig = JSON.stringify(counts) + '|' + state.taskFilter;
        if (sig === state.taskFilterSig) return;
        state.taskFilterSig = sig;
        document.querySelectorAll('#acViewTasks [data-action="task-filter"]').forEach((btn) => {
            const key = btn.getAttribute('data-filter');
            btn.classList.toggle('active', key === state.taskFilter);
            const count = btn.querySelector('[data-count]');
            if (count) count.textContent = String(counts[key] || 0);
        });
    }
    function renderTaskList(force) {
        if (!state.modalOpen) return;
        const listEl = document.getElementById('acTaskList');
        if (!listEl) return;
        const visible = visibleTasks();
        if (!visible.length) {
            if (state.taskListSig !== '__empty__') {
                state.taskListSig = '__empty__';
                listEl.innerHTML = '<div class="ac-list-empty"><b>没有匹配的任务</b>可以调整筛选条件或搜索关键词。</div>';
            }
            return;
        }
        const sig = visible.map((t) => [t.id, t.status, t.title, t.summary, t.updated_at, t.turns_used, t.mode].join('\u0001')).join('\u0002') + '|' + (state.selectedTaskId || '');
        if (!force && sig === state.taskListSig) return;
        state.taskListSig = sig;
        listEl.innerHTML = visible.map((t) => {
            const selected = t.id === state.selectedTaskId;
            const snippet = t.status === 'running' ? '正在执行，完成后会更新摘要…' : (t.summary || '暂无摘要');
            return `<div class="ac-task-row${selected ? ' selected' : ''}" data-action="select-task" data-id="${esc(t.id)}" role="button" tabindex="0">
                <div class="ac-task-status-icon ${esc(t.status)}">${statusIcon(t.status)}</div>
                <div class="ac-task-main">
                    <div class="ac-task-title-row">
                        <div class="ac-task-title">${esc(t.title)}</div>
                        <span class="ac-pill ${esc(t.status)}">${esc(taskStatusLabel(t.status))}</span>
                    </div>
                    <div class="ac-task-snippet">${esc(snippet)}</div>
                    <div class="ac-task-row-foot">
                        ${modeBadge(t.mode)}
                        <span class="ac-task-turns">${Number(t.turns_used) || 0} 轮</span>
                        <span class="ac-task-time">${esc(fmtTime(t.updated_at))}</span>
                    </div>
                </div>
            </div>`;
        }).join('');
    }
    function renderTaskDetailIfNeeded(force) {
        if (!state.modalOpen) return;
        const detail = document.getElementById('acTaskDetail');
        if (!detail) return;
        const t = state.tasks.find((x) => x.id === state.selectedTaskId) || null;
        const f = state.followup;
        const sig = t
            ? [state.selectedTaskId, t.status, t.title, t.summary, t.turns_used, t.mode, t.updated_at,
                f.open ? '1' : '0', f.submitting ? '1' : '0', f.sourceId || '', f.childId || '',
                f.waitingAfterResult ? '1' : '0', state.interruptingId || ''].join('|')
            : '__none__';
        if (!force && sig === state.taskDetailSig) return;
        const active = document.activeElement;
        const preserveFocus = !!(active && detail.contains(active) && active.id === 'acFollowupInput');
        let caretStart = null;
        let caretEnd = null;
        if (preserveFocus) {
            try { caretStart = active.selectionStart; caretEnd = active.selectionEnd; } catch (_) { /* ignore */ }
        }
        state.taskDetailSig = sig;
        if (!t) {
            detail.innerHTML = `<div class="ac-detail-empty"><div class="ac-empty-icon">${icon('tasks')}</div><div>选择左侧任务<br>查看摘要、详情与可用操作</div></div>`;
            return;
        }
        const canFollow = t.status === 'completed' || t.status === 'failed';
        const running = t.status === 'running';
        const submitting = f.submitting;
        const pendingSource = submitting && f.sourceId === t.id;
        const summaryHtml = running
            ? `<div class="ac-summary-box running"><span class="ac-spinner"></span><span>正在执行并整理结论，完成后会更新摘要。</span></div>`
            : `<div class="ac-summary-box ${esc(t.status)}">${esc(t.summary || '暂无摘要')}</div>`;
        const followupHtml = f.open && canFollow ? `<div class="ac-followup">
            <div class="ac-followup-hint">追加指令会作为新的任务记录继续执行；原任务摘要保留。</div>
            <textarea id="acFollowupInput" placeholder="例如：补充 2025 年客户案例，并核对引用来源。" ${submitting ? 'disabled' : ''}>${esc(f.draft || '')}</textarea>
            <div class="ac-followup-actions">
                <button type="button" class="ac-btn sm" data-action="followup-cancel" ${submitting ? 'disabled' : ''}>取消</button>
                <button type="button" class="ac-btn primary sm" data-action="followup-submit" data-id="${esc(t.id)}" ${submitting ? 'disabled' : ''}>${submitting ? '<span class="ac-spinner"></span>正在创建任务…' : icon('play') + '开始续跑'}</button>
            </div>
            ${submitting ? `<div class="ac-followup-pending"><span class="ac-spinner"></span><span>${f.waitingAfterResult
                ? '续跑已结束，正在等待任务列表刷新…'
                : '已提交，正在等待新的任务记录出现在列表中…'}</span></div>` : ''}
        </div>` : '';
        let footHtml = '';
        if (running) {
            const busyInterrupt = state.interruptingId === t.id;
            footHtml = `<button type="button" class="ac-btn danger" data-action="interrupt-task" data-id="${esc(t.id)}" ${busyInterrupt ? 'disabled' : ''}>${busyInterrupt ? '<span class="ac-spinner"></span>正在中断…' : icon('stop') + '中断任务'}</button><span class="ac-detail-hint">任务运行中，完成后可追加指令继续。</span>`;
        } else if (canFollow) {
            if (!f.open) {
                footHtml = `<button type="button" class="ac-btn primary" data-action="followup-open" data-id="${esc(t.id)}" ${submitting ? 'disabled title="正在创建续跑任务"' : ''}>${icon('message')}继续执行</button><span class="ac-detail-hint">可追加指令，在新的任务中继续推进；提交后由后端创建新任务记录。</span>`;
            }
        } else if (t.status === 'interrupted') {
            footHtml = `<button type="button" class="ac-btn" disabled title="已中断的任务不可续跑">${icon('message')}继续执行</button><span class="ac-detail-hint">已中断的任务不可续跑；可在对话中重新发起同类任务。</span>`;
        }
        detail.innerHTML = `
            <div class="ac-task-detail-head">
                <div class="ac-task-detail-title">${esc(t.title)}</div>
                <span class="ac-pill ${esc(t.status)}">${esc(taskStatusLabel(t.status))}</span>
            </div>
            <div class="ac-task-detail-meta">
                ${modeBadge(t.mode)}
                <span class="ac-task-id" title="${esc(t.id)}"><span>${esc(shortId(t.id))}</span><button type="button" data-action="copy-task-id" data-id="${esc(t.id)}" aria-label="复制任务 ID">${icon('copy')}</button></span>
            </div>
            <div class="ac-detail-grid">
                <div class="ac-detail-field"><span>已用轮次</span><strong>${Number(t.turns_used) || 0} 轮</strong></div>
                <div class="ac-detail-field"><span>最近更新</span><strong>${esc(fmtTime(t.updated_at))}</strong></div>
            </div>
            <div class="ac-detail-section">
                <div class="ac-detail-section-title">执行摘要</div>
                ${summaryHtml}
            </div>
            ${followupHtml}
            <div class="ac-task-detail-foot">${footHtml}</div>`;
        if (preserveFocus) {
            const input = document.getElementById('acFollowupInput');
            if (input) {
                input.focus({ preventScroll: true });
                try {
                    if (caretStart != null) input.setSelectionRange(caretStart, caretEnd != null ? caretEnd : caretStart);
                } catch (_) { /* ignore */ }
            }
        }
    }
    async function fetchTasksData() {
        if (!state.modalOpen || !scope.sid || !scope.dir) return { ok: false, applied: false };
        const req = beginRequest('tasks');
        const sid = scope.sid;
        const dir = scope.dir;
        try {
            const list = await invoke('subagent_list', { dirPath: dir, sessionId: sid });
            if (!isLatestRequest('tasks', req)) return { ok: true, applied: false };
            applyTasksData(Array.isArray(list) ? list : []);
            return { ok: true, applied: true };
        } catch (e) {
            if (!isLatestRequest('tasks', req)) return { ok: false, applied: false };
            if (!state.tasksLoaded) {
                state.tasksError = errText(e);
                renderTasksView();
                renderTabs();
            } else if (state.followup.submitting && state.followup.waitingAfterResult) {
                state.followup.listFailures += 1;
                if (state.followup.listFailures >= 3) {
                    state.followup.waitingAfterResult = false;
                    state.followup.submitting = false;
                    renderTaskDetailIfNeeded(true);
                    renderTabs();
                    notify('续跑已结束，但任务列表持续刷新失败，请检查项目连接后重试', 'error');
                }
            }
            return { ok: false, applied: false };
        }
    }
    function clearTaskSearchAndFilter() {
        state.taskFilter = 'all';
        state.taskQuery = '';
        const search = document.getElementById('acTaskSearch');
        if (search) search.value = '';
        state.taskFilterSig = '';
    }
    function adoptNewChild(child, fromResult) {
        const f = state.followup;
        const suppressCreateNotice = fromResult || f.resultNotified;
        f.childId = child.id;
        f.submitting = false;
        f.waitingAfterResult = false;
        f.listFailures = 0;
        f.open = false;
        f.draft = '';
        f.resultNotified = false;
        clearTaskSearchAndFilter();
        state.selectedTaskId = child.id;
        if (state.modalOpen && state.view === 'tasks') {
            updateTaskFilterButtons();
            renderTaskList(true);
            renderTaskDetailIfNeeded(true);
        }
        renderTabs();
        if (!suppressCreateNotice) {
            notify(child.status === 'running' ? '续跑任务已创建，正在运行' : '续跑任务已创建', 'info');
        }
    }
    function applyTasksData(list) {
        const normalized = [];
        const seen = new Set();
        for (const raw of list) {
            const t = normalizeTask(raw);
            if (!t || seen.has(t.id)) continue;
            seen.add(t.id);
            normalized.push(t);
        }
        normalized.sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
        if (normalized.length > MAX_TASK_ROWS) normalized.length = MAX_TASK_ROWS;
        state.tasks = normalized;
        state.tasksLoaded = true;
        state.tasksError = '';
        const f = state.followup;
        if (f.submitting && !f.childId && f.sourceId) {
            // 只认提交前不存在的、parent_id 指向源任务的新记录；绝不乐观插入本地假任务。
            let candidate = null;
            for (const t of normalized) {
                if (t.parent_id === f.sourceId && !f.pending.has(t.id)) {
                    if (!candidate || (t.updated_at || 0) > (candidate.updated_at || 0)) candidate = t;
                }
            }
            if (candidate) {
                f.listFailures = 0;
                adoptNewChild(candidate, false);
                return;
            }
            f.listFailures = 0;
        }
        ensureTaskSelection();
        if (state.modalOpen && state.view === 'tasks') {
            renderTasksView();
        }
        renderTabs();
    }
    function selectTaskById(id) {
        if (!id || state.selectedTaskId === id) return;
        const exists = state.tasks.some((t) => t.id === id);
        if (!exists) return;
        state.selectedTaskId = id;
        resetFollowupFormUnlessSubmitting();
        renderTaskList(true);
        renderTaskDetailIfNeeded(true);
    }
    function onTaskFilterSearchChanged() {
        ensureTaskSelection();
        updateTaskFilterButtons();
        renderTaskList(true);
        renderTaskDetailIfNeeded();
    }
    function openFollowup() {
        const t = state.tasks.find((x) => x.id === state.selectedTaskId);
        if (!t || !(t.status === 'completed' || t.status === 'failed') || state.followup.submitting) return;
        state.followup.open = true;
        state.followup.draft = '';
        state.followup.sourceId = t.id;
        state.followup.childId = null;
        renderTaskDetailIfNeeded(true);
        const input = document.getElementById('acFollowupInput');
        if (input) input.focus();
    }
    function cancelFollowup() {
        if (state.followup.submitting) return;
        state.followup.open = false;
        state.followup.draft = '';
        state.followup.sourceId = null;
        state.followup.childId = null;
        renderTaskDetailIfNeeded(true);
    }
    function submitFollowup(id) {
        if (state.followup.submitting) return;
        if (!scope.sid || !scope.dir) { notify('需要当前会话与项目目录', 'warning'); return; }
        const source = state.tasks.find((x) => x.id === id);
        if (!source) return;
        if (!(source.status === 'completed' || source.status === 'failed')) return;
        const input = document.getElementById('acFollowupInput');
        const text = String((state.followup.draft != null && state.followup.draft !== '')
            ? state.followup.draft
            : (input ? input.value : '')).trim();
        if (!text) {
            notify('请输入追加指令', 'warning');
            if (input) input.focus();
            return;
        }
        const op = captureOp();
        op.followupSourceId = id;
        const token = ++state.followupSeq;
        const pending = new Set();
        state.tasks.forEach((t) => { if (t.parent_id === id) pending.add(t.id); });
        state.followup = {
            open: true,
            draft: text,
            submitting: true,
            sourceId: id,
            childId: null,
            pending,
            token,
            waitingAfterResult: false,
            resultNotified: false,
            listFailures: 0,
        };
        renderTaskDetailIfNeeded(true);
        renderTabs();
        schedulePoll();
        invoke('subagent_followup', {
            dirPath: op.dir,
            sessionId: op.sid,
            subagentId: id,
            message: text,
            maxTurns: 12,
        }).then((result) => handleFollowupResolved(token, op, result), (err) => handleFollowupFailed(token, op, err));
    }
    function parseFollowupResult(result) {
        const text = String(result == null ? '' : result);
        const idMatch = /new_subagent_id=([^\s,)]+)/.exec(text);
        const failedMatch = /failed=(true|false)/.exec(text);
        return {
            newId: idMatch ? idMatch[1] : null,
            failed: failedMatch ? failedMatch[1] === 'true' : null,
        };
    }
    function followupTokenCurrent(token, op) {
        return state.modalOpen
            && token === state.followup.token
            && op.gen === state.generation
            && op.scopeKey === scope.key
            && state.followup.sourceId === op.followupSourceId;
    }
    async function handleFollowupResolved(token, op, result) {
        const parsed = parseFollowupResult(result);
        const current = followupTokenCurrent(token, op);
        if (current) {
            if (!state.followup.childId) {
                const refreshed = await fetchTasksData();
                if (followupTokenCurrent(token, op) && !state.followup.childId) {
                    if (refreshed.ok) {
                        const found = parsed.newId ? state.tasks.find((t) => t.id === parsed.newId) : null;
                        if (found) {
                            adoptNewChild(found, true);
                        } else {
                            state.followup.submitting = false;
                            state.followup.waitingAfterResult = false;
                            state.followup.open = false;
                            state.followup.draft = '';
                            renderTaskDetailIfNeeded(true);
                            renderTabs();
                            notify('续跑已结束，但新任务记录未出现在任务列表中；请刷新后重试', 'warning');
                        }
                    } else {
                        // 列表暂时不可用：继续短轮询，列表恢复后再定位新记录。
                        state.followup.waitingAfterResult = true;
                        renderTaskDetailIfNeeded(true);
                    }
                }
            } else {
                state.followup.waitingAfterResult = false;
            }
            if (followupTokenCurrent(token, op)) schedulePoll();
        }
        // 列表暂时不可用时会继续短轮询；完成通知已经发过，之后记录出现时不再重复“已创建”提示。
        if (current && state.followup.waitingAfterResult) state.followup.resultNotified = true;
        if (parsed.failed === true) {
            notifySessionResult(op.sid, '续跑任务已结束，但执行失败；可在任务摘要中查看原因，或再次续跑', 'warning');
        } else if (parsed.failed === false) {
            notifySessionResult(op.sid, '续跑任务已完成', 'success');
        } else {
            notifySessionResult(op.sid, '续跑任务已结束', 'info');
        }
    }
    async function handleFollowupFailed(token, op, err) {
        const current = followupTokenCurrent(token, op);
        if (current) {
            if (state.followup.childId) {
                // 新任务已经出现，错误交给该任务自身的状态表达，不再保留等待态。
                state.followup.submitting = false;
                state.followup.waitingAfterResult = false;
                state.followup.open = false;
                state.followup.draft = '';
                renderTaskDetailIfNeeded(true);
            } else {
                state.followup.submitting = false;
                state.followup.waitingAfterResult = false;
                renderTaskDetailIfNeeded(true);
                renderTabs();
                await fetchTasksData();
            }
            if (followupTokenCurrent(token, op)) schedulePoll();
        }
        notifySessionResult(op.sid, '续跑失败：' + errText(err), 'error');
    }
    async function interruptTask(id) {
        if (!scope.sid || !scope.dir || state.interruptingId) return;
        const t = state.tasks.find((x) => x.id === id);
        if (!t || t.status !== 'running') return;
        const op = captureOp();
        state.interruptingId = id;
        renderTaskDetailIfNeeded(true);
        try {
            const ok = await invoke('subagent_interrupt', {
                dirPath: op.dir,
                sessionId: op.sid,
                subagentId: id,
            });
            if (!isCurrentOp(op)) return;
            state.interruptingId = null;
            notify(ok ? '任务已中断' : '中断未生效：任务可能已结束或不属于当前会话', ok ? 'warning' : 'info');
            if (state.view === 'tasks') { renderTaskList(true); renderTaskDetailIfNeeded(true); }
            renderTabs();
            await fetchTasksData();
        } catch (e) {
            if (!isCurrentOp(op)) return;
            state.interruptingId = null;
            renderTaskDetailIfNeeded(true);
            notify('中断失败：' + errText(e), 'error');
        }
    }
    async function copyText(text, label) {
        const content = String(text == null ? '' : text);
        if (!content) { notify('没有可复制的内容', 'warning'); return; }
        let ok = false;
        try {
            if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
                await navigator.clipboard.writeText(content);
                ok = true;
            }
        } catch (_) { /* 尝试回落方案 */ }
        if (!ok) {
            try {
                const ta = document.createElement('textarea');
                ta.value = content;
                ta.setAttribute('readonly', '');
                ta.style.position = 'fixed';
                ta.style.opacity = '0';
                document.body.appendChild(ta);
                ta.select();
                ok = document.execCommand('copy');
                ta.remove();
            } catch (_) { ok = false; }
        }
        notify(ok ? `已复制${label || ''}` : `复制${label || ''}失败`, ok ? 'success' : 'warning');
    }

    // ── Workflow ───────────────────────────────────────────────────
    function wfKey(pi, ti) { return pi + ':' + ti; }
    function wfTaskStatus(status) { return WF_STATUS[status] || status || '等待'; }
    function wfTaskCount() {
        return (state.workflow.phases || []).reduce((n, p) => n + (Array.isArray(p.tasks) ? p.tasks.length : 0), 0);
    }
    function workflowLocked() { return !!(activeRun && activeRun.running); }
    function wfProgress(run) {
        const total = run && Number.isFinite(run.totalTasks) ? run.totalTasks : wfTaskCount();
        if (!run) return { done: 0, total, pct: 0 };
        const done = Object.values(run.statuses || {}).filter((s) => s === 'completed' || s === 'failed').length;
        return { done, total, pct: total ? Math.round(done / total * 100) : 0 };
    }
    function wfPhaseState(pi, run) {
        if (!run) return '';
        const phase = state.workflow.phases[pi];
        if (!phase) return '';
        const sts = phase.tasks.map((_, ti) => run.statuses[wfKey(pi, ti)] || 'pending');
        if (sts.length && sts.every((s) => s === 'completed')) return 'completed';
        if (sts.some((s) => s === 'running')) return 'running';
        // 阶段内已无运行中任务时，失败/取消必须优先于 run.running，不能一直显示“运行中”。
        // 仍有运行中任务时上面的 running 分支优先保留。
        if (sts.some((s) => s === 'failed')) return 'failed';
        if (sts.some((s) => s === 'cancelled')) return 'cancelled';
        if (run.running) return 'pending';
        if (run.error) return 'failed';
        if (run.cancelled) return 'cancelled';
        return 'completed';
    }
    function wfPhaseStateLabel(s) {
        return ({ pending: '等待', running: '运行中', completed: '已完成', failed: '有失败', cancelled: '已取消' })[s] || '';
    }
    function buildWorkflowLockBanner(run) {
        const p = wfProgress(run);
        const text = run.cancelRequested
            ? `取消中 · 已完成 ${p.done}/${p.total}`
            : `运行中 · 已完成 ${p.done}/${p.total}`;
        return `<div class="ac-wf-lock">${icon('alert')}<span>另一个会话正在运行 Workflow（${esc(text)}）。运行完成前，全局 Workflow 草稿暂不可编辑或重新运行；请等待完成，或回到原会话查看与取消。</span></div>`;
    }
    function buildWorkflowMetaHTML(run) {
        const p = wfProgress(run);
        let stateClass = '';
        let text = `${state.workflow.phases.length} 个阶段 · ${wfTaskCount()} 个任务`;
        if (run) {
            if (run.running) {
                stateClass = 'running';
                text = run.cancelRequested
                    ? `取消中 · 已完成 ${p.done}/${p.total}`
                    : `运行中 · 已完成 ${p.done}/${p.total}`;
            } else if (run.error) {
                stateClass = 'failed';
                text = `运行失败 · 已完成 ${p.done}/${p.total}`;
            } else if (run.cancelled) {
                stateClass = 'cancelled';
                text = `已取消 · 已完成 ${p.done}/${p.total}`;
            } else if ((run.failedTasks || 0) > 0) {
                stateClass = 'failed';
                text = `完成 ${p.done}/${p.total} · ${run.failedTasks} 个失败`;
            } else {
                stateClass = 'completed';
                text = `已完成 ${p.done}/${p.total}`;
            }
        }
        return `<div class="ac-wf-progress-block" id="acWfMetaBlock">
            <div class="ac-wf-progress-head"><span>执行进度</span><strong>${esc(text)}</strong></div>
            <div class="ac-wf-progress-bar ${stateClass}"><i style="width:${p.pct}%"></i></div>
        </div>`;
    }
    function buildWorkflowConfigHTML() {
        const locked = workflowLocked();
        const disabled = locked ? 'disabled' : '';
        const templateOptions = `<option value="">从模板开始…</option>
            <option value="research"${state.workflowTemplateKey === 'research' ? ' selected' : ''}>资料调研</option>
            <option value="review"${state.workflowTemplateKey === 'review' ? ' selected' : ''}>代码审查</option>
            <option value="compare"${state.workflowTemplateKey === 'compare' ? ' selected' : ''}>方案对比</option>`;
        return `<div class="ac-wf-config">
            <div class="ac-wf-config-top">
                <div class="ac-wf-name-wrap">
                    <span class="ac-wf-mark">${icon('workflow')}</span>
                    <div class="ac-wf-field">
                        <label for="acWfName">Workflow 名称</label>
                        <input id="acWfName" class="ac-wf-name-input" value="${esc(state.workflow.name || '')}" placeholder="Workflow 名称" ${disabled}>
                    </div>
                </div>
                <div class="ac-wf-template-wrap">
                    <label class="ac-wf-field" style="display:block;margin-bottom:4px;">
                        <span style="display:block;font-size:10px;color:var(--ac-muted);margin-bottom:4px;">从模板开始</span>
                        <select id="acWfTemplate" class="ac-wf-select" ${disabled}>${templateOptions}</select>
                    </label>
                </div>
            </div>
            ${buildWorkflowMetaHTML(currentScopeRun())}
        </div>`;
    }
    function buildWorkflowPhasesHTML(run) {
        const locked = workflowLocked();
        let flow = '';
        state.workflow.phases.forEach((phase, pi) => {
            if (pi > 0) flow += `<div class="ac-phase-arrow">${icon('arrowRight')}</div>`;
            const phaseState = wfPhaseState(pi, run) || '';
            const tasksHtml = (Array.isArray(phase.tasks) ? phase.tasks : []).map((task, ti) => {
                const key = wfKey(pi, ti);
                const status = run ? (run.statuses[key] || 'pending') : null;
                const result = run && run.results && run.results[key] ? run.results[key] : '';
                const taskId = `acWfTask-${pi}-${ti}`;
                return `<div class="ac-wf-task${status ? ' is-' + status : ''}">
                    <div class="ac-wf-task-head">
                        <span class="ac-wf-task-no">任务 ${ti + 1}</span>
                        ${status ? `<span class="ac-wf-task-status ${esc(status)}">${esc(wfTaskStatus(status))}</span>` : ''}
                        <button type="button" class="ac-wf-icon-btn" data-action="remove-task" data-phase="${pi}" data-task="${ti}" ${locked || phase.tasks.length <= 1 ? 'disabled' : ''} aria-label="删除任务">${icon('x')}</button>
                    </div>
                    <textarea id="${taskId}" class="ac-wf-task-text" data-wf-task="${pi}:${ti}" rows="2" placeholder="描述这个任务…" ${locked ? 'disabled' : ''}>${esc(task)}</textarea>
                    ${result ? `<div class="ac-wf-task-result">${esc(result)}</div>` : ''}
                </div>`;
            }).join('');
            flow += `<div class="ac-phase ${phaseState ? 'is-' + phaseState : ''}">
                <div class="ac-phase-head">
                    <span class="ac-phase-index">${String(pi + 1).padStart(2, '0')}</span>
                    <input id="acWfPhaseName-${pi}" class="ac-phase-name" data-wf-phase-name="${pi}" value="${esc(phase.name)}" placeholder="阶段名称" aria-label="阶段名称" ${locked ? 'disabled' : ''}>
                    <button type="button" class="ac-wf-icon-btn" data-action="remove-phase" data-phase="${pi}" ${locked || state.workflow.phases.length <= 1 ? 'disabled' : ''} aria-label="删除阶段">${icon('x')}</button>
                </div>
                <div class="ac-phase-sub">
                    <span class="ac-parallel-badge">${icon('parallel')}${phase.tasks.length > 1 ? '并行 ' + phase.tasks.length + ' 个任务' : '1 个任务'}</span>
                    ${phaseState ? `<span class="ac-phase-state ${phaseState}">${wfPhaseStateLabel(phaseState)}</span>` : ''}
                </div>
                <div class="ac-phase-tasks">${tasksHtml}</div>
                <button type="button" class="ac-add-task" data-action="add-task" data-phase="${pi}" ${locked || phase.tasks.length >= 4 ? 'disabled' : ''}>${icon('plus')}添加任务</button>
            </div>`;
        });
        return `<div class="ac-phase-flow">${flow}</div>
            <div class="ac-wf-canvas-foot">
                <button type="button" class="ac-add-phase" data-action="add-phase" ${locked || state.workflow.phases.length >= 5 ? 'disabled' : ''}>${icon('plus')}添加阶段</button>
                <span>阶段顺序执行 · 同阶段任务并行 · 最多 5 个阶段 / 每阶段 4 个任务</span>
            </div>`;
    }
    function buildWorkflowResultHTML(run) {
        if (!run || run.running) return '';
        const p = wfProgress(run);
        const statusClass = run.error ? 'failed' : (run.cancelled ? 'cancelled' : ((run.failedTasks || 0) > 0 ? 'failed' : 'completed'));
        const statusLabel = run.error ? '失败' : (run.cancelled ? '已取消' : ((run.failedTasks || 0) > 0 ? '部分失败' : '已完成'));
        const phaseChips = state.workflow.phases.map((phase, pi) => {
            const st = wfPhaseState(pi, run) || 'pending';
            const tasks = phase.tasks.map((_, ti) => run.statuses[wfKey(pi, ti)] || 'pending');
            const done = tasks.filter((s) => s === 'completed').length;
            const chipIcon = st === 'failed' ? 'x' : st === 'cancelled' ? 'stop' : 'check';
            return `<span class="ac-wf-phase-chip ${st}">${icon(chipIcon)}<b>${String(pi + 1).padStart(2, '0')} ${esc(phase.name || '阶段')}</b> ${done}/${phase.tasks.length}</span>`;
        }).join('');
        let conclusion;
        if (run.error) {
            conclusion = '运行失败：' + run.error;
        } else if (run.cancelled) {
            conclusion = '运行已取消，未完成的任务不会继续执行；可编辑后重新运行。';
        } else if ((run.failedTasks || 0) > 0) {
            conclusion = `有 ${run.failedTasks} 个任务失败，结果可能不完整；可展开完整输出查看原因，或重新运行 Workflow。`;
        } else {
            conclusion = '';
            for (let pi = state.workflow.phases.length - 1; pi >= 0 && !conclusion; pi--) {
                const tasks = state.workflow.phases[pi].tasks || [];
                for (let ti = tasks.length - 1; ti >= 0; ti--) {
                    const r = run.results && run.results[wfKey(pi, ti)];
                    if (r) { conclusion = r; break; }
                }
            }
            if (!conclusion) conclusion = 'Workflow 已完成。';
        }
        const hasOutput = !!(run.output && String(run.output).trim());
        return `<div class="ac-wf-result" id="acWfResult">
            <div class="ac-wf-result-head">
                <div class="ac-wf-result-title">运行结果 <span class="ac-pill ${statusClass}">${statusLabel}</span></div>
                <span class="ac-wf-result-meta">完成 ${p.done}/${p.total}${run.failedTasks ? ` · ${run.failedTasks} 个失败` : ''}</span>
                <button type="button" class="ac-btn sm" data-action="copy-workflow-output" ${hasOutput ? '' : 'disabled'}>${icon('copy')}复制输出</button>
            </div>
            <div class="ac-wf-phase-summary">${phaseChips}</div>
            <div class="ac-wf-result-conclusion">${esc(conclusion)}</div>
            <details class="ac-wf-raw">
                <summary>查看完整输出</summary>
                <pre>${esc(hasOutput ? run.output : '（无输出）')}</pre>
            </details>
        </div>`;
    }
    function buildWorkflowViewHTML() {
        if (!scope.sid || !scope.dir) {
            return viewHead('Workflow', '阶段按顺序执行，同一阶段内的任务并行运行；每个任务复用只读子代理能力，结果会逐项回显。')
                + emptyStateHtml('workflow', '需要当前会话与项目目录', 'Workflow 运行绑定当前会话与项目；请先打开一个项目中的会话，再回到控制台运行 Workflow。', closeConsoleButton());
        }
        const own = currentScopeRun();
        const locked = workflowLocked();
        const cancelling = !!(own && own.cancelRequested);
        const runLabel = locked ? (cancelling ? '取消中…' : '运行中…') : (own ? '重新运行' : '运行 Workflow');
        const saved = state.workflowSaveOk
            ? `<span class="ac-wf-saved" id="acWfSaved" title="草稿保存在本地，跨会话沿用；运行任务作用于当前会话">${icon('check')}草稿已自动保存</span>`
            : `<span class="ac-wf-saved bad" id="acWfSaved" title="浏览器本地存储不可用，草稿不会在重启后保留">${icon('alert')}草稿未能保存到本地</span>`;
        const actions = `${saved}
            <button type="button" class="ac-btn" id="acWfCancelBtn" data-action="cancel-workflow" ${own && own.running && !own.cancelRequested ? '' : 'disabled'}>${icon('stop')}${cancelling ? '取消中…' : '取消运行'}</button>
            <button type="button" class="ac-btn primary" id="acWfRunBtn" data-action="run-workflow" ${locked ? 'disabled' : ''}>${icon('play')}${runLabel}</button>`;
        let html = viewHead('Workflow', '阶段按顺序执行，同一阶段内的任务并行运行；每个任务复用只读子代理能力，结果会逐项回显。', actions);
        if (locked && !own) html += buildWorkflowLockBanner(activeRun);
        html += buildWorkflowConfigHTML();
        html += `<div class="ac-wf-canvas">${buildWorkflowPhasesHTML(own)}</div>`;
        html += buildWorkflowResultHTML(own);
        return html;
    }
    function autoGrowWorkflowTextareas() {
        document.querySelectorAll('#acViewWorkflow .ac-wf-task-text').forEach((ta) => {
            ta.style.height = 'auto';
            ta.style.height = Math.max(38, Math.min(ta.scrollHeight, 96)) + 'px';
        });
    }
    function renderWorkflowView() {
        if (!state.modalOpen) return;
        const el = viewEl('Workflow');
        if (!el) return;
        const active = document.activeElement;
        let activeId = '';
        if (active && el.contains(active) && active.id) activeId = active.id;
        const oldFlow = el.querySelector('.ac-phase-flow');
        const oldScroll = oldFlow ? oldFlow.scrollLeft : 0;
        el.innerHTML = buildWorkflowViewHTML();
        const newFlow = el.querySelector('.ac-phase-flow');
        if (newFlow) newFlow.scrollLeft = oldScroll;
        autoGrowWorkflowTextareas();
        if (activeId) {
            const again = document.getElementById(activeId);
            if (again && el.contains(again) && typeof again.focus === 'function') {
                try { again.focus({ preventScroll: true }); } catch (_) { again.focus(); }
            }
        }
    }
    function clearWorkflowRunDom() {
        const result = document.getElementById('acWfResult');
        if (result) result.remove();
        const wfView = viewEl('Workflow');
        if (wfView) {
            wfView.querySelectorAll('.ac-wf-task-status, .ac-wf-task-result, .ac-phase-state').forEach((node) => node.remove());
            wfView.querySelectorAll('.ac-phase, .ac-wf-task').forEach((node) => {
                ['pending', 'running', 'completed', 'failed', 'cancelled'].forEach((s) => node.classList.remove('is-' + s));
            });
            const meta = document.getElementById('acWfMetaBlock');
            if (meta) meta.outerHTML = buildWorkflowMetaHTML(null);
            const runBtn = document.getElementById('acWfRunBtn');
            if (runBtn) runBtn.innerHTML = icon('play') + '运行 Workflow';
            const cancelBtn = document.getElementById('acWfCancelBtn');
            if (cancelBtn) cancelBtn.disabled = true;
            const saved = document.getElementById('acWfSaved');
            if (saved) updateWorkflowSavedIndicator();
        }
    }
    function invalidateFinishedRunForDraftEdit() {
        if (!activeRun || activeRun.running) return;
        activeRun = null;
        clearWorkflowRunDom();
        renderTabs();
    }
    function notifyWorkflowDraftEdited() {
        if (state.workflowTemplateKey) {
            state.workflowTemplateKey = '';
            const sel = document.getElementById('acWfTemplate');
            if (sel) sel.value = '';
        }
        invalidateFinishedRunForDraftEdit();
        saveWorkflowDraft();
    }
    function onWorkflowNameInput(value) {
        if (workflowLocked()) return;
        state.workflow.name = value;
        notifyWorkflowDraftEdited();
    }
    function onWorkflowPhaseNameInput(pi, value) {
        if (workflowLocked()) return;
        const phase = state.workflow.phases[pi];
        if (!phase) return;
        phase.name = value;
        notifyWorkflowDraftEdited();
    }
    function onWorkflowTaskInput(pi, ti, value, textarea) {
        if (workflowLocked()) return;
        const phase = state.workflow.phases[pi];
        if (!phase || !Array.isArray(phase.tasks) || phase.tasks[ti] === undefined) return;
        phase.tasks[ti] = value;
        if (textarea && textarea.classList) textarea.classList.remove('invalid');
        if (textarea) {
            textarea.style.height = 'auto';
            textarea.style.height = Math.max(38, Math.min(textarea.scrollHeight, 96)) + 'px';
        }
        notifyWorkflowDraftEdited();
    }
    function applyWorkflowTemplate(key) {
        if (workflowLocked()) return;
        const tpl = WORKFLOW_TEMPLATES[key];
        if (!tpl) return;
        state.workflow = clone(tpl);
        state.workflowTemplateKey = key;
        activeRun = null;
        saveWorkflowDraft();
        renderWorkflowView();
        renderTabs();
        notify(`已载入「${tpl.name}」模板`, 'info');
    }
    function renderAfterDraftStructureChange() {
        activeRun = null;
        saveWorkflowDraft();
        renderWorkflowView();
        renderTabs();
    }
    function addWorkflowPhase() {
        if (workflowLocked()) return;
        if (state.workflow.phases.length >= 5) return;
        state.workflow.phases.push({ name: `阶段 ${state.workflow.phases.length + 1}`, tasks: [''] });
        state.workflowTemplateKey = '';
        renderAfterDraftStructureChange();
    }
    function removeWorkflowPhase(pi) {
        if (workflowLocked()) return;
        if (state.workflow.phases.length <= 1) return;
        if (!state.workflow.phases[pi]) return;
        state.workflow.phases.splice(pi, 1);
        state.workflowTemplateKey = '';
        renderAfterDraftStructureChange();
    }
    function addWorkflowTask(pi) {
        if (workflowLocked()) return;
        const p = state.workflow.phases[pi];
        if (!p || p.tasks.length >= 4) return;
        p.tasks.push('');
        state.workflowTemplateKey = '';
        renderAfterDraftStructureChange();
    }
    function removeWorkflowTask(pi, ti) {
        if (workflowLocked()) return;
        const p = state.workflow.phases[pi];
        if (!p || p.tasks.length <= 1 || p.tasks[ti] === undefined) return;
        p.tasks.splice(ti, 1);
        state.workflowTemplateKey = '';
        renderAfterDraftStructureChange();
    }
    function validateWorkflowDraft() {
        const wf = state.workflow;
        if (!wf || !Array.isArray(wf.phases) || !wf.phases.length) {
            notify('至少需要一个阶段', 'warning');
            return null;
        }
        if (wf.phases.length > 5) {
            notify('最多 5 个阶段', 'warning');
            return null;
        }
        for (let pi = 0; pi < wf.phases.length; pi++) {
            const p = wf.phases[pi];
            if (!p || !Array.isArray(p.tasks) || !p.tasks.length) {
                notify(`阶段 ${pi + 1} 至少需要一个任务`, 'warning');
                return null;
            }
            if (p.tasks.length > 4) {
                notify(`阶段 ${pi + 1} 最多 4 个任务`, 'warning');
                return null;
            }
            for (let ti = 0; ti < p.tasks.length; ti++) {
                if (!String(p.tasks[ti] == null ? '' : p.tasks[ti]).trim()) {
                    const el = document.getElementById(`acWfTask-${pi}-${ti}`);
                    if (el) {
                        el.classList.add('invalid');
                        el.focus();
                    }
                    notify('请填写空白任务，或删除后再运行', 'warning');
                    return null;
                }
            }
        }
        for (let pi = 0; pi < wf.phases.length; pi++) {
            if (!String(wf.phases[pi].name || '').trim()) wf.phases[pi].name = `阶段 ${pi + 1}`;
        }
        saveWorkflowDraft();
        return {
            name: String(wf.name || '').trim() || 'Workflow',
            phases: wf.phases.map((p) => ({
                name: String(p.name || '').trim() || '阶段',
                tasks: p.tasks.map((t) => String(t).trim()),
            })),
        };
    }
    function newRunId() {
        if (window.crypto && typeof window.crypto.randomUUID === 'function') return window.crypto.randomUUID();
        return 'wf-' + Date.now() + '-' + Math.random().toString(16).slice(2, 10);
    }
    function normalizeRunResult(run, payload) {
        if (payload && typeof payload === 'object' && Array.isArray(payload.tasks)) {
            // 权威结构化终态：先清空再按后端逐项写入，避免残留旧下标。
            run.statuses = {};
            const total = (run.spec && run.spec.phases) ? run.spec.phases.reduce((n, p) => n + p.tasks.length, 0) : 0;
            for (let pi = 0; pi < (run.spec ? run.spec.phases.length : 0); pi++) {
                const tasks = run.spec.phases[pi].tasks || [];
                for (let ti = 0; ti < tasks.length; ti++) run.statuses[wfKey(pi, ti)] = 'pending';
            }
            payload.tasks.forEach((t) => {
                const key = wfKey(Number(t.phase_index), Number(t.task_index));
                if (run.statuses[key] !== undefined) {
                    run.statuses[key] = String(t.status || 'pending');
                    if (t.summary) run.results[key] = String(t.summary);
                }
            });
            run.totalTasks = Number(payload.total_tasks) || total || run.totalTasks;
            run.failedTasks = Number(payload.failed_tasks) || 0;
            run.cancelled = !!payload.cancelled;
            run.output = payload.output == null ? run.output : String(payload.output);
        } else {
            const text = typeof payload === 'string' ? payload : (payload && payload.output != null ? String(payload.output) : '');
            if (payload && typeof payload === 'object') {
                run.cancelled = !!payload.cancelled;
                if (payload.failed_tasks != null) run.failedTasks = Number(payload.failed_tasks) || 0;
                if (payload.output != null) run.output = String(payload.output);
            } else if (typeof payload === 'string') {
                run.output = payload;
                run.cancelled = /\[workflow 已取消\]/.test(payload);
            }
        }
        finalizeRunStatuses(run);
    }
    function finalizeRunStatuses(run) {
        const states = Object.keys(run.statuses || {}).map((key) => run.statuses[key] || 'pending');
        // 全部任务已完成且没有 failed/cancelled/pending 时，取消令牌只是收尾时序残留，
        // 不能仅凭 cancelled=true 把已经完成的结果显示成“已取消”。
        if (run.cancelled && states.length > 0 && states.every((s) => s === 'completed')) {
            run.cancelled = false;
        }
        let failed = 0;
        Object.keys(run.statuses).forEach((key) => {
            let s = run.statuses[key] || 'pending';
            if (s === 'pending' || s === 'running') {
                s = run.error ? 'failed' : (run.cancelled ? 'cancelled' : 'failed');
                run.statuses[key] = s;
            }
            if (s === 'failed') failed += 1;
        });
        if (!run.cancelled && !run.error) {
            run.failedTasks = Math.max(run.failedTasks || 0, failed);
        } else if (run.error) {
            run.failedTasks = failed;
        } else if (run.cancelled) {
            const reported = Number(run.failedTasks) || 0;
            run.failedTasks = Math.max(reported, failed);
        }
        run.running = false;
        run.cancelRequested = false;
        run.done = true;
    }
    function notifyRunDone(run) {
        if (run.notifiedDone) return;
        run.notifiedDone = true;
        if (run.error) notifySessionResult(run.sid, 'Workflow 运行失败：' + run.error, 'error');
        else if (run.cancelled) notifySessionResult(run.sid, '已取消 Workflow', 'warning');
        else if ((run.failedTasks || 0) > 0) notifySessionResult(run.sid, `Workflow 已完成，${run.failedTasks} 个任务失败`, 'warning');
        else notifySessionResult(run.sid, 'Workflow 已完成', 'success');
    }
    function refreshRunUI(run) {
        if (!state.modalOpen) return;
        if (run && run.scopeKey !== scope.key) {
            // 其它会话的运行只影响全局锁定和徽标，不把它的阶段/结果显示到当前会话。
            renderTabs();
            if (!run.running && state.view === 'workflow') renderWorkflowView();
            return;
        }
        renderTabs();
        if (state.view === 'workflow') renderWorkflowView();
    }
    function finishRun(run, payload) {
        if (activeRun !== run) return;
        normalizeRunResult(run, payload);
        notifyRunDone(run);
        refreshRunUI(run);
    }
    function runWorkflow() {
        if (!state.modalOpen) return;
        if (workflowLocked()) { notify('已有 Workflow 正在运行，请等待完成', 'warning'); return; }
        if (!scope.sid || !scope.dir) { notify('需要当前会话与项目目录', 'warning'); return; }
        const spec = validateWorkflowDraft();
        if (!spec) return;
        const runId = newRunId();
        const statuses = {};
        spec.phases.forEach((p, pi) => p.tasks.forEach((_, ti) => { statuses[wfKey(pi, ti)] = 'pending'; }));
        const run = {
            runId,
            scopeKey: scope.key,
            sid: scope.sid,
            dir: scope.dir,
            spec,
            running: true,
            cancelRequested: false,
            cancelled: false,
            error: '',
            done: false,
            notifiedDone: false,
            statuses,
            results: {},
            output: '',
            failedTasks: 0,
            totalTasks: spec.phases.reduce((n, p) => n + p.tasks.length, 0),
        };
        activeRun = run;
        renderWorkflowView();
        renderTabs();
        (async () => {
            try {
                const result = await invoke('workflow_run_console', {
                    dirPath: run.dir,
                    sessionId: run.sid,
                    runId,
                    spec,
                });
                if (activeRun !== run) return;
                finishRun(run, result);
            } catch (e) {
                if (activeRun !== run) return;
                if (run.done) return;
                run.error = errText(e);
                finishRun(run, { output: run.output, cancelled: false });
            }
        })();
    }
    async function cancelWorkflow() {
        const run = currentScopeRun();
        if (!run || !run.running || run.cancelRequested) return;
        run.cancelRequested = true;
        refreshRunUI(run);
        try {
            const ok = await invoke('workflow_cancel', { runId: run.runId });
            if (activeRun !== run || !run.running) return;
            if (!ok) notify('取消请求未生效：运行可能已经结束，正在等待最终状态', 'warning');
            else notify('已请求取消，等待当前任务收尾…', 'info');
        } catch (e) {
            if (activeRun === run && run.running) {
                run.cancelRequested = false;
                refreshRunUI(run);
                notify('取消请求失败：' + errText(e), 'error');
            }
        }
    }
    function wfEventPayload(event) {
        if (event && typeof event === 'object') {
            if (event.payload && typeof event.payload === 'object') return event.payload;
            return event;
        }
        return {};
    }
    function onWorkflowProgress(raw) {
        const p = wfEventPayload(raw);
        const run = activeRun;
        if (!run || !p || p.run_id !== run.runId) return;
        if (run.done || !run.running) return;
        const pi = Number(p.phase_index);
        const ti = Number(p.task_index);
        const key = (p.phase_index != null && p.task_index != null) ? wfKey(pi, ti) : '';
        let changed = false;
        if (p.status === 'task_running' && key && run.statuses[key] !== undefined) {
            if (run.statuses[key] !== 'running') { run.statuses[key] = 'running'; changed = true; }
        } else if (p.status === 'task_completed' && key && run.statuses[key] !== undefined) {
            run.statuses[key] = 'completed';
            if (p.summary) run.results[key] = String(p.summary);
            changed = true;
        } else if (p.status === 'task_failed' && key && run.statuses[key] !== undefined) {
            run.statuses[key] = 'failed';
            if (p.summary) run.results[key] = String(p.summary);
            changed = true;
        }
        if (!changed) return;
        refreshRunUI(run);
    }
    function onWorkflowDone(raw) {
        const p = wfEventPayload(raw);
        const run = activeRun;
        if (!run || !p || p.run_id !== run.runId) return;
        if (run.done) return;
        run.cancelled = !!p.cancelled;
        if (p.failed_tasks != null) run.failedTasks = Number(p.failed_tasks) || 0;
        if (p.output != null) run.output = String(p.output);
        finishRun(run, { output: run.output, cancelled: run.cancelled, failed_tasks: run.failedTasks });
    }
    let _wfListenerBound = { progress: false, done: false };
    let _wfListenerRetry = 0;
    function setupWorkflowEvents() {
        const ev = window.__TAURI__ && window.__TAURI__.event;
        if (!ev || typeof ev.listen !== 'function') {
            if (_wfListenerRetry++ < 20) setTimeout(setupWorkflowEvents, 500);
            return;
        }
        const bind = (name, flag, handler) => {
            if (_wfListenerBound[flag]) return;
            _wfListenerBound[flag] = true;
            try {
                Promise.resolve(ev.listen(name, handler)).catch(() => {
                    _wfListenerBound[flag] = false;
                    if (_wfListenerRetry++ < 20) setTimeout(setupWorkflowEvents, 500);
                });
            } catch (_) {
                _wfListenerBound[flag] = false;
                if (_wfListenerRetry++ < 20) setTimeout(setupWorkflowEvents, 500);
            }
        };
        bind('workflow:progress', 'progress', (e) => onWorkflowProgress(e));
        bind('workflow:done', 'done', (e) => onWorkflowDone(e));
    }
    // ── 会话切换 / 打开 / 关闭 / 轮询 ─────────────────────────────
    function resetScopeData() {
        state.goal = null;
        state.plan = null;
        state.todo = [];
        state.goalLoaded = false;
        state.planLoaded = false;
        state.todoLoaded = false;
        state.goalError = '';
        state.planError = '';
        state.todoError = '';
        state.goalBusy = '';
        state.goalActionBusy = '';
        state.goalCreateDraft = { objective: '', rounds: '10' };
        state.goalEditDraft = null;
        state.goalCreateFlow = null;
        state.goalViewSig = '';
        state.tasks = [];
        state.tasksLoaded = false;
        state.tasksError = '';
        state.taskFilter = 'all';
        state.taskQuery = '';
        state.selectedTaskId = null;
        state.taskListSig = '';
        state.taskDetailSig = '';
        state.taskFilterSig = '';
        state.followup = freshFollowup();
        state.interruptingId = null;
        state.reqSeq = { goal: 0, tasks: 0 };
        state.tabsSig = '';
        state.contextSig = '';
    }
    function activateScope() {
        applyScopeFromContext();
        state.generation += 1;
        resetScopeData();
        const sub = submodalEl();
        if (sub) sub.innerHTML = '';
        updateViewVisibility();
        renderContext(true);
        renderTabs(true);
        renderCurrentView(true);
        if (scope.sid && scope.agent) fetchGoalData();
        if (scope.sid && scope.dir) fetchTasksData();
    }
    function openAgentConsole() {
        const wasOpen = state.modalOpen;
        const root = ensureChrome();
        if (!wasOpen) {
            const active = document.activeElement;
            const outside = active && active !== document.body && active !== document.documentElement
                && !root.contains(active) && typeof active.focus === 'function';
            state.returnFocusEl = outside ? active : null;
        }
        state.modalOpen = true;
        root.style.display = 'flex';
        if (!['goal', 'tasks', 'workflow'].includes(state.view)) state.view = 'goal';
        // 脚本加载早期事件 API 可能尚未就绪；打开控制台时补一次绑定尝试。
        setupWorkflowEvents();
        activateScope();
        schedulePoll();
        if (!wasOpen) {
            const dialog = root.querySelector('.ac-console-v2');
            if (dialog && typeof dialog.focus === 'function') {
                try { dialog.focus({ preventScroll: true }); } catch (_) { try { dialog.focus(); } catch (_) { /* ignore */ } }
            }
        }
    }
    function restoreFocusAfterClose(opener) {
        const target = (opener && opener.isConnected) ? opener : document.getElementById('agent-console-btn');
        if (!target || typeof target.focus !== 'function') return;
        try {
            target.focus({ preventScroll: true });
        } catch (_) {
            try { target.focus(); } catch (_) { /* ignore */ }
        }
    }
    function closeAgentConsole() {
        const root = rootEl();
        if (!state.modalOpen) {
            if (root) root.style.display = 'none';
            return;
        }
        const opener = state.returnFocusEl;
        state.returnFocusEl = null;
        stopPolling();
        state.modalOpen = false;
        state.generation += 1;
        state.pollAgain = false;
        state.goalEditDraft = null;
        state.goalCreateFlow = null;
        state.followup = freshFollowup();
        state.interruptingId = null;
        const sub = submodalEl();
        if (sub) sub.innerHTML = '';
        if (root) root.style.display = 'none';
        restoreFocusAfterClose(opener);
    }
    function switchTab(view) {
        if (!['goal', 'tasks', 'workflow'].includes(view)) return;
        if (state.view === view) {
            renderTabs(true);
            if (state.modalOpen && view === 'workflow') renderWorkflowView();
            return;
        }
        state.view = view;
        updateViewVisibility();
        renderTabs(true);
        renderCurrentView(true);
        if (state.modalOpen) {
            if ((view === 'goal' && !state.goalLoaded && scope.sid && scope.agent)
                || (view === 'tasks' && !state.tasksLoaded && scope.sid && scope.dir)) {
                schedulePoll(0);
            }
        }
    }
    function stopPolling() {
        if (state.pollTimer) {
            clearTimeout(state.pollTimer);
            state.pollTimer = null;
        }
    }
    function isDocumentHidden() {
        try {
            return document.hidden === true || document.visibilityState === 'hidden';
        } catch (_) { return false; }
    }
    function onDocumentVisibilityChange() {
        if (!state.modalOpen) return;
        if (isDocumentHidden()) {
            stopPolling();
            return;
        }
        // 恢复可见后立即补一次刷新；首次打开仍由 activateScope 直接加载，不依赖可见性。
        if (state.polling) state.pollAgain = true;
        else schedulePoll(0);
    }
    function schedulePoll(delay) {
        if (!state.modalOpen) return;
        if (state.polling) { state.pollAgain = true; return; }
        let ms;
        if (typeof delay === 'number') ms = delay;
        else ms = state.followup.submitting ? FOLLOWUP_POLL_MS : TASK_POLL_MS;
        stopPolling();
        state.pollTimer = setTimeout(runPoll, ms);
    }
    async function runPoll() {
        state.pollTimer = null;
        if (!state.modalOpen) return;
        if (isDocumentHidden()) {
            // 窗口隐藏/最小化期间暂停轮询请求；visibilitychange 恢复可见后重新调度。
            return;
        }
        state.polling = true;
        state.pollAgain = false;
        try {
            await pollOnce();
        } catch (_) {
            // 单次轮询失败不终止轮询；各数据请求自行展示错误并等待下一次重试。
        } finally {
            state.polling = false;
            if (state.modalOpen) schedulePoll(state.pollAgain ? 0 : undefined);
        }
    }
    async function pollOnce() {
        if (!state.modalOpen) return;
        const cur = captureScope();
        if (cur.key !== scope.key) {
            activateScope();
            return;
        }
        const tasks = [];
        if (cur.sid && cur.agent) tasks.push(fetchGoalData());
        if (cur.sid && cur.dir) tasks.push(fetchTasksData());
        await Promise.allSettled(tasks);
        if (!state.modalOpen) return;
        // 会话标题可能来自异步加载的会话列表；无数据变化时 renderContext 不会改 DOM。
        renderContext();
    }

    // ── 页面交互事件 ───────────────────────────────────────────────
    async function onRootClick(ev) {
        const root = rootEl();
        if (!root) return;
        if (ev.target === root) { closeAgentConsole(); return; }
        const tabBtn = ev.target.closest ? ev.target.closest('#acConsoleTabs button[data-view]') : null;
        if (tabBtn) {
            switchTab(tabBtn.getAttribute('data-view'));
            return;
        }
        const el = ev.target.closest ? ev.target.closest('[data-action]') : null;
        if (!el || !root.contains(el)) return;
        const action = el.getAttribute('data-action');
        const id = el.getAttribute('data-id') || '';
        switch (action) {
            case 'close-console':
                closeAgentConsole();
                break;
            case 'create-goal':
                await createGoalFromEmptyForm();
                break;
            case 'open-goal-create':
                openGoalCreate();
                break;
            case 'edit-goal':
                openGoalEditor();
                break;
            case 'pause-goal':
                await adjustGoalAction('pause');
                break;
            case 'resume-goal':
                await adjustGoalAction('resume');
                break;
            case 'complete-goal':
                await adjustGoalAction('complete');
                break;
            case 'retry-goal':
                state.goalError = '';
                renderGoalView(true);
                fetchGoalData();
                break;
            case 'retry-tasks':
                state.tasksError = '';
                renderTasksView();
                fetchTasksData();
                break;
            case 'go-workflow':
                switchTab('workflow');
                break;
            case 'task-filter':
                state.taskFilter = el.getAttribute('data-filter') || 'all';
                onTaskFilterSearchChanged();
                break;
            case 'select-task':
                selectTaskById(id);
                break;
            case 'interrupt-task':
                await interruptTask(id);
                break;
            case 'followup-open':
                openFollowup();
                break;
            case 'followup-cancel':
                cancelFollowup();
                break;
            case 'followup-submit':
                submitFollowup(id);
                break;
            case 'copy-task-id': {
                await copyText(id, '任务 ID');
                break;
            }
            case 'run-workflow':
                runWorkflow();
                break;
            case 'cancel-workflow':
                await cancelWorkflow();
                break;
            case 'copy-workflow-output': {
                const run = currentScopeRun();
                await copyText(run ? run.output : '', ' Workflow 输出');
                break;
            }
            case 'add-phase':
                addWorkflowPhase();
                break;
            case 'remove-phase':
                removeWorkflowPhase(Number(el.getAttribute('data-phase')));
                break;
            case 'add-task':
                addWorkflowTask(Number(el.getAttribute('data-phase')));
                break;
            case 'remove-task':
                removeWorkflowTask(Number(el.getAttribute('data-phase')), Number(el.getAttribute('data-task')));
                break;
            default:
                break;
        }
    }
    function onRootInput(ev) {
        const t = ev.target;
        if (!t || !t.id && !(t.getAttribute && t.getAttribute('data-wf-task'))) return;
        if (t.id === 'acGoalObjectiveInput') {
            state.goalCreateDraft.objective = t.value || '';
            return;
        }
        if (t.id === 'acGoalRoundsInput') {
            state.goalCreateDraft.rounds = t.value || '';
            return;
        }
        if (t.id === 'acTaskSearch') {
            state.taskQuery = t.value || '';
            onTaskFilterSearchChanged();
            return;
        }
        if (t.id === 'acFollowupInput') {
            state.followup.draft = t.value || '';
            return;
        }
        if (t.id === 'acWfName') {
            onWorkflowNameInput(t.value || '');
            return;
        }
        if (t.getAttribute && t.getAttribute('data-wf-phase-name') !== null) {
            onWorkflowPhaseNameInput(Number(t.getAttribute('data-wf-phase-name')), t.value || '');
            return;
        }
        if (t.getAttribute && t.getAttribute('data-wf-task')) {
            const parts = String(t.getAttribute('data-wf-task')).split(':');
            onWorkflowTaskInput(Number(parts[0]), Number(parts[1]), t.value || '', t);
        }
    }
    function onRootKeydown(ev) {
        if (ev.key !== 'Enter' && ev.key !== ' ') return;
        const row = ev.target && ev.target.closest ? ev.target.closest('#acTaskList .ac-task-row') : null;
        if (!row) return;
        ev.preventDefault();
        selectTaskById(row.getAttribute('data-id'));
    }
    function onRootChange(ev) {
        const t = ev.target;
        if (t && t.id === 'acWfTemplate') {
            const key = t.value;
            if (!key) return;
            applyWorkflowTemplate(key);
        }
    }
    function onSubmodalInput(ev) {
        const t = ev.target;
        if (!t) return;
        let draft = null;
        if (t.id === 'acGoalEditObjective' && state.goalEditDraft) {
            state.goalEditDraft.objective = t.value || '';
            draft = state.goalEditDraft;
        } else if (t.id === 'acGoalEditRounds' && state.goalEditDraft) {
            state.goalEditDraft.maxRounds = t.value || '';
            draft = state.goalEditDraft;
        } else if (t.id === 'acGoalCreateObjective' && state.goalCreateFlow) {
            state.goalCreateFlow.objective = t.value || '';
            draft = state.goalCreateFlow;
        } else if (t.id === 'acGoalCreateRounds' && state.goalCreateFlow) {
            state.goalCreateFlow.rounds = t.value || '';
            draft = state.goalCreateFlow;
        }
        if (draft && draft.error) {
            draft.error = '';
            const box = t.closest ? t.closest('.ac-submodal-body') : null;
            const err = box ? box.querySelector('.ac-error-box') : null;
            if (err) err.remove();
        }
    }
    function onSubmodalKeydown(ev) {
        const t = ev.target;
        if (ev.key === 'Escape') {
            ev.preventDefault();
            ev.stopPropagation();
            closeGoalSubmodal();
            return;
        }
        if (ev.key === 'Enter' && t) {
            if (state.goalCreateFlow && state.goalCreateFlow.step === 'form' && t.id === 'acGoalCreateObjective' && (ev.ctrlKey || ev.metaKey)) {
                ev.preventDefault();
                goalCreateNext();
            } else if (state.goalEditDraft && t.id === 'acGoalEditObjective' && (ev.ctrlKey || ev.metaKey)) {
                ev.preventDefault();
                saveGoalModal();
            }
        }
    }
    async function onSubmodalClick(ev) {
        const sub = submodalEl();
        if (!sub) return;
        const backdrop = ev.target.closest ? ev.target.closest('.ac-submodal-backdrop') : null;
        if (backdrop && ev.target === backdrop) { closeGoalSubmodal(); return; }
        const el = ev.target.closest ? ev.target.closest('[data-action]') : null;
        if (!el || !sub.contains(el)) return;
        const action = el.getAttribute('data-action');
        switch (action) {
            case 'goal-modal-cancel':
                closeGoalSubmodal();
                break;
            case 'goal-modal-save':
                await saveGoalModal();
                break;
            case 'goal-rounds-dec':
            case 'goal-rounds-inc': {
                const draft = state.goalEditDraft;
                if (!draft || draft.busy) break;
                const input = document.getElementById('acGoalEditRounds');
                if (!input) break;
                const min = editRoundsMin();
                let cur = parseInt(input.value, 10);
                if (!Number.isFinite(cur)) cur = parseInt(draft.maxRounds, 10);
                if (!Number.isFinite(cur)) cur = min;
                const next = clamp(cur + (action === 'goal-rounds-inc' ? 1 : -1), min, 100);
                input.value = String(next);
                draft.maxRounds = String(next);
                draft.error = '';
                const box = el.closest ? el.closest('.ac-submodal-body') : null;
                const err = box ? box.querySelector('.ac-error-box') : null;
                if (err) err.remove();
                break;
            }
            case 'goal-create-cancel':
                closeGoalSubmodal();
                break;
            case 'goal-create-next':
                goalCreateNext();
                break;
            case 'goal-create-back':
                goalCreateBack();
                break;
            case 'goal-create-confirm':
                await goalCreateConfirm();
                break;
            default:
                break;
        }
    }
    function collectFocusable(container) {
        if (!container) return [];
        const selector = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
        return Array.from(container.querySelectorAll(selector)).filter((el) => {
            if (el.disabled || el.hidden || (el.getAttribute && el.getAttribute('aria-hidden') === 'true')) return false;
            return el.getClientRects().length > 0;
        });
    }
    function activeFocusContainer() {
        if (state.goalCreateFlow || state.goalEditDraft) {
            const sub = submodalEl();
            return sub ? sub.querySelector('.ac-submodal') : null;
        }
        const root = rootEl();
        return root ? root.querySelector('.ac-console-v2') : null;
    }
    function onDocumentKeydown(ev) {
        if (ev.key === 'Tab' && state.modalOpen) {
            const container = activeFocusContainer();
            if (container) {
                const items = collectFocusable(container);
                if (!items.length) {
                    ev.preventDefault();
                    if (typeof container.focus === 'function') container.focus();
                    return;
                }
                const first = items[0];
                const last = items[items.length - 1];
                const active = document.activeElement;
                if (!container.contains(active)) {
                    ev.preventDefault();
                    (ev.shiftKey ? last : first).focus();
                } else if (ev.shiftKey && (active === first || active === container)) {
                    ev.preventDefault();
                    last.focus();
                } else if (!ev.shiftKey && active === last) {
                    ev.preventDefault();
                    first.focus();
                }
            }
            return;
        }
        if (ev.key !== 'Escape') return;
        if (state.goalCreateFlow || state.goalEditDraft) {
            const busy = (state.goalCreateFlow && state.goalCreateFlow.busy) || (state.goalEditDraft && state.goalEditDraft.busy);
            if (!busy) {
                ev.preventDefault();
                closeGoalSubmodal();
            }
            return;
        }
        if (state.modalOpen) {
            ev.preventDefault();
            closeAgentConsole();
        }
    }

    // ── 背景会话目标条（保持原行为） ───────────────────────────────
    let _goalBarSeq = 0;
    window.refreshAgentGoalBar = async function () {
        const bar = document.getElementById('agent-goal-bar');
        if (!bar) return;
        if (!isAgentMode()) { bar.style.display = 'none'; return; }
        const sid = currentSid();
        if (!sid) { bar.style.display = 'none'; return; }
        const seq = ++_goalBarSeq;
        try {
            const g = await invoke('goal_get', { sessionId: sid });
            if (seq !== _goalBarSeq) return;
            if (!isAgentMode() || currentSid() !== sid) return;
            if (!g) { bar.style.display = 'none'; return; }
            const objective = document.getElementById('agent-goal-objective');
            const status = document.getElementById('agent-goal-status');
            const progress = document.getElementById('agent-goal-progress');
            const fill = document.getElementById('agent-goal-fill');
            const toggle = document.getElementById('agent-goal-toggle');
            if (objective) {
                objective.textContent = g.objective;
                objective.title = g.objective;
            }
            if (status) status.textContent = GOAL_STATUS[g.status] || g.status || '';
            if (progress) progress.textContent = `${g.rounds_used}/${g.max_rounds}`;
            if (fill) fill.style.width = `${g.max_rounds > 0 ? Math.min(100, (g.rounds_used / g.max_rounds) * 100) : 0}%`;
            if (toggle) {
                toggle.textContent = g.status === 'active' ? '暂停' : (g.status === 'paused' ? '继续' : '');
                toggle.style.display = (g.status === 'active' || g.status === 'paused') ? '' : 'none';
            }
            bar.style.display = 'flex';
        } catch (_) {
            if (seq === _goalBarSeq) bar.style.display = 'none';
        }
    };
    window.agentGoalBarToggle = async function () {
        const sid = currentSid();
        if (!sid) return;
        const dir = currentDir();
        try {
            const g = await invoke('goal_get', { sessionId: sid });
            if (!g) return;
            if (g.status !== 'active' && g.status !== 'paused') return;
            await invoke(g.status === 'active' ? 'goal_pause' : 'goal_resume', {
                sessionId: sid,
                dirPath: dir || null,
            });
            if (currentSid() === sid) refreshAgentGoalBar();
            if (state.modalOpen && scope.sid === sid) fetchGoalData();
        } catch (e) { notify('操作失败: ' + errText(e), 'error'); }
    };
    window.agentGoalBarEdit = function () {
        return window.agentGoalEdit();
    };
    window.agentGoalEdit = async function () {
        const sid = currentSid();
        const dir = currentDir();
        if (!sid) return;
        let g;
        try {
            g = await invoke('goal_get', { sessionId: sid });
        } catch (e) {
            notify('读取目标失败: ' + errText(e), 'error');
            return;
        }
        if (!g) { notify('当前没有 goal', 'warning'); return; }
        const objective = await inputInPage('目标描述', g.objective);
        if (objective == null) return;
        const roundsRaw = await inputInPage('最大轮次（1-100）', String(g.max_rounds));
        if (roundsRaw == null) return;
        const objectiveText = String(objective).trim();
        if (!objectiveText) { notify('目标描述不能为空', 'warning'); return; }
        const rounds = parseInt(String(roundsRaw).trim(), 10);
        if (!/^\d+$/.test(String(roundsRaw).trim()) || !Number.isFinite(rounds) || rounds < 1 || rounds > 100) {
            notify('最大轮次需为 1–100 的整数', 'warning');
            return;
        }
        try {
            const updated = await invoke('goal_update', {
                sessionId: sid,
                objective: objectiveText,
                maxRounds: rounds,
                dirPath: dir || null,
            });
            if (!updated) notify('目标不存在或已被替换，本次编辑未保存', 'warning');
            if (currentSid() === sid) refreshAgentGoalBar();
            if (state.modalOpen && scope.sid === sid) fetchGoalData();
        } catch (e) { notify('编辑失败: ' + errText(e), 'error'); }
    };
    window.agentGoalComplete = async function () {
        const sid = currentSid();
        if (!sid) return;
        const dir = currentDir();
        try {
            const updated = await invoke('goal_complete', { sessionId: sid, dirPath: dir || null });
            if (updated) notify('goal 已标记完成', 'success');
            else notify('当前没有 goal', 'warning');
            if (currentSid() === sid) refreshAgentGoalBar();
            if (state.modalOpen && scope.sid === sid) fetchGoalData();
        } catch (e) { notify('完成 goal 失败: ' + errText(e), 'error'); }
    };
    window.agentGoalBarComplete = function () {
        return window.agentGoalComplete();
    };

    window.openAgentConsole = openAgentConsole;
    window.closeAgentConsole = closeAgentConsole;
    window.agentConsoleTab = switchTab;

    // ── 初始化 ─────────────────────────────────────────────────────
    setTimeout(() => { if (typeof refreshAgentGoalBar === 'function') refreshAgentGoalBar(); }, 800);
    setInterval(() => {
        if (document.visibilityState === 'visible' && !state.modalOpen) refreshAgentGoalBar();
    }, 5000);
    setupWorkflowEvents();
})();
