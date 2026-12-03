/**
 * 工具箱 · 正则表达式测试（从 main.html 拆出）
 */
(function () {
    'use strict';

        /* ==================== 正则表达式应用逻辑 ==================== */
        async function openRegexTest() {
            await destroyEditor(true);
            await switchToView(regexTestContainer);
            initRegexApp();
        }

        var regexAppState = null;  // 正则表达式应用状态对象
        var _regexAppHandlers = null;  // 存储事件处理器引用，防止重复绑定

        function initRegexApp() {
            if (regexAppState) {
                destroyRegesTest();
            }
            regexAppState = {};
            var patternInput = document.getElementById('regex-pattern');
            var patternReplaceInput = document.getElementById('regex-replace');
            var replaceBtn = document.getElementById('regex-replace-btn');
            var replaceCancelBtn = document.getElementById('regex-replace-cancel-btn');
            var copyResultBtn = document.getElementById('regex-result-copy-btn');
            var testText = document.getElementById('regex-test-text');
            var flagsPreview = document.getElementById('regex-flags-preview');
            var flagCheckboxes = document.querySelectorAll('.regex-input-body input[name="flag"]');
            var errorBar = document.getElementById('regex-error');
            var matchPanel = document.getElementById('regex-match-panel');
            var matchBody = document.getElementById('regex-match-body');
            var matchCounter = document.getElementById('regex-match-counter');
            var matchPerf = document.getElementById('regex-match-perf');
            var prevBtn = document.getElementById('regex-prev-btn');
            var nextBtn = document.getElementById('regex-next-btn');

            var astContainer = document.getElementById('regex-ast-container');
            var exportBtn = document.getElementById('regex-export-btn');
            var embedBtn = document.getElementById('regex-embed-btn');
            var graphCt = document.getElementById('regex-graph-ct');
            var railroadContainer = document.getElementById('regex-railroad-container');
            var textBodyEl = document.getElementById('regex-text-body');
            var raphael = null; // Raphael 实例
            var currentPaper = null; // 当前 Raphael 画布
            var vizReady = false; // 是否准备就可视化
            var currentMatchIndex = -1;
            var matchesData = [];

            function extractNamedGroups(pattern) {
                var names = [];
                var re = /\(\?<(\w+)>/g;
                var m;
                while ((m = re.exec(pattern)) !== null) {
                    names.push(m[1]);
                }
                return names;
            }

            Object.assign(regexAppState, {
                patternInput: patternInput,
                testText: testText,
                flagsPreview: flagsPreview,
                flagCheckboxes: flagCheckboxes,
                errorBar: errorBar,
                matchPanel: matchPanel,
                matchBody: matchBody,
                matchCounter: matchCounter,
                matchPerf: matchPerf,
                prevBtn: prevBtn,
                nextBtn: nextBtn,
                astContainer: astContainer,
                exportBtn: exportBtn,
                embedBtn: embedBtn,
                graphCt: graphCt,
                railroadContainer: railroadContainer,
                textBodyEl: textBodyEl,
                raphael: raphael,
                currentPaper: currentPaper,
                vizReady: vizReady,
                currentMatchIndex: currentMatchIndex,
                matchesData: matchesData
            });

            function getFlags() {
                var flags = '';
                flagCheckboxes.forEach(function (cb) {
                    if (cb.checked) flags += cb.value;
                });
                return flags;
            }

            function updateFlagsPreview() {
                flagsPreview.textContent = SLASH + getFlags();
            }

            function showError(msg) {
                if (msg) {
                    errorBar.textContent = msg;
                    errorBar.style.display = 'block';
                } else {
                    errorBar.textContent = '';
                    errorBar.style.display = 'none';
                }
            }

            function parseRegexLocal(pattern) {
                var pos = 0;
                var groupCounter = 0;

                function peek() {
                    return pos < pattern.length ? pattern[pos] : null;
                }

                function advance() {
                    return pos < pattern.length ? pattern[pos++] : null;
                }

                function parseEscape() {
                    var ch = advance();
                    if (ch === null) return { type: 'literal', value: '\\' };
                    switch (ch) {
                        case 'd':
                            return { type: 'charset', desc: '\\d', ranges: [['0', '9']], negated: false };
                        case 'D':
                            return { type: 'charset', desc: '\\D', ranges: [['0', '9']], negated: true };
                        case 'w':
                            return {
                                type: 'charset',
                                desc: '\\w',
                                ranges: [['a', 'z'], ['A', 'Z'], ['0', '9']],
                                singles: ['_'],
                                negated: false
                            };
                        case 'W':
                            return {
                                type: 'charset',
                                desc: '\\W',
                                ranges: [['a', 'z'], ['A', 'Z'], ['0', '9']],
                                singles: ['_'],
                                negated: true
                            };
                        case 's':
                            return { type: 'charset', desc: '\\s', singles: [' ', '\t', '\n', '\r', '\f', '\v'], negated: false };
                        case 'S':
                            return { type: 'charset', desc: '\\S', singles: [' ', '\t', '\n', '\r', '\f', '\v'], negated: true };
                        case 'b':
                            return { type: 'anchor', value: '\\b', desc: '单词边界' };
                        case 'B':
                            return { type: 'anchor', value: '\\B', desc: '非单词边界' };
                        case 'n':
                            return { type: 'literal', value: '\n' };
                        case 'r':
                            return { type: 'literal', value: '\r' };
                        case 't':
                            return { type: 'literal', value: '\t' };
                        case 'f':
                            return { type: 'literal', value: '\f' };
                        case 'v':
                            return { type: 'literal', value: '\v' };
                        case '0':
                            return { type: 'literal', value: '\0' };
                        default:
                            if (ch >= '1' && ch <= '9') {
                                var num = ch;
                                while (peek() !== null && peek() >= '0' && peek() <= '9') num += advance();
                                return { type: 'backreference', value: parseInt(num) };
                            }
                            if (ch === 'x' || ch === 'u') {
                                var prefix = ch;
                                if (ch === 'u' && peek() === '{') {
                                    advance();
                                    var hex = '';
                                    while (peek() !== '}' && peek() !== null) hex += advance();
                                    if (peek() === '}') advance();
                                    return {
                                        type: 'literal',
                                        value: prefix + '{' + hex + '}',
                                        raw: '\\' + prefix + '{' + hex + '}'
                                    };
                                }
                                var count = (ch === 'x') ? 2 : 4;
                                var hex = '';
                                for (var i = 0; i < count && peek() !== null; i++) hex += advance();
                                return { type: 'literal', value: '\\' + prefix + hex, raw: '\\' + prefix + hex };
                            }
                            return { type: 'literal', value: ch };
                    }
                }

                function parseCharClass() {
                    var negated = false;
                    if (peek() === '^') {
                        negated = true;
                        advance();
                    }
                    var ranges = [];
                    var singles = [];
                    var first = true;
                    while (pos < pattern.length && (first || peek() !== ']')) {
                        first = false;
                        var ch = advance();
                        if (ch === '\\') {
                            var esc = parseEscape();
                            if (esc.type === 'charset') {
                                if (esc.ranges) ranges = ranges.concat(esc.ranges);
                                if (esc.singles) singles = singles.concat(esc.singles);
                            } else {
                                singles.push(esc.value || esc.desc || ch);
                            }
                        } else if (peek() === '-' && pos + 1 < pattern.length && pattern[pos + 1] !== ']') {
                            advance();
                            var endCh = advance();
                            if (endCh === '\\') {
                                endCh = advance() || endCh;
                            }
                            ranges.push([ch, endCh]);
                        } else {
                            singles.push(ch);
                        }
                    }
                    if (peek() === ']') advance();
                    return { type: 'charset', negated: negated, ranges: ranges, singles: singles };
                }

                function parseQuantifier(node) {
                    if (peek() === '{') {
                        var saved = pos;
                        advance();
                        var numStr = '';
                        while (peek() !== null && peek() >= '0' && peek() <= '9') numStr += advance();
                        if (numStr === '') {
                            pos = saved;
                            return node;
                        }
                        var min = parseInt(numStr);
                        var max = min;
                        if (peek() === ',') {
                            advance();
                            max = Infinity;
                            numStr = '';
                            while (peek() !== null && peek() >= '0' && peek() <= '9') numStr += advance();
                            if (numStr !== '') max = parseInt(numStr);
                        }
                        if (peek() === '}') {
                            advance();
                            node.quantifier = { min: min, max: max, greedy: true };
                            if (peek() === '?') {
                                node.quantifier.greedy = false;
                                advance();
                            }
                            return node;
                        }
                        pos = saved;
                        return node;
                    }
                    if (peek() === '*') {
                        advance();
                        node.quantifier = { min: 0, max: Infinity, greedy: true };
                    } else if (peek() === '+') {
                        advance();
                        node.quantifier = { min: 1, max: Infinity, greedy: true };
                    } else if (peek() === '?') {
                        advance();
                        node.quantifier = { min: 0, max: 1, greedy: true };
                    }
                    if (node.quantifier) {
                        if (peek() === '?') {
                            node.quantifier.greedy = false;
                            advance();
                        }
                    }
                    return node;
                }

                function parseGroup() {
                    var capturing = true;
                    var name = null;
                    var lookahead = null;
                    if (peek() === '?') {
                        advance();
                        var ch = peek();
                        if (ch === ':') {
                            advance();
                            capturing = false;
                        } else if (ch === '=') {
                            advance();
                            capturing = false;
                            lookahead = 'positive';
                        } else if (ch === '!') {
                            advance();
                            capturing = false;
                            lookahead = 'negative';
                        } else if (ch === '<') {
                            advance();
                            if (peek() === '=') {
                                advance();
                                capturing = false;
                                lookahead = 'positive_lookbehind';
                            } else if (peek() === '!') {
                                advance();
                                capturing = false;
                                lookahead = 'negative_lookbehind';
                            } else {
                                var nameStr = '';
                                while (peek() !== null && peek() !== '>' && peek() !== ')') nameStr += advance();
                                if (peek() === '>') advance();
                                name = nameStr;
                            }
                        }
                    }
                    groupCounter++;
                    var groupNum = groupCounter;
                    var children = parseAlternation();
                    if (peek() === ')') advance();
                    var result = { type: 'group', capturing: capturing, children: children, groupNum: groupNum };
                    if (name !== null) result.name = name;
                    if (lookahead !== null) result.lookahead = lookahead;
                    return result;
                }

                function parseAtom() {
                    var ch = peek();
                    if (ch === null) return null;
                    if (ch === '(') {
                        advance();
                        return parseGroup();
                    }
                    if (ch === '[') {
                        advance();
                        return parseCharClass();
                    }
                    if (ch === '\\') {
                        advance();
                        return parseEscape();
                    }
                    if (ch === '^') {
                        advance();
                        return { type: 'anchor', value: '^', desc: '行首' };
                    }
                    if (ch === '$') {
                        advance();
                        return { type: 'anchor', value: '$', desc: '行尾' };
                    }
                    if (ch === DOT) {
                        advance();
                        return { type: 'dot' };
                    }
                    if (ch === ')' || ch === '|' || ch === ']') return null;
                    advance();
                    return { type: 'literal', value: ch };
                }

                function parseSequence() {
                    var items = [];
                    while (true) {
                        if (peek() === null || peek() === '|' || peek() === ')') break;
                        var atom = parseAtom();
                        if (atom === null) break;
                        atom = parseQuantifier(atom);
                        items.push(atom);
                    }
                    if (items.length === 0) return { type: 'empty' };
                    if (items.length === 1) return items[0];
                    return { type: 'sequence', items: items };
                }

                function parseAlternation() {
                    var branches = [parseSequence()];
                    while (peek() === '|') {
                        advance();
                        branches.push(parseSequence());
                    }
                    if (branches.length === 1) return branches[0];
                    return { type: 'alternation', branches: branches };
                }

                return parseAlternation();
            }

            function buildDetailedAST(ast, indent, isLast) {
                if (!ast) return '';
                var prefix = '';
                for (var i = 0; i < indent; i++) prefix += '\u2502  ';
                var connector = isLast ? '\u2514\u2500 ' : '\u251C\u2500 ';
                var lines = [];
                var typeStr = ast.type || 'Node';
                switch (ast.type) {
                    case 'literal':
                        lines.push(prefix + connector + '<span class="regex-ast-type">字面量</span> <span class="regex-ast-value">"' + escapeHtml(ast.value) + '"</span>');
                        break;
                    case 'dot':
                        lines.push(prefix + connector + '<span class="regex-ast-type">任意字符</span> <span class="regex-ast-value">.</span>');
                        break;
                    case 'charset': {
                        var parts = [];
                        if (ast.desc) {
                            parts.push(ast.desc);
                        } else {
                            if (ast.ranges) ast.ranges.forEach(function (r) {
                                if (r[0] === r[1]) parts.push(r[0]);
                                else parts.push(r[0] + '-' + r[1]);
                            });
                            if (ast.singles) ast.singles.forEach(function (s) {
                                if (s === ' ') parts.push('空格');
                                else if (s === '\t') parts.push('\\t');
                                else if (s === '\n') parts.push('\\n');
                                else if (s === '\r') parts.push('\\r');
                                else if (s === '\f') parts.push('\\f');
                                else if (s === '\v') parts.push('\\v');
                                else parts.push(s);
                            });
                        }
                        var negLabel = ast.negated ? ' <span class="regex-ast-flag">[取反]</span>' : '';
                        lines.push(prefix + connector + '<span class="regex-ast-type">字符类</span> <span class="regex-ast-value">[' + escapeHtml(parts.join('')) + ']</span>' + negLabel);
                        break;
                    }
                    case 'anchor':
                        lines.push(prefix + connector + '<span class="regex-ast-type">锚点</span> <span class="regex-ast-value">' + escapeHtml(ast.value) + '</span> <span class="regex-ast-flag">(' + escapeHtml(ast.desc || '') + ')</span>');
                        break;
                    case 'backreference':
                        lines.push(prefix + connector + '<span class="regex-ast-type">反向引用</span> <span class="regex-ast-value">\\' + ast.value + '</span>');
                        break;
                    case 'empty':
                        lines.push(prefix + connector + '<span class="regex-ast-type">空</span>');
                        break;
                    case 'sequence':
                        lines.push(prefix + connector + '<span class="regex-ast-type">序列</span> <span class="regex-ast-flag">(' + ast.items.length + ' 项)</span>');
                        ast.items.forEach(function (item, idx) {
                            lines.push(buildDetailedAST(item, indent + 1, idx === ast.items.length - 1));
                        });
                        break;
                    case 'alternation':
                        lines.push(prefix + connector + '<span class="regex-ast-type">分支选择</span> <span class="regex-ast-flag">(' + ast.branches.length + ' 分支)</span>');
                        ast.branches.forEach(function (branch, idx) {
                            lines.push(buildDetailedAST(branch, indent + 1, idx === ast.branches.length - 1));
                        });
                        break;
                    case 'group': {
                        var groupLabel = '';
                        if (ast.lookahead) {
                            var laNames = {
                                'positive': '正向先行断言 (?=...)',
                                'negative': '负向先行断言 (?!...)',
                                'positive_lookbehind': '正向后行断言 (?<=...)',
                                'negative_lookbehind': '负向后行断言 (?<!...)'
                            };
                            groupLabel = laNames[ast.lookahead] || '断言';
                        } else if (!ast.capturing) {
                            groupLabel = '非捕获组 (?:...)';
                        } else if (ast.name) {
                            groupLabel = '命名捕获组 (?&lt;' + escapeHtml(ast.name) + '&gt;) #' + ast.groupNum;
                        } else {
                            groupLabel = '捕获组 #' + ast.groupNum;
                        }
                        lines.push(prefix + connector + '<span class="regex-ast-type">分组</span> <span class="regex-ast-value">' + groupLabel + '</span>');
                        lines.push(buildDetailedAST(ast.children, indent + 1, true));
                        break;
                    }
                    default:
                        lines.push(prefix + connector + '<span class="regex-ast-type">' + escapeHtml(typeStr) + '</span>');
                }
                if (ast.quantifier) {
                    var q = ast.quantifier;
                    var qStr = '';
                    if (q.min === 0 && q.max === Infinity) qStr = '* (0\u6b21\u6216\u591a\u6b21)';
                    else if (q.min === 1 && q.max === Infinity) qStr = '+ (1\u6b21\u6216\u591a\u6b21)';
                    else if (q.min === 0 && q.max === 1) qStr = '? (0\u6b21\u62161\u6b21)';
                    else if (q.max === Infinity) qStr = '{' + q.min + ',\u221e} (\u81f3\u5c11' + q.min + '\u6b21)';
                    else if (q.min === q.max) qStr = '{' + q.min + '} (\u6070\u597d' + q.min + '\u6b21)';
                    else qStr = '{' + q.min + ',' + q.max + '} (' + q.min + '\u5230' + q.max + '\u6b21)';
                    var greedyStr = q.greedy ? '\u8d2a\u5a6a' : '\u975e\u8d2a\u5a6a(lazy)';
                    lines.push(prefix + '   ' + (isLast ? '  ' : '\u2502 ') + '<span class="regex-ast-quant">\u27f3 ' + qStr + ' [' + greedyStr + ']</span>');
                }
                return lines.join('\n');
            }

            function escapeHtml(str) {
                return str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
            }

            function scrollToMatch(match, textarea, overlay) {
                if (!match || !textarea) return;
                var lines = textarea.value.substring(0, match.index).split('\n');
                var lineNum = lines.length;
                var lineHeight = parseFloat(getComputedStyle(textarea).lineHeight) || 18;
                var scrollTarget = (lineNum - 1) * lineHeight;
                textarea.scrollTop = Math.max(0, scrollTarget - 40);
                if (overlay) overlay.scrollTop = textarea.scrollTop;
            }

            function updateAST() {
                try {
                    var raw = patternInput.value;
                    if (!raw) {
                        astContainer.innerHTML = '<div style="text-align: left;font-size: 13px;padding-left: 5px;">输入正则后自动生成 AST</div>';
                        return;
                    }
                    var flags = getFlags();
                    try {
                        new RegExp(raw, flags);
                    } catch (e) {
                        astContainer.innerHTML = '<div style="text-align: left;font-size: 13px;padding-left: 5px;">正则表达式无效</div>';
                        return;
                    }
                    var ast = parseRegexLocal(raw);
                    var treeHtml = buildDetailedAST(ast, 0, true);
                    var flagsStr = flags ? ' <span class="regex-ast-flag">[' + flags + ']</span>' : '';
                    astContainer.innerHTML = '<div class="regex-ast-tree"><strong>AST 抽象语法树</strong>' + flagsStr + '\n\n' + treeHtml + '</div>';
                } catch (e) {
                    astContainer.innerHTML = 'AST 解析失败: ' + escapeHtml(e.message || e);
                }
            }

            function updateMatches() {
                try {
                    var raw = patternInput.value;
                    if (!raw) {
                        matchPanel.style.display = 'none';
                        if (textBodyEl) textBodyEl.textContent = testText.value;
                        return;
                    }
                    var flags = getFlags();
                    var regex;
                    try {
                        regex = new RegExp(raw, flags);
                    } catch (_e) {
                        matchPanel.style.display = 'none';
                        if (textBodyEl) textBodyEl.textContent = testText.value;
                        return;
                    }
                    var text = testText.value;
                    var tStart = performance.now();
                    var matches = [];
                    var m;
                    if (regex.global) {
                        while ((m = regex.exec(text)) !== null) {
                            matches.push({ index: m.index, length: m[0].length, text: m[0], groups: m.slice(1) });
                            if (m.index === regex.lastIndex) regex.lastIndex++;
                        }
                    } else {
                        m = regex.exec(text);
                        if (m) {
                            matches.push({ index: m.index, length: m[0].length, text: m[0], groups: m.slice(1) });
                        }
                    }
                    var tEnd = performance.now();
                    var elapsed = (tEnd - tStart).toFixed(4);
                    matchesData = matches;
                    var namedGroups = extractNamedGroups(raw);
                    if (matches.length === 0) {
                        matchBody.textContent = '未匹配到任何结果';
                        matchPanel.style.display = 'block';
                        matchPerf.textContent = '';
                        matchCounter.textContent = '0/0';
                        prevBtn.disabled = true;
                        nextBtn.disabled = true;
                        currentMatchIndex = -1;
                        if (textBodyEl) textBodyEl.textContent = text;
                        return;
                    }
                    if (textBodyEl) {
                        var textHtml = '';
                        var lastIdx = 0;
                        for (var i = 0; i < matches.length; i++) {
                            var match = matches[i];
                            if (match.index > lastIdx) {
                                textHtml += escapeHtml(text.substring(lastIdx, match.index));
                            }
                            if (i === currentMatchIndex) {
                                textHtml += '<mark class="group-highlight-active">' + escapeHtml(match.text) + '</mark>';
                            } else if (match.groups && match.groups.some(function (g) {
                                return g !== undefined;
                            })) {
                                textHtml += '<mark class="group-highlight-' + (i % 10) + '">' + escapeHtml(match.text) + '</mark>';
                            } else {
                                textHtml += '<mark>' + escapeHtml(match.text) + '</mark>';
                            }
                            lastIdx = match.index + match.length;
                        }
                        if (lastIdx < text.length) {
                            textHtml += escapeHtml(text.substring(lastIdx));
                        }
                        textBodyEl.innerHTML = textHtml;
                    }
                    var currentIdx = currentMatchIndex >= 0 && currentMatchIndex < matches.length ? currentMatchIndex : 0;
                    var html = '';
                    html += '共 ' + matches.length + ' 处匹配\n';
                    for (var i = 0; i < matches.length; i++) {
                        var match = matches[i];
                        var cls = (i === currentIdx) ? ' class="match-active"' : '';
                        var lineNum = text.substring(0, match.index).split('\n').length;
                        html += '<span' + cls + '>[' + (i + 1) + '] 位置 ' + match.index + ' 第' + lineNum + '行: ';
                        if (match.groups && match.groups.length > 0) {
                            html += '\u2502 ' + escapeHtml(match.text) + ' \u2502 捕获组: ';
                            for (var g = 0; g < match.groups.length; g++) {
                                if (match.groups[g] !== undefined) {
                                    var groupLabel = '';
                                    if (g < namedGroups.length) {
                                        groupLabel = '<span class="group-name">' + escapeHtml(namedGroups[g]) + '</span>=';
                                    }
                                    html += '[' + (g + 1) + '] ' + groupLabel + '"' + escapeHtml(match.groups[g]) + '" ';
                                }
                            }
                        } else {
                            html += '"' + escapeHtml(match.text) + '"';
                        }
                        html += '</span>\n';
                    }
                    matchBody.innerHTML = html;
                    matchPanel.style.display = 'block';
                    matchCounter.textContent = (currentIdx + 1) + SLASH + matches.length;
                    matchPerf.textContent = elapsed + 'ms';
                    prevBtn.disabled = (currentIdx <= 0);
                    nextBtn.disabled = (currentIdx >= matches.length - 1);
                    if (currentMatchIndex === -1) currentMatchIndex = 0;
                    // 自动滚动到当前匹配项，仅滚动 matchBody 和 textBodyEl 本身，不影响父容器
                    try {
                        if (matchesData.length > 0 && currentMatchIndex >= 0) {
                            var m = matchesData[currentMatchIndex];
                            scrollToMatch(m, testText, textBodyEl);
                            if (matchBody) {
                                var items = matchBody.querySelectorAll('span');
                                if (items && items[currentMatchIndex]) {
                                    var item = items[currentMatchIndex];
                                    var parent = matchBody;
                                    var itemTop = item.offsetTop - parent.offsetTop;
                                    var centerOffset = parent.clientHeight / 2 - item.clientHeight / 2;
                                    parent.scrollTop = Math.max(0, itemTop - centerOffset);
                                }
                            }
                            if (textBodyEl) {
                                var marks = textBodyEl.querySelectorAll('mark.group-highlight-active');
                                if (marks.length > 0) {
                                    var mark = marks[0];
                                    var parent = textBodyEl;
                                    var markTop = mark.offsetTop - parent.offsetTop;
                                    var centerOffset = parent.clientHeight / 2 - mark.clientHeight / 2;
                                    parent.scrollTop = Math.max(0, markTop - centerOffset);
                                }
                            }
                        }
                    } catch (_) {
                    }
                } catch (e) {
                    matchBody.textContent = '匹配出错: ' + e.message;
                    matchPanel.style.display = 'block';
                }
            }

            function tryLoadRegulex() {
                try {
                    var mod = window.__regulex || require('regulex');
                    railroadContainer.textContent = 'Regulex 引擎已加载，正在渲染...';
                    return { Raphael: mod.Raphael, parse: mod.parse, visualize: mod.visualize, Kit: mod.Kit };
                } catch (e) {
                    return false;
                }
            }

            function drawRailroad() {
                var mod = tryLoadRegulex();
                if (!mod) {
                    railroadContainer.innerHTML = 'Regulex 库尚未加载，请稍候...';
                    return;
                }
                try {
                    var raw = patternInput.value;
                    if (!raw) {
                        railroadContainer.innerHTML = '<div style="text-align: left;font-size: 13px;padding-left: 5px;">输入正则表达式以显示铁路图</div>';
                        return;
                    }
                    var flags = getFlags();
                    var tree = mod.parse(raw);
                    if (currentPaper) {
                        currentPaper.remove();
                        currentPaper = null;
                    }
                    var ct = graphCt;
                    var width = ct.clientWidth - 24 || 600;
                    var height = ct.clientHeight - 24 || 160;
                    if (width < 100) width = 600;
                    if (height < 100) height = 160;
                    var paper = new mod.Raphael(railroadContainer, width, height);
                    currentPaper = paper;
                    mod.visualize(tree, flags, paper);
                    railroadContainer.innerHTML = '';
                    railroadContainer.appendChild(paper.canvas);
                    var svgEl = railroadContainer.querySelector('svg');
                    if (svgEl) fixSvgNaN(svgEl);
                    vizReady = true;
                    regexAppState.raphael = mod.Raphael;
                    regexAppState.currentPaper = currentPaper;
                    regexAppState.vizReady = vizReady;
                } catch (e) {
                    if (currentPaper) {
                        try {
                            currentPaper.remove();
                        } catch (_) {
                        }
                        currentPaper = null;
                    }
                    railroadContainer.innerHTML = '铁路图渲染失败: ' + escapeHtml(e.message || e);
                }
            }

            function fixSvgNaN(svg) {
                var bgRect = svg.querySelector('rect[fill="#eeeeee"]');
                if (bgRect) {
                    bgRect.setAttribute('fill', '#ffffff');
                    bgRect.setAttribute('stroke', '#ffffff');
                }
                var tspans = svg.querySelectorAll('tspan');
                tspans.forEach(function (ts) {
                    if (ts.getAttribute('dy') === 'NaN') {
                        ts.setAttribute('dy', '0');
                    }
                    var x = ts.getAttribute('x');
                    if (x !== null && (x === 'NaN' || isNaN(parseFloat(x)))) {
                        ts.setAttribute('x', '0');
                    }
                    var y = ts.getAttribute('y');
                    if (y !== null && (y === 'NaN' || isNaN(parseFloat(y)))) {
                        ts.setAttribute('y', '0');
                    }
                });
                var texts = svg.querySelectorAll('text');
                texts.forEach(function (t) {
                    var x = t.getAttribute('x');
                    if (x !== null && (x === 'NaN' || isNaN(parseFloat(x)))) {
                        t.setAttribute('x', '0');
                    }
                    var y = t.getAttribute('y');
                    if (y !== null && (y === 'NaN' || isNaN(parseFloat(y)))) {
                        t.setAttribute('y', '0');
                    }
                });
            }

            // 初始化事件处理器存储对象
            _regexAppHandlers = {};

            _regexAppHandlers.exportImage = function exportImage() {
                var svgEl = railroadContainer.querySelector('svg');
                if (!svgEl) return;
                var serializer = new XMLSerializer();
                var svgStr = serializer.serializeToString(svgEl);
                var canvas = document.createElement('canvas');
                var ctx = canvas.getContext('2d');
                var img = new Image();
                img.onload = function () {
                    canvas.width = img.width * 2;
                    canvas.height = img.height * 2;
                    ctx.scale(2, 2);
                    ctx.fillStyle = '#ffffff';
                    ctx.fillRect(0, 0, canvas.width, canvas.height);
                    ctx.drawImage(img, 0, 0);
                    canvas.toBlob((blob) => {
                        downloadBlob(blob, 'regex-railroad.png');
                        showNotification('图片导出成功！', 'success');
                    }, 'image/png');
                };
                img.src = 'data:image/svg+xml;base64,' + btoa(unescape(encodeURIComponent(svgStr)));
            };

            _regexAppHandlers.embedCode = function embedCode() {
                var svgEl = railroadContainer.querySelector('svg');
                if (!svgEl) return;
                var serializer = new XMLSerializer();
                var svgStr = serializer.serializeToString(svgEl);
                copyTextToClipboard(svgStr).then(function () {
                    showError('SVG 代码已复制到剪贴板');
                    setTimeout(function () {
                        showError('');
                    }, 2000);
                }).catch(function () {
                    showError('复制失败，请手动复制');
                });
            };

            var debounceTimer = null;

            function scheduleUpdate() {
                if (debounceTimer) clearTimeout(debounceTimer);
                debounceTimer = setTimeout(function () {
                    try {
                        var raw = patternInput.value;
                        if (raw) {
                            var testFlags = getFlags();
                            new RegExp(raw, testFlags);
                        }
                        showError('');
                        updateAST();
                        updateMatches();
                        drawRailroad();
                    } catch (e) {
                        showError(e.message || '正则表达式错误');
                    }
                }, 300);
            }

            flagCheckboxes.forEach(function (cb) {
                cb.addEventListener('change', function () {
                    updateFlagsPreview();
                    scheduleUpdate();
                });
            });
            patternInput.addEventListener('input', scheduleUpdate);
            testText.addEventListener('input', function () {
                currentMatchIndex = 0;
                updateMatches();
            });

            function scrollToMatchItem(matchIndex) {
                var match = matchesData[matchIndex];
                if (!match) return;
                // 滚动 textarea 和文本面板到匹配位置
                scrollToMatch(match, testText, textBodyEl);
                // 滚动匹配结果面板 (regex-match-body) 到对应项，使用 scrollTop 避免影响父容器
                if (matchBody) {
                    var items = matchBody.querySelectorAll('span');
                    if (items && items[matchIndex]) {
                        var item = items[matchIndex];
                        var parent = matchBody;
                        var itemTop = item.offsetTop - parent.offsetTop;
                        var centerOffset = parent.clientHeight / 2 - item.clientHeight / 2;
                        parent.scrollTop = Math.max(0, itemTop - centerOffset);
                    }
                }
                // 滚动文本结果面板 (regex-text-body) 到高亮标记位置
                if (textBodyEl) {
                    var marks = textBodyEl.querySelectorAll('mark.group-highlight-active');
                    if (marks.length > 0) {
                        var mark = marks[0];
                        var parent = textBodyEl;
                        var markTop = mark.offsetTop - parent.offsetTop;
                        var centerOffset = parent.clientHeight / 2 - mark.clientHeight / 2;
                        parent.scrollTop = Math.max(0, markTop - centerOffset);
                    }
                }
            }
            _regexAppHandlers.prevMatch = function prevMatch() {
                if (matchesData.length === 0) return;
                var idx = currentMatchIndex - 1;
                if (idx < 0) idx = 0;
                currentMatchIndex = idx;
                updateMatches();
                scrollToMatchItem(currentMatchIndex);
            };
            _regexAppHandlers.nextMatch = function nextMatch() {
                if (matchesData.length === 0) return;
                var idx = currentMatchIndex + 1;
                if (idx >= matchesData.length) idx = matchesData.length - 1;
                currentMatchIndex = idx;
                updateMatches();
                scrollToMatchItem(currentMatchIndex);
            };
            _regexAppHandlers.replaceText = function replaceText() {
                try {
                    var raw = patternInput.value;
                    var replaceText = patternReplaceInput.value;
                    var testTextValue = testText.value;
                    if (!raw || !replaceText || !testTextValue) return;

                    var testFlags = getFlags();
                    var regex = new RegExp(raw, testFlags);
                    var result = testTextValue.replace(regex, replaceText);
                    if (result === testTextValue) {
                        showNotification('没有可替换的匹配', 'info');
                        return;
                    }
                    if (textBodyEl) textBodyEl.textContent = result;
                    showNotification('替换成功', 'info');
                } catch (e) {
                    showNotification('无效的正则表达式: ' + e.message, 'error');
                }
            };
            _regexAppHandlers.toggleRegexTable = function toggleRegexTable() {
                var visible = regexTableBody.style.display !== 'none';
                regexTableBody.style.display = visible ? 'none' : 'block';
                if (regexTableArrow) regexTableArrow.classList.toggle('open', !visible);
            };
            _regexAppHandlers.cancelReplace = function cancelReplace() {
                patternReplaceInput.value = '';
                updateMatches();
            };
            _regexAppHandlers.copyResult = function copyResult() {
                if (textBodyEl) {
                    var text = textBodyEl.textContent;
                    if (text) {
                        copyTextToClipboard(text).then(() => {
                            showNotification('复制成功', 'info');
                        }).catch(e => {
                            showNotification('复制失败: ' + e.message, 'error');
                        });
                    }
                }
            };
            // 先移除旧的事件处理器
            if (_regexAppHandlers) {
                copyResultBtn.removeEventListener('click', _regexAppHandlers.copyResult);
                replaceCancelBtn.removeEventListener('click', _regexAppHandlers.cancelReplace);
                replaceBtn.removeEventListener('click', _regexAppHandlers.replaceText);
                prevBtn.removeEventListener('click', _regexAppHandlers.prevMatch);
                nextBtn.removeEventListener('click', _regexAppHandlers.nextMatch);
                var oldRegexTableHeader = document.getElementById('regexTableHeader');
                if (oldRegexTableHeader) oldRegexTableHeader.removeEventListener('click', _regexAppHandlers.toggleRegexTable);
                exportBtn.removeEventListener('click', _regexAppHandlers.exportImage);
                embedBtn.removeEventListener('click', _regexAppHandlers.embedCode);
            }
            // 再绑定新的事件处理器（通过 _regexAppHandlers 存储引用，确保可移除）
            copyResultBtn.addEventListener('click', _regexAppHandlers.copyResult);
            replaceCancelBtn.addEventListener('click', _regexAppHandlers.cancelReplace);
            replaceBtn.addEventListener('click', _regexAppHandlers.replaceText);
            prevBtn.addEventListener('click', _regexAppHandlers.prevMatch);
            nextBtn.addEventListener('click', _regexAppHandlers.nextMatch);
            var regexTableHeader = document.getElementById('regexTableHeader');
            var regexTableBody = document.getElementById('regexTableBody');
            var regexTableArrow = document.getElementById('regexTableArrow');
            regexTableHeader.addEventListener('click', _regexAppHandlers.toggleRegexTable);
            exportBtn.addEventListener('click', _regexAppHandlers.exportImage);
            embedBtn.addEventListener('click', _regexAppHandlers.embedCode);
            updateFlagsPreview();
            scheduleUpdate();
        }

        function destroyRegesTest() {
            // 移除事件监听器
            if (_regexAppHandlers) {
                var btn = document.getElementById('regex-result-copy-btn');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.copyResult);
                btn = document.getElementById('regex-replace-cancel-btn');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.cancelReplace);
                btn = document.getElementById('regex-replace-btn');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.replaceText);
                btn = document.getElementById('regex-prev-btn');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.prevMatch);
                btn = document.getElementById('regex-next-btn');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.nextMatch);
                var header = document.getElementById('regexTableHeader');
                if (header) header.removeEventListener('click', _regexAppHandlers.toggleRegexTable);
                btn = document.getElementById('regex-railroad-export');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.exportImage);
                btn = document.getElementById('regex-railroad-embed');
                if (btn) btn.removeEventListener('click', _regexAppHandlers.embedCode);
                _regexAppHandlers = null;
            }
            if (regexAppState) {
                if (regexAppState.currentPaper) {
                    try {
                        regexAppState.currentPaper.remove();
                    } catch (_) {
                    }
                }
                regexAppState.raphael = null;
                regexAppState.currentPaper = null;
                regexAppState.vizReady = false;
            }
            regexAppState = null;
            var railroadContainer = document.getElementById('regex-railroad-container');
            if (railroadContainer) railroadContainer.innerHTML = '正在初始化 Regulex 渲染引擎...';
            var astContainer = document.getElementById('regex-ast-container');
            if (astContainer) astContainer.innerHTML = '输入正则后自动生成 AST';
        }

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.regex = { open: openRegexTest, destroy: destroyRegesTest };
})();
