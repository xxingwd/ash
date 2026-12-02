import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { fixtureMetadata, setFixtureBranch, notifyChange, anchorHistory } from './test-fixtures/rpc.js';
import { makeTurnSession, mockTurnRpc, turnFixture, waitForApp, zeroUsage } from './test-helpers.js';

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
let detailId,
  branchHead = null,
  deliverLatest,
  holdLatest = false;
const latestRequested = Promise.withResolvers();
const sockets = await mockTurnRpc(
  page,
  (call, _socket, rpcState) => {
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        if (JSON.stringify(call.params.scope) === detailId) detailId = undefined;
        return null;
      case 'session/history': {
        if (call.params.position.kind === 'anchor') {
          assert.equal(call.params.limit, 1);
          const visible = turns.slice(0, turns.findIndex((turn) => turn.id === branchHead) + 1);
          return anchorHistory(
            {
              range: {
                branch_id: session.selected_branch_id,
                visible_cursor: cursor(branchHead),
                visible_ends: visible.map((turn) => cursor(turn.id)),
                messages_complete: true,
                turn_ids: visible.map((turn) => turn.id),
                before: null,
                after: null,
              },
              turns: visible,
              items: items.slice(0, visible.length),
            },
            call.params.position.turn_id,
          );
        }
        if (call.params.position.kind === 'latest') {
          if (call.params.session_id === other.id) {
            const fixture = turnFixture(
              { kind: 'session', session_id: other.id },
              [project],
              [session, other],
              '另一个会话的正文',
            );
            return fixture.history;
          }
          const count = branchHead ? turns.findIndex((turn) => turn.id === branchHead) + 1 : 0;
          const recent = turns.slice(Math.max(0, count - 20), count);
          const result = {
            range: {
              branch_id: session.selected_branch_id,
              visible_cursor: branchHead ? cursor(branchHead) : null,
              visible_ends: recent.map((turn) => cursor(turn.id)),
              messages_complete: true,
              turn_ids: recent.map((turn) => turn.id),
              before: count > 20 ? recent[0].id : null,
              after: null,
            },
            turns: recent,
            items: items.slice(Math.max(0, count - 20), count),
          };
          if (holdLatest) {
            holdLatest = false;
            const gate = Promise.withResolvers();
            deliverLatest = gate.resolve;
            latestRequested.resolve();
            return gate.promise.then(() => result);
          }
          return result;
        }
        throw new Error(`Unexpected history position ${JSON.stringify(call.params.position)}`);
      }
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const snapshot = turnFixture(
          scope,
          [project],
          [session, other],
          scope.session_id === other.id ? '另一个会话的正文' : undefined,
        );
        if (scope.session_id === session.id) {
          detailId = JSON.stringify(scope);
          if (branchHead) {
            const recent = turns.slice(-20);
            snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(branchHead) };
            snapshot.history = {
              range: {
                branch_id: session.selected_branch_id,
                visible_cursor: cursor(branchHead),
                visible_ends: recent.map((turn) => cursor(turn.id)),
                messages_complete: true,
                turn_ids: recent.map((turn) => turn.id),
                before: recent[0].id,
                after: null,
              },
              turns: recent,
              items: items.slice(-20),
            };
          }
        }
        rpcState.seed(snapshot);
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  },
  { history: true },
);
function publish(socket, event) {
  notifyChange(socket, detailId, event);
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
      (() => {
        const branch = {
          id: session.selected_branch_id,
          session_id: session.id,
          fork: null,
          head: { kind: 'fixed', cursor: cursor(branchHead) },
        };
        setFixtureBranch(fixtureMetadata(socket), branch);
        return publish(socket, { kind: 'branches_changed', session_id: branch.session_id });
      })();
      publish(socket, { kind: 'history_changed', session_id: session.id });
      publish(socket, { kind: 'turn_changed', session_id: session.id, turn_id: turns[i].id });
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
  holdLatest = true;
  const returnStart = sockets.calls.length;
  await page.locator(`.session-row[data-session="${session.id}"]`).first().click();
  await page.locator('[data-turn="live-21"]').waitFor();
  await latestRequested.promise;
  assert.deepEqual(
    await order(),
    turns.map((turn) => turn.id),
    'Cached confirmed turns remain visible while latest is held',
  );
  const firstNode = await page.locator('[data-turn="live-0"]').elementHandle();
  deliverLatest();
  await page.waitForFunction(async () => {
    const { facts } = await import('/src/store.ts');
    return !facts.content('order-session').historyRecovering();
  });
  const keys = await order();
  assert.deepEqual(
    keys,
    turns.map((turn) => turn.id),
    'Latest confirms all turns in path order',
  );
  assert.equal(new Set(keys).size, keys.length, 'Returning does not duplicate turns');
  assert.ok(
    await firstNode.evaluate((node) => node.isConnected),
    'Latest installation preserves the visible cached turn',
  );
  const reads = sockets.calls
    .slice(returnStart)
    .filter(
      (call) =>
        call.method === 'session/history' &&
        call.params.session_id === session.id &&
        call.params.position.kind === 'latest',
    );
  assert.equal(reads.length, 1, 'Returning requests latest once');

  assert.deepEqual(errors, []);
  console.log(
    'PASS history order: cached turns remain while latest is held; latest preserves ordered history without duplicate turns',
  );
} finally {
  await browser.close();
}
