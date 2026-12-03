/**
 * tree-completion/telemetry.js —— 节点补全本地统计（仅元数据）
 *
 * 计数与延迟样本；surface/mode 由事件参数携带，随埋点上报后端入库。
 * 不记录节点正文（隐私要求）。
 */
(function (global, factory) {
    'use strict';
    var api = factory();
    if (typeof module !== 'undefined' && module.exports) module.exports = api;
    if (global) global.MdTreeTelemetry = api;
    return api;
})(typeof window !== 'undefined' ? window : globalThis, function () {
    'use strict';

    var KINDS = ['requested', 'shown', 'accepted', 'rejected', 'expired', 'errors'];

    function TreeCompletionTelemetry() {
        this.counters = {};
        for (var i = 0; i < KINDS.length; i++) this.counters[KINDS[i]] = 0;
        this.latencies = [];
        this.ringSize = 200;
    }

    TreeCompletionTelemetry.prototype.record = function (kind, meta) {
        if (Object.prototype.hasOwnProperty.call(this.counters, kind)) this.counters[kind]++;
        if (meta && typeof meta.latencyMs === 'number' && isFinite(meta.latencyMs)) {
            this.latencies.push(meta.latencyMs);
            while (this.latencies.length > this.ringSize) this.latencies.shift();
        }
    };

    function percentile(samples, p) {
        if (!samples.length) return 0;
        var sorted = samples.slice().sort(function (a, b) { return a - b; });
        var idx = Math.ceil(p * sorted.length) - 1;
        if (idx < 0) idx = 0;
        if (idx > sorted.length - 1) idx = sorted.length - 1;
        return sorted[idx];
    }

    TreeCompletionTelemetry.prototype.snapshot = function () {
        var out = {};
        for (var i = 0; i < KINDS.length; i++) out[KINDS[i]] = this.counters[KINDS[i]];
        out.p50LatencyMs = percentile(this.latencies, 0.5);
        out.p90LatencyMs = percentile(this.latencies, 0.9);
        return out;
    };

    return {
        TreeCompletionTelemetry: TreeCompletionTelemetry
    };
});
