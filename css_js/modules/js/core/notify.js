/**
 * ============================================================
 * notify.js —— 全局通知总线独立模块
 *
 * 由 main.html 抽出的 Notify / showNotification 实现：通知队列、定位、
 * 类型注册、自动关闭、富内容卡片与统一 showNotification 兼容入口。
 *
 * 不依赖主脚本内部状态；直接在 window 上暴露原有的 Notify 和 showNotification。
 * ============================================================
 */
(function () {
    'use strict';
    /**
     * 类型配置项：
     *   duration   默认自动关闭时长(ms)，0 = 不自动关闭（常驻）
     *   closable   是否显示右上角叉号（仅手动关闭）
     *   background 背景色（经 --notif-bg 注入，无需改 CSS）
     *   label      类型说明（可选）
     *
     * 用法示例：
     *   Notify.success('保存成功') / Notify.error('操作失败') / Notify.warning('警告')
     *   Notify.sticky('AI 任务计划未获批准，任务已中止。\n原因：…')   // 常驻 + 叉号
     *   Notify.sticky('✓ Agent 后台任务已完成', { onClick: () => openAgent() }) // 整条可点击
     *   const h = Notify.show('正在处理', 'info', 0); h.dismiss();
     *   Notify.registerType('urgent', { duration: 0, closable: true, background: 'rgb(...)' });
     */
    const Notify = (function () {
        // ── 内部常量（SRP：仅通知模块持有，外部不可见）──
        const MAX_COUNT = 5;
        const GAP = 8;
        const BOTTOM = 24;
        const DEFAULT_BG = 'rgb(90, 90, 110)';
        // ── 内部状态 ──
        const _active = [];
        // ── 类型注册表（OCP 扩展点）──
        const _types = new Map();
        /** 注册通知类型：新类型仅需注册配置，核心流程无需改动 */
        function registerType(name, config) {
            if (!name || typeof name !== 'string' || !config) return false;
            _types.set(name, {
                duration: 3000,
                closable: false,
                background: DEFAULT_BG,
                ...config,
            });
            return true;
        }
        // 内置类型预注册（颜色与原 CSS 各类型保持一致）
        registerType('success', { duration: 3000, background: 'rgb(26, 127, 55)', label: '成功' });
        registerType('error', { duration: 3000, background: 'rgb(207, 34, 46)', label: '错误' });
        registerType('warning', { duration: 3000, background: 'rgb(207, 150, 0)', label: '警告' });
        registerType('info', { duration: 3000, background: 'rgb(58, 131, 240)', label: '信息' });
        // sticky：右下角常驻 + 右上角叉号，只有点击叉号才消失
        registerType('sticky', { duration: 0, closable: true, background: 'rgb(86, 90, 110)', label: '持续通知' });
        // ── 定位：读/写分离避免多次重排 ──
        function _reposition() {
            const heights = new Array(_active.length);
            for (let i = 0; i < _active.length; i++) {
                heights[i] = _active[i].el.getBoundingClientRect().height;
            }
            let bottom = BOTTOM;
            for (let i = 0; i < _active.length; i++) {
                const el = _active[i].el;
                el.style.bottom = bottom + 'px';
                el.style.setProperty('--notif-layer', i);
                bottom += heights[i] + GAP;
            }
        }
        // ── 销毁：从队列移除 + 清理定时器 + 退场动画 ──
        function _dismiss(item, skipTransition = false) {
            const idx = _active.indexOf(item);
            if (idx === -1) return;
            _active.splice(idx, 1);
            item.isActive = false;
            if (item._timer) {
                clearTimeout(item._timer);
                item._timer = null;
            }
            const el = item.el;
            if (skipTransition) {
                el.remove();
            } else {
                el.classList.add('dismissing');
                setTimeout(() => {
                    if (el.parentNode) el.remove();
                }, 300);
            }
            _reposition();
        }
        // ── 渲染：按类型配置构建 DOM（closable 渲染文本 + 叉号）──
        function _render(text, config) {
            const el = document.createElement('div');
            el.className = 'editor-notification';
            el.setAttribute('role', 'alert');
            el.style.setProperty('--notif-bg', config.background || DEFAULT_BG);
            if (config.closable) {
                el.classList.add('closable');
                const textSpan = document.createElement('span');
                textSpan.textContent = text;
                const closeBtn = document.createElement('button');
                closeBtn.type = 'button';
                closeBtn.className = 'editor-notification-close';
                closeBtn.setAttribute('aria-label', '关闭通知');
                closeBtn.innerHTML = '<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18" /></svg>';
                el.appendChild(textSpan);
                el.appendChild(closeBtn);
            } else {
                el.textContent = text;
            }
            return el;
        }
        // ── 统一入口（DIP）：所有通知都经此通道 ──
        function show(text, type = 'success', duration, options = {}) {
            const config = _types.get(type) || _types.get('info') || {};
            // 显式 duration 优先，否则用类型默认；0 = 常驻（不自动关闭）
            const effectiveDuration = duration !== undefined ? duration : (config.duration || 0);
            // 数量上限淘汰：不可自动关闭（常驻）通知仅能手动关闭，不参与淘汰（保持"一直存在"）
            while (_active.length >= MAX_COUNT) {
                const victim = _active.find(it => it._autoDismissible);
                if (!victim) break; // 全部为常驻通知时允许超出上限，不再自动淘汰
                _dismiss(victim, true);
            }
            const el = _render(text, config);
            document.body.appendChild(el);
            // LSP：统一通知句柄契约
            const item = {
                el,
                type,
                isActive: true,
                sticky: type === 'sticky',
                _timer: null,
                _autoDismissible: effectiveDuration > 0,
            };
            item.dismiss = () => _dismiss(item);
            _active.push(item);
            _reposition();
            // closable：右上角叉号，唯一手动关闭途径
            if (config.closable) {
                const closeBtn = el.querySelector('.editor-notification-close');
                if (closeBtn) {
                    closeBtn.addEventListener('click', (event) => {
                        event.stopPropagation();
                        _dismiss(item);
                    });
                }
            }
            if (options && typeof options.onClick === 'function') {
                el.classList.add('is-clickable');
                el.addEventListener('click', (event) => {
                    if (event.target && event.target.closest &&
                        event.target.closest('.editor-notification-close')) return;
                    _dismiss(item);
                    try {
                        const result = options.onClick();
                        if (result && typeof result.catch === 'function') {
                            result.catch((err) => console.warn('[Notify] 通知点击回调失败:', err));
                        }
                    } catch (err) {
                        console.warn('[Notify] 通知点击回调失败:', err);
                    }
                });
            }
            // 自动关闭（effectiveDuration > 0 时）
            if (effectiveDuration > 0) {
                item._timer = setTimeout(() => {
                    item._timer = null;
                    _dismiss(item);
                }, effectiveDuration + 300);
            }
            return item;
        }
        // ── 富内容卡片：调用方自行构建 DOM，复用通知通道的定位/队列/销毁 ──
        function showCard(el, options = {}) {
            if (!el) return null;
            const effectiveDuration = options.duration !== undefined ? options.duration : 0;
            while (_active.length >= MAX_COUNT) {
                const victim = _active.find(it => it._autoDismissible);
                if (!victim) break;
                _dismiss(victim, true);
            }
            document.body.appendChild(el);
            const item = {
                el,
                type: options.type || 'rich',
                isActive: true,
                sticky: true,
                _timer: null,
                _autoDismissible: effectiveDuration > 0,
            };
            item.dismiss = () => _dismiss(item);
            _active.push(item);
            _reposition();
            if (effectiveDuration > 0) {
                item._timer = setTimeout(() => {
                    item._timer = null;
                    _dismiss(item);
                }, effectiveDuration + 300);
            }
            return item;
        }
        // ── 清空全部（跳过动画，供页面销毁/重置使用）──
        function clear() {
            while (_active.length) _dismiss(_active[0], true);
        }
        // ── 查询当前活跃通知（只读快照）──
        function getActive() {
            return _active.slice();
        }
        // ISP：仅暴露最小接口集
        return {
            show,
            showCard,
            notify: show,                    // 语义化别名
            success: (text) => show(text, 'success'),
            error: (text) => show(text, 'error'),
            warning: (text) => show(text, 'warning'),
            info: (text) => show(text, 'info'),
            sticky: (text, options) => show(text, 'sticky', undefined, options),
            dismiss: _dismiss,
            clear,
            getActive,
            registerType,
        };
    })();
    // 全局通道挂载；历史 showNotification 兼容适配（转发同一通道，后续新代码统一用 Notify）
    window.Notify = Notify;
    function showNotification(text, type, duration) {
        return Notify.show(text, type, duration);
    }
    // 兼容主页面、模块及内联脚本现有的全局调用方式。
    window.Notify = Notify;
    window.showNotification = showNotification;
})();
