(function () {
    'use strict';

    const STATE_ORDER = ['success', 'failed', 'interrupted', 'missed', 'cancelled'];

    const STATES = {
        success: { label: '已完成', canRetry: false },
        failed: { label: '执行失败', canRetry: true },
        interrupted: { label: '已中断', canRetry: true },
        missed: { label: '已错过', canRetry: false },
        cancelled: { label: '已取消', canRetry: false }
    };

    const RUNS = {
        success: {
            title: '日程汇总',
            summary: '## 2026-12-24 今日日程 | # | 日程 | 时间 | 时长 | |---|---|---|---| | 1 | [[每日早9点提醒]] | 09:00 ~ 09:30 | 30 分钟 | | 2 | [[每日下午5点提醒]] | 17:00 ~ 17:30 | 30 分钟 | 当天日程总时长 1 小时；工作窗口 9:00-18:00 内空闲段：09:30~17:00（7 小时 30 分）、17:30~18:00（30 分钟）。',
            time: '12/24 20:59',
            meta: ['耗时 10.1 秒', '工具 1 次', 'Token 29,212']
        },
        failed: {
            title: '知识库日报',
            summary: 'LLM 请求超时（60 秒），任务未生成结果。请检查模型端点或稍后重试。',
            time: '12/24 20:43',
            meta: ['耗时 1 分 00.0 秒', '工具 0 次', 'Token 0']
        },
        interrupted: {
            title: '每周资料归档',
            summary: '应用退出导致任务中断，已完成 2 / 5 个文件。',
            time: '12/24 19:18',
            meta: ['耗时 24.6 秒', '工具 3 次', 'Token 4,812']
        },
        missed: {
            title: '每日 AI 用量汇总',
            summary: '超过 24 小时未运行，本次不自动补跑。',
            time: '12/24 09:00',
            meta: ['耗时 —', '工具 0 次', 'Token 0']
        },
        cancelled: {
            title: '月度索引复查',
            summary: '任务配置已修改，未开始的运行已取消。',
            time: '12/24 18:06',
            meta: ['耗时 —', '工具 0 次', 'Token 0']
        }
    };

    const ICONS = {
        success: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5.2 12.6l4.3 4.3L18.9 7.2"></path></svg>',
        failed: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.6v5.5"></path><circle cx="12" cy="16.4" r=".9" fill="currentColor" stroke="none"></circle></svg>',
        interrupted: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M9.6 9v6M14.4 9v6"></path></svg>',
        missed: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.5V12l3 2"></path></svg>',
        cancelled: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M8 12h8"></path></svg>',
        close: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M7 7l10 10M17 7L7 17"></path></svg>',
        arrow: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 6l6 6-6 6"></path></svg>',
        retry: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4.8 10.2A7.6 7.6 0 1 1 6.4 17"></path><path d="M4.8 5.5v4.7h4.7"></path></svg>'
    };

    function esc(value) {
        return String(value == null ? '' : value)
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;')
            .replace(/"/g, '&quot;')
            .replace(/'/g, '&#39;');
    }

    function renderNotice(key) {
        const run = RUNS[key];
        const state = STATES[key];
        const action = state.canRetry
            ? `<button type="button" class="notice__retry" data-demo-action="重试">${ICONS.retry}重试</button>`
            : '<span class="notice__delivery"><i></i>已推送</span>';
        return `
          <article class="notice" data-state="${key}" aria-label="${esc(run.title)}，${state.label}">
            <div class="notice__body">
              <header class="notice__head">
                <span class="notice__status-icon">${ICONS[key]}</span>
                <div class="notice__identity">
                  <h3 class="notice__title">${esc(run.title)}</h3>
                  <div class="notice__status-line">
                    <span class="notice__state">${state.label}</span>
                    <i>·</i>
                    <span class="notice__time">${esc(run.time)}</span>
                  </div>
                </div>
                <button type="button" class="notice__close" data-demo-action="关闭通知" aria-label="关闭通知">${ICONS.close}</button>
              </header>
              <p class="notice__summary">${esc(run.summary)}</p>
              <div class="notice__meta">${run.meta.map((item) => `<span>${esc(item)}</span>`).join('')}</div>
              <footer class="notice__footer">
                <button type="button" class="notice__link" data-demo-action="查看记录">查看记录${ICONS.arrow}</button>
                ${action}
              </footer>
            </div>
          </article>`;
    }

    function showToast(text) {
        const toast = document.getElementById('demoToast');
        if (!toast) return;
        toast.textContent = text;
        toast.classList.add('is-visible');
        clearTimeout(showToast.timer);
        showToast.timer = setTimeout(() => toast.classList.remove('is-visible'), 1600);
    }

    function init() {
        const tabs = document.getElementById('stateTabs');
        const hero = document.getElementById('heroCard');
        const grid = document.getElementById('statesGrid');
        if (!tabs || !hero) return;

        tabs.innerHTML = STATE_ORDER.map((key) =>
            `<button type="button" class="state-tab" data-state-tab="${key}" data-state-dot="${key}" aria-pressed="false"><i></i>${STATES[key].label}</button>`
        ).join('');

        const setActive = (key) => {
            if (!RUNS[key]) return;
            hero.innerHTML = renderNotice(key);
            tabs.querySelectorAll('[data-state-tab]').forEach((button) => {
                const active = button.dataset.stateTab === key;
                button.classList.toggle('is-active', active);
                button.setAttribute('aria-pressed', String(active));
            });
            try {
                const url = new URL(window.location.href);
                url.searchParams.set('state', key);
                window.history.replaceState(null, '', url);
            } catch (_) { /* file:// with blocked history should still work */ }
        };

        tabs.addEventListener('click', (event) => {
            const button = event.target.closest('[data-state-tab]');
            if (button) setActive(button.dataset.stateTab);
        });

        if (grid) {
            grid.innerHTML = STATE_ORDER.map((key) => renderNotice(key)).join('');
        }

        const params = new URLSearchParams(window.location.search);
        setActive(RUNS[params.get('state')] ? params.get('state') : 'success');

        document.addEventListener('click', (event) => {
            const action = event.target.closest('[data-demo-action]');
            if (!action) return;
            showToast(`设计稿演示：「${action.dataset.demoAction}」在正式界面中的入口保持原样`);
        });
    }

    init();
})();
