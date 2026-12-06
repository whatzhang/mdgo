/**
 * `@xmldom/xmldom/lib/grammar.js` 的浏览器空实现。
 *
 * `ooxml-core` 只用它给 xmldom 的正则缓存打补丁（`cacheXmldomGrammar`）；原生
 * DOMParser 没有这个内部 grammar 对象，传空对象即可安全跳过（函数会检查 `target.reg`）。
 */
export default {};
