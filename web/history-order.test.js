import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnSnapshot, waitForApp, zeroUsage } from './test-helpers.js';
import { notify } from './test-fixtures/rpc.js';

const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const project = {
  id: 'history-order-project',
  name: '历史顺序',
  directory: '/fixture/history-order',
  archived: false,
};
const session = makeTurnSession('order-session', project.id, { title: '超过二十条的会话' });
const other = makeTurnSession('order-other', project.id, { title: '切换离开' });
const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
const turns = Array.from({ length: 22 }, (_, index) => ({
  id: `live-${index}`,
  session_id: session.id,
  branch_id: session.selected_branch_id,
  created_at: session.created_at,
  state: {
    kind: 'finished',
    execution: 'conversation',
    parent: index ? cursor(`live-${index - 1}`) : null,
    started_at: session.created_at,
    finished_at: session.created_at,
    result: { kind: 'stopped', reason: 'end_turn' },
    usage: zeroUsage,
    consumed_through: null,
  },
  has_output: true,
  stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
}));
const items = turns.map((turn, index) => ({
  id: `item-${index}`,
  turn_id: turn.id,
  position: 0,
  durability: 'confirmed',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [
      {
        kind: 'text',
        text: Array.from({ length: 8 }, () => `现场 ${index} ${'占满阅读区以免补页。'.repeat(18)}`).join(
          '\n\n',
        ),
        truncated: false,
      },
    ],
    submission: null,
    reply_to: null,
    has_detail: false,
  },
}));
let serial = 0,
  detailId,
  branchHead = null,
  deliverBridge;
const bridgeRequested = Promise.withResolvers();
const sockets = await mockTurnRpc(page, (call, socket) => {
  switch (call.method) {
    case 'model/list':
      return { current: '', choices: [] };
    case 'subscription/unsubscribe':
      if (call.params.subscription_id === detailId) detailId = undefined;
      return null;
    case 'session/history': {
      assert.equal(call.params.branch_id, session.selected_branch_id);
      assert.deepEqual(call.params.position, { kind: 'before', turn_id: 'live-2' });
      deliverBridge = () =>
        notify(socket, 'page', {
          subscription_id: call.params.subscription_id,
          request_id: call.params.request_id,
          page: {
            kind: 'history',
            page: {
              range: {
                range_id: 'bridge-range',
                branch_id: session.selected_branch_id,
                visible_cursor: cursor('live-1'),
                visible_ends: turns.slice(0, 2).map((turn) => cursor(turn.id)),
                messages_complete: true,
                turn_ids: turns.slice(0, 2).map((turn) => turn.id),
                before: null,
                after: 'live-1',
              },
              turns: turns.slice(0, 2),
              items: items.slice(0, 2),
            },
          },
        });
      bridgeRequested.resolve();
      return null;
    }
    case 'subscription/subscribe': {
      const scope = call.params.scope;
      const snapshot = turnSnapshot(
        scope,
        [project],
        [session, other],
        scope.session_id === other.id ? '另一个会话的正文' : undefined,
      );
      if (scope.session_id === session.id) {
        detailId = String(serial + 1);
        if (branchHead) {
          const recent = turns.slice(-20);
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(branchHead) };
          snapshot.turns = recent;
          snapshot.items = items.slice(-20);
          snapshot.history = {
            range_id: `order-range-${serial}`,
            branch_id: session.selected_branch_id,
            visible_cursor: cursor(branchHead),
            visible_ends: recent.map((turn) => cursor(turn.id)),
            messages_complete: true,
            turn_ids: recent.map((turn) => turn.id),
            before: recent[0].id,
            after: null,
          };
        }
      }
      return { subscription_id: String(++serial), snapshot };
    }
    default:
      throw new Error(`Unexpected ${call.method}`);
  }
});
function publish(socket, event) {
  socket.send(
    JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id: detailId, event } }),
  );
}
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const order = () =>
  page.locator('#conversation [data-turn]').evaluateAll((nodes) => nodes.map((node) => node.dataset.turn));
try {
  await page.goto(url);
  await waitForApp(page);
  await page.locator(`.session-row[data-session="${session.id}"]`).first().click();
  await page.locator('.draft-welcome').waitFor();
  assert.deepEqual(await order(), []);
  for (let i = 0; i < turns.length; i++) {
    branchHead = turns[i].id;
    for (const socket of sockets) {
      publish(socket, {
        kind: 'branch',
        branch: {
          id: session.selected_branch_id,
          session_id: session.id,
          fork: null,
          head: { kind: 'fixed', cursor: cursor(branchHead) },
        },
      });
      const { finished_at: _finishedAt, result: _result, ...running } = turns[i].state;
      publish(socket, {
        kind: 'turn_baseline',
        range_id: `live-${i}`,
        turn: { ...turns[i], state: { ...running, kind: 'running' } },
      });
      publish(socket, { kind: 'item_baseline', range_id: `live-${i}`, item: items[i] });
      publish(socket, {
        kind: 'turn_update',
        update: {
          session_id: session.id,
          turn_id: turns[i].id,
          state: turns[i].state,
          has_output: true,
          stats: null,
        },
      });
    }
    await frames();
  }
  await page.locator('[data-turn="live-21"]').waitFor();
  assert.deepEqual(
    await order(),
    turns.map((turn) => turn.id),
    'Live turns remain in path order',
  );
  assert.equal(
    await page.locator('#scroll-bottom').getAttribute('aria-hidden'),
    'true',
    'Live arrivals keep the tail in view',
  );
  await page.locator(`.session-row[data-session="${other.id}"]`).first().click();
  await page.locator('[data-turn="order-other-turn"]').waitFor();
  assert.deepEqual(await order(), ['order-other-turn']);
  await page.locator(`.session-row[data-session="${session.id}"]`).first().click();
  await page.locator('[data-turn="live-21"]').waitFor();
  await bridgeRequested.promise;
  assert.deepEqual(
    await order(),
    turns.map((turn) => turn.id),
    'Cached confirmed turns remain visible during the bridge',
  );
  const firstNode = await page.locator('[data-turn="live-0"]').elementHandle();
  deliverBridge();
  await page.waitForFunction(async () => {
    const { facts } = await import('/src/store.ts');
    return !facts.historyRecovering('order-session');
  });
  const keys = await order();
  assert.deepEqual(
    keys,
    turns.map((turn) => turn.id),
    'Snapshot and bridge prove all turns in path order',
  );
  assert.equal(new Set(keys).size, keys.length, 'Returning does not duplicate turns');
  assert.ok(
    await firstNode.evaluate((node) => node.isConnected),
    'Bridge installation preserves the visible cached turn',
  );
  const reads = sockets.calls.filter((call) => call.method === 'session/history');
  assert.equal(reads.length, 1, 'Exactly one bridge page proves the old range');
  assert.ok(
    !sockets.calls.some(
      (call) => call.method === 'subscription/releaseRange' && /^live-\d+$/.test(call.params.range_id),
    ),
    'Old observation ranges are never released against the new observation',
  );
  assert.deepEqual(errors, []);
  console.log(
    'PASS history order: cached turns remain during bridge; snapshot and bridge prove the ordered history without duplicate turns or stale releases',
  );
} finally {
  await browser.close();
}
