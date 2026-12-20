/**
 * scrollsync-smoke.js —— MdScrollSync 冒烟测试（Node 环境，无 DOM）
 *
 * 验证 B 方案滚动同步的三个核心性质：
 *   1. 双向映射互逆：编辑器 → 预览 → 编辑器 往返无漂移（分段线性同一映射）；
 *   2. 回声抑制：自己写入的滚动值不反向触发对方（写穿值比对 + 短锁）；
 *   3. 子锚点：列表 item / 表格行粒度定位 + 块级二分回退。
 *
 * 运行：node tests/scrollsync-smoke.js
 */
'use strict';

const mod = require('../css_js/modules/markdown-pipeline.js');
const ScrollSync = mod.MdScrollSync.ScrollSync;

let failed = 0;
function assertClose(name, a, b, eps) {
    eps = eps === undefined ? 0.01 : eps;
    if (!(Math.abs(a - b) <= eps)) {
        failed++;
        console.log('FAIL ' + name + ': expected ' + b + ', got ' + a);
    } else {
        console.log('ok   ' + name + ' (' + a + ')');
    }
}
function assert(name, cond) {
    if (!cond) { failed++; console.log('FAIL ' + name); }
    else console.log('ok   ' + name);
}

/** 模拟 Monaco 编辑器：行高均匀、setScrollTop 同步派发 onDidScrollChange */
function makeEditor(lineCount, lineHeight) {
    const state = { scrollTop: 0, handlers: [] };
    return {
        getVisibleRanges() {
            const line = Math.min(lineCount, Math.floor(state.scrollTop / lineHeight) + 1);
            return [{ startLineNumber: line, endLineNumber: line }];
        },
        getScrollTop() { return state.scrollTop; },
        setScrollTop(v) {
            const max = Math.max(0, lineCount * lineHeight - 100); // 模拟视口高度
            state.scrollTop = Math.max(0, Math.min(v, max));
            state.handlers.forEach(h => h({ scrollTop: state.scrollTop }));
        },
        getTopForLineNumber(n) { return (Math.min(Math.max(n, 1), lineCount) - 1) * lineHeight; },
        getModel() { return { getLineCount: () => lineCount }; },
        onDidScrollChange(cb) { state.handlers.push(cb); return { dispose() {} }; },
        _state: state
    };
}

/** 模拟预览滚动容器：scrollTop 赋值不自动派发，由测试手动 fire 模拟浏览器 scroll 事件 */
function makePreview() {
    return {
        scrollTop: 0,
        _handlers: [],
        addEventListener(type, fn) { if (type === 'scroll') this._handlers.push(fn); },
        removeEventListener() {},
        fire() { this._handlers.forEach(fn => fn()); }
    };
}

/** 模拟渲染器：两块 + 第二块带列表子锚点 */
function makeRenderer(layouts) {
    return { getBlockLayouts: () => layouts };
}

const tick = () => new Promise(r => setTimeout(r, 30)); // 等短锁（rAF 降级 16ms）释放

(async function main() {
    // 布局：块1 行1-10 → 预览 0-100；块2 行11-20 → 预览 100-300，
    // 子锚点 item1 行11-15 → 100-150，item2 行16-20 → 150-300
    const layouts = [
        { startLine: 1, endLine: 10, top: 0, height: 100, subs: null },
        {
            startLine: 11, endLine: 20, top: 100, height: 200,
            subs: [
                { line: 11, endLine: 15, top: 100, height: 50 },
                { line: 16, endLine: 20, top: 150, height: 150 }
            ]
        }
    ];
    const editor = makeEditor(40, 10);   // 行高 10px，共 40 行
    const preview = makePreview();
    const sync = new ScrollSync({ editor, previewEl: preview, renderer: makeRenderer(layouts) });

    // —— 1. 编辑器 → 预览（子锚点 + 亚行像素精度）——
    // 视口顶 125px → 行13 → 块2/item1（编辑器 100-150 ↔ 预览 100-150）→ 预览 125
    editor.setScrollTop(125);
    assertClose('editor→preview sub-anchor mapping', preview.scrollTop, 125);

    // —— 2. 预览回声抑制：预览刚被写入 125，scroll 事件不回灌编辑器 ——
    await tick();
    editor.setScrollTop(60); // 编辑器换到别处
    preview.scrollTop = 125; // 浏览器派发的是“我们刚写入的值”
    preview.fire();
    assertClose('preview echo suppressed (editor untouched)', editor.getScrollTop(), 60);

    // —— 3. 预览 → 编辑器（互逆）：预览 125 → 编辑器 125 ——
    await tick();
    preview.scrollTop = 125;
    preview.fire();
    assertClose('preview→editor inverse mapping', editor.getScrollTop(), 125);

    // —— 4. 往返无漂移：编辑器 170 → 预览 → 回编辑器 ——
    await tick();
    editor.setScrollTop(170); // 行18 → item2（编辑器 150-200 ↔ 预览 150-300）
    const pv = preview.scrollTop;
    // 预览 150 + (170-150)/(200-150)*(300-150) = 210
    assertClose('editor→preview item2 mapping', pv, 210);
    await tick();
    preview.scrollTop = pv;
    preview.fire();
    assertClose('round-trip no drift', editor.getScrollTop(), 170);

    // —— 5. 程序化滚动登记（渲染器锚点校正）不回灌编辑器 ——
    await tick();
    editor.setScrollTop(80);
    sync.noteProgrammaticPreviewScroll(200); // 渲染器刚把预览写到 200
    preview.scrollTop = 200;
    preview.fire();
    assertClose('programmatic scroll not fed back', editor.getScrollTop(), 80);

    // —— 6. 块级回退（无 subs）——
    await tick();
    const editor2 = makeEditor(40, 10);
    const preview2 = makePreview();
    const sync2 = new ScrollSync({ editor: editor2, previewEl: preview2, renderer: makeRenderer(layouts) });
    editor2.setScrollTop(25); // 行3 → 块1（0-100 ↔ 0-100）
    assertClose('block-level fallback mapping', preview2.scrollTop, 25);
    await tick();
    preview2.scrollTop = 75;
    preview2.fire();
    assertClose('block-level inverse mapping', editor2.getScrollTop(), 75);

    // —— 7. 缺像素 API 的环境降级不崩溃 ——
    await tick();
    const legacy = makeEditor(40, 10);
    delete legacy.getTopForLineNumber;
    const preview3 = makePreview();
    const sync3 = new ScrollSync({ editor: legacy, previewEl: preview3, renderer: makeRenderer(layouts) });
    legacy.setScrollTop(25);
    assert('legacy fallback editor→preview runs', typeof preview3.scrollTop === 'number');
    await tick();
    preview3.scrollTop = 150;
    preview3.fire();
    assert('legacy fallback preview→editor runs', typeof legacy.getScrollTop() === 'number');

    sync.dispose(); sync2.dispose(); sync3.dispose();
    console.log(failed === 0 ? '\nALL PASSED' : '\n' + failed + ' FAILED');
    process.exit(failed === 0 ? 0 : 1);
})().catch(e => { console.error(e); process.exit(1); });
