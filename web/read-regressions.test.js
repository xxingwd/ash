import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationTurn,
  makeTurnSession,
  mockTurnConversation,
  mockTurnRpc,
  toolItem,
  turnSnapshot,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function historyErrors(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const project = { id: 'read-project', directory: '/fixture/read', name: 'Read', archived: false };
  const sessions = ['a', 'b', 'c'].map((id) => makeTurnSession(id, project.id, { title: `Session ${id}` }));
  const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
  const history = Object.fromEntries(
    sessions.map((session) => [
      session.id,
      Array.from({ length: 30 }, (_, i) => ({
        id: `${session.id}-${i}`,
        session_id: session.id,
        branch_id: session.selected_branch_id,
        created_at: session.created_at,
        state: {
          kind: 'finished',
          execution: 'conversation',
          parent: i ? cursor(`${session.id}-${i - 1}`) : null,
          started_at: session.created_at,
          finished_at: session.created_at,
          result: { kind: 'stopped', reason: 'end_turn' },
          usage: zeroUsage,
          consumed_through: null,
        },
        has_output: true,
        stats: { tool_calls: 0, edited_files: 0, coverage: 'complete' },
      })),
    ]),
  );
  const calls = [];
  let serial = 0,
    rangeSerial = 0,
    rejectB;
  const bRequested = Promise.withResolvers();
  function historyPage(id, turns) {
    const start = history[id].indexOf(turns[0]);
    return {
      range: {
        range_id: `r${++rangeSerial}`,
        branch_id: `${id}-branch`,
        visible_cursor: cursor(`${id}-29`),
        visible_ends: turns.map((turn) => cursor(turn.id)),
        messages_complete: true,
        turn_ids: turns.map((turn) => turn.id),
        before: start ? turns[0].id : null,
        after: null,
      },
      turns,
      items: turns.map((turn) => ({
        id: `${turn.id}-item`,
        turn_id: turn.id,
        position: 0,
        durability: 'confirmed',
        body: {
          kind: 'message',
          source: { kind: 'assistant' },
          content: [{ kind: 'text', text: `short ${turn.id}`, truncated: false }],
          submission: null,
          reply_to: null,
          has_detail: false,
        },
      })),
    };
  }
  await page.addInitScript(() => localStorage.setItem('ash.last-session', JSON.stringify({ id: 'a' })));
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
        const snapshot = turnSnapshot(scope, [project], sessions);
        if (scope.kind === 'session') {
          const page = historyPage(scope.session_id, history[scope.session_id].slice(-5));
          Object.assign(snapshot, { turns: page.turns, items: page.items, history: page.range });
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(`${scope.session_id}-29`) };
        }
        return { subscription_id: String(++serial), snapshot };
      }
      case 'session/history': {
        const id = call.params.branch_id[0];
        if (id === 'a') throw new Error('Session A read failed');
        if (id === 'b')
          await new Promise((_, reject) => {
            rejectB = reject;
            bRequested.resolve();
          });
        const end = history[id].findIndex((turn) => turn.id === call.params.position.turn_id);
        const page = historyPage(id, history[id].slice(Math.max(0, end - call.params.limit), end));
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: { kind: 'history', page },
            },
          }),
        );
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(base);
  await waitForApp(page);
  await page.getByRole('alert').filter({ hasText: 'Session A read failed' }).waitFor();
  await page.locator('.session-row[data-session="b"]').first().click();
  await page.waitForFunction(
    () =>
      document.querySelector('#conversation')?.dataset.session === 'b' &&
      document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载'),
  );
  await Promise.race([
    bRequested.promise,
    new Promise((_, reject) => setTimeout(() => reject(new Error('Session B history did not start')), 10000)),
  ]);
  assert.ok(rejectB, 'B fills its viewport despite A having failed');
  assert.equal(await page.getByRole('alert').filter({ hasText: 'Session A read failed' }).count(), 0);
  await page.locator('.session-row[data-session="c"]').first().click();
  await page.locator('[data-turn="c-29"]').waitFor();
  rejectB(new Error('Late session B failure'));
  await page.waitForFunction(
    () =>
      Number(document.querySelector('.conversation-list')?.dataset.messageCount) > 5 &&
      !document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载'),
  );
  await frames(page);
  assert.equal(await page.getByText('Late session B failure', { exact: true }).count(), 0);
  assert.ok(calls.some((call) => call.method === 'session/history' && call.params.branch_id === 'c-branch'));
  await page.close();
}

async function openProcess(page) {
  await page.getByRole('button', { name: '展开执行过程' }).click();
  await page.getByRole('button', { name: '展开过程分组' }).first().click();
}

async function latestEdit(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const turn = conversationTurn('race-turn', { sessionId: 'race-session' });
  const tools = ['a', 'b'].map((id, position) =>
    toolItem(turn.id, id, position, {
      name: 'edit',
      resource: { kind: 'edit', path: `${id}.txt` },
      input: { path: `${id}.txt`, edits: [{ oldText: 'old', newText: 'new' }] },
      result: { Ok: { text: 'done', attachments: [] } },
    }),
  );
  let releaseA;
  await page.route('**/api/workspace/edit-diff', (route) =>
    route.fulfill({
      json: { path: route.request().postDataJSON().path, diff: '--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n' },
    }),
  );
  await mockTurnConversation(page, {
    id: 'race-session',
    turns: [turn],
    items: tools.map((tool) => tool.item),
    details: tools.map((tool) => tool.detail),
    handle: async (call, socket) => {
      if (call.method !== 'session/itemDetail' || call.params.item_id !== 'a') return undefined;
      await new Promise((resolve) => {
        releaseA = resolve;
      });
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'page',
          params: {
            subscription_id: call.params.subscription_id,
            request_id: call.params.request_id,
            page: { kind: 'item_detail', range_id: 'a-detail', detail: tools[0].detail },
          },
        }),
      );
      return null;
    },
  });
  await page.goto(base);
  await waitForApp(page);
  await openProcess(page);
  await page.locator('[data-item="a"] .tool-file').click();
  assert.ok(releaseA);
  await page.locator('[data-item="b"] .tool-file').click();
  await page.locator('.diff-pane:visible .resource-title[title="b.txt"]').waitFor();
  releaseA();
  await frames(page);
  assert.equal(
    await page.locator('.diff-pane:visible .resource-title').getAttribute('title'),
    'b.txt',
    'Late A cannot override the later choice B',
  );
  await page.close();
}

async function wheelAndGrammar(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const turn = conversationTurn('wheel-turn');
  const tool = toolItem(turn.id, 'scroll-tool', 0, {
    name: 'bash',
    description: 'echo x',
    input: { command: 'echo x' },
    result: { Ok: { text: Array.from({ length: 200 }, (_, i) => `line ${i}`).join('\n'), attachments: [] } },
  });
  await mockTurnConversation(page, { turns: [turn], items: [tool.item], details: [tool.detail] });
  await page.goto(base);
  await waitForApp(page);
  await openProcess(page);
  await page.locator('button.tool-name').click();
  await page.locator('.tool-output pre').waitFor({ state: 'attached' });
  const viewport = page.locator('.process-window');
  await viewport.waitFor();
  await frames(page);
  const track = viewport.locator(':scope > .scroll-overlay > .scroll-track');
  const synthetic = await track.evaluate(async (node) => {
    const viewport = node.closest('.scroll-viewport');
    viewport.scrollTop = 0;
    const events = [
      { deltaY: 50 },
      { deltaY: 2, deltaMode: 1 },
      { deltaY: 1, deltaMode: 2 },
      { deltaY: 50, ctrlKey: true },
    ].map((delta) => new WheelEvent('wheel', { ...delta, bubbles: true, cancelable: true }));
    for (const event of events) node.dispatchEvent(event);
    await new Promise((resolve) => requestAnimationFrame(resolve));
    return { canceled: events.some((event) => event.defaultPrevented), top: viewport.scrollTop };
  });
  assert.deepEqual(synthetic, { canceled: false, top: 0 }, 'Overlay wheel input is not handled by script');
  await viewport.evaluate((node) => (node.scrollTop = 100));
  await frames(page);
  const box = await track.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, 50);
  await page.waitForFunction(() => document.querySelector('.process-window').scrollTop > 120);
  const patterns = await page.evaluate(
    async () => (await import('/node_modules/@shikijs/langs/dist/emacs-lisp.mjs')).default[0].patterns.length,
  );
  assert.ok(patterns > 0, 'The real Lisp grammar is available to the diff viewer');
  await page.close();
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  await historyErrors(browser);
  await latestEdit(browser);
  await wheelAndGrammar(browser);
  console.log(
    'Read regressions passed: scoped history errors/busy state, latest Edit selection, native overlay wheel, real Lisp grammar',
  );
} finally {
  await browser.close();
}
