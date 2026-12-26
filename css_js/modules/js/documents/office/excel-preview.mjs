/**
 * Excel 只读查看器（FortuneSheet + ExcelJS 显示模型适配器）。
 *
 * 使用 package-local 的 ExcelJS 适配器，而不是 FortuneExcel：保留冻结窗格、
 * 公式保存值和布尔显示；不执行公式，不放编辑入口。重型依赖在 mount 时按需加载。
 */
import { readOfficeFile } from "./file-access.mjs";

const state = {
    seq: 0,
    host: null,
    absPath: "",
    relPath: "",
    fileName: "",
    previousOverflow: "",
    reactRoot: null,
    apiRef: null,
    active: false,
    ready: false,
    selection: null,
    selectionTimer: 0,
    opCount: 0,
    adapterInfo: null,
    worker: null,
    cancelWorker: null,
    helpTip: null,
};

function escapeHtml(value) {
    return String(value ?? "")
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;");
}

function setLoading(container, message = "正在加载中…") {
    // 与 PDF 查看器共用同一套加载态结构、旋转指示器和样式变量。
    container.innerHTML = `<div class="mdgo-pdf-loading" role="status" aria-live="polite">
        <span class="mdgo-pdf-spinner" aria-hidden="true"></span>
        <span>${escapeHtml(message)}</span>
    </div>`;
}

function showError(container, error) {
    const detail = error?.message || String(error || "未知错误");
    container.innerHTML = `<div class="mdgo-office-error" role="alert">
        <div><div>Excel 工作簿打开失败</div><div style="font-size:12px;margin-top:6px;">${escapeHtml(detail)}</div>
        <div style="font-size:12px;margin-top:8px;color:#64748b;">可重新打开；若仍失败，可切换文本视图查看已抽取的文字。</div></div>
    </div>`;
}

function delay(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitFor(predicate, timeoutMs = 5000, intervalMs = 50) {
    const started = Date.now();
    while (Date.now() - started < timeoutMs) {
        try {
            if (await predicate()) return true;
        } catch (_) { /* React may be between commits. */ }
        await delay(intervalMs);
    }
    return false;
}

const EXCEL_PARSE_TIMEOUT_MS = 30_000;

/**
 * 在可终止的 module Worker 中解析 Excel。
 * - 超时：terminate Worker 并 reject；
 * - 切换文件/调用 destroy：cancelWorker 终止并 reject；
 * - 成功：带出纯数据模型，同时释放 Worker 内存。
 */
function parseWorkbookInWorker(bytes, timeoutMs = EXCEL_PARSE_TIMEOUT_MS, legacyXls = false) {
    return new Promise((resolve, reject) => {
        let worker;
        try {
            worker = new Worker(new URL("./excel-worker.mjs", import.meta.url), { type: "module" });
        } catch (error) {
            reject(error);
            return;
        }
        let settled = false;
        let timer = 0;
        const cleanup = () => {
            clearTimeout(timer);
            timer = 0;
            if (state.worker === worker) state.worker = null;
            if (state.cancelWorker === cancel) state.cancelWorker = null;
        };
        const succeed = (result) => {
            if (settled) return;
            settled = true;
            cleanup();
            try { worker.terminate(); } catch (_) { /* ignore */ }
            resolve(result);
        };
        const fail = (error) => {
            if (settled) return;
            settled = true;
            cleanup();
            try { worker.terminate(); } catch (_) { /* ignore */ }
            reject(error);
        };
        const cancel = (reason = "Excel 解析已取消") => fail(new Error(reason));
        state.worker = worker;
        state.cancelWorker = cancel;
        worker.onmessage = (event) => {
            const data = event.data || {};
            if (data.ok) {
                succeed(data.result);
            } else {
                const error = new Error(data.error?.message || "Excel 解析失败");
                error.name = data.error?.name || "Error";
                fail(error);
            }
        };
        worker.onerror = (event) => {
            const error = new Error(event.message || "Excel 解析 Worker 异常");
            error.name = event.error?.name || "WorkerError";
            fail(error);
        };
        worker.onmessageerror = () => fail(new Error("Excel 解析 Worker 返回不可读取的数据"));
        timer = setTimeout(() => {
            const error = new Error("Excel 解析超时（30 秒），已终止解析");
            error.name = "ExcelParseTimeoutError";
            fail(error);
        }, timeoutMs);
        try {
            worker.postMessage({ bytes, legacyXls }, [bytes.buffer]);
        } catch (error) {
            fail(error);
        }
    });
}

function getApi() {
    return state.apiRef?.current || null;
}

function columnName(column) {
    let name = "";
    let value = column + 1;
    while (value > 0) {
        const remainder = (value - 1) % 26;
        name = String.fromCharCode(65 + remainder) + name;
        value = Math.floor((value - 1) / 26);
    }
    return name;
}

function parseColumn(letters) {
    let value = 0;
    for (const char of letters.toUpperCase()) value = value * 26 + (char.charCodeAt(0) - 64);
    return value - 1;
}

function parseA1Range(range) {
    const match = /^\s*\$?([A-Za-z]+)\$?(\d+)(?::\$?([A-Za-z]+)\$?(\d+))?\s*$/.exec(String(range || ""));
    if (!match) return null;
    const startRow = Number(match[2]) - 1;
    const startCol = parseColumn(match[1]);
    const endRow = match[4] ? Number(match[4]) - 1 : startRow;
    const endCol = match[3] ? parseColumn(match[3]) : startCol;
    if (![startRow, startCol, endRow, endCol].every(Number.isInteger) || startRow < 0 || startCol < 0) return null;
    return {
        startRow: Math.min(startRow, endRow),
        startCol: Math.min(startCol, endCol),
        endRow: Math.max(startRow, endRow),
        endCol: Math.max(startCol, endCol),
    };
}

function protectSheets(sheets) {
    return (sheets || []).map((sheet) => ({
        ...sheet,
        config: {
            ...(sheet.config || {}),
            authority: {
                ...(sheet.config?.authority || {}),
                sheet: 1,
                selectLockedCells: 1,
                selectunLockedCells: 1,
            },
        },
    }));
}

function selectionSnapshot() {
    const api = getApi();
    if (!state.active || !api?.getSelection) return null;
    let selection;
    try {
        selection = (api.getSelection() || [])[0];
        if (!selection?.row || !selection?.column) return null;
        const [startRow, endRow] = selection.row;
        const [startCol, endCol] = selection.column;
        const sheet = api.getSheet();
        if (!sheet || !Number.isInteger(startRow) || !Number.isInteger(startCol)) return null;
        const range = `${columnName(startCol)}${startRow + 1}:${columnName(endCol)}${endRow + 1}`;
        const maxCells = 240;
        const lines = [];
        let visited = 0;
        let truncated = false;
        for (let row = startRow; row <= endRow; row += 1) {
            if (visited >= maxCells) { truncated = true; break; }
            const parts = [];
            for (let col = startCol; col <= endCol; col += 1) {
                if (visited >= maxCells) { truncated = true; break; }
                visited += 1;
                let value;
                try { value = api.getCellValue(row, col, { id: sheet.id, type: "m" }); } catch (_) { value = ""; }
                parts.push(value == null ? "" : String(value));
            }
            lines.push(parts.join("\t"));
        }
        const text = lines.join("\n").trim();
        return {
            kind: "excel-range",
            sheet_name: sheet.name,
            range,
            text: text || `（选中区域 ${range}，当前无可见文本）`,
            truncated,
        };
    } catch (_) {
        return null;
    }
}

function reportSelection() {
    if (!state.active) return;
    state.selection = selectionSnapshot();
    try { window.refreshDocQaSelectionHint?.(); } catch (_) { /* ignore */ }
}

function scheduleSelectionReport() {
    clearTimeout(state.selectionTimer);
    state.selectionTimer = setTimeout(reportSelection, 30);
}

function destroy() {
    state.seq += 1;
    try { state.cancelWorker?.("Excel 解析已取消（切换文件或离开视图）"); } catch (_) { /* ignore */ }
    state.worker = null;
    state.cancelWorker = null;
    try { state.helpTip?.destroy?.(); } catch (_) { /* ignore */ }
    state.helpTip = null;
    state.active = false;
    state.ready = false;
    clearTimeout(state.selectionTimer);
    state.selectionTimer = 0;
    try { window.docQaClearViewerSelection?.(); } catch (_) { /* ignore */ }
    try { state.reactRoot?.unmount?.(); } catch (_) { /* ignore */ }
    state.reactRoot = null;
    state.apiRef = null;
    state.selection = null;
    if (state.host) {
        try {
            state.host.innerHTML = "";
            state.host.classList.remove("mdgo-office-host");
            state.host.style.overflow = state.previousOverflow || "";
        } catch (_) { /* ignore */ }
    }
    state.host = null;
    state.absPath = "";
    state.relPath = "";
    state.fileName = "";
    window.__mdgoOfficeViewerActive = false;
    window.__mdgoOfficeViewerKind = null;
}

function ExcelView({ React, Workbook, sheets, onReady, onOp }) {
    const ref = React.useRef(null);
    const hooks = React.useMemo(() => ({
        afterSelectionChange: () => scheduleSelectionReport(),
        beforeUpdateCell: () => false,
        beforePaste: () => false,
        beforeAddSheet: () => false,
        beforeDeleteSheet: () => false,
        beforeUpdateSheetName: () => false,
    }), []);

    React.useEffect(() => {
        if (!ref.current) return undefined;
        state.apiRef = ref;
        onReady();
        return undefined;
    }, [onReady]);

    return React.createElement(Workbook, {
        ref,
        data: sheets,
        allowEdit: false,
        showToolbar: false,
        showFormulaBar: false,
        showSheetTabs: true,
        showStatisticBar: false,
        cellContextMenu: [],
        headerContextMenu: [],
        sheetTabContextMenu: [],
        filterContextMenu: [],
        lang: "zh",
        hooks,
        onOp,
    });
}

async function mount({ container, absPath, relPath, fileName, parseTimeoutMs = EXCEL_PARSE_TIMEOUT_MS }) {
    destroy();
    const seq = state.seq;
    state.host = container;
    state.absPath = absPath;
    state.relPath = relPath;
    state.fileName = fileName;
    state.opCount = 0;
    state.selection = null;
    state.previousOverflow = container.style.overflow;
    container.style.overflow = "hidden";
    container.classList.add("mdgo-office-host");
    setLoading(container);

    try {
        const { bytes } = await readOfficeFile(absPath);
        if (seq !== state.seq) return false;
        setLoading(container);

        // main.html 的 Monaco loader 在 window 上留下了 AMD define。FortuneSheet 的
        // UMD 依赖 numeral 会检测 define.amd 并调用 define(factory)，在 ES module
        // 脚本里触发 “Can only have one anonymous define call per script file”。
        // 仅在加载这段第三方模块期间临时隐藏 AMD define，完成后立即恢复，避免
        // 影响 Monaco 自己的模块加载。
        let React, fortune, reactDom;
        const hadDefine = typeof window.define !== "undefined";
        const savedDefine = window.define;
        try {
            if (hadDefine) window.define = undefined;
            [{ default: React }, fortune, reactDom] = await Promise.all([
                import("react"),
                import("@fortune-sheet/react"),
                import("react-dom/client"),
            ]);
            if (seq !== state.seq) return false;
            // 动态加载 FortuneSheet 的样式：避免未打开 Excel 的页面承担这份样式。
            await import("@fortune-sheet/react/dist/index.css");
        } finally {
            if (hadDefine) window.define = savedDefine;
        }
        if (seq !== state.seq) return false;

        // 解析在独立 Worker 中进行；此时主线程仍可响应滚动、切换文件与取消。
        const legacyXls = /\.xls$/i.test(fileName || absPath || "");
        const converted = await parseWorkbookInWorker(bytes, parseTimeoutMs, legacyXls);
        if (seq !== state.seq) return false;
        state.adapterInfo = {
            stats: converted.stats,
            missingFormulaResults: converted.missingFormulaResults,
            unsupported: converted.unsupported,
        };
        state.selection = null;

        const helpText = "只读查看 · 可选区与定位；图表、条件格式、图片不显示，超链接仅文字";
        container.innerHTML = `<div class="excel-preview-root">
            <div class="excel-preview-bar" role="note">
                <strong>表格预览</strong>
                <span class="setting-help excel-preview-help" tabindex="0" role="img" aria-label="${escapeHtml(helpText)}" data-tippy-content="${escapeHtml(helpText)}">ⓘ</span>
            </div>
            <div class="excel-preview-host"></div>
        </div>`;
        const host = container.querySelector(".excel-preview-host");
        if (!host) throw new Error("无法创建表格容器");
        const helpEl = container.querySelector(".excel-preview-help");
        if (helpEl && typeof window.tippy === "function") {
            try {
                state.helpTip = window.tippy(helpEl, {
                    theme: "custom",
                    placement: "bottom-start",
                    maxWidth: 380,
                    appendTo: () => document.body,
                    allowHTML: false,
                });
            } catch (_) { /* tippy 不可用时仍保留 aria-label 的静态帮助文本 */ }
        }
        const reactRoot = reactDom.createRoot(host);
        state.reactRoot = reactRoot;
        const onReady = () => {
            if (seq !== state.seq) return;
            state.active = true;
            state.ready = true;
            window.__mdgoOfficeViewerActive = true;
            window.__mdgoOfficeViewerKind = "excel";
            reportSelection();
        };
        const onOp = (ops) => {
            state.opCount += Array.isArray(ops) ? ops.length : 0;
        };
        reactRoot.render(React.createElement(ExcelView, {
            React,
            Workbook: fortune.Workbook,
            sheets: protectSheets(converted.sheets),
            onReady,
            onOp,
        }));
        const ready = await waitFor(() => state.active && state.ready, 12000);
        if (!ready) throw new Error("表格未在预期时间内就绪");
        return true;
    } catch (error) {
        if (seq !== state.seq) return false;
        console.error("[excel-preview] 打开失败:", error);
        try { state.reactRoot?.unmount?.(); } catch (_) { /* ignore */ }
        state.reactRoot = null;
        state.active = false;
        state.ready = false;
        window.__mdgoOfficeViewerActive = false;
        window.__mdgoOfficeViewerKind = null;
        showError(container, error);
        throw error;
    }
}

async function locate(locator) {
    if (!state.active || !locator || locator.kind !== "excel") return false;
    const api = getApi();
    if (!api) return false;
    const all = api.getAllSheets?.() || [];
    let sheet = null;
    if (locator.sheet_id != null) sheet = all.find((item) => String(item.id) === String(locator.sheet_id));
    if (!sheet) sheet = all.find((item) => item.name === locator.sheet_name);
    if (!sheet) return false;
    const range = parseA1Range(locator.range);
    if (!range) return false;
    try {
        api.activateSheet({ id: sheet.id });
        const activated = await waitFor(() => getApi()?.getSheet?.()?.name === sheet.name, 5000);
        if (!activated) return false;
        const current = getApi();
        current.setSelection([{
            row: [range.startRow, range.endRow],
            column: [range.startCol, range.endCol],
        }], { id: sheet.id });
        // 与 POC 一致：targetRow 放到滚动区首行，冻结窗格会盖住这段；目标
        // 在冻结区外时按冻结行列数反向补偿。目标本身在冻结区时不需要补偿。
        const frozen = sheet.frozen?.range;
        const freezeRows = frozen ? Math.max(0, frozen.row_focus + 1) : 0;
        const freezeCols = frozen ? Math.max(0, frozen.column_focus + 1) : 0;
        const targetRow = range.startRow >= freezeRows ? Math.max(0, range.startRow - freezeRows) : 0;
        const targetColumn = range.startCol >= freezeCols ? Math.max(0, range.startCol - freezeCols) : 0;
        current.scroll({ targetRow, targetColumn });
        await delay(120);
        scheduleSelectionReport();
        return true;
    } catch (error) {
        console.warn("[excel-preview] 定位失败:", error);
        return false;
    }
}

function getAgentContext() {
    if (!state.active) return null;
    const snapshot = state.selection;
    return {
        viewer: "excel",
        kind: "excel",
        relPath: state.relPath,
        fileName: state.fileName,
        sheetName: snapshot?.sheet_name || "",
        selection: snapshot ? { ...snapshot } : null,
    };
}

window.MdExcelPreview = {
    mount,
    destroy,
    locate,
    getAgentContext,
    isActive: () => state.active,
    // Read-only diagnostics used by the POC/regression harness; never an editing API.
    __debug: () => ({
        active: state.active,
        ready: state.ready,
        parsing: !!state.worker,
        opCount: state.opCount,
        adapterInfo: state.adapterInfo,
        selection: state.selection,
        currentSheet: getApi()?.getSheet?.()?.name || "",
        sheets: (getApi()?.getAllSheets?.() || []).map((sheet) => ({
            id: String(sheet.id),
            name: sheet.name,
            frozen: sheet.frozen || null,
        })),
    }),
    __readCell: (sheetName, a1, type) => {
        const api = getApi();
        const sheet = (api?.getAllSheets?.() || []).find((item) => item.name === sheetName);
        const match = /^([A-Za-z]+)(\d+)$/.exec(String(a1 || ""));
        if (!api || !sheet || !match) return undefined;
        const column = parseColumn(match[1]);
        const row = Number(match[2]) - 1;
        return api.getCellValue(row, column, type ? { id: sheet.id, type } : { id: sheet.id });
    },
};

export { mount, destroy, locate, getAgentContext };
