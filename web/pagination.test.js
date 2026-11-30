import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnSnapshot, waitForApp, zeroUsage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = { id: 'paged-project', name: '分页检查', directory: '/fixture/paged', archived: false };
  const session = makeTurnSession('paged-session', project.id);
  const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
  const turns = Array.from({ length: 85 }, (_, i) => ({
    id: `m-${i}`,
    session_id: session.id,
    branch_id: session.selected_branch_id,
    created_at: session.created_at,
    state: {
      kind: 'finished',
      execution: 'conversation',
      parent: i ? cursor(`m-${i - 1}`) : null,
      started_at: session.created_at,
      finished_at: session.created_at,
      result: { kind: 'stopped', reason: 'end_turn' },
      usage: zeroUsage,
      consumed_through: null,
    },
    has_output: true,
    stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
  }));
  const items = turns.map((turn, i) => ({
    id: `p-${i}`,
    turn_id: turn.id,
    position: 0,
    durability: 'confirmed',
    body: {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [
        {
          kind: 'text',
          text: Array.from({ length: 6 }, () => `消息 ${i} ${'阅读位置与选区保留。'.repeat(16)}`).join(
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
  let serial = 0;
  let rangeSerial = 0;
  const gate = Promise.withResolvers();
  const requested = Promise.withResolvers();
  function historyPage(pageTurns) {
    const start = turns.indexOf(pageTurns[0]);
    return {
      range: {
        range_id: `range-${++rangeSerial}`,
        branch_id: session.selected_branch_id,
        visible_cursor: cursor(turns.at(-1).id),
        visible_ends: pageTurns.map((turn) => cursor(turn.id)),
        messages_complete: true,
        turn_ids: pageTurns.map((turn) => turn.id),
        before: start > 0 ? pageTurns[0].id : null,
        after: start + pageTurns.length < turns.length ? pageTurns.at(-1).id : null,
      },
      turns: pageTurns,
      items: items.slice(start, start + pageTurns.length),
    };
  }
  await page.addInitScript(
    ({ session }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id })),
    { session },
  );
  await mockTurnRpc(page, async (call, socket) => {
    calls.push(call);
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const snapshot = turnSnapshot(scope, [project], [session]);
        if (scope.kind === 'session') {
          const history = historyPage(turns.slice(-(call.params.history_limit ?? 20)));
          Object.assign(snapshot, { turns: history.turns, items: history.items, history: history.range });
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(turns.at(-1).id) };
        }
        return { subscription_id: String(++serial), snapshot };
      }
      case 'session/history': {
        assert.equal(call.params.position.kind, 'before');
        const end = turns.findIndex((turn) => turn.id === call.params.position.turn_id);
        assert.ok(end > 0);
        // The byte-bounded fixture page contains five turns, delivered before acceptance.
        const history = historyPage(turns.slice(Math.max(0, end - 5), end));
        requested.resolve();
        await gate.promise;
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: { kind: 'history', page: history },
            },
          }),
        );
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const list = page.locator('#conversation .conversation-list');
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '5',
  );
  assert.equal(await page.locator('[data-turn="m-0"]').count(), 0);
  assert.equal(calls.filter((call) => call.method === 'session/history').length, 0);
  assert.equal(
    calls.find((call) => call.method === 'subscription/subscribe' && call.params.scope.kind === 'session')
      .params.history_limit,
    5,
  );
  const paragraph = page.locator('[data-turn="m-84"] .markdown p').first();
  const node = await paragraph.elementHandle();
  assert.ok(node);
  await page.locator('#conversation').hover();
  await page.mouse.wheel(0, -100000);
  await page.waitForFunction(() => document.querySelector('#conversation')?.scrollTop === 0);
  await Promise.race([
    requested.promise,
    new Promise((_, reject) => setTimeout(() => reject(new Error('History request did not start')), 10000)),
  ]);
  // Selection is made while the history request is in flight, as selection pauses prefetch.
  await paragraph.evaluate((node) => {
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, 4);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    window.pagedSelection = selection.toString();
    window.pagedAnchor = selection.anchorNode;
  });
  assert.equal(calls.filter((call) => call.method === 'session/history').length, 1);
  gate.resolve();
  await page.waitForFunction(
    () => document.querySelector('#conversation .conversation-list')?.dataset.messageCount === '10',
  );
  assert.equal(await list.getAttribute('data-first-message'), 'm-75');
  assert.ok(await node.evaluate((node) => node.isConnected));
  assert.ok(
    await page.evaluate(
      () =>
        getSelection().anchorNode === window.pagedAnchor &&
        getSelection().toString() === window.pagedSelection,
    ),
  );
  assert.equal(calls.filter((call) => call.method === 'session/history').length, 1);
  assert.deepEqual(errors, []);
  console.log(
    'PASS pagination: initial 5, adjacent previous page, page before acceptance, stable nodes and selection',
  );
} finally {
  await browser.close();
}
