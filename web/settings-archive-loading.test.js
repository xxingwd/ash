import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { openSettings } from './test-helpers.js';

const server = await createServer({ server: { host: '127.0.0.1', port: 0, open: false } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox', '--disable-background-networking'],
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, reducedMotion: 'reduce' });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'archive-project', directory: '/fixture/archive', name: 'Archive', archived: false };
  const archived = {
    id: 'archived',
    project_id: project.id,
    title: '保留归档',
    name: 'Archived',
    revision: '1',
  };
  const deleted = { ...archived, id: 'deleted', title: '待删除归档', revision: '7' };
  let request = Promise.withResolvers();
  const calls = [];
  let publish;
  let seq = 0;
  let catalogOpens = 0;
  await page.routeWebSocket('**/rpc', (socket) => {
    publish = (events) =>
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'watch.events',
          params: { watch_id: '1', seq: String(++seq), events },
        }),
      );
    socket.onMessage((raw) => {
      const call = JSON.parse(raw);
      const send = (fields) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, ...fields }));
      const reply = (result) => send({ result });
      const reject = (message) => send({ error: { code: -32000, message } });
      switch (call.method) {
        case 'initialize':
          return reply({ instance_id: 'archive-fixture', protocol_version: 25 });
        case 'watch/open':
          catalogOpens++;
          assert.deepEqual(call.params, { kind: 'catalog' });
          return reply({ watch_id: '1', seq: '0', bots: [], sessions: [], projects: [project] });
        case 'model/defaults':
          return reply({ model: 'fixture/model', child_model: null });
        case 'model/list':
          return reply({ current: 'fixture/model', choices: [] });
        case 'session/archived':
          return request.resolve({ params: call.params, reply, reject });
        case 'session/setArchived':
        case 'session/delete':
          calls.push({ method: call.method, params: call.params });
          return reply(null);
        default:
          assert.fail(`Unexpected RPC: ${call.method}`);
      }
    });
  });
  await page.route('**/api/**', async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/settings/extensions')
      return route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } });
    if (path === '/api/settings/skills') return route.fulfill({ json: [] });
    if (path === '/api/settings/models') return route.fulfill({ json: {} });
    if (path === '/api/profiles') return route.fulfill({ json: { profiles: [] } });
    return route.fulfill({ status: 404 });
  });
  await page.goto(server.resolvedUrls.local[0], { waitUntil: 'domcontentloaded', timeout: 30000 });
  await openSettings(page, '归档会话');
  const settings = page.getByRole('dialog', { name: '全局设置' });
  assert.deepEqual(await settings.getByRole('tab').allTextContents(), [
    '外观',
    '通知',
    '快捷键',
    '模型管理',
    'Profile',
    '扩展',
    '归档会话',
  ]);
  const panel = settings.getByRole('tabpanel', { name: '归档会话' });
  let reading = await request.promise;
  assert.deepEqual(reading.params, {});
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  assert.equal(await panel.getByText('正在读取归档会话…').count(), 0);
  assert.equal(await panel.locator('[aria-busy="true"]').count(), 1);
  await panel.getByRole('status').waitFor();
  reading.reject('归档读取失败');
  await panel.getByRole('alert').waitFor();
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  request = Promise.withResolvers();
  await panel.getByRole('button', { name: '重试' }).click();
  reading = await request.promise;
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  reading.reply({ sessions: [archived], next: '64' });
  const row = panel.locator('[data-session="archived"]');
  await row.waitFor();
  assert.equal(await row.locator('.archived-session-info span').textContent(), project.name);
  const node = await row.elementHandle();
  // Revisiting the tab revalidates without removing an already displayed row.
  request = Promise.withResolvers();
  await settings.getByRole('tab', { name: '外观' }).click();
  await settings.getByRole('tab', { name: '归档会话' }).click();
  reading = await request.promise;
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  reading.reject('归档读取失败');
  await panel.getByRole('alert').waitFor();
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  request = Promise.withResolvers();
  await panel.getByRole('button', { name: '重试' }).click();
  reading = await request.promise;
  reading.reply({ sessions: [{ ...archived, revision: '2' }], next: '64' });
  request = Promise.withResolvers();
  await panel.getByRole('button', { name: '继续查找' }).click();
  reading = await request.promise;
  assert.deepEqual(reading.params, { after: '64' });
  reading.reply({ sessions: [deleted], next: null });
  const deleteButton = panel.locator('[data-session="deleted"]').getByRole('button', { name: '永久删除' });
  await deleteButton.click();
  const confirmation = page.getByRole('alertdialog', { name: '永久删除会话' });
  await confirmation.getByRole('button', { name: '取消' }).click();
  await confirmation.waitFor({ state: 'hidden' });
  await page.waitForFunction(
    () => document.activeElement?.closest('[data-session]')?.getAttribute('data-session') === 'deleted',
  );
  assert.deepEqual(calls, []);
  // Simulate a remote commit while reloading two visible pages. The old reply
  // must not be installed, and a surviving row must keep its node and focus.
  const restoreButton = row.getByRole('button', { name: '取消归档' });
  const focused = await restoreButton.elementHandle();
  await restoreButton.focus();
  request = Promise.withResolvers();
  publish([{ type: 'archives.invalidated' }]);
  const obsolete = await request.promise;
  request = Promise.withResolvers();
  publish([{ type: 'archives.invalidated' }]);
  obsolete.reply({ sessions: [], next: null });
  reading = await request.promise;
  assert.deepEqual(reading.params, {});
  assert.equal(
    await focused.evaluate((button) => button === document.activeElement && button.isConnected),
    true,
  );
  const remote = { ...archived, id: 'remote', title: '另一窗口归档' };
  request = Promise.withResolvers();
  reading.reply({ sessions: [{ ...archived, revision: '2' }, remote], next: '64' });
  reading = await request.promise;
  assert.deepEqual(reading.params, { after: '64' });
  reading.reply({ sessions: [deleted], next: null });
  await panel.getByText(remote.title).waitFor();
  assert.equal(
    await focused.evaluate((button) => button === document.activeElement && button.isConnected),
    true,
  );
  request = Promise.withResolvers();
  publish([{ type: 'archives.invalidated' }]);
  reading = await request.promise;
  request = Promise.withResolvers();
  reading.reply({ sessions: [{ ...archived, revision: '2' }], next: '64' });
  reading = await request.promise;
  reading.reply({ sessions: [deleted], next: null });
  await panel.getByText(remote.title).waitFor({ state: 'detached' });
  assert.equal(catalogOpens, 1);
  await deleteButton.click();
  await confirmation.getByRole('button', { name: '永久删除' }).click();
  await deleteButton.waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.id === 'close-settings');
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  await row.getByRole('button', { name: '取消归档' }).click();
  await panel.getByText('暂无归档会话').waitFor();
  assert.equal(await node.evaluate((el) => el.isConnected), false);
  assert.deepEqual(calls, [
    { method: 'session/delete', params: { session_id: deleted.id, expected_revision: '7' } },
    {
      method: 'session/setArchived',
      params: { session_id: archived.id, archived: false, expected_revision: '2' },
    },
  ]);
  assert.deepEqual(errors, []);
  await page.close();
  console.log('Flat archive loading, retained rows, pagination and mutation controls passed');
} finally {
  await browser?.close();
  await server.close();
}
