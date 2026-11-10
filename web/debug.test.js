import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import {
  rpcCall as callRpc,
  selectField,
  waitForApp,
  mockRpc,
  makeSession,
  makeMessage,
  makeBranch,
  textPart,
  toolPart,
  toolPreview,
} from './test-helpers.js';
const rpcCall = async (base, method, params) => {
  try {
    return await callRpc(base, method, params);
  } catch (error) {
    throw new Error(`${method}: ${error.message}`, { cause: error });
  }
};
async function stopSession(api, session) {
  await rpcCall(api, 'session/stop', { root_id: session });
  for (let attempt = 0; attempt < 100; attempt++) {
    const snapshot = await rpcCall(api, 'session/read', { session_id: session });
    if (!snapshot.sessions.find((entry) => entry.id === session).active_message_id) return snapshot;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  throw new Error('Session did not stop');
}

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated browser fixture');
const project = await rpcCall(api, 'project/create', { directory });
const session = randomUUID(),
  other = randomUUID();
for (const id of [session, other])
  await rpcCall(api, 'session/create', { session_id: id, project_id: project.id });
const snapshot = await rpcCall(api, 'session/read', { session_id: session });
const branch = snapshot.sessions.find((entry) => entry.id === session).selected_branch_id;
await rpcCall(api, 'session/send', {
  mode: 'followup',
  branch_id: branch,
  message_id: randomUUID(),
  input: { content: [{ kind: 'text', text: 'hold' }] },
});
const ids = [];
for (let index = 0; index < 23; index++) {
  const id = randomUUID();
  ids.push(id);
  await rpcCall(api, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    message_id: id,
    input: { content: [{ kind: 'text', text: `Debug input ${index}\n${'long payload '.repeat(50)}` }] },
  });
}
await stopSession(api, session);
let expectedCount = 0,
  before = null;
do {
  const page = await rpcCall(api, 'session/debugMessages', { session_id: session, before });
  expectedCount += page.messages.length;
  before = page.before;
} while (before);
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [];
page.on('pageerror', (error) => errors.push(error.message));
page.on('websocket', (socket) =>
  socket.on('framesent', ({ payload }) => {
    const call = JSON.parse(String(payload));
    if (call.method) calls.push(call);
  }),
);
try {
  await page.goto(`${base}/sessions/${session}`);
  await waitForApp(page);
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  const panel = page.getByRole('region', { name: '会话调试', exact: true });
  await panel.getByText('20 条已加载', { exact: true }).waitFor();
  assert.equal(
    calls.filter((call) => call.method === 'session/detail').length,
    0,
    'Collapsed records do not load details',
  );
  const row = panel.locator(`[data-message-id="${ids[22]}"]`);
  await row.locator('.debug-message-heading').click();
  await row.getByText('#0 text · confirmed', { exact: true }).waitFor();
  await row.locator('.debug-part-heading').click();
  await row.getByRole('button', { name: '复制Part JSON', exact: true }).waitFor();
  const alignment = await row.evaluate((element) => {
    const left = (selector) => element.querySelector(selector).getBoundingClientRect().left;
    return {
      message: Math.abs(left('.debug-message-body .debug-json') - left('.debug-message-label')),
      part: Math.abs(left('.debug-part .debug-json') - left('.debug-part-heading > span')),
    };
  });
  assert.ok(alignment.message <= 1, 'Expanded message content aligns with the message text');
  assert.ok(alignment.part <= 1, 'Expanded part content aligns with the part title');
  const node = await row.elementHandle();
  const pre = await row.locator('pre[aria-label="Part JSON"]').elementHandle();
  const viewport = panel.locator('.debug-messages');
  await panel.getByRole('button', { name: '加载更早的消息', exact: true }).click();
  await panel.getByText(`${expectedCount} 条已加载`, { exact: true }).waitFor();
  assert.equal(await panel.locator('.debug-message').count(), expectedCount);
  await panel.locator(`[data-message-id="${ids[0]}"]`).waitFor();
  const metrics = await viewport.evaluate((element) => {
    element.scrollTop = 100;
    const style = getComputedStyle(element);
    return {
      top: element.scrollTop,
      overflow: element.scrollHeight > element.clientHeight,
      overflowY: style.overflowY,
    };
  });
  assert.equal(metrics.overflowY, 'auto', 'Debug messages are a scrollport');
  assert.equal(metrics.overflow, true, 'Loaded debug messages exceed the panel');
  assert.ok(metrics.top > 0, 'The debug list accepts a reading position');
  const top = metrics.top;
  const subscriptions = calls.filter((call) => call.method === 'subscription/subscribe').length;
  const newId = randomUUID();
  await rpcCall(api, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    message_id: newId,
    input: { content: [{ kind: 'text', text: 'New debug input' }] },
  });
  await panel.getByRole('button', { name: '消息有更新 · 查看最新', exact: true }).waitFor();
  assert.equal(
    await viewport.evaluate((element) => element.scrollTop),
    top,
    'New arrivals keep the reading position',
  );
  assert.ok(await node.evaluate((element) => element.isConnected));
  assert.ok(await pre.evaluate((element) => element.isConnected));
  assert.equal(
    calls.filter((call) => call.method === 'subscription/subscribe').length,
    subscriptions,
    'Session updates do not resubscribe',
  );
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  assert.equal(await viewport.evaluate((element) => element.scrollTop), top);
  // Navigate through the app so passive workspace state survives unmounting.
  await page.locator(`.session-row[data-session="${other}"]`).first().click();
  await page.locator(`.session-row[data-session="${session}"]`).first().click();
  await panel.getByText(`${expectedCount} 条已加载`, { exact: true }).waitFor();
  assert.equal(await viewport.evaluate((element) => element.scrollTop), top);
  assert.equal(await row.locator('.debug-message-heading').getAttribute('aria-expanded'), 'true');
  await panel.getByRole('button', { name: '消息有更新 · 查看最新', exact: true }).click();
  await panel.locator(`[data-message-id="${newId}"]`).waitFor();
  const fresh = await stopSession(api, session);
  await rpcCall(api, 'session/fork', {
    session_id: session,
    branch_id: randomUUID(),
    after_message_id: null,
    expected_revision: fresh.sessions.find((entry) => entry.id === session).revision,
  });
  await selectField(page, '调试分支范围', 'branch');
  await panel.getByText('暂无消息', { exact: true }).waitFor();
  await selectField(page, '调试分支范围', 'all');
  await panel.getByText('20 条已加载', { exact: true }).waitFor();
  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await page.evaluate((theme) => {
      document.documentElement.dataset.theme = theme;
      window.dispatchEvent(new Event('ash-theme-change'));
    }, theme);
    await page.screenshot({ path: `../tmp/ui-review/debug-${theme}.png` });
  }
  await page.setViewportSize({ width: 375, height: 812 });
  await page.locator('#toggle-agents').click();
  await panel.waitFor({ state: 'visible' });
  assert.ok(
    await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
    'No horizontal page overflow',
  );
  await page.screenshot({ path: '../tmp/ui-review/debug-mobile.png' });
  assert.deepEqual(errors, []);
  await checkToolDetails(browser, base);
  console.log(
    'Debug panel: paging, lazy details, stable nodes, updates, session binding, branch filters, tool details and mobile layout passed',
  );
} finally {
  await browser.close();
}

async function checkToolDetails(browser, base) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const project = { id: 'debug-project', directory: '/fixture/debug', name: 'Debug', archived: false };
  const session = makeSession('debug-session', project.id);
  const message = makeMessage(
    'debug-message',
    session.id,
    [
      toolPart({
        id: 'debug-tool',
        name: 'read',
        preview: toolPreview('Read file'),
        input: { path: 'debug.txt' },
        result: { kind: 'ok', text: 'Tool result contents', attachments: [] },
      }),
      ...Array.from({ length: 70 }, (_, index) => textPart(`debug-part-${index}`, `Process ${index}`)),
    ],
    { created_at: '2026-11-03T00:00:00Z' },
  );
  message.execution = {
    kind: 'running',
    started_at: '2026-11-03T00:00:00Z',
    usage: { input_tokens: 1, output_tokens: 0, generation_ms: 0 },
  };
  message.parts = message.parts.map((part, index) => ({
    ...part,
    durability: index === message.parts.length - 1 ? 'temporary' : 'confirmed',
  }));
  session.active_message_id = message.id;
  let serial = 0,
    detailAttempts = 0;
  let delayIndex = false,
    receiveIndex;
  const nextIndex = () =>
    new Promise((resolve) => {
      receiveIndex = resolve;
    });
  const indexedExecution = {
    ...message.execution,
    kind: 'finished',
    finished_at: message.created_at,
    result: { kind: 'yielded' },
  };
  const observations = new Map();
  const sockets = await mockRpc(page, (call, socket) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 11, instance_id: 'debug-fixture' };
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe':
        observations.set(String(serial + 1), { socket, scope: call.params.scope });
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope: call.params.scope,
            projects: [project],
            sessions: [session],
            branches: [makeBranch(session.id, message.id)],
            messages: call.params.scope.kind === 'session' ? [message] : [],
          },
        };
      case 'session/debugMessages': {
        const value = {
          messages: [
            {
              id: message.id,
              session_id: session.id,
              branch_id: message.branch_id,
              parent_id: null,
              state: { role: 'assistant', execution: indexedExecution },
              reply_to: null,
              created_at: message.created_at,
              preview: call.params.branch_id ? 'Current branch index' : 'All branch index',
            },
          ],
          before: null,
        };
        if (delayIndex) return new Promise((resolve) => receiveIndex({ resolve, value }));
        return value;
      }
      case 'session/detail':
        if (++detailAttempts === 1) throw new Error('Detail read failed');
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: { kind: 'message', range_id: 'debug-detail', message },
            },
          }),
        );
        return null;
      default:
        throw new Error(`Unexpected debug fixture RPC: ${call.method}`);
    }
  });
  await page.goto(`${base}/sessions/${session.id}`);
  await waitForApp(page);
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  const panel = page.getByRole('region', { name: '会话调试', exact: true });
  await panel.locator('.debug-message-heading').filter({ hasText: 'assistant · yielded' }).waitFor();
  assert.equal(detailAttempts, 0, 'A fresh index wins over an older cached running state');
  const processReads = sockets.calls.filter((call) => call.method === 'session/process').length;
  await panel.locator('.debug-message-heading').click();
  await panel.getByRole('alert').filter({ hasText: 'Detail read failed' }).waitFor();
  assert.equal(sockets.calls.filter((call) => call.method === 'session/process').length, processReads);
  await panel.getByRole('alert').getByRole('button', { name: '重试', exact: true }).click();
  await panel.getByRole('button', { name: '加载更早的过程', exact: true }).click();
  assert.equal(detailAttempts, 2, 'Retry repeats the failed detail read before reading process pages');
  await panel.locator('.debug-message-heading').filter({ hasText: 'assistant · running' }).waitFor();
  const tool = panel
    .locator('.debug-part')
    .filter({ has: page.locator('button.debug-part-heading', { hasText: '#0 tool' }) });
  await tool.locator(':scope > .debug-part-heading').click();
  const input = tool.getByRole('button', { name: '工具参数', exact: true });
  await input.click();
  await tool.locator('pre[aria-label="工具参数"]').filter({ hasText: 'debug.txt' }).waitFor();
  const resultReads = () => sockets.calls.filter((call) => call.method === 'session/toolResult').length;
  assert.equal(resultReads(), 0, 'Opening parameters does not load results');
  await tool.getByRole('button', { name: '工具结果', exact: true }).click();
  const result = tool.locator('pre[aria-label="工具结果"]');
  await result.filter({ hasText: 'Tool result contents' }).waitFor();
  assert.equal(resultReads(), 1);
  const node = await result.elementHandle();
  const selection = await result.evaluate((node) => {
    node.focus();
    const range = document.createRange();
    range.selectNodeContents(node);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    return selection.toString();
  });
  message.parts.at(-1).body.text += ' streamed';
  message.execution.usage.output_tokens = 1;
  for (const [id, { socket, scope }] of observations)
    if (scope.kind === 'session') sockets.emitMessage(socket, message, id);
  await panel.locator('pre[aria-label="消息元数据"]').filter({ hasText: '"output_tokens": 1' }).waitFor();
  assert.equal(
    await page.evaluate(() => getSelection().toString()),
    selection,
    'Streaming preserves the selected confirmed tool result',
  );
  assert.ok(await node.evaluate((node) => node.isConnected && document.activeElement === node));
  await page.evaluate(() => getSelection().removeAllRanges());
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  await result.filter({ hasText: 'Tool result contents' }).waitFor();
  assert.equal(resultReads(), 1, 'Confirmed results survive tab switches without another read');
  assert.ok(await node.evaluate((node) => node.isConnected));
  await panel.locator('.debug-message-heading').click();
  delayIndex = true;
  const oldRequest = nextIndex();
  await panel.getByRole('button', { name: '刷新调试消息', exact: true }).click();
  const stale = await oldRequest;
  const branchRequest = nextIndex();
  await selectField(page, '调试分支范围', 'branch');
  const current = await branchRequest;
  current.resolve(current.value);
  await panel.locator('.debug-preview').filter({ hasText: 'Current branch index' }).waitFor();
  stale.resolve(stale.value);
  // A later RPC proves the stale response has passed through the connection's ordered replies.
  await page.evaluate(async () => {
    const { rpc } = await import('/src/rpc.ts');
    await rpc.call('model/list', {});
  });
  assert.equal(await panel.locator('.debug-preview').textContent(), 'Current branch index');
  await page.close();
}
