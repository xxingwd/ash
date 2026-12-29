import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('sidebar and board share exact session menu actions without replacing the current pane', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    await serve();
    const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
    const date = '2026-12-08T00:00:00Z';
    const row = (id) => ({
      id,
      root_id: id,
      parent_id: null,
      project_id: project.id,
      selected_branch_id: `${id}-branch`,
      name: id,
      title: id,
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
    });
    const first = { ...row('first'), worktree: { branch: 'feat/shared', directory: '/tree' } },
      second = row('second'),
      third = row('third'),
      fourth = row('fourth');
    const child = { ...row('child'), root_id: first.id, parent_id: first.id };
    const sessions = new Map([
      [first.id, first],
      [second.id, second],
      [third.id, third],
      [fourth.id, fourth],
      [child.id, child],
    ]);
    const requests = [];
    const archived = Promise.withResolvers();
    const sendArchive = Promise.withResolvers();
    let notification;
    let catalogWatch;
    let serial = 0;
    let seq = 0;
    const revisions = new Map([
      [first.id, '1'],
      [second.id, '42'],
      [third.id, '43'],
      [fourth.id, '44'],
      [child.id, '2'],
    ]);
    await page.routeWebSocket('**/*', (socket) => {
      notification = (watch_id, events) =>
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: { watch_id, seq: String(++seq), events },
          }),
        );
      socket.onMessage(async (raw) => {
        const call = JSON.parse(raw);
        requests.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ instance_id: 'menu-fixture', protocol_version: 25 });
          case 'model/list':
            return reply({ current: first.model, choices: [] });
          case 'session/read':
            return reply({
              ...sessions.get(call.params.session_id),
              revision: revisions.get(call.params.session_id),
            });
          case 'watch/open': {
            const id = String(++serial);
            if (call.params.kind === 'catalog') {
              catalogWatch = id;
              return reply({
                watch_id: id,
                seq: '0',
                bots: [],
                projects: [project],
                sessions: [...sessions.values()].filter((row) => !row.parent_id),
              });
            }
            const current = sessions.get(call.params.session_id);
            assert.equal(call.params.branch_id, current.selected_branch_id);
            return reply({
              watch_id: id,
              seq: '0',
              live_items: [],
              state: {
                session: current,
                revision: revisions.get(current.id),
                history_head: null,
                tail_closed: true,
                members: current.root_id === first.id ? [first, child] : [],
                tasks: [],
                queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
                execution_id: null,
                held_input_ids: [],
                retry: null,
              },
            });
          }
          case 'watch/close':
            return reply(null);
          case 'session/rename': {
            assert.deepEqual(call.params, {
              session_id: second.id,
              title: 'Renamed second',
              expected_revision: '42',
            });
            const renamed = { ...sessions.get(second.id), title: call.params.title };
            sessions.set(second.id, renamed);
            revisions.set(second.id, '43');
            reply(null);
            notification(catalogWatch, [{ type: 'sessions.updated', sessions: [renamed], removed: [] }]);
            return;
          }
          case 'session/archiveBatch': {
            assert.deepEqual(call.params, {
              project_id: project.id,
              sessions: [
                { session_id: fourth.id, expected_revision: '44' },
                { session_id: third.id, expected_revision: '43' },
              ],
            });
            sessions.delete(third.id);
            sessions.delete(fourth.id);
            reply(null);
            notification(catalogWatch, [
              { type: 'sessions.updated', sessions: [], removed: [third.id, fourth.id] },
            ]);
            return;
          }
          case 'session/delete': {
            assert.deepEqual(call.params, { session_id: first.id, expected_revision: '1' });
            sessions.delete(first.id);
            sessions.delete(child.id);
            reply(null);
            notification(catalogWatch, [{ type: 'sessions.updated', sessions: [], removed: [first.id] }]);
            return;
          }
          case 'worktree/unused':
            return reply([{ worktree_id: 'orphan', branch: 'feat/unused', directory: '/worktrees/orphan' }]);
          case 'worktree/remove':
            assert.deepEqual(call.params, {
              project_id: project.id,
              worktree_id: 'orphan',
              branch: 'feat/unused',
            });
            return reply(null);
          case 'session/setArchived': {
            archived.resolve(call.params);
            await sendArchive.promise;
            reply(null);
            sessions.delete(second.id);
            notification(catalogWatch, [{ type: 'sessions.updated', removed: [second.id], sessions: [] }]);
            return;
          }
          default:
            assert.fail(`Unexpected ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.addInitScript(() => localStorage.setItem('ash.sidebar.project.%2Ffixture', '1'));
    await page.goto('https://flat.test/');
    const sidebar = page.locator('[data-sidebar-projects]');
    const firstRow = sidebar.locator('[data-session="first"]');
    const secondRow = sidebar.locator('[data-session="second"]');
    const heading = sidebar.locator('[data-project-label="/fixture"]');
    await heading.waitFor();
    assert.equal(await sidebar.locator('[data-session]').count(), 0);
    await heading.click({ button: 'right' });
    await page.getByRole('menuitem', { name: '清理工作树' }).click();
    const cleanup = page.getByRole('dialog', { name: '清理工作树' });
    const confirmCleanup = cleanup.getByRole('button', { name: '确认移除工作树' });
    const chooseTree = cleanup.getByRole('button', { name: '选择工作树' });
    await chooseTree.waitFor();
    assert.equal(await confirmCleanup.count(), 0);
    await chooseTree.click();
    await page.getByRole('option', { name: 'feat/unused' }).press('Enter');
    await cleanup.getByText(/worktrees\/orphan/).waitFor();
    assert.equal(requests.filter((c) => c.method === 'worktree/remove').length, 0);
    await confirmCleanup.click();
    await cleanup.getByText('没有可清理的工作树').waitFor();
    await cleanup.getByRole('button', { name: '关闭' }).click();
    await cleanup.waitFor({ state: 'hidden' });
    await heading.press('ArrowRight');
    const mounted = await firstRow.elementHandle();
    await heading.press('ArrowLeft');
    await firstRow.waitFor({ state: 'hidden' });
    await heading.press('ArrowRight');
    assert.ok(await firstRow.evaluate((row, prior) => row === prior, mounted));
    await page.keyboard.press('Control+k');
    const palette = page.getByRole('dialog', { name: '命令面板' });
    await palette.getByRole('combobox').fill('工作树 feat/shared /tree');
    const result = palette.getByRole('option', { name: 'first', exact: true });
    assert.match(await result.textContent(), /feat\/shared/);
    await result.click();
    await page.waitForURL('**/sessions/first');
    const input = page.locator('[data-pane="primary"] .composer textarea');
    await input.fill('Keep the original draft');
    const original = await input.elementHandle();
    const originalRow = await firstRow.elementHandle();
    const menu = page.getByRole('menu', { name: '会话操作' });
    await secondRow.focus();
    await secondRow.press('Shift+F10');
    await menu.waitFor();
    assert.deepEqual(await menu.getByRole('menuitem').allTextContents(), [
      '重命名',
      '复制会话',
      '归档会话',
      '归档此会话及以下会话',
      '删除会话',
    ]);
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('data-session') === 'second');
    await secondRow.click({ button: 'right' });
    await menu.getByRole('menuitem', { name: '归档会话' }).click();
    const dialog = page.getByRole('alertdialog', { name: '归档会话' });
    await dialog.waitFor();
    assert.match(await dialog.textContent(), /second/);
    await dialog.getByRole('button', { name: '取消' }).click();
    await dialog.waitFor({ state: 'hidden' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('data-session') === 'second');
    assert.equal(requests.filter(({ method }) => method === 'session/setArchived').length, 0);
    await secondRow.click({ button: 'right' });
    await menu.getByRole('menuitem', { name: '重命名' }).click();
    const rename = page.getByRole('dialog', { name: '重命名会话' });
    const renameInput = rename.getByRole('textbox', { name: '会话名称' });
    await renameInput.waitFor();
    assert.equal(await renameInput.inputValue(), 'second');
    await renameInput.fill('Renamed second');
    await rename.getByRole('button', { name: '保存' }).click();
    await rename.waitFor({ state: 'hidden' });
    await secondRow.getByText('Renamed second').waitFor();
    assert.equal(await input.inputValue(), 'Keep the original draft');
    await secondRow.click({ button: 'right' });
    await menu.getByRole('menuitem', { name: '归档会话' }).click();
    await dialog.getByRole('button', { name: '归档会话', exact: true }).click();
    assert.deepEqual(await archived.promise, {
      session_id: second.id,
      archived: true,
      expected_revision: '43',
    });
    assert.ok(await dialog.getByRole('button', { name: '正在归档…' }).isDisabled());
    assert.deepEqual(
      requests.filter(({ method }) => method === 'watch/open').map(({ params }) => params),
      [{ kind: 'catalog' }, { kind: 'session', session_id: first.id, branch_id: first.selected_branch_id }],
    );
    assert.deepEqual(
      requests.filter(({ method }) => method === 'watch/close').map(({ params }) => params),
      [],
    );
    sendArchive.resolve();
    await secondRow.waitFor({ state: 'detached' });
    await dialog.waitFor({ state: 'hidden' });
    assert.equal(new URL(page.url()).pathname, '/sessions/first');
    assert.equal(await input.inputValue(), 'Keep the original draft');
    assert.ok(await original.evaluate((node) => node.isConnected));
    assert.ok(await originalRow.evaluate((node) => node.isConnected));
    const fourthRow = sidebar.locator('[data-session="fourth"]');
    await fourthRow.click({ button: 'right' });
    await menu.getByRole('menuitem', { name: '归档此会话及以下会话' }).click();
    const batch = page.getByRole('alertdialog', { name: '批量归档会话' });
    await batch.waitFor();
    assert.match(await batch.textContent(), /2 个会话/);
    await batch.getByRole('button', { name: '确认归档' }).click();
    await batch.waitFor({ state: 'hidden' });
    await fourthRow.waitFor({ state: 'detached' });
    assert.ok(await original.evaluate((node) => node.isConnected));
    await page.getByRole('navigation', { name: '导航模式' }).getByRole('link', { name: '看板' }).click();
    const card = page.locator('[data-board-project] .agent-card[data-session="first"]');
    await card.click({ button: 'right' });
    await menu.waitFor();
    assert.deepEqual(await menu.getByRole('menuitem').allTextContents(), [
      '重命名',
      '复制会话',
      '归档会话',
      '删除会话',
    ]);
    await menu.getByRole('menuitem', { name: '复制会话' }).click();
    const copy = page.getByRole('alertdialog', { name: '复制会话' });
    await copy.waitFor();
    assert.match(await copy.textContent(), /first/);
    assert.match(await copy.textContent(), /共用工作树「feat\/shared」.*未提交/);
    await copy.getByRole('button', { name: '取消' }).click();
    await copy.waitFor({ state: 'hidden' });
    assert.equal(requests.filter(({ method }) => method === 'session/copy').length, 0);
    await page.getByRole('navigation', { name: '导航模式' }).getByRole('link', { name: '项目' }).click();
    await page.locator('[data-collaboration="child"] .agent-row').click();
    await page.waitForFunction(() => location.pathname === '/sessions/child');
    await input.fill('Child draft');
    await firstRow.click({ button: 'right' });
    await menu.getByRole('menuitem', { name: '删除会话' }).click();
    const remove = page.getByRole('alertdialog', { name: '永久删除会话' });
    await remove.waitFor();
    assert.match(await remove.textContent(), /无法恢复.*工作树.*保留/);
    await remove.getByRole('button', { name: '永久删除' }).click();
    await remove.waitFor({ state: 'hidden' });
    await firstRow.waitFor({ state: 'detached' });
    await page.waitForFunction(() => location.pathname === '/');
    await page.waitForFunction(async () => {
      const db = await new Promise((resolve, reject) => {
        const open = indexedDB.open('ash-recovery');
        open.onsuccess = () => resolve(open.result);
        open.onerror = () => reject(open.error);
      });
      const values = await Promise.all(
        ['first', 'child'].map(
          (id) =>
            new Promise((resolve, reject) => {
              const req = db
                .transaction('recovery')
                .objectStore('recovery')
                .get(`ash.flatDraft.branch:${id}:${id}-branch`);
              req.onsuccess = () => resolve(req.result);
              req.onerror = () => reject(req.error);
            }),
        ),
      );
      db.close();
      return values.every((record) => record?.value === null);
    });
  } finally {
    await browser.close();
  }
});
