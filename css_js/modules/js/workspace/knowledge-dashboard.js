/**
 * knowledge-dashboard.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdKnowledgeDashboard 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        /**
         * 重新测量知识库面板里的 ECharts。
         * openKnowledgeBase() 在加载期间把 #knowledge-main 设为 display:none，
         * 此时 echarts.init() 只能读到 0×0 的画布；数据渲染完成、主内容重新显示后
         * 必须 resize 一次，否则「文档类型分布」「AI 使用统计」等图表会一直空白。
         */
        function resizeKnowledgeChartsAfterShow() {
            const run = () => {
                if (typeof resizeKBCharts === 'function') {
                    try {
                        resizeKBCharts();
                    } catch (e) {
                        console.warn('知识库图表重新布局失败:', e);
                    }
                }
            };
            if (typeof requestAnimationFrame === 'function') requestAnimationFrame(run);
            else run();
        }

        async function openKnowledgeBase() {
            await switchToView(knowledgeContainer, 'flex');
            const loading = document.getElementById('knowledge-container-loading');
            const main = document.getElementById('knowledge-main');
            loading.style.display = 'flex';
            main.style.display = 'none';
            try{
                await refreshKnowledgeStatus();
            }finally{
                loading.style.display = 'none';
                main.style.display = 'flex';
                resizeKnowledgeChartsAfterShow();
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
                const [kbStatus, chatStats, aiStats, scanData, embInfo, rerankerInfo, skillMetrics, bmStats, skill, mcp, ghsStats, inlineSuggestStats, toolExecStats, subagentExecStats] = await Promise.all([
                    window.__TAURI__.core.invoke('kb_status', { dirPath: path }),
                    window.__TAURI__.core.invoke('kb_chat_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('ai_history_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_dashboard_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_embedding_info').catch(() => null),
                    window.__TAURI__.core.invoke('kb_reranker_info').catch(() => null),
                    window.__TAURI__.core.invoke('skill_metrics', { dirPath: path }).catch(() => null),
                    window.__mdgoBookmark.bookmarkStat(path).catch(() => null),
                    window.__TAURI__.core.invoke('kb_skill', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('kb_mcp', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('githubstars_stat', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('inline_suggest_stats', { dirPath: path }).catch(() => null),
                    window.__TAURI__.core.invoke('tool_metrics_summary', { dirPath: path, days: 7 }).catch(() => null),
                    window.__TAURI__.core.invoke('subagent_metrics_summary', { dirPath: path, days: 7 }).catch(() => null),
                ]);
                const assetInsightsPromise = kbStatus && kbStatus.vector_count > 0
                    ? loadAssetInsights(path, chatStats).catch((e) => {
                        console.warn('资产分析数据加载失败:', e);
                        return null;
                    })
                    : Promise.resolve(null);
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

                    renderTypeDistribution(scanData?.index_type_stats);
                    renderHealthDetails(kbStatus, scanData, totalFiles);
                    renderIndexReport(kbStatus, scanData, totalFiles, path);
                    renderModelInfo(embInfo, rerankerInfo);
                    renderAIStats(aiStats);
                    renderAssetInsights(await assetInsightsPromise);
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
                renderToolExecutionStats(toolExecStats);
                renderSubagentExecutionStats(subagentExecStats);
                // AI 内联建议交互统计（元数据入库，跨会话；同样与索引状态无关）
                renderInlineSuggestStats(inlineSuggestStats);
                // AI 节点补全统计（思维导图 / 大纲，独立卡片）
                renderNodeCompletionStats(inlineSuggestStats);
                // 健康度内容随状态增减会改变行高：布局落定后让 ECharts 重新测量一次
                resizeKnowledgeChartsAfterShow();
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

        const _KB_INDEX_TYPE_META = {
            markdown: { label: 'Markdown', color: '#5b7fbd', hint: 'Markdown / HTML / 样式表' },
            pdf: { label: 'PDF', color: '#cf7d72', hint: 'PDF 文档' },
            office: { label: 'Office', color: '#8c78bd', hint: 'Word / PowerPoint / Excel / ODF / RTF' },
            epub: { label: 'EPUB', color: '#c79a57', hint: 'EPUB 电子书' },
            code: { label: '代码', color: '#5f9b7a', hint: '语言感知分块的源代码文件' },
            data: { label: '结构化数据', color: '#5b9ba6', hint: '表格 / 配置 / 结构化文本 / 大纲' },
            text: { label: '纯文本', color: '#9aa6b7', hint: 'TXT / Dockerfile / Makefile 等' },
            other: { label: '其他', color: '#9aa6b7', hint: '未匹配索引注册表的类型' },
        };

        function renderTypeDistribution(stats) {
            const container = document.getElementById('kb-type-distribution');
            const totalEl = document.getElementById('kb-type-total');
            if (!container) return;

            // 旧版是 ECharts 饼图；切换为索引类型列表后释放旧实例。
            if (kbCharts['kb-type-distribution']) {
                try { kbCharts['kb-type-distribution'].dispose(); } catch (e) { /* ignore */ }
                delete kbCharts['kb-type-distribution'];
            }

            const int = _assetFmtInt;
            const totalFiles = Number(stats && stats.total_files) || 0;
            const totalChunks = Number(stats && stats.total_chunks) || 0;
            const kinds = (stats && Array.isArray(stats.kinds) ? stats.kinds : [])
                .filter(k => k && Number(k.file_count) > 0)
                .map(k => {
                    const key = String(k.source_kind || 'other');
                    const meta = _KB_INDEX_TYPE_META[key] || { label: key, color: '#9aa6b7', hint: '其他索引类型' };
                    return Object.assign({ key, meta }, k, {
                        file_count_num: Number(k.file_count) || 0,
                        chunk_count_num: Number(k.chunk_count) || 0,
                    });
                })
                .sort((a, b) => b.file_count_num - a.file_count_num || b.chunk_count_num - a.chunk_count_num || a.key.localeCompare(b.key));

            if (!kinds.length || totalFiles <= 0) {
                if (totalEl) totalEl.textContent = '';
                container.innerHTML = '<div class="kb-type-empty">暂无索引类型数据</div>';
                return;
            }
            if (totalEl) {
                totalEl.textContent = int(totalFiles) + ' 文件';
                totalEl.title = '已入库 ' + int(totalFiles) + ' 个文件 / ' + int(totalChunks) + ' 个切片';
            }

            const stack = kinds.map(k => {
                const pct = Math.max(0, Math.min(100, (k.file_count_num / totalFiles) * 100));
                const tip = k.meta.label + '：' + int(k.file_count_num) + ' 文件 · ' + int(k.chunk_count_num) + ' 切片';
                return '<i style="width:' + pct.toFixed(1) + '%;background:' + k.meta.color + '" title="' + escapeHtml(tip) + '"></i>';
            }).join('');

            const rows = kinds.map(k => {
                const pct = Math.max(0, Math.min(100, (k.file_count_num / totalFiles) * 100));
                const title = 'source_kind=' + k.key + ' · ' + k.meta.hint;
                return '<div class="kb-type-row" role="row" title="' + escapeHtml(title) + '">' +
                    '<span class="kb-type-name" role="cell"><i class="kb-type-dot" style="background:' + k.meta.color + '"></i><span class="kb-type-label">' + escapeHtml(k.meta.label) + '</span></span>' +
                    '<span class="kb-type-files" role="cell">' + int(k.file_count_num) + '</span>' +
                    '<span class="kb-type-chunks" role="cell" title="' + int(k.chunk_count_num) + ' 个切片">' + escapeHtml(_kbeTokenText(k.chunk_count_num)) + '</span>' +
                    '<span class="kb-type-pct" role="cell">' + _kbePctNumber(pct / 100) + '%</span>' +
                '</div>';
            }).join('');

            container.innerHTML =
                '<div class="kb-type-index">' +
                    '<div class="kb-type-caption"><span>按索引源聚合 · ' + kinds.length + ' 类</span><span>' + escapeHtml(_kbeTokenText(totalChunks)) + ' 切片</span></div>' +
                    '<div class="kb-type-stack" role="img" aria-label="按底层索引类型统计的文件数分布">' + stack + '</div>' +
                    '<div class="kb-type-table" role="table" aria-label="核心数据类型统计">' +
                        '<div class="kb-type-row kb-type-row-head" role="row">' +
                            '<span class="kb-type-name" role="columnheader">索引类型</span>' +
                            '<span class="kb-type-files" role="columnheader">文件</span>' +
                            '<span class="kb-type-chunks" role="columnheader">切片</span>' +
                            '<span class="kb-type-pct" role="columnheader">占比</span>' +
                        '</div>' +
                        rows +
                    '</div>' +
                '</div>';
        }

        /**
         * 知识库健康度（全部为可由后端状态直接验证的指标，不再使用占位值）：
         *  - 索引覆盖率：已入库文件 / 扫描到的文件（是否有文件没被纳入索引）
         *  - 入库成功率：已入库文件 / (已入库 + 解析后未入库)（转换/解析是否可靠）
         *  - 内容完整率：无缺页文件 / 已入库文件（部分索引文件有多少）
         *  - 索引新鲜度：最近成功索引距今多久，超过 30 天按 0% 计
         *  - 向量完整度：向量数 / 切片数（每个切片是否都有向量，检查索引一致性）
         * 顶部状态徽标聚合了失败 / 构建中 / 需重建 / 有缺口 / 正常 等信号。
         */
        function renderHealthDetails(kbStatus, scanData, totalFiles) {
            const container = document.getElementById('kb-health-section');
            if (!container) return;

            const esc = (v) => escapeHtml(String(v == null ? '' : v));
            const num = (v) => {
                const n = Number(v);
                return Number.isFinite(n) && n > 0 ? n : 0;
            };
            const percent = (numerator, denominator) => {
                if (!(denominator > 0)) return null;
                return Math.max(0, Math.min(100, Math.round((numerator / denominator) * 100)));
            };

            const fileCount = num(kbStatus.file_count);
            const chunkCount = num(kbStatus.chunk_count);
            const vectorCount = num(kbStatus.vector_count);
            const indexedAt = num(kbStatus.indexed_at);
            const skippedCount = Array.isArray(kbStatus.skipped_files) ? kbStatus.skipped_files.length : 0;
            const partialCount = Array.isArray(kbStatus.partial_files) ? kbStatus.partial_files.length : 0;
            const scannedCount = num(totalFiles);
            const stale = !!kbStatus.stale;
            const staleKinds = Array.isArray(kbStatus.stale_kinds) ? kbStatus.stale_kinds : [];
            const building = !!kbStatus.building;
            const maintaining = !!kbStatus.maintaining;
            const lastError = String(kbStatus.last_error || '').trim();
            const lastErrorAt = num(kbStatus.last_error_at);

            // 已索引 / 扫描总数；扫描总数暂时拿不到时显示 “—”，不伪造 0/100。
            const coverage = scannedCount > 0
                ? percent(fileCount, Math.max(scannedCount, fileCount))
                : null;
            // 已入库 / 尝试入库（已入库 + 解析后仍未入库）
            const ingestRate = percent(fileCount, fileCount + skippedCount);
            // 无缺页文件 / 已入库文件
            const intactRate = percent(Math.max(0, fileCount - partialCount), fileCount);
            // 最近成功索引距今多久（30 天线性衰减到 0）
            const daysSinceIndex = indexedAt > 0 ? Math.max(0, (Date.now() - indexedAt) / 86400000) : null;
            const freshness = daysSinceIndex == null
                ? null
                : Math.max(0, Math.min(100, Math.round(100 - (daysSinceIndex / 30) * 100)));
            // 向量数应等于切片数（每条 chunk 一条向量），差值说明索引不完整
            const vectorCompleteness = percent(vectorCount, chunkCount);
            const avgChunks = fileCount > 0 ? (chunkCount / fileCount).toFixed(1) : '—';

            const fmtAge = (ts) => {
                const diff = Math.max(0, Date.now() - ts);
                const mins = Math.floor(diff / 60000);
                if (mins < 1) return '刚刚';
                if (mins < 60) return mins + ' 分钟前';
                const hours = Math.floor(mins / 60);
                if (hours < 24) return hours + ' 小时前';
                return Math.floor(hours / 24) + ' 天前';
            };

            // 综合状态由硬状态（失败/构建/过期）和最低指标共同决定，
            // 避免出现“索引新鲜度 0% 但徽标仍显示健康”的矛盾。
            const metricScores = [coverage, ingestRate, intactRate, freshness, vectorCompleteness]
                .filter(v => v != null);
            const lowestScore = metricScores.length ? Math.min.apply(null, metricScores) : null;
            let state;
            if (lastError) state = { tone: 'err', text: '索引异常' };
            else if (building) state = { tone: 'info', text: '索引中' };
            else if (stale) state = { tone: 'warn', text: '需重建' };
            else if (skippedCount > 0 || partialCount > 0 || (lowestScore != null && lowestScore < 80)) {
                state = { tone: 'warn', text: '需关注' };
            }
            else if (maintaining) state = { tone: 'info', text: '整理中' };
            else state = { tone: 'ok', text: '健康' };

            const barColor = (val, base) => {
                if (val == null) return '#94a3b8';
                if (val >= 80) return base;
                if (val >= 60) return '#ea580c';
                return '#dc2626';
            };
            const bar = (label, val, baseColor, tip) => {
                const width = val == null ? 0 : Math.max(0, Math.min(100, val));
                return `<div class="kb-health-bar" title="${esc(tip || '')}">
                    <span class="kb-bar-label">${esc(label)}</span>
                    <div class="kb-bar-track"><div class="kb-bar-fill" style="width:${width}%;background:${barColor(val, baseColor)};"></div></div>
                    <span style="width:2.5rem;text-align:right;color:var(--t2);">${val == null ? '—' : val + '%'}</span>
                </div>`;
            };

            const indexTime = indexedAt > 0 ? `${fmtAge(indexedAt)}` : '';
            const indexTimeTitle = indexedAt > 0 ? new Date(indexedAt).toLocaleString() : '';

            const alerts = [];
            if (lastError) {
                const when = lastErrorAt > 0 ? `（${new Date(lastErrorAt).toLocaleString()}）` : '';
                alerts.push('最近索引失败：' + lastError + when);
            }
            if (stale) {
                alerts.push(staleKinds.length
                    ? '索引需重建，涉及类型：' + staleKinds.join('、')
                    : '分块参数或模型已变更，需要重建索引');
            }

            container.innerHTML =
                '<div class="kb-health-head">' +
                    '<span class="kb-health-state kb-health-state--' + state.tone + '" title="按索引失败、构建、过期、缺口及最低指标（低于 80%）综合判定"><i></i>' + esc(state.text) + '</span>' +
                    (indexTime ? '<span class="kb-health-meta" title="最近成功索引时间：' + esc(indexTimeTitle) + '">最近索引 ' + esc(indexTime) + '</span>' : '') +
                '</div>' +
                bar('索引覆盖率', coverage, '#1976d2',
                    scannedCount > 0
                        ? `已索引 ${fileCount} 个 / 扫描 ${scannedCount} 个文件`
                        : '文件扫描总数暂不可用') +
                bar('入库成功率', ingestRate, '#1a7f37',
                    `已入库 ${fileCount} 个 / 尝试入库 ${fileCount + skippedCount} 个（解析后未入库 ${skippedCount} 个）`) +
                bar('内容完整率', intactRate, '#9333ea',
                    `完整入库 ${Math.max(0, fileCount - partialCount)} 个 / 已入库 ${fileCount} 个（部分索引 ${partialCount} 个）`) +
                bar('索引新鲜度', freshness, '#f09c00',
                    indexedAt > 0
                        ? `最近成功索引：${new Date(indexedAt).toLocaleString()}（${fmtAge(indexedAt)}）；超过 30 天按 0% 计`
                        : '尚无索引时间记录') +
                bar('向量完整度', vectorCompleteness, '#0891b2',
                    `向量 ${vectorCount} 个 / 切片 ${chunkCount} 个（每个切片应有一条向量）`) +
                '<div class="kb-health-facts">' +
                    '<span class="' + (skippedCount > 0 ? 'is-warn' : '') + '" title="解析成功后整文件未入库，搜索不到">未入库 <b>' + skippedCount + '</b></span>' +
                    '<span class="' + (partialCount > 0 ? 'is-warn' : '') + '" title="已入库但有部分页未进入索引">部分索引 <b>' + partialCount + '</b></span>' +
                    '<span title="平均每个入库文件的切片数">切片/文件 <b>' + esc(avgChunks) + '</b></span>' +
                '</div>' +
                (alerts.length
                    ? '<div class="kb-health-alerts">' + alerts.map(t => '<div class="kb-health-alert" title="' + esc(t) + '">' + esc(t) + '</div>').join('') + '</div>'
                    : '');
        }

        // ── 资产分析：记忆中心 / Agent 定时任务 / Prompt / 会话 ──
        const ASSET_DAY_MS = 24 * 60 * 60 * 1000;
        let _assetInsightsResizeObserver = null;
        let _assetInsightsChartRaf = 0;

        function _assetPad2(n) {
            return String(n).padStart(2, '0');
        }

        function _assetDayKey(date) {
            return date.getFullYear() + '-' + _assetPad2(date.getMonth() + 1) + '-' + _assetPad2(date.getDate());
        }

        function _assetRecentDays(now, count) {
            const days = [];
            for (let i = count - 1; i >= 0; i--) {
                const d = new Date(now);
                d.setHours(0, 0, 0, 0);
                d.setDate(d.getDate() - i);
                days.push({ key: _assetDayKey(d), label: d.getDate() });
            }
            return days;
        }

        function _assetFmtInt(value) {
            const n = Number(value);
            return Number.isFinite(n) ? Math.round(n).toLocaleString('zh-CN') : '0';
        }

        function _assetFmtRelative(ts) {
            const n = Number(ts) || 0;
            if (n <= 0) return '';
            const diff = Math.max(0, Date.now() - n);
            if (diff < 60 * 1000) return '刚刚';
            const mins = Math.floor(diff / 60000);
            if (mins < 60) return mins + ' 分钟前';
            const hours = Math.floor(mins / 60);
            if (hours < 24) return hours + ' 小时前';
            return Math.floor(hours / 24) + ' 天前';
        }

        function _assetFmtDuration(ms) {
            if (ms == null || !Number.isFinite(Number(ms))) return '—';
            const v = Number(ms);
            if (v >= 60000) {
                const m = Math.floor(v / 60000);
                const s = Math.round((v % 60000) / 1000);
                return m + 'm' + s + 's';
            }
            return v >= 1000 ? (v / 1000).toFixed(1) + 's' : Math.round(v) + 'ms';
        }

        function _assetFmtNextRun(ts) {
            const n = Number(ts) || 0;
            if (n <= 0) return '—';
            const d = new Date(n);
            const now = new Date();
            const hhmm = _assetPad2(d.getHours()) + ':' + _assetPad2(d.getMinutes());
            const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
            if (sameDay) return hhmm;
            const tomorrow = new Date(now);
            tomorrow.setDate(now.getDate() + 1);
            const isTomorrow = d.getFullYear() === tomorrow.getFullYear() && d.getMonth() === tomorrow.getMonth() && d.getDate() === tomorrow.getDate();
            if (isTomorrow) return '明天 ' + hhmm;
            return (d.getMonth() + 1) + '/' + d.getDate() + ' ' + hhmm;
        }

        /**
         * 读取「记忆中心 / Agent 定时任务 / Prompt / 会话」四类数据并聚合为卡片所需指标。
         * 所有数字都来自现有 Tauri 命令，不做假数据；单类读取失败时对应卡片显示空态/0。
         */
        async function loadAssetInsights(path, chatStats) {
            const invoke = window.__TAURI__.core.invoke;
            const now = Date.now();
            const [memoriesRaw, tasksRaw, runsRaw, promptsRaw, sessionsRaw, usage7] = await Promise.all([
                invoke('memory_list', { dirPath: path }).catch(() => []),
                invoke('agent_schedule_list_tasks', { dirPath: path }).catch(() => []),
                invoke('agent_schedule_list_runs', { dirPath: path, limit: 500 }).catch(() => []),
                invoke('prompt_list', { dirPath: path }).catch(() => []),
                invoke('chat_session_list', { dirPath: path }).catch(() => []),
                invoke('stats_ai_usage', { dirPath: path, days: 7 }).catch(() => null),
            ]);

            // ── 记忆中心 ──
            const memories = Array.isArray(memoriesRaw) ? memoriesRaw : [];
            let memoryUsage = {};
            if (memories.length) {
                memoryUsage = await invoke('memory_usage_stats', { ids: memories.map(m => m.id) }).catch(() => ({})) || {};
            }
            const kindDefs = [
                { key: 'fact', label: '事实', color: '#16a34a' },
                { key: 'preference', label: '偏好', color: '#2563eb' },
                { key: 'reference', label: '参考', color: '#f59e0b' },
                { key: 'other', label: '其他', color: '#94a3b8' },
            ];
            const kindCounts = { fact: 0, preference: 0, reference: 0, other: 0 };
            let referenced = 0;
            let injections = 0;
            let recentMemories = 0;
            let pinned = 0;
            let expiringSoon = 0;
            for (const m of memories) {
                const used = Number(memoryUsage[m.id]?.use_count) || 0;
                if (used > 0) referenced++;
                injections += used;
                const kind = (m.kind === 'fact' || m.kind === 'preference' || m.kind === 'reference') ? m.kind : 'other';
                kindCounts[kind]++;
                if ((Number(m.created_at) || 0) >= now - 7 * ASSET_DAY_MS) recentMemories++;
                if (m.pinned) pinned++;
                const expiresAt = Number(m.expires_at) || 0;
                if (expiresAt > now && expiresAt <= now + 7 * ASSET_DAY_MS) expiringSoon++;
            }
            const memoryTotal = memories.length;
            const memory = {
                total: memoryTotal,
                refRate: memoryTotal > 0 ? Math.round((referenced / memoryTotal) * 100) : null,
                injections,
                kinds: kindDefs.map(k => ({ ...k, count: kindCounts[k.key] })).filter(k => k.key !== 'other' || k.count > 0),
                recent7: recentMemories,
                pinned,
                expiringSoon,
            };

            // ── Agent 定时任务 ──
            const tasks = Array.isArray(tasksRaw) ? tasksRaw : [];
            const runs = Array.isArray(runsRaw) ? runsRaw : [];
            const enabledTasks = tasks.filter(t => t && t.enabled).length;
            let nextRunAt = null;
            for (const t of tasks) {
                if (!t || !t.enabled) continue;
                const ts = Number(t.next_run_at) || 0;
                if (ts > now && (nextRunAt == null || ts < nextRunAt)) nextRunAt = ts;
            }
            const weekDays = _assetRecentDays(now, 7);
            const dayBuckets = new Map(weekDays.map(d => [d.key, { key: d.key, label: d.label, success: 0, failed: 0 }]));
            let success = 0;
            let failed = 0;
            let durationSum = 0;
            let durationCount = 0;
            for (const r of runs) {
                if (!r) continue;
                const ts = Number(r.started_at) || Number(r.created_at) || 0;
                if (!ts) continue;
                const bucket = dayBuckets.get(_assetDayKey(new Date(ts)));
                if (!bucket) continue;
                if (r.status === 'success') {
                    bucket.success++;
                    success++;
                } else if (r.status === 'failed') {
                    bucket.failed++;
                    failed++;
                }
                const duration = Number(r.duration_ms) || 0;
                if (duration > 0 && (r.status === 'success' || r.status === 'failed')) {
                    durationSum += duration;
                    durationCount++;
                }
            }
            const agent = {
                totalTasks: tasks.length,
                enabledTasks,
                successRate: (success + failed) > 0 ? Math.round((success / (success + failed)) * 100) : null,
                recentRuns: success + failed,
                success,
                failed,
                avgDurationMs: durationCount > 0 ? durationSum / durationCount : null,
                nextRunAt,
                days: Array.from(dayBuckets.values()),
            };

            // ── Prompt 模板 ──
            const prompts = Array.isArray(promptsRaw) ? promptsRaw : [];
            const scopeDefs = [
                { key: 'system', label: '系统', color: '#94a3b8' },
                { key: 'global', label: '全局', color: '#0ea5e9' },
                { key: 'project', label: '项目', color: '#7c3aed' },
                { key: 'other', label: '其他', color: '#94a3b8' },
            ];
            const scopeCounts = { system: 0, global: 0, project: 0, other: 0 };
            let updated30 = 0;
            let updated7 = 0;
            let lastUpdated = 0;
            let lengthSum = 0;
            for (const p of prompts) {
                if (!p) continue;
                const scope = (p.scope === 'system' || p.scope === 'global' || p.scope === 'project') ? p.scope : 'other';
                scopeCounts[scope]++;
                const updatedAt = Number(p.updated_at) || 0;
                if (updatedAt >= now - 30 * ASSET_DAY_MS) updated30++;
                if (updatedAt >= now - 7 * ASSET_DAY_MS) updated7++;
                if (updatedAt > lastUpdated) lastUpdated = updatedAt;
                lengthSum += Array.from(String(p.prompt || '')).length;
            }
            const promptTotal = prompts.length;
            const prompt = {
                total: promptTotal,
                updateRate: promptTotal > 0 ? Math.round((updated30 / promptTotal) * 100) : null,
                updated30,
                scopes: scopeDefs.map(s => ({ ...s, count: scopeCounts[s.key] })).filter(s => s.key !== 'other' || s.count > 0),
                avgLength: promptTotal > 0 ? Math.round(lengthSum / promptTotal) : null,
                updated7,
                lastUpdated,
            };

            // ── 会话 ──
            const sessions = Array.isArray(sessionsRaw) ? sessionsRaw : [];
            const totalSessions = chatStats && Number.isFinite(Number(chatStats.session_count))
                ? Number(chatStats.session_count)
                : sessions.length;
            const totalMessages = chatStats && Number.isFinite(Number(chatStats.message_count))
                ? Number(chatStats.message_count)
                : sessions.reduce((sum, s) => sum + (Number(s && s.message_count) || 0), 0);
            let active7 = 0;
            let favorites = 0;
            for (const s of sessions) {
                if (!s) continue;
                if ((Number(s.updated_at) || 0) >= now - 7 * ASSET_DAY_MS) active7++;
                if (s.favorite) favorites++;
            }
            const usageDays = usage7 && Array.isArray(usage7.daily) ? usage7.daily : [];
            const usageMap = new Map();
            for (const d of usageDays) {
                if (d && d.date) usageMap.set(String(d.date), Number(d.messages) || 0);
            }
            const weekSeries = weekDays.map(d => ({ ...d, messages: usageMap.get(d.key) || 0 }));
            const weekMessages = usage7 ? weekSeries.reduce((sum, d) => sum + d.messages, 0) : null;
            const session = {
                totalSessions,
                totalMessages,
                weekMessages,
                weekSeries,
                active7,
                favorites,
                avgMessages: totalSessions > 0 ? totalMessages / totalSessions : null,
            };

            return { memory, agent, prompt, session };
        }

        function _assetSessionChartSvg(series, chartWidth) {
            const list = Array.isArray(series) ? series : [];
            if (!list.length) return '';
            // 使用容器实际宽度作为 viewBox 宽度：SVG 不再整体缩放，字号/圆点保持固定，
            // 高度始终为 54（绘图区 4~34.5，X 轴数字基线 50，留出明确间隔），
            // 坐标随卡片宽度重新计算。
            const width = Math.max(140, Math.round(Number(chartWidth) || 220));
            const left = 8;
            const right = width - 8;
            const top = 4;
            const bottom = 34.5;
            const max = Math.max(1, ...list.map(d => Math.max(0, Number(d.messages) || 0)));
            const points = list.map((d, i) => {
                const x = list.length > 1 ? left + ((right - left) * i) / (list.length - 1) : width / 2;
                const y = bottom - (Math.max(0, Number(d.messages) || 0) / max) * (bottom - top);
                return {
                    x: Math.round(x * 10) / 10,
                    y: Math.round(y * 10) / 10,
                    key: d.key || '',
                    label: d.label,
                    value: Math.max(0, Number(d.messages) || 0),
                };
            });
            const line = points.map((p, i) => (i ? 'L' : 'M') + p.x + ' ' + p.y).join(' ');
            const area = line + ' L' + points[points.length - 1].x + ' ' + bottom + ' L' + points[0].x + ' ' + bottom + ' Z';
            const dots = points.map((p, i) => {
                const last = i === points.length - 1;
                return `<circle class="${last ? 'dot-last' : 'dot'}" cx="${p.x}" cy="${p.y}" r="${last ? 2.5 : 1.9}"><title>${escapeHtml(p.key)}：${p.value} 条</title></circle>`;
            }).join('');
            const labels = points.map(p => `<text x="${p.x}" y="50">${escapeHtml(String(p.label))}</text>`).join('');
            const gridStep = (bottom - top) / 3;
            const gridLines = [0, 1, 2, 3].map(i => {
                const y = Math.round((top + gridStep * i) * 100) / 100;
                return `<line class="grid" x1="${left}" y1="${y}" x2="${right}" y2="${y}"/>`;
            }).join('');
            return `<svg class="asset-session-chart" data-chart-width="${width}" viewBox="0 0 ${width} 54" role="img" aria-label="近7天消息趋势">
                <defs>
                    <linearGradient id="assetSessionArea" x1="0" y1="0" x2="0" y2="1">
                        <stop offset="0%" stop-color="#0d9488" stop-opacity="0.24"/>
                        <stop offset="100%" stop-color="#0d9488" stop-opacity="0.02"/>
                    </linearGradient>
                </defs>
                ${gridLines}
                <path d="${area}" fill="url(#assetSessionArea)"/>
                <path class="line" d="${line}"/>
                ${dots}
                ${labels}
            </svg>`;
        }

        function _syncAssetSessionChart(container) {
            if (!container) return;
            const series = container._assetSessionSeries;
            const svg = container.querySelector('.asset-session-chart');
            if (!svg || !Array.isArray(series) || !series.length) return;
            const host = svg.parentElement;
            const width = Math.max(140, Math.floor(host ? host.clientWidth : 220));
            if (Number(svg.getAttribute('data-chart-width')) === width) return;
            svg.outerHTML = _assetSessionChartSvg(series, width);
        }

        function _scheduleSyncAssetSessionChart(container) {
            if (_assetInsightsChartRaf) return;
            _assetInsightsChartRaf = requestAnimationFrame(() => {
                _assetInsightsChartRaf = 0;
                _syncAssetSessionChart(container);
            });
        }

        function _bindAssetSessionChart(container, series) {
            container._assetSessionSeries = Array.isArray(series) ? series : [];
            if (_assetInsightsResizeObserver) {
                _assetInsightsResizeObserver.disconnect();
                _assetInsightsResizeObserver = null;
            }
            _syncAssetSessionChart(container);
            if (typeof ResizeObserver === 'function') {
                _assetInsightsResizeObserver = new ResizeObserver(() => _scheduleSyncAssetSessionChart(container));
                _assetInsightsResizeObserver.observe(container);
            }
        }

        function renderAssetInsights(insights) {
            const container = document.getElementById('kb-asset-insights');
            if (!container) return;
            if (!insights) {
                // 读取失败或切换知识库后加载失败：不保留上一个知识库的旧卡片
                if (_assetInsightsResizeObserver) {
                    _assetInsightsResizeObserver.disconnect();
                    _assetInsightsResizeObserver = null;
                }
                container._assetSessionSeries = null;
                container.innerHTML = '';
                return;
            }
            const esc = (v) => escapeHtml(String(v == null ? '' : v));
            const int = _assetFmtInt;
            const pct = (v) => (v == null ? '—' : v + '<small>%</small>');

            const iconPaths = {
                memory: '<path d="M9 18h6"/><path d="M10 22h4"/><path d="M15.09 14c.18-.98.65-1.74 1.41-2.5A4.65 4.65 0 0 0 18 8 6 6 0 0 0 6 8c0 1 .23 2.23 1.5 3.5A4.61 4.61 0 0 1 8.91 14"/>',
                agent: '<circle cx="12" cy="12" r="9"/><polyline points="12 7 12 12 15.5 14"/>',
                prompt: '<polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/>',
                session: '<path d="M21 15a2 2 0 0 1-2 2H8l-5 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>',
            };
            const iconSvg = (key) => '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">' + iconPaths[key] + '</svg>';
            const head = (iconKey, title, totalText) =>
                '<header class="asset-head">' +
                    '<div class="asset-title">' +
                        '<span class="asset-icon" aria-hidden="true">' + iconSvg(iconKey) + '</span>' +
                        '<span>' + title + '</span>' +
                    '</div>' +
                    '<span class="asset-total">' + esc(totalText) + '</span>' +
                '</header>';
            const stacked = (items, total) => {
                const list = Array.isArray(items) ? items : [];
                const segs = list.filter(i => i.count > 0)
                    .map(i => `<i style="width:${total > 0 ? ((i.count / total) * 100).toFixed(1) : 0}%;background:${i.color}"></i>`)
                    .join('');
                const legend = list.map(i =>
                    `<span><i class="asset-dot" style="background:${i.color}"></i>${esc(i.label)} <b>${int(i.count)}</b></span>`
                ).join('');
                return `<div class="asset-stack">${segs}</div><div class="asset-legend">${legend}</div>`;
            };

            const mem = insights.memory;
            const memCard =
                '<article class="chart-card asset-card" style="--accent:#7c3aed;--accent-soft:rgba(124,58,237,.1);">' +
                    head('memory', '记忆中心', int(mem.total) + ' 条') +
                    '<div class="asset-body">' +
                        '<div class="asset-kpi">' +
                            '<div>' +
                                '<div class="asset-kpi-value">' + pct(mem.refRate) + '</div>' +
                                '<div class="asset-kpi-label">被引用记忆占比</div>' +
                            '</div>' +
                            '<div class="asset-kpi-aside" title="memory_usage_stats 的 use_count 总和"><b>' + int(mem.injections) + ' 次</b><span>累计注入</span></div>' +
                        '</div>' +
                        '<div class="asset-viz">' + stacked(mem.kinds, mem.total) + '</div>' +
                        '<div class="asset-foot">' +
                            '<span>近7天新增 <b>+' + int(mem.recent7) + '</b></span>' +
                            '<span>常驻 <b>' + int(mem.pinned) + '</b></span>' +
                            '<span title="7 天内到期的可见记忆">7天内到期 <b class="' + (mem.expiringSoon > 0 ? 'is-warn' : '') + '">' + int(mem.expiringSoon) + '</b></span>' +
                        '</div>' +
                    '</div>' +
                '</article>';

            const ag = insights.agent;
            const maxDayRuns = Math.max(1, ...ag.days.map(d => d.success + d.failed));
            const bars = ag.days.map(d => {
                const title = esc(d.key + '：成功 ' + d.success + ' · 失败 ' + d.failed);
                const okH = ((d.success / maxDayRuns) * 100).toFixed(1);
                const failH = ((d.failed / maxDayRuns) * 100).toFixed(1);
                return '<div class="asset-bar-unit" title="' + title + '">' +
                    '<div class="asset-bar-col">' +
                        (d.success ? '<span class="seg-ok" style="height:' + okH + '%"></span>' : '') +
                        (d.failed ? '<span class="seg-fail" style="height:' + failH + '%"></span>' : '') +
                    '</div>' +
                    '<span class="asset-day">' + esc(String(d.label)) + '</span>' +
                '</div>';
            }).join('');
            const nextRunTitle = ag.nextRunAt ? new Date(ag.nextRunAt).toLocaleString() : '暂无已启用的计划任务';
            const agentCard =
                '<article class="chart-card asset-card" style="--accent:#2563eb;--accent-soft:rgba(37,99,235,.1);">' +
                    head('agent', 'Agent 定时任务', int(ag.totalTasks) + ' 个任务') +
                    '<div class="asset-body">' +
                        '<div class="asset-kpi">' +
                            '<div>' +
                                '<div class="asset-kpi-value">' + pct(ag.successRate) + '</div>' +
                                '<div class="asset-kpi-label">近7天执行成功率</div>' +
                            '</div>' +
                            '<div class="asset-kpi-aside" title="成功 ' + ag.success + ' 次 / 失败 ' + ag.failed + ' 次"><b>' + int(ag.recentRuns) + ' 次</b><span>近7天运行</span></div>' +
                        '</div>' +
                        '<div class="asset-viz">' +
                            '<div class="asset-week-chart" aria-label="近7天每日运行成功与失败次数">' + bars + '</div>' +
                            '<div class="asset-legend asset-legend--center">' +
                                '<span><i class="asset-dot" style="background:#22c55e"></i>成功 <b>' + int(ag.success) + '</b></span>' +
                                '<span><i class="asset-dot" style="background:#ef4444"></i>失败 <b>' + int(ag.failed) + '</b></span>' +
                            '</div>' +
                        '</div>' +
                        '<div class="asset-foot">' +
                            '<span>启用 <b>' + int(ag.enabledTasks) + ' / ' + int(ag.totalTasks) + '</b></span>' +
                            '<span>平均耗时 <b>' + _assetFmtDuration(ag.avgDurationMs) + '</b></span>' +
                            '<span title="' + esc(nextRunTitle) + '">下次 <b>' + esc(_assetFmtNextRun(ag.nextRunAt)) + '</b></span>' +
                        '</div>' +
                    '</div>' +
                '</article>';

            const pr = insights.prompt;
            const promptCard =
                '<article class="chart-card asset-card" style="--accent:#d97706;--accent-soft:rgba(217,119,6,.12);">' +
                    head('prompt', 'Prompt 模板', int(pr.total) + ' 个') +
                    '<div class="asset-body">' +
                        '<div class="asset-kpi">' +
                            '<div>' +
                                '<div class="asset-kpi-value">' + pct(pr.updateRate) + '</div>' +
                                '<div class="asset-kpi-label">近30天更新率</div>' +
                            '</div>' +
                            '<div class="asset-kpi-aside" title="updated_at 在最近 30 天内的模板数"><b>' + int(pr.updated30) + ' / ' + int(pr.total) + '</b><span>已维护</span></div>' +
                        '</div>' +
                        '<div class="asset-viz">' + stacked(pr.scopes, pr.total) + '</div>' +
                        '<div class="asset-foot">' +
                            '<span>平均 <b>' + (pr.avgLength == null ? '—' : int(pr.avgLength) + ' 字') + '</b></span>' +
                            '<span>近7天更新 <b>' + int(pr.updated7) + '</b></span>' +
                            '<span>最近 <b>' + (pr.lastUpdated ? esc(_assetFmtRelative(pr.lastUpdated)) : '—') + '</b></span>' +
                        '</div>' +
                    '</div>' +
                '</article>';

            const ss = insights.session;
            const sessionCard =
                '<article class="chart-card asset-card" style="--accent:#0d9488;--accent-soft:rgba(13,148,136,.11);">' +
                    head('session', '会话', int(ss.totalSessions) + ' 个会话') +
                    '<div class="asset-body">' +
                        '<div class="asset-kpi">' +
                            '<div>' +
                                '<div class="asset-kpi-value">' + int(ss.totalMessages) + '<small>条</small></div>' +
                                '<div class="asset-kpi-label">累计消息</div>' +
                            '</div>' +
                            '<div class="asset-kpi-aside" title="stats_ai_usage 最近 7 天 messages 之和"><b>' + (ss.weekMessages == null ? '—' : int(ss.weekMessages) + ' 条') + '</b><span>近7天消息</span></div>' +
                        '</div>' +
                        '<div class="asset-viz">' + _assetSessionChartSvg(ss.weekSeries) + '</div>' +
                        '<div class="asset-foot">' +
                            '<span>7日活跃 <b>' + int(ss.active7) + '</b></span>' +
                            '<span title="累计消息 / 会话总数">平均 <b>' + (ss.avgMessages == null ? '—' : ss.avgMessages.toFixed(1) + ' 条') + '</b></span>' +
                            '<span>收藏 <b>' + int(ss.favorites) + '</b></span>' +
                        '</div>' +
                    '</div>' +
                '</article>';

            container.innerHTML = memCard + agentCard + promptCard + sessionCard;
            _bindAssetSessionChart(container, ss.weekSeries);
        }

        // ── 索引结果（全宽报告卡）：最近一次索引的结果 + 当前问题文件 ──
        let _lastIndexReport = null;

        const _KB_INDEX_MODE_LABELS = {
            full: '全量索引',
            incremental: '增量索引',
            kinds: '按类型重建',
            snapshot: '当前快照',
        };

        const _KB_INDEX_REASON_META = {
            needs_ocr: { label: '需 OCR', color: '#d97706' },
            encrypted: { label: '已加密', color: '#dc2626' },
            malformed: { label: '结构损坏', color: '#b45309' },
            unsupported: { label: '不支持格式', color: '#7c3aed' },
            resource_limit: { label: '超出安全上限', color: '#dc2626' },
            missing_part: { label: '缺少部件', color: '#b45309' },
            too_large: { label: '文件过大', color: '#dc2626' },
            too_small: { label: '内容过少', color: '#64748b' },
            empty_content: { label: '内容为空', color: '#64748b' },
            not_utf8: { label: '非 UTF-8', color: '#0891b2' },
            io: { label: '读取失败', color: '#b91c1c' },
            other: { label: '其他', color: '#64748b' },
        };

        function _kbIndexEscape(value) {
            return escapeHtml(String(value == null ? '' : value));
        }

        function _kbIndexMeta(code) {
            return _KB_INDEX_REASON_META[code] || { label: code || '其他', color: '#64748b' };
        }

        function _kbIndexInt(value) {
            const n = Number(value);
            return Number.isFinite(n) ? Math.max(0, Math.round(n)) : 0;
        }

        function _kbIndexFmtInt(value) {
            return _kbIndexInt(value).toLocaleString('zh-CN');
        }

        function _kbIndexFmtMs(ms) {
            const n = Number(ms) || 0;
            if (n <= 0) return '—';
            if (n < 1000) return Math.round(n) + ' ms';
            if (n < 60000) return (n / 1000).toFixed(n < 10000 ? 1 : 0) + ' s';
            return Math.floor(n / 60000) + ' 分 ' + Math.round((n % 60000) / 1000) + ' 秒';
        }

        function _kbIndexRel(ts) {
            const n = Number(ts) || 0;
            if (n <= 0) return '';
            const diff = Math.max(0, Date.now() - n);
            const mins = Math.floor(diff / 60000);
            if (mins < 1) return '刚刚';
            if (mins < 60) return mins + ' 分钟前';
            const hours = Math.floor(mins / 60);
            if (hours < 24) return hours + ' 小时前';
            return Math.floor(hours / 24) + ' 天前';
        }

        function _kbIndexTimeLabel(ts) {
            const n = Number(ts) || 0;
            if (n <= 0) return '';
            const d = new Date(n);
            if (Number.isNaN(d.getTime())) return '';
            const pad = (v) => String(v).padStart(2, '0');
            return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate()) + ' ' +
                pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
        }

        function _kbIndexReasonSummary(skipped, partial) {
            const map = new Map();
            const bump = (code, pages) => {
                const key = code || 'other';
                const meta = _kbIndexMeta(key);
                let item = map.get(key);
                if (!item) {
                    item = { code: key, label: meta.label, color: meta.color, files: 0, pages: 0 };
                    map.set(key, item);
                }
                item.files += 1;
                item.pages += pages || 0;
            };
            for (const s of skipped) bump(s.code, Array.isArray(s.pages) ? s.pages.length : 0);
            for (const p of partial) {
                const diag = Array.isArray(p.diagnostics) ? p.diagnostics.find((d) => d && d.code) : null;
                bump(diag ? diag.code : 'needs_ocr', Array.isArray(p.skipped_pages) ? p.skipped_pages.length : 0);
            }
            return Array.from(map.values()).sort((a, b) => b.files - a.files || b.pages - a.pages);
        }

        const _KB_INDEX_REPORT_STORAGE_KEY = 'mdgo.kb.lastIndexReport.v1';

        function _kbIndexSlimReport(report) {
            const r = report.result || {};
            const t = r.timings || {};
            return {
                kind: report.kind || 'full',
                elapsedMs: Number(report.elapsedMs) || 0,
                recordedAt: Number(report.recordedAt) || 0,
                dirPath: report.dirPath || '',
                detail: report.detail || null,
                result: {
                    file_count: _kbIndexInt(r.file_count),
                    chunk_count: _kbIndexInt(r.chunk_count),
                    vector_count: _kbIndexInt(r.vector_count),
                    indexed_at: _kbIndexInt(r.indexed_at),
                    truncated_chunks: _kbIndexInt(r.truncated_chunks),
                    resplit_chunks: _kbIndexInt(r.resplit_chunks),
                    reused_files: _kbIndexInt(r.reused_files),
                    rebuilt_files: _kbIndexInt(r.rebuilt_files),
                    removed_files: _kbIndexInt(r.removed_files),
                    timings: {
                        scan_ms: _kbIndexInt(t.scan_ms),
                        prepare_ms: _kbIndexInt(t.prepare_ms),
                        embed_ms: _kbIndexInt(t.embed_ms),
                        write_ms: _kbIndexInt(t.write_ms),
                        optimize_ms: _kbIndexInt(t.optimize_ms),
                        ivf_ms: _kbIndexInt(t.ivf_ms),
                        total_ms: _kbIndexInt(t.total_ms),
                        chunks: _kbIndexInt(t.chunks),
                    },
                },
            };
        }

        function _kbIndexReadStoredReport(dirPath) {
            try {
                if (typeof localStorage === 'undefined') return null;
                const raw = localStorage.getItem(_KB_INDEX_REPORT_STORAGE_KEY);
                if (!raw) return null;
                const map = JSON.parse(raw);
                const stored = map && typeof map === 'object' ? map[dirPath || ''] : null;
                return stored && stored.result ? stored : null;
            } catch (_) { return null; }
        }

        function recordIndexResult(kind, result, elapsedMs, dirPath, detail) {
            if (!result || typeof result !== 'object') return;
            let path = dirPath || '';
            if (!path) {
                try { path = getDirPath(getRootHandle()); } catch (_) { path = ''; }
            }
            _lastIndexReport = {
                kind: kind || 'full',
                result,
                elapsedMs: Number(elapsedMs) || 0,
                recordedAt: Date.now(),
                dirPath: path,
                detail: detail || null,
            };
            // 跨页面/重启保留“上一次点击索引”的结果摘要；列表仍以最新的 kbStatus 为准。
            try {
                if (typeof localStorage !== 'undefined') {
                    let map = {};
                    try { map = JSON.parse(localStorage.getItem(_KB_INDEX_REPORT_STORAGE_KEY) || '{}') || {}; } catch (_) { map = {}; }
                    map[path || ''] = _kbIndexSlimReport(_lastIndexReport);
                    localStorage.setItem(_KB_INDEX_REPORT_STORAGE_KEY, JSON.stringify(map));
                }
            } catch (_) { /* localStorage 不可用时只保留内存态 */ }
        }

        function _kbIndexActiveReport(kbStatus, dirPath) {
            const path = String(dirPath || '');
            let report = _lastIndexReport;
            if (!report || (report.dirPath && path && report.dirPath !== path)) {
                report = _kbIndexReadStoredReport(path);
                if (report) _lastIndexReport = report;
            }
            if (!report) return null;
            if (report.dirPath && path && report.dirPath !== path) return null;
            const indexedAt = _kbIndexInt(kbStatus && kbStatus.indexed_at);
            // 若之后又有 watcher/后台索引刷新了库状态，旧报告不再代表“最近一次”。
            if (indexedAt > 0 && indexedAt > report.recordedAt + 5000) return null;
            return report;
        }

        function renderIndexReport(kbStatus, scanData, totalFiles, dirPath, forcedReport) {
            const card = document.getElementById('kb-index-report-card');
            const container = document.getElementById('kb-index-report');
            if (!card || !container) return;
            container.classList.add('kbe-stats', 'kb-ir');
            kbStatus = kbStatus || {};
            const esc = _kbIndexEscape;
            const skipped = Array.isArray(kbStatus.skipped_files) ? kbStatus.skipped_files : [];
            const partial = Array.isArray(kbStatus.partial_files) ? kbStatus.partial_files : [];
            const fileCount = _kbIndexInt(kbStatus.file_count);
            const chunkCount = _kbIndexInt(kbStatus.chunk_count);
            const vectorCount = _kbIndexInt(kbStatus.vector_count);
            const report = forcedReport !== undefined ? forcedReport : _kbIndexActiveReport(kbStatus, dirPath);
            const result = report && report.result ? report.result : null;
            const hasContent = fileCount > 0 || !!result || skipped.length > 0 || partial.length > 0;
            if (!hasContent) {
                card.style.display = 'none';
                container.innerHTML = '';
                return;
            }
            card.style.display = '';

            const mode = report ? String(report.kind || 'full') : 'snapshot';
            let modeLabel = _KB_INDEX_MODE_LABELS[mode] || '索引';
            if (mode === 'kinds' && report && report.detail && Array.isArray(report.detail.kinds) && report.detail.kinds.length) {
                modeLabel += ' · ' + report.detail.kinds.join('/');
            }
            const hasIssues = skipped.length > 0 || partial.length > 0;
            const truncated = report && result ? _kbIndexInt(result.truncated_chunks) : 0;
            const resplit = report && result ? _kbIndexInt(result.resplit_chunks) : 0;
            const budgetBad = truncated > 0 || resplit > 0;
            let status = { tone: 'ok', text: '完成' };
            if (!report) {
                if (kbStatus.last_error) status = { tone: 'err', text: '上次失败' };
                else if (kbStatus.building) status = { tone: 'info', text: '索引中' };
                else if (kbStatus.stale) status = { tone: 'warn', text: '需重建' };
                else if (hasIssues) status = { tone: 'warn', text: '有缺口' };
                else status = { tone: 'ok', text: '健康' };
            } else if (hasIssues || budgetBad) {
                status = { tone: 'warn', text: '有待关注' };
            }

            const indexedAt = (result && _kbIndexInt(result.indexed_at)) || _kbIndexInt(kbStatus.indexed_at);
            const header = '<div class="chart-title kb-ico-amber kb-ir-header">' +
                '<div class="kb-ir-title-left">' +
                    '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M13 2L3 14h9l-1 8 10-12h-9l1-8z"/></svg>' +
                    '<span class="kb-ir-title">上一次索引结果</span>' +
                    '<span class="kb-ir-mode">' + esc(modeLabel) + '</span>' +
                    '<span class="kb-health-state kb-health-state--' + status.tone + '"><i></i>' + esc(status.text) + '</span>' +
                '</div>' +
                '<div class="kb-wide-window kb-ir-header-meta">' +
                    (indexedAt > 0 ? '<div>' + esc(_kbIndexTimeLabel(indexedAt)) + ' · ' + esc(_kbIndexRel(indexedAt)) + '</div>' : '<div>尚无索引时间</div>') +
                    '<div>库内 ' + _kbIndexFmtInt(fileCount) + ' 文件 · ' + _kbIndexFmtInt(chunkCount) + ' 切片 · ' + _kbIndexFmtInt(vectorCount) + ' 向量</div>' +
                '</div>' +
            '</div>';

            let skippedPages = 0;
            for (const s of skipped) {
                if (Array.isArray(s.pages)) skippedPages += s.pages.length;
            }
            let partialPages = 0;
            let partialPageTotal = 0;
            for (const p of partial) {
                if (Array.isArray(p.skipped_pages)) partialPages += p.skipped_pages.length;
                partialPageTotal += _kbIndexInt(p.page_count);
            }

            const kpiTimeValue = (ms) => {
                const n = _kbIndexInt(ms);
                if (n <= 0) return '—';
                if (n < 1000) return Math.round(n) + '<small>ms</small>';
                if (n < 60000) return (n / 1000).toFixed(n < 10000 ? 1 : 0) + '<small>s</small>';
                return (n / 60000).toFixed(1) + '<small>min</small>';
            };
            const issuesCount = skipped.length + partial.length;
            const issueTone = (hasIssues || budgetBad || (!report && (kbStatus.last_error || kbStatus.stale)))
                ? { accent: '#d97706', soft: 'rgba(217, 119, 6, 0.09)' }
                : { accent: '#16a34a', soft: 'rgba(22, 163, 74, 0.09)' };
            const issueSub = hasIssues
                ? '未入库 ' + skipped.length + ' · 部分索引 ' + partial.length + (partialPages > 0 ? ' · 缺 ' + partialPages + ' 页' : '')
                : '无未入库或部分索引文件';

            let kpiHtml = '';
            const timings = (result && result.timings) || {};
            if (report && result) {
                const rebuilt = _kbIndexInt(result.rebuilt_files);
                const reused = _kbIndexInt(result.reused_files);
                const removed = _kbIndexInt(result.removed_files);
                const processedFiles = mode === 'full' ? rebuilt : _kbIndexInt(result.file_count);
                const processedChunks = mode === 'full' ? _kbIndexInt(timings.chunks) : _kbIndexInt(result.chunk_count);
                const backendMs = _kbIndexInt(timings.total_ms);
                const totalMs = backendMs > 0 ? backendMs : _kbIndexInt(report.elapsedMs);
                const filesPerSec = totalMs > 0 && processedFiles > 0 ? (processedFiles * 1000 / totalMs) : 0;
                const chunksPerSec = totalMs > 0 && processedChunks > 0 ? (processedChunks * 1000 / totalMs) : 0;
                const avgChunks = processedFiles > 0 ? (processedChunks / processedFiles).toFixed(1) : '—';
                const processSub = mode === 'full'
                    ? '重建 ' + rebuilt + ' · 复用 ' + reused + ' · 移除 ' + removed
                    : (mode === 'incremental'
                        ? '新增 ' + _kbIndexInt(result.file_count) + ' · 移除 ' + removed
                        : '重建 ' + processedFiles + ' · 移除 ' + removed);
                kpiHtml = '<div class="wide-kpis">' +
                    _kbeKpiHtml({
                        icon: 'layers', accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)',
                        label: '本次处理文件', value: _kbIndexFmtInt(processedFiles) + '<small>个</small>', sub: processSub,
                    }) +
                    _kbeKpiHtml({
                        icon: 'tokens', accent: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)',
                        label: '本次写入切片', value: _kbIndexFmtInt(processedChunks) + '<small>块</small>', sub: '平均 ' + avgChunks + ' / 文件',
                    }) +
                    _kbeKpiHtml({
                        icon: 'clock', accent: '#0891b2', soft: 'rgba(8, 145, 178, 0.08)',
                        label: '总耗时', value: kpiTimeValue(totalMs),
                        sub: filesPerSec > 0 ? filesPerSec.toFixed(1) + ' 文件/s · ' + chunksPerSec.toFixed(0) + ' 切片/s' : '未记录吞吐',
                    }) +
                    _kbeKpiHtml({
                        icon: 'warn', accent: issueTone.accent, soft: issueTone.soft,
                        label: '问题文件', value: _kbIndexFmtInt(issuesCount) + '<small>个</small>', sub: issueSub,
                    }) +
                '</div>';
            } else {
                const avgChunks = fileCount > 0 ? (chunkCount / fileCount).toFixed(1) : '—';
                const vectorPct = chunkCount > 0 ? Math.round(Math.min(100, vectorCount / chunkCount * 100)) : null;
                kpiHtml = '<div class="wide-kpis">' +
                    _kbeKpiHtml({
                        icon: 'layers', accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)',
                        label: '已入库文件', value: _kbIndexFmtInt(fileCount) + '<small>个</small>',
                        sub: _kbIndexInt(totalFiles) > 0 ? '扫描 ' + _kbIndexFmtInt(totalFiles) + ' 个文件' : '当前库内统计',
                    }) +
                    _kbeKpiHtml({
                        icon: 'tokens', accent: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)',
                        label: '切片', value: _kbIndexFmtInt(chunkCount) + '<small>块</small>', sub: '平均 ' + avgChunks + ' / 文件',
                    }) +
                    _kbeKpiHtml({
                        icon: 'target', accent: '#0891b2', soft: 'rgba(8, 145, 178, 0.08)',
                        label: '向量', value: _kbIndexFmtInt(vectorCount) + '<small>条</small>',
                        sub: vectorPct == null ? '暂无切片' : '切片覆盖 ' + vectorPct + '%',
                    }) +
                    _kbeKpiHtml({
                        icon: 'warn', accent: issueTone.accent, soft: issueTone.soft,
                        label: '问题文件', value: _kbIndexFmtInt(issuesCount) + '<small>个</small>', sub: issueSub,
                    }) +
                '</div>';
            }

            let timingHtml = '';
            if (report && result) {
                const stages = [
                    { label: '扫描', value: _kbIndexInt(timings.scan_ms), color: '#2563eb' },
                    { label: '转换 / 分块', value: _kbIndexInt(timings.prepare_ms), color: '#7c3aed' },
                    { label: '向量化', value: _kbIndexInt(timings.embed_ms), color: '#0d9488' },
                    { label: '写入', value: _kbIndexInt(timings.write_ms), color: '#d97706' },
                ];
                const backgroundMs = _kbIndexInt(timings.optimize_ms) + _kbIndexInt(timings.ivf_ms);
                if (backgroundMs > 0) stages.push({ label: '后台整理', value: backgroundMs, color: '#64748b' });
                const stageMax = Math.max.apply(null, stages.map((s) => s.value).concat([1]));
                const hasStageTiming = stages.some((s) => s.value > 0);
                const totalMs = _kbIndexInt(timings.total_ms) || _kbIndexInt(report.elapsedMs);
                const stageHtml = stages.map((stage) => {
                    const width = stage.value > 0 ? Math.max(3, Math.round(stage.value / stageMax * 100)) : 0;
                    return '<div class="kb-ir-stage">' +
                        '<div class="kb-ir-stage-head"><span class="kb-ir-stage-dot" style="background:' + stage.color + '"></span><span>' + esc(stage.label) + '</span><b>' + esc(_kbIndexFmtMs(stage.value)) + '</b></div>' +
                        '<div class="kb-ir-stage-track"><i style="width:' + width + '%;background:' + stage.color + '"></i></div>' +
                    '</div>';
                }).join('');
                timingHtml = '<section class="wide-block kb-ir-timing" title="各阶段是并行流水线的墙钟占用时间，可能重叠；横条按最长阶段归一显示">' +
                    '<div class="wide-block-head"><span>耗时拆解</span><span class="wide-block-hint">' + esc(hasStageTiming ? '并行阶段 · 条形按最长阶段归一' : '') + '</span></div>' +
                    (hasStageTiming
                        ? '<div class="kb-ir-stages">' + stageHtml + '</div>'
                        : '<div class="kb-ir-empty-note">' + esc(mode === 'full' ? '本次索引未采集到分段耗时。' : '增量 / 按类型重建只记录总耗时 ' + _kbIndexFmtMs(totalMs) + '，未采集分段明细。') + '</div>') +
                    '<div class="wide-kpi-sub kb-ir-budget' + (budgetBad ? ' is-bad' : '') + '">切片完整性：截断 ' + _kbIndexFmtInt(truncated) + ' · 重切 ' + _kbIndexFmtInt(resplit) + '</div>' +
                '</section>';
            }

            const reasons = _kbIndexReasonSummary(skipped, partial);
            let reasonHtml;
            if (reasons.length) {
                const totalReasonFiles = reasons.reduce((sum, item) => sum + item.files, 0) || 1;
                const bar = reasons.map((item) =>
                    '<i style="width:' + (item.files / totalReasonFiles * 100).toFixed(2) + '%;background:' + item.color + '" title="' +
                        esc(item.label + '：' + item.files + ' 个文件' + (item.pages > 0 ? ' · ' + item.pages + ' 页' : '')) + '"></i>'
                ).join('');
                const legend = reasons.map((item) =>
                    '<span class="kb-ir-reason-chip" title="' + esc(item.label + '：' + item.files + ' 个文件' + (item.pages > 0 ? ' · ' + item.pages + ' 页' : '')) + '">' +
                        '<i style="background:' + item.color + '"></i><span>' + esc(item.label) + '</span><b>' + _kbIndexFmtInt(item.files) + '</b>' +
                        (item.pages > 0 ? '<em>' + _kbIndexFmtInt(item.pages) + ' 页</em>' : '') +
                    '</span>'
                ).join('');
                reasonHtml = '<section class="wide-block kb-ir-reasons">' +
                    '<div class="wide-block-head"><span>问题原因分布</span><span class="wide-block-hint">按问题文件数</span></div>' +
                    '<div class="kb-ir-reason-bar" role="img" aria-label="问题原因分布">' + bar + '</div>' +
                    '<div class="kb-ir-reason-legend">' + legend + '</div>' +
                '</section>';
            } else {
                reasonHtml = '<section class="wide-block kb-ir-quiet">' +
                    '<div class="kb-ir-quiet-icon">✓</div><div><div class="kb-ir-quiet-title">没有未入库或部分索引文件</div><div class="kb-ir-quiet-desc">已扫描文档全部完整入库。</div></div>' +
                '</section>';
            }

            let listsHtml = '';
            if (hasIssues) {
                const skippedRows = skipped.map((s) => {
                    const meta = _kbIndexMeta(s.code);
                    const full = (s.rel_path || '') + ' — ' + (s.reason || '');
                    return '<div class="kb-ir-issue">' +
                        '<span class="kb-ir-issue-dot" style="background:' + meta.color + '"></span>' +
                        '<div class="kb-ir-issue-body">' +
                            '<div class="kb-ir-issue-line"><span class="kb-ir-issue-path" title="' + esc(s.rel_path || '') + '">' + esc(s.rel_path || '') + '</span>' +
                                '<span class="kb-ir-issue-tag" style="color:' + meta.color + ';background:' + meta.color + '1a;">' + esc(meta.label) + '</span></div>' +
                            '<div class="kb-ir-issue-reason" title="' + esc(full) + '">' + esc(s.reason || '') + '</div>' +
                        '</div>' +
                    '</div>';
                }).join('');
                const partialRows = partial.map((p) => {
                    const pages = Array.isArray(p.skipped_pages) ? p.skipped_pages : [];
                    const diagText = (Array.isArray(p.diagnostics) && p.diagnostics[0] && p.diagnostics[0].detail)
                        ? String(p.diagnostics[0].detail)
                        : '';
                    const pageText = pages.length
                        ? '缺第 ' + pages.join('、') + ' 页 / 共 ' + (p.page_count || '?') + ' 页'
                        : '共 ' + (p.page_count || '?') + ' 页';
                    const reasonText = diagText ? pageText + ' · ' + diagText : pageText;
                    return '<div class="kb-ir-issue">' +
                        '<span class="kb-ir-issue-dot" style="background:#ea580c"></span>' +
                        '<div class="kb-ir-issue-body">' +
                            '<div class="kb-ir-issue-line"><span class="kb-ir-issue-path" title="' + esc(p.rel_path || '') + '">' + esc(p.rel_path || '') + '</span>' +
                                '<span class="kb-ir-issue-tag" style="color:#b45309;background:rgba(217,119,6,.12);">缺 ' + pages.length + ' 页</span></div>' +
                            '<div class="kb-ir-issue-reason" title="' + esc((p.rel_path || '') + ' — ' + reasonText) + '">' + esc(reasonText) + '</div>' +
                        '</div>' +
                    '</div>';
                }).join('');
                listsHtml = '<div class="wide-grid kb-ir-issue-grid">' +
                    '<section class="wide-block kb-ir-issue-col kb-ir-issue-col--skipped">' +
                        '<div class="wide-block-head"><span class="kb-ir-issue-col-title">未入库 <b>' + _kbIndexFmtInt(skipped.length) + '</b></span>' +
                            '<span class="wide-block-hint">' + esc(skippedPages > 0 ? '整文件未进入索引 · ' + skippedPages + ' 页需 OCR' : '整文件未进入索引') + '</span></div>' +
                        (skipped.length ? '<div class="kb-ir-issue-scroll" tabindex="0" role="region" aria-label="未入库文件列表，可滚动查看全部" title="滚动查看全部未入库文件">' + skippedRows + '</div>' : '<div class="kb-ir-issue-empty">✓ 无未入库文件</div>') +
                    '</section>' +
                    '<section class="wide-block kb-ir-issue-col kb-ir-issue-col--partial">' +
                        '<div class="wide-block-head"><span class="kb-ir-issue-col-title">部分索引 <b>' + _kbIndexFmtInt(partial.length) + '</b></span>' +
                            '<span class="wide-block-hint">' + esc(partialPages > 0 ? '缺 ' + partialPages + ' 页 / 共 ' + partialPageTotal + ' 页' : '已入库但存在缺页') + '</span></div>' +
                        (partial.length ? '<div class="kb-ir-issue-scroll" tabindex="0" role="region" aria-label="部分索引文件列表，可滚动查看全部" title="滚动查看全部部分索引文件">' + partialRows + '</div>' : '<div class="kb-ir-issue-empty">✓ 无部分索引文件</div>') +
                    '</section>' +
                '</div>';
            }

            const insightsHtml = '<div class="wide-grid kb-ir-insights' + (timingHtml ? '' : ' kb-ir-insights--single') + '">' + timingHtml + reasonHtml + '</div>';
            container.innerHTML = header + kpiHtml + insightsHtml + listsHtml;
        }

        /**
         * 模型信息卡片：同时展示 Embedding（向量）与 Reranker（精排）两个模型的信息和状态。
         * 名称/维度/窗口等均来自后端真实运行值，前端不再使用旧模型的硬编码兜底名。
         */
        function renderModelInfo(embInfo, rerankerInfo) {
            const container = document.getElementById('kb-model-info');
            if (!container) return;

            const esc = (v) => escapeHtml(String(v == null ? '' : v));
            const positiveNum = (v) => (Number.isFinite(Number(v)) && Number(v) > 0 ? String(Number(v)) : '—');

            // ── Embedding 模型 ──
            const embStatus = String(embInfo?.status || '');
            let embBadge;
            if (embStatus === 'loaded') {
                embBadge = { tone: 'ok', text: '已就绪', tip: 'Embedding 模型已加载，可用于向量化' };
            } else if (embStatus === 'downloading') {
                embBadge = { tone: 'warn', text: '下载中', tip: 'Embedding 模型正在后台下载' };
            } else if (embStatus === 'error') {
                embBadge = { tone: 'err', text: '加载失败', tip: String(embInfo?.error || 'Embedding 模型加载失败') };
            } else {
                embBadge = { tone: 'muted', text: '未知', tip: '未能获取 Embedding 模型状态' };
            }
            const embDim = positiveNum(embInfo?.dimension);
            const embWindow = positiveNum(embInfo?.max_position_embeddings);

            // ── Reranker 模型：同时展示精排开关状态与模型可用状态 ──
            const rr = rerankerInfo || {};
            const rrEnabled = !!rr.enabled;
            let rrBadge;
            if (!rerankerInfo) {
                rrBadge = { tone: 'muted', text: '未知', tip: '未能获取 Reranker 模型状态' };
            } else if (!rrEnabled) {
                rrBadge = { tone: 'muted', text: '未启用', tip: '精排开关已关闭，检索不使用 Reranker 模型' };
            } else if (rr.loaded) {
                rrBadge = { tone: 'ok', text: '已加载', tip: 'Reranker 模型已在内存中加载，精排生效' };
            } else if (rr.cached) {
                rrBadge = { tone: 'ok', text: '已就绪', tip: 'Reranker 模型已下载，首次精排时按需加载' };
            } else if (rr.downloading) {
                rrBadge = { tone: 'warn', text: '下载中', tip: 'Reranker 模型正在后台下载' };
            } else if (rr.error) {
                rrBadge = { tone: 'err', text: '下载失败', tip: String(rr.error) };
            } else {
                rrBadge = { tone: 'muted', text: '未下载', tip: 'Reranker 模型尚未下载，首次检索时自动下载' };
            }
            const rrFileState = !rerankerInfo ? '—' : (rr.cached ? '已下载' : (rr.downloading ? '下载中' : '未下载'));
            const rrWindow = positiveNum(rr.max_length);

            const embError = embInfo?.error ? String(embInfo.error) : '';
            const rrError = (rrEnabled && rr.error && !rr.cached) ? String(rr.error) : '';

            const spec = (label, value) =>
                '<span class="kb-model-spec"><span>' + esc(label) + '</span><b>' + esc(value) + '</b></span>';
            const badge = (b) =>
                '<span class="kb-model-badge kb-model-badge--' + b.tone + '" title="' + esc(b.tip) + '"><i></i>' + esc(b.text) + '</span>';
            const errorLine = (message) =>
                message ? '<div class="kb-model-error" title="' + esc(message) + '">' + esc(message) + '</div>' : '';
            const modelName = (name) =>
                '<div class="kb-model-name" title="' + esc(name || '') + '">' + esc(name || '未知') + '</div>';

            container.innerHTML =
                '<div class="kb-model-item">' +
                    '<div class="kb-model-head">' +
                        '<span class="kb-model-role">Embedding 模型</span>' +
                        badge(embBadge) +
                    '</div>' +
                    modelName(embInfo?.model_name) +
                    '<div class="kb-model-specs">' +
                        spec('向量维度', embDim === '—' ? '—' : embDim) +
                        spec('输入窗口', embWindow === '—' ? '—' : embWindow + ' tokens') +
                    '</div>' +
                    errorLine(embError) +
                '</div>' +
                '<div class="kb-model-item">' +
                    '<div class="kb-model-head">' +
                        '<span class="kb-model-role">Reranker 模型</span>' +
                        badge(rrBadge) +
                    '</div>' +
                    modelName(rerankerInfo ? rr.model_name : '') +
                    '<div class="kb-model-specs">' +
                        spec('输入窗口', rrWindow === '—' ? '—' : rrWindow + ' tokens') +
                        spec('模型文件', rrFileState) +
                    '</div>' +
                    errorLine(rrError) +
                '</div>';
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
                            axisLabel: { fontSize: 12 }
                        },
                        yAxis: {
                            type: 'value',
                            name: '次数',
                            nameTextStyle: { fontSize: 12 },
                            axisLabel: { fontSize: 12 }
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
                    trendContainer.innerHTML = '<div style="font-size:12px;color:var(--t3);width:100%;text-align:center;justify-content:center;">暂无趋势数据</div>';
                }
            }
        }

        const _KBS_SOURCE_META = {
            attached: { label: '会话挂载', color: '#0d9488', soft: 'rgba(13, 148, 136, 0.08)' },
            manual: { label: '手动触发', color: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)' },
            llm: { label: '模型自主', color: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)' },
        };

        const _KBS_ERROR_META = {
            failed: { label: '执行失败', color: '#ef4444' },
            cancelled: { label: '已取消', color: '#94a3b8' },
            PARSE_FALLBACK: { label: '解析回退', color: '#f59e0b' },
            HEADER_REPAIRED: { label: '表头修复', color: '#6366f1' },
        };

        const _KBE_ICONS = {
            bars: '<path d="M4 20V10M10 20V4M16 20v-7M22 20H2"/>',
            clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
            warn: '<path d="M10.3 3.9 2.4 18a2 2 0 0 0 1.7 3h15.8a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/><path d="M12 9v4M12 17h.01"/>',
            source: '<path d="m9 9 5 12 2-5 5-2-12-5z"/><path d="M4 4l2 2M4 12l2-1M12 4l-1 2"/>',
            layers: '<path d="m12 3 9 5-9 5-9-5 9-5z"/><path d="m3 12 9 5 9-5M3 16l9 5 9-5"/>',
            target: '<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="4"/>',
            check: '<circle cx="12" cy="12" r="9"/><path d="m8 12 2.5 2.5L16 9"/>',
            terminal: '<path d="m5 7 4 4-4 4M12 16h6"/>',
            gauge: '<path d="M4 14a8 8 0 1 1 16 0"/><path d="m12 14 3-4"/><circle cx="12" cy="14" r="1"/>',
            branch: '<circle cx="6" cy="5" r="2.2"/><circle cx="18" cy="5" r="2.2"/><circle cx="12" cy="18" r="2.2"/><path d="M7.7 6.8 10.7 16M16.3 6.8 13.3 16M8.2 5h7.6"/>',
            tokens: '<ellipse cx="12" cy="6" rx="7" ry="3"/><path d="M5 6v6c0 1.7 3.1 3 7 3s7-1.3 7-3V6"/><path d="M5 12v6c0 1.7 3.1 3 7 3s7-1.3 7-3v-6"/>',
        };

        function _kbeIcon(name) {
            return '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" ' +
                'stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
                (_KBE_ICONS[name] || _KBE_ICONS.bars) + '</svg>';
        }

        function _kbeRateTone(rate) {
            if (rate >= 0.95) return { accent: '#16a34a', soft: 'rgba(22, 163, 74, 0.09)' };
            if (rate >= 0.85) return { accent: '#d97706', soft: 'rgba(217, 119, 6, 0.09)' };
            return { accent: '#dc2626', soft: 'rgba(220, 38, 38, 0.08)' };
        }

        function _kbeKpiHtml(item) {
            return '<div class="wide-kpi" style="--kpi-accent:' + item.accent + ';--kpi-soft:' + item.soft + '">' +
                '<div class="wide-kpi-top">' +
                    '<span class="wide-kpi-icon" aria-hidden="true">' + _kbeIcon(item.icon) + '</span>' +
                    '<span class="wide-kpi-label">' + item.label + '</span>' +
                    '<div class="wide-kpi-value">' + item.value + '</div>' +
                '</div>' +
                '<span class="wide-kpi-sub">' + item.sub + '</span>' +
            '</div>';
        }

        const _skillPanelState = {
            query: '',
            scope: 'all',
            sortKey: 'total_calls',
            sortDir: 'desc',
            onlyFailed: false,
            expanded: new Set(),
        };
        let _skillMetricsCache = null;

        function _kbsSortButton(key, label) {
            const active = _skillPanelState.sortKey === key;
            const arrow = active ? (_skillPanelState.sortDir === 'asc' ? '↑' : '↓') : '↕';
            return '<button type="button" class="kbs-sort' + (active ? ' is-active' : '') +
                '" data-sort="' + key + '" title="按' + escapeHtml(label) + '排序">' +
                escapeHtml(label) + '<span class="kbs-arrow">' + arrow + '</span></button>';
        }

        function _kbsAggregateSources(list) {
            const totals = {};
            for (const s of list) {
                const map = (s && s.activation_sources) || {};
                for (const [key, value] of Object.entries(map)) {
                    const n = Number(value) || 0;
                    if (n > 0) totals[key] = (totals[key] || 0) + n;
                }
            }
            const palette = [
                { color: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)' },
                { color: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)' },
                { color: '#0d9488', soft: 'rgba(13, 148, 136, 0.08)' },
                { color: '#d97706', soft: 'rgba(217, 119, 6, 0.09)' },
                { color: '#db2777', soft: 'rgba(219, 39, 119, 0.08)' },
                { color: '#64748b', soft: 'rgba(100, 116, 139, 0.08)' },
            ];
            const rows = Object.entries(totals).map(([key, count], i) => {
                const fallback = palette[i % palette.length];
                const meta = _KBS_SOURCE_META[key] || { label: key, color: fallback.color, soft: fallback.soft };
                return { key, label: meta.label, color: meta.color, soft: meta.soft, count };
            }).sort((a, b) => b.count - a.count || a.key.localeCompare(b.key));
            const total = rows.reduce((sum, r) => sum + r.count, 0);
            rows.forEach(r => { r.share = total > 0 ? r.count / total : 0; });
            return { rows, total };
        }

        function _kbsAggregateErrors(list, failures) {
            const totals = {};
            for (const s of list) {
                const map = (s && s.error_codes) || {};
                for (const [key, value] of Object.entries(map)) {
                    const n = Number(value) || 0;
                    if (n > 0) totals[key] = (totals[key] || 0) + n;
                }
            }
            const coded = Object.values(totals).reduce((sum, n) => sum + n, 0);
            const uncoded = Math.max(0, (Number(failures) || 0) - coded);
            if (uncoded > 0) totals.__uncoded = (totals.__uncoded || 0) + uncoded;
            const palette = ['#ef4444', '#f59e0b', '#6366f1', '#94a3b8', '#0d9488', '#db2777'];
            const rows = Object.entries(totals).filter(([, count]) => count > 0).map(([key, count], i) => {
                if (key === '__uncoded') return { key, label: '未记录错误码', color: '#94a3b8', count };
                const meta = _KBS_ERROR_META[key] || { label: key, color: palette[i % palette.length] };
                return { key, label: meta.label, color: meta.color, count };
            }).sort((a, b) => b.count - a.count || a.key.localeCompare(b.key));
            const total = rows.reduce((sum, r) => sum + r.count, 0);
            rows.forEach(r => { r.share = total > 0 ? r.count / total : 0; });
            return { rows, total };
        }

        function _kbsKpiHtml(metrics) {
            const int = _assetFmtInt;
            const totalDispatches = Number(metrics.total_dispatches) || 0;
            const matched = Number(metrics.matched_dispatches) || 0;
            const hitRate = Number(metrics.dispatch_hit_rate) || 0;
            const totalExecutions = Number(metrics.total_executions) || 0;
            const totalSuccesses = Number(metrics.total_successes) || 0;
            const totalFailures = Number(metrics.total_failures) || 0;
            const successRate = Number(metrics.global_success_rate) || 0;
            const avgDuration = Number(metrics.global_avg_duration_ms) || 0;
            const successTone = _kbeRateTone(successRate);
            const avgText = totalExecutions > 0 ? _kbeDurationText(avgDuration) : '—';
            return '<div class="wide-kpis">' +
                _kbeKpiHtml({
                    icon: 'layers', accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)',
                    label: '调度次数', value: int(totalDispatches) + '<small>次</small>',
                    sub: '命中 ' + int(matched) + ' 次 · 每次请求先走技能调度'
                }) +
                _kbeKpiHtml({
                    icon: 'target', accent: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)',
                    label: '调度命中率', value: _kbePctNumber(hitRate) + '<small>%</small>',
                    sub: '命中 ' + int(matched) + ' / 调度 ' + int(totalDispatches) + ' 次'
                }) +
                _kbeKpiHtml({
                    icon: 'check', accent: successTone.accent, soft: successTone.soft,
                    label: '执行成功率', value: _kbePctNumber(successRate) + '<small>%</small>',
                    sub: totalExecutions > 0 ? '成功 ' + int(totalSuccesses) + ' · 失败 ' + int(totalFailures) : '暂无执行记录'
                }) +
                _kbeKpiHtml({
                    icon: 'clock', accent: '#0891b2', soft: 'rgba(8, 145, 178, 0.08)',
                    label: '平均执行耗时', value: avgText,
                    sub: '共 ' + int(totalExecutions) + ' 次技能执行'
                }) +
            '</div>';
        }

        function _kbsSkillRowHtml(s) {
            const esc = escapeHtml;
            const int = _assetFmtInt;
            const scope = String(s.scope || '');
            const skillId = String(s.skill_id || '');
            const key = scope + ':' + skillId;
            const expanded = _skillPanelState.expanded.has(key);
            const rate = Number(s.success_rate) || 0;
            const rateWidth = Math.max(0, Math.min(100, rate * 100));
            const rateColor = rate >= 0.98 ? '#22c55e' : (rate >= 0.9 ? '#f59e0b' : '#ef4444');
            const rateClass = rate >= 0.98 ? 'rate-ok' : (rate >= 0.9 ? 'rate-warn' : 'rate-bad');
            const sources = Object.entries(s.activation_sources || {})
                .map(([k, v]) => [k, Number(v) || 0])
                .filter(e => e[1] > 0)
                .sort((a, b) => b[1] - a[1]);
            const sourceHtml = sources.length
                ? sources.map(([k, v], i) => {
                    const meta = _KBS_SOURCE_META[k];
                    const color = meta ? meta.color : ['#64748b', '#94a3b8', '#0d9488'][i % 3];
                    return '<span class="kbs-source-chip" title="' + esc(meta ? meta.label : k) + '">' +
                        '<i class="kbs-dot" style="background:' + color + '"></i>' + esc(k) + '×' + int(v) + '</span>';
                }).join('')
                : '<span class="wide-block-hint">—</span>';
            const avg = Number(s.avg_duration_ms) || 0;
            const avgClass = avg >= 500 ? 'dur-slow' : '';
            const row = '<tr class="kbs-skill-row' + (expanded ? ' is-expanded' : '') + '">' +
                '<td><div class="kbs-skill-cell">' +
                    '<button type="button" class="kbs-expand" data-expand="' + esc(key) + '" aria-expanded="' + expanded + '" title="查看技能详情">' +
                        '<span class="kbs-caret">▸</span><span class="kbs-skill-name">' + esc(skillId) + '</span>' +
                    '</button>' +
                    '<span class="kbs-scope-tag">' + esc(scope || '—') + '</span>' +
                '</div></td>' +
                '<td>' + int(s.total_calls) + '</td>' +
                '<td><div class="kbs-rate-cell">' +
                    '<span class="kbs-rate-track"><i style="width:' + rateWidth.toFixed(1) + '%;background:' + rateColor + '"></i></span>' +
                    '<span class="kbs-rate-text ' + rateClass + '">' + _kbePctText(rate) + '</span>' +
                '</div></td>' +
                '<td class="' + avgClass + '">' + _kbeMsText(avg) + '</td>' +
                '<td>' + _kbeMsText(s.p95_duration_ms) + '</td>' +
                '<td><div class="kbs-source-chips">' + sourceHtml + '</div></td>' +
            '</tr>';
            if (!expanded) return row;
            const errorParts = Object.entries(s.error_codes || {})
                .map(([k, v]) => [k, Number(v) || 0])
                .filter(e => e[1] > 0)
                .map(([k, v]) => {
                    const meta = _KBS_ERROR_META[k];
                    return esc(meta ? meta.label : k) + '×' + int(v);
                });
            const lastCall = _assetFmtRelative(s.last_call_at) || '—';
            const detail = '<tr class="kbs-detail-row"><td colspan="6"><div class="kbs-detail-grid">' +
                '<div><span>P50 耗时</span><b>' + esc(_kbeMsText(s.p50_duration_ms)) + '</b></div>' +
                '<div><span>平均匹配分</span><b>' + esc((Number(s.avg_match_score) || 0).toFixed(2)) + '</b></div>' +
                '<div><span>最近调用</span><b>' + esc(lastCall) + '</b></div>' +
                '<div><span>错误码</span><b>' + (errorParts.length ? errorParts.join(' · ') : '无') + '</b></div>' +
            '</div></td></tr>';
            return row + detail;
        }

        function _kbsUpdateSkillTable() {
            const tbody = document.getElementById('kbs-table-body');
            const container = document.getElementById('kb-skill-metrics');
            if (!tbody || !container) return;
            const list = (_skillMetricsCache && Array.isArray(_skillMetricsCache.skills)) ? _skillMetricsCache.skills : [];
            const st = _skillPanelState;
            const q = String(st.query || '').trim().toLowerCase();
            const filtered = list.filter(s => {
                if (st.scope !== 'all' && String(s.scope || '') !== st.scope) return false;
                if (st.onlyFailed && !(Number(s.failure_count) > 0)) return false;
                if (q) {
                    const hay = (String(s.skill_id || '') + ' ' + String(s.scope || '')).toLowerCase();
                    if (hay.indexOf(q) < 0) return false;
                }
                return true;
            });
            const dir = st.sortDir === 'asc' ? 1 : -1;
            filtered.sort((a, b) => {
                if (st.sortKey === 'skill_id') {
                    const av = String(a.skill_id || '');
                    const bv = String(b.skill_id || '');
                    return av.localeCompare(bv, 'zh-CN') * dir || String(a.scope || '').localeCompare(String(b.scope || ''), 'zh-CN');
                }
                const av = Number(a[st.sortKey]) || 0;
                const bv = Number(b[st.sortKey]) || 0;
                if (av !== bv) return (av - bv) * dir;
                return String(a.skill_id || '').localeCompare(String(b.skill_id || ''), 'zh-CN');
            });
            tbody.innerHTML = filtered.length
                ? filtered.map(_kbsSkillRowHtml).join('')
                : '<tr><td colspan="6" class="kbe-empty" style="text-align:center;padding:1rem 0;">没有匹配筛选条件的技能</td></tr>';
            const countEl = document.getElementById('kbs-count');
            if (countEl) {
                countEl.textContent = filtered.length === list.length
                    ? '共 ' + list.length + ' 个技能'
                    : '显示 ' + filtered.length + ' / ' + list.length + ' 个技能';
            }
            container.querySelectorAll('.kbs-sort').forEach(btn => {
                const active = btn.dataset.sort === st.sortKey;
                btn.classList.toggle('is-active', active);
                const arrow = btn.querySelector('.kbs-arrow');
                if (arrow) arrow.textContent = active ? (st.sortDir === 'asc' ? '↑' : '↓') : '↕';
            });
        }

        function renderSkillMetrics(metrics) {
            const container = document.getElementById('kb-skill-metrics');
            const summaryEl = document.getElementById('kb-skill-summary');
            if (!container) return;
            const list = (metrics && Array.isArray(metrics.skills)) ? metrics.skills : [];
            const hasData = !!metrics && (Number(metrics.total_dispatches) > 0 || Number(metrics.total_executions) > 0 || list.length > 0);
            if (!hasData) {
                _skillMetricsCache = null;
                if (summaryEl) summaryEl.textContent = '';
                container.innerHTML = '<div class="kbe-empty">暂无执行数据，使用 /技能名 或挂载技能后刷新查看</div>';
                return;
            }
            _skillMetricsCache = metrics;
            const st = _skillPanelState;
            const scopes = Array.from(new Set(list.map(s => String(s.scope || '')).filter(Boolean))).sort();
            if (st.scope !== 'all' && scopes.indexOf(st.scope) < 0) st.scope = 'all';
            if (summaryEl) summaryEl.textContent = '全局 · ' + list.length + ' 个技能 · 每技能最多 50 条执行明细';
            if (!list.length) {
                container.innerHTML = _kbsKpiHtml(metrics) +
                    '<div class="wide-block"><div class="kbe-empty">已产生调度但尚无执行记录</div></div>';
                container.oninput = null;
                container.onchange = null;
                container.onclick = null;
                return;
            }

            const esc = escapeHtml;
            const int = _assetFmtInt;
            const totalExecutions = Number(metrics.total_executions) || 0;
            const totalSuccesses = Number(metrics.total_successes) || 0;
            const totalFailures = Number(metrics.total_failures) || 0;
            const successRate = Number(metrics.global_success_rate) || 0;
            const avgDuration = Number(metrics.global_avg_duration_ms) || 0;
            const sourceAgg = _kbsAggregateSources(list);
            const errorAgg = _kbsAggregateErrors(list, totalFailures);

            let busiest = null;
            let slowest = null;
            let risky = null;
            for (const s of list) {
                if (!busiest || (Number(s.total_calls) || 0) > (Number(busiest.total_calls) || 0)) busiest = s;
                if (!slowest || (Number(s.avg_duration_ms) || 0) > (Number(slowest.avg_duration_ms) || 0)) slowest = s;
                if (Number(s.failure_count) > 0 && (!risky ||
                    (Number(s.failure_count) || 0) > (Number(risky.failure_count) || 0) ||
                    ((Number(s.failure_count) || 0) === (Number(risky.failure_count) || 0) &&
                        (Number(s.success_rate) || 0) < (Number(risky.success_rate) || 0)))) {
                    risky = s;
                }
            }


            const insights = [];
            if (busiest) {
                const calls = Number(busiest.total_calls) || 0;
                const share = totalExecutions > 0 ? calls / totalExecutions : 0;
                insights.push({
                    label: '调用最高',
                    main: String(busiest.skill_id || '—'),
                    value: int(calls) + '<small>次</small>',
                    sub: '占执行总量 ' + _kbePctNumber(share) + '%',
                    accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)', icon: 'bars'
                });
            }
            if (slowest) {
                const slowestAvg = Number(slowest.avg_duration_ms) || 0;
                let sub = '当前统计窗口内平均耗时最高';
                if (avgDuration > 0 && slowestAvg > 0) {
                    sub = '整体均值 ' + _kbeDurationText(avgDuration) + ' · ' + (slowestAvg / avgDuration).toFixed(1) + '×';
                }
                insights.push({
                    label: '平均耗时最高',
                    main: String(slowest.skill_id || '—'),
                    value: _kbeDurationText(slowestAvg),
                    sub,
                    accent: '#d97706', soft: 'rgba(217, 119, 6, 0.09)', icon: 'clock'
                });
            }
            if (risky) {
                const riskyRate = Number(risky.success_rate) || 0;
                insights.push({
                    label: '需关注',
                    main: String(risky.skill_id || '—'),
                    value: _kbePctNumber(riskyRate) + '<small>%</small>',
                    sub: '失败 ' + int(risky.failure_count) + ' 次 · 成功率偏低',
                    accent: '#dc2626', soft: 'rgba(220, 38, 38, 0.075)', icon: 'warn'
                });
            } else {
                insights.push({
                    label: '运行稳定',
                    main: '全部成功',
                    value: _kbePctNumber(successRate) + '<small>%</small>',
                    sub: int(totalExecutions) + ' 次执行无失败',
                    accent: '#16a34a', soft: 'rgba(22, 163, 74, 0.09)', icon: 'check'
                });
            }
            if (sourceAgg.rows.length) {
                const top = sourceAgg.rows[0];
                insights.push({
                    label: '主要激活来源',
                    main: top.label,
                    value: _kbePctNumber(top.share) + '<small>%</small>',
                    sub: int(top.count) + ' 次 · 共 ' + int(sourceAgg.total) + ' 次执行',
                    accent: top.color, soft: top.soft, icon: 'source'
                });
            } else {
                insights.push({
                    label: '作用域覆盖', main: int(list.length) + ' 个技能',
                    value: scopes.length + '<small>个作用域</small>',
                    sub: '暂无激活来源数据',
                    accent: '#64748b', soft: 'rgba(100, 116, 139, 0.08)', icon: 'layers'
                });
            }
            const insightHtml = '<div class="kbs-insights" aria-label="自动洞察">' + insights.map(item =>
                '<div class="kbs-insight" style="--kbs-accent:' + item.accent + ';--kbs-soft:' + item.soft + '">' +
                    '<div class="kbs-insight-head">' +
                        '<span class="kbs-insight-icon" aria-hidden="true">' + _kbeIcon(item.icon) + '</span>' +
                        '<span class="kbs-insight-k">' + esc(item.label) + '</span>' +
                        '<span class="kbs-insight-value">' + item.value + '</span>' +
                    '</div>' +
                    '<div class="kbs-insight-main" title="' + esc(item.main) + '">' + esc(item.main) + '</div>' +
                    '<div class="kbs-insight-v">' + esc(item.sub) + '</div>' +
                '</div>').join('') + '</div>';

            const ringColor = successRate >= 0.95 ? '#22c55e' : (successRate >= 0.85 ? '#f59e0b' : '#ef4444');
            const circumference = 2 * Math.PI * 40;
            const dash = (Math.max(0, Math.min(1, successRate)) * circumference).toFixed(1);
            const qualityHtml = '<section class="kbs-col kbs-quality">' +
                '<div class="kbs-col-head"><span>执行质量</span><span class="wide-block-hint">' + int(totalExecutions) + ' 次执行</span></div>' +
                '<div class="kbs-quality-body">' +
                    '<div class="kbs-ring-wrap">' +
                        '<svg class="kbs-ring" viewBox="0 0 100 100" role="img" aria-label="执行成功率 ' + _kbePctText(successRate) + '">' +
                            '<circle class="kbs-ring-track" cx="50" cy="50" r="40"></circle>' +
                            '<circle class="kbs-ring-value" cx="50" cy="50" r="40" stroke="' + ringColor + '" stroke-dasharray="' + dash + ' ' + circumference.toFixed(1) + '" transform="rotate(-90 50 50)"></circle>' +
                        '</svg>' +
                        '<div class="kbs-ring-center"><div class="kbs-ring-num"><b>' + _kbePctNumber(successRate) + '</b><small>%</small></div><span>成功率</span></div>' +
                    '</div>' +
                    '<div class="kbs-q-stats">' +
                        '<div class="kbs-q-row is-ok"><i class="kbs-dot" style="background:#22c55e"></i><span>成功</span><b>' + int(totalSuccesses) + '</b></div>' +
                        '<div class="kbs-q-row is-fail"><i class="kbs-dot" style="background:#ef4444"></i><span>失败</span><b>' + int(totalFailures) + '</b></div>' +
                        '<div class="kbs-q-avg"><span>平均耗时</span><b>' + esc(_kbeDurationText(avgDuration)) + '</b></div>' +
                    '</div>' +
                '</div>' +
            '</section>';

            const sourceBar = sourceAgg.total > 0
                ? sourceAgg.rows.map(r => '<i style="width:' + (r.share * 100).toFixed(1) + '%;background:' + r.color + '"></i>').join('')
                : '';
            const sourceGrid = sourceAgg.total > 0
                ? '<div class="kbs-source-grid">' + sourceAgg.rows.map(r =>
                    '<div class="kbs-source-item">' +
                        '<div class="kbs-source-top"><i class="kbs-dot" style="background:' + r.color + '"></i><span>' + esc(r.label) + '</span></div>' +
                        '<div class="kbs-source-pct">' + _kbePctNumber(r.share) + '<small>%</small></div>' +
                        '<div class="kbs-source-count">' + int(r.count) + ' 次</div>' +
                    '</div>').join('') + '</div>'
                : '<div class="kbe-empty">暂无激活来源数据</div>';
            const sourceHtml = '<section class="kbs-col">' +
                '<div class="kbs-col-head"><span>激活来源</span><span class="wide-block-hint">共 ' + int(sourceAgg.total) + ' 次</span></div>' +
                '<div class="kbs-source-bar" aria-hidden="true">' + sourceBar + '</div>' +
                sourceGrid +
            '</section>';

            const errorRows = errorAgg.rows.slice(0, 4).map(r => Object.assign({}, r));
            const restErrors = errorAgg.rows.slice(4).reduce((sum, r) => sum + r.count, 0);
            if (restErrors > 0) {
                errorRows.push({ label: '其他错误', color: '#94a3b8', count: restErrors,
                    share: errorAgg.total > 0 ? restErrors / errorAgg.total : 0 });
            }
            const errorBody = errorRows.length
                ? '<div class="kbs-error-list">' + errorRows.map(r =>
                    '<div class="kbs-error-item">' +
                        '<div class="kbs-error-row"><i class="kbs-dot" style="background:' + r.color + '"></i>' +
                            '<span>' + esc(r.label) + '</span><b>' + int(r.count) + '</b>' +
                            '<span class="kbs-error-share">' + _kbePctNumber(r.share) + '%</span></div>' +
                        '<div class="kbs-error-track"><i style="width:' + Math.max(0, Math.min(100, r.share * 100)).toFixed(1) + '%;background:' + r.color + '"></i></div>' +
                    '</div>').join('') + '</div>'
                : '<div class="kbs-good"><span class="kbs-good-icon">✓</span>' +
                    '<div><b>运行稳定</b><span>当前统计窗口内没有失败记录</span></div></div>';
            const failureShare = totalExecutions > 0 ? totalFailures / totalExecutions : 0;
            const errorHtml = '<section class="kbs-col kbs-errors">' +
                '<div class="kbs-col-head"><span>异常归因</span><span class="wide-block-hint">共 ' + int(totalFailures) + ' 次 · 占 ' + _kbePctNumber(failureShare) + '%</span></div>' +
                errorBody +
            '</section>';

            const analysisHtml = '<div class="kbs-analysis" aria-label="执行结构分析">' + qualityHtml + sourceHtml + errorHtml + '</div>';

            const scopeOptions = '<option value="all"' + (st.scope === 'all' ? ' selected' : '') + '>全部作用域</option>' +
                scopes.map(scope => '<option value="' + esc(scope) + '"' + (st.scope === scope ? ' selected' : '') + '>' + esc(scope) + '</option>').join('');
            const tableHtml = '<section class="wide-block kbs-table-block">' +
                '<div class="kbs-table-toolbar">' +
                    '<div class="kbs-table-title"><span>技能明细</span><span class="wide-block-hint" id="kbs-count"></span></div>' +
                    '<div class="kbs-tools">' +
                        '<input id="kbs-search" class="kbs-search" type="search" placeholder="搜索技能或作用域" aria-label="搜索技能或作用域" value="' + esc(st.query || '') + '">' +
                        '<select id="kbs-scope" class="kbs-select" aria-label="按作用域筛选">' + scopeOptions + '</select>' +
                        '<button type="button" id="kbs-only-failed" class="kbs-filter-btn' + (st.onlyFailed ? ' is-active' : '') + '" aria-pressed="' + st.onlyFailed + '">仅看有失败</button>' +
                        '<button type="button" id="kbs-reset" class="kbs-reset-btn" title="清除搜索和筛选，恢复默认排序">重置</button>' +
                    '</div>' +
                '</div>' +
                '<div class="kbs-table-wrap"><table class="wide-table kbs-table">' +
                    '<thead><tr>' +
                        '<th>' + _kbsSortButton('skill_id', '技能') + '</th>' +
                        '<th>' + _kbsSortButton('total_calls', '调用') + '</th>' +
                        '<th>' + _kbsSortButton('success_rate', '成功率') + '</th>' +
                        '<th>' + _kbsSortButton('avg_duration_ms', '平均耗时') + '</th>' +
                        '<th>' + _kbsSortButton('p95_duration_ms', 'P95') + '</th>' +
                        '<th>激活来源</th>' +
                    '</tr></thead>' +
                    '<tbody id="kbs-table-body"></tbody>' +
                '</table></div>' +
                '<div class="wide-table-foot kbs-footnote">口径：调度次数 / 命中率为累计计数；执行质量与分布按每个技能最近 50 条执行明细统计。</div>' +
            '</section>';

            container.innerHTML = _kbsKpiHtml(metrics) + insightHtml + analysisHtml + tableHtml;

            container.oninput = function (ev) {
                const t = ev.target;
                if (t && t.id === 'kbs-search') {
                    _skillPanelState.query = t.value || '';
                    _kbsUpdateSkillTable();
                }
            };
            container.onchange = function (ev) {
                const t = ev.target;
                if (t && t.id === 'kbs-scope') {
                    _skillPanelState.scope = t.value || 'all';
                    _kbsUpdateSkillTable();
                }
            };
            container.onclick = function (ev) {
                const t = ev.target;
                if (!t || !t.closest) return;
                const sortBtn = t.closest('.kbs-sort');
                if (sortBtn) {
                    const key = sortBtn.dataset.sort || 'total_calls';
                    if (_skillPanelState.sortKey === key) {
                        _skillPanelState.sortDir = _skillPanelState.sortDir === 'asc' ? 'desc' : 'asc';
                    } else {
                        _skillPanelState.sortKey = key;
                        _skillPanelState.sortDir = key === 'skill_id' ? 'asc' : 'desc';
                    }
                    _kbsUpdateSkillTable();
                    return;
                }
                const expandBtn = t.closest('[data-expand]');
                if (expandBtn) {
                    const key = expandBtn.getAttribute('data-expand') || '';
                    if (_skillPanelState.expanded.has(key)) _skillPanelState.expanded.delete(key);
                    else _skillPanelState.expanded.add(key);
                    _kbsUpdateSkillTable();
                    return;
                }
                if (t.closest('#kbs-only-failed')) {
                    _skillPanelState.onlyFailed = !_skillPanelState.onlyFailed;
                    const btn = container.querySelector('#kbs-only-failed');
                    if (btn) {
                        btn.classList.toggle('is-active', _skillPanelState.onlyFailed);
                        btn.setAttribute('aria-pressed', String(_skillPanelState.onlyFailed));
                    }
                    _kbsUpdateSkillTable();
                    return;
                }
                if (t.closest('#kbs-reset')) {
                    _skillPanelState.query = '';
                    _skillPanelState.scope = 'all';
                    _skillPanelState.onlyFailed = false;
                    _skillPanelState.sortKey = 'total_calls';
                    _skillPanelState.sortDir = 'desc';
                    _skillPanelState.expanded.clear();
                    const input = container.querySelector('#kbs-search');
                    if (input) input.value = '';
                    const select = container.querySelector('#kbs-scope');
                    if (select) select.value = 'all';
                    const btn = container.querySelector('#kbs-only-failed');
                    if (btn) {
                        btn.classList.remove('is-active');
                        btn.setAttribute('aria-pressed', 'false');
                    }
                    _kbsUpdateSkillTable();
                }
            };
            _kbsUpdateSkillTable();
        }

        function _kbePctNumber(fraction) {
            const v = (Number(fraction) || 0) * 100;
            if (!Number.isFinite(v)) return '0';
            const rounded = Math.round(v);
            return Math.abs(v - rounded) < 0.05 ? String(rounded) : v.toFixed(1);
        }

        function _kbePctText(fraction) {
            return _kbePctNumber(fraction) + '%';
        }

        function _kbeMsText(value) {
            const n = Number(value);
            if (!Number.isFinite(n)) return '—';
            return Math.max(0, Math.round(n)).toLocaleString('zh-CN') + 'ms';
        }

        function _kbeDurationText(value) {
            const n = Number(value);
            if (!Number.isFinite(n)) return '—';
            const v = Math.max(0, n);
            if (v >= 3600000) {
                return Math.floor(v / 3600000) + '小时' + Math.round((v % 3600000) / 60000) + '分';
            }
            if (v >= 60000) {
                const seconds = ((v % 60000) / 1000).toFixed(1).replace(/\.0$/, '');
                return Math.floor(v / 60000) + '分' + seconds + '秒';
            }
            if (v >= 1000) return (v / 1000).toFixed(1).replace(/\.0$/, '') + '秒';
            return Math.round(v) + 'ms';
        }

        function _kbeTokenParts(value) {
            const v = Math.max(0, Number(value) || 0);
            if (v >= 1000000) return { text: (v / 1000000).toFixed(1), unit: 'M' };
            if (v >= 1000) return { text: (v / 1000).toFixed(1), unit: 'k' };
            return { text: String(Math.round(v)), unit: '' };
        }

        function _kbeTokenText(value) {
            const p = _kbeTokenParts(value);
            return p.text + p.unit;
        }

        function _kbeDayLabel(date) {
            const m = String(date || '').match(/^\d{4}-\d{2}-(\d{2})$/);
            return m ? String(Number(m[1])) : '';
        }

        function renderToolExecutionStats(stats) {
            const container = document.getElementById('kb-tool-exec-stats');
            const windowEl = document.getElementById('kb-tool-exec-window');
            if (!container) return;
            const empty = () => {
                if (windowEl) windowEl.textContent = stats && stats.days ? '近' + stats.days + '天' : '近7天';
                container.innerHTML = '<div class="kbe-empty">暂无 Function Tool 执行数据，产生工具调用后刷新查看</div>';
            };
            if (!stats || !stats.total_calls) {
                empty();
                return;
            }
            const esc = (v) => escapeHtml(String(v == null ? '' : v));
            const int = _assetFmtInt;
            const days = Math.max(1, Number(stats.days) || 7);
            const total = Number(stats.total_calls) || 0;
            const failureCount = Number(stats.failure_count) || 0;
            const tools = Array.isArray(stats.tools) ? stats.tools : [];
            const daysText = '近' + days + '天';
            if (windowEl) windowEl.textContent = daysText + ' · ' + int(stats.distinct_tools || tools.length) + ' 种工具';

            const rateClass = (rate) => rate >= 0.98 ? 'rate-ok' : (rate >= 0.95 ? 'rate-warn' : 'rate-bad');
            const topTools = tools.slice(0, 6);
            const topCalls = topTools.reduce((sum, t) => sum + (Number(t.calls) || 0), 0);
            const toolRows = topTools.length
                ? topTools.map(t => {
                    const rate = Number(t.success_rate) || 0;
                    const avg = Number(t.avg_duration_ms) || 0;
                    return '<tr>' +
                        '<td><span class="tool-name">' + esc(t.tool || '未知') + '</span></td>' +
                        '<td>' + int(t.calls) + '</td>' +
                        '<td><span class="' + rateClass(rate) + '">' + _kbePctText(rate) + '</span></td>' +
                        '<td class="' + (avg >= 500 ? 'dur-slow' : '') + '">' + _kbeMsText(avg) + '</td>' +
                        '<td>' + _kbeMsText(t.p95_duration_ms) + '</td>' +
                    '</tr>';
                }).join('')
                : '<tr><td colspan="5" style="text-align:center;color:var(--t3);padding:0.75rem 0;">暂无工具明细</td></tr>';
            const restKinds = Math.max(0, tools.length - topTools.length);
            const restCalls = Math.max(0, total - topCalls);
            const restText = restKinds > 0
                ? '其余 ' + restKinds + ' 种工具共 ' + int(restCalls) + ' 次 · 仅显示按调用次数 Top 6'
                : '共 ' + int(tools.length) + ' 种工具';

            let slowest = null;
            for (const t of tools) {
                if (!slowest || (Number(t.avg_duration_ms) || 0) > (Number(slowest.avg_duration_ms) || 0)) slowest = t;
            }
            const slowestText = slowest && (Number(slowest.avg_duration_ms) || 0) > 0
                ? '最慢工具 ' + esc(slowest.tool) + ' ' + _kbeMsText(slowest.avg_duration_ms)
                : '暂无耗时数据';

            const daily = Array.isArray(stats.daily) ? stats.daily : [];
            const maxDaily = Math.max(1, ...daily.map(d => Number(d.total) || 0));
            const peakDaily = daily.reduce((m, d) => Math.max(m, Number(d.total) || 0), 0);
            const bars = daily.map(d => {
                const t = Number(d.total) || 0;
                const h = Math.max(0, Math.min(100, (t / maxDaily) * 100)).toFixed(1);
                return '<div class="wt-col" title="' + esc(String(d.date || '')) + '：' + int(t) + ' 次">' +
                    '<i class="wt-bar" style="height:' + h + '%"></i>' +
                    '<span class="wt-day">' + esc(_kbeDayLabel(d.date)) + '</span>' +
                '</div>';
            }).join('');

            const errorMeta = {
                failed: { label: '执行失败', color: '#ef4444' },
                timeout: { label: '超时', color: '#f59e0b' },
                invalid_args: { label: '参数错误', color: '#6366f1' },
                cancelled: { label: '已取消', color: '#94a3b8' },
                invalid_output: { label: '输出校验失败', color: '#d97706' },
                not_found: { label: '工具不存在', color: '#0ea5e9' },
                blocked: { label: '被拦截', color: '#64748b' },
                internal: { label: '内部错误', color: '#dc2626' },
                other: { label: '其他', color: '#94a3b8' },
            };
            const errorMap = new Map();
            for (const e of (Array.isArray(stats.error_breakdown) ? stats.error_breakdown : [])) {
                const count = Number(e && e.count) || 0;
                if (count > 0) errorMap.set(String((e && e.code) || 'other'), count);
            }
            const codedTotal = Array.from(errorMap.values()).reduce((a, b) => a + b, 0);
            const uncoded = Math.max(0, failureCount - codedTotal);
            if (uncoded > 0) errorMap.set('other', (errorMap.get('other') || 0) + uncoded);
            const sortedErrors = Array.from(errorMap.entries()).sort((a, b) => b[1] - a[1]);
            const shownErrors = sortedErrors.slice(0, 4).map(e => [e[0], e[1]]);
            const otherErrors = sortedErrors.slice(4).reduce((sum, e) => sum + e[1], 0);
            if (otherErrors > 0) {
                const otherIdx = shownErrors.findIndex(e => e[0] === 'other');
                if (otherIdx >= 0) shownErrors[otherIdx][1] += otherErrors;
                else shownErrors.push(['other', otherErrors]);
            }
            const errorTotal = shownErrors.reduce((sum, e) => sum + e[1], 0);
            const errorHtml = errorTotal > 0
                ? '<div class="wt-reason-bar" aria-label="失败原因分布">' + shownErrors.map(e => {
                    const meta = errorMeta[e[0]] || { color: '#94a3b8' };
                    return '<i style="width:' + ((e[1] / errorTotal) * 100).toFixed(1) + '%;background:' + meta.color + '"></i>';
                }).join('') + '</div>' +
                '<div class="wt-reason-legend">' + shownErrors.map(e => {
                    const meta = errorMeta[e[0]] || { label: e[0], color: '#94a3b8' };
                    return '<span><i class="wt-dot" style="background:' + meta.color + '"></i>' +
                        esc(meta.label) + ' <b>' + int(e[1]) + '</b></span>';
                }).join('') + '</div>'
                : '<div class="kbe-empty" style="padding:0.25rem 0;font-size:12px;">近' + days + '天没有失败调用</div>';

            const successRate = Number(stats.success_rate) || 0;
            const successTone = _kbeRateTone(successRate);
            container.innerHTML =
                '<div class="wide-kpis">' +
                    _kbeKpiHtml({
                        icon: 'terminal', accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)',
                        label: '总调用', value: int(total) + '<small>次</small>',
                        sub: '日均 ' + int(Math.round(total / days)) + ' 次 · ' + int(stats.distinct_tools || tools.length) + ' 种工具'
                    }) +
                    _kbeKpiHtml({
                        icon: 'check', accent: successTone.accent, soft: successTone.soft,
                        label: '成功率', value: _kbePctNumber(successRate) + '<small>%</small>',
                        sub: '成功 ' + int(stats.success_count) + ' · 失败 ' + int(failureCount)
                    }) +
                    _kbeKpiHtml({
                        icon: 'clock', accent: '#d97706', soft: 'rgba(217, 119, 6, 0.09)',
                        label: '平均耗时', value: _kbeDurationText(stats.avg_duration_ms),
                        sub: slowestText
                    }) +
                    _kbeKpiHtml({
                        icon: 'gauge', accent: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)',
                        label: 'P95 耗时', value: _kbeDurationText(stats.p95_duration_ms),
                        sub: '超过该值的调用占 5%'
                    }) +
                '</div>' +
                '<div class="wide-grid">' +
                    '<section class="wide-block">' +
                        '<div class="wide-block-head"><span>工具调用排行</span><span class="wide-block-hint">按调用次数 Top 6</span></div>' +
                        '<table class="wide-table wide-table-tool"><thead><tr>' +
                            '<th>工具</th><th>调用</th><th>成功率</th><th>平均耗时</th><th>P95 耗时</th>' +
                        '</tr></thead><tbody>' + toolRows + '</tbody></table>' +
                        '<div class="wide-table-foot">' + esc(restText) + '</div>' +
                    '</section>' +
                    '<section class="wide-block">' +
                        '<div class="wide-block-head"><span>近' + days + '天调用趋势</span><span class="wide-block-hint">峰值 ' + int(peakDaily) + ' 次 / 日</span></div>' +
                        '<div class="wt-trend">' + bars + '</div>' +
                        '<div class="wide-block-head wt-fail-head"><span>失败原因</span><span class="wide-block-hint">共 ' + int(failureCount) + ' 次</span></div>' +
                        errorHtml +
                    '</section>' +
                '</div>';
        }

        function renderSubagentExecutionStats(stats) {
            const container = document.getElementById('kb-subagent-exec-stats');
            const windowEl = document.getElementById('kb-subagent-exec-window');
            if (!container) return;
            if (!stats || !stats.total_runs) {
                if (windowEl) windowEl.textContent = stats && stats.days ? '近' + stats.days + '天' : '近7天';
                container.innerHTML = '<div class="kbe-empty">暂无子 Agent 执行数据，产生子 Agent 执行后刷新查看</div>';
                return;
            }
            const esc = (v) => escapeHtml(String(v == null ? '' : v));
            const int = _assetFmtInt;
            const days = Math.max(1, Number(stats.days) || 7);
            const totalRuns = Number(stats.total_runs) || 0;
            const completed = Number(stats.completed) || 0;
            const failed = Number(stats.failed) || 0;
            const interrupted = Number(stats.interrupted) || 0;
            const promptTokens = Number(stats.prompt_tokens) || 0;
            const completionTokens = Number(stats.completion_tokens) || 0;
            const totalTokens = promptTokens + completionTokens;
            if (windowEl) windowEl.textContent = '近' + days + '天 · ' + int(totalRuns) + ' 次执行';

            const modeDefs = {
                readonly: { label: '只读调研', color: '#7c3aed', tag: '只读', tagClass: 'mode-read' },
                write: { label: '写型执行', color: '#d97706', tag: '写型', tagClass: 'mode-write' },
                doc: { label: '文档精读', color: '#0d9488', tag: '文档', tagClass: 'mode-read' },
            };
            const modeOrder = { readonly: 0, write: 1, doc: 2 };
            const modes = (Array.isArray(stats.modes) ? stats.modes : [])
                .filter(m => m && Number(m.total) > 0)
                .sort((a, b) => ((modeOrder[a.mode] == null ? 9 : modeOrder[a.mode]) - (modeOrder[b.mode] == null ? 9 : modeOrder[b.mode])));
            const modeTotalForBar = Math.max(1, totalRuns);
            const modeBar = modes.map(m => {
                const def = modeDefs[m.mode] || { color: '#94a3b8' };
                const pct = Math.max(0, Math.min(100, (Number(m.total) || 0) / modeTotalForBar * 100));
                return '<i style="width:' + pct.toFixed(1) + '%;background:' + def.color + '"></i>';
            }).join('');
            const modeLegend = modes.map(m => {
                const def = modeDefs[m.mode] || { label: m.mode, color: '#94a3b8' };
                return '<span><i class="wt-dot" style="background:' + def.color + '"></i>' +
                    esc(def.label) + ' <b>' + int(m.total) + ' 次</b> · 成功率 ' + _kbePctText(m.success_rate) + '</span>';
            }).join('');

            const statusDefs = {
                completed: { label: '完成', cls: 'status-done' },
                failed: { label: '失败', cls: 'status-fail' },
                interrupted: { label: '中断', cls: 'status-stop' },
            };
            const recent = (Array.isArray(stats.recent) ? stats.recent : []).slice(0, 4);
            const recentRows = recent.length ? recent.map(r => {
                const md = modeDefs[r.mode] || { tag: r.mode || '—', tagClass: 'mode-read' };
                const sd = statusDefs[r.status] || { label: r.status || '—', cls: 'status-stop' };
                const task = esc(r.task_excerpt || '（无任务摘要）');
                const time = _assetFmtRelative(r.created_at);
                return '<tr>' +
                    '<td><span class="task-text" title="' + task + '">' + task + '</span>' +
                        (time ? '<span class="task-time">' + esc(time) + '</span>' : '') + '</td>' +
                    '<td><span class="mode-tag ' + md.tagClass + '">' + esc(md.tag) + '</span></td>' +
                    '<td><span class="status-tag ' + sd.cls + '">' + esc(sd.label) + '</span></td>' +
                    '<td>' + int(r.turns_used) + '</td>' +
                    '<td>' + esc(_assetFmtDuration(r.duration_ms)) + '</td>' +
                '</tr>';
            }).join('') : '<tr><td colspan="5" style="text-align:center;color:var(--t3);padding:0.75rem 0;">暂无最近执行明细</td></tr>';

            const daily = Array.isArray(stats.daily) ? stats.daily : [];
            const maxDay = Math.max(1, ...daily.map(d => Number(d.total) || 0));
            const stackBars = daily.map(d => {
                const c = Number(d.completed) || 0;
                const f = Number(d.failed) || 0;
                const i = Number(d.interrupted) || 0;
                const pct = (v) => Math.max(0, (v / maxDay) * 100).toFixed(1);
                const segs =
                    (c ? '<i class="seg-ok" style="height:' + pct(c) + '%"></i>' : '') +
                    (f ? '<i class="seg-fail" style="height:' + pct(f) + '%"></i>' : '') +
                    (i ? '<i class="seg-stop" style="height:' + pct(i) + '%"></i>' : '');
                return '<div class="wt-stack-unit" title="' + esc(String(d.date || '')) + '：完成 ' + c + ' · 失败 ' + f + ' · 中断 ' + i + '">' +
                    '<div class="wt-stack-col">' + segs + '</div>' +
                    '<span class="wt-stack-day">' + esc(_kbeDayLabel(d.date)) + '</span>' +
                '</div>';
            }).join('');

            const avgMs = Number(stats.avg_duration_ms) || 0;
            const tokenParts = _kbeTokenParts(totalTokens);
            const tokenHtml = tokenParts.text + (tokenParts.unit ? '<small>' + tokenParts.unit + '</small>' : '');
            const successRate = Number(stats.success_rate) || 0;
            const successTone = _kbeRateTone(successRate);
            container.innerHTML =
                '<div class="wide-kpis">' +
                    _kbeKpiHtml({
                        icon: 'branch', accent: '#2563eb', soft: 'rgba(37, 99, 235, 0.09)',
                        label: '执行次数', value: int(totalRuns) + '<small>次</small>',
                        sub: '完成 ' + int(completed) + ' · 失败 ' + int(failed) + ' · 中断 ' + int(interrupted)
                    }) +
                    _kbeKpiHtml({
                        icon: 'check', accent: successTone.accent, soft: successTone.soft,
                        label: '成功率', value: _kbePctNumber(successRate) + '<small>%</small>',
                        sub: '完成 / 全部已结束执行'
                    }) +
                    _kbeKpiHtml({
                        icon: 'clock', accent: '#d97706', soft: 'rgba(217, 119, 6, 0.09)',
                        label: '平均耗时', value: esc(_kbeDurationText(avgMs)),
                        sub: '平均轮次 ' + (Number(stats.avg_turns) || 0).toFixed(1) + ' 轮'
                    }) +
                    _kbeKpiHtml({
                        icon: 'tokens', accent: '#7c3aed', soft: 'rgba(124, 58, 237, 0.08)',
                        label: 'Token 用量', value: tokenHtml,
                        sub: '输入 ' + _kbeTokenText(promptTokens) + ' · 输出 ' + _kbeTokenText(completionTokens)
                    }) +
                '</div>' +
                '<div class="wide-grid">' +
                    '<section class="wide-block">' +
                        '<div class="wide-block-head"><span>最近执行</span><span class="wide-block-hint">共 ' + int(totalRuns) + ' 次 · 显示最近 ' + recent.length + ' 条</span></div>' +
                        '<table class="wide-table wide-table-sub"><thead><tr>' +
                            '<th>任务</th><th>模式</th><th>状态</th><th>轮次</th><th>耗时</th>' +
                        '</tr></thead><tbody>' + recentRows + '</tbody></table>' +
                        '<div class="wide-table-foot"></div>' +
                    '</section>' +
                    '<section class="wide-block">' +
                        '<div class="wide-block-head"><span>近' + days + '天执行趋势</span><span class="wide-block-hint">完成 ' + int(completed) + ' · 失败 ' + int(failed) + ' · 中断 ' + int(interrupted) + '</span></div>' +
                        '<div class="wt-stack-chart" aria-label="近' + days + '天子 Agent 执行结果堆叠趋势">' + stackBars + '</div>' +
                        '<div class="wt-legend">' +
                            '<span><i class="wt-dot seg-ok"></i>完成 <b>' + int(completed) + '</b></span>' +
                            '<span><i class="wt-dot seg-fail"></i>失败 <b>' + int(failed) + '</b></span>' +
                            '<span><i class="wt-dot seg-stop"></i>中断 <b>' + int(interrupted) + '</b></span>' +
                        '</div>' +
                        '<div class="sa-mode">' +
                            '<div class="wide-block-head"><span>执行模式</span><span class="wide-block-hint">只读调研 / 写型执行 / 文档精读</span></div>' +
                            '<div class="sa-mode-bar">' + modeBar + '</div>' +
                            '<div class="sa-mode-legend">' + modeLegend + '</div>' +
                        '</div>' +
                    '</section>' +
                '</div>';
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
                trendEl.innerHTML = '<div style="height:100%;display:flex;align-items:center;justify-content:center;font-size:12px;color:var(--t3);">暂无趋势数据</div>';
                return;
            }
            trendEl.innerHTML = '';
            if (kbCharts['kb-inline-trend']) {
                try { kbCharts['kb-inline-trend'].dispose(); } catch (e) { /* ignore */ }
            }
            kbCharts['kb-inline-trend'] = echarts.init(trendEl);
            kbCharts['kb-inline-trend'].setOption({
                tooltip: { trigger: 'axis', confine: true, textStyle: { fontSize: 12 } },
                legend: { show: true, top: 0, right: 0, itemWidth: 8, itemHeight: 8, textStyle: { fontSize: 12 } },
                grid: { left: '3%', right: '3%', bottom: '1%', top: '14%', containLabel: true },
                xAxis: {
                    type: 'category',
                    boundaryGap: false,
                    data: recent.map(function (d) {
                        const seg = String(d.date || '').split('-');
                        return seg.length === 3 ? (Number(seg[1]) + SLASH + Number(seg[2])) : d.date;
                    }),
                    axisLabel: { fontSize: 12 }
                },
                yAxis: { type: 'value', minInterval: 1, axisLabel: { fontSize: 12 } },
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
                            tooltip: { trigger: 'axis', confine: true, textStyle: { fontSize: 12 } },
                            legend: { show: true, top: 0, right: 0, itemWidth: 8, itemHeight: 8, textStyle: { fontSize: 12 } },
                            grid: { left: '0.5%', right: '0.5%', bottom: '1%', top: '16%', containLabel: true },
                            xAxis: {
                                type: 'category', boundaryGap: false,
                                data: days.map((s) => { const p = s.split('-'); return p.length === 3 ? (Number(p[1]) + SLASH + Number(p[2])) : s; }),
                                axisLabel: { fontSize: 12 }
                            },
                            yAxis: { type: 'value', minInterval: 1, axisLabel: { fontSize: 12 } },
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
    window.renderIndexReport = renderIndexReport;
    window.renderModelInfo = renderModelInfo;
    window.renderVectorInfo = renderModelInfo; // 兼容旧调用名
    window.renderAssetInsights = renderAssetInsights;
    window.renderToolExecutionStats = renderToolExecutionStats;
    window.renderSubagentExecutionStats = renderSubagentExecutionStats;
    window.renderAIStats = renderAIStats;
    window.renderSkillMetrics = renderSkillMetrics;
    window.renderInlineSuggestStats = renderInlineSuggestStats;
    window.renderNodeCompletionStats = renderNodeCompletionStats;
    window.renderStaleActions = renderStaleActions;

    window.MdKnowledgeDashboard = {
        open: openKnowledgeBase,
        refresh: refreshKnowledgeStatus,
        recordIndexResult: recordIndexResult,
        renderIndexReport: renderIndexReport,
    };
})();
