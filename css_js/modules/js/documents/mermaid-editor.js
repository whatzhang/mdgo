/**
 * mermaid-editor.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdMermaidEditor 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        async function destroyMermaid() {
            if (monacoEditorMermaid) {
                disposeEditor(monacoEditorMermaid);
                monacoEditorMermaid = null;
            }
            // 清除预览和错误显示
            if (previewElMermaid) {
                previewElMermaid.innerHTML = '';
                previewElMermaid.className = '';
                previewElMermaid.style.transform = '';
            }
            if (errorDisplayMermaid) {
                errorDisplayMermaid.innerHTML = '';
                errorDisplayMermaid.classList.remove('active');
            }
            // 重置状态变量
            zoomLevelMermaid = 100;
            isMermaidFileDisplay = false;
            inlineMmdCtrl.setEnabled(false);
        }

        async function renderMermaidFile(fileText = '') {
            isMermaidFileDisplay = false;
            await switchToView(mermaidAppContainer);
            const toolbarLeft = mermaidAppContainer.querySelector("#mermaid-toolbar-left");
            const demo = mermaidAppContainer.querySelector("#demo-btn-mmd");
            if (fileText) {
                if (toolbarLeft) toolbarLeft.style.display = "none";
                isMermaidFileDisplay = true;
                inlineMmdCtrl.setEnabled(true);
                if(demo) demo.style.display = "flex";
            } else {
                if (toolbarLeft) toolbarLeft.style.display = "flex";
                if(demo) demo.style.display = "none";
            }
            const resizer = document.querySelector("#mermaid-resizer");
            if (isMermaidFileDisplay) {
                if (resizer) resizer.style.display = "none";
                if (fileText) {
                    const type = typeNamesMermaid.find((t) => t.codeKey === fileText.split("\n")[0].trim());
                    if (type) {
                        hiddenTabBtnMermaid(type);
                    } else {
                        defaultTabBtnMermaid();
                    }
                }
                await initmonacoEditorMermaidDeal(fileText);
            } else {
                if (resizer) resizer.style.display = "flex";
                defaultTabBtnMermaid();
                await initmonacoEditorMermaidDeal(defaultCodesMermaid.all);
            }
            mermaidDisplayEditor();
        }

        function defaultTabBtnMermaid() {
            tabBtnsMermaid.forEach((t) => {
                t.classList.remove("display-none");
                t.classList.remove("mermaid-active");
                if (t.dataset.type === "all") {
                    t.classList.add("mermaid-active");
                }
            });
        }

        function hiddenTabBtnMermaid(type) {
            tabBtnsMermaid.forEach((t) => {
                if (t.dataset.type === type.name) {
                    if (t.classList.contains("display-none")) {
                        t.classList.remove("display-none");
                    }
                    if (!t.classList.contains("mermaid-active")) {
                        t.classList.add("mermaid-active");
                    }
                } else {
                    t.classList.remove("mermaid-active");
                    t.classList.add("display-none");

                }
            });
        }

        async function initmonacoEditorMermaidDeal(fileText) {
            if (!monacoEditorMermaid) {
                await initmonacoEditorMermaid(fileText);
            } else {
                monacoEditorMermaid.setValue(fileText);
            }
        }

        async function initmonacoEditorMermaid(fileText = '') {
            initMonacoEditor().then(() => {
                monaco.languages.register({ id: "mermaid" });
                monaco.languages.setMonarchTokensProvider("mermaid", {
                    keywords: [
                        "graph",
                        "flowchart",
                        "sequenceDiagram",
                        "classDiagram",
                        "stateDiagram",
                        "stateDiagram-v2",
                        "gantt",
                        "erDiagram",
                        "journey",
                        "gitGraph",
                        "mindmap",
                        "pie",
                        "timeline",
                        "kanban",
                        "quadrantChart",
                        "sankey-beta",
                        "xychart-beta",
                        "block-beta",
                        "architecture-beta",
                        "packet-beta",
                        "TD",
                        "TB",
                        "BT",
                        "RL",
                        "LR",
                        "subgraph",
                        "end",
                        "section",
                        "title",
                        "dateFormat",
                        "participant",
                        "actor",
                        "note",
                        "loop",
                        "alt",
                        "else",
                        "opt",
                        "par",
                        "and",
                        "rect",
                        "activate",
                        "deactivate",
                        "class",
                        "state",
                        "commit",
                        "branch",
                        "checkout",
                        "merge",
                        "root",
                        "columns",
                        "group",
                        "service",
                        "beta",
                    ],
                    typeKeywords: ["int", "string", "date", "float", "boolean", "PK", "FK"],
                    symbols: /[=><!~?:&|+\-*\/\^%#]+/,
                    tokenizer: {
                        root: [
                            [/%%.*/, "comment"],
                            [/\/\*/, "comment", "@comment"],
                            [/"[^"]*"/, "string"],
                            [/'[^']*'/, "string"],
                            [/\[[^\]]*\]/, "string"],
                            [/\{[^\}]*\}/, "type.identifier"],
                            [/\([\(\w].*?\)/, "string"],
                            [/\b(TD|TB|BT|RL|LR)\b/, "keyword"],
                            [/[A-Z][A-Z_0-9]*\b/, "keyword"],
                            [/-->.*|->>.*/, "tag"],
                            [/::.*/, "tag"],
                            [/\d+/, "number"],
                            [
                                /[a-zA-Z_]\w*/,
                                { cases: { "@keywords": "keyword", "@typeKeywords": "type", "@default": "variable" } },
                            ],
                        ],
                        comment: [
                            [/[^/*]+/, "comment"],
                            [/\*\//, "comment", "@pop"],
                            [/[/*]/, "comment"],
                        ],
                    },
                });
                monaco.languages.setLanguageConfiguration("mermaid", {
                    comments: { lineComment: "%%", blockComment: ["/*", "*/"] },
                    brackets: [
                        ["{", "}"],
                        ["[", "]"],
                        ["(", ")"],
                    ],
                    autoClosingPairs: [
                        { open: "{", close: "}" },
                        { open: "[", close: "]" },
                        { open: "(", close: ")" },
                        { open: '"', close: '"' },
                        { open: "'", close: "'" },
                    ],
                    surroundingPairs: [
                        { open: "{", close: "}" },
                        { open: "[", close: "]" },
                        { open: "(", close: ")" },
                        { open: '"', close: '"' },
                        { open: "'", close: "'" },
                    ],
                });
                monacoEditorMermaid = createMonacoEditor(document.getElementById("mermaid-monaco-container"), {
                    value: fileText || defaultCodesMermaid.all,
                    language: "mermaid",
                    minimap: { enabled: false },
                    lineNumbers: 'on',
                    lineNumbersMinChars: 5,
                    scrollbar: {
                        vertical: 'hidden',
                        horizontal: 'hidden',
                        scrollByPage: true
                    }
                });
                monacoEditorMermaid.onDidChangeModelContent(() => {
                    refreshInfoMermaid();
                    scheduleRenderMermaid();
                });
                monacoEditorMermaid.onDidChangeCursorPosition(refreshInfoMermaid);
                renderMermaidMermaid();
            });
        }

        function mermaidDisplayEditor() {
            if (isMermaidFileDisplay) {
                mermaidCodePanel.style.display = "none";
                renderBtnMermaid.textContent = "编辑";
            } else {
                mermaidCodePanel.style.display = "flex";
                renderBtnMermaid.textContent = "渲染";
            }
        }

        function refreshInfoMermaid() {
            const mMermaid = monacoEditorMermaid.getModel();
            if (mMermaid) {
                const pMermaid = monacoEditorMermaid.getPosition();
                statusLinesMermaid.textContent = "行 " + pMermaid.lineNumber + ", 列 " + pMermaid.column + "  " + mMermaid.getLineCount() + " 行";
            }
        }

        function setZoomMermaid(value) {
            zoomLevelMermaid = inlineMmdCtrl.setZoom(value);
            zoomLabelMermaid.textContent = zoomLevelMermaid + "%";
        }

        async function renderMermaidMermaid(e = null) {
            const resizer = document.querySelector("#mermaid-resizer");
            if (isMermaidFileDisplay && e) {
                if (renderBtnMermaid.textContent === "编辑") {
                    mermaidCodePanel.style.display = "flex";
                    monacoEditorMermaid.layout();
                    renderBtnMermaid.textContent = "渲染";
                    if (resizer) resizer.style.display = "flex";
                    setZoomMermaid(100);
                } else if (renderBtnMermaid.textContent === "渲染") {
                    mermaidCodePanel.style.display = "none";
                    renderBtnMermaid.textContent = "编辑";
                    if (resizer) resizer.style.display = "none";
                }
            }
            const code = monacoEditorMermaid ? monacoEditorMermaid.getValue().trim() : "";
            if (!code) {
                previewElMermaid.className = "mermaid-placeholder-msg";
                previewElMermaid.style.transform = "";
                previewElMermaid.innerHTML = "在左侧编辑器输入代码后点击「渲染」";
                errorDisplayMermaid.classList.remove("active");
                errorDisplayMermaid.innerHTML = "";
                setStatusMermaid("idle", "就绪");
                return;
            }
            setStatusMermaid("loading", "渲染中…");
            try {
                await mermaid.parse(code);
                const { svg } = await mermaid.render("mermaid_mmd_" + crypto.randomUUID(), code);
                previewElMermaid.className = "";
                previewElMermaid.innerHTML = svg;
                inlineMmdCtrl.setZoom(zoomLevelMermaid);
                errorDisplayMermaid.classList.remove("active");
                errorDisplayMermaid.innerHTML = "";
                setStatusMermaid("ok", "渲染成功");
            } catch (err) {
                const eMermaid = extractErrorMessageMermaid(err);
                previewElMermaid.className = "";
                previewElMermaid.style.transform = "";
                previewElMermaid.innerHTML = "";
                errorDisplayMermaid.innerHTML =
                    `<div class="mermaid-error-overlay">
                <div class="mermaid-error-box">
                    <div class="mermaid-error-header">
                        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" y1="8" x2="12" y2="12"/><line x1="12" y1="16" x2="12.01" y2="16"/>
                        </svg>
                        <h4>渲染出错</h4>
                    </div>
                    <div class="mermaid-error-body">
                        <pre>${escMermaid(eMermaid)}</pre>
                    </div>
                </div>
            </div>`;
                errorDisplayMermaid.classList.add("active");
                setStatusMermaid("error", "语法错误");
            }
        }

        function scheduleRenderMermaid() {
            clearTimeout(renderTimerMermaid);
            renderTimerMermaid = setTimeout(renderMermaidMermaid, 500);
        }

        function setStatusMermaid(sMermaid, tMermaid) {
            statusDotMermaid.className =
                "mermaid-status-dot" +
                (sMermaid === "error"
                    ? " mermaid-error"
                    : sMermaid === "idle"
                        ? " mermaid-idle"
                        : sMermaid === "loading"
                            ? " mermaid-loading"
                            : "");
            statusTextMermaid.textContent = tMermaid;
        }

        function escMermaid(sMermaid) {
            return sMermaid.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
        }

        function switchTypeMermaid(type) {
            tabBtnsMermaid.forEach((b) => b.classList.toggle("mermaid-active", b.dataset.type === type));
            if (monacoEditorMermaid && !isMermaidFileDisplay) {
                monacoEditorMermaid.setValue(defaultCodesMermaid[type] || "");
                monacoEditorMermaid.setScrollPosition({ scrollTop: 0, scrollLeft: 0 });
            }
            statusTypeMermaid.textContent = typeNamesMermaid.find((t) => t.name === type)?.label || type;
            renderMermaidMermaid();
        }

        function getSvgStringMermaid() {
            const svgEle = previewAreaMermaid.querySelector("svg");
            if (!svgEle) return null;
            // SVG 必须声明宽高
            const svgClone = svgEle.cloneNode(true);
            let width = svgClone.getAttribute("width");
            let height = svgClone.getAttribute("height");
            let viewBox = svgClone.getAttribute("viewBox");
            if (!width || !height) {
                if (viewBox) {
                    const viewBoxParts = viewBox.split(/\s+|,/).map(Number);
                    if (viewBoxParts.length === 4) {
                        width = width || String(viewBoxParts[2]);
                        height = height || String(viewBoxParts[3]);
                    }
                }
                if (!width || !height) {
                    const bbox = svgEle.getBBox();
                    width = String(bbox.width || 800);
                    height = String(bbox.height || 600);
                }
            }
            if (width) svgClone.setAttribute("width", width);
            if (height) svgClone.setAttribute("height", height);
            if (!viewBox && width && height) {
                svgClone.setAttribute("viewBox", `0 0 ${width} ${height}`);
            }
            return new XMLSerializer().serializeToString(svgClone);
        }

        async function exportAsMermaid(fmtMermaid) {
            exportMenuMermaid.classList.remove("mermaid-open");
            if (fmtMermaid === "code") {
                downloadBlob(new Blob([monacoEditorMermaid.getValue()], { type: "text/plain;charset=utf-8" }), "mermaid_code.mmd",);
                return;
            }
            const svgMermaid = getSvgStringMermaid();
            if (!svgMermaid) {
                showNotification("请先渲染图表", "warning");
                return;
            }
            if (fmtMermaid === "svg") {
                downloadBlob(new Blob([svgMermaid], { type: "image/svg+xml;charset=utf-8" }), "mermaid_chart.svg");
                return;
            }
            const img = new Image();
            img.onload = () => {
                const s = 4, c = document.createElement("canvas");
                // 使用实际尺寸而不是 naturalWidth/naturalHeight
                const actualWidth = img.width || img.naturalWidth || 800;
                const actualHeight = img.height || img.naturalHeight || 600;
                c.width = actualWidth * s;
                c.height = actualHeight * s;
                c.style.backgroundColor = "#fff";
                const x = c.getContext("2d");
                x.scale(s, s);
                if (fmtMermaid === "jpg" || fmtMermaid === "webp" || fmtMermaid === "png") {
                    x.fillStyle = "#fff";
                    x.fillRect(0, 0, actualWidth, actualHeight);
                }
                x.drawImage(img, 0, 0, actualWidth, actualHeight);
                const mMermaid = fmtMermaid === "jpg" ? "image/jpeg" : fmtMermaid === "webp" ? "image/webp" : "image/png";
                c.toBlob((bMermaid) => {
                    if (bMermaid) downloadBlob(bMermaid, "mermaid_chart." + fmtMermaid);
                }, mMermaid, 0.92,);
            };
            img.src = "data:image/svg+xml;utf8," + encodeURIComponent(svgMermaid);
        }

        async function loadSaveDirectoryTreeMermaid() {
            await renderDirectoryTree({
                container: saveDirectoryTreeMermaid,
                onSave: doSaveToFolder,
                getDefaultFileName: () => 'untitled.mmd',
                getContent: () => monacoEditorMermaid.getValue(),
                closeMenu: () => saveMenuMermaid.classList.remove("mermaid-open")
            });
        }

        function handleMermaidTabClick(e) {
            switchTypeMermaid(e.currentTarget.dataset.type);
        }

        function handleMermaidExportItemClick(e) {
            exportAsMermaid(e.currentTarget.dataset.format);
        }

        function handleMermaidZoomInClick() {
            setZoomMermaid(zoomLevelMermaid + 10);
        }

        function handleMermaidZoomOutClick() {
            setZoomMermaid(zoomLevelMermaid - 10);
        }

        function handleMermaidZoomResetClick() {
            setZoomMermaid(100);
        }

        function handleMermaidExportToggleClick(e) {
            e.stopPropagation();
            exportMenuMermaid.classList.toggle("mermaid-open");
        }

        function handleMermaidCloseMenusClick(e) {
            // 全屏遮罩打开时不处理菜单关闭
            const fsOverlay = document.getElementById('mermaid-fullscreen-overlay');
            if (fsOverlay && fsOverlay.classList.contains('active')) return;
            if (!saveMenuMermaid.contains(e.target) &&
                !exportMenuMermaid.contains(e.target) &&
                !document.querySelector("#mermaid-save-toggle").contains(e.target) &&
                !document.querySelector("#mermaid-export-toggle").contains(e.target)) {
                saveMenuMermaid.classList.remove("mermaid-open");
                exportMenuMermaid.classList.remove("mermaid-open");
            }
        }

        async function handleMermaidSaveToggleClick(e) {
            e.stopPropagation();
            e.preventDefault();
            if (!monacoEditorMermaid || monacoEditorMermaid.getValue().trim() === '') {
                showNotification('请先输入内容', 'warning');
                return;
            }
            if (isMermaidFileDisplay && currentFileHandle) {
                const fileHandle = currentFileHandle;
                const content = monacoEditorMermaid.getValue();
                const saved = await saveExistFileContent(content, true, fileHandle);
                if (saved && typeof recordFileSaveOperation === 'function') {
                    recordFileSaveOperation(fileHandle, '', true);
                }
                return;
            }
            if (saveMenuMermaid.classList.contains("mermaid-open")) {
                saveMenuMermaid.classList.remove("mermaid-open");
            } else {
                saveMenuMermaid.classList.add("mermaid-open");
                await loadSaveDirectoryTreeMermaid();
            }
        }

        function openMermaidFullscreen(svgEle) {
            const overlay = document.getElementById('mermaid-fullscreen-overlay');
            const svgWrap = document.getElementById('mermaid-fullscreen-svg-wrap');
            if (!overlay || !svgWrap || !svgEle) return false;

            // 幂等保护：若已在全屏状态，先关闭清理，避免 keydown 监听器重复注册
            if (overlay.classList.contains('active')) {
                fsCloseOverlay();
            }

            // 克隆 SVG，保留原始 viewBox
            const svgClone = svgEle.cloneNode(true);
            if (!svgClone.getAttribute('viewBox')) {
                const bbox = svgEle.getBBox();
                svgClone.setAttribute('viewBox', `0 0 ${bbox.width || 800} ${bbox.height || 600}`);
            }
            // 移除固定宽高，让容器自适应
            svgClone.removeAttribute('width');
            svgClone.removeAttribute('height');

            svgWrap.innerHTML = '';
            svgWrap.appendChild(svgClone);
            // 激活或复用全屏控制器
            if (fullscreenCtrl) {
                fullscreenCtrl.setTarget(svgClone);
                fullscreenCtrl.setEnabled(true);
                fullscreenCtrl.reset();
            }
            fsSetZoom(100);
            overlay.classList.add('active');
            document.addEventListener('keydown', mermaidEscHandler);
            return true;
        }

        function attachMermaidViewButton(container) {
            if (!container) return;
            if (!container.querySelector('.mermaid-view-btn')) {
                const btn = document.createElement('button');
                btn.className = 'mermaid-view-btn';
                btn.innerHTML = `<svg width="12" height="12" fill="currentColor" x="0px" y="0px" viewBox="0 0 256 256" xml:space="preserve">
    <path d="M256,229.484l-81.427-81.427c9.903-14.981,15.679-32.917,15.679-52.181C190.253,43.562,147.691,1,95.376,1
        S0.5,43.562,0.5,95.876s42.562,94.876,94.876,94.876c19.521,0,37.683-5.929,52.783-16.077L229.484,256L256,229.484z M20.5,95.876
        C20.5,54.589,54.089,21,95.376,21c41.287,0,74.876,33.589,74.876,74.876c0,41.287-33.59,74.876-74.876,74.876
        C54.089,170.753,20.5,137.163,20.5,95.876z"/>
    </svg>`;
                btn.addEventListener('click', (e) => {
                    e.stopPropagation();
                    openMermaidFullscreen(container.querySelector('svg'));
                });
                container.appendChild(btn);
            }
            if (!container.querySelector('.mermaid-view-btn copy')) {
                const btn = document.createElement('button');
                btn.className = 'mermaid-view-btn copy';
                btn.innerHTML = `<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path></svg>`;
                btn.addEventListener('click', async (e) => {
                    e.stopPropagation();
                    try {
                        const raw = container.dataset.raw;
                        const code = decodeURIComponent(raw);
                        await copyTextToClipboard(code)
                        showNotification('复制成功!', 'success');
                    } catch (err) {
                        console.error('复制代码失败:', err);
                        showNotification('复制失败!', 'error');
                    }
                });
                container.appendChild(btn);
            }
        }

        function fsSetZoom(level) {
            if (!fullscreenCtrl) return;
            fullscreenCtrl.setZoom(level);
            const label = document.getElementById('mermaid-fs-zoom-label');
            const zoomIn = document.getElementById('mermaid-fs-zoom-in');
            const zoomOut = document.getElementById('mermaid-fs-zoom-out');
            const zoom = fullscreenCtrl.getZoom();
            if (label) label.textContent = zoom + '%';
            if (zoomIn) zoomIn.disabled = zoom >= 300;
            if (zoomOut) zoomOut.disabled = zoom <= 25;
            // 同步 pan-mode class（控制光标样式）
            const sw = document.getElementById('mermaid-fullscreen-svg-wrap');
            if (sw) {
                sw.classList.toggle('pan-mode', zoom > 100);
            }
        }

        function fsZoomIn() { fsSetZoom((fullscreenCtrl ? fullscreenCtrl.getZoom() : 100) + 10); }
        function fsZoomOut() { fsSetZoom((fullscreenCtrl ? fullscreenCtrl.getZoom() : 100) - 10); }
        function fsZoomReset() { fsSetZoom(100); }

        async function handleMermaidFullscreenToggleClick(e) {
            e.stopPropagation();
            const overlay = document.getElementById('mermaid-fullscreen-overlay');
            if (!overlay) return;

            if (overlay.classList.contains('active')) {
                fsCloseOverlay();
                return;
            }
            // 获取当前渲染的 SVG
            const svgEle = previewAreaMermaid.querySelector('svg');
            if (!svgEle) {
                showNotification('请先渲染图表', 'warning');
                return;
            }
            await openMermaidFullscreen(svgEle);
        }

        function fsZoomOut() { fsSetZoom((fullscreenCtrl ? fullscreenCtrl.getZoom() : 100) - 10); }
        function fsZoomReset() { fsSetZoom(100); }

        async function handleMermaidFullscreenToggleClick(e) {
            e.stopPropagation();
            const overlay = document.getElementById('mermaid-fullscreen-overlay');
            if (!overlay) return;

            if (overlay.classList.contains('active')) {
                fsCloseOverlay();
                return;
            }
            // 获取当前渲染的 SVG
            const svgEle = previewAreaMermaid.querySelector('svg');
            if (!svgEle) {
                showNotification('请先渲染图表', 'warning');
                return;
            }
            await openMermaidFullscreen(svgEle);
        }

        function fsZoomReset() { fsSetZoom(100); }

        async function handleMermaidFullscreenToggleClick(e) {
            e.stopPropagation();
            const overlay = document.getElementById('mermaid-fullscreen-overlay');
            if (!overlay) return;

            if (overlay.classList.contains('active')) {
                fsCloseOverlay();
                return;
            }
            // 获取当前渲染的 SVG
            const svgEle = previewAreaMermaid.querySelector('svg');
            if (!svgEle) {
                showNotification('请先渲染图表', 'warning');
                return;
            }
            await openMermaidFullscreen(svgEle);
        }

        async function handleMermaidFullscreenToggleClick(e) {
            e.stopPropagation();
            const overlay = document.getElementById('mermaid-fullscreen-overlay');
            if (!overlay) return;

            if (overlay.classList.contains('active')) {
                fsCloseOverlay();
                return;
            }
            // 获取当前渲染的 SVG
            const svgEle = previewAreaMermaid.querySelector('svg');
            if (!svgEle) {
                showNotification('请先渲染图表', 'warning');
                return;
            }
            await openMermaidFullscreen(svgEle);
        }

        function initMermaidEventListeners() {
            if (mermaidEventsInitialized) return;
            tabBtnsMermaid.forEach((t) => t.addEventListener("click", handleMermaidTabClick));
            document.addEventListener("click", handleMermaidCloseMenusClick);
            document.querySelectorAll(".mermaid-dropdown-item").forEach((iMermaid) => iMermaid.addEventListener("click", handleMermaidExportItemClick));
            document.querySelector("#mermaid-render-btn").addEventListener("click", (e) => renderMermaidMermaid(e));
            document.querySelector("#mermaid-zoom-in").addEventListener("click", handleMermaidZoomInClick);
            document.querySelector("#mermaid-zoom-out").addEventListener("click", handleMermaidZoomOutClick);
            document.querySelector("#mermaid-zoom-reset").addEventListener("click", handleMermaidZoomResetClick);
            document.querySelector("#mermaid-export-toggle").addEventListener("click", handleMermaidExportToggleClick);
            document.querySelector("#mermaid-save-toggle").addEventListener("click", handleMermaidSaveToggleClick);
            document.querySelector("#mermaid-fullscreen-toggle").addEventListener("click", handleMermaidFullscreenToggleClick);
            // 全屏缩放按钮事件（只绑定一次）
            const fsZoomInBtn = document.getElementById('mermaid-fs-zoom-in');
            const fsZoomOutBtn = document.getElementById('mermaid-fs-zoom-out');
            const fsZoomResetBtn = document.getElementById('mermaid-fs-zoom-reset');
            if (fsZoomInBtn) fsZoomInBtn.addEventListener('click', fsZoomIn);
            if (fsZoomOutBtn) fsZoomOutBtn.addEventListener('click', fsZoomOut);
            if (fsZoomResetBtn) fsZoomResetBtn.addEventListener('click', fsZoomReset);
            // 全屏拖拽缩放控制器
            const fsSvgWrap = document.getElementById('mermaid-fullscreen-svg-wrap');
            if (fsSvgWrap && !fullscreenCtrl) {
                fullscreenCtrl = createPanZoomController({
                    target: null,          // 打开全屏时 setTarget
                    container: fsSvgWrap,
                    initialZoom: 100,
                    panOnlyZoomed: true,
                    onZoomChange(zoom) {
                        const label = document.getElementById('mermaid-fs-zoom-label');
                        const zoomIn = document.getElementById('mermaid-fs-zoom-in');
                        const zoomOut = document.getElementById('mermaid-fs-zoom-out');
                        if (label) label.textContent = zoom + '%';
                        if (zoomIn) zoomIn.disabled = zoom >= 300;
                        if (zoomOut) zoomOut.disabled = zoom <= 25;
                        fsSvgWrap.classList.toggle('pan-mode', zoom > 100);
                    },
                });
                fullscreenCtrl.setEnabled(false); // 初始禁用，打开全屏时启用
            }
            // 全屏关闭按钮事件（只绑定一次）
            const fsCloseBtn = document.getElementById('mermaid-fullscreen-close-btn');
            if (fsCloseBtn) fsCloseBtn.addEventListener('click', (e) => { e.stopPropagation(); fsCloseOverlay(); });
            mermaidEventsInitialized = true;
        }

        function mermaidEscHandler(e) {
            if (e.key === 'Escape') {
                const o = document.getElementById('mermaid-fullscreen-overlay');
                if (o && o.classList.contains('active')) {
                    fsCloseOverlay();
                }
            }
        }

    // 兼容层：拆分前这些函数是 main 的全局函数，保留原入口避免回归
    window.destroyMermaid = destroyMermaid;
    window.renderMermaidFile = renderMermaidFile;
    window.defaultTabBtnMermaid = defaultTabBtnMermaid;
    window.hiddenTabBtnMermaid = hiddenTabBtnMermaid;
    window.initmonacoEditorMermaidDeal = initmonacoEditorMermaidDeal;
    window.initmonacoEditorMermaid = initmonacoEditorMermaid;
    window.mermaidDisplayEditor = mermaidDisplayEditor;
    window.refreshInfoMermaid = refreshInfoMermaid;
    window.setZoomMermaid = setZoomMermaid;
    window.renderMermaidMermaid = renderMermaidMermaid;
    window.scheduleRenderMermaid = scheduleRenderMermaid;
    window.setStatusMermaid = setStatusMermaid;
    window.escMermaid = escMermaid;
    window.switchTypeMermaid = switchTypeMermaid;
    window.getSvgStringMermaid = getSvgStringMermaid;
    window.exportAsMermaid = exportAsMermaid;
    window.loadSaveDirectoryTreeMermaid = loadSaveDirectoryTreeMermaid;
    window.handleMermaidTabClick = handleMermaidTabClick;
    window.handleMermaidExportItemClick = handleMermaidExportItemClick;
    window.handleMermaidZoomInClick = handleMermaidZoomInClick;
    window.handleMermaidZoomOutClick = handleMermaidZoomOutClick;
    window.handleMermaidZoomResetClick = handleMermaidZoomResetClick;
    window.handleMermaidExportToggleClick = handleMermaidExportToggleClick;
    window.handleMermaidCloseMenusClick = handleMermaidCloseMenusClick;
    window.handleMermaidSaveToggleClick = handleMermaidSaveToggleClick;
    window.openMermaidFullscreen = openMermaidFullscreen;
    window.attachMermaidViewButton = attachMermaidViewButton;
    window.fsSetZoom = fsSetZoom;
    window.fsZoomIn = fsZoomIn;
    window.fsZoomOut = fsZoomOut;
    window.fsZoomReset = fsZoomReset;
    window.handleMermaidFullscreenToggleClick = handleMermaidFullscreenToggleClick;
    window.initMermaidEventListeners = initMermaidEventListeners;
    window.mermaidEscHandler = mermaidEscHandler;

    // 原 main.html 在脚本末尾直接调用；迁移后由模块在 DOM 就绪时初始化
    initMermaidEventListeners();

    window.MdMermaidEditor = { open: renderMermaidFile, destroy: destroyMermaid };
})();
