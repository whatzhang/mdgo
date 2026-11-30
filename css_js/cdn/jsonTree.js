/**
 * JSON Tree library (lazy-rendering variant of jsonTreeViewer)
 * http://github.com/summerstyle/jsonTreeViewer
 *
 * Copyright 2017 Vera Lobacheva (http://iamvera.com)
 * Released under the MIT license (LICENSE.txt)
 *
 * 2026-06 mdgo 性能改造
 *  - 子节点懒物化：构造只建当前层，展开时才建子层（DocumentFragment 批量挂载）；
 *  - 超长子列表分页（CHILD_PAGE）+「加载更多」占位行，宽列表不再一次建几十万 DOM；
 *  - label / 值一律 textContent 写入（修复旧版 innerHTML 拼接的 HTML 注入与转义问题）；
 *  - el.__jsonNode 反向映射，DOM 元素 → 节点对象 O(1)（旧版点击是全树搜索）；
 *  - 新增 destroy() / expandToDepth() / countNodes() / expandAllAsync()；
 *  - findAndHandle 基于原始数据迭代遍历 + 按需物化，不再全树建 DOM；
 *  - 全部遍历/展开为迭代实现，深嵌套 JSON（数千层）不再有递归爆栈风险。
 *
 * 公共 API 与旧版兼容：jsonTree.create(data, domEl) → Tree {
 *     rootNode, expand, collapse, findAndHandle, unmarkAll, toSourceJSON,
 *     destroy, expandToDepth, countNodes, expandAllAsync
 * }；节点对象保留 label / type / isComplex / isRoot / parent / el / childNodes /
 * mark / unmark / toggleMarked / expand / collapse / toggle / expandParent /
 * getJSONPath 等旧成员（childNodes 在首次展开前为 null，需要时用 ensureChildren()）。
 */

var jsonTree = (function() {

    /* ---------- Utilities ---------- */
    var utils = {

        /* Returns js-"class" of value, for example "[object Function]" */
        getClass : function(val) {
            return Object.prototype.toString.call(val);
        },

        /**
         * Returns a type of value (valid JSON data types only).
         * @returns {string} "object" | "array" | "null" | "boolean" | "number" | "string"
         */
        getType : function(val) {
            if (val === null) {
                return 'null';
            }

            switch (typeof val) {
                case 'number':
                    return 'number';

                case 'string':
                    return 'string';

                case 'boolean':
                    return 'boolean';
            }

            switch (utils.getClass(val)) {
                case '[object Array]':
                    return 'array';

                case '[object Object]':
                    return 'object';
            }

            throw new Error('Bad type: ' + utils.getClass(val));
        },

        /*
         * Checks for a valid type of root node: object or array only.
         */
        isValidRoot : function(jsonObj) {
            switch (utils.getType(jsonObj)) {
                case 'object':
                case 'array':
                    return true;
                default:
                    return false;
            }
        },

        /**
         * Sorted key list of an object value (arrays use numeric indices instead).
         */
        objectKeys : function(val) {
            return Object.keys(val).sort();
        },

        /**
         * Implements inheritance via an intermediate constructor.
         */
        inherits : (function() {
            var F = function() {};

            return function(Child, Parent) {
                F.prototype = Parent.prototype;
                Child.prototype = new F();
                Child.prototype.constructor = Child;
            };
        })(),

        /**
         * Extends some object.
         */
        extend : function(targetObj, sourceObj) {
            for (var prop in sourceObj) {
                if (sourceObj.hasOwnProperty(prop)) {
                    targetObj[prop] = sourceObj[prop];
                }
            }
        }
    };

    // 子节点分页上限：单个对象/数组一次最多物化这么多子节点，
    // 超出部分由「加载更多」占位行按需继续（见 _NodeComplex.ensureChildren）。
    var CHILD_PAGE = 2000;


    /* ---------- Node constructors ---------- */

    /**
     * The factory for creating nodes of a defined type.
     *
     * ~~~ Node ~~~ is a structure element of an object or an array with own
     * label (a key of an object or an index of an array) and a value of any
     * JSON data type. The root object or array is a node without label.
     *
     * @param label {string|number|null} - key name / array index / null for root
     * @param val {Object|Array|string|number|boolean|null} - a value of the node
     * @param isLast {boolean} - true if the node is the last of its siblings
     */
    function Node(label, val, isLast) {
        var nodeType = utils.getType(val);

        if (nodeType in Node.CONSTRUCTORS) {
            return new Node.CONSTRUCTORS[nodeType](label, val, isLast);
        } else {
            throw new Error('Bad type: ' + utils.getClass(val));
        }
    }

    Node.CONSTRUCTORS = {
        'boolean' : NodeBoolean,
        'number'  : NodeNumber,
        'string'  : NodeString,
        'null'    : NodeNull,
        'object'  : NodeObject,
        'array'   : NodeArray
    };

    /*
     * The constructor for simple types (string, number, boolean, null).
     * Builds its DOM with textContent only — values are never parsed as HTML.
     *
     * Markup (identical to the original jsonTreeViewer so the CSS keeps working):
     * <li class="jsontree_node">
     *     <span class="jsontree_label-wrapper">
     *         <span class="jsontree_label">"age"</span> :
     *     </span>
     *     <span class="jsontree_value-wrapper">
     *         <span class="jsontree_value jsontree_value_number">25</span>,
     *     </span>
     * </li>
     *
     * @abstract
     */
    function _NodeSimple(label, val, isLast) {
        if (this.constructor === _NodeSimple) {
            throw new Error('This is abstract class');
        }

        var self = this;

        self.label = label;
        self.isComplex = false;

        var el = document.createElement('li');
        el.classList.add('jsontree_node');

        var labelWrapper = document.createElement('span');
        labelWrapper.classList.add('jsontree_label-wrapper');
        var labelEl = document.createElement('span');
        labelEl.classList.add('jsontree_label');
        labelEl.textContent = '"' + String(label) + '"';
        labelWrapper.appendChild(labelEl);
        labelWrapper.appendChild(document.createTextNode(' : '));

        var valueWrapper = document.createElement('span');
        valueWrapper.classList.add('jsontree_value-wrapper');
        var valueEl = document.createElement('span');
        valueEl.classList.add('jsontree_value');
        valueEl.classList.add('jsontree_value_' + self.type);
        valueEl.textContent = (self.type === 'string') ? '"' + val + '"' : String(val);
        valueWrapper.appendChild(valueEl);
        if (!isLast) {
            valueWrapper.appendChild(document.createTextNode(','));
        }

        el.appendChild(labelWrapper);
        el.appendChild(valueWrapper);

        el.__jsonNode = self;
        self.el = el;
    }

    _NodeSimple.prototype = {
        constructor : _NodeSimple,

        /** Mark node */
        mark : function() {
            this.el.classList.add('jsontree_node_marked');
        },

        /** Unmark node */
        unmark : function() {
            this.el.classList.remove('jsontree_node_marked');
        },

        /** Mark or unmark node */
        toggleMarked : function() {
            this.el.classList.toggle('jsontree_node_marked');
        },

        /**
         * Expands all parent nodes of this node (iterative — deep trees are safe).
         */
        expandParent : function(isRecursive) {
            var parent = this.parent;
            while (parent) {
                parent.expand();
                parent = parent.parent;
            }
        },

        /**
         * Returns the JSON-path of this node.
         *
         * @param isInDotNotation {boolean} - dot notation if true, bracket notation otherwise
         */
        getJSONPath : function(isInDotNotation) {
            if (this.isRoot) {
                return "$";
            }

            var currentPath;

            if (this.parent.type === 'array') {
                currentPath = "[" + this.label + "]";
            } else {
                currentPath = isInDotNotation ? "." + this.label : "['" + this.label + "']";
            }

            return this.parent.getJSONPath(isInDotNotation) + currentPath;
        }
    };


    /*
     * The constructor for boolean values.
     * @constructor
     */
    function NodeBoolean(label, val, isLast) {
        this.type = "boolean";

        _NodeSimple.call(this, label, val, isLast);
    }
    utils.inherits(NodeBoolean, _NodeSimple);


    /*
     * The constructor for number values.
     * @constructor
     */
    function NodeNumber(label, val, isLast) {
        this.type = "number";

        _NodeSimple.call(this, label, val, isLast);
    }
    utils.inherits(NodeNumber, _NodeSimple);


    /*
     * The constructor for string values.
     * @constructor
     */
    function NodeString(label, val, isLast) {
        this.type = "string";

        _NodeSimple.call(this, label, val, isLast);
    }
    utils.inherits(NodeString, _NodeSimple);


    /*
     * The constructor for null values.
     * @constructor
     */
    function NodeNull(label, val, isLast) {
        this.type = "null";

        _NodeSimple.call(this, label, val, isLast);
    }
    utils.inherits(NodeNull, _NodeSimple);


    /*
     * The constructor for complex types (object, array).
     *
     * Children are LAZY: only this node's own DOM is built in the constructor;
     * child nodes are materialized by ensureChildren() when the node is expanded
     * or a lookup needs them. Oversized child lists are materialized in pages
     * with a "load more" placeholder row.
     *
     * Markup (identical to the original jsonTreeViewer):
     * <li class="jsontree_node jsontree_node_complex">
     *     <span class="jsontree_label-wrapper">
     *         <span class="jsontree_label">
     *             <span class="jsontree_expand-button" />
     *             "label"
     *         </span> :
     *     </span>
     *     <div class="jsontree_value-wrapper">
     *         <div class="jsontree_value jsontree_value_(object|array)">
     *             <b>{</b>
     *             <span class="jsontree_show-more">…</span>
     *             <ul class="jsontree_child-nodes" />
     *             <b>}</b>,
     *         </div>
     *     </div>
     * </li>
     *
     * @abstract
     */
    function _NodeComplex(label, val, isLast) {
        if (this.constructor === _NodeComplex) {
            throw new Error('This is abstract class');
        }

        var self = this;

        self.label = label;
        self.isComplex = true;

        // 懒加载状态：children 在展开/查找前不建
        self._val = val;
        self._keys = null;
        self._builtCount = 0;
        self._childrenFull = false;
        self._loadMoreEl = null;

        var el = document.createElement('li');
        el.classList.add('jsontree_node');
        el.classList.add('jsontree_node_complex');

        if (label !== null) {
            var labelWrapper = document.createElement('span');
            labelWrapper.classList.add('jsontree_label-wrapper');
            var labelEl = document.createElement('span');
            labelEl.classList.add('jsontree_label');
            var expandButton = document.createElement('span');
            expandButton.classList.add('jsontree_expand-button');
            labelEl.appendChild(expandButton);
            labelEl.appendChild(document.createTextNode('"' + String(label) + '"'));
            labelWrapper.appendChild(labelEl);
            labelWrapper.appendChild(document.createTextNode(' : '));
            el.appendChild(labelWrapper);

            self.isRoot = false;
        } else {
            self.isRoot = true;
            self.parent = null;

            el.classList.add('jsontree_node_expanded');
        }

        var valueWrapper = document.createElement('div');
        valueWrapper.classList.add('jsontree_value-wrapper');
        var valueEl = document.createElement('div');
        valueEl.classList.add('jsontree_value');
        valueEl.classList.add('jsontree_value_' + self.type);

        var openEl = document.createElement('b');
        openEl.textContent = self.sym[0];
        var showMoreEl = document.createElement('span');
        showMoreEl.classList.add('jsontree_show-more');
        showMoreEl.textContent = '\u2026';
        var childNodesUl = document.createElement('ul');
        childNodesUl.classList.add('jsontree_child-nodes');
        var closeEl = document.createElement('b');
        closeEl.textContent = self.sym[1];

        valueEl.appendChild(openEl);
        valueEl.appendChild(showMoreEl);
        valueEl.appendChild(childNodesUl);
        valueEl.appendChild(closeEl);
        if (!isLast) {
            valueEl.appendChild(document.createTextNode(','));
        }
        valueWrapper.appendChild(valueEl);
        el.appendChild(valueWrapper);

        el.__jsonNode = self;
        self.el = el;
        self.childNodes = null;
        self.childNodesUl = childNodesUl;

        self.isEmpty = (self._childTotal() === 0);
        if (self.isEmpty) {
            el.classList.add('jsontree_node_empty');
        }
    }

    utils.inherits(_NodeComplex, _NodeSimple);

    utils.extend(_NodeComplex.prototype, {
        constructor : _NodeComplex,

        /** Total child count (from the raw value, no DOM involved). */
        _childTotal : function() {
            if (Array.isArray(this._val)) {
                return this._val.length;
            }
            if (!this._keys) {
                this._keys = utils.objectKeys(this._val);
            }
            return this._keys.length;
        },

        /** Child label (key or index) at position i. */
        _childKeyAt : function(i) {
            return Array.isArray(this._val) ? i : this._keys[i];
        },

        /**
         * Materializes child nodes (JS objects + DOM).
         *
         * @param loadAll {boolean} - true: build every child (path lookups / expand-all);
         *                            false/omitted: build at most one page, the rest is
         *                            behind a "load more" placeholder row.
         * @param pageSize {number} - override for the per-call page size
         * @returns {Array} the materialized child nodes so far
         */
        ensureChildren : function(loadAll, pageSize) {
            var self = this;

            if (self._childrenFull) {
                return self.childNodes;
            }
            if (!self.childNodes) {
                self.childNodes = [];
            }

            var total = self._childTotal();
            var page = (pageSize > 0) ? pageSize : CHILD_PAGE;
            var target = loadAll ? total : Math.min(self._builtCount + page, total);

            if (target > self._builtCount) {
                var frag = document.createDocumentFragment();
                for (var i = self._builtCount; i < target; i++) {
                    var key = self._childKeyAt(i);
                    var child = new Node(key, self._val[key], i === total - 1);
                    child.parent = self;
                    self.childNodes.push(child);
                    frag.appendChild(child.el);
                }
                self._builtCount = target;
                // 新行必须插在「加载更多」占位行之前，否则分页顺序错乱
                if (self._loadMoreEl && self._loadMoreEl.parentNode === self.childNodesUl) {
                    self.childNodesUl.insertBefore(frag, self._loadMoreEl);
                } else {
                    self.childNodesUl.appendChild(frag);
                }
            }

            if (self._builtCount >= total) {
                self._childrenFull = true;
                self._updateLoadMore(0);
            } else {
                self._updateLoadMore(total - self._builtCount);
            }

            return self.childNodes;
        },

        /** "load more" placeholder row for partially materialized child lists. */
        _updateLoadMore : function(remaining) {
            var self = this;

            if (remaining <= 0) {
                if (self._loadMoreEl && self._loadMoreEl.parentNode) {
                    self._loadMoreEl.parentNode.removeChild(self._loadMoreEl);
                }
                self._loadMoreEl = null;
                return;
            }
            if (!self._loadMoreEl) {
                var li = document.createElement('li');
                li.classList.add('jsontree_load-more');
                // 事件委托时通过 __jsonNode 反查所属父节点
                li.__jsonNode = self;
                li.__isLoadMore = true;
                self._loadMoreEl = li;
                self.childNodesUl.appendChild(li);
            }
            self._loadMoreEl.textContent = '\u2026 \u8fd8\u6709 ' + remaining + ' \u9879\uff08\u70b9\u51fb\u52a0\u8f7d\u66f4\u591a\uff09';
        },

        /** Materialize the next page of children (the "load more" action). */
        loadMore : function() {
            this.ensureChildren(false);
        },

        /**
         * Expands this node.
         *
         * @param isRecursive {boolean} - also expand all descendant complex nodes
         *                                (children are still materialized per page;
         *                                 use expandAllAsync()/Tree.expand() for full)
         */
        expand : function(isRecursive) {
            if (this.isEmpty) {
                return;
            }

            // 只在从未物化时建首个分页：折叠后再展开不应偷偷加载更多子节点，
            // 加载更多只能通过「加载更多」占位行 / loadMore() / 全量 API 触发。
            if (this._builtCount === 0 && !this._childrenFull) {
                this.ensureChildren(false);
            }
            var children = this.childNodes || [];

            if (!this.isRoot) {
                this.el.classList.add('jsontree_node_expanded');
            }

            if (isRecursive) {
                var stack = [];
                for (var i = 0; i < children.length; i++) {
                    if (children[i].isComplex) {
                        stack.push(children[i]);
                    }
                }
                while (stack.length) {
                    var node = stack.pop();
                    if (node.isEmpty) {
                        continue;
                    }
                    if (node._builtCount === 0 && !node._childrenFull) {
                        node.ensureChildren(false);
                    }
                    if (!node.isRoot) {
                        node.el.classList.add('jsontree_node_expanded');
                    }
                    var grand = node.childNodes || [];
                    for (var j = 0; j < grand.length; j++) {
                        if (grand[j].isComplex) {
                            stack.push(grand[j]);
                        }
                    }
                }
            }
        },

        /**
         * Collapses this node (iterative when recursive).
         */
        collapse : function(isRecursive) {
            if (this.isEmpty) {
                return;
            }

            if (!this.isRoot) {
                this.el.classList.remove('jsontree_node_expanded');
            }

            if (isRecursive && this.childNodes) {
                var stack = [];
                for (var i = 0; i < this.childNodes.length; i++) {
                    if (this.childNodes[i].isComplex) {
                        stack.push(this.childNodes[i]);
                    }
                }
                while (stack.length) {
                    var node = stack.pop();
                    if (node.isEmpty) {
                        continue;
                    }
                    if (!node.isRoot) {
                        node.el.classList.remove('jsontree_node_expanded');
                    }
                    if (node.childNodes) {
                        for (var j = 0; j < node.childNodes.length; j++) {
                            if (node.childNodes[j].isComplex) {
                                stack.push(node.childNodes[j]);
                            }
                        }
                    }
                }
            }
        },

        /**
         * Expands a collapsed node or collapses an expanded one.
         *
         * @param {boolean} isRecursive - also expand/collapse descendants
         */
        toggle : function(isRecursive) {
            if (this.isEmpty) {
                return;
            }

            if (this.el.classList.contains('jsontree_node_expanded')) {
                this.collapse(isRecursive);
            } else {
                this.expand(isRecursive);
            }
        },

        /**
         * Find all descendant nodes matching a condition and handle them.
         * Materializes children as it walks (kept for API compatibility;
         * Tree.findAndHandle is the lazy search used by the app).
         */
        findChildren : function(matcher, handler, isRecursive) {
            if (this.isEmpty) {
                return;
            }

            var children = this.ensureChildren(true);

            for (var i = 0; i < children.length; i++) {
                if (matcher(children[i])) {
                    handler(children[i]);
                }

                if (children[i].isComplex && isRecursive) {
                    children[i].findChildren(matcher, handler, isRecursive);
                }
            }
        }
    });


    /*
     * The constructor for object values.
     * @constructor
     */
    function NodeObject(label, val, isLast) {
        this.sym = ['{', '}'];
        this.type = "object";

        _NodeComplex.call(this, label, val, isLast);
    }
    utils.inherits(NodeObject, _NodeComplex);


    /*
     * The constructor for array values.
     * @constructor
     */
    function NodeArray(label, val, isLast) {
        this.sym = ['[', ']'];
        this.type = "array";

        _NodeComplex.call(this, label, val, isLast);
    }
    utils.inherits(NodeArray, _NodeComplex);


    /* ---------- The tree constructor ---------- */

    /**
     * The constructor for the json tree.
     * It contains only one Node (array or object), without a property name.
     *
     * @constructor
     * @param jsonObj {Object | Array} - data for the tree
     * @param domEl {DOMElement} - wrapper element for the tree
     */
    function Tree(jsonObj, domEl) {
        this.wrapper = document.createElement('ul');
        this.wrapper.className = 'jsontree_tree clearfix';

        this.rootNode = null;
        this.destroyed = false;

        this.sourceJSONObj = jsonObj;

        this.loadData(jsonObj);
        this.appendTo(domEl);
    }

    Tree.prototype = {
        constructor : Tree,

        /**
         * Fill new data in the current json tree.
         *
         * @param {Object | Array} jsonObj - json data
         */
        loadData : function(jsonObj) {
            if (!utils.isValidRoot(jsonObj)) {
                alert('The root should be an object or an array');
                return;
            }

            this.sourceJSONObj = jsonObj;

            this.rootNode = new Node(null, jsonObj, true);
            this.wrapper.innerHTML = '';
            this.wrapper.appendChild(this.rootNode.el);
        },

        /**
         * Appends the tree to a DOM element (or moves it to a new place).
         *
         * @param {DOMElement} domEl
         */
        appendTo : function(domEl) {
            domEl.appendChild(this.wrapper);
        },

        /**
         * Expands all tree nodes (objects or arrays) recursively, fully.
         * Synchronous — only for small trees; use expandAllAsync() for big ones.
         *
         * @param {Function} filterFunc - 'true' if this node should be expanded
         */
        expand : function(filterFunc) {
            var root = this.rootNode;

            if (!root || !root.isComplex) {
                return;
            }

            if (typeof filterFunc === 'function') {
                var children = root.ensureChildren(true);
                for (var i = 0; i < children.length; i++) {
                    if (children[i].isComplex && filterFunc(children[i])) {
                        children[i].expand();
                    }
                }
                return;
            }

            // 全量展开（迭代实现，深树安全）
            root.ensureChildren(true);
            if (!root.isRoot) {
                root.el.classList.add('jsontree_node_expanded');
            }
            var stack = [];
            for (var k = 0; k < root.childNodes.length; k++) {
                if (root.childNodes[k].isComplex) {
                    stack.push(root.childNodes[k]);
                }
            }
            while (stack.length) {
                var node = stack.pop();
                if (node.isEmpty) {
                    continue;
                }
                node.ensureChildren(true);
                if (!node.isRoot) {
                    node.el.classList.add('jsontree_node_expanded');
                }
                for (var j = 0; j < node.childNodes.length; j++) {
                    if (node.childNodes[j].isComplex) {
                        stack.push(node.childNodes[j]);
                    }
                }
            }
        },

        /**
         * Chunked full expansion for big trees: spreads materialization across
         * animation frames so the UI keeps painting. Resolves true when done,
         * false when the tree was destroyed meanwhile.
         *
         * @param {number} budgetMs - time budget per frame (default 8ms)
         * @returns {Promise<boolean>}
         */
        expandAllAsync : function(budgetMs) {
            var self = this;

            return new Promise(function(resolve) {
                var root = self.rootNode;
                if (self.destroyed || !root || !root.isComplex) {
                    resolve(false);
                    return;
                }

                self._expandAllCancelled = false;
                var queue = [root];
                var head = 0;

                function step() {
                    if (self.destroyed || self._expandAllCancelled) {
                        resolve(false);
                        return;
                    }
                    var deadline = (typeof performance !== 'undefined' ? performance.now() : Date.now())
                        + (budgetMs > 0 ? budgetMs : 8);
                    while (head < queue.length) {
                        var node = queue[head++];
                        if (!node.isEmpty) {
                            // 每帧只物化一小页：单个含数十万子项的节点也不会一口气建完
                            node.ensureChildren(false, 500);
                            if (!node.isRoot) {
                                node.el.classList.add('jsontree_node_expanded');
                            }
                            if (!node._childrenFull) {
                                // 本节点还有后续分页，排队下一帧继续
                                queue.push(node);
                            } else {
                                for (var i = 0; i < node.childNodes.length; i++) {
                                    if (node.childNodes[i].isComplex) {
                                        queue.push(node.childNodes[i]);
                                    }
                                }
                            }
                        }
                        if ((typeof performance !== 'undefined' ? performance.now() : Date.now()) >= deadline) {
                            break;
                        }
                    }
                    if (head < queue.length) {
                        requestAnimationFrame(step);
                    } else {
                        resolve(true);
                    }
                }

                step();
            });
        },

        /**
         * Expands nodes down to the given depth and collapses the rest.
         * Nodes at depth < level are expanded (level 1 = top-level keys visible,
         * each collapsed) — same semantics as the old collapse-to-level buttons.
         *
         * @param {number} level - depth threshold (1..10)
         * @param {number} [maxNodes] - materialization budget (default 30000):
         *        宽列表场景（几十个各含数千项的对象）下即使只展开一层也可能上百万 DOM，
         *        预算用尽后未展开的节点保持折叠（单行显示），不会冻结页面。
         */
        expandToDepth : function(level, maxNodes) {
            var root = this.rootNode;

            if (!root || !root.isComplex) {
                return;
            }

            var maxDepth = Number(level);
            if (!(maxDepth >= 1)) {
                maxDepth = 1;
            }
            var budget = (maxNodes > 0) ? maxNodes : 30000;
            var materialized = 0;

            var stack = [{ node: root, depth: 0 }];
            while (stack.length) {
                var item = stack.pop();
                var node = item.node;
                if (!node.isComplex || node.isEmpty) {
                    continue;
                }
                if (item.depth < maxDepth) {
                    if (materialized >= budget) {
                        // 预算用尽：保持折叠（其子节点不物化）
                        continue;
                    }
                    node.expand();   // 非递归：只物化一层（一页）
                    materialized += (node.childNodes ? node.childNodes.length : 0);
                    var children = node.childNodes || [];
                    for (var i = 0; i < children.length; i++) {
                        if (children[i].isComplex) {
                            stack.push({ node: children[i], depth: item.depth + 1 });
                        }
                    }
                } else {
                    node.collapse();
                }
            }
        },

        /**
         * Collapses all tree nodes (objects or arrays) recursively.
         */
        collapse : function() {
            if (this.rootNode && typeof this.rootNode.collapse === 'function') {
                this.rootNode.collapse(true);
            }
        },

        /**
         * Returns the source json-string (pretty-printed).
         *
         * @param {boolean} isPrettyPrinted - 'true' for pretty-printed string
         */
        toSourceJSON : function(isPrettyPrinted) {
            if (!isPrettyPrinted) {
                return JSON.stringify(this.sourceJSONObj);
            }

            var DELIMETER = "[%^$#$%^%]",
                jsonStr = JSON.stringify(this.sourceJSONObj, null, DELIMETER);

            jsonStr = jsonStr.split("\n").join("<br />");
            jsonStr = jsonStr.split(DELIMETER).join("&nbsp;&nbsp;&nbsp;&nbsp;");

            return jsonStr;
        },

        /**
         * Find all nodes that match a condition and handle them — without
         * materializing the whole tree: the walk is over the raw data and only
         * matching paths are turned into real nodes.
         *
         * The matcher sees a lightweight probe { label, type, isComplex };
         * the handler receives the materialized node. Root itself is not tested
         * (same as the original findChildren semantics).
         */
        findAndHandle : function(matcher, handler) {
            var root = this.rootNode;

            if (this.destroyed || !root || !root.isComplex) {
                return;
            }

            var self = this;
            // 栈项：{ val, label, parent }；命中时沿 parent 链重建路径
            var stack = [];
            pushChildren(this.sourceJSONObj, null);

            function entryList(val) {
                var list = [];
                if (Array.isArray(val)) {
                    for (var i = 0; i < val.length; i++) {
                        list.push([i, val[i]]);
                    }
                } else {
                    var keys = utils.objectKeys(val);
                    for (var j = 0; j < keys.length; j++) {
                        list.push([keys[j], val[keys[j]]]);
                    }
                }
                return list;
            }

            function pushChildren(val, parentItem) {
                var entries = entryList(val);
                // 逆序入栈 → 正序弹出
                for (var i = entries.length - 1; i >= 0; i--) {
                    stack.push({
                        val: entries[i][1],
                        label: entries[i][0],
                        parent: parentItem
                    });
                }
            }

            while (stack.length) {
                var item = stack.pop();
                var type = utils.getType(item.val);
                var isComplex = (type === 'object' || type === 'array');

                if (matcher({ label: item.label, type: type, isComplex: isComplex })) {
                    var path = [];
                    var walk = item;
                    // 注意：顶层条目（parent 为 null）自身也要计入路径
                    while (walk) {
                        path.unshift(walk.label);
                        walk = walk.parent;
                    }
                    var node = self._materializePath(path);
                    if (node) {
                        handler(node);
                    }
                }

                if (isComplex) {
                    pushChildren(item.val, item);
                }
            }
        },

        /**
         * Materializes and returns the node at a path (list of keys/indices).
         * @returns {Node|null}
         */
        _materializePath : function(path) {
            var node = this.rootNode;

            if (!node || !node.isComplex) {
                return null;
            }

            for (var i = 0; i < path.length; i++) {
                if (!node.isComplex) {
                    return null;
                }
                var children = node.ensureChildren(true);
                var key = String(path[i]);
                var found = null;
                for (var j = 0; j < children.length; j++) {
                    if (String(children[j].label) === key) {
                        found = children[j];
                        break;
                    }
                }
                if (!found) {
                    return null;
                }
                node = found;
            }
            return node;
        },

        /**
         * Total node count (complex + simple) in the source data, iteratively.
         */
        countNodes : function() {
            var count = 0;

            if (!this.sourceJSONObj || typeof this.sourceJSONObj !== 'object') {
                return 0;
            }

            var stack = [this.sourceJSONObj];
            while (stack.length) {
                var val = stack.pop();
                count++;
                if (val !== null && typeof val === 'object') {
                    if (Array.isArray(val)) {
                        for (var i = 0; i < val.length; i++) {
                            stack.push(val[i]);
                        }
                    } else {
                        var keys = utils.objectKeys(val);
                        for (var j = 0; j < keys.length; j++) {
                            stack.push(val[keys[j]]);
                        }
                    }
                }
            }
            return count;
        },

        /**
         * Unmark all marked nodes (only materialized nodes can be marked).
         */
        unmarkAll : function() {
            if (!this.wrapper) {
                return;
            }
            var marked = this.wrapper.querySelectorAll('.jsontree_node_marked');
            for (var i = 0; i < marked.length; i++) {
                marked[i].classList.remove('jsontree_node_marked');
            }
        },

        /**
         * Requests cancellation of an in-flight expandAllAsync() run
         * (e.g. the user collapsed everything or switched files meanwhile).
         */
        cancelExpandAll : function() {
            this._expandAllCancelled = true;
        },

        /**
         * Detaches the tree from the DOM and drops all references.
         */
        destroy : function() {
            this.destroyed = true;
            this._expandAllCancelled = true;
            if (this.wrapper && this.wrapper.parentNode) {
                this.wrapper.parentNode.removeChild(this.wrapper);
            }
            this.rootNode = null;
            this.sourceJSONObj = null;
        }
    };


    /* ---------- Public methods ---------- */
    return {
        /**
         * Creates a new tree from the data and appends it to the DOM element.
         *
         * @param jsonObj {Object | Array} - json data
         * @param domEl {DOMElement} - the wrapper element
         * @returns {Tree}
         */
        create : function(jsonObj, domEl) {
            return new Tree(jsonObj, domEl);
        }
    };
})();
