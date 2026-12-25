/**
 * ===== PPT 渲染引擎入口（css_js/modules/js/documents/pptx-preview-engine.mjs） =====
 *
 * 【职责】只做静态 import，把 `pptx-vanilla-viewer` 及其依赖收敛到一个独立的 async chunk。
 * 【为什么单独一层】`pptx-preview.mjs` 在页面启动时就会加载；如果把库/样式写在它的顶层，
 *   首屏会立刻拉 200KB+ CSS 和 12MB 引擎，违反「启动不预载 PPT」的约束。
 * 【加载方式】只有 `pptx-preview.mjs` 在首次打开 PPT 时 `import('./pptx-preview-engine.mjs')`。
 */
import 'pptx-vanilla-viewer/styles.css';

export { createPptxViewer } from 'pptx-vanilla-viewer';
export { translationsZhCN } from 'pptx-vanilla-viewer/i18n/zh-CN';
