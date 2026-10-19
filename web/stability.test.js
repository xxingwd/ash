import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeSession, mockRpc, openSettings, waitForApp, zeroUsage } from './test-helpers.js';
const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const frames = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function fixture() {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [], calls = [];
  page.on('pageerror', error => errors.push(error.message));
  const project = { id: 'project', directory: '/fixture/stability', name: '连续性检查', archived: false };
  const sessions = [makeSession('root', project.id), makeSession('child', project.id, { parent_id: 'root', root_id: 'root', name: 'atlas' }), makeSession('archived', project.id, { archived: true, title: '归档检查' })];
  const turn = { id: 'turn', session_id: 'root', kind: 'input', started_at: '', result: { kind: 'stopped', reason: 'EndTurn' }, confirmed_usage: zeroUsage };
  const input = { id: 'input', session_id: 'root', created_at: '', discarded_at: null, body: { kind: 'input', source: { kind: 'user' }, in_reply_to: null, input: { content: [{ kind: 'text', text: '检查状态更新' }] }, queue_order: '1', processing: { kind: 'pending' } } };
  const output = { id: 'output', session_id: 'root', created_at: '', discarded_at: null, body: { kind: 'output', turn_id: 'turn', history_seq: '2', items: [{ kind: 'thought', text: '保留展开状态', elapsed_seconds: 1 }, { kind: 'text', text: Array.from({ length: 80 }, (_, i) => `历史段落 ${i}，选区、阅读位置和内容节点应保持稳定。`).join('\n\n') }, { kind: 'tool_call', call: { id: 'read', name: 'bash', arguments: { command: 'pwd' }, result: { kind: 'ok', text: 'fixture', messages: [], attachments: [] } } }] } };
  let registration = 0, projectSubscription, detailSubscription;
  await page.addInitScript(project => localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'root' })), project);
  const sockets = await mockRpc(page, call => {
    calls.push(call.method);
    if (call.method === 'initialize') return { protocol_version: 1 };
    if (call.method === 'model/list') return { current: 'fixture/coding', choices: [{ id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true }] };
    if (call.method === 'subscription/unsubscribe') return null;
    if (call.method === 'subscription/subscribe') {
      const scope = call.params.scope, id = String(++registration);
      if (scope.kind === 'project') projectSubscription = id;
      if (scope.kind === 'session' && scope.session_id === 'root') detailSubscription = id;
      return { subscription_id: id, snapshot: { scope, projects: scope.kind === 'projects' ? [project] : [], sessions: scope.kind === 'projects' ? [] : sessions, entries: scope.kind === 'session' ? [input, output] : [], turns: scope.kind === 'session' ? [turn] : [], previews: [] } };
    }
    throw new Error(`Unexpected stability RPC: ${call.method}`);
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'); await waitForApp(page); await page.locator('#entry-output [data-step="text"] .markdown p').first().waitFor(); await frames(page);
  async function emit(event) {
    for (const socket of sockets) socket.send(JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: event.kind === 'session' ? projectSubscription : detailSubscription, event } }));
    await frames(page);
  }
  return { page, sessions, input, output, calls, errors, emit };
}
const tests = [
  ['clicking the current session keeps its subscription and reading position', async ({ page, calls }) => {
    await page.locator('#conversation').evaluate(node => { node.scrollTop = 200; }); await frames(page);
    const subscriptions = calls.filter(method => method === 'subscription/subscribe').length;
    await page.locator('.session-row.selected').click(); await frames(page);
    assert.equal(calls.filter(method => method === 'subscription/subscribe').length, subscriptions);
    assert.equal(await page.locator('#conversation').evaluate(node => node.scrollTop), 200);
  }],
  ['Agent status updates retain the focused member row', async ({ page, sessions, emit }) => {
    const button = page.locator('.agent-member .agent-row').first(); await button.focus(); const original = await button.elementHandle();
    sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
    await emit({ kind: 'session', view: sessions[0] });
    await page.locator('.agent-metrics dd').first().filter({ hasText: '123' }).waitFor();
    assert.ok(await original.evaluate(node => node.isConnected && node === document.activeElement));
  }],
  ['archived metadata updates retain the focused action', async ({ page, sessions, emit }) => {
    await openSettings(page, '归档会话');
    for (const width of [1440, 375]) for (const theme of ['light', 'dark']) {
      await page.setViewportSize({ width, height: 960 });
      await page.evaluate(theme => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })), theme);
      const button = page.getByRole('button', { name: '取消归档', exact: true }); await button.focus(); const original = await button.elementHandle();
      sessions[2] = { ...sessions[2], revision: String(Number(sessions[2].revision) + 1), title: `归档名称 ${width} ${theme}` };
      await emit({ kind: 'session', view: sessions[2] }); await page.getByText(sessions[2].title, { exact: true }).waitFor();
      assert.ok(await original.evaluate(node => node.isConnected && node === document.activeElement));
    }
  }],
  ['command results survive background session updates', async ({ page, sessions, emit }) => {
    await page.locator('#show-commands').click();
    const search = page.getByRole('combobox', { name: '搜索命令或会话' });
    await search.fill('新建会话');
    const option = page.getByRole('option', { name: /新建会话/ });
    const original = await option.elementHandle();
    sessions[0] = { ...sessions[0], revision: '2', usage: { ...zeroUsage, input_tokens: 123 } };
    await emit({ kind: 'session', view: sessions[0] });
    assert.ok(await original.evaluate(node => node.isConnected));
    assert.ok(await search.evaluate(node => node === document.activeElement));
  }],
  ['claiming a queued input moves it into history and retains existing content', async ({ page, input, emit }) => {
    await page.locator('[data-pending-entry="input"]').waitFor();
    assert.equal(await page.locator('#entry-input').count(), 0);
    const output = await page.locator('#entry-output .step-content').first().elementHandle();
    await emit({ kind: 'entry', entry: { ...input, body: { ...input.body, processing: { kind: 'turn', turn_id: 'turn', history_seq: '3' } } } });
    await page.locator('#entry-input .step-content').waitFor();
    await page.locator('[data-pending-entry="input"]').waitFor({ state: 'detached' });
    assert.ok(await output.evaluate(node => node.isConnected), 'Existing history stays mounted when queued input starts');
  }],
  ['Agent message processing updates retain the focused message', async ({ page, input, emit }) => {
    const communication = { ...input, id: 'communication', created_at: '2026-10-19T00:00:00Z', body: { ...input.body, source: { kind: 'agent', turn_id: 'turn', entry_id: 'source', tool_call_id: 'send' } } };
    await emit({ kind: 'entry', entry: communication });
    const row = page.locator('[data-communication="communication"]');
    const button = row.getByRole('button').first(); await button.focus();
    const original = await row.elementHandle();
    const focused = await button.elementHandle();
    await emit({ kind: 'entry', entry: { ...communication, body: { ...communication.body, processing: { kind: 'consumed_by', entry_id: 'output', tool_call_id: 'read' } } } });
    await row.getByText('消费于 output', { exact: true }).waitFor();
    assert.ok(await original.evaluate(node => node.isConnected));
    assert.ok(await focused.evaluate(node => node.isConnected && node === document.activeElement));
  }],
  ['returning to the tab preserves history, disclosures and selection', async ({ page, calls }) => {
    await page.locator('.tool-card-header button.tool-name').click();
    await page.locator('.tool-card-body').waitFor();
    await page.locator('#conversation').evaluate(node => { node.scrollTop = 200; }); await frames(page);
    await page.locator('#entry-output [data-step="text"] .markdown p').first().evaluate(node => {
      window.savedParagraph = node;
      const range = document.createRange(); range.selectNodeContents(node); const selection = window.getSelection(); selection.removeAllRanges(); selection.addRange(range);
    });
    const selected = await page.evaluate(() => window.getSelection().toString());
    const before = calls.filter(method => method === 'initialize').length;
    await page.evaluate(() => { Object.defineProperty(document, 'hidden', { configurable: true, value: true }); document.dispatchEvent(new Event('visibilitychange')); });
    await page.evaluate(() => { Object.defineProperty(document, 'hidden', { configurable: true, value: false }); document.dispatchEvent(new Event('visibilitychange')); });
    await page.waitForFunction(() => !document.getElementById('message-input').disabled); await frames(page);
    assert.equal(calls.filter(method => method === 'initialize').length, before + 1);
    assert.ok(await page.evaluate(() => window.savedParagraph.isConnected), 'Snapshots keep committed content nodes');
    assert.equal(await page.locator('.tool-card-header button.tool-name').getAttribute('aria-expanded'), 'true');
    assert.equal(await page.locator('#conversation').evaluate(node => node.scrollTop), 200);
    assert.equal(await page.evaluate(() => window.getSelection().toString()), selected);
  }],
  ['streaming respects a selection while following the bottom', async ({ page, emit }) => {
    await page.locator('#conversation').evaluate(node => { node.scrollTop = node.scrollHeight; }); await frames(page);
    const before = await page.locator('#conversation').evaluate(node => node.scrollTop);
    await page.locator('#entry-output [data-step="text"] .markdown p').last().evaluate(node => { const range = document.createRange(); range.selectNodeContents(node); const selection = window.getSelection(); selection.removeAllRanges(); selection.addRange(range); });
    const selected = await page.evaluate(() => window.getSelection().toString());
    await emit({ kind: 'preview', preview: { session_id: 'root', turn_id: 'live-turn', entry_id: 'live', text: Array(30).fill('正在输出新的内容').join('\n\n'), thought: '', tool: null, truncated: false } });
    await page.locator('#entry-live .markdown p').nth(29).waitFor(); await frames(page);
    assert.equal(await page.locator('#conversation').evaluate(node => node.scrollTop), before);
    assert.equal(await page.evaluate(() => window.getSelection().toString()), selected);
  }],
];
const failures = [];
try {
  for (const [name, test] of tests) {
    const state = await fixture();
    try { await test(state); assert.deepEqual(state.errors, []); console.log(`PASS ${name}`); }
    catch (error) { failures.push(name); console.error(`FAIL ${name}\n${error.stack}`); }
    finally { await state.page.close(); }
  }
  assert.deepEqual(failures, []);
} finally { await browser.close(); }
