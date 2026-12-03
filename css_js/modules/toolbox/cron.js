/**
 * 工具箱 · Cron 表达式构造器（从 main.html 拆出）
 */
(function () {
    'use strict';

        async function openCron() {
            await switchToView(cronViewContainer);
            cron_render();
        }

        const CRON_MON_LABELS = ['1月', '2月', '3月', '4月', '5月', '6月', '7月', '8月', '9月', '10月', '11月', '12月'];
        const CRON_STD_DOW_LABELS = ['日', '一', '二', '三', '四', '五', '六']; // 0-6
        const CRON_QTZ_DOW_LABELS = ['日', '一', '二', '三', '四', '五', '六']; // 1-7
        const CRON_DAY_NAMES = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
        const CRON_QUICK_STD = {
            0: [{ l: '5的倍数', v: [0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55] }, {
                l: '10',
                v: [0, 10, 20, 30, 40, 50]
            }, { l: '15', v: [0, 15, 30, 45] }, { l: '偶数', v: cron_ev(0, 59, 2) }, { l: '奇数', v: cron_ev(1, 59, 2) }],
            1: [{ l: '工作时间', v: [9, 10, 11, 12, 13, 14, 15, 16, 17] }, { l: '偶数', v: cron_ev(0, 23, 2) }],
            2: [{ l: '上旬', v: cron_ev(1, 10) }, { l: '中旬', v: cron_ev(11, 20) }, { l: '下旬', v: cron_ev(21, 31) }],
            3: [{ l: '上半年', v: cron_ev(1, 6) }, { l: '下半年', v: cron_ev(7, 12) }, { l: '季首', v: [1, 4, 7, 10] }],
            4: [{ l: '工作日', v: [1, 2, 3, 4, 5] }, { l: '周末', v: [0, 6] }],
        };
        const CRON_QUICK_QTZ = {
            0: [{ l: '5', v: [0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55] }, { l: '15', v: [0, 15, 30, 45] }, {
                l: '30',
                v: [0, 30]
            }],
            1: [{ l: '5', v: [0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55] }, { l: '10', v: [0, 10, 20, 30, 40, 50] }, {
                l: '偶数',
                v: cron_ev(0, 59, 2)
            }],
            2: [{ l: '工作时间', v: [9, 10, 11, 12, 13, 14, 15, 16, 17] }],
            3: [{ l: '上旬', v: cron_ev(1, 10) }, { l: '中旬', v: cron_ev(11, 20) }, { l: '下旬', v: cron_ev(21, 31) }],
            4: [{ l: '上半年', v: cron_ev(1, 6) }, { l: '下半年', v: cron_ev(7, 12) }, { l: '季首', v: [1, 4, 7, 10] }],
            5: [{ l: '工作日', v: [2, 3, 4, 5, 6] }, { l: '周末', v: [1, 7] }],
        };

        function cron_ev(a, b, s) {
            s = s || 1;
            const r = [];
            for (let i = a; i <= b; i += s) r.push(i);
            return r
        }

        const CRON_PRESETS_STD = [
            { l: '每分钟', c: '* * * * *' }, { l: '每5分钟', c: '*/5 * * * *' }, { l: '每15分钟', c: '*/15 * * * *' },
            { l: '每小时', c: '0 * * * *' }, { l: '每天 09:00', c: '0 9 * * *' }, { l: '工作日 09:00', c: '0 9 * * 1-5' },
            { l: '每周一 09:00', c: '0 9 * * 1' }, { l: '每月1号', c: '0 0 1 * *' }, { l: '每季度', c: '0 0 1 1,4,7,10 *' },
            { l: '每小时(9-17)', c: '0 9-17 * * *' }, { l: '周五 17:00', c: '0 17 * * 5' }, { l: '每天 8和18点', c: '0 8,18 * * *' },
        ];
        const CRON_PRESETS_QTZ = [
            { l: '每秒', c: '* * * * * ?' }, { l: '每5秒', c: '*/5 * * * * ?' }, { l: '每30秒', c: '*/30 * * * * ?' },
            { l: '每分钟', c: '0 * * * * ?' }, { l: '每5分钟', c: '0 */5 * * * ?' }, { l: '每15分钟', c: '0 */15 * * * ?' },
            { l: '每小时', c: '0 0 * * * ?' }, { l: '每天 09:00', c: '0 0 9 * * ?' }, { l: '工作日 09:00', c: '0 0 9 ? * 2-6' },
            { l: '每周一 09:00', c: '0 0 9 ? * 2' }, { l: '每月1号', c: '0 0 0 1 * ?' }, { l: '每季度', c: '0 0 0 1 1,4,7,10 ?' },
            { l: '月底', c: '0 0 0 L * ?' }, { l: '周五 17:00', c: '0 0 17 ? * 6' }, { l: '每年1月1日', c: '0 0 0 1 1 ? *' },
            { l: '工作日每半小时', c: '0 */30 9-17 ? * 2-6' },
        ];
        let cron_qtz = false, cron_yearOn = false, cron_tab = 0;
        let cron_fs = {
            min: { mode: 'every' },
            hour: { mode: 'every' },
            dom: { mode: 'every' },
            mon: { mode: 'every' },
            dow: { mode: 'every' }
        };

        function cron_getDefs() {
            if (!cron_qtz) return [
                { name: '分钟', key: 'min', min: 0, max: 59, cols: 10, chipW: 40 },
                { name: '小时', key: 'hour', min: 0, max: 23, cols: 8, chipW: 40 },
                { name: '日', key: 'dom', min: 1, max: 31, cols: 7, chipW: 40 },
                { name: '月', key: 'mon', min: 1, max: 12, cols: 6, chipW: 40, labels: CRON_MON_LABELS },
                { name: '星期', key: 'dow', min: 0, max: 6, cols: 7, chipW: 40, labels: CRON_STD_DOW_LABELS },
            ];
            const d = [
                { name: '秒', key: 'sec', min: 0, max: 59, cols: 10, chipW: 40 },
                { name: '分钟', key: 'min', min: 0, max: 59, cols: 10, chipW: 40 },
                { name: '小时', key: 'hour', min: 0, max: 23, cols: 8, chipW: 40 },
                { name: '日', key: 'dom', min: 1, max: 31, cols: 7, chipW: 40, allowQ: true },
                { name: '月', key: 'mon', min: 1, max: 12, cols: 6, chipW: 40, labels: CRON_MON_LABELS },
                { name: '星期', key: 'dow', min: 1, max: 7, cols: 7, chipW: 40, labels: CRON_QTZ_DOW_LABELS, allowQ: true },
            ];
            if (cron_yearOn) d.push({ name: '年', key: 'year', min: 1970, max: 2099, cols: 1, isYear: true });
            return d;
        }

        function cron_getDef(idx) {
            return cron_getDefs()[idx]
        }

        function cron_getModes(key) {
            if (!cron_qtz) {
                const m = {
                    min: ['every', 'everyN', 'specific', 'range'], hour: ['every', 'everyN', 'specific', 'range'],
                    dom: ['every', 'everyN', 'specific', 'range'], mon: ['every', 'everyN', 'specific', 'range'],
                    dow: ['every', 'specific', 'range']
                };
                return m[key] || ['every'];
            }
            const m = {
                sec: ['every', 'everyN', 'specific', 'range'],
                min: ['every', 'everyN', 'specific', 'range'],
                hour: ['every', 'everyN', 'specific', 'range'],
                dom: ['every', 'everyN', 'specific', 'range', 'question', 'last'],
                mon: ['every', 'everyN', 'specific', 'range'],
                dow: ['every', 'specific', 'range', 'question'],
                year: ['every', 'specific', 'range'],
            };
            return m[key] || ['every'];
        }

        const CRON_MODE_LABELS = {
            every: '每×',
            everyN: '间隔',
            specific: '指定',
            range: '范围',
            question: '? 不指定',
            last: 'L 月末'
        };

        function cron_modeLabel(m, def) {
            if (m === 'every') return '每' + def.name;
            return CRON_MODE_LABELS[m] || m;
        }

        function cron_genField(idx) {
            const def = cron_getDef(idx);
            const s = cron_fs[def.key] || { mode: 'every' };
            switch (s.mode) {
                case 'every':
                    return '*';
                case 'question':
                    return '?';
                case 'last':
                    return 'L';
                case 'everyN':
                    return '*/' + (s.value || 1);
                case 'specific': {
                    const v = (s.values || []).slice().sort((a, b) => a - b);
                    return v.length ? v.join(',') : '*'
                }
                case 'range':
                    return (s.start != null ? s.start : def.min) + '-' + (s.end != null ? s.end : def.max);
                default:
                    return '*';
            }
        }

        function cron_genExpr() {
            return cron_getDefs().map((_, i) => cron_genField(i)).join(' ')
        }

        function cron_detectFmt(e) {
            const n = e.trim().split(/\s+/).length;
            if (n === 5) return { q: false, y: false };
            if (n === 6) return { q: true, y: false };
            if (n === 7) return { q: true, y: true };
            return null;
        }

        function cron_parseField(s, min, max) {
            if (s === '*') return { mode: 'every' };
            if (s === '?') return { mode: 'question' };
            if (s === 'L') return { mode: 'last' };
            const sm = s.match(/^\*\/(\d+)$/);
            if (sm) return { mode: 'everyN', value: parseInt(sm[1]) };
            const rm = s.match(/^(\d+)-(\d+)$/);
            if (rm) return { mode: 'range', start: parseInt(rm[1]), end: parseInt(rm[2]) };
            if (/^[\d,]+$/.test(s)) {
                const v = s.split(',').map(Number).filter(n => n >= min && n <= max);
                return { mode: 'specific', values: v }
            }
            return { mode: 'specific', values: [], raw: s };
        }

        function cron_parseExpr(e) {
            const parts = e.trim().split(/\s+/);
            const fmt = cron_detectFmt(e);
            if (!fmt) return null;
            const defs = fmt.q ? [
                { key: 'sec', min: 0, max: 59 }, { key: 'min', min: 0, max: 59 }, { key: 'hour', min: 0, max: 23 },
                { key: 'dom', min: 1, max: 31 }, { key: 'mon', min: 1, max: 12 }, { key: 'dow', min: 1, max: 7 },
            ] : [
                { key: 'min', min: 0, max: 59 }, { key: 'hour', min: 0, max: 23 }, { key: 'dom', min: 1, max: 31 },
                { key: 'mon', min: 1, max: 12 }, { key: 'dow', min: 0, max: 6 },
            ];
            if (fmt.y) defs.push({ key: 'year', min: 1970, max: 2099 });
            const r = {};
            parts.forEach((p, i) => {
                if (defs[i]) r[defs[i].key] = cron_parseField(p, defs[i].min, defs[i].max)
            });
            return { states: r, fmt };
        }

        function cron_parseCSet(s, min, max) {
            const v = new Set();
            if (s === '*' || s === '?') {
                for (let i = min; i <= max; i++) v.add(i);
                return { set: v, hasL: false }
            }
            if (s === 'L') return { set: new Set(), hasL: true };
            for (const p of s.split(',')) {
                const sm = p.match(/^(.+)\/(\d+)$/);
                if (sm) {
                    const step = parseInt(sm[2]);
                    let lo = min, hi = max;
                    if (sm[1] !== '*') {
                        const [a, b] = sm[1].split('-').map(Number);
                        lo = a;
                        hi = b
                    }
                    for (let i = lo; i <= hi; i += step) v.add(i);
                } else if (p.includes('-')) {
                    const [a, b] = p.split('-').map(Number);
                    for (let i = a; i <= b; i++) v.add(i)
                } else {
                    const n = parseInt(p);
                    if (!isNaN(n)) v.add(n)
                }
            }
            return { set: v, hasL: false };
        }

        function cron_getNextRuns(expr, count) {
            count = count || 10;
            const parts = expr.trim().split(/\s+/);
            let sS, sM, sH, sD, sMo, sDW, sY;
            let qtzF = parts.length >= 6;
            if (parts.length === 5) [sM, sH, sD, sMo, sDW] = parts, sS = '0';
            else if (parts.length === 6) [sS, sM, sH, sD, sMo, sDW] = parts;
            else if (parts.length === 7) [sS, sM, sH, sD, sMo, sDW, sY] = parts;
            else return [];
            const sec = cron_parseCSet(sS, 0, 59), min = cron_parseCSet(sM, 0, 59), hr = cron_parseCSet(sH, 0, 23);
            const dom = cron_parseCSet(sD, 1, 31), mon = cron_parseCSet(sMo, 1, 12);
            const isQtzDow = parts.length >= 6;
            const dMin = isQtzDow ? 1 : 0, dMax = isQtzDow ? 7 : 6;
            const dow = cron_parseCSet(sDW, dMin, dMax);
            const yr = sY ? cron_parseCSet(sY, 1970, 2099) : null;
            const now = new Date();
            const ck = new Date(now);
            if (qtzF) {
                ck.setSeconds(ck.getSeconds() + 1, 0)
            } else {
                ck.setSeconds(0, 0);
                ck.setMinutes(ck.getMinutes() + 1)
            }
            const r = [];
            let limit = qtzF ? 604800 : 525600;
            while (r.length < count && (limit--) > 0) {
                const ds = ck.getDay();
                const dsV = isQtzDow ? (ds === 0 ? 7 : ds) : ds;
                const lastD = new Date(ck.getFullYear(), ck.getMonth() + 1, 0).getDate();
                const domMatch = dom.set.has(ck.getDate()) || (dom.hasL && ck.getDate() === lastD);
                if (sec.set.has(ck.getSeconds()) && min.set.has(ck.getMinutes()) && hr.set.has(ck.getHours()) && domMatch && mon.set.has(ck.getMonth() + 1) && dow.set.has(dsV) && (!yr || yr.set.has(ck.getFullYear()))) {
                    r.push(new Date(ck));
                }
                if (qtzF) ck.setSeconds(ck.getSeconds() + 1); else ck.setMinutes(ck.getMinutes() + 1);
            }
            return r;
        }

        function cron_getDesc(expr) {
            try {
                if (window.cronstrue && window.cronstrue.toString) {
                    const parts = expr.trim().split(/\s+/);
                    // 标准 Linux cron（5位）：周日=0，Quartz（6-7位）：周日=1
                    const isQuartz = parts.length >= 6;
                    const r = cronstrue.toString(expr, {
                        locale: 'zh_CN',
                        use24HourTimeFormat: true,
                        dayOfWeekStartIndexZero: !isQuartz
                    });
                    if (r && !r.includes('undefined')) return r;
                }
            } catch (e) {
                console.error('cronstrue error:', e);
            }
            return cron_simpleDesc(expr);
        }

        function cron_simpleDesc(e) {
            const p = e.trim().split(/\s+/);
            if (p.length < 5) return '';
            let sec, m, h, d, mo, w, y;
            const isQuartz = p.length >= 6;
            if (p.length === 5) {
                // 标准 Linux cron: 分 时 日 月 周
                [m, h, d, mo, w] = p;
            } else if (p.length === 6) {
                // Quartz 6位: 秒 分 时 日 月 周
                [sec, m, h, d, mo, w] = p;
            } else if (p.length === 7) {
                // Quartz 7位: 秒 分 时 日 月 周 年
                [sec, m, h, d, mo, w, y] = p;
            }
            const fmt2 = (s) => String(s).padStart(2, '0');
            // Quartz 模式下检查秒字段
            if (isQuartz && sec) {
                if (sec === '*') return '每秒';
                if (sec.startsWith('*/')) return '每隔' + sec.slice(2) + '秒';
            }
            if (m === '*' && h === '*') return '每分钟';
            if (m.startsWith('*/')) return '每隔' + m.slice(2) + '分钟';
            if (h === '*') return '第' + m + '分钟 每小时';
            const time = fmt2(h) + ':' + fmt2(m) + (isQuartz ? ':' + fmt2(sec || '0') : '');
            if (d === '*' && mo === '*' && (w === '*' || w === '?')) return '每天 ' + time;
            if (d === '?' || d === '*') {
                if (mo === '*') {
                    if (w === '*' || w === '?') return '每天 ' + time;
                    return '每' + (w.includes('-') ? '周' + w : '周') + ' ' + time;
                }
            }
            return time;
        }

        function cron_esc(s) {
            const d = document.createElement('div');
            d.textContent = s;
            return d.innerHTML
        }

        function cron_fmtDT(d) {
            return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0') + ' ' + String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0') + (cron_qtz ? ':' + String(d.getSeconds()).padStart(2, '0') : '')
        }

        function cron_render() {
            const expr = cron_genExpr();
            const defs = cron_getDefs();
            const presets = cron_qtz ? CRON_PRESETS_QTZ : CRON_PRESETS_STD;
            let h = '';
            //header
            h += '<div class="cron-header"><div class="cron-header-left"></div>';
            h += '<div class="cron-header-right"><div class="cron-switch-group"><span class="cron-switch-label">Quartz 模式</span><button class="cron-switch' + (cron_qtz ? ' on' : '') + '" onclick="cron_toggleQtz()"></button></div>';
            if (cron_qtz) h += '<div class="cron-switch-group"><span class="cron-switch-label sub">年字段</span><button class="cron-switch' + (cron_yearOn ? ' on' : '') + '" onclick="cron_toggleYear()"></button></div>';
            h += '</div></div>';
            //表达式
            h += '<div class="cron-expr-card cron-card"><div class="cron-expr-parts">';
            defs.forEach((d, i) => {
                h += '<div class="cron-expr-box' + (cron_tab === i ? ' active' : '') + '" onclick="cron_setTab(' + i + ')"><span class="cron-expr-value">' + cron_esc(cron_genField(i)) + '</span><span class="cron-expr-label">' + d.name + '</span></div>';
            });
            h += '</div>';
            h += '<div class="cron-expr-text-row"><input class="cron-expr-input" id="ei" value="' + cron_esc(expr) + '" spellcheck="false" oninput="cron_onExpr(this.value)">';
            h += '<button class="cron-copy-btn" id="cb" onclick="cron_doCopy()"><svg width="13" height="13" fill="none" viewBox="0 0 14 14"><rect x="4" y="4" width="8" height="8" rx="1.5" stroke="currentColor" stroke-width="1.3"/><path d="M10 4V2.5A1.5 1.5 0 008.5 1h-6A1.5 1.5 0 001 2.5v6A1.5 1.5 0 002.5 10H4" stroke="currentColor" stroke-width="1.3"/></svg> 复制</button></div>';
            const desc = cron_getDesc(expr);
            h += '<div class="cron-desc-row"><span class="cron-desc-icon">📝</span><span>' + (desc || '<span class="cron-desc-error">无法解析</span>') + '</span></div></div>';
            //构造
            h += '<div class="cron-card"><div class="cron-builder-tabs">';
            defs.forEach((d, i) => {
                h += '<button class="cron-builder-tab' + (cron_tab === i ? ' active' : '') + '" onclick="cron_setTab(' + i + ')">' + d.name + '<span class="cron-builder-tab-hint">' + cron_esc(cron_genField(i)) + '</span></button>';
            });
            h += '</div><div class="cron-builder-body">' + cron_renderBuilder() + '</div></div>';
            //结果
            h += '<div class="cron-info-grid">';
            h += '<div class="cron-card"><div class="cron-info-head"><span class="cron-info-icon">⚡</span>常用预设</div><div class="cron-presets">';
            presets.forEach(p => h += '<button class="cron-preset-btn" onclick="cron_applyPre(\'' + p.c + '\')">' + p.l + '</button>');
            h += '</div></div>';
            h += '<div class="cron-card"><div class="cron-info-head"><span class="cron-info-icon">📅</span>接下来执行时间</div><div class="cron-runs">' + cron_renderRuns() + '</div></div>';
            h += '</div>';
            document.getElementById('cron-app').innerHTML = h;
        }

        function cron_renderBuilder() {
            const defs = cron_getDefs();
            const d = defs[cron_tab];
            if (!d) return '';
            const s = cron_fs[d.key] || { mode: 'every' };
            const modes = cron_getModes(d.key);
            const quick = cron_qtz ? (CRON_QUICK_QTZ[cron_tab] || CRON_QUICK_STD[cron_tab]) : (CRON_QUICK_STD[cron_tab] || []);
            let h = '<div class="cron-form-modes">';
            modes.forEach(m => h += '<button class="cron-form-pill' + (s.mode === m ? ' on' : '') + '" onclick="cron_setMode(\'' + d.key + '\',\'' + m + '\')">' + cron_modeLabel(m, d) + '</button>');
            h += '</div>';

            if (s.mode === 'everyN') {
                h += '<div class="cron-form-row">每隔 <input class="cron-form-input" type="number" min="1" max="' + d.max + '" value="' + (s.value || 1) + '" onchange="cron_setEN(\'' + d.key + '\',this.value)"> ' + d.name + '</div>';
            }
            if (s.mode === 'specific') {
                if (d.isYear) {
                    h += '<div class="cron-form-row">年份（逗号分隔）<input class="cron-form-input wide" value="' + ((s.values || []).join(',')) + '" placeholder="2024,2025,2026" onchange="cron_setYrSpec(this.value)"></div>';
                } else {
                    if (quick && quick.length) {
                        h += '<div class="cron-form-quick">';
                        quick.forEach(q => h += '<button class="cron-form-quick-select" onclick="cron_quickSel(\'' + d.key + '\',[' + q.v + '])">' + q.l + '</button>');
                        h += '<button class="cron-form-quick-select" onclick="cron_clearSel(\'' + d.key + '\')">清除</button></div>';
                    }
                    h += '<div class="cron-form-chips">';
                    const vals = s.values || [];
                    for (let i = d.min; i <= d.max; i++) {
                        const label = d.labels ? d.labels[i - d.min] : String(i).padStart(2, '0');
                        h += '<button class="cron-form-chip' + (vals.includes(i) ? ' on' : '') + '" onclick="cron_toggleV(\'' + d.key + '\',' + i + ')">' + label + '</button>';
                    }
                    h += '</div>';
                }
            }
            if (s.mode === 'range') {
                if (d.isYear) {
                    h += '<div class="cron-form-row">从 <input class="cron-form-input" type="number" min="1970" max="2099" value="' + (s.start != null ? s.start : 2024) + '" onchange="cron_setRS(\'' + d.key + '\',this.value)"> 至 <input class="cron-form-input" type="number" min="1970" max="2099" value="' + (s.end != null ? s.end : 2030) + '" onchange="cron_setRE(\'' + d.key + '\',this.value)"></div>';
                } else {
                    const opts = (mi, ma, lb) => {
                        let o = '';
                        for (let i = mi; i <= ma; i++) {
                            const l = lb ? lb[i - mi] : String(i).padStart(2, '0');
                            o += '<option value="' + i + '">' + l + '</option>'
                        }
                        return o
                    };
                    h += '<div class="cron-form-row">从 <select class="cron-form-select" onchange="cron_setRS(\'' + d.key + '\',this.value)">' + opts(d.min, d.max, d.labels) + '</select> 到 <select class="cron-form-select" onchange="cron_setRE(\'' + d.key + '\',this.value)">' + opts(d.min, d.max, d.labels) + '</select></div>';
                }
            }
            if (s.mode === 'last') {
                h += '<div class="cron-form-row" style="color:var(--t2)">每月最后一天</div>';
            }
            if (s.mode === 'question') {
                h += '<div class="cron-form-row" style="color:var(--t2)">不指定（由另一个字段控制）</div>';
            }
            // Quartz
            if (cron_qtz && (d.key === 'dom' || d.key === 'dow')) {
                h += '<div class="cron-form-hint">💡 Quartz 规范建议 <strong>日</strong> 和 <strong>星期</strong> 字段中至少有一个设为 <strong>?</strong>，避免冲突</div>';
            }
            return h;
        }

        function cron_renderRuns() {
            try {
                const runs = cron_getNextRuns(cron_genExpr(), 8);
                if (!runs.length) return '<div class="cron-run-empty">无法计算</div>';
                let h = '';
                runs.forEach((d, i) => {
                    const dn = CRON_DAY_NAMES[d.getDay()];
                    h += '<div class="cron-run-item"><span class="cron-run-index">' + (i + 1) + '</span><span class="cron-run-time">' + cron_fmtDT(d) + '</span><span class="cron-run-day">' + dn + '</span></div>';
                });
                return h;
            } catch (e) {
                return '<div class="cron-run-empty">表达式错误</div>'
            }
        }

        function cron_setTab(i) {
            cron_tab = i;
            cron_render()
        }

        function cron_toggleQtz() {
            cron_qtz = !cron_qtz;
            if (cron_qtz) {
                if (!cron_fs.sec) cron_fs.sec = { mode: 'every' };
                // Adjust dow range: standard 0-6 → quartz 1-7
                if (cron_fs.dow && cron_fs.dow.values) {
                    cron_fs.dow.values = cron_fs.dow.values.map(v => v === 0 ? 7 : v)
                }
            } else {
                // Adjust dow range back
                if (cron_fs.dow && cron_fs.dow.values) {
                    cron_fs.dow.values = cron_fs.dow.values.map(v => v === 7 ? 0 : v)
                }
                if (cron_fs.dow && cron_fs.dow.mode === 'question') cron_fs.dow = { mode: 'every' };
                if (cron_fs.dom && cron_fs.dom.mode === 'question') cron_fs.dom = { mode: 'every' };
                if (cron_fs.dom && cron_fs.dom.mode === 'last') cron_fs.dom = { mode: 'every' };
                cron_yearOn = false;
            }
            cron_tab = 0;
            cron_render();
        }

        function cron_toggleYear() {
            cron_yearOn = !cron_yearOn;
            if (cron_yearOn && !cron_fs.year) cron_fs.year = { mode: 'every' };
            cron_render();
        }

        function cron_setMode(key, mode) {
            const d = cron_getDefs().find(x => x.key === key);
            if (!d) return;
            if (!cron_fs[key]) cron_fs[key] = { mode: 'every' };
            cron_fs[key].mode = mode;
            if (mode === 'everyN' && !cron_fs[key].value) cron_fs[key].value = key === 'min' || key === 'sec' ? 5 : key === 'hour' ? 1 : 2;
            if (mode === 'specific' && !cron_fs[key].values) cron_fs[key].values = [];
            if (mode === 'range') {
                if (cron_fs[key].start == null) cron_fs[key].start = d.min;
                if (cron_fs[key].end == null) cron_fs[key].end = d.max
            }
            cron_render();
        }

        function cron_setEN(key, v) {
            if (!cron_fs[key]) cron_fs[key] = {};
            const def = cron_getDefs().find(d => d.key === key);
            const maxVal = def ? def.max : 59;
            cron_fs[key].value = Math.min(Math.max(1, parseInt(v) || 1), maxVal);
            cron_render();
        }

        function cron_toggleV(key, v) {
            if (!cron_fs[key]) cron_fs[key] = { values: [] };
            if (!cron_fs[key].values) cron_fs[key].values = [];
            const i = cron_fs[key].values.indexOf(v);
            if (i >= 0) cron_fs[key].values.splice(i, 1);
            else {
                // 防重复
                if (!cron_fs[key].values.includes(v)) {
                    cron_fs[key].values.push(v);
                }
            }
            cron_render();
        }

        function cron_quickSel(key, vals) {
            if (!cron_fs[key]) cron_fs[key] = {};
            cron_fs[key].values = [...vals];
            cron_render()
        }

        function cron_clearSel(key) {
            if (cron_fs[key]) cron_fs[key].values = [];
            cron_render()
        }

        function cron_setRS(key, v) {
            if (!cron_fs[key]) cron_fs[key] = {};
            cron_fs[key].start = parseInt(v);
            cron_render()
        }

        function cron_setRE(key, v) {
            if (!cron_fs[key]) cron_fs[key] = {};
            cron_fs[key].end = parseInt(v);
            cron_render()
        }

        function cron_setYrSpec(v) {
            if (!cron_fs.year) cron_fs.year = { mode: 'specific' };
            cron_fs.year.values = v.split(',').map(s => parseInt(s.trim())).filter(n => !isNaN(n));
            cron_render()
        }

        function cron_onExpr(expr) {
            const r = cron_parseExpr(expr);
            if (!r) return;
            const prevQ = cron_qtz;
            cron_qtz = r.fmt.q;
            cron_yearOn = r.fmt.y;
            cron_fs = Object.assign({}, cron_fs, r.states);
            if (!cron_qtz) {
                if (cron_fs.dow && cron_fs.dow.mode === 'question') cron_fs.dow = { mode: 'every' };
                if (cron_fs.dom && cron_fs.dom.mode === 'question') cron_fs.dom = { mode: 'every' };
                if (cron_fs.dom && cron_fs.dom.mode === 'last') cron_fs.dom = { mode: 'every' };
            }
            // 仅渲染支持的 UI，不渲染输入框
            const app = document.getElementById('cron-app');
            // 仅渲染支持的 UI，不渲染输入框
            const el = document.getElementById('ei');
            const pos = el ? el.selectionStart : 0;
            cron_render();
            const el2 = document.getElementById('ei');
            if (el2) {
                el2.focus();
                el2.setSelectionRange(pos, pos)
            }
        }

        function cron_applyPre(cron) {
            const r = cron_parseExpr(cron);
            if (r) {
                cron_qtz = r.fmt.q;
                cron_yearOn = r.fmt.y;
                cron_fs = r.states;
                if (!cron_qtz) {
                    if (cron_fs.dow && cron_fs.dow.mode === 'question') cron_fs.dow = { mode: 'every' };
                    if (cron_fs.dom && cron_fs.dom.mode === 'question') cron_fs.dom = { mode: 'every' };
                    if (cron_fs.dom && cron_fs.dom.mode === 'last') cron_fs.dom = { mode: 'every' }
                }
            }
            cron_tab = 0;
            cron_render();
        }

        async function cron_doCopy() {
            const expr = cron_genExpr();
            await copyTextToClipboard(expr);
            showNotification('✓ 已复制到剪贴板', 'success');
        }

    // 兼容旧内联 onclick/oninput 生成逻辑（cron_render 生成的是全局函数名）
    window.cron_applyPre = cron_applyPre;
    window.cron_clearSel = cron_clearSel;
    window.cron_doCopy = cron_doCopy;
    window.cron_onExpr = cron_onExpr;
    window.cron_quickSel = cron_quickSel;
    window.cron_setEN = cron_setEN;
    window.cron_setMode = cron_setMode;
    window.cron_setRE = cron_setRE;
    window.cron_setRS = cron_setRS;
    window.cron_setTab = cron_setTab;
    window.cron_setYrSpec = cron_setYrSpec;
    window.cron_toggleQtz = cron_toggleQtz;
    window.cron_toggleV = cron_toggleV;
    window.cron_toggleYear = cron_toggleYear;

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.cron = { open: openCron, fmtDT: cron_fmtDT };
})();
