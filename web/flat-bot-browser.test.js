import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const workspace = { id: 'bot-workspace', name: 'Bot 的工作区', directory: '/fixture/bot', archived: false };
const projects = [{ id: 'project', name: '业务项目', directory: '/fixture/project', archived: false }];
const session = {
  id: 'bot',
  root_id: 'bot',
  parent_id: null,
  project_id: workspace.id,
  selected_branch_id: 'branch',
  title: null,
  name: 'Fixture Bot',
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
const schedule = {
  id: 'schedule',
  bot_id: session.id,
  revision: 1,
  config: {
    name: '日报',
    enabled: true,
    trigger: { kind: 'interval', seconds: 3600 },
    action: { kind: 'prompt', prompt: '日报' },
  },
  next_at: 1780000000000,
  running_at: null,
  last_run: null,
};

await test('the real Bot route reuses the rail and information panel with flat Bot controls', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const errors = [];
    const writes = [];
    const models = [
      { id: session.model, name: 'First', provider: 'fixture', current: true, recent: false },
      { id: 'fixture/other', name: 'Other', provider: 'fixture', current: false, recent: false },
      ...Array.from({ length: 5 }, (_, index) => ({
        id: 'fixture/extra-' + index,
        name: 'Extra ' + index,
        provider: 'fixture',
        current: false,
        recent: false,
      })),
    ];
    const modelWrites = [];
    const child = {
      ...session,
      parent_id: session.id,
      id: 'child',
      name: 'Reviewer',
      selected_branch_id: 'review',
    };
    let applied = session;
    let revision = 2;
    const requests = [];
    let pushSession;
    let pushCatalog;
    let catalogSequence = 0;
    let catalogId = 0;
    let closeCatalog;
    let currentSchedule = schedule;
    let sequence = 0;
    let bot = {
      workspace,
      session,
      revision: '2',
      dispatch_enabled: true,
      configuration: { name: session.name, model: null, allowed_projects: [], enabled: true },
    };
    page.on('pageerror', (cause) => errors.push(cause.message));
    await serve();
    await page.route('**/api/**', async (route) => {
      const request = route.request();
      const method = request.method();
      const path = new URL(request.url()).pathname;
      requests.push(`${method} ${path}`);
      if (method === 'GET' && path === '/api/bots') return route.fulfill({ json: { bots: [bot] } });
      if (method === 'GET' && path === '/api/bots/bot') return route.fulfill({ json: bot });
      if (method === 'GET' && path === '/api/bots/bot/schedules')
        return route.fulfill({ json: { schedules: [currentSchedule] } });
      if (method === 'PUT' && path === '/api/bots/bot') {
        const input = request.postDataJSON();
        writes.push(input);
        bot = { ...bot, configuration: input.config, revision: '3' };
        return route.fulfill({ json: bot });
      }
      if (method === 'POST' && path === '/api/bots/bot/pause')
        return route.fulfill({ status: 403, json: { error: '本连接无权修改 Bot' } });
      assert.fail(`Unexpected Bot HTTP ${method} ${path}`);
    });
    await page.routeWebSocket('**/*', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'bot-fixture', protocol_version: 25 });
          case 'model/list':
            return reply({ current: session.model, choices: models });
          case 'session/setChildModel':
          case 'session/setModel': {
            const { session_id, model, expected_revision } = call.params;
            modelWrites.push([call.method, session_id, model, expected_revision]);
            if (session_id === child.id) return reply(null);
            applied =
              call.method === 'session/setModel'
                ? { ...applied, model }
                : { ...applied, child_model: model ?? undefined };
            reply(null);
            return pushSession(applied, String(++revision));
          }
          case 'session/read':
            if (call.params.session_id === child.id) return reply({ ...child, revision: '12' });
            assert.deepEqual(call.params, { session_id: session.id });
            return reply(session);
          case 'watch/close':
            return reply(null);
          case 'watch/open':
            if (call.params.kind === 'catalog') {
              const watchId = `catalog-${++catalogId}`;
              catalogSequence = 0;
              closeCatalog = () =>
                socket.send(
                  JSON.stringify({
                    jsonrpc: '2.0',
                    method: 'watch.closed',
                    params: { watch_id: watchId, reason: 'Overloaded' },
                  }),
                );
              pushCatalog = (...events) =>
                socket.send(
                  JSON.stringify({
                    jsonrpc: '2.0',
                    method: 'watch.events',
                    params: {
                      watch_id: watchId,
                      seq: String(++catalogSequence),
                      events,
                    },
                  }),
                );
              return reply({
                watch_id: watchId,
                seq: '0',
                sessions: [],
                projects,
                bots: [{ session: bot.session, revision: bot.revision }],
              });
            }
            assert.deepEqual(call.params, {
              kind: 'session',
              session_id: session.id,
              branch_id: session.selected_branch_id,
            });
            sequence = 0;
            pushSession = (session, revision) =>
              socket.send(
                JSON.stringify({
                  jsonrpc: '2.0',
                  method: 'watch.events',
                  params: {
                    watch_id: '2',
                    seq: String(++sequence),
                    events: [{ type: 'session.updated', session, revision }],
                  },
                }),
              );
            return reply({
              watch_id: '2',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '2',
                history_head: null,
                tail_closed: true,
                members: [child],
                tasks: [],
                queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
                execution_id: null,
                held_input_ids: [],
                retry: null,
              },
            });
          default:
            assert.fail(`Unexpected Bot RPC ${call.method}`);
        }
      });
    });

    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    assert.equal(await page.getByRole('button', { name: 'Bot 管理' }).count(), 0);
    const botMode = page.getByRole('link', { name: 'Bot', exact: true });
    await botMode.click();
    assert.equal(new URL(page.url()).pathname, '/bots');
    assert.equal(await botMode.getAttribute('aria-current'), 'page');
    const rail = page.getByRole('navigation', { name: 'Bot 列表' });
    const row = rail.locator('[data-bot="bot"]');
    await row.waitFor();
    const railNode = await row.elementHandle();
    await row.focus();
    const running = { ...session, status: 'running', active_started_at: date };
    const done = { ...session, last_result: { kind: 'stopped', reason: { kind: 'end_turn' } } };
    const publishRuntime = (state) =>
      pushCatalog({
        type: 'bot_sessions.updated',
        sessions: [{ session: state, revision: bot.revision }],
        removed: [],
      });
    publishRuntime(running);
    await row.getByRole('img', { name: '运行中' }).waitFor();
    publishRuntime(done);
    const unread = row.getByRole('img', { name: '执行结束，有未读消息' });
    await unread.waitFor();
    assert.ok(await railNode.evaluate((node) => node.isConnected && document.activeElement === node));
    assert.equal(requests.filter((path) => path === 'GET /api/bots').length, 1);
    await row.click();
    assert.equal(new URL(page.url()).pathname, '/sessions/bot');
    await unread.waitFor({ state: 'hidden' });
    assert.equal(await botMode.getAttribute('aria-current'), 'page');
    assert.equal(await row.getAttribute('aria-current'), 'true');
    await page.locator('form.composer textarea').fill('留在 Bot 会话的草稿');
    const originalRow = await row.elementHandle();
    const information = page.getByRole('region', { name: 'Bot 详情' });
    await information.getByText(workspace.name).waitFor();
    await page.getByRole('region', { name: '定时任务' }).getByText(schedule.config.name).waitFor();
    assert.equal(await page.getByText('频道配置', { exact: true }).count(), 0);

    const edit = information.getByRole('button', { name: '编辑 Bot 配置' });
    await edit.focus();
    pushCatalog({
      type: 'bot_sessions.updated',
      sessions: [{ session: { ...session, child_count: 1 }, revision: '2' }],
      removed: [],
    });
    pushSession({ ...session, child_count: 1 }, '2');
    // An equal-revision runtime update must not read the configuration again.
    await information.getByText('1', { exact: true }).waitFor();
    assert.ok(await edit.evaluate((node) => node === document.activeElement));
    await edit.click();
    const dialog = page.getByRole('dialog', { name: '编辑 Bot' });
    await dialog.getByRole('textbox', { name: 'Bot 名称' }).fill('Edited Bot');
    await dialog.locator('.select-trigger[aria-label=模型]').click();
    await page.getByRole('option', { name: 'Other · fixture' }).click();
    await dialog.getByText(projects[0].name, { exact: true }).click();
    assert.ok(await dialog.getByRole('checkbox', { name: projects[0].name }).isChecked());
    await dialog.getByRole('button', { name: '保存 Bot' }).click();
    await dialog.waitFor({ state: 'hidden' });
    await row.getByText('Edited Bot').waitFor();
    assert.ok(await originalRow.evaluate((node) => node.isConnected));
    assert.deepEqual(writes, [
      {
        expected_revision: 2,
        config: { name: 'Edited Bot', model: 'fixture/other', allowed_projects: ['project'], enabled: true },
      },
    ]);
    assert.equal(await page.locator('form.composer textarea').inputValue(), '留在 Bot 会话的草稿');
    assert.ok(await edit.evaluate((node) => node === document.activeElement));

    await information.getByRole('button', { name: '暂停 Bot' }).click();
    await information.getByRole('alert').getByText('本连接无权修改 Bot').waitFor();
    assert.equal(await information.getByRole('button', { name: '恢复 Bot' }).count(), 0);
    assert.deepEqual(requests, [
      'GET /api/bots',
      'GET /api/bots/bot/schedules',
      'PUT /api/bots/bot',
      'POST /api/bots/bot/pause',
    ]);

    bot = { ...bot, revision: '4', configuration: { ...bot.configuration, name: 'Remote Bot' } };
    pushCatalog({
      type: 'bot_sessions.updated',
      sessions: [{ session: { ...session, title: 'Remote Bot' }, revision: '4' }],
      removed: [],
    });
    pushSession({ ...session, title: 'Remote Bot' }, '4');
    await row.getByText('Remote Bot').waitFor();
    assert.ok(await originalRow.evaluate((node) => node.isConnected));
    assert.equal(await page.locator('form.composer textarea').inputValue(), '留在 Bot 会话的草稿');
    assert.equal(requests.filter((path) => path === 'GET /api/bots/bot').length, 1);
    assert.equal(requests.filter((path) => path === 'GET /api/bots/bot/schedules').length, 1);

    const schedules = page.getByRole('region', { name: '定时任务' });
    const scheduleRow = await schedules.getByText(schedule.config.name, { exact: true }).elementHandle();
    await schedules.getByRole('button', { name: '编辑', exact: true }).click();
    await schedules.getByRole('textbox', { name: '名称' }).fill('未保存任务草稿');
    currentSchedule = { ...schedule, running_at: 1780000000 };
    pushCatalog({ type: 'schedules.updated', bot_id: 'bot' });
    await schedules.getByText('运行中', { exact: true }).waitFor();
    assert.equal(await schedules.getByRole('textbox', { name: '名称' }).inputValue(), '未保存任务草稿');
    assert.ok(await scheduleRow.evaluate((node) => node.isConnected));
    bot = { ...bot, revision: '5', configuration: { ...bot.configuration, name: 'Catalog Bot' } };
    pushCatalog({ type: 'bots.updated' });
    await row.getByText('Catalog Bot').waitFor();
    assert.ok(await originalRow.evaluate((node) => node.isConnected));
    assert.equal(requests.filter((path) => path === 'GET /api/bots').length, 2);
    assert.equal(requests.filter((path) => path === 'GET /api/bots/bot/schedules').length, 2);

    await page.setViewportSize({ width: 375, height: 812 });
    await page.locator('#toggle-projects').click();
    const drawer = page.getByRole('dialog', { name: '项目与会话导航' });
    await drawer.getByRole('navigation', { name: 'Bot 列表' }).getByText('Catalog Bot').waitFor();
    await drawer.getByRole('button', { name: '关闭项目侧栏' }).click();
    await drawer.waitFor({ state: 'hidden' });
    await page.setViewportSize({ width: 1440, height: 960 });
    await botMode.click();
    // A completion missed during catalog recovery is a snapshot baseline, not an unread receipt.
    publishRuntime(running);
    await row.getByRole('img', { name: '运行中' }).waitFor();
    bot = { ...bot, session: done };
    closeCatalog();
    await row.getByRole('img', { name: '运行中' }).waitFor({ state: 'hidden' });
    assert.equal(await unread.count(), 0);
    assert.ok(await railNode.evaluate((node) => node.isConnected));

    await page.setViewportSize({ width: 375, height: 812 });
    await page.locator('#toggle-projects').click();
    await drawer.getByRole('link', { name: '项目', exact: true }).click();
    await page.waitForURL('https://flat.test/');
    await drawer.waitFor({ state: 'hidden' });
    await page.locator('#toggle-projects').click();
    await drawer.getByRole('link', { name: 'Bot', exact: true }).click();
    await page.waitForURL('**/bots');
    await drawer.getByText('Catalog Bot', { exact: true }).click();
    await page.waitForURL('**/sessions/bot');
    await drawer.waitFor({ state: 'hidden' });
    assert.equal(await page.locator('form.composer textarea').inputValue(), '留在 Bot 会话的草稿');
    const picker = page.getByRole('button', { name: '切换模型' });
    const input = await page.locator('form.composer textarea').elementHandle();
    const sub = page.getByRole('tab', { name: '子 Agent 模型' });
    const main = page.getByRole('tab', { name: '主模型' });
    const other = page.getByRole('option', { name: 'Other' });
    for (const [width, height] of [
      [1440, 960],
      [812, 375],
      [320, 568],
      [375, 812],
    ]) {
      await page.setViewportSize({ width, height });
      await page.emulateMedia({ colorScheme: width === 375 ? 'dark' : 'light' });
      await picker.click();
      await main.waitFor();
      assert.equal(await main.getAttribute('aria-selected'), 'true');
      assert.equal(await page.getByRole('listbox', { name: '可用模型' }).count(), 1);
      const menu = page.getByRole('dialog', { name: '切换模型' });
      const list = page.getByRole('listbox', { name: '可用模型' });
      const menuBox = await menu.boundingBox();
      const listBox = await list.boundingBox();
      assert.ok(menuBox.y >= 0 && menuBox.y + menuBox.height <= height);
      if (height >= 568) assert.equal(listBox.height, (await other.boundingBox()).height * 6);
      const a = await main.boundingBox();
      const b = await sub.boundingBox();
      assert.ok(a.x + a.width <= b.x + 1 && b.x + b.width <= width && a.y === b.y);
      if (width <= 1050) assert.ok(b.height >= 44);
      await main.focus();
      await page.keyboard.press('ArrowRight');
      await page.getByRole('option', { name: '跟随默认设置' }).waitFor();
      assert.equal((await menu.boundingBox()).height, menuBox.height);
      assert.equal((await list.boundingBox()).height, listBox.height);
      assert.equal(await page.getByRole('listbox', { name: '可用模型' }).count(), 1);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.keyboard.press('Escape');
      await sub.waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.activeElement === document.querySelector('.model-trigger'));
    }
    await picker.click();
    await other.click();
    await page.waitForFunction(() => document.querySelector('.model-trigger')?.textContent === 'Other');
    await picker.click();
    await sub.click();
    await other.click();
    await page.waitForFunction(() => !document.querySelector('.model-trigger').disabled);
    await picker.click();
    await sub.click();
    assert.equal(await other.getAttribute('aria-selected'), 'true');
    const search = page.getByRole('textbox', { name: '搜索模型或供应商' });
    await search.fill('extra');
    await page.locator('.select-trigger[aria-label="选择子 Agent"]').click();
    await page.getByRole('option', { name: 'Reviewer' }).click();
    assert.equal(await search.inputValue(), '');
    await other.click();
    await page.waitForFunction(() => !document.querySelector('.model-trigger').disabled);
    await picker.click();
    await sub.click();
    await page.getByRole('option', { name: '跟随默认设置' }).click();
    await page.waitForFunction(() => !document.querySelector('.model-trigger').disabled);
    assert.deepEqual(modelWrites, [
      ['session/setModel', 'bot', 'fixture/other', '2'],
      ['session/setChildModel', 'bot', 'fixture/other', '3'],
      ['session/setModel', 'child', 'fixture/other', '12'],
      ['session/setChildModel', 'bot', null, '4'],
    ]);
    assert.ok(await input.evaluate((node) => node.isConnected && node.value === '留在 Bot 会话的草稿'));
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
