/**
 * tree-completion/auto-trigger.js —— 子节点自动触发策略（纯逻辑）
 *
 * 供控制器与单测使用：只做判定，不触达 DOM/网络/编辑器。
 * 规则（与 PRD §4.2 对齐）：
 *   1. 启用、未暂停、可编辑、非编辑态、无交互中、无可见建议/在途请求；
 *   2. 选中稳定达到 selectionDelayMs（默认 600ms）；
 *   3. 该节点本次会话未被 Esc 拒绝过；
 *   4. 无子节点 → 立即允许（帮助展开）；有子节点 → 距上次自动触发 ≥ cooldownMs（默认 20s）。
 */
(function (global, factory) {
    'use strict';
    var api = factory();
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
    if (global) global.MdTreeAutoTrigger = api;
    return api;
})(typeof window !== 'undefined' ? window : globalThis, function () {
    'use strict';

    var DEFAULTS = Object.freeze({
        selectionDelayMs: 600,
        cooldownMs: 20000
    });

    function getFromMap(map, key) {
        if (!map || typeof map.get !== 'function') return 0;
        var v = map.get(key);
        return typeof v === 'number' ? v : 0;
    }

    /**
     * @param {Object} input
     * @param {boolean} input.enabled 节点补全总开关
     * @param {boolean} input.autoChildEnabled 子节点自动触发开关
     * @param {boolean} [input.paused]
     * @param {boolean} [input.editable]
     * @param {boolean} [input.editing] 当前节点是否处于编辑态
     * @param {boolean} [input.interacting] 拖拽/平移/菜单/弹窗中
     * @param {boolean} [input.hasVisibleSuggestion]
     * @param {boolean} [input.hasInFlight]
     * @param {string} [input.nodeId]
     * @param {boolean} [input.hasChildren]
     * @param {number} [input.selectionStableMs]
     * @param {number} [input.now]
     * @param {Map<string, number>} [input.lastAutoAtByNode]
     * @param {Set<string>} [input.dismissedNodes]
     * @param {number} [input.selectionDelayMs]
     * @param {number} [input.cooldownMs]
     * @returns {{trigger: boolean, reason: string}}
     */
    function decide(input) {
        input = input || {};
        if (!input.enabled || !input.autoChildEnabled) return { trigger: false, reason: 'disabled' };
        if (input.paused) return { trigger: false, reason: 'paused' };
        if (!input.editable) return { trigger: false, reason: 'readonly' };
        if (input.editing) return { trigger: false, reason: 'editing' };
        if (input.interacting) return { trigger: false, reason: 'interacting' };
        if (input.hasVisibleSuggestion || input.hasInFlight) return { trigger: false, reason: 'busy' };
        if (!input.nodeId) return { trigger: false, reason: 'no-selection' };

        var delay = typeof input.selectionDelayMs === 'number' ? input.selectionDelayMs : DEFAULTS.selectionDelayMs;
        if ((input.selectionStableMs || 0) < delay) return { trigger: false, reason: 'unstable' };
        if (input.dismissedNodes && typeof input.dismissedNodes.has === 'function' && input.dismissedNodes.has(input.nodeId)) {
            return { trigger: false, reason: 'dismissed' };
        }
        if (!input.hasChildren) return { trigger: true, reason: 'expand' };

        var now = typeof input.now === 'number' ? input.now : Date.now();
        var cooldown = typeof input.cooldownMs === 'number' ? input.cooldownMs : DEFAULTS.cooldownMs;
        var last = getFromMap(input.lastAutoAtByNode, input.nodeId);
        if (now - last >= cooldown) return { trigger: true, reason: 'cooldown-passed' };
        return { trigger: false, reason: 'cooldown' };
    }

    return {
        DEFAULTS: DEFAULTS,
        decide: decide
    };
});
