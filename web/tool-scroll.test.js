import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  mockConversation,
  textPart,
  toolPart,
  toolPreview,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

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
      console.log(`Checking tool and Thinking scrolling: ${viewport.width}px ${colorScheme}`);
      const page = await browser.newPage({ viewport, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Earlier answer.\n\n'.repeat(60));
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      const tool = (finished) =>
        toolPart({
          id: 'scroll-tool',
          name: 'bash',
          preview: toolPreview('long tool details'),
          input: { command: longText },
          ...(finished
            ? {
                result: {
                  kind: 'ok',
                  text: longText,
                  attachments: [
                    { kind: 'text', text: `\`\`\`text\n${longText}\n${'wide '.repeat(100)}\n\`\`\`` },
                  ],
                },
              }
            : {}),
        });
      const message = makeMessage('tool-scroll', 'render-session', [tool(false)], {
        parent_id: 'output-entry',
        execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
      });
      fixture.emit(message);
      const entry = page.locator('#message-tool-scroll');
      const conversation = page.locator('#conversation');
      const processWindow = entry.locator('.process-window');
      await entry.locator('.tool-name').click();
      const input = entry.locator('.tool-input .tool-scroll');
      await input.locator('pre').waitFor();
      await conversation.evaluate((node) =>
        node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 })),
      );
      await input.scrollIntoViewIfNeeded();
      await frames(page);
      const runningLayout = await input.evaluate((node) => {
        const step = node.closest('.conversation-step');
        const process = node.closest('.process-window');
        const style = getComputedStyle(node);
        return {
          sharedProcess:
            !!process && process === node.closest('.conversation-entry')?.querySelector('.process-window'),
          retained: !!step && step.hasAttribute('data-retained') && !step.hasAttribute('data-process'),
          hidden: !!step?.hidden,
          maxHeight: style.maxHeight,
          overflow: style.overflowY,
          inputOverflow: node.scrollHeight - node.clientHeight,
          processOverflow: process ? process.scrollHeight - process.clientHeight : null,
        };
      });
      assert.ok(
        runningLayout.sharedProcess && runningLayout.retained && !runningLayout.hidden,
        'A running tool is retained in the same process timeline as the current text',
      );
      assert.equal(runningLayout.maxHeight, 'none', 'The process window, not the input, owns scrolling');
      assert.equal(runningLayout.overflow, 'visible');
      assert.ok(runningLayout.inputOverflow <= 1, 'A running tool input keeps its natural height');
      assert.ok(
        runningLayout.processOverflow <= 1,
        'The retained suffix grows the process window without clipping a running tool',
      );
      await checkNativeWheel(input);
      await input.evaluate((node) => (node.scrollTop = 100));
      await frames(page);
      assert.equal(
        await input.evaluate((node) => node.scrollTop),
        0,
        'The running input has no nested scroll',
      );
      const beforeHandoff = await conversation.evaluate((node) => node.scrollTop);
      await wheelOver(page, input, -120);
      await expectScroll(page, conversation, beforeHandoff, -1);
      assert.equal(await input.evaluate((node) => node.scrollTop), 0);

      // Finishing folds the open tool into process content without a third vertical scrollport.
      message.parts = [tool(true), textPart('answer', 'Final answer.\n\n'.repeat(30))];
      message.execution = {
        ...message.execution,
        kind: 'finished',
        finished_at: new Date().toISOString(),
        result: { kind: 'stopped', reason: 'end_turn' },
      };
      fixture.emit(message);
      await entry.getByRole('button', { name: '展开过程', exact: true }).click();
      await processWindow.waitFor();
      const output = entry.locator('.tool-output .tool-scroll');
      // Bring the result into the process viewport so its lazy detail can load. The retained
      // final Text shares this viewport, so centring the result row is more reliable than
      // scrolling the whole window to an end that may now be the answer itself.
      const resultRow = entry.locator('.tool-result').first();
      await resultRow.scrollIntoViewIfNeeded();
      await frames(page);
      await output.locator('pre').waitFor({ state: 'attached' });
      const code = entry.locator('.tool-output .code-block');
      await code.waitFor({ state: 'attached' });
      for (const detail of [input, output, code]) {
        assert.ok(
          await detail.evaluate((node) => {
            const style = getComputedStyle(node);
            return (
              style.maxHeight === 'none' && node.scrollHeight - node.clientHeight <= 1 && node.scrollTop === 0
            );
          }),
          'Details inside the process expand naturally instead of adding nested vertical scrolling',
        );
        await detail.evaluate((node) => {
          const process = node.closest('.process-window');
          process.scrollTop += node.getBoundingClientRect().top - process.getBoundingClientRect().top - 30;
          process.scrollIntoView({ block: 'center' });
        });
        await frames(page);
        const before = await processWindow.evaluate((node) => node.scrollTop);
        const parentBefore = await conversation.evaluate((node) => node.scrollTop);
        await wheelOver(page, detail, 100);
        await expectScroll(page, processWindow, before, 1);
        assert.equal(
          await conversation.evaluate((node) => node.scrollTop),
          parentBefore,
          'Wheel over input or output scrolls only the process while it has room',
        );
      }
      // Code retains browser-native horizontal scrolling.
      await code.evaluate((node) => {
        const process = node.closest('.process-window');
        process.scrollTop += node.getBoundingClientRect().top - process.getBoundingClientRect().top - 30;
        process.scrollIntoView({ block: 'center' });
        node.scrollLeft = 0;
      });
      await frames(page);
      const horizontalTop = await processWindow.evaluate((node) => node.scrollTop);
      const horizontalOuterTop = await conversation.evaluate((node) => node.scrollTop);
      const horizontalPoint = await wheelPoint(code);
      await page.mouse.move(horizontalPoint.x, horizontalPoint.y);
      await page.mouse.wheel(80, 0);
      await page.waitForFunction(() => document.querySelector('.tool-output .code-block').scrollLeft > 20);
      assert.equal(await processWindow.evaluate((node) => node.scrollTop), horizontalTop);
      assert.equal(await conversation.evaluate((node) => node.scrollTop), horizontalOuterTop);
      assert.deepEqual(
        await code.evaluate((node) => {
          const before = node.scrollLeft;
          return ['ctrlKey', 'shiftKey'].map((modifier) => {
            const event = new WheelEvent('wheel', {
              bubbles: true,
              cancelable: true,
              deltaY: 100,
              [modifier]: true,
            });
            node.dispatchEvent(event);
            return !event.defaultPrevented && node.scrollLeft === before;
          });
        }),
        [true, true],
        'Zoom and Shift-wheel retain their native behavior',
      );
      await checkNativeWheel(code);
      // A new wheel gesture at a process edge can scroll conversation history.
      // Mid-gesture latching and boundary overshoot remain browser-owned.
      for (const [detail, direction] of [
        [input, -1],
        [processWindow, 1],
      ]) {
        await processWindow.evaluate((node, direction) => {
          node.scrollIntoView({ block: 'center' });
          node.scrollTop = direction < 0 ? 0 : node.scrollHeight;
        }, direction);
        // The final Text follows the code in the shared timeline. At the lower edge,
        // target the visible process rather than revealing code and leaving that edge.
        await frames(page);
        assert.ok(
          await processWindow.evaluate(
            (node, direction) =>
              direction < 0
                ? node.scrollTop === 0
                : node.scrollHeight - node.clientHeight - node.scrollTop <= 1,
            direction,
          ),
          'The wheel gesture starts at the process boundary',
        );
        const before = await conversation.evaluate((node) => node.scrollTop);
        await wheelOver(page, detail, direction * 120);
        // Newly visible offscreen content can change the measured boundary by a pixel.
        await frames(page);
        await wheelOver(page, detail, direction * 120);
        await expectScroll(page, conversation, before, direction);
      }
      // The overlay is a descendant of the scrollport, so wheel input stays native.
      await processWindow.evaluate((node) => {
        node.scrollIntoView({ block: 'center' });
        node.scrollTop = 100;
      });
      await frames(page);
      const overlayTop = await conversation.evaluate((node) => node.scrollTop);
      const track = processWindow.locator(':scope > .scroll-overlay > .scroll-track');
      await checkNativeWheel(track);
      await wheelOver(page, track, 120);
      await expectScroll(page, processWindow, 100, 1);
      assert.equal(await conversation.evaluate((node) => node.scrollTop), overlayTop);

      // A short standalone input must not create a wheel dead zone either.
      fixture.emit(
        makeMessage(
          'short-tool-scroll',
          'render-session',
          [
            toolPart({
              id: 'short-tool',
              name: 'bash',
              preview: toolPreview('echo short'),
              input: { command: 'echo short' },
            }),
            textPart('short-answer', 'More content below.\n\n'.repeat(30)),
          ],
          {
            parent_id: message.id,
            execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
          },
        ),
      );
      const shortEntry = page.locator('#message-short-tool-scroll');
      await shortEntry.locator('.tool-name').click();
      const shortInput = shortEntry.locator('.tool-input .tool-scroll');
      await shortInput.locator('pre').waitFor();
      await shortInput.evaluate((node) => node.scrollIntoView({ block: 'center' }));
      await frames(page);
      assert.equal(await shortInput.evaluate((node) => node.scrollHeight - node.clientHeight), 0);
      const beforeShort = await conversation.evaluate((node) => node.scrollTop);
      await wheelOver(page, shortInput, -120);
      await expectScroll(page, conversation, beforeShort, -1);
      // Live Thinking uses the same native boundary policy as tool details.
      fixture.emit(
        makeMessage(
          'thought-scroll',
          'render-session',
          [
            {
              id: 'thought-detail',
              body: { kind: 'reasoning', text: longText, elapsed_seconds: 0, finished: false },
            },
          ],
          {
            parent_id: 'short-tool-scroll',
            execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
          },
        ),
      );
      fixture.emit(
        makeMessage(
          'after-thought',
          'render-session',
          [textPart('after-thought-text', 'Later content.\n\n'.repeat(40))],
          {
            parent_id: 'thought-scroll',
          },
        ),
      );
      const thought = page.locator('#message-thought-scroll .thought-live .thought-scroll');
      await thought.waitFor();
      await thought.evaluate((node) => node.scrollIntoView({ block: 'center' }));
      await frames(page);
      assert.ok(
        await thought.evaluate((node) => {
          const style = getComputedStyle(node);
          return (
            node.scrollHeight > node.clientHeight &&
            Math.abs(parseFloat(style.maxHeight) - 6 * parseFloat(style.lineHeight)) <= 1
          );
        }),
        'Live Thinking retains its six-line native scrollport',
      );
      await thought.evaluate((node) => (node.scrollTop = 100));
      await frames(page);
      await checkNativeWheel(thought);
      const thoughtOuter = await conversation.evaluate((node) => node.scrollTop);
      await wheelOver(page, thought, -80);
      await expectScroll(page, thought, 100, -1);
      assert.equal(await conversation.evaluate((node) => node.scrollTop), thoughtOuter);
      for (const direction of [-1, 1]) {
        await thought.evaluate((node, direction) => {
          node.scrollIntoView({ block: 'center' });
          node.scrollTop = direction < 0 ? 0 : node.scrollHeight;
        }, direction);
        await frames(page);
        const before = await conversation.evaluate((node) => node.scrollTop);
        await wheelOver(page, thought, direction * 120);
        await expectScroll(page, conversation, before, direction);
      }
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
        false,
        'Tool and Thinking details do not introduce page-wide horizontal overflow',
      );
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Tool and Thinking native scrolling checks passed');
} finally {
  await browser.close();
}
