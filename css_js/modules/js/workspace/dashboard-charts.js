/**
 * dashboard-charts.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdDashboardCharts 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        async function renderDashboardLight(param = null, opts = {}) {
            const status = (param && typeof param === 'object' && typeof param.totalFiles === 'number')
                ? param
                : await scanDashboardData(false);
            _currentDirTotalBytes = status.totalSizeBytes || 0;
            // 后端聚合快照只读返回，前端不缓存任何扫描数据。
            const stats = await renderDashStats();
            // 更新统计卡片 (轻量操作,同步)
            const { todayEdit, deletedCount, sortedByMtimeTop10 } = stats;
            const viewData = loadViewData();
            const todayMs = new Date().setHours(0, 0, 0, 0);
            document.getElementById('todayViewCount').innerText = viewData.sumList.filter(r => r.lastViewTime >= todayMs).length;
            document.getElementById('totalFiles').innerText = status.totalFiles || 0;
            document.getElementById('totalFolders').innerText = status.totalFolders || 0;
            document.getElementById('totalSpace').innerText = formatSize(status.totalSizeBytes || 0);
            document.getElementById('todayEdit').innerText = todayEdit;
            document.getElementById('deletedCount').innerText = deletedCount;
            const todayDuration_ = viewData.sumList
                .filter(r => r.lastViewTime >= todayMs)
                .reduce((sum, r) => sum + (r.durationMs || 0), 0);
            const todayMinutes_ = Math.floor(todayDuration_ / 60000);
            document.getElementById('todayDurationStat').innerText = todayMinutes_ + ' 分钟';
            // 构建热力图数据 (从后端聚合 DTO 直接取，无需二次遍历)
            const heatmapData = {
                monthData: stats.heatmapMonthData,
                // 完整日期(YYYY-MM-DD)新增计数：半年视图跨年时按真实日期取数
                countByDate: stats.heatmapCountByDate,
                year: stats.year,
                filesByDate: stats.heatmapFilesByDate
            };
            // 从 stats 预提取文件类型计数，避免 renderFileSumPanel 重复遍历
            const fileTypeCounts = {
                doc: stats.docCount || 0,
                code: stats.codeCount || 0,
                image: stats.imgCount || 0
            };
            // 并行启动所有板块渲染（不含图表——图表已移至 DirSpace）
            await Promise.all([
                renderFileSumPanel({ stats: { total_files: status.totalFiles || 0 } }, fileTypeCounts),
                renderDashHeatmap(heatmapData),
                renderDashAiHeatmap(),
                renderDashActivity(sortedByMtimeTop10, viewData),
                Promise.resolve()
                    .then(() => {
                        try {
                            if (window.DashboardQuickPanel && typeof window.DashboardQuickPanel.render === 'function') {
                                window.DashboardQuickPanel.render({
                                    force: !!(opts && opts.quickPanelForce),
                                });
                            }
                        } catch (e) { console.warn('[dashboard] 左卡片快捷面板渲染失败:', e); }
                        try {
                            if (window.AgentOverviewPanel && typeof window.AgentOverviewPanel.render === 'function') {
                                window.AgentOverviewPanel.render();
                            }
                        } catch (e) { console.warn('[dashboard] 右卡片 Agent 总览渲染失败:', e); }
                    })
                    .catch(() => { /* 快捷面板失败不影响 Dashboard 其它板块 */ }),
            ]);
            // 延迟帧渲染习惯分析，绑定 resize 事件
            requestAnimationFrame(async () => {
                if (!chartsResizeBound) {
                    window.addEventListener('resize', resizeDashboardCharts);
                    chartsResizeBound = true;
                }
            });
        }

        async function renderFileSumPanel(data, typeCounts = null) {
            const now = Date.now();
            //扫描文件时长
            const scanFileTime = document.getElementById('fileScanTime');
            if (scanFileTime) {
                if (_fileScanDuration) {
                    scanFileTime.textContent = '文件扫盘时长：' + _fileScanDuration + 'ms';
                } else {
                    scanFileTime.textContent = '文件扫盘时长：--';
                }
            }
            // 授权时长
            const permEl = document.getElementById('permissionTime');
            if (permEl) {
                const permTs = parseInt(safeLocalStorageGet(PERMISSION_TIME_KEY)) || 0;
                if (permTs) {
                    const elapsed = Math.floor((now - permTs) / 1000);
                    permEl.textContent = '授权时长：' + formatDuration(elapsed);
                } else {
                    permEl.textContent = '授权时长：--';
                }
            }
            // 文件树加载时长
            const treeEl = document.getElementById('treeLoadTime');
            if (treeEl) {
                const dur = _treeLoadDuration || parseInt(safeLocalStorageGet(TREE_LOAD_TIME_KEY)) || 0;
                treeEl.textContent = dur ? formatMs(dur) + SLASH + formatMs(3000) : '--';
                // 渲染仪表盘
                renderFileSumGauge('fileSumTreeGauge', dur, 3000);
            }
            // dashboard 加载时长
            const scanEl = document.getElementById('dashboardLoadTime');
            if (scanEl) {
                const dur = _dashboardLoadDuration || parseInt(safeLocalStorageGet(FILE_SCAN_TIME_KEY)) || 0;
                scanEl.textContent = dur ? formatMs(dur) + SLASH + formatMs(3000) : '--';
                renderFileSumGauge('dashboardLoadGauge', dur, 3000);
            }
            // 文档/代码/图片占比（使用预计算计数，避免重复遍历）
            const total = data.stats.total_files || 1;
            const docCount = typeCounts ? typeCounts.doc : 0;
            const codeCount = typeCounts ? typeCounts.code : 0;
            const imgCount = typeCounts ? typeCounts.image : 0;
            updateDataBar('docBarFill', 'docPercent', docCount / total, 'doc');
            updateDataBar('codeBarFill', 'codePercent', codeCount / total, 'code');
            updateDataBar('imgBarFill', 'imgPercent', imgCount / total, 'img');
        }

        function renderFileSumGauge(id, valueMs, maxMs) {
            const pct = Math.min(100, Math.round((valueMs / maxMs) * 100));
            const labelText = formatMs(valueMs);
            const option = {
                series: [{
                    type: 'gauge',
                    center: ['50%', '55%'],
                    radius: '85%',
                    startAngle: 220,
                    endAngle: -40,
                    min: 0,
                    max: 100,
                    splitNumber: 5,
                    progress: { show: true, width: 6, roundCap: true },
                    axisLine: { lineStyle: { width: 6, color: [[0.5, '#2ea043'], [0.8, '#d97706'], [1, '#dc2626']] } },
                    axisTick: { show: false },
                    splitLine: { show: false },
                    axisLabel: { show: false },
                    detail: {
                        fontSize: 10,
                        color: '#333',
                        formatter: function () { return labelText; },
                        offsetCenter: ['7%', '50%']
                    },
                    data: [{ value: pct }]
                }]
            };
            const chart = initChart(id, id);
            chart.setOption(option);

        }

        function updateDataBar(barId, percentId, ratio, colorClass) {
            const bar = document.getElementById(barId);
            const pctEl = document.getElementById(percentId);
            if (!bar || !pctEl) return;
            const pct = Math.round(ratio * 100);
            bar.style.width = pct + '%';
            pctEl.textContent = pct + '%';
            // 警告色：超过80%变橙色
            bar.classList.toggle('warning', pct > 80);
        }

        function formatDuration(totalSeconds) {
            if (totalSeconds < 60) return totalSeconds + '秒';
            const mins = Math.floor(totalSeconds / 60);
            if (mins < 60) return mins + '分钟';
            const hours = Math.floor(mins / 60);
            const remainMins = mins % 60;
            if (hours < 24) return hours + '小时' + (remainMins ? remainMins + '分' : '');
            const days = Math.floor(hours / 24);
            return days + '天' + (hours % 24) + '小时';
        }

        function formatMs(ms) {
            if (ms < 1000) return ms + 'ms';
            if (ms < 60000) return (ms / 1000).toFixed(2) + 's';
            return formatDuration(Math.round(ms / 1000));
        }

        async function renderDashStats() {
            return await scanDashboardStats();
        }

        function makeViewportAwareTooltipPosition(hostEl, opts) {
            const gap = (opts && typeof opts.gap === 'number') ? opts.gap : 12;
            const pad = (opts && typeof opts.pad === 'number') ? opts.pad : 8;
            return function (point, params, dom, rect, size) {
                if (!hostEl || !point) return [0, 0];
                const host = hostEl.getBoundingClientRect();
                const contentSize = size && size.contentSize;
                const tw = (contentSize && contentSize[0]) || (dom && dom.offsetWidth) || 160;
                const th = (contentSize && contentSize[1]) || (dom && dom.offsetHeight) || 60;

                const vw = window.innerWidth || document.documentElement.clientWidth || 1024;
                const vh = window.innerHeight || document.documentElement.clientHeight || 768;

                // 裁剪边界：优先取最近的滚动容器（Dashboard），它才是真正会把 tooltip 切掉的那层
                let clip = { left: 0, top: 0, right: vw, bottom: vh };
                const scroller = hostEl.closest ? hostEl.closest('.dashboard-container') : null;
                if (scroller) {
                    const r = scroller.getBoundingClientRect();
                    clip = {
                        left: Math.max(0, r.left),
                        top: Math.max(0, r.top),
                        right: Math.min(vw, r.right),
                        bottom: Math.min(vh, r.bottom)
                    };
                }
                const minX = clip.left + pad;
                const maxX = clip.right - pad;
                const minY = clip.top + pad;
                const maxY = clip.bottom - pad;

                let x = point[0] + gap;
                let y = point[1] + gap;

                // 右侧放不下 → 翻到鼠标左侧
                if (host.left + x + tw > maxX) x = point[0] - tw - gap;
                // 左侧仍放不下 → 贴住左边界
                if (host.left + x < minX) x = minX - host.left;
                // 下方放不下 → 翻到鼠标上方
                if (host.top + y + th > maxY) y = point[1] - th - gap;
                // 上方仍放不下 → 贴住上边界
                if (host.top + y < minY) y = minY - host.top;

                // 极端情况（tooltip 比可视区还大）：贴左上角，至少保证起始部分可见
                if (maxX - minX < tw) x = minX - host.left;
                if (maxY - minY < th) y = minY - host.top;

                return [Math.round(x), Math.round(y)];
            };
        }

        // ===== 热力图时间范围（季度 / 半年 / 一年） =====
        const HEATMAP_QUARTER_MONTHS = 3;       // 「季度」视图展示的月份数（含当前月）
        const HEATMAP_HALF_MONTHS = 6;          // 「半年」视图展示的月份数（含当前月）
        const HEATMAP_MODES = ['quarter', 'half', 'year'];
        const HEATMAP_PAIR_GAP = 2;             // .heatmap-container 两图之间的 gap(0.125rem)
        const HEATMAP_RANGE_TITLES = {
            quarter: '显示最近 3 个月（含当月）',
            half: '显示最近半年（含当月共 6 个月）',
            year: '显示当前自然年 12 个月',
        };
        const HEATMAP_RANGE_LABELS = { quarter: '季度', half: '半年', year: '一年' };
        const MS_PER_DAY = 86400000;
        const HEATMAP_SNAKE_FIXED_LEN = 6;      // 贪吃蛇初始节数
        const HEATMAP_SNAKE_SPEED = 200;        // 贪吃蛇移动间隔(ms)
        const HEATMAP_CAL_LEFT = 35;            // 日历左侧星期标签留白
        const HEATMAP_CAL_RIGHT = 1;            // 日历右侧留白
        const HEATMAP_CAL_TOP = 20;
        const HEATMAP_CELL_SIZE = 17.05;        // 正方形小方格固定边长(px)：与 Git 提交前一年视图格宽(约17.06px)一致
        const HEATMAP_CHART_PADDING_X = 10;     // .file-sum-heatmap 左右 padding(5px×2)，算元素宽度用
        let _heatmapRangeMode = 'half';         // 'quarter' = 最近 3 个月 | 'half' = 最近半年 | 'year' = 全年
        let _heatmapRangeManual = false;        // 用户是否手动切换过范围
        let _heatmapRangeInitialized = false;   // 是否已按首次可用宽度初始化过默认范围
        let _heatmapLayoutWidth = 0;            // 上次同步时的热力图容器宽度
        let _heatmapAllowedModes = ['quarter', 'half', 'year'];
        let _heatmapLastData = null;            // 最近一次热力图数据，切换范围时复用
        let _heatmapMonthKey = '';              // 当前热力图所属月份（YYYY-MM），跨月时自动重算半年窗口

        function pad2Num(n) {
            return n < 10 ? '0' + n : String(n);
        }

        function formatDateKey(date) {
            return date.getFullYear() + '-' + pad2Num(date.getMonth() + 1) + '-' + pad2Num(date.getDate());
        }

        function getMonthKey(date) {
            const d = date || new Date();
            return d.getFullYear() + '-' + pad2Num(d.getMonth() + 1);
        }

        /** 热力图时间范围：季度=最近3个月；半年=最近6个月；一年=当前自然年 */
        function getHeatmapRange(modeOverride) {
            const now = new Date();
            const year = now.getFullYear();
            const mode = modeOverride || _heatmapRangeMode;
            if (mode === 'year') {
                return { mode: 'year', year: year, start: new Date(year, 0, 1), end: new Date(year, 11, 31) };
            }
            const months = mode === 'quarter' ? HEATMAP_QUARTER_MONTHS : HEATMAP_HALF_MONTHS;
            const start = new Date(year, now.getMonth() - (months - 1), 1);
            const end = new Date(year, now.getMonth() + 1, 0);
            return { mode: mode, year: year, start: start, end: end };
        }

        /** 日历网格首格 = 范围起始日所在周的周一（与 ECharts calendar 的 firstDay = 1 对齐） */
        function getCalendarGridStart(date) {
            const d = new Date(date.getFullYear(), date.getMonth(), date.getDate());
            d.setDate(d.getDate() - ((d.getDay() + 6) % 7));
            return d;
        }

        function diffDays(from, to) {
            return Math.round((Date.UTC(to.getFullYear(), to.getMonth(), to.getDate()) -
                Date.UTC(from.getFullYear(), from.getMonth(), from.getDate())) / MS_PER_DAY);
        }

        /** 时钟热力图几何上下文：半年 / 一年视图共用的日历坐标参数 */
        function getClockRangeContext(range) {
            const gridStart = getCalendarGridStart(range.start);
            return {
                mode: range.mode,
                start: range.start,
                end: range.end,
                gridStart: gridStart,
                weekCols: Math.floor(diffDays(gridStart, range.end) / 7) + 1
            };
        }

        /**
         * 固定尺寸的正方形小方格：边长恒为 HEATMAP_CELL_SIZE（与 Git 提交前一年视图的格宽一致，约 17.06px），
         * 日历宽度 = 列数 × 边长、高度 = 7 × 边长，所以方格永远一样大且是正方形。
         * 热力图元素宽度按“日历内容 + 星期标签留白 + 内边距”计算，由 flex 布局居中 / 换行，不再拉伸。
         */
        function getFixedCalendarFrame(weekCols) {
            const cellsW = weekCols * HEATMAP_CELL_SIZE;
            return {
                cellsW: cellsW,
                // 元素总宽 = 格子宽 + 左侧星期标签 + 右侧留白 + .file-sum-heatmap 左右 padding(5px×2)
                chartWidth: cellsW + HEATMAP_CAL_LEFT + HEATMAP_CAL_RIGHT + HEATMAP_CHART_PADDING_X,
                left: HEATMAP_CAL_LEFT,
                width: cellsW,
                height: HEATMAP_CELL_SIZE * 7
            };
        }

        /** 当前日期下，单张热力图所需宽度（用于判断是否连上下两行都放不下） */
        function getHeatmapChartWidth(mode) {
            const range = getHeatmapRange(mode);
            const gridStart = getCalendarGridStart(range.start);
            const weekCols = Math.floor(diffDays(gridStart, range.end) / 7) + 1;
            return getFixedCalendarFrame(weekCols).chartWidth;
        }

        /** 当前日期下，两张热力图并排显示所需宽度（用于自动选择时间范围） */
        function getHeatmapPairWidth(mode) {
            return getHeatmapChartWidth(mode) * 2 + HEATMAP_PAIR_GAP;
        }

        /**
         * 当前容器宽度下，能保证两张热力图并排一行的范围列表。
         * 只用于“宽度变窄时自动降级”，不作为按钮是否可点击的限制。
         */
        function getAllowedHeatmapModes() {
            const container = document.getElementById('heatmap-container');
            const width = container ? container.clientWidth : 0;
            if (!width) return HEATMAP_MODES.slice();
            return HEATMAP_MODES.filter((mode) => {
                if (mode === 'quarter') return true;
                return getHeatmapPairWidth(mode) <= width - 1;
            });
        }

        /**
         * 同步范围模式与布局宽度：
         * - 首次渲染按可用宽度选择默认范围；
         * - 之后用户可自由选择季度/半年/一年，即使超宽也照常显示；
         * - 窗口宽度变化时，自动切换到当前宽度能放下的最大范围（双向适配）；
         * - 宽度未变化时保持用户手动选择，不打断当前查看。
         */
        function syncHeatmapRangeForLayout(opts = {}) {
            const container = document.getElementById('heatmap-container');
            if (!container || !container.clientWidth) {
                updateHeatmapRangeSwitch();
                return false;
            }
            const width = container.clientWidth;
            const widthChanged = _heatmapLayoutWidth !== width;
            _heatmapLayoutWidth = width;
            const allowed = getAllowedHeatmapModes();
            _heatmapAllowedModes = allowed.length ? allowed : ['quarter'];
            const maxMode = _heatmapAllowedModes[_heatmapAllowedModes.length - 1];
            const previousMode = _heatmapRangeMode;
            if (widthChanged || (opts.initial && !_heatmapRangeInitialized && !_heatmapRangeManual)) {
                _heatmapRangeMode = maxMode;
            }
            _heatmapRangeInitialized = true;
            updateHeatmapRangeSwitch();
            return _heatmapRangeMode !== previousMode;
        }

        /** 同步右上角「季度 / 半年 / 一年」切换按钮的选中态 */
        function updateHeatmapRangeSwitch() {
            const buttons = {
                quarter: document.getElementById('heatmapRangeQuarter'),
                half: document.getElementById('heatmapRangeHalf'),
                year: document.getElementById('heatmapRangeYear'),
            };
            for (const mode of HEATMAP_MODES) {
                const btn = buttons[mode];
                if (!btn) continue;
                const active = _heatmapRangeMode === mode;
                btn.classList.toggle('is-active', active);
                btn.setAttribute('aria-pressed', active ? 'true' : 'false');
                btn.disabled = false;
                btn.title = HEATMAP_RANGE_TITLES[mode];
            }
        }

        /** 跨月自动重算：应用长时间停留在 Dashboard 时，半年窗口要跟着当前月份滚动 */
        function checkHeatmapMonthChange() {
            if (!_heatmapMonthKey || _heatmapMonthKey === getMonthKey()) return;
            // 不在 Dashboard 页面时不重绘，等下次进入时按新月份渲染
            if (typeof dashboardContainer !== 'undefined' && dashboardContainer &&
                dashboardContainer.style.display === 'none') return;
            if (_heatmapLastData) renderDashHeatmap(_heatmapLastData);
            renderDashAiHeatmap().catch(() => { });
        }

        /** 清理当前两张热力图关联的动画与自动暂停计时器 */
        function clearHeatmapAnimationState() {
            TimerManager.clear('snakeGame');
            if (_snakeAutoPauseTimer) { clearTimeout(_snakeAutoPauseTimer); _snakeAutoPauseTimer = null; }
            if (_timeShowAutoPauseTimer) { clearTimeout(_timeShowAutoPauseTimer); _timeShowAutoPauseTimer = null; }
            if (window._heatmapClockTimer) { clearInterval(window._heatmapClockTimer); window._heatmapClockTimer = null; }
        }

        /** 切换热力图时间范围：重建两张热力图（贪吃蛇 / 时钟动画按新范围重新初始化） */
        function setHeatmapRange(mode) {
            if (!HEATMAP_MODES.includes(mode)) return;
            _heatmapRangeManual = true;
            const container = document.getElementById('heatmap-container');
            const width = container ? container.clientWidth : 0;
            // 允许换行：只要单张热力图能放进容器，就不提示并正常切换。
            // 仅当单张图也超出容器（两行都放不下）时，提示并保持当前视图不变。
            if (width && getHeatmapChartWidth(mode) > width - 1) {
                if (typeof showNotification === 'function') {
                    showNotification(
                        `当前窗口宽度不足，无法完整显示`,
                        'warning',
                        3000
                    );
                }
                return;
            }
            if (_heatmapRangeMode === mode) {
                updateHeatmapRangeSwitch();
                return;
            }
            _heatmapRangeMode = mode;
            updateHeatmapRangeSwitch();
            // 停掉旧范围下的动画与自动暂停计时器，重绘时会重新建立
            clearHeatmapAnimationState();
            if (_heatmapLastData) renderDashHeatmap(_heatmapLastData);
            renderDashAiHeatmap().catch(e => console.warn('[mdgo] 切换热力图范围失败:', e));
        }

        async function renderDashHeatmap(heatmapData) {
            syncHeatmapRangeForLayout({ initial: true });
            const range = getHeatmapRange();
            const heatmapAnimationsEnabled = range.mode !== 'quarter';
            // 每次渲染重置贪吃蛇暂停状态
            _snakePaused = false;
            _heatmapLastData = heatmapData;
            updateHeatmapRangeSwitch();
            const snakeBtn = document.getElementById('snakeToggleBtn');
            const snakeIcon = document.getElementById('snake-pause-icon');
            if (snakeBtn && snakeIcon) {
                snakeBtn.disabled = !heatmapAnimationsEnabled;
                snakeBtn.title = heatmapAnimationsEnabled ? '暂停贪吃蛇动画' : '季度视图不支持贪吃蛇动画';
                snakeIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
            }
            const { filesByDate } = heatmapData;
            const monthData = heatmapData.monthData || {};
            const countByDate = heatmapData.countByDate || null;
            _heatmapMonthKey = getMonthKey();
            const rangeStart = range.start;
            const rangeEnd = range.end;
            const rangeStartKey = formatDateKey(rangeStart);
            const rangeEndKey = formatDateKey(rangeEnd);
            const heatmapDataArr = [];
            for (let d = new Date(rangeStart); d <= rangeEnd; d.setDate(d.getDate() + 1)) {
                const dateStr = formatDateKey(d);
                let count = 0;
                if (countByDate) {
                    // 完整日期 key（YYYY-MM-DD），支持半年窗口跨年
                    count = countByDate[dateStr] || 0;
                } else if (range.mode === 'year') {
                    // 兼容旧数据结构：monthData 的 key 为 "M-D"，且只统计当前年
                    count = monthData[`${d.getMonth() + 1}-${d.getDate()}`] || 0;
                }
                heatmapDataArr.push([dateStr, count]);
            }
            const heatmapContainer = document.getElementById('file-sum-heatmap');
            // 与 ECharts calendar 网格对齐：首格为范围起始日所在周的周一，首列即周一
            const gridStart = getCalendarGridStart(rangeStart);
            const calWeekCols = Math.floor(diffDays(gridStart, rangeEnd) / 7) + 1;
            // 固定正方形方格：先按“列数 × 固定边长”算出元素宽度，再 init（元素宽度不随窗口拉伸）
            const calFrame = getFixedCalendarFrame(calWeekCols);
            heatmapContainer.style.width = calFrame.chartWidth + 'px';
            if (dashboardCharts.heatmapChart) dashboardCharts.heatmapChart.dispose();
            dashboardCharts.heatmapChart = echarts.init(heatmapContainer);
            const heatmapChart = dashboardCharts.heatmapChart;
            // 日历热力图上的蛇形填充动画
            const FIXED_LEN = HEATMAP_SNAKE_FIXED_LEN;
            const SPEED = HEATMAP_SNAKE_SPEED;
            const dateList = [];
            for (let d = new Date(gridStart); d <= rangeEnd; d.setDate(d.getDate() + 1)) {
                dateList.push(new Date(d));
            }
            const totalDays = dateList.length;
            // 范围起始日之前的半个星期在日历上不渲染，蛇不能进入（视为墙）
            const rangeStartTs = rangeStart.getTime();
            const rangeEndTs = rangeEnd.getTime();

            function isPlayable(idx) {
                if (idx < 0 || idx >= totalDays) return false;
                const ts = dateList[idx].getTime();
                return ts >= rangeStartTs && ts <= rangeEndTs;
            }

            // 可渲染格索引（食物投放 / 初始落点用）
            const playableIdxs = [];
            for (let i = 0; i < totalDays; i++) {
                if (isPlayable(i)) playableIdxs.push(i);
            }

            function getRow(idx) {
                return Math.floor(idx / 7);
            }

            function getCol(idx) {
                return idx % 7;
            }

            function getDistance(idx1, idx2) {
                return Math.abs(getRow(idx1) - getRow(idx2)) + Math.abs(getCol(idx1) - getCol(idx2));
            }

            function getSafeMoves(headIdx, bodyIdxs, currentDir) {
                const opposites = { UP: 'DOWN', DOWN: 'UP', LEFT: 'RIGHT', RIGHT: 'LEFT' };
                const moves = [];
                const deltas = { UP: -7, DOWN: 7, LEFT: -1, RIGHT: 1 };
                for (const [dir, delta] of Object.entries(deltas)) {
                    if (dir === opposites[currentDir]) continue;
                    const nextIdx = headIdx + delta;
                    if (!isPlayable(nextIdx)) continue;
                    if ((dir === 'LEFT' || dir === 'RIGHT') && getRow(headIdx) !== getRow(nextIdx)) continue;
                    let hitBody = false;
                    for (let i = 0; i < bodyIdxs.length - 1; i++) {
                        if (bodyIdxs[i] === nextIdx) {
                            hitBody = true;
                            break;
                        }
                    }
                    if (hitBody) continue;
                    moves.push({ dir, nextIdx, dist: getDistance(nextIdx, foodIdx) });
                }
                return moves;
            }

            function aiDirection() {
                const safeMoves = getSafeMoves(snakeIdxs[0], snakeIdxs, direction);
                if (safeMoves.length === 0) {
                    return direction;
                }
                safeMoves.sort((a, b) => a.dist - b.dist);
                return safeMoves[0].dir;
            }

            function spawnFood() {
                // 只在可渲染区域内投放食物（范围外的前后半个星期视为墙）
                const candidates = playableIdxs.filter(i => !snakeIdxs.includes(i));
                if (candidates.length === 0) return playableIdxs.length ? playableIdxs[0] : 0;
                return candidates[Math.floor(Math.random() * candidates.length)];
            }

            function idxToDateStr(idx) {
                const d = dateList[idx];
                return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
            }

            // 起点放在第二周（首周可能因范围起始日不是周一而不完整），保证整条蛇都在可渲染区域内
            const SPAWN_IDX = Math.min(7, Math.max(0, totalDays - FIXED_LEN));
            let snakeIdxs = [];
            for (let i = 0; i < FIXED_LEN; i++) {
                snakeIdxs.push(SPAWN_IDX + i);
            }
            let direction = 'RIGHT';
            let foodIdx = spawnFood();

            function resetSnake() {
                snakeIdxs = [];
                for (let i = 0; i < FIXED_LEN; i++) {
                    snakeIdxs.push(SPAWN_IDX + i);
                }
                direction = 'RIGHT';
                foodIdx = spawnFood();
            }
            // 日历格子大小
            const CALENDAR_CELL = 20;
            // 蛇与食物大小
            const CELL_W = CALENDAR_CELL - 6;
            const CELL_H = CALENDAR_CELL - 6;

            function renderSnake() {
                const snakeData = snakeIdxs.map((idx, i) => ({
                    value: [idxToDateStr(idx), i === 0 ? 2 : 1],
                    symbolSize: [CELL_W, CELL_H],
                    itemStyle: {
                        color: i === 0 ? '#6e40c9' : '#10b981',
                        borderRadius: 4,
                        borderWidth: 0,
                    }
                }));
                heatmapChart.setOption({
                    series: [
                        {},
                        {
                            name: 'snake',
                            type: 'scatter',
                            coordinateSystem: 'calendar',
                            symbol: 'roundRect',
                            symbolSize: [CELL_W, CELL_H],
                            symbolOffset: [0, 0],
                            data: snakeData,
                            z: 100,
                            animation: false
                        },
                        {
                            name: 'food',
                            type: 'scatter',
                            coordinateSystem: 'calendar',
                            symbol: 'roundRect',
                            symbolSize: [CELL_W, CELL_H],
                            symbolOffset: [0, 0],
                            data: [{
                                value: [idxToDateStr(foodIdx), 1],
                                symbolSize: [CELL_W, CELL_H],
                                itemStyle: {
                                    color: '#ff9f1c',
                                    borderRadius: 4,
                                    borderWidth: 0
                                }
                            }],
                            z: 101,
                            animation: false
                        }
                    ]
                });
            }

            function tick() {
                // 空闲或手动暂停时停止动画，减少CPU占用（蛇形动画仅装饰用途）
                if (isIdle() || _snakePaused) return;
                direction = aiDirection();
                const headIdx = snakeIdxs[0];
                const deltas = { UP: -7, DOWN: 7, LEFT: -1, RIGHT: 1 };
                const nextIdx = headIdx + (deltas[direction] || 0);
                // 撞墙 / 钻入死角：回到初始位置，避免越界索引导致渲染报错
                if (!isPlayable(nextIdx)) {
                    resetSnake();
                    renderSnake();
                    return;
                }
                snakeIdxs.unshift(nextIdx);
                if (nextIdx === foodIdx) {
                    foodIdx = spawnFood();
                    while (snakeIdxs.length > FIXED_LEN) snakeIdxs.pop();
                } else {
                    snakeIdxs.pop();
                }
                renderSnake();
            }

            const option = {
                tooltip: {
                    position: makeViewportAwareTooltipPosition(heatmapContainer),
                    formatter: function (params) {
                        if (params.seriesName === 'snake' || params.seriesName === 'food') return '';
                        const dateStr = params.value[0];
                        const count = params.value[1];
                        const dayFiles = filesByDate[dateStr] || [];
                        const weekDays = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
                        const weekDay = weekDays[new Date(dateStr).getDay()];
                        let content = `<div style="font-weight:500; margin-bottom:0.125rem;font-size:0.8125rem;">📅 ${dateStr} (${weekDay})</div><div style="margin-bottom:0.25rem;font-size:0.8125rem;font-weight:500;">📄 共 ${count} 个文件</div>`;
                        if (count > 0) {
                            content += `<div style="border-top:1px solid #eee; padding-top:0.2rem; margin-top:0.2rem;font-weight:500;">`;
                            dayFiles.slice(0, 10).forEach(f => {
                                const t = new Date(f.ctimeMs);
                                const ts = `${String(t.getHours()).padStart(2, '0')}:${String(t.getMinutes()).padStart(2, '0')}`;
                                content += `<div style="font-size:0.75rem;white-space:nowrap; overflow:hidden; text-overflow:ellipsis; max-width:12.5rem;" title="${f.name}">📄 ${f.name} <span style="color:var(--t3);">${ts}</span></div>`;
                            });
                            const hiddenCount = Math.max(0, count - dayFiles.slice(0, 10).length);
                            if (hiddenCount > 0) {
                                content += `<div style="font-size:0.75rem;">♻️ 还有 ${hiddenCount} 个文件</div>`;
                            }
                            content += `</div>`;
                        }
                        return content;
                    }
                },
                visualMap: {
                    min: 0,
                    max: heatmapDataArr.length > 0 ? Math.max(...heatmapDataArr.map(d => d[1])) : 10,
                    type: 'piecewise',
                    splitNumber: 6,
                    calculable: true,
                    show: false,
                    pieces: [
                        { value: 0, color: '#ebedf0' },
                        { value: 1, color: '#cde2f9ff' },
                        { gte: 1, lt: 3, color: '#c0ddf9ff' },
                        { gte: 3, lt: 8, color: '#94c3f8ff' },
                        { gte: 8, lt: 15, color: '#6babf9ff' },
                        { gte: 15, lt: 30, color: '#4e9bfaff' },
                        { gte: 30, color: '#007aff' }
                    ]
                },
                calendar: {
                    // 宽度 = 列数 × 正方形边长（固定），整体水平居中；高度 = 7 × 边长
                    top: HEATMAP_CAL_TOP,
                    left: calFrame.left,
                    width: calFrame.width,
                    height: calFrame.height,
                    cellSize: [CALENDAR_CELL, CALENDAR_CELL],
                    itemStyle: {
                        borderRadius: 4,
                        borderWidth: 3,
                        borderColor: 'transparent',
                        backgroundColor: 'transparent'
                    },
                    splitLine: {
                        show: false,
                        lineStyle: { color: '#b7b8baff', width: 1 }
                    },
                    // 半年 → [起始月1日, 当前月最后一天]；一年 → 当前自然年
                    range: range.mode === 'year' ? range.year : [rangeStartKey, rangeEndKey],
                    yearLabel: { show: false },
                    monthLabel: { color: '#666', fontSize: 10 },
                    dayLabel: {
                        color: '#666',
                        fontSize: 9,
                        firstDay: 1,
                        nameMap: ['周日', '周一', '周二', '周三', '周四', '周五', '周六']
                    }
                },
                series: [
                    {
                        type: 'heatmap',
                        coordinateSystem: 'calendar',
                        data: heatmapDataArr,
                        itemStyle: {
                            borderRadius: 4,
                            borderWidth: 0
                        },
                        emphasis: {
                            itemStyle: {
                                borderWidth: 5,
                                shadowBlur: 5,
                                color: 'orange',
                                shadowColor: 'rgba(111, 108, 108, 0.25)'
                            }
                        }
                    },
                    {
                        name: 'snake',
                        type: 'scatter',
                        coordinateSystem: 'calendar',
                        symbol: 'roundRect',
                        symbolSize: [CELL_W, CELL_H],
                        itemStyle: {
                            borderRadius: 4,
                            borderWidth: 0,
                        },
                        data: [],
                        z: 10,
                        animation: false
                    },
                    {
                        name: 'food',
                        type: 'scatter',
                        coordinateSystem: 'calendar',
                        symbol: 'roundRect',
                        symbolSize: [CELL_W, CELL_H],
                        itemStyle: {
                            borderRadius: 4,
                            borderWidth: 0,
                        },
                        data: [],
                        z: 11,
                        animation: false
                    }
                ]
            };
            heatmapChart.setOption(option);
            if (heatmapAnimationsEnabled) {
                renderSnake();
                TimerManager.set('snakeGame', tick, SPEED);
            } else {
                // 季度视图只展示 3 个月，不启用贪吃蛇动画
                TimerManager.clear('snakeGame');
                if (_snakeAutoPauseTimer) { clearTimeout(_snakeAutoPauseTimer); _snakeAutoPauseTimer = null; }
                heatmapChart.setOption({ series: [{}, { data: [] }, { data: [] }] });
            }
            // 每分钟检查一次是否跨月（跨月时按新的“当前月”重算时间窗口）
            TimerManager.set('heatmapMonthCheck', checkHeatmapMonthChange, 60000);

            // dashboard 打开后默认运行 1 分钟，之后自动暂停
            function _scheduleAutoPause() {
                if (_snakeAutoPauseTimer) clearTimeout(_snakeAutoPauseTimer);
                _snakeAutoPauseTimer = setTimeout(() => {
                    if (!_snakePaused) {
                        _snakePaused = true;
                        TimerManager.clear('snakeGame');
                        const btn = document.getElementById('snakeToggleBtn');
                        const pauseIcon = document.getElementById('snake-pause-icon');
                        if (btn) { pauseIcon.innerHTML = '<path d="M8 5v14l11-7z"/>'; btn.title = '继续贪吃蛇动画'; }
                        heatmapChart.setOption({ series: [{}, { data: [] }, { data: [] }] });
                    }
                    _snakeAutoPauseTimer = null;
                }, 30000);
            }
            if (heatmapAnimationsEnabled) _scheduleAutoPause();

            // 暴露点击方法供 HTML onclick 调用（按钮已通过 onclick="toggleSnake()" 绑定）
            window.toggleSnake = () => {
                if (_heatmapRangeMode === 'quarter') return;
                const btn = document.getElementById('snakeToggleBtn');
                const pauseIcon = document.getElementById('snake-pause-icon');
                if (!btn || !pauseIcon) return;
                _snakePaused = !_snakePaused;
                if (_snakePaused) {
                    TimerManager.clear('snakeGame');
                    pauseIcon.innerHTML = '<path d="M8 5v14l11-7z"/>';
                    btn.title = '继续贪吃蛇动画';
                    heatmapChart.setOption({ series: [{}, { data: [] }, { data: [] }] });
                    if (_snakeAutoPauseTimer) { clearTimeout(_snakeAutoPauseTimer); _snakeAutoPauseTimer = null; }
                } else {
                    TimerManager.set('snakeGame', tick, SPEED);
                    pauseIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
                    btn.title = '暂停贪吃蛇动画';
                    renderSnake();
                }
            };
        }

        async function renderDashActivity(sortedByMtimeTop10, viewData) {
            clearContainer('editList');
            clearContainer('viewRankList');
            clearContainer('markerList');
            clearContainer('operationList');
            const formatTime = (timestamp) => {
                const date = new Date(timestamp);
                return timestamp ? date.toLocaleString('zh-CN', {
                    year: 'numeric',
                    month: '2-digit',
                    day: '2-digit',
                    hour: '2-digit',
                    minute: '2-digit',
                    second: '2-digit'
                }) : '';
            };

            const topViewFiles = viewData.sumList.slice(0, 10);
            const operationList = [...viewData.viewList].sort((a, b) => b.viewTime - a.viewTime).map(f => ({
                time: f.viewTime,
                name: f.name,
                path: f.path,
                type: f.type || '',
                color: f.color || '',
                timestamp: f.viewTime,
                action: f.action || '',
                isDir: f.isDir === true
            }));
            document.getElementById('editList').innerHTML = sortedByMtimeTop10.map(i =>
                `<div class="activity-item" onclick="openFileFromPath('${i.path}')">
                    <div class="activity-time" style="width: auto;max-width: 2.5rem;" title="${formatTime(i.time)}">${timeAge(i.time)}</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${i.path}">${i.name}</div>
                    </div>
                </div>`
            ).join('');
            document.getElementById('viewRankList').innerHTML = topViewFiles.map(i =>
                `<div class="activity-item" onclick="openFileFromPath('${i.path}')">
                    <div class="activity-time">${i.count}次</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${i.path}">${i.name}</div>
                    </div>
                </div>`
            ).join('');
            document.getElementById('operationList').innerHTML = operationList.map(i => {
                // 文件操作可双击打开；非文件记录（搜索/AI/同步/索引/邮件等）只展示，不响应双击。
                const canOpen = i.type === 'AI' || !!i.path;
                const openAttr = canOpen
                    ? ` onclick="openFileFromPathAndType(${escapeHtml(JSON.stringify(i.path || ''))},${escapeHtml(JSON.stringify(i.type || ''))},${Number(i.timestamp) || 0},${i.isDir ? 'true' : 'false'})"`
                    : '';
                const tagColor = i.color ? escapeHtml(i.color) : '';
                const typeLabel = escapeHtml(i.type || '');
                const actionLabel = i.action ? ' : ' + escapeHtml(i.action) : '';
                const tagTitle = `${i.type || ''}${i.action ? ' : ' + i.action : ''}`;
                const tagHtml = i.type
                    ? `<div class="dashboard-tag" title="${escapeHtml(tagTitle)}" style="${tagColor ? 'color: ' + tagColor + ';' : 'color: var(--todo-event-orange-text);'}">${typeLabel}${actionLabel}</div></div>`
                    : `</div>`;
                return `<div class="activity-item${canOpen ? '' : ' is-static'}"${openAttr}>
                    <div class="activity-time" style="width: auto;max-width: 2.5rem;" title="${escapeHtml(formatTime(i.time))}">${timeAge(i.time)}</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${escapeHtml(canOpen ? (i.path || '') : (i.name || ''))}">${escapeHtml(i.name || '')}</div>
                    </div>` + tagHtml;
            }).join('');
            renderMarkerDash();
            await yieldToMain();
        }

        async function renderDashCharts(stats, data) {
            if (!data || !data.folderTree) data = { folderTree: stats.folderTree };
            const { typeMap, monthCreateTrend } = stats;
            const monthKeys = Object.keys(monthCreateTrend).sort();

            // ===== 轻量图表(2个): 立即渲染 =====
            const getLevelOption = () => [
                { itemStyle: { borderWidth: 0, gapWidth: 5 } },
                { itemStyle: { gapWidth: 1 } },
                { colorSaturation: [0.35, 0.5], itemStyle: { gapWidth: 1, borderColorSaturation: 0.6 } }
            ];
            const lightCharts = [
                {
                    id: 'nestChart', option: {
                        tooltip: { trigger: 'item', formatter: '{b}: {c} ({d}%)' },
                        legend: {
                            orient: 'vertical',
                            left: 'left',
                            top: 'middle',
                            textStyle: { fontSize: 11 },
                            type: 'scroll',
                            pageIconSize: 10
                        },
                        series: [{
                            name: '文件类型', type: 'pie', radius: ['0%', '70%'], center: ['60%', '50%'],
                            avoidLabelOverlap: false, itemStyle: { borderRadius: 4, borderColor: '#fff', borderWidth: 2 },
                            label: { show: true, position: 'outside', formatter: '{b}\n{c}', fontSize: 10 },
                            emphasis: { label: { show: true, fontSize: 14, fontWeight: 'bold' } },
                            labelLine: { show: true, smooth: true },
                            data: Object.entries(typeMap).map(([n, v]) => ({ value: v, name: `${n} (${v})` }))
                        }]
                    }
                },
                {
                    id: 'monthTrendChart', option: {
                        tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
                        grid: { left: '3%', right: '4%', bottom: '3%', containLabel: true },
                        xAxis: { type: 'category', data: monthKeys, axisLabel: { interval: 0, rotate: 45 } },
                        yAxis: { type: 'value', name: '文件数' },
                        series: [{
                            name: '新增文件', type: 'bar', data: monthKeys.map(k => monthCreateTrend[k]),
                            itemStyle: { color: '#5470c6' }, label: { show: true, position: 'top' }
                        }]
                    }
                }  // 轻量图表结束
            ];

            // 分帧渲染轻量图表: 每帧 2 个
            for (let i = 0; i < lightCharts.length; i += 2) {
                const batch = lightCharts.slice(i, i + 2);
                batch.forEach(({ id, option }) => {
                    const chart = initDirSpaceChart(id, id);
                    chart.setOption(option);
                });
                if (i + 2 < lightCharts.length) await yieldToMain();
            }

            // ===== 重量图表(树图+treemap): 延迟到首帧之后渲染, 避免阻塞主线程 =====
            await new Promise((resolve) => {
                requestAnimationFrame(() => {
                    setTimeout(async () => {
                        // 优化：合并克隆与计算，一步到位生成 ECharts 所需的带有累加 value 的树结构
                        const buildBothTrees = (node) => {
                            if (!node || typeof node !== 'object') return { count: null, size: null };
                            const countCloned = {};
                            const sizeCloned = {};
                            let countSum = 0;
                            let sizeSum = 0;
                            const countChildren = [];
                            const sizeChildren = [];
                            if (Array.isArray(node.children)) {
                                for (const child of node.children) {
                                    const { count, size } = buildBothTrees(child);
                                    if (count) {
                                        countChildren.push(count);
                                        countSum += count.value || 0;
                                    }
                                    if (size) {
                                        sizeChildren.push(size);
                                        sizeSum += size.value || 0;
                                    }
                                }
                            }
                            // 复制其他属性 (剔除 value 和 fileNum 防止污染)
                            for (const key in node) {
                                if (key !== 'children' && key !== 'value' && key !== 'fileNum') {
                                    countCloned[key] = sizeCloned[key] = node[key];
                                }
                            }
                            countCloned.fileNum = sizeCloned.fileNum = node.fileNum || 0;
                            // 如果有子节点，value 是子节点的总和；如果没有，用自身的 fileNum/size
                            countCloned.value = countChildren.length > 0 ? countSum : (node.fileNum || 0);
                            sizeCloned.value = sizeChildren.length > 0 ? sizeSum : (node.size || 0);

                            if (countChildren.length > 0) countCloned.children = countChildren;
                            if (sizeChildren.length > 0) sizeCloned.children = sizeChildren;

                            return { count: countCloned, size: sizeCloned };
                        };

                        const { count: countTree, size: sizeTree } = data.folderTree
                            ? buildBothTrees(data.folderTree)
                            : { count: null, size: null };

                        // 1. 渲染文件目录树
                        const folderChart = initDirSpaceChart('folderChart', 'folderChart');
                        folderChart.setOption({
                            tooltip: {
                                trigger: 'item', triggerOn: 'mousemove',
                                formatter: (p) => {
                                    const n = p.data;
                                    return `<div style="font-weight:600;margin-bottom:6px;">📁 ${n.name}</div>` +
                                        (n.sizeStr ? `<div style="font-size:12px;">📊 大小: ${n.sizeStr}</div>` : '');
                                }
                            },
                            series: [{
                                type: 'tree', data: [data.folderTree], top: '5%', left: '10%', bottom: '5%', right: '10%',
                                symbolSize: 10, initialTreeDepth: 3, expandAndCollapse: true,
                                lineStyle: { width: 1.5, color: '#ccc' },
                                itemStyle: { color: '#4a90e2', borderWidth: 0 },
                                label: { show: true, position: 'left', fontSize: 11, color: '#333', backgroundColor: '#f8f9fa', borderRadius: 3, padding: [4, 8] },
                                leaves: { label: { position: 'right', backgroundColor: '#e6f0fa' }, itemStyle: { color: '#0969da' } },
                                emphasis: { focus: 'descendant', itemStyle: { color: '#0550ae' } },
                                expandAndCollapse: true, animationDuration: 600
                            }]
                        });
                        await yieldToMain(); // 渲染完交还主线程

                        // 2. 渲染大小 Treemap
                        const treemapChart = initDirSpaceChart('treemapChart', 'treemapChart');
                        treemapChart.setOption({
                            tooltip: {
                                formatter: (info) => {
                                    const parts = [];
                                    for (let i = 1; i < info.treePathInfo.length; i++) parts.push(info.treePathInfo[i].name);
                                    return '📦&nbsp;' + escapeHtml(parts.join(SLASH)) + '<br>📊&nbsp;' + info.data.sizeStr;
                                }
                            },
                            series: [{
                                type: 'treemap', roam: false, visibleMin: 300,
                                label: { show: true, formatter: '{b}' },
                                itemStyle: { borderColor: '#fff' },
                                levels: getLevelOption(),
                                name: sizeTree ? sizeTree.name : '',
                                data: sizeTree ? sizeTree.children : [],
                                animationDuration: 600
                            }]
                        });
                        await yieldToMain(); // 渲染完交还主线程

                        // 3. 渲染数量 Treemap
                        const treemapCountChart = initDirSpaceChart('treemapCountChart', 'treemapCountChart');
                        treemapCountChart.setOption({
                            tooltip: {
                                formatter: (info) => {
                                    const parts = [];
                                    for (let i = 1; i < info.treePathInfo.length; i++) parts.push(info.treePathInfo[i].name);
                                    return '📦&nbsp;' + escapeHtml(parts.join(SLASH)) + '<br>📊&nbsp;' + info.data.fileNum;
                                }
                            },
                            series: [{
                                type: 'treemap', roam: false, visibleMin: 300,
                                label: { show: true, formatter: '{b}' },
                                itemStyle: { borderColor: '#fff' },
                                levels: getLevelOption(),
                                name: countTree ? countTree.name : '',
                                data: countTree ? countTree.children : [],
                                animationDuration: 600
                            }]
                        });
                        resolve();
                    }, 0);
                });
            });
            // 确保所有图表尺寸与容器对齐
            requestAnimationFrame(() => resizeDirSpaceCharts());
        }

        function resizeDashboardCharts() {
            Object.values(dashboardCharts).forEach(c => {
                if (c && !c.isDisposed()) {
                    try {
                        c.resize();
                    } catch (e) {
                    }
                }
            });
            resizeKBCharts();
            // 宽度变窄且当前范围放不下时，自动降级到季度/半年/一年中可放下的范围
            let rangeModeChanged = false;
            try {
                rangeModeChanged = syncHeatmapRangeForLayout();
            } catch (e) {
                console.warn('[mdgo] 同步热力图响应式范围失败:', e);
            }
            if (rangeModeChanged) {
                clearHeatmapAnimationState();
                if (_heatmapLastData) {
                    renderDashHeatmap(_heatmapLastData).catch(e => console.warn('[mdgo] 重建文件热力图失败:', e));
                }
                renderDashAiHeatmap().catch(e => console.warn('[mdgo] 重建 AI 热力图失败:', e));
            }
        }

        async function renderDashAiHeatmap() {
            const heatmapContainer = document.getElementById('ai-sum-heatmap');
            if (!heatmapContainer) return;
            let stats = null;
            // 每次进 dashboard 都重新取统计：后端有 30s 缓存，前端不再长期缓存，
            // 否则 AI 使用后 token 数会一直是上次的旧值（常见为 0）。
            try {
                const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
                if (invoke && currentRootPath) {
                    stats = await invoke('stats_ai_usage', { dirPath: currentRootPath, days: 365 });
                }
            } catch (e) {
                console.warn('[mdgo] AI 用量统计获取失败:', e);
            }
            syncHeatmapRangeForLayout({ initial: true });
            const range = getHeatmapRange();
            const heatmapAnimationsEnabled = range.mode !== 'quarter';
            // 每次渲染重置时钟动画的暂停状态（与贪吃蛇一致）
            _timeShowPaused = false;
            const timeBtn = document.getElementById('timeShowToggleBtn');
            const timeIcon = document.getElementById('timeShow-pause-icon');
            if (timeBtn && timeIcon) {
                timeBtn.disabled = !heatmapAnimationsEnabled;
                timeBtn.title = heatmapAnimationsEnabled ? '暂停时钟热力图动画' : '季度视图不支持时钟热力图动画';
                timeIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
            }
            // 2. 初始化图表（先按固定方格算出元素宽度，再 init）
            const clockCtx = getClockRangeContext(range);
            const calFrame = getFixedCalendarFrame(clockCtx.weekCols);
            heatmapContainer.style.width = calFrame.chartWidth + 'px';
            if (dashboardCharts.aiHeatmapChart) dashboardCharts.aiHeatmapChart.dispose();
            dashboardCharts.aiHeatmapChart = echarts.init(heatmapContainer);
            const heatmapChart = dashboardCharts.aiHeatmapChart;

            const CALENDAR_CELL = 20;
            const callByDate = new Map(stats ? stats.daily.map(d => [d.date, d.ai_calls]) : []);
            const tokenByDate = new Map(stats ? stats.daily.map(d => [d.date, d.tokens]) : []);
            const msgByDate = new Map(stats ? stats.daily.map(d => [d.date, d.messages]) : []);

            // 与文件热力图共享同一时间范围：季度 = 最近 3 个月，半年 = 最近 6 个月，一年 = 当前自然年
            const rangeStartKey = formatDateKey(range.start);
            const rangeEndKey = formatDateKey(range.end);
            const heatmapDataArr = [];
            for (let d = new Date(range.start); d <= range.end; d.setDate(d.getDate() + 1)) {
                const dateStr = formatDateKey(d);
                heatmapDataArr.push([dateStr, callByDate.get(dateStr) || 0]);
            }

            const option = {
                tooltip: {
                    position: makeViewportAwareTooltipPosition(heatmapContainer),
                    formatter: function (params) {
                        const dateStr = params.value[0];
                        const count = params.value[1] || 0;

                        // 时钟层（series[1]）像素：仅在时钟系列上触发该提示，避免误判真实 AI 调用=1000 的天
                        if (params.seriesIndex === 1) {
                            return `<div style="font-weight:500;font-size:0.8125rem;">⏰ 动态时钟像素</div>`;
                        }

                        const tokens = tokenByDate.get(dateStr) || 0;
                        const msgs = msgByDate.get(dateStr) || 0;
                        const weekDays = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
                        const weekDay = weekDays[new Date(dateStr).getDay()];
                        const tokensText = typeof formatTokenCount === 'function'
                            ? formatTokenCount(tokens)
                            : Number(tokens).toLocaleString('en-US');
                        return `<div style="font-weight:500;margin-bottom:0.125rem;font-size:0.8125rem;">📅 ${dateStr} (${weekDay})</div>` +
                            `<div style="font-size:0.8125rem;line-height:1.7;">🤖 AI 调用 <b>${count}</b> 次<br>💬 对话消息 <b>${msgs}</b> 条<br>🪙 Token <b>${tokensText}</b></div>`;
                    }
                },
                visualMap: {
                    min: 0,
                    max: heatmapDataArr.length > 0 ? Math.max(...heatmapDataArr.map(d => d[1])) : 10,
                    type: 'piecewise',
                    splitNumber: 6,
                    calculable: true,
                    show: false,
                    // 关键：只控制 seriesIndex 0 (底层数据)，不影响时钟图层
                    seriesIndex: 0,
                    pieces: [
                        { value: 0, color: '#ebedf0' },
                        { gte: 0, lt: 3, color: '#c8e6c9' },
                        { gte: 3, lt: 7, color: '#a5d6a7' },
                        { gte: 7, lt: 15, color: '#81c784' },
                        { gte: 15, lt: 20, color: '#66bb6a' },
                        { gte: 20, lt: 25, color: '#43a047' },
                        { gte: 25, color: '#2e7d32' }
                    ]
                },
                calendar: {
                    // 宽度 = 列数 × 正方形边长（固定），整体水平居中；高度 = 7 × 边长
                    top: HEATMAP_CAL_TOP,
                    left: calFrame.left,
                    width: calFrame.width,
                    height: calFrame.height,
                    cellSize: [CALENDAR_CELL, CALENDAR_CELL],
                    itemStyle: {
                        borderRadius: 4,
                        borderWidth: 3,
                        borderColor: 'transparent',
                        backgroundColor: 'transparent'
                    },
                    splitLine: { show: false },
                    // 半年 → [起始月1日, 当前月最后一天]；一年 → 当前自然年
                    range: range.mode === 'year' ? range.year : [rangeStartKey, rangeEndKey],
                    yearLabel: { show: false },
                    monthLabel: { color: '#666', fontSize: 10 },
                    dayLabel: {
                        color: '#666',
                        fontSize: 9,
                        firstDay: 1,
                        nameMap: ['周日', '周一', '周二', '周三', '周四', '周五', '周六']
                    }
                },
                series: [
                    {
                        // 图层 1: 原始 AI 用量热力图
                        type: 'heatmap',
                        coordinateSystem: 'calendar',
                        data: heatmapDataArr,
                        itemStyle: {
                            borderRadius: 4,
                            borderWidth: 0
                        },
                        emphasis: {
                            itemStyle: {
                                borderWidth: 5,
                                shadowBlur: 5,
                                color: 'orange',
                                shadowColor: 'rgba(111, 108, 108, 0.25)'
                            }
                        }
                    },
                    {
                        // 图层 2: 动态时钟热力图
                        type: 'heatmap',
                        coordinateSystem: 'calendar',
                        data: heatmapAnimationsEnabled ? getClockHeatmapData(clockCtx) : [], // 季度视图不启用时钟动画
                        itemStyle: {
                            color: 'RGB(204,204,255)', // 更浅的紫色
                            shadowBlur: 3,
                            shadowColor: 'RGB(204,204,255, 0.4)', // 半透明的浅紫色阴影
                            borderRadius: 4
                        },
                        z: 10, // 提高层级，确保在 AI 数据上方
                        silent: true // 不响应鼠标事件，防止干扰 tooltip
                    }
                ]
            };

            heatmapChart.setOption(option);
            const timeDisplay = dashboardContainer.querySelector('#dashboard-time');

            // 3. 开启时钟动画定时器
            function clearClockTimer() {
                TimerManager.set('dashboardTime', () => {
                    if (!isIdle()) {
                        todoUpdateModalTime(timeDisplay);
                    }
                }, 1000);
                if (window._heatmapClockTimer) clearInterval(window._heatmapClockTimer);
            }
            function setClockTimer() {
                clearClockTimer();
                TimerManager.clear('dashboardTime');
                todoUpdateDay(timeDisplay);
                window._heatmapClockTimer = setInterval(() => {
                    if (heatmapChart && !heatmapChart.isDisposed()) {
                        // 每秒只更新 series[1] 的数据（半年视图为 时:分，一年视图为 时:分:秒）
                        heatmapChart.setOption({
                            series: [{}, { data: getClockHeatmapData(clockCtx) }]
                        });
                    } else {
                        clearInterval(window._heatmapClockTimer);
                    }
                }, 1000);
            }
            if (heatmapAnimationsEnabled) {
                setClockTimer();
            } else {
                // 季度视图只展示 3 个月，不启用时钟动画
                if (window._heatmapClockTimer) { clearInterval(window._heatmapClockTimer); window._heatmapClockTimer = null; }
                TimerManager.clear('dashboardTime');
                if (timeDisplay) todoUpdateDay(timeDisplay);
            }

            function _scheduleAutoPause() {
                if (_timeShowAutoPauseTimer) clearTimeout(_timeShowAutoPauseTimer);
                _timeShowAutoPauseTimer = setTimeout(() => {
                    if (!_timeShowPaused) {
                        _timeShowPaused = true;
                        clearClockTimer();
                        const btn = document.getElementById('timeShowToggleBtn');
                        const pauseIcon = document.getElementById('timeShow-pause-icon');
                        if (btn) { pauseIcon.innerHTML = '<path d="M8 5v14l11-7z"/>'; btn.title = '继续时钟热力图动画'; }
                        heatmapChart.setOption({
                            series: [{}, { data: [] }]
                        });
                    }
                    _timeShowAutoPauseTimer = null;
                }, 30000);
            }
            if (heatmapAnimationsEnabled) _scheduleAutoPause();

            // 暴露点击方法供 HTML onclick 调用（按钮已通过 onclick="toggleSnake()" 绑定）
            window.toggleTimeShowGame = () => {
                if (_heatmapRangeMode === 'quarter') return;
                const btn = document.getElementById('timeShowToggleBtn');
                const pauseIcon = document.getElementById('timeShow-pause-icon');
                if (!btn || !pauseIcon) return;
                _timeShowPaused = !_timeShowPaused;
                if (_timeShowPaused) {
                    clearClockTimer();
                    pauseIcon.innerHTML = '<path d="M8 5v14l11-7z"/>';
                    btn.title = '继续时钟热力图动画';
                    heatmapChart.setOption({
                        series: [{}, { data: [] }]
                    });
                    if (_timeShowAutoPauseTimer) { clearTimeout(_timeShowAutoPauseTimer); _timeShowAutoPauseTimer = null; }
                } else {
                    // 恢复：立即重绘时钟像素（不等下一秒）
                    setClockTimer();
                    heatmapChart.setOption({
                        series: [{}, { data: getClockHeatmapData(clockCtx) }]
                    });
                    pauseIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
                    btn.title = '暂停时钟热力图动画';
                }
            };
        }

    // 兼容层：拆分前这些函数是 main 的全局函数，保留原入口避免回归
    window.renderDashboardLight = renderDashboardLight;
    window.renderFileSumPanel = renderFileSumPanel;
    window.renderFileSumGauge = renderFileSumGauge;
    window.updateDataBar = updateDataBar;
    window.formatDuration = formatDuration;
    window.formatMs = formatMs;
    window.renderDashStats = renderDashStats;
    window.makeViewportAwareTooltipPosition = makeViewportAwareTooltipPosition;
    window.renderDashHeatmap = renderDashHeatmap;
    window.renderDashActivity = renderDashActivity;
    window.renderDashCharts = renderDashCharts;
    window.resizeDashboardCharts = resizeDashboardCharts;
    window.renderDashAiHeatmap = renderDashAiHeatmap;
    // 热力图时间范围切换（标题栏右侧按钮 onclick 调用）
    window.setHeatmapRange = setHeatmapRange;

    window.MdDashboardCharts = { renderLight: renderDashboardLight, renderStats: renderDashStats, renderCharts: renderDashCharts, renderAiHeatmap: renderDashAiHeatmap, setHeatmapRange: setHeatmapRange, resize: resizeDashboardCharts };
})();
