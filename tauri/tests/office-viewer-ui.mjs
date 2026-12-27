/**
 * Word/Excel 只读查看器的浏览器回归。
 *
 * 用最小 Tauri mock 驱动真实 Vite 构建的开发服务器，不依赖桌面宿主；
 * 覆盖：Excel 导入/冻结/缓存公式/定位/只读输入，Word 导入/定位/DOM 选区上下文。
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";

const testsDir = import.meta.dirname;
const tauriRoot = path.resolve(testsDir, "..");
const repoRoot = path.resolve(tauriRoot, "..");
const port = 5187;
const pageUrl = `http://127.0.0.1:${port}/tauri/tests/office-viewer-harness.html`;
const fixtureDir = path.join(tauriRoot, "src-tauri", "tests", "fixtures", "office");
const xlsx = path.join(fixtureDir, "poc-workbook.xlsx");
const xls = path.join(fixtureDir, "poc-workbook.xls");
const docx = path.join(fixtureDir, "poc-workbook.docx");
const richDocx = path.join(fixtureDir, "poc-workbook-rich.docx");
assert.ok(fs.existsSync(xlsx) && fs.existsSync(xls) && fs.existsSync(docx) && fs.existsSync(richDocx), "Office 测试夹具缺失");

const browserPath = [
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
].find((candidate) => fs.existsSync(candidate));
assert.ok(browserPath, "需要本机 Edge 或 Chrome");

const server = spawn(
  process.execPath,
  [path.join(tauriRoot, "node_modules", "vite", "bin", "vite.js"), "--host", "127.0.0.1", "--port", String(port), "--strictPort"],
  { cwd: tauriRoot, stdio: "ignore", windowsHide: true },
);
let browser;
try {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    try {
      const response = await fetch(pageUrl);
      if (response.ok) break;
    } catch (_) { /* Vite starting */ }
    await new Promise((resolve) => setTimeout(resolve, 150));
  }

  browser = await chromium.launch({ headless: true, executablePath: browserPath });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  const pageErrors = [];
  const consoleErrors = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error" && !/favicon|404 \(Not Found\)/.test(message.text())) {
      consoleErrors.push(message.text());
    }
  });
  await page.goto(pageUrl, { waitUntil: "networkidle" });
  await page.waitForFunction(() => window.MdExcelPreview && window.MdWordPreview, null, { timeout: 15000 });
  const defineBefore = await page.evaluate(() => typeof window.define === "function" && !!window.define.amd);
  assert.equal(defineBefore, true, "harness 应先加载 Monaco AMD loader（复现 define 冲突）");

  // ── Excel 只读查看器 ──
  await page.evaluate(async (absPath) => {
    await window.MdExcelPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook.xlsx",
      fileName: "poc-workbook.xlsx",
    });
  }, xlsx);
  const excelState = await page.evaluate(() => window.MdExcelPreview.__debug());
  assert.equal(excelState.active, true);
  assert.deepEqual(excelState.adapterInfo.stats, { worksheets: 3, visibleWorksheets: 2, merged: 3, frozen: 2 });
  assert.equal(excelState.adapterInfo.missingFormulaResults, 0);
  assert.equal(excelState.adapterInfo.unsupported.images, 1);
  assert.equal(excelState.adapterInfo.unsupported.conditionalFormatting, 2);
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "F4", "m")), "¥5,140.00");
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "K1", "m")), "999");
  const formula = await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "F4", "f"));
  assert.match(String(formula), /D4/);
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "G4", "m")), "FALSE");
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "G28", "m")), "TRUE");
  assert.equal(
    await page.evaluate(() => typeof window.define === "function" && !!window.define.amd),
    true,
    "加载 FortuneSheet 后必须恢复 Monaco 的 AMD define",
  );

  const excelLocator = { kind: "excel", sheet_id: 2, sheet_name: "明细数据", range: "H1200", cells: [[1199, 7]] };
  const excelLocated = await page.evaluate(async (locator) => {
    const ok = await window.MdExcelPreview.locate(locator);
    await new Promise((resolve) => setTimeout(resolve, 800));
    return { ok, debug: window.MdExcelPreview.__debug(), context: window.MdExcelPreview.getAgentContext() };
  }, excelLocator);
  assert.equal(excelLocated.ok, true);
  assert.equal(excelLocated.debug.currentSheet, "明细数据");
  assert.equal(excelLocated.debug.selection.range, "H1200:H1200");
  assert.equal(excelLocated.debug.selection.text, "定位目标 ✓");
  assert.equal(excelLocated.context.selection.range, "H1200:H1200");
  assert.equal(excelLocated.debug.sheets.find((sheet) => sheet.name === "销售总览").frozen.type, "rangeBoth");
  assert.equal(excelLocated.debug.sheets.find((sheet) => sheet.name === "明细数据").frozen.type, "rangeRow");
  assert.equal(
    await page.evaluate(() => document.querySelector(".excel-preview-bar .excel-preview-sheet-tab.active")?.textContent),
    "明细数据",
    "定位切换 sheet 后顶部页签高亮应同步",
  );

  const before = await page.evaluate(() => ({
    value: window.MdExcelPreview.__readCell("明细数据", "H1200", "m"),
    ops: window.MdExcelPreview.__debug().opCount,
  }));
  const inputBox = await page.locator(".luckysheet-input-box").first().boundingBox();
  assert.ok(inputBox, "应有 Excel 单元格输入浮层");
  await page.mouse.click(inputBox.x + inputBox.width / 2, inputBox.y + inputBox.height / 2);
  await page.waitForTimeout(150);
  await page.keyboard.press("Delete");
  await page.keyboard.type("999");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(300);
  const after = await page.evaluate(() => ({
    value: window.MdExcelPreview.__readCell("明细数据", "H1200", "m"),
    ops: window.MdExcelPreview.__debug().opCount,
    error: !!document.querySelector(".mdgo-office-error"),
  }));
  assert.equal(after.value, before.value);
  assert.equal(after.ops, before.ops);
  assert.equal(after.error, false);
  await page.evaluate(() => window.MdExcelPreview.destroy());
  const sizeGuard = await page.evaluate(async (absPath) => {
    const originalInvoke = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = async (command, args) => {
      if (command === "get_file_meta") return { size: 81 * 1024 * 1024 };
      return originalInvoke(command, args);
    };
    let message = "";
    try {
      await window.MdExcelPreview.mount({
        container: document.getElementById("host"),
        absPath,
        relPath: "poc-workbook.xlsx",
        fileName: "poc-workbook.xlsx",
      });
    } catch (error) {
      message = String(error?.message || error);
    }
    window.__TAURI__.core.invoke = originalInvoke;
    const output = { message, errorShown: !!document.querySelector(".mdgo-office-error") };
    window.MdExcelPreview.destroy();
    return output;
  }, xlsx);
  assert.match(sizeGuard.message, /超过只读查看器上限/);
  assert.equal(sizeGuard.errorShown, true);
  // 这次是故意触发的大小护栏，查看器会 console.error 记录失败原因；清掉后
  // 继续检查后续正常流程没有未预期错误。
  consoleErrors.length = 0;

  // Worker 取消与超时：解析期间 destroy() 应终止 Worker 且不抛未处理异常。
  const canceled = await page.evaluate(async (absPath) => {
    const pending = window.MdExcelPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook.xlsx",
      fileName: "poc-workbook.xlsx",
    });
    for (let i = 0; i < 500 && !window.MdExcelPreview.__debug().parsing; i += 1) {
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    const parsing = window.MdExcelPreview.__debug().parsing;
    window.MdExcelPreview.destroy();
    const result = await pending.then((value) => value, (error) => String(error?.message || error));
    return { parsing, result, active: window.MdExcelPreview.__debug().active };
  }, xlsx);
  assert.equal(canceled.parsing, true);
  assert.equal(canceled.result, false);
  assert.equal(canceled.active, false);

  const timedOut = await page.evaluate(async (absPath) => {
    try {
      await window.MdExcelPreview.mount({
        container: document.getElementById("host"),
        absPath,
        relPath: "poc-workbook.xlsx",
        fileName: "poc-workbook.xlsx",
        parseTimeoutMs: 1,
      });
      return { message: "" };
    } catch (error) {
      return { message: String(error?.message || error) };
    }
  }, xlsx);
  assert.match(timedOut.message, /解析超时/);
  await page.evaluate(() => window.MdExcelPreview.destroy());
  consoleErrors.length = 0;

  // 加载过渡态应与 PDF 查看器共用同一套 loading DOM/CSS。
  const loadingUI = await page.evaluate(async (absPath) => {
    const originalInvoke = window.__TAURI__.core.invoke;
    let releaseMeta;
    const gate = new Promise((resolve) => { releaseMeta = resolve; });
    window.__TAURI__.core.invoke = async (command, args) => {
      if (command === "get_file_meta") {
        await gate;
        return { size: 1024 };
      }
      return originalInvoke(command, args);
    };
    const pending = window.MdExcelPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook.xlsx",
      fileName: "poc-workbook.xlsx",
    });
    let snapshot = null;
    for (let i = 0; i < 200; i += 1) {
      const loader = document.querySelector("#host .mdgo-pdf-loading");
      if (loader) {
        snapshot = {
          className: loader.className,
          role: loader.getAttribute("role"),
          live: loader.getAttribute("aria-live"),
          text: loader.textContent.trim(),
          spinnerClass: loader.querySelector(".mdgo-pdf-spinner")?.className,
          spinnerHidden: loader.querySelector(".mdgo-pdf-spinner")?.getAttribute("aria-hidden"),
          hasOldOfficeLoading: !!document.querySelector("#host .mdgo-office-loading"),
        };
        break;
      }
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    releaseMeta();
    const mounted = await pending.then((value) => value, (error) => String(error?.message || error));
    window.__TAURI__.core.invoke = originalInvoke;
    window.MdExcelPreview.destroy();
    return { snapshot, mounted };
  }, xlsx);
  assert.equal(loadingUI.mounted, true);
  assert.equal(loadingUI.snapshot?.className, "mdgo-pdf-loading");
  assert.equal(loadingUI.snapshot?.role, "status");
  assert.equal(loadingUI.snapshot?.live, "polite");
  assert.equal(loadingUI.snapshot?.text, "正在加载中…");
  assert.equal(loadingUI.snapshot?.spinnerClass, "mdgo-pdf-spinner");
  assert.equal(loadingUI.snapshot?.spinnerHidden, "true");
  assert.equal(loadingUI.snapshot?.hasOldOfficeLoading, false);
  consoleErrors.length = 0;

  // ── 旧版 .xls 经 SheetJS→XLSX→同一 FortuneSheet 查看器 ──
  await page.evaluate(async (absPath) => {
    await window.MdExcelPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook.xls",
      fileName: "poc-workbook.xls",
    });
  }, xls);
  const xlsState = await page.evaluate(() => window.MdExcelPreview.__debug());
  assert.equal(xlsState.active, true);
  // SheetJS CE 不暴露 BIFF 冻结窗格元数据，.xls 转换后的冻结数允许为 0；
  // 工作表、可见性、合并、值、公式与选区等统一查看器能力仍需一致。
  assert.deepEqual(xlsState.adapterInfo.stats, { worksheets: 3, visibleWorksheets: 2, merged: 3, frozen: 0 });
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "F4", "m")), "¥5,140.00");
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "K1", "m")), "999");
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "F4", "v")), 5140);
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "G4", "m")), "FALSE");
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__readCell("销售总览", "G28", "m")), "TRUE");
  const excelHeader = await page.evaluate(() => {
    const bar = document.querySelector(".excel-preview-bar");
    const help = bar.querySelector(".excel-preview-help");
    const demo = bar.querySelector(".excel-preview-demo");
    const tabs = [...bar.querySelectorAll(".excel-preview-sheet-tab")];
    return {
      barText: bar.textContent,
      hasTitleText: bar.textContent.includes("表格预览"),
      hasPreviewTextNode: [...bar.querySelectorAll("*")].some((el) => el.children.length === 0 && el.textContent === "表格预览"),
      helpLabel: help?.getAttribute("aria-label"),
      helpTooltip: help?.getAttribute("data-tippy-content"),
      helpRole: help?.getAttribute("role"),
      helpClass: help?.className,
      helpIcon: help?.textContent,
      demoText: demo?.textContent.trim() || "",
      demoClass: demo?.className || "",
      demoId: demo?.id || "",
      zoomRatio: bar.querySelector(".excel-preview-zoom-ratio")?.textContent.trim() || "",
      zoomButtons: bar.querySelectorAll(".excel-preview-zoom-btn").length,
      zoomOutLabel: bar.querySelector(".excel-preview-zoom-out")?.getAttribute("aria-label") || "",
      zoomInLabel: bar.querySelector(".excel-preview-zoom-in")?.getAttribute("aria-label") || "",
      tabNames: tabs.map((tab) => tab.textContent),
      tabRoles: tabs.map((tab) => tab.getAttribute("role")),
      activeTab: tabs.find((tab) => tab.classList.contains("active"))?.textContent || "",
      hasBottomSheetArea: !!document.querySelector(".excel-preview-root .luckysheet-sheet-area"),
      hasInlineTooltipCss: !!help && getComputedStyle(help, "::after").content !== "none",
    };
  });
  assert.equal(excelHeader.hasTitleText, false, "header 不应再显示“表格预览”文字");
  assert.equal(excelHeader.hasPreviewTextNode, false);
  assert.deepEqual(excelHeader.tabNames, ["销售总览", "明细数据"], "顶部 header 显示可见工作表页签（隐藏表不显示）");
  assert.deepEqual(excelHeader.tabRoles, ["tab", "tab"]);
  assert.equal(excelHeader.activeTab, "销售总览");
  assert.equal(excelHeader.hasBottomSheetArea, false, "底部 SheetTab 应已关闭");
  assert.ok(excelHeader.helpLabel.includes("只读查看"));
  assert.equal(excelHeader.helpTooltip, excelHeader.helpLabel);
  assert.equal(excelHeader.helpRole, "img");
  assert.match(excelHeader.helpClass, /\bsetting-help\b/);
  assert.equal(excelHeader.helpIcon, "ⓘ");
  assert.equal(excelHeader.demoText, "演示");
  assert.equal(excelHeader.demoId, "excel-preview-demo-btn");
  assert.match(excelHeader.demoClass, /\bbtn\b/);
  assert.match(excelHeader.demoClass, /\bbtn-orange\b/);
  assert.match(excelHeader.demoClass, /\bbtn-sm\b/);
  assert.equal(excelHeader.zoomRatio, "100%");
  assert.equal(excelHeader.zoomButtons, 2, "放大/缩小按钮应在顶部 header 恢复");
  assert.equal(excelHeader.zoomOutLabel, "缩小");
  assert.equal(excelHeader.zoomInLabel, "放大");
  assert.equal(excelHeader.hasInlineTooltipCss, false);
  assert.ok(!excelHeader.barText.includes("只读查看 · 可选区"));

  // 顶部页签切换：点击后真正激活对应 sheet，并同步高亮。
  const tabSwitch = await page.evaluate(async () => {
    const tabByName = (name) => [...document.querySelectorAll(".excel-preview-bar .excel-preview-sheet-tab")]
      .find((tab) => tab.textContent === name);
    const snapshot = () => ({
      currentSheet: window.MdExcelPreview.__debug().currentSheet,
      activeTab: document.querySelector(".excel-preview-bar .excel-preview-sheet-tab.active")?.textContent || "",
    });
    const before = snapshot();
    tabByName("明细数据")?.click();
    await new Promise((resolve) => setTimeout(resolve, 500));
    const afterSwitch = snapshot();
    tabByName("销售总览")?.click();
    await new Promise((resolve) => setTimeout(resolve, 500));
    return { before, afterSwitch, afterBack: snapshot() };
  });
  assert.equal(tabSwitch.before.currentSheet, "销售总览");
  assert.equal(tabSwitch.afterSwitch.currentSheet, "明细数据");
  assert.equal(tabSwitch.afterSwitch.activeTab, "明细数据");
  assert.equal(tabSwitch.afterBack.currentSheet, "销售总览");
  assert.equal(tabSwitch.afterBack.activeTab, "销售总览");

  // 不提供页签键盘切换快捷键：方向键 / Home / End 不应改变当前 sheet。
  await page.evaluate(() => document.querySelector(".excel-preview-sheet-tab.active")?.focus());
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("Home");
  await page.keyboard.press("End");
  await page.waitForTimeout(300);
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__debug().currentSheet), "销售总览");
  await page.evaluate(() => document.activeElement?.blur());

  // 顶部缩放控件：与 FortuneSheet 内置 zoomRatio 联动，百分比可打开预设菜单。
  const zoomUi = await page.evaluate(async () => {
    const ratioBtn = document.querySelector(".excel-preview-zoom-ratio");
    const inBtn = document.querySelector(".excel-preview-zoom-in");
    const outBtn = document.querySelector(".excel-preview-zoom-out");
    const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    const snapshot = () => ({
      label: ratioBtn.textContent.trim(),
      zoom: window.MdExcelPreview.__debug().zoom,
    });
    const initial = snapshot();
    inBtn.click();
    await sleep(250);
    const zoomedIn = snapshot();
    outBtn.click();
    await sleep(250);
    const zoomedOut = snapshot();
    ratioBtn.click();
    await sleep(50);
    const menuOptions = [...document.querySelectorAll(".excel-preview-zoom-option")]
      .map((option) => option.textContent.trim());
    return { initial, zoomedIn, zoomedOut, menuOptions, expanded: ratioBtn.getAttribute("aria-expanded") };
  });
  assert.deepEqual(zoomUi.initial, { label: "100%", zoom: 1 });
  assert.equal(zoomUi.zoomedIn.label, "110%");
  assert.equal(zoomUi.zoomedIn.zoom, 1.1);
  assert.equal(zoomUi.zoomedOut.label, "100%");
  assert.ok(zoomUi.menuOptions.includes("150%"), "点击百分比应打开缩放预设菜单");
  assert.equal(zoomUi.expanded, "true");
  // 用真实鼠标命中预设项：确认缩放菜单浮在 FortuneSheet 画布之上、可点击。
  await page.locator(".excel-preview-zoom-option", { hasText: "150%" }).click();
  await page.waitForTimeout(250);
  const zoomPreset = await page.evaluate(() => ({
    label: document.querySelector(".excel-preview-zoom-ratio").textContent.trim(),
    zoom: window.MdExcelPreview.__debug().zoom,
    expanded: document.querySelector(".excel-preview-zoom-ratio").getAttribute("aria-expanded"),
  }));
  assert.equal(zoomPreset.label, "150%");
  assert.equal(zoomPreset.zoom, 1.5);
  assert.equal(zoomPreset.expanded, "false", "选择预设后菜单应关闭");

  // 演示模式通过 getZoom / setZoom 驱动 FortuneSheet 自身的 zoomRatio（不是 CSS zoom）。
  const zoomApi = await page.evaluate(async () => {
    const before = window.MdExcelPreview.getZoom();
    window.MdExcelPreview.setZoom(1.2);
    await new Promise((resolve) => setTimeout(resolve, 150));
    const after = {
      zoom: window.MdExcelPreview.__debug().zoom,
      label: document.querySelector(".excel-preview-zoom-ratio").textContent.trim(),
    };
    window.MdExcelPreview.setZoom(1.5);
    await new Promise((resolve) => setTimeout(resolve, 150));
    return { before, after, restored: window.MdExcelPreview.getZoom() };
  });
  assert.equal(zoomApi.before, 1.5);
  assert.equal(zoomApi.after.zoom, 1.2);
  assert.equal(zoomApi.after.label, "120%");
  assert.equal(zoomApi.restored, 1.5);

  // 缩放按 sheet 记忆（与 FortuneSheet 内置 ZoomControl 一致），切回后恢复。
  const zoomPerSheet = await page.evaluate(async () => {
    const tabByName = (name) => [...document.querySelectorAll(".excel-preview-sheet-tab")]
      .find((tab) => tab.textContent === name);
    const snapshot = () => ({
      label: document.querySelector(".excel-preview-zoom-ratio").textContent.trim(),
      zoom: window.MdExcelPreview.__debug().zoom,
    });
    tabByName("明细数据").click();
    await new Promise((resolve) => setTimeout(resolve, 400));
    const otherSheet = snapshot();
    tabByName("销售总览").click();
    await new Promise((resolve) => setTimeout(resolve, 400));
    return { otherSheet, back: snapshot() };
  });
  assert.equal(zoomPerSheet.otherSheet.zoom, 1);
  assert.equal(zoomPerSheet.otherSheet.label, "100%");
  assert.equal(zoomPerSheet.back.zoom, 1.5);
  assert.equal(zoomPerSheet.back.label, "150%");

  // 查看器不提供键盘缩放快捷键：Ctrl+'+' 不改变缩放比例与百分比。
  await page.evaluate(() => {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "+", ctrlKey: true, bubbles: true, cancelable: true }));
  });
  await page.waitForTimeout(200);
  assert.equal(await page.evaluate(() => window.MdExcelPreview.__debug().zoom), 1.5);
  assert.equal(
    await page.evaluate(() => document.querySelector(".excel-preview-zoom-ratio").textContent.trim()),
    "150%",
  );

  // 演示按钮：UI 与系统 #demo-btn 一致（btn btn-orange btn-sm），点击调用系统 toggleDemoMode。
  await page.evaluate(() => {
    window.__demoToggleCount = 0;
    window.toggleDemoMode = () => { window.__demoToggleCount += 1; };
  });
  await page.click(".excel-preview-demo");
  assert.equal(await page.evaluate(() => window.__demoToggleCount), 1, "演示按钮应调用系统 toggleDemoMode");
  await page.hover(".excel-preview-help");
  await page.waitForTimeout(200);
  const tippyState = await page.evaluate(() => {
    const box = document.querySelector(".tippy-box");
    const help = document.querySelector(".excel-preview-help");
    return {
      exists: !!box,
      theme: box?.getAttribute("data-theme") || "",
      text: box?.textContent || "",
    };
  });
  assert.equal(tippyState.exists, true, "help 应使用系统 Tippy 浮层");
  assert.match(tippyState.theme, /\bcustom\b/);
  assert.equal(tippyState.text, excelHeader.helpLabel);
  await page.evaluate(() => window.MdExcelPreview.destroy());
  assert.equal(await page.evaluate(() => !!document.querySelector(".tippy-box")), false, "卸载查看器应清理 Tippy 浮层");
  consoleErrors.length = 0;

  // ── Word 只读查看器 ──
  await page.evaluate(async (absPath) => {
    await window.MdWordPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook.docx",
      fileName: "poc-workbook.docx",
    });
  }, docx);
  assert.equal(await page.evaluate(() => window.MdWordPreview.isActive()), true);
  const wordLocated = await page.evaluate(async () => {
    const ok = await window.MdWordPreview.locate({
      kind: "word",
      part: "word/document.xml",
      story: "body",
      heading_path: ["第一章 测试文档"],
      block_path: [1],
      quote: "这是第一段正文。用于验证 Word 只读查看器定位。",
    });
    return { ok, target: !!document.querySelector(".mdgo-word-located-target") };
  });
  assert.deepEqual(wordLocated, { ok: true, target: true });
  // 同一段文字在两个标题下重复出现时，block_path + heading_path 必须
  // 选中第二个正文块，而不能只按 quote 选第一条。
  const duplicateLocated = await page.evaluate(async () => {
    const ok = await window.MdWordPreview.locate({
      kind: "word",
      part: "word/document.xml",
      story: "body",
      heading_path: ["第二章 重复内容"],
      block_path: [5],
      quote: "这是第一段正文。用于验证 Word 只读查看器定位。",
    });
    const target = document.querySelector(".mdgo-word-located-target");
    const blocks = [...document.querySelectorAll(".mdgo-word-docx article")][0]?.children || [];
    return { ok, index: target ? [...blocks].indexOf(target) : -1 };
  });
  assert.equal(duplicateLocated.ok, true);
  assert.equal(duplicateLocated.index, 5);
  const wordSelection = await page.evaluate(() => {
    const p = [...document.querySelectorAll(".mdgo-word-docx p")]
      .find((el) => el.textContent.includes("这是第一段正文"));
    if (!p) return false;
    const range = document.createRange();
    range.selectNodeContents(p);
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
    return selection.toString();
  });
  assert.ok(wordSelection.includes("这是第一段正文"));
  await page.waitForTimeout(300);
  const wordContext = await page.evaluate(() => window.MdWordPreview.getAgentContext());
  assert.equal(wordContext.kind, "word");
  assert.match(wordContext.selection.text, /这是第一段正文/);
  assert.ok(
    Array.isArray(wordContext.selection.heading_path)
      && wordContext.selection.heading_path.some((heading) => heading.includes("第一章")),
    "Word 选区应带当前标题路径",
  );

  // ── Word 完整预览回归：富 fixture 覆盖页眉页脚/多页/行内格式/表格合并/图片/列表/制表位 ──
  await page.evaluate(() => window.MdWordPreview.destroy());
  await page.evaluate(async (absPath) => {
    await window.MdWordPreview.mount({
      container: document.getElementById("host"),
      absPath,
      relPath: "poc-workbook-rich.docx",
      fileName: "poc-workbook-rich.docx",
    });
  }, richDocx);
  assert.equal(await page.evaluate(() => window.MdWordPreview.isActive()), true);
  const rich = await page.evaluate(() => {
    const root = document.querySelector(".mdgo-word-docx");
    const sections = [...root.querySelectorAll(".docx-wrapper > section.docx")];
    const imgs = [...root.querySelectorAll("img")];
    const tds = [...root.querySelectorAll("td")];
    const tabStops = root.querySelectorAll(".docx-tab-stop");
    const bullets = root.querySelectorAll('p[class*="docx_listbullet"]');
    const numbers = root.querySelectorAll('p[class*="docx_listnumber"]');
    const bold = [...root.querySelectorAll("span")].some((span) => {
      const weight = getComputedStyle(span).fontWeight;
      return weight === "700" || weight === "bold";
    });
    return {
      sectionCount: sections.length,
      sectionMarginBottom: sections.length ? getComputedStyle(sections[0]).marginBottom : "",
      hasHeader: root.textContent.includes("页眉：Word 只读预览回归"),
      hasFooter: root.textContent.includes("页脚：只读预览"),
      imgCount: imgs.length,
      imgIsBase64: imgs.every((img) => String(img.getAttribute("src") || "").startsWith("data:image/")),
      merged: tds.some((td) => td.getAttribute("colspan") === "3"),
      tabStopCount: tabStops.length,
      bulletCount: bullets.length,
      numberCount: numbers.length,
      bold,
    };
  });
  assert.equal(rich.sectionCount, 2, "换页应产生 2 个 section.docx 页面");
  assert.equal(rich.sectionMarginBottom, "0px", "页间距应只由 wrapper gap 控制，不能叠加 section margin-bottom");
  assert.equal(rich.hasHeader, true, "应渲染页眉");
  assert.equal(rich.hasFooter, true, "应渲染页脚");
  assert.equal(rich.imgCount, 1, "应渲染图片");
  assert.equal(rich.imgIsBase64, true, "图片应以 data:image base64 内联，不产生外部/远程请求");
  assert.equal(rich.merged, true, "应保留表格合并单元格（colspan）");
  assert.equal(rich.tabStopCount, 2, "experimental 制表位应生成 .docx-tab-stop");
  assert.equal(rich.bulletCount, 2, "应渲染项目符号列表");
  assert.equal(rich.numberCount, 2, "应渲染编号列表");
  assert.equal(rich.bold, true, "应渲染加粗行内格式");
  await page.evaluate(() => window.MdWordPreview.destroy());

  // 回归：FortuneSheet 的右侧滚动条 z-index=1003，不能盖住右侧小助手开关
  // （.doc-qa-toggle-btn 必须处于更高的 1004 层）。
  const hitPage = await browser.newPage({ viewport: { width: 1360, height: 1000 } });
  try {
    await hitPage.goto(pageUrl, { waitUntil: "networkidle" });
    await hitPage.waitForFunction(() => window.MdExcelPreview && window.MdWordPreview, null, { timeout: 15000 });
    await hitPage.addStyleTag({ path: path.join(repoRoot, "css_js", "main.css") });
    await hitPage.evaluate(async (absPath) => {
      await window.MdExcelPreview.mount({
        container: document.getElementById("host"),
        absPath,
        relPath: "poc-workbook.xlsx",
        fileName: "poc-workbook.xlsx",
      });
    }, xlsx);
    await hitPage.waitForFunction(() => {
      const rect = document.querySelector(".luckysheet-scrollbar-y")?.getBoundingClientRect();
      return rect && rect.width > 0 && rect.height > 0;
    }, null, { timeout: 10000 });
    await hitPage.waitForTimeout(800);
    await hitPage.evaluate(() => {
      const btn = document.createElement("div");
      btn.id = "doc-qa-toggle-btn";
      btn.className = "doc-qa-toggle-btn";
      btn.textContent = "›";
      window.__docQaToggleClicks = 0;
      btn.addEventListener("click", () => { window.__docQaToggleClicks += 1; });
      document.body.appendChild(btn);
    });
    const hit = await hitPage.evaluate(() => {
      const btn = document.getElementById("doc-qa-toggle-btn");
      const scrollbar = document.querySelector(".luckysheet-scrollbar-y");
      const br = btn.getBoundingClientRect();
      const sr = scrollbar.getBoundingClientRect();
      const x = Math.round(br.left + br.width / 2);
      const y = Math.round(br.top + br.height / 2);
      const top = document.elementFromPoint(x, y);
      return {
        x, y,
        topId: top?.id || "",
        topClass: String(top?.className || ""),
        toggleZ: getComputedStyle(btn).zIndex,
        scrollZ: getComputedStyle(scrollbar).zIndex,
        overlaps: br.left < sr.right && br.right > sr.left && br.top < sr.bottom && br.bottom > sr.top,
      };
    });
    assert.equal(hit.overlaps, true, "测试应覆盖滚动条与小助手开关的重叠区域");
    assert.equal(hit.scrollZ, "1003");
    assert.equal(hit.toggleZ, "1004");
    assert.equal(hit.topId, "doc-qa-toggle-btn", `滚动条不应挡住按钮，命中为 ${hit.topClass}`);
    await hitPage.mouse.click(hit.x, hit.y);
    assert.equal(await hitPage.evaluate(() => window.__docQaToggleClicks), 1, "点击应到达小助手开关");
  } finally {
    await hitPage.close();
  }

  assert.deepEqual(pageErrors, []);
  assert.deepEqual(consoleErrors, []);
  console.log("Office UI regression passed:", JSON.stringify({
    excel: {
      stats: excelState.adapterInfo.stats,
      xlsStats: xlsState.adapterInfo.stats,
      selection: excelLocated.debug.selection,
      readOnly: { before: before.value, after: after.value, ops: after.ops },
    },
    word: { locate: wordLocated, selectionChars: wordContext.selection.text.length },
  }));
} finally {
  if (browser) await browser.close();
  server.kill();
}
