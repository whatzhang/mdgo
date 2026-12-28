/**
 * settings-view.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdSettingsView 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

    // 设置面板通用：字段 id 前缀与开关样式（模板与模块级 helper 共用，必须放模块作用域）
    const settingSwitchClass = (on) => 'vpn-switch vpn-switch-sm' + (on ? ' on' : '');
    const settingInputId = (id) => 'setting-' + id;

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
            // 节点补全（思维导图 / 大纲）：并入本区块作为子分区
            const treeSettings = (typeof MdTreeCompletion !== 'undefined')
                ? MdTreeCompletion.getSettings()
                : { enabled: true, autoChild: true, debounceMs: 400, candidateCount: 2, length: 'medium', language: 'auto', style: 'follow_document' };
            const switchClass = settingSwitchClass;
            const overlay = document.createElement('div');
            overlay.className = 'setting-modal-overlay';
            overlay.classList.add('settings-modal-overlay');
            const inputId = settingInputId;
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
                            <div class="setting-section-title">模型接入层 <span class="setting-help" data-tippy-content="一个接入层 = 一个端点 + 一组可用模型（每个模型各自带上下文长度与输出上限）。Agent 页的模型选择项只列出当前接入层的模型">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div id="setting-model-mgr">
                                    <div class="setting-model-list" id="settingModelList"></div>
                                    <div class="setting-row">
                                        <label></label>
                                        <button class="setting-tag-add-btn" onclick="openModelProfileModal(null)">＋ 新增接入层</button>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section" id="setting-inline-suggest-section">
                            <div class="setting-section-title">AI 内联建议 <span class="setting-help setting-help-md" data-tippy-content="${escapeHtml(inlineHelpText)}">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div class="setting-sub-title" style="border: none;margin-top: 0;padding-top: 0;">Markdown 补全</div>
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
                                <div class="setting-sub-title" style="color:var(--color-text-secondary);font-size: 0.75rem;font-weight: 400;">交互统计数据（接受率、KPI、近 7 天趋势）可在「知识库大屏」查看</div>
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
                            <div class="setting-section-title">其他过滤 <span class="setting-help" data-tippy-content="1.随机打开文件时，不会打开排除的目录的文件；2.HTML 渲染目录配置路径内的 HTML 文件正常渲染，其他目录默认打开代码，.gitignore 语法格式；3.文档索引排除：全量/增量索引及后台文件监听都会跳过排除的目录（.gitignore 语法，如 ABC/ 排除，!ABC/ 为反向豁免）">ⓘ</span></div>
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
                                            <input class="setting-text" id="${inputId('htmlShowBlacklistInput')}" placeholder="输入目录路径" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                                <div class="setting-row" style="align-items:flex-start;">
                                    <label>文档索引排除</label>
                                    <div style="flex:1;">
                                        <div class="setting-tag-list" id="${inputId('docIndexExclude')}"></div>
                                        <div class="setting-tag-add-row">
                                            <input class="setting-text" id="${inputId('docIndexExcludeInput')}" placeholder="输入目录路径" autocomplete="off">
                                            <button class="setting-tag-add-btn">添加</button>
                                        </div>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section" ${nginxDisplay ? '' : 'style="display: none;"'}>
                            <div class="setting-section-title">服务配置</div>
                            <div class="setting-section-body">
                                <div class="setting-row" ${nginxDisplay ? '' : 'style="display: none;"'}>
                                    <label>Nginx 路径</label>
                                    <input class="setting-text" id="${inputId('nginx')}" value="${escapeHtml(NGINX_CONF_PATH || '')}" autocomplete="off">
                                </div>
                            </div>
                        </div>
                        <div class="setting-section" id="setting-rag-section">
                            <div class="setting-section-title">检索参数 <span class="setting-help" data-tippy-content="检索链路分四段（召回 → 融合 → 精排 → 聚合），三个阈值各管一段，分数域不同、不能互相比较：\n① 向量最低分（默认 0.35，余弦域）：召回阶段过滤只命中向量、无 BM25/符号佐证的噪声，越大越严。\n② 最低分数（默认 0.3，RRF 归一化域）：聚合阶段最后一道过滤；RRF 已按本批最高分归一到 0~1，衡量离本批最佳结果多近，不是语义相似度。\n③ 精排最低分（默认 0，sigmoid 域）：仅启用精排时生效，作用在 Cross-Encoder 的 sigmoid(logit) 上；0 表示不按精排分丢弃。\n调参顺序：查不到 → 先降「最低分数」；结果太杂 → 升「向量最低分」；开精排后召回变差 → 先把「精排最低分」调回 0。">ⓘ</span><button type="button" class="rag-reset-btn" id="${inputId('ragReset')}" title="恢复本区所有参数为默认值">恢复默认</button></div>
                            <div class="setting-section-body">
                                <div id="setting-rag-grid">
                                    <div class="setting-row">
                                        <label>Top-K</label>
                                        <input class="setting-number" id="${inputId('ragTopK')}" type="number" min="1" max="50" step="1" value="10">
                                        <span class="setting-help" data-tippy-content="每次检索返回的结果数（默认 10）">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>最低分数</label>
                                        <input class="setting-number" id="${inputId('ragMinScore')}" type="number" min="0" max="1" step="0.05" value="0.3">
                                        <span class="setting-help" data-tippy-content="融合分（RRF 归一化域）的聚合下限（默认 0.3）；查不到结果时优先调低它">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>分块大小</label>
                                        <input class="setting-number" id="${inputId('ragChunkSize')}" type="number" min="64" max="4000" step="50" value="448">
                                        <span class="setting-help" data-tippy-content="索引块目标 token 数（默认 448）；修改后旧索引需要重建">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>分块重叠</label>
                                        <input class="setting-number" id="${inputId('ragChunkOverlap')}" type="number" min="0" max="500" step="10" value="56">
                                        <span class="setting-help" data-tippy-content="相邻块重叠 token（默认 56），须小于分块大小的一半">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>语义融合权重</label>
                                        <input class="setting-number" id="${inputId('ragFusionAlpha')}" type="number" min="0" max="1" step="0.05" value="0.6">
                                        <span class="setting-help" data-tippy-content="向量/BM25 融合权重 α（默认 0.6）：越高越偏语义">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>最大文档数</label>
                                        <input class="setting-number" id="${inputId('ragMaxDocs')}" type="number" min="1" max="10" step="1" value="4">
                                        <span class="setting-help" data-tippy-content="送入上下文的文档数上限（默认 4）">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>单文档块数</label>
                                        <input class="setting-number" id="${inputId('ragMaxChunks')}" type="number" min="1" max="10" step="1" value="3">
                                        <span class="setting-help" data-tippy-content="每篇文档最多保留的片段数（默认 3）">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>候选池大小</label>
                                        <input class="setting-number" id="${inputId('ragCandidateK')}" type="number" min="10" max="500" step="10" value="100">
                                        <span class="setting-help" data-tippy-content="每路召回的候选上限（默认 100）">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>RRF 常数 K</label>
                                        <input class="setting-number" id="${inputId('ragRrfK')}" type="number" min="1" max="200" step="1" value="60">
                                        <span class="setting-help" data-tippy-content="RRF 平滑常数（默认 60）：越小越强调头部排名">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>向量最低分</label>
                                        <input class="setting-number" id="${inputId('ragVecMinScore')}" type="number" min="0" max="1" step="0.05" value="0.35">
                                        <span class="setting-help" data-tippy-content="余弦域噪声阈值（默认 0.35）：只命中向量且无 BM25/符号佐证的候选低于此值被丢弃">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>精排最低分</label>
                                        <input class="setting-number" id="${inputId('ragRerankMinScore')}" type="number" min="0" max="1" step="0.05" value="0">
                                        <span class="setting-help" data-tippy-content="sigmoid 域阈值（默认 0 = 不丢弃）；仅在启用精排时生效">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>精排候选数</label>
                                        <input class="setting-number" id="${inputId('ragRerankCap')}" type="number" min="1" max="100" step="5" value="10">
                                        <span class="setting-help" data-tippy-content="送进 Cross-Encoder 的候选条数（默认 10），每条约 20-40ms">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>精排融合权重</label>
                                        <input class="setting-number" id="${inputId('ragRerankBlend')}" type="number" min="0" max="1" step="0.05" value="0.5">
                                        <span class="setting-help" data-tippy-content="精排分与 RRF 分的融合 α（默认 0.5）：0 = 纯 RRF，1 = 纯精排">ⓘ</span>
                                    </div>
                                    <div class="setting-row">
                                        <label>关键词命中比例</label>
                                        <input class="setting-number" id="${inputId('ragBm25Msm')}" type="number" min="0" max="1" step="0.05" value="0.6">
                                        <span class="setting-help" data-tippy-content="BM25 minimum_should_match（默认 0.6）：查询词至少命中多大比例才算候选">ⓘ</span>
                                    </div>
                                    <div class="setting-row rag-switch-row">
                                        <label>启用精排</label>
                                        <button type="button" class="${switchClass(false)}" id="${inputId('ragRerankerEnabled')}" role="switch" aria-checked="false"></button>
                                        <span class="setting-switch-state">已关闭</span>
                                        <span class="setting-help" data-tippy-content="启用本地 bge-reranker Cross-Encoder 精排（文档型知识库建议开，短笔记语料可能掉召回）；关闭会立即卸载模型释放显存">ⓘ</span>
                                    </div>
                                    <div class="setting-row rag-switch-row">
                                        <label>证据校验</label>
                                        <button type="button" class="${switchClass(false)}" id="${inputId('ragEvidenceCheck')}" role="switch" aria-checked="false"></button>
                                        <span class="setting-switch-state">已关闭</span>
                                        <span class="setting-help" data-tippy-content="启用后，回答末尾会标注无证据支撑的断言（LLM 判定），帮助区分检索支撑与模型推断">ⓘ</span>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="setting-section model-settings" id="setting-local-model-section">
                            <div class="setting-section-title">本地检索模型 <span class="setting-help" data-tippy-content="模型用于语义检索与知识库问答；是否启用精排在下方“高级检索参数”中单独控制。">ⓘ</span></div>
                            <div class="setting-section-body">
                                <div class="model-grid">
                                    <article class="model-card" id="${inputId('localModelEmbeddingCard')}" data-state="missing">
                                        <div class="model-card__top">
                                            <span class="model-card__type">语义检索 · Embedding</span>
                                            <span class="model-status" id="${inputId('localModelEmbeddingStatus')}" role="status">检查中</span>
                                        </div>
                                        <h2 class="model-card__name" id="${inputId('localModelEmbeddingName')}">bge-m3</h2>
                                        <div class="model-card__path-wrap" id="${inputId('localModelEmbeddingPathWrap')}" hidden>
                                            <code class="model-card__path" id="${inputId('localModelEmbeddingPath')}"></code>
                                        </div>
                                    </article>
                                    <article class="model-card" id="${inputId('localModelRerankerCard')}" data-state="missing">
                                        <div class="model-card__top">
                                            <span class="model-card__type">重排 · Reranker</span>
                                            <span class="model-status" id="${inputId('localModelRerankerStatus')}" role="status">检查中</span>
                                        </div>
                                        <h2 class="model-card__name" id="${inputId('localModelRerankerName')}">bge-reranker-base</h2>
                                        <div class="model-card__path-wrap" id="${inputId('localModelRerankerPathWrap')}" hidden>
                                            <code class="model-card__path" id="${inputId('localModelRerankerPath')}"></code>
                                        </div>
                                    </article>
                                </div>
                            </div>
                        </div>
                    </div>
                     <div class="setting-modal-footer">
                         <button class="btn btn-sm" id="${inputId('diagnostics')}" title="仅在本机生成脱敏日志与配置健康摘要，不上传网络" style="display:none;">生成诊断包</button>
                         <button class="btn btn-sm" id="${inputId('cancel')}">取消</button>
                         <button class="btn btn-primary btn-sm" id="${inputId('save')}">确认</button>
                     </div>
                </div>
            `;
            document.body.appendChild(overlay);
            let localModelPollTimer = 0;
            let localModelPollBusy = false;
            let localModelPollStopped = false;
            // RAG 检索参数：从后端内存配置回填（后端已从 setting.json 的 rag 段加载）
            void hydrateRagSettings();
            void initLocalModelPanel();
            // 渲染模型接入列表（v2：多模型配置）
            renderSettingModelList();
            // AI 内联建议设置回填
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
                // 选择类：回填当前值
                const setv = (id, v) => { const el = document.getElementById(inputId(id)); if (el) el.value = v; };
                setv('inlineDebounce', String(s.debounceMs));
                setv('inlineLength', s.length);
                setv('inlineLanguage', s.language);
                setv('inlineStyle', s.style);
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
            const docIndexExcludeItems = [...DOC_INDEX_EXCLUDE];
            const htmlShowItems = [...HTML_CODE_SHOW_BLACKLIST];
            createTagList(document.getElementById(inputId('dirBlacklist')), dirBlacklistItems);
            createTagList(document.getElementById(inputId('fileBlacklist')), fileBlacklistItems);
            createTagList(document.getElementById(inputId('randomDirBlacklist')), randomDirItems);
            createTagList(document.getElementById(inputId('docIndexExclude')), docIndexExcludeItems);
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
            setupTagAdd(inputId('docIndexExcludeInput'), inputId('docIndexExclude'), docIndexExcludeItems, true);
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
                stopLocalModelPanel();
                overlay.remove();
            }
            overlay.querySelector('.setting-modal-close').addEventListener('click', () => closeModal(false));
            document.getElementById(inputId('cancel')).addEventListener('click', () => closeModal(false));
            document.getElementById(inputId('diagnostics')).addEventListener('click', async () => {
                const btn = document.getElementById(inputId('diagnostics'));
                if (btn) btn.disabled = true;
                try {
                    const dir = await window.__TAURI__.core.invoke('diagnostics_build');
                    showNotification('✓ 诊断包已生成（未上传）：' + dir, 'success', 8000);
                    console.info('[diagnostics] saved to', dir);
                } catch (e) {
                    showNotification('✗ 生成诊断包失败：' + (e?.message || e), 'error', 5000);
                } finally {
                    if (btn) btn.disabled = false;
                }
            });
            function stopLocalModelPanel() {
                localModelPollStopped = true;
                if (localModelPollTimer) {
                    clearTimeout(localModelPollTimer);
                    localModelPollTimer = 0;
                }
            }

            function scheduleLocalModelRefresh(delay) {
                if (localModelPollStopped) return;
                if (localModelPollTimer) clearTimeout(localModelPollTimer);
                localModelPollTimer = setTimeout(() => {
                    localModelPollTimer = 0;
                    void refreshLocalModelPanel();
                }, delay);
            }

            function setLocalModelStatus(statusEl, cardEl, item) {
                if (!statusEl || !cardEl) return;
                let state = 'missing';
                let label = '未下载';
                if (item && item.cached) {
                    state = 'downloaded';
                    label = '已下载';
                } else if (item && item.downloading) {
                    state = 'downloading';
                    label = '下载中';
                    const total = Number(item.total_bytes) || 0;
                    if (total > 0) {
                        const pct = Math.max(0, Math.min(100, Math.floor((Number(item.downloaded_bytes) || 0) * 100 / total)));
                        if (pct > 0) label += ' ' + pct + '%';
                    }
                } else if (item && item.error) {
                    state = 'failed';
                    label = '下载失败';
                }
                statusEl.textContent = label;
                statusEl.className = 'model-status' + (state === 'missing' ? '' : ' model-status--' + state);
                statusEl.title = '';
                cardEl.dataset.state = state;
            }

            function renderLocalModelPanel(info) {
                if (localModelPollStopped || !info) return;
                const embedding = info.embedding || {};
                const reranker = info.reranker || {};
                const updateCard = (prefix, item) => {
                    const card = document.getElementById(inputId(prefix + 'Card'));
                    const status = document.getElementById(inputId(prefix + 'Status'));
                    const name = document.getElementById(inputId(prefix + 'Name'));
                    const pathWrap = document.getElementById(inputId(prefix + 'PathWrap'));
                    const path = document.getElementById(inputId(prefix + 'Path'));
                    setLocalModelStatus(status, card, item);
                    if (name && item.name) name.textContent = item.name;
                    const showPath = !!(item.cached && item.path);
                    if (pathWrap) pathWrap.hidden = !showPath;
                    if (path) {
                        path.textContent = showPath ? item.path : '';
                        path.title = showPath ? item.path : '';
                    }
                };
                updateCard('localModelEmbedding', embedding);
                updateCard('localModelReranker', reranker);
                if (embedding.downloading || reranker.downloading) scheduleLocalModelRefresh(700);
            }

            async function refreshLocalModelPanel() {
                if (localModelPollStopped || localModelPollBusy) return;
                if (!window.__TAURI__?.core?.invoke) return;
                localModelPollBusy = true;
                try {
                    const info = await window.__TAURI__.core.invoke('local_model_cache_info');
                    renderLocalModelPanel(info);
                } catch (e) {
                    if (localModelPollStopped) return;
                    [['localModelEmbeddingCard', 'localModelEmbeddingStatus'], ['localModelRerankerCard', 'localModelRerankerStatus']].forEach(([cardId, statusId]) => {
                        const card = document.getElementById(inputId(cardId));
                        const status = document.getElementById(inputId(statusId));
                        if (status) {
                            status.textContent = '状态未知';
                            status.className = 'model-status';
                            status.title = String(e?.message || e);
                        }
                        if (card) card.dataset.state = 'unknown';
                        const pathWrap = document.getElementById(inputId(cardId.replace('Card', 'PathWrap')));
                        if (pathWrap) pathWrap.hidden = true;
                    });
                    scheduleLocalModelRefresh(3000);
                } finally {
                    localModelPollBusy = false;
                }
            }

            function initLocalModelPanel() {
                void refreshLocalModelPanel();
            }
            overlay.addEventListener('click', async (e) => { if (e.target === overlay) await closeModal(false); });

            document.getElementById(inputId('save')).addEventListener('click', async () => {
                try {
                    // 保存前的可见性规则快照：只有目录/文件黑名单变化才需要刷新文件树。
                    // 排序后比较，避免仅调整标签顺序也触发整树重建。
                    const prevTreeBlacklists = JSON.stringify([
                        Array.isArray(DIR_BLACKLIST) ? [...DIR_BLACKLIST].sort() : [],
                        Array.isArray(FILE_BLACKLIST) ? [...FILE_BLACKLIST].sort() : [],
                    ]);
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
                // 切换目录：先按新目录的 setting.json 重新应用 RAG 参数（后端配置是全局的，
                // 不重载会把上一个目录的参数带过来），再回填表单
                try {
                    await window.__TAURI__.core.invoke('kb_load_setting', { dirPath: currentRootPath });
                    await hydrateRagSettings();
                } catch (e) {
                    console.warn('[settings] 切换目录后加载 RAG 参数失败:', e);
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
                        safeLocalStorageSet('KB_CODE_INDEX_ENABLED', 'false');
                        setTimeout(() => {
                            window.__TAURI__.core.invoke('kb_set_indexing_enabled', { enabled: false }).catch(() => { });
                            window.__TAURI__.core.invoke('kb_set_code_indexing_enabled', { enabled: false, dirPath: null }).catch(() => { });
                        }, 800);
                    }
                    NGINX_CONF_PATH = document.getElementById(inputId('nginx')).value.trim();
                    // 模型接入：由模型管理区（+新增模型模态）实时保存，此处将活跃模型同步到全局镜像与后端。
                    // 顺序重要：先等后端配置落定，再写 setting.json，避免两个命令并发覆盖内存配置。
                    applyActiveProfileToGlobals();
                    await syncLlmConfigToBackend();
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
                    }
                    DIR_BLACKLIST = dirBlacklistItems;
                    FILE_BLACKLIST = fileBlacklistItems;
                    RANDOM_DIR_BLACKLIST = randomDirItems;
                    DOC_INDEX_EXCLUDE = docIndexExcludeItems;
                    HTML_CODE_SHOW_BLACKLIST = htmlShowItems;
                    const treeBlacklistsChanged = JSON.stringify([
                        Array.isArray(DIR_BLACKLIST) ? [...DIR_BLACKLIST].sort() : [],
                        Array.isArray(FILE_BLACKLIST) ? [...FILE_BLACKLIST].sort() : [],
                    ]) !== prevTreeBlacklists;
                    // 持久化设置到 .mdgo/setting.json
                    // 先做前端校验：空值/越界直接拦下，避免"提交了但后端 clamp/拒绝"
                    if (ragHydrated) {
                        const ragErr = validateRagSettings();
                        if (ragErr) {
                            showNotification(`RAG 参数校验失败：${ragErr}`, 'error');
                            return;
                        }
                    }
                    const settingsJson = JSON.stringify({
                        nginxConfPath: NGINX_CONF_PATH,
                        localLlmEndpoint: LOCAL_LLM_ENDPOINT,
                        localLlmModel: LOCAL_LLM_MODEL,
                        // 协议必须随配置一起落盘：缺失会让后端把 Anthropic 接入层回落成 OpenAI
                        localLlmProtocol: LOCAL_LLM_PROTOCOL,
                        localLlmReasoningEffort: LOCAL_LLM_REASONING_EFFORT,
                        localLlmContextLength: LOCAL_LLM_CONTEXT_LENGTH,
                        localLlmMaxTokens: LOCAL_LLM_MAX_TOKENS,
                        dirBlacklist: DIR_BLACKLIST,
                        fileBlacklist: FILE_BLACKLIST,
                        randomDirBlacklist: RANDOM_DIR_BLACKLIST,
                        docIndexExclude: DOC_INDEX_EXCLUDE,
                        htmlCodeShowBlacklist: HTML_CODE_SHOW_BLACKLIST,
                        ...(ragHydrated ? { rag: collectRagSettings() } : {}),
                        inlineSuggest: (typeof MdInlineSuggest !== 'undefined' ? MdInlineSuggest.getSettings() : null),
                        treeCompletion: (typeof MdTreeCompletion !== 'undefined' ? MdTreeCompletion.getSettings() : null)
                    }, null, 4);
                    const savedOk = await saveAppSettings(settingsJson);
                    if (savedOk === false) {
                        // 写盘/后端失败：保持弹窗，避免"以为保存了其实没写"
                        showNotification('保存设置失败：未写入 setting.json，请重试', 'error');
                        return;
                    }
                    // 回读校验：确认后端真的应用了 RAG 参数（防止前后端版本不一致时"静默不生效"）
                    const applied = await window.refreshRagSettingsFromBackend?.();
                    const submitted = ragHydrated ? collectRagSettings() : null;
                    if (submitted && applied) {
                        const mismatch = [];
                        // 全量回读：不能只比较两项而让其余字段静默“保存成功”。
                        const backendNames = {
                            topK: 'top_k', minScore: 'min_score', chunkSize: 'chunk_size',
                            chunkOverlap: 'chunk_overlap', fusionAlpha: 'fusion_alpha',
                            maxContextDocs: 'max_context_docs', maxChunksPerDoc: 'max_chunks_per_doc',
                            candidateK: 'candidate_k', rrfK: 'rrf_k', vecMinScore: 'vec_min_score',
                            rerankMinScore: 'rerank_min_score', rerankMaxCandidates: 'rerank_max_candidates',
                            rerankBlend: 'rerank_blend', bm25MsmRatio: 'bm25_msm_ratio',
                            rerankerEnabled: 'reranker_enabled', evidenceCheckEnabled: 'evidence_check_enabled',
                        };
                        for (const [field, gotKey] of Object.entries(backendNames)) {
                            const got = applied[gotKey];
                            const want = submitted[field];
                            if (got === undefined || got === null) continue;
                            const equal = typeof want === 'number'
                                ? Math.abs(Number(got) - want) < 1e-6
                                : Boolean(got) === Boolean(want);
                            if (!equal) mismatch.push(`${field} 提交 ${want} / 生效 ${got}`);
                        }
                        if (mismatch.length) showNotification(`RAG 参数未完全生效：${mismatch.join('；')}，详见日志`, 'warning', 5000);
                    }
                    compileAllRules();
                    // 把含「文档索引排除」的最新黑名单同步到后端 ConfigStore：
                    // 运行中的 watcher 事件过滤在启动时固定，但单文件入库路径（index_file）
                    // 会按 ConfigStore 兜底过滤，保存后立即生效（无需重启监听器）。
                    if (typeof startWatcherIfNeeded === 'function') {
                        try { await startWatcherIfNeeded(); } catch (e) { console.warn('[settings] 同步 watcher 黑名单失败:', e); }
                    }
                    await closeModal(true);
                    // 只有首次选目录，或目录/文件黑名单真的变化时才重扫并对账文件树。
                    // 模型、RAG、内联建议等设置与文件树无关，保存后不再强制重扫/重建左侧菜单。
                    if (isInit || treeBlacklistsChanged) {
                        const data = await scanDashboardData(true);
                        if (window.__exitTreeSearchIfActive) await window.__exitTreeSearchIfActive();
                        if (isInit) {
                            if (treeElement && treeElement.children.length && window.TreeView) {
                                await Promise.all([window.TreeView.reconcileDirectory(''), toggleDashboardView(true, data)]);
                            } else {
                                await Promise.all([renderDirectory(getRootHandle(), data), toggleDashboardView(true, data)]);
                            }
                        } else if (treeElement && treeElement.children.length && window.TreeView) {
                            await window.TreeView.reconcileDirectory('');
                        }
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

        // ─── RAG 检索参数（系统设置内的唯一入口；持久化到 setting.json 的 rag 段）───
        const RAG_FIELDS = [
            ['ragTopK', 'topK', 10], ['ragMinScore', 'minScore', 0.3],
            ['ragChunkSize', 'chunkSize', 448], ['ragChunkOverlap', 'chunkOverlap', 56],
            ['ragFusionAlpha', 'fusionAlpha', 0.6], ['ragMaxDocs', 'maxContextDocs', 4],
            ['ragMaxChunks', 'maxChunksPerDoc', 3], ['ragCandidateK', 'candidateK', 100],
            ['ragRrfK', 'rrfK', 60], ['ragVecMinScore', 'vecMinScore', 0.35],
            ['ragRerankMinScore', 'rerankMinScore', 0], ['ragRerankCap', 'rerankMaxCandidates', 10],
            ['ragRerankBlend', 'rerankBlend', 0.5], ['ragBm25Msm', 'bm25MsmRatio', 0.6]
        ];


        // 整数字段：提交前四舍五入，避免在 setting.json 里留下 12.5 这类值（后端也会做同样的收敛）
        const RAG_INT_FIELDS = new Set(['topK', 'chunkSize', 'chunkOverlap', 'maxContextDocs', 'maxChunksPerDoc', 'candidateK', 'rrfK', 'rerankMaxCandidates']);

        // 与输入框 min/max 一致的校验范围（前端先拦，避免提交后才被后端 clamp/拒绝）
        const RAG_RANGES = {
            topK: [1, 50], minScore: [0, 1], chunkSize: [64, 4000], chunkOverlap: [0, 500],
            fusionAlpha: [0, 1], maxContextDocs: [1, 10], maxChunksPerDoc: [1, 10],
            candidateK: [10, 500], rrfK: [1, 200], vecMinScore: [0, 1], rerankMinScore: [0, 1],
            rerankMaxCandidates: [1, 100], rerankBlend: [0, 1], bm25MsmRatio: [0, 1]
        };

        /// 校验 RAG 表单：返回错误文案（null = 通过）。空值/非数字/越界/分块重叠关系都在这里拦。
        function validateRagSettings() {
            for (const [id, field] of RAG_FIELDS) {
                const el = document.getElementById(settingInputId(id));
                if (!el) continue;
                const raw = String(el.value).trim();
                const v = parseFloat(raw);
                const label = el.parentNode?.querySelector('label')?.textContent?.trim() || field;
                if (raw === '' || !Number.isFinite(v)) return `${label} 未填写或不是数字`;
                const [lo, hi] = RAG_RANGES[field] || [-Infinity, Infinity];
                if (v < lo || v > hi) return `${label} 需在 ${lo}~${hi} 之间（当前 ${v}）`;
            }
            const size = ragNum('ragChunkSize', 448);
            const overlap = ragNum('ragChunkOverlap', 56);
            if (overlap >= Math.floor(size / 2)) {
                return `分块重叠需小于分块大小的一半（当前 ${size} / ${overlap}）`;
            }
            return null;
        }
        // 是否已成功从后端回填（失败时不能把默认值当成"用户配置"写回 setting.json）
        let ragHydrated = false;

        /// 数值解析：只有 NaN 才回退默认值（0 是合法值：阈值/权重/比例都可能取 0）
        function ragNum(id, fallback) {
            const el = document.getElementById(settingInputId(id));
            if (!el) return fallback;
            const v = parseFloat(el.value);
            return Number.isFinite(v) ? v : fallback;
        }

        function bindRagSwitch(id) {
            const el = document.getElementById(settingInputId(id));
            if (!el || el.dataset.bound === '1') return;
            el.dataset.bound = '1';
            const stateEl = el.parentNode && el.parentNode.querySelector('.setting-switch-state');
            const sync = () => {
                const on = el.classList.contains('on');
                el.setAttribute('aria-checked', String(on));
                if (stateEl) stateEl.textContent = on ? '已开启' : '已关闭';
            };
            el.addEventListener('click', () => { el.classList.toggle('on'); sync(); });
            sync();
        }

        function setRagSwitch(id, on) {
            const el = document.getElementById(settingInputId(id));
            if (!el) return;
            // 基础类固定为 vpn-switch vpn-switch-sm（与其它系统设置开关同一套样式）
            el.className = settingSwitchClass(!!on);
            el.setAttribute('aria-checked', String(!!on));
            const stateEl = el.parentNode && el.parentNode.querySelector('.setting-switch-state');
            if (stateEl) stateEl.textContent = on ? '已开启' : '已关闭';
        }

        /// 从后端生效配置回填面板（后端是唯一事实来源：setting.json → config_store）
        async function hydrateRagSettings() {
            // 每次打开都重新判定：本次回填失败时不得把"默认值"当用户配置提交
            ragHydrated = false;
            bindRagSwitch('ragRerankerEnabled');
            bindRagSwitch('ragEvidenceCheck');
            bindRagReset();
            // 先填默认值：后端不可用时输入框也不会是空白（便于排查）
            for (const [id, , fb] of RAG_FIELDS) {
                const el = document.getElementById(settingInputId(id));
                if (el) el.value = fb;
            }
            try {
                if (!window.__TAURI__?.core?.invoke) return;
                const cfg = await window.__TAURI__.core.invoke('kb_get_indexer_config');
                const backendToField = {
                    topK: 'top_k', minScore: 'min_score', chunkSize: 'chunk_size', chunkOverlap: 'chunk_overlap',
                    fusionAlpha: 'fusion_alpha', maxContextDocs: 'max_context_docs',
                    maxChunksPerDoc: 'max_chunks_per_doc', candidateK: 'candidate_k', rrfK: 'rrf_k',
                    vecMinScore: 'vec_min_score', rerankMinScore: 'rerank_min_score',
                    rerankMaxCandidates: 'rerank_max_candidates', rerankBlend: 'rerank_blend', bm25MsmRatio: 'bm25_msm_ratio'
                };
                for (const [id, field] of RAG_FIELDS) {
                    const el = document.getElementById(settingInputId(id));
                    if (!el) continue;
                    const v = cfg[backendToField[field]];
                    if (v !== undefined && v !== null) el.value = v;
                }
                setRagSwitch('ragRerankerEnabled', !!cfg.reranker_enabled);
                setRagSwitch('ragEvidenceCheck', !!cfg.evidence_check_enabled);
                ragHydrated = true;
            } catch (e) {
                console.warn('[settings] 加载 RAG 参数失败（保留默认值）:', e);
            }
        }

        /// 收集面板值（camelCase，与 setting.json 的 rag 段一致）
        function collectRagSettings() {
            const out = {};
            for (const [id, field, fb] of RAG_FIELDS) {
                const v = ragNum(id, fb);
                out[field] = RAG_INT_FIELDS.has(field) ? Math.round(v) : v;
            }
            out.rerankerEnabled = !!document.getElementById(settingInputId('ragRerankerEnabled'))?.classList.contains('on');
            out.evidenceCheckEnabled = !!document.getElementById(settingInputId('ragEvidenceCheck'))?.classList.contains('on');
            return out;
        }

        /// 恢复本区所有参数为默认值（只改表单，点「确认」后随设置一起落盘生效）
        function resetRagSettings() {
            for (const [id, , fb] of RAG_FIELDS) {
                const el = document.getElementById(settingInputId(id));
                if (el) el.value = fb;
            }
            setRagSwitch('ragRerankerEnabled', false);
            setRagSwitch('ragEvidenceCheck', false);
            if (typeof showNotification === 'function') {
                showNotification('RAG 参数已恢复默认值，点击「确认」保存生效', 'info');
            }
        }

        function bindRagReset() {
            const btn = document.getElementById(settingInputId('ragReset'));
            if (!btn || btn.dataset.bound === '1') return;
            btn.dataset.bound = '1';
            btn.addEventListener('click', (e) => {
                e.preventDefault();
                e.stopPropagation();
                resetRagSettings();
            });
        }


        /// 返回是否真的写入后端（失败时调用方必须提示用户，不能静默关闭弹窗）
        async function saveAppSettings(settingsJson) {
            try {
                await window.__TAURI__.core.invoke('kb_save_setting', {
                    dirPath: currentRootPath,
                    settings: JSON.parse(settingsJson),
                });
                return true;
            } catch (e) {
                console.warn('Tauri 保存设置到后端失败:', e);
                return false;
            }
        }

        async function loadAppSettings() {
            if (!window.__TAURI__?.core?.invoke) return undefined;
            // 损坏/权限错误必须抛到 loadSetting；不能当作“文件不存在”再写默认覆盖原配置。
            const setting = await window.__TAURI__.core.invoke('kb_load_setting', { dirPath: currentRootPath });
            if (setting && typeof setting === 'object') return setting;
            throw new Error('后端返回了无效的设置对象');
        }

        async function loadSetting() {
            try {
                const setting = await loadAppSettings() || {};
                NGINX_CONF_PATH = (typeof setting.nginxConfPath === 'string')
                    ? setting.nginxConfPath
                    : NGINX_CONF_PATH;
                LOCAL_LLM_ENDPOINT = normalizeLlmEndpoint(setting.localLlmEndpoint);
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
                DOC_INDEX_EXCLUDE = Array.isArray(setting.docIndexExclude) ? setting.docIndexExclude : DOC_INDEX_EXCLUDE;
                HTML_CODE_SHOW_BLACKLIST = Array.isArray(setting.htmlCodeShowBlacklist) ? setting.htmlCodeShowBlacklist : HTML_CODE_SHOW_BLACKLIST;
                compileAllRules();
                // 初始化模型配置（含旧单配置迁移），再同步后端
                initModelProfiles();
                await llmHydrateProfileSecretsFromBackend();
                // 加载配置后同步 LLM 配置到后端（等落定再继续，避免后续请求用到未同步的配置）
                await syncLlmConfigToBackend();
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
                if (window.__TAURI__?.core?.invoke) {
                    // 后端报告损坏/权限错误时只提示，原文件已由后端隔离/保留，不覆盖。
                    showNotification('读取设置失败：' + (e?.message || e) + '（原文件未被覆盖）', 'error', 5000);
                    return getDefaultSetting();
                }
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
                nginxConfPath: NGINX_CONF_PATH,
                localLlmEndpoint: LOCAL_LLM_ENDPOINT,
                localLlmModel: LOCAL_LLM_MODEL,
                localLlmProtocol: LOCAL_LLM_PROTOCOL,
                localLlmReasoningEffort: LOCAL_LLM_REASONING_EFFORT,
                localLlmContextLength: LOCAL_LLM_CONTEXT_LENGTH,
                localLlmMaxTokens: LOCAL_LLM_MAX_TOKENS,
                dirBlacklist: DIR_BLACKLIST,
                fileBlacklist: FILE_BLACKLIST,
                randomDirBlacklist: RANDOM_DIR_BLACKLIST,
                docIndexExclude: DOC_INDEX_EXCLUDE,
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
                listEl.innerHTML = '<div class="setting-empty-hint" style="color:var(--t3);font-size:12px;padding:4px 0 8px;">尚未配置接入层，点击下方「＋ 新增接入层」添加</div>';
                return;
            }
            const activeProfile = llmGetActiveProfile();
            const activeId = activeProfile ? activeProfile.id : '';
            listEl.innerHTML = MODEL_PROFILES.map(p => {
                const vendor = llmGetVendorById(p.vendorId);
                const isActive = p.id === activeId;
                const protocolLabel = p.protocol === 'anthropic' ? 'Anthropic' : 'OpenAI 兼容';
                const models = llmProfileModels(p);
                const activeEntry = isActive ? llmGetActiveModelEntry(p) : null;
                const currentModel = activeEntry ? activeEntry.name : (models[0] ? models[0].name : '未配置');
                return `<div class="setting-model-item ${isActive ? 'active' : ''}" style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:6px 8px;border:1px solid var(--color-border,#333);border-radius:6px;margin-bottom:6px;${isActive ? 'border-color:var(--color-primary);' : ''}">
                    <div style="flex:1;min-width:0;">
                        <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
                            <span style="font-weight:600;font-size:13px;">${escapeHtml(p.name || '未命名接入层')}</span>
                            <span style="font-size:11px;color:var(--t2,#aaa);">${escapeHtml(vendor ? vendor.name : '自定义')}</span>
                            <span style="font-size:10px;padding:0 6px;border-radius:8px;background:${p.protocol === 'anthropic' ? 'rgba(217,119,6,.18)' : 'rgba(22,91,250,.15)'};color:${p.protocol === 'anthropic' ? '#d97706' : '#7ba4ff'};">${protocolLabel}</span>
                            <span style="font-size:10px;padding:0 6px;border-radius:8px;background:rgba(120,120,120,.15);color:var(--t2,#aaa);">${models.length} 个模型</span>
                            ${isActive ? '<span style="font-size:10px;padding:0 6px;border-radius:8px;background:rgba(26,127,55,.18);color:#3fb950;">当前</span>' : ''}
                        </div>
                        <div style="font-size:11px;color:var(--t3,#888);margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${isActive ? '当前模型：' + escapeHtml(currentModel) + ' · ' : ''}${escapeHtml(p.baseURL || '')}</div>
                    </div>
                    <div style="flex:none;display:flex;gap:4px;flex-shrink:0;">
                        ${isActive ? '' : `<button class="setting-tag-add-btn setting-tag-add-btn--success" onclick="llmSetActiveFromEl(this);" data-id="${escapeHtml(p.id)}" title="设为当前">设为当前</button>`}
                        <button class="setting-tag-add-btn" onclick="openModelProfileModal(this);" data-id="${escapeHtml(p.id)}">编辑</button>
                        <button class="setting-tag-add-btn" style="background-color:var(--color-danger,#cf222e);border-color:var(--color-danger,#cf222e);" onclick="llmDeleteProfileConfirm(this);" data-id="${escapeHtml(p.id)}">删除</button>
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
