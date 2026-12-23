/**
 * knowledge-dashboard.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdKnowledgeDashboard 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        async function openKnowledgeBase() {
            await switchToView(knowledgeContainer, 'flex');
            const loading = document.getElementById('knowledge-container-loading');
            const main = document.getElementById('knowledge-main');
            loading.style.display = 'flex';
            main.style.display = 'none';
            try{
                refreshKnowledgeStatus();
            }finally{
                loading.style.display = 'none';
                main.style.display = 'flex';
            }
        }

        async function refreshKnowledgeStatus() {
            // 同步文件监听开关状态
            const watcherCb = document.getElementById('kb-watcher-checkbox');
            if (watcherCb) watcherCb.checked = safeLocalStorageGet('KB_WATCHER_ENABLED') === 'true';
            // 同步代码文件索引开关状态（默认关）
            const codeIndexCb = document.getElementById('kb-code-index-checkbox');
            if (codeIndexCb) codeIndexCb.checked = safeLocalStorageGet('KB_CODE_INDEX_ENABLED') === 'true';

            const dirHandle = getRootHandle();
            const statusText = document.getElementById('kb-status-text');
            const statusDot = document.getElementById('kb-status-dot');
            const emptyMsg = document.getElementById('kb-empty-msg');
            const dashboardContent = document.getElementById('kb-dashboard-content');
            const indexSel = document.getElementById('kb-index-select');
            const statsRow1 = document.getElementById('kb-stats-row1');

            const path = getDirPath(dirHandle);
            indexSel.disabled = false;
            // 仅 Tauri 模式下可用
            if (typeof window.__TAURI__ === 'undefined') {
                statusDot.className = 'kb-status-dot';
                statusText.textContent = '仅 Tauri 模式支持';
                if (statsRow1) statsRow1.style.display = 'none';
                if (dashboardContent) dashboardContent.style.display = 'none';
                indexSel.disabled = true;
                return;
            }
            try {
                const [kbStatus, chatStats, aiStats, scanData, embInfo, skillMetrics, bmStats, skill, mcp, ghsStats, inlineSuggestStats] = await Promise.all([
                    window.__TAURI__.core.invoke('kb_status', { dirPath: path }),
                    window.__TAURI__.core.invoke('kb_chat_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('ai_history_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_dashboard_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_embedding_info').catch(() => null),
                    window.__TAURI__.core.invoke('skill_metrics', { dirPath: path }).catch(() => null),
                    window.__mdgoBookmark.bookmarkStat(path).catch(() => null),
                    window.__TAURI__.core.invoke('kb_skill', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_mcp', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('githubstars_stat', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('inline_suggest_stats', { dirPath: path }).catch(() => null),
                ]);
                if (kbStatus && kbStatus.vector_count > 0) {
                    statusDot.className = 'kb-status-dot ready';
                    const dateStr = kbStatus.indexed_at ? new Date(kbStatus.indexed_at).toLocaleString() : '';
                    statusText.textContent = `已索引 (${dateStr})`;
                    // 收尾后台任务（Lance 碎片整理 + IVF 向量索引）：索引已可检索，
                    // 只是"整理中"，不能显示成"未完成"（与 building 语义区分）。
                    if (kbStatus.maintaining) {
                        statusText.textContent += ' · 后台整理中（检索可正常使用）';
                    }
                    // Plan B v2 / Phase 0C（§7.2 F5）：**按类型失效**的操作入口。
                    // 先清掉上一轮留下的按钮，避免刷新后重复堆叠。
                    const _oldStaleActions = document.getElementById('kb-stale-actions');
                    if (_oldStaleActions) _oldStaleActions.remove();
                    if (kbStatus.stale) {
                        // 区分两种 stale，避免把"转换器换代"误报成"分块参数变更"：
                        //   stale_kinds 非空 → 具体哪些 source_kind 的转换器变了（可只重建这些）
                        //   为空           → 全局分块参数版本变更（只能全量重建）
                        const staleKinds = Array.isArray(kbStatus.stale_kinds) ? kbStatus.stale_kinds : [];
                        statusDot.className = 'kb-status-dot error';
                        if (staleKinds.length) {
                            statusText.textContent += ` ⚠️ 以下类型的转换器已更新，需重建索引：${staleKinds.join('、')}`;
                        } else {
                            statusText.textContent += ' ⚠️ 分块参数已变更，请重建索引';
                        }
                        renderStaleActions(staleKinds);
                    }
                    if (emptyMsg) emptyMsg.style.display = 'none';
                    if (dashboardContent) dashboardContent.style.display = '';

                    document.getElementById('kb-stat-files').textContent = kbStatus.file_count || 0;
                    document.getElementById('kb-stat-chunks').textContent = kbStatus.chunk_count || 0;
                    document.getElementById('kb-stat-vectors').textContent = kbStatus.vector_count || 0;
                    document.getElementById('kb-stat-storage').textContent = scanData?.storage_size || 0;

                    if (statsRow1) statsRow1.style.display = '';

                    document.getElementById('kb-stat-sessions').textContent = chatStats?.session_count ?? 0;
                    document.getElementById('kb-stat-messages').textContent = chatStats?.message_count ?? 0;
                    document.getElementById('kb-stat-ai-ops').textContent = aiStats?.total_count ?? 0;

                    const totalFiles = ((await window.__mdgoHost.scanStatus(false)) || {}).totalFiles || 0;
                    const unindexed = Math.max(0, totalFiles - (kbStatus.file_count || 0));
                    document.getElementById('kb-stat-unindexed').textContent = unindexed;

                    // 书签 / skill / MCP：混合图形（环形进度 + 分段条 + 状态条），见 renderDistributionCards
                    renderDistributionCards(bmStats, skill, mcp, ghsStats);

                    renderTypeDistribution(scanData?.type_distribution);
                    renderHealthDetails(kbStatus, scanData);
                    renderVectorInfo(kbStatus, embInfo);
                    renderAIStats(aiStats);
                } else {
                    statusDot.className = 'kb-status-dot';
                    statusText.textContent = '尚未索引';
                    if (statsRow1) statsRow1.style.display = 'none';
                    if (dashboardContent) dashboardContent.style.display = 'none';
                    if (emptyMsg) {
                        emptyMsg.style.display = '';
                        const btn = emptyMsg.querySelector('button');
                        if (btn) btn.style.display = '';
                    }
                }
                // 技能执行统计与知识库索引状态无关，无条件渲染
                renderSkillMetrics(skillMetrics);
                // AI 内联建议交互统计（元数据入库，跨会话；同样与索引状态无关）
                renderInlineSuggestStats(inlineSuggestStats);
                // AI 节点补全统计（思维导图 / 大纲，独立卡片）
                renderNodeCompletionStats(inlineSuggestStats);
            } catch (e) {
                console.warn('知识库面板加载失败:', e);
                statusDot.className = 'kb-status-dot error';
                statusText.textContent = '加载失败';
            }
        }

        function renderDistributionCards(bmStats, skill, mcp, ghsStats) {
            renderBookmarkRing(bmStats);
            renderSkillScopeBars(skill);
            renderMcpStatusBar(mcp);
            renderGithubStarsRing(ghsStats);
        }

        function renderGithubStarsRing(ghs) {
            const body = document.getElementById('kb-ghs-body');
            if (!body) return;
            const total = Number(ghs?.total || 0);
            const ready = Number(ghs?.ready || 0);
            const pending = Number(ghs?.pending || 0);
            const failed = Number(ghs?.failed || 0);
            const archived = Number(ghs?.archived || 0);

            const totalEl = document.getElementById('kb-ghs-total');
            if (totalEl) totalEl.textContent = total ? `共 ${total} 个` : '';

            if (!total) {
                body.innerHTML = '<div class="kb-dist-empty">暂无星标仓库</div>';
                return;
            }

            const pct = Math.max(0, Math.min(100, Math.round((ready / total) * 100)));
            const facts = [
                ['#16a34a', '已入库', ready],
                ['#ea580c', '待整理', pending],
                ['#dc2626', '富化失败', failed],
                ['#94a3b8', '已归档', archived],
            ].map(([color, label, n]) =>
                `<div><i class="kb-dot" style="background:${color}"></i>${label}<b>${n}</b></div>`
            ).join('');

            body.innerHTML = `
                <div class="kb-dist">
                    <div class="kb-ring" title="已入库 ${ready} / 共 ${total}（${pct}%）"
                        style="background: conic-gradient(#16a34a 0% ${pct}%, #e8ecf1 ${pct}% 100%);">
                        <div class="kb-ring-hole"><b>${pct}%</b><em>已入库</em></div>
                    </div>
                    <div class="kb-dist-facts">${facts}</div>
                </div>`;
        }

        function renderBookmarkRing(bm) {
            const body = document.getElementById('kb-bm-body');
            if (!body) return;
            const total = Number(bm?.total || 0);
            const ready = Number(bm?.ready || 0);
            const pending = Number(bm?.pending || 0);
            const failed = Number(bm?.failed || 0);
            const dead = Number(bm?.dead || 0);

            const totalEl = document.getElementById('kb-bm-total');
            if (totalEl) totalEl.textContent = total ? `共 ${total} 条` : '';

            if (!total) {
                body.innerHTML = '<div class="kb-dist-empty">暂无书签数据</div>';
                return;
            }

            const pct = Math.max(0, Math.min(100, Math.round((ready / total) * 100)));
            const facts = [
                ['#16a34a', '已解析', ready],
                ['#ea580c', '未解析', pending],
                ['#dc2626', '失败', failed],
                ['#94a3b8', '死链（标记）', dead],
            ].map(([color, label, n]) =>
                `<div><i class="kb-dot" style="background:${color}"></i>${label}<b>${n}</b></div>`
            ).join('');

            body.innerHTML = `
                <div class="kb-dist">
                    <div class="kb-ring" title="已解析 ${ready} / 共 ${total}（${pct}%）"
                        style="background: conic-gradient(#16a34a 0% ${pct}%, #e8ecf1 ${pct}% 100%);">
                        <div class="kb-ring-hole"><b>${pct}%</b><em>已解析</em></div>
                    </div>
                    <div class="kb-dist-facts">${facts}</div>
                </div>`;
        }

        function renderSkillScopeBars(skill) {
            const body = document.getElementById('kb-skill-body');
            if (!body) return;
            const total = Number(skill?.total || 0);

            const totalEl = document.getElementById('kb-skill-total');
            if (totalEl) totalEl.textContent = total ? `共 ${total} 个` : '';

            if (!total) {
                body.innerHTML = '<div class="kb-dist-empty">暂无技能</div>';
                return;
            }

            // per-scope 启用数由后端 `SkillStats.{scope}_enabled` 提供；旧后端缺字段时退化为整段启用。
            const scopes = [
                {
                    label: '系统',
                    count: Number(skill?.system_count || 0),
                    enabled: Number(skill?.system_enabled ?? skill?.system_count ?? 0),
                    color: '#7c3aed',
                },
                {
                    label: '全局',
                    count: Number(skill?.global_count || 0),
                    enabled: Number(skill?.global_enabled ?? skill?.global_count ?? 0),
                    color: '#ea580c',
                },
                {
                    label: '项目',
                    count: Number(skill?.project_count || 0),
                    enabled: Number(skill?.project_enabled ?? skill?.project_count ?? 0),
                    color: '#0891b2',
                },
            ];
            // 条长按各来源数量相对最大值缩放，便于横向比较；段内实色=启用、浅色=停用。
            const max = Math.max(1, ...scopes.map(s => s.count));
            const rows = scopes.map(s => {
                const width = Math.round((s.count / max) * 100);
                const enabled = Math.max(0, Math.min(s.count, s.enabled));
                const disabled = Math.max(0, s.count - enabled);
                const fill = s.count
                    ? `<span class="kb-bar-fill" style="width:${width}%">
                           <i style="flex:${enabled};background:${s.color}"></i>
                           <i style="flex:${disabled};background:${s.color}40"></i>
                       </span>`
                    : '';
                return `<div class="kb-bar-row" title="${s.label}：共 ${s.count} 个（启用 ${enabled} / 停用 ${disabled}）">
                    <span class="kb-bar-label">${s.label}</span>
                    <span class="kb-bar-track">${fill}</span>
                    <span class="kb-bar-num">${s.count}</span>
                </div>`;
            }).join('');
            const legend = scopes
                .map(s => `<span><i class="kb-dot" style="background:${s.color}"></i>${s.label} ${s.count}</span>`)
                .join('');

            body.innerHTML = `
                <div class="kb-bars">${rows}</div>
                <div class="kb-legend">${legend}
                    <span style="margin-left:auto">启用 ${Number(skill?.enabled_count || 0)} · 停用 ${Number(skill?.disabled_count || 0)}</span>
                </div>`;
        }

        function renderMcpStatusBar(mcp) {
            const body = document.getElementById('kb-mcp-body');
            if (!body) return;
            const total = Number(mcp?.total || 0);

            const totalEl = document.getElementById('kb-mcp-total');
            if (totalEl) totalEl.textContent = total ? `共 ${total} 个` : '';

            if (!total) {
                body.innerHTML = '<div class="kb-dist-empty">暂无 MCP 服务</div>';
                return;
            }

            const parts = [
                { label: '已连接', n: Number(mcp?.connected_count || 0), color: '#16a34a' },
                { label: '已断开', n: Number(mcp?.disconnected_count || 0), color: '#94a3b8' },
                { label: '失败', n: Number(mcp?.failed_count || 0), color: '#dc2626' },
            ];
            const segs = parts
                .filter(p => p.n > 0)
                .map(p => `<i style="width:${(p.n / total) * 100}%;background:${p.color}" title="${p.label} ${p.n}"></i>`)
                .join('');

            body.innerHTML = `
                <div class="kb-segbar">${segs}</div>
                <div class="kb-legend">${parts
                    .map(p => `<span><i class="kb-dot" style="background:${p.color}"></i>${p.label} ${p.n}</span>`)
                    .join('')}
                </div>`;
        }

        function renderTypeDistribution(typeDist) {
            const container = document.getElementById('kb-type-distribution');
            if (!container) return;

            if (!typeDist || typeDist.length === 0) {
                container.innerHTML = '<div style="font-size:0.75rem;color:var(--t3);display:flex;align-items:center;justify-content:center;height:100%;">暂无数据</div>';
                return;
            }

            // 管理图表实例，防止重复初始化
            if (kbCharts['kb-type-distribution']) {
                kbCharts['kb-type-distribution'].dispose();
            }
            kbCharts['kb-type-distribution'] = echarts.init(container);

            const chart = kbCharts['kb-type-distribution'];
            chart.setOption({
                tooltip: false,
                series: [{
                    name: '文档类型',
                    type: 'pie',
                    radius: ['0%', '70%'],
                    center: ['50%', '50%'],
                    avoidLabelOverlap: true,
                    itemStyle: {
                        borderRadius: 4,
                        borderColor: '#fff',
                        borderWidth: 2
                    },
                    label: {
                        show: true,
                        position: 'outside',
                        formatter: '{b}\n{c}',
                        fontSize: '0.6875rem'
                    },
                    emphasis: {
                        label: {
                            show: true,
                            fontSize: '0.75rem',
                            fontWeight: 'bold'
                        }
                    },
                    labelLine: {
                        show: true,
                        smooth: true
                    },
                    data: typeDist.map(t => ({
                        value: t.count || 0,
                        name: t.file_type || t.type || '未知'
                    }))
                }]
            });
        }

        function renderHealthDetails(kbStatus, scanData) {
            const container = document.getElementById('kb-health-section');
            if (!container) return;
            const completeness = kbStatus.file_count > 0
                ? Math.min(100, Math.round((kbStatus.vector_count / kbStatus.file_count / 9) * 100))
                : 0;
            const daysSinceIndex = kbStatus.indexed_at
                ? (Date.now() - kbStatus.indexed_at) / 86400000
                : 999;
            const freshness = Math.max(0, Math.round(100 - (daysSinceIndex / 30) * 100));
            const activity = kbStatus.vector_count > 0 ? 72 : 0;

            // 文件覆盖率：基于 chunk 数量与文件数的比例（每个文件至少 1 个 chunk）
            const coverage = kbStatus.file_count > 0 && kbStatus.chunk_count > 0
                ? Math.min(100, Math.round((kbStatus.chunk_count / kbStatus.file_count) * 100))
                : 0;

            // 向量化效率：平均每个 chunk 的向量数（理想值约 5-10 个向量）
            const avgVectorsPerChunk = kbStatus.chunk_count > 0
                ? kbStatus.vector_count / kbStatus.chunk_count
                : 0;
            // 映射为效率分数：5-10 个向量/chunk 为满分，过低或过高都扣分
            let efficiency = 0;
            if (avgVectorsPerChunk >= 5 && avgVectorsPerChunk <= 15) {
                efficiency = 100;
            } else if (avgVectorsPerChunk >= 3 && avgVectorsPerChunk < 5) {
                efficiency = 80;
            } else if (avgVectorsPerChunk > 15 && avgVectorsPerChunk <= 20) {
                efficiency = 85;
            } else if (avgVectorsPerChunk > 0) {
                efficiency = Math.max(50, Math.min(90, avgVectorsPerChunk * 10));
            }

            const bar = (label, val, color) => {
                const c = val > 80 ? '#16a34a' : val > 50 ? '#ea580c' : '#dc2626';
                return `<div class="kb-health-bar"><span class="kb-bar-label">${label}</span><div class="kb-bar-track"><div class="kb-bar-fill" style="width:${val}%;background:${color || c};"></div></div><span style="width:2.5rem;text-align:right;color:var(--t2);">${val}%</span></div>`;
            };

            container.innerHTML = bar('索引完整度', completeness, '#f09c00')
                + bar('数据新鲜度', freshness, '#1a7f37')
                + bar('使用活跃度', activity, '#1976d2')
                + bar('文件覆盖率', coverage, '#9333ea')
                + bar('向量化效率', efficiency, '#0891b2')
                + renderIndexDiagnostics(kbStatus);
        }

        function renderIndexDiagnostics(kbStatus) {
            const skipped = Array.isArray(kbStatus?.skipped_files) ? kbStatus.skipped_files : [];
            const partial = Array.isArray(kbStatus?.partial_files) ? kbStatus.partial_files : [];
            if (!skipped.length && !partial.length) return '';

            const MAX_SHOW = 20;
            const esc = (s) => escapeHtml(String(s ?? ''));
            const itemStyle = 'margin:0.125rem 0;padding-left:0.75rem;text-indent:-0.75rem;color:var(--t2);line-height:1.5;';
            const listOf = (items, render) => {
                const shown = items.slice(0, MAX_SHOW).map(render).join('');
                const more = items.length > MAX_SHOW
                    ? `<div style="${itemStyle}opacity:0.7;">… 另有 ${items.length - MAX_SHOW} 条（详见索引日志）</div>`
                    : '';
                return shown + more;
            };

            let html = '<div style="margin-top:0.625rem;padding-top:0.5rem;border-top:1px dashed var(--border);font-size:0.6875rem;">';

            if (skipped.length) {
                html += `<div style="font-weight:600;color:#b45309;margin-bottom:0.125rem;">`
                    + `⚠️ 未入库文件 ${skipped.length} 个（整文件未进入索引，搜索不到）</div>`;
                html += listOf(skipped, (s) => {
                    // 注意：`reason`（来自 `SkipReason::message()`）**已经**包含页码
                    // （如「扫描件/图片页需 OCR（第 1,2,3 页，共 3 页）」），所以这里不再
                    // 追加 `pages`，否则页码会重复显示两遍。
                    // `pages` 字段保留在数据里，供将来做"跳转到该页"之类的交互。
                    return `<div style="${itemStyle}">· <span style="color:var(--t1);">${esc(s.rel_path)}</span>`
                        + ` — ${esc(s.reason)}</div>`;
                });
            }

            if (partial.length) {
                html += `<div style="font-weight:600;color:#ea580c;margin-top:0.375rem;margin-bottom:0.125rem;">`
                    + `⚠️ 部分索引文件 ${partial.length} 个（已入库，但下列页未进库）</div>`;
                html += listOf(partial, (p) => {
                    const pages = (p.skipped_pages && p.skipped_pages.length)
                        ? `第 ${p.skipped_pages.join('、')} 页 / 共 ${p.page_count || '?'} 页`
                        : `${p.page_count || '?'} 页`;
                    const why = (p.diagnostics && p.diagnostics.length)
                        ? `：${p.diagnostics[0].detail || ''}`
                        : '';
                    return `<div style="${itemStyle}">· <span style="color:var(--t1);">${esc(p.rel_path)}</span>`
                        + ` — 跳过 ${esc(pages)}${esc(why)}</div>`;
                });
            }

            html += '</div>';
            return html;
        }

        function renderVectorInfo(kbStatus, embInfo) {
            const container = document.getElementById('kb-vector-info');
            if (!container) return;
            const modelName = embInfo?.model_name || 'BGE-Small-ZH v1.5';
            const dim = embInfo?.dimension ?? 384;
            const avg = kbStatus.file_count > 0 ? (kbStatus.vector_count / kbStatus.file_count).toFixed(1) : '--';
            let statusHtml = '<span style="color:#16a34a;">✓ 正常</span>';
            if (embInfo?.status === 'downloading') {
                statusHtml = '<span style="color:#d97706;">⏳ 模型下载中…</span>';
            } else if (embInfo?.status === 'error') {
                statusHtml = '<span style="color:#dc2626;">✗ 模型加载失败</span>';
            }
            container.innerHTML = '<span>模型:</span><span>' + modelName + '</span><span>维度:</span><span>' + dim + '</span><span>平均向量/文件:</span><span>' + avg + '</span><span>状态:</span>' + statusHtml;
        }

        function renderAIStats(aiStats) {
            if (!aiStats) {
                const el = document.getElementById('kb-ai-summary');
                if (el) el.textContent = '无数据';
                return;
            }
            const summaryEl = document.getElementById('kb-ai-summary');
            if (summaryEl) {
                const recent = (aiStats.daily_trend || []).filter(function (d) {
                    var now = new Date();
                    var d7 = new Date(now.getTime() - 7 * 86400000);
                    return d.date >= d7.toISOString().slice(0, 10);
                }).reduce(function (s, d) { return s + d.count; }, 0);
                summaryEl.textContent = '总操作: ' + (aiStats.total_count || 0) + ' | 近7天: ' + recent;
            }

            var trendContainer = document.getElementById('kb-ai-trend');
            var trend = aiStats.daily_trend || [];
            if (trendContainer) {
                if (trend.length > 0) {
                    // 近 7 天趋势图表（使用 ECharts，与 dashboard 保持一致）
                    var recentTrend = trend.slice(-7);
                    // 管理图表实例，防止重复初始化
                    if (kbCharts['kb-ai-trend']) {
                        kbCharts['kb-ai-trend'].dispose();
                    }
                    kbCharts['kb-ai-trend'] = echarts.init(trendContainer);
                    var chart = kbCharts['kb-ai-trend'];
                    chart.setOption({
                        tooltip: false,
                        grid: { left: '3%', right: '3%', bottom: '1%', top: '5%', containLabel: true },
                        xAxis: {
                            type: 'category',
                            data: recentTrend.map(function (d) {
                                var date = new Date(d.date);
                                return date.getMonth() + 1 + SLASH + date.getDate();
                            }),
                            axisLabel: { fontSize: '0.6875rem' }
                        },
                        yAxis: {
                            type: 'value',
                            name: '次数',
                            axisLabel: { fontSize: '0.6875rem' }
                        },
                        series: [{
                            type: 'line',
                            data: recentTrend.map(function (d) { return d.count; }),
                            smooth: true,
                            lineStyle: { color: '#2EA043', width: 1.5 },
                            areaStyle: {
                                color: {
                                    type: 'linear',
                                    x: 0,
                                    y: 0,
                                    x2: 0,
                                    y2: 1,
                                    colorStops: [
                                        { offset: 0, color: 'rgba(46,160,67,0.5)' },
                                        { offset: 1, color: 'rgba(46,160,67,0.05)' }
                                    ]
                                }
                            },
                            symbol: 'circle',
                            symbolSize: 6,
                            itemStyle: { color: '#2EA043' }
                        }]
                    });
                } else {
                    trendContainer.innerHTML = '<div style="font-size:0.6875rem;color:var(--t3);width:100%;text-align:center;justify-content:center;">暂无趋势数据</div>';
                }
            }
        }

        function renderSkillMetrics(metrics) {
            const container = document.getElementById('kb-skill-metrics');
            const summaryEl = document.getElementById('kb-skill-summary');
            if (!container) return;
            if (!metrics || !metrics.total_dispatches) {
                container.innerHTML = '<div style="color:var(--t3);">暂无执行数据，使用 /技能名 或挂载技能后刷新查看</div>';
                if (summaryEl) summaryEl.textContent = '';
                return;
            }
            const hitRate = Math.round((metrics.dispatch_hit_rate || 0) * 100) + '%';
            const succRate = Math.round((metrics.global_success_rate || 0) * 100) + '%';
            if (summaryEl) {
                summaryEl.textContent = '调度 ' + metrics.total_dispatches + ' 次 · 命中 ' + hitRate +
                    ' · 成功率 ' + succRate + ' · 平均 ' + Math.round(metrics.global_avg_duration_ms || 0) + 'ms';
            }
            const list = metrics.skills || [];
            if (!list.length) {
                container.innerHTML = '<div style="color:var(--t3);">已产生调度但尚无执行记录</div>';
                return;
            }
            const rows = list.map(function (s) {
                const sr = Math.round((s.success_rate || 0) * 100) + '%';
                const levels = Object.entries(s.activation_sources || {})
                    .map(([k, v]) => k + '×' + v).join(' ') || '-';
                return '<tr style="height: 1.5rem;">' +
                    '<td>' + escapeHtml(s.skill_id) + '</td>' +
                    '<td>' + escapeHtml(s.scope) + '</td>' +
                    '<td>' + (s.total_calls || 0) + '</td>' +
                    '<td>' + sr + '</td>' +
                    '<td>' + Math.round(s.avg_duration_ms || 0) + 'ms</td>' +
                    '<td>' + escapeHtml(levels) + '</td>' +
                    '</tr>';
            }).join('');
            container.innerHTML = '<table style="width:100%;border-collapse:collapse;text-align:left;">' +
                '<thead><tr style="color:var(--t3);border-bottom:1px solid var(--color-border);">' +
                '<th style="padding:0.25rem 0">技能</th>' +
                '<th style="padding:0.25rem 0">作用域</th>' +
                '<th style="padding:0.25rem 0">调用</th>' +
                '<th style="padding:0.25rem 0">成功率</th>' +
                '<th style="padding:0.25rem 0">平均耗时</th>' +
                '<th style="padding:0.25rem 0">激活来源</th>' +
                '</tr></thead><tbody>' + rows + '</tbody></table>';
        }

        function renderInlineSuggestStats(stats) {
            const panel = document.getElementById('kb-inline-panel');
            const emptyEl = document.getElementById('kb-inline-empty');
            const summaryEl = document.getElementById('kb-inline-summary');
            const kpisEl = document.getElementById('kb-inline-kpis');
            const compEl = document.getElementById('kb-inline-comp');
            const legendEl = document.getElementById('kb-inline-legend');
            const ringEl = document.getElementById('kb-inline-ring');
            const rateEl = document.getElementById('kb-inline-rate');
            const trendEl = document.getElementById('kb-inline-trend');
            if (!panel || !kpisEl) return;

            const num = (v) => (typeof v === 'number' && isFinite(v) ? v : 0);
            const totalShown = num(stats && stats.totalShown);
            const acceptedFull = num(stats && stats.acceptedFull);
            const acceptedPartial = num(stats && stats.acceptedPartial);
            const rejected = num(stats && stats.rejected);
            const expired = num(stats && stats.expired);
            const errors = num(stats && stats.errors);
            const p50 = num(stats && stats.p50LatencyMs);
            const p90 = num(stats && stats.p90LatencyMs);
            const daily = (stats && Array.isArray(stats.daily)) ? stats.daily : [];
            const hasData = totalShown > 0 || acceptedFull > 0 || acceptedPartial > 0 ||
                rejected > 0 || expired > 0 || errors > 0;

            if (!hasData) {
                panel.style.display = 'none';
                if (emptyEl) emptyEl.style.display = '';
                if (summaryEl) summaryEl.textContent = '';
                if (ringEl) ringEl.style.setProperty('--kb-inline-rate', '0');
                if (rateEl) rateEl.textContent = '--';
                if (kbCharts['kb-inline-trend']) {
                    try { kbCharts['kb-inline-trend'].dispose(); } catch (e) { /* ignore */ }
                    delete kbCharts['kb-inline-trend'];
                }
                return;
            }
            panel.style.display = '';
            if (emptyEl) emptyEl.style.display = 'none';

            const acceptRate = totalShown > 0
                ? Math.round(((acceptedFull + acceptedPartial) / totalShown) * 100)
                : 0;
            if (summaryEl) {
                summaryEl.textContent = '展示 ' + totalShown + ' 次 · 接受 ' + (acceptedFull + acceptedPartial) +
                    ' 次 · 接受率 ' + acceptRate + '%' + (p50 ? ' · P50 ' + p50 + 'ms' : '');
            }
            if (ringEl) ringEl.style.setProperty('--kb-inline-rate', String(acceptRate));
            if (rateEl) rateEl.textContent = acceptRate + '%';

            const kpi = (label, value, hint) => '<div class="kb-inline-kpi" title="' + escapeHtml(hint || '') + '">' +
                '<div class="kb-inline-kpi-value">' + value + '</div>' +
                '<div class="kb-inline-kpi-label">' + label + '</div></div>';
            kpisEl.innerHTML = [
                kpi('展示', totalShown),
                kpi('完整接受', acceptedFull),
                kpi('部分接受', acceptedPartial),
                kpi('忽略', rejected),
                kpi('过期', expired),
                kpi('P50 / P90', p50 + ' / ' + p90 + 'ms', '内联建议端到端时延分位')
            ].join('');

            // 构成条（完整/部分接受、忽略、过期、错误）
            const parts = [
                { label: '完整接受', n: acceptedFull, color: '#165bfa' },
                { label: '部分接受', n: acceptedPartial, color: '#5b8cff' },
                { label: '忽略', n: rejected, color: '#94a3b8' },
                { label: '过期', n: expired, color: '#f59e0b' },
                { label: '错误', n: errors, color: '#ef4444' }
            ];
            const denom = parts.reduce((s, p) => s + p.n, 0);
            if (compEl) {
                compEl.innerHTML = denom > 0 ? parts.map((p) => p.n > 0
                    ? '<span class="kb-inline-comp-seg" style="width:' + ((p.n / denom) * 100).toFixed(2) +
                    '%;background:' + p.color + ';" title="' + p.label + ' ' + p.n + '"></span>'
                    : '').join('') : '';
            }
            if (legendEl) {
                legendEl.innerHTML = parts.map((p) =>
                    '<span class="kb-inline-legend-item"><i style="background:' + p.color + ';"></i>' +
                    p.label + ' ' + p.n + '</span>').join('');
            }

            // 近 7 天趋势（展示 / 接受 双折线）
            if (!trendEl) return;
            const recent = daily.slice(-7);
            if (!recent.length) {
                if (kbCharts['kb-inline-trend']) {
                    try { kbCharts['kb-inline-trend'].dispose(); } catch (e) { /* ignore */ }
                    delete kbCharts['kb-inline-trend'];
                }
                trendEl.innerHTML = '<div style="height:100%;display:flex;align-items:center;justify-content:center;font-size:0.6875rem;color:var(--t3);">暂无趋势数据</div>';
                return;
            }
            trendEl.innerHTML = '';
            if (kbCharts['kb-inline-trend']) {
                try { kbCharts['kb-inline-trend'].dispose(); } catch (e) { /* ignore */ }
            }
            kbCharts['kb-inline-trend'] = echarts.init(trendEl);
            kbCharts['kb-inline-trend'].setOption({
                tooltip: { trigger: 'axis', confine: true, textStyle: { fontSize: 11 } },
                legend: { show: true, top: 0, right: 0, itemWidth: 8, itemHeight: 8, textStyle: { fontSize: 10 } },
                grid: { left: '3%', right: '3%', bottom: '1%', top: '14%', containLabel: true },
                xAxis: {
                    type: 'category',
                    boundaryGap: false,
                    data: recent.map(function (d) {
                        const seg = String(d.date || '').split('-');
                        return seg.length === 3 ? (Number(seg[1]) + SLASH + Number(seg[2])) : d.date;
                    }),
                    axisLabel: { fontSize: 10 }
                },
                yAxis: { type: 'value', minInterval: 1, axisLabel: { fontSize: 10 } },
                series: [
                    {
                        name: '展示', type: 'line', smooth: true, symbol: 'circle', symbolSize: 5,
                        data: recent.map((d) => num(d.shown)),
                        lineStyle: { color: '#165bfa', width: 1.5 },
                        itemStyle: { color: '#165bfa' },
                        areaStyle: { color: 'rgba(22,91,250,0.08)' }
                    },
                    {
                        name: '接受', type: 'line', smooth: true, symbol: 'circle', symbolSize: 5,
                        data: recent.map((d) => num(d.acceptedFull) + num(d.acceptedPartial)),
                        lineStyle: { color: '#2EA043', width: 1.5 },
                        itemStyle: { color: '#2EA043' }
                    }
                ]
            });
        }

        function renderNodeCompletionStats(stats) {
            const panel = document.getElementById('kb-node-panel');
            const emptyEl = document.getElementById('kb-node-empty');
            const summaryEl = document.getElementById('kb-node-summary');
            const trendEl = document.getElementById('kb-node-trend');
            const surfacesEl = document.getElementById('kb-node-surfaces');
            if (!panel) return;
            const by = (stats && stats.bySurface) || {};
            const num = (v) => (typeof v === 'number' && isFinite(v) ? v : 0);
            const surfaces = [
                { key: 'mindmap', label: '思维导图', color: '#165bfa' },
                { key: 'outline', label: '大纲笔记', color: '#2EA043' }
            ];
            const data = surfaces.map((s) => {
                const raw = by[s.key] || {};
                return Object.assign({}, s, {
                    shown: num(raw.totalShown), full: num(raw.acceptedFull), partial: num(raw.acceptedPartial),
                    rejected: num(raw.rejected), expired: num(raw.expired), errors: num(raw.errors),
                    acceptRate: num(raw.acceptRate), p50: num(raw.p50LatencyMs),
                    daily: Array.isArray(raw.daily) ? raw.daily : []
                });
            });
            const totalShown = data.reduce((a, d) => a + d.shown, 0);
            const totalAccepted = data.reduce((a, d) => a + d.full + d.partial, 0);
            const hasData = data.some((d) => d.shown || d.full || d.partial || d.rejected || d.expired || d.errors);

            // 旧的趋势图实例先释放
            if (kbCharts['kb-node-trend']) {
                try { kbCharts['kb-node-trend'].dispose(); } catch (e) { /* 忽略 */ }
                delete kbCharts['kb-node-trend'];
            }

            if (!hasData) {
                panel.style.display = 'none';
                if (emptyEl) emptyEl.style.display = '';
                if (summaryEl) summaryEl.textContent = '';
                return;
            }
            panel.style.display = '';
            if (emptyEl) emptyEl.style.display = 'none';
            if (summaryEl) {
                summaryEl.textContent = '展示 ' + totalShown + ' 次 · 接受 ' + totalAccepted + ' 次' +
                    (totalShown ? ' · 接受率 ' + Math.round((totalAccepted / totalShown) * 100) + '%' : '');
            }
            if (surfacesEl) {
                surfacesEl.innerHTML = data.map((d) => {
                    const rate = d.acceptRate ? Math.round(d.acceptRate)
                        : (d.shown ? Math.round(((d.full + d.partial) / d.shown) * 100) : 0);
                    const parts = [
                        { n: d.full, color: '#165bfa' },
                        { n: d.partial, color: '#5b8cff' },
                        { n: d.rejected, color: '#94a3b8' },
                        { n: d.expired, color: '#f59e0b' },
                        { n: d.errors, color: '#ef4444' }
                    ];
                    const denom = parts.reduce((a, p) => a + p.n, 0);
                    const segs = denom > 0 ? parts.map((p) => p.n > 0
                        ? '<span class="kb-node-comp-seg" style="width:' + ((p.n / denom) * 100).toFixed(2) +
                          '%;background:' + p.color + ';"></span>'
                        : '').join('') : '';
                    return '<div class="kb-node-surface">' +
                        '<div class="kb-node-surface-head"><span>' + escapeHtml(d.label) + '</span>' +
                        '<span class="kb-node-surface-rate">' + rate + '%</span></div>' +
                        '<div class="kb-node-kpis">' +
                        '<div class="kb-node-kpi"><div class="kb-node-kpi-value">' + d.shown + '</div><div class="kb-node-kpi-label">展示</div></div>' +
                        '<div class="kb-node-kpi"><div class="kb-node-kpi-value">' + (d.full + d.partial) + '</div><div class="kb-node-kpi-label">接受</div></div>' +
                        '<div class="kb-node-kpi"><div class="kb-node-kpi-value">' + d.rejected + '</div><div class="kb-node-kpi-label">忽略</div></div>' +
                        '<div class="kb-node-kpi"><div class="kb-node-kpi-value">' + d.p50 + 'ms</div><div class="kb-node-kpi-label">P50</div></div>' +
                        '</div>' +
                        '<div class="kb-node-comp">' + segs + '</div>' +
                        '<div class="kb-node-kpi-label">完整 ' + d.full + ' · 部分 ' + d.partial +
                        ' · 过期 ' + d.expired + ' · 错误 ' + d.errors + '</div>' +
                        '</div>';
                }).join('');
            }

            // 近 7 天趋势（两张 surface 的展示量）
            if (trendEl) {
                const dateSet = {};
                data.forEach((d) => d.daily.forEach((p) => { if (p && p.date) dateSet[p.date] = true; }));
                const days = Object.keys(dateSet).sort().slice(-7);
                const hasChart = typeof echarts !== 'undefined' && days.length > 0;
                if (!hasChart) {
                    trendEl.style.display = 'none';
                    trendEl.innerHTML = '';
                } else {
                    trendEl.style.display = '';
                    trendEl.innerHTML = '';
                    try {
                        kbCharts['kb-node-trend'] = echarts.init(trendEl);
                        const seriesFor = (d, color, name) => ({
                            name: name, type: 'line', smooth: true, symbol: 'circle', symbolSize: 5,
                            data: days.map((day) => {
                                const hit = d.daily.find((p) => p && p.date === day);
                                return hit ? (hit.shown || 0) : 0;
                            }),
                            lineStyle: { color: color, width: 1.5 },
                            itemStyle: { color: color }
                        });
                        kbCharts['kb-node-trend'].setOption({
                            tooltip: { trigger: 'axis', confine: true, textStyle: { fontSize: 11 } },
                            legend: { show: true, top: 0, right: 0, itemWidth: 8, itemHeight: 8, textStyle: { fontSize: 10 } },
                            grid: { left: '0.5%', right: '0.5%', bottom: '1%', top: '16%', containLabel: true },
                            xAxis: {
                                type: 'category', boundaryGap: false,
                                data: days.map((s) => { const p = s.split('-'); return p.length === 3 ? (Number(p[1]) + SLASH + Number(p[2])) : s; }),
                                axisLabel: { fontSize: 10 }
                            },
                            yAxis: { type: 'value', minInterval: 1, axisLabel: { fontSize: 10 } },
                            series: [seriesFor(data[0], '#165bfa', '思维导图'), seriesFor(data[1], '#2EA043', '大纲笔记')]
                        });
                    } catch (e) {
                        console.warn('节点补全趋势图渲染失败:', e);
                        trendEl.style.display = 'none';
                    }
                }
            }
        }

        function renderStaleActions(kinds) {
            const anchor = statusText && statusText.parentNode;
            if (!anchor) return;
            const box = document.createElement('span');
            box.id = 'kb-stale-actions';
            box.style.cssText = 'display:inline-flex;gap:8px;margin-left:10px;vertical-align:middle;';
            const mk = (label, title, handler) => {
                const b = document.createElement('button');
                b.className = 'btn btn-primary btn-sm';
                b.textContent = label;
                b.title = title;
                b.onclick = handler;
                return b;
            };
            if (Array.isArray(kinds) && kinds.length) {
                box.appendChild(mk(
                    `只重建 ${kinds.join('/')}`,
                    '仅重跑这些类型的转换与分块，其他类型不受影响（推荐）',
                    () => reindexStaleKinds(kinds)
                ));
            }
            box.appendChild(mk(
                '全量重建',
                '重跑目录下全部文件（较慢，但能一并纳入新增/修改的文件）',
                () => indexAllDir()
            ));
            anchor.appendChild(box);
        }

    // 兼容层：原 main 全局入口
    window.openKnowledgeBase = openKnowledgeBase;
    window.refreshKnowledgeStatus = refreshKnowledgeStatus;
    window.renderDistributionCards = renderDistributionCards;
    window.renderGithubStarsRing = renderGithubStarsRing;
    window.renderBookmarkRing = renderBookmarkRing;
    window.renderSkillScopeBars = renderSkillScopeBars;
    window.renderMcpStatusBar = renderMcpStatusBar;
    window.renderTypeDistribution = renderTypeDistribution;
    window.renderHealthDetails = renderHealthDetails;
    window.renderIndexDiagnostics = renderIndexDiagnostics;
    window.renderVectorInfo = renderVectorInfo;
    window.renderAIStats = renderAIStats;
    window.renderSkillMetrics = renderSkillMetrics;
    window.renderInlineSuggestStats = renderInlineSuggestStats;
    window.renderNodeCompletionStats = renderNodeCompletionStats;
    window.renderStaleActions = renderStaleActions;

    window.MdKnowledgeDashboard = { open: openKnowledgeBase, refresh: refreshKnowledgeStatus };
})();
