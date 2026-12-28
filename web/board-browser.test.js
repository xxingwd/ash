import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test(
  'the board keeps one route-owned preview and updates the original card in place',
  { timeout: 20000 },
  async () => {
    const { browser, page, serve } = await launchBrowser('src/main.tsx');
    try {
      const time = '2026-12-08T00:00:00Z';
      const project = { id: 'project', name: 'Fixture project', directory: '/fixture', archived: false };
      const otherProject = {
        id: 'other-project',
        name: 'Other project',
        directory: '/other',
        archived: false,
      };
      const session = {
        id: 'preview',
        root_id: 'preview',
        parent_id: null,
        project_id: project.id,
        selected_branch_id: 'branch',
        name: 'Fixture session',
        title: 'Fixture session',
        model: 'fixture/model',
        archived: false,
        created_at: time,
        updated_at: time,
        usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
        queued: 0,
        child_count: 0,
        current_step: null,
        status: 'idle',
        active_started_at: null,
        last_result: null,
      };
      const scopes = [];
      const errors = [];
      const closed = Promise.withResolvers();
      let publish;
      let seq = 0;
      const reordered = Promise.withResolvers();
      page.on('pageerror', (error) => errors.push(error.message));
      await serve();
      await page.routeWebSocket('**/*', (socket) => {
        publish = (event) =>
          socket.send(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'watch.events',
              params: {
                watch_id: '1',
                seq: String(++seq),
                events: [event],
              },
            }),
          );
        socket.onMessage((raw) => {
          const { id, method, params } = JSON.parse(raw);
          const resolve = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id, result }));
          switch (method) {
            case 'initialize':
              return resolve({ instance_id: 'board-fixture', protocol_version: 25 });
            case 'model/list':
              return resolve({ current: session.model, choices: [] });
            case 'session/read':
              assert.deepEqual(params, { session_id: session.id });
              return resolve(session);
            case 'watch/open':
              scopes.push(params);
              if (params.kind === 'catalog')
                return resolve({
                  watch_id: '1',
                  seq: '0',
                  bots: [],
                  projects: [project, otherProject],
                  sessions: [session],
                });
              return resolve({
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
                  queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
                  execution_id: null,
                  held_input_ids: [],
                  retry: null,
                },
              });
            case 'project/reorder':
              reordered.resolve(params);
              resolve(null);
              publish({ type: 'projects.updated', projects: [otherProject, project] });
              return;
            case 'watch/close':
              closed.resolve(params);
              return resolve(null);
            default:
              assert.fail(`Unexpected board RPC ${method}`);
          }
        });
      });
      await page.setViewportSize({ width: 1440, height: 960 });
      await page.goto('https://flat.test/');
      const modes = page.getByRole('navigation', { name: '导航模式' });
      const board = modes.getByRole('link', { name: '看板' });
      assert.equal(await modes.getByRole('link', { name: 'Bot' }).getAttribute('href'), '/bots');
      await board.click();
      await page.waitForURL('**/board');
      assert.equal(await board.getAttribute('aria-current'), 'page');
      const projectCards = page.locator('[data-board-project="project"]');
      const card = projectCards.getByRole('button', { name: session.title });
      const child = { ...session, id: 'child', root_id: session.id, parent_id: session.id, title: 'Child' };
      const directory = page.locator('[data-project-directory="/fixture"]');
      const childCard = projectCards.getByRole('button', { name: 'Child' });
      const childRow = directory.getByRole('button', { name: 'Child' });
      publish({ type: 'sessions.updated', sessions: [{ ...session, child_count: 1 }, child], removed: [] });
      await projectCards.getByText('子 Agent 1').waitFor();
      assert.equal(await childCard.count(), 0);
      assert.equal(await childRow.count(), 0);
      const showChildren = page.locator('.board-filters').getByText('显示子 Agent');
      await showChildren.click();
      await childCard.waitFor();
      await directory.getByRole('button', { name: '展开 Fixture session 的子 Agent' }).click();
      await childRow.waitFor();
      const childNode = await childRow.elementHandle();
      publish({ type: 'sessions.updated', sessions: [{ ...child, title: 'Renamed child' }], removed: [] });
      const renamedChild = directory.getByRole('button', { name: 'Renamed child' });
      await renamedChild.waitFor();
      assert.equal(await renamedChild.evaluate((row, before) => row === before, childNode), true);
      await directory.getByRole('button', { name: '折叠 Fixture session 的子 Agent' }).click();
      await renamedChild.waitFor({ state: 'detached' });
      await showChildren.click();
      await projectCards.getByRole('button', { name: 'Renamed child' }).waitFor({ state: 'detached' });
      publish({ type: 'sessions.updated', sessions: [session], removed: [child.id] });
      assert.deepEqual(scopes, [{ kind: 'catalog' }]);
      await card.click();
      await page.waitForURL('**/board/sessions/preview');
      const pane = page.locator('[data-pane="preview"][data-ready="true"]');
      await pane.getByText(session.title).waitFor();
      const rail = page.locator('.right-rail');
      await rail.getByRole('tab', { name: '信息' }).click();
      await rail.getByText('会话概览').waitFor();
      assert.equal(await rail.getByRole('tab').count(), 4);
      const heading = page
        .locator('.board-project-heading')
        .filter({ hasText: 'Fixture project' })
        .getByRole('button')
        .first();
      await heading.focus();
      await heading.press('Shift+F10');
      const projectMenu = page.getByRole('menu', { name: '项目操作' });
      assert.deepEqual(await projectMenu.getByRole('menuitem').allTextContents(), [
        '新建会话',
        '上移项目',
        '下移项目',
        '清理工作树',
        '复制项目路径',
        '移出项目列表',
      ]);
      assert.equal(
        await projectMenu.getByRole('menuitem', { name: '上移项目' }).getAttribute('aria-disabled'),
        'true',
      );
      await projectMenu.getByRole('menuitem', { name: '下移项目' }).click();
      assert.deepEqual(await reordered.promise, { project_id: project.id, before_project_id: null });
      await projectMenu.waitFor({ state: 'hidden' });
      await page.waitForFunction(
        () =>
          document.querySelector('[data-board-project]')?.getAttribute('data-board-project') ===
          'other-project',
      );
      assert.ok(await pane.isHidden());
      const active = { ...session, status: 'running', active_started_at: time };
      publish({ type: 'sessions.updated', sessions: [active], removed: [] });
      await projectCards.locator('.agent-card[data-status="running"]').waitFor();
      publish({
        type: 'sessions.updated',
        sessions: [{ ...session, last_result: { kind: 'stopped', reason: { kind: 'end_turn' } } }],
        removed: [],
      });
      await projectCards.locator('.card-unread').waitFor();
      await card.click();
      await rail.getByRole('tab', { name: '会话', selected: true }).waitFor();
      await pane.waitFor();
      await projectCards.locator('.card-unread').waitFor({ state: 'hidden' });
      await rail.getByRole('tab', { name: '信息' }).click();
      await card.focus();
      await card.evaluate((node) => {
        window.savedBoardCard = node;
      });
      const renamed = { ...session, title: 'Renamed in catalog' };
      publish({ type: 'sessions.updated', sessions: [renamed], removed: [] });
      const updated = projectCards.getByRole('button', { name: renamed.title });
      await updated.waitFor();
      assert.equal(
        await updated.evaluate((node) => node === window.savedBoardCard && node === document.activeElement),
        true,
      );
      assert.deepEqual(scopes, [
        { kind: 'catalog' },
        { kind: 'session', session_id: session.id, branch_id: 'branch' },
      ]);
      await modes.getByRole('link', { name: '项目' }).click();
      await page.waitForURL('https://flat.test/');
      assert.deepEqual(await closed.promise, { watch_id: '2' });
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
    }
  },
);
