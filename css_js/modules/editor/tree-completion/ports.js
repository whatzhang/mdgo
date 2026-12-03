/**
 * tree-completion/ports.js —— 端口契约常量（SOLID：接口隔离 / 依赖倒置）
 *
 * 本文件只定义常量与 JSDoc 契约，不含任何业务逻辑：
 *   - TreeReadPort   只读上下文（控制器依赖它，不依赖 jsMind/OPML）
 *   - TreeWritePort  应用建议（文本写入 / 子节点插入）
 *   - TreeViewPort   展示（灰字 / 幽灵子节点）
 *   - TransportPort  传输（Tauri IPC，可被测试 mock）
 *
 * 适配器（adapters/mindmap.js、adapters/outline.js）分别实现前三个端口；
 * index.js 负责组装与依赖注入。
 */
(function (global) {
    'use strict';

    var SURFACES = Object.freeze({
        MINDMAP: 'mindmap',
        OUTLINE: 'outline'
    });

    var MODES = Object.freeze({
        NODE_TEXT: 'node_text',
        CHILD_NODES: 'child_nodes'
    });

    var TRIGGERS = Object.freeze({
        AUTO: 'auto',
        MANUAL: 'manual'
    });

    /**
     * @typedef {{ id: string, text: string, depth: number, isRoot: boolean, hasChildren: boolean }} TreeNodeRef
     *
     * @typedef {Object} TreeReadPort
     * @property {() => string} getSurface
     * @property {() => string} getDocumentId
     * @property {() => number} getTreeRevision
     * @property {() => (TreeNodeRef|null)} getSelectedNode
     * @property {(nodeId: string) => string[]} getPath
     * @property {(nodeId: string) => string[]} getSiblings
     * @property {(nodeId: string) => string[]} getChildren
     * @property {(nodeId: string) => (string|null)} getNote
     * @property {() => number} getTreeSize
     * @property {() => boolean} isEditable
     * @property {() => boolean} isEditingNode
     * @property {() => (HTMLTextAreaElement|null)} getEditingTextarea
     *
     * @typedef {Object} TreeWritePort
     * @property {(text: string) => boolean} applyTextCompletion
     * @property {(texts: string[]) => boolean} insertChildNodes
     *
     * @typedef {Object} TreeViewPort
     * @property {(text: string) => boolean} showTextGhost
     * @property {() => void} clearTextGhost
     * @property {(items: string[], activeIndex: number) => void} showChildCandidates
     * @property {(index: number) => void} setActiveCandidate
     * @property {() => void} clearChildCandidates
     * @property {() => void} destroy
     *
     * @typedef {Object} TransportPort
     * @property {(request: Object) => Promise<Object>} complete
     * @property {(requestId: string) => Promise<void>} cancel
     */

    global.MdTreePorts = {
        SURFACES: SURFACES,
        MODES: MODES,
        TRIGGERS: TRIGGERS
    };
})(typeof window !== 'undefined' ? window : globalThis);
