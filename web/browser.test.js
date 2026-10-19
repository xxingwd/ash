import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { waitForApp, rpcCall } from './test-helpers.js';
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const page = await context.newPage(),
  errors = [],
  obsolete = [];
context.on('page', (p) => p.on('pageerror', (e) => errors.push(e.message)));
page.on('pageerror', (e) => errors.push(e.message));
context.on('request', (r) => {
  if (/\/api\/(sessions|projects)(\/|\?|$)/.test(r.url())) obsolete.push(r.url());
});
const until = (fn) => page.waitForFunction(fn);
async function clickUserAction(name) {
  const message = page
    .locator('.conversation-step[data-step="input"]')
    .filter({ has: page.locator(`button[aria-label="${name}"]`) });
  const button = message.last().locator(`button[aria-label="${name}"]`);
  await button.waitFor({ state: 'attached' });
  await message.last().hover();
  await message.last().getByRole('button', { name, exact: true }).click();
}
try {
  await page.goto(base);
  await waitForApp(page);
  await page.locator('.new-session').first().click();
  await page.locator('#message-input').fill('durable browser draft');
  await page.reload();
  await waitForApp(page);
  assert.equal(await page.locator('#message-input').inputValue(), 'durable browser draft');
  await page.locator('#message-input').press('Enter');
  await page.getByText('Fixture reply: durable browser draft', { exact: true }).waitFor();
  const id = await page.locator('.session-row.selected').getAttribute('data-session');
  assert.ok(id);
  const sibling = await context.newPage();
  await sibling.goto(base);
  await waitForApp(sibling);
  await sibling.locator('#message-input').fill('same body');
  await sibling.locator('#message-input').press('Enter');
  await page.getByText('Fixture reply: same body', { exact: true }).waitFor();
  await page.locator('#message-input').fill('same body');
  await page.locator('#message-input').press('Enter');
  await until(
    () =>
      [...document.querySelectorAll('.conversation-step[data-step="text"] .markdown p')].filter(
        (n) => n.textContent === 'Fixture reply: same body',
      ).length === 2,
  );
  await sibling.waitForFunction(
    () =>
      [...document.querySelectorAll('.conversation-step[data-step="text"] .markdown p')].filter(
        (n) => n.textContent === 'Fixture reply: same body',
      ).length === 2,
  );
  await page.locator('#message-input').fill('hold');
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('#send')?.dataset.action === 'stop');
  await page.locator('#message-input').fill('withdraw me');
  await page.locator('#message-input').press('Enter');
  await page.getByRole('region', { name: '待执行消息', exact: true }).getByRole('button', { name: '取消待执行消息', exact: true }).click();
  await page.getByRole('region', { name: '待执行消息', exact: true }).waitFor({ state: 'detached' });
  assert.equal(await page.locator('#message-input').inputValue(), '', 'Cancelling queued input leaves the editor unchanged');
  await page.locator('#message-input').fill('survive stop');
  await page.locator('#message-input').press('Enter');
  await page.setViewportSize({ width: 320, height: 812 });
  await page.locator('#message-input').fill('keep this draft');
  await page.getByRole('button', { name: '添加到执行队列', exact: true }).waitFor();
  await page
    .locator('.model-trigger > span')
    .evaluate((node) => (node.textContent = 'A very long provider and model display name'));
  assert.ok(
    await page.locator('#send').evaluate((node) => node.getBoundingClientRect().right <= innerWidth),
    'Send and stop fit alongside a long model name on mobile',
  );
  await page.getByRole('button', { name: '停止执行', exact: true }).click();
  await until(() => document.querySelector('#composer')?.dataset.phase === 'idle');
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'keep this draft',
    'Stopping remains available while typing and preserves the draft',
  );
  await page.setViewportSize({ width: 1440, height: 960 });
  const stoppedSnapshot = await rpcCall(base, 'session/read', { session_id: id });
  const stopped = stoppedSnapshot.sessions.find((s) => s.id === id);
  assert.equal(stopped.queued, 1);
  assert.equal(stopped.active_turn, null);
  assert.equal(stopped.dispatch_enabled, false);
  await page.reload();
  await waitForApp(page);
  assert.equal(
    (await rpcCall(base, 'session/read', { session_id: id })).sessions.find((s) => s.id === id).queued,
    1,
  );
  assert.equal(
    await page.locator('#message-input').inputValue(),
    'keep this draft',
    'A stopped draft survives reload',
  );
  await page.locator('#message-input').fill('');
  await page.getByRole('button', { name: '继续待执行输入', exact: true }).click();
  await page.getByText('Fixture reply: survive stop', { exact: true }).waitFor();
  await until(() => document.querySelector('#composer')?.dataset.phase === 'idle');
  const original = await rpcCall(base, 'session/read', { session_id: id });
  await clickUserAction('撤回输入');
  await page.waitForFunction(
    (source) => document.querySelector('.session-row.selected')?.getAttribute('data-session') !== source,
    id,
  );
  await page.waitForFunction(() => document.querySelector('#message-input')?.value === 'survive stop');
  const branch = await page.locator('.session-row.selected').getAttribute('data-session');
  assert.notEqual(branch, id);
  const fork = await rpcCall(base, 'session/read', { session_id: branch });
  assert.equal(fork.sessions.find((s) => s.id === branch).origin.session_id, id);
  assert.equal(fork.sessions.find((s) => s.id === branch).dispatch_enabled, false);
  assert.deepEqual(
    (await rpcCall(base, 'session/read', { session_id: id })).entries,
    original.entries,
    'Source including the tail survives fork',
  );
  const duplicate = crypto.randomUUID();
  await rpcCall(base, 'session/copy', { source_session_id: id, session_id: duplicate });
  const copy = await rpcCall(base, 'session/read', { session_id: duplicate });
  assert.equal(copy.entries.length, original.entries.length);
  assert.ok(copy.entries.every((e) => !original.entries.some((o) => o.id === e.id)));
  await page.locator('#message-input').press('Enter');
  await page.getByText('Fixture reply: survive stop', { exact: true }).waitFor();
  assert.deepEqual((await rpcCall(base, 'session/read', { session_id: id })).entries, original.entries);
  await sibling.close();
  assert.deepEqual(obsolete, []);
  assert.deepEqual(errors, []);
  console.log(
    'Real SQLite + WebSocket: durable drafts, multiple clients, identical-body identities, withdraw, stop barrier, pending recovery, explicit resume, Copy/Fork, independent continuation and source preservation pass',
  );
} finally {
  await browser.close();
}
