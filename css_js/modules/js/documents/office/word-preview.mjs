/**
 * Word 只读查看器（docx-preview）。
 *
 * 模块轻量注册在 window.MdWordPreview；docx-preview 与字节读取在 mount 时
 * 才加载，不影响未打开 Word 的页面启动。查看器不接编辑器、不接受修改。
 */
import { readOfficeFile } from "./file-access.mjs";

const state = {
    seq: 0,
    host: null,
    absPath: "",
    relPath: "",
    fileName: "",
    docxRoot: null,
    scrollHost: null,
    active: false,
    ready: false,
    selectionTimer: 0,
    highlighted: null,
    highlightTimer: 0,
    boundSelection: false,
};

function toast(message, type = "warning") {
    try { window.showNotification?.(message, type); } catch (_) { /* ignore */ }
}

function escapeHtml(value) {
    return String(value ?? "")
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;");
}

function normalize(value) {
    return String(value || "").replace(/\s+/g, " ").trim();
}

function compact(value) {
    return normalize(value).replace(/[|\s\u200b\u00a0]/g, "").toLowerCase();
}

function headingLevelOf(element) {
    if (/^H[1-6]$/.test(element.tagName)) return Number(element.tagName.slice(1));
    const match = /(?:^|\s)docx_heading([1-6])(?:\s|$)/.exec(String(element.className || ""));
    return match ? Number(match[1]) : 0;
}

function headingPathBefore(element) {
    const headings = state.docxRoot.querySelectorAll("h1, h2, h3, h4, h5, h6, [class*='docx_heading']");
    const stack = [];
    for (const heading of headings) {
        if (heading === element) break;
        // compareDocumentPosition: headings after element have DOCUMENT_POSITION_PRECEDING for heading relative to element.
        if (heading.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_PRECEDING) break;
        const level = headingLevelOf(heading);
        if (!level) continue;
        while (stack.length && stack[stack.length - 1].level >= level) stack.pop();
        stack.push({ level, text: heading.textContent || "" });
    }
    return stack.map((entry) => entry.text);
}

function candidateMatchesHeading(candidate, locator) {
    const expected = Array.isArray(locator.heading_path) ? locator.heading_path.filter(Boolean) : [];
    if (!expected.length) return true;
    const actual = headingPathBefore(candidate);
    if (!actual.length) return false;
    const wanted = compact(expected[expected.length - 1]);
    const got = compact(actual[actual.length - 1]);
    return got.includes(wanted) || wanted.includes(got);
}

function topLevelBlocks() {
    const blocks = [];
    for (const article of state.docxRoot.querySelectorAll("article")) {
        for (const child of article.children) blocks.push(child);
    }
    return blocks;
}

function tableRows(table) {
    return [...table.querySelectorAll("tr")].filter((row) => row.closest("table") === table);
}

function setLoading(container, message) {
    // 与 PDF/Excel 查看器共用同一套加载态 DOM/CSS（旋转指示器 + 主题变量）。
    container.innerHTML = `<div class="mdgo-pdf-loading" role="status" aria-live="polite">
        <span class="mdgo-pdf-spinner" aria-hidden="true"></span>
        <span>${escapeHtml(message)}</span>
    </div>`;
}

function showError(container, error) {
    const detail = error?.message || String(error || "未知错误");
    container.innerHTML = `<div class="mdgo-office-error" role="alert">
        <div><div>Word 文档打开失败</div><div style="font-size:12px;margin-top:6px;">${escapeHtml(detail)}</div>
        <div style="font-size:12px;margin-top:8px;color:#64748b;">可尝试重新打开；若仍失败，可切换文本视图查看提取内容。</div></div>
    </div>`;
}

/** 只读查看器不跟随外部链接、不加载远程图片/主动嵌入内容。 */
function sanitizeRenderedDocument(root) {
    for (const el of root.querySelectorAll("script, iframe, object, embed, link")) el.remove();
    for (const anchor of root.querySelectorAll("a")) {
        anchor.removeAttribute("href");
        anchor.removeAttribute("target");
        anchor.style.pointerEvents = "none";
    }
    for (const image of root.querySelectorAll("img")) {
        const src = String(image.getAttribute("src") || "");
        if (src && !/^(data:|blob:)/i.test(src)) {
            image.removeAttribute("src");
            image.alt = image.alt || "";
        }
    }
}

function clearHighlight() {
    if (state.highlighted) state.highlighted.classList.remove("mdgo-word-located-target");
    state.highlighted = null;
    clearTimeout(state.highlightTimer);
}

function unmountDom() {
    if (state.highlighted) state.highlighted.classList.remove("mdgo-word-located-target");
    state.highlighted = null;
    clearTimeout(state.highlightTimer);
    if (state.host) {
        try { state.host.innerHTML = ""; state.host.classList.remove("mdgo-office-host"); } catch (_) { /* ignore */ }
        try { state.host.style.overflow = state.previousOverflow || ""; } catch (_) { /* ignore */ }
    }
    state.host = null;
    state.docxRoot = null;
    state.scrollHost = null;
    state.active = false;
    state.ready = false;
    state.selectionTimer = 0;
    state.previousOverflow = "";
}

function selectionSnapshot() {
    if (!state.active || !state.docxRoot) return null;
    try {
        const selection = window.getSelection();
        if (!selection || selection.isCollapsed || !selection.rangeCount) return null;
        const range = selection.getRangeAt(0);
        if (!range || !state.docxRoot.contains(range.commonAncestorContainer)) return null;
        const text = String(selection.toString() || "").replace(/\r\n/g, "\n").trim();
        if (!text) return null;
        let block = range.startContainer;
        if (block?.nodeType === Node.TEXT_NODE) block = block.parentElement;
        block = block?.closest?.("p, tr, li, h1, h2, h3, h4, h5, h6") || block;
        return { text, range, headingPath: block ? headingPathBefore(block) : [] };
    } catch (_) {
        return null;
    }
}

function onSelectionChange() {
    if (!state.active) return;
    clearTimeout(state.selectionTimer);
    state.selectionTimer = setTimeout(() => {
        if (!state.active) return;
        const snapshot = selectionSnapshot();
        if (!snapshot) {
            try { window.MdgoOfficeSelectionToolbar?.hide?.(); } catch (_) { /* ignore */ }
            return;
        }
        try { window.MdgoOfficeSelectionToolbar?.show?.(snapshot.range, snapshot.text); } catch (_) { /* ignore */ }
        try { window.refreshDocQaSelectionHint?.(); } catch (_) { /* ignore */ }
    }, 120);
}

function bindGlobalSelection() {
    if (state.boundSelection) return;
    document.addEventListener("selectionchange", onSelectionChange);
    state.boundSelection = true;
}

function unbindGlobalSelection() {
    if (!state.boundSelection) return;
    document.removeEventListener("selectionchange", onSelectionChange);
    state.boundSelection = false;
}

function destroy() {
    state.seq += 1;
    clearTimeout(state.selectionTimer);
    unbindGlobalSelection();
    try { window.MdgoOfficeSelectionToolbar?.hide?.(); } catch (_) { /* ignore */ }
    try { window.docQaClearViewerSelection?.(); } catch (_) { /* ignore */ }
    unmountDom();
    state.absPath = "";
    state.relPath = "";
    state.fileName = "";
    window.__mdgoOfficeViewerActive = false;
    window.__mdgoOfficeViewerKind = null;
}

async function mount({ container, absPath, relPath, fileName }) {
    destroy();
    const seq = state.seq;
    state.host = container;
    state.absPath = absPath;
    state.relPath = relPath;
    state.fileName = fileName;
    state.previousOverflow = container.style.overflow;
    container.style.overflow = "hidden";
    container.classList.add("mdgo-office-host");
    setLoading(container, "正在读取 Word 文档…");

    try {
        const { bytes } = await readOfficeFile(absPath);
        if (seq !== state.seq) return false;
        setLoading(container, "正在排版 Word 文档…");
        const { renderAsync } = await import("docx-preview");
        if (seq !== state.seq) return false;

        container.innerHTML = "";
        const scrollHost = document.createElement("div");
        scrollHost.className = "mdgo-word-shell";
        scrollHost.setAttribute("aria-label", "Word 只读文档");
        const docxRoot = document.createElement("div");
        docxRoot.className = "mdgo-word-docx";
        scrollHost.appendChild(docxRoot);
        container.appendChild(scrollHost);

        await renderAsync(bytes, docxRoot, docxRoot, {
            className: "docx",
            inWrapper: true,
            experimental: true,
            ignoreWidth: false,
            ignoreHeight: false,
            ignoreFonts: false,
            breakPages: true,
            ignoreLastRenderedPageBreak: true,
            renderHeaders: true,
            renderFooters: true,
            renderFootnotes: true,
            renderEndnotes: true,
            renderComments: false,
            renderChanges: false,
            renderAltChunks: false,
            useBase64URL: true,
        });
        if (seq !== state.seq) return false;

        // 只读查看器绝不执行外部嵌入内容。
        sanitizeRenderedDocument(docxRoot);
        // 空文档 / 结构损坏时 docx-preview 可能只产出样式而不产出任何 article：
        // 这里主动报错，让上层回退文本预览，而不是给用户一个空白页。
        if (!docxRoot.querySelector("article")) {
            throw new Error("Word 文档没有可展示的正文内容");
        }
        state.docxRoot = docxRoot;
        state.scrollHost = scrollHost;
        state.active = true;
        state.ready = true;
        window.__mdgoOfficeViewerActive = true;
        window.__mdgoOfficeViewerKind = "word";
        bindGlobalSelection();
        return true;
    } catch (error) {
        if (seq !== state.seq) return false;
        console.error("[word-preview] 打开失败:", error);
        showError(container, error);
        state.active = false;
        state.ready = false;
        window.__mdgoOfficeViewerActive = false;
        window.__mdgoOfficeViewerKind = null;
        throw error;
    }
}

async function locate(locator) {
    if (!state.active || !state.docxRoot) return false;
    if (!locator || locator.kind !== "word") return false;
    const quote = String(locator.quote || "");
    const compactQuote = compact(quote);
    if (!compactQuote) return false;

    const allCandidates = [...state.docxRoot.querySelectorAll("p, tr, li, h1, h2, h3, h4, h5, h6")];
    let candidates = allCandidates.filter((el) => compact(el.textContent).includes(compactQuote));
    if (!candidates.length) {
        // Word 会在段落中插入脚注引用数字；去除数字后做一次保守匹配，避免
        // 带脚注的段落被误判为“找不到”。
        const wordsOnly = compactQuote.replace(/\d+/g, "");
        if (wordsOnly.length >= 8) {
            candidates = allCandidates.filter((el) => compact(el.textContent).replace(/\d+/g, "").includes(wordsOnly));
        }
    }
    if (!candidates.length) return false;

    // 1) 结构主路径：正文顶层块 / 表格行。DOM 由 docx-preview 生成，保留
    //    原始块顺序；仍用 quote 校验，避免列表等布局变形时误命中。
    let match = null;
    if (locator.part === "word/document.xml" && locator.story === "body" && Array.isArray(locator.block_path)) {
        const blocks = topLevelBlocks();
        const block = blocks[Number(locator.block_path[0])];
        if (block) {
            if (block.tagName === "TABLE" && locator.block_path.length > 1) {
                const row = tableRows(block)[Number(locator.block_path[1])];
                if (row && compact(row.textContent).includes(compactQuote)) match = row;
            } else if (compact(block.textContent).includes(compactQuote)) {
                match = block;
            }
        }
    }

    // 2) 同文重复段落：优先相同标题路径下的候选，再选最短块。
    if (!match) {
        const inHeading = candidates.filter((candidate) => candidateMatchesHeading(candidate, locator));
        if (inHeading.length) candidates = inHeading;
        for (const candidate of candidates) {
            if (!match || candidate.textContent.length < match.textContent.length) match = candidate;
        }
    }
    if (!match) return false;
    clearHighlight();
    const target = match.closest("tr") || match.closest("p, li, h1, h2, h3, h4, h5, h6") || match;
    target.classList.add("mdgo-word-located-target");
    state.highlighted = target;
    try {
        target.scrollIntoView({ behavior: "smooth", block: "center", inline: "nearest" });
    } catch (_) {
        target.scrollIntoView();
    }
    state.highlightTimer = setTimeout(() => {
        if (state.highlighted === target) clearHighlight();
    }, 4000);
    return true;
}

function getAgentContext() {
    if (!state.active) return null;
    const snapshot = selectionSnapshot();
    return {
        viewer: "word",
        kind: "word",
        relPath: state.relPath,
        fileName: state.fileName,
        selection: snapshot ? {
            kind: "word-text",
            text: snapshot.text,
            heading_path: snapshot.headingPath || [],
        } : null,
    };
}

window.MdWordPreview = {
    mount,
    destroy,
    locate,
    getAgentContext,
    isActive: () => state.active,
};

export { mount, destroy, locate, getAgentContext };
