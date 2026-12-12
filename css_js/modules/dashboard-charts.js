/**
 * dashboard-charts.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdDashboardCharts 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        async function renderDashboardLight(param = null) {
            let data = {
                "stats": {
                    "total_files": 0,
                    "total_folders": 0,
                    "total_size_bytes": 0,
                    "total_size_str": ""
                },
                "files": [],
                "folderTree": {}
            };
            if (!param || !isEmpty(param)) data = param;
            _currentDirTotalBytes = data.stats.total_size_bytes;
            // 单次遍历完成所有数据处理 (stats + heatmap + 活动列表预排序)
            const stats = await renderDashStats();
            // 更新统计卡片 (轻量操作,同步)
            const { todayEdit, deletedCount, sortedByMtimeTop10 } = stats;
            const viewData = loadViewData();
            const todayMs = new Date().setHours(0, 0, 0, 0);
            document.getElementById('todayViewCount').innerText = viewData.sumList.filter(r => r.lastViewTime >= todayMs).length;
            document.getElementById('totalFiles').innerText = data.stats.total_files;
            document.getElementById('totalFolders').innerText = data.stats.total_folders;
            document.getElementById('totalSpace').innerText = data.stats.total_size_str;
            document.getElementById('todayEdit').innerText = todayEdit;
            document.getElementById('deletedCount').innerText = deletedCount;
            const todayDuration_ = viewData.sumList
                .filter(r => r.lastViewTime >= todayMs)
                .reduce((sum, r) => sum + (r.durationMs || 0), 0);
            const todayMinutes_ = Math.floor(todayDuration_ / 60000);
            document.getElementById('todayDurationStat').innerText = todayMinutes_ + ' 分钟';
            // 构建热力图数据 (从 stats 中直接取，无需二次遍历)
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
                renderFileSumPanel(data, fileTypeCounts),
                renderDashHeatmap(heatmapData),
                renderDashAiHeatmap(),
                renderDashActivity(sortedByMtimeTop10, viewData),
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
            let todayEdit = 0;
            const monthData = {};
            const monthCreateTrend = {};
            const year = new Date().getFullYear();
            const typeMap = {};
            const extMap = {};
            const docExtMap = {};
            const filesByDateTop10 = {};
            const heatmapFilesByDate = {};       // 热力图用：全量文件，不过滤 mdgo_trash
            const heatmapMonthData = {};         // 热力图用：monthData（不含 deleted）
            const heatmapCountByDate = {};       // 热力图用：完整日期(YYYY-MM-DD)计数（不含 deleted），支持跨年半年视图
            const dirFileCountMap = {};          // treemap 数量图用：目录→文件计数
            let deletedCount = 0;
            let docCount = 0, codeCount = 0, imgCount = 0;  // 性能面板用: isDoc/isCode/isImage 分类
            const fileSizeRangeMap = { '0-1KB': 0, '1-10KB': 0, '10-100KB': 0, '100KB-1MB': 0, '1-10MB': 0, '10MB+': 0 };
            const BATCH = 3000;
            const DAY_MS = 86400000; // 1000 * 60 * 60 * 24
            const todayStart = new Date().setHours(0, 0, 0, 0);
            const tomorrowStart = todayStart + DAY_MS;

            const allFilesList = getScanFileList();
            for (let i = 0; i < allFilesList.length; i++) {
                const f = allFilesList[i];
                // ===== 统一反序列化，避免重复 new Date(x * 1000) =====
                const createTs = f.ctime * 1000;
                const editTs = f.mtime * 1000;
                const createDate = new Date(createTs);
                const isDeleteFolder = isInDeletedDir(f.path);

                // ===== 日期 Key 统一构建，复用于 stats + heatmap =====
                const cYear = createDate.getFullYear();
                const cMonth = createDate.getMonth() + 1;
                const cDay = createDate.getDate();
                const createDateKey = `${cYear}-${String(cMonth).padStart(2, '0')}-${String(cDay).padStart(2, '0')}`;

                // --- stats: filesByDate (top10, 含 mdgo_trash) ---
                if (!filesByDateTop10[createDateKey]) filesByDateTop10[createDateKey] = [];
                filesByDateTop10[createDateKey].push(f);

                // --- heatmap: filesByDate (全量, 含 mdgo_trash) ---
                if (!heatmapFilesByDate[createDateKey]) heatmapFilesByDate[createDateKey] = [];
                heatmapFilesByDate[createDateKey].push(f);

                // mdgo_trash 文件：只算热力图，跳过类型/大小/统计等
                if (isDeleteFolder) {
                    deletedCount++;
                    if (i > 0 && i % BATCH === 0) await yieldToMain();
                    continue; // 跳过 typeMap/extMap/size/trend/dirCount 等非 mdgo_trash 统计
                }

                // 今日编辑/新增：时间戳比较比 toDateString 快 3-5 倍
                if (editTs >= todayStart && editTs < tomorrowStart) todayEdit++;

                // 热力图：按完整日期累计新增量（半年视图可跨年取数）
                heatmapCountByDate[createDateKey] = (heatmapCountByDate[createDateKey] || 0) + 1;

                // 今年数据：按日/月统计新增量
                if (cYear === year) {
                    const dateStr = `${cMonth}-${cDay}`;
                    monthData[dateStr] = (monthData[dateStr] || 0) + 1;
                    heatmapMonthData[dateStr] = (heatmapMonthData[dateStr] || 0) + 1;
                    const monthKey = `${cYear}-${String(cMonth).padStart(2, '0')}`;
                    monthCreateTrend[monthKey] = (monthCreateTrend[monthKey] || 0) + 1;
                }

                // 文件类型/后缀统计
                if (f.file_type) typeMap[f.file_type] = (typeMap[f.file_type] || 0) + 1;
                if (f.ext) extMap[f.ext] = (extMap[f.ext] || 0) + 1;

                // 文件大小分布
                const size = f.size || 0;
                if (size < 1024) fileSizeRangeMap['0-1KB']++;
                else if (size < 10240) fileSizeRangeMap['1-10KB']++;
                else if (size < 102400) fileSizeRangeMap['10-100KB']++;
                else if (size < 1048576) fileSizeRangeMap['100KB-1MB']++;
                else if (size < 10485760) fileSizeRangeMap['1-10MB']++;
                else fileSizeRangeMap['10MB+']++;

                // treemap 用：目录 → 文件数
                const lastSlash = f.path.lastIndexOf(SLASH);
                const dir = lastSlash >= 0 ? f.path.substring(0, lastSlash) : '';
                dirFileCountMap[dir] = (dirFileCountMap[dir] || 0) + 1;

                // 性能面板：文档/代码/图片分类计数
                const extLower = (f.ext || '').toLowerCase();
                if (isDoc(extLower)) {
                    docCount++;
                    docExtMap[f.ext] = (docExtMap[f.ext] || 0) + 1;
                } else if (isCode(extLower)) codeCount++;
                else if (isImage(extLower)) imgCount++;

                // 每批让出主线程
                if (i > 0 && i % BATCH === 0) await yieldToMain();
            }

            // 后处理：filesByDateTop10 排序截断
            Object.keys(filesByDateTop10).forEach(dateKey => {
                filesByDateTop10[dateKey].sort((a, b) => b.ctime - a.ctime);
                filesByDateTop10[dateKey] = filesByDateTop10[dateKey].slice(0, 10);
            });

            // 后处理：线性扫描取 Top10（O(n)，避免全排序）
            let top10 = [];
            for (let i = 0; i < allFilesList.length; i++) {
                const f = allFilesList[i];
                const mtime = f.mtime;
                if (top10.length < 10) {
                    top10.push(f);
                    top10.sort((a, b) => b.mtime - a.mtime);
                } else if (mtime > top10[9].mtime) {
                    top10[9] = f;
                    top10.sort((a, b) => b.mtime - a.mtime);
                }
            }
            const sortedByMtimeTop10 = top10.map(f => ({ time: f.mtime * 1000, name: f.name, path: f.path }));

            return {
                todayEdit, deletedCount,
                monthData, monthCreateTrend, year,
                typeMap, extMap, docExtMap,
                filesByDateTop10, fileSizeRangeMap,
                // 热力图数据
                heatmapMonthData, heatmapFilesByDate, heatmapCountByDate,
                // treemap 数量图数据
                dirFileCountMap,
                // 活动列表预排序数据
                sortedByMtimeTop10,
                // 性能面板文件分类计数
                docCount, codeCount, imgCount
            };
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

        // ===== 热力图时间范围（半年 / 一年） =====
        const HEATMAP_HALF_MONTHS = 6;          // 「半年」视图展示的月份数（含当前月）
        const MS_PER_DAY = 86400000;
        const HEATMAP_SNAKE_FIXED_LEN = 6;      // 贪吃蛇初始节数
        const HEATMAP_SNAKE_SPEED = 200;        // 贪吃蛇移动间隔(ms)
        const HEATMAP_CAL_LEFT = 35;            // 日历左侧星期标签留白
        const HEATMAP_CAL_RIGHT = 1;            // 日历右侧留白
        const HEATMAP_CAL_TOP = 20;
        const HEATMAP_CELL_SIZE = 17.05;        // 正方形小方格固定边长(px)：与 Git 提交前一年视图格宽(约17.06px)一致
        const HEATMAP_CHART_PADDING_X = 10;     // .file-sum-heatmap 左右 padding(5px×2)，算元素宽度用
        let _heatmapRangeMode = 'half';         // 'half' = 最近半年（默认） | 'year' = 全年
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

        /** 当前热力图时间范围：半年 = 当前月 + 往前推 5 个月（共 6 个月，如 1 月 → 8、9、10、11、12、1 月）；一年 = 当前自然年 12 个月 */
        function getHeatmapRange() {
            const now = new Date();
            const year = now.getFullYear();
            if (_heatmapRangeMode === 'year') {
                return { mode: 'year', year: year, start: new Date(year, 0, 1), end: new Date(year, 11, 31) };
            }
            const start = new Date(year, now.getMonth() - (HEATMAP_HALF_MONTHS - 1), 1);
            const end = new Date(year, now.getMonth() + 1, 0);
            return { mode: 'half', year: year, start: start, end: end };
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

        /** 同步右上角「半年 / 一年」切换按钮的选中态 */
        function updateHeatmapRangeSwitch() {
            const halfBtn = document.getElementById('heatmapRangeHalf');
            const yearBtn = document.getElementById('heatmapRangeYear');
            if (halfBtn) {
                halfBtn.classList.toggle('is-active', _heatmapRangeMode === 'half');
                halfBtn.setAttribute('aria-pressed', _heatmapRangeMode === 'half' ? 'true' : 'false');
            }
            if (yearBtn) {
                yearBtn.classList.toggle('is-active', _heatmapRangeMode === 'year');
                yearBtn.setAttribute('aria-pressed', _heatmapRangeMode === 'year' ? 'true' : 'false');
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

        /** 切换热力图时间范围：重建两张热力图（贪吃蛇 / 时钟动画按新范围重新初始化） */
        function setHeatmapRange(mode) {
            if (mode !== 'half' && mode !== 'year') return;
            if (_heatmapRangeMode === mode) return;
            _heatmapRangeMode = mode;
            updateHeatmapRangeSwitch();
            // 停掉旧范围下的动画与自动暂停计时器，重绘时会重新建立
            TimerManager.clear('snakeGame');
            if (_snakeAutoPauseTimer) { clearTimeout(_snakeAutoPauseTimer); _snakeAutoPauseTimer = null; }
            if (_timeShowAutoPauseTimer) { clearTimeout(_timeShowAutoPauseTimer); _timeShowAutoPauseTimer = null; }
            if (window._heatmapClockTimer) { clearInterval(window._heatmapClockTimer); window._heatmapClockTimer = null; }
            if (_heatmapLastData) renderDashHeatmap(_heatmapLastData);
            renderDashAiHeatmap().catch(e => console.warn('[mdgo] 切换热力图范围失败:', e));
        }

        async function renderDashHeatmap(heatmapData) {
            // 每次渲染重置贪吃蛇暂停状态
            _snakePaused = false;
            _heatmapLastData = heatmapData;
            updateHeatmapRangeSwitch();
            const snakeBtn = document.getElementById('snakeToggleBtn');
            const snakeIcon = document.getElementById('snake-pause-icon');
            if (snakeBtn && snakeIcon) {
                snakeIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
                snakeBtn.title = '暂停贪吃蛇动画';
            }
            const { filesByDate } = heatmapData;
            const monthData = heatmapData.monthData || {};
            const countByDate = heatmapData.countByDate || null;
            const range = getHeatmapRange();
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
                        const dayFileCount = dayFiles.length;
                        if (dayFileCount > 0) {
                            content += `<div style="border-top:1px solid #eee; padding-top:0.2rem; margin-top:0.2rem;font-weight:500;">`;
                            dayFiles.sort((a, b) => b.ctime - a.ctime).slice(0, 10).forEach(f => {
                                const t = new Date(f.ctime * 1000);
                                const ts = `${String(t.getHours()).padStart(2, '0')}:${String(t.getMinutes()).padStart(2, '0')}`;
                                content += `<div style="font-size:0.75rem;white-space:nowrap; overflow:hidden; text-overflow:ellipsis; max-width:12.5rem;" title="${f.name}">📄 ${f.name} <span style="color:var(--t3);">${ts}</span></div>`;
                            });
                            if (dayFileCount > 10) {
                                content += `<div style="font-size:0.75rem;">♻️ 还有 ${dayFileCount - 10} 个文件</div>`;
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
            renderSnake();
            TimerManager.set('snakeGame', tick, SPEED);
            // 每分钟检查一次是否跨月（跨月时按新的“当前月”重算 6 个月窗口）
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
            _scheduleAutoPause();

            // 暴露点击方法供 HTML onclick 调用（按钮已通过 onclick="toggleSnake()" 绑定）
            window.toggleSnake = () => {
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
                action: f.action || ''
            }));
            document.getElementById('editList').innerHTML = sortedByMtimeTop10.map(i =>
                `<div class="activity-item" ondblclick="openFileFromPath('${i.path}')">
                    <div class="activity-time" style="width: auto;max-width: 2.5rem;" title="${formatTime(i.time)}">${timeAge(i.time)}</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${i.path}">${i.name}</div>
                    </div>
                </div>`
            ).join('');
            document.getElementById('viewRankList').innerHTML = topViewFiles.map(i =>
                `<div class="activity-item" ondblclick="openFileFromPath('${i.path}')">
                    <div class="activity-time">${i.count}次</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${i.path}">${i.name}</div>
                    </div>
                </div>`
            ).join('');
            document.getElementById('operationList').innerHTML = operationList.map(i =>
                `<div class="activity-item" ondblclick="openFileFromPathAndType('${i.path}','${i.type}',${i.timestamp})">
                    <div class="activity-time" style="width: auto;max-width: 2.5rem;" title="${formatTime(i.time)}">${timeAge(i.time)}</div>
                    <div class="activity-content">
                        <div class="activity-file" title="${i.path}">${i.name}</div>
                    </div>` +
                (i.type ? `<div class="dashboard-tag" style="${i.color ? 'color: ' + i.color + ';' : 'color: var(--todo-event-orange-text);'}">${i.type}${i.action ? ` : ${i.action}` : ''}</div></div>` : `</div>`)
            ).join('');
            renderMarkerDash();
            await yieldToMain();
        }

        async function renderDashCharts(stats, data) {
            const { typeMap, extMap, docExtMap, monthCreateTrend, fileSizeRangeMap } = stats;
            const monthKeys = Object.keys(monthCreateTrend).sort();
            const extRankList = Object.entries(extMap)
                .map(([n, v]) => ({ name: n, value: v }))
                .sort((a, b) => b.value - a.value)
                .slice(0, 20);

            // ===== 轻量图表(前5个): 立即渲染 =====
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
                    id: 'extChart', option: {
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
                            name: '文件尾缀', type: 'pie', radius: ['0%', '70%'], center: ['60%', '50%'],
                            avoidLabelOverlap: false, itemStyle: { borderRadius: 4, borderColor: '#fff', borderWidth: 2 },
                            label: { show: true, position: 'outside', formatter: '{b}\n{c}', fontSize: 10 },
                            emphasis: { label: { show: true, fontSize: 14, fontWeight: 'bold' } },
                            labelLine: { show: true, smooth: true },
                            data: Object.entries(docExtMap)
                                .sort((a, b) => b[1] - a[1])
                                .slice(0, 20)
                                .map(([n, v]) => ({ value: v, name: `${n} (${v})` }))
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
                },
                {
                    id: 'fileSizeChart', option: {
                        tooltip: { trigger: 'item', formatter: '{b}: {c} ({d}%)' },
                        legend: { orient: 'vertical', left: 'left', top: 'middle', textStyle: { fontSize: 11 } },
                        series: [{
                            name: '大小分布', type: 'pie', radius: ['0%', '70%'], center: ['60%', '50%'],
                            label: { show: true, position: 'outside', formatter: '{b}\n{c}', fontSize: 10 },
                            data: Object.entries(fileSizeRangeMap).map(([n, v]) => ({ name: n, value: v }))
                        }]
                    }
                },
                {
                    id: 'extRankChart', option: {
                        tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
                        grid: { left: '4%', right: '4%', bottom: '5%', top: '15%', containLabel: true },
                        xAxis: { type: 'category', data: extRankList.map(i => i.name), axisLabel: { rotate: 45, fontSize: 10 } },
                        yAxis: { type: 'value', name: '文件数' },
                        series: [{
                            name: '数量', type: 'bar', data: extRankList.map(i => i.value),
                            label: { show: true, position: 'top', fontSize: 9 }, barWidth: '60%'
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
                            // 复制其他属性 (剔除 value 和 file_num 防止污染)
                            for (const key in node) {
                                if (key !== 'children' && key !== 'value' && key !== 'file_num') {
                                    countCloned[key] = sizeCloned[key] = node[key];
                                }
                            }
                            countCloned.file_num = sizeCloned.file_num = node.file_num || 0;
                            // 如果有子节点，value 是子节点的总和；如果没有，用自身的 file_num/size
                            countCloned.value = countChildren.length > 0 ? countSum : (node.file_num || 0);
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
                                        (n.size_str ? `<div style="font-size:12px;">📊 大小: ${n.size_str}</div>` : '');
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
                                    return '📦&nbsp;' + escapeHtml(parts.join(SLASH)) + '<br>📊&nbsp;' + info.data.size_str;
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
                                    return '📦&nbsp;' + escapeHtml(parts.join(SLASH)) + '<br>📊&nbsp;' + info.data.file_num;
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
        }

        async function renderDashAiHeatmap() {
            const heatmapContainer = document.getElementById('ai-sum-heatmap');
            if (!heatmapContainer) return;
            // 每次渲染重置时钟动画的暂停状态（与贪吃蛇一致）
            _timeShowPaused = false;
            const timeBtn = document.getElementById('timeShowToggleBtn');
            const timeIcon = document.getElementById('timeShow-pause-icon');
            if (timeBtn && timeIcon) {
                timeIcon.innerHTML = '<path d="M6 4h4v16H6V4zm8 0h4v16h-4V4z" />';
                timeBtn.title = '暂停时钟热力图动画';
            }
            let stats = null;
            // 每次进 dashboard 都重新取统计：后端有 30s 缓存，前端不再长期缓存，
            // 否则 AI 使用后 token 数会一直是上次的旧值（常见为 0）。
            try {
                const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
                if (invoke && currentRootPath) {
                    stats = await invoke('stats_ai_usage', { dirPath: currentRootPath, days: 365 });
                    _statsData = stats;
                }
            } catch (e) {
                console.warn('[mdgo] AI 用量统计获取失败:', e);
            }
            // 2. 初始化图表（先按固定方格算出元素宽度，再 init）
            const range = getHeatmapRange();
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

            // 与文件热力图共享同一时间范围：半年 = 最近 6 个月（默认），一年 = 当前自然年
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
                        return `<div style="font-weight:500;margin-bottom:0.125rem;font-size:0.8125rem;">📅 ${dateStr} (${weekDay})</div>` +
                            `<div style="font-size:0.8125rem;line-height:1.7;">🤖 AI 调用 <b>${count}</b> 次<br>💬 对话消息 <b>${msgs}</b> 条<br>🪙 Token <b>${tokens}</b></div>`;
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
                        { value: 1, color: '#c8e6c9' },
                        { gte: 1, lt: 3, color: '#a5d6a7' },
                        { gte: 3, lt: 8, color: '#81c784' },
                        { gte: 8, lt: 15, color: '#66bb6a' },
                        { gte: 15, lt: 30, color: '#43a047' },
                        { gte: 30, color: '#2e7d32' }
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
                        data: getClockHeatmapData(clockCtx), // 初始时间（半年只显示时:分）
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
            setClockTimer();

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
            _scheduleAutoPause();

            // 暴露点击方法供 HTML onclick 调用（按钮已通过 onclick="toggleSnake()" 绑定）
            window.toggleTimeShowGame = () => {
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
