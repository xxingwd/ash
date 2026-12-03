import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { botRestView, makeTurnSession, waitForApp } from './test-helpers.js';

const project = { id: 'bot-project', directory: '/fixture/bot', name: 'Fixture', archived: false };
const session = makeTurnSession('bot', project.id, {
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
    const scopes = new Map();
    let currentSession = session;
    const send = (value) => socket.send(JSON.stringify({ jsonrpc: '2.0', ...value }));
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
        if (params.scope.kind === 'project')
          publish = (view) => {
            currentSession = view;
            for (const scope of scopes.values())
              if (scope.kind === 'project' || (scope.kind === 'session' && scope.session_id === session.id))
                send({
                  method: 'event',
                  params: { scope, event: { kind: 'session_changed', session_id: session.id } },
                });
          };
        send({ id, result: null });
        return;
      }
      if (method === 'subscription/unsubscribe') scopes.delete(JSON.stringify(params.scope));
      if (method === 'project/read') {
        send({ id, error: { code: -32000, message: 'Project is hidden', data: { kind: 'NotFound' } } });
        return;
      }
      const metadata = {
        'project/list': [],
        'project/sessions': [currentSession],
        'session/read': currentSession,
        'session/collaboration': [currentSession],
        'session/branches': [
          { id: session.selected_branch_id, session_id: session.id, fork: null, head: null },
        ],
      };
      if (Object.hasOwn(metadata, method)) {
        send({ id, result: metadata[method] });
        return;
      }
      const result =
        method === 'initialize'
          ? { instance_id: 'bot-rest-projection', protocol_version: 21 }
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
