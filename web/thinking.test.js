import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  textPart,
  toolPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function checkThinkingCode(width, colorScheme) {
  const page = await browser.newPage({
    viewport: { width, height: width < 600 ? 812 : 960 },
    colorScheme,
  });
  try {
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const fixture = await mockConversation(page, 'Earlier answer');
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    const line = (index) => `Thinking code line ${index}: ${'wide content '.repeat(24)}`;
    const thought = {
      id: 'code-thought',
      body: {
        kind: 'reasoning',
        elapsed_seconds: 0,
        text: `\`\`\`text\n${Array.from({ length: 60 }, (_, index) => line(index)).join('\n')}`,
        finished: false,
      },
    };
    const message = makeMessage('thinking-code', 'render-session', [thought], {
      parent_id: 'output-entry',
      execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
    });
    fixture.emit(message);
    const scroll = page.locator('#message-thinking-code .thought-scroll');
    const code = scroll.locator('.code-block');
    const conversation = page.locator('#conversation');
    await code.waitFor({ state: 'attached' });
    await scroll.evaluate((node) => node.scrollIntoView({ block: 'center' }));
    await frames(page);
    assert.ok(
      await scroll.evaluate((node) => {
        const style = getComputedStyle(node);
        return (
          Math.abs(parseFloat(style.maxHeight) - 6 * parseFloat(style.lineHeight)) < 1 &&
          node.scrollHeight > node.clientHeight &&
          node.scrollHeight - node.clientHeight - node.scrollTop <= 2
        );
      }),
      'Long fenced Thinking follows inside the six-line thought scrollport',
    );
    assert.ok(
      await code.evaluate((node) => {
        const style = getComputedStyle(node);
        return (
          style.maxHeight === 'none' &&
          node.scrollHeight - node.clientHeight <= 1 &&
          node.scrollTop === 0 &&
          node.scrollWidth > node.clientWidth
        );
      }),
      'Thinking code expands vertically without losing its horizontal scrollport',
    );
    const original = await code.elementHandle();
    const outerTop = await conversation.evaluate((node) => node.scrollTop);
    const bottom = await scroll.evaluate((node) => node.scrollTop);
    const point = await scroll.evaluate((node) => {
      const rect = node.getBoundingClientRect();
      return { x: rect.left + 30, y: rect.top + rect.height / 2 };
    });
    assert.ok(
      await code.evaluate((node, point) => node.contains(document.elementFromPoint(point.x, point.y)), point),
      'The native wheel target is the visible fenced code',
    );
    await page.mouse.move(point.x, point.y);
    await page.mouse.wheel(0, -80);
    await page.waitForFunction(
      ({ bottom }) =>
        document.querySelector('#message-thinking-code .thought-scroll').scrollTop < bottom - 20,
      { bottom },
    );
    await frames(page);
    assert.equal(
      await code.evaluate((node) => node.scrollTop),
      0,
      'Wheel over code scrolls the thought, not code',
    );
    assert.equal(await conversation.evaluate((node) => node.scrollTop), outerTop);
    const pausedTop = await scroll.evaluate((node) => node.scrollTop);
    await page.mouse.wheel(80, 0);
    await page.waitForFunction(
      () => document.querySelector('#message-thinking-code .code-block').scrollLeft > 20,
    );
    await frames(page);
    assert.equal(
      await scroll.evaluate((node) => node.scrollTop),
      pausedTop,
      'Horizontal wheel does not move Thinking vertically',
    );
    const anchor = await code.evaluateHandle((node) => {
      const text = node.querySelector('code').firstChild;
      const viewport = node.closest('.thought-scroll').getBoundingClientRect();
      let offset = 0;
      for (const line of text.textContent.split('\n')) {
        const range = document.createRange();
        range.setStart(text, offset);
        range.setEnd(text, offset + Math.min(25, line.length));
        const rect = range.getBoundingClientRect();
        if (rect.top > viewport.top && rect.bottom < viewport.bottom)
          return { range, node: text, top: rect.top, text: range.toString(), left: node.scrollLeft };
        offset += line.length + 1;
      }
      throw new Error('A complete code line must remain visible while reading');
    });
    thought.body.text += `\n${line(60)}\n${line(61)}`;
    fixture.emit(message);
    await page.waitForFunction(() =>
      document
        .querySelector('#message-thinking-code .code-block')
        .textContent.includes('Thinking code line 61:'),
    );
    await frames(page);
    assert.equal(
      await scroll.evaluate((node) => node.scrollTop),
      pausedTop,
      'Streaming code preserves paused thought position',
    );
    assert.ok(
      await original.evaluate(
        (node) => node.isConnected && node === document.querySelector('#message-thinking-code .code-block'),
      ),
      'Streaming retains the original code scrollport',
    );
    assert.ok(
      await page.evaluate(
        ({ range, node, top, text, left }) =>
          node.isConnected &&
          range.toString() === text &&
          Math.abs(range.getBoundingClientRect().top - top) <= 1 &&
          document.querySelector('#message-thinking-code .code-block').scrollLeft === left,
        anchor,
      ),
      'Streaming retains the visible code reading anchor and horizontal offset',
    );
    await anchor.dispose();
    await original.dispose();
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      page.on('console', (event) => {
        if (event.type() === 'warning' && /created outside a `createRoot` or `render`/.test(event.text()))
          errors.push(event.text());
      });
      const fixture = await mockConversation(page, 'Earlier answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      const start = new Date('2026-10-26T00:00:00Z');
      await page.clock.install({ time: start });
      await page.clock.setFixedTime(start);
      const thought = {
        id: 'live-thought',
        body: {
          kind: 'reasoning',
          elapsed_seconds: 0,
          text: Array.from({ length: 24 }, (_, i) => `Thought line ${i}`).join('\n\n'),
          finished: false,
        },
      };
      const message = makeMessage('thinking', 'render-session', [thought], {
        parent_id: 'output-entry',
        execution: { kind: 'running', started_at: start.toISOString(), usage: zeroUsage },
      });
      fixture.emit(message);
      const entry = page.locator('#message-thinking');
      const details = entry.locator('.thought-block');
      const scroll = details.locator('.thought-scroll');
      await details.waitFor();
      await frames(page);
      assert.equal(await details.evaluate((node) => node.hasAttribute('data-expanded')), true);
      assert.ok(
        await scroll.evaluate((node) => {
          const style = getComputedStyle(node);
          return (
            Math.abs(parseFloat(style.maxHeight) - 6 * parseFloat(style.lineHeight)) < 1 &&
            node.scrollHeight > node.clientHeight &&
            node.scrollHeight - node.clientHeight - node.scrollTop <= 2 &&
            style.scrollbarWidth === 'none'
          );
        }),
        'Live thinking follows inside six lines, with no layout-width scrollbar',
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      const original = await details.elementHandle();
      const content = await scroll.locator('.markdown p').first().elementHandle();
      const trigger = details.getByRole('button', { name: /^Thinking/ });
      assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
      assert.ok(
        await trigger.evaluate((node) => {
          const content = document.getElementById(node.getAttribute('aria-controls'));
          return (
            content &&
            !content.hidden &&
            content.contains(node.parentElement.querySelector('.thought-scroll'))
          );
        }),
        'Thinking exposes its mounted content through aria-controls',
      );
      await page.clock.setFixedTime(new Date(start.getTime() + 2000));
      await page.clock.runFor(1000);
      assert.equal(await details.locator('.thought-time').innerText(), '· 2s');
      await scroll.evaluate((node) => {
        node.scrollTop = 20;
        node.dispatchEvent(new Event('scroll'));
      });
      thought.body.text += '\n\nPaused line';
      fixture.emit(message);
      await details.getByText('Paused line', { exact: true }).waitFor();
      await frames(page);
      assert.equal(await scroll.evaluate((node) => node.scrollTop), 20, 'Upward reading pauses following');
      const beforeCloseHeight = await scroll.evaluate((node) => node.clientHeight);
      await details.locator('.disclosure-trigger').click();
      assert.ok(
        (await scroll.evaluate((node) => node.clientHeight)) <= beforeCloseHeight + 1,
        'Closing a live thought retains its six-line cap throughout exit presence',
      );
      await frames(page);
      assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
      await scroll.waitFor({ state: 'detached' });
      assert.equal(await scroll.isHidden(), true);
      assert.equal(
        await content.evaluate((node) => node.isConnected),
        false,
        'Collapsing releases thought Markdown',
      );
      assert.ok(
        await trigger.evaluate((node) => node === document.activeElement),
        'Collapsing retains trigger focus',
      );
      const reopened = await page.evaluate(async () => {
        const block = document.querySelector('#message-thinking .thought-block');
        const first = {};
        const frame = new Promise((resolve) =>
          requestAnimationFrame(() => {
            const scroller = block.querySelector('.thought-scroll');
            first.top = scroller.scrollTop;
            first.range = scroller.scrollHeight - scroller.clientHeight;
            first.live = block.classList.contains('thought-live');
            resolve();
          }),
        );
        block.querySelector('.disclosure-trigger').click();
        await frame;
        block.querySelector('.disclosure-trigger').click();
        return first;
      });
      assert.equal(reopened.live, true);
      assert.ok(
        reopened.range > 40 && reopened.range - reopened.top <= 2,
        'Reopening live thinking follows before the first paint',
      );
      thought.body.text += '\n\nStill thinking';
      fixture.emit(message);
      await frames(page);
      assert.equal(
        await details.evaluate((node) => node.hasAttribute('data-expanded')),
        false,
        'Manual collapse survives reasoning',
      );
      await details.locator('.disclosure-trigger').press('Enter');
      await frames(page);
      assert.equal(await details.evaluate((node) => node.hasAttribute('data-expanded')), true);
      await details.getByText('Still thinking', { exact: true }).waitFor();
      thought.body.elapsed_seconds = 3;
      thought.body.finished = true;
      message.parts = [
        thought,
        toolPart({
          id: 'tool',
          name: 'bash',
          preview: toolPreview('pwd'),
          input: { command: 'pwd' },
          result: { kind: 'ok', text: 'done', attachments: [] },
        }),
      ];
      fixture.emit(message);
      await entry.locator('.tool-name').waitFor({ state: 'attached' });
      await entry.getByRole('button', { name: '收起过程', exact: true }).waitFor();
      await frames(page);
      assert.equal(
        await details.evaluate((node) => node.hasAttribute('data-expanded')),
        false,
        'Tool start collapses thinking',
      );
      assert.equal(await details.locator('.thought-time').innerText(), '· 3s');
      await details.locator('.disclosure-trigger').click();
      await frames(page);
      await entry.getByRole('button', { name: '收起过程', exact: true }).click();
      await entry.getByRole('button', { name: '展开过程', exact: true }).click();
      message.parts.push(textPart('answer', 'Final answer'));
      message.execution = {
        ...message.execution,
        kind: 'finished',
        finished_at: new Date(start.getTime() + 5000).toISOString(),
        result: { kind: 'stopped', reason: 'end_turn' },
      };
      fixture.emit(message);
      await entry.getByText('Final answer', { exact: true }).waitFor();
      await entry.getByRole('button', { name: '展开过程', exact: true }).waitFor();
      assert.equal(
        await entry.locator('.process-frame').getAttribute('data-collapsed'),
        'true',
        'Finishing the Message folds the prefix in the same timeline',
      );
      assert.equal(await entry.locator('[data-process]:visible').count(), 0);
      assert.equal(
        await entry.locator('.process-window').getByText('Final answer', { exact: true }).isVisible(),
        true,
      );
      await entry.getByRole('button', { name: '展开过程', exact: true }).click();
      await frames(page);
      assert.equal(
        await details.evaluate((node) => node.hasAttribute('data-expanded')),
        true,
        'Post-thought open survives completion',
      );
      await page.clock.setFixedTime(new Date(start.getTime() + 10000));
      await page.clock.runFor(1000);
      assert.equal(await details.locator('.thought-time').innerText(), '· 3s', 'Completed duration is fixed');
      assert.equal(
        await original.evaluate((node) => node.isConnected),
        false,
        'Folded process releases its disclosure component',
      );

      const onlyThought = {
        id: 'only-thought',
        body: {
          kind: 'reasoning',
          text: 'Reasoning without an answer',
          elapsed_seconds: 0,
          finished: false,
        },
      };
      const lastMessage = makeMessage('thinking-only', 'render-session', [onlyThought], {
        parent_id: message.id,
        execution: {
          kind: 'running',
          started_at: new Date(start.getTime() + 10000).toISOString(),
          usage: zeroUsage,
        },
      });
      fixture.emit(lastMessage);
      const lastDetails = page.locator('#message-thinking-only .thought-block');
      await lastDetails.waitFor();
      await frames(page);
      assert.equal(await lastDetails.evaluate((node) => node.hasAttribute('data-expanded')), true);
      onlyThought.body.elapsed_seconds = 2;
      onlyThought.body.finished = true;
      lastMessage.parts.push({
        id: 'private-thought',
        body: { kind: 'reasoning', text: '', elapsed_seconds: 0, finished: false },
      });
      fixture.emit(lastMessage);
      await frames(page);
      assert.equal(
        await lastDetails.evaluate((node) => node.hasAttribute('data-expanded')),
        false,
        'Private continuation ends the preceding visible thought',
      );
      lastMessage.parts.push({
        id: 'final-thought',
        body: {
          kind: 'reasoning',
          text: 'A new visible thought',
          elapsed_seconds: 0,
          finished: false,
        },
      });
      fixture.emit(lastMessage);
      const finalDetails = page.locator('#message-thinking-only .thought-block').last();
      await finalDetails.waitFor();
      await frames(page);
      assert.equal(await finalDetails.evaluate((node) => node.hasAttribute('data-expanded')), true);
      lastMessage.parts.at(-1).body.elapsed_seconds = 1;
      lastMessage.parts.at(-1).body.finished = true;
      lastMessage.execution = {
        ...lastMessage.execution,
        kind: 'finished',
        finished_at: new Date(start.getTime() + 13000).toISOString(),
        result: { kind: 'cancelled' },
      };
      fixture.emit(lastMessage);
      await frames(page);
      await page
        .locator('#message-thinking-only')
        .getByRole('button', { name: '展开过程', exact: true })
        .click();
      await finalDetails.waitFor();
      assert.equal(
        await finalDetails.evaluate((node) => node.hasAttribute('data-expanded')),
        false,
        'Execution ending without text or tools also collapses thinking',
      );
      assert.equal(await finalDetails.locator('.thought-time').textContent(), '· 1s');
      assert.deepEqual(errors, []);
      await page.close();
      await checkThinkingCode(width, colorScheme);
    }
  }
  console.log(
    'Thinking cap, fenced-code wheel/streaming continuity, following, pause, timer, manual state and completion pass on desktop/mobile, light/dark',
  );
} finally {
  await browser.close();
}
