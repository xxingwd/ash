import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { waitForApp, rpcCall, clickNewSession, mockRpc } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
if (process.argv.includes('--mock')) {
  try {
    await checkRetryScheduling(browser);
  } finally {
    await browser.close();
  }
  process.exit(0);
}
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [],
  calls = [];
let offline = false,
  disconnect;
page.on('pageerror', (error) => errors.push(error.message));
await page.routeWebSocket('**/rpc', (route) => {
  if (offline) {
    void route.close();
    return;
  }
  const server = route.connectToServer();
  disconnect = async () => {
    await route.close();
    await server.close();
  };
  route.onMessage((raw) => {
    const request = JSON.parse(String(raw));
    for (const call of Array.isArray(request) ? request : [request]) calls.push(call.method);
    server.send(raw);
  });
  route.onClose((code, reason) => {
    void server.close({ code, reason });
  });
});
let session;
try {
  await page.goto(base);
  await waitForApp(page);
  await clickNewSession(page);
  await page.locator('#message-input').fill('reconnect queue');
  await page.locator('#message-input').press('Enter');
  const paragraph = page
    .locator('#conversation')
    .getByText('Fixture reply: reconnect queue 😀', { exact: true });
  await paragraph.waitFor();
  await page.locator('#composer[data-phase="idle"]').waitFor();
  session = await page.locator('.session-row.selected').first().getAttribute('data-session');
  const snapshot = await rpcCall(base, 'session/read', { session_id: session });
  const branch = snapshot.sessions.find((view) => view.id === session).selected_branch_id;
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    input_item_id: crypto.randomUUID(),
    input: { content: [{ kind: 'text', text: 'hold' }] },
  });
  await page.locator('#composer[data-phase="running"]').waitFor();
  const queued = crypto.randomUUID();
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    input_item_id: queued,
    input: { content: [{ kind: 'text', text: 'withdraw while offline' }] },
  });
  const kept = crypto.randomUUID();
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    input_item_id: kept,
    input: { content: [{ kind: 'text', text: 'keep while offline' }] },
  });
  const row = page.locator(`[data-pending-entry="${queued}"]`);
  const keptRow = page.locator(`[data-pending-entry="${kept}"]`);
  await row.waitFor();
  await keptRow.waitFor();
  const beforeWithdrawal = await rpcCall(base, 'session/read', { session_id: session });
  assert.ok(
    beforeWithdrawal.items.some(({ id }) => id === queued) &&
      beforeWithdrawal.items.some(({ id }) => id === kept),
    'Both queue entries are persisted',
  );
  await page.locator('#message-input').fill('keep my draft');
  await paragraph.evaluate((node) => {
    const removed = [];
    const observer = new MutationObserver((records) => {
      for (const record of records)
        for (const gone of record.removedNodes) if (gone === node || gone.contains(node)) removed.push(gone);
    });
    observer.observe(document.getElementById('conversation'), { childList: true, subtree: true });
    const range = document.createRange();
    range.selectNodeContents(node);
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    window.reconnectView = { node, removed, observer, selected: selection.toString() };
  });
  const before = calls.length;
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  offline = true;
  await disconnect();
  await page.waitForFunction(() => document.querySelector('#composer button[type=submit]').disabled);
  assert.equal(
    await page.locator('#message-input').isEnabled(),
    true,
    'Draft editing remains available offline',
  );
  await row.waitFor({ state: 'detached' });
  await keptRow.waitFor({ state: 'detached' });
  await rpcCall(base, 'session/withdraw', { session_id: session, input_item_id: queued });
  const server = await rpcCall(base, 'session/read', { session_id: session });
  assert.ok(
    !server.items.some(({ id }) => id === queued),
    'The server no longer returns the withdrawn entry',
  );
  assert.ok(
    server.items.some(({ id }) => id === kept),
    'The other queue entry remains on the server',
  );
  offline = false;
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await keptRow.waitFor();
  assert.equal(await row.count(), 0, 'Reconnect restores only the remaining queue entry');
  assert.equal(await page.locator('#message-input').inputValue(), 'keep my draft');
  assert.ok(
    await page.evaluate(() => {
      const view = window.reconnectView;
      view.observer.disconnect();
      return (
        view.node.isConnected &&
        view.removed.length === 0 &&
        window.getSelection().toString() === view.selected
      );
    }),
    'Snapshot recovery preserves the transcript and selection',
  );
  assert.equal(calls.slice(before).filter((method) => method === 'initialize').length, 1);
  assert.ok(!calls.slice(before).some((method) => ['session/send', 'session/resume'].includes(method)));
  assert.deepEqual(errors, []);
  console.log(
    'Reconnect removes inputs withdrawn by another client while preserving transcript, selection and draft',
  );
} finally {
  if (session) await rpcCall(base, 'session/stop', { root_id: session });
  await browser.close();
}

// Use real browser WebSocket events and the production controller, with a controlled RPC peer.
async function checkRetryScheduling(browser) {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.clock.install();
  let sequence = 0;
  let restored = Promise.withResolvers();
  const sockets = await mockRpc(page, ({ method, params }) => {
    if (method === 'initialize') return { protocol_version: 16, instance_id: 'retry-schedule-fixture' };
    if (method === 'subscription/subscribe')
      return {
        subscription_id: String(++sequence),
        snapshot: { scope: params.scope, projects: [], sessions: [], branches: [], turns: [], items: [] },
      };
    if (method === 'model/list') {
      restored.resolve();
      return { current: null, choices: [] };
    }
    throw new Error(`Unexpected retry RPC: ${method}`);
  });
  await page.goto(base);
  await waitForApp(page);
  await restored.promise;
  await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 250);
  await page.evaluate(() => {
    window.reconnectSockets = 0;
    window.WebSocket = class extends WebSocket {
      constructor(url, protocols) {
        super(url, protocols);
        if (new URL(url, location.href).pathname === '/rpc') window.reconnectSockets++;
      }
    };
  });
  for (const trigger of ['visibility', 'refresh']) {
    const previous = await page.evaluate(() => window.reconnectSockets);
    restored = Promise.withResolvers();
    await page.evaluate(() => {
      const schedule = window.setTimeout;
      window.retryScheduled = new Promise((resolve) => {
        window.setTimeout = (callback, delay, ...args) => {
          const id = schedule(callback, delay, ...args);
          if (delay === 1000) {
            window.setTimeout = schedule;
            resolve();
          }
          return id;
        };
      });
    });
    assert.equal(sockets.size, 1);
    await [...sockets][0].close();
    await page.evaluate(() => window.retryScheduled);
    if (trigger === 'visibility') {
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    } else {
      await page.evaluate(async () => {
        const { actions } = await import('/src/actions.ts');
        await actions.refresh();
      });
    }
    await restored.promise;
    await page.clock.runFor(1250);
    assert.equal(
      await page.evaluate(() => window.reconnectSockets),
      previous + 1,
      `${trigger} cancels the scheduled reconnect of an already recovered socket`,
    );
    assert.equal(sockets.size, 1);
  }
  assert.deepEqual(errors, []);
  console.log('Browser reconnect: visibility and manual refresh retire the old retry timer');
}
