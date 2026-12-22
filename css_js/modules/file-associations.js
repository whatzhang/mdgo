/**
 * 五类文档默认打开程序：首次自动设置 → 回读 → 失败后明确询问/引导到系统设置。
 * 不把“调用过设置”当作成功，界面只展示系统实际返回的默认处理者。
 */
(function () {
    'use strict';
    const AUTO_KEY = 'mdgo_association_auto_attempted_v1';
    const EXTS = ['.md', '.mm', '.opml', '.mmd', '.excalidraw'];
    let status = [];
    let pollTimer = null;
    let observer = null;
    let busy = false;

    function tauriAvailable() { return !!(window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke); }
    function invoke(cmd) { return window.__TAURI__.core.invoke(cmd); }
    function notify(text, type, dur) { try { showNotification(text, type || 'info', dur || 3000); } catch (_) { } }
    function isMac() { return /Mac/i.test(navigator.platform || ''); }
    function readAutoAttempted() {
        try { return typeof safeLocalStorageGet === 'function' ? !!safeLocalStorageGet(AUTO_KEY) : !!localStorage.getItem(AUTO_KEY); } catch (_) { return false; }
    }
    function markAutoAttempted() {
        try { if (typeof safeLocalStorageSet === 'function') safeLocalStorageSet(AUTO_KEY, '1'); else localStorage.setItem(AUTO_KEY, '1'); } catch (_) { }
    }
    function statusRows() {
        return status.map(s => `<div class="mdgo-assoc-row ${s.isDefault ? 'is-ok' : 'is-missing'}">
            <span class="mdgo-assoc-ext">${s.ext.startsWith('.') ? '' : '.'}${escapeHtml(s.ext)}</span>
            <span class="mdgo-assoc-label">${escapeHtml(s.label || '')}</span>
            <span class="mdgo-assoc-state">${s.isDefault ? '已由 mdgo 打开' : '当前：' + escapeHtml(s.currentHandler || '未设置')}</span>
        </div>`).join('');
    }
    function allDefault() { return status.length > 0 && status.every(s => s.isDefault); }
    function updateModalBody(bodyEl) {
        if (!bodyEl) return;
        const rows = bodyEl.querySelector('.mdgo-assoc-rows');
        if (rows) rows.innerHTML = statusRows();
        const state = bodyEl.querySelector('.mdgo-assoc-overall');
        if (state) state.textContent = allDefault() ? '五类文件现在默认由 mdgo 打开。' : '以下类型还没有由 mdgo 接管。系统可能要求你在默认应用设置中确认。';
        const retry = bodyEl.querySelector('[data-assoc-action="apply"]');
        if (retry) retry.style.display = allDefault() ? 'none' : '';
        const settings = bodyEl.querySelector('[data-assoc-action="settings"]');
        if (settings) settings.style.display = allDefault() ? 'none' : '';
        const close = bodyEl.querySelector('[data-assoc-action="close"]');
        if (close) close.textContent = allDefault() ? '完成' : '稍后';
        const hint = bodyEl.querySelector('.mdgo-assoc-hint');
        if (hint) {
            hint.textContent = allDefault() ? '' : (isMac()
                ? '如果自动设置仍被系统拒绝，请打开系统设置（或访达中选中任一文件 → 显示简介 → 打开方式 → 更改全部），再返回本窗口；状态会自动重新读取。'
                : '如果自动设置仍被系统拒绝，请点击“打开系统设置”，在默认应用里将对应类型选择为 mdgo，再返回本窗口；状态会自动重新读取。');
        }
    }
    async function readStatus() {
        if (!tauriAvailable()) return status;
        try { status = await invoke('external_associations_status') || []; } catch (e) { console.warn('[associations] 读取默认程序状态失败:', e); }
        return status;
    }

    function openPanel(opts) {
        opts = opts || {};
        if (!tauriAvailable()) return;
        if (document.getElementById('mdgo-assoc-onboarding')) return;
        const overlay = document.createElement('div');
        overlay.id = 'mdgo-assoc-onboarding';
        overlay.className = 'mdgo-assoc-overlay';
        overlay.innerHTML = `<div class="mdgo-assoc-modal" role="dialog" aria-modal="true" aria-label="设置默认打开程序">
            <div class="mdgo-assoc-title">让 mdgo 打开这五类文件</div>
            <div class="mdgo-assoc-desc">${opts.autoFailed
                ? '已先尝试由程序自动设置，但系统没有全部接受。请确认是否将以下类型交由 mdgo 默认打开；mdgo 只接管这五类，不会抢其他文件。'
                : '可以把以下五类文件默认交给 mdgo 打开，也可以随时在系统设置中改回其他程序。'}</div>
            <div class="mdgo-assoc-overall"></div>
            <div class="mdgo-assoc-rows"></div>
            <div class="mdgo-assoc-hint"></div>
            <div class="mdgo-assoc-actions">
                <button type="button" class="btn btn-sm" data-assoc-action="close">稍后</button>
                <button type="button" class="btn btn-sm" data-assoc-action="settings">打开系统设置</button>
                <button type="button" class="btn btn-sm btn-primary" data-assoc-action="apply">设为默认</button>
            </div>
        </div>`;
        document.body.appendChild(overlay);
        const modal = overlay.querySelector('.mdgo-assoc-modal');
        overlay.addEventListener('click', async (e) => {
            if (e.target === overlay) return closePanel();
            const btn = e.target.closest('[data-assoc-action]');
            if (!btn || busy) return;
            const action = btn.dataset.assocAction;
            if (action === 'close') return closePanel();
            if (action === 'settings') {
                try { await invoke('external_associations_open_settings'); } catch (err) { notify('无法自动打开系统设置：' + (err && err.message ? err.message : err), 'warning', 4500); }
                startPolling(modal);
                return;
            }
            if (action === 'apply') {
                busy = true;
                btn.disabled = true;
                try {
                    status = await invoke('external_associations_apply_defaults') || [];
                    updateModalBody(modal);
                    if (allDefault()) notify('✓ 五类文件的默认打开程序已设置为 mdgo', 'success', 3000);
                    else startPolling(modal);
                } catch (err) {
                    notify('设置默认程序失败：' + (err && err.message ? err.message : err), 'error', 4000);
                } finally {
                    busy = false;
                    btn.disabled = false;
                }
            }
        });
        function closePanel() {
            stopPolling();
            overlay.remove();
        }
        startPolling(modal);
    }
    function startPolling(modal) {
        stopPolling();
        let active = false;
        pollTimer = setInterval(async () => {
            if (!modal || !modal.isConnected) return stopPolling();
            if (active || !document.hasFocus()) return;
            active = true;
            try { await readStatus(); updateModalBody(modal); } finally { active = false; }
        }, 1500);
    }
    function stopPolling() {
        if (pollTimer) clearInterval(pollTimer);
        pollTimer = null;
    }

    async function firstRunAssociations() {
        if (!tauriAvailable() || readAutoAttempted()) return;
        markAutoAttempted();
        try {
            status = await invoke('external_associations_apply_defaults') || [];
        } catch (e) {
            console.warn('[associations] 自动设置默认程序失败:', e);
            await readStatus();
        }
        if (allDefault()) return;
        openPanel({ autoFailed: true });
    }

    async function mountSettingsSection(overlay) {
        const body = overlay.querySelector('.setting-modal-body');
        if (!body || body.querySelector('#mdgo-assoc-settings-section')) return;
        const section = document.createElement('div');
        section.id = 'mdgo-assoc-settings-section';
        section.className = 'setting-section mdgo-assoc-settings-section';
        section.innerHTML = `<div class="setting-section-title">默认打开程序</div>
            <div class="setting-section-body">
                <div class="mdgo-assoc-settings-desc">让 mdgo 接管 .md / .mm / .opml / .mmd / .excalidraw 的双击打开。状态来自系统实际生效值。</div>
                <div class="mdgo-assoc-overall"></div>
                <div class="mdgo-assoc-rows"></div>
                <div class="mdgo-assoc-hint"></div>
                <div class="mdgo-assoc-actions">
                    <button type="button" class="btn btn-sm" data-assoc-action="settings">打开系统设置</button>
                    <button type="button" class="btn btn-sm btn-primary" data-assoc-action="apply">设为默认</button>
                </div>
            </div>`;
        body.appendChild(section);
        section.addEventListener('click', async (e) => {
            const btn = e.target.closest('[data-assoc-action]');
            if (!btn || busy) return;
            if (btn.dataset.assocAction === 'settings') {
                try { await invoke('external_associations_open_settings'); } catch (err) { notify('无法打开系统设置：' + (err && err.message ? err.message : err), 'warning', 4000); }
                return;
            }
            if (btn.dataset.assocAction === 'apply') {
                busy = true; btn.disabled = true;
                try { status = await invoke('external_associations_apply_defaults') || []; updateModalBody(section); if (allDefault()) notify('✓ 五类文件已由 mdgo 默认打开', 'success', 2600); }
                catch (err) { notify('设置默认程序失败：' + (err && err.message ? err.message : err), 'error', 4000); }
                finally { busy = false; btn.disabled = false; }
            }
        });
        await readStatus();
        updateModalBody(section);
    }
    function watchSettingsModal() {
        if (observer) return;
        observer = new MutationObserver(() => {
            const overlay = document.querySelector('.setting-modal-overlay');
            if (overlay && !overlay.querySelector('#mdgo-assoc-settings-section')) {
                mountSettingsSection(overlay).catch(e => console.warn('[associations] 设置页加载失败:', e));
            }
        });
        observer.observe(document.body, { childList: true, subtree: true });
    }
    function init() {
        if (!tauriAvailable()) return;
        watchSettingsModal();
        const overlay = document.querySelector('.setting-modal-overlay');
        if (overlay) mountSettingsSection(overlay).catch(() => { });
        window.addEventListener('focus', async () => {
            const panel = document.querySelector('#mdgo-assoc-onboarding .mdgo-assoc-modal') ||
                document.querySelector('#mdgo-assoc-settings-section');
            if (!panel) return;
            await readStatus();
            updateModalBody(panel);
        });
        let autoKickoffDone = false;
        const maybeRunFirstSetup = () => {
            if (autoKickoffDone) return;
            let hasLib = false;
            try { hasLib = !!(currentRootPath && typeof getRootHandle === 'function' && getRootHandle()); } catch (_) { hasLib = false; }
            if (!hasLib) return;
            autoKickoffDone = true;
            firstRunAssociations().catch(e => console.warn('[associations] 首次设置失败:', e));
        };
        window.addEventListener('mdgo:library-ready', maybeRunFirstSetup);
        window.addEventListener('mdgo:app-ready', maybeRunFirstSetup);
        maybeRunFirstSetup();
    }
    init();
    window.__mdgoAssociations = { openPanel, refresh: readStatus };
})();
