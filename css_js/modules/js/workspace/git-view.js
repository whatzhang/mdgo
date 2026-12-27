/**
 * git-view.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdGitView 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        function gitFormatTime(ts) {
            if (!ts || ts < 0) return '';
            const d = new Date(ts * 1000);
            const pad = (n) => String(n).padStart(2, '0');
            return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
        }

        function gitFormatRelative(ts) {
            if (!ts) return '';
            const diff = Date.now() / 1000 - ts;
            if (diff < 60) return '刚刚';
            if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
            if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
            if (diff < 86400 * 30) return `${Math.floor(diff / 86400)} 天前`;
            return gitFormatTime(ts);
        }

        function gitToast(msg, type = 'info') {
            try { showNotification(msg, type); } catch (e) { console.log('[git]', msg); }
        }

        async function gitEnsureAdapter() {
            if (window.GitRustAdapter) return window.GitRustAdapter;
            if (window.__gitAdapterReady) {
                await Promise.race([
                    window.__gitAdapterReady,
                    new Promise((r) => setTimeout(r, 5000)),
                ]);
            }
            if (!window.GitRustAdapter) {
                throw new Error('Git 适配器未加载（请重启应用后重试）');
            }
            return window.GitRustAdapter;
        }

        function gitStatusLabel(code) {
            switch (code) {
                case 'A': return 'added';
                case 'D': return 'removed';
                case 'R': return 'renamed';
                case 'C': return 'copied';
                case '?': return 'untracked';
                case 'U': return 'conflict';
                case 'T': return 'modified';
                default: return 'modified';
            }
        }

        function gitFileStatusLabel(status) {
            switch (status) {
                case 'added': return 'A';
                case 'removed': return 'D';
                case 'renamed': return 'R';
                case 'copied': return 'C';
                case 'conflicted': return 'U';
                default: return 'M';
            }
        }

        function gitDisposeDiffEditor() {
            if (gitDiffUpdateDisposable) {
                try { gitDiffUpdateDisposable.dispose(); } catch (e) { }
                gitDiffUpdateDisposable = null;
            }
            if (gitDiffEditor) {
                let model = null;
                try { model = gitDiffEditor.getModel(); } catch (e) { }
                try { gitDiffEditor.setModel(null); } catch (e) { }
                try { gitDiffEditor.dispose(); } catch (e) { }
                if (model) {
                    try { if (model.original) model.original.dispose(); } catch (e) { }
                    try { if (model.modified) model.modified.dispose(); } catch (e) { }
                }
                gitDiffEditor = null;
            }
            gitDiffChanges = [];
            gitDiffNavIdx = -1;
        }

        function gitDiffHeaderHtml({ path, badge, scopeTabs }) {
            return `
                <div class="git-diff-header">
                    <div class="git-diff-header-left">
                        <span class="git-diff-header-title" title="${gitEscapeHtml(path)}">${gitEscapeHtml(path)}</span>
                        ${badge ? `<span class="git-diff-badge">${gitEscapeHtml(badge)}</span>` : ''}
                    </div>
                    <div class="git-diff-header-nav">
                        ${scopeTabs || ''}
                        <button class="git-diff-nav-btn" data-git-diff-mode="toggle"
                            title="${gitDiffSideBySide ? '切换为行内对比' : '切换为左右视图'}">${gitDiffSideBySide ? '行视图' : '左右视图'}</button>
                        <button class="git-diff-nav-btn" data-git-nav="prev" disabled>上一个</button>
                        <span class="git-diff-nav-indicator" id="gitDiffNavIndicator">0/0</span>
                        <button class="git-diff-nav-btn" data-git-nav="next" disabled>下一个</button>
                    </div>
                </div>`;
        }

        function gitShowDiffPlaceholder(msg) {
            gitDisposeDiffEditor();
            if (!gitDiffContainer) return;
            gitDiffContainer.innerHTML = `<div class="git-diff-placeholder">${gitEscapeHtml(msg || '选择一个文件查看差异')}</div>`;
        }

        function gitDiffRevealChange(idx) {
            const change = gitDiffChanges[idx];
            if (!change || !gitDiffEditor) return;
            try {
                if (change.modifiedStartLineNumber) {
                    gitDiffEditor.getModifiedEditor().revealLineInCenter(change.modifiedStartLineNumber);
                } else if (change.originalStartLineNumber) {
                    gitDiffEditor.getOriginalEditor().revealLineInCenter(change.originalStartLineNumber);
                }
            } catch (e) { }
        }

        function gitDiffNavigate(direction) {
            if (!gitDiffEditor || gitDiffChanges.length === 0) return;
            if (direction === 'next') {
                gitDiffNavIdx = gitDiffNavIdx < gitDiffChanges.length - 1 ? gitDiffNavIdx + 1 : 0;
            } else {
                gitDiffNavIdx = gitDiffNavIdx > 0 ? gitDiffNavIdx - 1 : gitDiffChanges.length - 1;
            }
            gitDiffRevealChange(gitDiffNavIdx);
            gitUpdateDiffNavUI();
        }

        function gitUpdateDiffNavUI() {
            const indicator = document.getElementById('gitDiffNavIndicator');
            const prevBtn = gitDiffContainer ? gitDiffContainer.querySelector('[data-git-nav="prev"]') : null;
            const nextBtn = gitDiffContainer ? gitDiffContainer.querySelector('[data-git-nav="next"]') : null;
            const total = gitDiffChanges.length;
            if (indicator) {
                indicator.textContent = total > 0 ? `${Math.max(gitDiffNavIdx + 1, 1)}/${total}` : '0/0';
            }
            if (prevBtn) prevBtn.disabled = total === 0;
            if (nextBtn) nextBtn.disabled = total === 0;
        }

        function gitToggleDiffMode() {
            if (!gitDiffEditor) return;
            gitDiffSideBySide = !gitDiffSideBySide;
            gitDiffEditor.updateOptions({
                renderSideBySide: gitDiffSideBySide,
                renderSideBySideInlineBreakpoint: 0,
            });
            const btn = gitDiffContainer ? gitDiffContainer.querySelector('[data-git-diff-mode]') : null;
            if (btn) {
                btn.textContent = gitDiffSideBySide ? '行视图' : '左右视图';
                btn.title = gitDiffSideBySide ? '切换为行内对比' : '切换为左右视图';
            }
            try { gitDiffEditor.layout(); } catch (e) { }
        }

        async function gitMountDiff({ original, modified, path, headerHtml }) {
            const gen = ++gitEditorGen;
            gitDisposeDiffEditor();
            if (!gitDiffContainer) return;
            gitDiffContainer.innerHTML = `${headerHtml}<div class="git-diff-editor-wrap" id="gitDiffEditorWrap"></div>`;
            const wrap = document.getElementById('gitDiffEditorWrap');
            if (!wrap) return;
            gitUpdateDiffNavUI();

            await initMonacoEditor();
            // 等待期间可能已切换文件或离开视图
            if (gen !== gitEditorGen || !wrap.isConnected) return;

            const lang = getMonacoLanguage(basename(path) || '');
            const originalUri = monaco.Uri.from({ scheme: 'git-original', path: '/' + path });
            const modifiedUri = monaco.Uri.from({ scheme: 'git-modified', path: '/' + path });
            const oldOrig = monaco.editor.getModel(originalUri);
            if (oldOrig) { try { oldOrig.dispose(); } catch (e) { } }
            const oldMod = monaco.editor.getModel(modifiedUri);
            if (oldMod) { try { oldMod.dispose(); } catch (e) { } }

            const originalModel = monaco.editor.createModel(original, lang, originalUri);
            const modifiedModel = monaco.editor.createModel(modified, lang, modifiedUri);
            if (gen !== gitEditorGen) {
                try { originalModel.dispose(); } catch (e) { }
                try { modifiedModel.dispose(); } catch (e) { }
                return;
            }

            const dark = document.documentElement.getAttribute('data-theme') === 'dark';
            gitDiffEditor = monaco.editor.createDiffEditor(wrap, {
                readOnly: true,
                renderSideBySide: gitDiffSideBySide,
                // 关闭“窄宽度自动切行内”，保证按钮切换一定生效
                renderSideBySideInlineBreakpoint: 0,
                automaticLayout: true,
                enableSplitViewResizing: true,
                renderOverviewRuler: false,
                scrollBeyondLastLine: false,
                minimap: { enabled: false },
                glyphMargin: false,
                folding: false,
                ignoreTrimWhitespace: false,
                diffWordWrap: 'on',
                theme: dark ? 'vs-dark' : 'vs',
                fontFamily: 'JetBrains Mono, Menlo, Monaco, Consolas, monospace',
                fontSize: 12,
            });
            gitDiffEditor.setModel({ original: originalModel, modified: modifiedModel });
            gitDiffUpdateDisposable = gitDiffEditor.onDidUpdateDiff(() => {
                try {
                    gitDiffChanges = gitDiffEditor.getLineChanges() || [];
                } catch (e) {
                    gitDiffChanges = [];
                }
                gitDiffNavIdx = gitDiffChanges.length > 0 ? 0 : -1;
                gitUpdateDiffNavUI();
            });
        }

        function gitResetViewDom() {
            if (gitGraphRows) gitGraphRows.innerHTML = '';
            if (gitGraphCanvas) {
                gitGraphCanvas._gitVertices = null;
                gitGraphCanvas.style.display = 'none';
                gitGraphCanvas.width = 1;
                gitGraphCanvas.height = 1;
            }
            if (gitDetailArea) gitDetailArea.innerHTML = '';
            if (gitAddList) gitAddList.innerHTML = '<div class="git-status-loading">读取中…</div>';
            if (gitChangedList) gitChangedList.innerHTML = '<div class="git-status-loading">读取中…</div>';
            if (gitConflictSection) gitConflictSection.style.display = 'none';
            if (gitIdentityHint) gitIdentityHint.textContent = '';
            if (gitRepoBanner) {
                gitRepoBanner.style.display = 'none';
                gitRepoBanner.textContent = '';
            }
            gitShowDiffPlaceholder('选择一个文件查看差异');
            gitUpdateAutoBtn();
        }

        async function destroyGitViewData() {
            gitHideCommitHover();
            gitLoadGen++;
            gitEditorGen++;
            gitDiffToken++;
            gitFilesGen++;
            gitDisposeDiffEditor();
            gitViewActive = false;
            gitBusy = false;
            gitGenerating = false;
            gitSyncing = '';
            gitRemoteStatus = null;
            gitCommits = [];
            gitCommitLookup = {};
            gitHeadHash = null;
            gitHeads = [];
            gitRemotes = [];
            gitTags = [];
            gitCurrentBranch = '';
            gitDetached = false;
            gitHasMoreCommits = false;
            gitIsLoadingMore = false;
            gitActiveOid = null;
            gitActiveFile = null;
            gitChangedFiles = [];
            gitWorkingStatus = { staged: [], unstaged: [], conflicted: [] };
            gitActiveStatusItem = null;
            gitGraphInstance = null;
            if (gitGraphPaintRaf) {
                cancelAnimationFrame(gitGraphPaintRaf);
                gitGraphPaintRaf = 0;
            }
            gitResetViewDom();
            if (gitRepoInfo) gitRepoInfo.textContent = '尚未打开仓库';
            if (gitRepoBanner) {
                gitRepoBanner.style.display = 'none';
                gitRepoBanner.textContent = '';
            }
            if (gitIdentityHint) gitIdentityHint.textContent = '';
            if (gitIdentityRow) gitIdentityRow.style.display = 'none';
        }

        function gitSplitterTarget(which) {
            return which === 'staged'
                ? document.getElementById('gitAddList')
                : document.getElementById('gitChangedList');
        }

        function gitSetPaneHeight(el, px) {
            if (!el || !px) return;
            const panel = el.parentElement; // .git-left-panel
            const panelH = panel && panel.clientHeight > 0 ? panel.clientHeight : window.innerHeight;
            const max = Math.max(80, Math.round(panelH * 0.45));
            const clamped = Math.max(40, Math.min(max, Math.round(px)));
            el.style.flex = `0 0 ${clamped}px`;
            el.style.maxHeight = 'none';
            el.style.height = clamped + 'px';
        }

        function gitResetPaneHeight(el) {
            if (!el) return;
            el.style.flex = '';
            el.style.maxHeight = '';
            el.style.height = '';
        }

        function gitApplySavedSplits() {
            const values = {};
            let total = 0;
            for (const which of Object.keys(GIT_SPLIT_KEYS)) {
                const raw = safeLocalStorageGet(GIT_SPLIT_KEYS[which]);
                const px = raw ? Number(raw) : 0;
                values[which] = px > 0 ? px : 0;
                total += values[which];
            }
            // 两个列表最多占左栏 70%，避免把提交历史挤没
            const panel = document.querySelector('.git-left-panel');
            const panelH = panel && panel.clientHeight > 0 ? panel.clientHeight : window.innerHeight;
            const budget = panelH * 0.7;
            if (total > budget && total > 0) {
                const scale = budget / total;
                for (const which of Object.keys(values)) values[which] = Math.round(values[which] * scale);
            }
            for (const which of Object.keys(values)) {
                const el = gitSplitterTarget(which);
                if (values[which] > 0) gitSetPaneHeight(el, values[which]);
                else gitResetPaneHeight(el);
            }
        }

        function gitBindSplitters() {
            document.querySelectorAll('.git-splitter[data-git-split]').forEach((splitter) => {
                if (splitter._gitSplitBound) return;
                splitter._gitSplitBound = true;
                const which = splitter.dataset.gitSplit;
                const target = gitSplitterTarget(which);
                if (!target) return;

                splitter.addEventListener('pointerdown', (e) => {
                    e.preventDefault();
                    const startY = e.clientY;
                    const startH = target.getBoundingClientRect().height;
                    splitter.classList.add('dragging');
                    try { splitter.setPointerCapture(e.pointerId); } catch (err) { }
                    const onMove = (ev) => gitSetPaneHeight(target, startH + (ev.clientY - startY));
                    const onUp = () => {
                        splitter.classList.remove('dragging');
                        splitter.removeEventListener('pointermove', onMove);
                        splitter.removeEventListener('pointerup', onUp);
                        splitter.removeEventListener('pointercancel', onUp);
                        const h = Math.round(target.getBoundingClientRect().height);
                        if (h > 0) safeLocalStorageSet(GIT_SPLIT_KEYS[which], String(h));
                    };
                    splitter.addEventListener('pointermove', onMove);
                    splitter.addEventListener('pointerup', onUp);
                    splitter.addEventListener('pointercancel', onUp);
                });

                splitter.addEventListener('dblclick', () => {
                    gitResetPaneHeight(target);
                    safeLocalStorageRemove(GIT_SPLIT_KEYS[which]);
                });
            });
        }

        function gitBindEvents() {
            if (gitEventsBound) return;
            gitEventsBound = true;

            if (gitGraphRows) {
                gitGraphRows.addEventListener('click', async (e) => {
                    const more = e.target.closest('#gitLoadMoreBtn');
                    if (more) { await gitLoadMoreCommits(); return; }
                    const row = e.target.closest('.git-graph-row');
                    if (row && row.dataset.gitOid) await gitSelectCommit(row.dataset.gitOid, { autoOpenFile: true });
                });

                // hover 详情：延迟 140ms 显示，避免快速划过时闪烁
                gitGraphRows.addEventListener('mouseover', (e) => {
                    const row = e.target.closest('.git-graph-row');
                    if (!row || !row.dataset.gitOid) return;
                    // 从面板移回行/在行内移动时，先取消待执行的隐藏
                    if (gitHoverHideTimer) {
                        clearTimeout(gitHoverHideTimer);
                        gitHoverHideTimer = null;
                    }
                    const oid = row.dataset.gitOid;
                    if (oid === gitHoverOid) return;
                    if (gitHoverTimer) clearTimeout(gitHoverTimer);
                    gitHoverTimer = setTimeout(() => {
                        gitHoverTimer = null;
                        if (row.isConnected) gitShowCommitHover(row, oid);
                    }, 140);
                });

                gitGraphRows.addEventListener('mouseout', (e) => {
                    const row = e.target.closest('.git-graph-row');
                    if (!row) return;
                    const to = e.relatedTarget;
                    if (to && (row.contains(to) || (gitHoverPanel && gitHoverPanel.contains(to)))) return;
                    gitScheduleHideCommitHover();
                });
            }

            if (gitGraphCanvas) {
                gitGraphCanvas.addEventListener('click', async (e) => {
                    const oid = gitGraphHitTest(e);
                    if (oid) await gitSelectCommit(oid, { autoOpenFile: true });
                });
            }

            if (gitGraphScroll) {
                gitGraphScroll.addEventListener('scroll', () => {
                    gitScheduleGraphPaint();
                    if (gitHoverOid) gitHideCommitHover();
                }, { passive: true });
            }
            window.addEventListener('resize', () => {
                if (!gitViewActive) return;
                gitHideCommitHover();
                gitScheduleGraphPaint();
                gitApplySavedSplits();
            });

            [gitAddList, gitChangedList, gitConflictList].forEach((el) => {
                if (el) el.addEventListener('click', gitOnStatusClick);
            });

            const stageAllBtn = document.getElementById('gitStageAllBtn');
            if (stageAllBtn) stageAllBtn.addEventListener('click', () => gitStageItems(gitWorkingStatus.unstaged.slice()));
            const unstageAllBtn = document.getElementById('gitUnstageAllBtn');
            if (unstageAllBtn) unstageAllBtn.addEventListener('click', () => gitUnstageItems(gitWorkingStatus.staged.slice()));

            if (gitDetailArea) {
                gitDetailArea.addEventListener('click', async (e) => {
                    const row = e.target.closest('tr[data-git-fidx]');
                    if (!row) return;
                    const idx = parseInt(row.dataset.gitFidx, 10);
                    const file = gitChangedFiles[idx];
                    if (file) await gitShowCommitDiff(file);
                });
            }

            if (gitDiffContainer) {
                gitDiffContainer.addEventListener('click', async (e) => {
                    const nav = e.target.closest('[data-git-nav]');
                    if (nav) { gitDiffNavigate(nav.dataset.gitNav); return; }
                    const modeBtn = e.target.closest('[data-git-diff-mode]');
                    if (modeBtn) { gitToggleDiffMode(); return; }
                    const scope = e.target.closest('[data-git-scope]');
                    if (scope && gitActiveStatusItem) {
                        await gitShowStatusDiff(gitActiveStatusItem, scope.dataset.gitScope);
                    }
                });
            }

            const saveIdentityBtn = document.getElementById('gitSaveIdentityBtn');
            if (saveIdentityBtn) saveIdentityBtn.addEventListener('click', gitSaveIdentity);

            gitBindSplitters();
        }

        function gitApplyRefs(refs) {
            gitHeads = (refs && refs.heads) || [];
            gitRemotes = (refs && refs.remotes) || [];
            gitTags = (refs && refs.tags) || [];
            gitHeadHash = (refs && refs.head_hash) || null;
            gitDetached = !!(refs && refs.detached);
            gitCurrentBranch = gitDetached ? 'HEAD（游离）' : ((refs && refs.current_branch) || 'HEAD');
            // refs 已顺带返回 remote/upstream/ahead/behind，省掉一次独立的远端状态查询
            if (refs) {
                gitRemoteStatus = {
                    has_remote: !!refs.remote,
                    remote: refs.remote || null,
                    branch: refs.current_branch || '',
                    detached: !!refs.detached,
                    upstream: refs.upstream || null,
                    ahead: refs.ahead || 0,
                    behind: refs.behind || 0,
                };
            }
        }

        function gitUpdateRepoInfo() {
            if (!gitRepoInfo) return;
            const name = basename(gitRepoDir) || '仓库';
            const count = `${gitCommits.length}${gitHasMoreCommits ? '+' : ''}`;
            const filter = gitFileFilter ? ` · 仅 ${basename(gitFileFilter)}` : '';
            let sync = '';
            if (gitRemoteStatus && gitRemoteStatus.upstream) {
                sync = ` · ↑${gitRemoteStatus.ahead} ↓${gitRemoteStatus.behind}`;
            }
            gitRepoInfo.textContent = `${name} · ${gitCurrentBranch || 'HEAD'}${filter} · ${count} 个提交${sync}`;
            gitRepoInfo.title = gitRepoDir;
        }

        function gitRenderRepoBanner() {
            if (!gitRepoBanner) return;
            const msgs = [];
            if (gitDetached) msgs.push('HEAD 处于游离状态：此时的提交不属于任何分支');
            if (gitMergeInProgress) msgs.push('正在合并，存在未解决的冲突；解决后暂存文件再提交');
            if (msgs.length === 0) {
                gitRepoBanner.style.display = 'none';
                gitRepoBanner.textContent = '';
                return;
            }
            gitRepoBanner.textContent = msgs.join('　|　');
            gitRepoBanner.style.display = '';
        }

        async function gitMergeHeadExists() {
            try {
                const { invoke } = window.__TAURI__.core;
                return !!(await invoke('exists', { path: gitRepoDir + '/.git/MERGE_HEAD' }));
            } catch (e) {
                return false;
            }
        }

        async function gitLoadRepo({ filepath = null, keepSelection = false } = {}) {
            const t0 = performance.now();
            const gen = ++gitLoadGen;
            gitFileFilter = filepath || null;
            const adapter = await gitEnsureAdapter();
            if (gitRepoInfo) gitRepoInfo.textContent = '读取中…';

            const refs = await adapter.parseRefs(gitRepoDir);
            if (gen !== gitLoadGen) return;
            gitApplyRefs(refs);
            gitMergeInProgress = await gitMergeHeadExists();
            if (gen !== gitLoadGen) return;
            gitRenderRepoBanner();

            // 历史 / 工作区状态 / 提交身份互不依赖，并行执行（单条 git 进程 Windows 约 50ms）
            const results = await Promise.allSettled([
                gitLoadHistory({ reset: true, gen }),
                gitRefreshStatus(),
                gitLoadIdentity(),
            ]);
            if (gen !== gitLoadGen) return;
            if (results[0].status === 'rejected') {
                if (gitDetailArea) {
                    gitDetailArea.innerHTML = `<div class="git-empty-state">
                        <div class="git-empty-hint">读取提交历史失败</div>
                        <div class="git-empty-sub">${gitEscapeHtml(gitErr(results[0].reason))}</div>
                    </div>`;
                }
                return;
            }

            if (gitCommits.length === 0) {
                gitRenderHistory();
                if (gitDetailArea) {
                    gitDetailArea.innerHTML = `<div class="git-empty-state">
                        <div class="git-empty-icon">🌱</div>
                        <div class="git-empty-hint">仓库还没有提交</div>
                        <div class="git-empty-sub">暂存文件、填写提交消息后点击「提交」，即可创建第一个提交</div>
                    </div>`;
                }
                gitShowDiffPlaceholder('暂存文件后可查看差异');
                return;
            }

            const target = keepSelection && gitActiveOid && typeof gitCommitLookup[gitActiveOid] === 'number'
                ? gitActiveOid
                : gitCommits[0].oid;
            // 详情与首个文件 diff 放后台：Monaco 首次加载较慢，不应阻塞首屏
            gitSelectCommit(target, { autoOpenFile: true }).catch((e) => {
                console.warn('[git] 提交详情加载失败', e);
            });
            console.info(`[git] 首屏就绪 ${Math.round(performance.now() - t0)}ms`);
        }

        async function gitLoadHistory({ reset = false, gen } = {}) {
            const adapter = gitApi();
            if (!adapter || !gitRepoDir) return;
            const skip = reset ? 0 : gitCommits.length;
            let page = [];
            try {
                page = await adapter.log({
                    dir: gitRepoDir,
                    depth: GIT_COMMIT_PAGE_SIZE,
                    skip,
                    filepath: gitFileFilter,
                });
            } catch (e) {
                if (gen !== undefined && gen !== gitLoadGen) return;
                gitToast('读取提交历史失败：' + gitErr(e), 'error');
                throw e;
            }
            if (gen !== undefined && gen !== gitLoadGen) return;
            if (reset) {
                gitCommits = page.slice();
            } else {
                const seen = new Set(gitCommits.map((c) => c.oid));
                for (const c of page) {
                    if (!seen.has(c.oid)) gitCommits.push(c);
                }
            }
            gitHasMoreCommits = page.length === GIT_COMMIT_PAGE_SIZE;
            gitCommitLookup = {};
            gitCommits.forEach((c, i) => { gitCommitLookup[c.oid] = i; });
            gitRenderHistory();
            gitUpdateRepoInfo();
        }

        async function gitLoadMoreCommits() {
            if (gitIsLoadingMore || !gitHasMoreCommits) return;
            gitIsLoadingMore = true;
            const btn = document.getElementById('gitLoadMoreBtn');
            if (btn) {
                btn.disabled = true;
                btn.textContent = '加载中…';
            }
            try {
                await gitLoadHistory({ reset: false, gen: gitLoadGen });
            } catch (e) {
                // 错误已由 gitLoadHistory toast，这里保持按钮可重试
            } finally {
                gitIsLoadingMore = false;
                if (gitHasMoreCommits) {
                    const again = document.getElementById('gitLoadMoreBtn');
                    if (again) {
                        again.disabled = false;
                        again.textContent = '加载更多提交…';
                    }
                }
            }
        }

        function gitRenderHistory() {
            if (!gitGraphRows) return;
            if (gitHoverOid) gitHideCommitHover();
            if (gitCommits.length === 0) {
                gitGraphRows.innerHTML = `<div class="git-empty-state">
                    <div class="git-empty-icon">📭</div>
                    <div class="git-empty-hint">${gitFileFilter ? '该文件没有提交记录' : '暂无提交'}</div>
                </div>`;
                if (gitGraphCanvas) gitGraphCanvas.style.display = 'none';
                gitGraphInstance = null;
                return;
            }

            gitLayoutGraph();
            // 轨道列宽按实际泳道宽度计算，不再抬高到 42px / 额外 +10：
            // 单泳道内容宽约 20px，只留 6px 呼吸位，卡片紧贴右侧。
            const graphWidth = Math.max(
                gitGraphInstance ? gitGraphInstance._getContentWidth() : 20,
                20
            ) + 6;

            const refByHash = {};
            const addRef = (hash, key, name) => {
                if (!hash) return;
                if (!refByHash[hash]) refByHash[hash] = { heads: [], remotes: [], tags: [] };
                refByHash[hash][key].push(name);
            };
            gitHeads.forEach((h) => addRef(h.hash, 'heads', h.name));
            gitRemotes.forEach((r) => addRef(r.hash, 'remotes', r.name));
            gitTags.forEach((t) => addRef(t.hash, 'tags', t.name));

            let html = '';
            for (let i = 0; i < gitCommits.length; i++) {
                const c = gitCommits[i];
                const refs = refByHash[c.oid] || { heads: [], remotes: [], tags: [] };
                let refsHtml = '';
                for (const h of refs.heads) {
                    const cls = h === gitCurrentBranch ? 'git-graph-ref git-graph-ref-head' : 'git-graph-ref git-graph-ref-local';
                    refsHtml += `<span class="${cls}">${gitEscapeHtml(h)}</span>`;
                }
                for (const r of refs.remotes) {
                    refsHtml += `<span class="git-graph-ref git-graph-ref-remote">${gitEscapeHtml(r)}</span>`;
                }
                for (const t of refs.tags) {
                    refsHtml += `<span class="git-graph-ref git-graph-ref-tag">🏷 ${gitEscapeHtml(t)}</span>`;
                }
                if (gitDetached && c.oid === gitHeadHash) {
                    refsHtml += '<span class="git-graph-ref git-graph-ref-head">HEAD</span>';
                }
                const subject = (c.commit.message || '').split('\n')[0] || '(无提交消息)';
                const active = c.oid === gitActiveOid ? ' git-graph-row-active' : '';
                html += `
                <div class="git-graph-row${active}" data-git-oid="${gitEscapeHtml(c.oid)}" style="height:${GIT_GRAPH_ROW_HEIGHT}px;">
                    <div class="git-graph-cell-svg" style="width:${graphWidth}px; min-width:${graphWidth}px;"></div>
                    <div class="git-graph-cell-info">
                        <div class="git-graph-msg" title="${gitEscapeHtml(subject)}">${gitEscapeHtml(subject)}</div>
                        <div class="git-graph-meta">
                            <span class="git-graph-sha">${gitShortSha(c.oid)}</span>
                            <span>${gitEscapeHtml(c.commit.author.name)}</span>
                            <span>${gitFormatTime(c.commit.author.timestamp)}</span>
                            ${refsHtml ? `<div class="git-graph-refs">${refsHtml}</div>` : ''}
                        </div>
                    </div>
                </div>`;
            }
            if (gitHasMoreCommits) {
                html += `<div class="git-load-more">
                    <button class="git-commit-btn" id="gitLoadMoreBtn" ${gitIsLoadingMore ? 'disabled' : ''}>${gitIsLoadingMore ? '加载中…' : '加载更多提交…'}</button>
                </div>`;
            }
            gitGraphRows.innerHTML = html;
            gitScheduleGraphPaint();
        }

        function gitLayoutGraph() {
            if (!gitCommits.length) { gitGraphInstance = null; return; }
            // 超大历史只显示列表，避免一次布局几千个顶点
            if (gitCommits.length > 3000) { gitGraphInstance = null; return; }
            gitGraphInstance = new GitGraph();
            gitGraphInstance.loadCommits(gitCommits, gitHeadHash, gitCommitLookup);
        }

        function gitScheduleGraphPaint() {
            if (gitGraphPaintRaf) return;
            gitGraphPaintRaf = requestAnimationFrame(() => {
                gitGraphPaintRaf = 0;
                gitPaintGraphWindow();
            });
        }

        function gitPaintGraphWindow() {
            if (!gitGraphCanvas || !gitGraphScroll) return;
            if (!gitGraphInstance || gitCommits.length === 0) {
                gitGraphCanvas.style.display = 'none';
                return;
            }
            const canvas = gitGraphCanvas;
            const viewHeight = Math.max(gitGraphScroll.clientHeight, 160);
            const scrollTop = gitGraphScroll.scrollTop;
            const contentHeight = Math.max(gitGraphInstance._getHeight(-1), GIT_GRAPH_ROW_STEP);
            const startY = Math.max(0, scrollTop - GIT_GRAPH_ROW_STEP * 2);
            const endY = Math.min(contentHeight, scrollTop + viewHeight + GIT_GRAPH_ROW_STEP * 2);
            const top = Math.floor(startY / GIT_GRAPH_ROW_STEP) * GIT_GRAPH_ROW_STEP;
            const height = Math.max(
                GIT_GRAPH_ROW_STEP,
                Math.ceil((endY - top) / GIT_GRAPH_ROW_STEP) * GIT_GRAPH_ROW_STEP
            );
            const width = Math.max(gitGraphInstance._getContentWidth(), 24);
            const dpr = window.devicePixelRatio || 1;

            canvas.style.display = '';
            canvas.style.top = (top + GIT_GRAPH_CANVAS_TOP) + 'px';
            canvas.style.left = '0px';
            canvas.style.width = width + 'px';
            canvas.style.height = height + 'px';
            canvas.width = Math.max(1, Math.ceil(width * dpr));
            canvas.height = Math.max(1, Math.ceil(height * dpr));

            const ctx = canvas.getContext('2d');
            if (!ctx) return;
            ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
            ctx.clearRect(0, 0, width, height);
            ctx.save();
            ctx.translate(0, -top);
            try {
                for (const branch of gitGraphInstance.branches) branch.drawCanvas(ctx, -1);
                for (const v of gitGraphInstance.vertices) v.drawCanvas(ctx);
            } catch (e) {
                console.warn('[git] 轨道图绘制失败', e);
            }
            ctx.restore();

            canvas._gitWindow = { top: top + GIT_GRAPH_CANVAS_TOP };
            canvas._gitVertices = gitGraphInstance.vertices.map((v) => ({
                x: v.x * GIT_GRAPH_LANE_WIDTH + GIT_GRAPH_OFFSET_X,
                y: v.id * GIT_GRAPH_ROW_STEP + GIT_GRAPH_OFFSET_Y + GIT_GRAPH_CANVAS_TOP,
                r: v.isCurrent ? 5 : GIT_GRAPH_NODE_RADIUS,
                oid: gitCommits[v.id] ? gitCommits[v.id].oid : null,
            }));
        }

        function gitGraphHitTest(e) {
            if (!gitGraphCanvas) return null;
            const rect = gitGraphCanvas.getBoundingClientRect();
            const win = gitGraphCanvas._gitWindow || { top: 0 };
            const x = e.clientX - rect.left;
            const y = e.clientY - rect.top + (win.top || 0);
            const verts = gitGraphCanvas._gitVertices || [];
            for (const v of verts) {
                if (!v.oid) continue;
                if (Math.abs(x - v.x) <= v.r + 5 && Math.abs(y - v.y) <= v.r + 5) return v.oid;
            }
            return null;
        }

        function gitEnsureHoverPanel() {
            if (gitHoverPanel) return gitHoverPanel;
            const panel = document.createElement('div');
            panel.className = 'git-commit-hover-panel';
            panel.id = 'gitCommitHoverPanel';
            // 鼠标移入面板时取消隐藏，方便滚动/复制内容
            panel.addEventListener('mouseenter', () => {
                if (gitHoverHideTimer) {
                    clearTimeout(gitHoverHideTimer);
                    gitHoverHideTimer = null;
                }
            });
            panel.addEventListener('mouseleave', () => gitScheduleHideCommitHover());
            document.body.appendChild(panel);
            gitHoverPanel = panel;
            return panel;
        }

        function gitCommitByOid(oid) {
            if (!oid || typeof gitCommitLookup[oid] !== 'number') return null;
            return gitCommits[gitCommitLookup[oid]] || null;
        }

        function gitCommitRefsHtml(oid) {
            let html = '';
            for (const h of gitHeads) {
                if (h.hash !== oid) continue;
                const cls = h.name === gitCurrentBranch
                    ? 'git-graph-ref git-graph-ref-head'
                    : 'git-graph-ref git-graph-ref-local';
                html += `<span class="${cls}">${gitEscapeHtml(h.name)}</span>`;
            }
            for (const r of gitRemotes) {
                if (r.hash === oid) html += `<span class="git-graph-ref git-graph-ref-remote">${gitEscapeHtml(r.name)}</span>`;
            }
            for (const t of gitTags) {
                if (t.hash === oid) html += `<span class="git-graph-ref git-graph-ref-tag">🏷 ${gitEscapeHtml(t.name)}</span>`;
            }
            if (gitDetached && oid === gitHeadHash) {
                html += '<span class="git-graph-ref git-graph-ref-head">HEAD</span>';
            }
            return html;
        }

        function gitPositionCommitHover(row) {
            const panel = gitHoverPanel;
            if (!panel || !row) return;
            const rect = row.getBoundingClientRect();
            const panelW = panel.offsetWidth || 320;
            const panelH = panel.offsetHeight || 240;
            const gap = 10;

            let left = rect.right + gap;
            if (left + panelW > window.innerWidth - 8) left = rect.left - panelW - gap;
            if (left < 8) left = 8;

            let top = rect.top;
            if (top + panelH > window.innerHeight - 8) top = window.innerHeight - panelH - 8;
            if (top < 8) top = 8;

            panel.style.left = left + 'px';
            panel.style.top = top + 'px';
        }

        function gitShowCommitHover(row, oid) {
            const commit = gitCommitByOid(oid);
            if (!commit) return;
            const panel = gitEnsureHoverPanel();
            const c = commit.commit || {};
            const author = c.author || {};
            const full = c.message || '';
            const newline = full.indexOf('\n');
            const subject = (newline >= 0 ? full.slice(0, newline) : full) || '(无提交消息)';
            const body = newline >= 0 ? full.slice(newline + 1).replace(/^\s*\n/, '') : '';
            const parents = c.parent || [];
            const refsHtml = gitCommitRefsHtml(oid);
            const shortSha = gitShortSha(commit.oid);

            panel.innerHTML = `
                <div class="git-hover-title">${gitEscapeHtml(subject)}</div>
                ${body ? `<div class="git-hover-msg">${gitEscapeHtml(body)}</div>` : ''}
                ${refsHtml ? `<div class="git-hover-refs">${refsHtml}</div>` : ''}
                <div class="git-hover-meta">
                    <div class="git-hover-row">
                        <span class="git-hover-label">提交</span>
                        <span class="git-hover-sha" title="${gitEscapeHtml(commit.oid)}">${shortSha}</span>
                    </div>
                    <div class="git-hover-row">
                        <span class="git-hover-label">作者</span>
                        <span>${gitEscapeHtml(author.name || '')} &lt;${gitEscapeHtml(author.email || '')}&gt;</span>
                    </div>
                    <div class="git-hover-row">
                        <span class="git-hover-label">时间</span>
                        <span>${gitFormatTime(author.timestamp)}（${gitFormatRelative(author.timestamp)}）</span>
                    </div>
                    <div class="git-hover-row">
                        <span class="git-hover-label">父提交</span>
                        <span>${parents.length ? parents.map((p) => gitShortSha(p)).join('、') : '无（初始提交）'}</span>
                    </div>
                </div>`;

            // 先显示再量高度，避免 display:none 时 offsetHeight 恒为 0
            panel.style.display = 'block';
            panel.classList.add('show');
            gitHoverOid = oid;
            gitPositionCommitHover(row);
        }

        function gitHideCommitHover() {
            if (gitHoverTimer) {
                clearTimeout(gitHoverTimer);
                gitHoverTimer = null;
            }
            if (gitHoverHideTimer) {
                clearTimeout(gitHoverHideTimer);
                gitHoverHideTimer = null;
            }
            gitHoverOid = null;
            if (gitHoverPanel) {
                gitHoverPanel.classList.remove('show');
                gitHoverPanel.style.display = 'none';
            }
        }

        function gitScheduleHideCommitHover() {
            if (gitHoverHideTimer) clearTimeout(gitHoverHideTimer);
            gitHoverHideTimer = setTimeout(gitHideCommitHover, 180);
        }

        async function gitSelectCommit(oid, opts = {}) {
            if (!oid || typeof gitCommitLookup[oid] !== 'number') return;
            const commit = gitCommits[gitCommitLookup[oid]];
            if (!commit) return;
            gitActiveOid = oid;
            gitActiveFile = null;
            const gen = ++gitFilesGen;

            if (gitGraphRows) {
                gitGraphRows.querySelectorAll('.git-graph-row').forEach((row) => {
                    row.classList.toggle('git-graph-row-active', row.dataset.gitOid === oid);
                });
            }
            if (gitDetailArea) {
                gitDetailArea.innerHTML = '<div class="git-empty-state"><div class="git-empty-hint">正在读取提交详情…</div></div>';
            }
            gitShowDiffPlaceholder('正在读取文件变更…');

            let files = [];
            try {
                files = await gitApi().files(gitRepoDir, oid, (commit.commit.parent || [])[0] || null);
            } catch (e) {
                if (gen !== gitFilesGen) return;
                if (gitDetailArea) {
                    gitDetailArea.innerHTML = `<div class="git-empty-state"><div class="git-empty-hint">读取变更失败：${gitEscapeHtml(gitErr(e))}</div></div>`;
                }
                gitShowDiffPlaceholder('读取文件变更失败');
                return;
            }
            if (gen !== gitFilesGen) return;

            gitChangedFiles = Array.isArray(files) ? files : [];
            gitRenderDetail(commit, gitChangedFiles);
            if (gitChangedFiles.length === 0) {
                gitShowDiffPlaceholder('该提交没有文件变更');
                return;
            }
            gitShowDiffPlaceholder('选择一个文件查看差异');
            if (opts.autoOpenFile) await gitShowCommitDiff(gitChangedFiles[0]);
        }

        function gitRenderDetail(commit, files) {
            if (!gitDetailArea) return;
            const msg = commit.commit.message || '';
            const newline = msg.indexOf('\n');
            const subject = (newline >= 0 ? msg.slice(0, newline) : msg) || '(无提交消息)';
            const body = newline >= 0 ? msg.slice(newline + 1).replace(/^\s*\n/, '') : '';
            const parents = commit.commit.parent || [];
            let additions = 0;
            let deletions = 0;
            for (const f of files) {
                if (typeof f.additions === 'number') additions += f.additions;
                if (typeof f.deletions === 'number') deletions += f.deletions;
            }
            const statHtml = (additions || deletions)
                ? `<span class="git-file-additions">+${additions}</span><span class="git-file-deletions">−${deletions}</span>`
                : '';
            const parentHtml = parents.length
                ? `<span>父提交</span>${parents.map((p) => `<span class="git-parent-chip" title="${gitEscapeHtml(p)}">${gitShortSha(p)}</span>`).join('')}${parents.length > 1 ? '<span class="git-parent-note">（对比第一个父提交）</span>' : ''}`
                : '<span class="git-parent-note">初始提交（无父提交）</span>';

            gitDetailArea.innerHTML = `
                <div class="git-detail-layout">
                    <div class="git-detail-left">
                        <div class="git-detail-header">
                            <span class="git-detail-subject">${gitEscapeHtml(subject)}</span>
                        </div>
                        <div class="git-detail-header">
                            <span class="git-detail-sha" title="${gitEscapeHtml(commit.oid)}">${gitShortSha(commit.oid)}</span>
                            <span>👤 ${gitEscapeHtml(commit.commit.author.name)} &lt;${gitEscapeHtml(commit.commit.author.email)}&gt;</span>
                            <span title="${gitFormatTime(commit.commit.author.timestamp)}">🕐 ${gitFormatRelative(commit.commit.author.timestamp)}</span>
                            <span>📄 ${files.length} 个文件</span>
                            ${statHtml}
                        </div>
                        <div class="git-detail-header git-detail-parents">${parentHtml}</div>
                        ${body ? `<div class="git-detail-fullmsg">${gitEscapeHtml(body)}</div>` : ''}
                    </div>
                    <div class="git-detail-right" id="gitChangedFiles">${gitRenderFileTable(files)}</div>
                </div>`;
        }

        function gitRenderFileTable(files) {
            if (!files.length) {
                return '<div class="git-empty-state"><div class="git-empty-hint">无文件变更</div></div>';
            }
            let html = `
                <div class="git-file-tree-scroll">
                    <table class="git-file-tree">
                        <colgroup><col style="width:24px"/><col/><col style="width:60px"/><col style="width:60px"/></colgroup>
                        <tbody>`;
            for (let i = 0; i < files.length; i++) {
                const f = files[i];
                const letter = gitFileStatusLabel(f.status);
                const iconCls = f.status === 'added' ? 'git-file-added'
                    : f.status === 'removed' ? 'git-file-removed' : 'git-file-modified';
                const displayPath = f.from ? `${f.from} → ${f.path}` : f.path;
                const add = f.binary ? '二进制' : (typeof f.additions === 'number' ? `+${f.additions}` : '');
                const del = f.binary ? '' : (typeof f.deletions === 'number' ? `−${f.deletions}` : '');
                const active = gitActiveFile && gitActiveFile.path === f.path ? ' class="git-file-active"' : '';
                html += `
                    <tr${active} data-git-fidx="${i}" title="${gitEscapeHtml(f.path)}">
                        <td class="git-file-icon ${iconCls}">${letter}</td>
                        <td class="git-file-path">${gitEscapeHtml(displayPath)}</td>
                        <td class="git-file-num git-file-additions">${add}</td>
                        <td class="git-file-num git-file-deletions">${del}</td>
                    </tr>`;
            }
            html += '</tbody></table></div>';
            return html;
        }

        async function gitReadBlobText(oid, path) {
            if (!oid) return { text: '' };
            try {
                const payload = await gitApi().readBlob(gitRepoDir, oid, path);
                if (payload.isBinary) return { text: '', binary: true };
                if (payload.data && payload.data.length > GIT_DIFF_MAX_CHARS) {
                    return { text: '', error: '文件过大，跳过内容加载' };
                }
                return { text: gitDecode(payload.data) };
            } catch (e) {
                return { text: '', error: gitErr(e) };
            }
        }

        async function gitShowCommitDiff(file) {
            if (!file) return;
            const commit = gitCommits[gitCommitLookup[gitActiveOid]];
            if (!commit) return;
            gitActiveFile = file;
            if (gitDetailArea) {
                gitDetailArea.querySelectorAll('tr[data-git-fidx]').forEach((tr) => {
                    tr.classList.toggle('git-file-active', parseInt(tr.dataset.gitFidx, 10) === gitChangedFiles.indexOf(file));
                });
            }

            const token = ++gitDiffToken;
            const parent = (commit.commit.parent || [])[0] || null;
            const status = file.status;
            const oldPath = file.from || file.path;

            let original = { text: '' };
            let modified = { text: '' };
            if (status === 'added') {
                modified = await gitReadBlobText(commit.oid, file.path);
            } else if (status === 'removed') {
                original = await gitReadBlobText(parent, file.path);
            } else if (status === 'renamed' || status === 'copied') {
                const pair = await Promise.all([
                    gitReadBlobText(parent, oldPath),
                    gitReadBlobText(commit.oid, file.path),
                ]);
                original = pair[0];
                modified = pair[1];
            } else {
                const pair = await Promise.all([
                    gitReadBlobText(parent, file.path),
                    gitReadBlobText(commit.oid, file.path),
                ]);
                original = pair[0];
                modified = pair[1];
            }
            if (token !== gitDiffToken) return;

            if (original.binary || modified.binary) {
                gitShowDiffPlaceholder(`"${file.path}" 是二进制文件，无法对比`);
                return;
            }
            const problem = original.error || modified.error;
            if (problem) {
                gitShowDiffPlaceholder(`"${file.path}"：${problem}`);
                return;
            }
            const badge = gitFileStatusLabel(status) + (status === 'renamed' ? ' 重命名' : status === 'copied' ? ' 复制' : '');
            const displayPath = file.from ? `${file.from} → ${file.path}` : file.path;
            await gitMountDiff({
                original: original.text || '',
                modified: modified.text || '',
                path: file.path,
                headerHtml: gitDiffHeaderHtml({
                    path: displayPath,
                    badge,
                }),
            });
        }

        function gitFindStatusItem(kind, path) {
            const pool = kind === 'staged' ? gitWorkingStatus.staged
                : kind === 'conflict' ? gitWorkingStatus.conflicted
                    : gitWorkingStatus.unstaged;
            return pool.find((it) => it.path === path) || null;
        }

        function gitMarkStatusActive(row) {
            document.querySelectorAll('.git-status-item.active').forEach((el) => el.classList.remove('active'));
            if (row) row.classList.add('active');
        }

        async function gitOnStatusClick(e) {
            const row = e.target.closest('.git-status-item');
            if (!row) return;
            const kind = row.dataset.gitKind;
            const path = row.dataset.gitPath;
            const item = gitFindStatusItem(kind, path);
            if (!item) return;
            const btn = e.target.closest('[data-git-action]');
            if (btn) {
                e.stopPropagation();
                const action = btn.dataset.gitAction;
                if (action === 'stage') await gitStageItems([item]);
                else if (action === 'unstage') await gitUnstageItems([item]);
                else if (action === 'discard') await gitDiscardItem(item);
                return;
            }
            gitActiveStatusItem = item;
            gitMarkStatusActive(row);
            await gitShowStatusDiff(item, kind === 'staged' ? 'staged' : 'worktree');
        }

        async function gitStageItems(items) {
            const list = (items || []).filter(Boolean);
            if (list.length === 0) return;
            if (gitBusy) return;
            gitBusy = true;
            try {
                await gitApi().stage(gitRepoDir, list.map((it) => it.path));
                gitToast(`✓ 已暂存 ${list.length} 个文件`, 'success');
                await gitRefreshStatus();
            } catch (e) {
                gitToast('✗ 暂存失败：' + gitErr(e), 'error');
            } finally {
                gitBusy = false;
                gitUpdateAutoBtn();
            }
        }

        async function gitUnstageItems(items) {
            const list = (items || []).filter(Boolean);
            if (list.length === 0) return;
            if (gitBusy) return;
            gitBusy = true;
            try {
                // 重命名条目必须同时取消新旧两个路径，否则会残留一条「已暂存的删除」
                const paths = [];
                for (const it of list) {
                    paths.push(it.path);
                    if (it.from) paths.push(it.from);
                }
                await gitApi().unstage(gitRepoDir, paths);
                gitToast(`✓ 已取消暂存 ${list.length} 个文件`, 'success');
                await gitRefreshStatus();
            } catch (e) {
                gitToast('✗ 取消暂存失败：' + gitErr(e), 'error');
            } finally {
                gitBusy = false;
                gitUpdateAutoBtn();
            }
        }

        async function gitDiscardItem(item) {
            if (!item || gitBusy) return;
            const untracked = item.kind === 'untracked';
            const isDir = untracked && item.path.endsWith('/');
            const title = untracked ? '确认删除未跟踪内容' : '确认放弃更改';
            const body = untracked
                ? (isDir
                    ? `将把整个目录移入回收站：\n${item.path}`
                    : `将删除未跟踪文件：\n${item.path}\n此操作不可撤销。`)
                : `将把 ${item.path} 恢复为上次提交的内容，未提交的修改会丢失。`;
            showConfirmModal(title, body, async (ok) => {
                if (!ok) return;
                gitBusy = true;
                try {
                    if (untracked) {
                        const { invoke } = window.__TAURI__.core;
                        if (isDir) {
                            await invoke('move_dir_to_trash', { path: item.path.replace(/\/+$/, '') });
                        } else {
                            await invoke('delete', { path: gitRepoDir + '/' + item.path });
                        }
                    } else {
                        const paths = [item.path];
                        if (item.from) paths.push(item.from);
                        await gitApi().discard(gitRepoDir, paths);
                    }
                    gitToast('✓ 已放弃更改', 'success');
                    await gitRefreshStatus();
                    gitShowDiffPlaceholder('选择一个文件查看差异');
                } catch (e) {
                    gitToast('✗ 操作失败：' + gitErr(e), 'error');
                } finally {
                    gitBusy = false;
                    gitUpdateAutoBtn();
                }
            });
        }

        async function gitRefreshStatus() {
            if (!gitRepoDir || !window.GitRustAdapter) return;
            let entries = [];
            try {
                entries = await gitApi().status(gitRepoDir);
            } catch (e) {
                gitWorkingStatus = { staged: [], unstaged: [], conflicted: [] };
                gitRenderStatusAll([], [], [], gitErr(e));
                return;
            }
            const staged = [];
            const unstaged = [];
            const conflicted = [];
            for (const raw of entries || []) {
                const x = raw.x || ' ';
                const y = raw.y || ' ';
                const base = { path: raw.path, from: raw.from || null };
                if (x === '?' && y === '?') {
                    unstaged.push({ ...base, code: '?', kind: 'untracked' });
                    continue;
                }
                const conflict = x === 'U' || y === 'U' || (x === 'A' && y === 'A') || (x === 'D' && y === 'D');
                if (conflict) {
                    conflicted.push({ ...base, code: 'U', kind: 'conflict' });
                    continue;
                }
                // X = index vs HEAD → 已暂存；Y = worktree vs index → 未暂存。
                // porcelain v1 未变更位是空格，v2 是 `.`；两者都视为未变更（防后端/旧适配器混用）。
                if (x !== ' ' && x !== '.' && x !== '?') staged.push({ ...base, code: x, kind: 'staged' });
                if (y !== ' ' && y !== '.') unstaged.push({ ...base, code: y, kind: 'unstaged' });
            }
            gitWorkingStatus = { staged, unstaged, conflicted };
            // 刷新后把「当前选中文件」迁移到新对象/新分组：
            // 暂存/取消暂存只改变 kind，不应让右侧 diff 继续显示旧视角或丢失选中。
            const hadActive = !!gitActiveStatusItem;
            if (hadActive) {
                const old = gitActiveStatusItem;
                const all = [...staged, ...unstaged, ...conflicted];
                gitActiveStatusItem = all.find((it) => it.path === old.path && it.kind === old.kind)
                    || all.find((it) => it.path === old.path)
                    || null;
            }
            gitRenderStatusAll(staged, unstaged, conflicted, null);
            if (hadActive) {
                if (gitActiveStatusItem) {
                    const scope = gitActiveStatusItem.kind === 'staged' ? 'staged' : 'worktree';
                    await gitShowStatusDiff(gitActiveStatusItem, scope);
                } else {
                    gitShowDiffPlaceholder('选择一个文件查看差异');
                }
            }
        }

        function gitStatusItemHtml(item) {
            // Git 的未跟踪新文件（porcelain `??`）在列表里按新增展示为 A；
            // 但 item.kind 仍保持 untracked，暂存/删除等操作语义不变。
            const isUntrackedNew = item.kind === 'untracked';
            const cls = isUntrackedNew ? 'added' : gitStatusLabel(item.code);
            const label = isUntrackedNew ? 'A' : item.code;
            const displayPath = item.from ? `${item.from} → ${item.path}` : item.path;
            const btns = [];
            if (item.kind === 'staged') {
                btns.push('<button class="git-status-item-btn unstage" data-git-action="unstage" title="取消暂存">−</button>');
            } else if (item.kind === 'conflict') {
                btns.push('<button class="git-status-item-btn stage" data-git-action="stage" title="标记为已解决（暂存当前内容）">✓</button>');
            } else {
                btns.push('<button class="git-status-item-btn stage" data-git-action="stage" title="暂存">+</button>');
                btns.push('<button class="git-status-item-btn discard" data-git-action="discard" title="放弃更改">×</button>');
            }
            const active = gitActiveStatusItem && gitActiveStatusItem.kind === item.kind && gitActiveStatusItem.path === item.path
                ? ' active' : '';
            return `<div class="git-status-item${active}" data-git-kind="${item.kind}" data-git-path="${gitEscapeHtml(item.path)}" title="${gitEscapeHtml(item.path)}">
                <span class="git-status-item-icon ${cls}">${label}</span>
                <span class="git-status-item-path">${gitEscapeHtml(displayPath)}</span>
                <div class="git-status-item-btns">${btns.join('')}</div>
            </div>`;
        }

        function gitRenderStatusAll(staged, unstaged, conflicted, error) {
            const setHtml = (el, html) => { if (el) el.innerHTML = html; };
            if (error) {
                const html = `<div class="git-status-error">读取工作区状态失败：${gitEscapeHtml(error)}</div>`;
                setHtml(gitAddList, html);
                setHtml(gitChangedList, html);
                if (gitConflictSection) gitConflictSection.style.display = 'none';
                return;
            }
            setHtml(gitAddList, staged.length
                ? staged.map(gitStatusItemHtml).join('')
                : '<div class="git-status-empty">暂无暂存文件</div>');
            setHtml(gitChangedList, unstaged.length
                ? unstaged.map(gitStatusItemHtml).join('')
                : '<div class="git-status-empty">没有未提交的更改</div>');
            setHtml(gitConflictList, conflicted.map(gitStatusItemHtml).join(''));
            if (gitConflictSection) {
                gitConflictSection.style.display = conflicted.length ? '' : 'none';
                const count = document.getElementById('gitConflictCount');
                if (count) count.textContent = String(conflicted.length);
            }
            const stagedCount = document.getElementById('gitStagedCount');
            if (stagedCount) {
                stagedCount.textContent = String(staged.length);
                stagedCount.style.display = staged.length ? '' : 'none';
            }
            const changedCount = document.getElementById('gitChangedCount');
            if (changedCount) {
                changedCount.textContent = String(unstaged.length);
                changedCount.style.display = unstaged.length ? '' : 'none';
            }
            // 「自动」按钮可用性随暂存数量变化
            gitUpdateAutoBtn();
        }

        async function gitReadWorktreeText(path) {
            try {
                const { invoke } = window.__TAURI__.core;
                const bytes = await invoke('read_file_binary', { path: gitRepoDir + '/' + path });
                const arr = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes || []);
                if (arr.length > GIT_DIFF_MAX_CHARS) return { text: '', error: '文件过大，跳过内容加载' };
                for (let i = 0; i < Math.min(arr.length, 8000); i++) {
                    if (arr[i] === 0) return { text: '', binary: true };
                }
                return { text: new TextDecoder('utf-8', { fatal: false }).decode(arr) };
            } catch (e) {
                return { text: '', error: gitErr(e) };
            }
        }

        async function gitReadIndexText(path) {
            try {
                const payload = await gitApi().readIndexBlob(gitRepoDir, path);
                if (payload.isBinary) return { text: '', binary: true };
                return { text: gitDecode(payload.data) };
            } catch (e) {
                return { text: '', error: gitErr(e) };
            }
        }

        async function gitShowStatusDiff(item, scope = 'worktree') {
            if (!item) return;
            gitActiveStatusItem = item;
            gitActiveStatusScope = scope;
            if (item.path.endsWith('/')) {
                gitShowDiffPlaceholder(`"${item.path}" 是未跟踪目录：暂存/放弃按整个目录处理，差异请展开到文件后查看`);
                return;
            }
            const token = ++gitDiffToken;
            const path = item.path;
            const headPath = item.from || path;
            const stagedView = scope === 'staged';

            // 语义严格对齐 git：
            //   已暂存 = HEAD ↔ index；工作区 = index ↔ 工作区；未跟踪 = 空 ↔ 工作区
            let original = { text: '' };
            let modified = { text: '' };
            if (stagedView) {
                if (!(item.code === 'A')) {
                    original = await gitReadBlobText(gitHeadHash, headPath);
                }
                modified = item.code === 'D' ? { text: '' } : await gitReadIndexText(path);
            } else {
                if (item.kind !== 'untracked') {
                    original = await gitReadIndexText(path);
                }
                modified = item.code === 'D' ? { text: '' } : await gitReadWorktreeText(path);
            }
            if (token !== gitDiffToken) return;

            if (original.binary || modified.binary) {
                gitShowDiffPlaceholder(`"${path}" 是二进制文件，无法对比`);
                return;
            }
            const problem = original.error || modified.error;
            if (problem) {
                gitShowDiffPlaceholder(`"${path}"：${problem}`);
                return;
            }

            const scopeTabs = item.kind === 'staged'
                ? `<div class="git-scope-tabs">
                        <button class="git-scope-tab ${scope === 'worktree' ? 'active' : ''}" data-git-scope="worktree">工作区</button>
                        <button class="git-scope-tab ${scope === 'staged' ? 'active' : ''}" data-git-scope="staged">已暂存</button>
                   </div>`
                : '';
            await gitMountDiff({
                original: original.text || '',
                modified: modified.text || '',
                path,
                headerHtml: gitDiffHeaderHtml({
                    path,
                    badge: scope === 'staged' ? '已暂存' : '工作区',
                    scopeTabs,
                }),
            });
        }

        async function gitLoadIdentity() {
            if (!gitRepoDir) return;
            try {
                gitIdentity = (await gitApi().identity(gitRepoDir)) || { name: '', email: '' };
            } catch (e) {
                gitIdentity = { name: '', email: '' };
            }
            const missing = !gitIdentity.name || !gitIdentity.email;
            if (gitIdentityHint) {
                gitIdentityHint.textContent = missing
                    ? '未配置提交身份：请 `git config` 配置'
                    : `${gitIdentity.name} <${gitIdentity.email}>`;
                gitIdentityHint.classList.toggle('warn', missing);
            }
            if (gitIdentityRow) gitIdentityRow.style.display = missing ? '' : 'none';
            if (missing) {
                const nameInput = document.getElementById('gitIdentityName');
                const emailInput = document.getElementById('gitIdentityEmail');
                if (nameInput && !nameInput.value) nameInput.value = gitIdentity.name || '';
                if (emailInput && !emailInput.value) emailInput.value = gitIdentity.email || '';
            }
        }

        async function gitSaveIdentity() {
            const nameInput = document.getElementById('gitIdentityName');
            const emailInput = document.getElementById('gitIdentityEmail');
            const name = (nameInput ? nameInput.value : '').trim();
            const email = (emailInput ? emailInput.value : '').trim();
            if (!name || !email) {
                gitToast('提交姓名和邮箱都要填写', 'warning');
                return;
            }
            try {
                await gitApi().setIdentity(gitRepoDir, name, email);
                gitToast('✓ 提交身份已保存', 'success');
                await gitLoadIdentity();
            } catch (e) {
                gitToast('✗ 保存失败：' + gitErr(e), 'error');
            }
        }

        async function gitDoCommit() {
            if (!gitViewActive || gitBusy) return;
            const message = (gitCommitMsgInput ? gitCommitMsgInput.value : '').trim();
            if (!message) {
                gitToast('请输入提交消息', 'warning');
                if (gitCommitMsgInput) gitCommitMsgInput.focus();
                return;
            }
            if (!gitIdentity.name || !gitIdentity.email) {
                gitToast('请先填写提交身份（姓名 / 邮箱）', 'warning');
                if (gitIdentityRow) gitIdentityRow.style.display = '';
                return;
            }

            gitBusy = true;
            if (gitCommitBtn) gitCommitBtn.disabled = true;
            try {
                // 提交前以真实 status 为准，避免"以为提交了但暂存区是空的"
                await gitRefreshStatus();
                if (gitWorkingStatus.staged.length === 0) {
                    gitToast('没有暂存的更改，先暂存文件再提交', 'warning');
                    return;
                }
                if (gitWorkingStatus.conflicted.length > 0) {
                    gitToast('存在未解决的冲突，请先解决并暂存', 'warning');
                    return;
                }
                const sha = await gitApi().commit(gitRepoDir, message, gitIdentity.name, gitIdentity.email);
                gitToast('✓ 已提交 ' + gitShortSha(sha), 'success');
                if (gitCommitMsgInput) gitCommitMsgInput.value = '';
                await gitLoadRepo({ filepath: gitFileFilter, keepSelection: false });
            } catch (e) {
                gitToast('✗ 提交失败：' + gitErr(e), 'error');
            } finally {
                gitBusy = false;
                gitUpdateAutoBtn();
            }
        }

        function gitFriendlyError(e) {
            const raw = gitErr(e);
            const idx = raw.indexOf('|');
            return idx >= 0 ? raw.slice(idx + 1) : raw;
        }

        function gitUpdateAutoBtn() {
            const auto = document.getElementById('gitAutoBtn');
            const label = document.getElementById('gitAutoLabel');
            const spinner = document.getElementById('gitAutoSpinner');
            const hasStaged = gitWorkingStatus.staged.length > 0;
            const hardBusy = gitGenerating || !!gitSyncing;

            if (auto) {
                // 只在「生成中 / 同步中」硬禁用；其余情况保持可点，点击后给明确反馈，
                // 避免前端状态短暂滞后导致按钮被禁用、点击“没有反应”。
                auto.disabled = hardBusy;
                auto.classList.toggle('is-idle', !hasStaged);
                auto.title = gitGenerating
                    ? '正在生成提交信息…'
                    : (hasStaged ? '根据暂存改动生成提交信息' : '当前没有暂存文件，点击会提示先暂存');
                if (label) label.textContent = gitGenerating ? '生成中' : '自动';
                if (spinner) spinner.classList.toggle('on', gitGenerating);
            }

            const commit = document.getElementById('gitCommitBtn');
            const refresh = document.getElementById('gitRefreshBtn');
            if (commit) commit.disabled = hardBusy;
            if (refresh) refresh.disabled = hardBusy;

            const pull = document.getElementById('gitPullBtn');
            const push = document.getElementById('gitPushBtn');
            const hasRemote = !!(gitRemoteStatus && gitRemoteStatus.has_remote);
            const canSync = !hardBusy && !gitBusy && hasRemote && !(gitRemoteStatus && gitRemoteStatus.detached);
            if (pull) {
                pull.disabled = !canSync;
                pull.textContent = gitSyncing === 'pull' ? '拉取中…' : '拉取';
                pull.title = canSync ? '从远端拉取（仅快进合并）' : (!hasRemote ? '未配置远程仓库' : '当前不可用');
            }
            if (push) {
                push.disabled = !canSync;
                push.textContent = gitSyncing === 'push' ? '推送中…' : '推送';
                push.title = canSync ? '推送到远端' : (!hasRemote ? '未配置远程仓库' : '当前不可用');
            }
        }

        async function gitRefreshRemoteStatus() {
            if (!gitRepoDir || !window.GitRustAdapter) {
                gitRemoteStatus = null;
                gitUpdateAutoBtn();
                return;
            }
            try {
                // 直接复用 parse_refs（内含 remote/upstream/ahead/behind），少一次 IPC 与一轮重复 git 查询
                const refs = await gitApi().parseRefs(gitRepoDir);
                gitApplyRefs(refs);
            } catch (e) {
                console.warn('[git] 刷新远端状态失败', e);
                gitRemoteStatus = null;
            }
            gitUpdateRepoInfo();
            gitUpdateAutoBtn();
        }

        async function gitGenerateCommitMessage() {
            if (!gitViewActive || gitGenerating) return;
            if (gitBusy || gitSyncing) {
                gitToast('正在处理其他操作，请稍候再试', 'warning');
                return;
            }
            gitGenerating = true;
            gitUpdateAutoBtn();
            console.info('[git-auto] click', { staged: gitWorkingStatus.staged.length });
            try {
                // 每次点击都先用真实 git 状态校验，避免前端列表滞后导致误判
                await gitRefreshStatus();
                if (!gitViewActive) return;
                if (gitWorkingStatus.staged.length === 0) {
                    gitToast('没有暂存的更改，请先在「变更」里暂存文件', 'warning');
                    return;
                }

                const res = await window.__TAURI__.core.invoke('git_suggest_commit_message', {
                    dirPath: gitRepoDir,
                });
                if (!gitViewActive) return;
                const message = (res && res.message ? res.message : '').trim();
                if (!message) throw new Error((res && res.notes) || '未生成提交信息');

                // 需求：已有内容直接覆盖（不弹确认），用户可 Ctrl+Z 撤销
                if (gitCommitMsgInput) {
                    gitCommitMsgInput.value = message;
                    gitCommitMsgInput.focus();
                    try {
                        gitCommitMsgInput.setSelectionRange(message.length, message.length);
                    } catch (e) { }
                }
                console.info('[git-auto] done', {
                    prompt: res.prompt_source,
                    fallback: res.fallback,
                    truncated: res.truncated,
                    elapsed_ms: res.elapsed_ms,
                });
                gitToast('✓ 已生成提交信息' + (res.truncated ? '（diff 已截断）' : ''), 'success');
                if (res.notes) gitToast(res.notes, 'info');
            } catch (e) {
                console.error('[git-auto] failed', e);
                gitToast('✗ 生成失败：' + gitFriendlyError(e), 'error');
            } finally {
                gitGenerating = false;
                gitUpdateAutoBtn();
            }
        }

        async function gitDoPull() {
            if (!gitViewActive || gitSyncing || gitGenerating || gitBusy) return;
            if (!gitRemoteStatus || !gitRemoteStatus.has_remote) {
                gitToast('未配置远程仓库，无法拉取', 'warning');
                return;
            }
            gitSyncing = 'pull';
            gitUpdateAutoBtn();
            try {
                const res = await window.__TAURI__.core.invoke('git_pull', { dir: gitRepoDir });
                gitToast('✓ ' + ((res && res.message) || '已拉取'), 'success');
                if (res && res.detail) console.info('[git pull]', res.detail);
                await gitLoadRepo({ filepath: gitFileFilter, keepSelection: true });
            } catch (e) {
                gitToast('✗ 拉取失败：' + gitFriendlyError(e), 'error');
            } finally {
                gitSyncing = '';
                gitUpdateAutoBtn();
            }
        }

        async function gitDoPush() {
            if (!gitViewActive || gitSyncing || gitGenerating || gitBusy) return;
            if (!gitRemoteStatus || !gitRemoteStatus.has_remote) {
                gitToast('未配置远程仓库，无法推送', 'warning');
                return;
            }
            gitSyncing = 'push';
            gitUpdateAutoBtn();
            try {
                const res = await window.__TAURI__.core.invoke('git_push', { dir: gitRepoDir });
                gitToast('✓ ' + ((res && res.message) || '已推送'), 'success');
                if (res && res.detail) console.info('[git push]', res.detail);
                await gitRefreshRemoteStatus();
            } catch (e) {
                gitToast('✗ 推送失败：' + gitFriendlyError(e), 'error');
            } finally {
                gitSyncing = '';
                gitUpdateAutoBtn();
            }
        }

        async function gitDoRefresh() {
            if (!gitViewActive) return;
            try {
                await gitLoadRepo({ filepath: gitFileFilter, keepSelection: true });
                gitToast('✓ 已刷新', 'success');
            } catch (e) {
                gitToast('✗ 刷新失败：' + gitErr(e), 'error');
            }
        }

        /** 旧版本保存的 ROOT_DIR 可能带 Windows `\\?\` 前缀；verbatim 路径下拼接 `/.git` 会失败。 */
        function normalizeGitFsPath(value) {
            let s = String(value || '');
            if (s.startsWith('\\\\?\\UNC\\')) s = '\\\\' + s.slice(8);
            else if (s.startsWith('\\\\?\\')) s = s.slice(4);
            return s.replace(/[\/\\]+$/, '');
        }

        async function openGitPageCore(fileFilter = null) {
            const tEnter = performance.now();
            const loading = document.getElementById('git-loading');
            const main = document.getElementById('git-main');
            if (!loading || !main) return;
            // 先显示 loading 再做视图切换/模块清理，避免切换空窗期看起来像“卡住”
            main.style.display = 'none';
            loading.style.display = 'flex';
            loading.innerHTML = `<div class="raw-spinner"></div><span style="color:var(--color-text-secondary);font-size:12px">正在读取仓库…</span>`;

            await switchToView(gitRecordsContainer, 'flex');
            console.info(`[git] switchToView ${Math.round(performance.now() - tEnter)}ms`);
            // 让 loading 有机会渲染
            await new Promise((r) => setTimeout(r, 16));

            try {
                if (!window.__TAURI__) throw new Error('Git 记录仅在桌面版（Tauri）中可用');
                await gitEnsureAdapter();
                const root = normalizeGitFsPath(currentRootPath);
                if (!root) throw new Error('请先在左侧打开一个目录');
                if (!gitRepoDir || gitRepoDir !== root) {
                    gitRepoDir = root;
                }
                const { invoke } = window.__TAURI__.core;
                const hasGit = await invoke('exists', { path: root + '/.git' }).catch(() => false);
                if (!hasGit) throw new Error('当前目录不是 Git 仓库（未找到 .git），请打开仓库根目录');

                gitBindEvents();
                gitResetViewDom();
                gitViewActive = true;
                await gitLoadRepo({ filepath: fileFilter, keepSelection: false });
                loading.style.display = 'none';
                main.style.display = 'flex';
                // 布局可见后再应用记忆的分隔高度（隐藏时 clientHeight 为 0，会被错误夹取）
                gitApplySavedSplits();
                // 布局从 display:none 变为可见后，轨道图需要按真实视口重画一次
                gitScheduleGraphPaint();
                // 后台预热 Monaco：首屏不等待它，用户点开文件时通常已就绪
                initMonacoEditor().catch(() => { });
            } catch (e) {
                gitViewActive = false;
                main.style.display = 'none';
                loading.style.display = 'flex';
                loading.innerHTML = `
                    <div class="git-empty-state">
                        <div class="git-empty-icon">⚠️</div>
                        <div class="git-empty-hint">无法打开 Git 记录</div>
                        <div class="git-empty-sub">${gitEscapeHtml(gitErr(e))}</div>
                        <button class="git-empty-btn" id="gitRetryBtn">重试</button>
                    </div>`;
                const retry = document.getElementById('gitRetryBtn');
                if (retry) retry.addEventListener('click', () => openGitPageCore(fileFilter));
            }
        }

    // 兼容层：拆分前这些函数是 main 的全局函数，保留原入口避免回归
    window.gitFormatTime = gitFormatTime;
    window.gitFormatRelative = gitFormatRelative;
    window.gitToast = gitToast;
    window.gitEnsureAdapter = gitEnsureAdapter;
    window.gitStatusLabel = gitStatusLabel;
    window.gitFileStatusLabel = gitFileStatusLabel;
    window.gitDisposeDiffEditor = gitDisposeDiffEditor;
    window.gitDiffHeaderHtml = gitDiffHeaderHtml;
    window.gitShowDiffPlaceholder = gitShowDiffPlaceholder;
    window.gitDiffRevealChange = gitDiffRevealChange;
    window.gitDiffNavigate = gitDiffNavigate;
    window.gitUpdateDiffNavUI = gitUpdateDiffNavUI;
    window.gitToggleDiffMode = gitToggleDiffMode;
    window.gitMountDiff = gitMountDiff;
    window.gitResetViewDom = gitResetViewDom;
    window.destroyGitViewData = destroyGitViewData;
    window.gitSplitterTarget = gitSplitterTarget;
    window.gitSetPaneHeight = gitSetPaneHeight;
    window.gitResetPaneHeight = gitResetPaneHeight;
    window.gitApplySavedSplits = gitApplySavedSplits;
    window.gitBindSplitters = gitBindSplitters;
    window.gitBindEvents = gitBindEvents;
    window.gitApplyRefs = gitApplyRefs;
    window.gitUpdateRepoInfo = gitUpdateRepoInfo;
    window.gitRenderRepoBanner = gitRenderRepoBanner;
    window.gitMergeHeadExists = gitMergeHeadExists;
    window.gitLoadRepo = gitLoadRepo;
    window.gitLoadHistory = gitLoadHistory;
    window.gitLoadMoreCommits = gitLoadMoreCommits;
    window.gitRenderHistory = gitRenderHistory;
    window.gitLayoutGraph = gitLayoutGraph;
    window.gitScheduleGraphPaint = gitScheduleGraphPaint;
    window.gitPaintGraphWindow = gitPaintGraphWindow;
    window.gitGraphHitTest = gitGraphHitTest;
    window.gitEnsureHoverPanel = gitEnsureHoverPanel;
    window.gitCommitByOid = gitCommitByOid;
    window.gitCommitRefsHtml = gitCommitRefsHtml;
    window.gitPositionCommitHover = gitPositionCommitHover;
    window.gitShowCommitHover = gitShowCommitHover;
    window.gitHideCommitHover = gitHideCommitHover;
    window.gitScheduleHideCommitHover = gitScheduleHideCommitHover;
    window.gitSelectCommit = gitSelectCommit;
    window.gitRenderDetail = gitRenderDetail;
    window.gitRenderFileTable = gitRenderFileTable;
    window.gitReadBlobText = gitReadBlobText;
    window.gitShowCommitDiff = gitShowCommitDiff;
    window.gitFindStatusItem = gitFindStatusItem;
    window.gitMarkStatusActive = gitMarkStatusActive;
    window.gitOnStatusClick = gitOnStatusClick;
    window.gitStageItems = gitStageItems;
    window.gitUnstageItems = gitUnstageItems;
    window.gitDiscardItem = gitDiscardItem;
    window.gitRefreshStatus = gitRefreshStatus;
    window.gitStatusItemHtml = gitStatusItemHtml;
    window.gitRenderStatusAll = gitRenderStatusAll;
    window.gitReadWorktreeText = gitReadWorktreeText;
    window.gitReadIndexText = gitReadIndexText;
    window.gitShowStatusDiff = gitShowStatusDiff;
    window.gitLoadIdentity = gitLoadIdentity;
    window.gitSaveIdentity = gitSaveIdentity;
    window.gitDoCommit = gitDoCommit;
    window.gitFriendlyError = gitFriendlyError;
    window.gitUpdateAutoBtn = gitUpdateAutoBtn;
    window.gitRefreshRemoteStatus = gitRefreshRemoteStatus;
    window.gitGenerateCommitMessage = gitGenerateCommitMessage;
    window.gitDoPull = gitDoPull;
    window.gitDoPush = gitDoPush;
    window.gitDoRefresh = gitDoRefresh;
    window.openGitPageCore = openGitPageCore;

    window.MdGitView = { open: openGitPageCore, destroy: destroyGitViewData };
})();
