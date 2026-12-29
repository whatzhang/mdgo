// ===== Agent 全局后台任务观察者 + 全局交互队列 + 待处理通知（应用级，不随视图销毁） =====
// 职责（SOLID）：
//   - 任务条只读后端 agent_task_list（含 waiting_on 子状态）；
//   - 交互队列把 approval / plan / question 三类挂起交互统一展示与结算，
//     后端仍是唯一状态源（approval_pending / plan_pending / user_question_pending）；
//   - 每次交互只允许一个主模态框；其余进入右下角待处理通知，通知仅作提醒与入口；
//   - 关闭通知条 ≠ 拒绝，只有模态框内按钮会调用 respond 命令。
// 兼容：旧单问题字段 question/header/options 自动归一为一个问题。

(function () {
    if (typeof window.__agentGlobalInited !== 'undefined') return;
    window.__agentGlobalInited = true;

    let _taskBarTimer = null;
    let _taskBarInterval = null;
    let _dockCollapsed = false;
    let _activeKey = null;
    let _dialogsInitState = 0;
    let _taskObserverInitState = 0;
    const _interactions = new Map();
    const _order = [];
    const _grantCache = new Map();
    const _inflightDecisions = new Set();

    const TOOL_LABELS = {
        delete: '删除文件',
        edit: '修改文件',
        doc_edit: '修改当前文档',
        write: '写入文件',
        multi_edit: '批量编辑文件',
        replace_section: '整节替换章节',
        insert_after_heading: '章节插入内容',
        apply_patch: '应用代码补丁',
        move: '移动/重命名文件',
        copy: '复制文件',
        mkdir: '创建目录',
        rmdir: '删除空目录',
        mail_send: '发送邮件',
        mail_save_draft: '保存邮件草稿',
        mail_save_to_kb: '沉淀邮件到知识库',
        git_commit: 'Git 提交',
        git_checkout: 'Git 恢复文件',
        schedule: '修改日程',
        agent_schedule: '管理定时任务',
        remember: '写入长期记忆',
        update_memory: '更新长期记忆',
        forget: '删除长期记忆',
    };

    function esc(v) {
        return String(v == null ? '' : v).replace(/[&<>"']/g, m => ({
            '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
        })[m]);
    }

    function isChatPageVisible() {
        const chatEl = document.getElementById('chat-container');
        return !!(chatEl && chatEl.style.display !== 'none');
    }

    function isDocQaOpen() {
        const overlay = document.getElementById('doc-qa-overlay');
        return !!(overlay && overlay.classList.contains('doc-qa-open'));
    }

    // ── 待处理交互队列 ─────────────────────────────────────────────

    function toolLabel(tool) {
        if (TOOL_LABELS[tool]) return TOOL_LABELS[tool];
        if (String(tool || '').startsWith('mcp_')) return '调用 MCP 工具';
        return '执行操作';
    }

    function normalizeQuestions(payload) {
        const p = payload || {};
        let list = Array.isArray(p.questions) ? p.questions : [];
        if (!list.length && p.question) {
            list = [{ id: 'q1', question: p.question, header: p.header, options: p.options || [] }];
        }
        return list.map((q, i) => ({
            id: String(q.id || ('q' + (i + 1))),
            question: String(q.question || ''),
            header: q.header ? String(q.header) : '',
            detail: q.detail ? String(q.detail) : '',
            options: Array.isArray(q.options) ? q.options.map(String).slice(0, 8) : [],
            multi_select: !!q.multi_select,
        })).filter(q => q.question.trim().length > 0);
    }

    function buildInteractionRecord(kind, id, payload) {
        const p = payload || {};
        const rec = {
            key: kind + ':' + id,
            kind,
            id,
            payload: p,
            high_risk: !!p.high_risk,
            session_id: p.session_id || '',
            task_request_id: p.task_request_id || p.request_id || '',
            title: '',
            sub: '',
        };
        if (kind === 'approval') {
            const label = toolLabel(p.tool);
            const summary = String(p.summary || '').trim();
            rec.title = summary ? `${label} · ${summary}` : label;
            rec.sub = rec.high_risk ? '等待确认 · 高危操作' : '等待确认';
        } else if (kind === 'plan') {
            rec.title = '计划评审 · ' + (((p.plan || {}).goal) || '任务计划');
            rec.sub = '等待评审';
        } else {
            const qs = normalizeQuestions(p);
            rec.title = '澄清提问 · ' + (qs.length > 1 ? qs.length + ' 个问题' : (qs[0]?.question || '等待回答'));
            rec.sub = '等待回答';
        }
        return rec;
    }

    function addInteraction(kind, id, payload, opts) {
        if (!id) return null;
        const key = kind + ':' + id;
        if (_interactions.has(key)) return key;
        const rec = buildInteractionRecord(kind, id, payload);
        _interactions.set(key, rec);
        _order.push(key);
        _dockCollapsed = false;
        scheduleTaskBarRefresh();
        if ((!opts || opts.autoOpen !== false) && (rec.high_risk || isChatPageVisible())) {
            if (!_activeKey) openInteraction(key);
        }
        return key;
    }

    function removeInteraction(key) {
        _interactions.delete(key);
        _inflightDecisions.delete(key);
        const idx = _order.indexOf(key);
        if (idx >= 0) _order.splice(idx, 1);
    }

    function pendingRecords() {
        return _order.map(k => _interactions.get(k)).filter(Boolean);
    }

    function closeActiveOverlay() {
        const existing = document.getElementById('agent-interaction-overlay');
        if (existing) existing.remove();
    }

    function closeOverlayForKey(key) {
        const existing = document.getElementById('agent-interaction-overlay');
        if (existing && existing.getAttribute('data-interaction-key') === key) existing.remove();
    }

    function finishInteraction(key) {
        const wasActive = _activeKey === key;
        removeInteraction(key);
        if (wasActive) {
            _activeKey = null;
            closeOverlayForKey(key);
        }
        _dockCollapsed = false;
        scheduleTaskBarRefresh();
        if (wasActive && _order.length) {
            const next = _order[0];
            setTimeout(() => {
                if (!_activeKey && _interactions.has(next)) openInteraction(next);
            }, 60);
        }
    }

    // 任务停止/取消：后端清理挂起项并广播 interaction:cancelled，前端同步关闭关联模态框。
    // 这与“用户拒绝”不同，不调用任何 respond 命令。
    function dropInteractionsByRequest(requestId) {
        if (!requestId) return;
        let activeRemoved = false;
        for (const rec of Array.from(_interactions.values())) {
            if (rec.task_request_id !== requestId) continue;
            if (_activeKey === rec.key) activeRemoved = true;
            removeInteraction(rec.key);
        }
        if (activeRemoved) {
            _activeKey = null;
            closeActiveOverlay();
        }
        scheduleTaskBarRefresh();
        if (activeRemoved && !_activeKey && _order.length) {
            const next = _order[0];
            setTimeout(() => {
                if (!_activeKey && _interactions.has(next)) openInteraction(next);
            }, 60);
        }
    }

    function openInteraction(key) {
        const rec = _interactions.get(key);
        if (!rec) return;
        if (_activeKey === key && document.getElementById('agent-interaction-overlay')) return;
        if (_inflightDecisions.has(key)) return;
        closeActiveOverlay();
        _activeKey = key;
        _dockCollapsed = false;

        const overlay = document.createElement('div');
        overlay.id = 'agent-interaction-overlay';
        overlay.className = 'modal-overlay agent-interaction-overlay';
        overlay.setAttribute('data-interaction-key', rec.key);
        const modal = document.createElement('div');
        modal.className = 'confirm-modal agent-interaction-modal'
            + (rec.high_risk ? ' high-risk' : '')
            + (rec.kind === 'question' ? ' question-modal' : '');
        const title = document.createElement('div');
        title.className = 'confirm-modal-title';
        const body = document.createElement('div');
        body.className = 'agent-interaction-body';
        const footer = document.createElement('div');
        footer.className = 'agent-interaction-footer';
        modal.appendChild(title);
        modal.appendChild(body);
        modal.appendChild(footer);
        overlay.appendChild(modal);
        document.body.appendChild(overlay);
        overlay._busy = false;

        if (rec.kind === 'approval') mountApprovalModal(rec, overlay, title, body, footer);
        else if (rec.kind === 'plan') mountPlanModal(rec, overlay, title, body, footer);
        else mountQuestionModal(rec, overlay, title, body, footer);
        mountStopTaskButton(rec, overlay, footer);
    }

    function setBusy(overlay, busy) {
        overlay._busy = busy;
        overlay.querySelectorAll('button, textarea, input').forEach(el => {
            el.disabled = busy;
        });
        if (!busy && typeof overlay._refresh === 'function') overlay._refresh();
    }

    async function sendDecision(rec, overlay, command, args) {
        if (overlay._busy) return;
        setBusy(overlay, true);
        _inflightDecisions.add(rec.key);
        try {
            await window.__TAURI__.core.invoke(command, args);
        } catch (err) {
            const msg = String((err && err.message) || err || '');
            setBusy(overlay, false);
            _inflightDecisions.delete(rec.key);
            // 后端已无此待处理项（已处理/已取消/任务已停止）：本地同步移除，避免界面滞留。
            if (/未知|已(被)?处理|已超时|已取消/.test(msg)) {
                finishInteraction(rec.key);
                return;
            }
            if (typeof showNotification === 'function') {
                showNotification('✗ 回传交互结果失败: ' + msg, 'error');
            }
            return;
        }
        finishInteraction(rec.key);
        if (command === 'approval_respond') {
            setTimeout(() => refreshSessionGrants(), 80);
        }
    }

    // 停止任务（与“拒绝/取消回答”区分）：调用 kb_cancel_task 终止后端任务，
    // 本地清理该任务的交互并关闭所属模态框，不发送任何 respond 命令。
    async function stopTaskForInteraction(rec, overlay) {
        const rid = rec && rec.task_request_id;
        if (!rid) {
            if (typeof showNotification === 'function') {
                showNotification('✗ 无法停止任务：缺少任务标识', 'error');
            }
            return;
        }
        if (overlay._stopBusy) return;
        overlay._stopBusy = true;
        const stopBtn = overlay.querySelector('#agent-btn-stop-task');
        if (stopBtn) {
            stopBtn.disabled = true;
            stopBtn.textContent = '正在停止…';
        }
        try {
            await window.__TAURI__.core.invoke('kb_cancel_task', { requestId: rid });
        } catch (err) {
            overlay._stopBusy = false;
            if (stopBtn) {
                stopBtn.disabled = false;
                stopBtn.textContent = '停止任务';
            }
            if (typeof showNotification === 'function') {
                showNotification('✗ 停止任务失败: ' + ((err && err.message) || err), 'error');
            }
            return;
        }
        // 后端的 interaction:cancelled 广播会再次触发清理；这里先本地同步，重复调用安全。
        dropInteractionsByRequest(rid);
        if (_interactions.has(rec.key)) finishInteraction(rec.key);
    }

    function mountStopTaskButton(rec, overlay, footer) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'btn btn-sm agent-interaction-stop';
        btn.id = 'agent-btn-stop-task';
        btn.textContent = '停止任务';
        btn.title = '停止当前任务（不会以拒绝或取消回答的形式回传）';
        btn.onclick = () => stopTaskForInteraction(rec, overlay);
        footer.insertBefore(btn, footer.firstChild);
    }

    // ── 审批模态框 ─────────────────────────────────────────────────

    function renderPreview(preview) {
        if (!preview || !Array.isArray(preview.lines) || !preview.lines.length) return '';
        const kindLabels = { diff: '变更预览', email: '邮件内容', memory: '记忆内容', generic: '操作参数' };
        const signs = { add: '+', del: '-', meta: '·', context: ' ' };
        const stats = preview.kind === 'diff'
            ? `<span class="agent-preview-stats"><span class="add">+${Number(preview.additions || 0)}</span><span class="del">-${Number(preview.deletions || 0)}</span></span>`
            : '';
        const lines = preview.lines.map(l => {
            const k = ['add', 'del', 'meta', 'context'].includes(l.kind) ? l.kind : 'context';
            return `<div class="agent-preview-line ${k}"><span class="agent-preview-sign">${signs[k]}</span><code>${esc(l.text)}</code></div>`;
        }).join('');
        return `<div class="agent-preview ${esc(preview.kind || 'generic')}">
            <div class="agent-preview-head">${kindLabels[preview.kind] || '内容预览'}${stats}</div>
            <div class="agent-preview-body">${lines}</div>
            ${preview.truncated ? '<div class="agent-preview-truncated">预览已截断，实际执行仍以完整参数为准。</div>' : ''}
        </div>`;
    }

    function mountApprovalModal(rec, overlay, title, body, footer) {
        const p = rec.payload;
        title.textContent = rec.high_risk ? 'AI 请求高危操作' : `AI 请求${toolLabel(p.tool)}`;
        const message = `${p.summary || ''}${p.detail ? '\n\n' + p.detail : ''}`;
        const riskBanner = rec.high_risk
            ? '<div class="agent-risk-banner">⚠ 高危操作：该操作可能影响外部状态或无法恢复，请核对内容后确认。</div>'
            : '';
        const allowSession = !!p.allow_session;
        const allowLabel = toolLabel(p.tool);
        body.innerHTML = `${riskBanner}
            <div class="agent-interaction-summary">${esc(message).replace(/\n/g, '<br>')}</div>
            ${renderPreview(p.preview)}
            ${allowSession ? `<label class="agent-session-allow"><input type="checkbox" id="agent-allow-session"> 本会话允许 ${esc(allowLabel)}（仅本次会话内生效，可在配置栏撤销）</label>` : ''}
            <label class="agent-field-label" for="agent-approval-reason">拒绝原因或替代方案（可选）</label>
            <textarea id="agent-approval-reason" class="agent-reason-input" rows="2" placeholder="填写后将作为拒绝反馈发送给 Agent"></textarea>`;
        footer.innerHTML = `<button type="button" class="btn btn-sm" id="agent-btn-cancel">取消</button>
            <button type="button" class="btn btn-primary btn-sm" id="agent-btn-ok">确认</button>`;
        overlay._refresh = () => { overlay.querySelectorAll('button').forEach(b => { b.disabled = false; }); };
        footer.querySelector('#agent-btn-cancel').onclick = () => {
            const reason = (body.querySelector('#agent-approval-reason').value || '').trim();
            sendDecision(rec, overlay, 'approval_respond', {
                requestId: rec.id,
                approved: false,
                reason: reason || '用户拒绝了此操作',
                allowSession: false,
            });
        };
        footer.querySelector('#agent-btn-ok').onclick = () => {
            const allow = !!(body.querySelector('#agent-allow-session') && body.querySelector('#agent-allow-session').checked);
            sendDecision(rec, overlay, 'approval_respond', {
                requestId: rec.id,
                approved: true,
                reason: null,
                allowSession: allow,
            });
        };
        // 焦点安全：不把初始焦点放在“确认”等危险按钮上，避免 Enter/Space 误批准。
        setTimeout(() => {
            const dialog = overlay.querySelector('.agent-interaction-modal');
            if (dialog) {
                dialog.tabIndex = -1;
                dialog.focus({ preventScroll: true });
            }
        }, 30);
    }

    // ── 计划评审模态框 ─────────────────────────────────────────────

    function listHtml(items) {
        if (!Array.isArray(items) || !items.length) return '';
        return '<ul>' + items.map(x => `<li>${esc(x)}</li>`).join('') + '</ul>';
    }

    function mountPlanModal(rec, overlay, title, body, footer) {
        const plan = (rec.payload && rec.payload.plan) || {};
        title.textContent = 'AI 任务计划，请确认是否执行';
        const sections = [];
        sections.push(`<div class="agent-plan-goal"><b>目标</b><span>${esc(plan.goal || '')}</span></div>`);
        if (Array.isArray(plan.steps) && plan.steps.length) {
            sections.push('<div class="agent-plan-section"><b>执行步骤</b><ol>' +
                plan.steps.map(s => `<li>${esc(s)}</li>`).join('') + '</ol></div>');
        }
        if (Array.isArray(plan.touchpoints) && plan.touchpoints.length) {
            sections.push('<div class="agent-plan-tags">' + plan.touchpoints.map(t => `<span>${esc(t)}</span>`).join('') + '</div>');
        }
        if (Array.isArray(plan.acceptance) && plan.acceptance.length) {
            sections.push(`<details class="agent-plan-details" open><summary>验收标准</summary>${listHtml(plan.acceptance)}</details>`);
        }
        if (Array.isArray(plan.risks) && plan.risks.length) {
            sections.push(`<details class="agent-plan-details"><summary>风险注意</summary>${listHtml(plan.risks)}</details>`);
        }
        if (Array.isArray(plan.non_goals) && plan.non_goals.length) {
            sections.push(`<details class="agent-plan-details"><summary>明确不做</summary>${listHtml(plan.non_goals)}</details>`);
        }
        if (Array.isArray(plan.rollback) && plan.rollback.length) {
            sections.push(`<details class="agent-plan-details"><summary>失败回滚</summary>${listHtml(plan.rollback)}</details>`);
        }
        sections.push(`<label class="agent-field-label" for="agent-plan-feedback">修改意见</label>
            <textarea id="agent-plan-feedback" class="agent-reason-input" rows="3" placeholder="填写后 Agent 会据此重新规划，不会执行原计划"></textarea>`);
        body.innerHTML = sections.join('');
        footer.innerHTML = `<button type="button" class="btn btn-sm" id="agent-plan-cancel">取消</button>
            <button type="button" class="btn btn-sm" id="agent-plan-revise" disabled>修改意见并重新规划</button>
            <button type="button" class="btn btn-primary btn-sm" id="agent-plan-ok">确认执行</button>`;
        const feedback = body.querySelector('#agent-plan-feedback');
        const reviseBtn = footer.querySelector('#agent-plan-revise');
        overlay._refresh = () => {
            overlay.querySelectorAll('button').forEach(b => { b.disabled = false; });
            reviseBtn.disabled = !feedback.value.trim();
        };
        feedback.addEventListener('input', () => { reviseBtn.disabled = !feedback.value.trim(); });
        footer.querySelector('#agent-plan-cancel').onclick = () => {
            sendDecision(rec, overlay, 'plan_respond', {
                planId: rec.id, approved: false, reason: '用户取消了计划评审', action: 'deny',
            });
        };
        reviseBtn.onclick = () => {
            const fb = feedback.value.trim();
            if (!fb) return;
            sendDecision(rec, overlay, 'plan_respond', {
                planId: rec.id, approved: false, reason: fb, action: 'revise', feedback: fb,
            });
        };
        footer.querySelector('#agent-plan-ok').onclick = () => {
            sendDecision(rec, overlay, 'plan_respond', {
                planId: rec.id, approved: true, reason: null, action: 'approve',
            });
        };
        setTimeout(() => feedback.focus(), 30);
    }

    // ── 多问题澄清模态框 ───────────────────────────────────────────

    function mountQuestionModal(rec, overlay, title, body, footer) {
        const questions = normalizeQuestions(rec.payload);
        const primary = rec.payload.header || 'AI 需要确认';
        title.textContent = primary;
        if (!questions.length) {
            body.innerHTML = '<div class="agent-interaction-summary">问题内容为空，可停止当前任务或关闭本次交互。</div>';
            footer.innerHTML = '<button type="button" class="btn btn-sm" id="agent-q-cancel">关闭</button>';
            footer.querySelector('#agent-q-cancel').onclick = () => stopTaskForInteraction(rec, overlay);
            return;
        }
        body.innerHTML = '';
        const progress = document.createElement('div');
        progress.className = 'agent-question-progress';
        const progressText = document.createElement('span');
        progressText.textContent = '已回答 0 / ' + questions.length;
        progress.appendChild(progressText);
        body.appendChild(progress);

        const states = questions.map((q, idx) => {
            const block = document.createElement('div');
            block.className = 'agent-question-block';
            block.dataset.qid = q.id;
            const head = document.createElement('div');
            head.className = 'agent-q-head';
            const num = document.createElement('span');
            num.className = 'agent-q-index';
            num.textContent = String(idx + 1);
            const qtext = document.createElement('div');
            qtext.className = 'agent-q-text';
            if (q.header) {
                const h = document.createElement('div');
                h.className = 'agent-q-header';
                h.textContent = q.header;
                qtext.appendChild(h);
            }
            const qt = document.createElement('div');
            qt.textContent = q.question;
            qtext.appendChild(qt);
            if (q.detail) {
                const d = document.createElement('div');
                d.className = 'agent-q-detail';
                d.textContent = q.detail;
                qtext.appendChild(d);
            }
            head.appendChild(num);
            head.appendChild(qtext);
            block.appendChild(head);

            const st = { q, selected: new Set(), custom: '', skipped: false, block, optButtons: [], textarea: null, skipBtn: null };
            if (q.options.length) {
                const optWrap = document.createElement('div');
                optWrap.className = 'agent-q-options';
                q.options.forEach(opt => {
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'agent-q-option';
                    btn.textContent = opt;
                    btn.onclick = () => {
                        if (st.skipped) return;
                        if (q.multi_select) {
                            if (st.selected.has(opt)) st.selected.delete(opt); else st.selected.add(opt);
                        } else if (st.selected.has(opt)) {
                            st.selected.delete(opt);
                        } else {
                            st.selected.clear();
                            st.selected.add(opt);
                        }
                        refresh();
                    };
                    st.optButtons.push({ el: btn, value: opt });
                    optWrap.appendChild(btn);
                });
                block.appendChild(optWrap);
            }
            const ta = document.createElement('textarea');
            ta.className = 'agent-q-custom';
            ta.rows = 2;
            ta.placeholder = q.multi_select ? '补充说明（可选）' : '自定义回答…';
            ta.addEventListener('input', () => { st.custom = ta.value; refresh(); });
            st.textarea = ta;
            block.appendChild(ta);
            const skipBtn = document.createElement('button');
            skipBtn.type = 'button';
            skipBtn.className = 'agent-q-skip';
            skipBtn.textContent = '跳过';
            skipBtn.onclick = () => {
                st.skipped = !st.skipped;
                refresh();
            };
            st.skipBtn = skipBtn;
            block.appendChild(skipBtn);
            body.appendChild(block);
            return st;
        });

        footer.innerHTML = `<button type="button" class="btn btn-sm" id="agent-q-cancel">取消</button>
            <button type="button" class="btn btn-sm" id="agent-q-skip-all">全部跳过</button>
            <button type="button" class="btn btn-primary btn-sm" id="agent-q-submit" disabled>提交回答</button>`;

        function answered(st) {
            return st.skipped || st.selected.size > 0 || st.custom.trim().length > 0;
        }
        function collect() {
            return states.map(st => ({
                id: st.q.id,
                selected: st.skipped ? [] : Array.from(st.selected),
                custom: st.skipped ? null : (st.custom.trim() || null),
                skipped: st.skipped,
            }));
        }
        function refresh() {
            let answeredCount = 0;
            for (const st of states) {
                if (answered(st)) answeredCount++;
                if (st.textarea) {
                    st.textarea.disabled = st.skipped || overlay._busy;
                    if (st.skipped) st.textarea.classList.add('skipped');
                    else st.textarea.classList.remove('skipped');
                }
                for (const o of st.optButtons) {
                    o.el.disabled = st.skipped || overlay._busy;
                    o.el.classList.toggle('selected', !st.skipped && st.selected.has(o.value));
                    o.el.classList.toggle('skipped', st.skipped);
                }
                st.skipBtn.disabled = overlay._busy;
                st.skipBtn.textContent = st.skipped ? '取消跳过' : '跳过';
                st.skipBtn.classList.toggle('active', st.skipped);
                st.block.classList.toggle('is-skipped', st.skipped);
            }
            const all = states.every(answered);
            progressText.textContent = '已回答 ' + answeredCount + ' / ' + states.length;
            const submit = footer.querySelector('#agent-q-submit');
            if (submit) submit.disabled = overlay._busy || !all;
            footer.querySelectorAll('button').forEach(b => {
                if (b.id !== 'agent-q-submit') b.disabled = overlay._busy;
            });
        }
        overlay._refresh = refresh;
        footer.querySelector('#agent-q-submit').onclick = () => {
            if (overlay._busy || !states.every(answered)) return;
            sendDecision(rec, overlay, 'question_respond', {
                questionId: rec.id, answers: collect(),
            });
        };
        footer.querySelector('#agent-q-cancel').onclick = () => {
            // D-03：提问“取消”等同停止当前任务，不再回传 answers:null。
            stopTaskForInteraction(rec, overlay);
        };
        footer.querySelector('#agent-q-skip-all').onclick = () => {
            if (overlay._busy) return;
            states.forEach(st => { st.skipped = true; });
            refresh();
            sendDecision(rec, overlay, 'question_respond', {
                questionId: rec.id, answers: collect(),
            });
        };
        refresh();
    }

    // ── 会话允许 chip（本会话允许的工具 + 撤销） ─────────────────────

    function currentSession() {
        try {
            if (typeof currentSessionId !== 'undefined' && currentSessionId) return currentSessionId;
        } catch (e) { /* ignore */ }
        return window.currentSessionId || null;
    }

    let _grantRefreshSeq = 0;
    async function refreshSessionGrants() {
        const box = document.getElementById('chat-session-grant-chips');
        const seq = ++_grantRefreshSeq;
        if (!box) return;
        if (!isTauriVisit() || !window.__TAURI__?.core?.invoke) { box.innerHTML = ''; return; }
        const sid = currentSession();
        if (!sid) { box.innerHTML = ''; return; }
        let tools = [];
        try {
            tools = await window.__TAURI__.core.invoke('approval_list_session_grants', { sessionId: sid });
        } catch (e) {
            return;
        }
        _grantCache.set(sid, Array.isArray(tools) ? tools : []);
        // R-23：await 期间可能已快速切换会话或有更新的刷新请求；
        // 只允许最新请求且仍处于同一会话时更新 chip，避免旧响应覆盖当前会话的授权。
        if (seq !== _grantRefreshSeq || currentSession() !== sid) return;
        const list = Array.isArray(tools) ? tools : [];
        if (!list.length) { box.innerHTML = ''; return; }
        box.innerHTML = list.map(tool =>
            `<span class="chat-session-grant-chip" title="本会话内 ${esc(tool)} 不再询问；点击撤销">本会话允许：${esc(tool)} <button type="button" data-revoke-tool="${esc(tool)}" aria-label="撤销 ${esc(tool)} 的会话允许">×</button></span>`
        ).join('');
    }

    window.refreshSessionGrants = refreshSessionGrants;
    window.__openPendingInteraction = openInteraction;

    document.addEventListener('click', (ev) => {
        const btn = ev.target && ev.target.closest ? ev.target.closest('[data-revoke-tool]') : null;
        if (!btn) return;
        const sid = currentSession();
        if (!sid) return;
        const tool = btn.getAttribute('data-revoke-tool');
        if (!tool) return;
        ev.preventDefault();
        window.__TAURI__.core.invoke('approval_revoke_session', { sessionId: sid, tool })
            .then(() => refreshSessionGrants())
            .catch(err => {
                if (typeof showNotification === 'function') showNotification('撤销失败: ' + ((err && err.message) || err), 'error');
            });
    });

    // ── 全局任务状态条 + 右下角待处理通知（数据源：后端任务快照 + 本地交互队列） ──

    function renderPendingDockHtml(items) {
        if (!items.length) return '';
        if (_dockCollapsed) {
            return `<button type="button" class="agent-pending-reopen" data-pending-action="reopen">待处理 ${items.length} 项</button>`;
        }
        const rows = items.map(rec => `<button type="button" class="agent-pending-item${rec.high_risk ? ' high' : ''}" data-pending-key="${esc(rec.key)}">
            <span class="agent-pending-dot"></span>
            <span class="agent-pending-body">
                <strong>${esc(rec.title)}</strong>
                <small>${esc(rec.sub)}</small>
            </span>
            <span class="agent-pending-arrow">›</span>
        </button>`).join('');
        return `<div class="agent-pending-dock">
            <div class="agent-pending-head">
                <span class="agent-pending-title">待处理</span>
                <span class="agent-pending-count">${items.length} 项</span>
                <button type="button" class="agent-pending-dismiss" data-pending-action="collapse" title="收起通知（不会拒绝待处理操作）">×</button>
            </div>
            <div class="agent-pending-list">${rows}</div>
        </div>`;
    }

    async function refreshAgentTaskBar() {
        if (!isTauriVisit() || !window.__TAURI__?.core?.invoke) return;
        const container = document.getElementById('agent-global-task-bar');
        if (!container) return;
        let tasks = [];
        try {
            const list = await window.__TAURI__.core.invoke('agent_task_list');
            if (Array.isArray(list)) tasks = list;
        } catch (e) { /* 忽略：任务快照不可用时仍展示待处理交互 */ }

        const onChat = isChatPageVisible();
        const docQa = isDocQaOpen();
        const running = tasks.filter(t => t.status === 'running');
        const pending = pendingRecords();
        // 主 Agent/Chat 对话页已经直接展示消息流与交互模态框，右下角“待处理”
        // 与“等待确认”任务条在该页面没有业务意义，且会重复占用视线；
        // 只在离开对话页（编辑/文件/其它页面）时显示。对话页上的停止入口
        // 由交互模态框内的“停止任务”按钮承担。
        const showDock = !onChat && pending.length > 0;
        const showRunning = !onChat && !docQa;
        // 若用户从其它页面回到 Agent 对话页时仍有待处理交互，且当前没有模态框，
        // 自动打开队首交互，避免通知条隐藏后交互失去入口。
        if (onChat && pending.length && !_activeKey) {
            openInteraction(pending[0].key);
        }

        const parts = [];
        if (showDock) parts.push(renderPendingDockHtml(pending));
        if (showRunning) {
            const WAIT_LABELS = { approval: '等待确认', plan_review: '等待计划评审', question: '等待回答' };
            parts.push(running.map(t => {
                const modeLabel = t.mode === 'chat' ? '对话' : 'Agent';
                const statusText = (t.waiting_on && WAIT_LABELS[t.waiting_on]) || t.status_message || '运行中…';
                const contentPreview = (t.content || '').trim() ? String(t.content).slice(-60) : '';
                return `<div class="agent-global-task-item" title="${esc(contentPreview || statusText)}">
                    <span class="agent-global-task-label">⚡ ${esc(modeLabel)}</span>
                    <span class="agent-global-task-status">${esc(statusText)}</span>
                    <button type="button" class="agent-global-task-stop" data-rid="${esc(t.request_id)}">停止</button>
                </div>`;
            }).join(''));
        }
        container.innerHTML = parts.join('');
        container.style.display = parts.length ? 'flex' : 'none';
    }

    function scheduleTaskBarRefresh() {
        if (_taskBarTimer) clearTimeout(_taskBarTimer);
        _taskBarTimer = setTimeout(refreshAgentTaskBar, 150);
    }

    // ── 后台任务完成通知（不在 Agent 页时提示；小助手停靠栏打开期间不弹） ──
    async function openBackgroundTaskView(channel) {
        const toggle = window.toggleFile || (typeof toggleFile === 'function' ? toggleFile : null);
        if (typeof toggle !== 'function') {
            console.warn('[agent-global] 无法打开 Agent/Chat 页面：入口缺失');
            return false;
        }
        const isChat = String(channel || '').indexOf('llm:') === 0;
        await toggle('aiChat');
        if (isChat) {
            const setMode = window.setChatMode || (typeof setChatMode === 'function' ? setChatMode : null);
            if (typeof setMode === 'function') await setMode('normal');
        }
        return true;
    }

    function notifyIfAway(channel) {
        if (isChatPageVisible() || isDocQaOpen()) return;
        if (typeof Notify === 'undefined' || !Notify.sticky) return;
        const failed = channel.indexOf('error') >= 0;
        const modeLabel = channel.indexOf('llm:') === 0 ? 'Chat' : 'Agent';
        const text = failed
            ? `✗ ${modeLabel} 后台任务失败，请到 ${modeLabel} 页面查看详情`
            : `✓ ${modeLabel} 后台任务已完成，切回 ${modeLabel} 页面可查看结果`;
        Notify.sticky(text, { onClick: () => openBackgroundTaskView(channel) });
    }

    // ── 初始化：任务观察者（应用级监听 + 全局状态条 + 通知交互） ──
    async function initAgentTaskObserver() {
        if (!isTauriVisit() || !window.__TAURI__?.event) return;
        if (_taskObserverInitState) return;
        _taskObserverInitState = 1;
        const { listen } = window.__TAURI__.event;
        const channels = [
            'rag:status', 'rag:delta', 'rag:done', 'rag:error',
            'llm:delta', 'llm:done', 'llm:error',
            'trace:event', 'agent:tool_call', 'agent:tool_result',
            'approval:request', 'plan:request', 'question:request',
        ];
        for (const ch of channels) {
            try { await listen(ch, () => scheduleTaskBarRefresh()); } catch (e) {
                console.warn('[agent-global] 注册事件监听失败:', ch, e);
            }
        }
        try { await listen('rag:done', () => notifyIfAway('rag:done')); } catch (e) { /* 忽略 */ }
        try { await listen('rag:error', () => notifyIfAway('rag:error')); } catch (e) { /* 忽略 */ }
        try { await listen('llm:done', () => notifyIfAway('llm:done')); } catch (e) { /* 忽略 */ }
        try { await listen('llm:error', () => notifyIfAway('llm:error')); } catch (e) { /* 忽略 */ }

        // 停止按钮 / 待处理通知 / 通知折叠（事件委托，任意界面生效）
        document.addEventListener('click', (e) => {
            const stopBtn = e.target.closest('.agent-global-task-stop');
            if (stopBtn) {
                const rid = stopBtn.dataset.rid;
                if (rid) {
                    window.__TAURI__.core.invoke('kb_cancel_task', { requestId: rid })
                        .then(() => dropInteractionsByRequest(rid))
                        .catch(() => { });
                    setTimeout(scheduleTaskBarRefresh, 150);
                }
                return;
            }
            const actionEl = e.target.closest('[data-pending-action]');
            if (actionEl) {
                const action = actionEl.getAttribute('data-pending-action');
                if (action === 'collapse') { _dockCollapsed = true; scheduleTaskBarRefresh(); }
                else if (action === 'reopen') { _dockCollapsed = false; scheduleTaskBarRefresh(); }
                return;
            }
            const pendingItem = e.target.closest('.agent-pending-item');
            if (pendingItem) {
                const key = pendingItem.getAttribute('data-pending-key');
                if (key && _interactions.has(key)) openInteraction(key);
            }
        });

        scheduleTaskBarRefresh();
        if (!_taskBarInterval) _taskBarInterval = setInterval(scheduleTaskBarRefresh, 30000);
    }

    // ── 初始化：全局交互队列（approval / plan / question） ──────────
    async function initAgentGlobalDialogs() {
        if (!isTauriVisit() || !window.__TAURI__?.event) return;
        if (_dialogsInitState) return;
        _dialogsInitState = 1;
        const { listen } = window.__TAURI__.event;

        try {
            await listen('approval:request', (e) => {
                const p = e.payload || {};
                if (!p.request_id) return;
                addInteraction('approval', String(p.request_id), p);
            });
        } catch (e) { console.warn('注册 approval 审批监听失败:', e); }

        try {
            await listen('plan:request', (e) => {
                const p = e.payload || {};
                if (!p.plan_id) return;
                addInteraction('plan', String(p.plan_id), p);
            });
        } catch (e) { console.warn('注册 plan 计划确认监听失败:', e); }

        try {
            await listen('plan:rejected', (e) => {
                const payload = (e && e.payload) || {};
                const reason = payload.reason ? '原因：' + payload.reason : '';
                if (typeof Notify !== 'undefined' && Notify.sticky) {
                    Notify.sticky('AI 任务计划未获批准，任务已中止。\n' + reason);
                }
            });
        } catch (e) { console.warn('注册 plan:rejected 监听失败:', e); }

        try {
            await listen('question:request', (e) => {
                const p = e.payload || {};
                if (!p.question_id) return;
                addInteraction('question', String(p.question_id), p);
            });
        } catch (e) { console.warn('注册 question:request 监听失败:', e); }

        try {
            await listen('interaction:cancelled', (e) => {
                const rid = (e && e.payload && e.payload.request_id) || '';
                if (rid) dropInteractionsByRequest(String(rid));
            });
        } catch (e) { console.warn('注册 interaction:cancelled 监听失败:', e); }

        // 页面刷新 / 重连恢复：非对话页只恢复到待处理通知、点击条目再打开模态框；
        // Agent/Chat 对话页不显示通知条，因此恢复后自动打开队首交互。
        try {
            const list = await window.__TAURI__.core.invoke('interaction_list_pending');
            if (Array.isArray(list)) {
                const onChat = isChatPageVisible();
                for (const ix of list) {
                    if (!ix || !ix.id || !ix.kind) continue;
                    const kind = ix.kind === 'plan_review' ? 'plan' : ix.kind;
                    if (!['approval', 'plan', 'question'].includes(kind)) continue;
                    // 非对话页只恢复通知列表；在 Agent/Chat 对话页则按正常交互
                    // 自动打开队首模态框（通知条在该页不显示），避免恢复交互失去入口。
                    addInteraction(kind, String(ix.id), ix.payload || {}, { autoOpen: onChat });
                }
                scheduleTaskBarRefresh();
            }
        } catch (e) {
            console.warn('[agent-global] 恢复待处理交互失败:', e);
        }
    }

    window.initAgentGlobalDialogs = initAgentGlobalDialogs;
    window.initAgentTaskObserver = initAgentTaskObserver;
})();
