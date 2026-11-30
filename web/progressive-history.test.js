import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeTurnSession, mockTurnRpc, turnSnapshot, waitForApp, zeroUsage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function fixture(compact) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [],
    calls = [],
    pending = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const project = {
    id: 'progressive-project',
    name: '渐进加载',
    directory: '/fixture/progressive',
    archived: false,
  };
  const session = makeTurnSession(`progressive-${compact}`, project.id);
  const other = makeTurnSession(`other-${compact}`, project.id, { title: '另一个会话' });
  const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
  const history = Array.from({ length: 60 }, (_, i) => ({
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
  const items = history.map((turn, i) => ({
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
          text: compact
            ? `消息 ${i}`
            : Array.from({ length: 6 }, () => `消息 ${i} ${'保持阅读位置。'.repeat(24)}`).join('\n\n'),
          truncated: false,
        },
      ],
      submission: null,
      reply_to: null,
      has_detail: false,
    },
  }));
  let serial = 0,
    rangeSerial = 0,
    active = 0,
    peak = 0;
  let gated = true;
  function historyPage(turns) {
    const start = history.indexOf(turns[0]);
    return {
      range: {
        range_id: `range-${++rangeSerial}`,
        branch_id: session.selected_branch_id,
        visible_cursor: cursor(history.at(-1).id),
        visible_ends: turns.map((turn) => cursor(turn.id)),
        messages_complete: true,
        turn_ids: turns.map((turn) => turn.id),
        before: start > 0 ? turns[0].id : null,
        after: null,
      },
      turns,
      items: items.slice(start, start + turns.length),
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
        const snapshot = turnSnapshot(
          scope,
          [project],
          [session, other],
          scope.session_id === other.id ? '另一个会话的正文' : undefined,
        );
        if (scope.session_id === session.id) {
          const page = historyPage(history.slice(-call.params.history_limit));
          Object.assign(snapshot, { turns: page.turns, items: page.items, history: page.range });
          snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(history.at(-1).id) };
        }
        return { subscription_id: String(++serial), snapshot };
      }
      case 'session/history': {
        peak = Math.max(peak, ++active);
        if (gated) await new Promise((resolve) => pending.push(resolve));
        const end = history.findIndex((turn) => turn.id === call.params.position.turn_id);
        const page = historyPage(history.slice(Math.max(0, end - call.params.limit), end));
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
        active--;
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const historyCalls = () => calls.filter((call) => call.method === 'session/history');
  return {
    page,
    errors,
    historyCalls,
    pending,
    other,
    peak: () => peak,
    gate() {
      gated = true;
    },
    release() {
      gated = false;
      pending.splice(0).forEach((resolve) => resolve());
    },
  };
}
try {
  const short = await fixture(true);
  await short.page.waitForFunction(() =>
    document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载'),
  );
  assert.equal(await short.page.locator('.conversation-list').getAttribute('data-message-count'), '5');
  assert.equal(
    short.pending.length,
    1,
    'Only one page is in flight while the first five messages remain readable',
  );
  short.release();
  await short.page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return (
      host.scrollHeight > host.clientHeight &&
      !document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载')
    );
  });
  await frames(short.page);
  const count = Number(await short.page.locator('.conversation-list').getAttribute('data-message-count'));
  assert.ok(count > 5 && count < 60, 'Fill the viewport without fetching the entire transcript');
  assert.equal(short.peak(), 1);
  assert.ok(short.historyCalls().every((call) => call.params.limit === 5));
  const reads = short.historyCalls().length;
  await frames(short.page);
  assert.equal(short.historyCalls().length, reads, 'Stop fetching once the viewport is full');
  await short.page.setViewportSize({ width: 375, height: 1440 });
  await short.page.waitForFunction((initial) => {
    const host = document.querySelector('#conversation');
    return (
      Number(document.querySelector('.conversation-list')?.dataset.messageCount) > initial &&
      host.scrollHeight > host.clientHeight &&
      !document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载')
    );
  }, count);
  assert.ok(
    await short.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
    'Narrow viewports stay within the screen',
  );
  assert.equal(short.peak(), 1, 'Resizing the viewport also loads pages serially');
  assert.deepEqual(short.errors, []);
  await short.page.close();

  const tall = await fixture(false);
  await tall.page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '5',
  );
  await frames(tall.page);
  assert.equal(tall.historyCalls().length, 0, 'Five long messages already fill the viewport');
  await tall.page.locator('#conversation').evaluate((host) => {
    host.scrollTop = 250;
    host.dispatchEvent(new Event('scroll'));
  });
  await tall.page.waitForFunction(() =>
    document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载'),
  );
  assert.equal(tall.pending.length, 1);
  // The reader can continue scrolling while the older page is in flight.
  await tall.page.locator('#conversation').hover();
  await tall.page.mouse.wheel(0, -100);
  await tall.page.waitForFunction(() => document.querySelector('#conversation').scrollTop < 250);
  await frames(tall.page);
  await tall.page.locator('#conversation').evaluate((host) => {
    const node = [...host.querySelectorAll('.markdown p')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    window.progressiveAnchor = { node, top: node.getBoundingClientRect().top };
  });
  assert.ok(
    await tall.page.locator('#conversation').evaluate((host) => host.scrollTop > 0),
    'Prefetch before reaching the top',
  );
  const draft = tall.page.locator('#message-input');
  await draft.fill('补页期间保留草稿');
  tall.release();
  await tall.page.waitForFunction(
    () => document.querySelector('.conversation-list')?.dataset.messageCount === '10',
  );
  await frames(tall.page);
  assert.ok(
    await tall.page.evaluate(
      () =>
        window.progressiveAnchor.node.isConnected &&
        Math.abs(window.progressiveAnchor.node.getBoundingClientRect().top - window.progressiveAnchor.top) <
          1,
    ),
    'Keep the same visible node and reading position',
  );
  assert.equal(await draft.inputValue(), '补页期间保留草稿');
  assert.ok(await draft.evaluate((node) => node === document.activeElement));
  assert.equal(tall.historyCalls().length, 1);
  assert.equal(tall.peak(), 1);
  tall.gate();
  await tall.page.locator('#conversation').evaluate((host) => {
    host.scrollTop = 250;
    host.dispatchEvent(new Event('scroll'));
  });
  await tall.page.waitForFunction(() =>
    document.querySelector('#conversation [role=status]')?.textContent.includes('正在加载'),
  );
  assert.equal(tall.pending.length, 1);
  await tall.page.locator(`.session-row[data-session="${tall.other.id}"]`).first().click();
  await tall.page.locator('[data-turn="other-false-turn"]').waitFor();
  await draft.fill('新会话的草稿');
  tall.release();
  await frames(tall.page);
  assert.equal(await tall.page.locator('#conversation').getAttribute('data-session'), tall.other.id);
  assert.equal(await tall.page.locator('.conversation-list').getAttribute('data-message-count'), '1');
  assert.equal(await draft.inputValue(), '新会话的草稿');
  assert.deepEqual(tall.errors, []);
  console.log(
    `PASS progressive history: initial 5, fill to ${count}, serial pages, stop when full, near-top prefetch, stable anchor and focused draft, late page after navigation`,
  );
} finally {
  await browser.close();
}
