import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnSnapshot, waitForApp } from './test-helpers.js';
import { notify } from './test-fixtures/rpc.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'observations', directory: '/fixture', name: 'Observations', archived: false };
const first = makeTurnSession('observation-first', project.id);
const second = makeTurnSession('observation-second', project.id);
const oldRead = Promise.withResolvers();
const releaseOldRead = Promise.withResolvers();
const retryStarted = Promise.withResolvers();
const releaseRetry = Promise.withResolvers();
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route('**/api/**', (route) => route.fulfill({ json: {} }));
  const watchers = new Map();
  let serial = 0;
  let attempts = 0;
  const traffic = await mockTurnRpc(page, async ({ method, params }, socket) => {
    switch (method) {
      case 'model/list':
        return { current: 'fixture/coding', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const { scope } = params;
        if (scope.session_id === second.id) {
          if (++attempts === 1)
            throw Object.assign(new Error('Fixture snapshot unavailable'), { kind: 'StorageUnavailable' });
          retryStarted.resolve();
          await releaseRetry.promise;
        }
        const subscription_id = String(++serial);
        if (scope.kind === 'session') watchers.set(scope.session_id, { socket, subscription_id });
        const text = scope.session_id === first.id ? 'First body' : 'Second body';
        return { subscription_id, snapshot: turnSnapshot(scope, [project], [first, second], text) };
      }
      case 'session/queue':
        if (params.branch_id === first.selected_branch_id) {
          oldRead.resolve();
          await releaseOldRead.promise;
        }
        throw Object.assign(new Error('Fixture queue unavailable'), { kind: 'StorageUnavailable' });
      default:
        throw new Error(`Unexpected RPC ${method}`);
    }
  });
  const queueChanged = (session_id) => {
    const { socket, subscription_id } = watchers.get(session_id);
    notify(socket, 'event', { subscription_id, event: { kind: 'queue_changed', session_id } });
  };
  await page.goto(`${base}/sessions/${first.id}`);
  await waitForApp(page);
  await page.getByText('First body', { exact: true }).waitFor();
  queueChanged(first.id);
  // Verify the old read is on the wire before switching panes.
  await page.waitForFunction(() => document.querySelector('.conversation-pane')?.dataset.ready === 'true');
  await Promise.race([oldRead.promise, page.waitForEvent('close', { timeout: 6000 })]);
  await page.locator(`[data-sidebar-projects] .session-row[data-session="${second.id}"]`).click();

  const busy = page.getByText('正在加载会话…', { exact: true });
  const failure = page.getByRole('alert').filter({ hasText: '会话加载失败：Fixture snapshot unavailable' });
  const notice = page.locator('#notice-text');
  await failure.waitFor();
  assert.equal(await busy.count(), 0, 'Failed snapshot is not still loading');
  assert.equal(await notice.textContent(), '', 'An old observation release does not reach the new pane');
  assert.equal(attempts, 1, 'The pane does not repeat a failed prefetch before an explicit retry');
  const composer = page.locator('#message-input');
  await composer.fill('Unsent during a failed read');
  const input = await composer.elementHandle();
  await failure.getByRole('button', { name: '重试', exact: true }).press('Enter');
  await retryStarted.promise;
  await busy.waitFor();
  assert.equal(await failure.count(), 0);
  releaseOldRead.resolve();
  releaseRetry.resolve();
  await page.getByText('Second body', { exact: true }).waitFor();
  assert.equal(await notice.textContent(), '', 'A late old queue error remains silent');
  assert.equal(await composer.inputValue(), 'Unsent during a failed read');
  assert.ok(await input.evaluate((node) => node === document.querySelector('#message-input')));
  assert.equal(attempts, 2);
  assert.equal(traffic.size, 1, 'Retry uses the existing socket');

  queueChanged(second.id);
  await notice.filter({ hasText: 'Fixture queue unavailable' }).waitFor({ state: 'visible' });
  assert.deepEqual(errors, []);
  console.log('PASS stale reads stay silent; a failed baseline stops loading and retries in place');
} finally {
  releaseOldRead.resolve();
  releaseRetry.resolve();
  await browser.close();
}
