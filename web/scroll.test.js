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
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const turns = Array.from({ length: 25 }, (_, i) =>
  conversationTurn(`scroll-${i}`, {
    sessionId: 'scroll-session',
    parent: i ? { kind: 'end_of_turn', turn_id: `scroll-${i - 1}` } : null,
  }),
);
const items = turns.map((turn, i) =>
  messageItem(
    turn.id,
    `text-${i}`,
    0,
    Array.from({ length: 8 }, () => `历史消息 ${i} ${'检查阅读位置。'.repeat(18)}`).join('\n\n'),
  ),
);
await mockTurnConversation(page, { id: 'scroll-session', turns, items });
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const bottomGap = (host) => host.scrollHeight - host.clientHeight - host.scrollTop;
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const host = page.locator('#conversation');
  const back = page.locator('#scroll-bottom');
  await page.locator('[data-turn="scroll-24"] .markdown p').first().waitFor();
  await frames();
  await host.hover();
  await page.mouse.wheel(0, -300);
  await back.waitFor({ state: 'visible' });
  const readingTop = await host.evaluate((node) => node.scrollTop);
  await page.getByRole('link', { name: '看板', exact: true }).click();
  await page.locator('.agent-card[data-session="scroll-session"] .agent-card-title:visible').first().click();
  const preview = page.locator('#conversation-preview');
  await preview.waitFor();
  await frames();
  await preview.hover();
  await page.mouse.wheel(0, -400);
  const previewBack = page.locator('#scroll-bottom-preview');
  await previewBack.waitFor({ state: 'visible' });
  const previewTop = await preview.evaluate((node) => node.scrollTop);
  await page.getByRole('tab', { name: '信息', exact: true }).click();
  await page.locator('.right-rail').getByRole('tab', { name: '会话', exact: true }).click();
  await frames();
  assert.ok(
    Math.abs((await preview.evaluate((node) => node.scrollTop)) - previewTop) <= 1,
    'Preview retains its own paused reading position',
  );
  await page.getByRole('link', { name: '项目', exact: true }).click();
  await page.locator('.session-row[data-session="scroll-session"]').first().click();
  await host.waitFor();
  await frames();
  assert.ok(
    Math.abs((await host.evaluate((node) => node.scrollTop)) - readingTop) <= 1,
    'Primary pane restores its independent paused reading position',
  );
  assert.equal(await back.isVisible(), true);
  await back.click();
  await page.waitForFunction(() => {
    const host = document.querySelector('#conversation');
    return host.scrollHeight - host.clientHeight - host.scrollTop <= 1;
  });
  await back.waitFor({ state: 'hidden' });
  await page.setViewportSize({ width: 1440, height: 700 });
  await frames();
  assert.ok((await host.evaluate(bottomGap)) <= 1, 'Resizing preserves tail following');
  await page.locator('#message-input').fill(Array(8).fill('输入区变高时继续跟随末尾').join('\n'));
  await frames();
  assert.ok((await host.evaluate(bottomGap)) <= 1, 'Growing the composer preserves tail following');
  await liveProcessAndVirtualization(browser);
  assert.deepEqual(errors, []);
  console.log(
    'PASS scroll: independent primary/preview reading positions, return to tail and layout changes',
  );
} finally {
  await browser.close();
}

async function liveProcessAndVirtualization(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const id = 'live-scroll-session';
  const turns = Array.from({ length: 55 }, (_, index) =>
    conversationTurn(`live-${index}`, {
      sessionId: id,
      parent: index ? { kind: 'end_of_turn', turn_id: `live-${index - 1}` } : null,
      running: index === 54,
    }),
  );
  const live = turns.at(-1);
  const items = turns
    .slice(0, -1)
    .map((turn, index) =>
      messageItem(turn.id, `history-${index}`, 0, `历史 ${index} ` + '阅读内容。'.repeat(150)),
    );
  items.push(
    messageItem(live.id, 'live-input', 0, '选区起点', {
      source: { kind: 'user' },
      submission: {
        original_branch_id: live.branch_id,
        original_mode: 'followup',
        queue_order: '1',
        created_at: live.created_at,
      },
    }),
  );
  for (let index = 1; index <= 40; index++) {
    items.push(
      conversationItem(
        live.id,
        `thought-${index}`,
        index,
        {
          kind: 'reasoning',
          text: `过程内容 ${index}`,
          elapsed_seconds: 1,
          finished: index !== 40,
        },
        index === 40 ? 'temporary' : 'confirmed',
      ),
    );
  }
  const fixture = await mockTurnConversation(page, {
    id,
    turns,
    items,
    session: { active_turn_id: live.id, active_started_at: live.state.started_at },
  });
  const frames = () =>
    page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
  const update = (seconds, item = items.at(-1)) => {
    item.body.elapsed_seconds = seconds;
    item.body.text = `过程更新 ${seconds} ` + '新增内容 '.repeat(seconds * 80);
    fixture.event({ kind: 'items_changed', session_id: id, turn_id: live.id, item_ids: [item.id] });
  };
  try {
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    const entry = page.locator('[data-turn="live-54"]');
    const group = entry.locator('[data-process-group]').first();
    await group.getByRole('button', { name: '展开过程分组', exact: true }).click();
    const viewport = entry.locator('.process-window');
    await group.locator('[data-item="thought-40"]').waitFor();
    await frames();
    // Activate the overlay as a real reader, then return to its tail before dragging.
    await viewport.hover();
    await page.mouse.wheel(0, -160);
    await page.mouse.wheel(0, 1000);
    await page.waitForFunction(() => {
      const host = document.querySelector('[data-turn="live-54"] .process-window');
      return host && host.scrollHeight - host.clientHeight - host.scrollTop <= 1;
    });
    const thumb = viewport.locator(':scope > .scroll-overlay .scroll-thumb');
    await thumb.hover();
    const box = await thumb.boundingBox();
    assert.ok(box, 'The process scrollbar thumb is visible');
    assert.ok(
      await thumb.evaluate((node) => {
        const rect = node.getBoundingClientRect();
        return document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2) === node;
      }),
      'The thumb is the pointer hit target',
    );
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2 - 60, { steps: 5 });
    await page.mouse.up();
    const dragged = await viewport.evaluate((node) => ({
      top: node.scrollTop,
      gap: node.scrollHeight - node.clientHeight - node.scrollTop,
    }));
    assert.ok(dragged.gap > 24, 'Dragging the live process thumb leaves the tail');
    const visibleId = await group.evaluate((node) => {
      const bounds = node.closest('.process-window').getBoundingClientRect();
      return [...node.querySelectorAll('[data-item]')]
        .find((item) => {
          const box = item.getBoundingClientRect();
          return box.top >= bounds.top && box.bottom <= bounds.bottom;
        })
        ?.getAttribute('data-item');
    });
    const visibleItem = items.find((item) => item.id === visibleId);
    assert.ok(visibleItem, 'A process member is visible after the drag');
    update(2, visibleItem);
    await group.locator(`[data-item="${visibleId}"]`).getByText('2s', { exact: false }).waitFor();
    await frames();
    assert.equal(
      await viewport.evaluate((node) => node.scrollTop),
      dragged.top,
      'Live updates do not pull a thumb-dragged reader to the tail',
    );

    // The selection begins outside the process and ends inside it; both endpoints must survive.
    update(2);
    await viewport.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
      node.dispatchEvent(new Event('scroll'));
    });
    await page.getByText('过程更新 2', { exact: false }).first().waitFor();
    await frames();
    await page.evaluate(() => {
      const entry = document.querySelector('[data-turn="live-54"]');
      const outside = entry.querySelector('[data-item="live-input"] .prose').firstChild;
      const inside = entry.querySelector('[data-process-group] [data-item="thought-39"] button').firstChild;
      getSelection().setBaseAndExtent(outside, 0, inside, inside.textContent.length);
      const watched = [outside, inside];
      window.scrollSelection = { outside, inside, end: inside.textContent.length, removals: 0 };
      window.scrollObserver = new MutationObserver((records) => {
        for (const record of records)
          for (const removed of record.removedNodes)
            if (watched.some((node) => removed === node || removed.contains(node)))
              window.scrollSelection.removals++;
      });
      window.scrollObserver.observe(document.querySelector('#conversation'), {
        childList: true,
        subtree: true,
      });
    });
    const selectedTop = await viewport.evaluate((node) => node.scrollTop);
    update(3);
    await page.getByText('过程更新 3', { exact: false }).first().waitFor();
    await frames();
    assert.equal(
      await viewport.evaluate((node) => node.scrollTop),
      selectedTop,
      'Cross-boundary selection pauses live following',
    );
    assert.ok(
      await page.evaluate(() => {
        const { outside, inside, end, removals } = window.scrollSelection;
        const selection = getSelection();
        return (
          removals === 0 &&
          outside.isConnected &&
          inside.isConnected &&
          selection.anchorNode === outside &&
          selection.anchorOffset === 0 &&
          selection.focusNode === inside &&
          selection.focusOffset === end
        );
      }),
      'Selection retains exact connected boundary nodes and offsets',
    );
    await page.evaluate(() => {
      window.scrollObserver.disconnect();
      getSelection().removeAllRanges();
    });

    // More than 40 Turns enables MessageList virtualization. Focus protects the body offscreen.
    const focused = group.locator('[data-item="thought-40"] button').first();
    await focused.focus();
    const handle = await focused.elementHandle();
    await page.locator('#conversation').evaluate((node) => {
      node.scrollTop = 0;
      node.dispatchEvent(new Event('scroll'));
    });
    await page.waitForFunction(() => {
      const node = document.querySelector('[data-turn-key="live-54"]');
      const host = document.querySelector('#conversation');
      return (
        node && node.getBoundingClientRect().top > host.getBoundingClientRect().bottom + host.clientHeight
      );
    });
    await frames();
    assert.ok(
      await handle.evaluate((node) => node.isConnected && document.activeElement === node),
      'Focused control keeps identity when virtualized offscreen',
    );
    await page.locator('#message-input').focus();
    await page.waitForFunction((node) => !node.isConnected, handle);
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}
