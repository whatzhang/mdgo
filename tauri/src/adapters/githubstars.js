/**
 * Tauri GitHub 星标知识库适配层（P0）
 *
 * 封装 githubstars_* 命令（invoke），统一通过 window.__mdgoGithubStars 暴露，
 * 供 main.html「GitHub 星标知识库」页面（css_js/modules/js/workspace/githubstars.js）调用。
 *
 * 组织方式镜像 tauri/src/adapters/bookmark.js；差异点：
 * 非 Tauri 环境不整体跳过，而是每个方法返回 rejected Promise（不抛未捕获异常），
 * 页面侧统一走 loading/错误态渲染。
 *
 * 命令与参数（Rust 侧 #[tauri::command] snake_case，JS 侧 camelCase，Tauri 自动映射）：
 *   githubstars_set_token       { token: Option<String> }          —— PAT 写入系统钥匙串（keyring，service=mdgo-github）；null/空 = 断开并清除
 *   githubstars_test_connection { }                                —— 校验 PAT / scope，返回 { login, scopes, quota_* }
 *   githubstars_sync            { dirPath, mode }                  —— 星标同步；mode="full" 强制全量 / "incremental" 游标增量
 *   githubstars_list            { dirPath, category, language, status, archived, sort, order, limit, offset }
 *                                                                          —— 本地星标库分页列表；sort ∈ starred/name/stars/pushed
 *   githubstars_search          { dirPath, query, category, language, status, limit, offset } —— LIKE ∪ 向量补位混合检索
 *   githubstars_stat            { dirPath }                        —— 统计卡数据
 *   githubstars_get             { dirPath, id }                    —— 单仓库详情（AI 摘要 / 标签 / 分类 / README / 元数据）
 *   githubstars_enrich_start    { dirPath }                        —— 启动 AI 富化 Worker（幂等）
 *   githubstars_get_settings    { dirPath }                        —— 读取设置（同步 / 知识化，不含 token）
 *   githubstars_save_settings   { dirPath, settings }              —— 保存设置
 *
 * dirPath 由页面模块 mount 时经 configure({dirPath}) 注入，本层随命令统一下发。
 *
 * 边界：GitHub API 调用全部在 Rust 侧完成；本适配层只做 invoke 转发与参数归一，
 * 不落盘、不持有 token。
 */

(function () {
    'use strict';

    // Tauri v2 默认注入 window.__TAURI__；部分打包配置只暴露 __TAURI_INTERNALS__。
    // 两种入口都探测，避免桌面端被误判成 Web 预览（与 sync.js 同策略）。
    function resolveInvoke() {
        if (typeof window === 'undefined') return null;
        if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
            return window.__TAURI__.core.invoke;
        }
        if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {
            return window.__TAURI_INTERNALS__.invoke;
        }
        return null;
    }

    var tauriInvoke = resolveInvoke();

    // 当前知识库目录（{dir}/.mdgo 定位基准）：由页面模块 mount 时经 configure 注入，
    // 随每个需要它的命令一起下发（对齐 Rust 侧 dir_path 参数）。
    var dirPath = '';

    /** 非 Tauri 环境的优雅降级：返回 rejected Promise，并挂一个空 catch 防止未处理拒绝告警；
     *  调用方仍会正常收到 rejection（await / .catch 均可捕获）。 */
    function unavailable(name) {
        var err = new Error('[GitHubStarsAdapter] 非 Tauri 环境，' + name + ' 不可用');
        var p = Promise.reject(err);
        p.catch(function () { /* 仅防未处理 Promise 拒绝告警 */ });
        return p;
    }

    /** 统一入口：转发 invoke；同步抛错也转为 rejected Promise，绝不向外抛异常。 */
    function invoke(command, args) {
        if (typeof tauriInvoke !== 'function') return unavailable(command);
        try {
            return Promise.resolve(tauriInvoke(command, args || {}));
        } catch (e) {
            var p = Promise.reject(e instanceof Error ? e : new Error(String(e)));
            p.catch(function () { /* 仅防未处理 Promise 拒绝告警 */ });
            return p;
        }
    }

    function tokenArg(token) {
        if (token === null || token === undefined) return null;
        var s = String(token).trim();
        return s === '' ? null : s;
    }

    var githubStarsApi = {
        /** 是否处于 Tauri 桌面环境（页面用于切换「Web 预览」提示） */
        isAvailable: function () {
            return typeof tauriInvoke === 'function';
        },

        /** 配置当前知识库目录（页面模块 mount 时调用）；dirPath 随需要它的命令下发 */
        configure: function (opts) {
            if (opts && opts.dirPath !== undefined && opts.dirPath !== null) {
                dirPath = String(opts.dirPath);
            }
        },

        /** 设置（或清除）PAT：token 为 null/空字符串 = 断开连接并删除 keyring 凭据 */
        setToken: function (token) {
            return invoke('githubstars_set_token', { token: tokenArg(token) });
        },

        /** 连接测试：校验 token / scope，返回登录名与 API 配额 */
        testConnection: function () {
            return invoke('githubstars_test_connection', {});
        },

        /** token 是否已设置（只读 keyring，无网络）：返回 { connected, masked } */
        tokenStatus: function () {
            return invoke('githubstars_token_status', {});
        },

        /** 立即同步星标；opts.force = true 时忽略游标全量拉取（mode="full"） */
        sync: function (opts) {
            return invoke('githubstars_sync', {
                dirPath: dirPath,
                mode: (opts && opts.force) ? 'full' : 'incremental',
            });
        },

        /** 本地星标库列表（分页 + 排序 + 可选分类/语言/状态过滤；缺省排除归档） */
        list: function (opts) {
            opts = opts || {};
            var pageSize = opts.pageSize || 100;
            var page = opts.page || 1;
            return invoke('githubstars_list', {
                dirPath: dirPath,
                category: opts.category || null,
                language: opts.language || null,
                status: opts.status || null,
                archived: opts.archived === undefined ? false : !!opts.archived,
                sort: opts.sort || 'starred',
                order: opts.order || 'desc',
                limit: pageSize,
                offset: (page - 1) * pageSize,
            });
        },

        /** 检索：query 为关键词/自然语言（服务端 LIKE ∪ 向量补位混合检索） */
        search: function (query, opts) {
            opts = opts || {};
            return invoke('githubstars_search', {
                dirPath: dirPath,
                query: String(query || ''),
                category: opts.category || null,
                language: opts.language || null,
                status: opts.status || null,
                limit: opts.limit || 20,
                offset: opts.offset || 0,
            });
        },

        /** 统计（UI 统计卡：总数 / ready / pending / failed / archived） */
        stat: function () {
            return invoke('githubstars_stat', { dirPath: dirPath });
        },

        /** 单仓库详情 */
        get: function (id) {
            return invoke('githubstars_get', { dirPath: dirPath, id: id });
        },

        /** 启动 AI 富化（Enrichment Worker；运行中则幂等无操作）。
         *  opts.ids 非空 = 定向重新分析（先把这些条目重置为 pending）。 */
        enrichStart: function (opts) {
            return invoke('githubstars_enrich_start', {
                dirPath: dirPath,
                ids: (opts && Array.isArray(opts.ids) && opts.ids.length) ? opts.ids : null,
            });
        },

        /** 手动更新分类 / 标签（None 表示不修改；tags 传数组覆盖） */
        updateMeta: function (id, opts) {
            opts = opts || {};
            return invoke('githubstars_update_meta', {
                dirPath: dirPath,
                id: String(id),
                category: opts.category === undefined ? null : opts.category,
                tags: Array.isArray(opts.tags) ? opts.tags : null,
            });
        },

        /** L3 深度知识化：README 全文分块 → 向量入库，标记 knowledge_level=L3。
         *  ids 为仓库 id 列表（一次一条或少量，避免长任务阻塞 UI）。 */
        deepIngest: function (ids) {
            return invoke('githubstars_deep_ingest', {
                dirPath: dirPath,
                ids: Array.isArray(ids) ? ids : [],
            });
        },

        /** 读取设置（同步 / 知识化，不含 token） */
        getSettings: function () {
            return invoke('githubstars_get_settings', { dirPath: dirPath });
        },

        /** 保存设置（部分更新，Rust 侧合并） */
        saveSettings: function (settings) {
            return invoke('githubstars_save_settings', { dirPath: dirPath, settings: settings || {} });
        },
    };

    window.__mdgoGithubStars = githubStarsApi;
    if (typeof tauriInvoke === 'function') {
        console.log('[GitHubStarsAdapter] GitHub 星标适配层就绪');
    } else {
        console.warn('[GitHubStarsAdapter] 非 Tauri 环境，方法返回 rejected Promise 优雅降级');
    }
})();
