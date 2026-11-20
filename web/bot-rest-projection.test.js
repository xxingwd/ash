import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { botRestView, makeSession, waitForApp } from './test-helpers.js';

const project = { id: 'bot-project', directory: '/fixture/bot', name: 'Fixture', archived: false };
const session = makeSession('bot', project.id, {
  title: 'REST projection fixture',
  model: 'fixture/rest',
  revision: '42',
  bot_enabled: true,
  active_turn_id: null,
});
const bot = botRestView({
  session,
  workspace: project,
  configuration: {
    name: 'Fixture Bot',
    model: null,
    profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
    allowed_projects: [],
    enabled: true,
  },
});
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  let publish;
  await page.routeWebSocket('**/rpc', (socket) => {
    let serial = 0;
    const send = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...value }));
    socket.onMessage((message) => {
      const { id, method, params } = JSON.parse(String(message));
      if (method === 'subscription/subscribe') {
        const subscription_id = String(++serial);
        send({ id, result: { subscription_id } });
        send({
          method: 'snapshot',
          params: {
            subscription_id,
            snapshot: {
              scope: params.scope,
              projects: [],
              sessions: params.scope.kind === 'session' ? [session] : [],
              branches:
                params.scope.kind === 'session'
                  ? [{ id: `${session.id}-branch`, session_id: session.id, fork: null, head: null }]
                  : [],
              turns: [],
              items: [],
              history: null,
              queue_next: null,
              queue_range_id: null,
              communications: { entries: [], before: null },
            },
          },
        });
        if (params.scope.kind === 'project')
          publish = (view) =>
            send({ method: 'event', params: { subscription_id, event: { kind: 'session', view } } });
        return;
      }
      const result =
        method === 'initialize'
          ? { instance_id: 'bot-rest-projection', protocol_version: 15 }
          : method === 'terminal/list'
            ? []
            : null;
      send({ id, result });
    });
  });
  await page.route('**/api/**', (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/bots') return route.fulfill({ json: { bots: [bot] } });
    if (path === '/api/channels') return route.fulfill({ json: [] });
    if (path.endsWith('/deliveries')) return route.fulfill({ json: { items: [], next: null } });
    return route.abort();
  });
  await page.goto(`${server.resolvedUrls.local[0]}bots`);
  await waitForApp(page);
  await page.locator(`[data-bot="${session.id}"]`).click();
  await page.waitForURL(`**/sessions/${session.id}`);
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  const detail = page.getByRole('region', { name: 'Bot 详情', exact: true });
  const model = detail.getByTitle('当前解析模型：fixture/rest');
  await model.waitFor({ timeout: 5000 });
  assert.equal(await model.innerText(), '跟随普通默认');
  assert.ok(publish, 'Bot workspace subscribed');
  publish({ ...session, model: 'fixture/live', revision: '43' });
  await detail.getByTitle('当前解析模型：fixture/live').waitFor({ timeout: 5000 });
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  await server.close();
}
