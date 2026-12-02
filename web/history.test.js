import { notifyChange, fixtureMetadata, setFixtureBranch } from './test-fixtures/rpc.js';
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationTurn,
  makeTurnSession,
  messageItem,
  mockTurnRpc,
  turnFixture,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const project = { id: 'history-project', name: '历史检查', directory: '/fixture/history', archived: false };
const session = makeTurnSession('history-session', project.id);
const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
const turns = Array.from({ length: 30 }, (_, i) =>
  conversationTurn(`turn-${i}`, {
    sessionId: session.id,
    parent: i ? cursor(`turn-${i - 1}`) : null,
  }),
);
const items = turns.map((turn, i) =>
  messageItem(
    turn.id,
    `item-${i}`,
    0,
    Array.from({ length: 8 }, () => `历史 ${i} ${'阅读位置。'.repeat(30)}`).join('\n\n'),
  ),
);
let detailId;
const calls = [],
  errors = [];
page.on('pageerror', (error) => errors.push(error.message));
function historyPage(values) {
  const start = turns.indexOf(values[0]);
  return {
    range: {
      branch_id: session.selected_branch_id,
      visible_cursor: cursor(turns.at(-1).id),
      visible_ends: values.map((turn) => cursor(turn.id)),
      messages_complete: true,
      turn_ids: values.map((turn) => turn.id),
      before: start ? values[0].id : null,
      after: null,
    },
    turns: values,
    items: items.slice(start, start + values.length),
  };
}
await page.addInitScript(
  ({ session }) => localStorage.setItem('ash.last-session', JSON.stringify({ id: session.id })),
  { session },
);
const sockets = await mockTurnRpc(
  page,
  (call, _socket, rpcState) => {
    calls.push(call);
    switch (call.method) {
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const snapshot = turnFixture(scope, [project], [session]);
        if (scope.kind === 'session') {
          const page = historyPage(turns.slice(-5));
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(turns.at(-1).id) };
          snapshot.history = page;
        }
        const scopeKey = JSON.stringify(scope);
        if (scope.kind === 'session') detailId = scopeKey;
        rpcState.seed(snapshot);
        return null;
      }
      case 'session/history': {
        const end =
          call.params.position.kind === 'latest'
            ? turns.length
            : turns.findIndex((turn) => turn.id === call.params.position.turn_id);
        return historyPage(turns.slice(Math.max(0, end - (call.params.limit ?? 5)), end));
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  },
  { history: true },
);
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('[data-turn="turn-29"] .markdown p').first().waitFor();
  await frames();
  const host = page.locator('#conversation');
  await host.evaluate((node) => {
    node.scrollTop -= 10;
  });
  await frames();
  const thumb = host.locator(':scope > .scroll-overlay > .scroll-track .scroll-thumb');
  const box = await thumb.boundingBox();
  const viewport = await host.boundingBox();
  assert.ok(box && viewport);
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  const beforeAppend = await host.evaluate((node) => node.scrollTop);
  const live = conversationTurn('turn-live', {
    sessionId: session.id,
    parent: cursor('turn-29'),
    running: true,
  });
  const liveItem = messageItem(live.id, 'item-live', 0, '新回复 '.repeat(200));
  turns.push({ ...live, stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' } });
  items.push(liveItem);
  for (const socket of sockets) {
    const branch = {
      id: session.selected_branch_id,
      session_id: session.id,
      fork: null,
      head: { kind: 'running', turn_id: live.id },
    };
    setFixtureBranch(fixtureMetadata(socket), branch);
    for (const event of [
      { kind: 'branches_changed', session_id: session.id },
      { kind: 'history_changed', session_id: session.id },
    ])
      notifyChange(socket, detailId, event);
  }
  await page.waitForFunction(
    () => Number(document.querySelector('.conversation-list')?.dataset.messageCount) === 6,
  );
  await frames();
  assert.equal(
    await host.evaluate((node) => node.scrollTop),
    beforeAppend,
    'Holding the thumb immediately pauses following when a new reply arrives',
  );
  await page.mouse.move(box.x + box.width / 2, viewport.y + box.height / 2);
  await frames();
  assert.equal(
    calls.filter((call) => call.method === 'session/history' && call.params.position.kind === 'before')
      .length,
    0,
    'Dragging at the older boundary defers fetching until release',
  );
  await page.mouse.up();
  await page.waitForFunction(
    () => Number(document.querySelector('.conversation-list')?.dataset.messageCount) > 6,
  );
  assert.equal(
    calls.filter((call) => call.method === 'session/history' && call.params.position.kind === 'before')
      .length,
    1,
    'Releasing the thumb starts one older page',
  );
  assert.deepEqual(errors, []);
  console.log('PASS history: thumb dragging defers older-page fetch until release');
} finally {
  await browser.close();
}
