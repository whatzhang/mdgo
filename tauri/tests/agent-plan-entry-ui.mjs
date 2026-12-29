// 真实 main.js 入口回归：/plan 前缀与“先规划”开关 → sendChatMessage → sendRagQuery → agent_query(planMode)。
// 只 mock Tauri IPC；file:// 下适配器模块的 CORS 报错与本次验证无关，不纳入失败条件。
// 运行：node tests/agent-plan-entry-ui.mjs
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { fileURLToPath, pathToFileURL } from 'node:url';
import path from 'node:path';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const mainUrl = pathToFileURL(path.join(__dirname, '..', '..', 'main.html')).href;
const executablePath = process.env.MDGO_BROWSER
    || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

const browser = await chromium.launch({ executablePath, headless: true, args: ['--no-sandbox', '--disable-gpu'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
await page.addInitScript(() => {
    window.__mockCalls = [];
    window.__mockListeners = {};
    window.__TAURI__ = {
        core: {
            invoke: async (cmd, args) => {
                window.__mockCalls.push({ cmd, args: JSON.parse(JSON.stringify(args || {})) });
                if (cmd === 'approval_get_mode') return 'ask';
                if (['approval_list_session_grants', 'agent_task_list', 'interaction_list_pending', 'chat_session_list'].includes(cmd)) return [];
                if (cmd === 'chat_session_create') return { id: 'session-test', title: 'test', type: 'rag' };
                if (cmd === 'chat_message_save') return { id: 'm1', created_at: Date.now() };
                return null;
            },
            convertFileSrc: p => p,
        },
        event: {
            listen: async (name, cb) => {
                (window.__mockListeners[name] = window.__mockListeners[name] || []).push(cb);
                return () => {};
            },
        },
        window: { getCurrentWindow: async () => ({ isMaximized: async () => false }) },
        path: {}, dialog: {}, os: {}, app: {},
    };
});
await page.goto(mainUrl, { waitUntil: 'domcontentloaded', timeout: 60000 });
await page.waitForTimeout(2000);

// 1) 入口元素存在并能切换“先规划”
const entry = await page.evaluate(() => ({
    planToggle: !!document.getElementById('chat-plan-toggle'),
    grantChips: !!document.getElementById('chat-session-grant-chips'),
    taskBar: !!document.getElementById('agent-global-task-bar'),
    hasToggleFn: typeof togglePlanMode === 'function',
}));
assert.deepEqual(entry, { planToggle: true, grantChips: true, taskBar: true, hasToggleFn: true });
assert.deepEqual(await page.evaluate(() => ({
    active: document.getElementById('chat-plan-toggle').classList.contains('active'),
    ariaPressed: document.getElementById('chat-plan-toggle').getAttribute('aria-pressed'),
})), { active: false, ariaPressed: 'false' }, '页面加载“先规划”应默认关闭');
await page.evaluate(() => {
    document.querySelectorAll('.modal-overlay').forEach(o => o.remove());
    document.getElementById('chat-container').style.display = 'block';
    chatMode = 'rag';
});
await page.click('#chat-plan-toggle');
assert.equal(await page.evaluate(() => document.getElementById('chat-plan-toggle').classList.contains('active')), true);

// 2) /plan 前缀 + 开关 → sendChatMessage 传入 planMode；普通消息为 false；/plan 可一次性生效
const sent = await page.evaluate(async () => {
    window.__sent = [];
    window.__origSendRagQuery = window.__origSendRagQuery || window.sendRagQuery;
    window.sendRagQuery = async (text, planMode) => { window.__sent.push({ text, planMode }); };
    setRootHandle({ path: 'C:/kb' });
    chatMode = 'rag';
    chatStreaming = false;
    chatSessionLoading = false;
    currentSessionId = 'session-test';
    currentRootPath = 'C:/kb';
    LOCAL_LLM_ENDPOINT = 'http://127.0.0.1:9999';
    chatMessages = [];
    document.getElementById('chat-plan-toggle').classList.add('active');
    document.getElementById('chat-input').value = '/plan 重构登录模块，并补充测试';
    await sendChatMessage();
    const prefixAndToggle = window.__sent.slice();
    const activeAfterFirstSend = document.getElementById('chat-plan-toggle').classList.contains('active');
    const ariaAfterFirstSend = document.getElementById('chat-plan-toggle').getAttribute('aria-pressed');
    window.__sent = [];
    document.getElementById('chat-plan-toggle').classList.remove('active');
    document.getElementById('chat-input').value = '普通问题';
    await sendChatMessage();
    const normal = window.__sent.slice();
    window.__sent = [];
    document.getElementById('chat-input').value = '/plan 只规划一次';
    await sendChatMessage();
    const prefixOnly = window.__sent.slice();
    return { prefixAndToggle, normal, prefixOnly, activeAfterFirstSend, ariaAfterFirstSend };
});
assert.deepEqual(sent.prefixAndToggle, [{ text: '重构登录模块，并补充测试', planMode: true }]);
assert.deepEqual(sent.normal, [{ text: '普通问题', planMode: false }]);
assert.deepEqual(sent.prefixOnly, [{ text: '只规划一次', planMode: true }]);
assert.equal(sent.activeAfterFirstSend, false, 'D-02：发送后“先规划”开关应复位');
assert.equal(sent.ariaAfterFirstSend, 'false', 'D-02：发送后 aria-pressed 应复位');

// 2b) D-02 生命周期：发送 / 切换模式 / 切换会话 / 新建会话均复位；Chat 模式不残留 active
const lifecycle = await page.evaluate(async () => {
    const btn = document.getElementById('chat-plan-toggle');
    const activate = () => {
        btn.classList.add('active');
        btn.setAttribute('aria-pressed', 'true');
    };
    const prepare = () => {
        window.sendRagQuery = async () => {};
        setRootHandle({ path: 'C:/kb' });
        chatMode = 'rag';
        chatStreaming = false;
        chatSessionLoading = false;
        currentSessionId = 'session-test';
        currentRootPath = 'C:/kb';
        LOCAL_LLM_ENDPOINT = 'http://127.0.0.1:9999';
        chatMessages = [];
    };

    prepare();
    activate();
    document.getElementById('chat-input').value = '发送一次后复位';
    await sendChatMessage();
    const afterSend = !btn.classList.contains('active') && btn.getAttribute('aria-pressed') === 'false';

    prepare();
    activate();
    let modeError = null;
    try { await setChatMode('normal'); } catch (e) { modeError = String(e); }
    const afterModeSwitch = !btn.classList.contains('active');

    prepare();
    currentSessionId = 'session-other';
    activate();
    let switchError = null;
    try { await switchChatSession('session-test', true); } catch (e) { switchError = String(e); }
    const afterSessionSwitch = !btn.classList.contains('active');

    prepare();
    activate();
    let newError = null;
    try { await createNewChatSession(); } catch (e) { newError = String(e); }
    const afterNewSession = !btn.classList.contains('active');

    prepare();
    chatMode = 'normal';
    btn.classList.remove('active');
    btn.setAttribute('aria-pressed', 'false');
    togglePlanMode();
    const chatModeBlocked = !btn.classList.contains('active');
    return {
        afterSend, afterModeSwitch, afterSessionSwitch, afterNewSession, chatModeBlocked,
        modeError, switchError, newError,
    };
});
assert.equal(lifecycle.afterSend, true, '发送后复位');
assert.equal(lifecycle.afterModeSwitch, true, 'setChatMode 切换模式应复位');
assert.equal(lifecycle.afterSessionSwitch, true, 'switchChatSession 切换会话应复位');
assert.equal(lifecycle.afterNewSession, true, 'createNewChatSession 新建会话应复位');
assert.equal(lifecycle.chatModeBlocked, true, 'Chat 模式不得保留“先规划”active');

// 3) 真实 sendRagQuery → agent_query 参数中 planMode 正确透传
const args = await page.evaluate(async () => {
    window.sendRagQuery = window.__origSendRagQuery;
    window.__mockCalls.length = 0;
    setRootHandle({ path: 'C:/kb' });
    chatMode = 'rag';
    chatStreaming = false;
    chatSessionLoading = false;
    currentSessionId = 'session-test';
    currentRootPath = 'C:/kb';
    LOCAL_LLM_ENDPOINT = 'http://127.0.0.1:9999';
    chatMessages = [];
    await sendRagQuery('帮我重构登录模块', true);
    await sendRagQuery('普通问题', false);
    return window.__mockCalls
        .filter(c => c.cmd === 'agent_query')
        .map(c => ({ query: c.args.query, planMode: c.args.planMode, hasRequestId: !!c.args.requestId }));
});
assert.deepEqual(args, [
    { query: '帮我重构登录模块', planMode: true, hasRequestId: true },
    { query: '普通问题', planMode: false, hasRequestId: true },
]);

await browser.close();
console.log('agent-plan-entry-ui: all checks passed');
