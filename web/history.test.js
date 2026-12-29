import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('older history uses a fixed Item cut and preserves the visible anchor while new replies arrive', async () => {
  const { browser, page, serve } = await launchBrowser('src/main.tsx');
  try {
    const date = '2026-12-08T00:00:00Z';
    const project = { id: 'project', directory: '/fixture', name: 'History fixture', archived: false };
    const scope = { session_id: 'session', branch_id: 'branch' };
    const session = {
      id: scope.session_id,
      root_id: scope.session_id,
      parent_id: null,
      project_id: project.id,
      selected_branch_id: scope.branch_id,
      name: 'History fixture',
      title: null,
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
    const message = (position, text, user = false) => ({
      id: `item-${position}`,
      position: String(position),
      kind: 'message',
      source: { kind: user ? 'user' : 'assistant' },
      submission: user
        ? {
            original_branch_id: scope.branch_id,
            original_mode: 'followup',
            queue_order: String(position),
            created_at: date,
          }
        : null,
      content: [{ kind: 'text', text, truncated: false }],
      ...(user ? { break_before: true } : {}),
    });
    const items = Array.from({ length: 40 }, (_, i) =>
      message(
        i + 1,
        i % 2 === 0 ? `Question ${i + 1}` : `Answer ${i + 1}\n\n${'Reading history. '.repeat(90)}`,
        i % 2 === 0,
      ),
    );
    const requests = [];
    const older = Promise.withResolvers();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    let notify;
    let seq = 0;
    await serve();
    await page.routeWebSocket('**/rpc', (socket) => {
      notify = (...events) =>
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'watch.events',
            params: { watch_id: 'session', seq: String(++seq), events },
          }),
        );
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        requests.push(call);
        const reply = (result) => socket.send(JSON.stringify({ jsonrpc: '2.0', id: call.id, result }));
        switch (call.method) {
          case 'initialize':
            return reply({ protocol_version: 25, instance_id: 'fixture' });
          case 'model/list':
            return reply({ current: session.model, choices: [] });
          case 'session/read':
            return reply(session);
          case 'watch/open':
            if (call.params.kind === 'catalog')
              return reply({
                watch_id: 'catalog',
                seq: '0',
                bots: [],
                projects: [project],
                sessions: [session],
              });
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: 'session',
              seq: '0',
              live_items: [],
              state: {
                session,
                revision: '1',
                members: [],
                tasks: [],
                history_head: '40',
                tail_closed: true,
                execution_id: null,
                held_input_ids: [],
                retry: null,
                queue: { paused: false, total: 0, version: '0', next: null, entries: [] },
              },
            });
          case 'session/history':
            if (!call.params.before) {
              assert.deepEqual(call.params, { ...scope, through: '40' });
              return reply({ items: items.slice(20), through: '40', more: true });
            }
            assert.deepEqual(call.params, { ...scope, through: '40', before: '21' });
            return older.resolve(() => reply({ items: items.slice(0, 20), through: '40', more: false }));
          case 'watch/close':
            return reply(null);
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test/sessions/session');
    const port = page.locator('#conversation');
    await page.locator('[data-item="item-40"]').waitFor();
    await page.waitForFunction(() => {
      const node = document.querySelector('#conversation');
      return node.scrollTop > 0 && node.scrollHeight - node.clientHeight - node.scrollTop < 2;
    });
    const bounds = await port.boundingBox();
    await page.mouse.move(bounds.x + 12, bounds.y + bounds.height / 2);
    const end = await port.evaluate((node) => {
      window.measuredRows = new Set();
      for (const row of node.querySelectorAll(':scope > [data-item]')) {
        const measure = row.getBoundingClientRect.bind(row);
        row.getBoundingClientRect = () => {
          window.measuredRows.add(row);
          return measure();
        };
      }
      return node.scrollTop;
    });
    for (let i = 0; i < 3; i++) await page.mouse.wheel(0, -4);
    await page.waitForFunction((end) => document.querySelector('#conversation').scrollTop < end, end);
    const settledTop = () =>
      port.evaluate(async (node) => {
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        return node.scrollTop;
      });
    assert.equal(
      await settledTop(),
      end - 12,
      'small upward steps accumulate without being pulled back to the tail',
    );
    assert.ok(
      await page.evaluate(() => window.measuredRows.size < 10),
      'near-tail scrolling skips older rows',
    );
    // Select a reading position near the older boundary, but leave an assistant paragraph visible.
    await port.evaluate((node) => {
      node.scrollTop = 160;
    });
    const finish = await older.promise;
    const anchor = await port.evaluate((node) => {
      const top = node.getBoundingClientRect().top;
      for (const row of node.querySelectorAll(':scope > [data-item]')) {
        const box = [...row.querySelectorAll('*')].find(
          (element) => element.getBoundingClientRect().height > 0,
        );
        if (box && box.getBoundingClientRect().bottom > top) {
          window.historyAnchor = box;
          window.historyRow = row;
          return { offset: box.getBoundingClientRect().top - top, id: row.dataset.item };
        }
      }
      throw new Error('no visible reading anchor');
    });
    notify(
      { type: 'message.added', item: message(41, 'New question', true) },
      { type: 'tail.updated', closed: false },
      { type: 'execution.updated', execution_id: 'active', held_input_ids: [], retry: null },
      {
        type: 'session.updated',
        session: { ...session, status: 'running', active_started_at: date },
        revision: '2',
      },
      { type: 'message.started', item: { ...message(42, 'New reply'), open_text: [0] } },
    );
    await page.locator('[data-item="item-42"]').waitFor({ state: 'attached' });
    const before = await port.evaluate(
      (node) => window.historyAnchor.getBoundingClientRect().top - node.getBoundingClientRect().top,
    );
    assert.ok(
      Math.abs(before - anchor.offset) < 2,
      'new replies do not pull an older reading position to the tail',
    );
    finish();
    await page.locator('[data-item="item-1"]').waitFor({ state: 'attached' });
    await page.waitForFunction(() => document.querySelectorAll('#conversation > [data-item]').length === 42);
    const after = await port.evaluate((node) => ({
      offset: window.historyAnchor.getBoundingClientRect().top - node.getBoundingClientRect().top,
      same:
        window.historyAnchor.isConnected &&
        window.historyRow === node.querySelector(`[data-item="${window.historyRow.dataset.item}"]`),
    }));
    assert.ok(after.same);
    assert.ok(
      Math.abs(after.offset - anchor.offset) < 2,
      'prepending leaves the same reading anchor at the same screen offset',
    );
    const bottom = page.getByRole('button', { name: '回到底部' });
    await bottom.click();
    await bottom.waitFor({ state: 'hidden' });
    assert.ok(await port.evaluate((node) => node === document.activeElement));
    const resumed = await settledTop();
    notify({
      type: 'message.delta',
      item_id: 'item-42',
      index: 0,
      from_bytes: 9,
      delta: ' continued'.repeat(200),
    });
    await page.waitForFunction((previous) => {
      const node = document.querySelector('#conversation');
      return node.scrollTop > previous && node.scrollHeight - node.clientHeight - node.scrollTop < 1;
    }, resumed);
    assert.equal(requests.filter(({ method }) => method === 'session/history').length, 2);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
