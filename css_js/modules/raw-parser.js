/**
 * raw-parser.js —— 从 main.html 拆出的独立功能模块。
 * IIFE 封装实现；window.MdRawParser 暴露接口；保留原全局函数名兼容旧调用。
 */
(function () {
    'use strict';

        function rawFormatRational(n, d) {
            if (d === 0) return '0';
            if (d === 1) return String(n);
            const g = rawGcd(n, d);
            const sn = n / g, sd = d / g;
            if (sd === 1) return String(sn);
            return sn + SLASH + sd;
        }

        function rawGcd(a, b) {
            a = Math.abs(a); b = Math.abs(b);
            while (b) { [a, b] = [b, a % b]; }
            return a;
        }

        function rawParseTiff(buffer) {
            const view = new DataView(buffer);
            const len = buffer.byteLength;
            if (len < 8) return null;
            let le;
            const bom = view.getUint16(0);
            if (bom === 0x4949) le = true;
            else if (bom === 0x4D4D) le = false;
            else return null;
            const magic = view.getUint16(2, le);
            if (magic !== 42 && magic !== 43) return null;
            const rootIFD = magic === 42 ? view.getUint32(4, le) : (len >= 12 ? Number(view.getBigUint64(8, le)) : 0);
            const allTags = [];
            const previews = [];
            const ifdStack = [rootIFD];
            const visited = new Set();
            while (ifdStack.length) {
                const off = ifdStack.pop();
                if (!off || off < 8 || off >= len - 2 || visited.has(off)) continue;
                visited.add(off);
                try { readIFD(off); } catch (e) { /* skip corrupt IFD */ }
            }
            return { tags: allTags, previews, littleEndian: le };

            function readIFD(off) {
                if (off + 2 > len) return;
                const n = view.getUint16(off, le);
                if (n === 0 || n > 500) return;
                for (let i = 0; i < n; i++) {
                    const eo = off + 2 + i * 12;
                    if (eo + 12 > len) break;
                    const tag = view.getUint16(eo, le);
                    const type = view.getUint16(eo + 2, le);
                    const cnt = view.getUint32(eo + 4, le);
                    if (cnt > 1e7 || (RAW_TYPE_SIZES[type] || 0) === 0) continue;
                    const ts = RAW_TYPE_SIZES[type] || 1;
                    const total = ts * cnt;
                    let valueRaw;
                    if (total <= 4) {
                        valueRaw = eo + 8;
                    } else {
                        valueRaw = view.getUint32(eo + 8, le);
                        if (valueRaw + total > len) continue;
                    }
                    const entry = {
                        tag, type, count: cnt, dataOff: valueRaw, total,
                        raw: view.getUint32(eo + 8, le), inlined: total <= 4
                    };
                    const name = RAW_TIFF_TAGS[tag] || RAW_EXIF_TAGS[tag] || ('0x' + tag.toString(16).padStart(4, '0'));
                    let displayVal = null;
                    try { displayVal = readValue(entry); } catch (e) { /* skip */ }
                    if (displayVal !== null && displayVal !== undefined) {
                        allTags.push({ name, tag, value: displayVal });
                    }
                    if (tag === 0x0201) {
                        const lenEntry = findSiblingTag(off, n, 0x0202);
                        if (lenEntry && lenEntry.value > 0 && lenEntry.value < 50 * 1024 * 1024) {
                            const jpegOff = displayVal;
                            const jpegLen = lenEntry.value;
                            if (jpegOff + jpegLen <= len) {
                                previews.push({ offset: jpegOff, length: jpegLen });
                            }
                        }
                    }
                    if (tag === 0x8769 || tag === 0x8825) {
                        if (displayVal && !visited.has(displayVal)) {
                            ifdStack.push(displayVal);
                        }
                    }
                    if (tag === 0x014A) {
                        const subArr = Array.isArray(displayVal) ? displayVal : [displayVal];
                        subArr.forEach(subOff => {
                            if (subOff && !visited.has(subOff)) {
                                ifdStack.push(subOff);
                            }
                        });
                    }
                }
                // 读取下一个 IFD 的偏移量（TIFF 链式结构）
                const nextIFDOff = view.getUint32(off + 2 + n * 12, le);
                if (nextIFDOff && nextIFDOff >= 8 && nextIFDOff < len - 2 && !visited.has(nextIFDOff)) {
                    ifdStack.push(nextIFDOff);
                }
            }
            function findSiblingTag(ifdOff, count, targetTag) {
                for (let i = 0; i < count; i++) {
                    const eo = ifdOff + 2 + i * 12;
                    if (eo + 12 > len) break;
                    const tag = view.getUint16(eo, le);
                    if (tag === targetTag) {
                        const type = view.getUint16(eo + 2, le);
                        const cnt = view.getUint32(eo + 4, le);
                        const ts = RAW_TYPE_SIZES[type] || 1;
                        const total = ts * cnt;
                        let dataOff;
                        if (total <= 4) {
                            dataOff = eo + 8;
                        } else {
                            dataOff = view.getUint32(eo + 8, le);
                            if (dataOff + total > len) return null;
                        }
                        try {
                            const value = readValue({ tag, type, count: cnt, dataOff, total, inlined: total <= 4 });
                            return { tag, value };
                        } catch (e) {
                            return null;
                        }
                    }
                }
                return null;
            }
            function readValue(entry) {
                const { type, count, dataOff, inlined } = entry;
                const arr = [];
                switch (type) {
                    case 1: // BYTE
                        for (let i = 0; i < count; i++) {
                            arr.push(view.getUint8(inlined ? dataOff + i : dataOff + i));
                        }
                        break;
                    case 2: // ASCII
                        let str = '';
                        for (let i = 0; i < count; i++) {
                            const c = view.getUint8(inlined ? dataOff + i : dataOff + i);
                            if (c === 0) break;
                            str += String.fromCharCode(c);
                        }
                        return str.trim();
                    case 3: // SHORT
                        for (let i = 0; i < count; i++) {
                            arr.push(view.getUint16(inlined ? dataOff + i * 2 : dataOff + i * 2, le));
                        }
                        break;
                    case 4: // LONG
                        for (let i = 0; i < count; i++) {
                            arr.push(view.getUint32(inlined ? dataOff + i * 4 : dataOff + i * 4, le));
                        }
                        break;
                    case 5: // RATIONAL
                        for (let i = 0; i < count; i++) {
                            const n = view.getUint32(dataOff + i * 8, le);
                            const d = view.getUint32(dataOff + i * 8 + 4, le);
                            arr.push({ n, d });
                        }
                        break;
                    case 7: // UNDEFINED
                        for (let i = 0; i < count; i++) {
                            arr.push(view.getUint8(inlined ? dataOff + i : dataOff + i));
                        }
                        break;
                    case 9: // SLONG
                        for (let i = 0; i < count; i++) {
                            arr.push(view.getInt32(inlined ? dataOff + i * 4 : dataOff + i * 4, le));
                        }
                        break;
                    case 10: // SRATIONAL
                        for (let i = 0; i < count; i++) {
                            const n = view.getInt32(dataOff + i * 8, le);
                            const d = view.getInt32(dataOff + i * 8 + 4, le);
                            arr.push({ n, d });
                        }
                        break;
                    default:
                        return null;
                }
                if (count === 1) {
                    if (type === 5 || type === 10) {
                        return arr[0];
                    }
                    return arr[0];
                }
                return arr;
            }
        }

        function rawExtractMeta(tags) {
            const meta = {};
            // 先将所有标签值存入 map，方便查找
            const map = {};
            tags.forEach(t => {
                if (t.value !== null && t.value !== undefined && t.value !== '') {
                    map[t.name] = t.value;
                }
            });
            // 相机信息
            if (map.Make) meta.make = map.Make;
            if (map.Model) meta.model = map.Model;
            if (map.CameraOwnerName) meta.ownerName = map.CameraOwnerName;
            if (map.Software) meta.software = map.Software;
            if (map.UniqueCameraModel) meta.uniqueModel = map.UniqueCameraModel;
            // 镜头信息
            if (map.LensModel) meta.lens = map.LensModel;
            if (map.LensSerialNumber) meta.lensSerial = map.LensSerialNumber;
            if (map.LensSpecification) meta.lensSpec = map.LensSpecification;
            if (map.LensInfo) meta.lensInfo = map.LensInfo;
            // 图像尺寸 - 多个 IFD 可能有相同标签（SubIFD=主图像，IFD1/IFD2=预览/缩略图）
            // 策略：优先保留较大的值（主图像通常比预览图大）
            if (map.ImageWidth !== undefined) {
                if (meta.width === undefined || map.ImageWidth > meta.width) meta.width = map.ImageWidth;
            }
            if (map.ImageLength !== undefined) {
                if (meta.height === undefined || map.ImageLength > meta.height) meta.height = map.ImageLength;
            }
            if (map.PixelXDimension !== undefined) {
                if (meta.pixelWidth === undefined || map.PixelXDimension > meta.pixelWidth) meta.pixelWidth = map.PixelXDimension;
            }
            if (map.PixelYDimension !== undefined) {
                if (meta.pixelHeight === undefined || map.PixelYDimension > meta.pixelHeight) meta.pixelHeight = map.PixelYDimension;
            }
            if (map.Orientation !== undefined) meta.orientation = map.Orientation;
            // 图像质量 - BitsPerSample 优先保留数值（RAW=14），避免被预览图([8,8,8])覆盖
            if (map.BitsPerSample !== undefined) {
                if (meta.bits === undefined) {
                    meta.bits = map.BitsPerSample;
                } else if (typeof map.BitsPerSample === 'number' && typeof meta.bits !== 'number') {
                    meta.bits = map.BitsPerSample;
                }
            }
            if (map.SamplesPerPixel !== undefined) meta.samples = map.SamplesPerPixel;
            if (map.Compression !== undefined) meta.compression = map.Compression;
            if (map.ColorSpace !== undefined) meta.colorSpace = map.ColorSpace;
            if (map.DNGVersion !== undefined) meta.dngVersion = map.DNGVersion;
            if (map.SampleFormat !== undefined) meta.sampleFormat = map.SampleFormat;
            if (map.PhotometricInterpretation !== undefined) meta.photometric = map.PhotometricInterpretation;
            if (map.PlanarConfiguration !== undefined) meta.planarConfig = map.PlanarConfiguration;
            if (map.RowsPerStrip !== undefined) meta.rowsPerStrip = map.RowsPerStrip;
            if (map.CFAPattern !== undefined) meta.cfaPattern = map.CFAPattern;
            // 曝光参数
            if (map.ExposureTime !== undefined) {
                const val = map.ExposureTime;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.exposure = rawFormatRational(val.n, val.d);
                } else {
                    meta.exposure = String(val);
                }
            }
            if (map.FNumber !== undefined) {
                const val = map.FNumber;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.aperture = val.n / val.d;
                } else {
                    meta.aperture = parseFloat(val) || val;
                }
            }
            if (map.ISOSpeedRatings !== undefined) meta.iso = String(map.ISOSpeedRatings);
            if (map.RecommendedExposureIndex !== undefined) meta.recommendedEI = String(map.RecommendedExposureIndex);
            if (map.ExposureProgram !== undefined) meta.exposureProgram = parseInt(map.ExposureProgram, 10);
            if (map.ExposureBiasValue !== undefined) {
                const val = map.ExposureBiasValue;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.exposureBias = val.n / val.d;
                } else {
                    meta.exposureBias = parseFloat(val) || 0;
                }
            }
            if (map.ExposureMode !== undefined) meta.exposureMode = parseInt(map.ExposureMode, 10);
            // 光线与闪光
            if (map.MeteringMode !== undefined) meta.meteringMode = parseInt(map.MeteringMode, 10);
            if (map.Flash !== undefined) meta.flash = parseInt(map.Flash, 10);
            if (map.LightSource !== undefined) meta.lightSource = parseInt(map.LightSource, 10);
            if (map.WhiteBalance !== undefined) meta.whiteBalance = parseInt(map.WhiteBalance, 10);
            // 焦距
            if (map.FocalLength !== undefined) {
                const val = map.FocalLength;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.focalLength = val.n / val.d;
                } else {
                    meta.focalLength = parseFloat(val) || val;
                }
            }
            if (map.FocalLengthIn35mmFilm !== undefined) meta.focalLength35mm = map.FocalLengthIn35mmFilm;
            if (map.DigitalZoomRatio !== undefined) meta.digitalZoom = map.DigitalZoomRatio;
            if (map.ApertureValue !== undefined) {
                const val = map.ApertureValue;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.apertureValue = val.n / val.d;
                } else {
                    meta.apertureValue = parseFloat(val) || val;
                }
            }
            // 场景
            if (map.SceneCaptureType !== undefined) meta.sceneType = parseInt(map.SceneCaptureType, 10);
            if (map.GainControl !== undefined) meta.gainControl = parseInt(map.GainControl, 10);
            if (map.Contrast !== undefined) meta.contrast = parseInt(map.Contrast, 10);
            if (map.Saturation !== undefined) meta.saturation = parseInt(map.Saturation, 10);
            if (map.Sharpness !== undefined) meta.sharpness = parseInt(map.Sharpness, 10);
            if (map.CustomRendered !== undefined) meta.customRendered = parseInt(map.CustomRendered, 10);
            if (map.SubjectDistanceRange !== undefined) meta.subjectDistRange = parseInt(map.SubjectDistanceRange, 10);
            if (map.BrightnessValue !== undefined) {
                const val = map.BrightnessValue;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.brightness = val.n / val.d;
                } else {
                    meta.brightness = parseFloat(val) || val;
                }
            }
            if (map.SensingMethod !== undefined) meta.sensingMethod = parseInt(map.SensingMethod, 10);
            if (map.FileSource !== undefined) meta.fileSource = parseInt(map.FileSource, 10);
            if (map.SceneType !== undefined) meta.sceneType2 = parseInt(map.SceneType, 10);
            // 时间
            if (map.DateTime) meta.dateTime = map.DateTime;
            if (map.DateTimeOriginal) meta.shotTime = map.DateTimeOriginal;
            else if (map.DateTimeDigitized) meta.shotTime = map.DateTimeDigitized;
            else if (map.DateTime) meta.shotTime = map.DateTime;
            if (map.DateTimeDigitized) meta.digitizedTime = map.DateTimeDigitized;
            if (map.SubSecTime) meta.subSecTime = map.SubSecTime;
            if (map.SubSecTimeOriginal) meta.subSecTimeOrig = map.SubSecTimeOriginal;
            if (map.SubSecTimeDigitized) meta.subSecTimeDig = map.SubSecTimeDigitized;
            if (map.OffsetTime) meta.offsetTime = map.OffsetTime;
            if (map.OffsetTimeOriginal) meta.offsetTimeOrig = map.OffsetTimeOriginal;
            // 软件与版权
            if (map.Copyright) meta.copyright = map.Copyright;
            if (map.Artist) meta.artist = map.Artist;
            if (map.ImageDescription) meta.description = map.ImageDescription;
            if (map.DocumentName) meta.documentName = map.DocumentName;
            // 其他
            if (map.ImageUniqueID) meta.imageId = map.ImageUniqueID;
            if (map.ShutterSpeedValue !== undefined) {
                const val = map.ShutterSpeedValue;
                if (typeof val === 'object' && val.n !== undefined && val.d !== undefined) {
                    meta.shutterSpeed = val.n / val.d;
                } else {
                    meta.shutterSpeed = parseFloat(val) || val;
                }
            }
            return meta;
        }

        function rawFormatSize(bytes) {
            if (bytes < 1024) return bytes + ' B';
            if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KB';
            return (bytes / 1024 / 1024).toFixed(2) + ' MB';
        }

        function rawFormatEnum(map, normalize) {
            return (val) => {
                if (!val && val !== 0) return '—';
                const key = normalize ? normalize(val) : val;
                return map[key] !== undefined ? map[key] : '#' + val;
            };
        }

        function rawFormatShutter(val) {
            if (!val) return '—';
            const match = String(val).match(/^(\d+)\/(\d+)$/);
            if (match) {
                const num = parseInt(match[1], 10), den = parseInt(match[2], 10);
                const sec = den ? num / den : num;
                return (sec < 1) ? '1/' + Math.round(1 / sec) + 's' : sec.toFixed(1) + 's';
            }
            const t = parseFloat(val);
            if (!isNaN(t) && t > 0) {
                return (t < 1) ? '1/' + Math.round(1 / t) + 's' : t.toFixed(1) + 's';
            }
            return String(val) + 's';
        }

        function rawFormatAperture(val) {
            if (!val) return '—';
            const fn = parseFloat(val);
            if (!isNaN(fn)) return 'f/' + fn.toFixed(1);
            const match = String(val).match(/^(\d+)\/(\d+)$/);
            if (match) {
                const num = parseInt(match[1], 10), den = parseInt(match[2], 10);
                return 'f/' + (num / den).toFixed(1);
            }
            return 'f/' + String(val);
        }

        function rawFormatFocalLength(val) {
            if (!val) return '—';
            const fl = parseFloat(val);
            if (!isNaN(fl)) return fl.toFixed(0) + 'mm';
            return String(val) + 'mm';
        }

        function rawFormatExposureBias(val) {
            if (!val && val !== 0) return '—';
            const v = parseFloat(val);
            if (!isNaN(v)) return (v >= 0 ? '+' : '') + v.toFixed(1) + ' EV';
            return String(val);
        }

        function rawFormatFlash(val) {
            if (!val && val !== 0) return '—';
            return RAW_FLASH_MODE[val] || ((val & 1) ? '已闪光' : '未闪光');
        }

        function rawFormatCFAPattern(val) {
            if (!val && val !== 0) return '—';
            if (Array.isArray(val)) {
                const map = { 0: 'R', 1: 'G', 2: 'B', 3: 'C', 4: 'M', 5: 'Y' };
                return val.map(v => map[v] || v).join('');
            }
            return String(val);
        }

        function rawFormatColorSpace(val) {
            if (!val && val !== 0) return '—';
            if (val === 1) return 'sRGB';
            if (val === 65535) return '未校准';
            return '其他 (' + val + ')';
        }

        function rawFormatDNGVersion(val) {
            if (!val) return '—';
            if (Array.isArray(val)) return val.join(DOT);
            return String(val);
        }

        function rawFormatLensSpec(val) {
            if (!val) return '—';
            if (Array.isArray(val)) {
                return val.map(v => (typeof v === 'object' && v.n !== undefined) ? (v.n / v.d).toFixed(1) : v).join(' / ');
            }
            return String(val);
        }

        function rawFormatBits(val) {
            if (!val) return '—';
            if (Array.isArray(val)) return val.join(' / ') + ' bit';
            return String(val) + ' bit';
        }

        function rawFormatMetaMarkdown(meta) {
            const secs = [];
            for (const group of RAW_META_GROUPS) {
                const items = group.subGroups ? group.subGroups.flatMap(sg => sg.items) : group.items;
                const rows = [];
                for (const it of items) {
                    const value = it.get(meta);
                    if (value) rows.push(it.label + ': ' + value);
                }
                if (rows.length) secs.push('### ' + group.title + '\n' + rows.join(' | '));
            }
            return secs.join('\n\n');
        }

        function rawRenderMetaGrid(meta, metaGrid) {
            metaGrid.innerHTML = '';
            const rowHtml = (it) => `
                    <div class="raw-meta-row">
                        <span class="raw-meta-label">${it.label}</span>
                        <span class="raw-meta-value">${it.get(meta) || '—'}</span>
                    </div>`;
            for (const group of RAW_META_GROUPS) {
                const card = document.createElement('div');
                card.className = 'raw-meta-card';
                if (group.subGroups) {
                    // 合并卡片：包含多个子组，每个子组有独立的标题和行
                    let html = `<div class="raw-meta-card-title">${group.title}</div>`;
                    group.subGroups.forEach((sg, idx) => {
                        html += `<div class="raw-meta-subgroup${idx > 0 ? ' raw-meta-subgroup-divider' : ''}">
                                <div class="raw-meta-subgroup-title">${sg.subTitle}</div>
                                ${sg.items.map(rowHtml).join('')}
                            </div>`;
                    });
                    card.innerHTML = html;
                } else {
                    card.innerHTML = `
                        <div class="raw-meta-card-title">${group.title}</div>
                        ${group.items.map(rowHtml).join('')}`;
                }
                metaGrid.appendChild(card);
            }
        }

        function rawParseRawBuffer(buffer) {
            const parsed = rawParseTiff(buffer);
            if (!parsed) return { ok: false, error: '无法解析 TIFF 结构' };
            const meta = rawExtractMeta(parsed.tags);
            return {
                ok: true,
                tags: parsed.tags,
                meta,
                markdown: rawFormatMetaMarkdown(meta),
                previews: parsed.previews,
                littleEndian: parsed.littleEndian,
            };
        }

    // 兼容层：原 main 全局入口
    window.rawFormatRational = rawFormatRational;
    window.rawGcd = rawGcd;
    window.rawParseTiff = rawParseTiff;
    window.rawExtractMeta = rawExtractMeta;
    window.rawFormatSize = rawFormatSize;
    window.rawFormatEnum = rawFormatEnum;
    window.rawFormatShutter = rawFormatShutter;
    window.rawFormatAperture = rawFormatAperture;
    window.rawFormatFocalLength = rawFormatFocalLength;
    window.rawFormatExposureBias = rawFormatExposureBias;
    window.rawFormatFlash = rawFormatFlash;
    window.rawFormatCFAPattern = rawFormatCFAPattern;
    window.rawFormatColorSpace = rawFormatColorSpace;
    window.rawFormatDNGVersion = rawFormatDNGVersion;
    window.rawFormatLensSpec = rawFormatLensSpec;
    window.rawFormatBits = rawFormatBits;
    window.rawFormatMetaMarkdown = rawFormatMetaMarkdown;
    window.rawRenderMetaGrid = rawRenderMetaGrid;
    window.rawParseRawBuffer = rawParseRawBuffer;

    window.MdRawParser = { parseBuffer: rawParseRawBuffer, metaMarkdown: rawFormatMetaMarkdown, formatSize: rawFormatSize };

    // 原 main 在函数定义后立即注册；模块加载后补注册，保证 mdgo.core 可用
    try {
        if (window.mdgo && window.mdgo.core && typeof window.mdgo.core.register === 'function') {
            window.mdgo.core.register('raw', {
                parse: rawParseRawBuffer,
                formatSize: rawFormatSize,
            });
        }
    } catch (e) {
        console.warn('[mdgo] RAW parser register failed:', e);
    }
})();
