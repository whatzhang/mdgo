/**
 * opml-level-menu.js —— OPML/思维导图右上角「层级」下拉入口
 *
 * 菜单项继续直接调用原有的 collapse1Level / expandAll，不改动折叠逻辑。
 * 支持悬停展开、点击固定、点击外部或 Esc 关闭，以及键盘聚焦操作。
 */
(function () {
    'use strict';

    const WRAP_ID = 'opml-level-menu-wrap';
    const TOGGLE_ID = 'opml-level-menu-toggle';
    const MENU_ID = 'opml-level-menu';

    let wrap = null;
    let toggle = null;
    let menu = null;
    let initialized = false;
    let closeTimer = 0;
    let pinned = false;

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
        if (!wrap || !menu || wrap.offsetParent === null || menu.hidden === false) {
            if (pin && menu && !menu.hidden) pinned = true;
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

    function init() {
        if (initialized) return;
        wrap = document.getElementById(WRAP_ID);
        toggle = document.getElementById(TOGGLE_ID);
        menu = document.getElementById(MENU_ID);
        if (!wrap || !toggle || !menu) return;
        initialized = true;

        wrap.addEventListener('mouseenter', function () {
            openMenu(false);
        });
        wrap.addEventListener('mouseleave', function () {
            if (!pinned) scheduleClose();
        });

        toggle.addEventListener('click', function (e) {
            e.preventDefault();
            e.stopPropagation();
            if (menu.hidden) {
                openMenu(true);
            } else if (pinned) {
                closeMenu();
            } else {
                pinned = true;
            }
        });

        // 原按钮的 onclick 先执行（折叠/展开），这里只负责收起菜单。
        menu.addEventListener('click', function (e) {
            if (e.target.closest('.opml-level-menu-item')) closeMenu();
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
    }

    function refresh() {
        if (!wrap) return;
        if (wrap.offsetParent === null) closeMenu();
    }

    window.MdOpmlLevelMenu = { init: init, refresh: refresh, close: closeMenu };

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', init);
    } else {
        init();
    }
})();
