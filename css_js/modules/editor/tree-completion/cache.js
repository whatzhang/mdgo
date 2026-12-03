/**
 * tree-completion/cache.js —— 节点补全结果缓存（LRU + TTL）
 *
 * 纯逻辑（Node 可直接加载）：key 由上下文指纹生成，不含 requestId/revision；
 * 命中后仍需通过控制器的节点/树版本二次校验，避免复用过期内容。
 */
(function (global, factory) {
    'use strict';
    var api = factory();
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
    if (global) global.MdTreeCache = api;
    return api;
})(typeof window !== 'undefined' ? window : globalThis, function () {
    'use strict';

    /** @param {number} capacity @param {number} ttlMs */
    function TreeCompletionCache(capacity, ttlMs) {
        this.capacity = (typeof capacity === 'number' && capacity > 0) ? Math.floor(capacity) : 100;
        this.ttlMs = (typeof ttlMs === 'number' && ttlMs >= 0) ? ttlMs : 60000;
        this.map = new Map(); // key -> { value, ts }（迭代序 = 最旧在前）
    }

    TreeCompletionCache.prototype.get = function (key) {
        var entry = this.map.get(key);
        if (entry === undefined) return undefined;
        if (Date.now() - entry.ts >= this.ttlMs) {
            this.map.delete(key);
            return undefined;
        }
        this.map.delete(key); // 命中移到最新
        this.map.set(key, entry);
        return entry.value;
    };

    TreeCompletionCache.prototype.set = function (key, value) {
        if (this.map.has(key)) this.map.delete(key);
        this.map.set(key, { value: value, ts: Date.now() });
        while (this.map.size > this.capacity) {
            var oldest = this.map.keys().next().value;
            this.map.delete(oldest);
        }
        return value;
    };

    TreeCompletionCache.prototype.clear = function () {
        this.map.clear();
    };

    TreeCompletionCache.prototype.size = function () {
        return this.map.size;
    };

    /** djb2：相同 parts 恒等、不同 parts 稳定相异 */
    TreeCompletionCache.keyFrom = function (parts) {
        var list = Array.isArray(parts) ? parts : [];
        var s = list.map(function (p) { return String(p == null ? '' : p); }).join('\u0001');
        var h = 5381;
        for (var i = 0; i < s.length; i++) h = ((h << 5) + h + s.charCodeAt(i)) | 0;
        return (h >>> 0).toString(16);
    };

    return {
        TreeCompletionCache: TreeCompletionCache
    };
});
