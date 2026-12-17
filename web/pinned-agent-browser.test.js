import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test(
  'pinned Agent tabs retain the exact member and only own a visible noncurrent watch',
  { timeout: 30000 },
  async () => {
    const { browser, page, serve } = await launchBrowser('src/main.tsx');
    try {
      await serve();
      const project = { id: 'project', directory: '/fixture', name: 'Fixture', archived: false };
      const date = '2026-12-08T00:00:00Z';
      const row = (id, extra = {}) => ({
        id,
        root_id: 'root',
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
        ...extra,
      });
      const root = row('root', { child_count: 1 });
      let child = row('child', {
        parent_id: 'root',
        usage: { input_tokens: 17, output_tokens: 19, generation_ms: 0 },
      });
      const opened = [],
        closed = [],
        reads = [],
        errors = [];
      let serial = 0,
        publish;
      page.on('pageerror', (error) => errors.push(error.message));
      await page.routeWebSocket('**/*', (socket) => {
        publish = (watch_id, seq, events) =>
          socket.send(
            JSON.stringify({ jsonrpc: '2.0', method: 'watch.events', params: { watch_id, seq, events } }),
          );
        socket.onMessage((raw) => {
          const call = JSON.parse(raw);
          const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
          switch (call.method) {
            case 'initialize':
              return reply({ instance_id: 'fixture', protocol_version: 24 });
            case 'model/list':
              return reply({ current: root.model, choices: [] });
            case 'session/read':
              reads.push(call.params.session_id);
              return reply(call.params.session_id === root.id ? root : child);
            case 'watch/open': {
              const watch_id = String(++serial);
              opened.push({ watch_id, ...call.params });
              if (call.params.kind === 'catalog')
                return reply({ watch_id, seq: '0', bots: [], projects: [project], sessions: [root] });
              const session = call.params.session_id === root.id ? root : child;
              assert.equal(call.params.branch_id, session.selected_branch_id);
              return reply({
                watch_id,
                seq: '0',
                live_items: [],
                state: {
                  session,
                  revision: '1',
                  history_head: session === child ? '123' : null,
                  tail_closed: true,
                  members: [root, child],
                  tasks: [],
                  queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
                  execution_id: null,
                  held_input_ids: [],
                  retry: null,
                },
              });
            }
            case 'watch/close':
              closed.push(call.params.watch_id);
              return reply(null);
            default:
              assert.fail(`Unexpected RPC ${call.method}`);
          }
        });
      });
      await page.setViewportSize({ width: 1440, height: 960 });
      await page.goto('https://flat.test/');
      await page.locator('[data-sidebar-projects] [data-session="root"]').click();
      const rail = page.locator('.right-rail');
      const info = rail.getByRole('tabpanel', { name: '信息' });
      await info.getByRole('button', { name: '固定 root 面板' }).click();
      const rootTab = rail.getByRole('tab', { name: 'root', exact: true });
      await rootTab.waitFor();
      const rootPanel = rail.getByRole('tabpanel', { name: 'root', exact: true });
      await rootPanel.getByRole('button', { name: '固定 child 面板' }).waitFor();
      assert.deepEqual(reads, ['root']);
      assert.deepEqual(
        opened.map(({ kind, session_id }) => [kind, session_id]),
        [
          ['catalog', undefined],
          ['session', 'root'],
        ],
      );
      await rootPanel.getByRole('button', { name: '固定 child 面板' }).click();
      const childTab = rail.getByRole('tab', { name: 'child', exact: true });
      const childPanel = rail.getByRole('tabpanel', { name: 'child', exact: true });
      await childPanel.getByText('17 入 · 19 出').waitFor();
      assert.deepEqual(reads, ['root', 'child']);
      assert.equal(opened.at(-1).session_id, 'child');
      const childHandle = await childTab.elementHandle();
      const fold = childPanel.getByRole('button', { name: '收起 root' });
      await fold.click();
      child = { ...child, usage: { input_tokens: 30, output_tokens: 40, generation_ms: 0 } };
      publish(opened.at(-1).watch_id, '1', [{ type: 'session.updated', session: child, revision: '2' }]);
      await childPanel.getByText('30 入 · 40 出').waitFor();
      await rootTab.click();
      await page.waitForFunction(() =>
        document.querySelector('[role="tab"][aria-selected="true"]')?.textContent.includes('root'),
      );
      assert.deepEqual(closed, ['3']);
      await childTab.click();
      await childPanel.getByText('30 入 · 40 出').waitFor();
      // Cached state may be displayed until the exact fresh observation completes.
      await childPanel.getByRole('button', { name: '展开 root' }).waitFor();
      await page.waitForFunction(() =>
        document.querySelector('[role="tab"][aria-selected="true"]')?.textContent.includes('child'),
      );
      await rail.getByRole('button', { name: '关闭 child' }).click();
      await childTab.waitFor({ state: 'detached' });
      assert.ok(!(await childHandle.evaluate((node) => node.isConnected)));
      assert.deepEqual(closed, ['3', '4']);
      assert.equal(new URL(page.url()).pathname, '/sessions/root');
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
    }
  },
);
