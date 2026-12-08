import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { makeTurnSession, mockTurnRpc, openSettings, turnFixture, waitForApp } from './test-helpers.js';
import { notifyChange } from './test-fixtures/rpc.js';

const server = await createServer({ server: { host: '127.0.0.1', port: 0, open: false } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage();
  const project = { id: 'archive-project', directory: '/fixture/archive', name: 'Archive', archived: false };
  const session = makeTurnSession('archived', project.id, { archived: true, title: '保留归档' });
  let gate = Promise.withResolvers();
  let readStarted = Promise.withResolvers();
  let fail = true;
  let rows = [session];
  let subscription;
  await mockTurnRpc(
    page,
    async (call, socket, state) => {
      if (call.method === 'subscription/subscribe') {
        state.seed(turnFixture(call.params.scope, [project], []));
        if (call.params.scope.kind === 'projects') subscription = { socket, scope: call.params.scope };
        return null;
      }
      if (call.method === 'subscription/unsubscribe') return null;
      if (call.method === 'terminal/list') return [];
      if (call.method === 'model/defaults') return { model: 'fixture/model', child_model: null };
      if (call.method === 'model/list') return { current: 'fixture/model', choices: [] };
      throw new Error(`Unexpected RPC: ${call.method}`);
    },
    {
      readMetadata: async (call, state) => {
        if (call.method !== 'session/archived') return state.read(call.method, call.params);
        readStarted.resolve();
        await gate.promise;
        if (fail) throw new Error('归档读取失败');
        return rows;
      },
    },
  );
  await page.route('**/api/**', async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/settings/extensions')
      return route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } });
    if (path === '/api/settings/skills') return route.fulfill({ json: [] });
    if (path === '/api/settings/models') return route.fulfill({ json: {} });
    return route.fulfill({ status: 404 });
  });
  await page.goto(server.resolvedUrls.local[0]);
  await waitForApp(page);
  await openSettings(page, '归档会话');
  const panel = page.getByRole('tabpanel', { name: '归档会话' });
  await readStarted.promise;
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  assert.equal(await panel.getByText('正在读取归档会话…').count(), 0);
  assert.equal(await panel.locator('[aria-busy="true"]').count(), 1);
  await panel.getByRole('status').waitFor();
  gate.resolve();
  await panel.getByRole('alert').waitFor();
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  fail = false;
  gate = Promise.withResolvers();
  readStarted = Promise.withResolvers();
  await panel.getByRole('button', { name: '重试' }).click();
  await readStarted.promise;
  assert.equal(await panel.getByText('暂无归档会话').count(), 0);
  gate.resolve();
  const row = panel.locator('.archived-session');
  await row.waitFor();
  const node = await row.elementHandle();
  // A same-target invalidation retains the row even if the subsequent read fails.
  gate = Promise.withResolvers();
  readStarted = Promise.withResolvers();
  fail = true;
  assert.ok(subscription);
  notifyChange(subscription.socket, subscription.scope, { kind: 'archives_changed' });
  await readStarted.promise;
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  gate.resolve();
  await panel.getByRole('alert').waitFor();
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  fail = false;
  rows = [];
  gate = Promise.withResolvers();
  readStarted = Promise.withResolvers();
  await panel.getByRole('button', { name: '重试' }).click();
  await readStarted.promise;
  assert.equal(await node.evaluate((el) => el.isConnected), true);
  gate.resolve();
  await panel.getByText('暂无归档会话').waitFor();
  assert.equal(await node.evaluate((el) => el.isConnected), false);
  await page.close();
  console.log('Archive loading, retry and retained refresh data passed');
} finally {
  await browser?.close();
  await server.close();
}
