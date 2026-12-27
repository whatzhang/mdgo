/**
 * Tauri 文件系统适配层
 *
 * 将浏览器 File System Access API (FileSystemFileHandle / FileSystemDirectoryHandle)
 * 替换为基于 Tauri invoke 的虚拟实现，保持接口兼容。
 *
 * 加载方式：在 index.html 中 <script src="src/adapters/file-system.js"></script>
 * 且必须在任何业务逻辑之前加载。
 */

(function () {
    // 仅在 Tauri 环境下生效
    if (typeof window.__TAURI__ === 'undefined') {
        console.log('[TauriFS] 非 Tauri 环境，跳过适配');
        return;
    }

    const { invoke } = window.__TAURI__.core;
    const { open, save } = window.__TAURI__.dialog;

    const PATH_SPLIT_RE = /[/\\]/;
    const SLASH = '/';

    function _normalizeFsPath(value) {
        const s = String(value == null ? '' : value);
        if (/^[\\/]{2}\?[\\/]UNC[\\/]/i.test(s)) return '\\\\' + s.slice(8);
        if (/^[\\/]{2}\?[\\/]/.test(s)) return s.slice(4);
        return s;
    }

    function _basename(path) {
        return path.split(PATH_SPLIT_RE).pop() || '/';
    }

    function _joinPath(parent, child) {
        if (!parent) return child;
        if (!child) return parent;
        const p = parent.replace(/[/\\]+$/, '');
        const c = child.replace(/^[/\\]+/, '');
        return p + SLASH + c;
    }

    function _buildFilters(options) {
        const filters = [];
        if (options && options.types) {
            for (const t of options.types) {
                if (t.accept) {
                    for (const [mime, exts] of Object.entries(t.accept)) {
                        filters.push({
                            name: t.description || mime,
                            extensions: exts.map((e) => e.replace(/^\./, '')),
                        });
                    }
                }
            }
        }
        return filters.length > 0 ? filters : undefined;
    }

    // =====================================================
    // 虚拟文件句柄 — 兼容 FileSystemFileHandle
    // =====================================================
    class TauriFileHandle {
        constructor(filePath, grantToken = null) {
            this._path = _normalizeFsPath(filePath);
            this._grantToken = grantToken;
            this.name = _basename(filePath);
            this.kind = 'file';
        }

        /** 删除文件 */
        async remove() {
            await invoke('delete', { path: this._path, grantToken: this._grantToken });
        }

        /** 获取 File 对象（模拟） */
        async getFile() {
            const meta = await invoke('get_file_meta', { path: this._path, grantToken: this._grantToken });
            const content = await invoke('read_file_binary', { path: this._path, grantToken: this._grantToken });
            const mimeType = this._getMimeType(this.name);
            const blob = new Blob(
                [new Uint8Array(content)],
                mimeType ? { type: mimeType } : undefined
            );
            blob.name = this.name;
            blob.lastModified =
                meta.modified && meta.modified > 0 ? meta.modified * 1000 : Date.now();
            return blob;
        }

        /** 根据文件扩展名获取 MIME 类型 */
        _getMimeType(name) {
            const ext = name.split('.').pop().toLowerCase();
            const map = {
                png: 'image/png',
                jpg: 'image/jpeg',
                jpeg: 'image/jpeg',
                gif: 'image/gif',
                svg: 'image/svg+xml',
                webp: 'image/webp',
                bmp: 'image/bmp',
                ico: 'image/x-icon',
                tiff: 'image/tiff',
                tif: 'image/tiff',
                avif: 'image/avif',
                heic: 'image/heic',
                heif: 'image/heif',
                // 视频 MIME
                mp4: 'video/mp4',
                webm: 'video/webm',
                ogg: 'video/ogg',
                ogv: 'video/ogg',
                mov: 'video/quicktime',
                avi: 'video/x-msvideo',
                wmv: 'video/x-ms-wmv',
                flv: 'video/x-flv',
                mkv: 'video/x-matroska',
                m4v: 'video/x-m4v',
                '3gp': 'video/3gpp',
                // Plan B v2 / Phase 2：Office/ODF/RTF/EPUB（此前缺失 → Blob 类型为空，
                // 影响后续按 MIME 分派/下载的场景）
                doc: 'application/msword',
                docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
                docm: 'application/vnd.ms-word.document.macroEnabled.12',
                ppt: 'application/vnd.ms-powerpoint',
                pptx: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
                pptm: 'application/vnd.ms-powerpoint.presentation.macroEnabled.12',
                pps: 'application/vnd.ms-powerpoint',
                ppsx: 'application/vnd.openxmlformats-officedocument.presentationml.slideshow',
                ppsm: 'application/vnd.ms-powerpoint.slideshow.macroEnabled.12',
                pot: 'application/vnd.ms-powerpoint',
                xls: 'application/vnd.ms-excel',
                xlsx: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
                xlsm: 'application/vnd.ms-excel.sheet.macroEnabled.12',
                xlsb: 'application/vnd.ms-excel.sheet.binary.macroEnabled.12',
                odt: 'application/vnd.oasis.opendocument.text',
                ods: 'application/vnd.oasis.opendocument.spreadsheet',
                odp: 'application/vnd.oasis.opendocument.presentation',
                rtf: 'application/rtf',
                epub: 'application/epub+zip',
            };
            return map[ext] || '';
        }

        /** 只获取文件元数据，不读取文件内容（用于扫描等高性能场景） */
        async getFileMeta() {
            return await invoke('get_file_meta', { path: this._path, grantToken: this._grantToken });
        }

        /** 创建可写流 */
        async createWritable() {
            return new TauriWritableStream(this._path, this._grantToken);
        }

        /** 查询权限 */
        async queryPermission() {
            return 'granted';
        }

        /** 请求权限 */
        async requestPermission() {
            return 'granted';
        }
    }

    // =====================================================
    // 虚拟可写流 — 兼容 FileSystemWritableFileStream
    // =====================================================
    class TauriWritableStream {
        constructor(filePath, grantToken = null) {
            this._path = _normalizeFsPath(filePath);
            this._grantToken = grantToken;
            this._position = 0;
            this._buffer = null;
            this._isOpen = true;
            this._isBinary = false;
            this._chunks = [];
            this._totalLength = 0;
        }

        _mergeBuffer() {
            const strBuf = this._buffer;
            const chunks = this._chunks;
            if (this._isBinary) {
                this._buffer = new Uint8Array(this._totalLength);
                let offset = 0;
                if (typeof strBuf === 'string') {
                    const enc = new TextEncoder().encode(strBuf);
                    this._buffer.set(enc, offset);
                    offset += enc.length;
                }
                for (let i = 0; i < chunks.length; i++) {
                    this._buffer.set(chunks[i], offset);
                    offset += chunks[i].length;
                }
            } else {
                this._buffer = strBuf + chunks.join('');
            }
            this._chunks = [];
            this._totalLength = 0;
        }

        _appendString(str) {
            if (this._isBinary) {
                const enc = new TextEncoder().encode(str);
                this._appendBytes(enc);
                return;
            }
            if (this._chunks.length > 0) {
                this._mergeBuffer();
            }
            if (this._buffer === null) {
                this._buffer = str;
            } else {
                this._buffer += str;
            }
            this._position += str.length;
        }

        _appendBytes(bytes) {
            if (!this._isBinary) {
                if (this._buffer !== null || this._chunks.length > 0) {
                    this._mergeBuffer();
                }
                this._isBinary = true;
                this._chunks.push(bytes);
                this._totalLength += bytes.length;
            } else {
                this._chunks.push(bytes);
                this._totalLength += bytes.length;
            }
            this._position += bytes.length;
        }

        async write(data) {
            if (!this._isOpen) throw new TypeError('Stream is closed');
            if (typeof data === 'string') {
                this._appendString(data);
            } else if (data instanceof Blob) {
                const text = await data.text();
                this._appendString(text);
            } else if (data instanceof ArrayBuffer) {
                this._appendBytes(new Uint8Array(data));
            } else if (ArrayBuffer.isView(data)) {
                const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
                this._appendBytes(bytes);
            } else if (data && data.type === 'write') {
                if (data.position !== undefined) this._position = data.position;
                await this.write(data.data);
            } else if (data && data.type === 'seek') {
                this._position = data.position;
            } else if (data && data.type === 'truncate') {
                await this.truncate(data.size);
            }
        }

        async close() {
            if (!this._isOpen) return;
            this._isOpen = false;
            if (this._chunks.length > 0 || this._buffer !== null) {
                this._mergeBuffer();
            }
            if (this._buffer === null) {
                await invoke('write_file_atomic', { path: this._path, content: '', grantToken: this._grantToken });
                return;
            }
            if (this._isBinary) {
                await invoke('write_file_binary', {
                    path: this._path,
                    content: Array.from(this._buffer),
                    grantToken: this._grantToken,
                });
            } else {
                await invoke('write_file_atomic', { path: this._path, content: this._buffer, grantToken: this._grantToken });
            }
        }

        async truncate(size) {
            if (this._buffer === null && this._chunks.length === 0) return;
            this._mergeBuffer();
            if (this._isBinary) {
                this._buffer = this._buffer.slice(0, size);
            } else {
                this._buffer = this._buffer.slice(0, size);
            }
            if (this._position > size) this._position = size;
        }

        async seek(position) {
            this._position = position;
        }

        /** 中止写入（丢弃未保存的数据） */
        async abort() {
            this._isOpen = false;
            this._chunks = [];
            this._buffer = null;
            this._totalLength = 0;
        }
    }

    // =====================================================
    // 虚拟目录句柄 — 兼容 FileSystemDirectoryHandle
    // =====================================================
    class TauriDirectoryHandle {
        constructor(dirPath, grantToken = null) {
            this._path = _normalizeFsPath(dirPath).replace(/[/\\]+$/, '');
            this._grantToken = grantToken;
            this.name = _basename(this._path);
            this.kind = 'directory';
        }

        /** 物理路径 */
        get path() {
            return this._path;
        }

        /** 异步迭代器：遍历目录内容 */
        async *values() {
            const entries = await invoke('read_dir', { path: this._path, grantToken: this._grantToken });
            for (const entry of entries) {
                if (entry.kind === 'directory') {
                yield new TauriDirectoryHandle(entry.path, this._grantToken);
                } else {
                yield new TauriFileHandle(entry.path, this._grantToken);
                }
            }
        }

        /** 获取目录句柄 */
        async getDirectoryHandle(name, options) {
            const subPath = _joinPath(this._path, name);
            if (options && options.create) {
                await invoke('create_dir', { path: subPath, grantToken: this._grantToken });
            } else {
                const exists = await invoke('exists', { path: subPath, grantToken: this._grantToken });
                if (!exists) throw new TypeError(`目录不存在: ${name}`);
            }
            return new TauriDirectoryHandle(subPath, this._grantToken);
        }

        /** 获取文件句柄 */
        async getFileHandle(name, options) {
            const filePath = _joinPath(this._path, name);
            if (options && options.create) {
                const exists = await invoke('exists', { path: filePath, grantToken: this._grantToken });
                if (!exists) {
                    await invoke('write_file', { path: filePath, content: '', grantToken: this._grantToken });
                }
            } else {
                const exists = await invoke('exists', { path: filePath, grantToken: this._grantToken });
                if (!exists) throw new TypeError(`文件不存在: ${name}`);
            }
            return new TauriFileHandle(filePath, this._grantToken);
        }

        /** 删除子目录/文件 */
        async removeEntry(name, options) {
            const targetPath = _joinPath(this._path, name);
            await invoke('delete', { path: targetPath, grantToken: this._grantToken });
        }

        /** 查询权限 */
        async queryPermission() {
            return 'granted';
        }

        /** 请求权限 */
        async requestPermission() {
            return 'granted';
        }

        /** values 的别名，兼容 for-await-of */
        [Symbol.asyncIterator]() {
            return this.values();
        }
    }

    // =====================================================
    // 替换全局 API
    // =====================================================

    /** 替换 showDirectoryPicker */
    window.showDirectoryPicker = async function (options) {
        const picked = await invoke('fs_pick_folder');
        if (!picked) {
            throw new DOMException('用户取消了选择', 'AbortError');
        }
        return new TauriDirectoryHandle(picked.path, picked.grantToken);
    };

    /** 替换 showOpenFilePicker */
    window.showOpenFilePicker = async function (options) {
        const picked = await invoke('fs_pick_files', { multiple: !!(options && options.multiple) });
        if (!picked || picked.length === 0) {
            throw new DOMException('用户取消了选择', 'AbortError');
        }
        return picked.map((p) => new TauriFileHandle(p.path, p.grantToken));
    };

    /** 替换 showSaveFilePicker */
    window.showSaveFilePicker = async function (options) {
        const picked = await invoke('fs_pick_save_path', { defaultName: options?.suggestedName || null });
        if (!picked || !picked.path) {
            throw new DOMException('用户取消了保存', 'AbortError');
        }
        return new TauriFileHandle(picked.path, picked.grantToken);
    };

    /** 暴露 Tauri 句柄工厂，供其他适配器使用 */
    window.__tauriFs = {
        TauriFileHandle,
        TauriDirectoryHandle,
    };

    console.log('[TauriFS] 文件系统适配层已加载');
})();
