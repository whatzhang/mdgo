/**
 * Office 只读查看器共用的字节入口。
 *
 * 先读取文件元信息并检查上限，再优先通过 Tauri asset 协议 fetch（不把整个
 * 文件编码成 JSON 数字数组）。asset 不可用时仅对较小文件回退 read_file_binary。
 */
export const OFFICE_PREVIEW_MAX_BYTES = 80 * 1024 * 1024;
const FALLBACK_MAX_BYTES = 20 * 1024 * 1024;
const FETCH_TIMEOUT_MS = 30_000;

function formatSize(bytes) {
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export async function readOfficeFile(absPath, options = {}) {
    const maxBytes = options.maxBytes ?? OFFICE_PREVIEW_MAX_BYTES;
    const invoke = window.__TAURI__?.core?.invoke;
    if (typeof invoke !== "function") throw new Error("当前环境未连接到 Tauri");
    const meta = await invoke("get_file_meta", { path: absPath });
    if (!meta || typeof meta.size !== "number") throw new Error("无法读取文件信息");
    if (meta.size > maxBytes) {
        throw new Error(`文件过大（${formatSize(meta.size)}），超过只读查看器上限 ${formatSize(maxBytes)}`);
    }
    if (meta.size === 0) throw new Error("文件内容为空");

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
    try {
        const url = window.__TAURI__.core.convertFileSrc(absPath);
        const response = await fetch(url, { signal: controller.signal });
        if (!response.ok) throw new Error(`读取文件失败（HTTP ${response.status}）`);
        const buffer = await response.arrayBuffer();
        return { bytes: new Uint8Array(buffer), size: meta.size };
    } catch (error) {
        if (error?.name === "AbortError") {
            throw new Error("读取文件超时，请重试");
        }
        if (meta.size <= FALLBACK_MAX_BYTES) {
            console.warn("[office] asset fetch 失败，回退 read_file_binary:", error);
            const raw = await invoke("read_file_binary", { path: absPath });
            if (!Array.isArray(raw)) throw error;
            return { bytes: Uint8Array.from(raw), size: meta.size };
        }
        throw error;
    } finally {
        clearTimeout(timer);
    }
}
