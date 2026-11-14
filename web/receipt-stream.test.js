import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeSession,
  makeMessage,
  makeBranch,
  textPart,
  mockRpc,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
page.setDefaultTimeout(10000);
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const session = makeSession('s', project.id, {
  active_message_id: 'out',
  active_started_at: '2026-01-01T00:00:00Z',
});
const running = { kind: 'running', started_at: '2026-01-01T00:00:00Z', usage: zeroUsage };
const finished = {
  kind: 'finished',
  started_at: running.started_at,
  finished_at: '2026-01-01T00:01:00Z',
  usage: zeroUsage,
  result: { kind: 'stopped', reason: 'end_turn' },
};
const prefix = { ...textPart('prefix', '稳定前缀'), durability: 'confirmed' };
const steps = Array.from({ length: 35 }, (_, i) => ({
  id: `step-${i}`,
  durability: 'confirmed',
  body: { kind: 'reasoning', text: `过程 ${i}`, elapsed_seconds: 1, finished: true },
}));
const live = (value, durability = 'temporary') => ({ ...textPart('live', value), durability });
const receipt = { id: 'receipt', durability: 'confirmed', body: { kind: 'received', input_ids: ['user'] } };
const user = makeMessage('user', session.id, [textPart('user-text', '用户补充内容')], {
  role: 'user',
  execution: null,
});
let output = makeMessage('out', session.id, [prefix, ...steps, live('接收前')], { execution: running });
const scopeId = JSON.stringify({ kind: 'session', session_id: session.id });
await page.addInitScript(
  ({ project, session }) =>
    localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
  { project, session },
);
const sockets = await mockRpc(page, (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 12, instance_id: 'stream-receipt' };
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      return {
        subscription_id: JSON.stringify(scope),
        snapshot: {
          scope,
          projects: scope.kind === 'projects' ? [project] : [],
          sessions: scope.kind === 'projects' ? [] : [session],
          messages: scope.kind === 'session' ? [output] : [],
          branches: scope.kind === 'session' ? [makeBranch(session.id, output.id)] : [],
        },
      };
    }
    case 'session/inputs':
      return [sockets.messageView(user)];
    default:
      throw new Error(`Unexpected RPC ${call.method}`);
  }
});
const emit = (value) => {
  output = value;
  for (const socket of sockets) sockets.emitMessage(socket, output, scopeId);
};
const select = (locator) =>
  locator.evaluate((node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
  await waitForApp(page);
  const entry = page.locator('#message-out');
  await entry.locator('[data-part="prefix"]').waitFor();
  const stable = await entry.locator('[data-part="prefix"]').elementHandle();
  await stable.evaluate((node) => {
    window.watchedReceiptNodes = [node];
    window.receiptDetachments = 0;
    new MutationObserver((records) => {
      for (const record of records)
        for (const removed of record.removedNodes)
          if (window.watchedReceiptNodes.some((watched) => removed === watched || removed.contains(watched)))
            window.receiptDetachments++;
    }).observe(document.querySelector('#message-out'), { childList: true, subtree: true });
  });
  const processWindow = entry.locator('.process-window').first();
  await processWindow.evaluate((node) => {
    node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true }));
    node.scrollTop = 120;
  });
  await page.waitForFunction(() => document.querySelector('#message-out .process-window').scrollTop > 0);
  const scroll = await processWindow.evaluate((node) => node.scrollTop);
  await page.locator('#message-input').fill('保留中的草稿');
  await select(entry.locator('[data-part="prefix"]'));
  emit({
    ...output,
    parts: [
      prefix,
      ...steps,
      live('接收前', 'confirmed'),
      receipt,
      { ...textPart('tail', '开始'), durability: 'temporary' },
    ],
    user_receipts: [{ part_id: 'receipt', position: 37, input_ids: ['user'] }],
  });
  const bubble = entry.locator('.user-step').filter({ has: page.locator('[data-input="user"]') });
  await bubble.waitFor();
  assert.ok(await stable.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => getSelection().toString()), '稳定前缀');
  assert.equal(await page.locator('#message-input').inputValue(), '保留中的草稿');
  assert.ok(
    Math.abs((await processWindow.evaluate((node) => node.scrollTop)) - scroll) < 2,
    'reading position survives receipt',
  );
  assert.equal(await page.getByRole('button', { name: '停止执行', exact: true }).count(), 1);
  const savedBubble = await bubble.elementHandle();
  await savedBubble.evaluate((node) => window.watchedReceiptNodes.push(node));
  await select(bubble.locator('[data-input="user"]'));
  emit({
    ...output,
    parts: output.parts.map((part) =>
      part.id === 'tail' ? { ...textPart('tail', '开始后续输出'), durability: 'temporary' } : part,
    ),
  });
  await entry.getByText('开始后续输出', { exact: true }).waitFor();
  assert.ok(await savedBubble.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充内容');
  assert.equal(
    await page.evaluate(() => window.receiptDetachments),
    0,
    'streaming never detaches stable nodes',
  );
  await page.evaluate(() => window.watchedReceiptNodes.shift());
  emit({
    ...output,
    execution: finished,
    parts: output.parts.map((part) => (part.id === 'tail' ? { ...part, durability: 'confirmed' } : part)),
  });
  await page.waitForFunction(
    async () => (await import('/src/store.ts')).facts.messages.get('out')?.execution?.kind === 'finished',
  );
  assert.ok(await savedBubble.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充内容');
  assert.equal(await bubble.count(), 1);
  assert.equal(await page.evaluate(() => window.receiptDetachments), 0, 'user bubble is never detached');
  assert.equal(await page.locator('#message-input').inputValue(), '保留中的草稿');
  await page.getByRole('button', { name: '展开过程' }).evaluate((button) => button.click());
  await entry.locator('[data-part="prefix"]').waitFor();
  await page.waitForFunction(
    (expected) => Math.abs(document.querySelector('#message-out .process-window').scrollTop - expected) < 2,
    scroll,
  );
  assert.ok(await savedBubble.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充内容');
  for (const socket of sockets)
    socket.send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'event',
        params: {
          subscription_id: scopeId,
          event: { kind: 'session', view: { ...session, active_message_id: null, active_started_at: null } },
        },
      }),
    );
  await page.getByRole('button', { name: '停止执行', exact: true }).waitFor({ state: 'detached' });
  console.log(
    'PASS streaming receipt preserves confirmed prefix, bubble, selection, draft and process reading',
  );
} finally {
  await browser.close();
}
