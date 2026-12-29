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
        ...Array.from({ length: 6 }, (_, index) => ({
          id: `fixture/extra-${index}`,
          name: `Extra model ${index}${index === 0 ? ' with a very long display name'.repeat(3) : ''}`,
          provider: 'fixture',
          current: false,
          recent: false,
        })),
      ],
    });
    const picker = page.getByRole('button', { name: '切换模型' });
    await picker.click();
    const main = page.getByRole('tab', { name: '主模型' });
    const child = page.getByRole('tab', { name: '子 Agent 模型' });
    assert.equal(await main.getAttribute('aria-selected'), 'true');
    assert.equal(await page.getByRole('listbox').count(), 1);
    assert.equal(await page.getByRole('option', { name: '跟随默认设置' }).count(), 0);
    const list = page.getByRole('listbox', { name: '可用模型' });
    const rows = list.getByRole('option');
    const menu = page.getByRole('dialog', { name: '切换模型' });
    const mainBox = await menu.boundingBox();
    const listBox = await list.boundingBox();
    assert.equal(listBox.height, (await rows.first().boundingBox()).height * 6);
    assert.equal((await rows.nth(6).boundingBox()).y, listBox.y + listBox.height);
    const search = page.getByRole('textbox', { name: '搜索模型或供应商' });
    await search.fill('absent');
    await page.getByText('没有匹配的模型').waitFor();
    assert.equal((await menu.boundingBox()).height, mainBox.height);
    await search.fill('fixture other');
    assert.equal(await rows.count(), 1);
    await search.fill('');
    assert.equal(await rows.count(), 8);
    // Scroll back to an earlier option on click without moving the row between press and release.
    await rows.last().scrollIntoViewIfNeeded();
    await page.getByRole('option', { name: 'Other model' }).click();
    await page.waitForFunction(() => document.querySelector('.model-trigger')?.textContent === 'Other model');
    await picker.click();
    await child.click();
    assert.equal(await page.getByRole('listbox').count(), 1);
    assert.equal(
      await page.getByRole('option', { name: '跟随默认设置' }).getAttribute('aria-selected'),
      'true',
    );
    assert.equal((await menu.boundingBox()).height, mainBox.height);
    assert.equal((await list.boundingBox()).height, listBox.height);
    await search.fill('fixture Extra');
    assert.equal(await rows.count(), 6);
    await search.fill('');
    await list.hover();
    await page.mouse.wheel(0, listBox.height);
    await page.waitForFunction(() => {
      const list = document.querySelector('[role="listbox"]');
      return list.scrollTop > 0 && list.scrollTop + list.clientHeight >= list.scrollHeight;
    });
    assert.ok((await rows.last().boundingBox()).y < listBox.y + listBox.height);
    await rows.last().click();
    await list.waitFor({ state: 'detached' });
    await picker.click();
    await child.click();
    await page.waitForFunction(() => {
      const selected = document.querySelector('[role="option"][aria-selected="true"]');
      const box = selected?.closest('[role="listbox"]')?.getBoundingClientRect();
      return (
        box &&
        selected.textContent.includes('Extra model 5') &&
        selected.getBoundingClientRect().bottom <= box.bottom
      );
    });
    await page.keyboard.press('Escape');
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
      child_model: 'fixture/extra-5',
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

const branchRefs = {
  dirty: true,
  current: 'refs/heads/main',
  branches: [
    'refs/heads/main',
    'refs/heads/release',
    'refs/remotes/origin/main',
    'refs/heads/origin/main',
    'refs/heads/a',
    'refs/heads/b',
    'refs/heads/c',
  ],
};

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
    let checks = 0;
    const errors = [];
    let session;
    let startedInput;
    page.on('pageerror', (error) => errors.push(error.message));
    await serve();
    await page.route('**/api/workspace/git/branches?*', (route) => {
      assert.equal(new URL(route.request().url()).searchParams.get('directory'), '/fixture');
      return route.fulfill({ json: branchRefs });
    });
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
          case 'worktree/verify':
            assert.equal(call.params.session_id, session.id);
            if (++checks === 1) return fail('工作树已切到其他分支，请切回后重试', 'InvalidParams');
            return reply(null);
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
    await page.getByRole('listbox', { name: '可用模型' }).waitFor({ state: 'detached' });
    await page.reload();
    await picker.click();
    await page.getByRole('tab', { name: '子 Agent 模型' }).click();
    await page.getByRole('option', { name: 'Fixture model', selected: true }).waitFor();
    await page.keyboard.press('Escape');
    const branch = page.getByRole('button', { name: '选择新会话分支' });
    await branch.waitFor();
    assert.equal((await branch.textContent()).trim(), '当前分支');
    await branch.click();
    const menu = page.getByRole('dialog', { name: '新会话分支' });
    await menu.waitFor();
    assert.equal(await page.locator('.dialog-overlay, [aria-modal="true"]').count(), 0);
    const buttonBox = await branch.boundingBox();
    const menuBox = await menu.boundingBox();
    assert.ok(Math.abs(buttonBox.x - menuBox.x) < 10 && menuBox.y + menuBox.height < buttonBox.y);
    assert.equal(await menu.getByRole('button', { name: '改用当前分支' }).count(), 0);
    const name = page.getByRole('textbox', { name: '分支名称' });
    const create = menu.getByRole('button', { name: '新建工作树' });
    const base = page.getByRole('button', { name: '基准分支' });
    await base.waitFor();
    assert.equal(await name.count(), 0);
    const top = await create.boundingBox();
    const bottom = await base.boundingBox();
    assert.ok(top.y + top.height <= bottom.y && top.x === bottom.x && top.width === bottom.width);
    assert.equal((await base.textContent()).trim(), '分支main');
    assert.equal(await base.getAttribute('title'), 'main · 当前');
    await base.press('ArrowRight');
    const focused = menu.locator('[role="option"]:focus');
    await focused.filter({ hasText: 'main · 当前' }).waitFor();
    await page.keyboard.press('ArrowDown');
    await focused.filter({ hasText: 'release' }).waitFor();
    await page.keyboard.press('ArrowLeft');
    await menu.locator('.select-menu').waitFor({ state: 'detached' });
    assert.equal(await base.getAttribute('title'), 'main · 当前');
    await base.click();
    const flyout = menu.locator('.select-menu');
    await flyout.waitFor();
    const side = await flyout.boundingBox();
    assert.equal(side.width, menuBox.width);
    assert.ok(side.x >= menuBox.x + menuBox.width);
    assert.ok(Math.abs(side.y + side.height - menuBox.y - menuBox.height) <= 1);
    const search = flyout.getByRole('textbox', { name: '搜索分支' });
    await search.fill('no-match');
    await flyout.getByText('没有匹配项').waitFor();
    await search.fill('');
    await flyout.getByRole('option', { name: 'main · 当前' }).waitFor();
    await search.fill('origin/main');
    assert.equal(await flyout.getByRole('option').count(), 2);
    await page.getByRole('option', { name: 'origin/main · 远端' }).click();
    await flyout.waitFor({ state: 'detached' });
    await name.waitFor();
    await menu.getByText(/原目录有未提交/).waitFor();
    await page.waitForFunction(() => document.activeElement?.getAttribute('placeholder') === '新分支名称');
    assert.equal((await base.textContent()).trim(), '分支origin/main · 远端');
    const save = page.getByRole('button', { name: '确认新分支' });
    assert.ok(await save.isDisabled());
    await page.keyboard.type('main');
    assert.ok(await save.isDisabled());
    await page.getByRole('alert').getByText('本地已存在同名分支。').waitFor();
    for (const invalid of ['feat/bad name', 'feat/../test', 'HEAD', 'foo.lock', 'main/child', 'feat/a[b']) {
      await name.fill(invalid);
      assert.ok(await save.isDisabled(), invalid);
      await name.press('Enter');
      assert.ok(await menu.isVisible());
    }
    await name.fill(' feat/new-session ');
    await save.click();
    await menu.waitFor({ state: 'detached' });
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
    assert.deepEqual(startCalls[0].git_branch, {
      kind: 'new',
      name: 'feat/new-session',
      base: 'refs/remotes/origin/main',
    });
    await branch.click();
    await menu.getByRole('button', { name: '改用当前分支' }).waitFor();
    assert.equal(await name.inputValue(), 'feat/new-session');
    assert.ok(await name.evaluate((node) => node === document.activeElement));
    await base.waitFor();
    assert.equal((await base.textContent()).trim(), '分支origin/main · 远端');
    await base.click();
    await page.getByRole('option', { name: 'release' }).click();
    await page.waitForFunction(() => document.activeElement?.getAttribute('placeholder') === '新分支名称');
    await name.fill('feat/retry');
    await name.press('Enter');
    await menu.waitFor({ state: 'detached' });
    assert.equal(startCalls.length, 1);
    assert.equal(await input.inputValue(), 'Start on a new branch');
    assert.equal((await branch.textContent()).trim(), '新分支 feat/retry');
    await page.getByRole('button', { name: '发送消息' }).click();
    const retry = page.getByRole('button', { name: '确认上次发送' });
    await retry.waitFor();
    assert.equal(startCalls.length, 2);
    assert.equal(startCalls[1].child_model, 'fixture/model');
    assert.deepEqual(startCalls[1].git_branch, {
      kind: 'new',
      name: 'feat/retry',
      base: 'refs/heads/release',
    });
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
    const heading = page.getByRole('button', { name: '工作树 feat/retry' });
    assert.match(await heading.textContent(), /feat\/retry/);
    assert.equal(await heading.getAttribute('title'), '/fixture-worktree');
    await page.evaluate(() =>
      Object.defineProperty(navigator, 'clipboard', {
        value: {
          writeText: async (text) => {
            window.copiedPath = text;
          },
        },
      }),
    );
    for (const width of [1440, 320]) {
      await page.setViewportSize({ width, height: 568 });
      await heading.click();
      const details = page.getByRole('dialog', { name: '当前工作树' });
      await details.getByText('/fixture-worktree', { exact: true }).waitFor();
      if (width === 1440) {
        assert.match(await details.getByRole('alert').textContent(), /切回后重试/);
        await details.getByRole('button', { name: '重新检查' }).click();
      }
      await details.getByText('目录和分支匹配').waitFor();
      await details.getByRole('button', { name: '复制工作树路径' }).click();
      assert.equal(await page.evaluate(() => window.copiedPath), '/fixture-worktree');
      await page.keyboard.press('Escape');
      await details.waitFor({ state: 'hidden' });
    }
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});

await test('branch picker stays reachable on narrow dark layouts and restores focus', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx', { hasTouch: true });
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
    let requests = 0;
    let refs = branchRefs;
    await page.route('**/api/workspace/git/branches?*', (route) => {
      if (++requests === 1) return route.fulfill({ status: 400, json: { error: '读取失败' } });
      return route.fulfill({ json: refs });
    });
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
    assert.equal(requests, 0);
    await trigger.press('Enter');
    const menu = page.getByRole('dialog', { name: '新会话分支' });
    await menu.waitFor();
    const box = await menu.boundingBox();
    assert.ok(box.x >= 0 && box.x + box.width <= 375 && box.y >= 0 && box.y + box.height <= 812);
    const create = menu.getByRole('button', { name: '新建工作树' });
    await create.press('Enter');
    const confirm = menu.getByRole('button', { name: '确认新分支' });
    assert.ok((await confirm.boundingBox()).height >= 44);
    const name = page.getByRole('textbox', { name: '分支名称' });
    await name.fill('feat/discard');
    await page.getByText('读取失败').waitFor();
    assert.ok(await confirm.isDisabled());
    await page.getByRole('button', { name: '重新读取分支' }).click();
    const base = page.getByRole('button', { name: '基准分支' });
    await base.click();
    await page.getByRole('option', { name: 'release' }).waitFor();
    const above = await menu.locator('.select-menu').boundingBox();
    const recovered = await menu.boundingBox();
    assert.equal(above.width, recovered.width);
    assert.ok(above.x >= 0 && above.x + above.width <= 375 && above.y >= 0);
    assert.ok(above.y + above.height <= recovered.y);
    await page.keyboard.press('Escape');
    await page.getByRole('option', { name: 'release' }).waitFor({ state: 'hidden' });
    assert.equal(await name.inputValue(), 'feat/discard');
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '选择新会话分支');
    assert.equal((await trigger.textContent()).trim(), '当前分支');
    await trigger.tap();
    await create.tap();
    assert.equal(await name.inputValue(), '');
    await base.waitFor();
    assert.equal((await menu.boundingBox()).width, box.width);
    const [source, input, check] = await Promise.all([base, name, confirm].map((item) => item.boundingBox()));
    assert.ok(input.y + input.height <= source.y);
    assert.equal(input.y, check.y);
    assert.ok(input.x + input.width <= check.x);
    await name.fill('feat/new');
    await name.press('Enter');
    await menu.waitFor({ state: 'detached' });
    assert.equal((await trigger.textContent()).trim(), '新分支 feat/new');
    refs = { dirty: false, current: 'refs/heads/release', branches: ['refs/heads/release'] };
    await trigger.click();
    assert.match(await trigger.getAttribute('title'), /main/);
    await page.getByText(/基准分支 main 已不存在/).waitFor();
    assert.equal(await menu.getByText(/原目录有未提交/).count(), 0);
    assert.equal((await base.textContent()).trim(), '分支选择');
    assert.ok(await confirm.isDisabled());
    await base.click();
    await page.getByRole('option', { name: 'release · 当前' }).click();
    assert.ok(await confirm.isEnabled());
    await name.fill('feat/unsaved');
    await page.getByRole('button', { name: '切换模型' }).click();
    await page.getByRole('listbox', { name: '可用模型' }).waitFor();
    await menu.waitFor({ state: 'detached' });
    assert.equal((await trigger.textContent()).trim(), '新分支 feat/new');
    await page.setViewportSize({ width: 320, height: 568 });
    await page.evaluate(() => document.documentElement.style.setProperty('--text-scale', '150%'));
    const longRef = 'refs/heads/feature/long-name-for-the-current-branch';
    refs = { dirty: false, current: longRef, branches: [longRef, 'refs/heads/main'] };
    await trigger.click();
    await base.waitFor();
    await base.click();
    const longOption = page.getByRole('option', {
      name: 'feature/long-name-for-the-current-branch · 当前',
      exact: true,
    });
    await longOption.click();
    const narrowInput = await name.boundingBox();
    const narrowBase = await base.boundingBox();
    assert.ok(narrowInput.y + narrowInput.height <= narrowBase.y && narrowInput.width >= 120);
    assert.ok(await menu.evaluate((node) => node.scrollWidth <= node.clientWidth));
    await menu.getByRole('button', { name: '改用当前分支' }).click();
    await menu.waitFor({ state: 'detached' });
    assert.equal((await trigger.textContent()).trim(), '当前分支');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
