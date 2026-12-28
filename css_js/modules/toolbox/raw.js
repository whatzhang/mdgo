/**
 * 工具箱 · RAW 图片查看器（从 main.html 拆出）
 */
(function () {
    'use strict';

        function renderRawFile(file) {
            demoBtn.style.display = 'none';
            contentMain.innerHTML = `
                    <div class="raw-main" id="raw-main">
                        <div class="raw-dropzone" id="raw-dropzone">
                            <div>
                                <div class="raw-dropzone-icon">
                                    <svg width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.2">
                                        <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/>
                                    </svg>
                                </div>
                                <div class="raw-dropzone-title">拖放 RAW 文件到此处</div>
                                <div class="raw-dropzone-desc">或点击选择文件 · 所有处理均在浏览器本地完成 · 零上传</div>
                                <div class="raw-dropzone-formats">
                                    <span class="raw-fmt-tag">.ARW</span><span class="raw-fmt-tag">.RAW</span>
                                    <span class="raw-fmt-tag">.CR2</span><span class="raw-fmt-tag">.NEF</span>
                                    <span class="raw-fmt-tag">.DNG</span><span class="raw-fmt-tag">.ORF</span>
                                    <span class="raw-fmt-tag">.RAF</span><span class="raw-fmt-tag">.RW2</span>
                                    <span class="raw-fmt-tag">.PEF</span><span class="raw-fmt-tag">.SRF</span>
                                    <span class="raw-fmt-tag">.3FR</span><span class="raw-fmt-tag">.ERF</span>
                                </div>
                                <input type="file" id="raw-fileInput" accept=".arw,.raw,.cr2,.cr3,.nef,.dng,.orf,.raf,.rw2,.pef,.srf,.sr2,.3fr,.erf,.kdc,.dcr,.nrw,.srw,image/*">
                            </div>
                        </div>

                        <div class="raw-loading" id="raw-loading">
                            <div class="raw-spinner"></div>
                            <div class="raw-loading-text" id="raw-loading-text">正在解析文件…</div>
                        </div>

                        <div class="raw-result" id="raw-result">
                            <div class="raw-result-toolbar">
                                <div style="display:flex;align-items:center;gap:8px">
                                    <span class="raw-pill raw-accent" id="raw-pill-format">就绪</span>
                                    <span class="raw-pill" id="raw-pill-size"></span>
                                    <span class="raw-toolbar-badge" id="raw-result-dims"></span>
                                </div>
                                <div style="display:flex;gap:8px">
                                    <button class="btn btn-sm btn-primary" id="raw-btn-download">
                                        导出 JPEG
                                    </button>
                                    <button class="btn btn-sm btn-primary" id="raw-btn-reset">
                                        重新选择
                                    </button>
                                </div>
                            </div>

                            <div class="raw-image-card" id="raw-image-card">
                                <div class="raw-image-wrap">
                                    <img id="raw-preview-img" alt="RAW Preview">
                                    <div class="raw-image-badge" id="raw-image-badge"></div>
                                </div>
                            </div>

                            <div class="raw-meta-grid" id="raw-meta-grid"></div>
                        </div>
                    </div>
                `;

            (function () {
                'use strict';
                function rawHandleFile(file, isDashboard = true) {
                    const dropzone = document.getElementById('raw-dropzone');
                    const loading = document.getElementById('raw-loading');
                    const loadingText = document.getElementById('raw-loading-text');
                    const result = document.getElementById('raw-result');
                    const pillFormat = document.getElementById('raw-pill-format');
                    const pillSize = document.getElementById('raw-pill-size');
                    const resetBtn = document.getElementById('raw-btn-reset');
                    if (resetBtn) resetBtn.style.display = isDashboard ? 'block' : 'none';
                    if (!file) return;
                    const ext = file.name.split(DOT).pop().toLowerCase();
                    if (!RAW_FORMAT_MAP[ext]) {
                        rawShowError('不支持的文件格式', '请选择有效的 RAW 文件（.ARW, .CR2, .NEF, .DNG 等）');
                        return;
                    }
                    if (file.size > RAW_MAX_FILE_SIZE) {
                        rawShowError('文件过大', `文件大小超过限制（${RAW_MAX_FILE_SIZE / 1024 / 1024}MB）`);
                        return;
                    }
                    dropzone.classList.add('raw-hidden');
                    loading.classList.add('raw-show');
                    loadingText.textContent = '正在解析文件…';
                    result.classList.remove('raw-show');
                    const reader = new FileReader();
                    reader.onload = async (e) => {
                        try {
                            const buffer = e.target.result;
                            const parsed = mdgo.core.raw.parse(buffer);
                            if (!parsed.ok) {
                                throw new Error(parsed.error || '无法解析 TIFF 结构');
                            }
                            const { tags, meta, previews, littleEndian } = parsed;
                            // 更新 UI
                            pillFormat.textContent = RAW_FORMAT_MAP[ext] || ext.toUpperCase();
                            pillFormat.classList.add('raw-accent');
                            pillSize.textContent = mdgo.core.raw.formatSize(file.size);
                            // 显示结果
                            rawShowResult(file.name, meta, tags, previews, buffer, littleEndian);
                            loading.classList.remove('raw-show');
                            result.classList.add('raw-show');
                        } catch (err) {
                            console.error(err);
                            loading.classList.remove('raw-show');
                            rawShowError('解析失败', err.message);
                            dropzone.classList.remove('raw-hidden');
                        }
                    };
                    reader.onerror = () => {
                        loading.classList.remove('raw-show');
                        rawShowError('读取失败', '无法读取文件，请检查文件权限');
                        dropzone.classList.remove('raw-hidden');
                    };
                    reader.readAsArrayBuffer(file);
                }
                // EXIF 标签描述映射
                function rawShowResult(filename, meta, tags, previews, buffer, littleEndian) {
                    const dims = [];
                    if (meta.width) dims.push(meta.width);
                    if (meta.height) dims.push(meta.height);
                    const dimsDom = document.getElementById('raw-result-dims')
                    if (dims.length) {
                        dimsDom.style.display = 'block';
                        dimsDom.textContent = dims.join(' × ');
                    } else {
                        dimsDom.style.display = 'none'
                    }
                    // 元数据网格：与 Markdown 共用字段定义（RAW_META_GROUPS）
                    rawRenderMetaGrid(meta, document.getElementById('raw-meta-grid'));
                    // 预览图
                    const previewImg = document.getElementById('raw-preview-img');
                    const imageBadge = document.getElementById('raw-image-badge');
                    if (previews.length > 0) {
                        const preview = previews[0];
                        const jpegData = new Uint8Array(buffer, preview.offset, preview.length);
                        const blob = new Blob([jpegData], { type: 'image/jpeg' });
                        const url = URL.createObjectURL(blob);
                        currentObjectUrls.push(url);
                        previewImg.src = url;
                        imageBadge.textContent = `JPEG ${rawFormatSize(preview.length)}`;
                    } else {
                        previewImg.src = 'data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200"><rect fill="%231A1A1A" width="200" height="200"/><text x="100" y="100" text-anchor="middle" fill="%23666" font-size="14">无预览</text></svg>';
                        imageBadge.textContent = '无内嵌预览';
                    }
                    // 下载按钮（提取内嵌 JPEG 预览，不依赖已移除的 toImage 接口）
                    document.getElementById('raw-btn-download').onclick = () => {
                        if (previews.length > 0) {
                            const preview = previews[0];
                            const jpegData = new Uint8Array(buffer, preview.offset, preview.length);
                            const blob = new Blob([jpegData], { type: 'image/jpeg' });
                            downloadBlob(blob, filename.replace(/\.[^.]+$/, '_preview.jpg'));
                            showNotification('预览已下载', 'success');
                        } else {
                            showNotification('此文件不包含内嵌 JPEG 预览', 'warning');
                        }
                    };
                    // 重置按钮
                    document.getElementById('raw-btn-reset').onclick = () => {
                        document.getElementById('raw-dropzone').classList.remove('raw-hidden');
                        document.getElementById('raw-loading').classList.remove('raw-show');
                        document.getElementById('raw-result').classList.remove('raw-show');
                        document.getElementById('raw-pill-format').textContent = '就绪';
                        document.getElementById('raw-pill-size').textContent = '';
                    };
                }
                function rawShowError(title, desc) {
                    showNotification(title + ': ' + desc, 'error');
                }
                // 原生文件投放接管后，由统一的拖放路由把 RAW 文件交给同一个处理函数。
                if (!file) {
                    window.__mdgoRawAcceptFile = function (incoming) { rawHandleFile(incoming, false); };
                }

                const dropzone = document.getElementById('raw-dropzone');
                const fileInput = document.getElementById('raw-fileInput');

                if (file) {
                    rawHandleFile(file, false);
                } else {
                    // Tauri 桌面端文件投放由 external-docs.js 的统一原生路由识别本区域，
                    // 再调用上方暴露的 __mdgoRawAcceptFile；浏览器回退保留原网页 drop。
                    if (!(window.__TAURI__ && window.__TAURI__.core)) {
                        dropzone.addEventListener('dragover', (e) => {
                            e.preventDefault();
                            dropzone.classList.add('raw-dragover');
                        });
                        dropzone.addEventListener('dragleave', () => {
                            dropzone.classList.remove('raw-dragover');
                        });
                        dropzone.addEventListener('drop', (e) => {
                            e.preventDefault();
                            dropzone.classList.remove('raw-dragover');
                            const files = e.dataTransfer.files;
                            if (files.length > 0) {
                                rawHandleFile(files[0]);
                            }
                        });
                    }
                    fileInput.addEventListener('change', (e) => {
                        const files = e.target.files;
                        if (files.length > 0) {
                            rawHandleFile(files[0]);
                        }
                    });
                }
                bindImagePreview(document.getElementById('raw-main'));
                function rawDestroy() {
                    // 清理 URL 对象，防止内存泄漏
                    try { delete window.__mdgoRawAcceptFile; } catch (_) { window.__mdgoRawAcceptFile = null; }
                    const previewImg = document.getElementById('raw-preview-img');
                    if (previewImg && previewImg.src && previewImg.src.startsWith('blob:')) {
                        URL.revokeObjectURL(previewImg.src);
                    }
                }
                window.rawDestroy = rawDestroy;
            })();
        }

        function destroyRawViewer() {
            if (typeof window.rawDestroy === 'function') {
                window.rawDestroy();
            }
            contentMain.innerHTML = '';
        }
        async function openRawFile() {
            await switchToView(contentMain);
            renderRawFile();
        }

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.raw = {
        open: openRawFile,
        renderFile: renderRawFile,
        destroy: destroyRawViewer
    };
})();
