/**
 * video-viewer.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdVideoViewer 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        function destroyVideoPlayer() {
            videoStopStatsTimer();
            if (currentArtPlayer) {
                try {
                    currentArtPlayer.destroy();
                } catch (e) {
                    console.warn('销毁播放器失败:', e);
                }
                currentArtPlayer = null;
            }
            // 销毁 Hls 解码器
            if (currentHls) {
                try {
                    currentHls.destroy();
                } catch (e) {
                    console.warn('销毁 Hls 失败:', e);
                }
                currentHls = null;
            }
            // 销毁 flvjs 解码器
            if (currentFlv) {
                try {
                    currentFlv.destroy();
                } catch (e) {
                    console.warn('销毁 flv 失败:', e);
                }
                currentFlv = null;
            }
            // 销毁 dash.js 解码器
            if (videoCurrentDash) {
                try {
                    videoCurrentDash.reset();
                } catch (e) {
                    console.warn('销毁 dash 失败:', e);
                }
                videoCurrentDash = null;
            }
            // 释放视频 Blob URL
            if (currentVideoObjectUrl) {
                try {
                    URL.revokeObjectURL(currentVideoObjectUrl);
                } catch (e) {
                    console.warn('撤销 video URL 失败:', e);
                }
                currentVideoObjectUrl = null;
            }
            // 隐藏 URL 面板和历史面板
            const urlPanel = document.getElementById('video-url-panel');
            const historyPanel = document.getElementById('video-history-panel');
            if (urlPanel) urlPanel.style.display = 'none';
            if (historyPanel) historyPanel.style.display = 'none';
        }

        async function openVideoFile(ext, fileName, relativePath = '') {
            await switchToView(videoViewContainer, 'flex');
            videoInitClickOutside()
            let url;
            // Tauri 模式：使用 asset:// 协议直接流式加载，避免 IPC 完整传输大文件
            if (isTauriVisit() && relativePath) {
                try {
                    const extInfo = window.__mdgoExternalDocs && window.__mdgoExternalDocs.getActiveInfo
                        ? window.__mdgoExternalDocs.getActiveInfo() : null;
                    const absPath = extInfo && extInfo.path
                        ? normalizePath(extInfo.path)
                        : joinPath(getRootHandle().path, normalizePath(relativePath));
                    url = window.__TAURI__.core.convertFileSrc(absPath);
                } catch (e) {
                    console.warn('convertFileSrc 失败，回退到 Blob URL', e);
                }
            }
            if (!url) {
                const file = await getFile(currentFileHandle);
                if (currentVideoObjectUrl) {
                    URL.revokeObjectURL(currentVideoObjectUrl);
                    currentVideoObjectUrl = null;
                }
                url = URL.createObjectURL(file);
                currentVideoObjectUrl = url;
            }
            if (!currentExternalDoc) {
                videoAddHistory(fileName, isTauriVisit() && url ? url : '', '', ext, relativePath);
            }
            videoPlayUrl(fileName, url, '', ext);
        }

        function videoAddHistory(title, url, poster, type, path = '') {
            const history = videoGetHistory();
            // 去重：有 path 时按 path 去重（本地文件），否则按 url 去重（网络视频）
            const dupKey = path || url;
            const idx = history.findIndex(h => (h.path && h.path === path) || (!h.path && h.url === url));
            if (idx >= 0) history.splice(idx, 1);
            // 插入到最前面
            history.unshift({
                title: title || (path || url),
                // 本地文件（有 path）不保存 blob: URL，播放时通过 path 重建
                url: path ? '' : url,
                poster: poster || '',
                type: type || 'mp4',
                path: path,
                time: Date.now()
            });
            videoSaveHistory(history);
            videoRenderHistory();
        }

        async function videoRenderHistory() {
            const list = document.getElementById('video-history-list');
            if (!list) return;
            const history = videoGetHistory();
            if (history.length === 0) {
                list.innerHTML = '<div class="video-history-empty">暂无播放记录</div>';
                return;
            }
            list.innerHTML = history.map((h, i) => {
                const posterHtml = h.poster
                    ? `<img class="video-history-item-thumb" src="${escapeHtml(h.poster)}" alt="" loading="lazy" onerror="this.style.display='none'">`
                    : `<div class="video-history-item-thumb" style="display:flex;align-items:center;justify-content:center;font-size:18px;">▶</div>`;
                return `
                    <div class="video-history-item" onclick="videoPlayFromHistory(${i})" title="${escapeHtml(h.path || h.url || h.title)}">
                        ${posterHtml}
                        <div class="video-history-item-info">
                            <div class="video-history-item-title">${escapeHtml(h.title)}</div>
                            <div class="video-history-item-meta">
                                <span class="video-history-item-badge">${escapeHtml((h.type || 'mp4').toUpperCase())}</span>
                                <span class="video-history-item-time">${escapeHtml(window.MdToolbox.cron.fmtDT(new Date(h.time)))}</span>
                            </div>
                        </div>
                        <button class="video-history-item-remove" onclick="event.stopPropagation();videoRemoveHistory(${i})" title="移除">✕</button>
                    </div>
                `;
            }).join('');
        }

        async function videoPlayFromHistory(index) {
            const history = videoGetHistory();
            const item = history[index];
            if (!item) return;
            // 移到最前面
            history.splice(index, 1);
            history.unshift(item);
            videoSaveHistory(history);
            videoRenderHistory();
            await switchToView(videoViewContainer, 'flex');
            document.getElementById('video-history-panel').style.display = 'none';
            videoPlayUrl(item.title, item.url, item.poster, item.type, item.path).then(() => {
                selectFileSpan(item.path, true)
            });
        }

        function videoRemoveHistory(index) {
            const history = videoGetHistory();
            history.splice(index, 1);
            videoSaveHistory(history);
            videoRenderHistory();
        }

        function clearVideoHistory() {
            videoSaveHistory([]);
            videoRenderHistory();
            showNotification('✓ 播放历史已清空', 'success');
        }

        function videoDetectType(url) {
            const u = url.toLowerCase();
            if (u.includes('.m3u8') || u.includes('m3u8')) return 'm3u8';
            if (u.includes('.mpd') || u.includes('mpd')) return 'mpd';
            if (u.includes('.flv') || u.includes('flv')) return 'flv';
            return 'mp4';
        }

        function videoCleanupCodecs() {
            if (currentHls) {
                try {
                    currentHls.destroy();
                } catch (e) { /* ignore */
                }
                currentHls = null;
            }
            if (currentFlv) {
                try {
                    currentFlv.destroy();
                } catch (e) { /* ignore */
                }
                currentFlv = null;
            }
            if (videoCurrentDash) {
                try {
                    videoCurrentDash.reset();
                } catch (e) { /* ignore */
                }
                videoCurrentDash = null;
            }
        }

        async function videoPlayUrl(title, url, poster, type, path = '') {
            // 更新 Header 标题
            const titleEl = document.getElementById('video-header-title');
            if (titleEl) titleEl.textContent = title || '视频播放器';
            // 撤销旧 Blob URL（新 URL 会创建新的 Blob URL）
            if (currentVideoObjectUrl && url !== currentVideoObjectUrl) {
                URL.revokeObjectURL(currentVideoObjectUrl);
                currentVideoObjectUrl = null;
            }
            // 无 URL 但有 path：从本地文件重新创建 object URL
            if (!url && path) {
                if (isTauriVisit()) {
                    try {
                        const absPath = joinPath(getRootHandle().path, normalizePath(path));
                        url = window.__TAURI__.core.convertFileSrc(absPath);
                    } catch (e) { /* fall through */ }
                }
                if (!url) {
                    try {
                        const file = await getFile(await getFileHandleByPath(path));
                        if (file) {
                            url = URL.createObjectURL(file);
                            currentVideoObjectUrl = url;
                        }
                    } catch (e) { /* fall through */ }
                }
            }
            if (!url) {
                showNotification('✗ 无法加载视频', 'error');
                return;
            }
            const detectedType = type || videoDetectType(url);
            if (currentArtPlayer) {
                // 复用已有播放器实例：停止统计、清理编解码器、切换源
                videoStopStatsTimer();
                videoCleanupCodecs();
                currentArtPlayer.type = detectedType;
                currentArtPlayer.poster = poster || '';
                currentArtPlayer.switchUrl(url, title);
                if (currentArtPlayer.video) {
                    currentArtPlayer.video.preload = 'auto';
                    currentArtPlayer.video.load();
                }
                currentArtPlayer.play();
            } else {
                // 首次创建播放器实例（仅创建一次，后续复用）
                const artplayer = new Artplayer({
                    container: '#artplayer-app',
                    url: url,
                    type: detectedType,
                    title: title,
                    poster: poster || '',
                    theme: '#165bfa',
                    volume: 0.5,
                    autoplay: true,
                    autoMini: true,
                    pip: true,
                    screenshot: true,
                    setting: true,
                    fullscreen: true,
                    fullscreenWeb: true,
                    aspectRatio: true,
                    flip: true,
                    playbackRate: true,
                    playsInline: true,
                    mutex: true,
                    backdrop: true,
                    playbackRateOption: [0.5, 0.75, 1, 1.25, 1.5, 2, 3],
                    customType: {
                        m3u8: function (video, url, art) {
                            if (Hls.isSupported()) {
                                if (currentHls) {
                                    try {
                                        currentHls.destroy();
                                    } catch (e) { /* ignore */
                                    }
                                }
                                const hls = new Hls({ maxBufferLength: 30, maxMaxBufferLength: 60 });
                                hls.loadSource(url);
                                hls.attachMedia(video);
                                currentHls = hls;
                            } else if (video.canPlayType('application/vnd.apple.mpegurl')) {
                                video.src = url;
                            }
                        },
                        mpd: function (video, url, art) {
                            if (window.dashjs) {
                                if (videoCurrentDash) {
                                    try {
                                        videoCurrentDash.reset();
                                    } catch (e) { /* ignore */
                                    }
                                }
                                const dash = dashjs.MediaPlayer().create();
                                dash.initialize(video, url, false);
                                videoCurrentDash = dash;
                            }
                        },
                        flv: function (video, url, art) {
                            if (flvjs && flvjs.isSupported()) {
                                if (currentFlv) {
                                    try {
                                        currentFlv.destroy();
                                    } catch (e) { /* ignore */
                                    }
                                }
                                const flv = flvjs.createPlayer({ type: 'flv', url: url });
                                flv.attachMediaElement(video);
                                flv.load();
                                currentFlv = flv;
                            }
                        }
                    }
                });

                currentArtPlayer = artplayer;

                // 事件绑定（仅在首次创建时绑定一次）
                artplayer.on('ready', () => {
                    console.log('✅ 播放器已就绪');
                    showNotification('✓ 已打开视频文件', 'success');
                    videoUpdateFooterStatus('good', '就绪');
                    videoStartStatsTimer();
                });
                artplayer.on('play', () => {
                    videoUpdateFooterStatus('good', '播放中');
                });
                artplayer.on('pause', () => {
                    videoUpdateFooterStatus('good', '已暂停');
                });
                artplayer.on('ended', () => {
                    videoUpdateFooterStatus('good', '播放结束');
                });
                artplayer.on('video:waiting', () => {
                    videoUpdateFooterStatus('buffering', '缓冲中...');
                });
                artplayer.on('video:error', () => {
                    videoUpdateFooterStatus('error', '加载失败');
                });
                // 实时响应倍速/音量/静音变化
                artplayer.on('playbackRate', () => {
                    const rateEl = document.getElementById('video-footer-rate');
                    if (rateEl) rateEl.textContent = (artplayer.playbackRate || 1).toFixed(1) + 'x';
                });
                artplayer.on('video:volumechange', () => {
                    const volEl = document.getElementById('video-footer-volume');
                    if (volEl) {
                        const vol = Math.round((artplayer.volume || 0) * 100);
                        const icon = artplayer.muted ? '🔇' : vol === 0 ? '🔈' : vol < 50 ? '🔉' : '🔊';
                        volEl.textContent = `${icon}${vol}%`;
                    }
                });
            }
        }

        function videoStartStatsTimer() {
            TimerManager.set('videoStats', videoUpdateFooterStats, 1000);
        }

        function videoStopStatsTimer() {
            TimerManager.clear('videoStats');
        }

        function videoUpdateFooterStatus(type, text) {
            const indicator = document.getElementById('video-footer-indicator');
            const status = document.getElementById('video-footer-status');
            if (indicator) indicator.className = 'video-footer-indicator ' + (type === 'buffering' ? 'buffering' : type === 'error' ? 'error' : '');
            if (status) status.textContent = text;
        }

        function videoUpdateFooterStats() {
            if (!currentArtPlayer) return;
            const art = currentArtPlayer;
            const v = art.video;
            if (!v) return;

            const NET_STATES = ['空闲', '网络忙', '加载中', '源错误'];
            const READY_STATES = ['无数据', '元数据', '当前帧', '缓冲中', '可播放'];

            // 分辨率
            const resEl = document.getElementById('video-footer-resolution');
            if (resEl) {
                resEl.textContent = (v.videoWidth && v.videoHeight) ? `${v.videoWidth}x${v.videoHeight}` : '-';
            }

            // 网络状态
            const netEl = document.getElementById('video-footer-netstate');
            if (netEl) {
                netEl.textContent = NET_STATES[v.networkState] || `未知(${v.networkState})`;
            }

            // 就绪状态
            const readyEl = document.getElementById('video-footer-readystate');
            if (readyEl) {
                readyEl.textContent = READY_STATES[v.readyState] || `未知(${v.readyState})`;
            }

            // 倍速
            const rateEl = document.getElementById('video-footer-rate');
            if (rateEl) {
                rateEl.textContent = (art.playbackRate || 1).toFixed(1) + 'x';
            }

            // 音量
            const volEl = document.getElementById('video-footer-volume');
            if (volEl) {
                const vol = Math.round((art.volume || 0) * 100);
                const icon = art.muted ? '🔇' : vol === 0 ? '🔈' : vol < 50 ? '🔉' : '🔊';
                volEl.textContent = `${icon}${vol}%`;
            }

            // 缓冲百分比
            const bufEl = document.getElementById('video-footer-buffered');
            if (bufEl) {
                let pct = 0;
                if (v.buffered.length > 0 && v.duration) {
                    const end = v.buffered.end(v.buffered.length - 1);
                    pct = (end / v.duration * 100).toFixed(1);
                }
                bufEl.textContent = `缓冲: ${pct}%`;
            }

            // 丢帧
            const dropEl = document.getElementById('video-footer-dropped');
            if (dropEl) {
                let dropped = 0;
                if (v.getVideoPlaybackQuality) {
                    dropped = v.getVideoPlaybackQuality().droppedVideoFrames || 0;
                } else if (typeof v.webkitDroppedFrameCount !== 'undefined') {
                    dropped = v.webkitDroppedFrameCount;
                }
                dropEl.textContent = `丢帧: ${dropped}`;
            }
        }

        function toggleVideoUrlPanel() {
            const panel = document.getElementById('video-url-panel');
            if (!panel) return;
            const isVisible = panel.style.display !== 'none';
            panel.style.display = isVisible ? 'none' : 'block';
            if (!isVisible) {
                // 打开面板时清空输入
                document.getElementById('video-url-title').value = '';
                document.getElementById('video-url-input').value = '';
                document.getElementById('video-url-input').focus();
            }
        }

        async function confirmAddVideoUrl() {
            const titleInput = document.getElementById('video-url-title');
            const urlInput = document.getElementById('video-url-input');
            const url = urlInput.value.trim();
            const title = titleInput.value.trim() || '网络视频';
            if (!url) {
                showNotification('请输入网络视频地址', 'warning');
                return;
            }
            const type = videoDetectType(url);
            // 添加到历史记录
            videoAddHistory(title, url, '', type);
            // 隐藏面板
            document.getElementById('video-url-panel').style.display = 'none';
            // 播放
            await switchToView(videoViewContainer, 'flex');
            videoPlayUrl(title, url, '', type);
        }

        function toggleVideoHistory() {
            const panel = document.getElementById('video-history-panel');
            if (!panel) return;
            const isVisible = panel.style.display !== 'none';
            if (!isVisible) {
                videoRenderHistory();
                panel.style.display = 'block';
            } else {
                panel.style.display = 'none';
            }
        }

        function videoGetHistory() {
            try {
                const raw = safeLocalStorageGet(VIDEO_HISTORY_KEY);
                return raw ? JSON.parse(raw) : [];
            } catch (e) {
                return [];
            }
        }

        function videoSaveHistory(history) {
            safeLocalStorageSet(VIDEO_HISTORY_KEY, JSON.stringify(history.slice(0, VIDEO_HISTORY_MAX)));
        }

        function mousedownVideoPanel(e) {
            const historyPanel = document.getElementById('video-history-panel');
            const historyBtn = document.getElementById('video-history-btn');
            const urlPanel = document.getElementById('video-url-panel');
            const addBtn = document.getElementById('video-add-url-btn');

            // 关闭历史面板（点击不在面板内且不在触发按钮上）
            if (historyPanel && historyPanel.style.display !== 'none') {
                if (!historyPanel.contains(e.target) && historyBtn && !historyBtn.contains(e.target)) {
                    historyPanel.style.display = 'none';
                }
            }
            // 关闭 URL 面板（点击不在面板内且不在触发按钮上）
            if (urlPanel && urlPanel.style.display !== 'none') {
                if (!urlPanel.contains(e.target) && addBtn && !addBtn.contains(e.target)) {
                    urlPanel.style.display = 'none';
                }
            }
        }

        function videoInitClickOutside() {
            const container = document.getElementById('video-view-container');
            if (!container) return;
            container.removeEventListener('mousedown', mousedownVideoPanel);
            container.addEventListener('mousedown', mousedownVideoPanel);
        }

        async function openVideoPlayer() {
            await switchToView(videoViewContainer, 'flex');
            videoInitClickOutside()
            await videoRenderHistory();
        }

        function openVideoFileDialog() {
            showOpenPanel('打开本地视频文件', loadVideoFile);
        }

        async function loadVideoFile() {
            if (!window.showOpenFilePicker) {
                const isEdge = navigator.userAgent.includes('Edg');
                const isChrome = navigator.userAgent.includes('Chrome');
                if (!isEdge && !isChrome) {
                    showNotification('您的浏览器不支持此功能，请使用最新版 Chrome 或 Edge', 'warning');
                } else {
                    showNotification('请确保您的浏览器已更新到最新版本', 'warning');
                }
                return;
            }
            try {
                const [fileHandle] = await window.showOpenFilePicker({
                    types: [{
                        description: '视频文件',
                        accept: {
                            'video/*': ['.mp4', '.mkv', '.avi', '.mov', '.flv', '.webm', '.m3u8', '.wmv']
                        }
                    }],
                    multiple: false,
                    mode: 'read',
                });
                const file = await getFile(fileHandle);
                if (!file) {
                    showNotification('✗ 无法加载视频文件', 'error');
                    return;
                }
                const fileName = file.name;
                const url = URL.createObjectURL(file);
                videoPlayUrl(fileName, url, '', getExt(fileName));
            } catch (err) {
                if (err.name !== 'AbortError') {
                    console.error('打开视频文件失败:', err);
                }
            }
        }

    // 兼容层：原 main 全局入口
    window.destroyVideoPlayer = destroyVideoPlayer;
    window.openVideoFile = openVideoFile;
    window.videoAddHistory = videoAddHistory;
    window.videoRenderHistory = videoRenderHistory;
    window.videoPlayFromHistory = videoPlayFromHistory;
    window.videoRemoveHistory = videoRemoveHistory;
    window.clearVideoHistory = clearVideoHistory;
    window.videoDetectType = videoDetectType;
    window.videoCleanupCodecs = videoCleanupCodecs;
    window.videoPlayUrl = videoPlayUrl;
    window.videoStartStatsTimer = videoStartStatsTimer;
    window.videoStopStatsTimer = videoStopStatsTimer;
    window.videoUpdateFooterStatus = videoUpdateFooterStatus;
    window.videoUpdateFooterStats = videoUpdateFooterStats;
    window.toggleVideoUrlPanel = toggleVideoUrlPanel;
    window.confirmAddVideoUrl = confirmAddVideoUrl;
    window.toggleVideoHistory = toggleVideoHistory;
    window.videoGetHistory = videoGetHistory;
    window.videoSaveHistory = videoSaveHistory;
    window.mousedownVideoPanel = mousedownVideoPanel;
    window.videoInitClickOutside = videoInitClickOutside;
    window.openVideoPlayer = openVideoPlayer;
    window.openVideoFileDialog = openVideoFileDialog;
    window.loadVideoFile = loadVideoFile;

    window.MdVideoViewer = { open: openVideoPlayer, openFile: openVideoFile, destroy: destroyVideoPlayer };
})();
