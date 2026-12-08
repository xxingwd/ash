import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { botRestView, makeTurnSession, selectField } from './test-helpers.js';

const workspace = { id: 'hidden', directory: '/fixture/bot', name: 'Bot workspace', archived: false };
const web = makeTurnSession('web', workspace.id, { title: 'Web chat', bot_enabled: true });
const external = makeTurnSession('external', workspace.id, { title: '林小雨', bot_enabled: true });
const automatic = makeTurnSession('private', workspace.id, { title: '陈明', bot_enabled: true });
const automaticThread = { session_id: automatic.id, channel_id: 'private-channel', name: automatic.title };
const configuration = {
  name: 'Multi-session Bot',
  model: null,
  profile: {
    description: 'Support assistant',
    instructions: 'Answer project questions.',
    tools: ['read'],
    skills: [],
    mcp_servers: [],
  },
  allowed_projects: [],
  enabled: true,
};
const report = botRestView({
  session: web,
  workspace,
  configuration,
  threads: [{ session_id: external.id, channel_id: 'external-private-channel', name: external.title }],
});
const channel = (id, owner, conversation) => ({
  id,
  name: id,
  bot_id: owner,
  transport: { kind: 'feishu', app_id: 'fixture-app' },
  conversation,
});
const channels = [
  {
    ...channel('external-private-channel', external.id, 'c2c:fixture-existing-user'),
    transport: { kind: 'qq', app_id: 'fixture-existing-qq' },
  },
];
const delivery = (channel_id, text) => ({
  id: channel_id,
  channel_id,
  input_id: 'input',
  external_id: 'receipt-external-id',
  conversation: 'c2c:fixture-existing-user',
  text,
  state: 'sent',
  attempts: 1,
  receipt: null,
  error: null,
});
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: { ignored: '**/*' } },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  const calls = [];
  const accountPath = `/api/bots/${web.id}/accounts`;
  const account = { transport: { kind: 'feishu', app_id: 'fixture-app' }, credential_saved: true };
  const qq = { kind: 'qq', app_id: 'fixture-qq' };
  const loginPath = `/api/bots/${web.id}/weixin-login`;
  const loginId = 'fixture-login';
  const loginStatusPath = `${loginPath}/${loginId}`;
  const weixin = {
    transport: { kind: 'weixin', bot_id: 'fixture-weixin' },
    credential_saved: true,
  };
  let qrStatus = 'waiting';
  let accounts = [];
  const accountWrites = [];
  let publishAutomatic;
  let rejectEnable = true;
  let deleted = false;
  let deliveryStarted;
  const deliveryRequest = new Promise((resolve) => (deliveryStarted = resolve));
  let releaseDelivery;
  const deliveryGate = new Promise((resolve) => (releaseDelivery = resolve));
  let firstDelivery = true;
  page.on('pageerror', (error) => errors.push(error.message));
  const sessions = () =>
    deleted
      ? [web, automatic]
      : report.threads.some((thread) => thread.session_id === automatic.id)
        ? [web, external, automatic]
        : [web, external];
  const readMetadata = (method, params) => {
    switch (method) {
      case 'project/list':
        return [];
      case 'project/sessions':
        return sessions();
      case 'session/read':
        return sessions().find((session) => session.id === params.session_id);
      case 'session/collaboration':
        return sessions().filter((session) => session.id === params.session_id);
      case 'session/branches': {
        const session = sessions().find((value) => value.id === params.session_id);
        return [{ id: session.selected_branch_id, session_id: session.id, fork: null, head: null }];
      }
    }
  };
  await page.routeWebSocket('**/rpc', (socket) => {
    const scopes = new Map();
    const send = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...value }));
    publishAutomatic = () => {
      report.threads.push(automaticThread);
      channels.push(channel(automaticThread.channel_id, automatic.id, 'private-chat'));
      for (const scope of scopes.values())
        if (scope.kind === 'project')
          send({
            method: 'event',
            params: { scope, event: { kind: 'sessions_changed', project_id: workspace.id } },
          });
    };
    socket.onMessage((message) => {
      const { id, method, params } = JSON.parse(String(message));
      if (method === 'session/history') {
        send({
          id,
          result: {
            range: {
              branch_id: params.branch_id,
              visible_cursor: null,
              visible_ends: [],
              messages_complete: true,
              turn_ids: [],
              before: null,
              after: null,
            },
            turns: [],
            items: [],
          },
        });
        return;
      }
      if (method === 'session/queue') {
        send({
          id,
          result: {
            branch_id: params.branch_id,
            after: params.after ?? null,
            turns: [],
            items: [],
            next: null,
          },
        });
        return;
      }
      if (method === 'subscription/subscribe') {
        scopes.set(JSON.stringify(params.scope), params.scope);
        send({ id, result: null });
        return;
      }
      if (method === 'subscription/unsubscribe') scopes.delete(JSON.stringify(params.scope));
      if (method === 'project/read') {
        send({ id, error: { code: -32000, message: 'Project is hidden', data: { kind: 'NotFound' } } });
        return;
      }
      if (
        [
          'project/list',
          'project/read',
          'project/sessions',
          'session/read',
          'session/collaboration',
          'session/branches',
        ].includes(method)
      ) {
        send({ id, result: readMetadata(method, params) });
        return;
      }
      if (method === 'session/delete') {
        assert.deepEqual(params, { session_id: external.id, expected_revision: external.revision });
        deleted = true;
        report.threads = report.threads.filter((thread) => thread.session_id !== external.id);
        for (const scope of scopes.values())
          if (scope.kind === 'project' || (scope.kind === 'session' && scope.session_id === external.id))
            send({
              method: 'event',
              params: { scope, event: { kind: 'session_deleted', session_id: external.id } },
            });
      }
      const result =
        method === 'initialize'
          ? { instance_id: 'bot-sessions', protocol_version: 22 }
          : method === 'terminal/list'
            ? []
            : method === 'model/list'
              ? { current: 'fixture/coding', choices: [] }
              : null;
      send({ id, result });
    });
  });
  await page.route('**/api/**', async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const method = request.method();
    calls.push([method, path]);
    if (path === `/api/bots/${web.id}` && method === 'PUT') {
      const { config } = request.postDataJSON();
      assert.deepEqual(config, {
        name: 'Renamed Bot',
        model: null,
        allowed_projects: [],
        enabled: true,
      });
      report.configuration = { ...config, profile: configuration.profile };
      report.session.revision++;
      return route.fulfill({ json: report });
    }
    if (path === '/api/bots') return route.fulfill({ json: { bots: [report] } });
    if (
      [
        `/api/bot-sessions/${external.id}/bot`,
        `/api/bot-sessions/${automatic.id}/bot`,
        `/api/bots/${web.id}`,
      ].includes(path)
    )
      return route.fulfill({ json: report });
    if (path === '/api/channels') {
      assert.equal(method, 'GET');
      return route.fulfill({ json: channels });
    }
    if (path === `/api/bots/${external.id}/deliveries`) {
      if (new URL(request.url()).searchParams.get('state') === 'failed')
        return route.fulfill({ status: 500, json: { error: 'Fixture delivery read failed' } });
      if (firstDelivery) {
        firstDelivery = false;
        deliveryStarted();
        await deliveryGate;
      }
      return route.fulfill({
        json: {
          items: [
            delivery('external-private-channel', 'Correct external delivery'),
            delivery('another-channel', 'Never show me'),
          ],
          next: null,
        },
      });
    }
    if (path === `/api/bots/${automatic.id}/deliveries`)
      return route.fulfill({ json: { items: [], next: null } });
    if (path === loginPath && method === 'POST') {
      return route.fulfill({ json: { id: loginId, qr_url: 'https://qr-fixture.invalid/weixin-login' } });
    }
    if (path === loginStatusPath) {
      if (method === 'DELETE') return route.fulfill({ status: 204 });
      if (qrStatus === 'confirmed') {
        accounts = [weixin, ...accounts];
        return route.fulfill({ json: { status: qrStatus, account: weixin } });
      }
      return route.fulfill({ json: { status: qrStatus } });
    }
    if (path === accountPath && method === 'GET') return route.fulfill({ json: { accounts } });
    if (path === accountPath && method === 'POST') {
      const { credential, transport } = request.postDataJSON();
      accountWrites.push(request.postDataJSON());
      if (transport.kind === 'qq') {
        assert.deepEqual(transport, qq);
        accounts = [{ transport, credential_saved: true }];
        return route.fulfill({ json: accounts[0] });
      }
      assert.deepEqual(transport, account.transport);
      assert.equal(credential, accounts.length ? undefined : 'fixture-secret');
      if (rejectEnable) {
        rejectEnable = false;
        return route.fulfill({ status: 409, json: { error: '账号已由另一 Bot 启用' } });
      }
      accounts = [account];
      return route.fulfill({ json: accounts[0] });
    }
    if (
      [
        `${accountPath}/feishu%3Afixture-app`,
        `${accountPath}/qq%3Afixture-qq`,
        `${accountPath}/weixin%3Afixture-weixin`,
      ].includes(path) &&
      method === 'DELETE'
    ) {
      accounts = [];
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ status: 404, json: { error: 'unhandled fixture route' } });
  });

  await page.goto(`${server.resolvedUrls.local[0]}sessions/${external.id}`);
  await page.getByRole('heading', { name: external.title }).waitFor();
  const externalRow = page.locator(`[data-bot-session="${external.id}"]`);
  await externalRow.getByText(external.title, { exact: true }).waitFor();
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  const externalInfo = page.getByRole('region', { name: '外部会话详情', exact: true });
  await externalInfo.getByRole('heading', { name: external.title, exact: true }).waitFor();
  assert.ok(calls.some(([, path]) => path === `/api/bot-sessions/${external.id}/bot`));
  assert.equal(await page.locator('.composer').count(), 0);
  assert.equal(await externalRow.getAttribute('aria-current'), 'true');
  await externalInfo.getByText('c2c:fixture-existing-user', { exact: true }).waitFor();
  await deliveryRequest;
  const deliveries = page.getByRole('region', { name: '投递记录', exact: true });
  assert.equal(await deliveries.getByText('还没有投递记录。').count(), 0, 'pending is not an empty result');
  assert.equal(
    await deliveries.getByText('正在加载投递记录…').count(),
    0,
    'fast loading is initially silent',
  );
  await deliveries.getByText('正在加载投递记录…').waitFor();
  assert.equal(
    await deliveries.getByText('还没有投递记录。').count(),
    0,
    'slow loading is not an empty result',
  );
  assert.equal(await deliveries.getByRole('button', { name: '刷新投递记录' }).isDisabled(), true);
  releaseDelivery();
  await externalInfo.getByText('Correct external delivery', { exact: true }).waitFor();
  await selectField(page, '投递状态', 'failed');
  await deliveries.getByRole('alert').waitFor();
  assert.equal(
    await deliveries.getByText('还没有投递记录。').count(),
    0,
    'failed reads are not empty results',
  );
  await selectField(page, '投递状态', '');
  await externalInfo.getByText('Correct external delivery', { exact: true }).waitFor();
  await externalInfo.getByText('尚未收到', { exact: true }).waitFor();
  assert.equal(await page.getByText('Never show me', { exact: true }).count(), 0);
  assert.equal(await externalInfo.getByRole('button', { name: /频道账号/ }).count(), 0);

  const externalNode = await externalRow.elementHandle();
  await page.getByRole('button', { name: '网页', exact: true }).click();
  await page.waitForURL(`**/sessions/${web.id}`);
  await page.locator('.composer').waitFor();
  const summary = page.getByRole('region', { name: 'Bot Profile', exact: true });
  await summary.getByText('Support assistant', { exact: true }).waitFor();
  await summary.getByText('Answer project questions.', { exact: true }).waitFor();
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  const editor = page.getByRole('dialog', { name: '编辑 Bot', exact: true });
  await editor.waitFor();
  assert.equal(await editor.getByRole('region', { name: 'Bot Profile' }).count(), 0);
  assert.equal(await editor.getByRole('textbox').count(), 1);
  await editor.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Renamed Bot');
  await editor.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await editor.waitFor({ state: 'hidden' });
  await summary.getByText('Support assistant', { exact: true }).waitFor();
  await summary.getByText('内置 · 只读', { exact: true }).waitFor();
  await summary.getByText('read', { exact: true }).waitFor();
  assert.ok(!calls.some(([, path]) => path === '/api/bots/resources'));
  const section = page.getByRole('region', { name: '渠道配置', exact: true });
  const accountButton = section.getByRole('button', { name: '添加渠道', exact: true });
  const dialog = page.getByRole('dialog', { name: /^(添加|编辑)渠道$/ });
  const addChannel = dialog.getByRole('button', { name: '添加渠道', exact: true });
  await section.getByText('还没有配置频道账号。').waitFor();
  assert.equal(await page.getByRole('button', { name: /的频道账号/ }).count(), 0);
  await accountButton.click();
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  await page.waitForFunction(() => document.activeElement?.textContent?.trim() === '添加渠道');
  await accountButton.click();
  await selectField(dialog, '平台', 'qq');
  await dialog.getByText('任何能在平台上私聊该账号的人都能使用此 Bot。', { exact: false }).waitFor();
  assert.deepEqual(
    await dialog
      .locator('button[aria-haspopup="listbox"]')
      .evaluateAll((controls) => controls.map((control) => control.getAttribute('aria-label'))),
    ['平台'],
  );
  await dialog.getByLabel('QQ App ID').fill('fixture-qq');
  await dialog.getByLabel('QQ App Secret').fill('fixture-qq-secret');
  await addChannel.click();
  await section.getByText('QQ · fixture-qq', { exact: true }).waitFor();
  assert.deepEqual(accountWrites.at(-1), {
    transport: qq,
    credential: 'fixture-qq-secret',
  });
  await section.getByRole('button', { name: '编辑 QQ · fixture-qq' }).click();
  await dialog.getByRole('button', { name: '保存账号' }).click();
  await section.getByText('频道账号已更新。').waitFor();
  assert.deepEqual(accountWrites.at(-1), { transport: qq });
  assert.equal(await section.getByRole('button', { name: /获取发送者 ID/ }).count(), 0);
  await section.getByRole('button', { name: '移除 QQ · fixture-qq' }).click();
  await section.getByText('还没有配置频道账号。').waitFor();
  assert.equal(await dialog.count(), 0);
  const requestCount = (method, endpoint) =>
    calls.filter(([verb, path]) => verb === method && path === endpoint).length;
  await page.clock.install();
  const startQr = dialog.getByRole('button', { name: '微信扫码登录', exact: true });
  const qrDialog = page.getByRole('dialog', { name: '微信扫码登录', exact: true });
  const qrRequests = [];
  page.on('request', (request) => {
    if (request.url().includes('qr-fixture.invalid')) qrRequests.push(request.url());
  });
  await accountButton.click();
  await selectField(dialog, '平台', 'weixin');
  await dialog.getByText('渠道仅支持私聊', { exact: false }).waitFor();
  await dialog.getByLabel('微信 Bot ID').fill('manual-draft');
  await startQr.click();
  const qrImage = qrDialog.getByRole('img', { name: '微信登录二维码' });
  await qrImage.waitFor();
  await qrDialog.getByText('任何能在平台上私聊该账号的人都能使用此 Bot。', { exact: false }).waitFor();
  assert.match(await qrImage.getAttribute('src'), /^data:image\/png;base64,/);
  const loginCanceled = page.waitForResponse(
    (response) => response.url().endsWith(loginStatusPath) && response.request().method() === 'DELETE',
  );
  await qrDialog.getByRole('button', { name: '返回手动配置' }).click();
  await loginCanceled;
  assert.equal(await dialog.getByLabel('微信 Bot ID').inputValue(), 'manual-draft');
  const loginCanceledReads = requestCount('GET', loginStatusPath);
  await page.clock.runFor(2500);
  assert.equal(requestCount('GET', loginStatusPath), loginCanceledReads);
  await startQr.click();
  await qrImage.waitFor();
  qrStatus = 'scanned';
  await page.clock.runFor(1200);
  await qrDialog.getByText('已扫码，请在微信中确认。').waitFor();
  qrStatus = 'confirmed';
  await page.clock.runFor(1200);
  await qrDialog.waitFor({ state: 'hidden' });
  await section.getByText('微信 · fixture-weixin', { exact: true }).waitFor();
  assert.deepEqual(qrRequests, [], 'The QR payload is encoded in-browser, without a network image request');
  await section.getByRole('button', { name: '编辑 微信 · fixture-weixin' }).click();
  assert.equal(await dialog.getByLabel('微信 Bot Token').inputValue(), '');
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  await section.getByRole('button', { name: '移除 微信 · fixture-weixin' }).click();
  await section.getByText('还没有配置频道账号。').waitFor();
  accountWrites.length = 0;
  const initialLoads = calls.filter(([method, path]) => method === 'GET' && path === accountPath).length;
  await accountButton.click();
  await dialog.getByText('渠道仅支持私聊', { exact: false }).waitFor();
  assert.equal(await dialog.getByLabel('飞书 App Secret').getAttribute('type'), 'password');
  assert.equal(await dialog.getByRole('textbox', { name: /open.?id|verification token/i }).count(), 0);
  assert.equal(await addChannel.isDisabled(), true);
  await dialog.getByLabel('飞书 App ID').fill('fixture-app');
  await dialog.getByLabel('飞书 App Secret').fill('fixture-secret');
  await addChannel.click();
  await dialog.getByRole('alert').filter({ hasText: '账号已由另一 Bot 启用' }).waitFor();
  assert.equal(await dialog.getByLabel('飞书 App ID').inputValue(), 'fixture-app');
  await addChannel.click();
  await section.getByText('飞书 · fixture-app', { exact: true }).waitFor();
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(accountWrites.at(-1), { transport: account.transport, credential: 'fixture-secret' });
  const editAccount = section.getByRole('button', { name: '编辑 飞书 · fixture-app' });
  await editAccount.click();
  assert.equal(await dialog.getByLabel('飞书 App Secret').inputValue(), '');
  assert.equal(await dialog.getByLabel('飞书 App ID').getAttribute('readonly'), '');
  await dialog.getByRole('button', { name: '保存账号' }).click();
  await section.getByText('频道账号已更新。').waitFor();
  assert.deepEqual(accountWrites.at(-1), { transport: account.transport });
  assert.equal(await page.locator(`[data-bot-session="${automatic.id}"]`).count(), 0);
  await page.clock.runFor(3000);
  assert.equal(
    calls.filter(([method, path]) => method === 'GET' && path === accountPath).length,
    initialLoads,
  );
  assert.ok(!calls.some(([, path]) => path.includes('/discovery')));
  await dialog.waitFor({ state: 'hidden' });

  // A platform message creates an independent thread outside the settings flow.
  publishAutomatic();
  const automaticRow = page.locator(`[data-bot-session="${automatic.id}"]`);
  await automaticRow.getByText(automatic.title, { exact: true }).waitFor();
  const automaticNode = await automaticRow.elementHandle();
  await section.getByRole('button', { name: '移除 飞书 · fixture-app' }).click();
  await section.getByText('已移除频道账号。消息收发已停止，已有会话历史仍可查看。').waitFor();
  assert.ok(
    calls.some(([method, path]) => method === 'DELETE' && path === `${accountPath}/feishu%3Afixture-app`),
  );
  assert.ok(await externalNode.evaluate((node) => node.isConnected));
  assert.ok(await automaticNode.evaluate((node) => node.isConnected));
  await automaticRow.click();
  await page.waitForURL(`**/sessions/${automatic.id}`);
  await externalInfo.getByText('private-chat', { exact: true }).waitFor();
  assert.equal(await page.locator('.composer').count(), 0);
  await page.getByRole('button', { name: '网页', exact: true }).click();
  await page.waitForURL(`**/sessions/${web.id}`);

  await externalRow.click();
  await page.waitForURL(`**/sessions/${external.id}`);
  await externalInfo.getByRole('button', { name: '删除外部会话' }).click();
  const confirmDelete = page.getByRole('alertdialog', { name: '删除外部会话' });
  await confirmDelete.getByRole('button', { name: '取消' }).click();
  assert.equal(deleted, false);
  await externalInfo.getByRole('button', { name: '删除外部会话' }).click();
  await confirmDelete.getByRole('button', { name: '删除', exact: true }).click();
  await page.waitForURL(`**/sessions/${web.id}`);
  await externalRow.waitFor({ state: 'detached' });
  assert.equal(deleted, true);
  await page.locator(`[data-bot-session="${automatic.id}"]`).waitFor();
  await page.locator('.composer').waitFor();
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  await server.close();
}
