import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { waitForApp, rpcCall, clickNewSession } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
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
  const paragraph = page.getByText('Fixture reply: reconnect queue', { exact: true });
  await paragraph.waitFor();
  await page.locator('#composer[data-phase="idle"]').waitFor();
  session = await page.locator('.session-row.selected').first().getAttribute('data-session');
  const snapshot = await rpcCall(base, 'session/read', { session_id: session });
  const branch = snapshot.sessions.find((view) => view.id === session).selected_branch_id;
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    message_id: crypto.randomUUID(),
    input: { content: [{ kind: 'text', text: 'hold' }] },
  });
  await page.locator('#composer[data-phase="running"]').waitFor();
  const queued = crypto.randomUUID();
  await rpcCall(base, 'session/send', {
    mode: 'followup',
    branch_id: branch,
    message_id: queued,
    input: { content: [{ kind: 'text', text: 'withdraw while offline' }] },
  });
  const row = page.locator(`[data-pending-entry="${queued}"]`);
  await row.waitFor();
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
  await rpcCall(base, 'session/withdraw', { session_id: session, message_id: queued });
  const server = await rpcCall(base, 'session/read', { session_id: session });
  assert.ok(!server.messages.some((message) => message.id === queued));
  assert.equal(await row.count(), 1, 'The disconnected client has not received withdrawal');
  offline = false;
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await row.waitFor({ state: 'detached' });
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
