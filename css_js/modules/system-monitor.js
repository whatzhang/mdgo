/**
 * system-monitor.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdSystemMonitor 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        function initSystemMonitor() {
            closeSystemMonitor();

            const memOption = {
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
                    axisLine: { roundCap: true, lineStyle: { width: 6, color: [[0.5, '#2ea043'], [0.8, '#d97706'], [1, '#dc2626']] } },
                    splitLine: { show: false },
                    axisLabel: { show: false },
                    title: {
                        fontSize: 10,
                        color: '#646a73',
                        fontWeight: 'normal',
                    },
                    anchor: {
                        show: true,
                        showAbove: true,
                        size: 5,
                        itemStyle: {
                            color: '#fff'
                        }
                    },
                    detail: {
                        fontSize: 10,
                        color: '#646a73',
                        fontWeight: 'normal',
                        formatter: '{value}%',
                    },
                    data: [
                        { value: 0.15, name: 'mem', title: { offsetCenter: ['35%', '60%'] }, detail: { offsetCenter: ['40%', '85%'] } },
                        { value: 0.15, name: 'cpu', title: { offsetCenter: ['-35%', '60%'] }, detail: { offsetCenter: ['-40%', '85%'] } },
                    ]
                }]
            };

            // GPU 使用率曲线图（参考磁盘读写速率图表：时间轴折线 + 渐变面积，最多保留 60 个采样点）
            const gpuUsageLineOption = {
                animation: false,
                tooltip: false,
                grid: {
                    left: 5,
                    right: 5,
                    top: 5,
                    bottom: 5
                },
                xAxis: {
                    type: 'time',
                    axisLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false },
                    splitLine: { show: false }
                },
                yAxis: {
                    type: 'value',
                    min: 0,
                    max: 100,
                    interval: 20,
                    splitLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false }
                },
                series: [{
                    name: 'GPU',
                    type: 'line',
                    smooth: true,
                    symbol: 'none',
                    large: true,
                    data: _gpuUsageData,
                    lineStyle: { color: '#a855f7', width: 1.5 },
                    areaStyle: {
                        color: { type: 'linear', x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: 'rgba(168,85,247,0.3)' }, { offset: 1, color: 'rgba(168,85,247,0.0)' }] }
                    }
                }]
            };

            const netOption = {
                animation: false,
                tooltip: false,
                grid: [{
                    left: 5,
                    right: 5,
                    top: 5, height: '50%'
                }, {
                    left: 5,
                    right: 5,
                    bottom: 5, height: '50%'
                }],
                xAxis: [{
                    type: 'time',
                    gridIndex: 0,
                    axisLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false },
                    splitLine: { show: false }
                }, {
                    type: 'time',
                    gridIndex: 1,
                    axisLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false },
                    splitLine: { show: false }
                }],
                yAxis: [
                    {
                        type: 'value',
                        min: 0,
                        interval: 10,
                        gridIndex: 0,
                        splitLine: { show: false },
                        axisLabel: { show: false },
                        axisTick: { show: false }
                    },
                    {
                        type: 'value',
                        min: 0,
                        interval: 10,
                        gridIndex: 1,
                        splitLine: { show: false },
                        axisLabel: { show: false },
                        axisTick: { show: false }
                    }
                ],
                series: [
                    {
                        name: '下载',
                        type: 'line',
                        smooth: true,
                        symbol: 'none',
                        large: true,
                        yAxisIndex: 0,
                        xAxisIndex: 0,
                        data: _netDownloadData,
                        lineStyle: { color: '#0077ff', width: 1.5 },
                        areaStyle: {
                            color: { type: 'linear', x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: 'rgba(0,119,255,0.3)' }, { offset: 1, color: 'rgba(0,119,255,0.0)' }] }
                        }
                    },
                    {
                        name: '上传',
                        type: 'line',
                        smooth: true,
                        symbol: 'none',
                        large: true,
                        yAxisIndex: 1,
                        xAxisIndex: 1,
                        data: _netUploadData,
                        lineStyle: { color: '#f09c00', width: 1.5 },
                        areaStyle: {
                            color: { type: 'linear', x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: 'rgba(240,156,0,0.25)' }, { offset: 1, color: 'rgba(240,156,0,0.0)' }] }
                        }
                    }
                ]
            };

            const diskIOOption = {
                animation: false,
                tooltip: false,
                grid: [{
                    left: 5,
                    right: 5,
                    top: 5, height: '50%'
                }, {
                    left: 5,
                    right: 5,
                    bottom: 5, height: '50%'
                }],
                xAxis: [{
                    type: 'time',
                    gridIndex: 0,
                    axisLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false },
                    splitLine: { show: false }
                }, {
                    type: 'time',
                    gridIndex: 1,
                    axisLine: { show: false },
                    axisLabel: { show: false },
                    axisTick: { show: false },
                    splitLine: { show: false }
                }],
                yAxis: [
                    {
                        type: 'value',
                        min: 0,
                        interval: 10,
                        gridIndex: 0,
                        splitLine: { show: false },
                        axisLabel: { show: false },
                        axisTick: { show: false }
                    },
                    {
                        type: 'value',
                        min: 0,
                        interval: 10,
                        gridIndex: 1,
                        splitLine: { show: false },
                        axisLabel: { show: false },
                        axisTick: { show: false }
                    }
                ],
                series: [
                    {
                        name: '读取',
                        type: 'line',
                        smooth: true,
                        symbol: 'none',
                        large: true,
                        yAxisIndex: 0,
                        xAxisIndex: 0,
                        data: _diskReadData,
                        lineStyle: { color: '#2ea043', width: 1.5 },
                        areaStyle: {
                            color: { type: 'linear', x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: 'rgba(46,160,67,0.3)' }, { offset: 1, color: 'rgba(46,160,67,0.0)' }] }
                        }
                    },
                    {
                        name: '写入',
                        type: 'line',
                        smooth: true,
                        symbol: 'none',
                        large: true,
                        yAxisIndex: 1,
                        xAxisIndex: 1,
                        data: _diskWriteData,
                        lineStyle: { color: '#d97706', width: 1.5 },
                        areaStyle: {
                            color: { type: 'linear', x: 0, y: 0, x2: 0, y2: 1, colorStops: [{ offset: 0, color: 'rgba(217,119,6,0.25)' }, { offset: 1, color: 'rgba(217,119,6,0.0)' }] }
                        }
                    }
                ]
            };

            const memChart = initChart('cpu-memGauge', 'cpu-memGauge');
            memChart.setOption(memOption);
            const netChart = initChart('netChart', 'netChart');
            netChart.setOption(netOption);
            const diskIOChart = initChart('diskIOChart', 'diskIOChart');
            diskIOChart.setOption(diskIOOption);
            const gpuUsageChart = initChart('gpuUsageChart', 'gpuUsageChart');
            gpuUsageChart.setOption(gpuUsageLineOption);

            memChart.resize();
            netChart.resize();
            diskIOChart.resize();
            gpuUsageChart.resize();

            if (!chartsResizeBound) {
                window.addEventListener('resize', resizeDashboardCharts);
                chartsResizeBound = true;
            }
        }

        function _renderSystemInfo(sys) {
            const grid = document.getElementById('systemInfoGrid');
            if (!grid) return;
            const gpus = Array.isArray(sys.gpus) ? sys.gpus : [];
            const key = JSON.stringify([
                sys.os, sys.arch, sys.host_name, sys.kernel,
                sys.cpu_brand, sys.cpu_vendor,
                sys.cpu_physical_cores, sys.cpu_logical_cores,
                gpus.map(g => [g.name, g.vendor, g.vram]),
            ]);
            if (key === _lastSystemInfoJson) return;
            _lastSystemInfoJson = key;

            const gpu0 = gpus[0] || null;
            const esc = escapeHtml;
            const coreText = (sys.cpu_physical_cores != null ? sys.cpu_physical_cores + '物理/' : '') + (sys.cpu_logical_cores || 0) + '逻辑';
            const pairs = [
                ['系统', sys.os || '—'],
                ['架构', sys.arch || '—'],
                ['主机', sys.host_name || '—'],
                ['内核', sys.kernel || '—'],
            ];
            let html = '';
            for (let i = 0; i < pairs.length; i += 2) {
                const a = pairs[i];
                const b = pairs[i + 1];
                html += `<span class="si-k">${esc(a[0])}</span><span class="si-v" title="${esc(a[1])}">${esc(a[1])}</span>`;
                if (b) {
                    html += `<span class="si-k">${esc(b[0])}</span><span class="si-v" title="${esc(b[1])}">${esc(b[1])}</span>`;
                }
            }
            html += `<span class="si-row-full"><span class="si-k">CPU</span><span class="si-v" title="${sys.cpu_brand}">${sys.cpu_brand}</span></span>`;
            html += `<span class="si-row-full"><span class="si-k">GPU</span><span class="si-v" title="${gpu0.name}">${gpu0.name}</span></span>`;
            grid.innerHTML = html;
        }

        function _handleWsMetrics(data) {
            const d = data.data || data;
            if (!d || !d.cpu || !d.network || !_dashboardMetricsActive) return;
            // 系统监控已关闭（离开仪表盘视图）→ 跳过所有 DOM 更新
            const memChart = dashboardCharts['cpu-memGauge'];
            if (!memChart) return;

            memChart.setOption({
                series: [{
                    data: [
                        { value: d.memory.percent, name: 'mem', title: { offsetCenter: ['35%', '60%'] }, detail: { offsetCenter: ['40%', '85%'] } },
                        { value: d.cpu.percent, name: 'cpu', title: { offsetCenter: ['-35%', '60%'] }, detail: { offsetCenter: ['-40%', '85%'] } },
                    ]
                }]
            });

            const usedGB = (d.memory.used / 1073741824).toFixed(1);
            const totalGB = (d.memory.total / 1073741824).toFixed(1);
            const memDetail = document.getElementById('memDetail');
            if (memDetail) memDetail.textContent = d.cpu.core_count + ' 核       ' + usedGB + SLASH + totalGB + ' GB';

            // 系统信息（静态文本，内容变化时才重渲染）
            if (d.system) _renderSystemInfo(d.system);
            // GPU 使用率曲线图：无 GPU 时隐藏整个区块；usage 不可用（-1）时仅显示 N/A
            const gpuUsageChart = dashboardCharts['gpuUsageChart'];
            if (gpuUsageChart) {
                const gpus = d.system && Array.isArray(d.system.gpus) ? d.system.gpus : [];
                const gpuSection = document.getElementById('sysinfoGpuSection');
                if (gpus.length && gpuSection) {
                    // 注意：必须清空内联 display（不能设为 block），否则会覆盖 .sysinfo-gpu 的
                    // display:flex，导致图表容器失去 flex 撑高而塌缩为 0 高度、曲线不显示
                    gpuSection.style.display = '';
                    const g = gpus[0];
                    const usage = (typeof g.usage === 'number' && g.usage >= 0) ? Math.min(g.usage, 100) : -1;
                    // 已用 / 总显存（样式与网络上传下载行一致）
                    const gpuMemUsed = document.getElementById('gpuMemUsed');
                    const gpuMemTotal = document.getElementById('gpuMemTotal');
                    if (gpuMemUsed) gpuMemUsed.textContent = (g.mem_used != null && g.mem_used > 0) ? _wsFormatBytes(g.mem_used) : '—';
                    if (gpuMemTotal) gpuMemTotal.textContent = g.vram > 0 ? _wsFormatBytes(g.vram) : '—';
                    if (usage >= 0) {
                        _gpuUsageData.push([Date.now(), usage]);
                        if (_gpuUsageData.length > _NET_MAX_POINTS) _gpuUsageData.shift();
                        gpuUsageChart.setOption({ series: [{ data: _gpuUsageData }] });
                    }
                    // 区块首次从隐藏变为可见时，图表尺寸为 0，仅此时按实际尺寸重排一次
                    if (!_gpuSectionVisible) {
                        _gpuSectionVisible = true;
                        gpuUsageChart.resize();
                    }
                } else if (gpuSection) {
                    gpuSection.style.display = 'none';
                    _gpuSectionVisible = false;
                }
            }

            const netRecv = document.getElementById('netRecv');
            const netSent = document.getElementById('netSent');
            if (netRecv) netRecv.textContent = _wsFormatBytes(d.network.recv_rate) + '/s';
            if (netSent) netSent.textContent = _wsFormatBytes(d.network.sent_rate) + '/s';
            const diskReadLabel = document.getElementById('diskRead');
            const diskWriteLabel = document.getElementById('diskWrite');
            if (diskReadLabel && d.disk_io) diskReadLabel.textContent = _wsFormatBytes(d.disk_io.read_rate) + '/s';
            if (diskWriteLabel && d.disk_io) diskWriteLabel.textContent = _wsFormatBytes(d.disk_io.write_rate) + '/s';
            // 应用资源（仅 Tauri 模式）
            const appCpuEl = document.getElementById('appCpuPercent');
            const appMemEl = document.getElementById('appMemPercent');
            if (appCpuEl && d.service?.app_cpu_percent !== undefined) appCpuEl.textContent = d.service.app_cpu_percent + '%';
            if (appMemEl && d.service?.app_mem_percent !== undefined) {
                const memSize = _wsFormatBytes(d.service.app_mem_bytes);
                appMemEl.textContent = memSize + ' (' + d.service.app_mem_percent + '%)';
            }
            // 网络折线图实时更新
            const now = Date.now();
            _netDownloadData.push([now, d.network.recv_rate]);
            _netUploadData.push([now, d.network.sent_rate]);
            if (_netDownloadData.length > _NET_MAX_POINTS) {
                _netDownloadData.shift();
                _netUploadData.shift();
            }
            const netChart = dashboardCharts['netChart'];
            if (netChart) {
                netChart.setOption({
                    series: [
                        { data: _netDownloadData },
                        { data: _netUploadData }
                    ]
                });
            }
            // 磁盘 IO 折线图实时更新
            if (d.disk_io) {
                const now = Date.now();
                _diskReadData.push([now, d.disk_io.read_rate]);
                _diskWriteData.push([now, d.disk_io.write_rate]);
                if (_diskReadData.length > _NET_MAX_POINTS) {
                    _diskReadData.shift();
                    _diskWriteData.shift();
                }
                const diskIOChart = dashboardCharts['diskIOChart'];
                if (diskIOChart) {
                    diskIOChart.setOption({
                        series: [
                            { data: _diskReadData },
                            { data: _diskWriteData }
                        ]
                    });
                }
            }
            const diskPct = d.disk.percent;
            const diskBar = document.getElementById('diskBarFill');
            const diskPercent = document.getElementById('diskPercent');
            if (diskBar) {
                diskBar.style.width = diskPct + '%';
                diskBar.className = 'disk-bar-fill' + (diskPct > 90 ? ' critical' : diskPct > 75 ? ' warning' : ' info');
            }
            if (diskPercent) diskPercent.textContent = diskPct + '%';

            const diskNotePct = (_currentDirTotalBytes > 0 && d.disk.total > 0)
                ? Math.min(Math.round((_currentDirTotalBytes / d.disk.total) * 10000) / 100, 100)
                : 0;
            const diskNoteBar = document.getElementById('diskNoteBarFill');
            const diskNotePercent = document.getElementById('diskNotePercent');
            if (diskNoteBar) {
                diskNoteBar.style.width = Math.max(diskNotePct, 3) + '%';
                diskNoteBar.className = 'disk-bar-fill' + (diskNotePct > 90 ? ' critical' : diskNotePct > 75 ? ' warning' : ' info');
            }
            if (diskNotePercent) diskNotePercent.textContent = diskNotePct.toFixed(2) + '%';

            const monitorUptime = document.getElementById('monitorUptime');
            const serviceUptime = document.getElementById('serviceUptime');
            if (monitorUptime) monitorUptime.textContent = '电脑Live: ' + _wsFormatUptime(d.uptime);
            if (serviceUptime) serviceUptime.textContent = '服务Live: ' + _wsFormatUptime(d.service.uptime);

            const pcIp = document.getElementById('pcIp');
            if (pcIp && d.host_ip) pcIp.textContent = d.host_ip;
        }

        function startTauriSystemMonitor() {
            if (!isTauriVisit()) return;
            initSystemMonitor();
            // 先注册事件监听，确保不丢失第一个事件
            if (window.__TAURI__.event) {
                window.__TAURI__.event.listen('system-metrics', (event) => {
                    _handleWsMetrics(event.payload);
                }).then(unlisten => {
                    _tauriMonitorUnlisten = unlisten;
                    // 监听就绪后才启动后台线程
                    window.__TAURI__.core.invoke('start_monitor').catch(e => {
                        console.warn('[TauriMonitor] 启动失败:', e);
                    });
                }).catch(e => {
                    console.warn('[TauriMonitor] 注册事件监听失败:', e);
                });
            }
        }

        function stopTauriSystemMonitor() {
            if (typeof _tauriMonitorUnlisten === 'function') {
                _tauriMonitorUnlisten();
                _tauriMonitorUnlisten = null;
            }
            if (isTauriVisit()) {
                window.__TAURI__.core.invoke('stop_monitor').catch(() => { });
            }
        }

        function closeSystemMonitor() {
            _dashboardMetricsActive = false;
            stopTauriSystemMonitor();
            const memChart = dashboardCharts['cpu-memGauge'];
            if (memChart) {
                memChart.dispose();
                dashboardCharts['cpu-memGauge'] = null;
            }
            const gpuUsageChart = dashboardCharts['gpuUsageChart'];
            if (gpuUsageChart) {
                gpuUsageChart.dispose();
                dashboardCharts['gpuUsageChart'] = null;
            }
            _gpuSectionVisible = false;
            const netChart = dashboardCharts['netChart'];
            if (netChart) {
                netChart.dispose();
                dashboardCharts['netChart'] = null;
            }
            const diskIOChart = dashboardCharts['diskIOChart'];
            if (diskIOChart) {
                diskIOChart.dispose();
                dashboardCharts['diskIOChart'] = null;
            }
        }

    // 兼容层：原 main 全局入口
    window.initSystemMonitor = initSystemMonitor;
    window._renderSystemInfo = _renderSystemInfo;
    window._handleWsMetrics = _handleWsMetrics;
    window.startTauriSystemMonitor = startTauriSystemMonitor;
    window.stopTauriSystemMonitor = stopTauriSystemMonitor;
    window.closeSystemMonitor = closeSystemMonitor;

    window.MdSystemMonitor = { init: initSystemMonitor, start: startTauriSystemMonitor, stop: stopTauriSystemMonitor, close: closeSystemMonitor };
})();
