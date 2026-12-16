import { test } from 'node:test';
import assert from 'node:assert/strict';
import { launchBrowser } from './test-fixtures/browser.js';

const date = '2026-12-08T00:00:00Z';
const scope = { session_id: 'session', branch_id: 'branch' };
const queue = { paused: false, total: 0, version: '0', next: null, entries: [] };
const session = {
  id: scope.session_id,
  project_id: 'project',
  root_id: scope.session_id,
  parent_id: null,
  selected_branch_id: scope.branch_id,
  name: 'History order fixture',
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
const state = (history_head) => ({
  session,
  revision: '1',
  members: [],
  tasks: [],
  history_head,
  tail_closed: false,
  execution_id: null,
  held_input_ids: [],
  retry: null,
  queue,
});
const message = (position, live = false) => ({
  id: `item-${position}`,
  position: String(position),
  kind: 'message',
  source: { kind: 'assistant' },
  content: [{ kind: 'text', text: `Ordered reply ${position}`, truncated: false }],
  submission: null,
  reply_to: null,
  ...(live ? { open_text: [0] } : {}),
});
const items = Array.from({ length: 26 }, (_, index) => message(index + 1));
const expected = (through) => items.slice(0, through).map(({ id }) => id);

await test('live Items stay ordered while fixed-cut history is held and reconnect fills only the gap', async () => {
  const { browser, page, serve } = await launchBrowser();
  try {
    await serve();
    const errors = [];
    const requests = [];
    const sockets = [];
    let watches = 0;
    const historyRequested = Promise.withResolvers();
    page.on('pageerror', (error) => errors.push(error.message));
    const envelope = (fields) => ({ jsonrpc: '2.0', ...fields });
    await page.routeWebSocket('**/rpc', (socket) => {
      sockets.push(socket);
      socket.onMessage((raw) => {
        const call = JSON.parse(raw);
        requests.push(call);
        const reply = (result) => socket.send(JSON.stringify(envelope({ id: call.id, result })));
        switch (call.method) {
          case 'initialize':
            return reply({ protocol_version: 23, instance_id: 'history-order' });
          case 'watch/open':
            assert.deepEqual(call.params, { kind: 'session', ...scope });
            return reply({
              watch_id: String(++watches),
              seq: '0',
              live_items: [],
              state: state(watches === 1 ? null : watches === 2 ? '24' : '27'),
            });
          case 'session/history':
            if (watches === 3) {
              assert.deepEqual(call.params, { ...scope, after: '26', through: '27' });
              return reply({ items: [message(27)], through: '27', more: false });
            }
            assert.deepEqual(call.params, { ...scope, after: '22', through: '24' });
            return historyRequested.resolve(() =>
              reply({ items: items.slice(22, 24), through: '24', more: false }),
            );
          default:
            assert.fail(`Unexpected RPC ${call.method}`);
        }
      });
    });
    const emit = (seq, events) =>
      sockets.at(-1).send(
        JSON.stringify(
          envelope({
            method: 'watch.events',
            params: { watch_id: String(sockets.length), seq: String(seq), events },
          }),
        ),
      );
    const order = () =>
      page.locator('[data-item]').evaluateAll((nodes) => nodes.map((node) => node.dataset.item));
    const sameNode = (handle, id) =>
      handle.evaluate(
        (node, itemId) => node.isConnected && node === document.querySelector(`[data-item="${itemId}"]`),
        id,
      );

    await page.goto('https://flat.test/');
    await page.evaluate(() => window.fixture.connect());

    for (let position = 1; position <= 22; position++) {
      emit(position, [{ type: 'message.started', item: message(position, true) }]);
    }
    await page.locator('[data-item="item-22"]').waitFor();
    assert.deepEqual(await order(), expected(22), 'Live arrivals render in Item position order');

    const first = await page.locator('[data-item="item-1"]').elementHandle();
    const cachedTail = await page.locator('[data-item="item-22"]').elementHandle();
    for (let position = 1; position <= 22; position++) {
      emit(22 + position, [{ type: 'message.ended', item: message(position) }]);
    }
    emit(45, [{ type: 'tail.updated', closed: true }]);
    await page.waitForFunction(() => window.fixture.idle());
    assert.deepEqual(
      await order(),
      expected(22),
      'Confirming live replies does not reorder or duplicate rows',
    );
    assert.equal(await sameNode(first, 'item-1'), true, 'The first live row survives confirmation');
    assert.equal(await sameNode(cachedTail, 'item-22'), true, 'The last live row survives confirmation');

    const reconnect = page.evaluate(() => window.fixture.connect());
    const deliverHistory = await historyRequested.promise;
    assert.deepEqual(
      await order(),
      expected(22),
      'Cached committed rows remain visible while the gap read is held',
    );
    assert.equal(await sameNode(first, 'item-1'), true, 'Reconnect retains the first cached row');
    assert.equal(await sameNode(cachedTail, 'item-22'), true, 'Reconnect retains the last cached row');

    emit(1, [
      { type: 'message.started', item: message(25, true) },
      { type: 'message.ended', item: message(25) },
      { type: 'message.started', item: message(26, true) },
      { type: 'message.ended', item: message(26) },
    ]);
    await page.locator('[data-item="item-26"]').waitFor();
    const liveTail = await page.locator('[data-item="item-26"]').elementHandle();
    assert.deepEqual(
      await order(),
      [...expected(22), 'item-25', 'item-26'],
      'Newer live rows remain ordered around an unloaded history gap',
    );

    deliverHistory();
    await reconnect;
    await page.locator('[data-item="item-24"]').waitFor();
    assert.deepEqual(
      await order(),
      expected(26),
      'The fixed-cut fill joins cached and newer rows exactly once',
    );
    assert.equal(new Set(await order()).size, 26, 'History fill does not duplicate Items');
    assert.equal(await sameNode(first, 'item-1'), true, 'History fill preserves the first cached node');
    assert.equal(
      await sameNode(cachedTail, 'item-22'),
      true,
      'History fill preserves the previous tail node',
    );
    assert.equal(await sameNode(liveTail, 'item-26'), true, 'History fill preserves the newer live node');

    const reads = requests.filter(({ method }) => method === 'session/history');
    assert.equal(reads.length, 1, 'Reconnect requests the missing fixed-cut range once');
    sockets.at(-1).send(
      JSON.stringify(
        envelope({
          method: 'watch.closed',
          params: { watch_id: '2', reason: 'Overloaded' },
        }),
      ),
    );
    await page.locator('[data-item="item-27"]').waitFor();
    assert.equal(sockets.length, 2);
    assert.equal(watches, 3);
    assert.deepEqual(await order(), [...expected(26), 'item-27']);
    assert.equal(await sameNode(first, 'item-1'), true);
    assert.equal(await sameNode(liveTail, 'item-26'), true);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
