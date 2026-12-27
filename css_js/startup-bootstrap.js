// 首屏第三方脚本统一 defer 后，原本夹在同步脚本之间的两段初始化也必须按同一顺序执行。
// 放在 regulex 之后、Monaco loader 之前，保留原有依赖顺序。
try {
    if (window.moment) window.moment.locale('zh-cn');
} catch (e) { /* 非关键 */ }
try {
    // 抢先加载 regulex 模块并缓存，避免后面 almond.js 劫持 define 导致加载失败
    window.__regulex = require('regulex');
} catch (e) {
    window.__regulex = null;
}
// 清理 define / requirejs，防止 Monaco loader 与已有 UMD 库冲突
window.define = undefined;
window.requirejs = undefined;
