import { notifyChange, fixtureMetadata, FixtureMetadata } from './test-fixtures/rpc.js';
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207';
const project = {
  id: 'independent-project',
  name: '独立加载',
  directory: '/fixture/independent',
  archived: false,
};
const session = makeTurnSession('independent-session', project.id, {
  title: '独立会话',
  active_turn_id: null,
});
const child = makeTurnSession('independent-child', project.id, {
  name: '子任务',
  parent_id: session.id,
  root_id: session.id,
});
const delayed = makeTurnSession('delayed-session', project.id, { title: '稍后可用', active_turn_id: null });
const branch = session.selected_branch_id;
const turn = {
  id: 'independent-turn',
  session_id: session.id,
  branch_id: branch,
  created_at: session.created_at,
  state: {
    kind: 'finished',
    execution: 'conversation',
    parent: null,
    result: { kind: 'yielded' },
    started_at: session.created_at,
    finished_at: session.created_at,
    usage: session.usage,
    consumed_through: null,
  },
  has_output: true,
};
const cursor = { kind: 'end_of_turn', turn_id: turn.id };
const body = '会话正文不等待侧栏';
const item = {
  id: 'independent-text',
  turn_id: turn.id,
  position: 0,
  durability: 'confirmed',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    submission: null,
    reply_to: null,
    has_detail: false,
    content: [{ kind: 'text', text: body, truncated: false }],
  },
};
const missingPath = '/sessions/missing';
const boardPath = `/board/sessions/${session.id}`;
const sessionPath = `/sessions/${session.id}`;

async function fixture(browser, settings = {}, extraSessions = []) {
  const page = await browser.newPage(settings);
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const gates = Object.fromEntries(
    ['projects', 'project', 'session', 'delayed'].map((kind) => [
      kind,
      { started: Promise.withResolvers(), release: Promise.withResolvers() },
    ]),
  );
  let instance = 0;
  let failure = false;
  let delayedAvailable = false;
  let publishSession;
  const metadata = new FixtureMetadata();
  metadata.seed({
    scope: { kind: 'project', project_id: project.id },
    projects: [project],
    sessions: [session, child, ...extraSessions],
    branches: [],
  });
  metadata.seed({
    scope: { kind: 'session', session_id: session.id },
    projects: [project],
    sessions: [session, child],
    branches: [{ id: branch, session_id: session.id, fork: null, head: { kind: 'fixed', cursor } }],

    history: {
      range: {
        branch_id: branch,
        visible_cursor: cursor,
        visible_ends: [cursor],
        messages_complete: true,
        turn_ids: [turn.id],
        before: null,
        after: null,
      },
      turns: [turn],
      items: [item],
    },
  });
  const handler = async ({ method, params }, connection) => {
    switch (method) {
      case 'initialize':
        return { protocol_version: 22, instance_id: `independent-fixture-${instance}` };
      case 'model/list':
        return { current: 'fixture/model', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = params.scope;
        if (scope.kind === 'project')
          publishSession = (view) => {
            const sessions = fixtureMetadata(connection).sessions;
            const previous = sessions.get(view.id);
            sessions.set(view.id, view);
            if (!view.parent_id || previous?.archived !== view.archived)
              notifyChange(connection, scope, { kind: 'session_changed', session_id: view.root_id });
            notifyChange(
              connection,
              { kind: 'session', session_id: view.root_id },
              {
                kind: 'session_changed',
                session_id: view.id,
              },
            );
          };
        return null;
      }
      default:
        throw new Error(`Unexpected RPC: ${method}`);
    }
  };
  const socket = await mockTurnRpc(page, handler, {
    initialize: false,
    metadata,
    readMetadata: async (call, facts) => {
      const { method, params } = call;
      const id = params?.session_id;
      if (id && (instance || (id === delayed.id && !delayedAvailable) || !facts.sessions.has(id)))
        throw Object.assign(new Error('Fixture session missing'), { kind: 'NotFound' });
      let gate;
      if (method === 'project/list') gate = gates.projects;
      else if (method === 'project/sessions') gate = gates.project;
      else if (method === 'session/read') gate = id === delayed.id ? gates.delayed : gates.session;
      if (gate) {
        gate.started.resolve();
        await gate.release.promise;
      }
      if (method === 'session/read' && id === session.id && failure)
        throw Object.assign(new Error('Fixture unavailable'), { kind: 'StorageUnavailable' });
      return facts.read(method, params);
    },
  });
  return {
    page,
    errors,
    gates,
    calls: socket.calls,
    childArchived: (archived) => publishSession({ ...child, archived }),
    publishSession: (view) => publishSession(view),
    allowDelayed: () => {
      delayedAvailable = true;
      metadata.sessions.set(delayed.id, delayed);
    },
    restartWithoutSession: () => {
      instance++;
      return [...socket][0].close();
    },
    fail: (value) => {
      failure = value;
    },
  };
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const saved of ['{broken', 'null', '{"id":42}']) {
    const { page, gates, errors } = await fixture(browser);
    for (const gate of Object.values(gates)) gate.release.resolve();
    await page.addInitScript(
      ({ saved, projectId }) => {
        localStorage.setItem('ash.last-session', saved);
        localStorage.setItem('ash.last-project', projectId);
      },
      { saved, projectId: project.id },
    );
    await page.goto(base);
    await page.waitForURL(`**/projects/${project.id}`);
    await page.locator('#message-input').waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
  for (const saved of [{ id: session.id }, { project: project.id, id: session.id }]) {
    const { page, gates, errors } = await fixture(browser);
    for (const gate of Object.values(gates)) gate.release.resolve();
    await page.addInitScript(
      (value) => localStorage.setItem('ash.last-session', JSON.stringify(value)),
      saved,
    );
    await page.goto(base);
    await page.locator('#conversation').getByText(body, { exact: true }).waitFor();
    assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem('ash.last-session'))), {
      id: session.id,
    });
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, calls, errors } = await fixture(browser);
    await page.goto(base + sessionPath);
    await gates.session.started.promise;
    assert.equal(await page.getByText('正在加载会话…', { exact: true }).count(), 0);
    await page.getByText('正在加载会话…', { exact: true }).waitFor();
    assert.equal(
      Object.hasOwn(calls.find((call) => call.params?.scope?.kind === 'session').params, 'history_limit'),
      false,
    );
    gates.session.release.resolve();
    const reply = page.locator('#conversation').getByText(body, { exact: true });
    await reply.waitFor();
    const node = await reply.elementHandle();
    assert.equal(await page.locator('.session-row').count(), 0);
    gates.projects.release.resolve();
    await gates.project.started.promise;
    assert.ok(await node.evaluate((current) => current.isConnected));
    gates.project.release.resolve();
    await page
      .locator(`[data-sidebar-projects] .session-row.selected[data-session="${session.id}"]`)
      .waitFor();
    assert.ok(
      await node.evaluate((current) => current.isConnected),
      'Late sidebar data does not rebuild the transcript',
    );
    assert.equal(calls.filter((call) => call.params?.scope?.session_id === session.id).length, 1);
    assert.ok(calls.some((call) => call.method === 'session/read' && call.params.session_id === session.id));
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, errors } = await fixture(browser);
    await page.goto(base + '/board');
    await gates.projects.started.promise;
    const empty = page.getByText('没有符合筛选的未归档 Agent。', { exact: true });
    const loading = page.getByText('正在加载 Agent…', { exact: true });
    assert.equal(await empty.count(), 0, 'An unresolved project list is not an empty board');
    assert.equal(await loading.count(), 0, 'Fast initial loading has no transient indicator');
    await loading.waitFor();
    gates.projects.release.resolve();
    await gates.project.started.promise;
    assert.equal(await empty.count(), 0, 'A project without its sessions is not an empty board');
    gates.project.release.resolve();
    await page.locator(`[data-board-project] .agent-card[data-session="${session.id}"]`).waitFor();
    assert.equal(await loading.count(), 0);
    assert.equal(await empty.count(), 0);
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, errors, calls, childArchived } = await fixture(browser);
    await page.addInitScript((path) => localStorage.setItem('ash.last-board', path), boardPath);
    await page.goto(base);
    await page.getByRole('heading', { name: '从一个想法开始' }).waitFor();
    await page.getByRole('link', { name: '看板', exact: true }).click();
    await page.getByRole('heading', { name: '看板', exact: true }).waitFor();
    await gates.session.started.promise;
    assert.equal(new URL(page.url()).pathname, boardPath);
    gates.session.release.resolve();
    await page.locator('.board-preview').getByText(body, { exact: true }).waitFor();
    gates.projects.release.resolve();
    gates.project.release.resolve();
    const title = page
      .locator(`[data-board-project] .agent-card[data-session="${session.id}"]`)
      .locator('.agent-card-title');
    const childCount = title.locator('../..').getByText('子 Agent 1', { exact: true });
    await childCount.waitFor();
    await title.focus();
    const node = await title.elementHandle();
    const subscriptions = () => calls.filter((call) => call.method === 'subscription/subscribe').length;
    await gates.project.started.promise;
    const subscriptionCount = subscriptions();
    childArchived(true);
    await childCount.waitFor({ state: 'detached' });
    childArchived(false);
    await childCount.waitFor();
    assert.equal(subscriptions(), subscriptionCount);
    assert.ok(await node.evaluate((current) => current.isConnected && current === document.activeElement));
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, errors } = await fixture(browser);
    let botReads = 0;
    let channelReads = 0;
    await page.route('**/api/bots', (route) => {
      botReads++;
      return route.fulfill({ json: { bots: [] } });
    });
    await page.route('**/api/channels', (route) =>
      ++channelReads === 1
        ? route.fulfill({ status: 503, json: { error: '渠道暂不可用' } })
        : route.fulfill({ json: [] }),
    );
    await page.goto(base + missingPath);
    const missing = page.getByRole('heading', { name: '会话不存在' });
    await missing.waitFor();
    await page.getByRole('link', { name: 'Bot', exact: true }).click();
    await page.waitForURL(`${base}/bots`);
    await page.getByRole('heading', { name: 'Bot 列表' }).waitFor();
    assert.equal(await missing.count(), 0, 'Bot page does not inherit primary route feedback');
    await page.getByText('还没有 Bot。点击 + 新建 Bot。').waitFor();
    const refresh = page.getByRole('button', { name: '刷新 Bot 与频道' });
    await Promise.all([
      page.waitForResponse((response) => new URL(response.url()).pathname === '/api/bots'),
      page.waitForResponse((response) => new URL(response.url()).pathname === '/api/channels'),
      refresh.click(),
    ]);
    assert.equal(botReads, 2);
    assert.equal(channelReads, 2);
    await page.goBack();
    await missing.waitFor();
    assert.equal(new URL(page.url()).pathname, missingPath);
    await page.getByRole('link', { name: '看板', exact: true }).click();
    await page.getByRole('heading', { name: '看板', exact: true }).waitFor();
    assert.equal(await missing.count(), 0);
    gates.projects.release.resolve();
    gates.project.release.resolve();
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, calls, errors, restartWithoutSession } = await fixture(browser);
    for (const gate of Object.values(gates)) gate.release.resolve();
    await page.clock.install();
    await page.goto(base + sessionPath);
    await page.locator('#conversation').getByText(body, { exact: true }).waitFor();
    await restartWithoutSession();
    await page.getByRole('heading', { name: '会话不存在' }).waitFor();
    assert.equal(new URL(page.url()).pathname, sessionPath);
    assert.equal(await page.locator('#message-input').count(), 0);
    await page.clock.runFor(5000);
    assert.equal(calls.filter(({ method }) => method === 'initialize').length, 2);
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const { page, gates, errors, allowDelayed } = await fixture(browser);
    for (const gate of [gates.projects, gates.project, gates.session]) gate.release.resolve();
    const delayedPath = `/board/sessions/${delayed.id}`;
    await page.goto(base + delayedPath);
    const pane = page.locator('.board-preview');
    await pane.getByText('找不到该会话或项目。').waitFor();
    await page
      .locator(`[data-board-project] .agent-card[data-session="${session.id}"] .agent-card-title`)
      .click();
    await page.waitForURL(base + boardPath);
    await pane.getByText(body, { exact: true }).waitFor();
    const input = pane.locator('#message-input-preview');
    await input.waitFor();
    allowDelayed();
    await page.goBack();
    await gates.delayed.started.promise;
    assert.equal(new URL(page.url()).pathname, delayedPath);
    await pane.getByText('正在读取会话…', { exact: true }).waitFor();
    assert.equal(await input.count(), 0);
    gates.delayed.release.resolve();
    await pane.locator(`.conversation-pane[data-session="${delayed.id}"]`).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    const extra = Array.from({ length: 7 }, (_, i) => makeTurnSession(`recent-extra-${i}`, project.id));
    const { page, gates, errors, publishSession } = await fixture(browser, {}, extra);
    gates.projects.release.resolve();
    gates.project.release.resolve();
    gates.session.release.resolve();
    await page.goto(base);
    const recent = page.locator('.recent-sessions');
    const rows = recent.locator('.session-row');
    await rows.nth(5).focus();
    const focused = await rows.nth(5).elementHandle();
    const last = extra.at(-1);
    assert.equal(await recent.locator(`[data-session="${last.id}"]`).count(), 0);
    publishSession({ ...last, revision: '2', updated_at: '2026-11-30T00:00:00.000000000Z' });
    await recent.locator(`.session-row[data-session="${last.id}"]`).waitFor();
    assert.ok(await focused.evaluate((node) => node.isConnected && node === document.activeElement));
    assert.deepEqual(errors, []);
    await page.close();
  }
  for (const [width, height] of [
    [1440, 960],
    [375, 812],
  ]) {
    for (const colorScheme of ['light', 'dark']) {
      const { page, gates, errors, fail } = await fixture(browser, {
        viewport: { width, height },
        colorScheme,
        reducedMotion: 'reduce',
      });
      await page.goto(base + missingPath);
      const missing = page.getByRole('heading', { name: '会话不存在' });
      const back = page.getByRole('link', { name: '返回工作区' });
      await missing.waitFor();
      assert.equal(new URL(page.url()).pathname, missingPath);
      assert.equal(await page.locator('#message-input').count(), 0);
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth === innerWidth));
      assert.equal(
        await back.evaluate((node) => getComputedStyle(node.closest('.scroll-viewport')).scrollbarWidth),
        'none',
      );
      const hit = await back.boundingBox();
      if (width < 700) assert.ok(hit.height >= 44 && hit.width >= 44);
      if (process.env.ASH_WEB_TEST_SCREENSHOTS)
        await page.screenshot({
          path: `${process.env.ASH_WEB_TEST_SCREENSHOTS}/missing-${width}-${colorScheme}.png`,
        });
      await back.focus();
      await page.keyboard.press('Enter');
      await page.waitForURL(`${base}/`);
      await page.getByRole('heading', { name: '从一个想法开始' }).waitFor();
      if (width === 1440 && colorScheme === 'light') {
        fail(true);
        gates.session.release.resolve();
        await page.goto(base + sessionPath);
        await page.getByRole('heading', { name: '会话加载失败' }).waitFor();
        assert.equal(new URL(page.url()).pathname, sessionPath);
        fail(false);
        await page.getByRole('button', { name: '重试', exact: true }).click();
        await page.locator('#conversation').getByText(body, { exact: true }).waitFor();
      }
      gates.projects.release.resolve();
      gates.project.release.resolve();
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Session and board routes, reconnect, recent focus, and route feedback pass');
} finally {
  await browser.close();
}
