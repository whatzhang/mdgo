import { promises as fs } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { transform } from 'esbuild';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const TAURI_DIR = path.resolve(SCRIPT_DIR, '..');
const DIST_DIR = path.join(TAURI_DIR, 'dist');
const CSS_JS_DIR = path.join(DIST_DIR, 'css_js');
const MODULES_DIR = path.join(CSS_JS_DIR, 'modules');
const PDFJS_DIR = path.join(DIST_DIR, 'pdfjs-viewer');
const JS_EXTENSIONS = new Set(['.js', '.mjs']);
const CSS_EXTENSIONS = new Set(['.css']);

if (process.env.TAURI_DEBUG) {
    console.log('[minify-dist] TAURI_DEBUG 已设置，跳过产物压缩');
    process.exit(0);
}

async function directoryExists(dir) {
    try {
        return (await fs.stat(dir)).isDirectory();
    } catch {
        return false;
    }
}

async function listFiles(dir) {
    const entries = await fs.readdir(dir, { withFileTypes: true });
    const files = [];
    for (const entry of entries) {
        const fullPath = path.join(dir, entry.name);
        if (entry.isDirectory()) {
            files.push(...await listFiles(fullPath));
        } else if (entry.isFile()) {
            files.push(fullPath);
        }
    }
    return files;
}

if (!await directoryExists(MODULES_DIR)) {
    throw new Error(`[minify-dist] 构建产物不存在: ${MODULES_DIR}`);
}
if (!await directoryExists(PDFJS_DIR)) {
    throw new Error(`[minify-dist] 构建产物不存在: ${PDFJS_DIR}`);
}

const rootAssets = ['main.js', 'main.css'].map((name) => path.join(CSS_JS_DIR, name));
const moduleAssets = (await listFiles(MODULES_DIR)).filter((file) => {
    const ext = path.extname(file).toLowerCase();
    return JS_EXTENSIONS.has(ext) || CSS_EXTENSIONS.has(ext);
});
const pdfAssetFiles = (await listFiles(PDFJS_DIR)).filter((file) => {
    const ext = path.extname(file).toLowerCase();
    return JS_EXTENSIONS.has(ext) || CSS_EXTENSIONS.has(ext);
});
const assets = [...rootAssets, ...moduleAssets, ...pdfAssetFiles].sort();

for (const asset of assets) {
    try {
        await fs.access(asset);
    } catch {
        throw new Error(`[minify-dist] 缺少预期构建产物: ${asset}`);
    }
}

const outputs = [];
let beforeBytes = 0;
let afterBytes = 0;
let skippedAssets = 0;
for (const asset of assets) {
    const ext = path.extname(asset).toLowerCase();
    const loader = CSS_EXTENSIONS.has(ext) ? 'css' : 'js';
    const source = await fs.readFile(asset, 'utf8');
    const isPdfJsAsset = asset.startsWith(PDFJS_DIR + path.sep);
    const result = await transform(source, {
        loader,
        minify: true,
        legalComments: 'none',
        charset: 'utf8',
        target: ['es2021', 'chrome105', 'safari13'],
        sourcefile: path.relative(DIST_DIR, asset),
        sourcemap: false,
    });
    let code = result.code;
    if (isPdfJsAsset) {
        // PDF.js 文件头使用 Apache 许可证声明，esbuild 不会自动识别 @licstart；
        // 在压缩产物前保留原始许可证头。
        const header = source.match(/^\s*(\/\*[\s\S]*?\*\/)/);
        if (header && /@licstart|Copyright|Licensed under/i.test(header[1])) {
            code = header[1] + '\n' + code;
        }
    }
    // 个别文件 esbuild 的 CSS/JS 输出反而略大，此时保留原文件。
    if (Buffer.byteLength(code) >= Buffer.byteLength(source)) {
        code = source;
        skippedAssets++;
    }
    outputs.push({ asset, code });
    beforeBytes += Buffer.byteLength(source);
    afterBytes += Buffer.byteLength(code);
}

// 全部转换成功后再写回，避免中途失败产生半压缩产物。
for (const { asset, code } of outputs) {
    await fs.writeFile(asset, code, 'utf8');
}

console.log(
    `[minify-dist] 已压缩 ${assets.length} 个文件: `
    + `${(beforeBytes / 1024 / 1024).toFixed(2)} MiB -> ${(afterBytes / 1024 / 1024).toFixed(2)} MiB`
    + (skippedAssets ? `（${skippedAssets} 个文件保留原样）` : '')
);
