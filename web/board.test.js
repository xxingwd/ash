import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeBranch, makeMessage, makeSession, mockRpc, textPart, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [], calls = [];
page.on('pageerror', error => errors.push(error.message));
const project = { id: 'board-project', directory: '/fixture/board', name: '看板回归', archived: false };
const sessions = [
  makeSession('root', project.id, { title: '根任务', created_at: '1' }),
  makeSession('child', project.id, { parent_id: 'root', root_id: 'root', name: 'worker', created_at: '2' }),
];
let serial = 0, projectSubscription;
await page.addInitScript(project => {
  localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'root' }));
}, project);
const sockets = await mockRpc(page, call => {
  calls.push(call);
  switch (call.method) {
    case 'initialize': return { protocol_version: 1 };
    case 'model/list': return { current: '', choices: [] };
    case 'subscription/unsubscribe': return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope, id = String(++serial);
      if (scope.kind === 'project') projectSubscription = id;
      const sessionId = scope.kind === 'session' ? scope.session_id : null;
      const message = sessionId && makeMessage(`${sessionId}-output`, sessionId, [textPart(`${sessionId}-text`, `保留 ${sessionId} 正文`)]);
      return {
        subscription_id: id,
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : sessions,
          messages: message ? [message] : [],
          branches: message ? [makeBranch(sessionId, message.id)] : [],
        },
      };
    }
    default: throw new Error(`Unexpected board RPC: ${call.method}`);
  }
});
async function update(index, changes) {
  sessions[index] = { ...sessions[index], ...changes };
  for (const socket of sockets) socket.send(JSON.stringify({
    jsonrpc: '2.0', method: 'event',
    params: { subscription_id: projectSubscription, event: { kind: 'session', view: sessions[index] } },
  }));
}
const retains = () => calls.filter(call => call.method === 'subscription/subscribe').length;
try {
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/root`);
  await waitForApp(page);
  await page.locator('#message-input').fill('正式会话草稿');
  await page.getByRole('tab', { name: 'Agent 看板', exact: true }).click();
  const card = page.locator('.agent-card[data-session="root"]');
  await card.waitFor();
  const cardTitle = card.locator('.agent-card-title');
  await cardTitle.focus();
  const original = await cardTitle.elementHandle();
  const group = await page.locator('.agent-group').elementHandle();
  await update(0, { title: '更新后的根任务', revision: '2' });
  await card.getByText('更新后的根任务', { exact: true }).waitFor();
  assert.ok(await original.evaluate(node => node.isConnected && node === document.activeElement));
  assert.ok(await group.evaluate(node => node.isConnected));
  for (const socket of sockets) socket.send(JSON.stringify({
    jsonrpc: '2.0', method: 'event',
    params: { subscription_id: projectSubscription, event: { kind: 'project', project: { ...project, name: '新项目名称' } } },
  }));
  await page.locator('.agent-group-title').getByText('新项目名称', { exact: true }).waitFor();
  assert.ok(await group.evaluate(node => node.isConnected));
  console.log('PASS board metadata updates preserve group/card nodes and focused card');

  await page.locator('.agent-card[data-session="child"] .agent-card-title').click();
  const separator = page.getByRole('separator', { name: '调整预览宽度' });
  await separator.press('Home');
  assert.equal(await separator.getAttribute('aria-valuenow'), '360');
  await separator.press('ArrowLeft');
  assert.equal(await separator.getAttribute('aria-valuenow'), '370');
  await separator.press('Shift+ArrowRight');
  assert.equal(await separator.getAttribute('aria-valuenow'), '360');
  await separator.press('End');
  assert.equal(await separator.getAttribute('aria-valuenow'), '800');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:board-preview')), '800');
  console.log('PASS preview resizing supports keyboard, bounds and persisted width');
  const input = page.locator('#message-input-preview');
  await input.waitFor();
  await input.fill('预览草稿');
  const inputNode = await input.elementHandle();
  const paragraph = await page.locator('#message-preview-child-output .markdown p').elementHandle();
  const subscribed = retains();
  await update(1, { current_step: textPart('card-step', '最新原始输出'), revision: '2' });
  await page.locator('.agent-card[data-session="child"] .agent-step').getByText('最新原始输出').waitFor();
  assert.ok(await inputNode.evaluate(node => node.isConnected && node === document.activeElement));
  assert.ok(await paragraph.evaluate(node => node.isConnected));
  assert.equal(await input.inputValue(), '预览草稿');
  assert.equal(retains(), subscribed);
  console.log('PASS board updates preserve preview draft, focus, transcript and subscription');
  const cardText = page.locator('.agent-card[data-session="child"] .agent-step .markdown p');
  const textNode = await cardText.elementHandle();
  await cardText.evaluate(node => {
    const selection = window.getSelection();
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, node.firstChild.length);
    selection.removeAllRanges();
    selection.addRange(range);
    window.boardSelectionAnchor = selection.anchorNode;
  });
  await update(1, { active_message_id: 'streaming', current_step: textPart('card-step', '最新原始输出，继续追加') });
  await cardText.getByText('最新原始输出，继续追加', { exact: true }).waitFor();
  assert.ok(await textNode.evaluate(node => node.isConnected));
  assert.ok(await page.evaluate(() => window.getSelection().anchorNode === window.boardSelectionAnchor));
  assert.equal(await page.evaluate(() => window.getSelection().toString()), '最新原始输出');
  await page.evaluate(() => window.getSelection().removeAllRanges());
  console.log('PASS card Step streaming preserves text nodes and selection');


  const search = page.getByRole('textbox', { name: '搜索 Agent' });
  await search.fill('worker');
  const searchNode = await search.elementHandle();
  await update(1, { name: 'worker updated', revision: '3' });
  await page.locator('.agent-card[data-session="child"]').getByText('worker updated', { exact: true }).waitFor();
  assert.ok(await searchNode.evaluate(node => node.isConnected && node === document.activeElement));
  await search.fill('');
  await update(1, { active_message_id: 'waiting', current_step: { id: 'card-wait', body: { kind: 'tool', name: 'wait_agent', call_id: 'wait-call', progress: { kind: 'running', input: {} } } }, revision: '4' });
  await page.getByRole('combobox', { name: '状态筛选' }).selectOption('attention');
  await page.locator('.agent-card[data-session="child"] .tool-card[data-tool="wait_agent"]').waitFor();
  assert.equal(await page.locator('.agent-card').count(), 2);
  await page.locator('.agent-card[data-session="child"] .agent-card-status').getByText('等待中', { exact: true }).waitFor();
  await page.getByRole('button', { name: '展开 更新后的根任务 的子 Agent', exact: true }).click();
  await page.locator('.session-row').filter({ hasText: 'worker' }).getByRole('img', { name: '等待中', exact: true }).waitFor();
  console.log('PASS board filters and shared sidebar/card status show an active wait');
  const waitTool = page.locator('.agent-card[data-session="child"] .tool-card');
  await waitTool.getByRole('button', { name: 'Wait_agent' }).click();
  await waitTool.locator('.tool-card-body').waitFor();
  const toolNode = await waitTool.elementHandle();
  await page.getByRole('combobox', { name: '状态筛选' }).selectOption('all');
  await update(1, { current_step: { id: 'card-wait', body: { kind: 'tool', name: 'wait_agent', call_id: 'wait-call', progress: { kind: 'finished', input: {}, result: { kind: 'ok', text: '等待结束', attachments: [], messages: [] } } } } });
  await waitTool.getByText('等待结束', { exact: true }).waitFor();
  assert.ok(await toolNode.evaluate(node => node.isConnected));
  await update(1, { active_message_id: null, current_step: textPart('card-answer', '工具结束后的正文') });
  await page.locator('.agent-card[data-session="child"] [data-step="text"]').getByText('工具结束后的正文').waitFor();
  assert.equal(await waitTool.count(), 0);
  console.log('PASS card tools retain expansion on completion and switch to the next Step');


  await page.getByRole('button', { name: '关闭预览', exact: true }).click();
  await page.locator('.session-row').filter({ hasText: '更新后的根任务' }).click();
  await page.locator('#message-input').waitFor();
  assert.equal(await page.locator('#message-input').inputValue(), '正式会话草稿');
  assert.deepEqual(errors, []);
  console.log('PASS preview navigation preserves the formally opened session draft');
  await page.getByRole('tab', { name: 'Agent 看板', exact: true }).click();
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(theme => document.documentElement.dataset.theme = theme, theme);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
    }
  }
  console.log('PASS board Steps fit desktop and narrow light/dark layouts');
} finally {
  await browser.close();
}
