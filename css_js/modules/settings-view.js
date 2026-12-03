/**
 * settings-view.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdSettingsView 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        function openSetting(isInit = false) {
            if (!isRootHandleAvailable()) return;
            if (document.querySelector('.setting-modal-overlay')) return;
            function createTagList(container, items, onChange) {
                function render() {
                    container.innerHTML = '';
                    items.forEach((item, i) => {
                        const tag = document.createElement('span');
                        tag.className = 'setting-tag';
                        tag.innerHTML = escapeHtml(item) + '<button class="setting-tag-remove" data-index="' + i + '">✕</button>';
                        tag.querySelector('.setting-tag-remove').addEventListener('click', () => {
                            items.splice(i, 1);
                            render();
                            typeof onChange === 'function' && onChange(items);
                        });
                        container.appendChild(tag);
                    });
                }
                render();
            }
            //nginx 配置
            let nginxDisplay = false;
            const nginxRestyButton = DASHBOARD_BUTTON.find(b => b.key === 'OpenResty')
            if (nginxRestyButton) {
                if (nginxRestyButton.display) {
                    nginxDisplay = true;
                }
            }
            const rootDirPath = safeLocalStorageGet("ROOT_DIR") || currentRootPath;
            // AI 内联建议：平台化快捷键提示（macOS = ⌘/Option，Windows·Linux = Ctrl/Alt）+ 多行帮助文案
            const inlineHints = (typeof MdInlineSuggest !== 'undefined')
                ? MdInlineSuggest.getShortcutHints()
                : { platform: 'windows', accept: 'Tab', dismiss: 'Esc', acceptWord: 'Ctrl+→', acceptLine: 'Ctrl+Shift+→', nextCandidate: 'Alt+]', prevCandidate: 'Alt+[', manual: 'Alt+\\' };
            const inlineHelpText = [
                'Markdown 写作续写：停止输入后在光标处显示幽灵文本建议',
                '快捷键：',
                '  ' + inlineHints.accept + '　接受全部',
                '  ' + inlineHints.dismiss + '　忽略',
                '  ' + inlineHints.acceptWord + '　逐词接受',
                '  ' + inlineHints.acceptLine + '　逐行接受',
                '  ' + inlineHints.nextCandidate + ' / ' + inlineHints.prevCandidate + '　切换候选',
                '  ' + inlineHints.manual + '　手动触发',
                '不触发区域：代码块、行内代码、Frontmatter、表格、标题行。',
                '隐私：仅发送光标前后的局部上下文，不发送整篇文档。',
                '统计：交互元数据（不含正文）本地入库，可在「知识库大屏」查看。'
            ].join('\n');
            const inlineSettings = (typeof MdInlineSuggest !== 'undefined')
                ? MdInlineSuggest.getSettings()
                : { enabled: true, autoTrigger: true, debounceMs: 300, length: 'medium', language: 'auto', style: 'follow_document' };
            const inlinePaused = (typeof MdInlineSuggest !== 'undefined') ? MdInlineSuggest.isPaused() : false;
            // 节点补全（思维导图 / 大纲）：并入本区块作为子分区
            const treeSettings = (typeof MdTreeCompletion !== 'undefined')
                ? MdTreeCompletion.getSettings()
                : { enabled: true, autoChild: true, debounceMs: 400, candidateCount: 2, length: 'medium', language: 'auto', style: 'follow_document' };
            const treePaused = (typeof MdTreeCompletion !== 'undefined') ? MdTreeCompletion.isPaused() : false;
            const switchClass = (on) => 'vpn-switch vpn-switch-sm' + (on ? ' on' : '');
            const overlay = document.createElement('div');
            overlay.className = 'setting-modal-overlay';
            const inputId = (id) => 'setting-' + id;
            overlay.innerHTML = `
                <div class="setting-modal">
                    <div class="setting-modal-header">
                        <span>系统设置</span>
                        <button class="setting-modal-close">✕</button>
                    </div>
                    <div class="setting-modal-body">
                    ${isInit ? `
                        <div class="setting-section">
                            <div class="setting-section-title">所选目录路径</div>
                            <div class="setting-section-body">
                                <div class="setting-row">
                                    <label>目录路径</label>
                                    <input class="setting-text" id="${inputId('currentRootPath')}" value="${escapeHtml(rootDirPath)}" placeholder="请输入目录路径...">
                                </div>
                            </div>
                        </div> 
                    ` : ''}
                        <div class="setting-section">
                            <div class="setting-section-title">模型接入 <span class="setting-help" data-tippy-content="支持多模型配置（OpenAI 兼容 / Anthropic），内置主流厂商预设模板，选择厂商自动带出接口地址">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div id="setting-model-mgr">
                                    <div class="setting-model-list" id="settingModelList"></div>
                                    <div class="setting-row">
                                        <label></label>
                                        <button class="setting-tag-add-btn" onclick="openModelProfileModal(null)">＋ 新增模型</button>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section">
                            <div class="setting-section-title">AI 内联建议 <span class="setting-help setting-help-md" data-tippy-content="${escapeHtml(inlineHelpText)}">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div class="setting-row">
                                    <label>启用内联建议</label>
                                    <button type="button" class="${switchClass(inlineSettings.enabled)}" id="${inputId('inlineEnabled')}" role="switch" aria-checked="${inlineSettings.enabled}"></button>
                                    <span class="setting-switch-state">${inlineSettings.enabled ? '已开启' : '已关闭'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>自动触发</label>
                                    <button type="button" class="${switchClass(inlineSettings.autoTrigger)}" id="${inputId('inlineAutoTrigger')}" role="switch" aria-checked="${inlineSettings.autoTrigger}"></button>
                                    <span class="setting-switch-state">${inlineSettings.autoTrigger ? '停止输入后自动建议' : '仅手动触发（' + escapeHtml(inlineHints.manual) + '）'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>临时暂停</label>
                                    <button type="button" class="${switchClass(inlinePaused)}" id="${inputId('inlinePaused')}" role="switch" aria-checked="${inlinePaused}"></button>
                                    <span class="setting-switch-state">${inlinePaused ? '本次会话暂停建议' : '正常建议'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>触发延迟</label>
                                    <select class="setting-text" id="${inputId('inlineDebounce')}">
                                        <option value="200">200ms</option>
                                        <option value="300">300ms（推荐）</option>
                                        <option value="500">500ms</option>
                                        <option value="800">800ms</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>建议长度</label>
                                    <select class="setting-text" id="${inputId('inlineLength')}">
                                        <option value="short">短</option>
                                        <option value="medium">中</option>
                                        <option value="long">长</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>写作语言</label>
                                    <select class="setting-text" id="${inputId('inlineLanguage')}">
                                        <option value="auto">自动（跟随文档）</option>
                                        <option value="zh">中文</option>
                                        <option value="en">英文</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>写作风格</label>
                                    <select class="setting-text" id="${inputId('inlineStyle')}">
                                        <option value="follow_document">保持文档原风格</option>
                                        <option value="concise">简洁</option>
                                        <option value="formal">正式</option>
                                        <option value="natural">自然</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>使用模型</label>
                                    <span style="flex:1;color:var(--color-text-secondary);font-size:12px;">跟随「模型接入」中的默认文本模型</span>
                                </div>
                                <div class="setting-row">
                                    <label>交互统计</label>
                                    <span id="${inputId('inlineStats')}" style="flex:1;color:var(--color-text-secondary);font-size:12px;">统计加载中...</span>
                                </div>
                                <div class="setting-sub-title">节点补全（思维导图 / 大纲）</div>
                                <div class="setting-row">
                                    <label>启用节点补全</label>
                                    <button type="button" class="${switchClass(treeSettings.enabled)}" id="${inputId('treeEnabled')}" role="switch" aria-checked="${treeSettings.enabled}"></button>
                                    <span class="setting-switch-state">${treeSettings.enabled ? '已开启' : '已关闭'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>自动触发（子节点）</label>
                                    <button type="button" class="${switchClass(treeSettings.autoChild)}" id="${inputId('treeAutoChild')}" role="switch" aria-checked="${treeSettings.autoChild}"></button>
                                    <span class="setting-switch-state">${treeSettings.autoChild ? '选中节点停顿后自动建议' : '仅手动触发（' + escapeHtml(inlineHints.manual) + '）'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>临时暂停</label>
                                    <button type="button" class="${switchClass(treePaused)}" id="${inputId('treePaused')}" role="switch" aria-checked="${treePaused}"></button>
                                    <span class="setting-switch-state">${treePaused ? '本次会话暂停节点补全' : '正常建议'}</span>
                                </div>
                                <div class="setting-row">
                                    <label>触发延迟</label>
                                    <select class="setting-text" id="${inputId('treeDebounce')}">
                                        <option value="200">200ms</option>
                                        <option value="300">300ms</option>
                                        <option value="400">400ms（推荐）</option>
                                        <option value="600">600ms</option>
                                        <option value="800">800ms</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>候选数量</label>
                                    <select class="setting-text" id="${inputId('treeCandidateCount')}">
                                        <option value="1">1 个</option>
                                        <option value="2">2 个（推荐）</option>
                                        <option value="3">3 个</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>节点标题长度</label>
                                    <select class="setting-text" id="${inputId('treeLength')}">
                                        <option value="short">短（20 字）</option>
                                        <option value="medium">中（30 字）</option>
                                        <option value="long">长（50 字）</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>写作语言</label>
                                    <select class="setting-text" id="${inputId('treeLanguage')}">
                                        <option value="auto">自动（跟随树）</option>
                                        <option value="zh">中文</option>
                                        <option value="en">英文</option>
                                    </select>
                                </div>
                                <div class="setting-row">
                                    <label>写作风格</label>
                                    <select class="setting-text" id="${inputId('treeStyle')}">
                                        <option value="follow_document">跟随树</option>
                                        <option value="concise">简洁</option>
                                        <option value="formal">正式</option>
                                        <option value="natural">自然</option>
                                    </select>
                                </div>
                            </div>
                        </div>
                        <!-- 没有 Embedding 配置区块 — 使用本地模型 bge-small-zh-v1.5 自动处理 -->
                        <div class="setting-section">
                            <div class="setting-section-title">文件树过滤 <span class="setting-help" data-tippy-content="配置系统中需要隐藏的目录和文件黑名单，将不会显示在系统中，.gitignore 语法格式">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div class="setting-row" style="align-items:flex-start;">
                                    <label>目录黑名单</label>
                                    <div style="flex:1;">
                                        <div class="setting-tag-list" id="${inputId('dirBlacklist')}"></div>
                                        <div class="setting-tag-add-row">
                                            <input class="setting-text" id="${inputId('dirBlacklistInput')}" placeholder="输入目录前缀" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                                <div class="setting-row" style="align-items:flex-start;">
                                    <label>文件黑名单</label>
                                    <div style="flex:1;">
                                        <div class="setting-tag-list" id="${inputId('fileBlacklist')}"></div>
                                        <div class="setting-tag-add-row">
                                            <input class="setting-text" id="${inputId('fileBlacklistInput')}" placeholder="输入文件前缀" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section">
                            <div class="setting-section-title">其他过滤 <span class="setting-help" data-tippy-content="1.随机打开文件时，不会打开排除的目录的文件；2.HTML 渲染目录配置路径内的 HTML 文件正常渲染，其他目录默认打开代码，.gitignore 语法格式">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div class="setting-row" style="align-items:flex-start;">
                                    <label>随机打开排除</label>
                                    <div style="flex:1;">
                                        <div class="setting-tag-list" id="${inputId('randomDirBlacklist')}"></div>
                                        <div class="setting-tag-add-row">
                                            <input class="setting-text" id="${inputId('randomDirBlacklistInput')}" placeholder="输入目录路径" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                                <div class="setting-row" style="align-items:flex-start;">
                                    <label>HTML 渲染目录</label>
                                    <div style="flex:1;">
                                        <div class="setting-tag-list" id="${inputId('htmlShowBlacklist')}"></div>
                                        <div class="setting-tag-add-row">
                                            <input class="setting-text" id="${inputId('htmlShowBlacklistInput')}" placeholder="输入目录前缀" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section">
                            <div class="setting-section-title">服务配置</div>
                            <div class="setting-section-body">
                                <div class="setting-row">
                                    <label>GraphQL 地址</label>
                                    <input class="setting-text" id="${inputId('graphql')}" value="${escapeHtml(GRAPHQL_ENDPOINT || '')}" autocomplete="off">
                                </div>
                                <div class="setting-row" ${nginxDisplay ? '' : 'style="display: none;"'}>
                                    <label>Nginx 路径</label>
                                    <input class="setting-text" id="${inputId('nginx')}" value="${escapeHtml(NGINX_CONF_PATH || '')}" autocomplete="off">
                                </div>
                            </div>
                        </div>
                    </div>
                     <div class="setting-modal-footer">
                         <button class="confirm-modal-btn confirm-modal-btn-cancel" id="${inputId('cancel')}">取消</button>
                         <button class="confirm-modal-btn confirm-modal-btn-confirm" id="${inputId('save')}">确认</button>
                     </div>
                </div>
            `;
            document.body.appendChild(overlay);
            // 渲染模型接入列表（v2：多模型配置）
            renderSettingModelList();
            // AI 内联建议设置回填 + 交互统计（P1 基础统计）
            (function initInlineSuggestForm() {
                if (typeof MdInlineSuggest === 'undefined') return;
                // 开关类：回填按钮状态并绑定点击切换（文案随状态更新）
                const bindSwitch = (id, onLabel, offLabel) => {
                    const el = document.getElementById(inputId(id));
                    if (!el) return;
                    const stateEl = el.parentNode && el.parentNode.querySelector('.setting-switch-state');
                    if (stateEl) stateEl.textContent = el.classList.contains('on') ? onLabel : offLabel;
                    el.addEventListener('click', () => {
                        const on = !el.classList.contains('on');
                        el.classList.toggle('on', on);
                        el.setAttribute('aria-checked', String(on));
                        if (stateEl) stateEl.textContent = on ? onLabel : offLabel;
                    });
                };
                const s = MdInlineSuggest.getSettings();
                bindSwitch('inlineEnabled', '已开启', '已关闭');
                bindSwitch('inlineAutoTrigger', '停止输入后自动建议', '仅手动触发（' + inlineHints.manual + '）');
                bindSwitch('inlinePaused', '本次会话暂停建议', '正常建议');
                // 选择类：回填当前值
                const setv = (id, v) => { const el = document.getElementById(inputId(id)); if (el) el.value = v; };
                setv('inlineDebounce', String(s.debounceMs));
                setv('inlineLength', s.length);
                setv('inlineLanguage', s.language);
                setv('inlineStyle', s.style);
                const statsEl = document.getElementById(inputId('inlineStats'));
                if (statsEl) {
                    MdInlineSuggest.getStats().then(st => {
                        const l = (st && st.local) || {};
                        const b = st && st.backend ? st.backend : null;
                        const fmt = (x) => (x === undefined || x === null) ? '-' : x;
                        statsEl.textContent = '展示 ' + fmt(l.shown) + ' · 全量接受 ' + fmt(l.acceptedFull) +
                            ' · 部分接受 ' + fmt(l.acceptedPartial) + ' · 忽略 ' + fmt(l.rejected) +
                            ' · 过期 ' + fmt(l.expired) +
                            (b ? ' · P50 ' + fmt(b.p50LatencyMs) + 'ms / P90 ' + fmt(b.p90LatencyMs) + 'ms' : '');
                    }).catch(() => { statsEl.textContent = '统计不可用'; });
                }
            })();
            // AI 节点补全（思维导图 / 大纲）设置回填
            (function initTreeCompletionForm() {
                if (typeof MdTreeCompletion === 'undefined') return;
                const bindSwitch = (id, onLabel, offLabel) => {
                    const el = document.getElementById(inputId(id));
                    if (!el) return;
                    const stateEl = el.parentNode && el.parentNode.querySelector('.setting-switch-state');
                    if (stateEl) stateEl.textContent = el.classList.contains('on') ? onLabel : offLabel;
                    el.addEventListener('click', () => {
                        const on = !el.classList.contains('on');
                        el.classList.toggle('on', on);
                        el.setAttribute('aria-checked', String(on));
                        if (stateEl) stateEl.textContent = on ? onLabel : offLabel;
                    });
                };
                const ts = MdTreeCompletion.getSettings();
                bindSwitch('treeEnabled', '已开启', '已关闭');
                bindSwitch('treeAutoChild', '选中节点停顿后自动建议', '仅手动触发（' + inlineHints.manual + '）');
                bindSwitch('treePaused', '本次会话暂停节点补全', '正常建议');
                const setv = (id, v) => { const el = document.getElementById(inputId(id)); if (el) el.value = v; };
                setv('treeDebounce', String(ts.debounceMs));
                setv('treeCandidateCount', String(ts.candidateCount));
                setv('treeLength', ts.length);
                setv('treeLanguage', ts.language);
                setv('treeStyle', ts.style);
            })();
            const tippyInstances = tippy(overlay.querySelectorAll('.setting-help:not(.setting-help-md)'), {
                theme: 'custom',
                content: (ref) => ref.getAttribute('data-tippy-content'),
            });
            // 多行帮助（AI 内联建议快捷键说明）：独立主题以启用 white-space: pre-line 分段换行
            const mdHelpEls = overlay.querySelectorAll('.setting-help-md');
            const mdHelpTippy = mdHelpEls.length ? tippy(mdHelpEls, {
                theme: 'custom mdgo-inline-help',
                content: (ref) => ref.getAttribute('data-tippy-content'),
                placement: 'left',
                maxWidth: 380,
                appendTo: () => document.body,
            }) : [];
            // 标签列表
            const dirBlacklistItems = [...DIR_BLACKLIST];
            const fileBlacklistItems = [...FILE_BLACKLIST];
            const randomDirItems = [...RANDOM_DIR_BLACKLIST];
            const htmlShowItems = [...HTML_CODE_SHOW_BLACKLIST];
            createTagList(document.getElementById(inputId('dirBlacklist')), dirBlacklistItems);
            createTagList(document.getElementById(inputId('fileBlacklist')), fileBlacklistItems);
            createTagList(document.getElementById(inputId('randomDirBlacklist')), randomDirItems);
            createTagList(document.getElementById(inputId('htmlShowBlacklist')), htmlShowItems);
            // 标签添加逻辑
            function setupTagAdd(inputIdName, listIdName, items, addTrailingSlash = false) {
                const input = document.getElementById(inputIdName);
                const addBtn = input.nextElementSibling;
                function addItem() {
                    let val = input.value.trim();
                    if (!val) { showNotification('请输入内容', 'warning'); return; }
                    // 统一格式：去除首尾斜杠，防止空片段
                    val = val.replace(/^\/+|\/+$/g, '');
                    if (!val) { showNotification('请输入有效内容', 'warning'); return; }
                    // 目录型规则自动补尾部斜杠
                    if (addTrailingSlash) val += SLASH;
                    const exists = items.some(item => item.toLowerCase() === val.toLowerCase());
                    if (exists) { showNotification('该项已存在', 'warning'); return; }
                    items.push(val);
                    createTagList(document.getElementById(listIdName), items);
                    input.value = '';
                    input.focus();
                }
                addBtn.addEventListener('click', addItem);
                input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); addItem(); } });
            }

            setupTagAdd(inputId('dirBlacklistInput'), inputId('dirBlacklist'), dirBlacklistItems, true);
            setupTagAdd(inputId('fileBlacklistInput'), inputId('fileBlacklist'), fileBlacklistItems);
            setupTagAdd(inputId('randomDirBlacklistInput'), inputId('randomDirBlacklist'), randomDirItems, true);
            setupTagAdd(inputId('htmlShowBlacklistInput'), inputId('htmlShowBlacklist'), htmlShowItems, true);
            const dirIpt = document.getElementById(inputId('currentRootPath'))
            if (dirIpt) dirIpt.focus();

            // ---------- 关闭 ----------
            async function closeModal(isSaveAfter = false) {
                if (isInit) {
                    if (!isSaveAfter) {
                        await clearOldData();
                        setCurrentRootPath('');
                        closeModal(true);
                        openDir();
                        return;
                    }
                }
                document.removeEventListener('keydown', onKeydown);
                // 销毁 tippy 实例，防止 DOM 引用泄露
                if (tippyInstances && tippyInstances.destroy) {
                    tippyInstances.destroy();
                } else if (tippyInstances && Array.isArray(tippyInstances)) {
                    tippyInstances.forEach(t => t.destroy());
                }
                if (mdHelpTippy && mdHelpTippy.destroy) {
                    mdHelpTippy.destroy();
                } else if (Array.isArray(mdHelpTippy)) {
                    mdHelpTippy.forEach(t => t.destroy());
                }
                overlay.remove();
            }
            overlay.querySelector('.setting-modal-close').addEventListener('click', () => closeModal(false));
            document.getElementById(inputId('cancel')).addEventListener('click', () => closeModal(false));
            overlay.addEventListener('click', async (e) => { if (e.target === overlay) await closeModal(false); });

            document.getElementById(inputId('save')).addEventListener('click', async () => {
                try {
                    const graphqlVal = document.getElementById(inputId('graphql')).value.trim();
                    // URL 格式校验
                    const urlPattern = /^https?:\/\/.+/i;
                    if (graphqlVal && !urlPattern.test(graphqlVal)) {
                        showNotification('✗ GraphQL 地址格式不正确，需以 http:// 或 https:// 开头', 'warning');
                        return;
                    }
                    if (isInit) {
                        const dirDom = document.getElementById(inputId('currentRootPath'))
                        let trimmedPath = dirDom.value.trim();
                        if (!trimmedPath) {
                            showNotification('请输入所选目录路径!', 'warning');
                            return;
                        }
                        //去除路径末尾的斜杠，兼容 windows 和 linux 系统
                        setCurrentRootPath(trimmedPath);
                        // 先停止旧目录的文件监听
                        try { await window.__TAURI__.core.invoke('kb_stop_watcher'); } catch (e) { }
                        //验证路径是否合法
                        if (!await checkDirPath()) {
                            return;
                        }
                        showGlobalLoading('正在扫描目录文件...');
                        await clearOldData();
                        safeLocalStorageSet("ROOT_DIR", currentRootPath);
                        safeLocalStorageSet(PERMISSION_TIME_KEY, Date.now().toString());
                        await idbPut(DIRECTORY_STORE_NAME, 'handles', 'default', getRootHandle());
                        await initAll();
                        // 目录变更后自动启动 watcher（静默运行），索引开关默认关闭
                        setTimeout(startWatcherIfNeeded, 500);
                        safeLocalStorageSet('KB_WATCHER_ENABLED', 'false');
                        setTimeout(() => {
                            window.__TAURI__.core.invoke('kb_set_indexing_enabled', { enabled: false }).catch(() => { });
                        }, 800);
                    }
                    GRAPHQL_ENDPOINT = graphqlVal;
                    NGINX_CONF_PATH = document.getElementById(inputId('nginx')).value.trim();
                    // 模型接入：由模型管理区（+新增模型模态）实时保存，此处将活跃模型同步到全局镜像与后端
                    applyActiveProfileToGlobals();
                    syncLlmConfigToBackend();
                    // AI 内联建议设置（V1.1：延迟/长度/语言/风格/开关；开关读取 vpn-switch 的 on 状态）
                    if (typeof MdInlineSuggest !== 'undefined') {
                        const inlineSwitchOn = (id) => {
                            const el = document.getElementById(inputId(id));
                            return !!(el && el.classList && el.classList.contains('on'));
                        };
                        MdInlineSuggest.configure({
                            enabled: inlineSwitchOn('inlineEnabled'),
                            autoTrigger: inlineSwitchOn('inlineAutoTrigger'),
                            debounceMs: parseInt(document.getElementById(inputId('inlineDebounce')).value, 10) || 300,
                            length: document.getElementById(inputId('inlineLength')).value,
                            language: document.getElementById(inputId('inlineLanguage')).value,
                            style: document.getElementById(inputId('inlineStyle')).value,
                        });
                        MdInlineSuggest.pauseCurrentDoc(inlineSwitchOn('inlinePaused'));
                    }
                    // AI 节点补全（思维导图 / 大纲）设置
                    if (typeof MdTreeCompletion !== 'undefined') {
                        const treeSwitchOn = (id) => {
                            const el = document.getElementById(inputId(id));
                            return !!(el && el.classList && el.classList.contains('on'));
                        };
                        MdTreeCompletion.configure({
                            enabled: treeSwitchOn('treeEnabled'),
                            autoChild: treeSwitchOn('treeAutoChild'),
                            debounceMs: parseInt(document.getElementById(inputId('treeDebounce')).value, 10) || 400,
                            candidateCount: parseInt(document.getElementById(inputId('treeCandidateCount')).value, 10) || 2,
                            length: document.getElementById(inputId('treeLength')).value,
                            language: document.getElementById(inputId('treeLanguage')).value,
                            style: document.getElementById(inputId('treeStyle')).value,
                        });
                        MdTreeCompletion.pauseCurrentDoc(treeSwitchOn('treePaused'));
                    }
                    DIR_BLACKLIST = dirBlacklistItems;
                    FILE_BLACKLIST = fileBlacklistItems;
                    RANDOM_DIR_BLACKLIST = randomDirItems;
                    HTML_CODE_SHOW_BLACKLIST = htmlShowItems;
                    // 持久化设置到 .mdgo/setting.json
                    const settingsJson = JSON.stringify({
                        graphqlEndpoint: GRAPHQL_ENDPOINT,
                        nginxConfPath: NGINX_CONF_PATH,
                        localLlmEndpoint: LOCAL_LLM_ENDPOINT,
                        localLlmToken: LOCAL_LLM_TOKEN,
                        localLlmModel: LOCAL_LLM_MODEL,
                        localLlmReasoningEffort: LOCAL_LLM_REASONING_EFFORT,
                        localLlmContextLength: LOCAL_LLM_CONTEXT_LENGTH,
                        localLlmMaxTokens: LOCAL_LLM_MAX_TOKENS,
                        dirBlacklist: DIR_BLACKLIST,
                        fileBlacklist: FILE_BLACKLIST,
                        randomDirBlacklist: RANDOM_DIR_BLACKLIST,
                        htmlCodeShowBlacklist: HTML_CODE_SHOW_BLACKLIST,
                        inlineSuggest: (typeof MdInlineSuggest !== 'undefined' ? MdInlineSuggest.getSettings() : null),
                        treeCompletion: (typeof MdTreeCompletion !== 'undefined' ? MdTreeCompletion.getSettings() : null)
                    }, null, 4);
                    await saveAppSettings(settingsJson);
                    compileAllRules();
                    await closeModal(true);
                    const data = await scanDashboardData(true);
                    if (isInit) {
                        await Promise.all([renderDirectory(getRootHandle(), data), toggleDashboardView(true, data)]);
                    }
                } catch (e) {
                    showNotification('✗ 保存设置参数失败', 'error');
                    console.error('保存设置参数失败:', e);
                    await clearOldData();
                    setCurrentRootPath('');
                    setRootHandle(null);
                    showNotification('✗ 保存设置参数失败，请重新选择目录！', 'error');
                    openDir();
                } finally {
                    if (isInit) hideGlobalLoading(true);
                }
            });
            // Escape 键关闭
            function onKeydown(e) {
                if (e.key === 'Escape') { closeModal(false); }
            }
            document.addEventListener('keydown', onKeydown);
        }

        async function saveAppSettings(settingsJson) {
            try {
                await window.__TAURI__.core.invoke('kb_save_setting', {
                    dirPath: currentRootPath,
                    settings: JSON.parse(settingsJson),
                });
                return;
            } catch (e) {
                console.warn('Tauri 保存设置到后端失败，回退本地文件:', e);
            }
        }

        async function loadAppSettings() {
            try {
                const setting = await window.__TAURI__.core.invoke('kb_load_setting', { dirPath: currentRootPath });
                if (setting && typeof setting === 'object') return setting;
            } catch (e) {
                console.warn('Tauri 加载设置失败，回退本地文件:', e);
            }
        }

        async function loadSetting() {
            try {
                const setting = await loadAppSettings();
                GRAPHQL_ENDPOINT = (typeof setting.graphqlEndpoint === 'string')
                    ? setting.graphqlEndpoint.trim()
                    : GRAPHQL_ENDPOINT;
                NGINX_CONF_PATH = (typeof setting.nginxConfPath === 'string')
                    ? setting.nginxConfPath
                    : NGINX_CONF_PATH;
                LOCAL_LLM_ENDPOINT = normalizeLlmEndpoint(setting.localLlmEndpoint);
                LOCAL_LLM_TOKEN = (typeof setting.localLlmToken === 'string')
                    ? setting.localLlmToken
                    : LOCAL_LLM_TOKEN;
                LOCAL_LLM_MODEL = (typeof setting.localLlmModel === 'string')
                    ? setting.localLlmModel
                    : LOCAL_LLM_MODEL;
                LOCAL_LLM_REASONING_EFFORT = setting.localLlmReasoningEffort || '';
                LOCAL_LLM_CONTEXT_LENGTH = (typeof setting.localLlmContextLength === 'number')
                    ? setting.localLlmContextLength
                    : LOCAL_LLM_CONTEXT_LENGTH;
                LOCAL_LLM_MAX_TOKENS = setting.localLlmMaxTokens || AGENT_LIMITS.maxTokens;
                // 黑名单：缺失/非数组时保留内置默认（防 openSetting 展开 undefined 崩溃）
                DIR_BLACKLIST = Array.isArray(setting.dirBlacklist) ? setting.dirBlacklist : DIR_BLACKLIST;
                FILE_BLACKLIST = Array.isArray(setting.fileBlacklist) ? setting.fileBlacklist : FILE_BLACKLIST;
                RANDOM_DIR_BLACKLIST = Array.isArray(setting.randomDirBlacklist) ? setting.randomDirBlacklist : RANDOM_DIR_BLACKLIST;
                HTML_CODE_SHOW_BLACKLIST = Array.isArray(setting.htmlCodeShowBlacklist) ? setting.htmlCodeShowBlacklist : HTML_CODE_SHOW_BLACKLIST;
                compileAllRules();
                // 初始化模型配置（含旧单配置迁移），再同步后端
                initModelProfiles();
                // 加载配置后同步 LLM 配置到后端
                syncLlmConfigToBackend();
                // AI 内联建议设置（V1.1：持久化于 setting.json 的 inlineSuggest 字段）
                if (setting.inlineSuggest && typeof MdInlineSuggest !== 'undefined') {
                    MdInlineSuggest.configure(setting.inlineSuggest);
                }
                // AI 节点补全设置（V1.0：并入 inlineSuggest 同级字段 treeCompletion）
                if (setting.treeCompletion && typeof MdTreeCompletion !== 'undefined') {
                    MdTreeCompletion.configure(setting.treeCompletion);
                }
                return setting;
            } catch (e) {
                console.error('加载设置文件失败:', e);
                // 文件不存在时，用系统常量创建默认 setting.json 并持久化
                const defaults = getDefaultSetting();
                try {
                    const dirHandle = await getDataDir();
                    await writeFileByDirHandle(dirHandle, SETTING_FILE, JSON.stringify(defaults, null, 2));
                    console.log('已创建默认设置文件:', SETTING_FILE);
                } catch (writeErr) {
                    console.error('创建默认设置文件失败:', writeErr);
                }
                return defaults;
            }
        }

        function getDefaultSetting() {
            return {
                graphqlEndpoint: GRAPHQL_ENDPOINT,
                nginxConfPath: NGINX_CONF_PATH,
                localLlmEndpoint: LOCAL_LLM_ENDPOINT,
                localLlmToken: LOCAL_LLM_TOKEN,
                localLlmModel: LOCAL_LLM_MODEL,
                localLlmReasoningEffort: LOCAL_LLM_REASONING_EFFORT,
                localLlmContextLength: LOCAL_LLM_CONTEXT_LENGTH,
                localLlmMaxTokens: LOCAL_LLM_MAX_TOKENS,
                dirBlacklist: DIR_BLACKLIST,
                fileBlacklist: FILE_BLACKLIST,
                randomDirBlacklist: RANDOM_DIR_BLACKLIST,
                htmlCodeShowBlacklist: HTML_CODE_SHOW_BLACKLIST,
                inlineSuggest: (typeof MdInlineSuggest !== 'undefined' ? MdInlineSuggest.getSettings() : {
                    enabled: true, autoTrigger: true, debounceMs: 300,
                    length: 'medium', language: 'auto', style: 'follow_document'
                }),
                treeCompletion: (typeof MdTreeCompletion !== 'undefined' ? MdTreeCompletion.getSettings() : {
                    enabled: true, autoChild: true, debounceMs: 400,
                    candidateCount: 2, length: 'medium', language: 'auto', style: 'follow_document'
                })
            };
        }

        function renderSettingModelList() {
            const listEl = document.getElementById('settingModelList');
            if (!listEl) return;
            if (!MODEL_PROFILES.length) {
                listEl.innerHTML = '<div class="setting-empty-hint" style="color:var(--t3);font-size:12px;padding:4px 0 8px;">尚未配置模型，点击下方「＋ 新增模型」添加</div>';
                return;
            }
            const activeId = llmGetActiveProfile()?.id;
            listEl.innerHTML = MODEL_PROFILES.map(p => {
                const vendor = llmGetVendorById(p.vendorId);
                const isActive = p.id === activeId;
                const protocolLabel = p.protocol === 'anthropic' ? 'Anthropic' : 'OpenAI 兼容';
                return `<div class="setting-model-item ${isActive ? 'active' : ''}" style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:6px 8px;border:1px solid var(--color-border,#333);border-radius:6px;margin-bottom:6px;${isActive ? 'border-color:var(--color-primary);' : ''}">
                    <div style="flex:1;min-width:0;">
                        <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
                            <span style="font-weight:600;font-size:13px;">${escapeHtml(p.model)}</span>
                            <span style="font-size:11px;color:var(--t2,#aaa);">${escapeHtml(vendor ? vendor.name : '自定义')}</span>
                            <span style="font-size:10px;padding:0 6px;border-radius:8px;background:${p.protocol === 'anthropic' ? 'rgba(217,119,6,.18)' : 'rgba(22,91,250,.15)'};color:${p.protocol === 'anthropic' ? '#d97706' : '#7ba4ff'};">${protocolLabel}</span>
                            ${isActive ? '<span style="font-size:10px;padding:0 6px;border-radius:8px;background:rgba(26,127,55,.18);color:#3fb950;">当前</span>' : ''}
                        </div>
                        <div style="font-size:11px;color:var(--t3,#888);margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${escapeHtml(p.model)} · ${escapeHtml(p.baseURL || '')}</div>
                    </div>
                    <div style="flex:none;display:flex;gap:4px;flex-shrink:0;">
                        ${isActive ? '' : `<button class="setting-tag-add-btn" onclick="llmSetActiveFromEl(this);" data-id="${escapeHtml(p.id)}" title="设为当前">设为当前</button>`}
                        <button class="setting-tag-add-btn" onclick="openModelProfileModal(this);" data-id="${escapeHtml(p.id)}">编辑</button>
                        <button class="setting-tag-add-btn" style="background-color:var(--color-danger,#cf222e);border:none;" onclick="llmDeleteProfileConfirm(this);" data-id="${escapeHtml(p.id)}">删除</button>
                    </div>
                </div>`;
            }).join('');
        }

    // 兼容层：原 main 全局入口
    window.openSetting = openSetting;
    window.saveAppSettings = saveAppSettings;
    window.loadAppSettings = loadAppSettings;
    window.loadSetting = loadSetting;
    window.getDefaultSetting = getDefaultSetting;
    window.renderSettingModelList = renderSettingModelList;

    window.MdSettingsView = { open: openSetting };
})();
