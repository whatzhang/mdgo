/**
 * ============================================================
 * panzoom.js —— 通用拖拽缩放控制器
 *
 * 由 main.html 抽出：滚轮缩放（以鼠标位置为中心）、拖拽平移、缩放上下限、
 * 启用/禁用、目标切换和事件清理。
 * 通过 window.createPanZoomController 暴露给 main.html、canvas.js、mermaid-editor.js。
 * ============================================================
 */
(function () {
    'use strict';

    /**
     * 创建一个拖拽缩放控制器
     * @param {Object} opts
     * @param {HTMLElement} opts.target        - 应用 transform 的元素
     * @param {HTMLElement} opts.container     - 捕获鼠标/滚轮事件的容器
     * @param {number}  [opts.initialZoom=100] - 初始缩放百分比
     * @param {number}  [opts.minZoom=25]      - 最小缩放
     * @param {number}  [opts.maxZoom=300]     - 最大缩放
     * @param {number}  [opts.zoomStep=10]     - 按钮点击缩放步进
     * @param {number}  [opts.wheelStep=5]     - 滚轮缩放步进
     * @param {boolean} [opts.panOnlyZoomed=true] - 仅在 >100% 时启用拖拽
     * @param {Function}[opts.onZoomChange]    - 缩放变化回调(zoom)
     * @returns {{ setZoom, getZoom, zoomIn, zoomOut, reset, setPan, setTarget, destroy }}
     */
    function createPanZoomController(opts) {
        const {
            target: initialTarget,
            container,
            initialZoom = 100,
            minZoom = 25,
            maxZoom = 300,
            zoomStep = 10,
            wheelStep = 5,
            panOnlyZoomed = true,
            onZoomChange = null,
        } = opts;

        let target = initialTarget;
        let zoom = initialZoom;
        let panX = 0, panY = 0;
        let isDragging = false;
        let dragStartX = 0, dragStartY = 0;
        let panStartX = 0, panStartY = 0;
        let destroyed = false;
        let enabled = true;
        function setEnabled(v) { enabled = v; }
        function isEnabled() { return enabled; }
        function applyTransform() {
            if (destroyed || !target) return;
            const scale = zoom / 100;
            target.style.transform = `translate(${panX}px,${panY}px) scale(${scale})`;
            target.style.transformOrigin = '0 0';
        }
        function setZoom(value) {
            if (destroyed) return;
            zoom = Math.max(minZoom, Math.min(maxZoom, value));
            if (!panOnlyZoomed || zoom <= 100) {
                panX = 0;
                panY = 0;
            }
            applyTransform();
            if (onZoomChange) onZoomChange(zoom);
            return zoom;
        }
        function getZoom() { return zoom; }
        function zoomIn() { setZoom(zoom + zoomStep); }
        function zoomOut() { setZoom(zoom - zoomStep); }
        function reset() { setZoom(initialZoom); }
        /** 直接设置平移偏移（px，相对 container 原点；初始居中/程序化定位用） */
        function setPan(x, y) {
            if (destroyed) return;
            panX = x;
            panY = y;
            applyTransform();
        }
        function setTarget(newTarget) {
            target = newTarget;
            if (target) applyTransform();
        }
        // ── 拖拽事件 ──
        function onMouseDown(e) {
            if (!enabled) return;
            if (e.button !== 0) return;
            if (panOnlyZoomed && zoom <= 100) return;
            isDragging = true;
            dragStartX = e.clientX;
            dragStartY = e.clientY;
            panStartX = panX;
            panStartY = panY;
            if (target) target.style.transition = 'none';
            if (container) container.classList.add('dragging');
            e.preventDefault();
        }
        function onMouseMove(e) {
            if (!isDragging) return;
            panX = panStartX + (e.clientX - dragStartX);
            panY = panStartY + (e.clientY - dragStartY);
            applyTransform();
            e.preventDefault();
        }
        function onMouseUp() {
            if (!isDragging) return;
            isDragging = false;
            if (target) target.style.transition = '';
            if (container) container.classList.remove('dragging');
        }
        // ── 滚轮缩放（以鼠标位置为中心） ──
        function onWheel(e) {
            if (destroyed || !enabled || !container) return;
            e.preventDefault();
            // 鼠标在容器内的坐标
            const rect = container.getBoundingClientRect();
            const mx = e.clientX - rect.left;
            const my = e.clientY - rect.top;
            // 缩放前的世界坐标
            const oldScale = zoom / 100;
            const worldX = (mx - panX) / oldScale;
            const worldY = (my - panY) / oldScale;
            // 计算新缩放值
            const delta = e.deltaY > 0 ? -wheelStep : wheelStep;
            const newZoom = Math.max(minZoom, Math.min(maxZoom, zoom + delta));
            if (newZoom === zoom) return;
            const newScale = newZoom / 100;
            zoom = newZoom;
            // 调整 pan 使鼠标下的世界坐标保持不变
            panX = mx - worldX * newScale;
            panY = my - worldY * newScale;
            // panOnlyZoomed 模式：缩放到 100% 或以下时重置位置
            if (panOnlyZoomed && zoom <= 100) {
                panX = 0;
                panY = 0;
            }
            applyTransform();
            if (onZoomChange) onZoomChange(zoom);
        }
        // ── 绑定事件 ──
        if (container) {
            container.addEventListener('mousedown', onMouseDown);
            container.addEventListener('wheel', onWheel, { passive: false });
        }
        // mousemove/mouseup 绑定在 document 上，确保移出容器仍能跟踪
        document.addEventListener('mousemove', onMouseMove);
        document.addEventListener('mouseup', onMouseUp);
        // 初始化 transform
        applyTransform();
        // ── 销毁 ──
        function destroy() {
            destroyed = true;
            if (container) {
                container.removeEventListener('mousedown', onMouseDown);
                container.removeEventListener('wheel', onWheel);
            }
            document.removeEventListener('mousemove', onMouseMove);
            document.removeEventListener('mouseup', onMouseUp);
            target = null;
        }
        return { setZoom, getZoom, zoomIn, zoomOut, reset, setPan, setTarget, setEnabled, isEnabled, destroy };
    }

    window.createPanZoomController = createPanZoomController;
})();
