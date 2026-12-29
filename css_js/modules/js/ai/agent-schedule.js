/**
 * 定时 Agent 任务页面 / 共享表单 / 日历入口 / 富内容通知。
 *
 * 业务事实源完全在 Rust `agent_schedule_*` 命令；本模块只负责：
 * - 页面与日历共用的创建/编辑表单；
 * - 任务列表、运行历史、运行详情；
 * - 右下角富内容通知（查看记录 / 重试）；
 * - 从 Dashboard / Agent 聊天进入与返回来源。
 */
(function () {
  'use strict';

  const state = {
    origin: null,
    pendingOrigin: null,
    pendingRunId: null,
    tasks: [],
    runs: [],
    tools: [],
    skills: [],
    readonlyTools: [],
    readonlyToolsLoaded: false,
    emailAccounts: [],
    editingTaskId: null,
    filter: 'tasks',
    toolsLoaded: false,
    skillsLoaded: false,
    listenersBound: false,
    refreshTimer: null,
    pageInitialized: false,
    modalBound: false,
    detailBound: false,
    notifBound: false,
  };
  const richNotifHandles = [];

  const $ = (sel, root) => (root || document).querySelector(sel);
  const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);

  function esc(value) {
    return String(value == null ? '' : value)
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }

  /** 把任务结果 / 摘要按 Markdown 渲染为安全 HTML。
   * 复用聊天同一渲染管线（renderChatMarkdown = markedMd + parseWiki + DOMPurify），
   * 保证列表摘要与详情里的 Markdown 和聊天消息表现一致。 */
  function mdHtml(value) {
    const text = String(value == null ? '' : value);
    if (!text.trim()) return '';
    try {
      if (typeof renderChatMarkdown === 'function') return renderChatMarkdown(text);
    } catch (_) { /* fall through */ }
    // 主页面安全渲染不可用时只显示转义文本，绝不直接走未净化的 marked。
    return esc(text).replace(/\n/g, '<br>');
  }

  function toast(text, type) {
    if (typeof showNotification === 'function') {
      showNotification(text, type || 'info');
    } else {
      console.log('[agent-schedule]', text);
    }
  }

  function currentView() {
    try {
      if (typeof lastToggle === 'string' && lastToggle && lastToggle !== 'none') return lastToggle;
    } catch (_) { /* ignore */ }
    return 'dashboard';
  }

  function pageVisible() {
    const host = document.getElementById('agent-schedule-container');
    return !!(host && host.style.display !== 'none');
  }

  /* ───────────────────── 通知按当前知识库隔离 ───────────────────── */

  /** 归一化知识库目录：忽略分隔符、尾部斜杠、扩展路径前缀与大小写差异。 */
  function normalizeLibraryPath(value) {
    let s = String(value == null ? '' : value).trim();
    if (!s) return '';
    const isWindowsPath = /^[a-zA-Z]:/.test(s) || s.includes('\\');
    s = s.replace(/^\\\\\?\\/, '').replace(/[\\/]+$/, '').replace(/\\/g, '/');
    return isWindowsPath ? s.toLowerCase() : s;
  }

  /** 这条运行记录是否属于「当前正在使用的知识库」。 */
  function runBelongsToCurrentLibrary(run) {
    const current = normalizeLibraryPath(typeof currentRootPath === 'string' ? currentRootPath : '');
    const runDir = normalizeLibraryPath(run && run.dir_path);
    return !!current && !!runDir && current === runDir;
  }

  /** 切库后撤下不属于当前知识库的定时 Agent 通知卡片（任务本身仍按全局调度执行）。 */
  function pruneAgentRunNotifications() {
    for (let i = richNotifHandles.length - 1; i >= 0; i--) {
      const handle = richNotifHandles[i];
      const el = handle && handle.el;
      if (!el) {
        richNotifHandles.splice(i, 1);
        continue;
      }
      const dirPath = (el.dataset && el.dataset.dirPath) || '';
      if (!runBelongsToCurrentLibrary({ dir_path: dirPath })) {
        try {
          if (typeof handle.dismiss === 'function') handle.dismiss();
          else el.remove();
        } catch (_) { /* ignore */ }
        richNotifHandles.splice(i, 1);
      }
    }
    const dock = document.getElementById('as-notif-dock');
    if (dock) {
      Array.from(dock.children).forEach((el) => {
        const dirPath = (el.dataset && el.dataset.dirPath) || '';
        if (!runBelongsToCurrentLibrary({ dir_path: dirPath })) el.remove();
      });
    }
  }

  function closeMailOverlayIfOpen() {
    try {
      const mail = document.getElementById('mail-app');
      if (mail && mail.classList.contains('show') && window.MdEmail && typeof window.MdEmail.close === 'function') {
        window.MdEmail.close();
      }
    } catch (_) { /* ignore */ }
  }

  function fmtMs(ms) {
    if (!ms) return '—';
    const d = new Date(ms);
    if (Number.isNaN(d.getTime())) return '—';
    const p = (n) => String(n).padStart(2, '0');
    return `${d.getMonth() + 1}/${d.getDate()} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  function statusLabel(status) {
    return ({
      queued: '排队中',
      running: '运行中',
      success: '成功',
      failed: '失败',
      cancelled: '已取消',
      missed: '错过',
      interrupted: '已中断',
    })[status] || status || '';
  }

  function statusClass(status) {
    return ['success', 'failed', 'cancelled', 'missed', 'interrupted', 'queued', 'running'].includes(status)
      ? status : 'idle';
  }

  /** 右下角通知使用完整状态文案；运行列表的短标签保持原样。 */
  function notifyStatusLabel(status) {
    return ({
      success: '已完成',
      failed: '执行失败',
      interrupted: '已中断',
      missed: '已错过',
      cancelled: '已取消',
      queued: '排队中',
      running: '运行中',
    })[status] || statusLabel(status) || '任务已结束';
  }

  function fmtToastDuration(ms) {
    if (ms == null || ms === '') return '—';
    const n = Number(ms);
    if (!Number.isFinite(n) || n < 0) return '—';
    const totalTenths = Math.round(n / 100);
    if (totalTenths < 600) return `${(totalTenths / 10).toFixed(1)} 秒`;
    const totalSec = totalTenths / 10;
    const m = Math.floor(totalSec / 60);
    const s = totalSec - m * 60;
    if (m < 60) return `${m} 分 ${s.toFixed(1).padStart(4, '0')} 秒`;
    const h = Math.floor(m / 60);
    return `${h} 小时 ${String(m % 60).padStart(2, '0')} 分 ${s.toFixed(1).padStart(4, '0')} 秒`;
  }

  function fmtToastCount(value) {
    const n = Number(value);
    return Number.isFinite(n) ? Math.trunc(n).toLocaleString('en-US') : '0';
  }

  function triggerLabel(trigger) {
    return ({ schedule: '到点', catch_up: '补跑', manual: '手动', retry: '重试', missed: '错过' })[trigger] || trigger || '';
  }

  function badge(status) {
    return `<span class="as-badge as-badge-${statusClass(status)}">${esc(statusLabel(status))}</span>`;
  }

  function cronHuman(expr) {
    if (!expr) return '';
    try {
      if (typeof cronstrue !== 'undefined') {
        return cronstrue.toString(expr, { locale: 'zh_CN', use24HourTimeFormat: true });
      }
    } catch (_) { /* fall through */ }
    try {
      if (typeof todoParseCron === 'function') return todoParseCron(expr) || expr;
    } catch (_) { /* ignore */ }
    return expr;
  }

  async function confirmDanger(title, message) {
    if (typeof showConfirmModalAsync === 'function') {
      return await showConfirmModalAsync(title, message);
    }
    if (typeof showConfirmModal === 'function') {
      return await new Promise((resolve) => showConfirmModal(title, message, (confirmed) => resolve(!!confirmed)));
    }
    return false;
  }

  function skillKey(s) { return `${s.scope}:${s.id}`; }

  function selectedSkillKey(s) { return `${s.scope}:${s.id}`; }

  function isAutoTask(task) {
    return !((task && task.skills) || []).length && !((task && task.tools) || []).length;
  }

  function toolName(key) {
    const tool = (state.tools || []).find((t) => t && t.key === key);
    return tool ? (tool.label || tool.key) : key;
  }

  function skillByKey(key) {
    return (state.skills || []).find((s) => s && `${s.scope}:${s.id}` === key) || null;
  }

  function skillNameByKey(key) {
    const skill = skillByKey(key);
    return skill ? (skill.name || skill.id) : key;
  }

  function activeRunForTask(taskId) {
    return (state.runs || []).find((r) => r.task_id === taskId && (r.status === 'queued' || r.status === 'running'));
  }

  /* ───────────────────────── 数据加载 ───────────────────────── */

  async function ensureReferenceData(force) {
    if (!window.__TAURI__ || !currentRootPath) return;
    if (force || !state.toolsLoaded) {
      try {
        const tools = await invoke('agent_schedule_allowed_tools', { dirPath: currentRootPath });
        state.tools = Array.isArray(tools) ? tools : [];
        state.toolsLoaded = true;
      } catch (e) {
        state.tools = [];
        toast('读取可用工具失败: ' + e, 'error');
      }
    }
    if (force || !state.readonlyToolsLoaded) {
      try {
        const readonlyTools = await invoke('agent_schedule_readonly_tools');
        state.readonlyTools = Array.isArray(readonlyTools) ? readonlyTools : [];
        state.readonlyToolsLoaded = true;
      } catch (e) {
        state.readonlyTools = [];
      }
    }
    if (force || !state.skillsLoaded) {
      try {
        const skills = await invoke('skill_list', { dirPath: currentRootPath });
        state.skills = (Array.isArray(skills) ? skills : [])
          .filter((s) => s && s.enabled !== false && s.id !== 'scheduled-agent');
        state.skillsLoaded = true;
      } catch (e) {
        state.skills = [];
        toast('读取技能列表失败: ' + e, 'error');
      }
    }
    try {
      const accounts = await invoke('email_accounts_list');
      state.emailAccounts = Array.isArray(accounts) ? accounts : [];
    } catch (_) {
      state.emailAccounts = [];
    }
  }

  async function refreshAgentScheduleData(opts) {
    if (!window.__TAURI__ || !currentRootPath) return;
    try {
      const [tasks, runs] = await Promise.all([
        invoke('agent_schedule_list_tasks', { dirPath: currentRootPath }),
        invoke('agent_schedule_list_runs', { dirPath: currentRootPath, limit: 300 }),
      ]);
      state.tasks = Array.isArray(tasks) ? tasks : [];
      state.runs = Array.isArray(runs) ? runs : [];
      if (pageVisible()) renderPageList();
      if (opts && opts.detailTaskId) {
        const t = state.tasks.find((x) => x.id === opts.detailTaskId);
        if (t) renderEditor(t);
      }
      if (state.filter !== 'tasks' && pageVisible()) renderPageList();
    } catch (e) {
      if (pageVisible()) {
        const list = document.getElementById('as-list-content');
        if (list) list.innerHTML = `<div class="as-empty">读取任务失败: ${esc(e)}</div>`;
      }
    }
  }

  function schedulePageRefresh() {
    if (!pageVisible()) return;
    if (state.refreshTimer) clearTimeout(state.refreshTimer);
    state.refreshTimer = setTimeout(() => {
      state.refreshTimer = null;
      refreshAgentScheduleData();
    }, 180);
  }

  /* ───────────────────────── 页面骨架 ───────────────────────── */

  function ensurePage() {
    const host = document.getElementById('agent-schedule-container');
    if (!host) return null;
    if (!host._agentScheduleBuilt) {
      host._agentScheduleBuilt = true;
      host.innerHTML = `
        <div class="agent-schedule-page">
          <div class="gs-hero" style="margin-bottom:10px;padding: 8px 12px;">
            <div style="display: flex; align-items: baseline; gap: 12px;">
              <div class="gs-hero-title">定时 Agent</div>
            </div>
            <div class="as-page-actions">
                <button class="btn btn-sm btn-success" type="button" data-as-action="back" id="as-back-btn">返回</button>
                <button class="btn btn-sm btn-primary" type="button" data-as-action="refresh">刷新</button>
            </div>
          </div>
          <div class="as-layout">
            <section class="as-panel">
              <div class="as-panel-head">
                <div>
                  <div class="as-panel-title" id="as-editor-title">新建任务</div>
                </div>
              </div>
              <div class="as-form-body" id="as-editor-host"></div>
            </section>
            <section class="as-panel">
              <div class="as-list-head">
                <div class="as-tabs" id="as-filter-tabs">
                  <button class="as-tab active" type="button" data-as-tab="tasks">任务</button>
                  <button class="as-tab" type="button" data-as-tab="history">历史</button>
                  <button class="as-tab" type="button" data-as-tab="success">成功<span class="as-tab-count" data-as-count="success">0</span></button>
                  <button class="as-tab" type="button" data-as-tab="running">运行中<span class="as-tab-count" data-as-count="running">0</span></button>
                  <button class="as-tab" type="button" data-as-tab="failed">失败<span class="as-tab-count" data-as-count="failed">0</span></button>
                </div>
                <span id="as-list-count" style="margin-left:auto;font-size:12px;color:var(--t3);"></span>
              </div>
              <div class="as-list-content" id="as-list-content"></div>
            </section>
          </div>
        </div>`;
      host.addEventListener('click', onPageClick);
      state.pageInitialized = true;
    }
    return host;
  }

  function sourceLabel(view) {
    return ({
      dashboard: 'Dashboard',
      aiChat: 'Agent 聊天',
      calendar: '日历',
      uiPages: '页面',
    })[view] || '返回';
  }

  function renderPageHeader() {
    const back = document.getElementById('as-back-btn');
    if (back) {
      const label = sourceLabel(state.origin);
      back.textContent = label === '返回' ? '返回' : `返回 ${label}`;
    }
  }

  function renderPageList() {
    const list = document.getElementById('as-list-content');
    const count = document.getElementById('as-list-count');
    if (!list) return;
    const allRuns = state.runs || [];
    const tabs = document.querySelectorAll('#as-filter-tabs .as-tab');
    tabs.forEach((t) => t.classList.toggle('active', t.dataset.asTab === state.filter));
    // 成功/运行中/失败 三个分类的数量徽标
    const runCounts = {
      success: allRuns.filter((r) => r.status === 'success').length,
      running: allRuns.filter((r) => r.status === 'queued' || r.status === 'running').length,
      failed: allRuns.filter((r) => ['failed', 'interrupted', 'cancelled', 'missed'].includes(r.status)).length,
    };
    document.querySelectorAll('#as-filter-tabs [data-as-count]').forEach((el) => {
      el.textContent = String(runCounts[el.dataset.asCount] ?? 0);
    });

    if (state.filter === 'tasks') {
      if (count) count.textContent = `${state.tasks.length} 个任务`;
      renderTaskCards(list);
      return;
    }

    let runs = allRuns;
    if (state.filter === 'success') runs = runs.filter((r) => r.status === 'success');
    else if (state.filter === 'running') runs = runs.filter((r) => r.status === 'queued' || r.status === 'running');
    else if (state.filter === 'failed') {
      runs = runs.filter((r) => ['failed', 'interrupted', 'cancelled', 'missed'].includes(r.status));
    }
    runs = runs.slice().sort((a, b) => (b.started_at || b.scheduled_for || b.created_at || 0) - (a.started_at || a.scheduled_for || a.created_at || 0));
    if (count) count.textContent = `${runs.length} 条记录`;
    renderRunCards(list, runs);
  }

  function renderTaskCards(list) {
    if (!state.tasks.length) {
      list.innerHTML = '<div class="as-empty">还没有定时 Agent 任务。可在左侧新建，或在 Agent 聊天中让 Agent 创建。</div>';
      return;
    }
    // 每任务最近一次已结束的运行（state.runs 已按时间倒序）
    const latestFinished = new Map();
    for (const r of (state.runs || [])) {
      if (!r || !r.task_id) continue;
      if (r.status === 'queued' || r.status === 'running') continue;
      if (!latestFinished.has(r.task_id)) latestFinished.set(r.task_id, r);
    }
    list.innerHTML = state.tasks.map((t) => {
      const lastRun = latestFinished.get(t.id);
      const active = activeRunForTask(t.id);
      const switchLabel = t.enabled ? '已启用' : '已暂停';
      const nextTitle = t.enabled ? '' : ' title="任务已暂停，恢复后会重新计算下次执行时间"';
      const tags = [
        `<span class="as-tag"${nextTitle}>下次 ${esc(t.next_run_at ? fmtMs(t.next_run_at) : '—')}</span>`,
        `<span class="as-tag ${isAutoTask(t) ? 'is-auto' : 'is-custom'}">${isAutoTask(t)
          ? '自动选择'
          : `自定义 · 技能 ${(t.skills || []).length} · 手选工具 ${(t.tools || []).length}`}</span>`,
        `<span class="as-tag ${t.allow_writes ? 'is-full' : 'is-readonly'}">${t.allow_writes ? '完整权限' : '只读'}</span>`,
      ];
      // 状态徽标紧跟在「上次执行时间」后，避免与右上角状态重复
      if (lastRun) {
        tags.push(`<span class="as-tag">上次 ${esc(fmtMs(lastRun.finished_at || lastRun.started_at || lastRun.created_at))}</span>`);
        tags.push(badge(lastRun.status));
      } else if (!active) {
        tags.push('<span class="as-tag">尚未运行</span>');
      }
      if (active) {
        tags.push('<span class="as-tag">当前</span>', badge(active.status));
      }
      return `<article class="as-task-card" data-task-id="${esc(t.id)}">
        <div class="as-card-top">
          <div style="min-width:0">
            <div class="as-card-title">${esc(t.name)}</div>
            <div class="as-card-sub">${esc(cronHuman(t.cron))} · <span>${esc(t.cron)}</span></div>
          </div>
          <div class="as-card-side">
            <button class="as-switch${t.enabled ? ' as-switch-on' : ''}" type="button" role="switch"
              aria-checked="${t.enabled}" data-as-action="toggle" data-task-id="${esc(t.id)}"
              title="${t.enabled ? '点击暂停该任务' : '点击启用该任务'}">
              <span class="as-switch-track"><span class="as-switch-thumb"></span></span>
              <span class="as-switch-label">${switchLabel}</span>
            </button>
          </div>
        </div>
        <div class="as-prompt-preview">${esc(t.prompt || '')}</div>
        <div class="as-tags">${tags.join('')}</div>
        <div class="as-task-actions">
          <button class="git-commit-btn" type="button" data-as-action="run" data-task-id="${esc(t.id)}" ${active ? 'disabled' : ''}>${active ? '运行中…' : '立即执行'}</button>
          <button class="git-commit-btn success" type="button" data-as-action="edit" data-task-id="${esc(t.id)}">编辑</button>
          <button class="git-commit-btn danger" type="button" data-as-action="delete" data-task-id="${esc(t.id)}">删除</button>
        </div>
      </article>`;
    }).join('');
  }

  function renderRunCards(list, runs) {
    if (!runs.length) {
      list.innerHTML = '<div class="as-empty">当前分类下没有运行记录。</div>';
      return;
    }
    list.innerHTML = runs.map((r) => {
      const summary = r.result_summary || r.error_message || '';
      const canRetry = (r.status === 'failed' || r.status === 'interrupted')
        && state.tasks.some((t) => t.id === r.task_id);
      const title = r.task_title || (state.tasks.find((t) => t.id === r.task_id) || {}).name || '（任务已删除）';
      return `<article class="as-run-card" data-run-id="${esc(r.id)}">
        <div class="as-card-top">
          <div style="min-width:0">
            <div class="as-card-title">${esc(title)}</div>
            <div class="as-card-sub">${esc(fmtMs(r.scheduled_for || r.started_at || r.created_at))} · ${esc(triggerLabel(r.trigger))}</div>
          </div>
          ${badge(r.status)}
        </div>
        ${summary ? `<div class="as-run-summary as-md as-run-md-clamp${r.error_message ? ' as-run-error' : ''}">${esc(summary)}</div>` : ''}
        <div class="as-run-meta">
          <span>耗时 ${r.duration_ms != null ? esc(r.duration_ms + ' ms') : '—'}</span>
          <span>工具 ${esc(r.tool_calls || 0)} 次</span>
          <span>Token ${esc((r.prompt_tokens || 0) + (r.completion_tokens || 0))}</span>
          <span>${r.selection_mode === 'auto' ? '自动选择' : (r.selection_mode === 'custom' ? '自定义' : '旧快照')} · ${r.allow_writes ? '完整权限' : '只读'}</span>
        </div>
        <div class="as-run-actions">
          ${canRetry ? `<button class="btn btn-sm no-shadow" type="button" data-as-action="retry-run" data-run-id="${esc(r.id)}">重试</button>` : ''}
          <button class="btn btn-sm no-shadow" type="button" data-as-action="delete-run" data-run-id="${esc(r.id)}">删除</button>
          <button class="btn btn-sm no-shadow" type="button" data-as-action="open-run" data-run-id="${esc(r.id)}">查看详情</button>
        </div>
      </article>`;
    }).join('');
  }

  function renderEditor(task) {
    const host = document.getElementById('as-editor-host');
    const title = document.getElementById('as-editor-title');
    if (!host) return;
    state.editingTaskId = task ? task.id : null;
    if (title) title.textContent = task ? '编辑任务' : '新建任务';
    mountTaskForm(host, task, {
      onSaved: async () => {
        state.editingTaskId = null;
        await refreshAgentScheduleData();
        renderEditor(null);
      },
      onCancel: () => {
        state.editingTaskId = null;
        renderEditor(null);
      },
    });
  }

  async function onPageClick(e) {
    const actionEl = e.target.closest('[data-as-action]');
    const tabEl = e.target.closest('[data-as-tab]');
    if (tabEl) {
      state.filter = tabEl.dataset.asTab;
      renderPageList();
      return;
    }
    if (!actionEl) {
      const runCard = e.target.closest('[data-run-id]');
      if (runCard) openAgentScheduleRunDetail(runCard.dataset.runId);
      return;
    }
    const action = actionEl.dataset.asAction;
    const taskId = actionEl.dataset.taskId;
    const runId = actionEl.dataset.runId;
    if (action === 'back') {
      returnFromAgentSchedule();
    } else if (action === 'refresh') {
      await ensureReferenceData(true);
      await refreshAgentScheduleData();
      renderEditor(state.editingTaskId ? state.tasks.find((t) => t.id === state.editingTaskId) : null);
      toast('已刷新定时任务', 'success');
    } else if (action === 'toggle') {
      const t = state.tasks.find((x) => x.id === taskId);
      if (!t) return;
      if (actionEl.disabled) return;
      actionEl.disabled = true;
      try {
        await invoke('agent_schedule_set_enabled', { taskId, enabled: !t.enabled });
        await refreshAgentScheduleData();
      } catch (err) {
        toast('切换失败: ' + err, 'error');
        actionEl.disabled = false;
      }
    } else if (action === 'run') {
      try {
        await invoke('agent_schedule_run_now', { taskId });
        toast('已提交立即执行，等待后台认领', 'info');
        await refreshAgentScheduleData();
      } catch (err) { toast('执行失败: ' + err, 'error'); }
    } else if (action === 'edit') {
      const t = state.tasks.find((x) => x.id === taskId);
      if (t) {
        renderEditor(t);
        const editor = document.getElementById('as-editor-host');
        if (editor && typeof editor.scrollIntoView === 'function') {
          editor.scrollIntoView({ behavior: 'smooth', block: 'start' });
        }
      }
    } else if (action === 'delete') {
      const t = state.tasks.find((x) => x.id === taskId);
      if (!t) return;
      if (!(await confirmDanger('删除定时任务', `确定删除「${t.name}」？未来实例将不再执行，历史运行记录会保留。`))) return;
      try {
        await invoke('agent_schedule_delete_task', { taskId });
        toast('任务已删除', 'success');
        if (state.editingTaskId === taskId) renderEditor(null);
        await refreshAgentScheduleData();
      } catch (err) { toast('删除失败: ' + err, 'error'); }
    } else if (action === 'retry-run') {
      e.stopPropagation();
      await retryAgentScheduleRun(runId);
    } else if (action === 'delete-run') {
      e.stopPropagation();
      if (!(await confirmDanger('删除运行记录', '确定删除该条运行记录？通知投递记录将一并删除，删除后不可恢复。'))) return;
      try {
        actionEl.disabled = true;
        await invoke('agent_schedule_delete_run', { runId });
        toast('运行记录已删除', 'success');
        await refreshAgentScheduleData();
      } catch (err) {
        toast('删除失败: ' + err, 'error');
        actionEl.disabled = false;
      }
    } else if (action === 'open-run') {
      openAgentScheduleRunDetail(runId);
    }
  }

  /* ───────────────────────── 共享表单 ───────────────────────── */

  function toolCheckboxes(selected) {
    if (!state.tools.length) return '<div class="as-empty-check">当前没有可用工具</div>';
    return state.tools.map((t) => {
      const search = esc([t.key, t.label || ''].join(' ').toLowerCase());
      return `<label class="skill-form-tool" data-as-option="tool" data-as-search="${search}" title="${esc(t.label || t.key)}"><input type="checkbox" data-as-tool value="${esc(t.key)}" ${selected.has(t.key) ? 'checked' : ''}> ${esc(t.label || t.key)}</label>`;
    }).join('');
  }

  function skillCheckboxes(selected) {
    if (!state.skills.length) return '<div class="as-empty-check">当前没有可预激活的技能</div>';
    return state.skills.map((s) => {
      const key = selectedSkillKey(s);
      const search = esc([s.name, s.id, s.description || ''].join(' ').toLowerCase());
      return `<label class="skill-form-tool" data-as-option="skill" data-as-search="${search}" title="${esc(s.description || s.name || s.id)}"><input type="checkbox" data-as-skill value="${esc(key)}" ${selected.has(key) ? 'checked' : ''}> ${esc(s.name || s.id)}</label>`;
    }).join('');
  }

  function taskFormHtml(task) {
    const isEdit = !!task;
    // 新建任务默认两处都不勾选 = 自动模式；保存时仍显式传两个列表。
    const selectedTools = new Set(isEdit ? (task.tools || []) : []);
    const selectedSkills = new Set(isEdit ? (task.skills || []).map((s) => selectedSkillKey(s)) : []);
    const recipients = isEdit ? (task.email_recipients || []).join(', ') : '';
    const notifyInApp = isEdit ? task.notify_in_app !== false : true;
    const notifyEmail = isEdit ? !!task.notify_email : false;
    const title = task ? task.name : '';
    const prompt = task ? task.prompt : '';
    const cron = task ? task.cron : '';
    const allowWrites = isEdit ? !!task.allow_writes : false;
    return `
      <div class="todo-form-group">
        <label class="todo-form-label">任务名称</label>
        <input class="todo-form-input" data-as-field="name" placeholder="例如：每日文件与 AI 活跃度汇总" value="${esc(title)}" autocomplete="off">
      </div>
      <div class="todo-form-group">
        <label class="todo-form-label">Agent 指令</label>
        <textarea class="todo-form-input" data-as-field="prompt" rows="5" placeholder="描述任务执行时要做什么；未来执行时不能依赖当前聊天上下文..." style="max-height: 400px;">${esc(prompt)}</textarea>
      </div>
      <div class="todo-form-group">
        <label class="todo-form-label">Cron 定时任务</label>
        <div class="as-cron-row">
          <input class="todo-form-input as-cron-input" data-as-field="cron" placeholder="例如：0 9 * * 1-5" value="${esc(cron)}" autocomplete="off" style="font-family:ui-monospace,SFMono-Regular,Menlo,monospace;">
          <div class="as-cron-preview" data-as-cron-preview></div>
        </div>
        <div class="todo-cron-presets" style="margin-top:6px;">
          <span class="todo-cron-preset-label">快捷：</span>
          <button type="button" class="todo-cron-btn" data-as-cron="*/30 * * * *">每30分钟</button>
          <button type="button" class="todo-cron-btn" data-as-cron="0 * * * *">每小时</button>
          <button type="button" class="todo-cron-btn" data-as-cron="0 9 * * *">每天9点</button>
          <button type="button" class="todo-cron-btn" data-as-cron="0 9 * * 1-5">工作日9点</button>
          <button type="button" class="todo-cron-btn" data-as-cron="0 0 1 * *">每月1号</button>
          <button type="button" class="todo-cron-btn todo-cron-btn-clear" data-as-cron="">清除</button>
        </div>
      </div>
      <div class="as-mode-note" data-as-mode-note>
        <span class="as-mode-chip" data-as-mode-chip></span>
        <div class="as-mode-copy">
          <div class="as-mode-desc" data-as-mode-desc></div>
          <div class="as-grant-preview" data-as-grant-preview hidden></div>
        </div>
      </div>
      <div class="todo-form-group as-select-section">
        <div class="as-label-row">
          <label class="todo-form-label">技能选择 <span class="as-label-note">预激活并解锁其声明的工具</span></label>
          <span class="as-mini-actions">
            <button type="button" class="as-mini-btn" data-as-select-skills="none">清空</button>
          </span>
        </div>
        <div class="as-picked-box" data-as-picked="skills" aria-live="polite" hidden></div>
        <label class="as-filter-box">
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"></circle><path d="m20 20-3.5-3.5"></path></svg>
          <input class="as-filter-input" type="search" data-as-filter="skills" placeholder="搜索技能名称或描述" autocomplete="off" aria-label="搜索技能">
          <span class="as-filter-count" data-as-filter-count="skills"></span>
        </label>
        <div class="as-skill-scroll" data-as-list="skills"><div class="skill-form-tools">${skillCheckboxes(selectedSkills)}</div></div>
      </div>
      <div class="todo-form-group as-select-section">
        <div class="as-label-row">
          <label class="todo-form-label">可用工具 <span class="as-label-note">手选后直接加入授权范围</span></label>
          <span class="as-mini-actions">
            <button type="button" class="as-mini-btn" data-as-select-tools="all">全选</button>
            <button type="button" class="as-mini-btn" data-as-select-tools="none">清空</button>
          </span>
        </div>
        <div class="as-picked-box" data-as-picked="tools" aria-live="polite" hidden></div>
        <label class="as-filter-box">
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="7"></circle><path d="m20 20-3.5-3.5"></path></svg>
          <input class="as-filter-input" type="search" data-as-filter="tools" placeholder="搜索工具名称或 key" autocomplete="off" aria-label="搜索工具">
          <span class="as-filter-count" data-as-filter-count="tools"></span>
        </label>
        <div class="as-tool-scroll" data-as-list="tools"><div class="skill-form-tools" data-as-field="tools">${toolCheckboxes(selectedTools)}</div></div>
      </div>
      <div class="as-perm-box" data-as-perm-box>
        <div class="as-perm-row">
          <span class="as-perm-icon" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l7 3v5c0 4.5-2.9 8.3-7 10-4.1-1.7-7-5.5-7-10V6l7-3z"></path><path d="M9 12l2 2 4-4"></path></svg>
          </span>
          <div class="as-perm-copy">
            <div class="as-perm-title">允许工具写入与外发（无人值守）</div>
          </div>
          <label class="as-perm-toggle" title="切换定时任务的执行权限">
            <input type="checkbox" data-as-field="allow_writes" aria-label="允许工具写入与外发"${allowWrites ? ' checked' : ''}>
            <span class="as-switch-track"><span class="as-switch-thumb"></span></span>
            <span class="as-perm-state" data-as-perm-state></span>
          </label>
        </div>
        <div class="as-perm-desc" data-as-perm-desc></div>
        <div class="as-perm-note" data-as-perm-note hidden></div>
        <div class="as-perm-scope"></div>
      </div>
      <div class="todo-form-group" style="margin-bottom:0;">
        <label class="todo-form-label">通知方式</label>
        <div class="as-notify-row">
          <label class="as-check-inline"><input type="checkbox" data-as-field="notify_in_app" ${notifyInApp ? 'checked' : ''}> 消息提示</label>
          <label class="as-check-inline"><input type="checkbox" data-as-field="notify_email" ${notifyEmail ? 'checked' : ''}> 邮件发送</label>
        </div>
        <div class="as-recipients-wrap" data-as-field="email-wrap" style="${notifyEmail ? '' : 'display:none;'}">
          <input class="todo-form-input" data-as-field="email_recipients" placeholder="收件人邮箱，多个用逗号分隔" value="${esc(recipients)}" autocomplete="off">
          <div class="as-form-note">${state.emailAccounts.length ? '将使用系统中唯一的邮箱账号发送。' : '当前还没有配置邮箱账号，发送时会失败；请先在邮件页添加账号。'}</div>
          <div class="as-form-note" data-as-email-note>邮件发送用于发送本次任务的执行结果通知。只读模式下该结果通知仍会外发到上述收件人（不受「允许工具写入与外发」限制），请确认收件人可信。</div>
        </div>
      </div>
      <div class="as-form-actions">
        <button class="btn btn-sm btn-primary as-save-btn" type="button" data-as-form-action="save">${isEdit ? '保存修改' : '创建定时任务'}</button>
        <button class="btn btn-sm" type="button" data-as-form-action="cancel">${isEdit ? '取消编辑' : '取消'}</button>
        <span class="as-spacer"></span>
        ${isEdit ? '<button class="btn btn-sm btn-danger" type="button" data-as-form-action="delete">删除任务</button>' : ''}
      </div>`;
  }

  function mountTaskForm(host, task, opts) {
    if (!host) return;
    if (host._asFormAbort) host._asFormAbort.abort();
    const formAbort = new AbortController();
    host._asFormAbort = formAbort;
    host.innerHTML = taskFormHtml(task);
    const root = host;
    const q = (sel) => root.querySelector(sel);
    const qa = (sel) => Array.from(root.querySelectorAll(sel));
    const updateCron = () => {
      const val = (q('[data-as-field="cron"]') || {}).value || '';
      const preview = q('[data-as-cron-preview]');
      const human = val.trim() ? '📋 ' + cronHuman(val.trim()) : '';
      if (preview) {
        preview.textContent = human;
        preview.title = human;
      }
      qa('[data-as-cron]').forEach((b) => b.classList.toggle('active', b.dataset.asCron === val.trim()));
    };
    const cronInput = q('[data-as-field="cron"]');
    if (cronInput) {
      cronInput.addEventListener('input', updateCron);
      updateCron();
    }
    qa('[data-as-cron]').forEach((b) => b.addEventListener('click', () => {
      if (cronInput) cronInput.value = b.dataset.asCron || '';
      updateCron();
    }));
    const notifyEmail = q('[data-as-field="notify_email"]');
    const emailWrap = q('[data-as-field="email-wrap"]');
    if (notifyEmail && emailWrap) {
      const sync = () => { emailWrap.style.display = notifyEmail.checked ? '' : 'none'; };
      notifyEmail.addEventListener('change', sync);
      sync();
    }
    const selectedSkillValues = () => qa('[data-as-skill]:checked').map((i) => i.value);
    const selectedToolValues = () => qa('[data-as-tool]:checked').map((i) => i.value);
    const pickedExpanded = { skills: false, tools: false };
    const PICKED_PREVIEW_LIMIT = 8;

    const syncOptionClasses = () => {
      qa('.skill-form-tool').forEach((label) => {
        const input = label.querySelector('input[type="checkbox"]');
        label.classList.toggle('is-selected', !!(input && input.checked));
      });
    };

    const visibleToolInputs = () => qa('[data-as-tool]').filter((input) => {
      const label = input.closest('.skill-form-tool');
      return !!(label && !label.hidden);
    });

    const syncToolBulkButtons = () => {
      const all = qa('[data-as-tool]');
      const visible = visibleToolInputs();
      const search = q('[data-as-filter="tools"]');
      const searching = !!(search && search.value.trim());
      const anyChecked = all.some((input) => input.checked);
      qa('[data-as-select-tools]').forEach((button) => {
        const mode = button.dataset.asSelectTools;
        if (mode === 'all') {
          button.disabled = visible.length === 0 || visible.every((input) => input.checked);
          button.textContent = searching ? `全选当前 ${visible.length} 项` : '全选';
          button.title = searching ? '只勾选当前搜索结果' : '勾选全部工具';
        } else {
          button.disabled = all.length === 0 || !anyChecked;
        }
      });
    };

    const applyFilter = (kind) => {
      const input = q(`[data-as-filter="${kind}"]`);
      const list = q(`[data-as-list="${kind}"]`);
      if (!input || !list) return;
      const term = String(input.value || '').trim().toLowerCase();
      const options = Array.from(list.querySelectorAll('.skill-form-tool'));
      let visible = 0;
      options.forEach((label) => {
        const show = !term || String(label.dataset.asSearch || label.textContent || '').toLowerCase().includes(term);
        label.hidden = !show;
        if (show) visible += 1;
      });
      const count = q(`[data-as-filter-count="${kind}"]`);
      if (count) count.textContent = term ? `${visible} / ${options.length}` : '';
      if (kind === 'tools') syncToolBulkButtons();
    };

    const renderPicked = (kind) => {
      const box = q(`[data-as-picked="${kind}"]`);
      if (!box) return;
      const values = kind === 'skills' ? selectedSkillValues() : selectedToolValues();
      if (!values.length) {
        box.hidden = true;
        box.innerHTML = '';
        pickedExpanded[kind] = false;
        return;
      }
      const expanded = pickedExpanded[kind] || values.length <= PICKED_PREVIEW_LIMIT;
      const shownValues = expanded ? values : values.slice(0, PICKED_PREVIEW_LIMIT);
      const chips = shownValues.map((value) => {
        const label = kind === 'skills' ? skillNameByKey(value) : toolName(value);
        return `<button type="button" class="as-picked-chip" data-as-picked-remove="${kind}" data-as-picked-value="${esc(value)}" title="移除 ${esc(label)}">
          <span class="as-picked-chip-text">${esc(label)}</span><span class="as-picked-chip-x" aria-hidden="true">×</span>
        </button>`;
      }).join('');
      const extra = values.length - shownValues.length;
      const expandBtn = values.length > PICKED_PREVIEW_LIMIT
        ? `<button type="button" class="as-picked-more" data-as-picked-toggle="${kind}">${expanded ? '收起' : `展开其余 ${extra} 项`}</button>`
        : '';
      box.hidden = false;
      box.innerHTML = `<span class="as-picked-caption">已选 ${values.length} 项</span><span class="as-picked-list">${chips}${expandBtn}</span>`;
    };

    const refreshSelectionUi = () => {
      syncOptionClasses();
      const skills = selectedSkillValues();
      const tools = selectedToolValues();
      renderPicked('skills');
      renderPicked('tools');
      const auto = !skills.length && !tools.length;
      const allowWrites = !!((q('[data-as-field="allow_writes"]') || {}).checked);
      const unionSet = new Set(tools);
      skills.forEach((key) => {
        const skill = skillByKey(key);
        ((skill && skill.tools) || []).forEach((tool) => unionSet.add(tool));
      });
      // 只展示运行时会真正进入候选集的工具，过滤掉后台永久禁用项（如 scheduled-agent）。
      const knownToolKeys = new Set((state.tools || []).map((tool) => tool.key));
      const unionTools = Array.from(unionSet).filter((tool) => knownToolKeys.has(tool));
      const readonlyReady = allowWrites || state.readonlyToolsLoaded;
      const blocked = !allowWrites && state.readonlyToolsLoaded
        ? unionTools.filter((tool) => !(state.readonlyTools || []).includes(tool))
        : [];
      const blockedSet = new Set(blocked);
      const effectiveTools = readonlyReady
        ? unionTools.filter((tool) => !blockedSet.has(tool))
        : unionTools;
      const modeNote = q('[data-as-mode-note]');
      if (modeNote) {
        modeNote.classList.toggle('is-auto', auto);
        modeNote.classList.toggle('is-custom', !auto);
      }
      const modeChip = q('[data-as-mode-chip]');
      if (modeChip) modeChip.textContent = auto ? '自动模式' : '自定义模式';
      const modeDesc = q('[data-as-mode-desc]');
      if (modeDesc) {
        modeDesc.textContent = auto
          ? '未手动选择技能或工具，执行时会自动选择匹配的技能，再解锁其声明的工具。'
          : `已选 ${skills.length} 项技能、${tools.length} 项工具；授权工具 = 已选工具 ∪ 已选技能声明的工具。`;
        modeDesc.title = '';
      }
      const grantPreview = q('[data-as-grant-preview]');
      if (grantPreview) {
        if (auto || !readonlyReady) {
          grantPreview.hidden = true;
          grantPreview.textContent = '';
          grantPreview.title = '';
        } else if (!effectiveTools.length) {
          grantPreview.hidden = false;
          grantPreview.textContent = '当前没有可生效的工具';
          grantPreview.title = '';
        } else {
          const names = effectiveTools.map((tool) => toolName(tool));
          grantPreview.hidden = false;
          grantPreview.textContent = `实际授权 ${effectiveTools.length} 个工具：${names.slice(0, 5).join('、')}${names.length > 5 ? ` 等 ${names.length} 个` : ''}`;
          grantPreview.title = names.join('、');
        }
      }
      const permBox = q('[data-as-perm-box]');
      if (permBox) permBox.classList.toggle('is-full', allowWrites);
      const permState = q('[data-as-perm-state]');
      if (permState) permState.textContent = allowWrites ? '完整权限' : '只读';
      const permDesc = q('[data-as-perm-desc]');
      if (permDesc) {
        permDesc.textContent = allowWrites
          ? '⚠ 无人值守允许外发邮件：在授权范围内允许写入、删除、发送等操作；后台运行不会再次弹窗确认（包括 mail_send）。'
          : '只允许读取和查询；写入、删除、mail_send 等发送工具、联网检索和子代理调用不可用。另：已勾选的「邮件发送」仍会发送本次任务的结果通知，不受只读限制。';
      }
      const permNote = q('[data-as-perm-note]');
      if (permNote) {
        if (!allowWrites && state.readonlyToolsLoaded && blocked.length) {
          const names = blocked.slice(0, 4).map((tool) => toolName(tool)).join('、');
          permNote.hidden = false;
          permNote.textContent = `只读模式下不会生效：${names}${blocked.length > 4 ? ` 等 ${blocked.length} 个工具` : ''}`;
        } else {
          permNote.hidden = true;
          permNote.textContent = '';
        }
      }

      const clearSkills = q('[data-as-select-skills="none"]');
      if (clearSkills) clearSkills.disabled = skills.length === 0;
      syncToolBulkButtons();
    };

    root.addEventListener('click', (event) => {
      const toggleBtn = event.target.closest('[data-as-picked-toggle]');
      if (toggleBtn) {
        const kind = toggleBtn.dataset.asPickedToggle;
        pickedExpanded[kind] = !pickedExpanded[kind];
        renderPicked(kind);
        return;
      }
      const removeBtn = event.target.closest('[data-as-picked-remove]');
      if (removeBtn) {
        const kind = removeBtn.dataset.asPickedRemove;
        const value = removeBtn.dataset.asPickedValue || '';
        const selector = kind === 'skills' ? '[data-as-skill]' : '[data-as-tool]';
        qa(selector).forEach((input) => {
          if (input.value === value) input.checked = false;
        });
        refreshSelectionUi();
        return;
      }
      const skillClear = event.target.closest('[data-as-select-skills="none"]');
      if (skillClear) {
        qa('[data-as-skill]').forEach((input) => { input.checked = false; });
        refreshSelectionUi();
        return;
      }
      const toolSelect = event.target.closest('[data-as-select-tools]');
      if (toolSelect) {
        const selectAll = toolSelect.dataset.asSelectTools === 'all';
        if (selectAll) {
          // 搜索时只勾选当前可见结果，绝不能把被隐藏的写入/发送工具一并授权。
          visibleToolInputs().forEach((input) => { input.checked = true; });
        } else {
          qa('[data-as-tool]').forEach((input) => { input.checked = false; });
        }
        refreshSelectionUi();
      }
    }, { signal: formAbort.signal });

    root.addEventListener('change', (event) => {
      if (event.target.matches('[data-as-tool], [data-as-skill], [data-as-field="allow_writes"]')) {
        refreshSelectionUi();
      }
    }, { signal: formAbort.signal });

    root.addEventListener('input', (event) => {
      const kind = event.target.dataset ? event.target.dataset.asFilter : '';
      if (kind) applyFilter(kind);
    }, { signal: formAbort.signal });

    refreshSelectionUi();
    qa('[data-as-filter]').forEach((input) => applyFilter(input.dataset.asFilter));

    const setBusy = (busy) => {
      qa('[data-as-form-action]').forEach((b) => { b.disabled = busy; });
    };
    const collect = () => {
      const recipients = String((q('[data-as-field="email_recipients"]') || {}).value || '')
        .split(/[,，;；]/).map((s) => s.trim()).filter(Boolean);
      const skills = qa('[data-as-skill]:checked').map((i) => {
        const v = i.value || '';
        const pos = v.indexOf(':');
        return { scope: pos >= 0 ? v.slice(0, pos) : 'project', id: pos >= 0 ? v.slice(pos + 1) : v };
      });
      return {
        name: String((q('[data-as-field="name"]') || {}).value || '').trim(),
        prompt: String((q('[data-as-field="prompt"]') || {}).value || '').trim(),
        cron: String((q('[data-as-field="cron"]') || {}).value || '').trim(),
        skills,
        tools: qa('[data-as-tool]:checked').map((i) => i.value),
        allow_writes: !!((q('[data-as-field="allow_writes"]') || {}).checked),
        notify_in_app: !!((q('[data-as-field="notify_in_app"]') || {}).checked),
        notify_email: !!((q('[data-as-field="notify_email"]') || {}).checked),
        email_recipients: recipients,
      };
    };
    qa('[data-as-form-action]').forEach((btn) => btn.addEventListener('click', async () => {
      const action = btn.dataset.asFormAction;
      if (action === 'cancel') {
        if (opts && opts.onCancel) opts.onCancel();
        return;
      }
      if (action === 'delete') {
        if (!task) return;
        if (!(await confirmDanger('删除定时任务', `确定删除「${task.name}」？未来实例将不再执行，历史运行记录会保留。`))) return;
        setBusy(true);
        try {
          await invoke('agent_schedule_delete_task', { taskId: task.id });
          toast('任务已删除', 'success');
          if (opts && opts.onDeleted) opts.onDeleted();
          else if (opts && opts.onSaved) opts.onSaved();
        } catch (e) {
          toast('删除失败: ' + e, 'error');
        } finally { setBusy(false); }
        return;
      }
      if (action !== 'save') return;
      const input = collect();
      if (!input.name || !input.prompt || !input.cron) {
        toast('请填写任务名称、Agent 指令与 Cron 表达式', 'warning');
        return;
      }
      if (input.notify_email && !input.email_recipients.length) {
        toast('勾选邮件发送时至少需要一个收件人邮箱', 'warning');
        return;
      }
      setBusy(true);
      try {
        if (task) {
          await invoke('agent_schedule_update_task', { taskId: task.id, input });
          toast('任务已更新', 'success');
        } else {
          await invoke('agent_schedule_create_task', { dirPath: currentRootPath, input });
          toast('定时任务已创建', 'success');
        }
        if (opts && opts.onSaved) opts.onSaved();
      } catch (e) {
        toast('保存失败: ' + e, 'error');
      } finally { setBusy(false); }
    }));
  }

  /* ───────────────────────── 模态框 ───────────────────────── */

  function ensureTaskModal() {
    let ov = document.getElementById('as-task-modal');
    if (ov) return ov;
    ov = document.createElement('div');
    ov.id = 'as-task-modal';
    ov.className = 'todo-modal-overlay as-task-modal';
    ov.innerHTML = `
      <div class="todo-modal">
        <div class="todo-modal-header">
          <div class="todo-modal-title" id="as-task-modal-title">新建定时 Agent 任务</div>
          <button class="todo-modal-close" type="button" data-as-close-modal><svg width="13" height="13" viewBox="0 0 14 14" aria-hidden="true">
                                <path d="M2 2 L12 12 M12 2 L2 12" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>
                                </svg></button>
        </div>
        <div class="todo-modal-body" id="as-task-modal-host"></div>
      </div>`;
    document.body.appendChild(ov);
    ov.addEventListener('click', (e) => {
      if (e.target === ov) closeAgentScheduleTaskModal();
    });
    ov.addEventListener('click', (e) => {
      if (e.target.closest('[data-as-close-modal]')) closeAgentScheduleTaskModal();
    });
    return ov;
  }

  function closeAgentScheduleTaskModal() {
    const ov = document.getElementById('as-task-modal');
    if (ov) ov.classList.remove('todo-active');
  }

  async function openAgentScheduleTaskModal(taskId) {
    if (!window.__TAURI__ || !currentRootPath) {
      toast('请先打开知识库根目录', 'error');
      return;
    }
    await ensureReferenceData(true);
    let task = null;
    if (taskId) {
      try {
        task = await invoke('agent_schedule_get_task', { taskId });
      } catch (e) {
        toast('读取任务失败: ' + e, 'error');
        return;
      }
    }
    const ov = ensureTaskModal();
    const title = document.getElementById('as-task-modal-title');
    const host = document.getElementById('as-task-modal-host');
    if (title) title.textContent = task ? '编辑定时 Agent 任务' : '新建定时 Agent 任务';
    mountTaskForm(host, task, {
      onSaved: () => {
        closeAgentScheduleTaskModal();
        schedulePageRefresh();
        if (typeof window.todoRefreshAgentTasks === 'function') window.todoRefreshAgentTasks();
      },
      onCancel: closeAgentScheduleTaskModal,
      onDeleted: () => {
        closeAgentScheduleTaskModal();
        schedulePageRefresh();
        if (typeof window.todoRefreshAgentTasks === 'function') window.todoRefreshAgentTasks();
      },
    });
    ov.classList.add('todo-active');
  }

  function ensureDetailModal() {
    let ov = document.getElementById('as-run-detail-modal');
    if (ov) return ov;
    ov = document.createElement('div');
    ov.id = 'as-run-detail-modal';
    ov.className = 'todo-modal-overlay as-detail-modal';
    ov.innerHTML = `
      <div class="todo-modal">
        <div class="todo-modal-header">
          <div class="todo-modal-title" id="as-run-detail-title">运行详情</div>
          <button class="todo-modal-close" type="button" data-as-close-detail><svg width="13" height="13" viewBox="0 0 14 14" aria-hidden="true">
                                <path d="M2 2 L12 12 M12 2 L2 12" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>
                                </svg></button>
        </div>
        <div class="todo-modal-body" id="as-run-detail-body"></div>
        <!-- 操作按钮统一放在固定底栏，避免与正文内的操作区重复 -->
        <div class="todo-modal-footer" id="as-run-detail-footer"></div>
      </div>`;
    document.body.appendChild(ov);
    ov.addEventListener('click', (e) => {
      if (e.target === ov) closeRunDetail();
      if (e.target.closest('[data-as-close-detail]')) closeRunDetail();
    });
    return ov;
  }

  function closeRunDetail() {
    const ov = document.getElementById('as-run-detail-modal');
    if (ov) ov.classList.remove('todo-active');
  }

  /** 工具轨迹：复用 Agent 聊天的「过程时间线」样式与折叠交互。
   * 摘要条点击展开全部条目；单条工具条目点击展开它的输出摘要。 */
  function toolTraceHtml(trace) {
    const entries = Array.isArray(trace) ? trace : [];
    if (!entries.length) return '';
    const failed = entries.filter((t) => t && t.ok === false).length;
    const stats = `${entries.length} 条记录 · tool ${entries.length}`
      + (failed ? ` · ${failed} failed` : '');
    const items = entries.map((t) => {
      const ok = !(t && t.ok === false);
      const status = ok ? 'done' : 'failed';
      const name = esc(String((t && t.tool) || ''));
      const args = esc(String((t && t.args_preview) || '').slice(0, 120));
      const detail = t && t.summary
        ? `<div class="tool-detail" style="display:none;">${esc(String(t.summary))}</div>`
        : '';
      return `<div class="pt-entry pt-tool tool-card ${ok ? 'ok' : 'fail'}">
          <span class="pt-dot">tool</span>
          <span class="tool-name">${name}</span>
          <span class="tool-args">${args}</span>
          <span class="tool-status">${status}</span>
          ${detail}
        </div>`;
    }).join('');
    return `<details class="process-timeline">
        <summary class="process-timeline-summary">
          <span class="pt-summary-text">工具轨迹</span>
          <span class="pt-summary-stats">${esc(stats)}</span>
        </summary>
        <div class="process-timeline-list">${items}</div>
      </details>`;
  }

  async function openAgentScheduleRunDetail(runId) {
    if (!window.__TAURI__ || !runId) return;
    try {
      const run = await invoke('agent_schedule_get_run', { runId });
      let taskExists = false;
      try {
        await invoke('agent_schedule_get_task', { taskId: run.task_id });
        taskExists = true;
      } catch (_) { /* 任务已删除 */ }
      let notifications = [];
      try { notifications = await invoke('agent_schedule_run_notifications', { runId }); } catch (_) { /* ignore */ }
      const ov = ensureDetailModal();
      const title = document.getElementById('as-run-detail-title');
      const body = document.getElementById('as-run-detail-body');
      if (title) title.textContent = `${run.task_title || '定时任务'} · ${statusLabel(run.status)}`;
      const trace = Array.isArray(run.tool_trace) ? run.tool_trace : [];
      const notifyText = (notifications || []).map((n) => {
        const target = n.channel === 'email' ? `邮件 → ${n.target}` : '消息提示';
        return `${target}: ${({ sent: '已发送', failed: '失败', pending: '处理中', skipped: '跳过', unknown: '结果未知/待核实' })[n.status] || n.status}${n.error ? '（' + n.error + '）' : ''}`;
      }).join('\n');
      if (body) {
        body.innerHTML = `
          <div class="todo-form-group">
            <div class="as-tags">
              ${badge(run.status)}
              <span class="as-tag">触发 ${esc(triggerLabel(run.trigger))}</span>
              <span class="as-tag">${run.selection_mode === 'auto' ? '自动选择' : (run.selection_mode === 'custom' ? '自定义' : '旧快照')}</span>
              <span class="as-tag">${run.allow_writes ? '完整权限' : '只读'}</span>
              <span class="as-tag">计划 ${esc(fmtMs(run.scheduled_for))}</span>
              <span class="as-tag">耗时 ${run.duration_ms != null ? esc(run.duration_ms + ' ms') : '—'}</span>
              <span class="as-tag">工具 ${esc(run.tool_calls || 0)} 次</span>
              <span class="as-tag">轮次 ${esc(run.turns_used || 0)}</span>
              <span class="as-tag">Token ${esc((run.prompt_tokens || 0) + (run.completion_tokens || 0))}</span>
            </div>
          </div>
          ${run.error_message ? `<div class="todo-form-group"><div class="as-run-summary as-run-error">${esc(run.error_message)}</div></div>` : ''}
          <div class="todo-form-group">
            <div class="todo-form-label">执行结果</div>
            <div class="as-run-summary as-md"><div class="markdown-body">${mdHtml(run.result_text || run.result_summary || '（无结果文本）')}</div></div>
          </div>
          ${trace.length ? `<div class="todo-form-group">${toolTraceHtml(trace)}</div>` : ''}
          ${notifyText ? `<div class="todo-form-group"><div class="todo-form-label">通知投递</div><div class="as-run-summary">${esc(notifyText)}</div></div>` : ''}`;
        // 操作按钮只在固定底栏出现一次，随当前运行状态重建
        const footer = document.getElementById('as-run-detail-footer');
        if (footer) {
          footer.innerHTML = `
            ${(run.status === 'failed' || run.status === 'interrupted') && taskExists ? `<button class="btn btn-sm btn-primary" type="button" data-as-action="retry-run" data-run-id="${esc(run.id)}">重试</button>` : ''}
            ${taskExists ? `<button class="btn btn-sm btn-primary" type="button" data-as-edit-task="${esc(run.task_id)}">编辑任务</button>` : ''}
            <button class="btn btn-sm  btn-primary" type="button" data-as-close-detail>关闭</button>`;
        }
        const actionsHost = footer || body;
        actionsHost.querySelectorAll('[data-as-action="retry-run"]').forEach((btn) => {
          btn.addEventListener('click', async () => {
            btn.disabled = true;
            await retryAgentScheduleRun(run.id);
            btn.disabled = false;
          });
        });
        actionsHost.querySelectorAll('[data-as-edit-task]').forEach((btn) => {
          btn.addEventListener('click', () => {
            closeRunDetail();
            openAgentScheduleTaskModal(btn.dataset.asEditTask);
          });
        });
        // 与聊天时间线一致：点击单条工具条目展开/收起其输出摘要
        body.querySelectorAll('.pt-tool').forEach((el) => {
          el.addEventListener('click', () => {
            const d = el.querySelector('.tool-detail');
            if (d) d.style.display = d.style.display === 'none' ? 'block' : 'none';
          });
        });
      }
      ov.classList.add('todo-active');
    } catch (e) {
      toast('读取运行详情失败: ' + e, 'error');
    }
  }

  async function retryAgentScheduleRun(runId) {
    try {
      await invoke('agent_schedule_retry_run', { runId });
      toast('已提交重试，等待后台认领', 'info');
      await refreshAgentScheduleData();
    } catch (e) {
      toast('重试失败: ' + e, 'error');
    }
  }

  /* ───────────────────────── 右下角富内容通知 ───────────────────────── */

  const AS_TOAST_ICONS = {
    success: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5.2 12.6l4.3 4.3L18.9 7.2"></path></svg>',
    failed: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.6v5.5"></path><circle cx="12" cy="16.4" r=".9" fill="currentColor" stroke="none"></circle></svg>',
    interrupted: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M9.6 9v6M14.4 9v6"></path></svg>',
    missed: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.5V12l3 2"></path></svg>',
    cancelled: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M8 12h8"></path></svg>',
    info: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 10.8v5.4"></path><circle cx="12" cy="7.5" r=".9" fill="currentColor" stroke="none"></circle></svg>',
    close: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M7 7l10 10M17 7L7 17"></path></svg>',
    arrow: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 6l6 6-6 6"></path></svg>',
    retry: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4.8 10.2A7.6 7.6 0 1 1 6.4 17"></path><path d="M4.8 5.5v4.7h4.7"></path></svg>',
  };

  function ensureNotifDock() {
    let dock = document.getElementById('as-notif-dock');
    if (!dock) {
      dock = document.createElement('div');
      dock.id = 'as-notif-dock';
      dock.className = 'as-notif-dock';
      dock.setAttribute('aria-live', 'polite');
      document.body.appendChild(dock);
    }
    return dock;
  }

  function pushAgentRunNotification(run) {
    if (!run || !run.id) return;
    // 应用内消息提示按当前知识库隔离：别的库的任务仍在后台全局执行，
    // 但它的通知不能出现在当前库的界面上。
    if (!runBelongsToCurrentLibrary(run)) return;
    const card = document.createElement('div');
    card.className = `as-toast-card ${statusClass(run.status)}`;
    card.dataset.runId = run.id;
    card.dataset.dirPath = run.dir_path || '';
    card.setAttribute('role', 'status');
    const icon = AS_TOAST_ICONS[run.status] || AS_TOAST_ICONS.info;
    const summary = run.result_summary || run.error_message || '任务已结束';
    const canRetry = run.status === 'failed' || run.status === 'interrupted';
    const totalTokens = (Number(run.prompt_tokens) || 0) + (Number(run.completion_tokens) || 0);
    card.innerHTML = `
      <div class="as-toast-head">
        <span class="as-toast-status-icon" aria-hidden="true">${icon}</span>
        <div class="as-toast-identity">
          <div class="as-toast-title">${esc(run.task_title || '定时任务')}</div>
          <div class="as-toast-status-line">
            <span class="as-toast-state">${esc(notifyStatusLabel(run.status))}</span>
            <i aria-hidden="true">·</i>
            <span class="as-toast-time">${esc(fmtMs(run.finished_at))}</span>
          </div>
        </div>
        <button class="as-toast-close" type="button" data-as-notif-close title="关闭" aria-label="关闭通知">${AS_TOAST_ICONS.close}</button>
      </div>
      <div class="as-toast-desc">${esc(summary)}</div>
      <div class="as-toast-meta">
        <span>耗时 ${esc(fmtToastDuration(run.duration_ms))}</span>
        <span>工具 ${esc(fmtToastCount(run.tool_calls || 0))} 次</span>
        <span>Token ${esc(fmtToastCount(totalTokens))}</span>
      </div>
      <div class="as-toast-actions">
        <button class="as-toast-link" type="button" data-as-notif-view>查看记录${AS_TOAST_ICONS.arrow}</button>
        ${canRetry ? `<button class="as-toast-retry" type="button" data-as-notif-retry>${AS_TOAST_ICONS.retry}重试</button>` : '<span class="as-toast-delivery"><i></i>已推送</span>'}
      </div>`;
    let handle = null;
    const closeCard = () => {
      if (handle) handle.dismiss();
      else card.remove();
    };
    card.addEventListener('click', async (e) => {
      if (e.target.closest('[data-as-notif-close]')) {
        closeCard();
        return;
      }
      if (e.target.closest('[data-as-notif-view]')) {
        const origin = currentView() === 'agentSchedule' ? (state.origin || 'dashboard') : currentView();
        closeMailOverlayIfOpen();
        closeCard();
        if (currentView() === 'agentSchedule') openAgentScheduleRunDetail(run.id);
        else await openAgentScheduleView(origin, { runId: run.id });
        return;
      }
      if (e.target.closest('[data-as-notif-retry]')) {
        const btn = e.target.closest('[data-as-notif-retry]');
        btn.disabled = true;
        await retryAgentScheduleRun(run.id);
        btn.disabled = false;
      }
    });
    if (window.Notify && typeof window.Notify.showCard === 'function') {
      handle = window.Notify.showCard(card, { duration: 0, type: 'agent_schedule' });
      richNotifHandles.push(handle);
      while (richNotifHandles.length > 4) {
        const old = richNotifHandles.shift();
        if (old) old.dismiss();
      }
    } else {
      const dock = ensureNotifDock();
      dock.appendChild(card);
      while (dock.children.length > 4) dock.firstElementChild.remove();
    }
  }

  /* ───────────────────────── 进入 / 返回 / 事件 ───────────────────────── */

  function sanitizeOrigin(origin) {
    if (!origin || origin === 'agentSchedule' || origin === 'none') return 'dashboard';
    return origin;
  }

  // 视图切换时由 main.html 的 destroyEverything 调用：关闭任务/运行模态框，
  // 保留右下角通知卡片（它们独立于视图生命周期）。
  function agentScheduleCleanup() {
    closeAgentScheduleTaskModal();
    closeRunDetail();
  }

  async function agentScheduleOpenCurrentPage() {
    if (!window.__TAURI__ || !currentRootPath) {
      toast('请先打开知识库根目录', 'error');
      return;
    }
    closeMailOverlayIfOpen();
    const alreadyHere = currentView() === 'agentSchedule';
    if (state.pendingOrigin) {
      state.origin = sanitizeOrigin(state.pendingOrigin);
    } else if (!alreadyHere) {
      state.origin = sanitizeOrigin(currentView() === 'none' ? 'dashboard' : currentView());
    } else if (!state.origin || state.origin === 'agentSchedule') {
      state.origin = 'dashboard';
    }
    state.pendingOrigin = null;
    ensurePage();
    await switchToView(document.getElementById('agent-schedule-container'), 'block');
    renderPageHeader();
    await ensureReferenceData(true);
    state.editingTaskId = null;
    renderEditor(null);
    await refreshAgentScheduleData();
    bindAgentScheduleListeners();
    if (state.pendingRunId) {
      const id = state.pendingRunId;
      state.pendingRunId = null;
      openAgentScheduleRunDetail(id);
    }
  }

  async function openAgentScheduleView(origin, options) {
    if (!window.__TAURI__) {
      toast('定时 Agent 任务仅在桌面版可用', 'warning');
      return;
    }
    closeMailOverlayIfOpen();
    const cur = currentView();
    if (cur !== 'agentSchedule') {
      state.pendingOrigin = sanitizeOrigin(origin || cur);
      state.origin = state.pendingOrigin;
    }
    if (options && options.runId) state.pendingRunId = options.runId;
    if (cur === 'agentSchedule') {
      if (options && options.runId) openAgentScheduleRunDetail(options.runId);
      else if (state.filter !== 'tasks') { state.filter = 'tasks'; renderPageList(); }
      return;
    }
    if (typeof toggleFile === 'function') {
      const ok = await toggleFile('agentSchedule');
      if (ok === false) {
        state.pendingRunId = null;
        state.pendingOrigin = null;
      }
    } else {
      await agentScheduleOpenCurrentPage();
    }
  }

  async function returnFromAgentSchedule() {
    closeAgentScheduleTaskModal();
    closeRunDetail();
    const target = sanitizeOrigin(state.origin);
    if (typeof toggleFile === 'function') {
      await toggleFile(target);
    } else {
      history.back();
    }
  }

  async function bindAgentScheduleListeners() {
    if (state.listenersBound || !window.__TAURI__ || !window.__TAURI__.event) return;
    state.listenersBound = true;
    try {
      await window.__TAURI__.event.listen('agent_schedule:changed', () => {
        schedulePageRefresh();
      });
      await window.__TAURI__.event.listen('agent_schedule:run_finished', (ev) => {
        const run = (ev && ev.payload) || null;
        // 只弹当前知识库的任务通知，其它库的执行结果不能串到当前库界面。
        if (run && runBelongsToCurrentLibrary(run)) pushAgentRunNotification(run);
        schedulePageRefresh();
      });
    } catch (e) {
      state.listenersBound = false;
      console.warn('[agent-schedule] bind events failed:', e);
    }
  }

  // 当前知识库切换后：撤下上一个库遗留的定时任务通知卡片，并按新库刷新数据。
  window.addEventListener('mdgo:library-changed', () => {
    pruneAgentRunNotifications();
    schedulePageRefresh();
  });

  // 页面从未打开时也要接住后台运行完成通知；Tauri 事件通道晚就绪时短暂重试。
  (function bindWhenReady(attempt) {
    if (state.listenersBound) return;
    if (!window.__TAURI__ || !window.__TAURI__.event) {
      if (attempt < 20) setTimeout(() => bindWhenReady(attempt + 1), 500);
      return;
    }
    bindAgentScheduleListeners().then(() => {
      if (!state.listenersBound && attempt < 20) setTimeout(() => bindWhenReady(attempt + 1), 1000);
    }).catch(() => {
      if (attempt < 20) setTimeout(() => bindWhenReady(attempt + 1), 1000);
    });
  })(0);

  /* ───────────────────────── 对外导出 ───────────────────────── */
  window.openAgentScheduleView = openAgentScheduleView;
  window.agentScheduleOpenCurrentPage = agentScheduleOpenCurrentPage;
  window.returnFromAgentSchedule = returnFromAgentSchedule;
  window.openAgentScheduleTaskModal = openAgentScheduleTaskModal;
  window.openAgentScheduleRunDetail = openAgentScheduleRunDetail;
  window.retryAgentScheduleRun = retryAgentScheduleRun;
  window.agentScheduleCleanup = agentScheduleCleanup;
})();
