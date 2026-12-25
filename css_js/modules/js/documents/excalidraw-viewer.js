/**
 * excalidraw-viewer.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdExcalidrawViewer 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        async function renderExcalidrawStaticPreview(text, contentDiv) {
            const lib = window.ExcalidrawLib;
            if (!lib || !contentDiv) return;
            try {
                const raw = JSON.parse(text);
                const data = raw && typeof raw === 'object' ? raw : {};
                const appState = data.appState || {};
                let restored = null;
                try {
                    restored = lib.restore
                        ? lib.restore({ elements: data.elements || [], appState, files: data.files || {} }, null)
                        : null;
                } catch (e) {
                    console.warn('Excalidraw restore 失败，使用原始 elements:', e);
                    restored = null;
                }
                const elements = (restored && restored.elements) || data.elements || [];
                const files = (restored && restored.files) || data.files || {};
                const svg = await lib.exportToSvg({
                    elements,
                    appState: {
                        exportBackground: false,
                        viewBackgroundColor: appState.viewBackgroundColor || '#ffffff',
                        exportPadding: 8,
                        exportScale: 1,
                    },
                    files,
                });
                if (!svg) throw new Error('导出 SVG 失败');
                // 使用 svg 自带的 viewBox（exportToSvg 会生成 "0 0 W H"），异常时用 getBBox 兜底
                const vb = svg.viewBox && svg.viewBox.baseVal;
                if (vb && vb.width > 0 && vb.height > 0) {
                    svg.setAttribute('viewBox', `${vb.x} ${vb.y} ${vb.width} ${vb.height}`);
                } else {
                    let bbox = null;
                    try { bbox = svg.getBBox(); } catch (e) { /* ignore */ }
                    if (bbox && bbox.width > 0 && bbox.height > 0) {
                        const pad = 8;
                        svg.setAttribute('viewBox', `${bbox.x - pad} ${bbox.y - pad} ${bbox.width + pad * 2} ${bbox.height + pad * 2}`);
                    }
                }
                svg.setAttribute('preserveAspectRatio', 'xMidYMid meet');
                svg.removeAttribute('width');
                svg.removeAttribute('height');
                svg.style.width = '100%';
                svg.style.height = '100%';
                svg.style.display = 'block';
                contentDiv.innerHTML = '';
                contentDiv.appendChild(svg);
            } catch (e) {
                console.error('Excalidraw 静态预览渲染失败:', e);
                contentDiv.innerHTML = `<div style="display:flex;align-items:center;justify-content:center;width:100%;height:100%;color:#cf222e;font-size:12px;">无法加载文件！</div>`;
            }
        }

        async function renderExcalidrawFile(text, contentDiv) {
            let excalidrawData;
            try {
                excalidrawData = JSON.parse(text);
            } catch (e) {
                contentDiv.innerHTML = '<div style="color:#cf222e; padding:20px;">无效的 Excalidraw 格式: ' + escapeHtml(e.message) + '</div>';
                return;
            }
            contentDiv.innerHTML = `<div id="excalidraw-container" style="display: flex;justify-content: center;align-items: center;width:100%;height:100%;"></div>`;
            const container = contentDiv.querySelector('#excalidraw-container') || document.getElementById('excalidraw-container');
            if (!container) return;
            await renderExcalidrawElement(container, excalidrawData);
        }

        async function renderEmbeddedExcalidraw(container, excalidrawData) {
            const Excalidraw = window.ExcalidrawLib && window.ExcalidrawLib.Excalidraw;
            if (!Excalidraw || !container) return false;
            // 卸载旧 React root（防止重建时内存泄漏）
            if (container._reactRoot) {
                try { container._reactRoot.unmount(); } catch (e) { /* 忽略 */ }
                container._reactRoot = null;
            }
            // 断开旧的 ResizeObserver（容器重建/重渲染时避免监听泄漏）
            if (container.__excalidrawResizeObserver) {
                try { container.__excalidrawResizeObserver.disconnect(); } catch (e) { /* 忽略 */ }
                container.__excalidrawResizeObserver = null;
            }
            let root = ReactDOM.createRoot(container);
            container._reactRoot = root;
            root.render(
                React.createElement(Excalidraw, {
                    excalidrawAPI: (api) => {
                        container.__excalidrawAPI = api;
                        setTimeout(() => {
                            if (api) {
                                api.scrollToContent(excalidrawData.elements, {
                                    fitToViewport: true,
                                    viewportZoomFactor: 0.9,
                                });
                            }
                        }, 100);
                    },
                    initialData: {
                        elements: excalidrawData.elements || [],
                        appState: {
                            viewBackgroundColor: excalidrawData.appState ? excalidrawData.appState.viewBackgroundColor : "#ffffff",
                            readOnly: true,
                            zoom: { value: 1 },
                            activeTool: {
                                type: "hand"
                            }
                        },
                        files: excalidrawData.files || {}
                    },
                    zenModeEnabled: true,
                    viewModeEnabled: true,
                    UIOptions: {
                        canvasActions: {
                            export: false,
                            clearCanvas: false,
                            saveAsImage: false,
                            toggleTheme: false,
                            loadScene: false,
                            help: false,
                            changeViewBackgroundColor: false,
                            theme: false,
                            saveToActiveFile: false,
                            mainMenu: false,
                        },
                        tools: {
                            selection: false,
                            rectangle: false,
                            diamond: false,
                            ellipse: false,
                            arrow: false,
                            line: false,
                            freedraw: false,
                            text: false,
                            image: false,
                            eraser: false,
                            hand: false,
                        },
                    },
                    renderTopLeftUI: null,
                    renderTopRightUI: null
                })
            );
            // 节点缩放时图像自适应：容器尺寸变化后重新 fitToViewport。
            // 关键：scrollToContent 的 fit 缩放依赖 Excalidraw 内部 state 的宽高（由它自己的
            // ResizeObserver 测量更新），本观察器注册更早，同一帧先触发时 state 还是旧尺寸，
            // 立即 fit 会用过期尺寸算出过小的缩放导致图像变得特别小。
            // 因此用防抖延迟调用，确保其内部已更新到最新容器尺寸后再 fit。
            let refitTimer = null;
            const refitEmbeddedExcalidraw = () => {
                if (refitTimer) clearTimeout(refitTimer);
                refitTimer = setTimeout(() => {
                    const api = container.__excalidrawAPI;
                    if (!api || !container.isConnected) return;
                    const w = container.clientWidth, h = container.clientHeight;
                    if (w > 0 && h > 0) {
                        api.scrollToContent(excalidrawData.elements, {
                            fitToViewport: true,
                            viewportZoomFactor: 0.95,
                        });
                    }
                }, 80);
            };
            try {
                const ro = new ResizeObserver(refitEmbeddedExcalidraw);
                ro.observe(container);
                container.__excalidrawResizeObserver = ro;
            } catch (e) { /* ResizeObserver 不可用时忽略 */ }
            setTimeout(() => {
                const appMenuTop = document.querySelector('.App-menu.App-menu_top');
                if (appMenuTop) appMenuTop.remove();
                const island = document.querySelector('.App-bottom-bar');
                if (island) island.remove();
                const footer = document.querySelector('.excalidraw-footer');
                if (footer) footer.style.display = 'none';
                const footerBar = document.querySelector('.App-menu_bottom');
                if (footerBar) footerBar.style.display = 'none';
                const appMenuTopLeft = document.querySelector('.App-menu_top__left');
                if (appMenuTopLeft) appMenuTopLeft.style.display = 'none';
                // canvas 节点内嵌只读预览：彻底惰性化（不允许任何平移/缩放/交互），
                if (container.closest('svg.canvas-svg')) {
                    container.classList.add('excalidraw-readonly');
                }
            }, 200);
        }

        function renderExcalidrawElement(container, excalidrawData) {
            const data = {
                elements: excalidrawData.elements || [],
                appState: {
                    viewBackgroundColor: excalidrawData.appState ? excalidrawData.appState.viewBackgroundColor : "#ffffff",
                    zoom: { value: 1 },
                    activeTool: {
                        type: "hand"
                    }
                },
                files: excalidrawData.files || {}
            }
            const { Excalidraw, serializeAsJSON, restore, exportToBlob } = window.ExcalidrawLib;
            if (!Excalidraw || !container) return false;
            rootExcalidraw = ReactDOM.createRoot(container);
            rootExcalidraw.render(
                React.createElement(Excalidraw, {
                    langCode: "zh-CN",
                    excalidrawAPI: (api) => {
                        excalidrawAPI = api;
                        setTimeout(() => {
                            if (api) {
                                api.scrollToContent(excalidrawData.elements, {
                                    fitToViewport: true,
                                    viewportZoomFactor: 0.9,
                                });
                            }
                        }, 100);
                    },
                    initialData: data,
                    uiOptions: {
                        welcomeScreen: false,
                        saveFileButton: false,
                        loadButton: false,
                        exportButton: false
                    }
                })
            );
            setTimeout(() => {
                window.addEventListener('keydown', handleBBSaveShortcutNoCreate, true);
                const menuBtn = container.querySelector(".dropdown-menu-button.main-menu-trigger.zen-mode-transition");
                if (menuBtn) {
                    menuBtn.setAttribute("showPanel", "no");
                    menuBtn.removeEventListener("click", handleBBMenuClick);
                    menuBtn.addEventListener("click", handleBBMenuClick);
                }
            }, 200);
        }

        async function openWhiteboard() {
            await switchToView(contentCommonContainer);
            const { Excalidraw, serializeAsJSON, restore, exportToBlob } = window.ExcalidrawLib;
            if (!Excalidraw || !contentCommonContainer) return false;
            rootExcalidraw = ReactDOM.createRoot(contentCommonContainer);
            rootExcalidraw.render(
                React.createElement(Excalidraw, {
                    langCode: "zh-CN",
                    initialData: { elements: [] },
                    uiOptions: {
                        welcomeScreen: false,
                    },
                    excalidrawAPI: (api) => {
                        excalidrawAPI = api;
                    }
                })
            );
            changeExcalidrawToolBtn(contentCommonContainer);
        }

        function changeExcalidrawToolBtn(container) {
            setTimeout(() => {
                window.addEventListener('keydown', handleBBSaveShortcut, true);
                const menuBtn = container.querySelector(".dropdown-menu-button.main-menu-trigger.zen-mode-transition");
                if (menuBtn) {
                    menuBtn.setAttribute("showPanel", "yes");
                    menuBtn.removeEventListener("click", handleBBMenuClick);
                    menuBtn.addEventListener("click", handleBBMenuClick);
                }
                const hintViewer = document.querySelector('.HintViewer');
                if (hintViewer) hintViewer.style.display = 'none';
            }, 200);
        }

        function handleBBSaveShortcut(e) {
            if ((e.ctrlKey || e.metaKey) && e.code === 'KeyS') {
                e.preventDefault();
                e.stopImmediatePropagation();
                saveWhiteboardChoosePath().catch(err => {
                    console.error('保存画布失败', err);
                    showNotification('✗ 保存画布失败: ' + err.message, 'error');
                });
            }
        }

        async function saveWhiteboardChoosePath() {
            if (!excalidrawAPI) return;
            const elements = excalidrawAPI.getSceneElements();
            const appState = excalidrawAPI.getAppState();
            const files = excalidrawAPI.getFiles();
            currentWhiteboardContent = window.ExcalidrawLib.serializeAsJSON(elements, appState, files, "local");
            await showWhiteboardSaveModal();
        }

        async function showWhiteboardSaveModal() {
            await showSaveModal({
                title: '保存白板文件',
                getDefaultFileName: () => 'untitled.excalidraw',
                getContent: () => currentWhiteboardContent,
                onSave: doSaveToFolder
            });
        }

        function handleBBSaveShortcutNoCreate(e) {
            if ((e.ctrlKey || e.metaKey) && e.code === 'KeyS') {
                e.preventDefault();
                e.stopImmediatePropagation();
                saveWhiteboardNoChoosePath().catch(err => {
                    console.error('保存白板失败', err);
                    showNotification('✗ 保存白板失败: ' + err.message, 'error');
                });
            }
        }

        async function saveWhiteboardNoChoosePath() {
            const fileHandle = currentFileHandle;
            if (!fileHandle) return;
            const elements = excalidrawAPI.getSceneElements();
            const appState = excalidrawAPI.getAppState();
            const files = excalidrawAPI.getFiles();
            const sceneJSON = window.ExcalidrawLib.serializeAsJSON(elements, appState, files, "local");
            const saved = await saveExistFileContent(sceneJSON, true, fileHandle);
            if (saved && typeof recordFileSaveOperation === 'function') {
                recordFileSaveOperation(fileHandle, '', true);
            }
        }

        /** 当前白板的最新完整序列化内容；用于库外文档“另存入文档库”的当前缓冲快照。 */
        function getSerializedScene() {
            if (!excalidrawAPI || !window.ExcalidrawLib) return null;
            try {
                const elements = excalidrawAPI.getSceneElements();
                const appState = excalidrawAPI.getAppState();
                const files = excalidrawAPI.getFiles();
                return window.ExcalidrawLib.serializeAsJSON(elements, appState, files, "local");
            } catch (e) {
                console.warn('[excalidraw] 序列化当前白板失败:', e);
                return null;
            }
        }

        async function destroyExcalidraw() {
            if (rootExcalidraw) {
                await rootExcalidraw.unmount();
                rootExcalidraw = null;
                excalidrawAPI = null;
                currentWhiteboardContent = '';
                document.removeEventListener("click", handleBBMenuClick);
                window.removeEventListener('keydown', handleBBSaveShortcut, true);
                window.removeEventListener('keydown', handleBBSaveShortcutNoCreate, true);
            }
            contentCommonContainer.innerHTML = '';
        }

    // 兼容层：原 main 全局入口
    window.renderExcalidrawStaticPreview = renderExcalidrawStaticPreview;
    window.renderExcalidrawFile = renderExcalidrawFile;
    window.renderEmbeddedExcalidraw = renderEmbeddedExcalidraw;
    window.renderExcalidrawElement = renderExcalidrawElement;
    window.openWhiteboard = openWhiteboard;
    window.changeExcalidrawToolBtn = changeExcalidrawToolBtn;
    window.handleBBSaveShortcut = handleBBSaveShortcut;
    window.saveWhiteboardChoosePath = saveWhiteboardChoosePath;
    window.showWhiteboardSaveModal = showWhiteboardSaveModal;
    window.handleBBSaveShortcutNoCreate = handleBBSaveShortcutNoCreate;
    window.saveWhiteboardNoChoosePath = saveWhiteboardNoChoosePath;
    window.destroyExcalidraw = destroyExcalidraw;

    window.MdExcalidrawViewer = { open: openWhiteboard, destroy: destroyExcalidraw, getSerializedScene: getSerializedScene };
})();
