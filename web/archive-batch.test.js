import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp } from 'node:fs/promises';
import { join } from 'node:path';
import { chromium } from 'playwright';
import { openSettings, rpcCall, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/ash-browser-'), 'Use an isolated browser fixture');
const call = (method, params) => rpcCall(api, method, params);
const createProject = async (name) =>
  call('project/create', { directory: await mkdtemp(join(directory, 'archive-batch-')), name });
const createSession = async (project) => {
  const id = randomUUID();
  await call('session/create', { project_id: project.id, session_id: id });
  return id;
};
const read = async (id) =>
  (await call('session/read', { session_id: id })).sessions.find((session) => session.id === id);
const project = await createProject('批量归档测试');
const other = await createSession(await createProject('其他项目'));
const ids = [];
for (let i = 0; i < 8; i++) ids.unshift(await createSession(project));
const [kept, anchor, ...below] = ids;
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const calls = [];
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
await page.routeWebSocket('**/rpc', (route) => {
  const server = route.connectToServer();
  route.onMessage((raw) => {
    calls.push(JSON.parse(String(raw)));
    server.send(raw);
  });
});
const group = page.locator(`[data-project-directory="${project.directory}"]`);
const row = (id) => group.locator(`.session-row[data-session="${id}"]`);
const menuItem = page.getByRole('menuitem', { name: '归档此会话及以下会话', exact: true });
const dialog = page.getByRole('alertdialog', { name: '批量归档会话' });
const confirm = dialog.getByRole('button', { name: '确认归档', exact: true });
const writes = () => calls.filter(({ method }) => method === 'session/archiveBatch');
const subscribeCount = () => calls.filter(({ method }) => method === 'subscription/subscribe').length;
async function openMenu(id, keyboard = false) {
  const target = row(id);
  await target.scrollIntoViewIfNeeded();
  if (keyboard) await target.focus();
  // The sidebar dismisses menus while scrolling; complete focus scrolling first.
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => resolve())));
  if (keyboard) await page.keyboard.press('Shift+F10');
  else await target.click({ button: 'right' });
  await menuItem.waitFor();
}
try {
  await page.goto(`${base}/sessions/${kept}`);
  await waitForApp(page);
  const input = page.locator('#message-input');
  await input.fill('keep this conversation');
  await input.press('Enter');
  const reply = page.getByText(/Fixture reply: keep this conversation/).first();
  await reply.waitFor();
  await input.fill('未发送的草稿');
  await row(anchor).waitFor();
  assert.equal(await row(ids.at(-1)).count(), 0, 'The last target is beyond the visible limit');
  await group.getByRole('button', { name: '更多会话' }).waitFor();

  // Use the existing menu/alert dialog in both themes and viewports.
  await page.emulateMedia({ reducedMotion: 'reduce' });
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    await page.setViewportSize(viewport);
    if (viewport.width === 375) await page.locator('#toggle-projects').click();
    for (const theme of ['light', 'dark']) {
      await page.evaluate(
        (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
        theme,
      );
      await openMenu(anchor, true);
      const menu = page.getByRole('menu', { name: '会话操作', exact: true });
      const bounds = await menu.boundingBox();
      assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= viewport.width + 1);
      await menuItem.click();
      await dialog.getByText(/将归档本项目的 7 个会话/).waitFor();
      assert.ok(
        await dialog
          .getByRole('button', { name: '取消', exact: true })
          .evaluate((node) => document.activeElement === node),
      );
      assert.ok(await dialog.evaluate((node) => node.scrollWidth <= node.clientWidth));
      await page.screenshot({
        path: new URL(`archive-batch-${viewport.width}-${theme}.png`, artifacts).pathname,
      });
      await page.keyboard.press('Escape');
      await dialog.waitFor({ state: 'hidden' });
      await page.waitForFunction((id) => document.activeElement?.dataset.session === id, anchor);
    }
  }
  await page.locator('.drawer-projects [data-close-drawer]').click();
  await page.locator('.drawer-projects').waitFor({ state: 'detached' });
  await page.setViewportSize({ width: 1440, height: 960 });
  assert.equal(writes().length, 0, 'Cancellation makes no write');

  await openMenu(anchor);
  await menuItem.click();
  await confirm.waitFor();
  const changed = below.at(-1);
  await call('session/rename', {
    session_id: changed,
    title: '同一批里有会话已更新',
    expected_revision: (await read(changed)).revision,
  });
  await confirm.click();
  await dialog
    .getByRole('alert')
    .getByText(/请关闭后重新选择归档范围/)
    .waitFor();
  assert.deepEqual(
    writes()[0].params.sessions.map(({ session_id }) => session_id),
    [anchor, ...below],
  );
  assert.equal(await confirm.isDisabled(), true);
  for (const id of ids) assert.equal((await read(id)).archived, false);
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  await dialog.waitFor({ state: 'hidden' });

  // Restore the seven-item suffix by choosing the first root after the current session.
  const children = group.locator('.session-list > .session-node > .row-menu-anchor .session-row');
  const firstTarget = await children.nth(1).getAttribute('data-session');
  assert.notEqual(firstTarget, kept);
  const inputNode = await input.elementHandle();
  const replyNode = await reply.elementHandle();
  const before = subscribeCount();
  await openMenu(firstTarget);
  await menuItem.click();
  await dialog.getByText(/将归档本项目的 7 个会话/).waitFor();
  await confirm.click();
  await dialog.waitFor({ state: 'hidden' });
  await row(firstTarget).waitFor({ state: 'detached' });
  assert.equal(writes().length, 2);
  assert.equal(subscribeCount(), before, 'Archiving other sessions does not resubscribe');
  assert.ok(await inputNode.evaluate((node) => node.isConnected));
  assert.ok(await replyNode.evaluate((node) => node.isConnected));
  assert.equal(await input.inputValue(), '未发送的草稿');
  assert.equal((await read(kept)).archived, false);
  assert.equal((await read(other)).archived, false);
  for (const id of [anchor, ...below]) assert.equal((await read(id)).archived, true);
  await openSettings(page, '归档会话');
  for (const id of [anchor, ...below])
    await page.locator(`.archived-session[data-session="${id}"]`).waitFor();
  await page
    .locator(`.archived-session[data-session="${anchor}"]`)
    .getByRole('button', { name: '取消归档' })
    .click();
  await page.locator(`.archived-session[data-session="${anchor}"]`).waitFor({ state: 'detached' });
  assert.equal((await read(anchor)).archived, false);
  assert.deepEqual(errors, []);
  console.log(
    'PASS archival suffix, cancellation, stale revisions, atomic persistence, draft continuity, themes and restoration',
  );
} finally {
  await browser.close();
}
