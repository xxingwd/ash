import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  waitForApp,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const sessionId = 'stream-receipt';
const turn = conversationTurn('stream-turn', { sessionId, running: true });
const submission = (mode, order) => ({
  original_branch_id: `${sessionId}-branch`,
  original_mode: mode,
  queue_order: String(order),
  created_at: turn.created_at,
});
const initial = messageItem(turn.id, 'initial', 0, '稳定前缀', {
  source: { kind: 'user' },
  submission: submission('followup', 1),
});
const steps = Array.from({ length: 35 }, (_, index) =>
  conversationItem(turn.id, `step-${index}`, index + 1, {
    kind: 'reasoning',
    text: `过程 ${index}`,
    elapsed_seconds: 1,
    finished: true,
  }),
);
const items = [initial, ...steps];
const fixture = await mockTurnConversation(page, {
  id: sessionId,
  session: { active_turn_id: turn.id, active_started_at: turn.state.started_at },
  turns: [turn],
  items,
});
const emitItem = (item) =>
  fixture.event({ kind: 'items_changed', session_id: sessionId, turn_id: turn.id, item_ids: [item.id] });
const refresh = () => fixture.event({ kind: 'timeline_changed', session_id: sessionId, turn_id: turn.id });
const select = (locator) =>
  locator.evaluate((node) => {
    const text = node.lastChild;
    const range = document.createRange();
    range.selectNodeContents(text);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    window.receiptSelection = {
      text,
      start: getSelection().anchorOffset,
      end: getSelection().focusOffset,
      value: getSelection().toString(),
    };
  });
const assertSelection = async (expected) => {
  assert.deepEqual(
    await page.evaluate(() => {
      const saved = window.receiptSelection;
      const selection = getSelection();
      return {
        connected: saved.text.isConnected,
        anchor: selection.anchorNode === saved.text,
        focus: selection.focusNode === saved.text,
        start: selection.anchorOffset,
        end: selection.focusOffset,
        value: selection.toString(),
      };
    }),
    { connected: true, anchor: true, focus: true, start: 0, end: expected.length, value: expected },
  );
};
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const entry = page.locator('[data-turn="stream-turn"]');
  const prefix = entry.locator('[data-item="initial"] .prose');
  await prefix.waitFor();
  const group = entry.locator('[data-process-group]').first();
  await group.getByRole('button', { name: '展开过程分组', exact: true }).click();
  const viewport = entry.locator('.process-window');
  await group.locator('[data-item]').first().waitFor({ state: 'attached' });
  await group.evaluate(async (node) => {
    const slides = node
      .getAnimations({ subtree: true })
      .filter((slide) => slide.effect.getTiming().iterations === 1);
    await Promise.all(slides.map((slide) => slide.finished));
  });
  await viewport.evaluate((node) => {
    node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true }));
    node.scrollTop = 120;
  });
  await page.waitForFunction(
    () => document.querySelector('[data-turn="stream-turn"] .process-window')?.scrollTop > 0,
  );
  const scroll = await viewport.evaluate((node) => node.scrollTop);
  await page.locator('#message-input').fill('保留中的草稿');
  await select(prefix);
  await prefix.evaluate((node) => {
    window.watchedReceiptNodes = [node];
    window.receiptDetachments = 0;
    new MutationObserver((records) => {
      for (const record of records)
        for (const removed of record.removedNodes)
          if (window.watchedReceiptNodes.some((watched) => removed === watched || removed.contains(watched)))
            window.receiptDetachments++;
    }).observe(document.querySelector('[data-turn="stream-turn"]'), { childList: true, subtree: true });
  });
  const steer = messageItem(turn.id, 'steer', 36, '用户补充内容', {
    source: { kind: 'user' },
    submission: submission('steer', 2),
  });
  const tail = messageItem(turn.id, 'tail', 37, '开始', {}, 'temporary');
  items.push(steer, tail);
  emitItem(steer);
  emitItem(tail);
  refresh();
  const bubble = entry.locator('[data-item="steer"] .prose');
  await bubble.waitFor();
  await assertSelection('稳定前缀');
  assert.equal(await page.locator('#message-input').inputValue(), '保留中的草稿');
  assert.ok(
    Math.abs((await viewport.evaluate((node) => node.scrollTop)) - scroll) < 2,
    'a direct Steer arriving after the group preserves its paused reading position',
  );
  const savedBubble = await bubble.elementHandle();
  await savedBubble.evaluate((node) => window.watchedReceiptNodes.push(node));
  await select(bubble);
  tail.body.content[0].text = '开始后续输出';
  emitItem(tail);
  await entry.getByText('开始后续输出', { exact: true }).waitFor();
  await assertSelection('用户补充内容');
  assert.ok(await savedBubble.evaluate((node) => node.isConnected));
  assert.equal(await page.evaluate(() => window.receiptDetachments), 0);
  tail.durability = 'confirmed';
  emitItem(tail);
  turn.state = conversationTurn(turn.id, { sessionId }).state;
  fixture.event({ kind: 'turn_changed', session_id: sessionId, turn_id: turn.id });
  refresh();
  await page.waitForFunction(
    async () =>
      (await import('/src/store.ts')).facts.content('stream-receipt').turns.get('stream-turn')?.state.kind ===
      'finished',
  );
  await assertSelection('用户补充内容');
  assert.ok(await savedBubble.evaluate((node) => node.isConnected));
  assert.equal(await bubble.count(), 1);
  assert.equal(await page.evaluate(() => window.receiptDetachments), 0, 'stable input nodes never detach');
  assert.equal(await page.locator('#message-input').inputValue(), '保留中的草稿');
  assert.deepEqual(errors, []);
  console.log('Native streaming Steer preserves reading, exact selections, draft and stable input nodes');
} finally {
  await browser.close();
}
