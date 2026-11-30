import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  conversationTurn,
  messageItem,
  mockTextConversation,
  mockTurnConversation,
  toolItem,
  turnSnapshot,
  waitForApp,
} from './test-helpers.js';
import { notify } from './test-fixtures/rpc.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const copyButtons = (id) =>
  page.locator(
    `${id ? `[data-turn="${id}"]` : '#conversation'} .assistant-message > .message-actions > button[aria-label="复制"]`,
  );
const sessionId = 'render-session';
const earlier = conversationTurn('earlier');
const latest = conversationTurn('latest', { parent: { kind: 'end_of_turn', turn_id: earlier.id } });
const input = (turn, id, position = 0) =>
  messageItem(turn, id, position, '检查渲染效果', {
    source: { kind: 'user' },
    submission: {
      original_branch_id: `${sessionId}-branch`,
      original_mode: 'followup',
      queue_order: '1',
      created_at: earlier.created_at,
    },
  });
const finalText = '  Final answer\n';
const tool = (turn, id, position) => toolItem(turn, id, position, { name: 'bash', description: 'pwd' }).item;
const turns = [earlier, latest];
const items = [
  input('earlier', 'earlier-input'),
  messageItem('earlier', 'earlier-text', 1, 'Earlier reply'),
  input('latest', 'latest-input'),
  messageItem('latest', 'middle', 1, 'Intermediate text'),
  messageItem('latest', 'final-text', 2, finalText),
  tool('latest', 'review-tool', 3),
];
let detailSocket, subscription, deliverLate;
try {
  const fixture = await mockTurnConversation(page, {
    turns,
    items,
    handle(call, socket) {
      if (call.method === 'session/itemDetail' && call.params.item_id === 'late-text') {
        deliverLate = () =>
          notify(socket, 'page', {
            subscription_id: call.params.subscription_id,
            request_id: call.params.request_id,
            page: {
              kind: 'item_detail',
              range_id: 'late-detail',
              detail: {
                ...items.find((item) => item.id === 'late-text'),
                body: {
                  kind: 'message',
                  source: { kind: 'assistant' },
                  content: [{ kind: 'text', text: 'Stale clipboard text', truncated: false }],
                  submission: null,
                  reply_to: null,
                },
              },
            },
          });
        return null;
      }
      if (call.method === 'subscription/subscribe' && call.params.scope.kind === 'session') {
        detailSocket = socket;
        subscription = 'actions-detail';
        const snapshot = turnSnapshot(
          call.params.scope,
          [{ id: 'render-project', directory: '/fixture/render', name: 'Render fixture', archived: false }],
          [fixture.session],
        );
        const cursor = (turn_id) => ({ kind: 'end_of_turn', turn_id });
        snapshot.branches[0].head = { kind: 'fixed', cursor: cursor(latest.id) };
        snapshot.turns = turns;
        snapshot.items = items.filter((item) => item.body.kind === 'message');
        snapshot.history = {
          range_id: 'actions-history',
          branch_id: fixture.session.selected_branch_id,
          visible_cursor: cursor(latest.id),
          visible_ends: turns.map((turn) => cursor(turn.id)),
          messages_complete: true,
          turn_ids: turns.map((turn) => turn.id),
          before: null,
          after: null,
          copy_items: { earlier: 'earlier-text', latest: 'final-text' },
        };
        return { subscription_id: subscription, snapshot };
      }
    },
  });
  const event = (change) => notify(detailSocket, 'event', { subscription_id: subscription, event: change });
  const add = async (id, bodies, { running = false, copy = null } = {}) => {
    const parent = turns.at(-1);
    const turn = conversationTurn(id, { parent: { kind: 'end_of_turn', turn_id: parent.id }, running: true });
    const values = [input(id, `${id}-input`), ...bodies];
    turns.push(turn);
    items.push(...values);
    event({ kind: 'turn_baseline', range_id: 'actions-history', turn });
    for (const item of values) event({ kind: 'item_baseline', range_id: 'actions-history', item });
    if (!running) {
      const finished = conversationTurn(id, { parent: turn.state.parent });
      Object.assign(turn, finished);
      event({
        kind: 'turn_update',
        update: {
          session_id: sessionId,
          turn_id: id,
          state: turn.state,
          has_output: true,
          ...(copy ? { copy_item_id: copy } : {}),
        },
      });
    }
    await page.locator(`[data-turn="${id}"]`).waitFor();
    await frames();
    assert.equal(
      await page.locator('#conversation .step-actions:empty,#conversation .message-actions:empty').count(),
      0,
    );
    assert.ok(
      (await page.locator('#conversation .message-actions > button[aria-label="重新生成"]').count()) <= 1,
    );
    return turn;
  };
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(page);
  await page.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.copiedMessage = value;
        },
      },
    }),
  );
  const earlierCopy = await copyButtons('earlier').elementHandle();
  assert.ok(earlierCopy);
  assert.equal(await copyButtons().count(), 2, 'Historical replies keep their copy buttons');
  assert.equal(fixture.sockets.calls.filter((call) => call.method === 'session/timeline').length, 0);
  assert.equal(fixture.sockets.calls.filter((call) => call.method === 'session/itemDetail').length, 0);
  await page.locator('[data-turn="earlier"] .assistant-message').hover();
  await copyButtons('earlier').click();
  await page.waitForFunction(() => window.copiedMessage === 'Earlier reply');
  assert.equal(fixture.sockets.calls.filter((call) => call.method === 'session/itemDetail').length, 1);
  assert.equal(
    fixture.sockets.calls.filter((call) => call.method === 'session/timeline').length,
    0,
    'Copy does not read the collapsed timeline',
  );
  const entry = page.locator('[data-turn="latest"]');
  await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
  const text = entry.locator('[data-item="final-text"] .markdown p').first();
  await text.waitFor();
  const originalText = await text.elementHandle();
  const initialBox = await entry.locator('.assistant-message').boundingBox();
  await entry.locator('.assistant-message').hover();
  await copyButtons('latest').click();
  await page.waitForFunction((value) => window.copiedMessage === value, finalText);
  assert.equal(
    await page.evaluate(() => window.copiedMessage),
    finalText,
    'Copy uses the last Text even when a tool follows it',
  );
  await page.evaluate(() => {
    window.copiedMessage = null;
  });
  await copyButtons('latest').focus();
  await page.keyboard.press('Enter');
  await page.waitForFunction((value) => window.copiedMessage === value, finalText);
  const focusedCopy = await copyButtons('latest').elementHandle();
  const prefix = messageItem('live', 'live-text', 1, 'Streaming prefix', {}, 'temporary');
  const live = await add('live', [prefix], { running: true });
  const liveEntry = page.locator('[data-turn="live"]');
  await liveEntry.getByText('Streaming prefix', { exact: true }).waitFor();
  assert.equal(await copyButtons('live').count(), 0);
  assert.equal(await copyButtons().count(), 2);
  assert.equal(await entry.getByRole('button', { name: '重新生成', exact: true }).count(), 0);
  assert.equal(await liveEntry.locator('.message-actions').count(), 0);
  assert.equal(
    await liveEntry.locator('.assistant-message').evaluate((node) => getComputedStyle(node).paddingBottom),
    '0px',
  );
  assert.deepEqual(await entry.locator('.assistant-message').boundingBox(), initialBox);
  assert.ok(await earlierCopy.evaluate((node) => node.isConnected));
  assert.ok(await originalText.evaluate((node) => node.isConnected));
  assert.ok(await focusedCopy.evaluate((node) => node.isConnected && document.activeElement === node));
  await page.locator('#message-input').focus();
  const stable = await liveEntry.locator('[data-item="live-text"] .markdown p').elementHandle();
  await stable.evaluate((node) => {
    const range = document.createRange();
    range.setStart(node.firstChild, 0);
    range.setEnd(node.firstChild, 9);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
  const extended = messageItem('live', 'live-text', 1, 'Streaming prefix extended', {}, 'temporary');
  items[items.indexOf(prefix)] = extended;
  event({ kind: 'item_update', update: { session_id: sessionId, turn_id: live.id, item: extended } });
  const tail = messageItem('live', 'next-text', 2, 'Newest streaming text', {}, 'temporary');
  items.push(tail);
  event({ kind: 'item_baseline', range_id: 'actions-history', item: tail });
  event({ kind: 'timeline_changed', session_id: sessionId, turn_id: live.id });
  await liveEntry.getByText('Newest streaming text', { exact: true }).waitFor();
  assert.ok(await stable.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => getSelection().toString()), 'Streaming');
  await page.evaluate(() => getSelection().removeAllRanges());
  assert.equal(await copyButtons('live').count(), 0);
  items.splice(items.indexOf(tail), 1);
  event({ kind: 'items_removed', session_id: sessionId, turn_id: live.id, item_ids: [tail.id] });
  event({ kind: 'timeline_changed', session_id: sessionId, turn_id: live.id });
  await liveEntry.getByText('Newest streaming text', { exact: true }).waitFor({ state: 'detached' });
  assert.ok(await stable.evaluate((node) => node.isConnected));
  const confirmed = { ...extended, durability: 'confirmed' };
  items[items.indexOf(extended)] = confirmed;
  event({ kind: 'item_update', update: { session_id: sessionId, turn_id: live.id, item: confirmed } });
  const completed = conversationTurn(live.id, { parent: live.state.parent });
  Object.assign(live, completed);
  event({
    kind: 'turn_update',
    update: {
      session_id: sessionId,
      turn_id: live.id,
      state: live.state,
      has_output: true,
      copy_item_id: confirmed.id,
    },
  });
  await liveEntry.getByText('Worked', { exact: true }).waitFor();
  assert.equal(await copyButtons().count(), 3);
  assert.ok(await stable.evaluate((node) => node.isConnected));
  await liveEntry.locator('.assistant-message').hover();
  await copyButtons('live').click();
  await page.waitForFunction(() => window.copiedMessage === 'Streaming prefix extended');
  const cancelled = await add('cancelled', [], { running: true });
  const cancelledState = {
    ...conversationTurn('cancelled', { parent: cancelled.state.parent }).state,
    result: { kind: 'cancelled' },
  };
  Object.assign(cancelled, { state: cancelledState, has_output: false });
  event({
    kind: 'turn_update',
    update: { session_id: sessionId, turn_id: cancelled.id, state: cancelledState, has_output: false },
  });
  const cancelledEntry = page.locator('[data-turn="cancelled"]');
  await cancelledEntry.getByText('Cancelled', { exact: true }).waitFor();
  assert.equal(
    await cancelledEntry.locator('.message-actions').count(),
    0,
    'An empty cancellation has no action bar',
  );
  for (const [id, value] of [
    ['empty-last-text', ''],
    ['whitespace-last-text', ' \n '],
  ]) {
    await add(id, [
      messageItem(id, `${id}-first`, 1, 'Do not fall back'),
      messageItem(id, `${id}-last`, 2, value),
    ]);
    assert.equal(await copyButtons(id).count(), 0);
  }
  await add('whitespace-tool', [
    messageItem('whitespace-tool', 'whitespace', 1, ' \n '),
    tool('whitespace-tool', 'whitespace-tool-item', 2),
  ]);
  assert.equal(await copyButtons('whitespace-tool').count(), 0);
  await add('tool-only', [tool('tool-only', 'tool-only-item', 1)]);
  assert.equal(await copyButtons('tool-only').count(), 0);
  const toolOnly = page.locator('[data-turn="tool-only"] .assistant-message');
  const toolStatus = await toolOnly.locator('.message-status').boundingBox();
  const toolActions = await toolOnly.locator('.message-actions').boundingBox();
  assert.ok(toolActions.y >= toolStatus.y + toolStatus.height - 1);
  assert.equal(
    await page.locator('[data-turn="whitespace-tool"] .message-actions').count(),
    0,
    'Historical tool-only replies do not retain empty action bars',
  );
  await add(
    'visual-check',
    [tool('visual-check', 'visual-tool', 1), messageItem('visual-check', 'visual-text', 2, 'Review reply')],
    { copy: 'visual-text' },
  );
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' });
      const message = page.locator('[data-turn="visual-check"] .assistant-message');
      await message.scrollIntoViewIfNeeded();
      await frames();
      const bounds = await message.boundingBox();
      await message.hover();
      const hovered = await message.boundingBox();
      assert.equal(hovered.height, bounds.height);
      assert.equal(hovered.width, bounds.width);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.equal(await copyButtons('visual-check').count(), 1);
      if (width < 1050) {
        const button = await copyButtons('visual-check').boundingBox();
        assert.ok(button.width >= 44 && button.height >= 44);
      }
      await page.screenshot({ path: new URL(`message-actions-${width}-${scheme}.png`, artifacts).pathname });
    }
  }
  await add('late', [messageItem('late', 'late-text', 1, 'Late copy')], { copy: 'late-text' });
  await page.locator('[data-turn="late"] .assistant-message').hover();
  await copyButtons('late').click();
  for (let frame = 0; !deliverLate && frame < 120; frame++) await frames();
  assert.ok(deliverLate, 'Copy starts a detail read');
  const beforeLate = await page.evaluate(() => window.copiedMessage);
  const forkSnapshot = turnSnapshot(
    { kind: 'session', session_id: sessionId },
    [{ id: 'render-project', directory: '/fixture/render', name: 'Render fixture', archived: false }],
    [{ ...fixture.session, selected_branch_id: 'fork' }],
  );
  notify(detailSocket, 'snapshot', { subscription_id: subscription, snapshot: forkSnapshot });
  await copyButtons('late').waitFor({ state: 'detached' });
  deliverLate();
  for (
    let frame = 0;
    frame < 120 &&
    !fixture.sockets.calls.some(
      (call) => call.method === 'subscription/releaseRange' && call.params.range_id === 'late-detail',
    );
    frame++
  )
    await frames();
  assert.ok(
    fixture.sockets.calls.some(
      (call) => call.method === 'subscription/releaseRange' && call.params.range_id === 'late-detail',
    ),
  );
  assert.equal(
    await page.evaluate(() => window.copiedMessage),
    beforeLate,
    'A late detail after branch change cannot write to clipboard',
  );
  const touchPage = await browser.newPage({
    viewport: { width: 375, height: 812 },
    hasTouch: true,
    isMobile: true,
  });
  touchPage.on('pageerror', (error) => errors.push(error.message));
  await mockTextConversation(touchPage, 'Touch reply');
  await touchPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178');
  await waitForApp(touchPage);
  await touchPage.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.copiedMessage = value;
        },
      },
    }),
  );
  const touchCopy = touchPage.locator(
    '[data-turn="render-session-turn"] .message-actions button[aria-label="复制"]',
  );
  await touchCopy.waitFor();
  assert.equal(
    await touchCopy.evaluate((node) => getComputedStyle(node).opacity),
    '1',
    'Devices without hover expose copy directly',
  );
  await touchCopy.tap();
  await touchPage.waitForFunction(() => window.copiedMessage === 'Touch reply');
  await touchPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Native message actions, copy identity, late reads, streaming, touch and responsive geometry passed',
  );
} finally {
  await browser.close();
}
