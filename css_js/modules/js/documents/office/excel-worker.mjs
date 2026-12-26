/**
 * Excel 解析 Worker。
 *
 * UI 主线程只负责读取文件字节和渲染 FortuneSheet；ExcelJS 解包、样式/公式/
 * 单元格模型转换及 ZIP 预算预检都在这里执行。主线程超时或切换文件时可
 * worker.terminate() 立即终止本 Worker，不等待正在进行的 CPU 工作。
 */
import { convertWorkbookBytes } from "./exceljs-adapter.mjs";
import { convertXlsBytesToXlsx } from "./legacy-xls.mjs";

self.onmessage = async (event) => {
    const bytes = event.data?.bytes;
    const legacyXls = event.data?.legacyXls === true;
    try {
        if (!(bytes instanceof Uint8Array)) throw new Error("无效的 Excel 字节输入");
        const normalized = legacyXls ? convertXlsBytesToXlsx(bytes) : bytes;
        const result = await convertWorkbookBytes(normalized);
        self.postMessage({ ok: true, result });
    } catch (error) {
        self.postMessage({
            ok: false,
            error: {
                name: error?.name || "Error",
                message: String(error?.message || error || "Excel 解析失败"),
            },
        });
    }
};
