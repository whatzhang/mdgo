import { defineConfig } from 'vite';
import { viteStaticCopy } from 'vite-plugin-static-copy';
import { fileURLToPath, URL } from 'node:url';

export default defineConfig({
    clearScreen: false,
    base: './',
    root: '..',
    resolve: {
        // 源码在仓库根目录，依赖装在 tauri/node_modules。Vite 默认从 importer 向上找
        // node_modules，找不到，因此把 PPT 相关包/子路径精确指到文件。
        alias: [
            {
                // ooxml-core 的 add-ins 用 Node 向 CJS @xmldom/xmldom；浏览器侧换成原生 DOM。
                find: /^@xmldom\/xmldom\/lib\/grammar\.js$/,
                replacement: fileURLToPath(new URL('./pptx-shims/xmldom-grammar.mjs', import.meta.url)),
            },
            {
                find: /^@xmldom\/xmldom$/,
                replacement: fileURLToPath(new URL('./pptx-shims/xmldom.mjs', import.meta.url)),
            },
            {
                find: /^pptx-vanilla-viewer\/styles\.css$/,
                replacement: fileURLToPath(new URL('./node_modules/pptx-vanilla-viewer/dist/styles.css', import.meta.url)),
            },
            {
                find: /^pptx-vanilla-viewer\/i18n\/zh-CN$/,
                replacement: fileURLToPath(new URL('./node_modules/pptx-vanilla-viewer/dist/i18n/zh-CN.mjs', import.meta.url)),
            },
            {
                find: /^pptx-vanilla-viewer$/,
                replacement: fileURLToPath(new URL('./node_modules/pptx-vanilla-viewer/dist/index.js', import.meta.url)),
            },
            // PDF.js：仓库源码在上一级目录，依赖仍装在 tauri/node_modules。
            {
                find: /^pdf-lib$/,
                replacement: fileURLToPath(new URL('./node_modules/pdf-lib/dist/pdf-lib.esm.js', import.meta.url)),
            },
            // Office 只读查看器：源码在仓库根目录、依赖装在 tauri/node_modules，
            // 与 PDF/PPT 同样显式指向浏览器入口。
            {
                find: /^exceljs$/,
                replacement: fileURLToPath(new URL('./node_modules/exceljs/dist/exceljs.min.js', import.meta.url)),
            },
            {
                find: /^jszip$/,
                replacement: fileURLToPath(new URL('./node_modules/jszip/dist/jszip.min.js', import.meta.url)),
            },
            {
                find: /^xlsx$/,
                replacement: fileURLToPath(new URL('./node_modules/xlsx/xlsx.mjs', import.meta.url)),
            },
            {
                find: /^docx-preview$/,
                replacement: fileURLToPath(new URL('./node_modules/docx-preview/dist/docx-preview.mjs', import.meta.url)),
            },
            {
                find: /^react$/,
                replacement: fileURLToPath(new URL('./node_modules/react/index.js', import.meta.url)),
            },
            {
                find: /^react-dom\/client$/,
                replacement: fileURLToPath(new URL('./node_modules/react-dom/client.js', import.meta.url)),
            },
            {
                find: /^@fortune-sheet\/react$/,
                replacement: fileURLToPath(new URL('./node_modules/@fortune-sheet/react/dist/index.esm.js', import.meta.url)),
            },
            {
                find: /^@fortune-sheet\/react\/dist\/index\.css$/,
                replacement: fileURLToPath(new URL('./node_modules/@fortune-sheet/react/dist/index.css', import.meta.url)),
            },
            {
                find: /^@fortune-sheet\/core$/,
                replacement: fileURLToPath(new URL('./node_modules/@fortune-sheet/core/dist/index.esm.js', import.meta.url)),
            },
        ],
    },
    plugins: [
        viteStaticCopy({
            targets: [
                {
                    src: [
                        'css_js/**',
                        '!css_js/snipaste.png',
                        '!css_js/modules/js/documents/pptx-preview*.mjs',
                        '!css_js/modules/js/documents/pdf-viewer*.mjs',
                        '!css_js/modules/js/documents/office/**',
                        '!index_cdn.html',
                        '!index.html',
                        '!css_js/cdn/isomorphic-git.min.js',
                        '!docs/**',
                        '!retrieval_eval/**',
                    ],
                    dest: '.',
                },
                {
                    src: 'pdfjs-viewer/**',
                    dest: '.',
                },
            ],
        }),
    ],
    server: {
        port: 5173,
        strictPort: true,
        watch: {
            ignored: [
                '**/tauri/src-tauri/target/**',
                '**/tauri/src-tauri/gen/**',
                '**/.venv/**',
                '**/backend/**',
                '**/.idea/**',
                '**/.mdgo/**',
                '**/.vscode/**',
                '**/.git/**',
                '**/data/**',
                '**/index_cdn.html',
                '**/index.html',
                '**/*.tmp',
                '**/*.TMP',
                '**/retrieval_eval/**',
                '**/docs/**',
            ],
        },
    },
    envPrefix: ['VITE_', 'TAURI_'],
    build: {
        outDir: 'tauri/dist',
        target: ['es2021', 'chrome105', 'safari13'],
        minify: !process.env.TAURI_DEBUG ? 'esbuild' : false,
        sourcemap: !!process.env.TAURI_DEBUG,
        // PPT 引擎是单独懒加载 chunk，体积大属预期。
        chunkSizeWarningLimit: 16000,
        rollupOptions: {
            input: {
                main: fileURLToPath(new URL('../main.html', import.meta.url)),
            },
            // 未启用的可选能力：协作、3D、AI。导出依赖 jspdf/html2canvas-pro 必须打包。
            external: ['yjs', 'y-websocket', 'y-webrtc', 'three', 'ai'],
        },
    },
});
