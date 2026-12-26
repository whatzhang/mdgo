/**
 * ExcelJS → FortuneSheet display-model adapter (POC subset).
 *
 * The mapping follows DeepSeek Harness's public browser Excel preview adapter
 * (MIT, Copyright 2026 DeepSeek):
 * https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-sidebar-documentpreview/src/client/excel/xlsx.ts
 *
 * This copy is intentionally limited to the POC fixture and the gaps found in
 * FortuneExcel: frozen panes, saved formula results, booleans, styles, merges,
 * hidden rows/columns/sheets and cell addresses. It does not render charts,
 * drawings/images, conditional formatting, or execute formulas.
 */
import ExcelJS from "exceljs";
import JSZip from "jszip";
import { update as formatNumber } from "@fortune-sheet/core";

// 浏览器只读查看器的内存防护。文件大小码已在 file-access 中先挡一次，
// 这里再限制映射到 FortuneSheet 的矩形规模，避免超大稀疏工作表拖垮 WebView。
const MAX_WORKBOOK_CELLS = 1_500_000;
const MAX_ARCHIVE_ENTRIES = 50_000;
const MAX_ARCHIVE_UNCOMPRESSED_BYTES = 400 * 1024 * 1024;

const BORDER_STYLES = {
  thin: 1,
  hair: 2,
  dotted: 3,
  dashed: 4,
  dashDot: 5,
  dashDotDot: 6,
  double: 7,
  medium: 8,
  mediumDashDot: 9,
  mediumDashDotDash: 10,
  mediumDashDotDot: 11,
  slantDashDot: 12,
  thick: 13,
};

const THEME_ORDER = [
  "lt1",
  "dk1",
  "lt2",
  "dk2",
  "accent1",
  "accent2",
  "accent3",
  "accent4",
  "accent5",
  "accent6",
  "hlink",
  "folHlink",
];

function record(value) {
  return value !== null && typeof value === "object" ? value : {};
}

function columnPixels(width) {
  return Math.floor(width < 1 ? width * 12 : width * 7 + 5);
}

function themeColors(workbook) {
  const xml = record(record(workbook.model).themes).theme1;
  if (typeof xml !== "string") return [];
  if (typeof DOMParser !== "undefined") {
    try {
      const doc = new DOMParser().parseFromString(xml, "application/xml");
      const scheme = doc.getElementsByTagName("clrScheme")[0];
      if (scheme) {
        return THEME_ORDER.map((name) => {
          const node = [...scheme.children].find((child) => child.localName === name);
          const colorNode = node?.children?.[0];
          if (!colorNode) return undefined;
          const value = colorNode.getAttribute("val") || colorNode.getAttribute("lastClr");
          return value || undefined;
        });
      }
    } catch {
      // Fall through to the worker-safe XML text parser.
    }
  }
  // Worker 没有 DOMParser：主题 XML 很小，用受限正则读出 12 个主题色即可。
  return THEME_ORDER.map((name) => {
    const block = new RegExp(
      `<(?:(?:[\\w.-]+):)?${name}\\b[^>]*>([\\s\\S]*?)<\\/(?:(?:[\\w.-]+):)?${name}>`,
      "i",
    ).exec(xml);
    if (!block) return undefined;
    const values = [...block[1].matchAll(/(?:lastClr|val)\s*=\s*["']([0-9a-fA-F]{6})["']/g)];
    return values.length ? values[0][1] : undefined;
  });
}

function colorOf(color, themes) {
  if (!color) return undefined;
  let rgb = color.argb?.slice(-6);
  if (rgb === undefined && color.theme !== undefined) rgb = themes[color.theme];
  if (rgb === undefined || !/^[\da-f]{6}$/i.test(rgb)) return undefined;
  const tint = color.tint;
  if (typeof tint !== "number" || tint === 0) return `#${rgb}`;
  return `#${[0, 2, 4]
    .map((offset) => {
      const channel = Number.parseInt(rgb.slice(offset, offset + 2), 16);
      const adjusted =
        tint < 0
          ? channel * (1 + tint)
          : channel * (1 - tint) + 255 * tint;
      return Math.round(Math.max(0, Math.min(255, adjusted)))
        .toString(16)
        .padStart(2, "0");
    })
    .join("")}`;
}

function fontStyle(font, colors) {
  if (!font) return {};
  const result = {
    bl: font.bold ? 1 : 0,
    it: font.italic ? 1 : 0,
    cl: font.strike ? 1 : 0,
    un: font.underline !== undefined && font.underline !== false && font.underline !== "none" ? 1 : 0,
  };
  if (font.name !== undefined) result.ff = font.name;
  if (font.size !== undefined) result.fs = font.size;
  const fc = colorOf(font.color, colors);
  if (fc !== undefined) result.fc = fc;
  return result;
}

function richTextOf(value) {
  if (typeof value !== "object" || value === null) return undefined;
  const source = value.richText;
  if (!Array.isArray(source)) return undefined;
  return source.map((item) => ({
    text: String(item.text ?? ""),
    font: typeof item.font === "object" && item.font !== null ? item.font : undefined,
  }));
}

function setRichText(result, runs, colors) {
  result.ct = {
    t: "inlineStr",
    s: runs.map((run) => ({ v: run.text, ...fontStyle(run.font, colors) })),
  };
  result.v = runs.map((run) => run.text).join("");
}

function formatCell(cell, numberFormat) {
  if (cell.ht === undefined) {
    cell.ht = typeof cell.v === "number" ? 2 : typeof cell.v === "boolean" ? 0 : 1;
  }
  if (cell.ct === undefined) {
    cell.ct = {
      fa: numberFormat,
      t:
        typeof cell.v === "number"
          ? "n"
          : typeof cell.v === "boolean"
            ? "b"
            : "s",
    };
  }
  let formatted = cell.v;
  if (typeof cell.v === "boolean") formatted = cell.v ? "TRUE" : "FALSE";
  else if (typeof cell.v === "number") formatted = formatNumber(numberFormat, cell.v);
  cell.m = formatted === undefined ? "" : String(formatted);
  return cell;
}

function convertCell(cell, colors) {
  const font = cell.font;
  const alignment = cell.alignment;
  const result = fontStyle(font, colors);
  const bg =
    cell.fill?.type === "pattern" && cell.fill.pattern === "solid"
      ? colorOf(cell.fill.fgColor, colors)
      : undefined;
  if (bg !== undefined) result.bg = bg;

  if (alignment !== undefined) {
    if (alignment.horizontal !== undefined) {
      result.ht =
        alignment.horizontal === "center"
          ? 0
          : alignment.horizontal === "right"
            ? 2
            : 1;
    }
    result.vt =
      alignment.vertical === "top"
        ? 1
        : alignment.vertical === "middle"
          ? 0
          : 2;
    result.tb = alignment.wrapText ? "2" : "1";
    if (alignment.textRotation === "vertical") result.tr = "3";
    else if (alignment.textRotation !== undefined) result.rt = alignment.textRotation;
  }

  const value = cell.value;
  let display = value;
  if (value !== null && typeof value === "object" && ("formula" in value || "sharedFormula" in value)) {
    const formula = cell.formula;
    if (formula) result.f = `=${formula}`;
    // cell.result keeps false and 0 even where cell.value omits falsy caches.
    display = cell.result;
  }

  const rich = richTextOf(display);
  if (rich !== undefined) {
    setRichText(result, rich, colors);
  } else if (display instanceof Date) {
    // ExcelJS has already resolved the workbook epoch. FortuneSheet expects the
    // Excel 1900 serial for date formatting.
    result.v = display.getTime() / 86_400_000 + 25569;
  } else if (display !== null && typeof display === "object") {
    const text = display.text;
    const hyperlinkRich = richTextOf(text);
    if (hyperlinkRich !== undefined) setRichText(result, hyperlinkRich, colors);
    else if (typeof text === "string") result.v = text;
    else if (display.error !== undefined) result.v = String(display.error);
  } else if (typeof display === "string" || typeof display === "number" || typeof display === "boolean") {
    result.v = display;
  }
  return formatCell(result, cell.numFmt || "General");
}

function withinBounds(values, length) {
  const result = {};
  for (const [key, value] of Object.entries(values)) {
    const index = Number(key);
    if (index < length) result[index] = value;
  }
  return result;
}

function initialSelection(config) {
  const merge = config.merge?.["0_0"];
  return [
    {
      row: [0, (merge?.rs ?? 1) - 1],
      column: [0, (merge?.cs ?? 1) - 1],
      row_focus: 0,
      column_focus: 0,
    },
  ];
}

/**
 * Parse raw XLSX bytes and return sheets that can be passed directly to
 * <Workbook data={...} allowEdit={false} />. No formula is evaluated here:
 * formula text is retained, and its saved cached result is the display value.
 */
export async function convertWorkbookBytes(bytes) {
  // ExcelJS 会在检查行/列面积前先完整解压 ZIP。这里用 JSZip 只读中央目录
  // 的元数据，先拒绝异常多条目或异常大的解压总量，缩小“压缩炸弹”窗口。
  try {
    const archive = await JSZip.loadAsync(bytes);
    const entries = Object.values(archive.files);
    if (entries.length > MAX_ARCHIVE_ENTRIES) {
      throw new Error(`工作簿 ZIP 条目数超过只读查看器上限（${MAX_ARCHIVE_ENTRIES}）`);
    }
    let total = 0;
    for (const entry of entries) {
      const size = Number(entry._data?.uncompressedSize);
      if (Number.isFinite(size)) total += size;
      if (total > MAX_ARCHIVE_UNCOMPRESSED_BYTES) {
        throw new Error(`工作簿解压后体积超过只读查看器上限（${MAX_ARCHIVE_UNCOMPRESSED_BYTES / 1024 / 1024} MB）`);
      }
    }
  } catch (error) {
    if (/上限/.test(String(error?.message || ""))) throw error;
    // 元数据读取失败时交给 ExcelJS 报出可读的解析错误。
    console.warn("[exceljs-adapter] ZIP 预检不可用，继续交给 ExcelJS:", error);
  }
  const workbook = new ExcelJS.Workbook();
  await workbook.xlsx.load(bytes);
  let projectedCells = 0;
  for (const worksheet of workbook.worksheets) {
    const area = (worksheet.rowCount || 0) * (worksheet.columnCount || 0);
    if (!Number.isSafeInteger(area) || projectedCells + area > MAX_WORKBOOK_CELLS) {
      throw new Error(`工作簿的单元格规模超过只读查看器上限（${MAX_WORKBOOK_CELLS.toLocaleString()} 个单元格）`);
    }
    projectedCells += area;
  }
  const colors = themeColors(workbook);
  let active = false;
  let missingFormulaResults = 0;
  const unsupported = {
    images: 0,
    conditionalFormatting: 0,
  };

  const sheets = workbook.worksheets.map((worksheet, order) => {
    let row = 1;
    let column = 1;
    let merged = 0;
    const include = (r, c) => {
      row = Math.max(row, r + 1);
      column = Math.max(column, c + 1);
    };
    const config = {
      merge: {},
      rowlen: {},
      columnlen: {},
      rowhidden: {},
      colhidden: {},
      borderInfo: [],
    };
    const celldata = [];
    for (const range of worksheet.model.merges || []) {
      const [start, end] = range.split(":");
      const first = worksheet.getCell(start);
      const last = worksheet.getCell(end);
      const merge = {
        r: first.row - 1,
        c: first.col - 1,
        rs: last.row - first.row + 1,
        cs: last.col - first.col + 1,
      };
      include(merge.r + merge.rs - 1, merge.c + merge.cs - 1);
      config.merge[`${merge.r}_${merge.c}`] = merge;
      merged += 1;
    }
    for (const [index, col] of (worksheet.columns || []).entries()) {
      if (col.width !== undefined) config.columnlen[index] = columnPixels(col.width);
      if (col.hidden) config.colhidden[index] = 0;
    }
    worksheet.eachRow({ includeEmpty: true }, (rowData) => {
      const r = rowData.number - 1;
      if (rowData.height !== undefined) config.rowlen[r] = (rowData.height * 96) / 72;
      if (rowData.hidden) config.rowhidden[r] = 0;
      rowData.eachCell({ includeEmpty: true }, (cell) => {
        const c = cell.col - 1;
        include(r, c);
        const value = convertCell(cell, colors);
        if (value.f !== undefined && value.v === undefined) missingFormulaResults += 1;
        if (cell.isMerged) {
          value.mc = config.merge[`${r}_${c}`] || {
            r: cell.master.row - 1,
            c: cell.master.col - 1,
          };
          if (cell.address !== cell.master.address) {
            delete value.v;
            delete value.m;
            delete value.f;
          }
        }
        celldata.push({ r, c, v: value });
        const border = cell.border;
        if (border !== undefined) {
          const borderValue = { row_index: r, col_index: c };
          for (const [side, key] of [
            ["top", "t"],
            ["bottom", "b"],
            ["left", "l"],
            ["right", "r"],
          ]) {
            const edge = border[side];
            if (edge?.style !== undefined) {
              borderValue[key] = {
                style: BORDER_STYLES[edge.style],
                color: colorOf(edge.color, colors) || "#000000",
              };
            }
          }
          config.borderInfo.push({ rangeType: "cell", value: borderValue });
        }
      });
    });

    config.rowlen = withinBounds(config.rowlen, row);
    config.rowhidden = withinBounds(config.rowhidden, row);
    config.columnlen = withinBounds(config.columnlen, column);
    config.colhidden = withinBounds(config.colhidden, column);
    const view = worksheet.views?.[0];
    const visible = worksheet.state === "visible";
    const status = visible && !active ? 1 : 0;
    active ||= visible;
    const sheet = {
      id: String(worksheet.id),
      name: worksheet.name,
      order,
      status,
      hide: visible ? 0 : 1,
      row,
      column,
      config,
      celldata,
      showGridLines: view?.showGridLines !== false,
      defaultRowHeight:
        (worksheet.properties.defaultRowHeight ?? 15) * 96 / 72,
      luckysheet_select_save: initialSelection(config),
    };
    if (worksheet.properties.defaultColWidth !== undefined) {
      sheet.defaultColWidth = columnPixels(worksheet.properties.defaultColWidth);
    }
    if (view?.state === "frozen" && (view.xSplit || view.ySplit)) {
      sheet.frozen = {
        type: view.xSplit && view.ySplit ? "rangeBoth" : view.ySplit ? "rangeRow" : "rangeColumn",
        range: {
          row_focus: (view.ySplit || 0) - 1,
          column_focus: (view.xSplit || 0) - 1,
        },
      };
    }
    unsupported.images += worksheet.getImages().length;
    unsupported.conditionalFormatting += worksheet.conditionalFormattings?.length || 0;
    return sheet;
  });

  return {
    sheets,
    missingFormulaResults,
    unsupported,
    stats: {
      worksheets: sheets.length,
      visibleWorksheets: sheets.filter((sheet) => sheet.hide === 0).length,
      merged: sheets.reduce((sum, sheet) => sum + Object.keys(sheet.config.merge).length, 0),
      frozen: sheets.filter((sheet) => sheet.frozen).length,
    },
  };
}
