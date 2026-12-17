// Dashboard 右卡片（#dashboard-info-right）：Agent 总览面板
// 数据来自后端聚合命令 dashboard_agent_overview(dir_path)
// 版式对齐设计稿：头部 + 状态标签 + 4 KPI + Token 趋势/Agent 资产 + 最近会话 + 最近定时任务
// 样式复用全局 --color-* / --t-* 设计令牌，视觉基调与左卡片 DashboardQuickPanel 一致。
(function () {
    'use strict';

    if (window.AgentOverviewPanel) return;

    const VERSION = '2.0.0';
    const EL_ID = 'dashboard-info-right';
    const POLL_INTERVAL_MS = 4000;
    const REFRESH_DEBOUNCE_MS = 180;
    const RENDER_FLUSH_MS = 160;

    // ─── 状态 ───

    let root = null;
    let mounted = false;
    let currentDir = '';
    let snapshot = null;
    let loadError = '';
    let flightSeq = 0;
    let pollTimer = null;
    let scheduledRefresh = null;
    let renderFlushTimer = null;
    let lastHtml = '';
    let listenersBound = false;
    let listenerGen = 0;
    let unlisteners = [];
    let hostListenersBound = false;
    // 折线图按容器实际像素尺寸绘制，ResizeObserver 跟踪尺寸变化（字体不随 viewBox 缩放）
    let chartSize = { width: 0, height: 0 };
    let chartResizeObserver = null;
    let observedChartPlot = null;
    let chartResizeTimer = 0;
    let pendingChartSize = null;

    // ─── 基础工具 ───

    function getInvoke() {
        if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
            return window.__TAURI__.core.invoke;
        }
        if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {
            return window.__TAURI_INTERNALS__.invoke;
        }
        return null;
    }
    function hasBackend() { return !!getInvoke(); }
    function hasTauriEvents() {
        return !!(window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === 'function');
    }

    function currentRootSafe() {
        try {
            if (window.__mdgoHost && typeof window.__mdgoHost.rootPath === 'function') {
                const path = window.__mdgoHost.rootPath();
                if (path) return String(path);
            }
        } catch (e) { /* 降级 */ }
        try {
            if (typeof currentRootPath !== 'undefined' && currentRootPath) return String(currentRootPath);
        } catch (e) { /* 降级 */ }
        return '';
    }

    function normalizeRoot(value) {
        return String(value || '')
            .replace(/^\\\\\?\\/, '')
            .replace(/\\/g, '/')
            .replace(/\/+$/, '')
            .toLowerCase();
    }
    function sameRoot(a, b) {
        if (!a || !b) return false;
        return normalizeRoot(a) === normalizeRoot(b);
    }
    function rootChanged(next) {
        if (!currentDir) return !!next;
        if (!next) return true;
        return !sameRoot(next, currentDir);
    }

    function esc(value) {
        return String(value === null || value === undefined ? '' : value)
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;')
            .replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
    }

    function errorMessage(error) {
        if (!error) return '未知错误';
        if (typeof error === 'string') return error;
        if (typeof error.message === 'string' && error.message) return error.message;
        try { return JSON.stringify(error); } catch (e) { return String(error); }
    }

    function notify(message, type) {
        const text = String(message || '');
        try {
            if (window.__mdgoHost && typeof window.__mdgoHost.notify === 'function') {
                window.__mdgoHost.notify(text, type || 'info', 4000);
                return;
            }
        } catch (e) { /* 降级 */ }
        if (typeof window.showNotification === 'function') {
            try { window.showNotification(text, type || 'info', 4000); } catch (e) { /* 忽略 */ }
        }
    }

    function num(value, fallback) {
        const n = Number(value);
        if (Number.isFinite(n)) return n;
        return fallback === undefined ? 0 : fallback;
    }
    function count(value) {
        const n = Number(value);
        return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0;
    }
    function trimFixed(text) {
        return String(text).replace(/\.0+$/, '');
    }
    function fmtCount(value) {
        const n = count(value);
        try { return n.toLocaleString('zh-CN'); } catch (e) { return String(n); }
    }
    function fmtTokens(value) {
        const n = Math.max(0, num(value));
        if (n >= 999500) return trimFixed((n / 1e6).toFixed(1)) + 'M';
        if (n >= 1000) return trimFixed((n / 1000).toFixed(1)) + 'k';
        return String(Math.round(n));
    }
    /** 图表纵轴刻度：允许小数，避免 2.5 被取整成 3。 */
    function fmtAxis(value) {
        const n = Math.max(0, num(value));
        if (n >= 1e6) return trimFixed((n / 1e6).toFixed(1)) + 'M';
        if (n >= 1000) return trimFixed((n / 1000).toFixed(1)) + 'k';
        if (n === 0) return '0';
        return trimFixed(n.toFixed(1));
    }
    function fmtDuration(ms) {
        const n = num(ms, -1);
        if (n < 0) return '';
        if (n < 1000) return Math.round(n) + 'ms';
        if (n < 60000) return trimFixed((n / 1000).toFixed(1)) + 's';
        const totalSec = Math.floor(n / 1000);
        const m = Math.floor(totalSec / 60);
        const s = totalSec % 60;
        return s ? m + ' 分 ' + s + ' 秒' : m + ' 分钟';
    }
    function truncate(text, max) {
        const s = String(text === null || text === undefined ? '' : text);
        const limit = max > 0 ? max : 80;
        if (s.length <= limit) return s;
        return s.slice(0, Math.max(0, limit - 1)) + '…';
    }

    function pad2(n) { return String(n).padStart(2, '0'); }
    function hhmm(date) { return pad2(date.getHours()) + ':' + pad2(date.getMinutes()); }
    function sameDay(a, b) {
        return a.getFullYear() === b.getFullYear()
            && a.getMonth() === b.getMonth()
            && a.getDate() === b.getDate();
    }
    /** 与左卡片 timeText 同一套相对时间规则：刚刚 → N 分钟前 → N 小时前 → 今天/昨天 HH:mm → MM-DD。 */
    function timeText(ms) {
        const t = num(ms);
        if (!t) return '';
        const now = new Date();
        const date = new Date(t);
        const diff = now.getTime() - t;
        if (diff < 0 || diff < 60 * 1000) return '刚刚';
        if (diff < 60 * 60 * 1000) return Math.max(1, Math.floor(diff / 60000)) + ' 分钟前';
        if (diff < 3 * 60 * 60 * 1000) return Math.floor(diff / 3600000) + ' 小时前';
        if (sameDay(date, now)) return '今天 ' + hhmm(date);
        const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
        if (sameDay(date, yesterday)) return '昨天 ' + hhmm(date);
        if (date.getFullYear() === now.getFullYear()) {
            return pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
        }
        return date.getFullYear() + '-' + pad2(date.getMonth() + 1) + '-' + pad2(date.getDate());
    }

    function weekdayOf(dateStr) {
        const parts = String(dateStr || '').split('-').map(Number);
        if (parts.length !== 3 || !parts[0] || !parts[1] || !parts[2]) return '';
        const date = new Date(parts[0], parts[1] - 1, parts[2]);
        if (Number.isNaN(date.getTime())) return '';
        return ['周日', '周一', '周二', '周三', '周四', '周五', '周六'][date.getDay()] || '';
    }

    /**
     * 模型接入层展示名：优先按 endpoint/model 匹配设置页同一份 MODEL_PROFILES，
     * 避免把 endpoint URL（当前配置里 endpoint 可能是完整 chat/completions 地址）当 provider 展示。
     */
    function providerName(model) {
        if (!model) return '';
        const endpoint = String(model.endpoint || '').replace(/\/+$/, '').toLowerCase();
        const modelName = String(model.model || '').toLowerCase();
        try {
            const profiles = typeof MODEL_PROFILES !== 'undefined' && Array.isArray(MODEL_PROFILES) ? MODEL_PROFILES : [];
            let hit = null;
            if (endpoint) {
                hit = profiles.find((p) => {
                    if (!p || !p.name) return false;
                    const base = String(p.baseURL || '').replace(/\/+$/, '').toLowerCase();
                    return !!base && (endpoint === base || endpoint.indexOf(base + '/') === 0);
                }) || null;
            }
            if (!hit && modelName && typeof llmGetActiveProfile === 'function') {
                const active = llmGetActiveProfile();
                if (active && active.name) {
                    const names = Array.isArray(active.models)
                        ? active.models.map((m) => String(m && m.name || m || '').toLowerCase())
                        : [];
                    const activeModel = String(active.model || '').toLowerCase();
                    if (activeModel === modelName || names.indexOf(modelName) >= 0) hit = active;
                }
            }
            if (hit && hit.name) return String(hit.name).trim();
        } catch (e) { /* 设置页未加载时降级到域名 */ }
        const match = String(model.endpoint || '').match(/^[a-z][a-z0-9+.-]*:\/\/([^/]+)/i);
        return match ? match[1].replace(/^www\./i, '') : '';
    }

    // ─── 图标（16×16 线性图标，与左卡片同一 stroke 风格） ───

    const SVG_OPEN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">';
    const SVG_BOLD = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">';
    const ICONS = {
        bot: SVG_OPEN + '<rect x="4" y="8" width="16" height="12" rx="2"/><path d="M12 8V4"/><circle cx="12" cy="3" r="1"/><path d="M9 13h.01M15 13h.01"/><path d="M9 17h6"/></svg>',
        chat: SVG_OPEN + '<path d="M21 11.5a8.5 8.5 0 0 1-8.5 8.5H4l-1 2v-6.1A8.5 8.5 0 1 1 21 11.5Z"/></svg>',
        list: SVG_OPEN + '<path d="M8 6h13M8 12h13M8 18h13"/><circle cx="3.5" cy="6" r="1"/><circle cx="3.5" cy="12" r="1"/><circle cx="3.5" cy="18" r="1"/></svg>',
        chip: SVG_OPEN + '<rect x="5" y="5" width="14" height="14" rx="2"/><path d="M9 2v3M15 2v3M9 19v3M15 19v3M2 9h3M2 15h3M19 9h3M19 15h3"/></svg>',
        clock: SVG_OPEN + '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>',
        check: SVG_BOLD + '<path d="M20 6 9 17l-5-5"/></svg>',
        x: SVG_BOLD + '<circle cx="12" cy="12" r="9"/><path d="m15 9-6 6M9 9l6 6"/></svg>',
    };

    // ─── 状态/标签映射 ───

    const RUN_STATUS = {
        success: { tone: 'is-ok', text: '成功' },
        failed: { tone: 'is-err', text: '失败' },
        running: { tone: 'is-warn', text: '运行中' },
        queued: { tone: 'is-warn', text: '排队中' },
        cancelled: { tone: 'is-muted', text: '已取消' },
        interrupted: { tone: 'is-err', text: '已中断' },
        missed: { tone: 'is-muted', text: '已错过' },
    };

    function modeName(mode) {
        if (mode === 'rag') return 'Agent';
        if (mode === 'doc') return '文档助手';
        return 'Chat';
    }

    // ─── 各子块渲染 ───

    function renderBanners(d) {
        const parts = [];
        if (loadError) {
            parts.push('<div class="aop-banner is-error" role="status"><span class="aop-banner-text">刷新失败：'
                + esc(truncate(loadError, 160))
                + '</span><button type="button" class="aop-link" data-action="reload">重试</button></div>');
        }
        const warnings = d && Array.isArray(d.warnings) ? d.warnings : [];
        if (warnings.length) {
            const full = warnings.join('；');
            parts.push('<div class="aop-banner is-warn" role="status" title="' + esc(full) + '"><span class="aop-banner-text">部分数据暂不可用：'
                + esc(truncate(full, 110))
                + '</span><button type="button" class="aop-link" data-action="reload">重试</button></div>');
        }
        return parts.join('');
    }

    function renderHead(d) {
        const model = (d && d.model) || {};
        const hint = model.configured && model.model
            ? '当前知识库 · ' + String(model.model)
            : '当前知识库 · 模型未配置';
        return ''
            + '<div class="aop-head">'
            + '<div class="aop-head-title">' + ICONS.bot + '<span>Agent 总览</span>'
            + '<span class="aop-head-hint" title="' + esc(hint) + '">' + esc(hint) + '</span></div>'
            + '<button type="button" class="aop-link" data-action="open-agent" title="打开 Agent 对话页">Agent 页</button>'
            + '</div>';
    }

    function renderStatus(d) {
        const model = (d && d.model) || {};
        const configured = !!model.configured;
        const current = configured
            ? [providerName(model), model.model].filter(Boolean).join(' · ') || '已配置'
            : '模型未配置';
        const modelTone = configured ? 'is-ok' : 'is-err';
        const modeTone = configured ? 'is-ok' : 'is-muted';
        const parts = [
            '<button type="button" class="aop-pill ' + modelTone + '" data-action="open-settings" title="'
                + esc(configured ? '当前模型（点击查看设置）' : '模型尚未配置（点击前往设置）') + '">'
                + '<span class="aop-dot"></span><span class="aop-pill-text">当前模型：' + esc(current) + '</span></button>',
            '<button type="button" class="aop-pill ' + modeTone + '" data-action="open-agent" title="切换到 Agent（RAG）模式">'
                + '<span class="aop-dot"></span><span class="aop-pill-text">Agent（RAG）' + (configured ? '就绪' : '待配置') + '</span></button>',
            '<button type="button" class="aop-pill ' + modeTone + '" data-action="open-chat" title="切换到 Chat 模式">'
                + '<span class="aop-dot"></span><span class="aop-pill-text">Chat' + (configured ? '就绪' : '待配置') + '</span></button>',
        ];
        const active = d && Array.isArray(d.active_tasks) ? d.active_tasks : [];
        active.forEach((task) => {
            const msg = String(task.status_message || '').trim() || '运行中';
            parts.push('<span class="aop-pill is-warn" title="' + esc(modeName(task.mode) + ' 任务运行中：' + msg) + '">'
                + '<span class="aop-dot"></span><span class="aop-pill-text">' + esc(modeName(task.mode)) + ' · ' + esc(truncate(msg, 26)) + '</span></span>');
        });
        return '<div class="aop-status-strip">' + parts.join('') + '</div>';
    }

    function renderKpis(d) {
        const kpi = d.kpi || {};
        const runs = Array.isArray(d.recent_runs) ? d.recent_runs : [];
        const configured = !!(d.model && d.model.configured);
        const latestRun = runs[0] || null;
        const anyActiveRun = runs.some((r) => r.status === 'running' || r.status === 'queued');

        let taskDot = 'is-muted';
        if (latestRun && (latestRun.status === 'failed' || latestRun.status === 'interrupted')) taskDot = 'is-err';
        else if (anyActiveRun) taskDot = 'is-warn';
        else if (kpi.scheduled_enabled_count > 0) taskDot = 'is-ok';

        const sessionDot = kpi.session_count > 0 ? 'is-ok' : 'is-muted';
        const messageDot = kpi.message_count > 0 ? 'is-ok' : 'is-muted';
        const tokenDot = kpi.token_total > 0 ? 'is-ok' : (configured ? 'is-muted' : 'is-err');

        const sessionSub = kpi.session_added_this_month > 0
            ? '本月 +' + fmtCount(kpi.session_added_this_month)
            : '本月暂无新增';
        const taskSub = kpi.scheduled_task_count > 0
            ? fmtCount(kpi.scheduled_enabled_count) + ' 个启用 · ' + fmtCount(kpi.scheduled_paused_count) + ' 个暂停'
            : '尚未创建';

        const items = [
            {
                key: 'sessions', label: '会话', icon: ICONS.chat, dot: sessionDot,
                value: fmtCount(kpi.session_count), sub: sessionSub,
                title: '全部会话 ' + fmtCount(kpi.session_count) + ' 个 · ' + sessionSub,
            },
            {
                key: 'messages', label: '消息', icon: ICONS.list, dot: messageDot,
                value: fmtCount(kpi.message_count), sub: '用户提问 ' + fmtCount(kpi.user_message_count),
                title: '消息共 ' + fmtCount(kpi.message_count) + ' 条（含用户与助手），其中用户提问 '
                    + fmtCount(kpi.user_message_count) + ' 条',
            },
            {
                key: 'tokens', label: 'Token', icon: ICONS.chip, dot: tokenDot,
                value: fmtTokens(kpi.token_total), sub: '近 7 天',
                title: '近 7 个自然日共消耗 ' + fmtCount(kpi.token_total) + ' tokens（会话 + 定时任务）',
            },
            {
                key: 'tasks', label: '定时任务', icon: ICONS.clock, dot: taskDot,
                value: fmtCount(kpi.scheduled_task_count), sub: taskSub,
                title: '定时任务共 ' + fmtCount(kpi.scheduled_task_count) + ' 个 · ' + taskSub,
            },
        ];

        return '<div class="aop-kpi-grid">' + items.map((it) => ''
            + '<div class="aop-kpi" data-kpi="' + esc(it.key) + '" title="' + esc(it.title) + '">'
            + '<div class="aop-kpi-label"><span class="aop-kpi-dot ' + it.dot + '"></span>' + it.icon
            + '<span class="aop-kpi-name">' + esc(it.label) + '</span></div>'
            + '<div class="aop-kpi-value">' + esc(it.value) + '</div>'
            + '<div class="aop-kpi-sub">' + esc(it.sub) + '</div>'
            + '</div>').join('') + '</div>';
    }

    /** 取 1 / 2 / 2.5 / 5 / 10 × 10^n 的“好看”上限，保证纵轴刻度是有限且稳定的。 */
    function niceMax(value) {
        const v = num(value);
        if (!(v > 0)) return 1;
        const exp = Math.pow(10, Math.floor(Math.log10(v)));
        const f = v / exp;
        let nf;
        if (f <= 1) nf = 1;
        else if (f <= 2) nf = 2;
        else if (f <= 2.5) nf = 2.5;
        else if (f <= 5) nf = 5;
        else nf = 10;
        return nf * exp;
    }

    function chartSeriesList(series) {
        return (Array.isArray(series) ? series : [])
            .filter((p) => p && p.date)
            .map((p) => ({ date: String(p.date), tokens: count(p.tokens) }));
    }

    function hasChartData(list) {
        return list.length > 0 && list.some((p) => p.tokens > 0);
    }

    /**
     * 按“容器实际 CSS 像素”绘制 SVG：viewBox 的宽高就是测量到的宽高（缩放比 1），
     * 因此坐标轴文字始终是固定的 10px，不会在窗口最大化时被等比放大。
     */
    function chartSvgMarkup(list, width, height) {
        const W = Math.max(80, Math.round(width));
        const H = Math.max(60, Math.round(height));
        const P = { l: 36, r: 8, t: 8, b: 22 };
        const tokens = list.map((p) => p.tokens);
        const peak = Math.max.apply(null, tokens);
        const yMax = niceMax(peak);
        const iw = Math.max(30, W - P.l - P.r);
        const ih = Math.max(20, H - P.t - P.b);
        const slot = iw / list.length;
        const x = (i) => P.l + slot * i + slot / 2;
        const y = (v) => P.t + ih - (v / yMax) * ih;

        const points = list.map((p, i) => (i === 0 ? 'M' : 'L') + x(i).toFixed(1) + ',' + y(tokens[i]).toFixed(1)).join(' ');
        const area = points
            + ' L' + x(list.length - 1).toFixed(1) + ',' + (P.t + ih).toFixed(1)
            + ' L' + x(0).toFixed(1) + ',' + (P.t + ih).toFixed(1) + ' Z';

        const ticks = [0, yMax / 2, yMax];
        const grid = ticks.map((v) => {
            const gy = y(v).toFixed(1);
            return '<line class="aop-chart-grid" x1="' + P.l + '" y1="' + gy + '" x2="' + (W - P.r) + '" y2="' + gy + '"></line>'
                + '<text class="aop-chart-axis" x="' + (P.l - 7) + '" y="' + (num(gy) + 3.5).toFixed(1)
                + '" text-anchor="end">' + esc(fmtAxis(v)) + '</text>';
        }).join('');

        const labels = list.map((p, i) => {
            const text = weekdayOf(p.date) || String(p.date).slice(5);
            return '<text class="aop-chart-axis" x="' + x(i).toFixed(1) + '" y="' + (H - 5)
                + '" text-anchor="middle">' + esc(text) + '</text>';
        }).join('');

        const dots = list.map((p, i) => {
            const tip = p.date + ' ' + weekdayOf(p.date) + ' · ' + fmtCount(tokens[i]) + ' tokens';
            return '<g class="aop-chart-point">'
                + '<circle cx="' + x(i).toFixed(1) + '" cy="' + y(tokens[i]).toFixed(1) + '" r="7" fill="transparent"></circle>'
                + '<circle class="aop-chart-dot" cx="' + x(i).toFixed(1) + '" cy="' + y(tokens[i]).toFixed(1) + '" r="2.2"></circle>'
                + '<title>' + esc(tip) + '</title></g>';
        }).join('');

        const title = 'Token 消耗趋势（近 7 天）';
        return ''
            + '<svg class="aop-chart-svg" viewBox="0 0 ' + W + ' ' + H + '" preserveAspectRatio="xMidYMid meet" role="img" aria-label="'
            + esc(title + '折线图（会话与定时任务），峰值 ' + fmtCount(peak) + ' tokens') + '">'
            + grid + '<path class="aop-chart-area" d="' + area + '"></path>'
            + '<path class="aop-chart-line" d="' + points + '"></path>' + dots + labels
            + '</svg>';
    }

    function renderTokenChart(series) {
        const title = 'Token 消耗趋势（近 7 天）';
        const list = chartSeriesList(series);
        if (!hasChartData(list)) {
            return ''
                + '<section class="aop-panel-card aop-chart-card" aria-label="' + esc(title) + '">'
                + '<div class="aop-panel-head"><span class="aop-panel-title">' + esc(title) + '</span></div>'
                + '<div class="aop-empty aop-empty-chart"><strong>暂无消耗数据</strong>'
                + '<small>开始对话或执行定时任务后，近 7 天的 Token 用量会显示在这里</small></div>'
                + '</section>';
        }

        const peak = Math.max.apply(null, list.map((p) => p.tokens));
        const total = list.reduce((sum, p) => sum + p.tokens, 0);
        const w = chartSize.width >= 80 ? chartSize.width : 320;
        const h = chartSize.height >= 60 ? chartSize.height : 112;
        return ''
            + '<section class="aop-panel-card aop-chart-card" aria-label="' + esc(title) + '">'
            + '<div class="aop-panel-head"><span class="aop-panel-title">' + esc(title) + '</span>'
            + '<span class="aop-panel-note" title="近 7 天会话与定时任务合计 '
            + esc(fmtCount(total)) + ' tokens">峰值 ' + esc(fmtTokens(peak)) + '</span></div>'
            + '<div class="aop-chart-plot">' + chartSvgMarkup(list, w, h) + '</div>'
            + '</section>';
    }

    function refreshChartPlotFromSize() {
        if (!root || !snapshot) return;
        const plot = root.querySelector('.aop-chart-plot');
        if (!plot) return;
        const list = chartSeriesList(snapshot.token_series);
        if (!hasChartData(list)) return;
        const w = chartSize.width >= 80 ? chartSize.width : 320;
        const h = chartSize.height >= 60 ? chartSize.height : 112;
        plot.innerHTML = chartSvgMarkup(list, w, h);
    }

    function cancelPendingChartResize() {
        if (chartResizeTimer) {
            clearTimeout(chartResizeTimer);
            chartResizeTimer = 0;
        }
        pendingChartSize = null;
    }

    function applyPendingChartSize() {
        chartResizeTimer = 0;
        const next = pendingChartSize;
        pendingChartSize = null;
        if (!next) return;
        chartSize = next;
        refreshChartPlotFromSize();
        // 尺寸变化后 lastHtml 仍是旧坐标的字符串：下一次 renderAll 会自然按新尺寸重建。
    }

    function onChartPlotResize() {
        const plot = observedChartPlot;
        if (!plot || !plot.isConnected) return;
        const rect = plot.getBoundingClientRect();
        const w = Math.round(rect.width);
        const h = Math.round(rect.height);
        if (w < 80 || h < 60) return;
        if (Math.abs(w - chartSize.width) <= 1 && Math.abs(h - chartSize.height) <= 1) return;
        pendingChartSize = { width: w, height: h };
        // 用短定时器做帧级合并：窗口拖拽缩放时 ResizeObserver 可能连续触发多次。
        if (!chartResizeTimer) chartResizeTimer = setTimeout(applyPendingChartSize, 16);
    }

    function onWindowResize() {
        if (!mounted) return;
        onChartPlotResize();
    }

    function syncChartObserver() {
        const plot = root ? root.querySelector('.aop-chart-plot') : null;
        if (observedChartPlot === plot) return;
        cancelPendingChartResize();
        if (chartResizeObserver) chartResizeObserver.disconnect();
        observedChartPlot = plot;
        if (!plot) return;
        if (!chartResizeObserver && typeof ResizeObserver === 'function') {
            chartResizeObserver = new ResizeObserver(onChartPlotResize);
        }
        if (chartResizeObserver) chartResizeObserver.observe(plot);
        // 首次同步测量；不等下一帧再纠正默认尺寸。
        onChartPlotResize();
    }

    function renderAssets(assets) {
        const a = assets || {};
        const rows = [
            { key: 'memory', label: '记忆', value: count(a.memory), tone: 'is-memory' },
            { key: 'skill', label: 'Skill', value: count(a.skill_enabled), tone: 'is-skill' },
            { key: 'mcp', label: 'MCP 工具', value: count(a.mcp_tools), tone: 'is-mcp' },
            { key: 'prompt', label: 'Prompt', value: count(a.prompt_templates), tone: 'is-prompt' },
        ];
        const max = Math.max.apply(null, rows.map((r) => r.value).concat([1]));
        const rowsHtml = rows.map((r) => {
            const pct = r.value > 0 ? Math.max(2, (r.value / max) * 100) : 0;
            return ''
                + '<div class="aop-asset-row" title="' + esc(r.label + '：' + fmtCount(r.value) + '（条形按四项资产的最大值等比展示）') + '">'
                + '<span class="aop-asset-label"><i class="aop-asset-swatch ' + r.tone + '" aria-hidden="true"></i>'
                + '<span>' + esc(r.label) + '</span></span>'
                + '<div class="aop-asset-bar" role="progressbar" aria-label="' + esc(r.label) + ' 相对最大值" aria-valuemin="0" aria-valuemax="'
                + max + '" aria-valuenow="' + r.value + '">'
                + (r.value > 0 ? '<span class="aop-asset-fill ' + r.tone + '" style="width:' + pct.toFixed(1) + '%"></span>' : '')
                + '</div>'
                + '<span class="aop-asset-value">' + esc(fmtCount(r.value)) + '</span>'
                + '</div>';
        }).join('');

        const notes = ['记忆近 30 天注入 ' + fmtCount(a.memory_injected_30d) + ' 次'];
        if (count(a.mcp_servers) > 0) notes.push('MCP 已连接 ' + fmtCount(a.mcp_servers) + ' 个 Server');

        return ''
            + '<section class="aop-panel-card aop-assets-card" aria-label="Agent 资产概览">'
            + '<div class="aop-panel-head"><span class="aop-panel-title">Agent 资产概览</span>'
            + '<span class="aop-panel-note">当前知识库</span></div>'
            + '<div class="aop-assets">' + rowsHtml + '</div>'
            + '<div class="aop-asset-note">' + esc(notes.join(' · ')) + '</div>'
            + '</section>';
    }

    function renderSessionRow(session) {
        const isAgent = session.type === 'rag';
        const label = isAgent ? 'Agent' : 'Chat';
        const parts = [label, fmtCount(session.user_message_count) + ' 轮对话'];
        if (count(session.token_usage) > 0) parts.push(fmtTokens(session.token_usage) + ' tokens');
        const title = session.title || '未命名会话';
        return ''
            + '<button type="button" class="aop-row" data-action="open-session" data-id="' + esc(session.id) + '" title="'
            + esc('恢复 ' + label + ' 会话：' + title) + '">'
            + '<span class="aop-row-ico ' + (isAgent ? 'is-agent' : 'is-chat') + '" aria-hidden="true">'
            + (isAgent ? ICONS.bot : ICONS.chat) + '</span>'
            + '<span class="aop-row-body"><span class="aop-row-title">' + esc(title) + '</span>'
            + '<span class="aop-row-meta">' + esc(parts.join(' · ')) + '</span></span>'
            + '<span class="aop-badge ' + (isAgent ? 'is-agent' : 'is-chat') + '">' + label + '</span>'
            + '<span class="aop-row-time">' + esc(timeText(session.updated_at_ms) || '—') + '</span>'
            + '</button>';
    }

    function renderRecentSessions(list) {
        const sessions = Array.isArray(list) ? list : [];
        const body = sessions.length
            ? '<div class="aop-list">' + sessions.map(renderSessionRow).join('') + '</div>'
            : '<div class="aop-empty aop-empty-list"><strong>暂无会话记录</strong>'
                + '<small>在 Agent 或 Chat 中开始对话后会显示在这里</small></div>';
        return ''
            + '<section class="aop-section" aria-label="最近会话">'
            + '<div class="aop-section-head"><div class="aop-section-title">' + ICONS.chat + '<span>最近会话</span></div>'
            + '<button type="button" class="aop-link" data-action="open-sessions" title="打开 Agent / Chat 会话列表">全部</button></div>'
            + body + '</section>';
    }

    function runMetaText(run) {
        const status = String(run.status || '');
        if (status === 'running') return '正在执行';
        if (status === 'queued') return '等待执行';
        const err = String(run.error_message || '').trim();
        if (status === 'failed' || status === 'interrupted' || status === 'cancelled' || status === 'missed') {
            if (err) return truncate(err, 72);
            if (status === 'failed') return '执行失败';
            if (status === 'interrupted') return '运行被中断';
            if (status === 'cancelled') return '运行已取消';
            return '未能按时执行';
        }
        const parts = [];
        if (run.duration_ms !== null && run.duration_ms !== undefined && num(run.duration_ms) >= 0) {
            parts.push('耗时 ' + fmtDuration(run.duration_ms));
        }
        const tools = count(run.tool_calls);
        if (tools > 0) parts.push('工具 ' + fmtCount(tools) + ' 次');
        const tokens = count(run.prompt_tokens) + count(run.completion_tokens);
        if (tokens > 0) parts.push(fmtTokens(tokens) + ' tokens');
        if (parts.length) return parts.join(' · ');
        return status === 'success' ? '执行成功' : '—';
    }

    function runTimeText(run) {
        const status = String(run.status || '');
        if (status === 'running') {
            const started = num(run.started_at_ms);
            return started > 0 ? '运行中 ' + fmtDuration(Math.max(0, Date.now() - started)) : '运行中';
        }
        if (status === 'queued') return '排队中';
        const t = num(run.finished_at_ms) || num(run.started_at_ms);
        return timeText(t) || '—';
    }

    function renderRunRow(run) {
        const status = String(run.status || '');
        const badge = RUN_STATUS[status] || { tone: 'is-muted', text: status || '未知' };
        const failed = status === 'failed' || status === 'interrupted';
        const ico = failed ? 'is-err' : (status === 'success' ? 'is-ok' : (status === 'running' || status === 'queued' ? 'is-warn' : 'is-muted'));
        const icoHtml = failed ? ICONS.x : (status === 'success' ? ICONS.check : ICONS.clock);
        return ''
            + '<button type="button" class="aop-row" data-action="open-run" data-id="' + esc(run.id) + '" title="'
            + esc('查看运行详情：' + (run.task_title || '未命名任务')) + '">'
            + '<span class="aop-row-ico ' + ico + '" aria-hidden="true">' + icoHtml + '</span>'
            + '<span class="aop-row-body"><span class="aop-row-title">' + esc(run.task_title || '未命名任务') + '</span>'
            + '<span class="aop-row-meta">' + esc(runMetaText(run)) + '</span></span>'
            + '<span class="aop-badge ' + badge.tone + '">' + esc(badge.text) + '</span>'
            + '<span class="aop-row-time">' + esc(runTimeText(run)) + '</span>'
            + '</button>';
    }

    function renderRecentRuns(runs) {
        const list = Array.isArray(runs) ? runs : [];
        const body = list.length
            ? '<div class="aop-list">' + list.map(renderRunRow).join('') + '</div>'
            : '<div class="aop-empty aop-empty-list"><strong>暂无运行记录</strong>'
                + '<small>定时任务执行后会在这里显示结果</small></div>';
        return ''
            + '<section class="aop-section" aria-label="最近定时任务">'
            + '<div class="aop-section-head"><div class="aop-section-title">' + ICONS.clock + '<span>最近定时任务</span></div>'
            + '<button type="button" class="aop-link" data-action="open-schedule" title="打开定时 Agent 任务页">管理</button></div>'
            + body + '</section>';
    }

    function buildHtml(d) {
        return ''
            + renderBanners(d)
            + renderHead(d)
            + renderStatus(d)
            + renderKpis(d)
            + '<div class="aop-chart-row">' + renderTokenChart(d.token_series) + renderAssets(d.assets) + '</div>'
            + renderRecentSessions(d.recent_sessions)
            + renderRecentRuns(d.recent_runs);
    }

    // ─── 骨架 / 状态 / 写入 ───

    function setRootHtml(html) {
        if (!root) return;
        if (html === lastHtml) return;
        lastHtml = html;
        root.innerHTML = html;
        syncChartObserver();
        root.classList.add('aop-render-flush');
        if (renderFlushTimer) clearTimeout(renderFlushTimer);
        renderFlushTimer = setTimeout(() => {
            renderFlushTimer = null;
            if (root) root.classList.remove('aop-render-flush');
        }, RENDER_FLUSH_MS);
    }

    function renderSkeleton() {
        if (!root) return;
        root.setAttribute('aria-busy', 'true');
        const kpis = new Array(4).fill('<div class="aop-skel aop-skel-kpi"></div>').join('');
        setRootHtml(''
            + '<div class="aop-head"><div class="aop-head-title"><span class="aop-skel" style="width:150px;height:18px;"></span></div>'
            + '<span class="aop-skel" style="width:84px;height:14px;"></span></div>'
            + '<div class="aop-status-strip"><span class="aop-skel" style="width:150px;height:22px;border-radius:999px;"></span>'
            + '<span class="aop-skel" style="width:112px;height:22px;border-radius:999px;"></span>'
            + '<span class="aop-skel" style="width:74px;height:22px;border-radius:999px;"></span></div>'
            + '<div class="aop-kpi-grid">' + kpis + '</div>'
            + '<div class="aop-chart-row"><div class="aop-skel aop-skel-card"></div><div class="aop-skel aop-skel-card"></div></div>'
            + '<div class="aop-skel" style="height:14px;width:104px;margin-bottom:8px;"></div>'
            + '<div class="aop-skel aop-skel-row"></div>'
            + '<div class="aop-skel aop-skel-row" style="margin-top:6px;"></div>');
    }

    function renderStateBlock(title, hint, opts) {
        if (!root) return;
        const options = opts || {};
        root.setAttribute('aria-busy', 'false');
        setRootHtml(''
            + '<div class="aop-state-block' + (options.error ? ' is-error' : '') + '">'
            + '<strong>' + esc(title) + '</strong>'
            + (hint ? '<small>' + esc(hint) + '</small>' : '')
            + (options.retry ? '<button type="button" class="aop-retry-btn" data-action="reload">重试</button>' : '')
            + '</div>');
    }

    function renderUnavailable() {
        renderStateBlock('Agent 总览仅在桌面应用可用', '请在 Tauri 桌面端打开本页面查看数据');
    }
    function renderNoRoot() {
        renderStateBlock('尚未打开知识库', '请先在左侧选择一个文档库，再查看 Agent 总览');
    }
    function renderLoadError(message) {
        renderStateBlock('Agent 总览加载失败', message || '未知错误', { error: true, retry: true });
    }

    function renderAll() {
        if (!root || !snapshot) return;
        root.setAttribute('aria-busy', 'false');
        setRootHtml(buildHtml(snapshot));
    }

    // ─── 数据归一化 ───

    function normalizeSnapshot(raw, rootPath) {
        const data = raw && typeof raw === 'object' ? raw : {};
        const model = data.model && typeof data.model === 'object' ? data.model : {};
        const kpi = data.kpi && typeof data.kpi === 'object' ? data.kpi : {};
        const assets = data.assets && typeof data.assets === 'object' ? data.assets : {};

        const tokenSeries = (Array.isArray(data.token_series) ? data.token_series : [])
            .filter((p) => p && typeof p === 'object' && p.date)
            .map((p) => ({ date: String(p.date), tokens: count(p.tokens) }));

        const recentSessions = (Array.isArray(data.recent_sessions) ? data.recent_sessions : [])
            .filter((s) => s && typeof s === 'object' && s.id)
            .map((s) => ({
                type: s.type === 'rag' ? 'rag' : 'regular',
                id: String(s.id),
                title: s.title ? String(s.title) : '',
                updated_at_ms: num(s.updated_at_ms),
                user_message_count: count(s.user_message_count),
                token_usage: count(s.token_usage),
            }));

        const recentRuns = (Array.isArray(data.recent_runs) ? data.recent_runs : [])
            .filter((r) => r && typeof r === 'object' && r.id)
            .map((r) => ({
                id: String(r.id),
                task_title: r.task_title ? String(r.task_title) : '',
                status: r.status ? String(r.status) : '',
                started_at_ms: r.started_at_ms === null || r.started_at_ms === undefined ? null : num(r.started_at_ms),
                finished_at_ms: r.finished_at_ms === null || r.finished_at_ms === undefined ? null : num(r.finished_at_ms),
                duration_ms: r.duration_ms === null || r.duration_ms === undefined ? null : num(r.duration_ms),
                tool_calls: count(r.tool_calls),
                prompt_tokens: count(r.prompt_tokens),
                completion_tokens: count(r.completion_tokens),
                error_message: r.error_message ? String(r.error_message) : null,
            }))
            .slice(0, 1); // “最近定时任务”只展示最新一条

        const activeTasks = (Array.isArray(data.active_tasks) ? data.active_tasks : [])
            .filter((t) => t && typeof t === 'object')
            .map((t) => ({
                request_id: t.request_id ? String(t.request_id) : '',
                mode: t.mode ? String(t.mode) : 'chat',
                status_message: t.status_message ? String(t.status_message) : '',
                created_at_ms: count(t.created_at_ms),
            }));

        return {
            dir_path: data.dir_path ? String(data.dir_path) : String(rootPath || ''),
            generated_at: num(data.generated_at),
            model: {
                configured: !!model.configured,
                endpoint: model.endpoint ? String(model.endpoint) : '',
                model: model.model ? String(model.model) : '',
            },
            kpi: {
                session_count: count(kpi.session_count),
                session_added_this_month: count(kpi.session_added_this_month),
                message_count: count(kpi.message_count),
                user_message_count: count(kpi.user_message_count),
                token_total: count(kpi.token_total),
                scheduled_task_count: count(kpi.scheduled_task_count),
                scheduled_enabled_count: count(kpi.scheduled_enabled_count),
                scheduled_paused_count: count(kpi.scheduled_paused_count),
            },
            token_series: tokenSeries,
            assets: {
                memory: count(assets.memory),
                memory_injected_30d: count(assets.memory_injected_30d),
                skill_enabled: count(assets.skill_enabled),
                mcp_servers: count(assets.mcp_servers),
                mcp_tools: count(assets.mcp_tools),
                prompt_templates: count(assets.prompt_templates),
            },
            recent_sessions: recentSessions,
            recent_runs: recentRuns,
            active_tasks: activeTasks,
            warnings: (Array.isArray(data.warnings) ? data.warnings : []).map((w) => String(w)),
        };
    }

    // ─── 轮询 / 刷新调度 ───

    function isDashboardVisible() {
        if (!mounted) return false;
        if (document.visibilityState && document.visibilityState !== 'visible') return false;
        const container = document.getElementById('dashboard-container');
        if (!container) return false;
        return container.style.display !== 'none';
    }

    function needsPolling() {
        if (!snapshot) return false;
        if (snapshot.active_tasks.length > 0) return true;
        return snapshot.recent_runs.some((r) => r.status === 'running' || r.status === 'queued');
    }

    function stopPolling() {
        if (pollTimer) {
            clearInterval(pollTimer);
            pollTimer = null;
        }
    }

    function updatePolling() {
        if (!mounted || !needsPolling() || !isDashboardVisible() || document.visibilityState === 'hidden') {
            stopPolling();
            return;
        }
        if (pollTimer) return;
        pollTimer = setInterval(() => {
            if (!mounted || !isDashboardVisible() || !needsPolling()) {
                stopPolling();
                return;
            }
            requestLoad(false);
        }, POLL_INTERVAL_MS);
    }

    function clearScheduledRefresh() {
        if (scheduledRefresh) {
            clearTimeout(scheduledRefresh);
            scheduledRefresh = null;
        }
    }

    function scheduleRefresh(delay) {
        if (!mounted || !currentDir || !isDashboardVisible()) return;
        if (scheduledRefresh) return;
        scheduledRefresh = setTimeout(() => {
            scheduledRefresh = null;
            if (mounted && currentDir && isDashboardVisible()) requestLoad(false);
        }, typeof delay === 'number' ? delay : REFRESH_DEBOUNCE_MS);
    }

    function onWindowFocus() {
        if (!isDashboardVisible()) return;
        scheduleRefresh(300);
    }
    function onVisibilityChange() {
        if (document.visibilityState !== 'visible') {
            stopPolling();
            clearScheduledRefresh();
            return;
        }
        if (isDashboardVisible()) scheduleRefresh(300);
    }

    function ensureListeners() {
        if (!hasTauriEvents() || listenersBound) return;
        listenersBound = true;
        const gen = ++listenerGen;
        // done / error 事件与前端落库存在先后竞态，延迟一点刷新以读到已保存的消息。
        const entries = [
            ['agent_schedule:changed', 180],
            ['agent_schedule:run_finished', 180],
            ['rag:done', 600],
            ['rag:error', 600],
            ['llm:done', 600],
            ['llm:error', 600],
            ['skill:changed', 200],
            ['prompt:changed', 200],
        ];
        (async () => {
            for (const entry of entries) {
                try {
                    const un = await window.__TAURI__.event.listen(entry[0], () => {
                        if (mounted && isDashboardVisible()) scheduleRefresh(entry[1]);
                    });
                    if (gen !== listenerGen || !mounted) {
                        try { if (typeof un === 'function') un(); } catch (e) { /* 忽略 */ }
                    } else {
                        unlisteners.push(un);
                    }
                } catch (e) {
                    console.warn('[AgentOverviewPanel] 事件监听注册失败:', entry[0], e);
                }
            }
            // 全部注册失败时允许下次 render() 重试，避免一次瞬时故障后永远收不到刷新事件。
            if (gen === listenerGen && mounted && unlisteners.length === 0) listenersBound = false;
        })();
    }

    async function requestLoad() {
        if (!mounted || !currentDir) return;
        const invoke = getInvoke();
        if (!invoke) {
            renderUnavailable();
            return;
        }
        const dirAtStart = currentDir;
        const seq = ++flightSeq;
        if (!snapshot) {
            loadError = '';
            renderSkeleton();
        }
        try {
            const data = await invoke('dashboard_agent_overview', { dirPath: dirAtStart });
            if (!mounted || seq !== flightSeq || currentDir !== dirAtStart) return;
            snapshot = normalizeSnapshot(data, dirAtStart);
            loadError = '';
            renderAll();
            // 兜底：若最小化/切后台期间窗口尺寸变化过而观察器未回调，这里再同步一次。
            onChartPlotResize();
            updatePolling();
        } catch (e) {
            if (!mounted || seq !== flightSeq || currentDir !== dirAtStart) return;
            loadError = errorMessage(e);
            stopPolling();
            if (snapshot) renderAll();
            else renderLoadError(loadError);
        }
    }

    // ─── 点击动作（入口 → 对应页面/会话/详情/设置，出口可返回） ───

    async function openAiChat(mode) {
        const toggle = window.toggleFile || (typeof toggleFile === 'function' ? toggleFile : null);
        if (typeof toggle !== 'function') {
            notify('无法打开 Agent 页：入口缺失', 'error');
            return;
        }
        const ok = await toggle('aiChat');
        if (ok === false) {
            notify('无法打开 Agent 页', 'error');
            return;
        }
        if (!mode) return;
        const setMode = window.setChatMode || (typeof setChatMode === 'function' ? setChatMode : null);
        if (typeof setMode === 'function') await setMode(mode);
    }

    async function openSettings() {
        const fn = window.openSetting || (typeof openSetting === 'function' ? openSetting : null);
        if (typeof fn !== 'function') {
            notify('无法打开设置：入口缺失', 'error');
            return;
        }
        fn();
    }

    async function openSessions() {
        await openAiChat(null);
        // “全部 →”应直接看到历史列表：默认折叠时展开对话历史面板。
        try {
            const panel = document.getElementById('chat-history-panel');
            const toggle = window.toggleChatHistory || (typeof toggleChatHistory === 'function' ? toggleChatHistory : null);
            if (panel && panel.classList.contains('collapsed') && typeof toggle === 'function') toggle();
        } catch (e) { /* 历史面板展开失败不影响已打开的 Agent 页 */ }
    }

    async function openSession(id) {
        if (!id) return;
        const host = window.__mdgoHost;
        if (!host || typeof host.openChatSession !== 'function') {
            notify('无法恢复会话：宿主入口缺失', 'error');
            return;
        }
        const ok = await host.openChatSession(id);
        if (ok === false) notify('恢复会话失败：会话可能已不存在', 'warning');
    }

    async function openSchedule() {
        const fn = window.openAgentScheduleView || (typeof openAgentScheduleView === 'function' ? openAgentScheduleView : null);
        if (typeof fn !== 'function') {
            notify('无法打开定时任务页：入口缺失', 'error');
            return;
        }
        await fn('dashboard');
    }

    async function openRunDetail(id) {
        if (!id) return;
        const fn = window.openAgentScheduleRunDetail || (typeof openAgentScheduleRunDetail === 'function' ? openAgentScheduleRunDetail : null);
        if (typeof fn !== 'function') {
            notify('无法打开运行详情：入口缺失', 'error');
            return;
        }
        await fn(id);
    }

    async function handleAction(action, id) {
        switch (action) {
            case 'reload': return requestLoad();
            case 'open-agent': return openAiChat('rag');
            case 'open-chat': return openAiChat('normal');
            case 'open-sessions': return openSessions();
            case 'open-settings': return openSettings();
            case 'open-session': return openSession(id);
            case 'open-schedule': return openSchedule();
            case 'open-run': return openRunDetail(id);
            default: return;
        }
    }

    function onRootClick(event) {
        const target = event && event.target;
        if (!target || typeof target.closest !== 'function') return;
        const el = target.closest('[data-action]');
        if (!el || !root || !root.contains(el)) return;
        const action = el.getAttribute('data-action') || '';
        const id = el.getAttribute('data-id') || '';
        try {
            const result = handleAction(action, id);
            if (result && typeof result.catch === 'function') {
                result.catch((e) => {
                    console.warn('[AgentOverviewPanel] 操作失败:', e);
                    notify('操作失败：' + errorMessage(e), 'error');
                });
            }
        } catch (e) {
            console.warn('[AgentOverviewPanel] 操作失败:', e);
            notify('操作失败：' + errorMessage(e), 'error');
        }
    }

    // ─── 生命周期 ───

    function mount(el) {
        if (mounted && root === el) return;
        root = el;
        root.classList.add('aop-panel');
        root.addEventListener('click', onRootClick);
        if (!hostListenersBound) {
            window.addEventListener('focus', onWindowFocus);
            window.addEventListener('resize', onWindowResize);
            document.addEventListener('visibilitychange', onVisibilityChange);
            hostListenersBound = true;
        }
        mounted = true;
    }

    function resetForRoot() {
        flightSeq++;
        snapshot = null;
        loadError = '';
        lastHtml = '';
        cancelPendingChartResize();
        stopPolling();
        clearScheduledRefresh();
    }

    function prepare() {
        const el = document.getElementById(EL_ID);
        if (!el) return;
        if (!mounted || root !== el) mount(el);
        const dirNow = currentRootSafe();
        if (rootChanged(dirNow)) {
            currentDir = dirNow;
            resetForRoot();
        }
        if (!hasBackend()) {
            renderUnavailable();
            return;
        }
        if (!currentDir) {
            renderNoRoot();
            return;
        }
        if (!snapshot) {
            if (loadError) renderLoadError(loadError);
            else renderSkeleton();
        }
    }

    function render(opts) {
        const el = document.getElementById(EL_ID);
        if (!el) return;
        if (!mounted || root !== el) mount(el);
        const dirNow = currentRootSafe();
        if (rootChanged(dirNow)) {
            currentDir = dirNow;
            resetForRoot();
        }
        if (!hasBackend()) {
            renderUnavailable();
            return;
        }
        if (!currentDir) {
            renderNoRoot();
            return;
        }
        ensureListeners();
        if (!snapshot) {
            if (loadError) renderLoadError(loadError);
            else renderSkeleton();
        }
        requestLoad();
    }

    function refresh() {
        if (!mounted || !root || !document.body.contains(root)) {
            render();
            return;
        }
        return requestLoad();
    }

    function destroy() {
        mounted = false;
        flightSeq++;
        listenerGen++;
        stopPolling();
        clearScheduledRefresh();
        cancelPendingChartResize();
        if (chartResizeObserver) chartResizeObserver.disconnect();
        observedChartPlot = null;
        if (renderFlushTimer) {
            clearTimeout(renderFlushTimer);
            renderFlushTimer = null;
        }
        for (const un of unlisteners) {
            try { if (typeof un === 'function') un(); } catch (e) { /* 忽略 */ }
        }
        unlisteners = [];
        listenersBound = false;
        if (hostListenersBound) {
            window.removeEventListener('focus', onWindowFocus);
            window.removeEventListener('resize', onWindowResize);
            document.removeEventListener('visibilitychange', onVisibilityChange);
            hostListenersBound = false;
        }
        if (root) {
            try { root.removeEventListener('click', onRootClick); } catch (e) { /* 忽略 */ }
            try {
                root.innerHTML = '';
                root.classList.remove('aop-panel', 'aop-render-flush');
                root.removeAttribute('aria-busy');
            } catch (e) { /* 忽略 */ }
        }
        root = null;
        currentDir = '';
        snapshot = null;
        loadError = '';
        lastHtml = '';
    }

    window.AgentOverviewPanel = {
        version: VERSION,
        prepare,
        render,
        refresh,
        destroy,
        isMounted: () => mounted,
    };
})();
