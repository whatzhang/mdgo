/**
 * image-viewer.js —— 从 main.html 拆出的独立功能模块。
 *
 * 设计：IIFE 封装实现；通过 window.MdImageViewer 暴露窄接口；
 * 同时保留原全局函数名作为兼容层（旧调用点/内联 onclick 无需改动）。
 */
(function () {
    'use strict';

        function showImageModal(imgSrc, nextEnable = false, originUrl = null) {
            // 隐藏散落分页按钮（但保留 photoLayoutDirPath 供图片路径解析用）
            const pager = document.getElementById('photo-scatter-pager');
            const pagerDisplay = pager ? pager.style.display : 'none';
            if (pager) pager.style.display = 'none';
            // 保存当前 photoLayoutDirPath，后续图片路径解析需要用到
            const currentPhotoDirPath = photoLayoutDirPath;

            const modal = document.createElement('div');
            modal.style.cssText = `position: fixed;top: 0;left: 0;width: 100%;height: 100%; background: rgba(15, 23, 42, 0.42);backdrop-filter: blur(4px);-webkit-backdrop-filter: blur(4px);display: flex;justify-content: center;align-items: center; z-index: 10000;cursor: pointer;opacity: 0;transition: opacity 0.03s ease;`;
            const containerDiv = document.createElement('div');
            containerDiv.style.cssText = `width: 90%; height: 90%; overflow: hidden;`;
            const container = document.createElementNS("http://www.w3.org/2000/svg", "svg");
            container.style.cssText = `width: 100%; height: 100%; cursor: grab;`;
            containerDiv.appendChild(container);
            modal.appendChild(containerDiv);
            document.body.appendChild(modal);
            const g = d3.select(container).append('g');
            let bgRect = null;
            const image = g.append('image').attr('href', imgSrc);

            const zoom = d3.zoom()
                .scaleExtent([0.1, 10])
                .on('zoom', (event) => {
                    g.attr('transform', event.transform);
                });
            d3.select(container).call(zoom);
            let initialTransform;
            const actualImg = new Image();
            // 渲染图片函数（用于初始加载和切换图片时调用）
            const renderImage = async (imgUrl) => {
                const fullUrl = await photoLoadFromLocal(imgUrl, false, currentPhotoDirPath);
                actualImg.src = fullUrl;
            };
            actualImg.onload = () => {
                if (modalClosed) return;
                setTimeout(() => {
                    if (modalClosed) return;
                    const imgWidth = actualImg.width;
                    const imgHeight = actualImg.height;
                    const containerWidth = containerDiv.clientWidth || window.innerWidth * 0.9;
                    const containerHeight = containerDiv.clientHeight || window.innerHeight * 0.9;
                    container.setAttribute('width', containerWidth);
                    container.setAttribute('height', containerHeight);
                    image.attr('width', imgWidth).attr('height', imgHeight).attr('href', actualImg.src);
                    // 在图片下方添加白色背景矩形，解决透明白底图片背景色问题
                    if (bgRect) bgRect.remove();
                    bgRect = g.insert('rect', 'image')
                        .attr('width', imgWidth)
                        .attr('height', imgHeight)
                        .attr('fill', '#ffffff')
                        .attr('rx', 2)
                        .attr('ry', 2);
                    const maxScale = Math.min(containerWidth / imgWidth, containerHeight / imgHeight);
                    const initialScale = maxScale * 0.9;
                    const translateX = (containerWidth - imgWidth * initialScale) / 2;
                    const translateY = (containerHeight - imgHeight * initialScale) / 2;
                    initialTransform = d3.zoomIdentity.translate(translateX, translateY).scale(initialScale);
                    d3.select(container).call(zoom.transform, initialTransform);
                    modal.style.opacity = '1';
                }, 10);
            };
            let currentUrl = originUrl || imgSrc;
            // 首次加载也用 photoLoadFromLocal 转换
            photoLoadFromLocal(currentUrl, false, currentPhotoDirPath).then(src => {
                actualImg.src = src;
            });
            const controls = document.createElement('div');
            controls.className = 'image-controls';
            controls.innerHTML = `
                <button class="image-btn" id="zoom-in" title="放大">
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor">
                        <path d="M19 13h-6v6h-2v-6H5v-2h6V5h2v6h6v2z"/>
                    </svg>
                </button>
                <button class="image-btn" id="zoom-out" title="缩小">
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor">
                        <path d="M19 13H5v-2h14v2z"/>
                    </svg>
                </button>
                <button class="image-btn reset" id="zoom-reset" title="重置">
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor">
                        <path d="M12 5V1L7 6l5 5V7c3.31 0 6 2.69 6 6s-2.69 6-6 6-6-2.69-6-6H4c0 4.42 3.58 8 8 8s8-3.58 8-8-3.58-8-8-8z"/>
                    </svg>
                </button>
                ${!nextEnable ? '' : `
                <button class="image-btn" id="last-image" title="上一张图片">
                    <svg viewBox="0 0 24 24" width="22" height="22" fill="currentColor">
                        <path d="M15 18l-6-6 6-6v12z"/>
                    </svg>
                </button>
                <button class="image-btn" id="next-image" title="下一张图片">
                    <svg viewBox="0 0 24 24" width="22" height="22" fill="currentColor">
                        <path d="M9 18l6-6-6-6v12z"/>
                    </svg>
                </button>`}
                `;
            modal.appendChild(controls);
            let modalClosed = false;
            const resetZoom = () => {
                if (modalClosed) return;
                setTimeout(() => {
                    const imgWidth = actualImg.width;
                    const imgHeight = actualImg.height;
                    const containerWidth = containerDiv.clientWidth || window.innerWidth * 0.9;
                    const containerHeight = containerDiv.clientHeight || window.innerHeight * 0.9;
                    container.setAttribute('width', containerWidth);
                    container.setAttribute('height', containerHeight);
                    const maxScale = Math.min(containerWidth / imgWidth, containerHeight / imgHeight);
                    const initialScale = maxScale * 0.7;
                    const translateX = (containerWidth - imgWidth * initialScale) / 2;
                    const translateY = (containerHeight - imgHeight * initialScale) / 2;
                    initialTransform = d3.zoomIdentity.translate(translateX, translateY).scale(initialScale);
                    d3.select(container).transition().duration(300).call(zoom.transform, initialTransform);
                }, 10);
            };
            controls.querySelector('#zoom-in').onclick = (e) => {
                e.stopPropagation();
                d3.select(container).transition().duration(300).call(zoom.scaleBy, 1.3);
            };
            controls.querySelector('#zoom-out').onclick = (e) => {
                e.stopPropagation();
                d3.select(container).transition().duration(300).call(zoom.scaleBy, 1 / 1.3);
            };
            controls.querySelector('#zoom-reset').onclick = (e) => {
                e.stopPropagation();
                resetZoom();
            };
            // 切换到上一张/下一张图片的公共方法
            const switchToPrevImage = () => {
                if (isEmpty(currentPhotoDirData)) return;
                for (let i = 0; i < currentPhotoDirData.length; i++) {
                    if (currentPhotoDirData[i].url === currentUrl) {
                        if (i === 0) { showNotification('已经是第一张图片', 'warning', 1000); return; }
                        currentUrl = currentPhotoDirData[i - 1].url;
                        renderImage(currentUrl);
                        return;
                    }
                }
                showNotification('没有上一张图片', 'warning', 1000);
            };
            const switchToNextImage = () => {
                if (isEmpty(currentPhotoDirData)) return;
                for (let i = 0; i < currentPhotoDirData.length; i++) {
                    if (currentPhotoDirData[i].url === currentUrl) {
                        if (i === currentPhotoDirData.length - 1) { showNotification('已经是最后一张图片', 'warning', 1000); return; }
                        currentUrl = currentPhotoDirData[i + 1].url;
                        renderImage(currentUrl);
                        return;
                    }
                }
                showNotification('没有下一张图片', 'warning', 1000);
            };
            if (nextEnable) {
                controls.querySelector('#last-image').onclick = (e) => {
                    e.stopPropagation();
                    switchToPrevImage();
                };
                controls.querySelector('#next-image').onclick = (e) => {
                    e.stopPropagation();
                    switchToNextImage();
                };
            }
            const closeModal = () => {
                if (modalClosed) return;
                modalClosed = true;
                d3.select(container).on('.zoom', null);
                actualImg.src = '';
                modal.remove();
                document.removeEventListener('keydown', keydownHandler);
                // 恢复散落分页按钮
                if (pager) pager.style.display = pagerDisplay;
            };
            const keydownHandler = (e) => {
                if (e.key === 'Escape') closeModal();
                if (nextEnable) {
                    if (e.key === 'ArrowLeft') switchToPrevImage();
                    else if (e.key === 'ArrowRight') switchToNextImage();
                }
            };
            document.addEventListener('keydown', keydownHandler);
            modal.onclick = (e) => {
                if (e.target === modal || e.target === container) closeModal();
            };
        }

        async function renderImageFile(file) {
            cleanupObjectUrls();
            if (file.name.endsWith('.svg')) {
                const text = await file.text();
                contentMain.innerHTML = `
                    <div id="image-viewer-container" class="image-viewer-container" style="padding: 20px; position: relative; z-index: 10; width: 100%; height: 100%; box-sizing: border-box; overflow: auto;">
                        <div id="viewer-svg-wrapper" style="display: inline-block; transform-origin: 0 0;">
                            <div id="viewer-svg" class="svg-container" style="display: block;">
                                ${text}
                            </div>
                        </div>
                        ${_image_controls}
                    </div>`;
                setTimeout(() => fitSvgToScreen(), 50); // SVG初始自适应显示
            } else {
                const imageUrl = URL.createObjectURL(file);
                currentObjectUrls.push(imageUrl);
                contentMain.innerHTML = `
                    <div id="image-viewer-container" class="image-viewer-container">
                        <img id="viewer-image" class="image" src="${imageUrl}" style="display: block; margin: 0; transform-origin: 0 0; opacity: 0;" />
                        ${_image_controls}
                    </div>`;
                currentZoom = 1;
                currentTranslateX = 0;
                currentTranslateY = 0;
            }
            _cleanupImageListeners();
            const container = contentMain.querySelector('#viewer-image') || contentMain.querySelector('#viewer-svg-wrapper');
            const containerDiv = document.getElementById('image-viewer-container');
            if (container && containerDiv) {
                container.style.transition = 'none';
                container.addEventListener('wheel', _onImageWheel, { passive: false });
                container.addEventListener('dblclick', _onImageDblClick);
                container.addEventListener('mousedown', _onImageMouseDown);
                containerDiv.addEventListener('click', _onImageContainerClick);
            }
            const initialImg = document.getElementById('viewer-image');
            if (initialImg) {
                if (initialImg.complete && initialImg.naturalWidth > 0) {
                    requestAnimationFrame(_onImageInitialFit);
                } else {
                    initialImg.addEventListener('load', _onImageInitialFit);
                }
            }
            if (!_imageDragEventsInited) {
                _imageDragEventsInited = true;
                document.addEventListener('mousemove', _onImageMouseMove);
                document.addEventListener('mouseup', _onImageMouseUp);
                window.addEventListener('resize', _onImageResize);
            }
        }

        function _onImageResize() {
            if (document.getElementById('viewer-svg-wrapper')) {
                fitSvgToScreen();
            } else if (document.getElementById('viewer-image')) {
                fitImageToContainer();
            }
        }

        function _onImageInitialFit() {
            if (document.getElementById('viewer-image')) {
                fitImageToContainer();
                const img = document.getElementById('viewer-image');
                if (img) img.style.opacity = '1';
            }
        }

        function _onImageWheel(e) {
            e.preventDefault();
            const delta = e.deltaY > 0 ? -0.05 : 0.05;
            zoomImage(delta, e.clientX, e.clientY);
        }

        function _onImageDblClick(e) {
            e.preventDefault();
            zoomImage(0.5, e.clientX, e.clientY);
        }

        function _onImageMouseDown(e) {
            if (e.button !== 0) return;
            isDragging = true;
            dragStartX = e.clientX;
            dragStartY = e.clientY;
            dragTranslateX = currentTranslateX;
            dragTranslateY = currentTranslateY;
            const el = document.getElementById('viewer-image') || document.getElementById('viewer-svg-wrapper');
            if (el) el.style.cursor = 'grabbing';
            e.preventDefault();
        }

        function _onImageMouseMove(e) {
            if (!isDragging) return;
            const dx = e.clientX - dragStartX;
            const dy = e.clientY - dragStartY;
            currentTranslateX = dragTranslateX + dx;
            currentTranslateY = dragTranslateY + dy;
            const element = document.getElementById('viewer-image') || document.getElementById('viewer-svg-wrapper');
            if (element) {
                applyImageTransform(element);
            }
        }

        function _onImageMouseUp() {
            if (!isDragging) return;
            isDragging = false;
            const el = document.getElementById('viewer-image') || document.getElementById('viewer-svg-wrapper');
            if (el) { el.style.cursor = ''; el.classList.remove('dragging'); }
        }

        function _onImageContainerClick(e) {
            if (e.target === e.currentTarget) {
                e.preventDefault();
                resetZoom();
            }
        }

        function _cleanupImageListeners() {
            const oldImg = document.querySelector('#viewer-image');
            if (oldImg) {
                oldImg.removeEventListener('load', _onImageInitialFit);
            }
            const oldContainer = document.querySelector('#viewer-image') || document.querySelector('#viewer-svg-wrapper');
            if (oldContainer) {
                oldContainer.removeEventListener('wheel', _onImageWheel);
                oldContainer.removeEventListener('dblclick', _onImageDblClick);
                oldContainer.removeEventListener('mousedown', _onImageMouseDown);
            }
            const oldContainerDiv = document.getElementById('image-viewer-container');
            if (oldContainerDiv) {
                oldContainerDiv.removeEventListener('click', _onImageContainerClick);
            }
        }

        function photoClearCache() {
            for (const val of _photoWallCache.values()) {
                if (typeof val === 'string' && val.startsWith('blob:')) {
                    URL.revokeObjectURL(val);
                }
            }
            _photoWallCache.clear();
        }

        async function photoLoadForWall(url, relPath) {
            const cacheKey = relPath ? `${relPath}|${url}` : url;
            if (_photoWallCache.has(cacheKey)) return _photoWallCache.get(cacheKey);
            let src = null;
            if (isTauriVisit()) {
                const normalizedRootPath = normalizePath(currentRootPath);
                const localSrc = buildLocalImgSrc(url, normalizedRootPath, relPath);
                const absPath = joinPath(normalizedRootPath, localSrc);
                src = await readTauriFileAsBlobUrl(absPath);
            } else {
                src = await photoLoadFromLocal(url, false, relPath);
            }
            if (src) _photoWallCache.set(cacheKey, src);
            return src;
        }

        async function photoHandleResize() {
            if (photoResizeTimer) {
                clearTimeout(photoResizeTimer);
            }
            photoResizeTimer = setTimeout(async () => {
                if (photoCurrentLayout === 'scatter' && photoScatterPositions.size > 0) {
                    await photoRenderScatter(false, true, photoLayoutDirPath); // 跳过动画
                }
            }, PHOTO_RESIZE_DEBOUNCE_DELAY);
        }

        async function picLayoutDisplay(relPath) {
            if (!relPath) return;
            await switchToView(contentMain);
            contentMain.innerHTML = `
            <div class="photo-layout-container">
                <div class="photo-layout-tabs">
                    <button class="photo-tab active" onclick="photoSwitchLayout('masonry')">瀑布流</button>
                    <button class="photo-tab" onclick="photoSwitchLayout('scatter')">散落</button>
                </div>
                <div class="photo-main">
                    <!-- 瀑布流 -->
                    <div class="photo-layout active" id="photo-layout-masonry">
                        <div class="photo-masonry" id="photo-masonry-container"></div>
                        <div class="photo-pager" id="photo-masonry-pager"></div>
                    </div>
                    <!-- 散落 -->
                    <div class="photo-layout" id="photo-layout-scatter">
                        <div class="photo-scatter" id="photo-scatter-container"></div>
                    </div>
                </div>
            </div>`;
            const { dirHandle, dirParentHandle } = await getDirHandleByDirPath(relPath);
            currentPhotoDirHandle = dirHandle;
            photoLayoutDirPath = relPath;
            await getPhotoFromDirHandle(relPath);
            await photoRenderMasonry(true, relPath);
            photoRenderedLayouts['masonry'] = true;
            const dom = document.querySelector('.photo-main');
            bindImagePreview(dom, true);
            // 添加 resize 监听，侧边栏切换时重新计算散落位置
            window.addEventListener('resize', photoHandleResize);
        }

        async function picLayoutDestroy() {
            photoCurrentLayout = 'masonry';
            photoRenderedLayouts = {};
            currentPhotoDirHandle = null;
            currentPhotoDirData = [];
            photoScatterPositions.clear();
            photoMasonryPage = 0;
            photoScatterPage = 0;
            // 清理缓存（释放 blob URL）
            photoClearCache();
            // 移除分页器
            const pagerIds = ['photo-scatter-pager', 'photo-masonry-pager'];
            for (const id of pagerIds) {
                const el = document.getElementById(id);
                if (el) el.remove();
            }
            // 取消所有延时的定时器
            window.removeEventListener('resize', photoHandleResize);
            if (photoResizeTimer) {
                clearTimeout(photoResizeTimer);
                photoResizeTimer = null;
            }
            if (photoSwitchTimer) {
                clearTimeout(photoSwitchTimer);
                photoSwitchTimer = null;
            }
            photoLayoutDirPath = '';
            contentMain.innerHTML = '';
        }

        async function photoSwitchLayout(name, triggerEl) {
            if (photoSwitchTimer) return;
            const targetEl = triggerEl || event?.target;
            photoSwitchTimer = setTimeout(async () => {
                try {
                    document.querySelectorAll('.photo-layout').forEach(l => l.classList.remove('active'));
                    document.getElementById(`photo-layout-${name}`).classList.add('active');
                    document.querySelectorAll('.photo-tab').forEach(t => t.classList.remove('active'));
                    if (targetEl) targetEl.classList.add('active');
                    photoCurrentLayout = name;

                    // 显示/隐藏对应的分页按钮
                    const scatterPager = document.getElementById('photo-scatter-pager');
                    if (scatterPager) {
                        scatterPager.style.display = name === 'scatter' ? 'flex' : 'none';
                    }
                    const masonryPager = document.getElementById('photo-masonry-pager');
                    if (masonryPager) {
                        masonryPager.style.display = name === 'masonry' ? 'flex' : 'none';
                    }

                    // 懒加载：只有未渲染过才渲染
                    if (!photoRenderedLayouts[name]) {
                        if (name === 'masonry') await photoRenderMasonry(true, photoLayoutDirPath);
                        else if (name === 'scatter') await photoRenderScatter(true, false, photoLayoutDirPath);
                        photoRenderedLayouts[name] = true;
                    }
                } catch (e) {
                    console.error('布局渲染失败:', e);
                } finally {
                    photoSwitchTimer = null;
                }
            }, 100);
        }

        async function getPhotoFromDirHandle(relPath = '') {
            if (!currentPhotoDirHandle) {
                showNotification('✗ 目录不存在', 'error');
                return;
            }
            // 优先从 _scanData 缓存获取（O(n) 单次遍历），避免递归遍历文件系统
            const allFiles = getScanFileList();
            if (allFiles.length > 0) {
                const prefix = relPath ? relPath + SLASH : '';
                currentPhotoDirData = [];
                let id = 0;
                for (let i = 0; i < allFiles.length; i++) {
                    const f = allFiles[i];
                    if (f.path.startsWith(prefix) && isPicImage(f.ext)) {
                        currentPhotoDirData.push({ id: id++, title: f.name, url: f.path });
                    }
                }
            } else {
                // 降级：_scanData 缓存不可用时，走文件系统递归遍历
                const judgePic = (str) => {
                    return !isPicImage(getExt(str));
                };
                var fileList = await getCustomFileList(relPath, judgePic);
                currentPhotoDirData = fileList.map((h, i) => ({ id: i, title: h.nameFull, url: h.path }));
            }
        }

        async function photoRenderMasonry(isFirstPage = false, relPath = '') {
            const container = document.getElementById('photo-masonry-container');
            const totalPages = Math.ceil(currentPhotoDirData.length / PHOTO_MASONRY_PAGE_SIZE);
            const startIdx = photoMasonryPage * PHOTO_MASONRY_PAGE_SIZE;
            const endIdx = Math.min(startIdx + PHOTO_MASONRY_PAGE_SIZE, currentPhotoDirData.length);
            const pageData = currentPhotoDirData.slice(startIdx, endIdx);

            if (isFirstPage) {
                container.innerHTML = '';
                photoMasonryPage = 0;
            }

            container.innerHTML = '';

            // 先创建所有 DOM 元素（同步），再并行加载图片
            const items = [];
            for (const p of pageData) {
                const div = document.createElement('div');
                div.className = 'photo-masonry-item';

                const img = document.createElement('img');
                img.alt = p.title;
                img.decoding = 'async';
                // 图片加载完成后淡入显示
                img.onload = () => div.classList.add('loaded');
                img.onerror = () => div.classList.add('loaded');

                const caption = document.createElement('div');
                caption.className = 'photo-caption';
                caption.textContent = p.title;

                div.appendChild(img);
                div.appendChild(caption);
                container.appendChild(div);

                img.dataset.originUrl = p.url;
                items.push({ img, url: p.url });
            }

            // 并行分批加载图片（告别顺序 await，性能提升显著）
            const BATCH_SIZE = 6;
            for (let i = 0; i < items.length; i += BATCH_SIZE) {
                const batch = items.slice(i, i + BATCH_SIZE);
                await Promise.all(batch.map(item =>
                    photoLoadForWall(item.url, relPath).then(src => {
                        if (src) item.img.src = src;
                    })
                ));
            }

            // 渲染分页
            renderPhotoMasonryPager(startIdx + 1, endIdx, totalPages, currentPhotoDirData.length);
        }

        function renderPhotoMasonryPager(start, end, totalPages, totalCount) {
            let pager = document.getElementById('photo-masonry-pager');
            const currentPage = photoMasonryPage + 1;

            const newPager = pager.cloneNode(false);
            newPager.id = 'photo-masonry-pager';
            newPager.innerHTML = `
                <button class="photo-pager-btn" id="photo-masonry-prev" title="上一页" ${currentPage <= 1 ? 'disabled' : ''}>
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
                        <path d="M15 18l-6-6 6-6v12z"/>
                    </svg>
                </button>
                <span class="photo-pager-info">${start}-${end} / ${totalCount}</span>
                <button class="photo-pager-btn" id="photo-masonry-next" title="下一页" ${currentPage >= totalPages ? 'disabled' : ''}>
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
                        <path d="M9 18l6-6-6-6v12z"/>
                    </svg>
                </button>
            `;

            pager.parentNode.replaceChild(newPager, pager);

            const prevBtn = document.getElementById('photo-masonry-prev');
            const nextBtn = document.getElementById('photo-masonry-next');
            prevBtn.onclick = async () => {
                if (photoMasonryPage > 0) {
                    photoMasonryPage--;
                    await photoRenderMasonry(false, photoLayoutDirPath);
                }
            };
            nextBtn.onclick = async () => {
                const currentTotalPages = Math.ceil(currentPhotoDirData.length / PHOTO_MASONRY_PAGE_SIZE);
                if (photoMasonryPage < currentTotalPages - 1) {
                    photoMasonryPage++;
                    await photoRenderMasonry(false, photoLayoutDirPath);
                }
            };
        }

        async function photoLoadFromLocal(text, isAllFile = false, photoDirPath = '') {
            // isAllFile=true：全量文本替换 → 懒加载（零 I/O / 异步视口加载）
            // isAllFile=false：单张图片替换 → 现有逻辑
            if (isAllFile) {
                if (isTauriVisit()) {
                    return buildLazyTauriImg(text, true, photoDirPath); // 同步，零 I/O
                }
                return text;
            }
            // 单张图片路径：保持原有逻辑
            if (isTauriVisit()) return await buildTauriImg(text, false, photoDirPath);
            return text;
        }

        function photoComputeScatterPositions(count) {
            photoScatterPositions.clear();
            const padding = PHOTO_SCATTER_PADDING;
            const photoContainerW = contentMain.clientWidth - padding * 2 - PHOTO_SCATTER_EXTRA_WIDTH;
            const photoContainerH = contentMain.clientHeight - padding * 2;
            const positions = [];

            function checkOverlap(x, y, w, h) {
                const margin = PHOTO_SCATTER_COLLISION_MARGIN;
                return positions.some(pos =>
                    x < pos.x + pos.w + margin &&
                    x + w + margin > pos.x &&
                    y < pos.y + pos.h + margin &&
                    y + h + margin > pos.y
                );
            }

            for (let i = 0; i < count; i++) {
                const w = PHOTO_SCATTER_PHOTO_MIN_WIDTH + Math.random() * PHOTO_SCATTER_PHOTO_MAX_WIDTH_ADD;
                const h = w * (PHOTO_SCATTER_PHOTO_ASPECT_RATIO_MIN + Math.random() * PHOTO_SCATTER_PHOTO_ASPECT_RATIO_MAX_ADD);
                let x, y, attempts = 0;
                do {
                    x = Math.random() * (photoContainerW - w);
                    y = Math.random() * (photoContainerH - h);
                    attempts++;
                } while (checkOverlap(x, y, w, h) && attempts < PHOTO_SCATTER_COLLISION_ATTEMPTS);
                positions.push({ x, y, w, h });
                photoScatterPositions.set(i, { x, y, w, h, rotation: (Math.random() - 0.5) * PHOTO_SCATTER_ROTATION_RANGE });
            }
        }

        async function photoRenderScatter(isFirstPage = false, skipAnimation = false, relPath = '') {
            const container = document.getElementById('photo-scatter-container');
            const pageSize = PHOTO_SCATTER_PAGE_SIZE;
            const totalPages = Math.ceil(currentPhotoDirData.length / pageSize);

            // 重置页码
            if (isFirstPage) {
                photoScatterPage = 0;
            }

            const startIdx = photoScatterPage * pageSize;
            const endIdx = Math.min(startIdx + pageSize, currentPhotoDirData.length);
            const count = endIdx - startIdx;

            // 每次渲染都重新计算随机位置
            photoComputeScatterPositions(count);

            // 并行加载所有图片（利用 _photoWallCache 跨模式复用）
            const imageSrcs = await Promise.all(
                Array.from({ length: count }, (_, i) =>
                    photoLoadForWall(currentPhotoDirData[startIdx + i].url, relPath)
                )
            );

            const fragment = document.createDocumentFragment();
            for (let i = 0; i < count; i++) {
                const p = currentPhotoDirData[startIdx + i];
                const pos = photoScatterPositions.get(i);
                if (!pos) continue;
                const div = document.createElement('div');
                div.className = 'photo-scatter-item';
                // 使用 left/top 定位，hover 的 transform: scale 不会影响位置
                div.style.cssText = `
                    width: ${pos.w}px;
                    left: ${pos.x}px;
                    top: ${pos.y}px;
                    transform: rotate(${pos.rotation}deg);
                    z-index: ${i};
                    --fall-rotation: ${pos.rotation}deg;
                `;
                div.innerHTML = `
                    <img src="${imageSrcs[i]}" alt="${p.title}" decoding="async" data-origin-url="${p.url}">
                    <div class="photo-polaroid-text">${p.title}</div>
                `;
                // 添加落体动画
                const delay = i * PHOTO_SCATTER_ANIMATION_DELAY;
                div.style.animationDelay = `${delay}ms`;
                if (!skipAnimation) {
                    div.classList.add('animate-fall');
                }
                fragment.appendChild(div);
            }
            container.innerHTML = '';
            container.appendChild(fragment);
            container.style.height = contentMain.clientHeight + 'px';

            // 渲染分页按钮
            renderPhotoScatterPager(startIdx + 1, endIdx, totalPages, currentPhotoDirData.length);
        }

        function renderPhotoScatterPager(start, end, totalPages, totalCount) {
            let pager = document.getElementById('photo-scatter-pager');
            if (!pager) {
                pager = document.createElement('div');
                pager.id = 'photo-scatter-pager';
                pager.className = 'photo-pager';
                document.querySelector('.photo-layout-container').appendChild(pager);
            }
            const currentPage = photoScatterPage + 1;

            // 克隆节点以移除所有旧的事件监听器
            const newPager = pager.cloneNode(false);
            newPager.id = 'photo-scatter-pager';
            newPager.innerHTML = `
                <button class="photo-pager-btn" id="photo-scatter-prev" title="上一页" ${currentPage <= 1 ? 'disabled' : ''}>
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
                        <path d="M15 18l-6-6 6-6v12z"/>
                    </svg>
                </button>
                <span class="photo-pager-info">${start}-${end} / ${totalCount}</span>
                <button class="photo-pager-btn" id="photo-scatter-next" title="下一页" ${currentPage >= totalPages ? 'disabled' : ''}>
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
                        <path d="M9 18l6-6-6-6v12z"/>
                    </svg>
                </button>
            `;

            // 替换旧节点
            pager.parentNode.replaceChild(newPager, pager);

            // 绑定事件
            const prevBtn = document.getElementById('photo-scatter-prev');
            const nextBtn = document.getElementById('photo-scatter-next');
            prevBtn.onclick = async () => {
                if (photoScatterPage > 0) {
                    photoScatterPage--;
                    await photoRenderScatter(false, false, photoLayoutDirPath);
                }
            };
            nextBtn.onclick = async () => {
                // 重新计算 totalPages，避免闭包导致的陈旧值
                const currentTotalPages = Math.ceil(currentPhotoDirData.length / PHOTO_SCATTER_PAGE_SIZE);
                if (photoScatterPage < currentTotalPages - 1) {
                    photoScatterPage++;
                    await photoRenderScatter(false, false, photoLayoutDirPath);
                }
            };
        }

    // 兼容层：拆分前这些函数是 main 的全局函数，保留原入口避免回归
    window.showImageModal = showImageModal;
    window.renderImageFile = renderImageFile;
    window._onImageResize = _onImageResize;
    window._onImageInitialFit = _onImageInitialFit;
    window._onImageWheel = _onImageWheel;
    window._onImageDblClick = _onImageDblClick;
    window._onImageMouseDown = _onImageMouseDown;
    window._onImageMouseMove = _onImageMouseMove;
    window._onImageMouseUp = _onImageMouseUp;
    window._onImageContainerClick = _onImageContainerClick;
    window._cleanupImageListeners = _cleanupImageListeners;
    window.photoClearCache = photoClearCache;
    window.photoLoadForWall = photoLoadForWall;
    window.photoHandleResize = photoHandleResize;
    window.picLayoutDisplay = picLayoutDisplay;
    window.picLayoutDestroy = picLayoutDestroy;
    window.photoSwitchLayout = photoSwitchLayout;
    window.getPhotoFromDirHandle = getPhotoFromDirHandle;
    window.photoRenderMasonry = photoRenderMasonry;
    window.renderPhotoMasonryPager = renderPhotoMasonryPager;
    window.photoLoadFromLocal = photoLoadFromLocal;
    window.photoComputeScatterPositions = photoComputeScatterPositions;
    window.photoRenderScatter = photoRenderScatter;
    window.renderPhotoScatterPager = renderPhotoScatterPager;

    window.MdImageViewer = { show: showImageModal, openFile: renderImageFile, layout: picLayoutDisplay, destroy: picLayoutDestroy };
})();
