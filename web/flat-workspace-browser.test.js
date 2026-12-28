import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
const date = '2026-12-08T00:00:00Z';
const session = {
  id: 'fixture-session',
  root_id: 'fixture-session',
  parent_id: null,
  project_id: project.id,
  selected_branch_id: 'fixture-branch',
  title: 'Fixture session',
  name: 'Fixture session',
  model: 'fixture/model',
  archived: false,
  created_at: date,
  updated_at: date,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  queued: 0,
  child_count: 0,
  current_step: null,
  status: 'idle',
  active_started_at: null,
  last_result: null,
};

await test('the Web entry keeps navigation and settings on the catalog and session protocol', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const errors = [];
    const watched = [];
    const paused = Promise.withResolvers();
    const resumed = Promise.withResolvers();
    let notify;
    let sequence = 0;
    const emptyQueue = { paused: false, total: 0, version: '0', next: null, entries: [] };
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.routeWebSocket('**/*', (socket) => {
      notify = (...events) =>
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: { watch_id: '2', seq: String(++sequence), events },
          }),
        );
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply({
              current: session.model,
              choices: [
                {
                  id: session.model,
                  name: 'Fixture model',
                  provider: 'fixture',
                  current: true,
                  recent: false,
                },
                {
                  id: 'fixture/other',
                  name: 'Other model',
                  provider: 'fixture',
                  current: false,
                  recent: false,
                },
              ],
            });
          case 'session/stop':
            paused.resolve(call.params);
            return reply(null);
          case 'session/resume':
            resumed.resolve(call.params);
            return reply(null);
          case 'session/read':
            assert.deepEqual(call.params, { session_id: session.id });
            return reply(session);
          case 'watch/open':
            watched.push(call.params);
            if (call.params.kind === 'catalog') {
              return reply({ watch_id: '1', seq: '0', bots: [], sessions: [session], projects: [project] });
            }
            return reply({
              watch_id: '2',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: null,
                tail_closed: true,
                members: [],
                tasks: [],
                queue: emptyQueue,
                execution_id: null,
                held_input_ids: [],
                retry: null,
              },
            });
          default:
            assert.fail(`Unexpected workspace RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    await page.locator('main#main-content').getByRole('heading', { name: '从一个想法开始' }).waitFor();
    const nav = page.getByRole('navigation', { name: '导航模式' });
    assert.deepEqual(await nav.getByRole('link').allTextContents(), ['项目', '看板', 'Bot']);
    await page.locator('#show-settings').click();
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
    await page.locator('#close-settings').click();
    await settings.waitFor({ state: 'hidden' });
    const sessionRow = page.locator('[data-sidebar-projects] .session-row');
    const row = sessionRow.getByText(session.title, { exact: true });
    await row.waitFor();
    await page.getByRole('button', { name: '打开项目', exact: true }).click();
    const projects = page.getByRole('dialog', { name: '打开项目' });
    await projects.getByRole('button', { name: '关闭打开项目' }).click();
    await projects.waitFor({ state: 'hidden' });
    await page.setViewportSize({ width: 375, height: 812 });
    await row.waitFor({ state: 'hidden' });
    const toggle = page.locator('#toggle-projects');
    await toggle.click();
    const drawer = page.getByRole('dialog', { name: '项目与会话导航' });
    await drawer.getByRole('button', { name: '关闭项目侧栏' }).click();
    await drawer.waitFor({ state: 'hidden' });
    await page.waitForFunction(() => document.activeElement?.id === 'toggle-projects');
    await toggle.click();
    await drawer.locator('#show-commands').click();
    const palette = page.getByRole('dialog', { name: '命令面板' });
    await palette.getByRole('combobox').fill(session.title);
    await palette.getByRole('option', { name: session.title, exact: true }).click();
    const input = page.locator('.composer textarea');
    await input.fill('Keep this draft');
    const header = page.locator('.conversation-header');
    assert.deepEqual(
      await header
        .getByRole('button')
        .evaluateAll((buttons) => buttons.map((button) => button.getAttribute('aria-label'))),
      ['项目与会话', '工作区侧栏'],
    );
    await header.getByRole('button', { name: '工作区侧栏' }).click();
    const workspaceDrawer = page.getByRole('dialog', { name: '工作区侧栏' });
    await workspaceDrawer.getByRole('tab', { name: '信息' }).waitFor();
    await workspaceDrawer.locator('[data-close-drawer]').click();
    await workspaceDrawer.waitFor({ state: 'hidden' });
    await page.keyboard.press('Control+k');
    await palette.getByRole('combobox').fill('暂停队列');
    await palette.getByRole('option', { name: '暂停队列', exact: true }).click();
    assert.deepEqual(await paused.promise, { root_id: session.id });
    assert.equal(new URL(page.url()).pathname, `/sessions/${session.id}`);
    await page.setViewportSize({ width: 1440, height: 960 });
    await row.waitFor();
    assert.equal(
      await page.locator('.workspace-grid').evaluate((grid) => getComputedStyle(grid).gridTemplateColumns),
      '240px 840px 360px',
    );
    await page.locator('.right-rail').getByRole('tab', { name: '信息' }).waitFor();
    assert.equal(await sessionRow.getAttribute('aria-current'), 'true');
    assert.equal(await input.inputValue(), 'Keep this draft');
    assert.deepEqual(watched, [
      { kind: 'catalog' },
      { kind: 'session', session_id: session.id, branch_id: session.selected_branch_id },
    ]);
    const report = {
      id: 'report',
      mode: 'inject',
      source: {
        kind: 'agent_finished',
        session_id: 'child',
        execution_id: 'child-execution',
        result: { kind: 'stopped', reason: 'end_turn' },
      },
      submission: {
        original_branch_id: session.selected_branch_id,
        original_mode: 'inject',
        queue_order: '1',
        created_at: date,
      },
      content: [{ kind: 'text', text: 'Child report', truncated: false }],
    };
    const model = page.getByRole('button', { name: '切换模型' });
    const originalInput = await input.elementHandle();
    notify(
      { type: 'session.updated', session: { ...session, queued: 1 }, revision: '2' },
      { type: 'queue.updated', queue: { ...emptyQueue, version: '1', total: 1, entries: [report] } },
    );
    const resume = page.locator('.right-rail').getByRole('button', { name: '继续待执行输入' });
    await resume.waitFor();
    assert.ok(await model.isEnabled(), 'an injected completion report alone allows model selection');
    assert.equal(await page.getByRole('button', { name: '撤回排队消息' }).count(), 0);
    await page.keyboard.press('Control+k');
    await palette.getByRole('combobox').fill('恢复队列');
    await palette.getByRole('option', { name: '恢复队列', exact: true }).waitFor();
    await page.keyboard.press('Escape');
    await resume.click();
    assert.deepEqual(await resumed.promise, { root_id: session.id });
    await model.click();
    const choices = page.getByRole('listbox', { name: '可用模型' });
    await choices.waitFor();
    notify(
      { type: 'session.updated', session: { ...session, status: 'running' }, revision: '3' },
      { type: 'execution.updated', execution_id: 'execution', held_input_ids: [], retry: null },
      { type: 'queue.updated', queue: { ...emptyQueue, version: '2' } },
    );
    await resume.waitFor({ state: 'hidden' });
    await choices.waitFor({ state: 'detached' });
    assert.ok(await model.isDisabled(), 'the running execution blocks a model switch');
    notify(
      { type: 'session.updated', session, revision: '4' },
      { type: 'execution.updated', execution_id: null, held_input_ids: [], retry: null },
    );
    await page.waitForFunction(() => !document.querySelector('.model-trigger')?.disabled);
    assert.equal(await input.inputValue(), 'Keep this draft');
    assert.ok(await originalInput.evaluate((node) => node.isConnected));
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('navigation restores each surface and reconnects without replaying writes or remounting the composer', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const connections = [];
    const requests = [];
    let catalogWatch = '';
    let watchId = 0;
    await serve();
    await page.routeWebSocket('**/*', (socket) => {
      connections.push(socket);
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        requests.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply({ current: session.model, choices: [] });
          case 'session/read':
            assert.deepEqual(call.params, { session_id: session.id });
            return reply(session);
          case 'watch/close':
            return reply(null);
          case 'watch/open': {
            const id = String(++watchId);
            if (call.params.kind === 'catalog') {
              catalogWatch = id;
              return reply({ watch_id: id, seq: '0', bots: [], sessions: [session], projects: [project] });
            }
            return reply({
              watch_id: id,
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: null,
                tail_closed: true,
                members: [],
                tasks: [],
                queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
                execution_id: null,
                held_input_ids: [],
                retry: null,
              },
            });
          }
          default:
            assert.fail(`Unexpected workspace RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    const nav = page.getByRole('navigation', { name: '导航模式' });
    const projects = nav.getByRole('link', { name: '项目' });
    const board = nav.getByRole('link', { name: '看板' });
    const row = page.locator(`[data-sidebar-projects] [data-session="${session.id}"]`);
    const input = page.locator('[data-pane="primary"] .composer textarea');
    await row.click();
    await page.waitForURL(`**/sessions/${session.id}`);
    await input.fill('Keep this draft across reconnect');
    await input.focus();
    const original = await input.elementHandle();
    assert.ok(original);
    const observed = () => requests.filter(({ method }) => method === 'watch/open').length;
    const waitForWatches = async (count) => {
      for (let index = 0; index < 100 && observed() < count; index++)
        await new Promise((r) => setTimeout(r, 50));
      assert.equal(observed(), count);
    };
    await waitForWatches(2);
    await projects.click();
    assert.equal(new URL(page.url()).pathname, `/sessions/${session.id}`);
    assert.ok(await original.evaluate((node) => node.isConnected));
    // Only the catalog is reopened on a closed catalog watch; the session and its DOM are untouched.
    connections[0].send(
      JSON.stringify({
        jsonrpc: '2.0',
        method: 'watch.closed',
        params: { watch_id: catalogWatch, reason: 'Conflict' },
      }),
    );
    await waitForWatches(3);
    assert.equal(connections.length, 1);
    assert.deepEqual(requests.filter(({ method }) => method === 'watch/open').at(-1).params, {
      kind: 'catalog',
    });
    assert.ok(await original.evaluate((node) => node.isConnected));
    // A socket loss automatically reads the same exact branch and directory on a new connection.
    await input.focus();
    await connections[0].close();
    await waitForWatches(5);
    await page.locator('[data-pane="primary"][data-ready="true"]').waitFor();
    assert.equal(connections.length, 2);
    assert.equal(new URL(page.url()).pathname, `/sessions/${session.id}`);
    assert.ok(await original.evaluate((node) => node.isConnected && document.activeElement === node));
    assert.equal(await input.inputValue(), 'Keep this draft across reconnect');
    await page.getByRole('button', { name: '刷新状态', exact: true }).click();
    await waitForWatches(7);
    await page.locator('[data-pane="primary"][data-ready="true"]').waitFor();
    assert.equal(connections.length, 3);
    assert.ok(
      await original.evaluate(
        (node) => node.isConnected && node.value === 'Keep this draft across reconnect',
      ),
    );
    await board.click();
    await page.waitForURL('**/board');
    const childToggle = page.getByText('显示子 Agent', { exact: true });
    const rightInset = await childToggle.evaluate((label) => {
      const filters = label.closest('.board-filters');
      return filters.getBoundingClientRect().right - label.getBoundingClientRect().right;
    });
    assert.equal(rightInset, 16, 'the child filter aligns to the board toolbar’s right inset');
    await page
      .locator(`[data-board-project] .agent-card[data-session="${session.id}"] .agent-card-title`)
      .click();
    await page.waitForURL(`**/board/sessions/${session.id}`);
    await board.click();
    assert.equal(new URL(page.url()).pathname, `/board/sessions/${session.id}`);
    await projects.click();
    await page.waitForURL(`**/sessions/${session.id}`);
    assert.equal(await input.inputValue(), 'Keep this draft across reconnect');
    await board.click();
    await page.waitForURL(`**/board/sessions/${session.id}`);
    // Home load restores the ordinary location, not the last board preview.
    await page.goto('https://flat.test/');
    await page.waitForURL(`**/sessions/${session.id}`);
    await page.waitForFunction(
      () => document.querySelector('.composer textarea')?.value === 'Keep this draft across reconnect',
    );
    assert.ok(
      requests.every(({ method }) =>
        ['initialize', 'model/list', 'session/read', 'watch/open', 'watch/close'].includes(method),
      ),
    );
  } finally {
    await browser.close();
  }
});
