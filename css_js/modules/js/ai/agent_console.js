/**
 * Agent 控制台：目标 + 任务中心（P0-1 / P0-2）。
 * 只通过 Tauri invoke 调用后端命令；不直接改业务状态。
 */
(function () {
    let _tab = 'goal';
    let _taskTimer = null;
    let _taskPollPauseUntil = 0;

    function esc(s) {
        return String(s == null ? '' : s)
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;')
            .replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
    }

    function notify(msg, type) {
        if (typeof showNotification === 'function') showNotification(msg, type || 'info', 4000);
        else console.log('[agent-console]', msg);
    }

    /** 页面级单行输入框：替代 window.prompt，返回 Promise<string|null>。 */
    function inputInPage(title, defaultValue) {
        return new Promise((resolve) => {
            const modal = window.showInputModal;
            if (typeof modal !== 'function') {
                notify('当前环境无法显示输入弹窗', 'error');
                resolve(null);
                return;
            }
            modal(title, defaultValue == null ? '' : String(defaultValue),
                (value) => resolve(value), () => resolve(null));
        });
    }

    function invoke(cmd, args) {
        if (!window.__TAURI__ || !window.__TAURI__.core) {
            return Promise.reject(new Error('仅 Tauri 模式可用'));
        }
        return window.__TAURI__.core.invoke(cmd, args || {});
    }

    function currentSid() {
        return typeof currentSessionId === 'string' ? currentSessionId : '';
    }
    function currentDir() {
        return typeof currentRootPath === 'string' ? currentRootPath : '';
    }
    function isOpen() {
        const el = document.getElementById('agent-console-modal');
        return !!el && el.style.display !== 'none';
    }

    function statusLabel(status) {
        return ({
            active: '进行中',
            paused: '已暂停',
            completed: '已完成',
            blocked: '已阻塞',
            running: '运行中',
            failed: '失败',
            interrupted: '已中断',
        })[status] || status || '未知';
    }

    function ensureModal() {
        let el = document.getElementById('agent-console-modal');
        if (el) return el;
        el = document.createElement('div');
        el.id = 'agent-console-modal';
        el.className = 'agent-console-mask';
        el.innerHTML = `
            <div class="agent-console" role="dialog" aria-modal="true">
                <div class="agent-console-head">
                    <strong>Agent 控制台</strong>
                    <button class="agent-console-close" onclick="closeAgentConsole()">✕</button>
                </div>
                <div class="agent-console-tabs">
                    <button data-tab="goal" class="active" onclick="agentConsoleTab('goal')">目标</button>
                    <button data-tab="tasks" onclick="agentConsoleTab('tasks')">任务</button>
                    <button data-tab="workflow" onclick="agentConsoleTab('workflow')">Workflow</button>
                </div>
                <div class="agent-console-body" id="agent-console-body"></div>
            </div>`;
        el.addEventListener('click', (e) => { if (e.target === el) closeAgentConsole(); });
        document.body.appendChild(el);
        return el;
    }

    function setBody(html) {
        const body = document.getElementById('agent-console-body');
        if (body) body.innerHTML = html;
    }

    async function renderGoal() {
        const sid = currentSid();
        if (!sid) {
            setBody('<div class="agent-console-empty">当前没有会话。先进入一个 Agent 对话再设置目标。</div>');
            return;
        }
        if (typeof chatMode !== 'undefined' && chatMode !== 'rag') {
            setBody('<div class="agent-console-empty">目标仅在 Agent 模式可用。请切换到 Agent 后重试。</div>');
            return;
        }
        setBody('<div class="agent-console-loading">加载目标…</div>');
        try {
            const g = await invoke('goal_get', { sessionId: sid });
            let plan = null;
            try { plan = await invoke('plan_get', { dirPath: currentDir(), sessionId: sid }); } catch (_) { /* ignore */ }
            let todo = null;
            try {
                const raw = await invoke('todo_get', { sessionId: sid });
                todo = raw ? JSON.parse(raw) : null;
            } catch (_) { /* ignore */ }

            let html = '';
            if (g) {
                const pct = g.max_rounds > 0 ? Math.min(100, Math.round((g.rounds_used / g.max_rounds) * 100)) : 0;
                html += `<div class="agent-console-card">
                    <div class="agent-console-goal-head">
                        <b>${esc(g.objective)}</b>
                        <span class="agent-console-status">${statusLabel(g.status)}</span>
                    </div>
                    <div class="agent-console-meta">轮次：${g.rounds_used}/${g.max_rounds} · 剩余 ${Math.max(0, g.max_rounds - g.rounds_used)}</div>
                    <div class="agent-console-track"><div class="agent-console-fill" style="width:${pct}%"></div></div>
                    <div class="agent-console-actions">
                        ${g.status === 'active' ? '<button onclick="agentGoalPause()">暂停</button>' : ''}
                        ${g.status === 'paused' ? '<button onclick="agentGoalResume()">继续</button>' : ''}
                        ${g.status !== 'completed' ? '<button onclick="agentGoalEdit()">编辑</button>' : ''}
                        ${g.status !== 'completed' ? '<button onclick="agentGoalComplete()">标记完成</button>' : ''}
                    </div>
                </div>`;
            } else {
                html += '<div class="agent-console-empty">当前会话没有 goal。</div>';
            }
            if (todo && todo.length) {
                html += `<div class="agent-console-card">
                    <div><b>任务清单</b></div>
                    <div class="agent-console-summary">${todo.map(([done, text]) => `${done ? '[x]' : '[ ]'} ${esc(text)}`).join('\n')}</div>
                </div>`;
            }
            if (plan) {
                html += `<div class="agent-console-card">
                    <div><b>已批准计划</b></div>
                    <div class="agent-console-meta">${esc(plan.goal || '')}</div>
                    <div class="agent-console-summary">${esc((plan.steps || []).map((s, i) => `${i + 1}. ${s}`).join('\n'))}</div>
                </div>`;
            }
            html += `<div class="agent-console-form">
                <div class="agent-console-form-title">新建目标</div>
                <input id="agent-goal-objective" placeholder="目标（可验收）">
                <input id="agent-goal-rounds" type="number" min="1" max="100" value="10" title="最大轮次">
                <button onclick="agentGoalCreate()">创建 goal</button>
            </div>`;
            setBody(html);
        } catch (e) {
            setBody(`<div class="agent-console-error">${esc(e.message || e)}</div>`);
        }
    }

    function fmtTime(sec) {
        if (!sec) return '';
        const d = new Date(Number(sec) * 1000);
        return `${d.getMonth() + 1}-${d.getDate()} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
    }

    async function renderTasks(silent) {
        if (!silent) setBody('<div class="agent-console-loading">加载任务…</div>');
        try {
            const list = await invoke('subagent_list');
            if (!list || !list.length) {
                setBody('<div class="agent-console-empty">当前没有任务。让 Agent 做深度调研或 workflow 后，这里会出现子任务。</div>');
                return;
            }
            let html = '<div class="agent-console-list">';
            list.forEach(r => {
                const busy = r.status === 'running';
                const canFollow = !busy && r.status !== 'interrupted';
                html += `<div class="agent-console-card">
                    <div class="agent-console-goal-head">
                        <b>${esc(r.task || r.id)}</b>
                        <span class="agent-console-status status-${esc(r.status)}">${statusLabel(r.status)}</span>
                    </div>
                    <div class="agent-console-meta">${esc(r.mode)} · ${r.turns_used} 轮 · ${fmtTime(r.updated_at)}</div>
                    <div class="agent-console-summary">${esc(r.summary || (busy ? '运行中…' : ''))}</div>
                    <div class="agent-console-actions">
                        <button onclick="agentSubagentFollowup('${esc(r.id)}')" ${canFollow ? '' : 'disabled'}>继续</button>
                        <button onclick="agentSubagentInterrupt('${esc(r.id)}')" ${!busy ? 'disabled' : ''}>中断</button>
                    </div>
                </div>`;
            });
            html += '</div>';
            setBody(html);
        } catch (e) {
            if (!silent) setBody(`<div class="agent-console-error">${esc(e.message || e)}</div>`);
        }
    }

    function stopTaskPolling() {
        if (_taskTimer) {
            clearInterval(_taskTimer);
            _taskTimer = null;
        }
    }

    function startTaskPolling() {
        stopTaskPolling();
        _taskTimer = setInterval(() => {
            if (_tab === 'tasks' && isOpen() && Date.now() >= _taskPollPauseUntil) renderTasks(true);
        }, 2000);
    }

    function renderTab(tab) {
        _tab = tab;
        document.querySelectorAll('.agent-console-tabs button').forEach(b => {
            b.classList.toggle('active', b.dataset.tab === tab);
        });
        stopTaskPolling();
        if (tab === 'goal') renderGoal();
        else if (tab === 'tasks') {
            renderTasks(false);
            startTaskPolling();
        } else if (tab === 'workflow') {
            renderWorkflow();
        }
    }

    window.openAgentConsole = function () {
        ensureModal().style.display = 'flex';
        renderTab(_tab || 'goal');
    };
    window.closeAgentConsole = function () {
        stopTaskPolling();
        const el = document.getElementById('agent-console-modal');
        if (el) el.style.display = 'none';
    };
    window.agentConsoleTab = renderTab;

    window.agentGoalCreate = async function () {
        const sid = currentSid();
        const objective = (document.getElementById('agent-goal-objective') || {}).value || '';
        const rounds = parseInt((document.getElementById('agent-goal-rounds') || {}).value, 10) || 10;
        if (!sid || !objective.trim()) { notify('需要会话和目标', 'warning'); return; }
        try {
            await invoke('goal_create', {
                sessionId: sid,
                objective: objective.trim(),
                maxRounds: rounds,
                dirPath: currentDir(),
            });
            notify('goal 已创建', 'success');
            await renderGoal();
            refreshAgentGoalBar();
        } catch (e) { notify('创建 goal 失败: ' + (e.message || e), 'error'); }
    };
    window.agentGoalPause = async function () {
        const sid = currentSid();
        if (!sid) return;
        try {
            await invoke('goal_pause', { sessionId: sid, dirPath: currentDir() });
            await renderGoal();
            refreshAgentGoalBar();
        } catch (e) { notify('暂停失败: ' + (e.message || e), 'error'); }
    };
    window.agentGoalResume = async function () {
        const sid = currentSid();
        if (!sid) return;
        try {
            await invoke('goal_resume', { sessionId: sid, dirPath: currentDir() });
            await renderGoal();
            refreshAgentGoalBar();
        } catch (e) { notify('继续失败: ' + (e.message || e), 'error'); }
    };
    window.agentGoalEdit = async function () {
        const sid = currentSid();
        if (!sid) return;
        const g = await invoke('goal_get', { sessionId: sid });
        if (!g) { notify('当前没有 goal', 'warning'); return; }
        const objective = await inputInPage('目标描述', g.objective);
        if (objective == null) return;
        const roundsRaw = await inputInPage('最大轮次（1-100）', String(g.max_rounds));
        if (roundsRaw == null) return;
        const maxRounds = parseInt(roundsRaw, 10);
        if (!objective.trim() || !Number.isFinite(maxRounds)) { notify('目标或轮次不合法', 'warning'); return; }
        try {
            await invoke('goal_update', {
                sessionId: sid,
                objective: objective.trim(),
                maxRounds,
                dirPath: currentDir(),
            });
            await renderGoal();
            refreshAgentGoalBar();
        } catch (e) { notify('编辑失败: ' + (e.message || e), 'error'); }
    };
    window.agentGoalComplete = async function () {
        const sid = currentSid();
        if (!sid) return;
        try {
            await invoke('goal_complete', { sessionId: sid, dirPath: currentDir() });
            notify('goal 已标记完成', 'success');
            await renderGoal();
            refreshAgentGoalBar();
        } catch (e) { notify('完成 goal 失败: ' + (e.message || e), 'error'); }
    };

    window.agentSubagentInterrupt = async function (id) {
        try {
            const ok = await invoke('subagent_interrupt', { subagentId: id });
            notify(ok ? '已取消任务' : '任务不存在', ok ? 'success' : 'warning');
            renderTasks(false);
        } catch (e) { notify('中断失败: ' + (e.message || e), 'error'); }
    };
    window.agentSubagentFollowup = async function (id) {
        const sid = currentSid();
        const dir = currentDir();
        if (!sid || !dir) { notify('需要会话和目录', 'warning'); return; }
        const message = await inputInPage('给任务追加指令：', '');
        if (!message || !message.trim()) return;
        try {
            notify('任务续跑中…', 'info');
            const result = await invoke('subagent_followup', {
                dirPath: dir,
                sessionId: sid,
                subagentId: id,
                message: message.trim(),
                maxTurns: 12,
            });
            await renderTasks(false);
            _taskPollPauseUntil = Date.now() + 15000;
            const body = document.getElementById('agent-console-body');
            if (body) {
                const pre = document.createElement('pre');
                pre.className = 'agent-console-pre';
                pre.textContent = result;
                body.appendChild(pre);
            }
            notify('任务续跑完成', 'success');
        } catch (e) { notify('续跑失败: ' + (e.message || e), 'error'); }
    };

    // ── Workflow 可视化运行器 ──────────────────────────────────────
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
    let _workflowSpec = loadWorkflowDraft();
    let _workflowRun = null;

    function defaultWorkflowSpec() {
        return JSON.parse(JSON.stringify(WORKFLOW_TEMPLATES.research));
    }
    function loadWorkflowDraft() {
        try {
            const raw = localStorage.getItem(WORKFLOW_DRAFT_KEY);
            if (!raw) return defaultWorkflowSpec();
            const spec = JSON.parse(raw);
            if (!spec || !Array.isArray(spec.phases) || !spec.phases.length) return defaultWorkflowSpec();
            spec.phases = spec.phases.slice(0, 5).map((p, i) => ({
                name: String((p && p.name) || `Phase ${i + 1}`),
                tasks: Array.isArray(p && p.tasks) && p.tasks.length ? p.tasks.slice(0, 4).map(t => String(t || '')) : [''],
            }));
            return spec;
        } catch (_) {
            return defaultWorkflowSpec();
        }
    }
    function saveWorkflowDraft() {
        try { localStorage.setItem(WORKFLOW_DRAFT_KEY, JSON.stringify(_workflowSpec)); } catch (_) { /* ignore */ }
    }
    function wfKey(pi, ti) { return `${pi}:${ti}`; }
    function wfStatusLabel(status) {
        return ({ running: '运行中', completed: '完成', failed: '失败' })[status] || '等待';
    }
    function wfRunTotal() {
        return (_workflowSpec.phases || []).reduce((n, p) => n + (p.tasks ? p.tasks.length : 0), 0);
    }
    function wfRunDone() {
        if (!_workflowRun) return 0;
        return Object.values(_workflowRun.statuses).filter(s => s === 'completed' || s === 'failed').length;
    }
    function wfTaskSummary(pi, ti) {
        return _workflowRun && _workflowRun.results ? (_workflowRun.results[wfKey(pi, ti)] || '') : '';
    }

    function renderWorkflow() {
        if (!currentSid() || !currentDir()) {
            setBody('<div class="agent-console-empty">需要先打开一个 Agent 会话，才能运行 workflow。</div>');
            return;
        }
        const running = !!(_workflowRun && _workflowRun.running);
        const total = wfRunTotal();
        const done = wfRunDone();
        const pct = total > 0 ? Math.round((done / total) * 100) : 0;
        let html = `<div class="wf-toolbar">
            <input id="wf-name" class="wf-name" value="${esc(_workflowSpec.name || '')}" ${running ? 'disabled' : ''}
                oninput="workflowUpdateName(this.value)" placeholder="workflow 名称">
            <select class="wf-template" ${running ? 'disabled' : ''} onchange="workflowApplyTemplate(this.value)">
                <option value="">选择模板…</option>
                <option value="research">资料调研</option>
                <option value="review">代码审查</option>
                <option value="compare">方案对比</option>
            </select>
            <button class="wf-run" onclick="workflowRun()" ${running ? 'disabled' : ''}>运行</button>
            <button class="wf-cancel" onclick="workflowCancel()" ${running ? '' : 'disabled'}>取消</button>
        </div>
        <div class="wf-meta">
            <span>${_workflowSpec.phases.length} phases · ${total} tasks</span>
            <span>${running ? '运行中' : (_workflowRun ? '已结束' : '未运行')}</span>
        </div>
        <div class="wf-progress"><div class="wf-progress-fill" style="width:${pct}%"></div></div>
        <div class="wf-phases">`;

        _workflowSpec.phases.forEach((phase, pi) => {
            html += `<div class="wf-phase">
                <div class="wf-phase-head">
                    <span class="wf-phase-index">Phase ${pi + 1}</span>
                    <input class="wf-phase-name" value="${esc(phase.name || '')}" ${running ? 'disabled' : ''}
                        oninput="workflowUpdatePhaseName(${pi}, this.value)" placeholder="阶段名称">
                    <button class="wf-icon-btn" onclick="workflowRemovePhase(${pi})" ${running || _workflowSpec.phases.length <= 1 ? 'disabled' : ''} title="删除阶段">✕</button>
                </div>
                <div class="wf-tasks">`;
            (phase.tasks || []).forEach((task, ti) => {
                const status = _workflowRun && _workflowRun.statuses ? _workflowRun.statuses[wfKey(pi, ti)] : '';
                const summary = wfTaskSummary(pi, ti);
                html += `<div class="wf-task">
                    <span class="wf-status status-${esc(status || 'pending')}" title="${esc(wfStatusLabel(status))}">${esc(wfStatusLabel(status))}</span>
                    <input class="wf-task-input" value="${esc(task || '')}" ${running ? 'disabled' : ''}
                        oninput="workflowUpdateTask(${pi}, ${ti}, this.value)" placeholder="任务描述">
                    <button class="wf-icon-btn" onclick="workflowRemoveTask(${pi}, ${ti})" ${running || phase.tasks.length <= 1 ? 'disabled' : ''} title="删除任务">✕</button>
                    ${summary ? `<div class="wf-task-result">${esc(summary)}</div>` : ''}
                </div>`;
            });
            html += `<button class="wf-add-task" onclick="workflowAddTask(${pi})" ${running || phase.tasks.length >= 4 ? 'disabled' : ''}>+ task</button>
                </div>
            </div>`;
        });
        html += `</div>
            <button class="wf-add-phase" onclick="workflowAddPhase()" ${running || _workflowSpec.phases.length >= 5 ? 'disabled' : ''}>+ phase</button>
            <pre id="wf-output" class="agent-console-pre">${esc((_workflowRun && _workflowRun.output) || '尚未运行。')}</pre>`;
        setBody(html);
    }

    function workflowUpdateName(v) {
        if (_workflowRun && _workflowRun.running) return;
        _workflowSpec.name = v;
        saveWorkflowDraft();
    }
    function workflowUpdatePhaseName(pi, v) {
        if (_workflowRun && _workflowRun.running) return;
        if (_workflowSpec.phases[pi]) { _workflowSpec.phases[pi].name = v; saveWorkflowDraft(); }
    }
    function workflowUpdateTask(pi, ti, v) {
        if (_workflowRun && _workflowRun.running) return;
        const p = _workflowSpec.phases[pi];
        if (p && p.tasks[ti] !== undefined) {
            p.tasks[ti] = v;
            _workflowRun = null;
            saveWorkflowDraft();
        }
    }
    window.workflowUpdateName = workflowUpdateName;
    window.workflowUpdatePhaseName = workflowUpdatePhaseName;
    window.workflowUpdateTask = workflowUpdateTask;
    window.workflowApplyTemplate = function (key) {
        if (!WORKFLOW_TEMPLATES[key] || (_workflowRun && _workflowRun.running)) return;
        _workflowSpec = JSON.parse(JSON.stringify(WORKFLOW_TEMPLATES[key]));
        _workflowRun = null;
        saveWorkflowDraft();
        renderWorkflow();
    };
    window.workflowAddPhase = function () {
        if (_workflowSpec.phases.length >= 5) return;
        _workflowSpec.phases.push({ name: `Phase ${_workflowSpec.phases.length + 1}`, tasks: [''] });
        _workflowRun = null;
        saveWorkflowDraft();
        renderWorkflow();
    };
    window.workflowRemovePhase = function (pi) {
        if (_workflowSpec.phases.length <= 1 || _workflowRun && _workflowRun.running) return;
        _workflowSpec.phases.splice(pi, 1);
        _workflowRun = null;
        saveWorkflowDraft();
        renderWorkflow();
    };
    window.workflowAddTask = function (pi) {
        const p = _workflowSpec.phases[pi];
        if (!p || p.tasks.length >= 4) return;
        p.tasks.push('');
        _workflowRun = null;
        saveWorkflowDraft();
        renderWorkflow();
    };
    window.workflowRemoveTask = function (pi, ti) {
        const p = _workflowSpec.phases[pi];
        if (!p || p.tasks.length <= 1 || _workflowRun && _workflowRun.running) return;
        p.tasks.splice(ti, 1);
        _workflowRun = null;
        saveWorkflowDraft();
        renderWorkflow();
    };

    window.workflowRun = async function () {
        if (!currentSid() || !currentDir()) { notify('需要会话和目录', 'warning'); return; }
        if (_workflowRun && _workflowRun.running) return;
        const phases = _workflowSpec.phases
            .map(p => ({ name: (p.name || '').trim(), tasks: (p.tasks || []).map(t => (t || '').trim()).filter(Boolean) }))
            .filter(p => p.tasks.length);
        if (!phases.length) { notify('至少需要一个有任务的 phase', 'warning'); return; }
        if (phases.length > 5) { notify('最多 5 个 phase', 'warning'); return; }
        for (const p of phases) {
            if (p.tasks.length > 4) { notify('每个 phase 最多 4 个 task', 'warning'); return; }
        }
        const runId = (window.crypto && window.crypto.randomUUID)
            ? window.crypto.randomUUID()
            : `wf-${Date.now()}`;
        _workflowRun = { runId, running: true, statuses: {}, results: {}, output: '', failed: 0 };
        renderWorkflow();
        try {
            const output = await invoke('workflow_run_console', {
                dirPath: currentDir(),
                sessionId: currentSid(),
                runId,
                spec: { name: (_workflowSpec.name || 'workflow').trim(), phases },
            });
            if (_workflowRun && _workflowRun.runId === runId) {
                _workflowRun.running = false;
                _workflowRun.output = output;
                if (_tab === 'workflow' && isOpen()) renderWorkflow();
            }
        } catch (e) {
            if (_workflowRun && _workflowRun.runId === runId) {
                _workflowRun.running = false;
                _workflowRun.output = `运行失败：${e.message || e}`;
                if (_tab === 'workflow' && isOpen()) renderWorkflow();
            }
        }
    };
    window.workflowCancel = async function () {
        if (!_workflowRun || !_workflowRun.running) return;
        try {
            const ok = await invoke('workflow_cancel', { runId: _workflowRun.runId });
            notify(ok ? '已请求取消 workflow' : 'workflow 已结束', ok ? 'warning' : 'info');
        } catch (e) { notify('取消失败: ' + (e.message || e), 'error'); }
    };

    function onWorkflowProgress(p) {
        if (!_workflowRun || p.run_id !== _workflowRun.runId) return;
        const key = (p.phase_index != null && p.task_index != null) ? wfKey(p.phase_index, p.task_index) : '';
        if (p.status === 'task_running' && key) _workflowRun.statuses[key] = 'running';
        if (p.status === 'task_completed' && key) {
            _workflowRun.statuses[key] = 'completed';
            if (p.summary) _workflowRun.results[key] = p.summary;
        }
        if (p.status === 'task_failed' && key) {
            _workflowRun.statuses[key] = 'failed';
            _workflowRun.failed = p.failed_tasks || (_workflowRun.failed + 1);
            if (p.summary) _workflowRun.results[key] = p.summary;
        }
        if (p.status === 'task_completed') {
            _workflowRun.failed = p.failed_tasks || _workflowRun.failed;
        }
        if (_tab === 'workflow' && isOpen()) renderWorkflow();
    }
    function onWorkflowDone(p) {
        if (!_workflowRun || p.run_id !== _workflowRun.runId) return;
        _workflowRun.running = false;
        _workflowRun.cancelled = !!p.cancelled;
        _workflowRun.output = p.output || _workflowRun.output;
        if (p.failed_tasks != null) _workflowRun.failed = p.failed_tasks;
        if (_tab === 'workflow' && isOpen()) renderWorkflow();
        notify(p.cancelled ? 'workflow 已取消' : 'workflow 已完成', p.cancelled ? 'warning' : 'success');
    }
    let _wfEventRetry = 0;
    function setupWorkflowEvents() {
        if (!window.__TAURI__ || !window.__TAURI__.event || !window.__TAURI__.event.listen) {
            if (_wfEventRetry++ < 20) setTimeout(setupWorkflowEvents, 500);
            return;
        }
        window.__TAURI__.event.listen('workflow:progress', (e) => onWorkflowProgress(e.payload || {}));
        window.__TAURI__.event.listen('workflow:done', (e) => onWorkflowDone(e.payload || {}));
    }
    setTimeout(setupWorkflowEvents, 0);

    // ── 会话内 Goal 条 ─────────────────────────────────────────────
    window.refreshAgentGoalBar = async function () {
        const bar = document.getElementById('agent-goal-bar');
        if (!bar) return;
        if (typeof chatMode !== 'undefined' && chatMode !== 'rag') {
            bar.style.display = 'none';
            return;
        }
        const sid = currentSid();
        if (!sid) { bar.style.display = 'none'; return; }
        try {
            const g = await invoke('goal_get', { sessionId: sid });
            if (!g) { bar.style.display = 'none'; return; }
            const objective = document.getElementById('agent-goal-objective');
            const status = document.getElementById('agent-goal-status');
            const progress = document.getElementById('agent-goal-progress');
            const fill = document.getElementById('agent-goal-fill');
            const toggle = document.getElementById('agent-goal-toggle');
            if (objective) objective.textContent = g.objective;
            if (status) status.textContent = statusLabel(g.status);
            if (progress) progress.textContent = `${g.rounds_used}/${g.max_rounds}`;
            if (fill) fill.style.width = `${g.max_rounds > 0 ? Math.min(100, (g.rounds_used / g.max_rounds) * 100) : 0}%`;
            if (toggle) {
                toggle.textContent = g.status === 'active' ? '暂停' : (g.status === 'paused' ? '继续' : '');
                toggle.style.display = (g.status === 'active' || g.status === 'paused') ? '' : 'none';
            }
            bar.style.display = 'flex';
        } catch (_) {
            bar.style.display = 'none';
        }
    };
    window.agentGoalBarToggle = async function () {
        const sid = currentSid();
        if (!sid) return;
        try {
            const g = await invoke('goal_get', { sessionId: sid });
            if (!g) return;
            await invoke(g.status === 'active' ? 'goal_pause' : 'goal_resume', {
                sessionId: sid,
                dirPath: currentDir(),
            });
            refreshAgentGoalBar();
        } catch (e) { notify('操作失败: ' + (e.message || e), 'error'); }
    };
    window.agentGoalBarEdit = function () { window.agentGoalEdit(); };
    window.agentGoalBarComplete = function () { window.agentGoalComplete(); };

    // 初次加载 + 会话切换/turn 结束后由主脚本触发；这里兜底轮询。
    setTimeout(() => { if (typeof refreshAgentGoalBar === 'function') refreshAgentGoalBar(); }, 800);
    setInterval(() => {
        if (document.visibilityState === 'visible' && isOpen() === false) refreshAgentGoalBar();
    }, 5000);
})();
