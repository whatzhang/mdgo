// Agent 控制台 v2 前端闭环回归：
// 用真实 main.css / agent.css / agent-console-v2.css 加载测试夹具，mock Tauri invoke / event，
// 验证目标、任务、Workflow 从 UI 操作到 IPC 参数与状态回收的完整流程。
// 运行：node tests/agent-console-ui.mjs
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import path from 'node:path';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const harnessUrl = pathToFileURL(path.join(__dirname, 'agent-console-harness.html')).href;
const executablePath = process.env.MDGO_BROWSER
    || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const DIR_A = 'G:/fixtures/project-a';
const DIR_B = 'G:/fixtures/project-b';

const browser = await chromium.launch({ executablePath, headless: true, args: ['--no-sandbox', '--disable-gpu'] });
const allErrors = [];

async function newPage(opts = {}) {
    const context = await browser.newContext({ viewport: opts.viewport || { width: 1440, height: 1000 } });
    if (!opts.keepStorage) {
        await context.addInitScript(() => { try { localStorage.clear(); } catch (_) { /* ignore */ } });
    }
    const page = await context.newPage();
    if (opts.prepare) await page.addInitScript(opts.prepare);
    page.on('pageerror', (e) => { allErrors.push('PAGEERROR: ' + String(e)); });
    page.on('console', (m) => { if (m.type() === 'error') allErrors.push('CONSOLE: ' + m.text()); });
    await page.goto(harnessUrl, { waitUntil: 'load' });
    await page.waitForFunction(() => (window.__mockState && (window.__mockState.listeners['workflow:done'] || []).length > 0));
    return { context, page };
}

async function openConsole(page) {
    await page.click('#agent-console-btn');
    await page.waitForFunction(() => {
        const m = document.getElementById('agent-console-modal');
        return !!m && m.style.display === 'flex';
    });
}
async function closeConsole(page) {
    await page.evaluate(() => window.closeAgentConsole());
    await page.waitForFunction(() => {
        const m = document.getElementById('agent-console-modal');
        return !m || m.style.display === 'none';
    });
}
async function waitGoalView(page) {
    await page.waitForFunction(() => {
        const el = document.querySelector('#acViewGoal');
        return !!el && !!el.querySelector('.ac-goal-card, .ac-goal-empty-card, .ac-error-box, .ac-task-empty');
    });
}
async function clickTab(page, view) {
    await page.click(`#acConsoleTabs button[data-view="${view}"]`);
    await page.waitForFunction((v) => {
        const map = { goal: 'acViewGoal', tasks: 'acViewTasks', workflow: 'acViewWorkflow' };
        const el = document.getElementById(map[v]);
        return !!el && !el.hidden;
    }, view);
}
async function waitText(page, selector, includes, timeout = 6000) {
    await page.waitForFunction(({ selector, includes }) => {
        const el = document.querySelector(selector);
        return !!el && (el.innerText || el.textContent || '').includes(includes);
    }, { selector, includes }, { timeout });
}
async function lastCall(page, cmd) {
    return await page.evaluate((c) => window.__mockLastCall(c), cmd);
}
async function notifications(page) {
    return await page.evaluate(() => window.__mockState.notifications.slice());
}
async function hasNotification(page, text) {
    return (await notifications(page)).some((n) => n.text.includes(text));
}
function taskCard(page, pi, ti) {
    return page.locator('.ac-wf-task').filter({ has: page.locator(`#acWfTask-${pi}-${ti}`) });
}
let checks = 0;
function ok(label) {
    checks += 1;
    console.log(`  [${String(checks).padStart(2, '0')}] ${label}`);
}

// ─────────────────────────────────────────────────────────────
// 1. 结构、目标读取、目标操作、目标条 D3、编辑/替换
// ─────────────────────────────────────────────────────────────
{
    console.log('1. 目标与背景目标条');
    const { context, page } = await newPage();
    await page.waitForFunction(() => document.getElementById('agent-goal-bar').style.display === 'flex');
    await openConsole(page);
    await waitGoalView(page);

    assert.match(await page.locator('#acViewGoal .ac-goal-objective').innerText(), /Q4 路线图调研/);
    assert.match(await page.locator('#acConsoleContext').innerText(), /Q4 产品路线图调研/);
    assert.match(await page.locator('#acConsoleContext').innerText(), /Agent 模式/);
    assert.equal(await page.locator('#acConsoleTabs button[data-view="goal"] .ac-tab-badge').innerText(), '进行中');
    assert.equal(await page.locator('#acConsoleTabs button[data-view="tasks"] .ac-tab-badge').innerText(), '1 运行中');
    assert.equal(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), '草稿');
    assert.ok(await page.locator('#acViewGoal .ac-plan-step').count() === 3);
    assert.match(await page.locator('#acViewGoal').innerText(), /已批准的执行计划/);
    assert.match(await page.locator('#acViewGoal').innerText(), /会话待办/);
    assert.match(await page.locator('#acViewGoal').innerText(), /整理客户访谈/);
    assert.equal(await page.locator('.ac-review-dock, .ac-review-tab, .ac-notes, .ac-rail-item').count(), 0);
    assert.equal(await page.locator('#agent-console-body').count(), 1);
    ok('模态壳、上下文、三 Tab 徽标、目标/计划/会话待办均来自真实状态');
    await page.screenshot({ path: process.env.TEMP + '/mdgo_console_goal.png' });

    // 暂停 / 继续 / 完成
    await page.click('#acViewGoal [data-action="pause-goal"]');
    await waitText(page, '#acViewGoal .ac-goal-card', '已暂停');
    assert.equal((await page.evaluate(() => window.__mockState.goals.s1.status)), 'paused');
    assert.match(await page.locator('#acConsoleTabs button[data-view="goal"] .ac-tab-badge').innerText(), /已暂停/);
    await page.click('#acViewGoal [data-action="resume-goal"]');
    await waitText(page, '#acViewGoal .ac-goal-card', '进行中');
    await page.click('#acViewGoal [data-action="complete-goal"]');
    await waitText(page, '#acViewGoal .ac-goal-card', '已完成');
    assert.equal(await page.locator('#acViewGoal [data-action="edit-goal"]').count(), 0, '完成后控制台目标页不再显示编辑');
    assert.equal(await page.locator('#acViewGoal [data-action="complete-goal"]').count(), 0, '完成后控制台目标页不再显示完成');
    assert.equal(await page.locator('#acConsoleTabs button[data-view="goal"] .ac-tab-badge').innerText(), '已完成');
    ok('目标暂停/继续/完成走真实命令，完成态控制台隐藏编辑与完成入口');
    await closeConsole(page);
    await waitText(page, '#agent-goal-bar', '已完成');
    assert.equal(await page.locator('#agent-goal-bar .agent-goal-actions button').filter({ hasText: /^编辑$/ }).isVisible(), true);
    assert.equal(await page.locator('#agent-goal-bar .agent-goal-actions button').filter({ hasText: /^完成$/ }).isVisible(), true);
    assert.equal(await page.locator('#agent-goal-toggle').isVisible(), false);
    ok('D3：目标完成后背景目标条仍保留编辑/完成按钮，仅暂停切换按钮隐藏');

    // 关闭按钮与遮罩点击都应关闭模态
    await openConsole(page);
    await waitGoalView(page);
    await page.click('.agent-console-close');
    await page.waitForFunction(() => {
        const m = document.getElementById('agent-console-modal');
        return !!m && m.style.display === 'none';
    });
    await openConsole(page);
    await waitGoalView(page);
    await page.locator('#agent-console-modal').click({ position: { x: 6, y: 6 } });
    await page.waitForFunction(() => {
        const m = document.getElementById('agent-console-modal');
        return !!m && m.style.display === 'none';
    });
    ok('关闭按钮与遮罩点击都能关闭控制台');

    // 打开时焦点进入控制台；Tab/Shift+Tab 在控制台内循环；关闭后焦点归还入口按钮。
    await page.focus('#agent-console-btn');
    await openConsole(page);
    await waitGoalView(page);
    assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--ac-blue').trim()), '', '--ac-* 变量不应泄漏到 :root');
    assert.equal(await page.evaluate(() => getComputedStyle(document.querySelector('.ac-console-v2')).getPropertyValue('--ac-blue').trim()), '#165bfa');
    assert.equal(await page.evaluate(() => {
        const dialog = document.querySelector('.ac-console-v2');
        return !!dialog && dialog.contains(document.activeElement);
    }), true, '打开控制台后焦点应进入对话框');
    assert.equal(await page.evaluate(() => {
        const dialog = document.querySelector('.ac-console-v2');
        return getComputedStyle(dialog).outlineStyle;
    }), 'none', '控制台容器焦点不得显示浏览器默认黑色边框');
    await page.evaluate(() => {
        const dialog = document.querySelector('.ac-console-v2');
        const selector = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
        const items = Array.from(dialog.querySelectorAll(selector))
            .filter((el) => el.getClientRects().length > 0 && !el.hidden);
        window.__trapFirst = items[0];
        window.__trapLast = items[items.length - 1];
        window.__trapLast.focus();
    });
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement === window.__trapFirst), true, 'Tab 应从最后一个可聚焦元素回到第一个');
    await page.keyboard.press('Shift+Tab');
    assert.equal(await page.evaluate(() => document.activeElement === window.__trapLast), true, 'Shift+Tab 应从第一个可聚焦元素回到最后一个');
    await page.click('.agent-console-close');
    await page.waitForFunction(() => {
        const m = document.getElementById('agent-console-modal');
        return !!m && m.style.display === 'none';
    });
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'agent-console-btn');
    ok('打开/关闭控制台焦点进出对话框，基础 Tab 焦点陷阱生效');
    await context.close();
}

// 目标编辑 + 目标替换 + 外部变化二次确认
{
    console.log('2. 目标编辑与替换确认');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);

    // 编辑弹窗
    await page.click('#acViewGoal [data-action="edit-goal"]');
    await page.waitForSelector('#acGoalEditObjective');
    assert.equal(await page.inputValue('#acGoalEditRounds'), '10');
    assert.equal(await page.getAttribute('#acGoalEditRounds', 'min'), '3');
    await page.fill('#acGoalEditObjective', '更新后的目标：完成 Q4 路线图并输出行动项。');
    await page.fill('#acGoalEditRounds', '2');
    await page.click('[data-action="goal-modal-save"]');
    await waitText(page, '#agent-console-submodal-root', '最大轮次不能小于已使用的 3 轮');
    assert.equal(await page.evaluate(() => window.__mockState.goals.s1.max_rounds), 10, '非法轮次不应提交');
    await page.fill('#acGoalEditRounds', '12');
    const callsBeforeEditSave = await page.evaluate(() => window.__mockState.calls.length);
    await page.evaluate(() => { window.__mockState.fail.goal_update = '模拟保存失败'; });
    await page.click('[data-action="goal-modal-save"]');
    await waitText(page, '#agent-console-submodal-root', '保存失败：模拟保存失败');
    assert.equal(await page.inputValue('#acGoalEditObjective'), '更新后的目标：完成 Q4 路线图并输出行动项。');
    assert.equal(await page.inputValue('#acGoalEditRounds'), '12');
    assert.match(await page.locator('#agent-console-submodal-root [data-action="goal-modal-save"]').innerText(), /保存目标/);
    assert.equal(await page.evaluate(() => window.__mockState.goals.s1.objective), '在 10 轮内完成 Q4 路线图调研，并输出一页决策稿。');
    await page.evaluate(() => { delete window.__mockState.fail.goal_update; });
    await page.click('[data-action="goal-modal-save"]');
    await page.waitForSelector('#agent-console-submodal-root .ac-submodal', { state: 'detached' });
    await waitText(page, '#acViewGoal .ac-goal-objective', '更新后的目标');
    assert.equal(await page.evaluate(() => window.__mockState.goals.s1.max_rounds), 12);
    const editCall = await lastCall(page, 'goal_update');
    assert.equal(editCall.args.sessionId, 's1');
    assert.equal(editCall.args.maxRounds, 12);
    assert.equal(editCall.args.dirPath, DIR_A);
    assert.ok(callsBeforeEditSave > 0);
    assert.match(await page.locator('#acViewGoal').innerText(), /整理客户访谈/, '编辑目标不应清空会话待办');
    assert.match(await page.locator('#acViewGoal').innerText(), /梳理现状与竞品差距/, '编辑目标不应清空计划');
    ok('目标编辑弹窗校验最小轮次；后端失败时保留草稿并提示，重试成功后保留计划/待办');

    // 同一目标在编辑期间被其它入口修改：保存前重新读取比较快照，不得静默覆盖。
    await page.click('#acViewGoal [data-action="edit-goal"]');
    await page.waitForSelector('#acGoalEditObjective');
    await page.fill('#acGoalEditObjective', '本地编辑草稿：保留我的版本。');
    await page.fill('#acGoalEditRounds', '15');
    await page.evaluate(() => {
        window.__mockState.goals.s1.objective = '其它入口同时写入的目标';
        window.__mockState.goals.s1.max_rounds = 18;
        window.__mockState.calls.length = 0;
    });
    await page.click('[data-action="goal-modal-save"]');
    await waitText(page, '#agent-console-submodal-root', '已被其它入口修改');
    assert.match(await page.locator('#agent-console-submodal-root').innerText(), /其它入口同时写入的目标/);
    assert.match(await page.locator('#agent-console-submodal-root').innerText(), /18 轮/);
    assert.equal(await page.inputValue('#acGoalEditObjective'), '本地编辑草稿：保留我的版本。', '冲突后应保留用户草稿');
    assert.equal(await page.inputValue('#acGoalEditRounds'), '15');
    assert.equal((await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'goal_update').length)), 0, '冲突时不得提交 goal_update');
    assert.equal((await page.evaluate(() => window.__mockState.goals.s1.objective)), '其它入口同时写入的目标');
    assert.equal((await page.evaluate(() => window.__mockState.goals.s1.max_rounds)), 18);
    assert.ok(await hasNotification(page, '其它入口修改'));
    // 用户确认最新内容后再次保存才允许覆盖。
    await page.click('[data-action="goal-modal-save"]');
    await page.waitForSelector('#agent-console-submodal-root .ac-submodal', { state: 'detached' });
    assert.equal((await page.evaluate(() => window.__mockState.goals.s1.objective)), '本地编辑草稿：保留我的版本。');
    assert.equal((await page.evaluate(() => window.__mockState.goals.s1.max_rounds)), 15);
    ok('目标编辑保存前重读快照；外部修改时提示冲突、保留草稿且不提交，确认后才覆盖');

    // 新建目标 → 确认页 → 返回修改 → 外部变化保护 → 确认替换
    await page.click('#acViewGoal [data-action="open-goal-create"]');
    await page.waitForSelector('#acGoalCreateObjective');
    assert.match(await page.locator('#agent-console-submodal-root .ac-submodal-body').innerText(), /替换当前目标/);
    assert.match(await page.locator('#agent-console-submodal-root .ac-submodal-body').innerText(), /不会自动清空/);
    await page.fill('#acGoalCreateObjective', '新目标：在 8 轮内完成路线图最终评审。');
    await page.fill('#acGoalCreateRounds', '8');
    await page.click('[data-action="goal-create-next"]');
    await page.waitForSelector('[data-action="goal-create-confirm"]');
    assert.match(await page.locator('#agent-console-submodal-root').innerText(), /确认替换目标/);
    assert.match(await page.locator('#agent-console-submodal-root').innerText(), /当前目标/);
    await page.click('[data-action="goal-create-back"]');
    await page.waitForSelector('#acGoalCreateObjective');
    assert.equal(await page.inputValue('#acGoalCreateObjective'), '新目标：在 8 轮内完成路线图最终评审。');
    assert.equal(await page.inputValue('#acGoalCreateRounds'), '8');
    await page.click('[data-action="goal-create-next"]');
    await page.waitForSelector('[data-action="goal-create-confirm"]');
    ok('新建目标采用两步确认，返回修改保留表单值，提示计划/待办保留');

    // 外部替换：确认前目标变化，必须先重新确认
    await page.evaluate(() => {
        window.__mockState.goals.s1 = {
            id: 'goal_external', objective: '外部入口写入的新目标。', max_rounds: 7, rounds_used: 2,
            status: 'active', updated_at: 1767225999,
        };
        window.__mockState.calls.length = 0;
    });
    await page.click('[data-action="goal-create-confirm"]');
    await waitText(page, '#agent-console-submodal-root', '当前目标已发生变化');
    assert.match(await page.locator('#agent-console-submodal-root').innerText(), /外部入口写入的新目标/);
    assert.equal((await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'goal_create').length)), 0, '外部变化时不应直接替换');
    ok('替换确认前重新读取目标；外部变化会更新确认信息且不提交 goal_create');

    // 再次确认：注意流内部 currentGoalId 已同步为外部目标
    await page.click('[data-action="goal-create-confirm"]');
    await page.waitForSelector('#agent-console-submodal-root .ac-submodal', { state: 'detached' });
    await waitText(page, '#acViewGoal .ac-goal-objective', '新目标：在 8 轮内完成路线图最终评审');
    const createCall = await lastCall(page, 'goal_create');
    assert.equal(createCall.args.sessionId, 's1');
    assert.equal(createCall.args.maxRounds, 8);
    assert.equal(createCall.args.objective, '新目标：在 8 轮内完成路线图最终评审。');
    assert.equal(createCall.args.dirPath, DIR_A);
    const newGoal = await page.evaluate(() => window.__mockState.goals.s1);
    assert.equal(newGoal.rounds_used, 0);
    assert.equal(newGoal.max_rounds, 8);
    assert.equal(newGoal.status, 'active');
    assert.match(await page.locator('#acViewGoal').innerText(), /梳理现状与竞品差距/);
    assert.match(await page.locator('#acViewGoal').innerText(), /整理客户访谈/);
    assert.match(await page.locator('#acViewGoal .ac-progress-head').innerText(), /0\s*\/\s*8/);
    ok('确认后 goal_create 替换目标且轮次归零，计划/待办保持不变');
    await context.close();
}

// 空目标创建、无会话/非 Agent 空态
{
    console.log('3. 空目标与空态');
    const { context, page } = await newPage();
    await page.evaluate(() => { delete window.__mockState.goals.s1; });
    await openConsole(page);
    await waitGoalView(page);

    // G-03：空目标创建表单输入期间轮询不得重建表单，焦点/光标/草稿与后续键入都要保持；
    // 同时表单外的会话待办仍应随轮询刷新。
    await page.click('#acGoalObjectiveInput');
    await page.keyboard.type('正在输入一个很长的目标', { delay: 5 });
    await page.waitForTimeout(2400);
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acGoalObjectiveInput', '轮询后焦点仍在目标输入框');
    assert.equal(await page.inputValue('#acGoalObjectiveInput'), '正在输入一个很长的目标');
    await page.evaluate(() => { window.__mockState.todos.s1 = JSON.stringify([[true, '轮询期间刷新的待办']]); });
    await page.waitForTimeout(2400);
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acGoalObjectiveInput', '非表单区域刷新不得重建输入框');
    assert.match(await page.locator('#acViewGoal').innerText(), /轮询期间刷新的待办/, '目标页非表单区域仍应刷新');
    await page.keyboard.type('继续输入', { delay: 5 });
    assert.equal(await page.inputValue('#acGoalObjectiveInput'), '正在输入一个很长的目标继续输入', '后续键入应追加到原输入框');
    ok('空目标表单输入期间轮询保留焦点/草稿/后续键入，并刷新表单外的待办区域');

    assert.match(await page.locator('#acViewGoal').innerText(), /为当前会话设定一个目标/);
    await page.fill('#acGoalObjectiveInput', '空态下新建的目标');
    await page.fill('#acGoalRoundsInput', '0');
    await page.evaluate(() => { window.__mockState.calls.length = 0; });
    await page.click('#acViewGoal [data-action="create-goal"]');
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('1–100')));
    assert.equal((await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'goal_create').length)), 0);
    await page.fill('#acGoalRoundsInput', '4');
    await page.click('#acViewGoal [data-action="create-goal"]');
    await waitText(page, '#acViewGoal .ac-goal-card', '空态下新建的目标');
    assert.equal(await page.evaluate(() => window.__mockState.goals.s1.rounds_used), 0);
    assert.equal(await page.evaluate(() => window.__mockState.goals.s1.max_rounds), 4);
    const createdCall = await lastCall(page, 'goal_create');
    assert.equal(createdCall.args.maxRounds, 4);
    assert.equal(createdCall.args.dirPath, DIR_A);
    assert.match(await page.locator('#acViewGoal').innerText(), /梳理现状与竞品差距/, '空态创建目标后原计划仍显示');
    ok('空目标创建校验轮次并走 goal_create；已有计划/待办不因新建而清空');

    // 非 Agent 模式 + 无会话
    await closeConsole(page);
    await page.evaluate(() => window.__setChatMode('normal'));
    await openConsole(page);
    await waitGoalView(page);
    assert.match(await page.locator('#acViewGoal').innerText(), /目标仅 Agent 模式可用/);
    assert.equal(await page.locator('#acConsoleTabs button[data-view="goal"] .ac-tab-badge').innerText(), '不可用');
    assert.match(await page.locator('#acConsoleContext').innerText(), /Chat 模式/);
    ok('非 Agent 模式目标页给出明确空态，上下文徽标显示 Chat 模式');
    await closeConsole(page);
    await page.evaluate(() => { window.__setChatMode('rag'); window.__setSession('', ''); });
    await openConsole(page);
    await waitGoalView(page);
    assert.match(await page.locator('#acViewGoal').innerText(), /需要先打开一个会话/);
    await clickTab(page, 'tasks');
    await waitText(page, '#acViewTasks', '需要当前会话与项目目录');
    await clickTab(page, 'workflow');
    await waitText(page, '#acViewWorkflow', '需要当前会话与项目目录');
    await context.close();
}

// 背景目标条：编辑必须走页面内 input，不进入控制台
{
    console.log('4. D3 背景目标条编辑');
    const { context, page } = await newPage();
    await page.waitForFunction(() => document.getElementById('agent-goal-bar').style.display === 'flex');
    const bar = page.locator('#agent-goal-bar');
    await bar.locator('.agent-goal-actions button').filter({ hasText: /^编辑$/ }).click();
    await page.waitForSelector('.test-input-modal');
    assert.equal(await page.locator('#test-input-title').innerText(), '目标描述');
    assert.equal(await page.locator('#test-input-value').inputValue(), '在 10 轮内完成 Q4 路线图调研，并输出一页决策稿。');
    await page.fill('#test-input-value', '目标条编辑后的目标');
    await page.click('#test-input-confirm');
    await page.waitForFunction(() => window.__mockState.inputModals.length === 2);
    await page.waitForFunction(() => document.querySelector('#test-input-title')?.textContent.includes('最大轮次'));
    assert.equal(await page.locator('#test-input-value').inputValue(), '10');
    await page.fill('#test-input-value', '12');
    await page.click('#test-input-confirm');
    await waitText(page, '#agent-goal-bar', '目标条编辑后的目标');
    const barGoal = await page.evaluate(() => window.__mockState.goals.s1);
    assert.equal(barGoal.objective, '目标条编辑后的目标');
    assert.equal(barGoal.max_rounds, 12);
    assert.equal(await page.locator('#agent-console-modal').count(), 0, '目标条编辑不应打开控制台');
    assert.equal(await page.evaluate(() => window.__mockState.inputModals.length), 2);
    assert.equal(await page.locator('#test-input-modal').count(), 0);
    ok('目标条编辑走 showInputModal（两次页面内输入），不创建/打开控制台');

    // 完成后按钮仍显示（D3）
    await bar.locator('.agent-goal-actions button').filter({ hasText: /^完成$/ }).click();
    await waitText(page, '#agent-goal-bar', '已完成');
    assert.equal(await bar.locator('.agent-goal-actions button').filter({ hasText: /^编辑$/ }).isVisible(), true);
    assert.equal(await bar.locator('.agent-goal-actions button').filter({ hasText: /^完成$/ }).isVisible(), true);
    assert.equal(await page.locator('#agent-goal-toggle').isVisible(), false);
    ok('背景目标条完成后编辑/完成按钮仍保留');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 5. 任务视图：筛选、搜索、范围参数、中断、轮询不抢焦点
// ─────────────────────────────────────────────────────────────
{
    console.log('5. 任务视图与中断');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'tasks');
    await page.waitForSelector('#acTaskList .ac-task-row');
    assert.equal(await page.locator('#acTaskList .ac-task-row').count(), 3);
    assert.match(await page.locator('#acTaskDetail .ac-task-detail-title').innerText(), /调研历史版本差异/);
    assert.match(await page.locator('#acConsoleTabs button[data-view="tasks"] .ac-tab-badge').innerText(), /1 运行中/);
    const listCall = await lastCall(page, 'subagent_list');
    assert.equal(listCall.args.dirPath, DIR_A);
    assert.equal(listCall.args.sessionId, 's1');
    assert.deepEqual(Object.keys(listCall.args).sort(), ['dirPath', 'sessionId']);
    ok('任务列表按当前项目/会话请求，默认选中最新任务并展示详情');

    // 筛选需处理
    await page.click('#acViewTasks [data-action="task-filter"][data-filter="attention"]');
    await page.waitForFunction(() => document.querySelectorAll('#acTaskList .ac-task-row').length === 1);
    assert.match(await page.locator('#acTaskList .ac-task-row').innerText(), /核对关键数据来源/);
    assert.match(await page.locator('#acTaskDetail').innerText(), /继续执行/);
    ok('需处理筛选只展示失败/已中断任务，失败任务仍可续跑');

    // 搜索并等待轮询：输入框不重建、不丢焦点
    await page.click('#acViewTasks [data-action="task-filter"][data-filter="all"]');
    const search = page.locator('#acTaskSearch');
    await search.click();
    await search.fill('历史');
    await page.waitForTimeout(2300);
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acTaskSearch');
    assert.equal(await search.inputValue(), '历史');
    assert.equal(await page.locator('#acTaskList .ac-task-row').count(), 1);
    assert.match(await page.locator('#acTaskList .ac-task-row').innerText(), /调研历史版本差异/);
    await search.fill('');
    ok('轮询不重建搜索框，输入期间保持焦点与关键词');

    // 中断运行中任务
    await page.click('#acViewTasks [data-action="task-filter"][data-filter="all"]');
    await page.click('#acTaskList .ac-task-row[data-id="sub_run_1"]');
    await page.waitForSelector('#acTaskDetail [data-action="interrupt-task"]');
    await page.click('#acTaskDetail [data-action="interrupt-task"]');
    await page.waitForFunction(() => {
        const t = window.__mockState.tasks.find((x) => x.id === 'sub_run_1');
        return t && t.status === 'interrupted';
    });
    await waitText(page, '#acTaskDetail', '已中断');
    const intCall = await lastCall(page, 'subagent_interrupt');
    assert.equal(intCall.args.dirPath, DIR_A);
    assert.equal(intCall.args.sessionId, 's1');
    assert.equal(intCall.args.subagentId, 'sub_run_1');
    assert.deepEqual(Object.keys(intCall.args).sort(), ['dirPath', 'sessionId', 'subagentId']);
    assert.equal(await page.locator('#acTaskDetail .ac-task-detail-foot button[disabled]').filter({ hasText: /继续执行/ }).count(), 1);
    assert.match(await page.locator('#acTaskDetail').innerText(), /已中断的任务不可续跑/);
    assert.match(await page.locator('#acConsoleTabs button[data-view="tasks"] .ac-tab-badge').innerText(), /^3$/);
    ok('中断任务传作用域三元组并持久化为已中断，已中断任务不可续跑');
    await page.screenshot({ path: process.env.TEMP + '/mdgo_console_tasks.png' });
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 6. 任务续跑：提交中 → 轮询发现新 running 记录 → 完成；失败回退
// ─────────────────────────────────────────────────────────────
{
    console.log('6. 任务续跑异步闭环');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'tasks');
    await page.waitForSelector('#acTaskList .ac-task-row');
    await page.click('#acTaskList .ac-task-row[data-id="sub_done_1"]');
    await page.click('#acTaskDetail [data-action="followup-open"]');
    await page.waitForSelector('#acFollowupInput');
    const textarea = page.locator('#acFollowupInput');
    await textarea.fill('补充 2025 年客户案例');
    await page.waitForTimeout(2300);
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acFollowupInput');
    assert.equal(await textarea.inputValue(), '补充 2025 年客户案例');
    ok('续跑输入框在轮询期间保持焦点和草稿');

    await page.click('#acTaskDetail [data-action="followup-submit"]');
    await page.waitForSelector('#acTaskDetail .ac-followup-pending');
    assert.match(await page.locator('#acTaskDetail .ac-followup-pending').innerText(), /等待新的任务记录出现在列表中/);
    assert.equal(await page.locator('#acTaskList .ac-task-row').count(), 3, '后端创建记录被轮询发现前不得本地插入假任务');
    assert.equal(await page.locator('#acTaskList .ac-task-row').filter({ hasText: /续跑 ·/ }).count(), 0);
    ok('提交后续跑进入等待态，列表无假任务');

    await page.waitForFunction(() => document.querySelectorAll('#acTaskList .ac-task-row').length === 4);
    const childRow = page.locator('#acTaskList .ac-task-row[data-id="sub_follow_1"]');
    assert.equal(await childRow.count(), 1);
    assert.match(await childRow.innerText(), /续跑 · 补充 2025 年客户案例/);
    assert.match(await childRow.innerText(), /运行中/);
    assert.match(await page.locator('#acTaskDetail .ac-task-detail-title').innerText(), /续跑 · 补充 2025 年客户案例/);
    assert.equal(await textarea.count(), 0, '发现新任务后应离开源任务的续跑输入');
    assert.equal(await page.inputValue('#acTaskSearch'), '');
    assert.equal(await page.locator('#acViewTasks [data-action="task-filter"][data-filter="all"]').getAttribute('class'), 'active');
    assert.ok(await hasNotification(page, '续跑任务已创建'));
    const followCall = await lastCall(page, 'subagent_followup');
    assert.deepEqual(Object.keys(followCall.args).sort(), ['dirPath', 'maxTurns', 'message', 'sessionId', 'subagentId']);
    assert.equal(followCall.args.dirPath, DIR_A);
    assert.equal(followCall.args.sessionId, 's1');
    assert.equal(followCall.args.subagentId, 'sub_done_1');
    assert.equal(followCall.args.message, '补充 2025 年客户案例');
    assert.equal(followCall.args.maxTurns, 12);
    assert.equal(await page.evaluate(() => window.__mockState.tasks.filter((t) => t.parent_id === 'sub_done_1').length), 1);
    ok('轮询发现 parent_id 对应的新任务后自动选中，显示运行中并切回全部/清空搜索');

    await page.evaluate(() => window.__mockFinishFollowup({ failed: false, summary: '续跑完成：已补充 2 条引用。' }));
    await waitText(page, '#acTaskDetail', '续跑完成：已补充 2 条引用。');
    await waitText(page, '#acTaskDetail .ac-task-pill, #acTaskDetail .ac-pill', '已完成');
    assert.equal(await page.evaluate(() => window.__mockState.followup), null);
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('续跑任务已完成')));
    assert.ok(await hasNotification(page, '续跑任务已完成'));
    assert.match(await page.locator('#acTaskDetail').innerText(), /3 轮/);
    ok('真实 invoke 返回后更新为已完成并通知，原任务记录保留');

    // 续跑调用被拒绝：回到可编辑状态，不留下等待态/幽灵任务
    await page.click('#acTaskList .ac-task-row[data-id="sub_fail_1"]');
    await page.click('#acTaskDetail [data-action="followup-open"]');
    await page.waitForSelector('#acFollowupInput');
    await page.fill('#acFollowupInput', '再次尝试');
    await page.evaluate(() => { window.__mockState.fail.subagent_followup = '模拟后端拒绝'; });
    const beforeFailCount = await page.evaluate(() => window.__mockState.tasks.length);
    await page.click('#acTaskDetail [data-action="followup-submit"]');
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('续跑失败：模拟后端拒绝')));
    await page.waitForFunction(() => !document.querySelector('#acTaskDetail .ac-followup-pending'));
    assert.equal(await page.evaluate(() => window.__mockState.tasks.length), beforeFailCount);
    assert.equal(await page.inputValue('#acFollowupInput'), '再次尝试');
    assert.equal(await page.locator('#acTaskDetail [data-action="followup-cancel"]').isDisabled(), false);
    await page.evaluate(() => { delete window.__mockState.fail.subagent_followup; });
    ok('续跑 invoke 失败时解除等待态、保留草稿、不产生幽灵任务');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 7. 作用域切换与旧请求丢弃
// ─────────────────────────────────────────────────────────────
{
    console.log('7. 作用域与旧请求');
    const { context, page } = await newPage();
    await page.evaluate(() => { window.__mockState.delayOnce.subagent_list = 1200; });
    await openConsole(page);
    await page.waitForFunction(() => window.__mockState.calls.some((c) => c.cmd === 'subagent_list' && c.args.sessionId === 's1'));
    await page.evaluate(() => {
        window.__setSession('s2', 'G:/fixtures/project-b');
        window.closeAgentConsole();
        window.openAgentConsole();
    });
    await waitText(page, '#acViewGoal .ac-goal-objective', '另一个会话的目标');
    await clickTab(page, 'tasks');
    await page.waitForSelector('#acTaskList .ac-task-row');
    assert.equal(await page.locator('#acTaskList .ac-task-row').count(), 1);
    assert.match(await page.locator('#acTaskList .ac-task-row').innerText(), /另一个会话的任务/);
    assert.match(await page.locator('#acConsoleContext').innerText(), /另一个 Agent 会话/);
    // 等旧 s1 请求返回，确认不会覆盖 s2
    await page.waitForTimeout(1500);
    assert.equal(await page.locator('#acTaskList .ac-task-row').count(), 1);
    assert.match(await page.locator('#acTaskList .ac-task-row').innerText(), /另一个会话的任务/);
    await clickTab(page, 'goal');
    assert.match(await page.locator('#acViewGoal .ac-goal-objective').innerText(), /另一个会话的目标/);
    const s2ListCall = await page.evaluate(() => {
        const list = window.__mockState.calls.filter((c) => c.cmd === 'subagent_list');
        return list.find((c) => c.args.sessionId === 's2') || null;
    });
    assert.ok(s2ListCall, '切换作用域后应以新作用域重新请求');
    assert.equal(s2ListCall.args.dirPath, DIR_B);
    ok('关闭/重开切换项目+会话后只显示新作用域数据，延迟返回的旧请求不污染界面');

    // 保持在模态打开期间切换 session，由轮询自动发现作用域变化
    await page.evaluate(() => window.__setSession('s1', 'G:/fixtures/project-a'));
    await page.waitForFunction(() => {
        const el = document.querySelector('#acViewGoal .ac-goal-objective');
        return !!el && el.textContent.includes('Q4 路线图调研');
    }, null, { timeout: 5000 });
    assert.match(await page.locator('#acConsoleContext').innerText(), /Q4 产品路线图调研/);
    ok('模态打开期间会话/项目切换会被轮询发现并重新加载');

    await closeConsole(page);
    const listCallsBeforeClose = await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'subagent_list').length);
    await page.waitForTimeout(2400);
    const listCallsAfterClose = await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'subagent_list').length);
    assert.equal(listCallsAfterClose, listCallsBeforeClose, '关闭模态后任务轮询必须停止');
    ok('关闭控制台后不再产生任务列表轮询请求');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 8. Workflow：校验、草稿、运行、取消、终态回退、失败
// ─────────────────────────────────────────────────────────────
{
    console.log('8. Workflow 完整生命周期');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acViewWorkflow .ac-phase');
    assert.equal(await page.locator('#acViewWorkflow .ac-phase').count(), 3);
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task').count(), 5);
    assert.match(await page.locator('#acWfSaved').innerText(), /草稿已自动保存/);
    assert.equal(await page.inputValue('#acWfName'), '资料调研');
    assert.equal(await page.locator('#acWfCancelBtn').isDisabled(), true);
    assert.equal(await page.locator('#acWfRunBtn').isEnabled(), true);
    ok('Workflow 默认加载研究模板，展示 3 阶段/5 任务与草稿保存状态');

    // 空任务校验：拒绝且不发 invoke
    await page.click('#acViewWorkflow [data-action="add-task"][data-phase="0"]');
    await page.waitForSelector('#acWfTask-0-2');
    await page.evaluate(() => { window.__mockState.calls.length = 0; });
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('请填写空白任务')));
    assert.equal((await page.evaluate(() => window.__mockState.calls.filter((c) => c.cmd === 'workflow_run_console').length)), 0);
    assert.equal(await page.locator('#acWfTask-0-2').evaluate((el) => el.classList.contains('invalid')), true);
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acWfTask-0-2');
    await page.fill('#acWfTask-0-2', '新增验证任务');
    assert.equal(await page.locator('#acWfTask-0-2').evaluate((el) => el.classList.contains('invalid')), false);
    await page.click('#acViewWorkflow [data-action="remove-task"][data-phase="0"][data-task="2"]');
    await page.waitForFunction(() => !document.getElementById('acWfTask-0-2'));
    ok('空白任务被严格校验并聚焦标记，未静默过滤，未调用后端');

    // 模板切换 + 草稿真实写入 localStorage
    await page.selectOption('#acWfTemplate', 'review');
    await page.waitForFunction(() => document.getElementById('acWfName')?.value === '代码审查');
    assert.equal(await page.locator('#acViewWorkflow .ac-phase').count(), 2);
    await page.fill('#acWfName', '发布前代码审查');
    assert.equal(await page.inputValue('#acWfTemplate'), '');
    let draft = await page.evaluate(() => JSON.parse(localStorage.getItem('mdgo_workflow_draft_v1')));
    assert.equal(draft.name, '发布前代码审查');
    assert.equal(draft.phases.length, 2);
    assert.equal(draft.phases[0].name, '并行检查');
    ok('模板切换与名称编辑草稿真实写入既有 localStorage key，并在编辑后清除模板选择');

    // 回到 research 模板，开始运行
    await page.selectOption('#acWfTemplate', 'research');
    await page.waitForFunction(() => document.getElementById('acWfName')?.value === '资料调研');
    await page.evaluate(() => { window.__mockState.calls.length = 0; });
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    let run = await page.evaluate(() => ({
        runId: window.__mockState.workflowRun.runId,
        sessionId: window.__mockState.workflowRun.sessionId,
        dirPath: window.__mockState.workflowRun.dirPath,
        spec: window.__mockState.workflowRun.spec,
    }));
    assert.equal(run.sessionId, 's1');
    assert.equal(run.dirPath, DIR_A);
    assert.equal(run.spec.name, '资料调研');
    assert.equal(run.spec.phases.length, 3);
    assert.deepEqual(run.spec.phases[0].tasks, ['收集主题背景与关键事实', '收集反方观点与风险']);
    assert.ok(typeof run.runId === 'string' && run.runId.length > 5);
    assert.equal(await page.inputValue('#acWfName'), '资料调研');
    assert.equal(await page.locator('#acWfRunBtn').isDisabled(), true);
    assert.equal(await page.locator('#acWfCancelBtn').isEnabled(), true);
    assert.equal(await page.locator('#acWfName').isDisabled(), true);
    assert.equal(await page.locator('#acWfTask-0-0').isDisabled(), true);
    assert.equal(await page.locator('#acWfAddPhase, #acViewWorkflow [data-action="add-phase"]').first().isDisabled(), true);
    assert.equal(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), '运行中');
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /运行中 · 已完成 0\/5/);
    ok('运行前草稿校验通过，workflow_run_console 参数正确；运行中锁定编辑与单活跃运行');

    // 真实进度事件驱动状态
    await page.evaluate(() => {
        window.__mockWorkflowEmit({ status: 'phase_started', phase_index: 0, phase_name: '并行收集' });
        window.__mockWorkflowEmit({ status: 'task_running', phase_index: 0, task_index: 0, phase_name: '并行收集', task: '收集主题背景与关键事实' });
        window.__mockWorkflowEmit({ status: 'task_running', phase_index: 0, task_index: 1, phase_name: '并行收集', task: '收集反方观点与风险' });
    });
    await page.waitForFunction(() => document.querySelectorAll('#acViewWorkflow .ac-wf-task-status.running').length === 2);
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /运行中 · 已完成 0\/5/);
    await page.evaluate(() => {
        window.__mockWorkflowEmit({
            status: 'task_completed', phase_index: 0, task_index: 0, phase_name: '并行收集',
            summary: '调研摘要：已完成背景与关键事实收集。',
        });
    });
    await waitText(page, '#acWfMetaBlock', '运行中 · 已完成 1/5');
    assert.match(await taskCard(page, 0, 0).locator('.ac-wf-task-status').innerText(), /完成/);
    assert.match(await taskCard(page, 0, 0).locator('.ac-wf-task-result').innerText(), /调研摘要/);
    ok('workflow:progress 按任务/阶段下标回填状态与结果，进度由状态派生');

    // 取消中：等待终态，不提前结束
    await page.click('#acWfCancelBtn');
    await page.waitForFunction(() => {
        return window.__mockState.calls.some((c) => c.cmd === 'workflow_cancel' && c.args.runId === window.__mockState.workflowRun.runId);
    });
    await waitText(page, '#acWfCancelBtn', '取消中');
    assert.equal(await page.locator('#acWfCancelBtn').isDisabled(), true);
    assert.equal(await page.locator('#acWfRunBtn').isDisabled(), true);
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /取消中 · 已完成 1\/5/);
    assert.equal(await page.locator('#acWfResult').count(), 0, '取消请求发出后不得提前显示终态结果');
    assert.equal(await page.locator('#acWfName').isDisabled(), true);
    ok('点击取消后进入取消中，仍保持运行锁定，不提前伪造终态');

    await page.evaluate(() => window.__mockFinishWorkflow({
        cancelled: true, emitDone: true,
        statuses: { '0:0': 'completed', '0:1': 'failed' },
        failedTasks: 1, output: '取消后的完整输出',
    }));
    await page.waitForSelector('#acWfResult');
    await page.waitForFunction(() => {
        const pill = document.querySelector('#acWfResult .ac-pill');
        const btn = document.getElementById('acWfRunBtn');
        return pill && pill.textContent.includes('已取消') && btn && !btn.disabled;
    });
    assert.equal(await page.locator('#acWfCancelBtn').isDisabled(), true);
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status').count(), 5);
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status.cancelled').count(), 3);
    assert.match(await page.locator('#acWfResult').innerText(), /取消|已取消/);
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /已取消 · 已完成 2\/5/);
    assert.equal(await page.locator('#acWfName').isDisabled(), false);
    assert.equal(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), '已取消');
    assert.ok(await hasNotification(page, '已取消 Workflow'));
    ok('workflow:done 与结构化返回值汇合后进入已取消终态，取消的任务映射为已取消并解锁编辑');

    // 编辑草稿 → 旧结果全部失效
    await page.fill('#acWfName', '资料调研（改）');
    assert.equal(await page.evaluate(() => document.activeElement && document.activeElement.id), 'acWfName');
    assert.equal(await page.locator('#acWfResult').count(), 0, '编辑草稿后旧结果面板必须移除');
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status').count(), 0, '编辑草稿后旧任务状态必须移除');
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-result').count(), 0);
    assert.equal(await page.locator('#acViewWorkflow .ac-phase-state').count(), 0);
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /3 个阶段 · 5 个任务/);
    assert.equal(await page.locator('#acWfRunBtn').innerText().then((t) => t.trim()), '运行 Workflow');
    assert.equal(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), '草稿');
    assert.equal(await page.inputValue('#acWfTemplate'), '');
    draft = await page.evaluate(() => JSON.parse(localStorage.getItem('mdgo_workflow_draft_v1')));
    assert.equal(draft.name, '资料调研（改）');
    ok('草稿任意修改立即清空旧运行结果/阶段状态/徽标，并保持输入焦点与落盘');

    // 只依赖 invoke 的结构化终态（done 事件丢失）→ 仍能正确收敛
    await page.selectOption('#acWfTemplate', 'research');
    await page.waitForFunction(() => document.getElementById('acWfName')?.value === '资料调研');
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await page.evaluate(() => window.__mockFinishWorkflow({
        emitDone: false,
        statuses: { '0:0': 'completed', '0:1': 'failed' },
        failedTasks: 1,
        summaries: { '0:1': '模拟子任务失败：无法访问数据源。' },
        output: '部分输出',
    }));
    await page.waitForSelector('#acWfResult');
    await page.waitForFunction(() => {
        const pill = document.querySelector('#acWfResult .ac-pill');
        const btn = document.getElementById('acWfRunBtn');
        return pill && pill.textContent.includes('部分失败') && btn && !btn.disabled;
    });
    assert.match(await page.locator('#acWfResult').innerText(), /有 1 个任务失败/);
    assert.match(await taskCard(page, 0, 1).locator('.ac-wf-task-status').innerText(), /失败/);
    assert.match(await taskCard(page, 0, 1).locator('.ac-wf-task-result').innerText(), /无法访问数据源/);
    assert.match(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), /有失败/);
    assert.ok(await hasNotification(page, 'Workflow 已完成，1 个任务失败'));
    assert.equal(await page.locator('#acWfName').isDisabled(), false);
    ok('即使 workflow:done 事件丢失，invoke 的结构化终态仍能回填失败任务并解锁');

    // invoke 失败 → 运行失败结果，解锁
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await page.evaluate(() => window.__mockFailWorkflow('mock 后端不可用'));
    await waitText(page, '#acWfResult', '运行失败');
    await page.waitForFunction(() => !document.getElementById('acWfRunBtn').disabled);
    assert.match(await page.locator('#acWfResult').innerText(), /mock 后端不可用/);
    assert.equal(await page.locator('#acWfResult .ac-pill').innerText(), '失败');
    assert.match(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), /失败/);
    assert.equal(await page.locator('#acWfName').isDisabled(), false);
    assert.ok(await hasNotification(page, 'Workflow 运行失败'));
    ok('workflow_run_console 拒绝时展示运行失败并解锁，不遗留运行中状态');
    await page.screenshot({ path: process.env.TEMP + '/mdgo_console_workflow.png' });
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 9. Workflow 跨会话全局锁
// ─────────────────────────────────────────────────────────────
{
    console.log('9. Workflow 跨会话全局锁');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'workflow');
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await page.evaluate(() => window.__setSession('s2', 'G:/fixtures/project-b'));
    await page.waitForSelector('#acViewWorkflow .ac-wf-lock', { timeout: 6000 });
    await page.waitForFunction(() => document.querySelector('#acViewWorkflow')?.textContent.includes('另一个会话正在运行 Workflow'));
    assert.equal(await page.locator('#acWfName').isDisabled(), true);
    assert.equal(await page.locator('#acWfRunBtn').isDisabled(), true);
    assert.equal(await page.locator('#acWfCancelBtn').isDisabled(), true, '不应在当前会话取消另一个会话的运行');
    assert.equal(await page.locator('#acWfResult').count(), 0, '不显示另一个会话的运行结果');
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status').count(), 0);
    assert.match(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), /运行中/);
    ok('切换到另一会话时不展示旧会话运行结果，显示全局锁并禁止编辑/启动/越权取消');

    await page.evaluate(() => window.__mockFinishWorkflow({ cancelled: false, emitDone: true, output: '另一个会话完成' }));
    await page.waitForFunction(() => !document.querySelector('#acViewWorkflow .ac-wf-lock'));
    await page.waitForFunction(() => !document.getElementById('acWfRunBtn').disabled);
    assert.equal(await page.locator('#acWfRunBtn').innerText().then((t) => t.trim()), '运行 Workflow');
    assert.equal(await page.locator('#acWfName').isDisabled(), false);
    ok('另一会话运行结束后解除全局锁，当前会话可继续编辑与运行');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 10. 草稿跨加载持久化 + 5 阶段横向滚动 / 1280 布局 / 输入可选择
// ─────────────────────────────────────────────────────────────
{
    console.log('10. 草稿持久化与布局');
    const { context, page } = await newPage({ keepStorage: true });
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acWfName');
    await page.selectOption('#acWfTemplate', 'review');
    await page.waitForFunction(() => document.getElementById('acWfName')?.value === '代码审查');
    await page.fill('#acWfName', '持久化测试');
    await page.reload({ waitUntil: 'load' });
    await page.waitForFunction(() => (window.__mockState && (window.__mockState.listeners['workflow:done'] || []).length > 0));
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acWfName');
    assert.equal(await page.inputValue('#acWfName'), '持久化测试');
    assert.equal(await page.locator('#acViewWorkflow .ac-phase').count(), 2);
    assert.match(await page.locator('#acWfSaved').innerText(), /草稿已自动保存/);
    ok('草稿通过既有 localStorage key 在页面重新加载后恢复');

    // 回到 5 阶段（默认 3 阶段 + 2）
    await page.selectOption('#acWfTemplate', 'research');
    await page.waitForFunction(() => document.getElementById('acWfName')?.value === '资料调研');
    while ((await page.locator('#acViewWorkflow .ac-phase').count()) < 5) {
        await page.click('#acViewWorkflow [data-action="add-phase"]');
        await page.waitForTimeout(30);
    }
    assert.equal(await page.locator('#acViewWorkflow .ac-phase').count(), 5);
    assert.equal(await page.locator('#acViewWorkflow [data-action="add-phase"]').isDisabled(), true);
    const metricsAt1440 = await page.evaluate(() => {
        const flow = document.querySelector('.ac-phase-flow');
        const modal = document.querySelector('.ac-console-v2');
        const r = modal.getBoundingClientRect();
        return {
            flowScrollW: flow.scrollWidth, flowClientW: flow.clientWidth,
            bodyScrollW: document.body.scrollWidth, docScrollW: document.documentElement.scrollWidth,
            innerW: innerWidth, innerH: innerHeight,
            modal: { x: r.x, y: r.y, w: r.width, h: r.height, bottom: r.bottom, right: r.right },
            selectable: getComputedStyle(document.getElementById('acWfTask-0-0')).userSelect,
            inputHeight: document.getElementById('acWfTask-0-0').getBoundingClientRect().height,
        };
    });
    assert.ok(metricsAt1440.flowScrollW > metricsAt1440.flowClientW, '5 阶段应只让阶段管线内部横向滚动');
    assert.ok(metricsAt1440.bodyScrollW <= metricsAt1440.innerW, '页面不得产生横向溢出');
    assert.ok(metricsAt1440.docScrollW <= metricsAt1440.innerW);
    assert.ok(metricsAt1440.modal.x >= 0 && metricsAt1440.modal.y >= 0
        && metricsAt1440.modal.right <= metricsAt1440.innerW && metricsAt1440.modal.bottom <= metricsAt1440.innerH);
    assert.equal(metricsAt1440.selectable, 'text');
    assert.ok(metricsAt1440.inputHeight >= 36);
    ok('1440 宽度下 5 阶段仅阶段区横向滚动，页面无横向溢出，输入框可选择（真实 main.css 环境中）');
    await page.screenshot({ path: process.env.TEMP + '/mdgo_console_workflow_5phase_1440.png' });

    await page.setViewportSize({ width: 1280, height: 800 });
    await page.waitForTimeout(150);
    const metricsAt1280 = await page.evaluate(() => {
        const flow = document.querySelector('.ac-phase-flow');
        const modal = document.querySelector('.ac-console-v2');
        const r = modal.getBoundingClientRect();
        return {
            flowScrollW: flow.scrollWidth, flowClientW: flow.clientWidth,
            bodyScrollW: document.body.scrollWidth, innerW: innerWidth, innerH: innerHeight,
            modal: { x: r.x, y: r.y, w: r.width, h: r.height, bottom: r.bottom, right: r.right },
        };
    });
    assert.ok(metricsAt1280.flowScrollW > metricsAt1280.flowClientW);
    assert.ok(metricsAt1280.bodyScrollW <= metricsAt1280.innerW);
    assert.ok(metricsAt1280.modal.x >= 0 && metricsAt1280.modal.y >= 0
        && metricsAt1280.modal.right <= metricsAt1280.innerW && metricsAt1280.modal.bottom <= metricsAt1280.innerH);
    await page.screenshot({ path: process.env.TEMP + '/mdgo_console_workflow_5phase_1280.png' });
    ok('1280×800 下控制台仍完整位于视口内，5 阶段管线内部滚动');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 11. Workflow 阶段失败状态与“全部完成却已取消”终态
// ─────────────────────────────────────────────────────────────
{
    console.log('11. Workflow 阶段失败与全部完成终态');
    const { context, page } = await newPage();
    await openConsole(page);
    await waitGoalView(page);
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acViewWorkflow .ac-phase');
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await page.evaluate(() => {
        window.__mockWorkflowEmit({ status: 'phase_started', phase_index: 0, phase_name: '并行收集' });
        window.__mockWorkflowEmit({ status: 'task_running', phase_index: 0, task_index: 0 });
        window.__mockWorkflowEmit({ status: 'task_running', phase_index: 0, task_index: 1 });
        window.__mockWorkflowEmit({ status: 'task_completed', phase_index: 0, task_index: 0, summary: 'done' });
        window.__mockWorkflowEmit({ status: 'task_failed', phase_index: 0, task_index: 1, summary: 'failed' });
        window.__mockWorkflowEmit({ status: 'phase_started', phase_index: 1, phase_name: '交叉验证' });
        window.__mockWorkflowEmit({ status: 'task_running', phase_index: 1, task_index: 0 });
    });
    await page.waitForFunction(() => document.querySelectorAll('#acViewWorkflow .ac-wf-task-status.running').length === 1);
    const phaseStates = await page.evaluate(() => [...document.querySelectorAll('#acViewWorkflow .ac-phase')].map((p) => ({
        state: p.querySelector('.ac-phase-state')?.textContent || '',
        cls: p.querySelector('.ac-phase-state')?.className || '',
    })));
    assert.equal(phaseStates[0].state, '有失败', '阶段 0 有失败任务且无运行任务时不得显示运行中');
    assert.match(phaseStates[0].cls, /\bfailed\b/);
    assert.equal(phaseStates[1].state, '运行中', '仍有运行任务的阶段优先显示运行中');
    ok('阶段 0 完成+失败且无运行任务时显示失败，阶段 1 运行中优先显示运行中');

    // 构造全部任务 completed 但取消令牌时序残留（cancelled=true）的终态。
    await page.evaluate(() => {
        window.__mockWorkflowEmit({ status: 'task_completed', phase_index: 0, task_index: 1, summary: 'retry done' });
        window.__mockWorkflowEmit({ status: 'task_completed', phase_index: 1, task_index: 0, summary: 'done' });
        window.__mockWorkflowEmit({ status: 'task_completed', phase_index: 1, task_index: 1, summary: 'done' });
        window.__mockWorkflowEmit({ status: 'task_completed', phase_index: 2, task_index: 0, summary: 'done' });
    });
    await page.waitForFunction(() => document.querySelectorAll('#acViewWorkflow .ac-wf-task-status.completed').length === 5);
    await page.evaluate(() => {
        const run = window.__mockState.workflowRun;
        const statuses = {};
        run.spec.phases.forEach((p, pi) => p.tasks.forEach((_, ti) => { statuses[pi + ':' + ti] = 'completed'; }));
        window.__mockFinishWorkflow({ cancelled: true, statuses, failedTasks: 0, output: '全部任务已完成' });
    });
    await page.waitForSelector('#acWfResult');
    await page.waitForFunction(() => {
        const pill = document.querySelector('#acWfResult .ac-pill');
        return pill && pill.textContent.includes('已完成') && !document.getElementById('acWfRunBtn').disabled;
    });
    assert.equal((await page.locator('#acWfResult .ac-pill').innerText()).trim(), '已完成');
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status.cancelled').count(), 0);
    assert.equal(await page.locator('#acViewWorkflow .ac-wf-task-status.completed').count(), 5);
    assert.match(await page.locator('#acWfMetaBlock').innerText(), /已完成 5\/5/);
    assert.equal(await page.locator('#acConsoleTabs button[data-view="workflow"] .ac-tab-badge').innerText(), '已运行');
    assert.ok(await hasNotification(page, 'Workflow 已完成'));
    assert.equal((await notifications(page)).some((n) => n.text.includes('已取消 Workflow')), false);
    ok('全部任务 completed 且 cancelled=true 时显示已完成而非已取消，通知同步为完成');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 12. 隐藏文档暂停轮询，恢复可见后继续刷新（H-04）
// ─────────────────────────────────────────────────────────────
{
    console.log('12. 隐藏文档暂停轮询');
    const { context, page } = await newPage();
    await page.evaluate(() => {
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    });
    await openConsole(page);
    await waitGoalView(page);
    await page.waitForFunction(() => window.__mockState.calls.some((c) => c.cmd === 'goal_get')
        && window.__mockState.calls.some((c) => c.cmd === 'subagent_list'));
    // 让首次打开与脚本启动期的目标条定时器结算后再取基线。
    await page.waitForTimeout(1200);
    const before = await page.evaluate(() => ({
        goalGet: window.__mockState.calls.filter((c) => c.cmd === 'goal_get').length,
        subagentList: window.__mockState.calls.filter((c) => c.cmd === 'subagent_list').length,
    }));
    await page.waitForTimeout(2600);
    const during = await page.evaluate(() => ({
        goalGet: window.__mockState.calls.filter((c) => c.cmd === 'goal_get').length,
        subagentList: window.__mockState.calls.filter((c) => c.cmd === 'subagent_list').length,
    }));
    assert.equal(during.subagentList, before.subagentList, '隐藏期间不得新增任务列表轮询请求');
    assert.equal(during.goalGet, before.goalGet, '隐藏期间不得新增目标轮询请求');
    await page.evaluate(() => {
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
        document.dispatchEvent(new Event('visibilitychange'));
    });
    await page.waitForFunction((base) => window.__mockState.calls.filter((c) => c.cmd === 'subagent_list').length > base, before.subagentList, { timeout: 4000 });
    await page.waitForFunction((base) => window.__mockState.calls.filter((c) => c.cmd === 'goal_get').length > base, before.goalGet, { timeout: 4000 });
    ok('隐藏期间轮询暂停（首次打开仍加载），恢复可见后立即补一次刷新');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 13. 后台续跑/Workflow 通知带源会话标识，点击切回源会话（R-24 / G-09）
// ─────────────────────────────────────────────────────────────
{
    console.log('13. 后台通知来源与点击切回');
    const { context, page } = await newPage();
    const reopenOnS1 = async () => {
        await page.evaluate((dir) => {
            window.__setSession('s1', dir);
            window.closeAgentConsole();
            window.openAgentConsole();
        }, DIR_A);
        await page.waitForFunction(() => {
            const m = document.getElementById('agent-console-modal');
            return !!m && m.style.display === 'flex';
        });
        await waitGoalView(page);
        await clickTab(page, 'tasks');
        await page.waitForSelector('#acTaskList .ac-task-row');
    };
    const startFollowup = async (text) => {
        await reopenOnS1();
        await page.click('#acTaskList .ac-task-row[data-id="sub_done_1"]');
        await page.click('#acTaskDetail [data-action="followup-open"]');
        await page.waitForSelector('#acFollowupInput');
        await page.fill('#acFollowupInput', text);
        await page.click('#acTaskDetail [data-action="followup-submit"]');
        await page.waitForSelector('#acTaskDetail .ac-followup-pending');
    };
    const switchToS2 = async () => {
        await page.evaluate((dir) => window.__setSession('s2', dir), DIR_B);
    };

    // 续跑成功：s1 发起，切到 s2 后完成 → 通知带源会话标题，点击切回 s1。
    await startFollowup('来源测试：成功后切回');
    await switchToS2();
    await waitText(page, '#acConsoleContext', '另一个 Agent 会话');
    await page.evaluate(() => window.__mockFinishFollowup({ failed: false }));
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('续跑任务已完成')
        && n.text.includes('Q4 产品路线图调研')));
    const successNote = await page.evaluate(() => {
        const list = window.__mockState.notifications.filter((n) => n.text.includes('续跑任务已完成'));
        const item = list[list.length - 1];
        return {
            text: item.text,
            sourceSessionId: item.sourceSessionId,
            sourceSessionTitle: item.sourceSessionTitle,
            hasClick: typeof item.onClick === 'function',
        };
    });
    assert.match(successNote.text, /来源会话/);
    assert.equal(successNote.sourceSessionId, 's1');
    assert.equal(successNote.sourceSessionTitle, 'Q4 产品路线图调研');
    assert.equal(successNote.hasClick, true, '跨会话完成通知应可点击');
    await page.evaluate(async () => {
        const list = window.__mockState.notifications.filter((n) => n.text.includes('续跑任务已完成') && n.onClick);
        await list[list.length - 1].onClick();
    });
    await page.waitForFunction(() => currentSessionId === 's1');
    assert.ok(await page.evaluate(() => window.__mockState.sessionSwitches.includes('s1')));
    ok('续跑完成通知在切到 s2 后标明源会话标题，点击通知切回 s1');

    // 续跑以 failed=true 结束：同样带来源。
    await startFollowup('来源测试：失败结果');
    await switchToS2();
    await waitText(page, '#acConsoleContext', '另一个 Agent 会话');
    await page.evaluate(() => window.__mockFinishFollowup({ failed: true }));
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('续跑任务已结束，但执行失败')
        && n.text.includes('Q4 产品路线图调研')));
    ok('续跑失败结果通知在其它会话中仍标明来源会话');

    // 续跑 invoke 失败且已关闭控制台：通知仍带来源会话（守卫外路径）。
    await startFollowup('来源测试：关闭控制台后失败');
    await switchToS2();
    await page.evaluate(() => window.closeAgentConsole());
    await page.evaluate(() => window.__mockRejectFollowup('模拟后台失败'));
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('续跑失败：模拟后台失败')
        && n.text.includes('Q4 产品路线图调研')));
    ok('关闭控制台后续跑失败通知仍带源会话标题，不再无来源误报');

    // Workflow 成功：s1 运行，切到 s2 后完成 → 通知带来源，点击切回 s1。
    await reopenOnS1();
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acViewWorkflow .ac-phase');
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await switchToS2();
    await page.evaluate(() => window.__mockFinishWorkflow({ cancelled: false, emitDone: true, output: '源会话完成输出' }));
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('Workflow 已完成')
        && n.text.includes('Q4 产品路线图调研')));
    const wfSuccessNote = await page.evaluate(() => {
        const list = window.__mockState.notifications.filter((n) => n.text.includes('Workflow 已完成'));
        const item = list[list.length - 1];
        return { text: item.text, sourceSessionId: item.sourceSessionId, hasClick: typeof item.onClick === 'function' };
    });
    assert.match(wfSuccessNote.text, /来源会话/);
    assert.equal(wfSuccessNote.sourceSessionId, 's1');
    assert.equal(wfSuccessNote.hasClick, true);
    await page.evaluate(async () => {
        const list = window.__mockState.notifications.filter((n) => n.text.includes('Workflow 已完成') && n.onClick);
        await list[list.length - 1].onClick();
    });
    await page.waitForFunction(() => currentSessionId === 's1');
    ok('Workflow 完成通知在切到 s2 后标明源会话标题，点击通知切回 s1');

    // Workflow 失败：同样带来源。
    await reopenOnS1();
    await clickTab(page, 'workflow');
    await page.waitForSelector('#acViewWorkflow .ac-phase');
    await page.click('#acWfRunBtn');
    await page.waitForFunction(() => !!window.__mockState.workflowRun);
    await switchToS2();
    await page.evaluate(() => window.__mockFailWorkflow('源会话模拟失败'));
    await page.waitForFunction(() => window.__mockState.notifications.some((n) => n.text.includes('Workflow 运行失败：源会话模拟失败')
        && n.text.includes('Q4 产品路线图调研')));
    ok('Workflow 失败通知在其它会话中仍标明来源会话');
    await context.close();
}

// ─────────────────────────────────────────────────────────────
// 14. 只读定时任务通知文案（F-11 / R-25 前端文案）
// ─────────────────────────────────────────────────────────────
{
    console.log('14. 只读定时任务通知文案');
    const scheduleSource = fs.readFileSync(
        path.join(__dirname, '../../css_js/modules/js/ai/agent-schedule.js'), 'utf8');
    assert.doesNotMatch(scheduleSource, /写入、删除、发送、联网检索和子代理调用不可用/);
    assert.match(scheduleSource, /mail_send 等发送工具/);
    assert.match(scheduleSource, /只读模式下该结果通知仍会外发/);
    assert.match(scheduleSource, /data-as-email-note/);
    ok('只读定时任务文案不再与允许 notify_email 结果通知相矛盾，并补充收件人风险说明');
}

await browser.close();
if (allErrors.length) {
    console.error('页面错误：\n' + allErrors.join('\n'));
    process.exit(1);
}
console.log(`agent-console-ui: ${checks} checks passed, no page errors`);
