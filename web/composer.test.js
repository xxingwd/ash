import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('a project draft starts exactly one ordinary session with separate main and child models', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
    const date = '2026-12-08T00:00:00Z';
    const queue = { paused: false, total: 0, version: '0', next: null, entries: [] };
    const models = Promise.withResolvers();
    const start = Promise.withResolvers();
    const calls = [];
    const errors = [];
    let session;
    let catalog;
    let startedInput;
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        calls.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return models.resolve(reply);
          case 'watch/open':
            if (call.params.kind === 'catalog') {
              catalog = socket;
              return reply({ watch_id: 'catalog', seq: '0', projects: [project], sessions: [], bots: [] });
            }
            assert.deepEqual(call.params, { kind: 'session', session_id: session.id, branch_id: 'branch' });
            return reply({
              watch_id: 'session',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: '1',
                tail_closed: false,
                members: [],
                tasks: [],
                queue,
                execution_id: 'execution',
                held_input_ids: [startedInput.id],
                retry: null,
              },
            });
          case 'session/read':
            assert.equal(call.params.session_id, session.id);
            return reply(session);
          case 'session/history':
            return reply({ items: [startedInput], through: '1', more: false });
          case 'session/start': {
            const { session_id, model, input, input_item_id } = call.params;
            session = {
              id: session_id,
              root_id: session_id,
              parent_id: null,
              project_id: project.id,
              selected_branch_id: 'branch',
              name: 'root',
              title: input.content[0].text,
              model,
              child_model: call.params.child_model,
              archived: false,
              created_at: date,
              updated_at: date,
              usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
              queued: 0,
              child_count: 0,
              current_step: null,
              status: 'running',
              active_started_at: date,
              last_result: null,
            };
            startedInput = {
              id: input_item_id,
              position: '1',
              kind: 'message',
              source: { kind: 'user' },
              content: input.content.map((part) => ({ ...part, truncated: false })),
              submission: {
                original_branch_id: 'branch',
                original_mode: 'followup',
                queue_order: '1',
                created_at: date,
              },
            };
            return start.resolve(() => {
              catalog.send(
                JSON.stringify({
                  jsonrpc: '2.0',
                  method: 'watch.events',
                  params: {
                    watch_id: 'catalog',
                    seq: '1',
                    events: [{ type: 'sessions.updated', sessions: [session], removed: [] }],
                  },
                }),
              );
              reply({ session_id, branch_id: 'branch', input_item_id });
            });
          }
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/projects/project');
    const input = page.locator('.composer textarea');
    await input.fill('Keep my project draft');
    const send = page.getByRole('button', { name: '发送消息' });
    assert.ok(await send.isDisabled(), 'a concrete model is required before starting');
    await input.press('Enter');
    assert.equal(calls.filter(({ method }) => method === 'session/start').length, 0);
    (await models.promise)({
      current: 'fixture/first',
      choices: [
        { id: 'fixture/first', name: 'First model', provider: 'fixture', current: true, recent: false },
        { id: 'fixture/other', name: 'Other model', provider: 'fixture', current: false, recent: false },
      ],
    });
    const picker = page.getByRole('button', { name: '切换模型' });
    await picker.click();
    const main = page.getByRole('tab', { name: '主模型' });
    const child = page.getByRole('tab', { name: '子 Agent 模型' });
    assert.equal(await main.getAttribute('aria-selected'), 'true');
    assert.equal(await page.getByRole('listbox').count(), 1);
    assert.equal(await page.getByRole('option', { name: '跟随默认设置' }).count(), 0);
    await page.getByRole('option', { name: 'Other model' }).click();
    await page.waitForFunction(() => document.querySelector('.model-trigger')?.textContent === 'Other model');
    await picker.click();
    await child.click();
    assert.equal(await page.getByRole('listbox').count(), 1);
    assert.equal(
      await page.getByRole('option', { name: '跟随默认设置' }).getAttribute('aria-selected'),
      'true',
    );
    await page.getByRole('option', { name: 'First model' }).click();
    assert.equal(await picker.textContent(), 'Other model');
    assert.equal(await input.inputValue(), 'Keep my project draft');
    await send.click();
    const finish = await start.promise;
    assert.equal(new URL(page.url()).pathname, '/projects/project');
    assert.ok(await send.isDisabled());
    const [request] = calls.filter(({ method }) => method === 'session/start');
    assert.deepEqual(request.params, {
      session_id: session.id,
      project_id: project.id,
      model: 'fixture/other',
      child_model: 'fixture/first',
      input_item_id: startedInput.id,
      input: { content: [{ kind: 'text', text: 'Keep my project draft' }] },
    });
    await input.press('Enter');
    assert.equal(calls.filter(({ method }) => method === 'session/start').length, 1);
    finish();
    await page.waitForURL(`**/sessions/${session.id}`);
    const sidebar = page.locator('[data-sidebar-projects]');
    await sidebar.getByText('Keep my project draft', { exact: true }).waitFor();
    await sidebar.getByRole('img', { name: '运行中' }).waitFor();
    assert.equal(await sidebar.locator('.session-counts').count(), 0);
    await page.locator(`[data-item="${startedInput.id}"]`).getByText('Keep my project draft').waitFor();
    await page.waitForFunction(() => document.querySelector('.composer textarea')?.value === '');
    assert.equal(calls.filter(({ method }) => method === 'session/send').length, 0);
    assert.deepEqual(
      calls.filter(({ method }) => method === 'watch/open').map(({ params }) => params.kind),
      ['catalog', 'session'],
    );
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('a project draft starts on a new branch and recovers its retry after conflict and reload', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
    const date = '2026-12-08T00:00:00Z';
    const queue = { paused: false, total: 0, version: '0', next: null, entries: [] };
    const models = {
      current: 'fixture/model',
      choices: [
        { id: 'fixture/model', name: 'Fixture model', provider: 'fixture', current: true, recent: false },
      ],
    };
    const calls = [];
    const startCalls = [];
    const errors = [];
    let session;
    let startedInput;
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        calls.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        const fail = (message, kind) =>
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              id: call.id,
              error: { code: -32000, message, data: { kind } },
            }),
          );
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply(models);
          case 'watch/open':
            if (call.params.kind === 'catalog')
              return reply({
                watch_id: 'catalog',
                seq: '0',
                projects: [project],
                sessions: session ? [session] : [],
                bots: [],
              });
            assert.ok(session);
            assert.deepEqual(call.params, {
              kind: 'session',
              session_id: session.id,
              branch_id: 'branch',
            });
            return reply({
              watch_id: 'session',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                history_head: '1',
                tail_closed: false,
                members: [],
                tasks: [],
                queue,
                execution_id: 'execution',
                held_input_ids: [startedInput.id],
                retry: null,
              },
            });
          case 'session/read':
            assert.ok(session);
            assert.equal(call.params.session_id, session.id);
            return reply(session);
          case 'session/history':
            return reply({ items: startedInput ? [startedInput] : [], through: '1', more: false });
          case 'session/start': {
            startCalls.push(call.params);
            if (startCalls.length === 1) return fail('分支 feat/new-session 已存在', 'Conflict');
            if (startCalls.length === 2) return socket.close();
            const { session_id, model, input, input_item_id } = call.params;
            session = {
              worktree: { directory: '/fixture-worktree', branch: call.params.git_branch.name },
              id: session_id,
              root_id: session_id,
              parent_id: null,
              project_id: project.id,
              selected_branch_id: 'branch',
              name: 'root',
              title: input.content[0].text,
              model,
              child_model: call.params.child_model,
              archived: false,
              created_at: date,
              updated_at: date,
              usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
              queued: 0,
              child_count: 0,
              current_step: null,
              status: 'running',
              active_started_at: date,
              last_result: null,
            };
            startedInput = {
              id: input_item_id,
              position: '1',
              kind: 'message',
              source: { kind: 'user' },
              content: input.content.map((part) => ({ ...part, truncated: false })),
              submission: {
                original_branch_id: 'branch',
                original_mode: 'followup',
                queue_order: '1',
                created_at: date,
              },
            };
            return reply({ session_id, branch_id: 'branch', input_item_id });
          }
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/projects/project');
    const picker = page.getByRole('button', { name: '切换模型' });
    await picker.click();
    await page.getByRole('tab', { name: '子 Agent 模型' }).click();
    await page.getByRole('option', { name: 'Fixture model' }).click();
    await page.locator('.model-menu').waitFor({ state: 'detached' });
    await page.reload();
    await picker.click();
    await page.getByRole('tab', { name: '子 Agent 模型' }).click();
    await page.getByRole('option', { name: 'Fixture model', selected: true }).waitFor();
    await page.keyboard.press('Escape');
    const branch = page.getByRole('button', { name: '选择新会话分支' });
    await branch.waitFor();
    assert.equal((await branch.textContent()).trim(), '当前分支');
    await branch.click();
    const dialog = page.getByRole('dialog', { name: '新会话分支' });
    await dialog.waitFor();
    await dialog.getByText('沿用项目当前 Git 分支和目录。').waitFor();
    const mode = dialog.getByRole('button', { name: '分支' });
    assert.equal((await mode.textContent()).trim(), '当前分支');
    await mode.click();
    await page.getByRole('option', { name: '新建分支', exact: true }).click();
    await dialog
      .getByText('基于项目当前 HEAD 创建独立 worktree，不切换原目录，也不包含未提交改动。')
      .waitFor();
    await dialog.getByRole('button', { name: '保存' }).click();
    await dialog.getByRole('alert').getByText('请输入分支名称。').waitFor();
    const name = dialog.getByLabel('分支名称');
    await name.fill(' feat/new-session ');
    await dialog.getByRole('button', { name: '保存' }).click();
    await dialog.waitFor({ state: 'detached' });
    assert.equal((await branch.textContent()).trim(), '新分支 feat/new-session');
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '选择新会话分支');
    const input = page.locator('.composer textarea');
    await input.fill('Start on a new branch');
    await page.getByRole('button', { name: '发送消息' }).click();
    await page.getByRole('alert').getByText('分支 feat/new-session 已存在').waitFor();
    assert.equal(await input.inputValue(), 'Start on a new branch');
    assert.equal((await branch.textContent()).trim(), '新分支 feat/new-session');
    assert.ok(await branch.isEnabled());
    assert.equal(startCalls.length, 1);
    assert.deepEqual(startCalls[0].git_branch, { kind: 'new', name: 'feat/new-session' });
    await branch.click();
    const retryDialog = page.getByRole('dialog', { name: '新会话分支' });
    await retryDialog.waitFor();
    assert.equal((await retryDialog.getByRole('button', { name: '分支' }).textContent()).trim(), '新建分支');
    assert.equal(await retryDialog.getByLabel('分支名称').inputValue(), 'feat/new-session');
    await retryDialog.getByLabel('分支名称').fill('feat/retry');
    await retryDialog.getByRole('button', { name: '保存' }).click();
    await retryDialog.waitFor({ state: 'detached' });
    assert.equal((await branch.textContent()).trim(), '新分支 feat/retry');
    await page.getByRole('button', { name: '发送消息' }).click();
    const retry = page.getByRole('button', { name: '确认上次发送' });
    await retry.waitFor();
    assert.equal(startCalls.length, 2);
    assert.equal(startCalls[1].child_model, 'fixture/model');
    assert.deepEqual(startCalls[1].git_branch, { kind: 'new', name: 'feat/retry' });
    const startedId = startCalls[1].session_id;
    await page.reload();
    await retry.waitFor();
    const restored = page.getByRole('button', { name: '选择新会话分支' });
    assert.equal((await restored.textContent()).trim(), '新分支 feat/retry');
    assert.ok(await restored.isDisabled());
    assert.ok(await picker.isDisabled());
    assert.equal(await page.locator('.composer textarea').inputValue(), 'Start on a new branch');
    await retry.click();
    await page.waitForURL(`**/sessions/${startedId}`);
    assert.equal(startCalls.length, 3);
    assert.deepEqual(startCalls[2], startCalls[1]);
    await page.locator(`[data-item="${startedInput.id}"]`).getByText('Start on a new branch').waitFor();
    await page.waitForFunction(() => document.querySelector('.composer textarea')?.value === '');
    assert.equal(await page.getByRole('button', { name: '选择新会话分支' }).count(), 0);
    const heading = page.locator('.conversation-header .header-project');
    assert.match(await heading.textContent(), /feat\/retry/);
    assert.equal(await heading.getAttribute('title'), '/fixture-worktree');
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('branch picker stays reachable on narrow dark layouts and restores focus', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const project = { id: 'project', directory: '/fixture', name: 'Fixture project', archived: false };
    const models = {
      current: 'fixture/model',
      choices: [
        { id: 'fixture/model', name: 'Fixture model', provider: 'fixture', current: true, recent: false },
      ],
    };
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'fixture', protocol_version: 25 });
          case 'model/list':
            return reply(models);
          case 'watch/open':
            return reply({ watch_id: 'catalog', seq: '0', projects: [project], sessions: [], bots: [] });
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.emulateMedia({ colorScheme: 'dark' });
    await page.setViewportSize({ width: 375, height: 812 });
    await page.goto('https://flat.test/projects/project');
    const trigger = page.getByRole('button', { name: '选择新会话分支' });
    await trigger.waitFor();
    assert.ok((await trigger.boundingBox()).height >= 44);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false);
    await trigger.click();
    const dialog = page.getByRole('dialog', { name: '新会话分支' });
    await dialog.waitFor();
    const box = await dialog.boundingBox();
    assert.ok(box.x >= 0 && box.x + box.width <= 375 && box.y >= 0 && box.y + box.height <= 812);
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '选择新会话分支');
    await trigger.click();
    await dialog.waitFor();
    await dialog.getByRole('button', { name: '分支' }).click();
    await page.getByRole('option', { name: '新建分支', exact: true }).click();
    await dialog.getByLabel('分支名称').waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
