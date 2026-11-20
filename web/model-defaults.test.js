import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  clickNewSession,
  makeSession,
  mockRpc,
  openSettings,
  selectField,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';

// Real components and IndexedDB; all configuration and RPC writes terminate at this fixture.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5198';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const page = await context.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = { id: 'model-project', directory: '/fixture/models', name: 'Models', archived: false };
const profile = { name: 'bot', description: 'Model defaults fixture', instructions: 'Preserve model intent' };
const existing = makeSession('existing', project.id, { model: 'fixture/original' });
const child = makeSession('existing-child', project.id, {
  model: 'fixture/original-child',
  parent_id: existing.id,
  root_id: existing.id,
});
let bot = {
  session: {
    ...makeSession('following-bot', project.id, {
      title: 'Following Bot',
      bot_enabled: true,
      profile: 'bot',
    }),
    revision: 1,
    config: { profile, model: 'fixture/ordinary' },
  },
  configuration: {
    name: 'Following Bot',
    model: null,
    profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
    allowed_projects: [],
    enabled: true,
  },
  workspace: project,
};
let defaults = { model: 'fixture/ordinary', child_model: null };
let serial = 0;
let pendingDefaults;
let failDefaults = false;
let saveReply;
let failSave = false;
const readsStarted = Promise.withResolvers();
const readsReply = Promise.withResolvers();
pendingDefaults = readsReply.promise;
const botUpdates = [];
const snapshot = (scope) => {
  const botSession = {
    ...bot.session,
    revision: String(bot.session.revision),
    model: bot.session.config.model,
    profile: profile.name,
  };
  return {
    scope,
    projects: scope.kind === 'projects' ? [project] : [],
    sessions:
      scope.kind === 'projects'
        ? []
        : [existing, child, botSession].filter(
            (session) => scope.kind === 'project' || session.id === scope.session_id,
          ),
    turns: [],
    items: [],
    history: null,
    queue_range_id: null,
    queue_next: null,
    communications: { entries: [], before: null },
    branches:
      scope.kind === 'session'
        ? [{ id: `${scope.session_id}-branch`, session_id: scope.session_id, fork: null, head: null }]
        : [],
  };
};
const sockets = await mockRpc(page, async (call) => {
  switch (call.method) {
    case 'initialize':
      return { protocol_version: 15, instance_id: 'model-defaults-fixture' };
    case 'model/defaults':
      readsStarted.resolve();
      if (pendingDefaults) await pendingDefaults;
      if (failDefaults) throw new Error('Defaults read failed');
      return { ...defaults };
    case 'model/list':
      return {
        current: defaults.model,
        choices: ['ordinary', 'alternate', 'child'].map((name) => ({
          id: `fixture/${name}`,
          name: `Fixture ${name}`,
          provider: 'fixture',
          current: defaults.model === `fixture/${name}`,
          recent: true,
        })),
      };
    case 'model/setDefault':
    case 'model/setChildDefault':
      if (saveReply) await saveReply.promise;
      if (failSave) throw new Error('Defaults save rejected');
      defaults =
        call.method === 'model/setDefault'
          ? { ...defaults, model: call.params.model }
          : { ...defaults, child_model: call.params.model };
      return null;
    case 'terminal/list':
      return [];
    case 'subscription/unsubscribe':
      return null;
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      return { subscription_id: String(++serial), snapshot: snapshot(scope) };
    }
    case 'session/read':
      return snapshot({ kind: 'session', session_id: call.params.session_id });
    default:
      throw new Error(`Unexpected model fixture RPC: ${call.method}`);
  }
});
await page.route('**/api/**', async (route) => {
  const request = route.request();
  const path = new URL(request.url()).pathname;
  assert.equal(
    request.method(),
    path === '/api/bots/following-bot' && request.method() === 'PUT' ? 'PUT' : 'GET',
  );
  switch (path) {
    case '/api/settings/models':
      return route.fulfill({ json: {} });
    case '/api/settings/extensions':
      return route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } });
    case '/api/settings/skills':
      return route.fulfill({ json: [] });
    case '/api/bots':
      return route.fulfill({ json: { bots: [bot], profiles: [profile] } });
    case '/api/channels':
      return route.fulfill({ json: [] });
    case '/api/bots/following-bot/accounts':
      return route.fulfill({ json: { accounts: [] } });
    case '/api/bots/following-bot/deliveries':
      return route.fulfill({ json: { items: [], next: null } });
    case '/api/bots/following-bot': {
      if (request.method() === 'PUT') {
        const update = request.postDataJSON();
        botUpdates.push(update);
        bot = {
          ...bot,
          configuration: { ...update.config, profile: bot.configuration.profile },
          session: {
            ...bot.session,
            revision: bot.session.revision + 1,
            title: update.config.name,
            config: { ...bot.session.config, model: update.config.model ?? defaults.model },
          },
        };
      }
      return route.fulfill({ json: bot });
    }
    default:
      throw new Error(`Unexpected model fixture HTTP: ${request.method()} ${path}`);
  }
});

const writes = () =>
  sockets.calls.filter((call) => ['model/setDefault', 'model/setChildDefault'].includes(call.method));
const ordinary = () => page.locator('button[aria-label="普通默认模型"]');
const childDefault = () => page.locator('button[aria-label="子 Agent 默认模型"]');
try {
  await page.goto(`${base}/sessions/${existing.id}`);
  await waitForApp(page);
  await openSettings(page, '模型管理');
  await readsStarted.promise;
  assert.equal(await ordinary().count(), 0, 'Unloaded defaults cannot be edited or guessed');
  failDefaults = true;
  readsReply.resolve();
  pendingDefaults = null;
  await page.getByRole('alert').getByText('Defaults read failed', { exact: true }).waitFor();
  failDefaults = false;
  await page.getByRole('button', { name: '重新加载默认模型', exact: true }).click();
  await ordinary().filter({ hasText: 'Fixture ordinary' }).waitFor();
  await childDefault().filter({ hasText: '跟随普通默认' }).waitFor();

  saveReply = Promise.withResolvers();
  await selectField(page, '普通默认模型', 'fixture/alternate');
  await ordinary().waitFor({ state: 'attached' });
  assert.equal(await ordinary().isDisabled(), true);
  assert.equal(await childDefault().isDisabled(), true, 'Pending default writes serialize both controls');
  saveReply.resolve();
  saveReply = null;
  await ordinary().filter({ hasText: 'Fixture alternate' }).waitFor();
  assert.equal(defaults.model, 'fixture/alternate');
  await selectField(page, '子 Agent 默认模型', 'fixture/child');
  await childDefault().filter({ hasText: 'Fixture child' }).waitFor();
  assert.equal(defaults.child_model, 'fixture/child');
  await selectField(page, '子 Agent 默认模型', '');
  await childDefault().filter({ hasText: '跟随普通默认' }).waitFor();
  assert.equal(defaults.child_model, null, 'Clearing the child override delegates fallback to the backend');
  assert.deepEqual(
    writes().map(({ method, params }) => ({ method, params })),
    [
      { method: 'model/setDefault', params: { model: 'fixture/alternate' } },
      { method: 'model/setChildDefault', params: { model: 'fixture/child' } },
      { method: 'model/setChildDefault', params: { model: null } },
    ],
  );
  failSave = true;
  await selectField(page, '普通默认模型', 'fixture/ordinary');
  await page.getByRole('alert').getByText('Defaults save rejected', { exact: true }).waitFor();
  assert.equal(defaults.model, 'fixture/alternate');
  await ordinary().filter({ hasText: 'Fixture alternate' }).waitFor();
  failSave = false;
  assert.equal(
    sockets.calls.filter((call) => call.method === 'session/setModel').length,
    0,
    'Changing defaults cannot mutate existing ordinary or child sessions',
  );
  await page.locator('#close-settings').click();
  await page.reload();
  await waitForApp(page);
  await openSettings(page, '模型管理');
  await ordinary().filter({ hasText: 'Fixture alternate' }).waitFor();
  await childDefault().filter({ hasText: '跟随普通默认' }).waitFor();
  await page.locator('#close-settings').click();

  await clickNewSession(page);
  const globalWrites = writes().length;
  await page.locator('.model-trigger').click();
  await page.getByRole('option').filter({ hasText: 'Fixture ordinary' }).click();
  await waitForRecoveryValue(
    page,
    `ash.input.${project.id}/`,
    (value) => value?.model === 'fixture/ordinary',
  );
  assert.equal(writes().length, globalWrites, 'A local draft model never calls either global-default setter');
  assert.deepEqual(defaults, { model: 'fixture/alternate', child_model: null });

  await page.goto(`${base}/bots`);
  await waitForApp(page);
  await page.locator('[data-bot="following-bot"]').click();
  const info = page.getByRole('tab', { name: '信息', exact: true });
  await info.click();
  const edit = () =>
    page
      .getByRole('region', { name: 'Bot 详情', exact: true })
      .getByRole('button', { name: '编辑 Bot 配置', exact: true });
  await edit().click();
  const dialog = page.locator('#bot-dialog');
  await dialog.locator('button[aria-label="模型"]').filter({ hasText: '跟随普通默认' }).waitFor();
  await dialog.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Following Bot renamed');
  await dialog.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await dialog.waitFor({ state: 'detached' });
  assert.equal(botUpdates[0].config.model, null);
  assert.equal(bot.configuration.model, null);
  assert.equal(
    bot.session.config.model,
    defaults.model,
    'Resolved actual model is distinct from follow intent',
  );
  await edit().click();
  await dialog.locator('button[aria-label="模型"]').filter({ hasText: '跟随普通默认' }).waitFor();
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  await page.reload();
  await waitForApp(page);
  await page.locator('[data-bot="following-bot"]').click();
  await edit().click();
  await dialog.locator('button[aria-label="模型"]').filter({ hasText: '跟随普通默认' }).waitFor();
  await dialog.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await dialog.waitFor({ state: 'detached' });
  assert.equal(botUpdates.length, 2);
  assert.ok(
    botUpdates.every((update) => update.config.model === null),
    'Reopening never freezes the actual model as an override',
  );
  assert.deepEqual(errors, []);
  console.log(
    'MODEL defaults loading/retry/save/failure/reload, child fallback, local-draft isolation and Bot follow intent pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  console.error(
    'MODEL RPC calls',
    sockets.calls.map(({ method, params }) => ({ method, params })),
  );
  throw error;
} finally {
  readsReply.resolve();
  saveReply?.resolve();
  await context.close();
  await browser.close();
}
