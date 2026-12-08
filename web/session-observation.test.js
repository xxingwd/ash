import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp } from './test-helpers.js';
import { notifyChange, FixtureMetadata } from './test-fixtures/rpc.js';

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
  let attempts = 0;
  let failSecondQueue = false;
  const metadata = new FixtureMetadata();
  metadata.seed(
    turnFixture({ kind: 'session', session_id: second.id }, [project], [first, second], 'Second body'),
  );
  const traffic = await mockTurnRpc(
    page,
    async ({ method, params }, socket, rpcState) => {
      switch (method) {
        case 'model/list':
          return { current: 'fixture/coding', choices: [] };
        case 'subscription/unsubscribe':
          await page.evaluate((id) => {
            (window.__fixtureUnsubscribed ??= []).push(id);
          }, JSON.stringify(params.scope));
          return null;
        case 'subscription/subscribe': {
          const { scope } = params;
          if (scope.session_id === second.id) {
            if (++attempts === 1)
              throw Object.assign(new Error('Fixture snapshot unavailable'), { kind: 'StorageUnavailable' });
            retryStarted.resolve();
            await releaseRetry.promise;
          }
          const scopeKey = JSON.stringify(scope);
          if (scope.kind === 'session') watchers.set(scope.session_id, { socket, scopeKey });
          const text = scope.session_id === first.id ? 'First body' : 'Second body';
          rpcState.seed(turnFixture(scope, [project], [first, second], text));
          return null;
        }
        case 'session/queue':
          if (params.branch_id === first.selected_branch_id) {
            oldRead.resolve();
            await releaseOldRead.promise;
          }
          if (params.branch_id === second.selected_branch_id && !failSecondQueue)
            return { branch_id: params.branch_id, after: null, turns: [], items: [], next: null };
          throw Object.assign(new Error('Fixture queue unavailable'), { kind: 'StorageUnavailable' });
        default:
          throw new Error(`Unexpected RPC ${method}`);
      }
    },
    { queue: true, metadata },
  );
  const queueChanged = (session_id) => {
    const { socket, scopeKey } = watchers.get(session_id);
    notifyChange(socket, scopeKey, { kind: 'queue_changed', session_id });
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
  await page.getByText('Second body', { exact: true }).waitFor();
  assert.equal(await composer.inputValue(), 'Unsent during a failed read');
  assert.equal(await failure.count(), 0);
  assert.equal(
    await page.evaluate(
      (id) => window.__fixtureUnsubscribed?.includes(id) ?? false,
      watchers.get(first.id).scopeKey,
    ),
    false,
    'The loaded first transcript retains its observation while detached',
  );
  releaseOldRead.resolve();
  releaseRetry.resolve();
  await page.getByText('Second body', { exact: true }).waitFor();
  assert.equal(await notice.textContent(), '', 'A late old queue error remains silent');
  assert.equal(await composer.inputValue(), 'Unsent during a failed read');
  assert.ok(await input.evaluate((node) => node === document.querySelector('#message-input')));
  assert.equal(attempts, 2);
  assert.equal(traffic.size, 1, 'Retry uses the existing socket');

  failSecondQueue = true;
  queueChanged(second.id);
  await notice.filter({ hasText: 'Fixture queue unavailable' }).waitFor({ state: 'visible' });
  assert.deepEqual(errors, []);
  console.log('PASS stale reads stay silent; a failed baseline stops loading and retries in place');
} finally {
  releaseOldRead.resolve();
  releaseRetry.resolve();
  await browser.close();
}
