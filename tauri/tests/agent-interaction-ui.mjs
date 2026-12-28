// 真实前端交互模块回归：用 file:// 加载测试夹具，mock Tauri IPC/事件，验证
// 审批 / 计划评审 / 多问题 / 待处理通知 / 会话允许 / 刷新恢复的 UI 到 IPC 闭环。
// 运行：node tests/agent-interaction-ui.mjs
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { fileURLToPath, pathToFileURL } from 'node:url';
import path from 'node:path';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const harnessUrl = pathToFileURL(path.join(__dirname, 'agent-interaction-harness.html')).href;
const executablePath = process.env.MDGO_BROWSER
    || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

async function initPage(page) {
    await page.goto(harnessUrl);
    await page.evaluate(() => { window.currentSessionId = 'session-1'; });
    await page.evaluate(async () => {
        await window.initAgentGlobalDialogs();
        await window.initAgentTaskObserver();
    });
    await page.waitForFunction(() => (window.__mockState.listeners['approval:request'] || []).length > 0);
}

const browser = await chromium.launch({ executablePath, headless: true, args: ['--no-sandbox', '--disable-gpu'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
const pageErrors = [];
page.on('pageerror', e => pageErrors.push(String(e)));
page.on('console', m => { if (m.type() === 'error') pageErrors.push(m.text()); });
await initPage(page);

// ── 1. 文件审批：真实 diff 预览 + 本会话允许 + 拒绝原因通道 + 撤销 chip ──
await page.evaluate(() => window.__mockEmit('approval:request', {
    request_id: 'approval-1',
    tool: 'edit',
    summary: '编辑文件 docs/产品路线图.md（替换 42 字符 → 58 字符）',
    detail: '内容替换不可撤销,请确认这是预期修改',
    call_id: 'call-1',
    session_id: 'session-1',
    task_request_id: 'task-1',
    high_risk: false,
    allow_session: true,
    preview: {
        kind: 'diff',
        lines: [
            { kind: 'meta', text: '文件：docs/产品路线图.md' },
            { kind: 'del', text: '本周目标：完成评审' },
            { kind: 'add', text: '本周目标：完成评审并发布预览版' },
        ],
        truncated: false, additions: 1, deletions: 1,
    },
}));
await page.waitForSelector('#agent-interaction-overlay .agent-interaction-modal');
assert.equal(await page.locator('.confirm-modal-title').innerText(), 'AI 请求修改文件');
assert.equal(await page.locator('.agent-preview-line.del').count(), 1);
assert.equal(await page.locator('.agent-preview-line.add').count(), 1);
assert.ok(await page.locator('#agent-allow-session').isVisible(), '低风险单文件编辑应显示本会话允许');
assert.ok((await page.locator('.agent-pending-count').innerText()).includes('1 项'));
await page.fill('#agent-approval-reason', '先确认内容');
await page.check('#agent-allow-session');
await page.click('#agent-btn-ok');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
let call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'approval_respond');
    return list[list.length - 1].args;
});
assert.equal(call.requestId, 'approval-1');
assert.equal(call.approved, true);
assert.equal(call.allowSession, true);
// 允许后刷新会话 chip；点击 × 撤销
await page.waitForSelector('.chat-session-grant-chip');
assert.ok((await page.locator('.chat-session-grant-chip').innerText()).includes('edit'));
await page.click('.chat-session-grant-chip button');
await page.waitForFunction(() => document.querySelectorAll('.chat-session-grant-chip').length === 0);
assert.ok(await page.evaluate(() => window.__mockState.calls.some(c => c.cmd === 'approval_revoke_session'
    && c.args.tool === 'edit' && c.args.sessionId === 'session-1')));
await page.waitForFunction(() => !document.querySelector('.agent-pending-dock'));
assert.equal(await page.locator('.agent-pending-dock').count(), 0, '结算后待处理通知应消失');

// ── 1b. IPC 暂时失败：模态框保留、控件恢复可操作，重试仍可结算 ──
await page.evaluate(() => {
    window.__mockState.failNext = null;
    window.__mockEmit('approval:request', {
        request_id: 'approval-fail', tool: 'edit', summary: '编辑文件 notes/retry.md', detail: '',
        call_id: 'call-fail', session_id: 'session-1', task_request_id: 'task-fail',
        high_risk: false, allow_session: true,
        preview: { kind: 'diff', lines: [{ kind: 'add', text: 'retry' }], truncated: false, additions: 1, deletions: 0 },
    });
});
await page.waitForSelector('#agent-interaction-overlay');
await page.evaluate(() => { window.__mockState.failNext = 'approval_respond'; });
await page.click('#agent-btn-cancel');
await page.waitForTimeout(250);
assert.ok(await page.locator('#agent-interaction-overlay').isVisible(), '回传失败时模态框不应关闭');
assert.equal(await page.locator('#agent-btn-cancel').isDisabled(), false, '失败后按钮应恢复');
assert.equal(await page.locator('#agent-approval-reason').isDisabled(), false, '失败后原因输入应恢复');
assert.equal(await page.locator('#agent-allow-session').isDisabled(), false, '失败后本会话允许复选框应恢复');
await page.click('#agent-btn-cancel');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
await page.waitForFunction(() => !document.querySelector('.agent-pending-dock'));

// ── 2. 高危审批：全局高危样式 + 拒绝原因 + 不显示本会话允许 ──
await page.evaluate(() => window.__mockEmit('approval:request', {
    request_id: 'approval-2', tool: 'mail_send', summary: '发送邮件到 3 位收件人（主题：周报）',
    detail: '发送后不可撤回', call_id: 'call-2', session_id: 'session-1', task_request_id: 'task-2',
    high_risk: true, allow_session: false,
    preview: { kind: 'email', lines: [
        { kind: 'meta', text: '收件人：a@example.com,b@example.com,c@example.com' },
        { kind: 'meta', text: '主题：周报' },
        { kind: 'context', text: '本周完成了交互治理改造。' },
    ], truncated: false, additions: 0, deletions: 0 },
}));
await page.waitForSelector('#agent-interaction-overlay .agent-interaction-modal.high-risk');
assert.equal(await page.locator('.confirm-modal-title').innerText(), 'AI 请求高危操作');
assert.ok(await page.locator('.agent-risk-banner').isVisible());
assert.equal(await page.locator('#agent-allow-session').count(), 0, '高危操作不得提供本会话允许');
await page.fill('#agent-approval-reason', '改为先保存草稿');
await page.click('#agent-btn-cancel');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'approval_respond');
    return list[list.length - 1].args;
});
assert.equal(call.requestId, 'approval-2');
assert.equal(call.approved, false);
assert.equal(call.reason, '改为先保存草稿');
assert.equal(call.allowSession, false);

// ── 3. 计划评审：修改意见回传（不执行原计划）+ 确认执行 ──
const planPayload = {
    plan_id: 'plan-1', request_id: 'task-3', session_id: 'session-1',
    plan: { goal: '重构模块 A', steps: ['梳理调用点', '拆分接口', '回归测试'], acceptance: ['测试全绿'],
        risks: ['影响旧调用'], touchpoints: ['src/a.rs'], non_goals: ['不改数据库'], rollback: ['git revert'] },
};
await page.evaluate(p => window.__mockEmit('plan:request', p), planPayload);
await page.waitForSelector('#agent-interaction-overlay .agent-interaction-modal');
assert.equal(await page.locator('.confirm-modal-title').innerText(), 'AI 任务计划，请确认是否执行');
assert.equal(await page.locator('#agent-plan-revise').isDisabled(), true, '空修改意见时不允许重新规划');
await page.fill('#agent-plan-feedback', '先补充风险分析，再拆分接口');
assert.equal(await page.locator('#agent-plan-revise').isDisabled(), false);
await page.click('#agent-plan-revise');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'plan_respond');
    return list[list.length - 1].args;
});
assert.equal(call.planId, 'plan-1');
assert.equal(call.action, 'revise');
assert.equal(call.approved, false);
assert.equal(call.feedback, '先补充风险分析，再拆分接口');

await page.evaluate(p => window.__mockEmit('plan:request', p), planPayload);
await page.waitForSelector('#agent-plan-ok');
await page.click('#agent-plan-ok');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'plan_respond');
    return list[list.length - 1].args;
});
assert.equal(call.action, 'approve');
assert.equal(call.approved, true);

// ── 4. 多问题：同一模态框、逐题单选/多选/自定义、一次提交整组答案 ──
const multiPayload = {
    question_id: 'q-multi-1', request_id: 'task-4', session_id: 'session-1', header: 'AI 需要确认',
    questions: [
        { id: 'scope', question: '目标库？', options: ['个人', '团队'], multi_select: false },
        { id: 'fmt', question: '输出格式？', options: ['Markdown', 'HTML'], multi_select: true, detail: '可多选' },
    ],
};
await page.evaluate(p => window.__mockEmit('question:request', p), multiPayload);
await page.waitForSelector('.agent-question-block[data-qid="scope"]');
assert.equal(await page.locator('.agent-question-block').count(), 2);
assert.ok((await page.locator('.agent-question-progress').innerText()).includes('已回答 0 / 2'));
assert.equal(await page.locator('#agent-q-submit').isDisabled(), true, '未答完不得提交');
await page.click('.agent-question-block[data-qid="scope"] .agent-q-option:has-text("个人")');
assert.ok((await page.locator('.agent-question-progress').innerText()).includes('已回答 1 / 2'));
assert.equal(await page.locator('#agent-q-submit').isDisabled(), true);
await page.click('.agent-question-block[data-qid="fmt"] .agent-q-option:has-text("Markdown")');
await page.click('.agent-question-block[data-qid="fmt"] .agent-q-option:has-text("HTML")');
await page.fill('.agent-question-block[data-qid="fmt"] .agent-q-custom', '含图表');
assert.ok((await page.locator('.agent-question-progress').innerText()).includes('已回答 2 / 2'));
assert.equal(await page.locator('#agent-q-submit').isDisabled(), false);
await page.click('#agent-q-submit');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'question_respond');
    return list[list.length - 1].args;
});
assert.equal(call.questionId, 'q-multi-1');
assert.equal(call.answers.length, 2);
assert.deepEqual(call.answers[0], { id: 'scope', selected: ['个人'], custom: null, skipped: false });
assert.deepEqual(call.answers[1], { id: 'fmt', selected: ['Markdown', 'HTML'], custom: '含图表', skipped: false });

// 逐题跳过 + 一次提交
await page.evaluate(p => window.__mockEmit('question:request', { ...p, question_id: 'q-multi-2' }), multiPayload);
await page.waitForSelector('.agent-question-block[data-qid="scope"]');
await page.click('.agent-question-block[data-qid="scope"] .agent-q-skip');
assert.ok((await page.locator('.agent-question-block[data-qid="scope"]').getAttribute('class')).includes('is-skipped'));
await page.click('.agent-question-block[data-qid="fmt"] .agent-q-option:has-text("HTML")');
await page.click('#agent-q-submit');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'question_respond');
    return list[list.length - 1].args;
});
assert.equal(call.answers[0].skipped, true);
assert.deepEqual(call.answers[0].selected, []);
assert.equal(call.answers[1].skipped, false);
assert.deepEqual(call.answers[1].selected, ['HTML']);

// 全部跳过直接提交整组 skipped=true
await page.evaluate(p => window.__mockEmit('question:request', { ...p, question_id: 'q-multi-3' }), multiPayload);
await page.waitForSelector('#agent-q-skip-all');
await page.click('#agent-q-skip-all');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'question_respond');
    return list[list.length - 1].args;
});
assert.equal(call.answers.every(a => a.skipped === true), true);
assert.equal(call.answers.every(a => a.selected.length === 0 && a.custom === null), true);

// 旧单问题字段兼容：自动归一为一个问题
await page.evaluate(() => window.__mockEmit('question:request', {
    question_id: 'q-legacy', request_id: 'task-4', question: '继续吗？', header: '确认', options: ['继续', '停止'],
}));
await page.waitForSelector('.agent-question-block');
assert.equal(await page.locator('.agent-question-block').count(), 1);
await page.click('.agent-q-option:has-text("继续")');
await page.click('#agent-q-submit');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'question_respond');
    return list[list.length - 1].args;
});
assert.deepEqual(call.answers, [{ id: 'q1', selected: ['继续'], custom: null, skipped: false }]);

// 取消语义：answers=null
await page.evaluate(p => window.__mockEmit('question:request', { ...p, question_id: 'q-multi-4' }), multiPayload);
await page.waitForSelector('#agent-q-cancel');
await page.click('#agent-q-cancel');
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
call = await page.evaluate(() => {
    const list = window.__mockState.calls.filter(c => c.cmd === 'question_respond');
    return list[list.length - 1].args;
});
assert.equal(call.answers, null);

// ── 5. 待处理通知：关闭通知 ≠ 拒绝；刷新恢复不自动弹窗、点击条目打开模态框 ──
await page.evaluate(() => window.__mockEmit('approval:request', {
    request_id: 'approval-3', tool: 'write', summary: '写入文件 notes/draft.md', detail: '',
    call_id: 'call-3', session_id: 'session-9', task_request_id: 'task-9', high_risk: false,
    allow_session: true, preview: { kind: 'diff', lines: [{ kind: 'add', text: 'hello' }], truncated: false, additions: 1, deletions: 0 },
}));
await page.waitForSelector('.agent-pending-dock');
// 关闭/收起通知条：不调用任何 respond，也不移除待处理项
await page.click('.agent-pending-dismiss');
await page.waitForSelector('.agent-pending-reopen');
assert.equal(await page.locator('.agent-pending-reopen').innerText(), '待处理 1 项');
assert.equal(await page.evaluate(() => window.__mockState.calls.some(c => c.cmd === 'approval_respond'
    && c.args.requestId === 'approval-3')), false, '收起通知不等于拒绝');
await page.click('.agent-pending-reopen');
await page.waitForSelector('.agent-pending-dock');

// 任务停止：后端广播 interaction:cancelled，前端同步关闭模态框与通知，不产生拒绝回传
await page.evaluate(() => window.__mockEmit('interaction:cancelled', { request_id: 'task-9' }));
await page.waitForSelector('#agent-interaction-overlay', { state: 'detached' });
await page.waitForFunction(() => !document.querySelector('.agent-pending-dock'));
assert.equal(await page.evaluate(() => window.__mockState.calls.some(c => c.cmd === 'approval_respond'
    && c.args.requestId === 'approval-3')), false, '任务停止取消等待不等于用户拒绝');

// 刷新恢复：新页面，mock 待处理列表包含 2 项；只显示通知，不自动弹窗
const page2 = await browser.newPage({ viewport: { width: 1280, height: 800 } });
page2.on('pageerror', e => pageErrors.push(String(e)));
await page2.goto(harnessUrl);
await page2.evaluate(() => {
    window.__mockState.pending = [
        { id: 'restore-approval', kind: 'approval', session_id: 's-r', request_id: 'r-r', call_id: 'c-r',
          tool_name: 'edit', high_risk: false, payload: {
              request_id: 'restore-approval', tool: 'edit', summary: '编辑文件 notes/a.md', detail: '',
              call_id: 'c-r', session_id: 's-r', task_request_id: 'r-r', high_risk: false, allow_session: true,
              preview: { kind: 'diff', lines: [{ kind: 'add', text: 'restored' }], truncated: false, additions: 1, deletions: 0 },
          } },
        { id: 'restore-plan', kind: 'plan_review', session_id: 's-r', request_id: 'r-r',
          payload: { plan_id: 'restore-plan', request_id: 'r-r', session_id: 's-r',
              plan: { goal: '恢复的计划', steps: ['一步'], acceptance: [] } } },
    ];
});
await page2.evaluate(async () => {
    await window.initAgentGlobalDialogs();
    await window.initAgentTaskObserver();
});
await page2.waitForSelector('.agent-pending-dock');
assert.equal(await page2.locator('.agent-pending-item').count(), 2, '应恢复两条待处理');
assert.equal(await page2.locator('#agent-interaction-overlay').count(), 0, '刷新恢复不应自动连续弹窗');
await page2.click('.agent-pending-item[data-pending-key="approval:restore-approval"]');
await page2.waitForSelector('#agent-interaction-overlay');
assert.equal(await page2.locator('.confirm-modal-title').innerText(), 'AI 请求修改文件');
// 收起通知后结算当前审批，队列中的计划应自动打开
await page2.uncheck('#agent-allow-session');
await page2.click('#agent-btn-cancel');
await page2.waitForSelector('#agent-interaction-overlay');
await page2.waitForFunction(() => document.querySelector('.confirm-modal-title')?.textContent.includes('任务计划'));
assert.equal(await page2.locator('.confirm-modal-title').innerText(), 'AI 任务计划，请确认是否执行');
await page2.click('#agent-plan-cancel');
await page2.waitForFunction(() => !document.querySelector('#agent-interaction-overlay'));
await page2.waitForFunction(() => document.querySelectorAll('.agent-pending-item').length === 0);

// ── 6. 任务等待子状态显示在任务条（非 Agent 页面） ──
const page3 = await browser.newPage({ viewport: { width: 1280, height: 800 } });
await page3.addInitScript(() => {
    // 加载后由测试改 chat-container 为隐藏，模拟用户在别的页面。
});
await page3.goto(harnessUrl);
const waitText = await page3.evaluate(async () => {
    document.getElementById('chat-container').style.display = 'none';
    window.__mockState.tasks = [{
        request_id: 'task-wait', mode: 'rag', status: 'running', waiting_on: 'approval',
        status_message: '正在处理', content: '',
    }];
    await window.initAgentGlobalDialogs();
    await window.initAgentTaskObserver();
    await new Promise(r => setTimeout(r, 250));
    return document.querySelector('.agent-global-task-status')?.textContent || '';
});
assert.ok(waitText.includes('等待确认'), `waiting_on 应显示等待状态，实际: ${waitText}`);

await browser.close();
if (pageErrors.length) {
    console.error('PAGE ERRORS:\n' + pageErrors.join('\n'));
    process.exit(1);
}
console.log('agent-interaction-ui: all checks passed');
