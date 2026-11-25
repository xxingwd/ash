import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { randomUUID } from 'node:crypto';
import {
  rpcCall,
  waitForApp,
  makeSession,
  botRestView,
  mockRpc,
  waitForRecoveryValue,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const api = process.env.ASH_WEB_API_URL || base;
const directory = process.env.ASH_WEB_TEST_PROJECT;
const emptySnapshotFacts = {
  turns: [],
  items: [],
  history: null,
  queue_range_id: null,
  queue_next: null,
};
const branch = (sessionId, cursor = null) => ({
  id: `${sessionId}-branch`,
  session_id: sessionId,
  fork: null,
  head: cursor ? { kind: 'fixed', cursor } : null,
});

const botDetails = (page) => page.getByRole('region', { name: 'Bot 详情', exact: true });
async function openBotInfo(page) {
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await botDetails(page).waitFor();
}

if (process.argv.includes('--mock')) {
  await mockRegression();
  await mockDeepLink();
  process.exit(0);
}
assert.ok(directory?.startsWith('/tmp/'), 'Set ASH_WEB_TEST_PROJECT to an isolated browser fixture');

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
let botId = null;
let botWorkspaceId = null;
let botWorkspaceDirectory = null;
let otherBotId = null;

async function request(path, options) {
  const response = await page.request.fetch(`${api}${path}`, options);
  return response;
}
async function json(path, options) {
  const response = await request(path, options);
  assert.ok(response.ok(), `${options?.method ?? 'GET'} ${path} -> ${response.status()}`);
  return response.status() === 204 ? null : response.json();
}
async function stopBot(id) {
  await rpcCall(api, 'session/stop', { root_id: id }).catch(() => {});
}

try {
  const projects = await rpcCall(api, 'project/list');
  const project =
    projects.find((item) => item.directory === directory) ??
    (await rpcCall(api, 'project/create', { directory }));
  const before = await json('/api/bots');
  assert.equal(before.bots.length, 0, 'The Bots browser fixture must start without Bots');
  await page.goto(`${base}/bots`);
  await waitForApp(page);
  await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
  const botDialog = page.locator('#bot-dialog');
  await botDialog.waitFor();
  const dialogLayout = await botDialog.evaluate((node) => {
    const style = getComputedStyle(node);
    return {
      width: node.getBoundingClientRect().width,
      padding: style.padding,
      overflow: style.overflow,
    };
  });
  assert.equal(dialogLayout.width, 760, 'The shared long-form dialog keeps its desktop width');
  assert.equal(dialogLayout.padding, '0px', 'Long forms own their header/body/footer spacing');
  assert.equal(dialogLayout.overflow, 'hidden', 'Only the form body scrolls');
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot');
  const creations = [];
  await page.route('**/api/bots', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    creations.push(route.request().postDataJSON());
    const response = await route.fetch();
    assert.equal(response.status(), 200, 'Creation is committed before the first reply is lost');
    botId = creations[0].id;
    if (creations.length === 1) await route.abort('failed');
    else await route.fulfill({ response });
  });
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  const retryCreation = page.getByRole('button', { name: '重试创建 Bot', exact: true });
  await retryCreation.waitFor();
  assert.equal(await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).isDisabled(), true);
  assert.equal(await botDialog.getByRole('button', { name: '取消', exact: true }).isDisabled(), true);
  await page.keyboard.press('Escape');
  assert.equal(await botDialog.isVisible(), true, 'Unconfirmed creation retains its exact request');
  await retryCreation.click();
  await botDialog.waitFor({ state: 'hidden' });
  assert.equal(creations.length, 2);
  assert.deepEqual(creations[1], creations[0], 'Creation retry keeps ID and complete payload');
  await page.unroute('**/api/bots');
  await page.locator('[data-bot]').filter({ hasText: 'Browser Bot' }).waitFor();

  let bots = (await json('/api/bots')).bots;
  assert.equal(bots.length, 1);
  botId = bots[0].session.id;
  await page.waitForURL(`**/sessions/${botId}`);
  await openBotInfo(page);
  botWorkspaceId = bots[0].workspace.id;
  botWorkspaceDirectory = bots[0].workspace.directory;
  assert.notEqual(botWorkspaceId, project.id, 'The Bot owns a hidden workspace, not the business project');
  assert.equal(bots[0].configuration.name, 'Browser Bot');
  assert.equal(bots[0].configuration.enabled, true);
  assert.equal(bots[0].configuration.model, null);
  assert.equal(Object.hasOwn(creations[0].config, 'profile'), false);
  assert.equal(typeof bots[0].configuration.profile.description, 'string');
  assert.deepEqual(bots[0].configuration.allowed_projects, []);
  assert.ok(bots[0].workspace.id);
  assert.ok(bots[0].session.workspace_id);

  await page.getByRole('button', { name: '暂停 Bot', exact: true }).click();
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).waitFor();
  bots = (await json('/api/bots')).bots;
  assert.equal(bots[0].configuration.enabled, false);
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).click();
  await page.getByRole('button', { name: '暂停 Bot', exact: true }).waitFor();
  assert.equal((await json('/api/bots')).bots[0].configuration.enabled, true);

  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  await botDialog.getByRole('region', { name: '额外项目', exact: true }).waitFor();
  assert.equal(await botDialog.getByRole('region', { name: 'Bot Profile' }).count(), 0);
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot Renamed');
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.locator('[data-bot]').filter({ hasText: 'Browser Bot Renamed' }).waitFor();
  assert.equal((await json('/api/bots')).bots[0].configuration.name, 'Browser Bot Renamed');

  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  await botDialog
    .getByRole('region', { name: '额外项目', exact: true })
    .getByRole('checkbox', { name: project.name ?? project.directory, exact: true })
    .locator('..')
    .locator('label')
    .click();
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  assert.deepEqual(
    (await json('/api/bots')).bots[0].configuration.allowed_projects,
    [project.id],
    'Extra business projects persist without replacing the Bot workspace',
  );
  assert.notEqual((await json('/api/bots')).bots[0].workspace.id, project.id);

  // A pushed update must not lend its revision to an already-open configuration draft.
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  const draftInput = await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).elementHandle();
  await draftInput.focus();
  const row = await page.locator(`[data-bot="${botId}"]`).elementHandle();
  const snapshot = (await json('/api/bots')).bots[0];
  const remoteConfig = {
    ...snapshot.configuration,
    name: 'Remote Bot Name',
    enabled: false,
  };
  await json(`/api/bots/${botId}`, {
    method: 'PUT',
    data: { expected_revision: snapshot.session.revision, config: remoteConfig },
  });
  assert.equal(
    await draftInput.evaluate((node) => node.isConnected && document.activeElement === node),
    true,
    'RPC updates retain draft input and focus',
  );
  assert.equal(
    await row.evaluate(
      (node) => node.isConnected && document.querySelector(`[data-bot="${node.dataset.bot}"]`) === node,
    ),
    true,
    'RPC updates retain the Bot row node',
  );
  assert.equal(
    await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).inputValue(),
    'Browser Bot Renamed',
  );
  const conflictResponse = page.waitForResponse(
    (response) => response.url().endsWith(`/api/bots/${botId}`) && response.request().method() === 'PUT',
  );
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  const conflict = await conflictResponse;
  assert.equal(conflict.status(), 409);
  assert.equal(conflict.request().postDataJSON().expected_revision, snapshot.session.revision);
  assert.equal((await json('/api/bots')).bots[0].configuration.name, remoteConfig.name);
  await botDialog.getByRole('button', { name: '取消', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).click();
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await page.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Browser Bot Renamed');
  await page.getByRole('button', { name: '保存 Bot', exact: true }).click();
  await botDialog.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '恢复 Bot', exact: true }).click();
  await page.getByRole('button', { name: '暂停 Bot', exact: true }).waitFor();

  otherBotId = randomUUID();
  await json('/api/bots', {
    method: 'POST',
    data: {
      id: otherBotId,
      config: { ...remoteConfig, name: 'Other Bot', enabled: true },
    },
  });
  await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).click();
  await page.locator(`[data-bot="${otherBotId}"]`).waitFor();
  // A remote deletion closes its editor and cannot be undone by an older in-flight list read.
  await page.locator(`[data-bot="${otherBotId}"]`).click();
  await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
  await botDialog.waitFor();
  const deletedRow = await page.locator(`[data-bot="${otherBotId}"]`).elementHandle();
  let releaseOldList;
  let listCaptured;
  const capturedList = new Promise((resolve) => {
    listCaptured = resolve;
  });
  await page.route('**/api/bots', async (route) => {
    const response = await route.fetch();
    await new Promise((resolve) => {
      releaseOldList = resolve;
      listCaptured();
    });
    await route.fulfill({ response });
  });
  await page
    .getByRole('button', { name: '刷新 Bot 与频道', exact: true, includeHidden: true })
    .evaluate((node) => node.click());
  await capturedList;
  const remoteDeletion = (await json('/api/bots')).bots.find((bot) => bot.session.id === otherBotId);
  await json(`/api/bots/${otherBotId}?expected_revision=${remoteDeletion.session.revision}`, {
    method: 'DELETE',
  });
  await botDialog.waitFor({ state: 'detached' });
  await page.locator(`[data-bot="${otherBotId}"]`).waitFor({ state: 'detached' });
  assert.equal(await deletedRow.evaluate((node) => node.isConnected), false);
  await page.waitForURL('**/bots');
  await botDetails(page).waitFor({ state: 'hidden' });
  assert.equal(await page.locator('[data-bot][aria-current="true"]').count(), 0);
  const oldListApplied = page.waitForResponse((response) => new URL(response.url()).pathname === '/api/bots');
  releaseOldList();
  await oldListApplied;
  await page.waitForFunction(() => !document.querySelector('button[aria-label="刷新 Bot 与频道"]').disabled);
  assert.equal(
    await page.locator(`[data-bot="${otherBotId}"]`).count(),
    0,
    'Old REST cannot resurrect a remotely deleted Bot',
  );
  await page.unroute('**/api/bots');
  otherBotId = null;
  await page.locator(`[data-bot="${botId}"]`).click();

  await page.locator('#message-input').fill('Bot draft survives reload');
  await waitForRecoveryValue(
    page,
    `ash.input.${botWorkspaceId}/${botId}`,
    (value) => value?.text === 'Bot draft survives reload',
  );
  assert.match(new URL(page.url()).pathname, new RegExp(`/sessions/${botId}$`));
  await page.reload();
  await waitForApp(page);
  await page.getByText('Browser Bot Renamed', { exact: true }).first().waitFor();
  await page.waitForFunction(
    () => document.querySelector('#message-input')?.value === 'Bot draft survives reload',
  );
  assert.equal(
    await page.locator(`[data-project="${botWorkspaceDirectory}"]`).count(),
    0,
    'The Bot workspace stays out of business project navigation',
  );
  assert.equal(new URL(page.url()).pathname, `/sessions/${botId}`);

  const conversation = page.locator('[data-pane="primary"]');
  await conversation.getByRole('button', { name: '发送消息', exact: true }).click();
  const sent = conversation.locator('.user-step').getByText('Bot draft survives reload', { exact: true });
  await sent.waitFor({ timeout: 8000 });
  await conversation.getByText('Fixture reply: Bot draft survives reload 😀', { exact: true }).waitFor();
  assert.equal(await sent.count(), 1, 'Web input reaches the existing hidden-workspace Bot exactly once');
  assert.equal(await page.locator('#message-input').inputValue(), '');

  assert.deepEqual(errors, [], `Browser errors: ${errors.join('\n')}`);
  console.log('bots browser smoke passed');
} finally {
  if (botId) await stopBot(botId).catch(() => {});
  if (otherBotId) {
    const other = (await json('/api/bots').catch(() => ({ bots: [] }))).bots.find(
      (bot) => bot.session.id === otherBotId,
    );
    if (other)
      await request(`/api/bots/${otherBotId}?expected_revision=${other.session.revision}`, {
        method: 'DELETE',
      }).catch(() => {});
  }
  if (botId) {
    const current = (await json('/api/bots').catch(() => ({ bots: [] }))).bots.find(
      (bot) => bot.session.id === botId,
    );
    if (current)
      await request(`/api/bots/${botId}?expected_revision=${current.session.revision}`, {
        method: 'DELETE',
      }).catch(() => {});
  }
  await browser.close();
}

// Deep links cannot rely on the business project registry for hidden Bot workspaces.
async function mockDeepLink() {
  const fixtureBrowser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await fixtureBrowser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const business = {
    id: 'business',
    name: 'Business',
    directory: '/fixture/business',
    archived: false,
  };
  const workspace = {
    id: 'hidden-workspace',
    name: 'Bot owner',
    directory: '/fixture/bots/hidden-workspace',
    archived: false,
  };
  const root = makeSession('bot-root', workspace.id, {
    title: 'Deep link Bot',
    bot_enabled: false,
    workspace_id: workspace.id,
  });
  const child = makeSession('bot-child', workspace.id, {
    title: 'Cross workspace child',
    parent_id: root.id,
    root_id: root.id,
    bot_enabled: null,
    workspace_id: 'cross-workspace',
  });
  const bot = {
    session: { ...root, revision: 0 },
    configuration: {
      name: 'Deep link Bot',
      model: null,
      profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
      allowed_projects: [business.id],
      enabled: false,
    },
    workspace,
  };
  const path = `/sessions/${child.id}`;
  const ownerPath = `/api/bot-sessions/${root.id}/bot`;
  const fallbackPath = `/api/bots/${root.id}`;
  let ownerReads = 0;
  let fallbackReads = 0;
  const ownerStarted = Promise.withResolvers();
  const releaseOwner = Promise.withResolvers();
  const releaseProjects = Promise.withResolvers();
  async function mockRoute(target, lookup) {
    let serial = 0;
    const sockets = await mockRpc(target, async ({ method, params }) => {
      switch (method) {
        case 'initialize':
          return { protocol_version: 16, instance_id: 'bot-deep-link' };
        case 'model/list':
          return { current: 'fixture/coding', choices: [] };
        case 'terminal/list':
          return [];
        case 'subscription/unsubscribe':
          return null;
        case 'subscription/subscribe': {
          const { scope } = params;
          if (scope.kind === 'projects') await releaseProjects.promise;
          return {
            subscription_id: String(++serial),
            snapshot: {
              scope,
              projects: scope.kind === 'projects' ? [business] : [],
              sessions:
                scope.kind === 'session' || (scope.kind === 'project' && scope.project_id === workspace.id)
                  ? [root, child]
                  : [],
              ...emptySnapshotFacts,
              branches: scope.kind === 'session' ? [branch(child.id)] : [],
            },
          };
        }
        default:
          throw new Error(`Unexpected deep link RPC: ${method}`);
      }
    });
    await target.route('**/api/**', (route) => {
      switch (new URL(route.request().url()).pathname) {
        case ownerPath:
          return lookup(route);
        case fallbackPath:
          fallbackReads++;
          return route.fulfill({ json: botRestView(bot) });
        case '/api/bots':
          return route.fulfill({ json: { bots: [botRestView(bot)] } });
        case '/api/channels':
          return route.fulfill({ json: [] });
        case `${fallbackPath}/accounts`:
          return route.fulfill({ json: { accounts: [] } });
        case `${fallbackPath}/deliveries`:
          return route.fulfill({ json: { items: [], next: null } });
        default:
          throw new Error(`Unexpected deep link HTTP: ${route.request().url()}`);
      }
    });
    return sockets.calls;
  }
  try {
    const calls = await mockRoute(page, (route) =>
      route.fulfill({ status: ++ownerReads === 1 ? 503 : 404, json: { error: 'Bot lookup failed' } }),
    );
    await page.goto(base + path);
    await page.getByRole('heading', { name: '会话加载失败', exact: true }).waitFor();
    assert.equal(new URL(page.url()).pathname, path);
    assert.equal(await page.getByRole('heading', { name: '会话不存在', exact: true }).count(), 0);
    assert.equal(fallbackReads, 0, 'A temporary failure is not an owner lookup miss');
    await page.getByRole('button', { name: '重试', exact: true }).click();
    await page.getByRole('heading', { name: 'Cross workspace child', exact: true }).waitFor();
    assert.equal(new URL(page.url()).pathname, path);
    assert.equal(
      await page.locator(`[data-project="${workspace.directory}"]`).count(),
      0,
      'Hidden Bot workspace is absent from business project navigation',
    );
    assert.equal(calls.filter(({ method }) => method === 'session/read').length, 0);
    assert.equal(ownerReads, 2, 'Retry reloads the owner for the original route');
    assert.equal(fallbackReads, 1, 'Only an explicit 404 falls back to looking up the root Bot');
    await page.locator('#message-input').fill('Deep link draft');
    assert.equal(await page.locator('#message-input').inputValue(), 'Deep link draft');
    assert.deepEqual(errors, []);

    const stale = await fixtureBrowser.newPage();
    const staleCalls = await mockRoute(stale, async (route) => {
      ownerStarted.resolve();
      await releaseOwner.promise;
      await route.fulfill({ json: botRestView(bot) }).catch(() => {});
    });
    await stale.goto(base + path);
    await stale.getByText('正在加载会话…', { exact: true }).waitFor();
    await ownerStarted.promise;
    const [failed] = await Promise.all([
      stale.waitForEvent('requestfailed', {
        predicate: (request) => new URL(request.url()).pathname === ownerPath,
        timeout: 5000,
      }),
      stale.getByRole('link', { name: '看板', exact: true }).click(),
    ]);
    assert.equal(failed.failure()?.errorText, 'net::ERR_ABORTED');
    releaseOwner.resolve();
    await stale.getByRole('heading', { name: '看板', exact: true }).waitFor();
    assert.equal(new URL(stale.url()).pathname, '/board');
    assert.equal(await stale.getByRole('heading', { name: 'Cross workspace child', exact: true }).count(), 0);
    assert.ok(staleCalls.some(({ method }) => method === 'subscription/unsubscribe'));
    console.log(
      'Bot deep link: does not wait for project registry; preserves URL on 503 and cancels stale lookups',
    );
  } finally {
    releaseProjects.resolve();
    releaseOwner.resolve();
    await fixtureBrowser.close();
  }
}

// Transport-only fixture: real Solid components consume current v16 observation snapshots/events.
async function mockRegression() {
  const fixtureBrowser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await fixtureBrowser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const projects = ['a', 'b'].map((id) => ({
    id,
    name: `Project ${id}`,
    directory: `/fixture/${id}`,
    archived: false,
  }));
  const workspace = (id) => ({
    id,
    name: `Workspace ${id}`,
    directory: `/fixture/${id}`,
    archived: false,
  });
  const wire = (id, title = id, config) => ({
    session: {
      ...makeSession(id, 'a', { title, bot_enabled: true, workspace_id: 'a' }),
      revision: 1,
    },
    configuration: config ?? {
      name: title,
      model: 'fixture/initial',
      profile: { description: '', instructions: '', tools: [], skills: [], mcp_servers: [] },
      allowed_projects: ['b'],
      enabled: true,
    },
    workspace: workspace('a'),
  });
  const initial = [wire('bot-a'), wire('bot-b')];
  let restBots = [...initial];
  const configs = new Map(initial.map((bot) => [bot.session.id, bot]));
  let sessions = initial.map((bot) => ({ ...bot.session, revision: '1' }));
  const scopes = new Map();
  const botATurn = {
    id: 'bot-a-turn',
    branch_id: 'bot-a-branch',
    session_id: 'bot-a',
    created_at: sessions[0].created_at,
    state: {
      kind: 'finished',
      execution: 'conversation',
      parent: null,
      result: { kind: 'yielded' },
      started_at: sessions[0].created_at,
      finished_at: sessions[0].created_at,
      usage: sessions[0].usage,
      consumed_through: null,
    },
    has_output: true,
  };
  const botAEnd = { kind: 'end_of_turn', turn_id: botATurn.id };
  const botAHistory = {
    turns: [botATurn],
    items: [
      {
        id: 'bot-a-text',
        turn_id: botATurn.id,
        position: 1,
        durability: 'confirmed',
        body: {
          kind: 'message',
          source: { kind: 'assistant' },
          submission: null,
          reply_to: null,
          has_detail: false,
          content: [{ kind: 'text', text: 'Bot A history', truncated: false }],
        },
      },
    ],
    history: {
      range_id: 'bot-a-history',
      branch_id: botATurn.branch_id,
      turn_ids: [botATurn.id],
      visible_ends: [botAEnd],
      visible_cursor: botAEnd,
      messages_complete: true,
      before: null,
      after: null,
    },
  };
  let serial = 0;
  let modelCalls = 0;
  let holdModels = false;
  let modelWaiter;
  const modelReplies = [];
  const catalog = (id) => ({
    current: id,
    choices: [{ id, name: id, provider: 'fixture', current: true, recent: true }],
  });
  const snapshot = (scope) => {
    const sessionId = scope.kind === 'session' ? scope.session_id : null;
    const current =
      sessions.find((session) => session.id === sessionId) ??
      (localCreation?.session.id === sessionId ? { ...localCreation.session, revision: '1' } : undefined);
    const readBotA = sessionId === 'bot-a';
    return {
      scope,
      projects: scope.kind === 'projects' ? projects : [],
      sessions:
        scope.kind === 'project'
          ? sessions.filter((session) => session.project_id === scope.project_id)
          : current
            ? [current]
            : [],
      ...emptySnapshotFacts,
      ...(readBotA ? botAHistory : {}),
      branches: sessionId ? [branch(sessionId, readBotA ? botAEnd : null)] : [],
    };
  };
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 16, instance_id: 'bot-lifecycle-fixture' };
      case 'session/read':
        return snapshot({ kind: 'session', session_id: call.params.session_id });
      case 'terminal/list':
        return [];
      case 'model/list':
        modelCalls++;
        return holdModels
          ? new Promise((resolve) => {
              modelReplies.push(resolve);
              modelWaiter?.();
            })
          : catalog('fixture/initial');
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const id = String(++serial);
        const scope = call.params.scope;
        scopes.set(id, scope);
        return { subscription_id: id, snapshot: snapshot(scope) };
      }
      default:
        throw new Error(`Unexpected Bot fixture RPC: ${call.method}`);
    }
  });
  const emit = (event) => {
    for (const socket of sockets)
      for (const [id, scope] of scopes)
        if (scope.kind === 'project' && scope.project_id === 'a')
          socket.send(
            JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: id, event } }),
          );
  };
  const push = (session) => {
    sessions = [...sessions.filter((item) => item.id !== session.id), session];
    emit({ kind: 'session', view: session });
  };
  const remove = (id) => {
    sessions = sessions.filter((session) => session.id !== id);
    restBots = restBots.filter((bot) => bot.session.id !== id);
    emit({ kind: 'session_deleted', session_id: id });
  };
  let listCalls = 0;
  let releaseList;
  let listStarted;
  const listReady = new Promise((resolve) => {
    listStarted = resolve;
  });
  let holdList = false;
  const narrowReads = [];
  const builtinProfile = {
    description: 'Bundled description',
    instructions: 'Bundled instructions',
    tools: ['read'],
    skills: [],
    mcp_servers: [],
  };
  let localCreation;
  await page.route('**/api/**', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === '/api/bots' && route.request().method() === 'POST') {
      const data = route.request().postDataJSON();
      assert.deepEqual(Object.keys(data.config).sort(), ['allowed_projects', 'enabled', 'model', 'name']);
      localCreation = wire(data.id, data.config.name, { ...data.config, profile: builtinProfile });
      configs.set(data.id, localCreation);
      restBots = [localCreation, ...restBots.filter((bot) => bot.session.id !== data.id)];
      return route.fulfill({ json: botRestView(localCreation) });
    }
    if (route.request().method() === 'DELETE') {
      const id = url.pathname.split('/').at(-1);
      configs.delete(id);
      restBots = restBots.filter((bot) => bot.session.id !== id);
      return route.fulfill({ status: 204 });
    }
    assert.equal(
      route.request().method(),
      'GET',
      'Only the explicit response-first local creation/deletion can write',
    );
    if (url.pathname === '/api/bots') {
      listCalls++;
      if (holdList)
        await new Promise((resolve) => {
          releaseList = resolve;
          listStarted();
        });
      return route.fulfill({ json: { bots: restBots.map(botRestView) } });
    }
    if (url.pathname === '/api/channels') return route.fulfill({ json: [] });
    if (url.pathname.endsWith('/accounts')) return route.fulfill({ json: { accounts: [] } });
    if (url.pathname.includes('/deliveries')) return route.fulfill({ json: { items: [], next: null } });
    const id = url.pathname.split('/').at(-1);
    if (configs.has(id)) {
      narrowReads.push(id);
      return route.fulfill({ json: botRestView(configs.get(id)) });
    }
    throw new Error(`Unexpected Bot fixture HTTP: ${url.pathname}`);
  });
  const settle = () =>
    page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
  try {
    await page.goto(`${base}/bots`);
    await waitForApp(page);
    const sidebar = page.getByRole('navigation', { name: '导航模式', exact: true });
    assert.deepEqual(await sidebar.getByRole('link').allTextContents(), ['项目', '看板', 'Bot']);
    const botMode = sidebar.getByRole('link', { name: 'Bot', exact: true });
    const botRow = page.locator('.left-rail [data-bot="bot-a"]');
    await botRow.waitFor();
    assert.equal(await page.locator('.left-rail [data-project]').count(), 0);
    assert.equal(await page.locator('[data-bot][aria-current="true"]').count(), 0);
    assert.equal(await botDetails(page).count(), 0);

    const sidebarRow = await botRow.elementHandle();
    await botRow.click();
    await page.waitForURL('**/sessions/bot-a');
    const body = page.getByText('Bot A history', { exact: true });
    await body.waitFor();
    assert.equal(await botMode.getAttribute('aria-current'), 'page');
    assert.equal(await botRow.getAttribute('aria-current'), 'true');
    assert.ok(await sidebarRow.evaluate((node) => node === document.querySelector('[data-bot="bot-a"]')));

    const inputBox = page.locator('#message-input');
    await inputBox.fill('Bot navigation draft');
    const composerNode = await inputBox.elementHandle();
    const historyNode = await body.elementHandle();
    const sessionReads = () =>
      sockets.calls.filter(
        ({ method, params }) =>
          (method === 'session/read' && params.session_id === 'bot-a') ||
          (method === 'subscription/subscribe' && params.scope.session_id === 'bot-a'),
      ).length;
    const reads = sessionReads();
    assert.ok(reads > 0, 'The opened Bot conversation is observed');
    await openBotInfo(page);
    assert.equal(
      await botDetails(page)
        .getByRole('button', { name: /打开.*会话/ })
        .count(),
      0,
    );
    await botRow.click();
    await settle();
    assert.ok(
      await historyNode.evaluate((node) => node.isConnected),
      'Opening Info and reselecting retain the transcript',
    );
    assert.ok(await composerNode.evaluate((node) => node === document.querySelector('#message-input')));
    assert.equal(await inputBox.inputValue(), 'Bot navigation draft');
    assert.equal(
      sessionReads(),
      reads,
      'Info and reselecting the current Bot do not reload its conversation',
    );
    assert.equal(new URL(page.url()).pathname, '/sessions/bot-a');
    await botDetails(page).getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
    const dialog = page.locator('#bot-dialog');
    const input = dialog.getByRole('textbox', { name: 'Bot 名称', exact: true });
    await input.fill('Unsaved local draft');
    const row = await page.locator('[data-bot="bot-a"]').elementHandle();
    const draft = await input.elementHandle();
    await input.focus();
    await row.evaluate((node) => {
      window.botRowRemoved = false;
      window.botObserver = new MutationObserver((records) => {
        if (
          records.some((record) =>
            [...record.removedNodes].some((removed) => removed === node || removed.contains(node)),
          )
        )
          window.botRowRemoved = true;
      });
      window.botObserver.observe(document.body, { childList: true, subtree: true });
    });
    const detail = page.getByRole('region', { name: 'Bot 详情', exact: true, includeHidden: true });
    const pauseResume = detail.getByRole('button', { name: '暂停 Bot', exact: true, includeHidden: true });
    const toggle = await pauseResume.elementHandle();
    const beforeRemoteUpdate = listCalls;
    push({
      ...sessions.find((session) => session.id === 'bot-a'),
      title: 'Remote rename',
      bot_enabled: false,
      revision: '2',
    });
    const resume = detail.getByRole('button', { name: '恢复 Bot', exact: true, includeHidden: true });
    await resume.waitFor({ state: 'attached', timeout: 3000 });
    assert.ok(
      await toggle.evaluate((node) => node.isConnected && node.getAttribute('aria-label') === '恢复 Bot'),
    );
    assert.equal(await detail.getByText('已停用', { exact: true }).count(), 1);
    assert.equal(listCalls, beforeRemoteUpdate, 'Live status requires no REST refresh');
    assert.equal(
      await page.locator('[data-bot="bot-a"] [data-bot-name]').textContent(),
      'bot-a',
      'RPC title facts do not overwrite configuration-owned Bot name',
    );
    remove('bot-b');
    await page.locator('[data-bot="bot-b"]').waitFor({ state: 'detached' });
    assert.equal(await draft.evaluate((node) => node.isConnected && node === document.activeElement), true);
    assert.equal(await input.inputValue(), 'Unsaved local draft');
    assert.equal(
      await row.evaluate((node) => node.isConnected && node === document.querySelector('[data-bot="bot-a"]')),
      true,
    );
    assert.equal(
      await page.evaluate(() => window.botRowRemoved),
      false,
      'Rename/noncurrent deletion never removes the retained row',
    );
    holdList = true;
    await page
      .getByRole('button', { name: '刷新 Bot 与频道', exact: true, includeHidden: true })
      .evaluate((node) => node.click());
    await listReady;
    remove('bot-a');
    await dialog.waitFor({ state: 'detached' });
    await page.locator('[data-bot]').waitFor({ state: 'detached' });
    await page.waitForURL('**/bots');
    await botDetails(page).waitFor({ state: 'hidden' });
    const staleResponse = page.waitForResponse(
      (response) => new URL(response.url()).pathname === '/api/bots',
    );
    releaseList();
    await staleResponse;
    await page.getByRole('button', { name: '刷新 Bot 与频道', exact: true }).waitFor();
    await settle();
    assert.equal(
      await page.locator('[data-bot]').count(),
      0,
      'A slow old REST snapshot cannot revive deleted Bots',
    );
    const created = wire('bot-c');
    configs.set('bot-c', created);
    push({ ...created.session, revision: '1' });
    await page.locator('[data-bot="bot-c"]').waitFor();
    assert.deepEqual(narrowReads, ['bot-c'], 'Remote creation loads only its paired editable config');
    assert.equal(listCalls, 2, 'Live creation/deletion never triggers full REST refetch');
    await page.locator('[data-bot="bot-c"]').click();
    await openBotInfo(page);
    await page.getByRole('button', { name: '编辑 Bot 配置', exact: true }).click();
    await dialog.waitFor();
    sessions = [];
    for (const socket of sockets)
      for (const [id, scope] of scopes)
        if (scope.kind === 'project' && scope.project_id === 'a')
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'snapshot',
              params: {
                subscription_id: id,
                snapshot: { scope, projects: [], sessions, ...emptySnapshotFacts, branches: [] },
              },
            }),
          );
    await dialog.waitFor({ state: 'detached' });
    await page.locator('[data-bot="bot-c"]').waitFor({ state: 'detached' });

    await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
    await dialog.waitFor();
    assert.equal(await dialog.getByRole('button', { name: '保存 Bot', exact: true }).isEnabled(), true);
    assert.equal(await dialog.getByRole('region', { name: 'Bot Profile' }).count(), 0);
    holdModels = true;
    const beforeModels = modelCalls;
    const modelSelect = dialog.locator('button[aria-label="模型"]');
    const firstModelReady = new Promise((resolve) => {
      modelWaiter = resolve;
    });
    await modelSelect.click();
    await firstModelReady;
    await page.getByRole('option', { name: 'fixture/initial · fixture', exact: true }).waitFor();
    await page.keyboard.press('Escape');
    const secondModelReady = new Promise((resolve) => {
      modelWaiter = resolve;
    });
    await modelSelect.click();
    await secondModelReady;
    assert.equal(
      modelCalls,
      beforeModels + 2,
      'Each actual model selector opening refreshes the shared catalog',
    );
    modelReplies[1](catalog('fixture/new'));
    await page.getByRole('option', { name: 'fixture/new · fixture', exact: true }).waitFor();
    modelReplies[0](catalog('fixture/obsolete'));
    await settle();
    assert.equal(
      await page.getByRole('option', { name: 'fixture/obsolete · fixture', exact: true }).count(),
      0,
      'Old model response cannot replace the newest shared catalog',
    );
    await page.keyboard.press('Escape');
    await dialog.getByRole('button', { name: '取消', exact: true }).click();
    holdModels = false;
    await page.getByRole('button', { name: '新建 Bot', exact: true }).click();
    await dialog.getByRole('textbox', { name: 'Bot 名称', exact: true }).fill('Response first');
    await dialog.getByRole('button', { name: '保存 Bot', exact: true }).click();
    await dialog.waitFor({ state: 'detached' });
    assert.deepEqual(localCreation.configuration.profile, builtinProfile);
    const createdRow = page.locator(`[data-bot="${localCreation.session.id}"]`);
    await createdRow.waitFor();
    await page.waitForURL(`**/sessions/${localCreation.session.id}`);
    await openBotInfo(page);
    assert.equal(await page.locator('[data-bot]').count(), 1, 'REST creation owns membership');
    push({ ...localCreation.session, revision: '1' });
    await settle();
    assert.equal(
      await createdRow.getAttribute('aria-current'),
      'true',
      'A response-first creation preserves intended selection when RPC facts arrive',
    );
    assert.equal(await createdRow.locator('[data-bot-name]').textContent(), 'Response first');
    await page.getByRole('button', { name: '删除 Bot', exact: true }).click();
    await page.getByRole('alertdialog').getByRole('button', { name: '删除', exact: true }).click();
    await page.getByRole('alertdialog').waitFor({ state: 'detached' });
    await page.getByRole('status').getByText('Bot「Response first」已删除。', { exact: true }).waitFor();
    assert.equal(
      narrowReads.includes(localCreation.session.id),
      false,
      'Response-first deletion never rediscovers stale RPC membership with a doomed config GET',
    );
    remove(localCreation.session.id);
    await createdRow.waitFor({ state: 'detached' });
    assert.equal(await page.getByRole('alert').count(), 0);
    sessions = [];
    holdList = false;
    await page.reload();
    await waitForApp(page);
    await page.getByRole('button', { name: '新建 Bot', exact: true }).waitFor();
    assert.equal(
      await page.locator('[data-bot]').count(),
      0,
      'First empty RPC snapshot cannot be overridden by an old REST-only Bot',
    );
    assert.deepEqual(errors, []);
    console.log('bots v16 mocked lifecycle regression passed');
  } finally {
    releaseList?.();
    for (const resolve of modelReplies) resolve(catalog('fixture/cleanup'));
    await fixtureBrowser.close();
  }
}
