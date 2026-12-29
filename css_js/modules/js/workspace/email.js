/* mdgo Mail · P0 前端模块
 *
 * 说明：
 * - 独立全屏页面（不依赖知识库根目录），由首页「邮件」按钮打开；
 * - 只使用系统设计令牌（--color-* / --t1..）与 .btn 组件；
 * - 不支持快捷键，全部通过按钮操作。
 */
(function () {
  'use strict';

  const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);

  function recordEmailOperation(subject, action) {
    try {
      if (typeof recordNonFileOperation !== 'function' || typeof OPERATION_TYPES === 'undefined') return;
      recordNonFileOperation(OPERATION_TYPES.EMAIL, subject || '邮件', action);
    } catch (e) { /* 操作记录失败不影响邮件流程 */ }
  }

  const state = {
    accounts: [],
    accountId: null,
    folders: [],
    folderId: null,
    messages: [],
    selectedId: null,
    detail: null,
    query: '',
    loading: false,
    syncing: false,
    compose: null,
    assistantOpen: false,
    assistantBusy: false,
    page: 1,
    hasMore: false,
    assistantMsgs: [],
    remoteAllowed: new Set(),
    selected: new Set(),
    markerFilter: '',
    markerCounts: [],
    composeMounted: false,
    pendingSends: [],
    pendingRetrying: false,
    pendingPersistError: '',
    indexTimer: null,
  };

  const IMG_ALLOW_KEY = 'mdgo.mail.allowRemoteImages';
  const PENDING_SENDS_KEY = 'mdgo.mail.pendingSends.v1';

  const $ = (sel, root) => (root || document).querySelector(sel);

  function esc(value) {
    return String(value == null ? '' : value)
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }

  function icon(name, size) {
    const paths = {
      inbox: '<path d="M22 12h-6l-2 3h-4l-2-3H2"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/>',
      star: '<path d="m12 2 3.09 6.26L22 9.27l-5 4.87 1.18 6.88L12 17.77l-6.18 3.25L7 14.14 2 9.27l6.91-1.01L12 2z"/>',
      send: '<path d="m22 2-7 20-4-9-9-4Z"/><path d="M22 2 11 13"/>',
      draft: '<path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z"/>',
      archive: '<rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8"/><path d="M10 12h4"/>',
      spam: '<path d="M7.86 2h8.28L22 7.86v8.28L16.14 22H7.86L2 16.14V7.86Z"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/>',
      trash: '<path d="M3 6h18"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',
      folder: '<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>',
      clip: '<path d="m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48"/>',
      mail: '<rect width="20" height="16" x="2" y="4" rx="2"/><path d="m22 7-8.97 5.7a1.94 1.94 0 0 1-2.06 0L2 7"/>',
      spark: '<path d="m12 3 1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9Z"/><path d="M19 15l.9 2.1L22 18l-2.1.9L19 21l-.9-2.1L16 18l2.1-.9Z"/>',
    };
    const sizeValue = size || 16;
    return '<svg width="' + sizeValue + '" height="' + sizeValue + '" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">' + (paths[name] || '') + '</svg>';
  }

  function fmtTime(ts) {
    if (!ts) return '';
    const d = new Date(ts * 1000);
    const now = new Date();
    if (d.toDateString() === now.toDateString()) {
      return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');
    }
    return (d.getMonth() + 1) + '月' + d.getDate() + '日';
  }

  function fmtFull(ts) {
    if (!ts) return '';
    const d = new Date(ts * 1000);
    const p = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  function initials(name) {
    const n = String(name || '?').trim();
    if (!n) return '?';
    const parts = n.split(/\s+/);
    return (parts.length > 1 ? parts[0][0] + parts[1][0] : n.slice(0, 2)).toUpperCase();
  }

  function colorOf(value) {
    const palette = ['#165bfa', '#7c5cfc', '#1a7f37', '#D2691E', '#cf222e', '#0e7490'];
    let h = 0;
    for (let i = 0; i < String(value).length; i++) h = (h * 31 + String(value).charCodeAt(i)) >>> 0;
    return palette[h % palette.length];
  }

  function loadImgAllow() {
    try {
      return JSON.parse(window.localStorage.getItem(IMG_ALLOW_KEY) || '{}') || {};
    } catch (e) {
      return {};
    }
  }

  function isSenderAllowed(email) {
    const key = String(email || '').toLowerCase();
    return !!key && !!loadImgAllow()[key];
  }

  function allowSender(email) {
    const key = String(email || '').toLowerCase();
    if (!key) return;
    const map = loadImgAllow();
    map[key] = true;
    try { window.localStorage.setItem(IMG_ALLOW_KEY, JSON.stringify(map)); } catch (e) { /* 忽略配额失败 */ }
  }

  let markerMenuEl = null;

  function onDocClickMarker(e) {
    if (markerMenuEl && !markerMenuEl.contains(e.target)) closeMarkerMenu();
  }

  function closeMarkerMenu() {
    if (markerMenuEl) {
      markerMenuEl.remove();
      markerMenuEl = null;
    }
    document.removeEventListener('click', onDocClickMarker);
  }

  function openMarkerMenu(anchor, messageId, current) {
    closeMarkerMenu();
    const rect = anchor.getBoundingClientRect();
    const menu = document.createElement('div');
    menu.className = 'mail-marker-menu';
    menu.style.top = Math.round(rect.bottom + 4) + 'px';
    menu.style.left = Math.max(8, Math.round(rect.right - 150)) + 'px';
    menu.innerHTML = MARKER_COLORS.map((c) => `
      <button class="mail-marker-option" data-marker="${c.key}">
        ${markerDot(c.key, 10)}
        <span>${c.label}</span>
        ${current === c.key ? '<span class="mail-marker-check">✓</span>' : ''}
      </button>`).join('')
      + `<button class="mail-marker-option" data-marker="">
          ${markerDot('', 10)}
          <span>清除标记</span>
        </button>`;
    document.body.appendChild(menu);
    markerMenuEl = menu;
    menu.querySelectorAll('[data-marker]').forEach((btn) => {
      btn.addEventListener('click', async (e) => {
        e.stopPropagation();
        const next = btn.getAttribute('data-marker') || '';
        closeMarkerMenu();
        await setMarker(messageId, next);
      });
    });
    setTimeout(() => document.addEventListener('click', onDocClickMarker), 0);
  }

  async function setMarker(messageId, marker) {
    try {
      await invoke('email_set_marker', { messageId, marker });
      const row = state.messages.find((m) => m.id === messageId);
      if (row) row.marker = marker;
      if (state.detail && state.detail.summary.id === messageId) {
        state.detail.summary.marker = marker;
      }
      await loadMarkerCounts();
      renderRail();
      // 正在按标记筛选且颜色变了：该邮件应从当前列表移出
      if (state.markerFilter && marker !== state.markerFilter
          && state.detail && state.detail.summary.id === messageId) {
        state.detail = null;
        state.selectedId = null;
        await loadMessages();
        renderReader();
        return;
      }
      renderList();
      if (state.detail) renderReader();
    } catch (e) {
      toast('设置标记失败：' + e, 'error');
    }
  }

  async function loadMarkerCounts() {
    if (!state.accountId) { state.markerCounts = []; return; }
    try {
      state.markerCounts = (await invoke('email_marker_counts', { accountId: state.accountId })) || [];
    } catch (e) {
      state.markerCounts = [];
    }
  }

  function toast(message, type) {
    if (typeof window.showNotification === 'function') {
      window.showNotification(message, type || 'info');
      return;
    }
    const el = $('#mail-toast');
    if (!el) return;
    el.textContent = message;
    el.classList.add('show');
    clearTimeout(el._t);
    el._t = setTimeout(() => el.classList.remove('show'), 2200);
  }

  /**
   * 应用内确认框（Tauri v2 默认不提供 window.confirm，会抛
   * "dialog.confirm not allowed"）。返回 Promise<boolean>。
   */
  let confirmResolver = null;

  function confirmDialog(message, options) {
    const opts = options || {};
    let mask = $('#mail-confirm-mask');
    if (!mask) {
      mask = document.createElement('div');
      mask.id = 'mail-confirm-mask';
      mask.className = 'mail-modal-mask mail-confirm-mask';
      mask.innerHTML = `
        <div class="mail-modal" style="width:420px">
          <div class="mail-modal-head">
            <span id="mail-confirm-title">确认</span>
          </div>
          <div class="mail-form">
            <div class="mail-confirm-text" id="mail-confirm-text"></div>
            <div class="mail-form-actions">
              <button class="btn btn-sm btn-primary" id="mail-confirm-cancel">取消</button>
              <button class="btn btn-sm btn-primary" id="mail-confirm-ok">确定</button>
            </div>
          </div>
        </div>`;
      document.body.appendChild(mask);
    }

    const finish = (value) => {
      mask.classList.remove('show');
      const resolve = confirmResolver;
      confirmResolver = null;
      if (resolve) resolve(value);
    };

    // 若上一次确认框还开着，先按取消收尾，避免 Promise 悬挂
    if (confirmResolver) finish(false);

    $('#mail-confirm-title').textContent = opts.title || '确认';
    $('#mail-confirm-text').textContent = String(message || '');
    $('#mail-confirm-ok').textContent = opts.okText || '确定';
    $('#mail-confirm-cancel').textContent = opts.cancelText || '取消';
    $('#mail-confirm-ok').onclick = () => finish(true);
    $('#mail-confirm-cancel').onclick = () => finish(false);
    mask.onclick = (e) => { if (e.target === mask) finish(false); };

    return new Promise((resolve) => {
      confirmResolver = resolve;
      mask.classList.add('show');
      setTimeout(() => {
        const ok = $('#mail-confirm-ok');
        if (ok) ok.focus();
      }, 30);
    });
  }

  /* ───────── 发送结果未知（待核实）持久化 ───────── */
  function newOperationId() {
    try {
      if (window.crypto && typeof window.crypto.randomUUID === 'function') return window.crypto.randomUUID();
    } catch (e) { /* fall through */ }
    return 'mail-' + Date.now() + '-' + Math.random().toString(16).slice(2, 10);
  }

  function mailErrorText(e) {
    if (e == null) return '未知错误';
    if (typeof e === 'string') return e;
    if (e && e.message) return String(e.message);
    try { return JSON.stringify(e); } catch (_) { return String(e); }
  }

  function isUnknownSendError(e) {
    return mailErrorText(e).includes('发送结果未知');
  }

  function snapshotPayload(payload) {
    const src = payload || {};
    return {
      accountId: String(src.accountId || ''),
      to: String(src.to || ''),
      cc: String(src.cc || ''),
      subject: String(src.subject || ''),
      body: String(src.body || ''),
      bodyHtml: String(src.bodyHtml || ''),
      attachments: (Array.isArray(src.attachments) ? src.attachments : []).map((a) => ({
        filename: String((a && a.filename) || ''),
        mime: String((a && a.mime) || 'application/octet-stream'),
        dataBase64: String((a && a.dataBase64) || ''),
        size: Number(a && a.size) || 0,
      })),
    };
  }

  function payloadFingerprint(payload) {
    const text = JSON.stringify(snapshotPayload(payload));
    let h = 2166136261;
    for (let i = 0; i < text.length; i += 1) {
      h ^= text.charCodeAt(i);
      h = Math.imul(h, 16777619);
    }
    return text.length + ':' + (h >>> 0).toString(16);
  }

  function composePayload(c) {
    const value = (id, fallback) => {
      const el = $('#' + id);
      return el ? el.value : fallback;
    };
    return snapshotPayload({
      accountId: state.accountId,
      to: String(value('compose-to', c && c.to) || '').trim(),
      cc: String(value('compose-cc', c && c.cc) || '').trim(),
      subject: String(value('compose-subject', c && c.subject) || '').trim(),
      body: value('compose-body', c && c.body) || '',
      bodyHtml: '',
      attachments: (c && c.attachments) || [],
    });
  }

  function normalizePendingRecord(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const operationId = raw.operationId ? String(raw.operationId) : '';
    if (!operationId) return null;
    const payload = snapshotPayload(raw.payload || {});
    if (!payload.to && !payload.subject && !payload.body) return null;
    return {
      operationId,
      createdAt: Number(raw.createdAt) || Date.now(),
      updatedAt: Number(raw.updatedAt) || Date.now(),
      lastError: raw.lastError ? String(raw.lastError) : '',
      subjectForRecord: raw.subjectForRecord ? String(raw.subjectForRecord) : (payload.subject || payload.to || '邮件'),
      draftId: raw.draftId ? String(raw.draftId) : null,
      fingerprint: raw.fingerprint ? String(raw.fingerprint) : payloadFingerprint(payload),
      payload,
    };
  }

  function readPendingSends() {
    try {
      const raw = window.localStorage.getItem(PENDING_SENDS_KEY);
      if (!raw) return [];
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) return [];
      const list = [];
      const seen = new Set();
      parsed.forEach((item) => {
        const rec = normalizePendingRecord(item);
        if (!rec || seen.has(rec.operationId)) return;
        seen.add(rec.operationId);
        list.push(rec);
      });
      return list;
    } catch (e) {
      return [];
    }
  }

  function persistPendingSends() {
    try {
      window.localStorage.setItem(PENDING_SENDS_KEY, JSON.stringify(state.pendingSends || []));
      state.pendingPersistError = '';
      return { ok: true };
    } catch (e) {
      const message = mailErrorText(e);
      state.pendingPersistError = message;
      return { ok: false, error: message };
    }
  }

  function findPendingSend(operationId) {
    if (!operationId) return null;
    return (state.pendingSends || []).find((r) => r.operationId === operationId) || null;
  }

  function updatePendingSend(record, options) {
    const opts = options || {};
    const list = (state.pendingSends || []).filter((r) => r.operationId !== record.operationId);
    list.push(record);
    state.pendingSends = list;
    const saved = persistPendingSends();
    renderPendingSends();
    if (!saved.ok && !opts.silentStorageWarning) {
      toast('待确认发送记录无法写入本地存储（' + saved.error + '），仅本次会话有效；请勿重复发送，重启前请先到已发送/服务器核实。', 'warning');
    }
    return saved;
  }

  function removePendingSend(operationId, options) {
    const opts = options || {};
    const before = state.pendingSends || [];
    const list = before.filter((r) => r.operationId !== operationId);
    if (list.length === before.length) return { removed: false, stored: true };
    state.pendingSends = list;
    const saved = persistPendingSends();
    renderPendingSends();
    if (!saved.ok && !opts.silentStorageWarning) {
      toast('待确认记录已处理，但本地存储写入失败（' + saved.error + '），重启后提示可能再次出现；请勿重复发送。', 'warning');
    }
    return { removed: true, stored: saved.ok, error: saved.error };
  }

  function pendingSendCardHtml(rec, retrying) {
    const p = rec.payload || {};
    const attachments = Array.isArray(p.attachments) ? p.attachments.length : 0;
    const time = new Date(rec.createdAt || rec.updatedAt || Date.now());
    const timeText = typeof time.toLocaleString === 'function' ? time.toLocaleString() : '';
    const opAttr = esc(rec.operationId);
    return `<div style="background:#fff7e6;border:1px solid #f2c97d;border-radius:10px;padding:10px 12px;margin-bottom:8px;box-shadow:0 6px 18px rgba(15,23,42,.12);color:#7a4a00;font-size:12px;line-height:1.6;" data-pending-card="${opAttr}">
      <div style="font-weight:700;font-size:13px;color:#8a4b00;">⚠ 发送结果未知，可能已送达</div>
      <div style="margin-top:4px;color:#6b4a1b;">收件人：${esc(p.to || '')}${p.cc ? '；抄送：' + esc(p.cc) : ''}${attachments ? '；附件 ' + attachments + ' 个' : ''}</div>
      <div style="color:#6b4a1b;">主题：${esc(p.subject || '(无主题)')}${timeText ? ' · ' + esc(timeText) : ''}</div>
      <div style="margin-top:4px;color:#6b4a1b;">请先到「已发送」或邮箱服务器核实是否已送达。重试会复用同一 Message-ID，但若邮件其实已发出仍可能造成重复投递；系统不会自动重发。</div>
      ${rec.lastError ? `<div style="margin-top:4px;color:#8b5e34;word-break:break-word;">${esc(String(rec.lastError).slice(0, 300))}</div>` : ''}
      <div style="display:flex;gap:8px;flex-wrap:wrap;margin-top:8px;">
        <button type="button" class="btn btn-sm btn-primary" data-pending-retry="${opAttr}" ${retrying ? 'disabled' : ''}>已核实，重试原邮件（复用同一 Message-ID）</button>
        <button type="button" class="btn btn-sm" data-pending-ignore="${opAttr}" ${retrying ? 'disabled' : ''}>已核实已发送/忽略</button>
      </div>
    </div>`;
  }

  function renderPendingSends() {
    const host = $('#mail-pending-sends');
    if (!host) return;
    const list = state.pendingSends || [];
    if (!list.length) {
      host.style.display = 'none';
      host.innerHTML = '';
      return;
    }
    host.style.display = 'block';
    const warning = state.pendingPersistError
      ? `<div style="background:#fff0f0;border:1px solid #f0b4b4;border-radius:8px;padding:7px 10px;margin-bottom:8px;color:#9f2d35;font-size:11.5px;">待确认记录写入本地存储失败（${esc(state.pendingPersistError)}），重启后可能丢失；请勿重复发送，并先到已发送/服务器核实。</div>`
      : '';
    host.innerHTML = `<div style="max-height:50vh;overflow:auto;">${warning}${list.map((rec) => pendingSendCardHtml(rec, !!state.pendingRetrying)).join('')}</div>`;
    host.querySelectorAll('[data-pending-retry]').forEach((btn) => {
      btn.addEventListener('click', () => { retryPendingSend(btn.getAttribute('data-pending-retry')); });
    });
    host.querySelectorAll('[data-pending-ignore]').forEach((btn) => {
      btn.addEventListener('click', () => { ignorePendingSend(btn.getAttribute('data-pending-ignore')); });
    });
  }

  function composeSendButtons() {
    return ['#compose-send', '#compose-send-2'].map((id) => $(id)).filter(Boolean);
  }

  function markComposePendingOperation(c, operationId) {
    if (!c) return;
    c.pendingOperationId = operationId;
    c.operationId = operationId;
    composeSendButtons().forEach((b) => { b.disabled = true; b.textContent = '待核实'; });
    setComposeStatus('发送结果未知，待核实；请使用页面顶部提示处理');
  }

  function restoreComposeSendButtons(c) {
    if (!c || state.compose !== c) return;
    composeSendButtons().forEach((b) => { b.disabled = false; b.textContent = '发送'; });
  }

  // 待确认记录被处理（重试成功/明确失败/人工忽略）后，同步当前撰写区状态。
  function settleComposeAfterPending(rec, outcome) {
    const c = state.compose;
    if (!c || c.pendingOperationId !== rec.operationId) return false;
    if (outcome === 'success') {
      const currentFp = payloadFingerprint(composePayload(c));
      if (currentFp === rec.fingerprint) {
        if (c.timer) clearTimeout(c.timer);
        state.compose = null;
        state.composeMounted = false;
        renderReader();
        return true;
      }
      c.pendingOperationId = null;
      c.operationId = newOperationId();
      c.operationFingerprint = null;
      restoreComposeSendButtons(c);
      setComposeStatus('原邮件已重试发送；当前编辑内容已变更，将作为新邮件发送');
      return false;
    }
    if (outcome === 'ignore') {
      c.pendingOperationId = null;
      c.operationId = newOperationId();
      c.operationFingerprint = null;
      restoreComposeSendButtons(c);
      setComposeStatus('待确认发送记录已清除');
      return false;
    }
    if (outcome === 'ordinary-failure') {
      c.pendingOperationId = null;
      restoreComposeSendButtons(c);
      setComposeStatus('');
      return false;
    }
    return false;
  }

  async function retryPendingSend(operationId) {
    const rec = findPendingSend(operationId);
    if (!rec || state.pendingRetrying) return;
    const payload = snapshotPayload(rec.payload);
    if (!payload.accountId) {
      toast('待重试邮件缺少账号信息，无法安全重试，请到已发送/服务器核实处理', 'error');
      return;
    }
    const ok = await confirmDialog(
      '请确认已到邮箱「已发送」或服务器核实过这封邮件尚未送达。\n\n重试将使用保存的原邮件内容，并复用同一 operation ID / Message-ID；如果邮件其实已经送达，仍可能造成重复投递。',
      { title: '重试发送结果未知的邮件', okText: '确认重试', cancelText: '取消' }
    );
    if (!ok) return;
    state.pendingRetrying = true;
    renderPendingSends();
    try {
      const outcome = await invoke('email_send', {
        req: Object.assign({}, payload, { operationId: rec.operationId }),
      });
      removePendingSend(rec.operationId);
      recordEmailOperation(rec.subjectForRecord || payload.subject || payload.to || '邮件', '发送成功（已核实后重试）');
      await applyPendingRetrySuccess(rec, outcome);
    } catch (e) {
      const err = mailErrorText(e);
      if (isUnknownSendError(e)) {
        updatePendingSend(Object.assign({}, rec, {
          updatedAt: Date.now(),
          lastError: err,
          payload: snapshotPayload(rec.payload),
        }));
        toast('重试后发送结果仍未知：邮件可能已发出，请再次到已发送/服务器核实，不会自动重发。', 'warning');
      } else {
        removePendingSend(rec.operationId);
        settleComposeAfterPending(rec, 'ordinary-failure');
        recordEmailOperation(rec.subjectForRecord || payload.subject || payload.to || '邮件', '发送失败 · ' + err);
        toast('重试发送失败：' + err, 'error');
      }
    } finally {
      state.pendingRetrying = false;
      renderPendingSends();
    }
  }

  async function applyPendingRetrySuccess(rec, outcome) {
    settleComposeAfterPending(rec, 'success');
    const composeUsesDraft = !!(state.compose && rec.draftId && state.compose.draftId === rec.draftId);
    if (rec.draftId && !composeUsesDraft) {
      invoke('email_draft_discard', { messageId: rec.draftId }).catch(() => {});
      if (state.detail && state.detail.summary && state.detail.summary.id === rec.draftId) {
        state.detail = null;
        state.selectedId = null;
      }
    }
    await loadAccount();
    toast(outcome && outcome.localSaved === false
      ? '邮件已发送（本地记录失败，可在服务器「已发送」查看）'
      : '邮件已发送');
    if (outcome && outcome.archived === false && outcome.messageId) {
      const accountId = rec.payload.accountId || state.accountId;
      const retry = await confirmDialog(
        '邮件已发送，但未归档到服务器「已发送」。\n' + (outcome.archiveError || '') +
        '\n\n是否重试归档？（只重试归档，不会重新发送邮件）',
        { title: '归档失败', okText: '重试归档', cancelText: '稍后再说' }
      );
      if (retry && outcome.messageId) {
        invoke('email_archive_sent', { accountId, messageId: outcome.messageId })
          .then(() => toast('已归档到服务器'))
          .catch((e) => toast('归档失败：' + e, 'error'));
      }
    }
  }

  async function ignorePendingSend(operationId) {
    const rec = findPendingSend(operationId);
    if (!rec || state.pendingRetrying) return;
    const ok = await confirmDialog(
      '请确认已到已发送/服务器核实过这封邮件，或决定不再重试。\n\n清除后将删除待确认记录，不会发送邮件；当前编辑区内容保持不变（若未改动，后续发送将视为新邮件）。',
      { title: '清除待确认发送', okText: '确认已核实/忽略', cancelText: '取消' }
    );
    if (!ok) return;
    const res = removePendingSend(rec.operationId, { silentStorageWarning: true });
    recordEmailOperation(rec.subjectForRecord || rec.payload.subject || rec.payload.to || '邮件', '发送结果未知 · 已人工核实/忽略');
    settleComposeAfterPending(rec, 'ignore');
    toast(res.stored
      ? '已清除待确认发送记录'
      : '已清除待确认发送，但本地存储写入失败，重启后提示可能再次出现；请勿重复发送', res.stored ? 'info' : 'warning');
  }

  /* ───────── DOM ───────── */
  function ensureDom() {
    if ($('#mail-app')) return;
    setupMailSyncEvents();
    const app = document.createElement('div');
    app.id = 'mail-app';
    app.className = 'mail-app';
    // macOS 使用透明叠加标题栏：给左上角红黄绿系统按钮让出位置，避免遮挡返回按钮。
    // 仅桌面端 Mac 需要，Windows / 浏览器页面维持原布局。
    app.classList.toggle(
      'is-macos',
      /Mac/i.test(navigator.userAgent || '') && !!(window.__TAURI__ && window.__TAURI__.window)
    );
    app.innerHTML = `
      <header class="mail-top">
        <button class="btn btn-primary btn-sm" id="mail-back" title="返回">返回</button>
        <button class="btn btn-success btn-sm" id="mail-assistant" title="小助手">
          <svg width="19" height="19" viewBox="0 0 32 32" id="icon" xmlns="http://www.w3.org/2000/svg" fill="#fff">
                <path d="M16,19a6.9908,6.9908,0,0,1-5.833-3.1287l1.666-1.1074a5.0007,5.0007,0,0,0,8.334,0l1.666,1.1074A6.9908,6.9908,0,0,1,16,19Z"/>
                <path d="M20,8a2,2,0,1,0,2,2A1.9806,1.9806,0,0,0,20,8Z"/><path d="M12,8a2,2,0,1,0,2,2A1.9806,1.9806,0,0,0,12,8Z"/>
                <path d="M17.7358,30,16,29l4-7h6a1.9966,1.9966,0,0,0,2-2V6a1.9966,1.9966,0,0,0-2-2H6A1.9966,1.9966,0,0,0,4,6V20a1.9966,1.9966,0,0,0,2,2h9v2H6a3.9993,3.9993,0,0,1-4-4V6A3.9988,3.9988,0,0,1,6,2H26a3.9988,3.9988,0,0,1,4,4V20a3.9993,3.9993,0,0,1-4,4H21.1646Z"/>
                <rect id="_Transparent_Rectangle_" data-name="&lt;Transparent Rectangle&gt;" class="cls-1"/>
            </svg>   
        </button>  
        <button class="btn btn-warning btn-sm" id="mail-add-account-inline" title="添加邮箱账号" hidden>添加账号</button>
        <button class="btn btn-sm btn-danger mail-account-remove" id="mail-remove-account-inline" title="移除当前账号" aria-label="移除当前账号" hidden>移除当前账号</button>
        <div class="mail-search">
          <input id="mail-search" placeholder="搜索主题、发件人、正文…" autocomplete="off" />
        </div>
        <div class="mail-top-actions">
          <span class="mail-status" id="mail-status"></span>
          <button class="btn btn-sm btn-success" id="mail-sync">同步</button>
          <button class="btn btn-primary btn-sm" id="mail-compose">写邮件</button>
        </div>
      </header>
      <div class="mail-body">
        <aside class="mail-rail" id="mail-rail"></aside>
        <section class="mail-list-pane">
          <div class="mail-list-head">
            <div class="mail-list-title" id="mail-list-title">收件箱</div>
            <div class="mail-list-tools" id="mail-list-tools"></div>
          </div>
          <div class="mail-batch-bar" id="mail-batch-bar"></div>
          <div class="mail-list" id="mail-list"></div>
        </section>
        <section class="mail-reader" id="mail-reader">
          <div class="mail-empty"><div class="mail-empty-icon">${icon('mail', 34)}</div><div>选择一封邮件开始阅读</div></div>
        </section>
      </div>

      <div class="mail-modal-mask" id="mail-account-mask">
        <div class="mail-modal mail-account-modal">
          <div class="mail-modal-head">
            <div>
              <span class="mail-modal-kicker">邮箱账号</span>
              <span class="mail-account-title" id="mail-account-title">添加邮箱账号</span>
            </div>
            <button class="setting-modal-close" id="mail-account-close">×</button>
          </div>
          <div class="mail-form mail-account-form">
            <label>显示名称<input id="f-name" placeholder="工作邮箱" /></label>
            <label>邮箱地址<input id="f-email" placeholder="you@example.com" /></label>
            <div class="mail-account-recognized" id="f-recognized"></div>
            <div id="f-guide"></div>
            <label><span id="f-pass-label">密码 / 应用专用密码</span><input id="f-pass" type="password" placeholder="不会写入本地数据库" autocomplete="new-password" /></label>
            <div class="mail-form-tip">密码只写入系统凭据库（keyring），不写入本地数据库。</div>
            <details class="mail-account-advanced" id="f-advanced">
              <summary>
                <span>高级设置 · IMAP / SMTP 服务器与端口</span>
                <span class="mail-account-pill" id="f-advanced-pill">手动填写</span>
              </summary>
              <div class="mail-form-grid">
                <label>IMAP 服务器<input id="f-imap-host" placeholder="imap.example.com" /></label>
                <label>端口<input id="f-imap-port" type="number" value="993" /></label>
              </div>
              <div class="mail-form-grid">
                <label>SMTP 服务器<input id="f-smtp-host" placeholder="smtp.example.com" /></label>
                <label>端口<input id="f-smtp-port" type="number" value="465" /></label>
              </div>
            </details>
            <div class="mail-account-error" id="f-error" hidden></div>
          </div>
          <div class="mail-form-actions mail-account-footer">
            <button class="btn btn-sm" id="mail-account-cancel">取消</button>
            <button class="btn btn-sm btn-primary" id="mail-account-save">测试并保存</button>
          </div>
        </div>
      </div>

      <aside class="mail-assistant doc-qa-panel" id="mail-assistant-dock">
        <div class="doc-qa-header-top">
          <div class="doc-qa-header" style="padding: 8px;">
            <div class="doc-qa-file">
              <span class="doc-qa-title">小助手</span>
              <span class="doc-qa-file-name" id="mail-as-sub">未选择邮件</span>
            </div>
            <span style="flex:1"></span>
            <button class="doc-qa-mini-btn" id="mail-as-new" title="开启新对话">新对话</button>
            <button class="doc-qa-mini-btn" id="mail-as-close" style="border:none;" title="收起小助手">×</button>
          </div>
        </div>
        <div class="doc-qa-actions" id="mail-as-chips"></div>
        <div class="doc-qa-body">
          <div class="doc-qa-messages" id="mail-as-msgs"></div>
        </div>
        <div class="doc-qa-hint" id="mail-as-hint"></div>
        <div class="doc-qa-input-area">
          <div class="doc-qa-textarea-wrap">
            <textarea id="mail-as-text" rows="4" placeholder="对当前邮件提问（Enter 发送，Shift+Enter 换行）"></textarea>
          </div>
          <button id="mail-as-send" title="发送消息" aria-label="发送">
            <svg viewBox="0 0 24 24" width="14" height="14" fill="currentColor">
              <path d="M2.01 21L23 12 2.01 3 2 10l15 2-15 2z" />
            </svg>
          </button>
        </div>
      </aside>

      <div class="mail-modal-mask" id="mail-sediment-mask">
        <div class="mail-compose" style="width:720px">
          <div class="mail-modal-head">
            <span>沉淀到知识库</span>
            <button class="btn btn-sm" id="mail-sediment-close">×</button>
          </div>
          <div class="mail-form">
            <label>模式
              <select id="sed-mode">
                <option value="summary">摘要卡片</option>
                <option value="original">原始邮件</option>
                <option value="decision">决策记录</option>
                <option value="tech">技术方案</option>
                <option value="notes">学习笔记</option>
              </select>
            </label>
            <div class="mail-form-grid">
              <label>目标目录<input id="sed-dir" value="邮件沉淀" /></label>
              <label>文件名<input id="sed-name" /></label>
            </div>
            <label>Markdown 预览（可编辑）<textarea id="sed-content" rows="14"></textarea></label>
            <div class="mail-form-tip">原邮件与生成文档是两个独立对象；文档会保留来源邮件链接。</div>
            <div class="mail-form-actions">
              <button class="btn btn-sm" id="mail-sediment-cancel">取消</button>
              <button class="btn btn-sm btn-primary" id="mail-sediment-save">生成文档</button>
            </div>
          </div>
        </div>
      </div>

      <div id="mail-pending-sends" style="position:fixed;left:50%;top:50px;transform:translateX(-50%);z-index:3090;width:min(760px,calc(100vw - 32px));display:none;"></div>
      <div class="mail-toast" id="mail-toast"></div>
    `;
    document.body.appendChild(app);
    renderPendingSends();

    $('#mail-back').addEventListener('click', close);
    $('#mail-assistant').addEventListener('click', () => toggleAssistant());
    $('#mail-as-close').addEventListener('click', () => closeAssistant());
    $('#mail-as-send').addEventListener('click', () => askAssistant($('#mail-as-text').value));
    $('#mail-as-new').addEventListener('click', () => {
      if (!state.detail) return;
      resetAssistant();
      openAssistant();
    });
    $('#mail-as-text').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        askAssistant($('#mail-as-text').value);
      }
    });
    $('#mail-sediment-close').addEventListener('click', closeSediment);
    $('#mail-sediment-cancel').addEventListener('click', closeSediment);
    $('#mail-sediment-save').addEventListener('click', saveSediment);
    $('#sed-mode').addEventListener('change', () => refreshSedimentPreview());
    $('#mail-sediment-mask').addEventListener('click', (e) => {
      if (e.target.id === 'mail-sediment-mask') closeSediment();
    });
    $('#mail-sync').addEventListener('click', () => syncNow());
    $('#mail-compose').addEventListener('click', async () => {
      if (!(await confirmDiscardCompose())) return;
      openCompose();
    });
    $('#mail-account-close').addEventListener('click', hideAccountForm);
    $('#mail-account-cancel').addEventListener('click', hideAccountForm);
    $('#mail-account-save').addEventListener('click', saveAccount);
    $('#mail-account-mask').addEventListener('click', (e) => {
      if (e.target.id === 'mail-account-mask') hideAccountForm();
    });
    $('#mail-remove-account-inline').addEventListener('click', removeAccount);
    $('#mail-add-account-inline').addEventListener('click', showAccountForm);
    let searchTimer = null;
    $('#mail-search').addEventListener('input', (e) => {
      state.query = e.target.value;
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => loadMessages(), 350);
    });
    let accountEmailTimer = null;
    $('#f-email').addEventListener('input', () => {
      clearTimeout(accountEmailTimer);
      accountEmailTimer = setTimeout(refreshAccountProvider, 220);
    });
    $('#f-email').addEventListener('blur', () => {
      clearTimeout(accountEmailTimer);
      refreshAccountProvider();
    });
    ['f-email', 'f-name', 'f-pass', 'f-imap-host', 'f-imap-port', 'f-smtp-host', 'f-smtp-port']
      .forEach((id) => {
        const input = $('#' + id);
        if (input) input.addEventListener('input', hideAccountError);
      });

    document.addEventListener('visibilitychange', () => {
      const app = $('#mail-app');
      if (!app || !app.classList.contains('show')) return;
      if (document.hidden) return;
      // 回到前台：先刷新本地缓存，再请求后端做一次新增增量。
      // 自动收信由 Rust 常驻服务负责，不再依赖页面可见性和前端定时器。
      refreshMailView();
      requestSync();
    });
  }

  const MAIL_PROVIDERS = {
    '163': {
      name: '163 邮箱',
      badge: '163',
      guideTitle: '163 邮箱配置指引',
      lead: '163 邮箱需要「客户端授权码」，不是网页登录密码。',
      steps: [
        { text: '打开 <b>163 邮箱</b>并登录', link: { label: '打开 163 邮箱', url: 'https://mail.163.com/' } },
        { text: '进入 <b>设置 → 账户与安全 → 客户端设置</b><span class="mail-guide-extra">（旧版界面：设置 → POP3/SMTP/IMAP）</span>' },
        { text: '开启 <b>IMAP/SMTP 服务</b>，按页面提示完成验证' },
        { text: '新增或生成<b>客户端授权码</b>，复制后粘贴到下方密码框' },
      ],
      serverNote: '服务器已自动填好：<b>imap.163.com:993</b> · <b>smtp.163.com:465</b>',
      passwordLabel: '授权码 / 客户端授权码',
      passwordPlaceholder: '粘贴 163 客户端授权码（不是登录密码）',
      failure: '连接失败：请确认填写的是 163 客户端授权码，而不是网页登录密码；并确认邮箱网页中已开启 IMAP/SMTP 服务。',
      failureLink: { label: '打开 163 邮箱', url: 'https://mail.163.com/' },
      servers: {
        'f-imap-host': 'imap.163.com', 'f-imap-port': '993',
        'f-smtp-host': 'smtp.163.com', 'f-smtp-port': '465',
      },
    },
    'gmail': {
      name: 'Gmail',
      badge: 'Google',
      guideTitle: 'Gmail 配置指引',
      lead: 'Gmail 需要「应用专用密码」，不能填写 Google 登录密码。',
      steps: [
        { text: '开启 <b>Google 两步验证</b>', link: { label: '打开两步验证', url: 'https://myaccount.google.com/signinoptions/two-step-verification' } },
        { text: '创建<b>应用专用密码</b>（应用名称可填写 mdgo）', link: { label: '打开应用专用密码', url: 'https://myaccount.google.com/apppasswords' } },
        { text: '复制生成的 <b>16 位密码</b>，粘贴到下方密码框' },
        { text: '如连接失败，检查 Gmail <b>设置 → 转发和 POP/IMAP</b> 中已启用 IMAP', link: { label: '打开 IMAP 设置', url: 'https://mail.google.com/mail/u/0/#settings/fwdandpop' } },
      ],
      serverNote: '服务器已自动填好：<b>imap.gmail.com:993</b> · <b>smtp.gmail.com:465</b>',
      passwordLabel: '应用专用密码',
      passwordPlaceholder: '粘贴 16 位 Google 应用专用密码',
      failure: '连接失败：请确认填写的是 16 位 Google 应用专用密码，并已开启两步验证。若应用专用密码页面不可用，账号可能尚未开启两步验证，或 Workspace 管理员未允许应用专用密码。',
      failureLink: { label: '重新打开应用专用密码', url: 'https://myaccount.google.com/apppasswords' },
      servers: {
        'f-imap-host': 'imap.gmail.com', 'f-imap-port': '993',
        'f-smtp-host': 'smtp.gmail.com', 'f-smtp-port': '465',
      },
    },
    'qq': {
      name: 'QQ 邮箱',
      badge: 'QQ',
      guideTitle: 'QQ 邮箱配置指引',
      lead: 'QQ 邮箱需要「授权码」，不是 QQ 密码或网页登录密码。',
      steps: [
        { text: '打开 <b>QQ 邮箱</b>并登录', link: { label: '打开 QQ 邮箱', url: 'https://mail.qq.com/' } },
        { text: '进入 <b>设置 → 账户</b>，找到 POP3/IMAP/SMTP 服务' },
        { text: '开启 <b>IMAP/SMTP 服务</b>，按页面提示完成验证并生成授权码' },
        { text: '复制授权码，粘贴到下方密码框' },
      ],
      serverNote: '服务器已自动填好：<b>imap.qq.com:993</b> · <b>smtp.qq.com:465</b>',
      passwordLabel: '授权码',
      passwordPlaceholder: '粘贴 QQ 邮箱授权码（不是 QQ 密码）',
      failure: '连接失败：请确认填写的是 QQ 邮箱授权码，而不是 QQ 登录密码或网页登录密码；并确认邮箱网页中已开启 IMAP/SMTP 服务。',
      failureLink: { label: '打开 QQ 邮箱', url: 'https://mail.qq.com/' },
      servers: {
        'f-imap-host': 'imap.qq.com', 'f-imap-port': '993',
        'f-smtp-host': 'smtp.qq.com', 'f-smtp-port': '465',
      },
    },
  };
  const ACCOUNT_SERVER_IDS = ['f-imap-host', 'f-imap-port', 'f-smtp-host', 'f-smtp-port'];
  let accountAutoServers = {};
  let accountLastProvider;
  let accountLastMode;

  function detectMailProvider(email) {
    const value = String(email || '').trim().toLowerCase();
    const at = value.lastIndexOf('@');
    if (at < 0) return null;
    const domain = value.slice(at + 1);
    if (domain === '163.com' || domain.endsWith('.163.com')) return '163';
    if (domain === 'gmail.com' || domain === 'googlemail.com') return 'gmail';
    if (domain === 'qq.com' || domain.endsWith('.qq.com') || domain === 'foxmail.com' || domain.endsWith('.foxmail.com')) return 'qq';
    return null;
  }

  function mailGuideLink(link) {
    return `<a class="mail-guide-link" href="${esc(link.url)}" target="_blank" rel="noopener noreferrer">${esc(link.label)}</a>`;
  }

  function mailGuideFrame(badge, title, lead, steps, serverNote, neutral) {
    const stepsHtml = steps.length
      ? `<ol class="mail-guide-steps">${steps.map((step, index) => `
          <li>
            <span class="mail-guide-step-no">${index + 1}</span>
            <div class="mail-guide-step-main">${step.text}${step.link ? mailGuideLink(step.link) : ''}</div>
          </li>`).join('')}</ol>`
      : '';
    return `<div class="mail-account-guide">
      <div class="mail-guide-head">
        <span class="mail-guide-badge">${esc(badge)}</span>
        <span class="mail-guide-title">${esc(title)}</span>
      </div>
      <p class="mail-guide-lead">${esc(lead)}</p>
      ${stepsHtml}
      ${serverNote ? `<p class="mail-guide-server"><span class="mail-guide-dot${neutral ? ' neutral' : ''}"></span><span>${serverNote}</span></p>` : ''}
    </div>`;
  }

  function renderMailGuide(key, email) {
    if (!email) {
      return mailGuideFrame(
        '提示',
        '配置指引',
        '请输入完整邮箱地址，系统会自动识别服务商并显示对应的授权码获取步骤。',
        [],
        '当前支持：<b>163 邮箱</b> · <b>Gmail</b> · <b>QQ 邮箱</b>',
        true
      );
    }
    if (!key) {
      return mailGuideFrame(
        '提示',
        '暂未识别该邮箱服务商',
        '请检查邮箱地址是否正确。当前支持 163 邮箱、Gmail、QQ 邮箱。',
        [
          { text: '确认完整邮箱地址，例如 <b>name@163.com</b>、<b>name@gmail.com</b>、<b>name@qq.com</b>' },
          { text: '如果是其他邮箱，请展开下方「高级设置」手动填写 IMAP / SMTP 服务器与端口' },
        ],
        '',
        true
      );
    }
    const p = MAIL_PROVIDERS[key];
    return mailGuideFrame(p.badge, p.guideTitle, p.lead, p.steps, p.serverNote, false);
  }

  function applyAccountAutoServers(key) {
    const preset = key ? MAIL_PROVIDERS[key].servers : null;
    for (const id of ACCOUNT_SERVER_IDS) {
      const input = $('#' + id);
      if (!input) continue;
      const oldAuto = accountAutoServers[id] || '';
      if (!preset) {
        if (oldAuto && input.value === oldAuto) input.value = '';
        accountAutoServers[id] = '';
        continue;
      }
      const next = preset[id];
      if (!input.value.trim() || input.value === oldAuto) input.value = next;
      accountAutoServers[id] = next;
    }
  }

  function hideAccountError() {
    const box = $('#f-error');
    if (!box) return;
    box.hidden = true;
    box.innerHTML = '';
  }

  function showAccountError(message, link) {
    const box = $('#f-error');
    if (!box) {
      toast(message, 'error');
      return;
    }
    box.hidden = false;
    box.innerHTML = esc(message) + (link ? ' ' + mailGuideLink(link) : '');
  }

  function refreshAccountProvider() {
    const emailEl = $('#f-email');
    if (!emailEl) return;
    const email = emailEl.value.trim();
    const key = detectMailProvider(email);
    const mode = !email ? 'empty' : (key || 'unsupported');

    if (key !== accountLastProvider) {
      applyAccountAutoServers(key);
      accountLastProvider = key;
    }
    if (mode !== accountLastMode) {
      const advanced = $('#f-advanced');
      if (advanced) advanced.open = mode === 'unsupported';
      accountLastMode = mode;
    }

    const p = key ? MAIL_PROVIDERS[key] : null;
    const recognized = $('#f-recognized');
    if (recognized) {
      recognized.className = 'mail-account-recognized' + (p ? ' ok' : (email ? ' warn' : ''));
      recognized.textContent = !email ? '' : (p ? `✓ 已识别为 ${p.name}` : '暂未识别该邮箱服务商，当前支持 163 邮箱、Gmail、QQ 邮箱');
    }
    const guide = $('#f-guide');
    if (guide) guide.innerHTML = renderMailGuide(key, email);
    const passLabel = $('#f-pass-label');
    if (passLabel) passLabel.textContent = p ? p.passwordLabel : '密码 / 应用专用密码';
    const pass = $('#f-pass');
    if (pass) pass.placeholder = p ? p.passwordPlaceholder : '不会写入本地数据库';
    const advancedPill = $('#f-advanced-pill');
    if (advancedPill) advancedPill.textContent = p ? '已自动填好' : '手动填写';
    hideAccountError();
  }

  /* ───────── 账号 ───────── */
  async function open() {
    ensureDom();
    renderPendingSends();
    $('#mail-app').classList.add('show');
    if ((state.pendingSends || []).length) {
      toast('有 ' + state.pendingSends.length + ' 封邮件发送结果未知，请查看页面顶部提示并核实处理', 'warning');
    }
    await reloadAccounts();
    requestSync();
    // 进入邮箱后自动打开收件箱第一封
    if (!state.selectedId && state.messages.length) {
      await openMessage(state.messages[0].id);
    }
  }

  function close() {
    const app = $('#mail-app');
    if (app) app.classList.remove('show');
    closeAssistant();
    closeSediment();
    const kp = $('#mail-kpanel');
    if (kp) kp.classList.remove('show');
  }

  async function reloadAccounts() {
    try {
      state.accounts = await invoke('email_accounts_list');
    } catch (e) {
      toast('读取邮箱账号失败：' + e, 'error');
      return;
    }
    renderAccountSelect();
    const account = state.accounts[0] || null;
    if (!account) {
      state.accountId = null;
      state.folders = [];
      state.folderId = null;
      state.messages = [];
      state.selectedId = null;
      state.detail = null;
      state.markerFilter = '';
      state.selected.clear();
      showAccountForm();
      renderRail();
      renderList();
      renderReader();
      return;
    }
    // 单账号模式：即使数据库里残留多个账号，也只显示并使用第一个，不自动删除旧数据。
    state.accountId = account.id;
    await loadAccount();
  }

  function renderAccountSelect() {
    const removeBtn = $('#mail-remove-account-inline');
    const addBtn = $('#mail-add-account-inline');
    const account = state.accounts[0] || null;
    if (removeBtn) {
      removeBtn.hidden = !account;
      removeBtn.disabled = !account;
    }
    if (addBtn) {
      addBtn.hidden = !!account;
    }
  }

  async function loadAccount() {
    if (!state.accountId) return;
    try {
      state.folders = await invoke('email_folders', { accountId: state.accountId });
    } catch (e) {
      toast('读取文件夹失败：' + e, 'error');
      return;
    }
    if (!state.folders.length) {
      await syncNow(true);
      return;
    }
    if (!state.folderId || !state.folders.some((f) => f.id === state.folderId)) {
      const inbox = state.folders.find((f) => f.role === 'inbox') || state.folders[0];
      state.folderId = inbox.id;
    }
    await loadMarkerCounts();
    renderRail();
    await loadMessages();
  }

  /** 请求后端做一次新增增量（非阻塞；结果由 email://changed / email://sync-state 推送）。 */
  async function requestSync() {
    if (!state.accountId) return;
    try {
      await invoke('email_sync_request', {
        accountId: state.accountId,
        folderId: state.folderId || null,
      });
      const status = $('#mail-status');
      if (status) status.textContent = '正在同步…';
    } catch (e) {
      const status = $('#mail-status');
      if (status) status.textContent = '同步失败';
      toast('请求同步失败：' + e, 'error');
    }
  }

  async function syncNow(initial) {
    if (!state.accountId) return;
    state.syncing = true;
    const status = $('#mail-status');
    if (status) status.textContent = initial ? '首次同步准备中…' : '正在同步…';
    try {
      // 只触发新增增量：首次全量由后端常驻服务负责，点击同步不会重启或等待整轮全量。
      await invoke('email_sync_request', {
        accountId: state.accountId,
        folderId: state.folderId || null,
      });
    } catch (e) {
      toast('同步失败：' + e, 'error');
      if (status) status.textContent = '同步失败';
      state.syncing = false;
    }
  }

  async function refreshMailView() {
    if (!state.accountId) return;
    try {
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      if (!state.folderId && state.folders.length) {
        const inbox = state.folders.find((f) => f.role === 'inbox') || state.folders[0];
        state.folderId = inbox.id;
      }
      renderRail();
      const app = $('#mail-app');
      if (app && app.classList.contains('show')) {
        await loadMarkerCounts();
        await loadMessages();
        // 当前打开的是仅索引邮件：正文后台补齐后自动刷新阅读区。
        if (state.selectedId && state.detail && state.detail.bodyState === 'pending') {
          try {
            const refreshed = await invoke('email_message', { messageId: state.selectedId });
            if (refreshed && refreshed.bodyState === 'ready') {
              state.detail = refreshed;
              renderReader();
            }
          } catch (e) { /* 阅读区刷新失败不影响列表 */ }
        }
      }
    } catch (e) { /* 刷新失败不影响下一次事件 */ }
  }

  let mailRefreshTimer = null;
  let mailSyncEventsBound = false;

  function scheduleMailRefresh() {
    if (mailRefreshTimer) clearTimeout(mailRefreshTimer);
    mailRefreshTimer = setTimeout(() => {
      mailRefreshTimer = null;
      refreshMailView();
    }, 450);
  }

  /** 注册后端同步事件（模块加载即注册，不依赖邮件页面是否打开）。 */
  function notifyNewMail(p) {
    if (!p || p.folderRole !== 'inbox' || !(p.newMailCount > 0)) return false;
    const app = $('#mail-app');
    const mailVisible = app && app.classList.contains('show');
    // 正在收件箱页面里时列表会直接刷新，不需要再弹一次；其他页面/窗口隐藏时提示。
    if (mailVisible && state.accountId === p.accountId && state.folderId === p.folderId) return false;
    const count = Number(p.newMailCount) || 1;
    const message = count > 1 ? `收到 ${count} 封新邮件` : '收到 1 封新邮件';
    if (typeof window.showNotification === 'function') {
      window.showNotification('📬 ' + message, 'info', 5000);
      return true;
    }
    return false;
  }

  function setupMailSyncEvents() {
    const eventApi = window.__TAURI__ && window.__TAURI__.event;
    if (!eventApi || typeof eventApi.listen !== 'function' || mailSyncEventsBound) return;
    mailSyncEventsBound = true;
    eventApi.listen('email://changed', (ev) => {
      const p = ev && ev.payload ? ev.payload : ev;
      if (!p) return;
      // 提示不依赖邮件页面是否打开或 state.accountId 是否已初始化，确保后台收信可见。
      notifyNewMail(p);
      if (!state.accountId || p.accountId !== state.accountId) return;
      const app = $('#mail-app');
      if (!app || !app.classList.contains('show')) return;
      scheduleMailRefresh();
    }).catch(() => {});
    eventApi.listen('email://sync-state', (ev) => {
      const p = ev && ev.payload ? ev.payload : ev;
      if (!p || !state.accountId || p.accountId !== state.accountId) return;
      const status = $('#mail-status');
      if (!status) return;
      if (p.mode === 'initial') {
        status.textContent = p.pendingQueue ? `首次同步中…（待处理 ${p.pendingQueue}）` : '首次同步中…';
      } else if (p.mode === 'syncing') {
        status.textContent = '同步中…';
      } else if (p.mode === 'backoff' || p.mode === 'auth_error') {
        status.textContent = p.lastError ? ('同步异常：' + String(p.lastError).slice(0, 80)) : '正在重连…';
        state.syncing = false;
      } else if (p.mode === 'idle') {
        const wasSyncing = state.syncing;
        status.textContent = p.lastError ? ('部分邮件同步失败：' + String(p.lastError).slice(0, 60))
          : (p.lastSuccessAt ? '已同步' : '');
        state.syncing = false;
        // 手动同步前会刷新服务器文件夹列表并清理失效文件夹，完成后同步一次前端文件夹缓存。
        if (state.accountId && (wasSyncing || !state.folders.length)) scheduleMailRefresh();
      } else if (p.mode === 'stopped') {
        status.textContent = '';
      }
    }).catch(() => {});
  }

  function showAccountForm() {
    $('#mail-account-mask').classList.add('show');
    $('#mail-account-title').textContent = '添加邮箱账号';
    ['f-name', 'f-email', 'f-pass', 'f-imap-host', 'f-smtp-host'].forEach((id) => { $('#' + id).value = ''; });
    $('#f-imap-port').value = '993';
    $('#f-smtp-port').value = '465';
    accountAutoServers = {};
    accountLastProvider = undefined;
    accountLastMode = undefined;
    hideAccountError();
    refreshAccountProvider();
  }

  function hideAccountForm() {
    $('#mail-account-mask').classList.remove('show');
  }

  async function saveAccount() {
    const req = {
      displayName: $('#f-name').value.trim() || $('#f-email').value.trim(),
      email: $('#f-email').value.trim(),
      password: $('#f-pass').value,
      username: $('#f-email').value.trim(),
      imapHost: $('#f-imap-host').value.trim(),
      imapPort: Number($('#f-imap-port').value) || 993,
      imapTls: Number($('#f-imap-port').value) === 143 ? 'starttls' : 'ssl',
      smtpHost: $('#f-smtp-host').value.trim(),
      smtpPort: Number($('#f-smtp-port').value) || 465,
      smtpTls: Number($('#f-smtp-port').value) === 587 ? 'starttls' : 'ssl',
    };
    if (!req.email || !req.password || !req.imapHost || !req.smtpHost) {
      showAccountError('请填写邮箱地址、密码 / 授权码以及 IMAP、SMTP 服务器后再测试。');
      return;
    }
    const providerKey = detectMailProvider(req.email);
    if (!providerKey) {
      showAccountError('当前仅支持 163 邮箱、Gmail、QQ 邮箱，请检查邮箱地址是否正确。');
      return;
    }
    const btn = $('#mail-account-save');
    btn.disabled = true;
    btn.textContent = '连接中…';
    try {
      const account = await invoke('email_account_add', { req });
      state.accountId = account.id;
      state.folders = [];
      hideAccountForm();
      await reloadAccounts();
    } catch (e) {
      const p = MAIL_PROVIDERS[providerKey];
      const detail = e == null ? '' : String(e);
      showAccountError(p.failure + (detail ? '（' + detail + '）' : ''), p.failureLink);
    } finally {
      btn.disabled = false;
      btn.textContent = '测试并保存';
    }
  }

  /* ───────── 文件夹 / 列表 ───────── */
  const ROLE_ORDER = ['inbox', 'starred', 'sent', 'drafts', 'archive', 'spam', 'trash'];
  const ROLE_NAME = {
    inbox: '收件箱', starred: '星标', sent: '已发送', drafts: '草稿',
    archive: '归档', spam: '垃圾邮件', trash: '垃圾箱', custom: '文件夹',
  };
  // 与系统文件标记色保持一致
  const MARKER_COLORS = [
    { key: 'red', color: '#ef4444', label: '红色' },
    { key: 'orange', color: '#f97316', label: '橙色' },
    { key: 'green', color: '#22c55e', label: '绿色' },
    { key: 'blue', color: '#3b82f6', label: '蓝色' },
    { key: 'purple', color: '#a855f7', label: '紫色' },
  ];
  const MARKER_MAP = MARKER_COLORS.reduce((acc, m) => { acc[m.key] = m; return acc; }, {});

  function markerDot(marker, size) {
    const m = MARKER_MAP[marker];
    const s = size || 10;
    return '<span class="mail-marker-dot' + (m ? ' on' : '') + '" style="width:' + s
      + 'px;height:' + s + 'px;' + (m ? 'background:' + m.color + ';' : '') + '"></span>';
  }

  /** 文件夹显示名：自定义文件夹用真实名称，系统文件夹用中文角色名。 */
  function folderLabel(f) {
    if (!f) return '';
    if (f.role === 'custom') return f.name || '文件夹';
    return ROLE_NAME[f.role] || f.name || '文件夹';
  }

  const ROLE_ICON = {
    inbox: 'inbox', starred: 'star', sent: 'send', drafts: 'draft', archive: 'archive', spam: 'spam', trash: 'trash', custom: 'folder',
  };

  function renderRail() {
    const rail = $('#mail-rail');
    if (!state.accountId) {
      rail.innerHTML = '<div class="mail-rail-empty">添加账号后显示文件夹</div>';
      return;
    }
    const account = state.accounts.find((a) => a.id === state.accountId);
    const items = state.folders
      .slice()
      .sort((a, b) => {
        const ai = ROLE_ORDER.indexOf(a.role);
        const bi = ROLE_ORDER.indexOf(b.role);
        return (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi) || a.name.localeCompare(b.name);
      })
      .map((f) => {
        const active = f.id === state.folderId ? ' active' : '';
        const count = f.unread ? `<span class="mail-count">${f.unread}</span>` : '';
        return `<div class="mail-folder${active}" data-folder="${esc(f.id)}">
          <span class="mail-folder-ico">${icon(ROLE_ICON[f.role] || 'folder', 15)}</span>
          <span class="mail-folder-name">${esc(folderLabel(f))}</span>
          ${count}
        </div>`;
      }).join('');
    rail.innerHTML = `
      <div class="mail-account-card">
        <span class="mail-avatar" style="background:${colorOf(account ? account.email : '')}">${esc(initials(account ? account.displayName : ''))}</span>
        <div style="width: auto">
          <div class="mail-account-name" title="${esc(account ? account.displayName : '')}">${esc(account ? account.displayName : '')}</div>
          <div class="mail-account-mail" title="${esc(account ? account.email : '')}">${esc(account ? account.email : '')}</div>
        </div>
      </div>
      <div class="mail-folder-list">${items}</div>
      <div class="mail-marker-section">
        <div class="mail-marker-title">标记</div>
        ${MARKER_COLORS.map((c) => {
          const hit = state.markerCounts.find((x) => x.color === c.key);
          const count = hit ? hit.count : 0;
          return `<div class="mail-marker-item${state.markerFilter === c.key ? ' active' : ''}" data-marker-filter="${c.key}">
            ${markerDot(c.key, 10)}
            <span class="mail-marker-name">${c.label}</span>
            ${count ? `<span class="mail-count">${count}</span>` : ''}
          </div>`;
        }).join('')}
      </div>
    `;
    rail.querySelectorAll('[data-folder]').forEach((el) => {
      el.addEventListener('click', () => {
        closeKnowledgePanel();
        state.folderId = el.getAttribute('data-folder');
        state.markerFilter = '';
      state.hasMore = false;
      state.messages = [];
        state.selectedId = null;
        state.selected.clear();
        state.detail = null;
        renderRail();
        loadMessages();
        renderReader();
      });
    });
    rail.querySelectorAll('[data-marker-filter]').forEach((el) => {
      el.addEventListener('click', () => {
        closeKnowledgePanel();
        state.markerFilter = el.getAttribute('data-marker-filter');
        state.folderId = '';
        state.selectedId = null;
        state.selected.clear();
        state.detail = null;
        state.hasMore = false;
        state.messages = [];
        renderRail();
        loadMessages();
        renderReader();
      });
    });
  }

  async function removeAccount() {
    if (!state.accountId) return;
    if (!(await confirmDialog('移除当前账号？本地缓存会一并删除，邮件不会从服务器删除。', { title: '移除账号', okText: '移除' }))) return;
    try {
      await invoke('email_account_remove', { accountId: state.accountId });
      state.accountId = null;
      state.folders = [];
      state.folderId = null;
      state.messages = [];
      state.selectedId = null;
      state.selected.clear();
      state.markerFilter = '';
      state.detail = null;
      await reloadAccounts();
      toast('账号已移除');
    } catch (e) {
      toast('移除失败：' + e, 'error');
    }
  }

  const PAGE_SIZE = 50;

  async function loadMessages(append) {
    if (!state.accountId || (!state.folderId && !state.markerFilter)) return;
    if (!append) { state.page = 1; state.selected.clear(); }
    state.loading = true;
    try {
      const rows = await invoke('email_messages', {
        query: {
          accountId: state.accountId,
          folderId: state.markerFilter ? '' : state.folderId,
          marker: state.markerFilter || undefined,
          limit: PAGE_SIZE,
          offset: append ? state.messages.length : 0,
          unreadOnly: false,
          starredOnly: false,
          query: state.query.trim(),
        },
      });
      if (append) {
        const seen = new Set(state.messages.map((m) => m.id));
        for (const m of rows || []) if (!seen.has(m.id)) state.messages.push(m);
      } else {
        state.messages = rows || [];
      }
      state.hasMore = (rows || []).length >= PAGE_SIZE;
      if (append) state.page += 1;
    } catch (e) {
      toast('读取邮件失败：' + e, 'error');
      if (!append) state.messages = [];
    } finally {
      state.loading = false;
    }
    renderList();
  }

  function renderListTools(folder) {
    const tools = $('#mail-list-tools');
    if (!tools) return;
    const allChecked = state.messages.length > 0
      && state.messages.every((m) => state.selected.has(m.id));
    const isTrash = folder && folder.role === 'trash';
    tools.innerHTML = `
      <label class="mail-check-all" title="全选已加载的邮件">
        <input type="checkbox" id="mail-check-all"${allChecked ? ' checked' : ''} />
      </label>
      ${isTrash ? '<button class="btn btn-sm" id="mail-empty-trash">清空垃圾箱</button>' : ''}`;
    const all = $('#mail-check-all');
    if (all) {
      all.addEventListener('change', () => {
        if (all.checked) state.messages.forEach((m) => state.selected.add(m.id));
        else state.selected.clear();
        renderList();
      });
    }
    const empty = $('#mail-empty-trash');
    if (empty) empty.addEventListener('click', () => emptyTrash());
  }

  function renderBatchBar() {
    const bar = $('#mail-batch-bar');
    if (!bar) return;
    const n = state.selected.size;
    if (!n) {
      bar.innerHTML = '';
      bar.classList.remove('show');
      return;
    }
    bar.classList.add('show');
    bar.innerHTML = `
      <span class="mail-batch-count">已选 ${n}</span>
      <button class="btn btn-sm no-shadow" data-batch="seen">标为已读</button>
      <button class="btn btn-sm no-shadow" data-batch="unseen">标为未读</button>
      <select class="btn btn-sm no-shadow" id="mail-batch-marker" title="批量标记">
        <option value="">标记…</option>
        ${MARKER_COLORS.map((c) => `<option value="${c.key}">${c.label}</option>`).join('')}
        <option value="__clear__">清除标记</option>
      </select>
      <button class="btn btn-sm no-shadow" data-batch="archive">归档</button>
      <button class="btn btn-sm no-shadow" data-batch="trash">删除</button>
      <select class="btn btn-sm no-shadow mail-move-select" id="mail-batch-move" title="批量移动到文件夹">
        <option value="">移动到…</option>
        ${state.folders
          .filter((f) => f.id !== state.folderId)
          .map((f) => `<option value="${esc(f.id)}">${esc(folderLabel(f))}</option>`)
          .join('')}
      </select>
      <span style="flex:1"></span>
      <button class="btn btn-sm no-shadow" id="mail-batch-clear">取消选择</button>`;
    bar.querySelectorAll('[data-batch]').forEach((btn) => {
      btn.addEventListener('click', () => runBatch(btn.getAttribute('data-batch')));
    });
    const markerSel = $('#mail-batch-marker');
    if (markerSel) {
      markerSel.addEventListener('change', () => {
        const raw = markerSel.value;
        markerSel.value = '';
        if (!raw) return;
        runBatch('marker', undefined, raw === '__clear__' ? '' : raw);
      });
    }
    const moveSel = $('#mail-batch-move');
    if (moveSel) {
      moveSel.addEventListener('change', () => {
        const target = moveSel.value;
        moveSel.value = '';
        if (target) runBatch('move', target);
      });
    }
    const clear = $('#mail-batch-clear');
    if (clear) {
      clear.addEventListener('click', () => {
        state.selected.clear();
        renderList();
      });
    }
  }

  async function runBatch(action, targetFolderId, marker) {
    const ids = Array.from(state.selected);
    if (!ids.length) return;
    if (action === 'trash' && !(await confirmDialog(`将选中的 ${ids.length} 封邮件移到垃圾箱？`, { title: '批量删除', okText: '移到垃圾箱' }))) return;
    try {
      const req = { accountId: state.accountId, messageIds: ids, action };
      if (action === 'move') req.targetFolderId = targetFolderId;
      if (action === 'marker') req.marker = marker || '';
      const res = await invoke('email_batch', { req });
      state.selected.clear();
      if (action === 'marker') {
        await loadMarkerCounts();
        renderRail();
      }
      if (res && res.failed && res.failed.length) {
        toast(`成功 ${res.succeeded.length} 封，失败 ${res.failed.length} 封`, 'error');
      } else {
        toast(`已处理 ${res ? res.succeeded.length : ids.length} 封邮件`);
      }
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      renderRail();
      await loadMessages();
      if (state.detail && !state.messages.some((m) => m.id === state.detail.summary.id)) {
        state.detail = null;
        state.selectedId = null;
        renderReader();
      }
    } catch (e) {
      toast('批量操作失败：' + e, 'error');
    }
  }

  async function emptyTrash() {
    if (!(await confirmDialog('清空垃圾箱？该操作不可恢复。', { title: '清空垃圾箱', okText: '清空' }))) return;
    try {
      const n = await invoke('email_empty_trash', { accountId: state.accountId });
      state.selected.clear();
      state.detail = null;
      state.selectedId = null;
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      renderRail();
      renderReader();
      await loadMessages();
      toast(`已清空 ${n} 封邮件`);
    } catch (e) {
      toast('清空失败：' + e, 'error');
    }
  }

  /** 只更新列表选中态，避免整表重绘造成闪烁与滚动跳动。 */
  function highlightSelectedRow() {
    const list = $('#mail-list');
    if (!list) return;
    list.querySelectorAll('.mail-row.active').forEach((el) => el.classList.remove('active'));
    if (!state.selectedId) return;
    const row = list.querySelector('.mail-row[data-id="' + CSS.escape(state.selectedId) + '"]');
    if (row) row.classList.add('active');
  }

  function renderList() {
    const list = $('#mail-list');
    const title = $('#mail-list-title');
    const folder = state.folders.find((f) => f.id === state.folderId);
    const markerInfo = MARKER_MAP[state.markerFilter];
    if (title) {
      title.textContent = markerInfo
        ? ('标记 · ' + markerInfo.label)
        : (folder ? (ROLE_NAME[folder.role] || folder.name) : '邮件');
    }
    renderListTools(folder);
    renderBatchBar();
    if (!state.messages.length) {
      list.innerHTML = `<div class="mail-empty-list">${state.loading ? '加载中…' : '暂无邮件'}</div>`;
      return;
    }
    const loadMore = state.hasMore
      ? `<div style="padding:10px;text-align:center"><button class="btn btn-sm" id="mail-load-more">加载更多邮件</button></div>`
      : '';
    list.innerHTML = state.messages.map((m) => {
      const active = m.id === state.selectedId ? ' active' : '';
      const unread = m.unread ? ' unread' : '';
      const checked = state.selected.has(m.id) ? ' checked' : '';
      return `<div class="mail-row${active}${unread}" data-id="${esc(m.id)}">
        <input type="checkbox" class="mail-check" data-check="${esc(m.id)}"${checked} title="选择邮件" />
        <span class="mail-avatar" style="background:${colorOf(m.from.name || m.from.email)}">${esc(initials(m.from.name || m.from.email))}</span>
        <div class="mail-row-main">
          <div class="mail-row-top">
            <span class="mail-from">${esc(m.from.name || m.from.email)}</span>
            <span class="mail-time">${esc(fmtTime(m.date))}</span>
          </div>
          <div class="mail-subject">${esc(m.subject || '(无主题)')}</div>
          <div class="mail-snippet">${esc(m.snippet || '')}</div>
        </div>
        <div class="mail-row-side">
          ${m.hasAttachments ? '<span class="mail-clip">' + icon('clip', 12) + '</span>' : ''}
          <button class="mail-marker-btn" data-marker-open="${esc(m.id)}" title="标记">${markerDot(m.marker, 10)}</button>
          ${m.unread ? '<span class="mail-dot"></span>' : ''}
        </div>
      </div>`;
    }).join('') + loadMore;
    const moreBtn = list.querySelector('#mail-load-more');
    if (moreBtn) moreBtn.addEventListener('click', () => loadMessages(true));
    list.querySelectorAll('[data-check]').forEach((el) => {
      el.addEventListener('click', (e) => e.stopPropagation());
      el.addEventListener('change', () => {
        const id = el.getAttribute('data-check');
        if (el.checked) state.selected.add(id);
        else state.selected.delete(id);
        renderListTools(folder);
        renderBatchBar();
      });
    });
    list.querySelectorAll('[data-id]').forEach((el) => {
      el.addEventListener('click', () => openMessage(el.getAttribute('data-id')));
    });
    list.querySelectorAll('[data-marker-open]').forEach((el) => {
      el.addEventListener('click', (e) => {
        e.stopPropagation();
        const id = el.getAttribute('data-marker-open');
        const msg = state.messages.find((m) => m.id === id);
        openMarkerMenu(el, id, msg ? msg.marker : '');
      });
    });
  }

  let openMessageSeq = 0;

  async function openMessage(id) {
    if (state.compose) {
      if (!(await confirmDiscardCompose())) return;
      if (state.compose.timer) clearTimeout(state.compose.timer);
      state.compose = null;
      state.composeMounted = false;
    }
    const seq = ++openMessageSeq;
    closeKnowledgePanel();
    state.selectedId = id;
    // 选中态与数据无关，先同步切过去，不能只靠 unread 分支里的 renderList
    highlightSelectedRow();
    $('#mail-app').classList.add('reading');
    const summary = state.messages.find((m) => m.id === id);
    if (summary && summary.unread) {
      summary.unread = false;
      invoke('email_set_flags', {
        req: { accountId: state.accountId, messageId: id, seen: true },
      }).catch(() => {});
      renderList();
    }
    try {
      const detail = await invoke('email_message', { messageId: id });
      if (seq !== openMessageSeq) return; // 已切换到其它邮件
      state.detail = detail;
    } catch (e) {
      if (seq !== openMessageSeq) return;
      state.detail = null;
      toast('读取邮件失败：' + e, 'error');
    }
    const folderOfMessage = state.detail
      ? state.folders.find((f) => f.id === state.detail.summary.folderId)
      : null;
    if (folderOfMessage && folderOfMessage.role === 'drafts') {
      await openCompose('draft', state.detail);
      return;
    }
    renderReader();
    if (state.assistantOpen) {
      resetAssistant();
      openAssistant();
    }
  }

  /**
   * 邮件 HTML 清洗：邮件正文是完全不可信的外部输入。
   * - 默认阻止远程图片（防 IP/阅读时间追踪），用户可按邮件或按发件人放行；
   * - 禁止 script/iframe/form/object/embed/style/link/base；
   * - 剥离含外部资源的内联样式（background-image: url(...)）；
   * - 禁止 javascript:/vbscript:/data:text/html 等危险 URL。
   * @returns {{ html: string, blocked: number }}
   */
  function sanitizeHtml(html, allowRemote) {
    if (!html) return { html: '', blocked: 0 };
    const doc = new DOMParser().parseFromString(html, 'text/html');
    doc.querySelectorAll('script, style, iframe, object, embed, form, meta, link, base, svg, math, video, audio, source, track, picture').forEach((n) => n.remove());

    let blocked = 0;
    doc.querySelectorAll('img').forEach((img) => {
      const src = img.getAttribute('src') || '';
      if (!src) return;
      const remote = /^(https?:)?\/\//i.test(src) || /^cid:/i.test(src);
      if (!remote) return; // data: 图片按 MIME/大小由浏览器处理，不追踪
      if (!allowRemote) {
        img.setAttribute('data-blocked-src', src);
        img.removeAttribute('src');
        img.setAttribute('title', '远程图片已阻止加载（保护隐私）');
        blocked += 1;
      }
    });

    doc.querySelectorAll('*').forEach((el) => {
      [...el.attributes].forEach((attr) => {
        const name = attr.name.toLowerCase();
        const value = String(attr.value || '');
        if (name.startsWith('on') || name === 'srcdoc') el.removeAttribute(attr.name);
        // srcset/xlink:href/poster 等可绕过 src 白名单加载远程资源或执行脚本，直接移除以安全为先。
        if (name === 'srcset' || name === 'xlink:href' || name === 'formaction'
          || name === 'action' || name === 'poster' || name === 'background') {
          el.removeAttribute(attr.name);
        }
        if (name === 'style' && (/position\s*:\s*(fixed|absolute|sticky)/i.test(value) || /url\s*\(/i.test(value))) {
          el.removeAttribute(attr.name);
        }
        const normalized = value.replace(/[\u0000-\u0020\u007f-\u009f]/g, '').toLowerCase();
        if (name === 'href') {
          // 链接只允许明确的 schemes，阻止 javascript/vbscript/file/自定义协议。
          if (!/^(https?:|mailto:|tel:|#)/.test(normalized)) el.removeAttribute(attr.name);
        } else if ((name === 'src' || name === 'cite' || name === 'longdesc')
            && /^(javascript|vbscript|data:text\/html)/i.test(normalized)) {
          el.removeAttribute(attr.name);
        }
      });
    });
    return { html: doc.body.innerHTML, blocked };
  }

  function renderReader() {
    const reader = $('#mail-reader');
    if (state.compose) {
      // 已挂载就不要再重建，否则会把用户正在输入的正文/光标重置掉
      if (state.composeMounted && reader.querySelector('.mail-compose-pane')) return;
      reader.innerHTML = renderComposePane();
      bindComposeEvents();
      state.composeMounted = true;
      return;
    }
    if (!state.detail) {
      reader.innerHTML = '<div class="mail-empty"><div class="mail-empty-icon">' + icon('mail', 34) + '</div><div>选择一封邮件开始阅读</div></div>';
      return;
    }
    const m = state.detail;
    const s = m.summary;
    const allowRemote = state.remoteAllowed.has(s.id) || isSenderAllowed(s.from.email);
    const safe = m.bodyHtml ? sanitizeHtml(m.bodyHtml, allowRemote) : { html: '', blocked: 0 };
    const bodyPending = m.bodyState === 'pending' && !m.bodyHtml && !m.bodyText;
    const body = bodyPending
      ? '<div class="mail-empty"><div>邮件正文正在后台下载，稍后会自动显示…</div></div>'
      : (m.bodyHtml
        ? `<div class="mail-html-body">${safe.html}</div>`
        : `<pre class="mail-text">${esc(m.bodyText || s.snippet || '')}</pre>`);
    const imgBanner = safe.blocked
      ? `<div class="mail-img-banner">
          <span class="mail-img-banner-text">此邮件包含 ${safe.blocked} 张远程图片，为保护隐私已阻止加载。</span>
          <button class="btn btn-sm no-shadow" id="mail-load-images">加载本邮件图片</button>
          <button class="btn btn-sm no-shadow" id="mail-allow-sender">始终允许此发件人</button>
        </div>`
      : '';
    const attachments = m.attachments.length
      ? `<div class="mail-attachments">${m.attachments.map((a) => `
          <div class="mail-attach" data-attach="${esc(a.path)}" title="${esc(a.path)}">
            <span class="mail-attach-ico">${esc((a.mime || '').split('/')[1] || 'FILE').toUpperCase().slice(0, 4)}</span>
            <span><div class="mail-attach-name">${esc(a.filename)}</div><div class="mail-attach-size">${(a.size / 1024).toFixed(0)} KB</div></span>
          </div>`).join('')}</div>`
      : '';
    const folders = state.folders.filter((f) => f.id !== s.folder_id);
    reader.innerHTML = `
      <div class="mail-reader-toolbar">
        <button class="btn btn-sm no-shadow" id="mail-reply">回复</button>
        <button class="btn btn-sm no-shadow" id="mail-reply-all">回复全部</button>
        <button class="btn btn-sm no-shadow" id="mail-forward">转发</button>
        <span class="mail-toolbar-sep"></span>
        <button class="btn btn-sm no-shadow" id="mail-unread">${s.unread ? '标为已读' : '标为未读'}</button>
        <button class="btn btn-sm no-shadow" id="mail-archive">归档</button>
        <button class="btn btn-sm no-shadow" id="mail-delete">删除</button>
        <select class="btn btn-sm mail-move-select no-shadow" id="mail-move-select" title="移动到文件夹">
          <option value="">移动到…</option>
          ${folders.map((f) => `<option value="${esc(f.id)}">${esc(folderLabel(f))}</option>`).join('')}
        </select>
        <span class="mail-toolbar-sep"></span>
        <select class="btn btn-sm mail-marker-select no-shadow" id="mail-marker-select" title="标记">
          <option value="">标记…</option>
          ${MARKER_COLORS.map((c) => `<option value="${c.key}"${s.marker === c.key ? ' selected' : ''}>${c.label}</option>`).join('')}
          <option value="__clear__">清除标记</option>
        </select>
        <button class="btn btn-sm no-shadow" id="mail-sediment">沉淀到知识库</button>
        <button class="btn btn-sm no-shadow" id="mail-knowledge">知识关联</button>
      </div>
      <div class="mail-reader-scroll">
        <div class="mail-reader-inner">
          <h1 class="mail-detail-subject">${esc(s.subject || '(无主题)')}</h1>
          <div class="mail-detail-from">
            <span class="mail-avatar" style="background:${colorOf(s.from.name || s.from.email)}">${esc(initials(s.from.name || s.from.email))}</span>
            <div>
              <div class="mail-detail-name">${esc(s.from.name || s.from.email)} <span class="mail-detail-addr">&lt;${esc(s.from.email)}&gt;</span></div>
              <div class="mail-detail-to">收件人：${esc((s.to || []).map((t) => t.email).join(', '))}</div>
            </div>
            <div class="mail-detail-date">${esc(fmtFull(s.date))}</div>
          </div>
          ${imgBanner}
          <div class="mail-detail-body">${body}</div>
          ${attachments}
        </div>
      </div>`;
    const loadImgBtn = $('#mail-load-images');
    if (loadImgBtn) loadImgBtn.addEventListener('click', () => { state.remoteAllowed.add(s.id); renderReader(); });
    const allowSenderBtn = $('#mail-allow-sender');
    if (allowSenderBtn) allowSenderBtn.addEventListener('click', () => { allowSender(s.from.email); renderReader(); });
    $('#mail-reply').addEventListener('click', () => openCompose('reply', m));
    $('#mail-reply-all').addEventListener('click', () => openCompose('replyAll', m));
    $('#mail-forward').addEventListener('click', () => openCompose('forward', m));
    $('#mail-unread').addEventListener('click', () => toggleUnread(s));
    $('#mail-archive').addEventListener('click', () => moveByRole(s, 'archive'));
    $('#mail-delete').addEventListener('click', () => deleteMessage(s));
    $('#mail-marker-select').addEventListener('change', async (e) => {
      const raw = e.target.value;
      if (!raw) return;
      await setMarker(s.id, raw === '__clear__' ? '' : raw);
    });
    $('#mail-sediment').addEventListener('click', () => openSediment(m));
    $('#mail-knowledge').addEventListener('click', () => showKnowledgePanel(m));
    const moveSel = $('#mail-move-select');
    if (moveSel) {
      moveSel.addEventListener('change', () => {
        const target = moveSel.value;
        moveSel.value = '';
        if (target) moveToFolder(s, target);
      });
    }
    reader.querySelectorAll('[data-attach]').forEach((el) => {
      el.addEventListener('click', () => {
        const path = el.getAttribute('data-attach');
        if (!path) return;
        invoke('email_attachment_open', { path }).catch((e) => toast('打开附件失败：' + e, 'error'));
      });
    });
  }

  async function toggleUnread(summary) {
    const next = !summary.unread;
    try {
      await invoke('email_set_flags', {
        req: { accountId: state.accountId, messageId: summary.id, seen: !next },
      });
      summary.unread = next;
      const row = state.messages.find((m) => m.id === summary.id);
      if (row) row.unread = next;
      if (state.detail && state.detail.summary.id === summary.id) {
        state.detail.summary.unread = next;
      }
      renderList();
      renderReader();
      toast(next ? '已标为未读' : '已标为已读');
    } catch (e) {
      toast('更新状态失败：' + e, 'error');
    }
  }

  async function moveToFolder(summary, targetFolderId) {
    if (!targetFolderId || targetFolderId === summary.folder_id) return;
    try {
      await invoke('email_move', {
        req: {
          accountId: state.accountId,
          messageId: summary.id,
          targetFolderId,
        },
      });
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      state.selectedId = null;
      state.detail = null;
      renderRail();
      renderReader();
      await loadMessages();
      toast('已移动');
    } catch (e) {
      toast('移动失败：' + e, 'error');
    }
  }

  async function moveByRole(summary, role) {
    const target = state.folders.find((f) => f.role === role);
    if (!target) {
      toast(role === 'archive' ? '没有归档文件夹' : '没有垃圾箱文件夹', 'error');
      return;
    }
    await moveToFolder(summary, target.id);
  }

  async function deleteMessage(summary) {
    if (!(await confirmDialog('将这封邮件移到垃圾箱？', { title: '删除邮件', okText: '移到垃圾箱' }))) return;
    try {
      await invoke('email_delete', {
        req: { accountId: state.accountId, messageId: summary.id, toTrash: true },
      });
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      state.selectedId = null;
      state.detail = null;
      renderRail();
      renderReader();
      await loadMessages();
      toast('已移到垃圾箱');
    } catch (e) {
      toast('删除失败：' + e, 'error');
    }
  }

  /* ───────── 写信 ───────── */
  function accountEmail() {
    const acc = (state.accounts || []).find((a) => a.id === state.accountId);
    return acc ? acc.email : '';
  }

  function fileToBase64(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const raw = String(reader.result || '');
        const idx = raw.indexOf(',');
        resolve(idx >= 0 ? raw.slice(idx + 1) : '');
      };
      reader.onerror = () => reject(reader.error || new Error('读取文件失败'));
      reader.readAsDataURL(file);
    });
  }

  function formatBytes(n) {
    const size = Number(n) || 0;
    if (size >= 1024 * 1024) return (size / 1024 / 1024).toFixed(1) + ' MB';
    if (size >= 1024) return Math.round(size / 1024) + ' KB';
    return size + ' B';
  }

  function composeTotalSize() {
    const list = (state.compose && state.compose.attachments) || [];
    return list.reduce((sum, a) => sum + (a.size || 0), 0);
  }

  function setComposeStatus(text) {
    const el = $('#compose-status');
    if (el) el.textContent = text || '';
  }

  function renderComposeAttachments() {
    const box = $('#compose-atts');
    if (!box) return;
    const list = (state.compose && state.compose.attachments) || [];
    box.innerHTML = list.map((a, i) => `
      <span class="mail-compose-att">
        <span class="mail-compose-att-name">${esc(a.filename)}</span>
        <span class="mail-compose-att-size">${((a.size || 0) / 1024).toFixed(0)} KB</span>
        <button type="button" class="mail-compose-att-x" data-att-remove="${i}" title="移除附件">×</button>
      </span>`).join('');
    box.querySelectorAll('[data-att-remove]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.compose.attachments.splice(Number(btn.getAttribute('data-att-remove')), 1);
        renderComposeAttachments();
        markComposeDirty();
      });
    });
    const tip = $('#compose-att-tip');
    if (tip) {
      const total = composeTotalSize();
      tip.textContent = list.length ? `${list.length} 个附件 · ${formatBytes(total)}` : '';
    }
  }

  async function addComposeFiles(files) {
    if (!state.compose || !files || !files.length) return;
    const MAX = 25 * 1024 * 1024;
    for (const file of files) {
      if (composeTotalSize() + file.size > MAX) {
        toast('附件总大小不能超过 25 MB', 'error');
        break;
      }
      try {
        const dataBase64 = await fileToBase64(file);
        state.compose.attachments.push({
          filename: file.name,
          mime: file.type || 'application/octet-stream',
          dataBase64,
          size: file.size,
        });
      } catch (e) {
        toast('读取附件失败：' + e, 'error');
      }
    }
    renderComposeAttachments();
    markComposeDirty();
  }

  function markComposeDirty() {
    const c = state.compose;
    if (!c || c.sending) return;
    c.dirty = true;
    if (c.timer) clearTimeout(c.timer);
    c.timer = setTimeout(() => { autosaveDraft(); }, 2500);
  }

  /** 自动保存：只落本地（pushServer=false），避免每次编辑都产生服务器草稿副本。 */
  async function autosaveDraft() {
    const c = state.compose;
    if (!c || c.sending || !state.accountId) return;
    const to = $('#compose-to') ? $('#compose-to').value.trim() : c.to;
    const cc = $('#compose-cc') ? $('#compose-cc').value.trim() : c.cc;
    const subject = $('#compose-subject') ? $('#compose-subject').value.trim() : c.subject;
    const body = $('#compose-body') ? $('#compose-body').value : c.body;
    if (!to && !subject && !String(body).trim() && !c.attachments.length && !c.draftId) return;
    try {
      const id = await invoke('email_save_draft', {
        req: {
          accountId: state.accountId,
          to,
          cc,
          subject,
          body,
          draftId: c.draftId,
          attachments: c.attachments,
          pushServer: false,
        },
      });
      if (state.compose === c) {
        c.draftId = id;
        c.dirty = false;
        setComposeStatus('已自动保存');
      }
    } catch (e) {
      setComposeStatus('自动保存失败');
    }
  }

  function composeHasContent() {
    const c = state.compose;
    if (!c) return false;
    const field = (id) => ($(id) ? $(id).value.trim() : '');
    const body = $('#compose-body') ? $('#compose-body').value : '';
    return Boolean(
      c.draftId ||
      field('#compose-to') ||
      field('#compose-subject') ||
      String(body).trim() ||
      c.attachments.length
    );
  }

  /** 切换/关闭编辑器前确认；内容已自动保存为草稿，所以文案要说明。 */
  async function confirmDiscardCompose() {
    if (!state.compose || !composeHasContent()) return true;
    const c = state.compose;
    if (c.dirty || c.timer) {
      if (c.timer) { clearTimeout(c.timer); c.timer = null; }
      setComposeStatus('正在保存草稿…');
      await autosaveDraft();
      if (c.dirty) {
        toast('草稿自动保存失败，请重试或继续编辑', 'error');
        return false;
      }
    }
    return confirmDialog('当前内容已自动保存为草稿。\n是否退出编辑？（草稿可在草稿箱继续编辑）', {
      title: '退出编辑',
      okText: '退出',
      cancelText: '继续编辑',
    });
  }

  async function openCompose(kind, detail) {
    const isDraft = kind === 'draft' && detail;
    const isReply = kind === 'reply' || kind === 'replyAll';
    const isForward = kind === 'forward';
    let to = '';
    let cc = '';
    let subject = '';
    let body = '';
    let draftId = null;
    const attachments = [];

    if (isDraft) {
      // 草稿续写：把原草稿的收件人/主题/正文/附件全部带回编辑器
      to = (detail.summary.to || []).map((t) => t.email).join(', ');
      cc = (detail.cc || []).map((t) => t.email).join(', ');
      subject = detail.summary.subject || '';
      body = detail.bodyText || '';
      draftId = detail.summary.id;
      const atts = (detail.attachments || []).filter((a) => a.path);
      const loaded = await Promise.all(atts.map(async (att) => {
        try {
          const dataBase64 = await invoke('email_attachment_read', { path: att.path });
          return {
            filename: att.filename,
            mime: att.mime || 'application/octet-stream',
            dataBase64,
            size: att.size || 0,
          };
        } catch (e) {
          return null;
        }
      }));
      for (const a of loaded) if (a) attachments.push(a);
    } else if (detail) {
      if (kind === 'reply') {
        to = detail.summary.from.email;
        subject = (detail.summary.subject || '').startsWith('Re: ')
          ? detail.summary.subject
          : 'Re: ' + (detail.summary.subject || '');
      } else if (kind === 'replyAll') {
        const others = (detail.summary.to || [])
          .map((t) => t.email)
          .filter((e) => e && e !== accountEmail());
        to = detail.summary.from.email;
        cc = others.join(', ');
        subject = (detail.summary.subject || '').startsWith('Re: ')
          ? detail.summary.subject
          : 'Re: ' + (detail.summary.subject || '');
      } else if (isForward) {
        subject = (detail.summary.subject || '').startsWith('Fwd: ')
          ? detail.summary.subject
          : 'Fwd: ' + (detail.summary.subject || '');
      }
      if (kind !== 'new' && !isReply && !isForward) {
        body = '';
      } else if (detail) {
        body = '\n\n' + (isForward ? '—— 转发的邮件 ——' : '—— 原邮件 ——')
          + '\n发件人：' + (detail.summary.from.name || detail.summary.from.email)
          + ' <' + detail.summary.from.email + '>'
          + '\n时间：' + fmtFull(detail.summary.date)
          + '\n主题：' + (detail.summary.subject || '')
          + '\n\n' + (detail.bodyText || detail.summary.snippet || '');
      }
    }

    const pendingForDraft = draftId
      ? (state.pendingSends || []).find((r) => r && r.draftId === draftId)
      : null;
    state.compose = {
      kind: kind || 'new',
      to,
      cc,
      subject,
      body,
      draftId,
      attachments,
      sending: false,
      dirty: false,
      operationId: pendingForDraft ? pendingForDraft.operationId : newOperationId(),
      operationFingerprint: pendingForDraft ? pendingForDraft.fingerprint : null,
      pendingOperationId: pendingForDraft ? pendingForDraft.operationId : null,
      timer: null,
    };
    closeAssistant();
    const kp = $('#mail-kpanel');
    if (kp) kp.classList.remove('show');
    $('#mail-app').classList.add('reading');
    state.composeMounted = false;
    renderReader();
    if (pendingForDraft) setComposeStatus('发送结果未知，待核实；请使用页面顶部提示处理');
    setTimeout(() => { const el = $('#compose-to'); if (el) el.focus(); }, 40);
  }

  async function closeCompose(force) {
    if (!force && state.compose && !(await confirmDiscardCompose())) return;
    if (state.compose && state.compose.timer) clearTimeout(state.compose.timer);
    state.compose = null;
    state.composeMounted = false;
    if (!state.detail) $('#mail-app').classList.remove('reading');
    renderReader();
  }

  function renderComposePane() {
    const c = state.compose;
    const title = c.kind === 'reply' || c.kind === 'replyAll'
      ? '回复邮件'
      : c.kind === 'forward'
        ? '转发邮件'
        : c.kind === 'draft'
          ? '草稿'
          : '新邮件';
    const pending = !!c.pendingOperationId;
    return `
      <div class="mail-compose-pane">
        <div class="mail-compose-toolbar">
          <span class="mail-compose-title">${title}</span>
          <span class="mail-compose-status" id="compose-status"></span>
          <span style="flex:1"></span>
          <!--<button class="btn btn-sm" id="compose-cancel">取消</button>
          <button class="btn btn-sm btn-primary" id="compose-send">发送</button>-->
        </div>
        <div class="mail-compose-form">
          <label>收件人<input id="compose-to" value="${esc(c.to)}" placeholder="name@example.com" /></label>
          <label>抄送<input id="compose-cc" value="${esc(c.cc)}" placeholder="可选" /></label>
          <label>主题<input id="compose-subject" value="${esc(c.subject)}" placeholder="邮件主题" /></label>
          <div class="mail-compose-atts-head">
            <button type="button" class="btn btn-sm btn-primary" id="compose-add-att">添加附件</button>
            <span class="mail-compose-att-tip" id="compose-att-tip"></span>
            <input type="file" id="compose-files" multiple hidden />
          </div>
          <div class="mail-compose-atts" id="compose-atts"></div>
          <label class="mail-compose-body-label">正文
            <textarea id="compose-body" rows="18" placeholder="写点什么…">${esc(c.body)}</textarea>
          </label>
        </div>
        <div class="mail-compose-foot">
          <span class="mail-compose-tip">支持附件（单封合计 ≤ 25 MB）；编辑内容会自动保存草稿。</span>
          <span style="flex:1"></span>
          <button class="btn btn-sm btn-primary" id="compose-draft-2">存草稿</button>
          <button class="btn btn-sm btn-primary" id="compose-cancel-2">取消</button>
          <button class="btn btn-sm btn-primary" id="compose-send-2" ${pending ? 'disabled' : ''}>${pending ? '待核实' : '发送'}</button>
        </div>
      </div>`;
  }

  function bindComposeEvents() {
    const send = () => sendMail();
    const cancel = async () => { await closeCompose(); };
    const send1 = $('#compose-send');
    if (send1) send1.addEventListener('click', send);
    const send2 = $('#compose-send-2');
    if (send2) send2.addEventListener('click', send);
    const cancel1 = $('#compose-cancel');
    if (cancel1) cancel1.addEventListener('click', cancel);
    const cancel2 = $('#compose-cancel-2');
    if (cancel2) cancel2.addEventListener('click', cancel);
    const draftBtn = $('#compose-draft-2');
    if (draftBtn) draftBtn.addEventListener('click', saveDraft);
    const addBtn = $('#compose-add-att');
    const fileInput = $('#compose-files');
    if (addBtn && fileInput) {
      addBtn.addEventListener('click', () => fileInput.click());
      fileInput.addEventListener('change', async () => {
        await addComposeFiles(fileInput.files);
        fileInput.value = '';
      });
    }
    ['compose-to', 'compose-cc', 'compose-subject', 'compose-body'].forEach((id) => {
      const el = $('#' + id);
      if (el) el.addEventListener('input', () => markComposeDirty());
    });
    renderComposeAttachments();
  }

  async function sendMail() {
    const c = state.compose;
    if (!c || c.sending) return;
    if (!state.accountId) { toast('请先添加邮箱账号', 'error'); return; }
    const to = $('#compose-to').value.trim();
    if (!to) { toast('请填写收件人', 'error'); return; }
    const payload = composePayload(c);
    payload.to = to;
    const subjectForRecord = payload.subject || payload.to;
    const fingerprint = payloadFingerprint(payload);

    // 已有待核实的发送记录：必须先由用户显式确认，不能直接重发或换 operationId。
    if (c.pendingOperationId) {
      const pendingRec = findPendingSend(c.pendingOperationId);
      if (pendingRec) {
        markComposePendingOperation(c, pendingRec.operationId);
        toast('发送结果未知，可能已送达：请先到已发送/服务器核实，再通过页面顶部提示重试或忽略，不能直接重发', 'warning');
        return;
      }
      c.pendingOperationId = null;
    }
    const samePending = (state.pendingSends || []).find((r) => r.operationId === c.operationId
      || r.fingerprint === fingerprint);
    if (samePending) {
      c.operationId = samePending.operationId;
      c.operationFingerprint = samePending.fingerprint || fingerprint;
      markComposePendingOperation(c, samePending.operationId);
      toast('存在发送结果未知的相同邮件，请先到已发送/服务器核实，并通过页面顶部提示处理，避免重复发送', 'warning');
      return;
    }
    // 同一封邮件（内容未变）重试复用同一个 operationId；编辑内容后换新 ID，
    // 避免用旧 Message-ID 发送不同内容。
    let operationId = c.operationId;
    if (!operationId || (c.operationFingerprint && c.operationFingerprint !== fingerprint)) {
      operationId = newOperationId();
      c.operationId = operationId;
      c.operationFingerprint = fingerprint;
    } else if (!c.operationFingerprint) {
      c.operationFingerprint = fingerprint;
    }
    let mailSent = false;
    c.sending = true;
    if (c.timer) { clearTimeout(c.timer); c.timer = null; }
    setComposeStatus('发送中…');
    const buttons = composeSendButtons();
    buttons.forEach((b) => { b.disabled = true; b.textContent = '发送中…'; });
    try {
      const outcome = await invoke('email_send', {
        req: Object.assign({}, payload, { operationId }),
      });
      mailSent = true;
      removePendingSend(operationId);
      c.pendingOperationId = null;
      recordEmailOperation(subjectForRecord, '发送成功');
      const draftId = c.draftId;
      state.compose = null;
      state.composeMounted = false;
      if (draftId) {
        state.detail = null;
        state.selectedId = null;
      }
      renderReader();
      if (draftId) invoke('email_draft_discard', { messageId: draftId }).catch(() => {});
      await loadAccount();
      toast(outcome && outcome.localSaved === false
        ? '邮件已发送（本地记录失败，可在服务器「已发送」查看）'
        : '邮件已发送');
      if (outcome && outcome.archived === false && outcome.messageId) {
        const retry = await confirmDialog(
          '邮件已发送，但未归档到服务器「已发送」。\n' + (outcome.archiveError || '') +
          '\n\n是否重试归档？（只重试归档，不会重新发送邮件）',
          { title: '归档失败', okText: '重试归档', cancelText: '稍后再说' }
        );
        if (retry && outcome.messageId) {
          invoke('email_archive_sent', {
            accountId: payload.accountId,
            messageId: outcome.messageId,
          }).then(() => toast('已归档到服务器')).catch((e) => toast('归档失败：' + e, 'error'));
        }
      }
    } catch (e) {
      const err = mailErrorText(e);
      if (isUnknownSendError(e)) {
        // SMTP 结果未知：持久化 operationId + 完整原 payload，交由用户核实后显式重试。
        // 不自动重试，也不把 unknown 记成普通失败。
        updatePendingSend({
          operationId,
          createdAt: Date.now(),
          updatedAt: Date.now(),
          lastError: err,
          subjectForRecord,
          draftId: c.draftId ? String(c.draftId) : null,
          fingerprint,
          payload: snapshotPayload(payload),
        });
        c.pendingOperationId = operationId;
        c.sending = false;
        setComposeStatus('发送结果未知，待核实；请使用页面顶部提示处理');
        recordEmailOperation(subjectForRecord, '发送结果未知 · 待核实');
        toast('发送结果未知：邮件可能已发出。请先到已发送/服务器核实，再通过页面顶部提示重试或忽略；系统不会自动重发。', 'warning');
      } else {
        removePendingSend(operationId);
        c.pendingOperationId = null;
        if (!mailSent) {
          recordEmailOperation(subjectForRecord, '发送失败 · ' + err);
        }
        c.sending = false;
        setComposeStatus('');
        toast('发送失败：' + err, 'error');
      }
    } finally {
      const pending = !!c.pendingOperationId;
      buttons.forEach((b) => { b.disabled = pending; b.textContent = pending ? '待核实' : '发送'; });
    }
  }

  async function saveDraft() {
    const c = state.compose;
    if (!c) return;
    if (!state.accountId) { toast('请先添加邮箱账号', 'error'); return; }
    if (c.timer) { clearTimeout(c.timer); c.timer = null; }
    const btn = $('#compose-draft-2');
    if (btn) { btn.disabled = true; btn.textContent = '保存中…'; }
    try {
      await invoke('email_save_draft', {
        req: {
          accountId: state.accountId,
          to: $('#compose-to').value.trim(),
          cc: $('#compose-cc').value.trim(),
          subject: $('#compose-subject').value.trim(),
          body: $('#compose-body').value,
          draftId: c.draftId,
          attachments: c.attachments,
          pushServer: true,
        },
      });
      const wasDraft = Boolean(c.draftId);
      state.compose = null;
      state.composeMounted = false;
      if (wasDraft) {
        state.detail = null;
        state.selectedId = null;
      }
      renderReader();
      toast('草稿已保存');
      await loadAccount();
    } catch (e) {
      toast('保存草稿失败：' + e, 'error');
    } finally {
      if (btn) { btn.disabled = false; btn.textContent = '存草稿'; }
    }
  }

  /* ───────── 知识关联（P0：相关文档 + 附件） ───────── */
  function showKnowledgePanel(detail) {
    let panel = $('#mail-kpanel');
    if (!panel) {
      panel = document.createElement('aside');
      panel.id = 'mail-kpanel';
      panel.className = 'mail-kpanel';
      document.body.appendChild(panel);
    }
    const attachments = detail.attachments || [];
    panel.innerHTML = `
      <div class="mail-kpanel-head">
        <span>知识关联</span>
        <button class="btn btn-sm" id="mail-kpanel-close">×</button>
      </div>
      <div class="mail-kpanel-tabs">
        <button class="mail-ktab on" data-ktab="docs">相关文档</button>
        <button class="mail-ktab" data-ktab="files">附件 ${attachments.length}</button>
      </div>
      <div class="mail-kpanel-body" id="mail-kbody">
        <div class="mail-kempty">检索相关文档…</div>
      </div>`;
    closeAssistant();
    panel.classList.add('show');
    const app = $('#mail-app');
    if (app) app.classList.add('kp-open');
    loadRelatedDocs(detail);
    $('#mail-kpanel-close').addEventListener('click', () => {
      panel.classList.remove('show');
      const app = $('#mail-app');
      if (app) app.classList.remove('kp-open');
    });
    panel.querySelectorAll('[data-ktab]').forEach((tab) => {
      tab.addEventListener('click', () => {
        panel.querySelectorAll('.mail-ktab').forEach((t) => t.classList.remove('on'));
        tab.classList.add('on');
        const kind = tab.getAttribute('data-ktab');
        if (kind === 'files') {
          $('#mail-kbody').innerHTML = attachments.length
            ? attachments.map((a) => `<div class="mail-kcard"><div class="mail-kcard-title">${esc(a.filename)}</div><div class="mail-kcard-sub">${esc(a.mime)} · ${(a.size / 1024).toFixed(0)} KB</div></div>`).join('')
            : '<div class="mail-kempty">这封邮件没有附件</div>';
        } else {
          loadRelatedDocs(detail);
        }
      });
    });
  }

  /* ───────── 小助手（邮件上下文） ───────── */
  function toggleAssistant() {
    if (state.assistantOpen) closeAssistant();
    else openAssistant();
  }
  function openAssistant() {
    if (!state.detail) {
      toast('先选择一封邮件', 'error');
      return;
    }
    if (!state.assistantMsgs.length) {
      state.assistantMsgs = [{
        role: 'assistant',
        md: '已读取这封邮件：**' + (state.detail.summary.subject || '(无主题)') + '**',
      }];
    }
    const kp = $('#mail-kpanel');
    if (kp) kp.classList.remove('show');
    state.assistantOpen = true;
    $('#mail-assistant-dock').classList.add('show');
    $('#mail-app').classList.add('asst-open');
    renderAssistant();
  }
  /** 清空会话（换邮件 / 新对话）：DOM 与渲染游标一起复位，避免残留上一封的气泡。 */
  function resetAssistant() {
    state.assistantMsgs = [];
    const box = $('#mail-as-msgs');
    if (box) box.innerHTML = '';
  }

  function closeAssistant() {
    state.assistantOpen = false;
    $('#mail-assistant-dock').classList.remove('show');
    const app = $('#mail-app');
    if (app) app.classList.remove('asst-open');
  }

  /** 关闭「知识关联」右侧面板（切换邮件/文件夹时避免展示上一封的关联）。 */
  function closeKnowledgePanel() {
    const panel = $('#mail-kpanel');
    if (panel) panel.classList.remove('show');
    const app = $('#mail-app');
    if (app) app.classList.remove('kp-open');
  }
  /** 与 doc-qa 同一套渲染管线：parseWiki → marked → DOMPurify → postProcessMarkdown。 */
  async function renderMailMarkdown(el, md) {
    if (!el) return;
    const src = String(md || '');
    try {
      let html;
      if (typeof markedParse === 'function' && typeof parseWiki === 'function') {
        html = await markedParse(parseWiki(src), true);
        if (typeof DOMPurify === 'undefined') { el.textContent = src; return; }
        try { html = DOMPurify.sanitize(html); } catch (e) { el.textContent = src; return; }
      } else {
        html = esc(src).replace(/\n/g, '<br/>');
      }
      el.innerHTML = html;
      if (typeof postProcessMarkdown === 'function') {
        try { await postProcessMarkdown(el); } catch (e) { /* 后处理失败可忽略 */ }
      }
    } catch (e) {
      el.textContent = src;
    }
    const box = $('#mail-as-msgs');
    if (box) box.scrollTop = box.scrollHeight;
  }

  function makeAssistantLoading() {
    const box = document.createElement('div');
    box.className = 'doc-qa-loading';
    box.innerHTML = '<div class="chat-typing"><span></span><span></span><span></span></div>'
      + '<span class="doc-qa-loading-text">思考中…</span>';
    return box;
  }

  function makeAssistantBody() {
    const bodyWrap = document.createElement('div');
    bodyWrap.className = 'chat-message-body';
    bodyWrap.style.marginLeft = '0';
    bodyWrap.style.padding = '4px 6px';
    const body = document.createElement('div');
    body.className = 'markdown-body';
    bodyWrap.appendChild(body);
    return { bodyWrap, body };
  }

  /**
   * 与 doc-qa pushRender 同构：增量追加；消息由 loading 转为内容时就地重建。
   * 之前只追加不更新，导致"思考中…"永远不被正文替换。
   */
  function syncAssistantMessages() {
    const box = $('#mail-as-msgs');
    if (!box) return;
    while (box.children.length > state.assistantMsgs.length) box.removeChild(box.lastChild);
    for (let i = box.children.length; i < state.assistantMsgs.length; i++) {
      const m = state.assistantMsgs[i];
      const wrap = document.createElement('div');
      wrap.className = 'doc-qa-msg ' + m.role;
      if (m.role === 'user') {
        wrap.textContent = m.md;
      } else if (m.loading) {
        wrap.appendChild(makeAssistantLoading());
        m.__loading = true;
      } else {
        const { bodyWrap, body } = makeAssistantBody();
        wrap.appendChild(bodyWrap);
        m.__loading = false;
        renderMailMarkdown(body, m.md);
      }
      box.appendChild(wrap);
    }
    // loading → 正文：就地重建该条气泡
    for (let i = 0; i < box.children.length; i++) {
      const m = state.assistantMsgs[i];
      if (!m || m.role !== 'assistant') continue;
      const wantLoading = !!m.loading;
      if (m.__loading === wantLoading) continue;
      m.__loading = wantLoading;
      const node = box.children[i];
      node.innerHTML = '';
      if (wantLoading) {
        node.appendChild(makeAssistantLoading());
      } else {
        const { bodyWrap, body } = makeAssistantBody();
        node.appendChild(bodyWrap);
        renderMailMarkdown(body, m.md);
      }
    }
    box.scrollTop = box.scrollHeight;
  }

  function renderAssistant() {
    if (!state.detail) return;
    const s = state.detail.summary;
    const sub = $('#mail-as-sub');
    if (sub) sub.textContent = '当前：' + (s.from.name || s.from.email) + ' · ' + (s.subject || '(无主题)');
    const hint = $('#mail-as-hint');
    if (hint) hint.textContent = '邮件：' + (s.subject || '(无主题)') + ' · Enter 发送，Shift+Enter 换行';
    const chips = [
      { id: 'summary', label: '总结' },
      { id: 'decisions', label: '提取结论' },
      { id: 'related', label: '找相关文档' },
      { id: 'draft', label: '起草回复' },
      { id: 'translate', label: '翻译为中文' },
    ];
    const chipBox = $('#mail-as-chips');
    if (chipBox) {
      chipBox.innerHTML = chips.map((c) => '<button class="doc-qa-chip" data-as="' + c.id + '">' + c.label + '</button>').join('');
      chipBox.querySelectorAll('[data-as]').forEach((el) => {
        el.addEventListener('click', () => askAssistant(el.getAttribute('data-as')));
      });
    }
    const send = $('#mail-as-send');
    if (send) {
      send.disabled = state.assistantBusy;
      send.title = state.assistantBusy ? '正在生成…' : '发送消息';
      send.setAttribute('aria-label', state.assistantBusy ? '正在生成' : '发送');
    }
    syncAssistantMessages();
  }

  async function llmAnswer(system, user) {
    const endpoint = typeof LOCAL_LLM_ENDPOINT !== 'undefined' ? LOCAL_LLM_ENDPOINT : '';
    const model = typeof LOCAL_LLM_MODEL !== 'undefined' ? LOCAL_LLM_MODEL : '';
    const token = typeof LOCAL_LLM_TOKEN !== 'undefined' ? LOCAL_LLM_TOKEN : '';
    const protocol = typeof LOCAL_LLM_PROTOCOL !== 'undefined' ? LOCAL_LLM_PROTOCOL : 'openai';
    if (!endpoint || !model) return '';
    try {
      const res = await invoke('llm_chat_complete', {
        baseUrl: endpoint,
        model,
        user,
        apiKey: token,
        protocol,
        system,
        maxTokens: 900,
        temperature: 0.3,
      });
      return (res && res.text) || '';
    } catch (e) {
      return '';
    }
  }

  function fallbackAnswer(kind, detail) {
    const s = detail.summary;
    const text = detail.bodyText || s.snippet || '';
    if (kind === 'draft') {
      return '您好，<br/><br/>关于「' + esc(s.subject || '') + '」，我已了解。' + esc(text.slice(0, 120)) + '……<br/><br/>我会尽快跟进，谢谢。';
    }
    if (kind === 'decisions') {
      const lines = text.split(/\n|。|；/).filter((l) => /决定|结论|采用|确认|方案|同意/.test(l)).slice(0, 5);
      return lines.length ? '结论候选：<ul>' + lines.map((l) => '<li>' + esc(l.trim()) + '</li>').join('') + '</ul>' : '没有识别到明确结论。';
    }
    return esc(text.slice(0, 600)) || esc(s.snippet || '（无正文）');
  }

  function fallbackMarkdown(kind, detail) {
    const s = detail.summary;
    const text = detail.bodyText || s.snippet || '';
    const clean = String(text).replace(/</g, '&lt;');
    if (kind === 'draft') {
      return '您好，\n\n关于「' + (s.subject || '') + '」，我已了解。' + clean.slice(0, 120) + '……\n\n我会尽快跟进，谢谢。';
    }
    if (kind === 'decisions') {
      const lines = clean.split(/\n|。|；/).filter((l) => /决定|结论|采用|确认|方案|同意|通过/.test(l)).slice(0, 5);
      return lines.length
        ? '结论候选：\n\n' + lines.map((l) => '- ' + l.trim()).join('\n')
        : '没有识别到明确结论。';
    }
    return clean.slice(0, 600) || clean || '（无正文）';
  }

  async function askAssistant(kindOrText) {
    if (!state.detail || state.assistantBusy) return;
    const detail = state.detail;
    const labels = { summary: '总结这封邮件', decisions: '提取结论', related: '找相关文档', draft: '起草回复', translate: '翻译为中文' };
    const text = labels[kindOrText] || String(kindOrText || '').trim();
    if (!text) return;
    const input = $('#mail-as-text');
    if (input) input.value = '';
    state.assistantMsgs.push({ role: 'user', md: text });
    const pending = { role: 'assistant', loading: true };
    state.assistantMsgs.push(pending);
    state.assistantBusy = true;
    renderAssistant();

    let md = '';
    if (kindOrText === 'related') {
      const hits = await searchRelatedDocs(detail);
      md = hits.length
        ? '找到相关文档：\n\n' + hits.map((h) => {
            const name = h.docName || h.doc_name || '';
            const score = Math.min(100, Math.round((h.score || 0) * 100));
            return '- ' + name + ' · ' + score + '%';
          }).join('\n')
        : '没有找到相关文档，可在工具栏「沉淀到知识库」创建。';
    } else {
      const body = (detail.bodyText || '').slice(0, 5000);
      const system = '你是 mdgo 的邮件知识助手。只根据给定邮件回答，简洁、可执行；不确定时说明。';
      const user = '邮件主题：' + detail.summary.subject
        + '\n发件人：' + detail.summary.from.name + ' <' + detail.summary.from.email + '>'
        + '\n正文：\n' + body + '\n\n任务：' + text;
      const raw = await llmAnswer(system, user);
      md = raw ? String(raw) : fallbackMarkdown(kindOrText, detail);
    }
    md += '\n\n> 来源：' + (detail.summary.subject || '') + ' · ' + (detail.summary.from.name || detail.summary.from.email);
    pending.loading = false;
    pending.md = md;
    state.assistantBusy = false;
    renderAssistant();
  }

  async function searchRelatedDocs(detail) {
    const rootHandle = typeof getRootHandle === 'function' ? getRootHandle() : null;
    const dirPath = rootHandle ? getDirPath(rootHandle) : '';
    if (!dirPath) return [];
    try {
      const res = await invoke('kb_search_v2', {
        dirPath,
        query: relatedQuery(detail),
        topK: 10,
      });
      return filterRelatedHits((res && res.hits) || [], detail.summary.subject);
    } catch (e) {
      return [];
    }
  }

  /** 在知识库中定位并打开文档：复用主界面现成的 openFileByPath 能力。 */
  function openDocInKb(relPath) {
    if (!relPath) return;
    const host = typeof window !== 'undefined' ? window.__mdgoHost : null;
    try {
      if (host && typeof host.openFile === 'function') {
        Promise.resolve(host.openFile(relPath)).catch(() => {});
        return;
      }
      if (typeof openFileByPath === 'function') {
        Promise.resolve(openFileByPath(relPath)).catch(() => {});
      }
    } catch (e) {
      // 主界面会给出「未在文件树中定位到」的提示
    }
  }

  // 主题里的高频无意义片段，不参与相关性判断
  const RELATED_STOPWORDS = new Set([
    '我们', '你们', '他们', '这个', '那个', '什么', '怎么', '可以', '需要',
    '已经', '还是', '就是', '没有', '不是', '因为', '所以', '但是', '如果',
    '或者', '以及', '进行', '相关', '关于', '问题', '情况', '邮件', '回复',
    '转发', '通知', '提醒', '确认', '查收', '谢谢', '您好', '你好',
  ]);

  /** 提取用于相关性判断的词：英文/数字词 + 中文 2-gram。 */
  function relatedTokens(text) {
    const out = new Set();
    const clean = String(text || '').toLowerCase();
    for (const w of clean.match(/[a-z0-9][a-z0-9._-]{2,}/g) || []) out.add(w);
    const cjk = clean.replace(/[^\u4e00-\u9fa5]/g, ' ');
    for (const seg of cjk.split(/\s+/)) {
      for (let i = 0; i + 2 <= seg.length; i++) {
        const g = seg.slice(i, i + 2);
        if (!RELATED_STOPWORDS.has(g)) out.add(g);
      }
    }
    return out;
  }

  /** 相关文档检索查询：主题为主 + 少量正文，避免整段正文稀释语义。 */
  function relatedQuery(detail) {
    const subject = String(detail.summary.subject || '')
      .replace(/^(re|fw|fwd|回复|转发|答复)\s*[:：]\s*/i, '')
      .trim();
    const body = String(detail.bodyText || detail.summary.snippet || '')
      .replace(/\s+/g, ' ')
      .trim();
    return (subject.slice(0, 120) + ' ' + body.slice(0, 180)).trim();
  }

  /** 相关文档过滤：按文档去重 + 精排阈值 / 主题关键词交集，压掉无关噪音。 */
  function filterRelatedHits(rawHits, subject) {
    const byDoc = new Map();
    for (const h of rawHits || []) {
      const name = h.docName || h.doc_name || '';
      if (!name) continue;
      const prev = byDoc.get(name);
      if (!prev || (h.score || 0) > (prev.score || 0)) byDoc.set(name, h);
    }
    let hits = [...byDoc.values()].sort((a, b) => (b.score || 0) - (a.score || 0));
    const topScore = hits.length ? (hits[0].score || 0) : 0;
    if (topScore > 0.25) {
      // 精排已生效：分数为 0..1，按相对阈值再收紧
      const floor = Math.max(0.25, topScore * 0.55);
      return hits.filter((h) => (h.score || 0) >= floor).slice(0, 5);
    }
    // 未启用精排（RRF 分数）：用主题关键词交集过滤掉无关文档
    const tokens = relatedTokens(String(subject || ''));
    const need = Math.min(2, Math.max(1, tokens.size));
    return hits
      .filter((h) => {
        if (!tokens.size) return true;
        const hay = String((h.docName || h.doc_name || '') + ' ' + (h.text || '')).toLowerCase();
        let matched = 0;
        for (const t of tokens) {
          if (hay.includes(t) && ++matched >= need) return true;
        }
        return false;
      })
      .slice(0, 5);
  }

  async function loadRelatedDocs(detail) {
    const body = $('#mail-kbody');
    if (!body) return;
    body.innerHTML = '<div class="mail-kempty">检索相关文档…</div>';
    const rootHandle = typeof getRootHandle === 'function' ? getRootHandle() : null;
    const dirPath = rootHandle ? getDirPath(rootHandle) : '';
    if (!dirPath) {
      body.innerHTML = '<div class="mail-kempty">打开知识库根目录后，可检索邮件相关的知识文档。</div>';
      return;
    }
    // 已沉淀到知识库的文档（本邮件来源）
    let saved = [];
    try {
      saved = (await invoke('email_related_docs', { messageId: detail.summary.id })) || [];
    } catch (e) {
      saved = [];
    }
    try {
      const res = await invoke('kb_search_v2', {
        dirPath,
        query: relatedQuery(detail),
        topK: 10,
      });
      const hits = filterRelatedHits((res && res.hits) || [], detail.summary.subject);

      if (!hits.length && !saved.length) {
        body.innerHTML = '<div class="mail-kempty">没有找到足够相关的文档。可在邮件工具栏「沉淀到知识库」创建。</div>';
        return;
      }
      const savedHtml = saved.length
        ? '<div class="mail-kempty" style="padding:0 0 8px">已沉淀文档</div>' + saved.map((p) => '<div class="mail-kcard" data-kdoc="' + esc(p) + '"><div class="mail-kcard-title">' + esc(String(p).split('/').pop()) + '</div><div class="mail-kcard-sub">' + esc(p) + '</div><div class="mail-kcard-sub">来自本邮件</div></div>').join('')
        : '';
      body.innerHTML = savedHtml + (hits.length ? '<div class="mail-kempty" style="padding:0 0 8px">来自知识库 · 混合检索</div>' + hits.map((h) => {
        const name = h.docName || h.doc_name || '';
        const snippet = String(h.text || '').replace(/\s+/g, ' ').slice(0, 120);
        const score = Math.round((h.score || 0) * 100);
        return '<div class="mail-kcard" data-kdoc="' + esc(name) + '">'
          + '<div class="mail-kcard-title">' + esc(name.split('/').pop() || name) + '</div>'
          + '<div class="mail-kcard-sub">' + esc(name) + ' · ' + score + '%</div>'
          + '<div class="mail-kcard-sub" style="margin-top:4px">' + esc(snippet) + '</div>'
          + '</div>';
      }).join('') : '');
      body.querySelectorAll('[data-kdoc]').forEach((el) => {
        el.addEventListener('click', () => {
          const name = el.getAttribute('data-kdoc');
          if (!name) return;
          // 先退出邮件界面，再复用主界面的定位/打开逻辑
          close();
          openDocInKb(name);
        });
      });
    } catch (e) {
      body.innerHTML = '<div class="mail-kempty">知识库检索失败：' + esc(String(e)) + '</div>';
    }
  }

  /* ───────── 沉淀到知识库 ───────── */
  let sedimentDetail = null;

  function openSediment(detail, mode) {
    const rootHandle = typeof getRootHandle === 'function' ? getRootHandle() : null;
    if (!rootHandle) {
      toast('请先打开知识库根目录', 'error');
      return;
    }
    if (!detail || !detail.summary) return;
    sedimentDetail = detail;
    closeAssistant();
    const kp = $('#mail-kpanel');
    if (kp) kp.classList.remove('show');
    $('#sed-dir').value = '邮件沉淀';
    $('#sed-mode').value = mode || 'summary';
    refreshSedimentPreview();
    $('#mail-sediment-mask').classList.add('show');
  }

  function closeSediment() {
    $('#mail-sediment-mask').classList.remove('show');
    sedimentDetail = null;
  }

  function sedimentBodyText(detail) {
    return detail.bodyText || detail.summary.snippet || '';
  }

  function buildSedimentMarkdown(mode, detail) {
    const s = detail.summary;
    const from = s.from.name ? s.from.name + ' <' + s.from.email + '>' : s.from.email;
    const date = fmtFull(s.date);
    const text = sedimentBodyText(detail);
    const source = '> 来源邮件：' + (s.subject || '(无主题)') + '\n> 发件人：' + from + '\n> 时间：' + date + '\n> 邮件 ID：' + s.id + '\n';
    if (mode === 'original') {
      return '# ' + (s.subject || '(无主题)') + '\n\n' + source + '\n---\n\n' + text + '\n';
    }
    if (mode === 'decision') {
      const lines = text.split(/\n|。|；/).filter((l) => /决定|结论|采用|确认|方案|同意|通过/.test(l)).slice(0, 8);
      return '# 决策记录：' + (s.subject || '') + '\n\n' + source + '\n## 决策\n\n' + (lines.length ? lines.map((l) => '- ' + l.trim()).join('\n') : '- （待补充）') + '\n\n## 证据\n\n- 邮件：' + s.id + '\n';
    }
    if (mode === 'tech') {
      return '# 技术方案：' + (s.subject || '') + '\n\n' + source + '\n## 背景\n\n' + text.slice(0, 600) + '\n\n## 讨论要点\n\n' + text.split('\n').filter(Boolean).slice(0, 8).map((l) => '- ' + l.replace(/^[-*]\s*/, '')).join('\n') + '\n\n## 结论\n\n- （待补充）\n';
    }
    if (mode === 'notes') {
      return '# 学习笔记：' + (s.subject || '') + '\n\n' + source + '\n## 知识点\n\n' + text.split('\n').filter(Boolean).slice(0, 6).map((l) => '- ' + l).join('\n') + '\n';
    }
    return '# ' + (s.subject || '') + '\n\n' + source + '\n## 摘要\n\n' + text.slice(0, 900) + '\n';
  }

  function refreshSedimentPreview() {
    if (!sedimentDetail) return;
    const mode = $('#sed-mode').value;
    const suffix = { summary: '摘要', original: '原文', decision: '决策', tech: '技术方案', notes: '笔记' }[mode] || '摘要';
    const base = (sedimentDetail.summary.subject || '邮件').replace(/[\\/:*?"<>|]/g, '-').slice(0, 40);
    $('#sed-name').value = base + ' · ' + suffix;
    $('#sed-content').value = buildSedimentMarkdown(mode, sedimentDetail);
  }

  async function saveSediment() {
    if (!sedimentDetail) return;
    const rootHandle = typeof getRootHandle === 'function' ? getRootHandle() : null;
    const dirPath = rootHandle ? getDirPath(rootHandle) : '';
    if (!dirPath) {
      toast('请先打开知识库根目录', 'error');
      return;
    }
    const content = $('#sed-content').value;
    if (!content.trim()) {
      toast('内容不能为空', 'error');
      return;
    }
    const btn = $('#mail-sediment-save');
    btn.disabled = true;
    btn.textContent = '生成中…';
    try {
      const saved = await invoke('email_sediment', {
        dirPath,
        accountId: state.accountId,
        messageId: sedimentDetail.summary.id,
        targetDir: $('#sed-dir').value.trim() || '邮件沉淀',
        fileName: $('#sed-name').value.trim(),
        content,
      });
      closeSediment();
      toast('已生成知识文档：' + saved);
      // 生成后直接定位并打开该文档
      close();
      openDocInKb(saved);
    } catch (e) {
      toast('生成失败：' + e, 'error');
    } finally {
      btn.disabled = false;
      btn.textContent = '生成文档';
    }
  }

  async function openMessageById(id) {
    await open();
    closeKnowledgePanel();
    try {
      const detail = await invoke('email_message', { messageId: id });
      if (!detail) {
        toast('邮件不存在或尚未同步', 'error');
        return;
      }
      const primary = state.accounts[0] || null;
      if (primary && detail.summary.accountId && detail.summary.accountId !== primary.id) {
        toast('该邮件所属账号不是当前邮箱账号，无法打开', 'error');
        return;
      }
      state.accountId = primary ? primary.id : detail.summary.accountId;
      renderAccountSelect();
      state.folders = await invoke('email_folders', { accountId: state.accountId });
      state.folderId = detail.summary.folderId;
      state.messages = await invoke('email_messages', {
        query: {
          accountId: state.accountId,
          folderId: state.folderId,
          limit: 100,
          offset: 0,
          unreadOnly: false,
          starredOnly: false,
          query: '',
        },
      });
      state.selectedId = id;
      state.detail = detail;
      const folderOfDraft = state.folders.find((f) => f.id === detail.summary.folderId);
      if (folderOfDraft && folderOfDraft.role === 'drafts') {
        await openCompose('draft', detail);
        return;
      }
      renderRail();
      renderList();
      renderReader();
    } catch (e) {
      toast('打开邮件失败：' + e, 'error');
    }
  }

  async function renderDocRelations(relativePath) {
    if (!relativePath) return;
    let ids = [];
    try {
      ids = await invoke('email_documents_for_path', { path: relativePath });
    } catch (e) {
      return;
    }
    if (!ids || !ids.length) return;
    const details = await Promise.all(ids.slice(0, 8).map((id) =>
      invoke('email_message', { messageId: id }).catch(() => null)));
    const rows = details.filter(Boolean);
    if (!rows.length) return;
    const article = document.querySelector('#content-article');
    if (!article) return;
    const section = document.createElement('section');
    section.className = 'mail-doc-relations';
    section.innerHTML = '<div class="mail-doc-rel-title">关联邮件（' + rows.length + '）</div>'
      + rows.map((d) => '<div class="mail-doc-rel" data-docmail="' + esc(d.summary.id) + '">'
        + '<span class="mail-doc-rel-subject">' + esc(d.summary.subject || '(无主题)') + '</span>'
        + '<span class="mail-doc-rel-meta">' + esc(d.summary.from.name || d.summary.from.email) + ' · ' + esc(fmtTime(d.summary.date)) + '</span>'
        + '</div>').join('');
    article.appendChild(section);
    section.querySelectorAll('[data-docmail]').forEach((el) => {
      el.addEventListener('click', () => {
        openMessageById(el.getAttribute('data-docmail'));
      });
    });
  }

  // 模块随主页面加载即监听 Rust 后台同步事件，保证不在邮件页面时也能更新状态/缓存。
  state.pendingSends = readPendingSends();
  setupMailSyncEvents();
  window.MdEmail = { open, close, openMessage: openMessageById, renderDocRelations };
})();
