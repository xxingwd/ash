import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { notify } from './test-fixtures/rpc.js';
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
const sessionId = 'receipt-session';
const turn = conversationTurn('receipt-turn', { sessionId });
const reasoning = (prefix, start, count) =>
  Array.from({ length: count }, (_, index) =>
    conversationItem(turn.id, `${prefix}-${index}`, start + index, {
      kind: 'reasoning',
      text: `${prefix} ${index}`,
      elapsed_seconds: 1,
      finished: true,
    }),
  );
const input = (id, position, text) =>
  messageItem(turn.id, id, position, text, {
    source: { kind: 'user' },
    submission: {
      original_branch_id: `${sessionId}-branch`,
      original_mode: 'steer',
      queue_order: String(position + 1),
      created_at: turn.created_at,
    },
  });
const items = [
  input('initial', 0, '初始请求'),
  ...reasoning('before', 1, 60),
  input('steer', 61, '用户补充\n第二行'),
  ...reasoning('between', 62, 60),
  input('steer-2', 122, '第二次补充'),
  ...reasoning('third', 123, 60),
  messageItem(turn.id, 'final', 183, '最终回复'),
];
let deliverEarlier;
const fixture = await mockTurnConversation(page, {
  id: sessionId,
  session: { active_turn_id: null },
  turns: [turn],
  items,
  handle(call, socket) {
    if (call.method !== 'session/groupItems' || call.params.group.start.item_id !== 'before-0') return;
    const latest = call.params.position.kind === 'latest';
    assert.ok(latest || call.params.position.kind === 'before');
    const members = items
      .filter((item) => item.id.startsWith('before-'))
      .slice(latest ? 30 : 0, latest ? 60 : 30);
    const cursor = (item) => ({ turn_id: item.turn_id, item_id: item.id, position: item.position });
    const deliver = () =>
      notify(socket, 'page', {
        request_id: call.params.request_id,
        subscription_id: call.params.subscription_id,
        page: {
          kind: 'items',
          page: {
            range: {
              range_id: latest ? 'before-latest' : 'before-earlier',
              session_id: sessionId,
              turn_id: turn.id,
              start: members[0].position,
              end: members.at(-1).position + 1,
              before: latest ? cursor(members[0]) : null,
              after: latest ? null : cursor(items[31]),
            },
            items: members,
          },
        },
      });
    if (latest) deliver();
    else deliverEarlier = deliver;
    return null;
  },
});
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const entry = page.locator('[data-turn="receipt-turn"]');
  assert.equal(
    await entry.getByRole('button', { name: '展开执行过程', exact: true }).count(),
    1,
    'the native Turn owns one process disclosure',
  );
  await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
  await entry.locator('[data-item="steer"]').waitFor();
  const bubble = entry.locator('[data-item="steer"]');
  assert.equal(await bubble.locator('.prose').innerText(), '补充 用户补充\n第二行');
  await page.locator('#message-input').fill('保留中的草稿');
  const selected = await bubble.locator('.prose').elementHandle();
  await selected.evaluate((node) => {
    const text = node.lastChild;
    const range = document.createRange();
    range.selectNodeContents(text);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    window.receiptSelection = { text, start: 0, end: text.textContent.length };
    window.receiptRemovals = 0;
    new MutationObserver((records) => {
      for (const record of records)
        for (const removed of record.removedNodes)
          if (removed === node || removed.contains(node)) window.receiptRemovals++;
    }).observe(document.querySelector('[data-turn="receipt-turn"]'), { childList: true, subtree: true });
  });
  const groups = entry.locator('[data-process-group]');
  assert.equal(await groups.count(), 3, 'direct Steer Items split the process into three groups');
  for (const group of await groups.all())
    await group.getByRole('button', { name: '展开过程分组', exact: true }).evaluate((node) => node.click());
  await groups.last().locator('.process-window [data-item]').first().waitFor({ state: 'attached' });
  const order = await entry.evaluate((host) => {
    const groups = [...host.querySelectorAll('[data-process-group]')];
    const nodes = [
      groups[0],
      host.querySelector('[data-item="steer"]'),
      groups[1],
      host.querySelector('[data-item="steer-2"]'),
      groups[2],
      host.querySelector('[data-item="final"]'),
    ];
    return nodes.every(
      (node, index) =>
        node &&
        (index === 0 ||
          !!(nodes[index - 1].compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING)),
    );
  });
  assert.ok(order, 'process groups and direct Steer Items retain chronological order');
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充\n第二行');
  assert.equal(await page.locator('#message-input').inputValue(), '保留中的草稿');
  await page.evaluate(() => getSelection().removeAllRanges());
  const viewport = groups.first().locator('.process-window');
  await viewport.locator('[data-item]').first().waitFor({ state: 'attached' });
  await viewport.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await page.waitForFunction(
    () => document.querySelector('[data-process-group] .process-window')?.scrollTop > 0,
  );
  await viewport.evaluate((node) => {
    node.dispatchEvent(new WheelEvent('wheel', { deltaY: -1000, bubbles: true }));
    node.scrollTop = 0;
  });
  await page.waitForFunction(
    () => document.querySelector('[data-process-group] .process-window')?.scrollTop === 0,
  );
  await page.waitForFunction(() =>
    document.querySelector('[data-process-group] .process-window [data-item]'),
  );
  for (let i = 0; i < 100 && !deliverEarlier; i++) await new Promise((resolve) => setTimeout(resolve, 20));
  assert.ok(deliverEarlier, 'the earlier cursor page is requested at the reading edge');
  await selected.evaluate((node) => {
    const text = node.lastChild;
    const range = document.createRange();
    range.selectNodeContents(text);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  });
  deliverEarlier();
  await page.waitForFunction(() => document.querySelector('[data-item="before-0"]'));
  assert.deepEqual(
    fixture.sockets.calls
      .filter(
        (call) => call.method === 'session/groupItems' && call.params.group.start.item_id === 'before-0',
      )
      .map((call) => call.params.position.kind),
    ['latest', 'before'],
    'reading the first group loads its older cursor page',
  );
  const anchor = await viewport.evaluate(
    (node) =>
      new Promise((resolve) => {
        node.addEventListener(
          'scroll',
          () =>
            requestAnimationFrame(() => {
              const top = node.getBoundingClientRect().top;
              const visible = [...node.querySelectorAll('[data-item]')].find(
                (item) => item.getBoundingClientRect().bottom > top,
              );
              resolve({ id: visible.dataset.item, offset: visible.getBoundingClientRect().top - top });
            }),
          { once: true },
        );
        node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true }));
        node.scrollTop = 260;
      }),
  );
  await groups
    .first()
    .getByRole('button', { name: '收起过程分组', exact: true })
    .evaluate((node) => node.click());
  await groups
    .first()
    .getByRole('button', { name: '展开过程分组', exact: true })
    .evaluate((node) => node.click());
  await page.waitForFunction(({ id, offset }) => {
    const item = document.querySelector(`[data-item="${id}"]`);
    const host = item?.closest('.process-window');
    return host && Math.abs(item.getBoundingClientRect().top - host.getBoundingClientRect().top - offset) < 2;
  }, anchor);
  assert.equal(await page.evaluate(() => getSelection().toString()), '用户补充\n第二行');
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
      };
    }),
    { connected: true, anchor: true, focus: true, start: 0, end: '用户补充\n第二行'.length },
    'opening and reopening groups preserves the exact selected text node and boundaries',
  );
  assert.equal(
    await page.evaluate(() => window.receiptRemovals),
    0,
    'opening and reopening groups retain the Steer DOM',
  );
  const ids = await entry
    .locator('[data-item]')
    .evaluateAll((nodes) => nodes.map((node) => node.dataset.item));
  assert.equal(new Set(ids).size, ids.length, 'virtualized groups do not duplicate Item identities');
  assert.deepEqual(errors, []);
  console.log('Native receipt replacement preserves direct Steer order, reading, selection and draft');
} finally {
  await browser.close();
}
