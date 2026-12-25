/**
 * kanban-view.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdKanbanView 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        async function openKanbanDemo() {
            currentKanbanFileHandle = null;
            currentFileHandle = null;
            topRightBtnDisplay('kanban.md');
            mdIsKanban = true;
            const kanbanData = parseMarkdownKanban(`---
kanban-plugin: basic
---
# 示例

## 待办
- [ ] 任务1
      - 负责人: {{负责人}}
      - 优先级: 🔴 高 / 🟡 中 / 🟢 低
      - 预计时间: X小时/X分钟
      - 截止时间: YYYY-MM-DD

## 进行中
- [ ] 进行中的任务1
  | 子任务 | 进度 | 负责人 |阻塞因素 |
  | :--- | :--- | :--- | :--- |
  | 子任务1 | 10% | 耄耋 | 技术原因 |
  | 子任务2 | 90% | 刀盾 | 流程依赖 |
      - 截止时间: YYYY-MM-DD
- [ ] 进行中的任务2
    \`\`\`python
    def bubble_sort(arr):
        n = len(arr)
        for i in range(n):
            for j in range(0, n - i - 1):
                if arr[j] > arr[j + 1]:
                    arr[j], arr[j + 1] = arr[j + 1], arr[j]
        return arr
    \`\`\`

- [ ] 进行中的任务3流程图
    \`\`\`mermaid
    graph LR
        A[任务1] --> B[任务2] --> C[任务3] 
        B --> D[任务4]
    \`\`\`

## 已完成
- [x] 已完成的任务
- [x] 任务2
      - [x] 子任务1
      - 任务
      - [x] 子任务2`);
            await renderKanbanToContent(kanbanData);
            setControlsState({ topControls: false });
        }

        function isObsidianKanban(content) {
            //kanban-plugin: basic/board 判断是否包含 kanban 前置元数据(支持 board / basic 两种)
            return /^---\r?\n[\s\S]*?kanban-plugin:[\s\S]*?\r?\n---\r?\n/.test(content);
        }

        function getMeta(metaText) {
            let meta = {};
            const pluginMatch = metaText.match(/kanban-plugin:\s*(\w+)/);
            if (pluginMatch) meta.pluginType = pluginMatch[1];
            const tagsMatch = metaText.match(/tags:\s*\[(.*?)\]/);
            if (tagsMatch) meta.tags = tagsMatch[1].split(',').map(t => t.trim()).filter(t => t);
            const createdMatch = metaText.match(/created:\s*(.*)$/m);
            if (createdMatch) meta.created = createdMatch[1].trim();
            const updatedMatch = metaText.match(/updated:\s*(.*)$/m);
            if (updatedMatch) meta.updated = updatedMatch[1].trim();
            const categoryMatch = metaText.match(/category:\s*(.*)$/m);
            if (categoryMatch) meta.category = categoryMatch[1].trim();
            return meta;
        }

        function parseCheckboxTitle(title) {
            let processedTitle = title.replace("-", '').trim();
            let checked = null;
            if (processedTitle.startsWith('[x] ') || processedTitle.startsWith('[X] ')) {
                checked = true;
                processedTitle = processedTitle.replace('[x] ', '').replace('[X] ', '').trim();
            } else if (processedTitle.startsWith('[ ] ') || processedTitle.startsWith('[]')) {
                checked = false;
                processedTitle = processedTitle.replace('[ ] ', '').replace('[]', '').trim();
            }
            return { title: processedTitle, checked: checked };
        }

        async function renderCardHTML(card, colIndex, cardIndex) {
            let html = await markedParse(parseObsidianToHTML(card.content));
            if (card.checked === null) {
                html = `<div class="card-title null-checked">${html}</div>`;
            } else {
                html = `<div class="card-title ${card.checked ? 'checked' : ''}">${html}</div>`;
            }
            if (card.body) {
                let cardBody = await markedParse(parseObsidianToHTML(card.body));
                html += `<div class="kanban-card-body" style="line-height: 1;padding-left: 0.875rem;"><div class="markdown-body" style="zoom: 0.8; background: transparent;">${cardBody}</div></div>`;
            }
            if (card.taskList && card.taskList.length > 0) {
                html += '<div class="kanban-tasks">';
                for (const task of card.taskList) {
                    const taskContent = await markedParse(parseObsidianToHTML(task.task));
                    if (task.checked === null) {
                        html += `<div class="kanban-task null-checked">${taskContent}</div>`;
                    } else {
                        html += `<div class="kanban-task ${task.checked ? 'checked' : ''}">${taskContent}</div>`;
                    }
                    let taskBody = '';
                    if (task.body) taskBody = await markedParse(parseObsidianToHTML(task.body));
                    html += `<div class="kanban-task-body" style="font-size: 13px; line-height: 1;padding-left: 15px;">${taskBody}</div>`;
                }
                html += '</div>';
            }
            html += `<div class="kanban-card-more" data-col-index="${colIndex}" data-card-index="${cardIndex}">⋮
                <div class="kanban-more-menu">
                    <div class="kanban-menu-item" data-action="archive">归档</div>
                    <div class="kanban-menu-item delete" data-action="delete">删除</div>
                </div>
            </div> `;
            return html;
        }

        function parseKanbanCard(columnContent) {
            const cardRegex = /^[-\*]\s+(.*)$/gm;
            const taskRegex = /^\s+-\s+(.*)$/gm;
            const cardMatches = [...columnContent.matchAll(cardRegex)];
            const cardData = [];
            // strict mode 下必须显式声明；原 main 非严格模式依赖隐式全局
            let taskBody = '';
            let cardBody = '';
            if (cardMatches && cardMatches.length > 0) {
                for (let j = 0; j < cardMatches.length; j++) {
                    const cardMatch = cardMatches[j];
                    let cardContent = '';
                    if (j === cardMatches.length - 1) {
                        cardContent = columnContent.substring(cardMatch.index, columnContent.length);
                    } else {
                        cardContent = columnContent.substring(cardMatch.index, cardMatches[j + 1].index);
                    }
                    const cardParsed = parseCheckboxTitle(cardMatch[0]);
                    const taskData = [];
                    // 解析列内容中的子任务
                    const taskMatches = [...cardContent.matchAll(taskRegex)];
                    let taskFirstMatch = '';
                    if (taskMatches && taskMatches.length > 0) {
                        for (let j = 0; j < taskMatches.length; j++) {
                            const taskMatch = taskMatches[j];
                            let taskContent = '';
                            if (j === taskMatches.length - 1) {
                                taskContent = cardContent.substring(taskMatch.index, cardContent.length);
                            } else {
                                taskContent = cardContent.substring(taskMatch.index, taskMatches[j + 1].index);
                            }
                            if (j === 0) taskFirstMatch = taskMatch[0];
                            const taskParsed = parseCheckboxTitle(taskMatch[0]);
                            let end = taskContent.length;
                            let start = taskContent.indexOf(taskMatch[0]) + taskMatch[0].length + 1;
                            if (end < start || end === start) {
                                taskBody = '';
                            } else {
                                taskBody = taskContent.substring(start, end) || '';
                            }
                            taskData.push({
                                task: taskParsed.title,
                                body: dedentStr(taskBody),
                                md: taskContent,
                                checked: taskParsed.checked
                            });
                        }
                    }
                    let end = taskFirstMatch ? cardContent.indexOf(taskFirstMatch) : cardContent.length;
                    let start = cardContent.indexOf(cardParsed.title) + cardParsed.title.length + 1;
                    if (end < start || end === start) {
                        cardBody = '';
                    } else {
                        cardBody = cardContent.substring(start, end) || '';
                    }
                    cardData.push({
                        content: cardParsed.title,
                        body: dedentStr(cardBody),
                        taskList: taskData,
                        md: cardContent,
                        checked: cardParsed.checked
                    });
                }
            }
            return cardData;
        }

        function parseMarkdownKanban(markdown) {
            const columnListData = [];
            let kanbanHeader = '';
            let kanbanFooter = '';
            let meta = {};
            let title = '';
            const metaMatch = markdown.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n/);
            let content = markdown;
            if (metaMatch) {
                content = markdown.slice(metaMatch[0].length);
                kanbanHeader = metaMatch[0];
                meta = getMeta(kanbanHeader);
            }
            const footerMatch = content.match(/%% kanban:settings\n```([\s\S]*?)```\n%%/);
            if (footerMatch) kanbanFooter = footerMatch[1];
            //title
             const titleRegex = /^#\s+(.*)$/gm;
             const titleMatch = content.match(titleRegex);
             if (titleMatch) {
                 title = titleMatch[0].replace(/^#\s+/, '').trim();
             }
            //## 分割列
            const columnRegex = /^##\s+(.*)$/gm;
            // 解析列标题,同时记录每个匹配的位置
            const columnMatches = [...content.matchAll(columnRegex)];
            if (columnMatches && columnMatches.length > 0) {
                for (let i = 0; i < columnMatches.length; i++) {
                    const columnMatch = columnMatches[i];
                    let columnContent = '';
                    if (i === columnMatches.length - 1) {
                        columnContent = content.substring(columnMatch.index, content.length);
                    } else {
                        columnContent = content.substring(columnMatch.index, columnMatches[i + 1].index);
                    }
                    let columnTitle = columnMatch[0];
                    columnTitle = columnTitle.replace(/^##\s+/, '').trim();
                    // 解析列内容中的卡片项
                    const cardData = parseKanbanCard(columnContent);
                    // 列说明仅取标题与首张卡片之间的内容，避免把卡片内容重复写入 body
                    const firstCardMatch = columnContent.match(/^[-\*]\s+/m);
                    let end = firstCardMatch ? firstCardMatch.index : columnContent.length + 1;
                    let start = columnContent.indexOf(columnTitle) + columnTitle.length + 1;
                    let columnBody = '';
                    if (end < start || end === start) {
                        columnBody = '';
                    } else {
                        columnBody = columnContent.substring(start, end) || '';
                    }
                    columnListData.push({
                        topic: title,
                        title: columnTitle,
                        body: dedentStr(columnBody),
                        cards: cardData,
                        meta: meta,
                        kanbanHeader: kanbanHeader,
                        kanbanFooter: kanbanFooter
                    });
                }
            }
            return columnListData;
        }

        async function renderKanbanToContent(kanbanData) {
            await switchToView(contentMain);
            // 隐藏原有内容和目录
            contentMain.innerHTML = '';
            tocContainer.style.display = 'none';
            if (topRightControls) {
                setControlsState({
                    topControls: true, editBtn: true, previewBtn: false,
                    saveBtn: false, copyBtn: true, mdImageBtn: true, mdHtmlBtn: false, mdPdfBtn: false, mdMindmapBtn: true,
                    aiFab: true, livePreviewBtn: false, formatBtn: false,
                    commonToolControls: true, demoBtn: true,
                });
            }
            currentKanban = kanbanData;
            currentKanbanFileHandle = currentFileHandle;
            if (!kanbanData || kanbanData.length === 0) {
                contentMain.innerHTML = '<div class="kanban-empty">⚠️ 这不是一个有效的看板文件</div>';
                return;
            }
            const container = document.createElement('div');
            container.id = 'kanban-container';
            container.className = 'kanban-container';
            //标题栏（左侧渐变竖条 + 右侧 meta 胶囊）
            let title = kanbanData[0].topic || '';
            title = title.replaceAll('#', '').trim();
            title = title || (currentFileName ? currentFileName.replace('.md', '') : '看板');
            const totalCards = kanbanData.reduce((sum, col) => sum + (col.cards ? col.cards.length : 0), 0);
            const totalCols = kanbanData.length;
            const headerEl = document.createElement('div');
            headerEl.className = 'kanban-board-header';
            headerEl.innerHTML = `
                <h1 class="kanban-board-title">${escapeHtml(title)}</h1>
                <div class="kanban-board-meta">
                    <span>共 ${totalCards} 个任务</span>
                    <span>${totalCols} 列</span>
                </div>
            `;
            container.appendChild(headerEl);

            // 列行（横向滚动容器）
            const columnsRow = document.createElement('div');
            columnsRow.className = 'kanban-columns-row';

            for (const column of kanbanData) {
                const colIndex = kanbanData.indexOf(column);
                const colEl = document.createElement('div');
                colEl.className = 'kanban-column';
                // 根据列名推断状态类型（todo/doing/done/review/blocked），用于圆点和徽章配色
                const colKind = _kanbanColumnKind(column.title);
                if (colKind) colEl.classList.add(colKind);
                const cardCount = column.cards ? column.cards.length : 0;
                colEl.innerHTML = `
                    <div class="kanban-column-header">
                        <span class="kanban-column-dot ${colKind || ''}"></span>
                        <h2>${escapeHtml(column.title)}</h2>
                        <span class="kanban-column-count">${cardCount}</span>
                    </div>
                    <div class="kanban-cards" data-col-index="${colIndex}"></div>
                `;
                const cardsContainer = colEl.querySelector('.kanban-cards');
                for (const card of column.cards) {
                    const cardIndex = column.cards.indexOf(card);
                    const cardEl = document.createElement('div');
                    cardEl.className = `kanban-card ${card.checked ? 'checked' : ''}`;
                    cardEl.dataset.cardIndex = cardIndex;
                    cardEl.dataset.colIndex = colIndex;
                    cardEl.dataset.content = card.md;
                    cardEl.innerHTML = await renderCardHTML(card, colIndex, cardIndex);
                    cardsContainer.appendChild(cardEl);
                }
                const addBtn = document.createElement('button');
                addBtn.className = 'kanban-add-btn';
                addBtn.innerHTML = `<svg fill="none" stroke="currentColor" viewBox="0 0 24 24">
                                    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 6v6m0 0v6m0-6h6m-6 0H6"></path>
                                </svg>`;
                addBtn.dataset.colIndex = colIndex;
                colEl.appendChild(addBtn);
                columnsRow.appendChild(colEl);
            }
            container.appendChild(columnsRow);
            contentMain.appendChild(container);
            initKanbanDrag();
            initKanbanCheckboxClick();
            initKanbanAddCard();
            initKanbanMoreMenu();
            initKanbanPan();
            postProcessCodeAndDiagrams(contentMain);
            try { if (window.MdDocSearch && window.MdDocSearch.refresh) window.MdDocSearch.refresh(); } catch (e) { /* ignore */ }
        }

        /**
         * 根据列名推断状态类型：todo(待办)/doing(进行中)/done(已完成)/review(评审)/blocked(阻塞)
         * 返回空字符串表示无法识别，使用默认灰色。
         */
        function _kanbanColumnKind(title) {
            const t = (title || '').toLowerCase();
            if (/待办|todo|backlog|backlog|未开始|pending|待处理|需求/.test(t)) return 'todo';
            if (/进行中|doing|in.progress|in.progress|wip|开发中|处理中|active/.test(t)) return 'doing';
            if (/已完成|done|complete|finished|已结束|完成|closed/.test(t)) return 'done';
            if (/评审|review|测试|testing|qa|待审核/.test(t)) return 'review';
            if (/阻塞|blocked|blocked|阻碍|卡住|归档/.test(t)) return 'blocked';
            return '';
        }

        function initKanbanCheckboxClick(dom = document) {
            dom.querySelectorAll('.kanban-column .kanban-card').forEach(cardEl => {
                cardEl.removeEventListener('click', handleCardCheckboxClick);
                cardEl.addEventListener('click', handleCardCheckboxClick);
                cardEl.removeEventListener('dblclick', handleCardEdit);
                cardEl.addEventListener('dblclick', handleCardEdit);
            });
            dom.querySelectorAll('.kanban-card .kanban-task').forEach(itemEl => {
                itemEl.removeEventListener('click', handleTaskCheckboxClick);
                itemEl.addEventListener('click', handleTaskCheckboxClick);
            });
        }

        async function handleCardCheckboxClick(e) {
            if (_cardCheckboxDebounce) return;
            const cardTitle = e.target.closest('.card-title');
            if (cardTitle && !cardTitle.classList.contains('null-checked')) {
                _cardCheckboxDebounce = true;
                TimerManager.setTimeout('kanbanCardToggle', async () => {
                    toggleCardCheckbox(this);
                    const kanban = currentKanban;
                    const fileHandle = currentKanbanFileHandle;
                    await saveKanbanContent(kanban, fileHandle, false).catch(err => {
                        console.error('保存看板失败:', err);
                        showNotification('✗ 保存失败: ' + err.message, 'error');
                    });
                }, 250);
                setTimeout(() => {
                    _cardCheckboxDebounce = false;
                }, 300);
            }
        }

        async function handleTaskCheckboxClick(e) {
            if (!this.classList.contains('null-checked')) {
                e.stopPropagation();
                toggleTaskListItemCheckbox(this);
                const kanbanSnapshot = currentKanban;
                const fileHandle = currentKanbanFileHandle;
                await saveKanbanContent(kanbanSnapshot, fileHandle, false).catch(err => {
                    console.error('保存看板失败:', err);
                    showNotification('✗ 保存失败: ' + err.message, 'error');
                });
            }
        }

        /** 把一行行首的复选框标记改写为目标勾选状态（checked === null 表示本无复选框）。
         *  只替换标记本身、保留原始缩进，避免重建卡片时丢失子项层级。 */
        function _setLineCheckedMark(line, checked) {
            const m = line.match(/^(\s*[-*+]\s+)(\[[ xX]?\]\s*)?(.*)$/);
            if (!m) return line;
            const prefix = m[1];
            const text = m[3];
            if (checked === null) return prefix + text;
            return prefix + (checked ? '[x] ' : '[ ] ') + text;
        }

        /** 把卡片的勾选状态同步回原始 Markdown 片段（card.md）与 DOM 缓存（dataset.content）。
         *  此前勾选只更新 currentKanban 数据与 DOM 样式，原始片段仍是旧状态：
         *  双击卡片进入编辑时文本框读的正是 dataset.content，于是仍显示未勾选；
         *  而顶部「编辑」走 originalContent（保存时由 generateKanbanMarkdown 重建），已是最新。
         *  任务项按 parseKanbanCard 的匹配顺序（缩进的 "- " 行）与 card.taskList 一一对应。 */
        function _syncCardRawChecked(cardEl, card) {
            const raw = typeof card.md === 'string' ? card.md : '';
            if (!raw.trim()) return;
            const lines = raw.split('\n');
            // 第 0 行是卡片行本身（parseKanbanCard 从卡片行首开始切片）
            if (lines.length > 0) lines[0] = _setLineCheckedMark(lines[0], card.checked);
            // 其余缩进 "- " 列表项按出现顺序对应 card.taskList（与解析器同一套正则）
            let taskIndex = 0;
            for (let i = 1; i < lines.length; i++) {
                if (!/^\s+-\s+/.test(lines[i])) continue;
                const task = card.taskList && card.taskList[taskIndex];
                if (task && task.checked !== null) {
                    lines[i] = _setLineCheckedMark(lines[i], task.checked);
                }
                taskIndex++;
            }
            const next = lines.join('\n');
            if (next === raw) return;
            card.md = next;
            if (cardEl) cardEl.dataset.content = next;
        }

        function toggleCardCheckbox(cardEl) {
            const colIndex = parseInt(cardEl.parentElement.dataset.colIndex);
            const cardIndex = parseInt(cardEl.dataset.cardIndex);
            if (!currentKanban || !currentKanban[colIndex] || !currentKanban[colIndex].cards[cardIndex]) {
                return;
            }
            const card = currentKanban[colIndex].cards[cardIndex];
            if (card.checked === null) return;
            card.checked = !card.checked;
            const taskItem = cardEl.querySelector('.card-title');
            if (taskItem) {
                taskItem.classList.toggle('checked', card.checked);
            }
            cardEl.classList.toggle('checked', card.checked);
            if (card.taskList && card.taskList.length > 0) {
                card.taskList.forEach(task => {
                    if (task.checked !== null) {
                        task.checked = card.checked;
                    }
                });
                const taskElements = cardEl.querySelectorAll('.kanban-task');
                taskElements.forEach((taskEl, index) => {
                    if (card.taskList[index] && card.taskList[index].checked !== null) {
                        taskEl.classList.toggle('checked', card.checked);
                    }
                });
            }
            // 原始 Markdown 同步，保证双击编辑/思维导图读到的是最新勾选状态
            _syncCardRawChecked(cardEl, card);
        }

        async function handleKanbanAddInput() {
            const textarea = document.querySelector('#kanban-context-textarea');
            const content = textarea.value.trim();
            const colIndex = parseInt(textarea.dataset.colIndex);
            const cardsContainer = document.querySelector(`.kanban-cards[data-col-index="${colIndex}"]`);
            if (content && Number.isInteger(colIndex) && !isNaN(colIndex)) {
                await addNewCardToColumn(colIndex, content, cardsContainer);
            }
            clearKanbanEditConext();
            initKanbanAddCard(cardsContainer);
        }

        function initKanbanAddCard(dom = document) {
            dom.querySelectorAll('.kanban-add-btn').forEach(btn => {
                btn.removeEventListener('click', handleAddButtonClick);
                btn.addEventListener('click', handleAddButtonClick);
            });
        }

        function handleAddButtonClick() {
            const ta = document.querySelector('#kanban-context-textarea');
            if (ta) {
                showNotification('每次只能打开一个卡片输入框！', 'warning');
                return;
            }
            const colIndex = parseInt(this.dataset.colIndex);
            const inputBox = document.createElement('div');
            inputBox.className = 'kanban-search-box';
            inputBox.style.marginTop = '8px';
            const boxBtn = document.createElement('div');
            boxBtn.className = 'kanban-action-btn-split';
            boxBtn.innerHTML = `<button class="kanban-action-btn-left" onclick="handleKanbanAddInput()">保存</button> <button class="kanban-action-btn-right" onclick="clearKanbanEditConext(); initKanbanAddCard();">✕</button>`;
            const textarea = document.createElement('textarea');
            textarea.id = 'kanban-context-textarea';
            textarea.placeholder = '输入卡片内容...';
            textarea.autocomplete = 'off';
            textarea.onkeydown = (e) => handleKanbanEditInputKeydown(e);
            textarea.dataset.colIndex = colIndex;
            inputBox.appendChild(textarea);
            inputBox.appendChild(boxBtn);
            this.replaceWith(inputBox);
            textarea.focus();
            editingCard = this;
            editingCardTextarea = inputBox;
        }

        function preParseKanbanCard(content) {
            //content 不包含-[] 则直接返回
            const cardRegex = /^[-\*]\s+(.*)$/gm;
            const cardMatches = [...content.matchAll(cardRegex)];
            if (!cardMatches || cardMatches.length === 0) {
                return `- [ ] 标题\n>${content}`;
            }
            return content;
        }

        async function addNewCardToColumn(colIndex, content, cardsContainer) {
            if (!currentKanban || !currentKanban[colIndex] || !cardsContainer) {
                return;
            }
            const cardData = parseKanbanCard(preParseKanbanCard(content));
            if (!cardData || cardData.length === 0) {
                return;
            }
            const cardIndex = currentKanban[colIndex].cards.length;
            for (const card of cardData) {
                const index = cardData.indexOf(card);
                const newCardIndex = cardIndex + index;
                const cardEl = document.createElement('div');
                cardEl.className = `kanban-card ${card.checked ? 'checked' : ''}`;
                cardEl.dataset.cardIndex = newCardIndex;
                cardEl.dataset.colIndex = colIndex;
                cardEl.dataset.content = card.md;
                cardEl.innerHTML = await renderCardHTML(card, colIndex, newCardIndex);
                cardsContainer.appendChild(cardEl);
                currentKanban[colIndex].cards.push(card);
            }
            initKanbanDrag();
            initKanbanCheckboxClick(cardsContainer);
            initKanbanMoreMenu(cardsContainer);
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            saveKanbanContent(kanbanSnapshot, fileHandle).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
            postProcessCodeAndDiagrams(cardsContainer);
        }

        async function editCardToColumn(colIndex, cardIndex, content, input) {
            if (!currentKanban || !currentKanban[colIndex] || !currentKanban[colIndex].cards[cardIndex] || !input) {
                console.error('editCardToColumn: 无效的参数');
                return;
            }
            const cardData = parseKanbanCard(preParseKanbanCard(content));
            if (!cardData || cardData.length === 0) {
                return;
            }
            const cardsContainer = document.querySelector(`.kanban-cards[data-col-index="${colIndex}"]`);
            if (cardData.length === 1) {
                const card = cardData[0];
                const cardEl = document.createElement('div');
                cardEl.className = `kanban-card ${card.checked ? 'checked' : ''}`;
                cardEl.dataset.cardIndex = cardIndex;
                cardEl.dataset.colIndex = colIndex;
                cardEl.dataset.content = card.md;
                cardEl.innerHTML = await renderCardHTML(card, colIndex, cardIndex);
                input.replaceWith(cardEl);
                currentKanban[colIndex].cards[cardIndex] = card;
            } else {
                const cards = currentKanban[colIndex].cards;
                const newCards = [];
                for (let i = 0; i < cards.length; i++) {
                    if (i == cardIndex) {
                        for (let j = 0; j < cardData.length; j++) {
                            newCards.push(cardData[j]);
                        }
                    } else {
                        newCards.push(cards[i]);
                    }
                }
                cardsContainer.innerHTML = '';
                for (const card of newCards) {
                    const index = newCards.indexOf(card);
                    const cardEl = document.createElement('div');
                    cardEl.className = `kanban-card ${card.checked ? 'checked' : ''}`;
                    cardEl.dataset.cardIndex = index;
                    cardEl.dataset.colIndex = colIndex;
                    cardEl.dataset.content = card.md;
                    cardEl.innerHTML = await renderCardHTML(card, colIndex, index);
                    cardsContainer.appendChild(cardEl);
                }
                currentKanban[colIndex].cards = newCards;
            }
            initKanbanDrag();
            initKanbanCheckboxClick(cardsContainer);
            initKanbanMoreMenu(cardsContainer);
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            saveKanbanContent(kanbanSnapshot, fileHandle).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
            postProcessCodeAndDiagrams(cardsContainer);
        }

        function handleCardEdit(e) {
            const ta = document.querySelector('#kanban-context-textarea');
            if (ta) {
                showNotification('每次只能打开一个卡片输入框！', 'warning');
                return;
            }
            // 取消 click 触发的延迟勾选，避免双击时勾选卡片
            TimerManager.clearTimeout('kanbanCardToggle');
            const cardEl = e.currentTarget;
            const content = cardEl.dataset.content;
            const cardIndex = parseInt(cardEl.dataset.cardIndex);
            const colIndex = parseInt(cardEl.dataset.colIndex);

            const inputBox = document.createElement('div');
            inputBox.className = 'kanban-search-box';
            const boxBtn = document.createElement('div');
            boxBtn.className = 'kanban-action-btn-split';
            boxBtn.innerHTML = `<button class="kanban-action-btn-left" onclick="handleKanbanEditInput()">保存</button> <button class="kanban-action-btn-right" onclick="clearKanbanEditConext()">✕</button>`;
            const textarea = document.createElement('textarea');
            textarea.id = 'kanban-context-textarea';
            textarea.autocomplete = 'off';
            textarea.value = content;
            textarea.onkeydown = (e) => handleKanbanEditInputKeydown(e);
            textarea.dataset.colIndex = colIndex;
            textarea.dataset.cardIndex = cardIndex;
            inputBox.appendChild(textarea);
            inputBox.appendChild(boxBtn);
            cardEl.replaceWith(inputBox);
            textarea.focus();
            editingCard = cardEl;
            editingCardTextarea = inputBox;
        }

        function clearKanbanEditConext() {
            if (editingCardTextarea && editingCard) {
                editingCardTextarea.replaceWith(editingCard);
                editingCard = null;
                editingCardTextarea = null;
            }
        }

        function handleKanbanEditInputKeydown(e) {
            const textarea = e.target;
            // Tab：插入缩进，阻止焦点跳走
            if (e.key === 'Tab' && !e.shiftKey) {
                e.preventDefault();
                const start = textarea.selectionStart;
                const end = textarea.selectionEnd;
                const value = textarea.value;
                textarea.value = value.slice(0, start) + '   ' + value.slice(end);
                textarea.selectionStart = textarea.selectionEnd = start + 3;
                return;
            }
            // Esc：取消编辑
            if (e.key === 'Escape') {
                e.preventDefault();
                clearKanbanEditConext();
            }
        }

        async function handleKanbanEditInput() {
            const textarea = document.querySelector('#kanban-context-textarea');
            const content = textarea.value.trim();
            const colIndex = parseInt(textarea.dataset.colIndex);
            const cardIndex = parseInt(textarea.dataset.cardIndex);
            if (content && Number.isInteger(cardIndex) && !isNaN(cardIndex)
                && Number.isInteger(colIndex) && !isNaN(colIndex)) {
                await editCardToColumn(colIndex, cardIndex, content, editingCardTextarea);
            }
        }

        function toggleTaskListItemCheckbox(itemEl) {
            if (itemEl.classList.contains('null-checked')) return;
            const cardEl = itemEl.closest('.kanban-card');
            const colIndex = parseInt(cardEl.dataset.colIndex);
            const cardIndex = parseInt(cardEl.dataset.cardIndex);
            if (!currentKanban || !currentKanban[colIndex] || !currentKanban[colIndex].cards[cardIndex]) {
                return;
            }
            const card = currentKanban[colIndex].cards[cardIndex];
            const taskElements = Array.from(itemEl.parentElement.querySelectorAll('.kanban-task'));
            const taskIndex = taskElements.indexOf(itemEl);
            if (!card.taskList || !card.taskList[taskIndex]) return;
            const task = card.taskList[taskIndex];
            task.checked = !task.checked;
            itemEl.classList.toggle('checked', task.checked);
            // 原始 Markdown 同步，保证双击编辑时任务项的勾选状态也是最新的
            _syncCardRawChecked(cardEl, card);
        }

        function initKanbanDrag() {
            sortableInstances.forEach(instance => instance.destroy());
            sortableInstances = [];
            const containers = document.querySelectorAll('.kanban-cards');
            const fallbackOpts = {
                forceFallback: true,
                dragClass: 'kanban-drag-origin',
                fallbackTolerance: 8,   // 轻微移动不触发拖拽（防误触）
                fallbackOnBody: true,   // 拖影挂 body，避免被容器 overflow 裁剪
                fallbackClass: 'kanban-drag-fallback',
                swapThreshold: 0.7,     // 换位灵敏度
                scroll: true,           // 拖拽到边缘自动滚动
            };
            containers.forEach(container => {
                const sortable = new Sortable(container, {
                    group: 'kanban',
                    animation: 150,
                    ghostClass: 'dragging',
                    filter: 'input, textarea, [contenteditable]',
                    preventOnFilter: false,
                    ...fallbackOpts,
                    onEnd: function (evt) {
                        updateKanbanOrder(evt);
                    },
                });
                sortableInstances.push(sortable);
            });
            const columnsRow = document.querySelector('.kanban-columns-row');
            if (columnsRow) {
                const columnSortable = new Sortable(columnsRow, {
                    animation: 150,
                    ghostClass: 'dragging',
                    handle: '.kanban-column h2',
                    ...fallbackOpts,
                    onEnd: function (evt) {
                        updateKanbanColumnOrder();
                    },
                });
                sortableInstances.push(columnSortable);
            }
        }

        function initKanbanPan() {
            const container = document.getElementById('kanban-container');
            if (!container) return;
            const parent = container.parentElement; // #content-main
            let isPanning = false;
            let startX = 0;
            let startY = 0;
            let startScrollLeft = 0;
            let startScrollTop = 0;
            let maxScrollX = 0;
            let maxScrollTop = 0;
            let offsetX = 0;
            let offsetY = 0;
            let rafId = null;

            // rAF 内提交 transform（每帧最多一次，与显示器刷新率对齐）
            const applyPan = () => {
                rafId = null;
                container.style.transform = `translate3d(${offsetX}px, ${offsetY}px, 0)`;
            };

            const onMouseDown = (e) => {
                // 仅响应鼠标左键
                if (e.button !== 0) return;
                // 如果点击的是可拖拽的卡片、列标题、按钮或输入框，不启动平移
                const target = e.target;
                if (target.closest('.kanban-card') ||
                    target.closest('.kanban-column h2') ||
                    target.closest('.kanban-add-btn') ||
                    target.closest('.kanban-more-menu') ||
                    target.tagName === 'INPUT' ||
                    target.tagName === 'TEXTAREA' ||
                    target.tagName === 'BUTTON' ||
                    target.closest('[contenteditable]')) {
                    return;
                }
                isPanning = true;
                container.classList.add('grabbing');
                startX = e.pageX;
                startY = e.pageY;
                startScrollLeft = container.scrollLeft;
                // 垂直滚动在父容器 #content-main 上（kanban-container 高度可能超出视口）
                startScrollTop = parent ? parent.scrollTop : 0;
                // 缓存可滚动边界（拖拽期间 DOM 尺寸不变），避免每帧读 scrollWidth 触发重排
                maxScrollX = container.scrollWidth - container.clientWidth;
                maxScrollTop = parent ? parent.scrollHeight - parent.clientHeight : 0;
                offsetX = 0;
                offsetY = 0;
                // 提升为独立合成层，让 transform 全程走合成器线程
                container.style.willChange = 'transform';
                container.style.cursor = 'grabbing';
            };

            const onMouseMove = (e) => {
                if (!isPanning) return;
                e.preventDefault();
                const walkX = (e.pageX - startX) * 1.2;
                const walkY = (e.pageY - startY) * 1.2;
                // 偏移限制在可滚动范围内，避免松手提交时被 scroll 截断造成回跳
                offsetX = Math.min(Math.max(walkX, startScrollLeft - maxScrollX), startScrollLeft);
                offsetY = parent
                    ? Math.min(Math.max(walkY, startScrollTop - maxScrollTop), startScrollTop)
                    : walkY;
                // 只记录最新偏移，transform 提交统一放到 rAF 里，每帧一次
                if (rafId === null) {
                    rafId = requestAnimationFrame(applyPan);
                }
            };

            const onMouseUp = () => {
                if (!isPanning) return;
                isPanning = false;
                if (rafId !== null) {
                    cancelAnimationFrame(rafId);
                    rafId = null;
                }
                container.classList.remove('grabbing');
                container.style.willChange = '';
                container.style.cursor = '';
                // 把拖拽偏移一次性提交到滚动位置（offset 已 clamp，不会越界）
                // 水平滚动：作用在 kanban-container 自身
                container.scrollLeft = startScrollLeft - offsetX;
                // 垂直滚动：作用在父容器 #content-main
                if (parent) {
                    parent.scrollTop = startScrollTop - offsetY;
                }
                // 同帧清除 transform，视觉位置连续无跳变
                container.style.transform = '';
            };

            container.addEventListener('mousedown', onMouseDown);
            document.addEventListener('mousemove', onMouseMove);
            document.addEventListener('mouseup', onMouseUp);

            // 清理函数
            container._panCleanup = () => {
                container.removeEventListener('mousedown', onMouseDown);
                document.removeEventListener('mousemove', onMouseMove);
                document.removeEventListener('mouseup', onMouseUp);
                if (rafId !== null) {
                    cancelAnimationFrame(rafId);
                    rafId = null;
                }
                container.style.transform = '';
                container.style.willChange = '';
            };
        }

        function updateAllColumnElementIndices() {
            document.querySelectorAll('.kanban-column').forEach((colEl, newColIndex) => {
                const cardsContainer = colEl.querySelector('.kanban-cards');
                if (!cardsContainer) return;
                cardsContainer.dataset.colIndex = newColIndex;
                cardsContainer.querySelectorAll('.kanban-card').forEach((cardEl, cardIndex) => {
                    cardEl.dataset.colIndex = newColIndex;
                    cardEl.dataset.cardIndex = cardIndex;
                });
                const addBtn = colEl.querySelector('.kanban-add-btn');
                if (addBtn) {
                    addBtn.dataset.colIndex = newColIndex;
                }
                const moreBtns = colEl.querySelectorAll('.kanban-card-more');
                moreBtns.forEach(moreBtn => {
                    moreBtn.dataset.colIndex = newColIndex;
                });
            });
        }

        function updateKanbanOrder(evt) {
            if (!currentKanban) return;
            // 拖拽位置未变化时不做重建，保证数据始终只有一份
            if (evt && evt.from === evt.to && evt.oldIndex === evt.newIndex) return;
            const originalColumns = currentKanban.slice();
            const newColumns = [];
            document.querySelectorAll('.kanban-column').forEach((colEl) => {
                const originalColIndex = parseInt(colEl.querySelector('.kanban-cards')?.dataset.colIndex);
                if (isNaN(originalColIndex) || !originalColumns[originalColIndex]) {
                    newColumns.push({ cards: [] });
                    return;
                }
                const cardsContainer = colEl.querySelector('.kanban-cards');
                if (!cardsContainer) {
                    newColumns.push({ ...originalColumns[originalColIndex], cards: [] });
                    return;
                }
                const newCards = [];
                cardsContainer.querySelectorAll('.kanban-card').forEach((cardEl) => {
                    const cardIndex = parseInt(cardEl.dataset.cardIndex);
                    const origColIndex = parseInt(cardEl.dataset.colIndex);
                    if (!isNaN(cardIndex) && !isNaN(origColIndex) &&
                        originalColumns[origColIndex] &&
                        originalColumns[origColIndex].cards[cardIndex]) {
                        newCards.push({ ...originalColumns[origColIndex].cards[cardIndex] });
                    }
                });
                newColumns.push({ ...originalColumns[originalColIndex], cards: newCards });
            });
            currentKanban = newColumns;
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            updateAllColumnElementIndices();
            saveKanbanContent(kanbanSnapshot, fileHandle).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
        }

        function updateKanbanColumnOrder() {
            if (!currentKanban) return;
            const originalColumns = currentKanban.slice();
            const newColumns = [];
            document.querySelectorAll('.kanban-column').forEach((colEl) => {
                const colIndex = parseInt(colEl.querySelector('.kanban-cards')?.dataset.colIndex);
                if (!isNaN(colIndex) && colIndex >= 0 && colIndex < originalColumns.length) {
                    newColumns.push(originalColumns[colIndex]);
                } else {
                    console.warn('无效的列索引', colIndex);
                }
            });
            if (newColumns.length === 0) {
                console.warn('列拖拽后没有有效列,保持原状态');
                return;
            }
            currentKanban = newColumns;
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            updateAllColumnElementIndices();
            saveKanbanContent(kanbanSnapshot, fileHandle).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
        }

        function generateKanbanMarkdown(data) {
            let md = '';
            if (data.length > 0 && data[0].kanbanHeader) {
                md = data[0].kanbanHeader + '\n';
            } else {
                const metaMatch = originalContent.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n/);
                let pluginType = 'board';
                if (metaMatch) {
                    const pluginMatch = metaMatch[1].match(/kanban-plugin:\s*(\w+)/);
                    if (pluginMatch) {
                        pluginType = pluginMatch[1];
                    }
                }
                md = `---\nkanban-plugin: ${pluginType}\n---\n\n`;
            }
            md += `# ${data?.[0]?.topic || ''}\n\n`;
            data.forEach(col => {
                md += `## ${col.title}\n`;
                if (col.body) {
                    if (col.body.trim() !== '') md += `\n    ${indentStr(col.body, 4)}\n\n`;
                }
                col.cards.forEach(card => {
                    let checkbox;
                    if (card.checked === null) {
                        checkbox = '- ';
                    } else {
                        checkbox = card.checked ? '- [x] ' : '- [ ] ';
                    }
                    md += `${checkbox}${card.content}\n`;
                    if (card.body) {
                        if (card.body.trim() !== '') md += `\n    ${indentStr(card.body, 4)}\n\n`;
                    }
                    if (card.taskList && card.taskList.length > 0) {
                        card.taskList.forEach(task => {
                            let taskCheckbox;
                            if (task.checked === null) {
                                taskCheckbox = '    - ';
                            } else {
                                taskCheckbox = task.checked ? '    - [x] ' : '    - [ ] ';
                            }
                            md += `${taskCheckbox}${task.task}\n`;
                            if (task.body) {
                                if (task.body.trim() !== '') md += `\n        ${indentStr(task.body, 8)}\n\n`;
                            }
                        });
                    }
                });
                md += '\n';
            });
            if (data.length > 0 && data[0].kanbanFooter) {
                md += data[0].kanbanFooter;
            }
            md = md.replace(/\n\n\n+/g, '\n\n');
            return md.trim();
        }

        function initKanbanMoreMenu(dom = document) {
            if (!kanbanMoreMenuInitialized) {
                dom.addEventListener('click', function (e) {
                    if (!e.target.closest('.kanban-card-more')) {
                        closeAllKanbanMenus();
                    }
                });
                kanbanMoreMenuInitialized = true;
            }
            dom.querySelectorAll('.kanban-card-more').forEach(btn => {
                btn.removeEventListener('mouseenter', handleMoreButtonHover);
                btn.removeEventListener('mouseleave', handleMoreButtonLeave);
                btn.addEventListener('mouseenter', handleMoreButtonHover);
                btn.addEventListener('mouseleave', handleMoreButtonLeave);
            });
            dom.querySelectorAll('.kanban-menu-item').forEach(item => {
                item.removeEventListener('click', handleMenuItemClick);
                item.addEventListener('click', handleMenuItemClick);
            });
        }

        function handleMoreButtonHover(e) {
            e.stopPropagation();
            debouncedShowMenu.call(this);
        }

        function handleMoreButtonLeave(e) {
            e.stopPropagation();
            const menu = this.querySelector('.kanban-more-menu');
            if (menu.classList.contains('show')) {
                setTimeout(() => {
                    const isHovering = this.matches(':hover') || menu.matches(':hover');
                    if (!isHovering) {
                        menu.classList.remove('show');
                    }
                }, 200);
            }
        }

        function closeAllKanbanMenus() {
            document.querySelectorAll('.kanban-more-menu').forEach(menu => {
                menu.classList.remove('show');
            });
        }

        async function handleMenuItemClick(e) {
            e.stopPropagation();
            const action = this.dataset.action;
            const moreBtn = this.closest('.kanban-card-more');
            const colIndex = parseInt(moreBtn.dataset.colIndex);
            const cardIndex = parseInt(moreBtn.dataset.cardIndex);
            closeAllKanbanMenus();
            if (action === 'archive') {
                await handleArchiveCard(colIndex, cardIndex);
            } else if (action === 'delete') {
                showConfirmModal('确认删除', `确认要删除此卡片吗?`, (confirmed) => {
                    if (confirmed) {
                        handleDeleteCard(colIndex, cardIndex);
                    }
                });
            }
        }

        async function handleArchiveCard(colIndex, cardIndex) {
            if (!currentKanban || !currentKanban[colIndex] || !currentKanban[colIndex].cards[cardIndex]) {
                return;
            }
            const cardToArchive = currentKanban[colIndex].cards[cardIndex];
            let archiveColumn = currentKanban.find(col => col.title === '归档');
            if (!archiveColumn) {
                archiveColumn = {
                    title: '归档',
                    cards: [],
                    meta: {},
                    kanbanHeader: '',
                    kanbanFooter: ''
                };
                currentKanban.push(archiveColumn);
            }
            currentKanban[colIndex].cards.splice(cardIndex, 1);
            archiveColumn.cards.push(cardToArchive);
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            saveKanbanContent(kanbanSnapshot, fileHandle, false).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
            await renderKanbanToContent(currentKanban);
            showNotification('✓ 卡片已归档', 'success');
        }

        function handleDeleteCard(colIndex, cardIndex) {
            if (!currentKanban || !currentKanban[colIndex] || !currentKanban[colIndex].cards[cardIndex]) {
                return;
            }
            currentKanban[colIndex].cards.splice(cardIndex, 1);
            const kanbanSnapshot = currentKanban;
            const fileHandle = currentKanbanFileHandle;
            saveKanbanContent(kanbanSnapshot, fileHandle, false).catch(err => {
                console.error('保存看板失败:', err);
                showNotification('✗ 保存失败: ' + err.message, 'error');
            });
            renderKanbanToContent(currentKanban);
            showNotification('✓ 卡片已删除', 'success');
        }

        async function saveKanbanContent(kanban, fileHandle, notify = true) {
            if (!kanban) return;
            const markdown = generateKanbanMarkdown(kanban);
            if (!fileHandle) {  //新增逻辑
                await showSaveModal({
                    title: '保存看板',
                    getDefaultFileName: () => '看板.md',
                    getContent: () => markdown,
                    onSave: doSaveToFolder
                });
            } else {
                const saved = await saveExistFileContent(markdown, notify, fileHandle);
                if (saved && typeof recordFileSaveOperation === 'function') {
                    recordFileSaveOperation(fileHandle, '', true);
                }
            }
        }

        function cleanupKanban() {
            const container = document.getElementById('kanban-container');
            if (container && container._panCleanup) {
                container._panCleanup();
            }
            // 取消正在等待的防抖勾选
            TimerManager.clearTimeout('kanbanCardToggle');
            _cardCheckboxDebounce = false;
            // 恢复编辑中的卡片（如果有）
            clearKanbanEditConext();
            // 清理看板数据
            kanbanMoreMenuInitialized = false;
            currentKanban = null;
            currentKanbanFileHandle = null;
            contentMain.innerHTML = '';
        }

    // 兼容层：拆分前这些函数是 main 的全局函数，保留原入口避免回归
    window.openKanbanDemo = openKanbanDemo;
    window.isObsidianKanban = isObsidianKanban;
    window.getMeta = getMeta;
    window.parseCheckboxTitle = parseCheckboxTitle;
    window.renderCardHTML = renderCardHTML;
    window.parseKanbanCard = parseKanbanCard;
    window.parseMarkdownKanban = parseMarkdownKanban;
    window.renderKanbanToContent = renderKanbanToContent;
    window.initKanbanCheckboxClick = initKanbanCheckboxClick;
    window.handleCardCheckboxClick = handleCardCheckboxClick;
    window.handleTaskCheckboxClick = handleTaskCheckboxClick;
    window.toggleCardCheckbox = toggleCardCheckbox;
    window.handleKanbanAddInput = handleKanbanAddInput;
    window.initKanbanAddCard = initKanbanAddCard;
    window.handleAddButtonClick = handleAddButtonClick;
    window.preParseKanbanCard = preParseKanbanCard;
    window.addNewCardToColumn = addNewCardToColumn;
    window.editCardToColumn = editCardToColumn;
    window.handleCardEdit = handleCardEdit;
    window.clearKanbanEditConext = clearKanbanEditConext;
    window.handleKanbanEditInputKeydown = handleKanbanEditInputKeydown;
    window.handleKanbanEditInput = handleKanbanEditInput;
    window.toggleTaskListItemCheckbox = toggleTaskListItemCheckbox;
    window.initKanbanDrag = initKanbanDrag;
    window.initKanbanPan = initKanbanPan;
    window.updateAllColumnElementIndices = updateAllColumnElementIndices;
    window.updateKanbanOrder = updateKanbanOrder;
    window.updateKanbanColumnOrder = updateKanbanColumnOrder;
    window.generateKanbanMarkdown = generateKanbanMarkdown;
    window.initKanbanMoreMenu = initKanbanMoreMenu;
    window.handleMoreButtonHover = handleMoreButtonHover;
    window.handleMoreButtonLeave = handleMoreButtonLeave;
    window.closeAllKanbanMenus = closeAllKanbanMenus;
    window.handleMenuItemClick = handleMenuItemClick;
    window.handleArchiveCard = handleArchiveCard;
    window.handleDeleteCard = handleDeleteCard;
    window.saveKanbanContent = saveKanbanContent;
    window.cleanupKanban = cleanupKanban;

    window.MdKanbanView = { open: openKanbanDemo, render: renderKanbanToContent, isKanban: isObsidianKanban, parse: parseMarkdownKanban, destroy: cleanupKanban };
})();
