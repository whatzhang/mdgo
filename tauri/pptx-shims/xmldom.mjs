/**
 * 浏览器侧 `@xmldom/xmldom` 替代实现。
 *
 * 背景：`ooxml-core` 的 add-ins 模块用 Node 向的 CJS `@xmldom/xmldom`，Vite dev 对
 * 其具名导出（DOMParser/XMLSerializer）互操作不稳定；而 WebView2/WKWebView 本身有
 * 原生 DOMParser/XMLSerializer。PPT 预览不依赖 add-in 清单解析，这里用原生实现兜底，
 * 避免把 Node 版 XML DOM 打进浏览器包。
 *
 * 注意：原生 DOMParser 不接受 xmldom 的 `{locator,onError,...}` 选项（会被忽略）；
 * add-in 清单的严格校验如需保真，应改走 Node 侧，不在本预览路径内。
 */
const NativeDOMParser = globalThis.DOMParser;
const NativeXMLSerializer = globalThis.XMLSerializer;

export { NativeDOMParser as DOMParser, NativeXMLSerializer as XMLSerializer };
export default { DOMParser: NativeDOMParser, XMLSerializer: NativeXMLSerializer };
