/**
 * export-menu.js —— 右上角「导出」下拉入口
 *
 * 把原先分散的导出/另存为按钮收拢到同一个下拉面板：
 * - 鼠标移入入口或菜单即展开，移出后短暂延迟关闭；
 * - 点击入口可固定展开（键盘/触屏也能操作），点击外部或 Esc 关闭；
 * - 菜单项是否显示仍由 main.html 的 setControlsState() 控制（沿用原按钮显影逻辑）；
 * - 任一导出/另存/保存执行期间，忙碌状态显示在入口按钮上，而不是菜单项里。
 */
(function () {
    'use strict';

    const WRAP_ID = 'export-menu-wrap';
    const TOGGLE_ID = 'export-menu-toggle';
    const MENU_ID = 'export-menu';
    const SEP_ID = 'export-menu-save-sep';
    const SAVE_BTN_ID = 'save-btn';

    // 菜单项 ID → 处理函数 / 入口忙碌文案。
    // 处理函数仍在 main.html 中，保持原有导出逻辑和确认弹窗不变。
    const ACTIONS = {
        'md-image-btn': { fn: 'mdToImage', busy: '导出中' },
        'md-html-btn': { fn: 'mdToHtml', busy: '导出中' },
        'md-pdf-btn': { fn: 'mdToPdf', busy: '导出中' },
        'jsmind-image-btn': { fn: 'jsMindSaveImage', busy: '导出中' },
        'plantuml-svg-btn': { fn: 'plantUMLSvgSave', busy: '保存中' },
        'jsmind-save-opml-btn': { fn: 'jsMindSaveOpml', busy: '保存中' },
        'opml-save-mm-btn': { fn: 'opmlSaveAsMm', busy: '保存中' }
    };

    let wrap = null;
    let toggle = null;
    let toggleLabel = null;
    let menu = null;
    let separator = null;
    let saveBtn = null;
    let items = [];
    let initialized = false;
    let busy = false;
    let closeTimer = 0;
    let pinned = false;
    let saveIdleLabel = '保存';
    let toggleIdleLabel = '导出';
    let lastVisibleSignature = '';

    function isItemVisible(item) {
        return item.style.display !== 'none';
    }

    function closeMenu() {
        if (closeTimer) {
            clearTimeout(closeTimer);
            closeTimer = 0;
        }
        pinned = false;
        if (menu && !menu.hidden) {
            menu.hidden = true;
            wrap.classList.remove('open');
            toggle.setAttribute('aria-expanded', 'false');
        }
    }

    function openMenu(pin) {
        if (busy || !wrap || wrap.style.display === 'none' || !menu || menu.hidden === false) {
            if (pin && !busy) pinned = true;
            return;
        }
        if (closeTimer) {
            clearTimeout(closeTimer);
            closeTimer = 0;
        }
        menu.hidden = false;
        wrap.classList.add('open');
        toggle.setAttribute('aria-expanded', 'true');
        if (pin) pinned = true;
    }

    function scheduleClose() {
        if (closeTimer) clearTimeout(closeTimer);
        closeTimer = setTimeout(function () {
            closeTimer = 0;
            if (!pinned && !wrap.matches(':hover')) closeMenu();
        }, 180);
    }

    /**
     * 由 setControlsState() 在每次更新显影状态后调用。
     * 菜单项仍沿用原来的 inline display 来判定是否可用。
     */
    function refresh() {
        if (!wrap) return;
        const visible = items.filter(isItemVisible);
        const any = visible.length > 0;
        wrap.style.display = any ? 'inline-flex' : 'none';
        if (!any) closeMenu();
        if (separator) {
            const exportVisible = ['md-image-btn', 'md-html-btn', 'md-pdf-btn', 'jsmind-image-btn', 'plantuml-svg-btn']
                .some(function (id) { const el = document.getElementById(id); return !!(el && isItemVisible(el)); });
            const saveVisible = ['jsmind-save-opml-btn', 'opml-save-mm-btn']
                .some(function (id) { const el = document.getElementById(id); return !!(el && isItemVisible(el)); });
            separator.hidden = !(exportVisible && saveVisible);
        }
        const signature = visible.map(function (el) { return el.id; }).join(',');
        if (signature !== lastVisibleSignature) {
            closeMenu();
            lastVisibleSignature = signature;
        }
    }

    function setBusy(entry, label) {
        busy = true;
        if (toggle) toggle.disabled = true;
        if (saveBtn) saveBtn.disabled = true;
        if (entry === 'export') {
            toggle.classList.add('is-busy');
            toggle.setAttribute('aria-busy', 'true');
            toggleLabel.textContent = label;
        } else {
            saveBtn.classList.add('is-busy');
            saveBtn.setAttribute('aria-busy', 'true');
            saveBtn.textContent = label;
        }
    }

    function clearBusy() {
        busy = false;
        if (toggle) {
            toggle.disabled = false;
            toggle.classList.remove('is-busy');
            toggle.removeAttribute('aria-busy');
            toggleLabel.textContent = toggleIdleLabel;
        }
        if (saveBtn) {
            saveBtn.disabled = false;
            saveBtn.classList.remove('is-busy');
            saveBtn.removeAttribute('aria-busy');
            saveBtn.textContent = saveIdleLabel;
        }
        refresh();
    }

    async function runAction(item) {
        if (busy) return;
        const cfg = ACTIONS[item.id];
        if (!cfg) return;
        const fn = window[cfg.fn];
        if (typeof fn !== 'function') {
            console.warn('[export-menu] 缺少处理函数:', cfg.fn);
            return;
        }
        closeMenu();
        setBusy('export', cfg.busy);
        try {
            // 先让浏览器把「导出中 / 保存中」画到入口按钮上，再开始同步耗时工作
            // （例如导出前克隆 DOM、window.print 等）。
            await new Promise(function (resolve) { setTimeout(resolve, 0); });
            await fn();
        } catch (err) {
            console.error('[export-menu] 操作失败:', err);
        } finally {
            clearBusy();
        }
    }

    async function runSave() {
        if (busy) return;
        if (typeof window.saveFileOnly !== 'function') return;
        setBusy('save', '保存中');
        try {
            await new Promise(function (resolve) { setTimeout(resolve, 0); });
            await window.saveFileOnly();
        } catch (err) {
            console.error('[export-menu] 保存失败:', err);
        } finally {
            clearBusy();
        }
    }

    function init() {
        if (initialized) return;
        wrap = document.getElementById(WRAP_ID);
        toggle = document.getElementById(TOGGLE_ID);
        menu = document.getElementById(MENU_ID);
        separator = document.getElementById(SEP_ID);
        saveBtn = document.getElementById(SAVE_BTN_ID);
        if (!wrap || !toggle || !menu) return;
        toggleLabel = toggle.querySelector('.export-menu-label');
        if (!toggleLabel) return;

        initialized = true;
        items = Array.prototype.slice.call(menu.querySelectorAll('.export-menu-item'));
        toggleIdleLabel = toggleLabel.textContent.trim() || '导出';
        if (saveBtn) saveIdleLabel = saveBtn.textContent.trim() || '保存';

        // 原先按钮上的 inline onclick 已移除，由这里统一包装（才能等待 Promise 并维护忙碌态）。
        items.forEach(function (item) {
            item.addEventListener('click', function (e) {
                e.preventDefault();
                e.stopPropagation();
                runAction(item);
            });
        });
        if (saveBtn) {
            saveBtn.addEventListener('click', function (e) {
                e.preventDefault();
                e.stopPropagation();
                runSave();
            });
        }

        // 悬停展开；移入菜单不会离开 wrap，因此不会触发关闭定时器。
        wrap.addEventListener('mouseenter', function () {
            if (!busy) openMenu(false);
        });
        wrap.addEventListener('mouseleave', function () {
            if (!pinned) scheduleClose();
        });

        // 点击：hover 打开后第一次点击固定住；再次点击关闭。无 hover 场景（键盘/触屏）可正常打开。
        toggle.addEventListener('click', function (e) {
            e.preventDefault();
            e.stopPropagation();
            if (busy) return;
            if (menu.hidden) {
                openMenu(true);
            } else if (pinned) {
                closeMenu();
            } else {
                pinned = true;
            }
        });

        document.addEventListener('pointerdown', function (e) {
            if (!wrap.contains(e.target)) closeMenu();
        }, true);
        document.addEventListener('keydown', function (e) {
            if (e.key === 'Escape' && !menu.hidden) {
                e.stopPropagation();
                closeMenu();
                try { toggle.focus(); } catch (err) { /* ignore */ }
            }
        }, true);

        refresh();
    }

    window.MdExportMenu = { init: init, refresh: refresh };

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', init);
    } else {
        init();
    }
})();
