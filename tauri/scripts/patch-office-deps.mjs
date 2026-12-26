/**
 * FortuneSheet React 1.0.4 的只读补丁。
 *
 * 原版在 `allowEdit=false` 时点击单元格会无限触发 InputBox 的 layout effect，
 * React 报 “Maximum update depth exceeded” 并卸载整个工作簿。这里采用与
 * DeepSeek Harness 公共补丁相同的最小守卫：只读模式仅在显式启用公式引用
 * 高亮时才更新输入框（查看器本身不显示公式栏、不启用公式引用高亮）。
 *
 * 参考：
 * https://github.com/deepseek-ai/deepseek-harness/blob/master/patches/@fortune-sheet__react@1.0.4.patch
 *
 * 只改已安装依赖的 dist 输出；升级 @fortune-sheet/react 前必须重新检查补丁。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const files = [
  "node_modules/@fortune-sheet/react/dist/index.esm.js",
  "node_modules/@fortune-sheet/react/dist/index.js",
];
const broken = "if (!context.allowEdit) {";
const fixed = "if (!context.allowEdit && context.forceFormulaRef) {";

for (const relativePath of files) {
  const file = path.join(root, relativePath);
  if (!fs.existsSync(file)) {
    console.log(`skip (not installed): ${relativePath}`);
    continue;
  }
  const before = fs.readFileSync(file, "utf8");
  if (before.includes(fixed)) {
    console.log(`already patched: ${relativePath}`);
    continue;
  }
  const occurrences = before.split(broken).length - 1;
  if (occurrences !== 1) {
    throw new Error(`Expected exactly one ${broken} in ${relativePath}, found ${occurrences}`);
  }
  fs.writeFileSync(file, before.replace(broken, fixed));
  console.log(`patched: ${relativePath}`);
}

// @fortune-sheet/core@1.0.4 的只读相关补丁，来源与上面的 React 补丁相同：
// https://github.com/deepseek-ai/deepseek-harness/blob/master/patches/@fortune-sheet__core@1.0.4.patch
//
// - 剪贴板 HTML 必须按 HTML 语义转义，不能把以 <span/=/@ 开头的普通单元格文本
//   原样拼进 clipboard HTML；
// - 只读模式不绘画冻结分隔线（见下方说明；与正常冻结滚动兼容）；
// - 只读模式触摸板双轴平移不依赖方向锁；否则可滚动距离被 React 滚动条状态锁住。
const coreFiles = [
  "node_modules/@fortune-sheet/core/dist/index.esm.js",
  "node_modules/@fortune-sheet/core/dist/index.js",
];
for (const relativePath of coreFiles) {
  const file = path.join(root, relativePath);
  if (!fs.existsSync(file)) {
    console.log(`skip (not installed): ${relativePath}`);
    continue;
  }
  let source = fs.readFileSync(file, "utf8");
  let changed = false;
  const eol = source.includes("\r\n") ? "\r\n" : "\n";

  const escapeFrom = "column += escapeHTMLTag(c_value);";
  const escapeTo = relativePath.endsWith("index.esm.js")
    ? "column += _.escape(c_value);"
    : "column += ___default['default'].escape(c_value);";
  if (!source.includes(escapeTo)) {
    if (!source.includes(escapeFrom)) throw new Error(`clipboard escape target missing: ${relativePath}`);
    source = source.replace(escapeFrom, escapeTo);
    changed = true;
  }

  if (!source.includes("if (this.sheetCtx.allowEdit === false) return;")) {
    const freezeFrom = "value: function drawFreezeLine(_ref2) {";
    if (!source.includes(freezeFrom)) throw new Error(`drawFreezeLine target missing: ${relativePath}`);
    source = source.replace(
      freezeFrom,
      `${freezeFrom}${eol}      if (this.sheetCtx.allowEdit === false) return;`,
    );
    changed = true;
  }

  const wheelFrom = "  if (ctx.filterContextMenu != null) return;";
  if (!source.includes("Read-only trackpad panning follows pixel deltas")) {
    if (!source.includes(wheelFrom)) throw new Error(`wheel target missing: ${relativePath}`);
    source = source.replace(
      wheelFrom,
      [
        wheelFrom,
        "  // Read-only trackpad panning follows pixel deltas on both axes without a gesture lock.",
        "  if (ctx.allowEdit === false && e.deltaMode === 0) {",
        "    scrollbarX.scrollLeft += e.deltaX;",
        "    scrollbarY.scrollTop += e.deltaY;",
        "    // Keep React scrollbar effects aligned with browser-clamped offsets.",
        "    ctx.scrollLeft = scrollbarX.scrollLeft;",
        "    ctx.scrollTop = scrollbarY.scrollTop;",
        "    e.preventDefault();",
        "    return;",
        "  }",
      ].join(eol),
    );
    changed = true;
  }

  if (changed) {
    fs.writeFileSync(file, source);
    console.log(`patched core: ${relativePath}`);
  } else {
    console.log(`already patched core: ${relativePath}`);
  }
}
