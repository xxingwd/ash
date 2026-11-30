import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { conversationTurn, messageItem, mockTurnConversation, toolItem, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const longText = Array.from({ length: 60 }, (_, line) => `Line ${line}: tool detail content`).join('\n');
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

// Wheel over the visible part of a detail, including when the process clips its natural height.
async function wheelPoint(detail) {
  const point = await detail.evaluate((node) => {
    const rects = [node, node.closest('.process-window'), node.closest('.conversation')]
      .filter(Boolean)
      .map((element) => element.getBoundingClientRect());
    const left = Math.max(...rects.map((rect) => rect.left));
    const right = Math.min(...rects.map((rect) => rect.right));
    const top = Math.max(...rects.map((rect) => rect.top));
    const bottom = Math.min(...rects.map((rect) => rect.bottom));
    return { x: left + Math.min(20, (right - left) / 2), y: (top + bottom) / 2, height: bottom - top };
  });
  assert.ok(point.height > 10, 'The wheel target is visible');
  return { x: point.x, y: point.y };
}

async function wheelOver(page, detail, delta) {
  const point = await wheelPoint(detail);
  await page.mouse.move(point.x, point.y);
  await page.mouse.wheel(0, delta);
}

async function expectScroll(page, locator, before, direction) {
  const element = await locator.elementHandle();
  try {
    await page.waitForFunction(
      ({ element, before, direction }) => (element.scrollTop - before) * direction > 20,
      { element, before, direction },
      { timeout: 3000 },
    );
  } finally {
    await element.dispose();
  }
}

// Untrusted wheel events have no native default action. They must neither be
// canceled nor trigger script-driven scrolling of the content or its ancestors.
async function checkNativeWheel(detail) {
  const result = await detail.evaluate(async (node) => {
    const hosts = [node, node.closest('.process-window'), node.closest('.conversation')].filter(Boolean);
    const before = hosts.map((host) => [host.scrollLeft, host.scrollTop]);
    const events = [
      { deltaY: 100 },
      { deltaY: 0.3 },
      { deltaX: 80 },
      { deltaX: 80, deltaY: 100 },
      { deltaY: 100, ctrlKey: true },
      { deltaY: 100, shiftKey: true },
    ].map((delta) => new WheelEvent('wheel', { bubbles: true, cancelable: true, ...delta }));
    for (const event of events) node.dispatchEvent(event);
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    return {
      canceled: events.some((event) => event.defaultPrevented),
      before,
      after: hosts.map((host) => [host.scrollLeft, host.scrollTop]),
    };
  });
  assert.equal(result.canceled, false, 'Content wheel input retains its native default action');
  assert.deepEqual(
    result.after,
    result.before,
    'Content wheel input is not manually translated into scroll positions',
  );
}

try {
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport, colorScheme, reducedMotion: 'reduce' });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      try {
        const earlier = conversationTurn('earlier');
        const turn = conversationTurn('tool-scroll', {
          parent: { kind: 'end_of_turn', turn_id: earlier.id },
        });
        const tool = toolItem(turn.id, 'scroll-tool', 0, {
          name: 'webfetch',
          description: 'long tool details',
          input: { url: `https://fixture.invalid/${longText}` },
          result: {
            Ok: { text: `\`\`\`text\n${longText}\n${'wide '.repeat(150)}\n\`\`\``, attachments: [] },
          },
        });
        const items = [
          messageItem(earlier.id, 'earlier-answer', 0, 'Earlier answer.\n\n'.repeat(60)),
          tool.item,
          messageItem(turn.id, 'answer', 1, 'Final answer.\n\n'.repeat(30)),
        ];
        await mockTurnConversation(page, { turns: [earlier, turn], items, details: [tool.detail] });
        await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
        await waitForApp(page);
        const entry = page.locator('[data-turn="tool-scroll"]');
        const conversation = page.locator('#conversation');
        const processWindow = entry.locator('.process-window');
        await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
        await entry.getByRole('button', { name: '展开过程分组', exact: true }).click();
        await processWindow.evaluate((node) => node.scrollIntoView({ block: 'center' }));
        await entry.locator('button.tool-name').click();
        const input = entry.locator('.tool-input pre');
        const output = entry.locator('.tool-output .markdown-host');
        const code = entry.locator('.tool-output .code-block');
        await input.waitFor({ state: 'attached' });
        await output.waitFor({ state: 'attached' });
        await code.waitFor({ state: 'attached' });
        const scrollport = await processWindow.elementHandle();
        await page.waitForFunction((node) => node.scrollHeight > node.clientHeight, scrollport);
        await scrollport.dispose();
        assert.equal(await processWindow.evaluate((node) => getComputedStyle(node).overflowY), 'auto');
        for (const detail of [input, output, code]) {
          assert.ok(
            await detail.evaluate((node) => {
              const style = getComputedStyle(node);
              return (
                style.maxHeight === 'none' &&
                node.scrollHeight - node.clientHeight <= 1 &&
                node.scrollTop === 0
              );
            }),
            'Details do not add a nested vertical scrollport',
          );
          await detail.evaluate((node) => {
            const host = node.closest('.process-window');
            host.scrollIntoView({ block: 'center' });
            host.scrollTop += node.getBoundingClientRect().top - host.getBoundingClientRect().top - 20;
          });
          await frames(page);
          await checkNativeWheel(detail);
        }
        await processWindow.evaluate((node) => {
          node.scrollIntoView({ block: 'center' });
          node.scrollTop = 30;
        });
        await frames(page);
        const top = await conversation.evaluate((node) => node.scrollTop);
        const before = await processWindow.evaluate((node) => node.scrollTop);
        await wheelOver(page, input, 100);
        await expectScroll(page, processWindow, before, 1);
        assert.equal(
          await conversation.evaluate((node) => node.scrollTop),
          top,
          'Wheel consumes the process before the conversation',
        );
        const track = processWindow.locator(':scope > .scroll-overlay > .scroll-track');
        await checkNativeWheel(track);
        const offset = await processWindow.evaluate((node) => node.scrollTop);
        await wheelOver(page, track, 100);
        await expectScroll(page, processWindow, offset, 1);
        assert.equal(await conversation.evaluate((node) => node.scrollTop), top);
        await processWindow.evaluate((node) => {
          node.scrollTop = 0;
        });
        await frames(page);
        await wheelOver(page, input, -120);
        await expectScroll(page, conversation, top, -1);
        assert.ok(
          await code.evaluate((node) => node.scrollWidth > node.clientWidth),
          'Long code preserves a horizontal scrollport',
        );
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        assert.deepEqual(errors, []);
      } finally {
        await page.close();
      }
    }
  }
  console.log('Tool details use the native, bounded process scrollport');
} finally {
  await browser.close();
}
