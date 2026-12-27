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
const expiredOnce = {
  id: 'once-task',
  bot_id: session.id,
  revision: 1,
  config: {
    name: '到期单次',
    enabled: false,
    trigger: { kind: 'once', at: 1780000000000 },
    action: { kind: 'prompt', prompt: 'ping' },
  },
  next_at: 1780000000000,
  running_at: null,
  last_run: null,
};

await test('the schedule form edits triggers and confirms code actions', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const errors = [];
    const writes = [];
    let schedules = [expiredOnce];
    const bot = {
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
      if (method === 'GET' && path === '/api/bots') return route.fulfill({ json: { bots: [bot] } });
      if (method === 'GET' && path === '/api/bots/bot') return route.fulfill({ json: bot });
      if (method === 'GET' && path === '/api/bots/bot/schedules')
        return route.fulfill({ json: { schedules } });
      if (method === 'POST' && path === '/api/bots/bot/schedules') {
        const config = request.postDataJSON();
        writes.push({ method, url: path, headers: request.headers(), body: config });
        const saved = {
          id: `schedule-${schedules.length + 1}`,
          bot_id: session.id,
          revision: 1,
          config,
          next_at: config.trigger.kind === 'once' ? config.trigger.at : Date.now() + 60000,
          running_at: null,
          last_run: null,
        };
        schedules = [...schedules, saved];
        return route.fulfill({ json: saved });
      }
      const match = path.match(/^\/api\/bots\/bot\/schedules\/([^/]+)$/);
      if (method === 'PUT' && match) {
        const input = request.postDataJSON();
        writes.push({ method, url: path, headers: request.headers(), body: input });
        const current = schedules.find((schedule) => schedule.id === decodeURIComponent(match[1]));
        assert.ok(current);
        const saved = {
          ...current,
          revision: current.revision + 1,
          config: input.config,
          next_at: input.config.trigger.kind === 'once' ? input.config.trigger.at : Date.now() + 60000,
        };
        schedules = schedules.map((schedule) => (schedule.id === saved.id ? saved : schedule));
        return route.fulfill({ json: saved });
      }
      assert.fail(`Unexpected schedule HTTP ${method} ${path}`);
    });
    await page.routeWebSocket('**/*', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'schedule-fixture', protocol_version: 25 });
          case 'model/list':
            return reply({ current: session.model, choices: [] });
          case 'session/read':
            assert.deepEqual(call.params, { session_id: session.id });
            return reply(session);
          case 'watch/close':
            return reply(null);
          case 'watch/open':
            if (call.params.kind === 'catalog')
              return reply({
                watch_id: 'catalog-1',
                seq: '0',
                sessions: [],
                projects,
                bots: [{ session: bot.session, revision: bot.revision }],
              });
            assert.deepEqual(call.params, {
              kind: 'session',
              session_id: session.id,
              branch_id: session.selected_branch_id,
            });
            return reply({
              watch_id: '2',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '2',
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
          default:
            assert.fail(`Unexpected schedule RPC ${call.method}`);
        }
      });
    });

    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/');
    await page.getByRole('link', { name: 'Bot', exact: true }).click();
    await page.locator('[data-bot="bot"]').click();
    const section = page.getByRole('region', { name: '定时任务' });
    const expiredRow = section.locator('li').filter({ hasText: '到期单次' });
    await expiredRow.waitFor();
    await expiredRow.getByText(/已停用 · 单次/).waitFor();
    await expiredRow.getByText(/触发时间：/).waitFor();

    // Invalid cron input never reaches REST; a five-field expression is normalized before saving.
    await section.getByRole('button', { name: '添加任务' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Cron job');
    await section.getByRole('button', { name: '触发方式' }).click();
    await page.getByRole('option', { name: 'Cron', exact: true }).click();
    await section.getByRole('textbox', { name: 'Cron 表达式', exact: true }).fill('0 9 * *');
    await section.getByRole('textbox', { name: '时区', exact: true }).fill('Not/AZone');
    await section.getByRole('textbox', { name: '提示词', exact: true }).fill('check');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '触发条件' }).waitFor();
    assert.equal(writes.length, 0);
    await section.getByRole('textbox', { name: 'Cron 表达式', exact: true }).fill('0  9 * * *');
    await section.getByRole('textbox', { name: '时区', exact: true }).fill('Asia/Shanghai');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const cronRow = section.locator('li').filter({ hasText: 'Cron job' });
    await cronRow.waitFor();
    assert.deepEqual(writes[0].body.trigger, {
      kind: 'cron',
      expression: '0 9 * * *',
      timezone: 'Asia/Shanghai',
    });
    assert.deepEqual(writes[0].body.action, { kind: 'prompt', prompt: 'check' });
    assert.equal('x-ash-confirm-script' in writes[0].headers, false);
    await cronRow.getByText(/Cron 0 9 \* \* \*（Asia\/Shanghai）/).waitFor();

    // A once code task keeps the default timeout and requires explicit host confirmation.
    await section.getByRole('button', { name: '添加任务' }).click();
    await section.getByRole('textbox', { name: '名称', exact: true }).fill('Once code');
    await section.getByRole('button', { name: '触发方式' }).click();
    await page.getByRole('option', { name: '单次', exact: true }).click();
    await section.getByLabel('触发时间', { exact: true }).fill('2027-01-02T03:04:05');
    await section.getByRole('button', { name: '动作类型' }).click();
    await page.getByRole('option', { name: '代码', exact: true }).click();
    await section.getByRole('textbox', { name: '代码', exact: true }).fill('text("once")');
    assert.equal(await section.getByRole('spinbutton', { name: '超时（秒）' }).inputValue(), '30');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '确认代码执行风险' }).waitFor();
    assert.equal(writes.length, 1);
    await section.getByText('我确认此代码可使用宿主权限执行命令', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    const onceRow = section.locator('li').filter({ hasText: 'Once code' });
    await onceRow.waitFor();
    assert.deepEqual(writes[1].body.trigger, {
      kind: 'once',
      at: new Date('2027-01-02T03:04:05').getTime(),
    });
    assert.deepEqual(writes[1].body.action, {
      kind: 'code',
      code: 'text("once")',
      timeout_seconds: 30,
    });
    assert.equal(writes[1].headers['x-ash-confirm-script'], 'true');
    await onceRow.getByText(/单次/).waitFor();
    await onceRow.getByText(/代码/).waitFor();

    // Disabling code is allowed without confirmation; re-enabling reopens the confirmed form.
    await onceRow.getByRole('button', { name: '停用', exact: true }).click();
    await onceRow.getByText(/已停用/).waitFor();
    assert.equal(writes[2].method, 'PUT');
    assert.equal(writes[2].body.config.enabled, false);
    assert.equal('x-ash-confirm-script' in writes[2].headers, false);
    await onceRow.getByRole('button', { name: '启用', exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await section.getByRole('alert').filter({ hasText: '确认代码执行风险' }).waitFor();
    assert.equal(writes.length, 3);
    await section.getByText('我确认此代码可使用宿主权限执行命令', { exact: true }).click();
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await onceRow.getByText(/已启用/).waitFor();
    assert.equal(writes[3].headers['x-ash-confirm-script'], 'true');
    assert.equal(writes[3].body.config.enabled, true);
    assert.equal(writes[3].body.expected_revision, 2);

    // Editing an existing cron prompt loads its trigger values and updates without confirmation.
    await cronRow.getByRole('button', { name: '编辑', exact: true }).click();
    assert.equal(
      await section.getByRole('textbox', { name: 'Cron 表达式', exact: true }).inputValue(),
      '0 9 * * *',
    );
    assert.equal(
      await section.getByRole('textbox', { name: '时区', exact: true }).inputValue(),
      'Asia/Shanghai',
    );
    await section.getByRole('textbox', { name: 'Cron 表达式', exact: true }).fill('*/5 * * * *');
    await section.getByRole('button', { name: '保存', exact: true }).click();
    await cronRow.getByText(/Cron \*\/5 \* \* \* \*/).waitFor();
    assert.deepEqual(writes[4].body.config.trigger, {
      kind: 'cron',
      expression: '*/5 * * * *',
      timezone: 'Asia/Shanghai',
    });
    assert.equal('x-ash-confirm-script' in writes[4].headers, false);

    await page.setViewportSize({ width: 375, height: 812 });
    if (await page.locator('#toggle-agents').isVisible()) await page.locator('#toggle-agents').click();
    await section.getByText('Once code', { exact: true }).waitFor();
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
      false,
      'No horizontal page overflow',
    );
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
