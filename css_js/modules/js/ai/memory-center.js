/* mdgo · Agent 记忆中心（前端模块）
 *
 * 边界：
 * - 本模块只负责「管理视图」的渲染与交互（列表/搜索/筛选/详情/编辑/删除/总开关）。
 * - 所有数据通过 Tauri IPC 调用 commands/memory.rs，不直接操作存储。
 * - 视图容器由 main.html 提供；open() / cleanup() 与 toggleFile('memoryCenter') 对接。
 * - UI 复用 main.css 与现有模块（sync / githubstars / agent-schedule / email）的类；
 *   记忆中心局部视觉样式集中在 css_js/modules/css/ai/memory-center.css，按容器 ID 隔离。
 */
(function () {
  'use strict';

  // ── 常量 ──────────────────────────────────────────────
  const SCOPE = { ALL: 'all', PROJECT: 'project', GLOBAL: 'global' };
  const KIND_LABEL = { preference: '偏好', fact: '事实', reference: '参考' };
  const LIST_PAGE_SIZE = 50;
  const SEARCH_LIMIT = 20;

  // 记忆中心指标/详情图标（统一线性 SVG，颜色跟随容器 currentColor）
  const PANEL_ICONS = {
    layers: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><path d="M12 3 3 7.5 12 12l9-4.5L12 3Z"/><path d="m3 12 9 4.5 9-4.5"/><path d="m3 16.5 9 4.5 9-4.5"/></svg>`,
    library: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z"/><path d="M3 10h18"/></svg>`,
    globe: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.5 3.8 5.6 3.8 9S14.5 18.5 12 21c-2.5-2.5-3.8-5.6-3.8-9S9.5 5.5 12 3Z"/></svg>`,
    clock: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3.2 2"/></svg>`,
    refresh: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><path d="M20 12a8 8 0 1 1-2.34-5.66"/><path d="M20 4v5h-5"/></svg>`,
    inbox: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><path d="M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6Z"/><path d="M4 13h4l1.5 2h5L16 13h4"/></svg>`,
    detail: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true"><path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5Z"/><path d="M14 3v5h5"/><path d="M9 13h6M9 17h4"/></svg>`
  };

  // ── 状态 ──────────────────────────────────────────────
  const state = {
    dirPath: '',
    memories: [],          // memory_list 返回的当前可见域全部有效条目
    searchResults: null,   // memory_search 返回的相关结果（最多 20 条）
    searchLoading: false,
    searchError: null,
    scope: SCOPE.ALL,
    kind: 'all',
    query: '',
    expiringOnly: false,
    pinnedOnly: false,
    sort: 'updated',        // updated | created | title
    renderLimit: LIST_PAGE_SIZE,
    selectedId: null,
    editingId: null,
    editingCandidateId: null,
    formBaseRevision: null,
    formOriginalScope: null,
    keywordTags: [],
    pendingScopeConfirm: null,
    settings: { reference_enabled: true },
    autoExtract: { enabled: false, mode: 'rules' },
    candidates: [],
    consolidation: { background_enabled: true },
    suggestions: [],
    usageStats: {},
    _searchTimer: null,
    _searchSeq: 0,
    _destroyed: false
  };
  const reviewBusy = new Set();

  // ── IPC 封装 ───────────────────────────────────────────
  const invoke = (cmd, args) => {
    if (!window.__TAURI__ || !window.__TAURI__.core) {
      return Promise.reject(new Error('非 Tauri 环境，IPC 不可用'));
    }
    return window.__TAURI__.core.invoke(cmd, args || {});
  };

  const api = {
    list: (dirPath) => invoke('memory_list', { dirPath }),
    search: (dirPath, query) => invoke('memory_search', { dirPath, query, limit: SEARCH_LIMIT }),
    get: (dirPath, id) => invoke('memory_get', { dirPath, id }),
    create: (dirPath, input) => invoke('memory_create', { dirPath, input }),
    update: (dirPath, id, expectedRevision, input) =>
      invoke('memory_update', { dirPath, id, expectedRevision, input }),
    delete: (dirPath, id) => invoke('memory_delete', { dirPath, id }),
    settingsGet: () => invoke('memory_settings_get'),
    settingsSet: (enabled) => invoke('memory_settings_set', { referenceEnabled: enabled }),
    usageStats: (ids) => invoke('memory_usage_stats', { ids }),
    autoExtractGet: () => invoke('memory_auto_extract_settings_get'),
    autoExtractSet: (enabled, mode) => invoke('memory_auto_extract_settings_set', { enabled, mode }),
    candidatesList: (dirPath) => invoke('memory_candidates_list', { dirPath, status: 'pending', limit: 50 }),
    candidateApprove: (dirPath, id, input) => invoke('memory_candidate_approve', { dirPath, id, input: input || null }),
    candidateReject: (dirPath, id) => invoke('memory_candidate_reject', { dirPath, id }),
    consolidationSettingsGet: () => invoke('memory_consolidation_settings_get'),
    consolidationSettingsSet: (backgroundEnabled) => invoke('memory_consolidation_settings_set', { backgroundEnabled }),
    consolidationScan: (dirPath) => invoke('memory_consolidation_scan', { dirPath: dirPath || null }),
    suggestionsList: (dirPath) => invoke('memory_suggestions_list', { dirPath, status: 'pending', limit: 50 }),
    suggestionApply: (dirPath, id) => invoke('memory_suggestion_apply', { dirPath, id }),
    suggestionDismiss: (dirPath, id) => invoke('memory_suggestion_dismiss', { dirPath, id }),
  };

  // ── 工具函数 ──────────────────────────────────────────
  function esc(s) {
    return String(s == null ? '' : s)
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }

  function fmtDateTime(ts) {
    const d = new Date(ts);
    const p = n => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  const DAY = 24 * 60 * 60 * 1000;

  function fmtRelative(ts) {
    const diff = Date.now() - ts;
    if (diff < 60 * 1000) return '刚刚';
    if (diff < 60 * 60 * 1000) return `${Math.floor(diff / (60 * 1000))} 分钟前`;
    if (diff < 24 * 60 * 60 * 1000) return `${Math.floor(diff / (60 * 60 * 1000))} 小时前`;
    if (diff < 7 * DAY) return `${Math.floor(diff / DAY)} 天前`;
    return fmtDateTime(ts).slice(0, 10);
  }

  function isExpiringSoon(m) {
    return m.expires_at != null && m.expires_at > Date.now() && m.expires_at - Date.now() <= 30 * DAY;
  }

  function memoryScopeLabel(m) {
    return m.scope === 'global' ? '全局' : '本知识库';
  }
  function memoryScopePillClass(m) {
    return m.scope === 'global' ? 'green' : 'ok';
  }

  function sourceRefLabel(ref) {
    const raw = String(ref || '').trim();
    if (!raw) return '未记录';
    if (raw === 'ui:memory-center') return '记忆中心（手动）';
    if (raw.startsWith('agent:')) {
      return raw === 'agent:' ? 'Agent 工具' : `Agent 工具 · ${raw.slice(6)}`;
    }
    if (raw.startsWith('auto-extract:')) {
      const suffix = raw.slice(13);
      return suffix ? `自动抽取 · ${suffix}` : '自动抽取';
    }
    return raw;
  }

  // ── 派生数据计算 ──────────────────────────────────────
  function overview() {
    const all = state.memories;
    return {
      total: all.length,
      project: all.filter(m => m.scope === 'project').length,
      global: all.filter(m => m.scope === 'global').length,
      expiring: all.filter(isExpiringSoon).length
    };
  }

  function applyFilters(list) {
    return list.filter(m => {
      if (state.scope !== SCOPE.ALL && m.scope !== state.scope) return false;
      if (state.kind !== 'all' && m.kind !== state.kind) return false;
      if (state.expiringOnly && !isExpiringSoon(m)) return false;
      if (state.pinnedOnly && !m.pinned) return false;
      return true;
    });
  }

  function sortList(list) {
    const c = list.slice();
    if (state.sort === 'created') c.sort((a, b) => a.created_at - b.created_at);
    else if (state.sort === 'title') c.sort((a, b) => a.title.localeCompare(b.title, 'zh-Hans-CN'));
    else c.sort((a, b) => b.updated_at - a.updated_at);
    return c;
  }

  // ── 渲染 ──────────────────────────────────────────────
  function root() { return document.getElementById('memory-center-container'); }

  function renderOverview() {
    const o = overview();
    const el = root(); if (!el) return;
    const set = (id, val) => { const node = el.querySelector(`#${id}`); if (node) node.textContent = val; };
    set('mc-total', o.total);
    set('mc-project', o.project);
    set('mc-global', o.global);
    set('mc-expiring', o.expiring);
    set('mc-pending', state.candidates.length + state.suggestions.length);
    const on = state.settings.reference_enabled;
    set('mc-ref-text', on ? '已开启' : '已关闭');
    const refIcon = el.querySelector('#mc-ref-ic');
    if (refIcon) {
      refIcon.classList.toggle('mc-tone-green', on);
      refIcon.classList.toggle('mc-tone-amber', !on);
    }
    const refState = el.querySelector('#mc-ref-state');
    if (refState) {
      refState.textContent = on ? '已开启' : '已关闭';
      refState.classList.toggle('green', on);
      refState.classList.toggle('warn', !on);
    }
    set('mc-visible-project', o.project);
    set('mc-visible-global', o.global);
  }

  function cardHTML(m) {
    const kindLabel = KIND_LABEL[m.kind] || m.kind;
    const iconTone = m.kind === 'fact' ? 'green' : (m.kind === 'reference' ? 'orange' : 'blue');
    const scopePill = `<span class="pill ${memoryScopePillClass(m)} nodot">${memoryScopeLabel(m)}</span>`;
    const pinnedPill = m.pinned ? '<span class="pill warn nodot">常驻</span>' : '';
    const duePill = m.expires_at
      ? `<span class="pill ${isExpiringSoon(m) ? 'warn' : 'neutral'} nodot">${isExpiringSoon(m) ? '30 天内到期' : new Date(m.expires_at).toLocaleDateString() + ' 到期'}</span>`
      : '';
    const tags = (m.keywords || '').split(/\s+/).filter(Boolean).slice(0, 2)
      .map(k => `<span class="gs-tag">#${esc(k)}</span>`).join('');
    return `<article class="gs-card" style="border: 1px solid var(--color-border-light, #eee);" data-id="${esc(m.id)}" tabindex="0" role="button" title="${esc(m.title)}">
      <div class="gs-card-head">
        <div class="sync-metric-ic ${iconTone}" aria-hidden="true">${esc(kindLabel.charAt(0))}</div>
        <div class="gs-card-id">
          <div class="gs-card-name" style="margin-bottom: 0.5rem;">${esc(m.title)}</div>
          <div class="gs-card-owner">${esc(kindLabel)} · 第 ${m.revision} 版 · ${esc(fmtRelative(m.updated_at))}</div>
        </div>
      </div>
      <div class="gs-card-desc">${esc(m.body)}</div>
      <div class="gs-card-tags">${pinnedPill}${scopePill}${tags}</div>
      <div class="gs-card-meta">${duePill}</div>
      <div class="gs-card-foot">
        <button class="btn btn-sm no-shadow" data-action="detail" data-id="${esc(m.id)}">详情</button>
        <button class="btn btn-sm no-shadow" data-action="edit" data-id="${esc(m.id)}">编辑</button>
        <button class="btn btn-sm no-shadow" data-action="delete" data-id="${esc(m.id)}">删除</button>
      </div>
    </article>`;
  }

  function hasActiveFilters() {
    return state.scope !== SCOPE.ALL || state.kind !== 'all' || state.expiringOnly || state.pinnedOnly;
  }

  function setResultLine(html, badge) {
    const el = root(); if (!el) return;
    const line = el.querySelector('#mc-result-line');
    if (line) line.innerHTML = html;
    const countBadge = el.querySelector('#mc-count-badge');
    if (countBadge) countBadge.textContent = badge;
  }

  function renderList() {
    const el = root(); if (!el) return;
    const listEl = el.querySelector('#mc-list');
    const footEl = el.querySelector('#mc-list-foot');
    if (!listEl) return;

    const q = state.query.trim();
    const isSearch = !!q;

    if (isSearch && state.searchLoading) {
      listEl.innerHTML = `<div class="gs-state-box">⟳ 正在搜索…</div>`;
      if (footEl) footEl.innerHTML = '';
      setResultLine('正在搜索…', '搜索中…');
      return;
    }

    if (isSearch && state.searchError) {
      listEl.innerHTML = `<div class="gs-state-box gs-error">搜索失败：${esc(state.searchError)}
        <div class="gs-state-actions">
          <button class="btn btn-sm no-shadow" data-action="retry-search">重试</button>
          <button class="btn btn-sm no-shadow" data-action="clear-search">清除搜索</button>
        </div>
      </div>`;
      if (footEl) footEl.innerHTML = '';
      setResultLine('搜索失败', '搜索失败');
      return;
    }

    const all = state.memories;
    let base = all;
    let searchResultCount = 0;

    if (isSearch) {
      base = state.searchResults || [];
      searchResultCount = base.length;
    }

    const filtered = applyFilters(base);
    const sorted = isSearch ? filtered : sortList(filtered);
    const listed = sorted.slice(0, state.renderLimit);

    if (!listed.length) {
      if (isSearch && searchResultCount === 0) {
        listEl.innerHTML = `<div class="gs-state-box">
          <strong>没有找到相关记忆</strong><br>
          <span class="gs-empty-hint">没有与「${esc(q)}」相关的记忆。可以换个关键词，或新建一条。</span>
          <div class="gs-state-actions">
            <button class="btn btn-sm no-shadow" data-action="clear-search">清除搜索</button>
            <button class="btn btn-primary btn-sm" data-action="new">新建记忆</button>
          </div>
        </div>`;
      } else if (isSearch) {
        listEl.innerHTML = `<div class="gs-state-box">
          <strong>相关记忆都不符合当前筛选</strong><br>
          <span class="gs-empty-hint">最相关的 ${searchResultCount} 条结果中没有符合当前筛选的记忆（搜索最多展示 ${SEARCH_LIMIT} 条）。</span>
          <div class="gs-state-actions">
            <button class="btn btn-sm no-shadow" data-action="clear-filters">清除筛选</button>
            <button class="btn btn-sm no-shadow" data-action="clear-search">清除搜索</button>
          </div>
        </div>`;
      } else if (!all.length) {
        listEl.innerHTML = `<div class="gs-state-box">
          <strong>Agent 还没有记住任何事</strong><br>
          <span class="gs-empty-hint">当你在对话里说「记住…」，或亲手写下一条，之后的新会话就能用到它。</span>
          <div class="gs-state-actions">
            <button class="btn btn-primary" data-action="new">新建第一条记忆</button>
          </div>
        </div>`;
      } else {
        listEl.innerHTML = `<div class="gs-state-box">
          <strong>没有符合条件的记忆</strong><br>
          <span class="gs-empty-hint">当前筛选条件下没有内容。</span>
          <div class="gs-state-actions">
            <button class="btn btn-sm no-shadow" data-action="clear-filters">清除筛选</button>
          </div>
        </div>`;
      }
      if (footEl) footEl.innerHTML = '';
      updateResultLine(listed.length, searchResultCount, isSearch, filtered.length);
      return;
    }

    listEl.innerHTML = listed.map(cardHTML).join('');
    if (footEl) {
      footEl.innerHTML = !isSearch && listed.length < sorted.length
        ? `<button class="btn btn-sm no-shadow" data-action="load-more">加载更多（剩余 ${sorted.length - listed.length} 条）</button>`
        : '';
    }

    if (!state.selectedId || !listed.find(m => m.id === state.selectedId)) {
      state.selectedId = listed[0].id;
    }
    updateResultLine(listed.length, searchResultCount, isSearch, filtered.length);
  }

  function updateResultLine(listedCount, searchResultCount, isSearch, filteredTotal) {
    if (isSearch) {
      if (hasActiveFilters()) {
        setResultLine(
          `当前筛选下 <strong>${listedCount}</strong> 条 · 来自最相关 ${searchResultCount} 条（最多展示 ${SEARCH_LIMIT} 条）`,
          `当前 ${listedCount} / 相关 ${searchResultCount}`
        );
      } else {
        setResultLine(
          `最相关 <strong>${searchResultCount}</strong> 条（最多展示 ${SEARCH_LIMIT} 条）`,
          `${searchResultCount} 条相关`
        );
      }
    } else {
      const total = filteredTotal == null ? state.memories.length : filteredTotal;
      setResultLine(`共 <strong>${total}</strong> 条记忆`, `${listedCount} 条记忆`);
    }
  }

  function renderDetail() {
    const el = root(); if (!el) return;
    const body = el.querySelector('#mc-detail-body');
    if (!body) return;
    const m = state.memories.find(x => x.id === state.selectedId);
    if (!m) {
      body.innerHTML = `<div class="gs-state-box">
        <strong>选择一条记忆查看详情</strong><br>
        <span class="gs-empty-hint">从左侧列表点击任意条目。</span>
      </div>`;
      return;
    }
    const scopeLabel = m.scope === 'global' ? '全局记忆' : `${state.dirPathLabel || '当前知识库'} 项目记忆`;
    const expiry = m.expires_at ? `${new Date(m.expires_at).toLocaleDateString()} 到期` : '长期有效';
    const sourceRaw = String(m.source_ref || '').trim();
    const sourceLabel = sourceRefLabel(sourceRaw);
    const usage = state.usageStats[m.id] || { use_count: 0, last_used: null };
    const usageLabel = usage.use_count > 0
      ? `${usage.use_count} 次${usage.last_used ? ` · 最近 ${fmtRelative(usage.last_used)}` : ''}`
      : '尚未被自动参考';
    const tags = (m.keywords || '').split(/\s+/).filter(Boolean)
      .map(k => `<span class="gs-tag">#${esc(k)}</span>`).join('')
      || '<span class="gs-empty-hint">暂无关键词</span>';
    body.innerHTML = `
      <div class="gs-card-tags">
        <span class="pill neutral nodot">${esc(KIND_LABEL[m.kind] || m.kind)}</span>
        <span class="pill ${memoryScopePillClass(m)} nodot">${esc(scopeLabel)}</span>
        <span class="pill neutral nodot">第 ${m.revision} 版</span>
        ${m.pinned ? '<span class="pill warn nodot">常驻</span>' : ''}
      </div>
      <div class="gs-d-section">
        <div class="gs-d-title">${esc(m.title)}</div>
        <div class="gs-readme-box">${esc(m.body)}</div>
      </div>
      <div class="gs-d-section">
        <div class="gs-d-title">关键词</div>
        <div class="gs-card-tags">${tags}</div>
      </div>
      <div class="gs-d-section">
        <div class="gs-d-title">记忆属性</div>
        <div class="gs-meta-grid">
          <div class="gs-meta-kv"><span class="gs-meta-k">作用范围</span><span class="gs-meta-v">${m.scope === 'global' ? '所有知识库可参考' : '仅当前知识库可参考'}</span></div>
          <div class="gs-meta-kv"><span class="gs-meta-k">有效期</span><span class="gs-meta-v">${esc(expiry)}</span></div>
          <div class="gs-meta-kv"><span class="gs-meta-k">创建时间</span><span class="gs-meta-v">${esc(fmtDateTime(m.created_at))}</span></div>
          <div class="gs-meta-kv"><span class="gs-meta-k">最后修改</span><span class="gs-meta-v">${esc(fmtRelative(m.updated_at))}</span></div>
          <div class="gs-meta-kv" style="grid-column: 1 / -1;"><span class="gs-meta-k">来源</span><span class="gs-meta-v" title="${esc(sourceRaw || '未记录')}">${esc(sourceLabel)}</span></div>
          <div class="gs-meta-kv" style="grid-column: 1 / -1;"><span class="gs-meta-k">使用情况</span><span class="gs-meta-v">${esc(usageLabel)}</span></div>
        </div>
      </div>
      <div class="gs-state-actions" style="justify-content: end;">
        <button class="btn btn-warning btn-sm" data-action="pin" data-id="${esc(m.id)}">${m.pinned ? '取消钉住' : '钉住'}</button>
        <button class="btn btn-primary btn-sm" data-action="edit" data-id="${esc(m.id)}">编辑记忆</button>
        <button class="btn btn-danger btn-sm" data-action="delete" data-id="${esc(m.id)}">忘掉</button>
      </div>`;
  }

  function openDetailDrawer() {
    const el = root(); if (!el) return;
    renderDetail();
    const overlay = el.querySelector('#mc-detail-overlay');
    const drawer = el.querySelector('#mc-detail-drawer');
    if (overlay) overlay.classList.add('gs-show');
    if (drawer) drawer.classList.add('gs-open');
  }

  function closeDetailDrawer() {
    const el = root(); if (!el) return;
    const overlay = el.querySelector('#mc-detail-overlay');
    const drawer = el.querySelector('#mc-detail-drawer');
    if (overlay) overlay.classList.remove('gs-show');
    if (drawer) drawer.classList.remove('gs-open');
  }

  function openMemoryDetail(memoryId) {
    const m = state.memories.find(x => x.id === memoryId);
    if (!m) { toast('这条记忆已经不存在了', true); return; }
    state.selectedId = memoryId;
    renderList();
    openDetailDrawer();
  }

  // 从工具卡/整理建议跳转时，清空筛选与搜索并确保目标在分页范围内。
  function focusMemoryInList(memoryId) {
    const m = state.memories.find(x => x.id === memoryId);
    if (!m) { toast('记忆已删除，或不在当前知识库可见域', true); return false; }
    if (state._searchTimer) clearTimeout(state._searchTimer);
    state._searchTimer = null;
    state._searchSeq++;
    state.scope = SCOPE.ALL;
    state.kind = 'all';
    state.expiringOnly = false;
    state.pinnedOnly = false;
    state.query = '';
    state.searchResults = null;
    state.searchLoading = false;
    state.searchError = null;
    const el = root();
    if (el) {
      const input = el.querySelector('#mc-search');
      if (input) input.value = '';
      const clear = el.querySelector('#mc-search-clear');
      if (clear) clear.style.display = 'none';
    }
    const sorted = sortList(applyFilters(state.memories));
    const idx = sorted.findIndex(x => x.id === memoryId);
    if (idx < 0) { toast('记忆已删除，或不在当前知识库可见域', true); return false; }
    state.renderLimit = Math.max(state.renderLimit, idx + 1);
    state.selectedId = memoryId;
    renderAll();
    openDetailDrawer();
    return true;
  }

  function renderScopeBar() {
    const el = root(); if (!el) return;
    const o = overview();
    const set = (id, count) => {
      const node = el.querySelector(`#${id}`);
      if (node) node.textContent = String(count);
    };
    set('mc-scope-all', o.total);
    set('mc-scope-project', o.project);
    set('mc-scope-global', o.global);
    el.querySelectorAll('.gs-cat-chip[data-scope]').forEach(b => {
      b.classList.toggle('on', b.dataset.scope === state.scope);
    });
    const chip = el.querySelector('#mc-expiring-chip');
    if (chip) {
      chip.classList.toggle('btn-primary', state.expiringOnly);
      chip.setAttribute('aria-pressed', String(state.expiringOnly));
    }
    const pinnedChip = el.querySelector('#mc-pinned-chip');
    if (pinnedChip) {
      pinnedChip.classList.toggle('btn-primary', state.pinnedOnly);
      pinnedChip.setAttribute('aria-pressed', String(state.pinnedOnly));
    }
    const sort = el.querySelector('#mc-sort');
    const isSearch = !!state.query.trim();
    if (sort) {
      sort.disabled = isSearch;
      sort.value = isSearch ? 'relevance' : state.sort;
    }
  }

  function referenceHelpText(on) {
    const stateLine = on
      ? '已开启；Agent 与 Chat 自动参考最多 3 条，另有常驻记忆的小预算；边栏小助手仍受原有按次选项控制。'
      : '已关闭自动参考；记忆仍可手动管理，remember / forget / search_memory 工具保持可用。';
    return stateLine + '\n关闭后只停止自动注入。Agent 仍可通过 remember / forget / search_memory / update_memory 工具读写记忆，手动新建和编辑不受影响。';
  }

  function destroyHelpTips() {
    const list = Array.isArray(helpTips) ? helpTips : (helpTips ? [helpTips] : []);
    list.forEach(t => { try { if (t && t.destroy) t.destroy(); } catch (e) { /* ignore */ } });
    helpTips = [];
  }

  function initHelpTips(el) {
    destroyHelpTips();
    if (!el || typeof window.tippy !== 'function') return;
    const nodes = el.querySelectorAll('.setting-help');
    if (!nodes.length) return;
    const instances = window.tippy(nodes, {
      theme: 'custom',
      content: (ref) => ref.getAttribute('data-tippy-content') || '',
      appendTo: () => document.body,
    });
    helpTips = Array.isArray(instances) ? instances : [instances];
  }

  function renderSwitch() {
    const el = root(); if (!el) return;
    const sw = el.querySelector('#mc-memory-switch');
    if (!sw) return;
    const on = state.settings.reference_enabled;
    sw.checked = on;
    sw.setAttribute('aria-checked', String(on));
    const help = el.querySelector('#mc-ref-help');
    if (help) {
      const helpText = referenceHelpText(on);
      help.setAttribute('data-tippy-content', helpText);
      if (help._tippy && typeof help._tippy.setContent === 'function') help._tippy.setContent(helpText);
    }
  }

  function renderAll() {
    if (state._destroyed) return;
    renderOverview();
    renderList();
    renderDetail();
    renderScopeBar();
    renderSwitch();
    renderAutoExtractSettings();
    renderConsolidationSettings();
  }

  // ── 搜索 ──────────────────────────────────────────────
  async function runSearch(query) {
    const q = (query || '').trim();
    if (!q) return;
    const seq = ++state._searchSeq;
    state.searchLoading = true;
    state.searchError = null;
    state.searchResults = null;
    renderAll();

    try {
      const items = await api.search(state.dirPath, q);
      if (state._destroyed || seq !== state._searchSeq) return;
      state.searchResults = items || [];
    } catch (err) {
      if (state._destroyed || seq !== state._searchSeq) return;
      console.error('[memory-center] 搜索失败:', err);
      state.searchError = err && err.message ? err.message : String(err);
    } finally {
      if (!state._destroyed && seq === state._searchSeq) {
        state.searchLoading = false;
        renderAll();
      }
    }
  }

  // ── 弹层：新建/编辑表单 ───────────────────────────────
  function openEditor(id, trigger) {
    const m = id ? state.memories.find(x => x.id === id) : null;
    if (id && !m) { toast('这条记忆已经不存在了', true); return; }
    state.editingCandidateId = null;
    state.editingId = m ? m.id : null;
    state.formBaseRevision = m ? m.revision : null;
    const noDir = !state.dirPath;
    const originalScope = m
      ? (noDir && m.scope === 'project' ? 'global' : m.scope)
      : null;
    state.formOriginalScope = originalScope;
    state.pendingScopeConfirm = null;

    const el = root(); if (!el) return;
    el.querySelector('#mc-editor-title').textContent = m ? '编辑记忆' : '新建记忆';
    el.querySelector('#f-title').value = m ? m.title : '';
    el.querySelector('#f-body').value = m ? m.body : '';
    el.querySelector('#f-keywords').value = '';
    state.keywordTags = splitKeywords(m ? m.keywords : '');
    renderKeywordTags();
    const kind = m && KIND_LABEL[m.kind] ? m.kind : 'preference';
    el.querySelectorAll('input[name="f-kind"]').forEach(i => { i.checked = i.value === kind; });
    const scope = noDir ? 'global' : (m && (m.scope === 'global' || m.scope === 'project') ? m.scope : 'project');
    el.querySelectorAll('input[name="f-scope"]').forEach(i => {
      i.disabled = noDir && i.value === 'project';
      i.checked = i.value === scope;
    });
    el.querySelector('#f-expiry').value = m && m.expires_at ? 'custom' : 'never';
    el.querySelector('#f-date-field').style.display = m && m.expires_at ? 'block' : 'none';
    el.querySelector('#f-date').value = m && m.expires_at ? new Date(m.expires_at).toISOString().slice(0, 10) : '';
    el.querySelector('#f-pinned').checked = !!(m && m.pinned);
    el.querySelector('#mc-save-btn').textContent = m ? '保存修改' : '保存记忆';
    el.querySelector('#mc-save-btn').disabled = false;
    clearAllFieldErrors();
    const conflictBox = el.querySelector('#mc-conflict-alert');
    conflictBox.style.display = 'none';
    conflictBox.innerHTML = '';
    const scopeBox = el.querySelector('#mc-scope-confirm');
    scopeBox.style.display = 'none';
    scopeBox.innerHTML = '';
    const similarBox = el.querySelector('#mc-similar-hint');
    similarBox.style.display = 'none';
    similarBox.innerHTML = '';
    updateTitleBodyCounts();
    updateScopeImpact();
    updateSimilarHint();
    el.querySelector('#mc-editor-overlay').classList.add('todo-active');
    setTimeout(() => { const t = el.querySelector('#f-title'); if (t) t.focus(); }, 30);
  }

  function closeEditor() {
    const el = root();
    if (!el) return;
    const overlay = el.querySelector('#mc-editor-overlay');
    if (overlay) overlay.classList.remove('todo-active');
    state.editingId = null;
    state.editingCandidateId = null;
    state.formBaseRevision = null;
    state.formOriginalScope = null;
    state.keywordTags = [];
    state.pendingScopeConfirm = null;
  }

  function updateTitleBodyCounts() {
    const el = root(); if (!el) return;
    const titleCount = el.querySelector('#title-count');
    const bodyCount = el.querySelector('#body-count');
    if (titleCount) titleCount.textContent = `${Array.from(el.querySelector('#f-title').value).length} / 60`;
    if (bodyCount) bodyCount.textContent = `${Array.from(el.querySelector('#f-body').value).length} / 2000`;
  }

  function selectedFormScope() {
    const el = root();
    if (!el) return 'project';
    const checked = el.querySelector('input[name="f-scope"]:checked');
    return checked ? checked.value : 'project';
  }

  function scopeChangeInfo(scope) {
    const isEdit = !!(state.editingId || state.editingCandidateId);
    if (!isEdit) {
      if (scope !== 'global') return null;
      return { title: '创建为全局记忆？', desc: '这条记忆将对所有知识库生效。再次点击「确认创建全局记忆」后才会保存。', button: '确认创建全局记忆' };
    }
    const from = state.formOriginalScope;
    if (!from || from === scope) return null;
    if (scope === 'global') {
      return {
        title: '改为全局记忆？',
        desc: `当前作用域是「${state.dirPathLabel || '当前知识库'}」。确认后，所有知识库的对话都可能参考这条记忆。再次点击「确认改为全局」后才会保存。`,
        button: '确认改为全局'
      };
    }
    return {
      title: '移回本知识库？',
      desc: `当前作用域是「全局」。确认后，只有在「${state.dirPathLabel || '当前知识库'}」中的对话会参考这条记忆，其他知识库不再生效。再次点击「确认移回本知识库」后才会保存。`,
      button: '确认移回本知识库'
    };
  }

  function updateScopeImpact() {
    const info = scopeChangeInfo(selectedFormScope());
    const el = root(); if (!el) return;
    const box = el.querySelector('#mc-scope-confirm');
    if (!info || state.pendingScopeConfirm) {
      if (!state.pendingScopeConfirm) { box.style.display = 'none'; box.innerHTML = ''; }
      return;
    }
    box.innerHTML = `<strong>${esc(info.title)}</strong>　${esc(info.desc)}`;
    box.style.display = 'block';
    el.querySelector('#mc-save-btn').textContent = info.button;
  }

  function resetScopeConfirmAfterChange() {
    state.pendingScopeConfirm = null;
    const el = root(); if (!el) return;
    const box = el.querySelector('#mc-scope-confirm');
    box.style.display = 'none';
    box.innerHTML = '';
    el.querySelector('#mc-save-btn').textContent = state.editingCandidateId
      ? '采纳并保存'
      : (state.editingId ? '保存修改' : '保存记忆');
  }

  function splitKeywords(value) {
    return String(value || '').split(/[\s,，、;；]+/).map(s => s.trim()).filter(Boolean);
  }

  function renderKeywordTags() {
    const el = root(); if (!el) return;
    const box = el.querySelector('#f-keyword-tags'); if (!box) return;
    const tags = Array.isArray(state.keywordTags) ? state.keywordTags : [];
    box.innerHTML = tags.map((keyword, index) =>
      `<span class="setting-tag">${esc(keyword)}<button type="button" class="setting-tag-remove" data-action="remove-keyword" data-index="${index}" title="移除">✕</button></span>`
    ).join('');
  }

  function addKeywordsFromInput() {
    const el = root(); if (!el) return;
    const input = el.querySelector('#f-keywords'); if (!input) return;
    const parts = splitKeywords(input.value);
    if (!parts.length) { input.focus(); return; }
    const existing = Array.isArray(state.keywordTags) ? state.keywordTags.slice() : [];
    const next = existing.slice();
    parts.forEach(part => {
      if (!next.some(k => k.toLowerCase() === part.toLowerCase())) next.push(part);
    });
    if (next.length === existing.length) {
      showFieldError('keywords', '关键词已存在');
      input.focus();
      return;
    }
    if (next.length > 8) { showFieldError('keywords', '关键词最多 8 个'); input.focus(); return; }
    if (Array.from(next.join('')).length > 80) { showFieldError('keywords', '关键词合计不超过 80 个字'); input.focus(); return; }
    state.keywordTags = next;
    input.value = '';
    clearFieldError('keywords');
    renderKeywordTags();
    updateSimilarHint();
    resetScopeConfirmAfterChange();
    input.focus();
  }

  function removeKeyword(index) {
    const tags = Array.isArray(state.keywordTags) ? state.keywordTags : [];
    const i = Number(index);
    if (!Number.isInteger(i) || i < 0 || i >= tags.length) return;
    state.keywordTags = tags.filter((_, idx) => idx !== i);
    clearFieldError('keywords');
    renderKeywordTags();
    updateSimilarHint();
    resetScopeConfirmAfterChange();
  }

  function normalizeBigrams(value) {
    const chars = Array.from(String(value || '').toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff]/g, ''));
    const set = new Set();
    if (chars.length === 1) set.add(chars[0]);
    for (let i = 0; i < chars.length - 1; i++) set.add(chars[i] + chars[i + 1]);
    return set;
  }
  function jaccard(a, b) {
    if (!a.size && !b.size) return 0;
    let c = 0; a.forEach(x => { if (b.has(x)) c++; });
    return c / (a.size + b.size - c);
  }

  function updateSimilarHint() {
    const el = root(); if (!el) return;
    const t = el.querySelector('#f-title').value;
    const b = el.querySelector('#f-body').value;
    const kw = Array.isArray(state.keywordTags) ? state.keywordTags.slice() : [];
    const bg = normalizeBigrams(t + b);
    const box = el.querySelector('#mc-similar-hint');
    if (!t && b.length < 8) { box.style.display = 'none'; box.innerHTML = ''; return; }
    const candidates = state.memories
      .filter(m => m.id !== state.editingId)
      .map(m => {
        const titleNorm = t.toLowerCase();
        const mTitleNorm = m.title.toLowerCase();
        const titleMatch = !!titleNorm && !!mTitleNorm && (
          titleNorm === mTitleNorm ||
          (Math.min(titleNorm.length, mTitleNorm.length) >= 4 && (titleNorm.includes(mTitleNorm) || mTitleNorm.includes(titleNorm)))
        );
        const sharedKw = kw.filter(k => (m.keywords || '').includes(k)).length;
        const score = jaccard(bg, normalizeBigrams(m.title + m.body));
        let reason = '';
        if (titleMatch) reason = '标题相近';
        else if (sharedKw >= 2) reason = '关键词重合';
        else if (score >= 0.18) reason = '内容相近';
        return { m, reason, sc: (titleMatch ? 2 : 0) + sharedKw * 0.3 + score };
      })
      .filter(x => x.reason)
      .sort((a, b) => b.sc - a.sc)
      .slice(0, 2);
    if (!candidates.length) { box.style.display = 'none'; box.innerHTML = ''; return; }
    box.innerHTML = `<strong>可能相似的记忆</strong>（系统不会自动合并，请核对后再保存）
      <div class="gs-hint" style="padding: 10px 10px 0;">${candidates.map(({ m, reason }) => `· ${esc(m.title)}（第 ${m.revision} 版，${esc(reason)}）`).join('<br>')}</div>`;
    box.style.display = 'block';
  }

  function errorNode(key) {
    const el = root();
    return el ? el.querySelector(`[data-error="${key}"]`) : null;
  }
  function inputNode(key) {
    const el = root();
    if (!el) return null;
    const inputMap = { title: '#f-title', body: '#f-body', keywords: '#f-keywords', expiry: '#f-expiry' };
    return el.querySelector(inputMap[key]);
  }
  function showFieldError(key, msg) {
    const e = errorNode(key);
    if (e) { e.textContent = msg; e.style.display = 'block'; }
    const input = inputNode(key);
    if (input) input.setAttribute('aria-invalid', 'true');
  }
  function clearFieldError(key) {
    const e = errorNode(key);
    if (e) { e.style.display = 'none'; e.textContent = ''; }
    const input = inputNode(key);
    if (input) input.removeAttribute('aria-invalid');
  }
  function clearAllFieldErrors() {
    ['title', 'body', 'keywords', 'expiry'].forEach(clearFieldError);
  }

  function showConflict(latest) {
    const el = root(); if (!el) return;
    const box = el.querySelector('#mc-conflict-alert');
    const save = el.querySelector('#mc-save-btn');
    if (!latest) {
      box.innerHTML = `<strong>这条记忆已被删除。</strong>　你的修改没有保存。`;
      save.textContent = '保存修改';
    } else {
      box.innerHTML = `<strong>这条记忆刚刚被更新了。</strong>　当前已是第 ${latest.revision} 版，你的修改没有保存。请重新加载最新内容后再编辑。`;
      save.textContent = '请重新加载';
    }
    save.disabled = true;
    box.style.display = 'block';
    state.pendingScopeConfirm = null;
  }

  async function handleSubmit(e, confirmSensitive = false) {
    if (e) e.preventDefault();
    const el = root(); if (!el) return;
    clearAllFieldErrors();
    const title = el.querySelector('#f-title').value.trim();
    const body = el.querySelector('#f-body').value.trim();
    const kwList = Array.isArray(state.keywordTags) ? state.keywordTags.slice() : [];
    const keywords = kwList.join(' ');
    const kindInput = el.querySelector('input[name="f-kind"]:checked');
    const kind = kindInput ? kindInput.value : 'preference';
    let expiresAt = null;
    let errors = [];

    if (!title) { showFieldError('title', '请填写标题'); errors.push('title'); }
    else if (Array.from(title).length > 60) { showFieldError('title', '标题最多 60 个字'); errors.push('title'); }
    if (!body) { showFieldError('body', '请填写内容'); errors.push('body'); }
    else if (Array.from(body).length > 2000) { showFieldError('body', '内容最多 2000 个字'); errors.push('body'); }
    if (kwList.length > 8) { showFieldError('keywords', '关键词最多 8 个'); errors.push('keywords'); }
    else if (Array.from(kwList.join('')).length > 80) { showFieldError('keywords', '关键词合计不超过 80 个字'); errors.push('keywords'); }

    const expirySel = el.querySelector('#f-expiry').value;
    if (expirySel === 'custom') {
      const v = el.querySelector('#f-date').value;
      if (!v) { showFieldError('expiry', '请选择到期日期'); errors.push('expiry'); }
      else {
        const parsed = new Date(v + 'T23:59:59').getTime();
        if (!Number.isFinite(parsed) || parsed <= Date.now()) { showFieldError('expiry', '到期日期必须在未来'); errors.push('expiry'); }
        else expiresAt = parsed;
      }
    } else if (expirySel !== 'never') {
      expiresAt = Date.now() + Number(expirySel) * DAY;
    }
    if (errors.length) return;

    const scope = selectedFormScope();
    const pinnedInput = el.querySelector('#f-pinned');
    const pinned = !!(pinnedInput && pinnedInput.checked);
    const input = { title, body, keywords, kind, scope, expiresAt, pinned, confirmSensitive };

    const info = scopeChangeInfo(scope);
    if (info && state.pendingScopeConfirm !== scope) {
      state.pendingScopeConfirm = scope;
      const box = el.querySelector('#mc-scope-confirm');
      box.innerHTML = `<strong>${esc(info.title)}</strong>　${esc(info.desc)}`;
      box.style.display = 'block';
      el.querySelector('#mc-save-btn').textContent = info.button;
      return;
    }

    const save = el.querySelector('#mc-save-btn');
    save.disabled = true;
    save.textContent = '保存中…';

    try {
      if (state.editingCandidateId) {
        const result = await api.candidateApprove(state.dirPath, state.editingCandidateId, input);
        if (result && result.id) state.selectedId = result.id;
        closeEditor();
        await Promise.all([refreshList(), refreshCandidates()]);
        toast('已采纳为记忆');
      } else if (state.editingId) {
        const editingId = state.editingId;
        const from = state.formOriginalScope;
        const result = await api.update(state.dirPath, editingId, state.formBaseRevision, input);
        if (result === null) {
          const latest = await api.get(state.dirPath, editingId);
          showConflict(latest);
          return;
        }
        state.selectedId = editingId;
        closeEditor();
        await refreshList();
        toast(scope !== from ? (scope === 'global' ? '已改为全局记忆' : '已移回本知识库') : '记忆已更新');
      } else {
        const created = await api.create(state.dirPath, input);
        if (created && created.id) state.selectedId = created.id;
        closeEditor();
        await refreshList();
        toast(scope === 'global' ? '已记住为全局记忆' : '已记住这条记忆');
      }
    } catch (err) {
      console.error('[memory-center] 保存失败:', err);
      const msg = err && err.message ? err.message : String(err);
      const prefix = 'SENSITIVE_CONFIRM_REQUIRED:';
      if (!confirmSensitive && msg.startsWith(prefix)) {
        const reasons = msg.slice(prefix.length);
        const allow = await showConfirmModalAsync(
          '确认保存敏感记忆',
          `检测到可能敏感的内容：${reasons || '个人敏感信息'}\n` +
          '保存后会写入本机长期记忆，并可能被后续对话自动参考。确认仍要保存吗？'
        );
        if (allow) {
          save.disabled = false;
          await handleSubmit(e, true);
          return;
        }
        save.disabled = false;
        save.textContent = state.editingId ? '保存修改' : '保存记忆';
        return;
      }
      toast('保存失败：' + msg, true);
      save.disabled = false;
    }
  }

  // ── 删除确认 ──────────────────────────────────────────
  let pendingDeleteId = null;
  let helpTips = [];
  function openDelete(id) {
    const m = state.memories.find(x => x.id === id);
    if (!m) { toast('这条记忆已经不存在了', true); return; }
    pendingDeleteId = id;
    const el = root(); if (!el) return;
    const name = el.querySelector('#mc-delete-name');
    if (name) name.textContent = m.title;
    const overlay = el.querySelector('#mc-confirm-overlay');
    if (overlay) overlay.classList.add('todo-active');
  }
  async function doDelete() {
    const id = pendingDeleteId;
    const el = root();
    if (el) {
      const overlay = el.querySelector('#mc-confirm-overlay');
      if (overlay) overlay.classList.remove('todo-active');
    }
    pendingDeleteId = null;
    if (!id) return;
    try {
      await api.delete(state.dirPath, id);
      if (state.selectedId === id) state.selectedId = null;
      closeDetailDrawer();
      await refreshList();
      toast('已忘掉这条记忆');
    } catch (err) {
      console.error('[memory-center] 删除失败:', err);
      toast('删除失败', true);
    }
  }

  // ── 数据加载 ─────────────────────────────────────────
  async function refreshList() {
    try {
      const items = await api.list(state.dirPath);
      state.memories = items || [];
      if (!state.selectedId && state.memories.length) state.selectedId = state.memories[0].id;
      if (state.query.trim()) {
        await runSearch(state.query);
      } else {
        state.searchResults = null;
        state.searchLoading = false;
        state.searchError = null;
        renderAll();
      }
      await refreshUsageStats();
    } catch (err) {
      console.error('[memory-center] 加载列表失败:', err);
      const el = root();
      const listEl = el && el.querySelector('#mc-list');
      if (listEl) {
        listEl.innerHTML = `<div class="gs-state-box gs-error">加载失败：${esc(err && err.message ? err.message : String(err))}
          <div class="gs-state-actions"><button class="btn btn-sm no-shadow" id="mc-retry-btn">重试</button></div>
        </div>`;
        const footEl = el.querySelector('#mc-list-foot');
        if (footEl) footEl.innerHTML = '';
        const retry = el.querySelector('#mc-retry-btn');
        if (retry) retry.addEventListener('click', refreshList);
      }
    }
  }

  async function refreshSettings() {
    try {
      const s = await api.settingsGet();
      state.settings = Object.assign({ reference_enabled: true }, s);
    } catch (err) {
      console.warn('[memory-center] 读取设置失败，使用默认值:', err);
    }
    if (!state._destroyed) {
      renderOverview();
      renderSwitch();
    }
  }

  async function refreshAutoExtractSettings() {
    try {
      const s = await api.autoExtractGet();
      state.autoExtract = {
        enabled: !!(s && s.enabled),
        mode: s && s.mode === 'llm' ? 'llm' : 'rules',
      };
    } catch (err) {
      console.warn('[memory-center] 读取自动抽取设置失败:', err);
      state.autoExtract = { enabled: false, mode: 'rules' };
    }
    if (!state._destroyed) renderAutoExtractSettings();
  }

  function renderAutoExtractSettings() {
    const el = root(); if (!el) return;
    const sw = el.querySelector('#mc-auto-extract-switch');
    if (sw) {
      sw.checked = state.autoExtract.enabled;
      sw.setAttribute('aria-checked', String(state.autoExtract.enabled));
    }
    const mode = el.querySelector('#mc-auto-extract-mode');
    if (mode) mode.value = state.autoExtract.mode;
  }

  async function saveAutoExtractSettings(enabled, mode) {
    try {
      await api.autoExtractSet(enabled, mode);
      state.autoExtract = { enabled, mode };
      toast(enabled
        ? `自动抽取已开启（${mode === 'llm' ? '当前 LLM' : '本地规则'}），候选会进入待审阅`
        : '自动抽取已关闭');
    } catch (err) {
      console.error('[memory-center] 保存自动抽取设置失败:', err);
      toast('保存自动抽取设置失败：' + (err && err.message ? err.message : String(err)), true);
    }
    renderAutoExtractSettings();
  }

  async function refreshConsolidationSettings() {
    try {
      const s = await api.consolidationSettingsGet();
      state.consolidation = { background_enabled: !!(s && s.background_enabled) };
    } catch (err) {
      console.warn('[memory-center] 读取后台整理设置失败:', err);
      state.consolidation = { background_enabled: true };
    }
    if (!state._destroyed) renderConsolidationSettings();
  }

  function renderConsolidationSettings() {
    const el = root(); if (!el) return;
    const sw = el.querySelector('#mc-consolidation-bg-switch');
    if (sw) {
      sw.checked = state.consolidation.background_enabled;
      sw.setAttribute('aria-checked', String(state.consolidation.background_enabled));
    }
  }

  async function saveConsolidationSettings(enabled) {
    try {
      await api.consolidationSettingsSet(enabled);
      state.consolidation.background_enabled = enabled;
      toast(enabled ? '已开启后台整理扫描（只生成建议）' : '已关闭后台整理扫描');
    } catch (err) {
      console.error('[memory-center] 保存后台整理设置失败:', err);
      toast('保存后台整理设置失败：' + (err && err.message ? err.message : String(err)), true);
    }
    renderConsolidationSettings();
  }

  async function scanConsolidationNow() {
    try {
      const added = await api.consolidationScan(state.dirPath);
      await refreshSuggestions();
      toast(added > 0 ? `整理扫描完成，新增 ${added} 条建议` : '整理扫描完成，没有新建议');
    } catch (err) {
      console.error('[memory-center] 整理扫描失败:', err);
      toast('整理扫描失败：' + (err && err.message ? err.message : String(err)), true);
    }
  }

  async function refreshCandidates() {
    try {
      const items = await api.candidatesList(state.dirPath);
      state.candidates = items || [];
    } catch (err) {
      console.warn('[memory-center] 读取候选记忆失败:', err);
      state.candidates = [];
    }
    if (!state._destroyed) {
      renderReviewBadge();
      renderReviewBody();
    }
  }

  async function refreshSuggestions() {
    try {
      const items = await api.suggestionsList(state.dirPath);
      state.suggestions = items || [];
    } catch (err) {
      console.warn('[memory-center] 读取整理建议失败:', err);
      state.suggestions = [];
    }
    if (!state._destroyed) {
      renderReviewBadge();
      renderReviewBody();
    }
  }

  function renderReviewBadge() {
    const el = root(); if (!el) return;
    const pending = String(state.candidates.length + state.suggestions.length);
    const badge = el.querySelector('#mc-review-count');
    if (badge) badge.textContent = pending;
    const pendingMetric = el.querySelector('#mc-pending');
    if (pendingMetric) pendingMetric.textContent = pending;
  }

  function candidateFormInput(c, confirmSensitive = false) {
    return {
      title: c.title,
      body: c.body,
      keywords: c.keywords || '',
      kind: c.kind,
      scope: (!state.dirPath && c.scope === 'project') ? 'global' : c.scope,
      expiresAt: null,
      pinned: false,
      confirmSensitive,
    };
  }

  function renderReviewBody() {
    const el = root(); if (!el) return;
    const body = el.querySelector('#mc-review-body');
    if (!body) return;
    const candidateHTML = state.candidates.length ? state.candidates.map(c => {
      const effectiveScope = (!state.dirPath && c.scope === 'project') ? 'global' : c.scope;
      const scopePill = `<span class="pill ${effectiveScope === 'global' ? 'green' : 'ok'} nodot">${effectiveScope === 'global' ? '全局' : '本知识库'}</span>`;
      const engine = c.engine === 'llm' ? 'LLM' : '本地规则';
      return `<article class="gs-card" style="border: 1px solid var(--color-border-light, #eee);" data-candidate-id="${esc(c.id)}">
        <div class="gs-card-head">
          <div class="sync-metric-ic blue" aria-hidden="true">待</div>
          <div class="gs-card-id">
            <div class="gs-card-name" style="margin-bottom: 0.35rem;">${esc(c.title)}</div>
            <div class="gs-card-owner">${esc(KIND_LABEL[c.kind] || c.kind)} · ${scopePill} · ${esc(engine)}</div>
          </div>
        </div>
        <div class="gs-card-desc">${esc(c.body)}</div>
        <div class="gs-card-tags">${c.reason ? `<span class="pill neutral nodot">${esc(c.reason)}</span>` : ''}</div>
        <div class="gs-card-foot">
          <button class="btn btn-primary btn-sm" data-action="candidate-approve" data-id="${esc(c.id)}">采纳</button>
          <button class="btn btn-sm no-shadow" data-action="candidate-edit" data-id="${esc(c.id)}">编辑</button>
          <button class="btn btn-sm no-shadow" data-action="candidate-reject" data-id="${esc(c.id)}">忽略</button>
        </div>
      </article>`;
    }).join('') : '<div class="gs-empty-hint" style="padding: 4px 2px 10px;">没有待审阅的自动抽取候选。开启自动抽取后，对话里识别到的候选会出现在这里。</div>';

    const kindLabel = { duplicate: '重复记忆', conflict: '同标题冲突', expired: '过期清理' };
    const kindIcon = { duplicate: '重', conflict: '冲', expired: '过' };
    const suggestionHTML = state.suggestions.length ? state.suggestions.map(s => {
      const label = kindLabel[s.kind] || s.kind;
      const icon = kindIcon[s.kind] || '建';
      let actionBtn = '';
      if (s.action === 'review') {
        actionBtn = `<button class="btn btn-primary btn-sm" data-action="suggestion-view" data-id="${esc(s.id)}">查看</button>`;
      } else if (s.action === 'dedupe' || s.action === 'delete') {
        actionBtn = `<button class="btn btn-primary btn-sm" data-action="suggestion-apply" data-id="${esc(s.id)}">应用</button>`;
      }
      return `<article class="gs-card" style="border: 1px solid var(--color-border-light, #eee);" data-suggestion-id="${esc(s.id)}">
        <div class="gs-card-head">
          <div class="sync-metric-ic amber" aria-hidden="true">${esc(icon)}</div>
          <div class="gs-card-id">
            <div class="gs-card-name" style="margin-bottom: 0.35rem;">${esc(s.title)}</div>
            <div class="gs-card-owner">整理建议 · ${esc(label)}</div>
          </div>
        </div>
        <div class="gs-card-desc">${esc(s.detail)}</div>
        <div class="gs-card-foot">
          ${actionBtn}
          <button class="btn btn-sm no-shadow" data-action="suggestion-dismiss" data-id="${esc(s.id)}">忽略</button>
        </div>
      </article>`;
    }).join('') : '<div class="gs-empty-hint" style="padding: 4px 2px 10px;">暂无整理建议。后台会定期扫描重复、同标题冲突和过期记忆。</div>';

    body.innerHTML = `
      <div class="gs-row" style="justify-content:space-between;align-items:center;">
        <strong>自动抽取候选（${state.candidates.length}）</strong>
      </div>
      ${candidateHTML}
      <div class="gs-row" style="justify-content:space-between;align-items:center;margin-top:8px;">
        <strong>整理建议（${state.suggestions.length}）</strong>
        <button class="btn btn-sm no-shadow" data-action="review-scan">立即扫描</button>
      </div>
      ${suggestionHTML}`;
  }

  async function openReviewModal() {
    const el = root(); if (!el) return;
    await Promise.all([refreshCandidates(), refreshSuggestions()]);
    const overlay = el.querySelector('#mc-review-overlay');
    if (overlay) overlay.classList.add('todo-active');
    renderReviewBody();
  }

  function closeReviewModal() {
    const el = root(); if (!el) return;
    const overlay = el.querySelector('#mc-review-overlay');
    if (overlay) overlay.classList.remove('todo-active');
  }

  async function handleCandidateApprove(id, actionEl) {
    const c = state.candidates.find(x => x.id === id);
    if (!c) { toast('候选记忆已经不存在了', true); return; }
    const busyKey = `candidate:${id}`;
    if (reviewBusy.has(busyKey)) return;
    reviewBusy.add(busyKey);
    if (actionEl) actionEl.disabled = true;
    try {
      let result;
      try {
        result = await api.candidateApprove(state.dirPath, id, null);
      } catch (err) {
        const msg = err && err.message ? err.message : String(err);
        const prefix = 'SENSITIVE_CONFIRM_REQUIRED:';
        if (!msg.startsWith(prefix)) throw err;
        const allow = await showConfirmModalAsync(
          '确认采纳敏感记忆',
          `候选记忆包含可能敏感的内容：${msg.slice(prefix.length) || '个人敏感信息'}\n` +
          '采纳后会写入本机长期记忆。确认继续吗？'
        );
        if (!allow) return;
        result = await api.candidateApprove(state.dirPath, id, candidateFormInput(c, true));
      }
      if (result && result.id) state.selectedId = result.id;
      await Promise.all([refreshList(), refreshCandidates()]);
      toast('已采纳为记忆');
    } catch (err) {
      console.error('[memory-center] 采纳候选失败:', err);
      toast('采纳候选失败：' + (err && err.message ? err.message : String(err)), true);
    } finally {
      reviewBusy.delete(busyKey);
      if (actionEl && document.body.contains(actionEl)) actionEl.disabled = false;
    }
  }

  async function handleCandidateReject(id) {
    try {
      await api.candidateReject(state.dirPath, id);
      await refreshCandidates();
      toast('已忽略候选记忆');
    } catch (err) {
      console.error('[memory-center] 忽略候选失败:', err);
      toast('忽略候选失败：' + (err && err.message ? err.message : String(err)), true);
    }
  }

  function suggestionIds(s) {
    try {
      const ids = JSON.parse(s.memory_ids || '[]');
      return Array.isArray(ids) ? ids : [];
    } catch (e) {
      return [];
    }
  }

  async function handleSuggestionApply(id, actionEl) {
    const s = state.suggestions.find(x => x.id === id);
    if (!s) { toast('整理建议已经不存在了', true); return; }
    const count = suggestionIds(s).length;
    const message = s.action === 'dedupe'
      ? `将删除 ${Math.max(0, count - 1)} 条重复记忆（保留建议中的那一条）。此操作无法撤销，确认应用吗？`
      : `将删除 ${count} 条过期记忆。此操作无法撤销，确认应用吗？`;
    if (!await showConfirmModalAsync('确认清理记忆', message)) return;
    const busyKey = `suggestion:${id}`;
    if (reviewBusy.has(busyKey)) return;
    reviewBusy.add(busyKey);
    if (actionEl) actionEl.disabled = true;
    try {
      const deleted = await api.suggestionApply(state.dirPath, id);
      await Promise.all([refreshList(), refreshSuggestions()]);
      toast(`已清理 ${deleted} 条记忆`);
    } catch (err) {
      console.error('[memory-center] 应用整理建议失败:', err);
      toast('应用整理建议失败：' + (err && err.message ? err.message : String(err)), true);
    } finally {
      reviewBusy.delete(busyKey);
      if (actionEl && document.body.contains(actionEl)) actionEl.disabled = false;
    }
  }

  async function handleSuggestionDismiss(id) {
    try {
      await api.suggestionDismiss(state.dirPath, id);
      await refreshSuggestions();
      toast('已忽略整理建议');
    } catch (err) {
      console.error('[memory-center] 忽略整理建议失败:', err);
      toast('忽略整理建议失败：' + (err && err.message ? err.message : String(err)), true);
    }
  }

  function openSuggestionView(s) {
    if (!s) return;
    let focusId = '';
    try {
      const payload = JSON.parse(s.payload || '{}');
      focusId = payload.focus_id || '';
    } catch (e) { /* ignore */ }
    if (!focusId) {
      const ids = suggestionIds(s);
      focusId = ids[0] || '';
    }
    if (!focusId) { toast('这条建议没有可定位的记忆', true); return; }
    closeReviewModal();
    focusMemoryInList(focusId);
  }

  function openCandidateEditor(id) {
    const c = state.candidates.find(x => x.id === id);
    if (!c) { toast('候选记忆已经不存在了', true); return; }
    closeReviewModal();
    const noDir = !state.dirPath;
    state.editingCandidateId = c.id;
    state.editingId = null;
    state.formOriginalScope = noDir ? 'global' : c.scope;
    state.formBaseRevision = null;
    state.pendingScopeConfirm = null;
    const el = root(); if (!el) return;
    el.querySelector('#mc-editor-title').textContent = '编辑候选记忆';
    el.querySelector('#f-title').value = c.title;
    el.querySelector('#f-body').value = c.body;
    el.querySelector('#f-keywords').value = '';
    state.keywordTags = splitKeywords(c.keywords || '');
    renderKeywordTags();
    const kind = KIND_LABEL[c.kind] ? c.kind : 'fact';
    el.querySelectorAll('input[name="f-kind"]').forEach(i => { i.checked = i.value === kind; });
    let scope = (c.scope === 'global' || c.scope === 'project') ? c.scope : 'project';
    if (noDir) scope = 'global';
    el.querySelectorAll('input[name="f-scope"]').forEach(i => {
      i.disabled = noDir && i.value === 'project';
      i.checked = i.value === scope;
    });
    el.querySelector('#f-pinned').checked = false;
    el.querySelector('#f-expiry').value = 'never';
    el.querySelector('#f-date-field').style.display = 'none';
    el.querySelector('#f-date').value = '';
    el.querySelector('#mc-save-btn').textContent = '采纳并保存';
    el.querySelector('#mc-save-btn').disabled = false;
    clearAllFieldErrors();
    el.querySelector('#mc-conflict-alert').style.display = 'none';
    el.querySelector('#mc-scope-confirm').style.display = 'none';
    el.querySelector('#mc-similar-hint').style.display = 'none';
    updateTitleBodyCounts();
    updateScopeImpact();
    updateSimilarHint();
    el.querySelector('#mc-editor-overlay').classList.add('todo-active');
    setTimeout(() => { const t = el.querySelector('#f-title'); if (t) t.focus(); }, 30);
  }

  async function toggleMemory() {
    const next = !state.settings.reference_enabled;
    const el = root();
    const sw = el && el.querySelector('#mc-memory-switch');
    if (sw) sw.disabled = true;
    let saved = false;
    try {
      await api.settingsSet(next);
      state.settings.reference_enabled = next;
      saved = true;
    } catch (err) {
      console.error('[memory-center] 保存设置失败:', err);
      toast('保存设置失败', true);
    } finally {
      if (sw) sw.disabled = false;
      renderSwitch();
      renderOverview();
    }
    if (saved) toast(next ? '已开启长期记忆自动参考' : '已关闭长期记忆自动参考');
  }

  async function refreshUsageStats() {
    const ids = Array.from(new Set([
      ...state.memories.map(m => m.id),
      ...(state.searchResults || []).map(m => m.id),
    ]));
    if (!ids.length) {
      state.usageStats = {};
      return;
    }
    try {
      const stats = await api.usageStats(ids);
      if (state._destroyed) return;
      state.usageStats = stats || {};
    } catch (err) {
      console.warn('[memory-center] 读取使用统计失败:', err);
      state.usageStats = {};
    }
    if (!state._destroyed) renderDetail();
  }

  async function togglePinned(id) {
    const m = state.memories.find(x => x.id === id);
    if (!m) { toast('这条记忆已经不存在了', true); return; }
    try {
      const input = {
        title: m.title,
        body: m.body,
        keywords: m.keywords || '',
        kind: m.kind,
        scope: m.scope,
        expiresAt: m.expires_at ?? null,
        pinned: !m.pinned,
      };
      const result = await api.update(state.dirPath, id, m.revision, input);
      if (result === null) {
        toast('这条记忆刚刚被更新，请刷新后重试', true);
        return;
      }
      state.selectedId = id;
      await refreshList();
      toast(result.pinned ? '已钉住为常驻记忆' : '已取消常驻');
    } catch (err) {
      console.error('[memory-center] 更新常驻状态失败:', err);
      toast('更新常驻状态失败：' + (err && err.message ? err.message : String(err)), true);
    }
  }

  // ── toast（复用系统通知） ──────────────────────────────
  function toast(msg, isError) {
    if (typeof window.showNotification === 'function') {
      window.showNotification(msg, isError ? 'error' : 'success');
      return;
    }
    console.warn('[memory-center]', msg);
  }

  // ── 事件绑定（只绑一次，避免重复订阅） ─────────────────
  let bound = false;
  function bindEvents() {
    if (bound) return;
    bound = true;

    document.addEventListener('click', (e) => {
      const target = e.target;
      if (!(target instanceof Element)) return;
      if (!target.closest('#memory-center-container')) return;

      if (target.closest('#mc-detail-overlay') || target.closest('#mc-detail-close')) {
        closeDetailDrawer();
        return;
      }

      const closeBtn = target.closest('[data-close="1"]');
      if (closeBtn) {
        const overlay = closeBtn.closest('.todo-modal-overlay');
        if (!overlay) return;
        if (overlay.id === 'mc-editor-overlay') {
          closeEditor();
        } else if (overlay.id === 'mc-confirm-overlay') {
          overlay.classList.remove('todo-active');
          pendingDeleteId = null;
        } else if (overlay.id === 'mc-review-overlay') {
          closeReviewModal();
        }
        return;
      }
      if (target.closest('#mc-confirm-delete-btn')) {
        doDelete();
        return;
      }
      if (target.closest('#mc-save-btn')) {
        handleSubmit(e);
        return;
      }

      const actionEl = target.closest('[data-action]');
      if (actionEl) {
        const action = actionEl.dataset.action;
        const id = actionEl.dataset.id;
        if (action === 'edit') { e.stopPropagation(); openEditor(id, actionEl); return; }
        if (action === 'detail') { e.stopPropagation(); openMemoryDetail(id); return; }
        if (action === 'delete') { e.stopPropagation(); openDelete(id); return; }
        if (action === 'pin') { e.stopPropagation(); togglePinned(id); return; }
        if (action === 'candidate-approve') { e.stopPropagation(); handleCandidateApprove(id, actionEl); return; }
        if (action === 'candidate-edit') { e.stopPropagation(); openCandidateEditor(id); return; }
        if (action === 'candidate-reject') { e.stopPropagation(); handleCandidateReject(id); return; }
        if (action === 'suggestion-apply') { e.stopPropagation(); handleSuggestionApply(id, actionEl); return; }
        if (action === 'suggestion-dismiss') { e.stopPropagation(); handleSuggestionDismiss(id); return; }
        if (action === 'suggestion-view') {
          e.stopPropagation();
          openSuggestionView(state.suggestions.find(x => x.id === id));
          return;
        }
        if (action === 'review-scan') { e.stopPropagation(); scanConsolidationNow(); return; }
        if (action === 'new') { openEditor(null, actionEl); return; }
        if (action === 'clear-search') { clearSearch(); return; }
        if (action === 'clear-filters') { clearFiltersOnly(); return; }
        if (action === 'load-more') { state.renderLimit += LIST_PAGE_SIZE; renderList(); return; }
        if (action === 'retry-search') { runSearch(state.query); return; }
        if (action === 'add-keyword') { addKeywordsFromInput(); return; }
        if (action === 'remove-keyword') { removeKeyword(actionEl.dataset.index); return; }
      }

      const card = target.closest('#mc-list .gs-card');
      if (card) {
        openMemoryDetail(card.dataset.id);
      }
    });

    document.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape') return;
      const editorOverlay = document.querySelector('#memory-center-container #mc-editor-overlay.todo-active');
      if (editorOverlay) { closeEditor(); return; }
      const reviewOverlay = document.querySelector('#memory-center-container #mc-review-overlay.todo-active');
      if (reviewOverlay) { closeReviewModal(); return; }
      const confirmOverlay = document.querySelector('#memory-center-container #mc-confirm-overlay.todo-active');
      if (confirmOverlay) {
        confirmOverlay.classList.remove('todo-active');
        pendingDeleteId = null;
        return;
      }
      const detailDrawer = document.querySelector('#memory-center-container #mc-detail-drawer.gs-open');
      if (detailDrawer) closeDetailDrawer();
    });
  }

  function clearSearch() {
    const el = root();
    if (state._searchTimer) clearTimeout(state._searchTimer);
    state._searchTimer = null;
    state._searchSeq++;
    state.query = '';
    state.searchResults = null;
    state.searchLoading = false;
    state.searchError = null;
    state.renderLimit = LIST_PAGE_SIZE;
    if (el) {
      const input = el.querySelector('#mc-search');
      if (input) input.value = '';
      const clear = el.querySelector('#mc-search-clear');
      if (clear) clear.style.display = 'none';
    }
    renderAll();
  }

  function clearFiltersOnly() {
    state.scope = SCOPE.ALL;
    state.kind = 'all';
    state.expiringOnly = false;
    state.pinnedOnly = false;
    state.renderLimit = LIST_PAGE_SIZE;
    const el = root();
    if (el) {
      const typeFilter = el.querySelector('#mc-type-filter');
      if (typeFilter) typeFilter.value = 'all';
    }
    renderAll();
  }

  let memoryEventsBound = false;
  function ensureMemoryEventListeners() {
    if (memoryEventsBound || !window.__TAURI__?.event?.listen) return;
    memoryEventsBound = true;
    window.__TAURI__.event.listen('memory:candidates-changed', () => {
      if (!state._destroyed) refreshCandidates();
    }).catch(e => console.warn('[memory-center] 订阅候选变化失败:', e));
    window.__TAURI__.event.listen('memory:suggestions-changed', () => {
      if (!state._destroyed) refreshSuggestions();
    }).catch(e => console.warn('[memory-center] 订阅建议变化失败:', e));
  }

  // ── 视图初始化 ────────────────────────────────────────
  async function open(dirPath, options) {
    state._destroyed = false;
    ensureMemoryEventListeners();
    state.dirPath = dirPath || '';
    state.dirPathLabel = options && options.dirName ? options.dirName : (dirPath || '当前知识库');
    state.selectedId = null;
    state.editingId = null;
    state.editingCandidateId = null;
    state.formBaseRevision = null;
    state.formOriginalScope = null;
    state.pendingScopeConfirm = null;
    state.keywordTags = [];
    state.query = '';
    state.searchResults = null;
    state.searchLoading = false;
    state.searchError = null;
    state.scope = SCOPE.ALL;
    state.kind = 'all';
    state.expiringOnly = false;
    state.pinnedOnly = false;
    state.autoExtract = { enabled: false, mode: 'rules' };
    state.candidates = [];
    state.consolidation = { background_enabled: true };
    state.suggestions = [];
    state.sort = 'updated';
    state.renderLimit = LIST_PAGE_SIZE;
    if (state._searchTimer) clearTimeout(state._searchTimer);
    state._searchTimer = null;
    state._searchSeq++;
    state.usageStats = {};
    pendingDeleteId = null;
    bindEvents();

    const el = root();
    if (!el) {
      console.error('[memory-center] 视图容器 #memory-center-container 未找到');
      return;
    }
    destroyHelpTips();
    el.innerHTML = renderShellHTML();
    initHelpTips(el);

    // 列表交互
    const searchInput = el.querySelector('#mc-search');
    if (searchInput) {
      searchInput.addEventListener('input', (ev) => {
        const clear = el.querySelector('#mc-search-clear');
        if (clear) clear.style.display = ev.target.value ? 'flex' : 'none';
        if (state._searchTimer) clearTimeout(state._searchTimer);
        state._searchTimer = setTimeout(async () => {
          const q = ev.target.value.trim();
          state.query = q;
          state.renderLimit = LIST_PAGE_SIZE;
          if (!q) {
            state._searchSeq++;
            state.searchResults = null;
            state.searchLoading = false;
            state.searchError = null;
            renderAll();
            return;
          }
          await runSearch(q);
        }, 180);
      });
    }
    const searchClear = el.querySelector('#mc-search-clear');
    if (searchClear) searchClear.addEventListener('click', clearSearch);
    el.querySelectorAll('.gs-cat-chip[data-scope]').forEach(b => {
      b.addEventListener('click', () => {
        state.scope = b.dataset.scope;
        state.renderLimit = LIST_PAGE_SIZE;
        renderAll();
      });
    });
    el.querySelector('#mc-type-filter').addEventListener('change', (ev) => {
      state.kind = ev.target.value;
      state.renderLimit = LIST_PAGE_SIZE;
      renderAll();
    });
    el.querySelector('#mc-expiring-chip').addEventListener('click', () => {
      state.expiringOnly = !state.expiringOnly;
      state.renderLimit = LIST_PAGE_SIZE;
      renderAll();
    });
    el.querySelector('#mc-pinned-chip').addEventListener('click', () => {
      state.pinnedOnly = !state.pinnedOnly;
      state.renderLimit = LIST_PAGE_SIZE;
      renderAll();
    });
    el.querySelector('#mc-sort').addEventListener('change', (ev) => {
      if (state.query.trim()) return;
      state.sort = ev.target.value;
      state.renderLimit = LIST_PAGE_SIZE;
      renderAll();
    });
    el.querySelector('#mc-refresh-btn').addEventListener('click', async () => {
      await Promise.all([
        refreshList(),
        refreshSettings(),
        refreshAutoExtractSettings(),
        refreshCandidates(),
        refreshConsolidationSettings(),
        refreshSuggestions(),
      ]);
      toast('记忆中心已刷新');
    });
    el.querySelector('#mc-new-memory-btn').addEventListener('click', (ev) => openEditor(null, ev.currentTarget));
    el.querySelector('#mc-memory-switch').addEventListener('change', toggleMemory);
    el.querySelector('#mc-auto-extract-switch').addEventListener('change', (ev) => {
      saveAutoExtractSettings(ev.target.checked, state.autoExtract.mode);
    });
    el.querySelector('#mc-auto-extract-mode').addEventListener('change', (ev) => {
      saveAutoExtractSettings(state.autoExtract.enabled, ev.target.value);
    });
    el.querySelector('#mc-consolidation-bg-switch').addEventListener('change', (ev) => {
      saveConsolidationSettings(ev.target.checked);
    });
    el.querySelector('#mc-consolidation-scan-btn').addEventListener('click', scanConsolidationNow);
    el.querySelector('#mc-review-btn').addEventListener('click', openReviewModal);
    el.querySelector('#mc-review-refresh').addEventListener('click', async () => {
      await Promise.all([refreshCandidates(), refreshSuggestions()]);
      renderReviewBody();
    });
    const clearFilters = el.querySelector('#mc-clear-filters');
    if (clearFilters) clearFilters.addEventListener('click', clearFiltersOnly);

    // 表单字段
    el.querySelector('#f-title').addEventListener('input', () => { updateTitleBodyCounts(); clearFieldError('title'); updateSimilarHint(); resetScopeConfirmAfterChange(); });
    el.querySelector('#f-body').addEventListener('input', () => { updateTitleBodyCounts(); clearFieldError('body'); updateSimilarHint(); });
    const keywordInput = el.querySelector('#f-keywords');
    if (keywordInput) {
      keywordInput.addEventListener('input', () => clearFieldError('keywords'));
      keywordInput.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter' && !ev.isComposing) {
          ev.preventDefault();
          addKeywordsFromInput();
        }
      });
    }
    el.querySelector('#f-expiry').addEventListener('change', () => {
      clearFieldError('expiry');
      const v = el.querySelector('#f-expiry').value;
      el.querySelector('#f-date-field').style.display = v === 'custom' ? 'block' : 'none';
      if (v === 'custom' && !el.querySelector('#f-date').value) {
        const d = new Date(Date.now() + 7 * DAY);
        el.querySelector('#f-date').value = d.toISOString().slice(0, 10);
      }
      resetScopeConfirmAfterChange();
    });
    el.querySelector('#f-date').addEventListener('input', () => clearFieldError('expiry'));
    // 复选框在视觉上复用 as-check-inline，但记忆类型/作用域都是单选项：
    // 选中一项时取消同组其他项；若用户取消了唯一选中项，则恢复它。
    function bindSingleCheckGroup(name, onChange) {
      el.querySelectorAll(`input[name="${name}"]`).forEach(input => {
        input.addEventListener('change', () => {
          const group = el.querySelectorAll(`input[name="${name}"]`);
          if (input.checked) {
            group.forEach(other => { if (other !== input) other.checked = false; });
          } else if (!el.querySelector(`input[name="${name}"]:checked`)) {
            input.checked = true;
          }
          onChange();
        });
      });
    }
    bindSingleCheckGroup('f-kind', resetScopeConfirmAfterChange);
    bindSingleCheckGroup('f-scope', () => { resetScopeConfirmAfterChange(); updateScopeImpact(); });

    // 弹窗背景关闭
    const editorOverlay = el.querySelector('#mc-editor-overlay');
    if (editorOverlay) {
      editorOverlay.addEventListener('click', (ev) => {
        if (ev.target === editorOverlay) closeEditor();
      });
    }
    const confirmOverlay = el.querySelector('#mc-confirm-overlay');
    if (confirmOverlay) {
      confirmOverlay.addEventListener('click', (ev) => {
        if (ev.target === confirmOverlay) {
          confirmOverlay.classList.remove('todo-active');
          pendingDeleteId = null;
        }
      });
    }
    const reviewOverlay = el.querySelector('#mc-review-overlay');
    if (reviewOverlay) {
      reviewOverlay.addEventListener('click', (ev) => {
        if (ev.target === reviewOverlay) closeReviewModal();
      });
    }

    await Promise.all([
      refreshList(),
      refreshSettings(),
      refreshAutoExtractSettings(),
      refreshCandidates(),
      refreshConsolidationSettings(),
      refreshSuggestions(),
    ]);
  }

  function cleanup() {
    state._destroyed = true;
    if (state._searchTimer) clearTimeout(state._searchTimer);
    state._searchTimer = null;
    state._searchSeq++;
    pendingDeleteId = null;
    destroyHelpTips();
    const el = root();
    if (el) el.innerHTML = '';
  }

  // ── shell HTML（由 main.html 容器挂载） ────────────────
  function renderShellHTML() {
    const dirLabel = esc(state.dirPathLabel || '当前知识库');
    return `
    <div class="gs-view sync-page">
      <div class="sync-overview">
        <div class="gs-hero" style="margin-bottom:0;padding: 8px 12px;box-shadow: 0 2px 8px rgba(0, 0, 0, 0.05);">
          <div style="display: flex; align-items: baseline; gap: 12px;">
            <div class="gs-hero-title">记忆中心</div>
          </div>
          <div class="gs-row-actions">
            <button class="btn btn-sm btn-orange" id="mc-review-btn">待审阅&nbsp;<span id="mc-review-count">0</span></button>
            <button class="btn btn-primary btn-sm" id="mc-refresh-btn">刷新</button>
            <button class="btn btn-primary btn-sm" id="mc-new-memory-btn">新建记忆</button>
          </div>
        </div>

        <section class="sync-metrics mc-metrics">
          <div class="sync-metric">
            <div class="sync-metric-top"><span>自动参考</span><span class="mc-metric-icon mc-tone-green" id="mc-ref-ic" aria-hidden="true">${PANEL_ICONS.refresh}</span></div>
            <div class="sync-metric-value" id="mc-ref-text">已开启</div>
            <div class="sync-metric-foot">回答前自动检索</div>
          </div>
          <div class="sync-metric">
            <div class="sync-metric-top"><span>可用记忆</span><span class="mc-metric-icon mc-tone-blue" aria-hidden="true">${PANEL_ICONS.layers}</span></div>
            <div class="sync-metric-value" id="mc-total">0</div>
            <div class="sync-metric-foot">当前库 + 全局</div>
          </div>
          <div class="sync-metric">
            <div class="sync-metric-top"><span>知识库记忆</span><span class="mc-metric-icon mc-tone-blue" aria-hidden="true">${PANEL_ICONS.library}</span></div>
            <div class="sync-metric-value" id="mc-project">0</div>
            <div class="sync-metric-foot"><span class="mc-dir-pill" title="${dirLabel}">${dirLabel}</span></div>
          </div>
          <div class="sync-metric">
            <div class="sync-metric-top"><span>全局记忆</span><span class="mc-metric-icon mc-tone-green" aria-hidden="true">${PANEL_ICONS.globe}</span></div>
            <div class="sync-metric-value" id="mc-global">0</div>
            <div class="sync-metric-foot">所有知识库共用</div>
          </div>
          <div class="sync-metric">
            <div class="sync-metric-top"><span>30 天内到期</span><span class="mc-metric-icon mc-tone-amber" aria-hidden="true">${PANEL_ICONS.clock}</span></div>
            <div class="sync-metric-value" id="mc-expiring">0</div>
            <div class="sync-metric-foot">建议检查是否有效</div>
          </div>
          <div class="sync-metric">
            <div class="sync-metric-top"><span>待审阅</span><span class="mc-metric-icon mc-tone-violet" aria-hidden="true">${PANEL_ICONS.inbox}</span></div>
            <div class="sync-metric-value" id="mc-pending">0</div>
            <div class="sync-metric-foot">候选 + 整理建议</div>
          </div>
        </section>

        <div class="sync-columns">
          <section class="sync-card">
            <div class="sync-card-head">
              <span class="sync-card-title">记忆管理</span>
              <span class="pill neutral nodot" id="mc-count-badge">0 条记忆</span>
              <span class="spacer"></span>
              <span class="card-sub" id="mc-result-line">共 0 条记忆</span>
              <button class="btn btn-sm no-shadow" id="mc-clear-filters">清除筛选</button>
            </div>
            <div class="sync-card-body">
              <div class="mail-reader-toolbar gs-toolbar" style="padding: 0;">
                <div class="gs-search" style="flex: 1 1 220px; min-width: 160px; padding: 0;">
                  <span class="gs-search-icon">🔍</span>
                  <input id="mc-search" placeholder="搜索标题、内容或关键词…" autocomplete="off" style="padding: 0;">
                  <button class="gs-search-clear" id="mc-search-clear" title="清空" style="display:none">✕</button>
                </div>
                <select class="gs-select" id="mc-type-filter">
                  <option value="all">所有类型</option>
                  <option value="preference">偏好</option>
                  <option value="fact">事实</option>
                  <option value="reference">参考</option>
                </select>
                <select class="gs-select" id="mc-sort">
                  <option value="updated">最近更新</option>
                  <option value="created">最早创建</option>
                  <option value="title">按标题</option>
                  <option value="relevance" hidden>按相关性</option>
                </select>
                <div style="display: flex; align-items: center; gap: 8px; flex: 0 0 auto;">
                  <button class="gs-btn" id="mc-expiring-chip" aria-pressed="false">30 天内到期</button>
                  <button class="gs-btn" id="mc-pinned-chip" aria-pressed="false">常驻</button>
                </div>
              </div>
              <div class="gs-cat-row">
                <span class="gs-quick-label">范围</span>
                <button class="gs-cat-chip on" data-scope="all">全部 <span class="gs-cat-n" id="mc-scope-all">0</span></button>
                <button class="gs-cat-chip" data-scope="project">本知识库 <span class="gs-cat-n" id="mc-scope-project">0</span></button>
                <button class="gs-cat-chip" data-scope="global">全局 <span class="gs-cat-n" id="mc-scope-global">0</span></button>
              </div>
            </div>
            <div class="gs-cards gs-cards-list" id="mc-list" style="padding: 0 13px;"></div>
            <div class="gs-state-actions" id="mc-list-foot"></div>
          </section>

          <aside class="sync-col">
            <section class="sync-card side-card">
              <div class="side-title">Agent 使用设置 <span class="setting-help" id="mc-ref-help" data-tippy-content="${esc(referenceHelpText(true))}">ⓘ</span><span class="spacer"></span><span class="pill green nodot" id="mc-ref-state">已开启</span></div>
              <div class="gs-row">
                <div class="gs-row-v">
                  <div class="gs-level-title">回答时参考长期记忆</div>
                  <div class="gs-level-desc" style="color: #98a2b3;">生成回答前自动检索当前知识库与全局记忆，最多注入 3 条；常驻记忆另有一组小预算。</div>
                </div>
                <label class="gs-switch" title="回答时参考长期记忆">
                  <input type="checkbox" id="mc-memory-switch" aria-label="回答时参考长期记忆" aria-checked="true" checked>
                  <span></span>
                </label>
              </div>
            </section>

            <section class="sync-card side-card">
              <div class="side-title">后台整理 <span class="setting-help" data-tippy-content="默认开启。定期扫描完全重复、同标题冲突和过期记忆，只生成建议；不会自动修改记忆，应用前需要确认。">ⓘ</span></div>
              <div class="gs-row">
                <div class="gs-row-v">
                  <div class="gs-level-title">自动生成整理建议</div>
                  <div class="gs-level-desc" style="color: #98a2b3;">只生成建议，应用前需逐条确认。</div>
                </div>
                <label class="gs-switch" title="后台整理扫描">
                  <input type="checkbox" id="mc-consolidation-bg-switch" aria-label="后台整理扫描">
                  <span></span>
                </label>
              </div>
              <div class="gs-row">
                <div class="gs-row-v">
                  <div class="gs-level-desc" style="color: #98a2b3;">立即扫描当前知识库与全局记忆。</div>
                </div>
                <button class="btn btn-sm no-shadow" id="mc-consolidation-scan-btn">立即扫描</button>
              </div>
            </section>

            <section class="sync-card side-card">
              <div class="side-title">自动记忆抽取 <span class="setting-help" data-tippy-content="默认关闭。开启后只生成候选，进入待审阅队列；确认后才会写入长期记忆。LLM 模式会把对话片段发送给当前模型。">ⓘ</span></div>
              <div class="gs-row">
                <div class="gs-row-v">
                  <div class="gs-level-title">从对话生成候选记忆</div>
                  <div class="gs-level-desc" style="color: #98a2b3;">默认关闭；候选需人工确认，不静默写入。</div>
                </div>
                <label class="gs-switch" title="自动抽取候选记忆">
                  <input type="checkbox" id="mc-auto-extract-switch" aria-label="自动抽取候选记忆">
                  <span></span>
                </label>
              </div>
              <div class="gs-row">
                <div class="gs-row-v">
                  <div class="gs-level-title">抽取方式</div>
                  <div class="gs-level-desc" style="color: #98a2b3;">本地规则不额外调用模型；LLM 模式会发送对话片段。</div>
                </div>
                <select class="gs-select" id="mc-auto-extract-mode" style="width:auto;">
                  <option value="rules">本地规则</option>
                  <option value="llm">当前 LLM</option>
                </select>
              </div>
            </section>

            <section class="sync-card side-card">
              <div class="side-title">当前可见范围 <span class="setting-help" id="mc-visible-help" data-tippy-content="切换知识库后，项目记忆会随之变化；全局记忆始终可见。其他知识库的项目记忆不会出现在这里。">ⓘ</span></div>
              <div class="gs-meta-grid">
                <div class="gs-meta-kv"><span class="gs-meta-k">当前知识库</span><span class="gs-meta-v" id="mc-visible-project">0</span></div>
                <div class="gs-meta-kv"><span class="gs-meta-k">全局记忆</span><span class="gs-meta-v" id="mc-visible-global">0</span></div>
              </div>
            </section>

          </aside>
        </div>
      </div>
    </div>

    <!-- 记忆详情：右侧抽屉（复用 GitHub Stars 抽屉交互） -->
    <div class="gs-overlay" id="mc-detail-overlay" style="z-index: 900;"></div>
    <aside class="gs-drawer" id="mc-detail-drawer" aria-label="记忆详情" style="z-index: 910;">
      <div class="gs-drawer-head">
        <div class="gs-drawer-id">
          <div class="mc-metric-icon mc-detail-icon mc-tone-blue" aria-hidden="true">${PANEL_ICONS.detail}</div>
          <div class="gs-drawer-name-box">
            <h2>记忆详情</h2>
          </div>
        </div>
        <button class="btn btn-ss gs-drawer-close" id="mc-detail-close" title="关闭">✕</button>
      </div>
      <div class="gs-drawer-body" style="padding-top: 16px;" id="mc-detail-body"></div>
    </aside>

    <!-- 新建 / 编辑弹窗 -->
    <div class="todo-modal-overlay" id="mc-editor-overlay">
      <form class="setting-modal as-task-modal" id="mc-memory-form" novalidate>
        <div class="setting-modal-header">
          <span id="mc-editor-title">新建记忆</span>
          <button type="button" class="setting-modal-close" data-close="1" title="关闭">✕</button>
        </div>
        <div class="setting-modal-body" style="gap:0;">
          <div class="gs-notice" id="mc-scope-confirm" style="display:none"></div>
          <div class="gs-notice gs-notice-error" id="mc-conflict-alert" style="display:none"></div>
          <div class="gs-notice" id="mc-similar-hint" style="display:none"></div>

          <div class="todo-form-group">
            <div class="as-label-row">
              <label class="todo-form-label" for="f-title">记忆标题<span style="color:var(--color-danger)">*</span></label>
              <span class="as-form-note" id="title-count">0 / 60</span>
            </div>
            <input class="todo-form-input" id="f-title" maxlength="60" placeholder="用一句话概括这条记忆">
            <div class="gs-error-box" data-error="title" style="display:none"></div>
          </div>

          <div class="todo-form-group">
            <div class="as-label-row">
              <label class="todo-form-label" for="f-body">记忆内容<span style="color:var(--color-danger)">*</span></label>
              <span class="as-form-note" id="body-count">0 / 2000</span>
            </div>
            <textarea class="todo-form-input" id="f-body" rows="4" maxlength="2000" placeholder="描述 Agent 应该记住的事实、偏好或约定…"></textarea>
            <div class="gs-error-box" data-error="body" style="display:none"></div>
          </div>

          <div class="todo-form-group">
            <label class="todo-form-label">记忆类型</label>
            <div class="as-notify-row">
              <label class="as-check-inline"><input type="checkbox" name="f-kind" value="preference" checked>偏好</label>
              <label class="as-check-inline"><input type="checkbox" name="f-kind" value="fact">事实</label>
              <label class="as-check-inline"><input type="checkbox" name="f-kind" value="reference">参考</label>
            </div>
          </div>

          <div class="todo-form-group">
            <label class="todo-form-label">作用范围</label>
            <div class="as-notify-row">
              <label class="as-check-inline"><input type="checkbox" name="f-scope" value="project" checked>当前知识库</label>
              <label class="as-check-inline"><input type="checkbox" name="f-scope" value="global">全局（所有知识库）</label>
            </div>
            <div class="as-form-note">当前知识库：${dirLabel}</div>
          </div>
          <div class="todo-form-group">
            <label class="todo-form-label">常驻参考</label>
            <div class="as-notify-row">
              <label class="as-check-inline"><input type="checkbox" id="f-pinned">钉住为常驻记忆</label>
            </div>
            <div class="as-form-note">不依赖提问命中，自动注入时在小预算内固定参考。</div>
          </div>

          <div class="todo-form-group">
            <label class="todo-form-label" for="f-keywords">关键词 <span style="color:var(--color-text-tertiary);font-weight:400">可选</span></label>
            <div class="setting-tag-list" id="f-keyword-tags"></div>
            <div class="setting-tag-add-row" style="width: 20rem;">
              <input class="setting-text" id="f-keywords" placeholder="输入关键词，回车或点击添加" autocomplete="off">
              <button type="button" class="setting-tag-add-btn" data-action="add-keyword">添加</button>
            </div>
            <div class="as-form-note">最多 8 个关键词，合计不超过 80 字。</div>
            <div class="gs-error-box" data-error="keywords" style="display:none"></div>
          </div>

          <div class="as-form-row mc-expiry-row">
            <div class="todo-form-group">
              <label class="todo-form-label" for="f-expiry">有效期</label>
              <select class="todo-form-input" id="f-expiry">
                <option value="never">长期有效</option>
                <option value="7">7 天后到期</option>
                <option value="30">30 天后到期</option>
                <option value="90">90 天后到期</option>
                <option value="custom">自定义日期</option>
              </select>
              <div class="as-form-note">自定义日期按本地时区当天 23:59:59 到期。</div>
              <div class="gs-error-box" data-error="expiry" style="display:none"></div>
            </div>
            <div class="todo-form-group" id="f-date-field" style="display:none">
              <label class="todo-form-label" for="f-date">到期日期</label>
              <input class="todo-form-input" id="f-date" type="date">
              <div class="as-form-note">必须晚于当前日期</div>
            </div>
          </div>
        </div>
        <div class="setting-modal-footer">
          <button type="button" class="btn btn-sm" data-close="1">取消</button>
          <button type="submit" class="btn btn-primary btn-sm" id="mc-save-btn">保存记忆</button>
        </div>
      </form>
    </div>

    <!-- 待审阅候选记忆 -->
    <div class="todo-modal-overlay" id="mc-review-overlay">
      <div class="setting-modal as-task-modal">
        <div class="setting-modal-header">
          <span>待审阅记忆</span>
          <button type="button" class="setting-modal-close" data-close="1" title="关闭">✕</button>
        </div>
        <div class="setting-modal-body" style="gap:0;max-height:60vh;overflow:auto;">
          <div class="gs-row" style="justify-content:flex-end;">
            <button type="button" class="btn btn-sm no-shadow" id="mc-review-refresh">刷新</button>
          </div>
          <div id="mc-review-body"></div>
        </div>
        <div class="setting-modal-footer">
          <button type="button" class="btn btn-sm" data-close="1">关闭</button>
        </div>
      </div>
    </div>

    <!-- 删除确认 -->
    <div class="todo-modal-overlay" id="mc-confirm-overlay">
      <div class="todo-modal">
        <div class="todo-modal-header">
          <span class="todo-modal-title">忘掉这条记忆？</span>
          <button type="button" class="todo-modal-close" data-close="1" title="关闭"><svg width="13" height="13" viewBox="0 0 14 14" aria-hidden="true">
                                <path d="M2 2 L12 12 M12 2 L2 12" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>
                                </svg></button>
        </div>
        <div class="todo-modal-body">
          <div class="gs-confirm"><div class="gs-confirm-text" id="mc-delete-name"></div></div>
          <div class="hint" style="margin-top: 0.25rem;">Agent 之后不会再在回答中引用它。删除不会修改已经生成的回答，也不会影响其他记忆。<b>此操作无法撤回。</b></div>
        </div>
        <div class="todo-modal-footer">
          <button type="button" class="btn btn-sm" data-close="1">取消</button>
          <button type="button" class="btn btn-danger btn-sm" id="mc-confirm-delete-btn">确认忘掉</button>
        </div>
      </div>
    </div>`;
  }

  // 暴露给 toggleFile 使用
  window.MdgoMemoryCenter = {
    open,
    cleanup,
    // 供 Dashboard「刷新当前视图」调用：重拉列表与设置
    async refresh() {
      if (state._destroyed) return;
      await Promise.all([
        refreshList(),
        refreshSettings(),
        refreshAutoExtractSettings(),
        refreshCandidates(),
        refreshConsolidationSettings(),
        refreshSuggestions(),
      ]);
    },
    // 便于从其他模块（如 Agent 工具卡）打开并定位某条
    openAndSelect: async function (dirPath, memoryId, options) {
      await open(dirPath, options);
      if (memoryId) focusMemoryInList(memoryId);
    },
    // 供对话页记忆工具卡跳转：在已加载列表后定位到指定记忆。
    selectMemory: function (memoryId) {
      if (!memoryId || state._destroyed) return;
      focusMemoryInList(memoryId);
    }
  };
})();
