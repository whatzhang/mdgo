/**
 * 旧版 .xls（BIFF/OLE）转换适配。
 *
 * ExcelJS 只支持 OOXML，无法直接读 .xls。这里用 SheetJS CE 把旧工作簿解为
 * 内存工作簿，再写成临时 XLSX 字节，交给已验证的 ExcelJS→FortuneSheet 路径；
 * 原始文件从不写回。转换在 Worker 内完成，可被主线程超时/取消终止。
 */
import * as XLSX from "xlsx";

const MAX_LEGACY_CELLS = 1_500_000;

export function convertXlsBytesToXlsx(bytes) {
    if (!(bytes instanceof Uint8Array) || bytes.length === 0) {
        throw new Error("无效的 Excel .xls 字节");
    }
    const workbook = XLSX.read(bytes, {
        type: "array",
        cellDates: true,
        cellNF: true,
        cellStyles: true,
    });
    if (!workbook.SheetNames?.length) throw new Error("XLS 工作簿没有工作表");
    let readCells = 0;
    for (const name of workbook.SheetNames) {
        const sheet = workbook.Sheets[name];
        if (!sheet) continue;
        for (const key of Object.keys(sheet)) {
            if (key[0] !== "!") readCells += 1;
        }
    }
    if (readCells > MAX_LEGACY_CELLS) {
        throw new Error(`旧版 .xls 的表格规模超过只读查看器上限（${MAX_LEGACY_CELLS.toLocaleString()} 个单元格）`);
    }
    const output = XLSX.write(workbook, {
        type: "array",
        bookType: "xlsx",
        cellDates: true,
        cellStyles: true,
        compression: true,
    });
    if (output instanceof ArrayBuffer) return new Uint8Array(output);
    if (ArrayBuffer.isView(output)) return new Uint8Array(output.buffer, output.byteOffset, output.byteLength);
    throw new Error("XLS 转换未产出 XLSX 字节");
}
