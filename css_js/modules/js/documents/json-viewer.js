/**
 * json-viewer.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdJsonViewer 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        function getJSONPathFromNode(nodeElement) {
            // el.__jsonNode 反查 + parent 链重建路径（旧版逐层全树搜索，O(n²)）
            const nodeObj = findJsonNodeObjectByElement(nodeElement);
            if (!nodeObj || !currentJsonTree || !currentJsonTree.rootNode) return '$';
            let path = [];
            let node = nodeObj;
            while (node && node !== currentJsonTree.rootNode) {
                if (node.label !== undefined && node.label !== null) {
                    path.unshift(node.label);
                }
                node = node.parent;
            }
            if (path.length === 0) return '$';
            let jsonPath = '$';
            path.forEach(segment => {
                const str = String(segment);
                if (typeof segment === 'number') {
                    jsonPath += '[' + segment + ']';
                } else if (/^[a-zA-Z_$][a-zA-Z0-9_$]*$/.test(str)) {
                    jsonPath += DOT + str;
                } else {
                    jsonPath += '[\'' + str.replace(/'/g, '\\\'') + '\']';
                }
            });
            return jsonPath;
        }

        function findJsonNodeObjectByElement(element) {
            // O(1)：建节点时挂了 el.__jsonNode（旧版从根深度优先全树搜索目标元素）
            if (!element) return null;
            if (element.__jsonNode) return element.__jsonNode;
            const nodeEl = element.closest ? element.closest('.jsontree_node') : null;
            return (nodeEl && nodeEl.__jsonNode) || null;
        }

        async function destroyJSONPage() {
            if (currentJsonTree) {
                currentJsonTree.destroy();
                currentJsonTree = null;
            }
            currentJSONData = null;
            jsonPathResultMatches = [];
            contentMain.innerHTML = '';
        }

        async function renderJSONFile(text) {
            try {
                currentJSONData = JSON.parse(text);
            } catch (e) {
                contentMain.innerHTML = `<div style="color:#cf222e; padding:20px;">❌ JSON解析失败: ${escapeHtml(e.message)}</div>`;
                return;
            }
            // 根节点必须是对象/数组（jsonTree 不支持标量根）
            if (currentJSONData === null || typeof currentJSONData !== 'object') {
                contentMain.innerHTML = `<div style="color:#cf222e; padding:20px;">❌ 树视图仅支持对象或数组为根节点的 JSON（当前根类型: ${escapeHtml(currentJSONData === null ? 'null' : typeof currentJSONData)}）</div>`;
                return;
            }
            let html = `
                <div class="json-container" id="json-container">
                    <div class="json-left-panel">
                        <div class="json-toolbar">
                            <button class="btn btn-sm json-btn" id="json-btn-expand-all" onclick="jsonTreeExpandAll()">展开全部</button>
                            <button class="btn btn-sm json-btn" id="json-btn-collapse-all" onclick="jsonTreeCollapseAll()">折叠全部</button>
                            <button class="btn btn-sm json-btn" id="btn-l1"  onclick="jsonTreeCollapseToLevel(1)">一级</button>
                            <button class="btn btn-sm json-btn" id="btn-l2"  onclick="jsonTreeCollapseToLevel(2)">二级</button>
                            <button class="btn btn-sm json-btn" id="btn-l3"  onclick="jsonTreeCollapseToLevel(3)">三级</button>
                            <select id="json-level-select" class="btn btn-sm json-btn" onchange="jsonTreeCollapseToLevel(this.value)" title="层级选择">
                                <option value="" selected>选择</option>
                                <option value="4">四级</option>
                                <option value="5">五级</option>
                                <option value="6">六级</option>
                                <option value="7">七级</option>
                                <option value="8">八级</option>
                                <option value="9">九级</option>
                                <option value="10">十级</option>
                            </select>
                            <button class="btn btn-sm json-btn" id="btn-find-mark"  onclick="findAndMark()">查找并标记</button>
                            <button class="btn btn-sm json-btn" id="btn-un-mark"  onclick="unJsonMark()">取消标记</button>
                                <input type="text" id="jsonpath-input" class="jsonpath-input" placeholder="输入JSONPath表达式" onkeydown="if(event.key === 'Enter') jsonPathQuery();" autocomplete="off">
                                <button class="btn btn-sm json-btn" id="jsonpath-btn" onclick="jsonPathQuery()">匹配</button>
                                <button class="btn btn-sm json-btn" onclick="clearJsonHighlight()">清除高亮</button>
                                <span id="json-node-count" class="json-btn" style="cursor:default; opacity:0.7;"></span>
                                <span id="json-expand-status" style="display:none; color:#9a6700; font-size:12px;"></span>
                        </div>
                        <div id="json-tree-container" class="jsonview-container"></div>
                    </div>
                    <div class="json-right-panel" id="json-result-panel">
                        <div class="json-result-header">
                            <button class="json-result-close" id="json-result-close" onclick="closeResultPanel()">✕</button>
                            <div style="display: flex; align-items: center; gap: 8px;">
                                <span class="json-result-count" id="json-result-count"></span>
                            </div>
                        </div>
                        <div class="json-result-list" id="json-result-list">
                            <div style="padding: 20px; color: var(--color-text-tertiary); text-align: center;">无查询结果</div>
                        </div>
                    </div>
                </div>`;
            contentMain.innerHTML = html;
            renderJSON(currentJSONData);
            // 节点规模显示 + 大文档提示（超过阈值建议文本模式）
            const nodeCount = currentJsonTree ? currentJsonTree.countNodes() : 0;
            const countEl = document.getElementById('json-node-count');
            if (countEl) countEl.textContent = '节点 ' + nodeCount;
            if (nodeCount > JSON_TREE_NOTICE_NODE_LIMIT) {
                const notice = document.createElement('div');
                notice.style.cssText = 'padding:6px 10px; color:#9a6700; background:#fff8c5; border-bottom:1px solid #eaeef2; font-size:12px;';
                notice.appendChild(document.createTextNode('⚠ 文档较大（' + nodeCount + ' 个节点），展开全部可能较慢；'));
                const switchBtn = document.createElement('button');
                switchBtn.className = 'btn btn-sm json-btn';
                switchBtn.textContent = '切换到文本模式';
                switchBtn.addEventListener('click', () => enterEditMode(false, text));
                notice.appendChild(switchBtn);
                const containerEl = document.getElementById('json-container');
                if (containerEl) containerEl.prepend(notice);
            }
            // 事件委托：整棵树只挂一个 click 监听（旧版每个节点挂 1~2 个监听器）
            const jsonTreeContainer = document.getElementById('json-tree-container');
            if (jsonTreeContainer) {
                jsonTreeContainer.addEventListener('click', function (e) {
                    const nodeElement = e.target.closest('.jsontree_node, .jsontree_load-more');
                    if (!nodeElement || !currentJsonTree) return;
                    // 「加载更多」占位行：按页继续物化子节点
                    if (nodeElement.__isLoadMore) {
                        const owner = nodeElement.__jsonNode;
                        if (owner) owner.loadMore();
                        return;
                    }
                    const nodeObj = nodeElement.__jsonNode;
                    if (!nodeObj) return;
                    if (e.altKey) {
                        nodeObj.toggleMarked();
                        return;
                    }
                    if (e.shiftKey) {
                        document.getSelection().removeAllRanges();
                        showNotification('JSON 路径：' + getJSONPathFromNode(nodeElement), 'info', 4000);
                        return;
                    }
                    // 点击 label / show-more 展开折叠（Ctrl/Cmd 递归展开）
                    const toggleTarget = e.target.closest('.jsontree_label, .jsontree_show-more');
                    if (toggleTarget && nodeObj.isComplex) {
                        nodeObj.toggle(e.ctrlKey || e.metaKey);
                    }
                    // 原有行为：把 JSONPath 写入输入框并复制到剪贴板
                    const jsonPath = getJSONPathFromNode(nodeElement);
                    if (jsonPath) {
                        const input = document.getElementById('jsonpath-input');
                        if (input) {
                            input.value = jsonPath;
                            input.select();
                        }
                        copyTextToClipboard(jsonPath).then(() => {
                            const btn = document.getElementById('jsonpath-btn');
                            if (btn) {
                                btn.textContent = '已复制';
                                btn.style.color = 'red';
                                setTimeout(() => {
                                    btn.textContent = '匹配';
                                    btn.style.color = 'var(--color-text)';
                                }, 600);
                            }
                        }).catch(err => {
                            console.error('复制失败:', err);
                            showNotification('✗ 复制失败', 'error');
                        });
                    }
                });
            }
        }

        function renderJSON(data) {
            const container = document.getElementById('json-tree-container');
            container.innerHTML = '';
            currentJsonTree = jsonTree.create(data, container);
            // 新树创建：复位分片展开忙碌标志（旧树的展开已随 destroy 取消）
            jsonExpandBusy = false;
            // 默认折叠到 2 级：旧版打开即「展开全部」是卡顿主因（调研 §2.1），
            // 懒加载树下按层级展示即可见全部顶层结构，深层按需展开。
            jsonTreeCollapseToLevel(2);
        }

        async function jsonTreeExpandAll() {
            if (!currentJsonTree || jsonExpandBusy) return;
            const tree = currentJsonTree;
            const total = tree.countNodes();
            const statusEl = document.getElementById('json-expand-status');
            if (total > JSON_EXPAND_ALL_NODE_LIMIT) {
                // 大文档：rAF 分片展开，避免一次性建几十万 DOM 卡死页面（调研 §4 方案 A.2）
                jsonExpandBusy = true;
                if (statusEl) {
                    statusEl.textContent = '正在展开 ' + total + ' 个节点…';
                    statusEl.style.display = 'inline';
                }
                try {
                    await tree.expandAllAsync(8);
                } finally {
                    jsonExpandBusy = false;
                    if (statusEl) {
                        statusEl.textContent = '';
                        statusEl.style.display = 'none';
                    }
                }
            } else {
                tree.expand();
            }
        }

        function jsonTreeCollapseAll() {
            if (!currentJsonTree) return;
            // 取消进行中的分片展开，否则展开会在折叠完成后继续回填
            currentJsonTree.cancelExpandAll();
            currentJsonTree.collapse();
        }

        function jsonTreeCollapseToLevel(level) {
            if (!currentJsonTree) return;
            // 下拉框占位项（value=""）不触发折叠
            const targetLevel = Number(level);
            if (!Number.isFinite(targetLevel) || targetLevel < 1) return;
            currentJsonTree.cancelExpandAll();
            // 懒加载树：expandToDepth 只物化目标层级以内的节点（旧版先全展开再折叠，
            // 等于强制全量建 DOM，是「一级/二级」按钮也卡的原因）；库内带物化预算兜底
            currentJsonTree.expandToDepth(targetLevel);
            updateActiveButton(level);
        }

        function clearJsonHighlight() {
            document.querySelectorAll('.jsontree_highlight').forEach(el => {
                el.classList.remove('jsontree_highlight');
            });
        }

        function jsonPathQuery() {
            const input = document.getElementById('jsonpath-input');
            const expr = input.value.trim();
            const resultList = document.getElementById('json-result-list');
            const resultCount = document.getElementById('json-result-count');
            const panel = document.getElementById('json-result-panel');
            if (!expr) {
                clearJsonHighlight();
                resultList.innerHTML = '<div style="padding: 20px; color: var(--color-text-tertiary); text-align: center;">请输入JSONPath表达式</div>';
                resultCount.textContent = '';
                panel.classList.remove('show');
                panel.classList.remove('result-shadow-left');
                return;
            }
            try {
                clearJsonHighlight();
                const results = jsonpath.nodes(currentJSONData, expr);
                jsonPathResultMatches = results.map(r => ({
                    value: r.value,
                    path: r.path,
                    displayPath: jsonpath.stringify(r.path)
                }));
                displayJsonResults(jsonPathResultMatches);
                highlightJsonResults(jsonPathResultMatches);
                panel.classList.add('show');
                panel.classList.add('result-shadow-left');
            } catch (e) {
                console.error('JSONPath查询失败:', e);
                resultList.innerHTML = `<div style="color:#cf222e; padding: 10px;">❌ JSONPath错误: ${escapeHtml(e.message)}</div>`;
                resultCount.textContent = '';
                panel.classList.add('show');
                panel.classList.remove('result-shadow-left');
            }
        }

        function displayJsonResults(results) {
            const resultList = document.getElementById('json-result-list');
            const resultCount = document.getElementById('json-result-count');
            resultList.innerHTML = '';
            resultCount.textContent = `匹配 ${results.length} 个结果`;
            if (results.length === 0) {
                resultList.innerHTML = '<div style="padding: 20px 8px; color: var(--color-text-tertiary); text-align: center;">没有匹配结果</div>';
                return;
            }
            results.forEach((result, idx) => {
                const div = document.createElement('div');
                div.className = 'json-result-item';
                const pathStr = result.displayPath || (Array.isArray(result.path) ? result.path.join(DOT) : result.path);
                div.innerHTML = `<div class="path">${escapeHtml(pathStr)}</div>
                    <pre class="value">${escapeHtml(JSON.stringify(result.value, null, 2))}</pre>`;
                div.onclick = () => jumpToJsonMatch(idx);
                resultList.appendChild(div);
            });
        }

        function highlightJsonResults(results) {
            // 只展开命中路径的祖先（旧版先全量展开整棵树，大文档必卡）
            results.forEach(result => {
                const node = findJsonNodeByPath(result.path);
                if (node) {
                    node.classList.add('jsontree_highlight');
                    expandJsonParentNodes(node);
                }
            });
        }

        function findJsonNodeByPath(jsonPath) {
            if (!currentJsonTree || !currentJsonTree.rootNode) return null;
            let pointer = [];
            if (Array.isArray(jsonPath)) {
                pointer = jsonPath.filter(p => p !== '$');
            } else if (typeof jsonPath === 'string') {
                const regex = /\[(['"])(.*?)\1\]|\['([^']+)'\]|\[(")([^"]+)\2\]|(\w+)/g;
                let match;
                while ((match = regex.exec(jsonPath)) !== null) {
                    const key = match[2] || match[3] || match[5] || match[6];
                    if (key && key !== '$') {
                        pointer.push(key);
                    }
                }
            }
            let currentNode = currentJsonTree.rootNode;
            let foundNode = null;
            for (let i = 0; i < pointer.length; i++) {
                const key = pointer[i];
                if (!currentNode || !currentNode.isComplex) {
                    break;
                }
                // 懒加载树：按需物化该层子节点（loadAll 保证索引/键全部可查）
                const childList = currentNode.ensureChildren(true);
                const child = childList.find(n => {
                    if (n.label === key) return true;
                    if (n.name === key) return true;
                    if (n.key === key) return true;
                    if (String(n.label) === String(key)) return true;
                    if (String(n.name) === String(key)) return true;
                    if (String(n.key) === String(key)) return true;
                    return false;
                });
                if (child) {
                    currentNode = child;
                    foundNode = child;
                } else {
                    return null;
                }
            }
            if (foundNode && foundNode.el) {
                return foundNode.el;
            }
            return null;
        }

        function expandJsonParentNodes(nodeElement) {
            // 沿 parent 链逐层展开（旧版每层做一次全树搜索，还调用一个永远匹配不到
            // 任何元素的 fixTreeDisplay——已随死代码一并删除）
            const nodeObj = findJsonNodeObjectByElement(nodeElement);
            if (!nodeObj) return;
            let parent = nodeObj.parent;
            while (parent) {
                parent.expand();
                parent = parent.parent;
            }
        }

        function jumpToJsonMatch(index) {
            if (index < 0 || index >= jsonPathResultMatches.length || !jsonPathResultMatches[index]) return;
            clearJsonHighlight();
            const result = jsonPathResultMatches[index];
            const node = findJsonNodeByPath(result.path);
            if (node) {
                node.classList.add('jsontree_highlight');
                expandJsonParentNodes(node);
                node.scrollIntoView({ behavior: 'smooth', block: 'center' });
                const originalBg = node.style.background;
                node.style.transition = 'background 0.3s';
                node.style.background = '#ffeb3b';
                setTimeout(() => {
                    node.style.background = originalBg;
                }, 600);
            }
        }

    // 兼容层：原 main 全局入口
    window.getJSONPathFromNode = getJSONPathFromNode;
    window.findJsonNodeObjectByElement = findJsonNodeObjectByElement;
    window.destroyJSONPage = destroyJSONPage;
    window.renderJSONFile = renderJSONFile;
    window.renderJSON = renderJSON;
    window.jsonTreeExpandAll = jsonTreeExpandAll;
    window.jsonTreeCollapseAll = jsonTreeCollapseAll;
    window.jsonTreeCollapseToLevel = jsonTreeCollapseToLevel;
    window.clearJsonHighlight = clearJsonHighlight;
    window.jsonPathQuery = jsonPathQuery;
    window.displayJsonResults = displayJsonResults;
    window.highlightJsonResults = highlightJsonResults;
    window.findJsonNodeByPath = findJsonNodeByPath;
    window.expandJsonParentNodes = expandJsonParentNodes;
    window.jumpToJsonMatch = jumpToJsonMatch;

    window.MdJsonViewer = { open: renderJSONFile, destroy: destroyJSONPage };
})();
