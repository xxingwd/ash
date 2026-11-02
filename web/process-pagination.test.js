import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeMessage, textPart, mockConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({
        viewport: { width, height: width === 375 ? 812 : 960 },
        colorScheme,
      });
      page.setDefaultTimeout(10000);
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Existing answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5301');
      await waitForApp(page);
      const steps = Array.from({ length: 1000 }, (_, index) => ({
        id: `reasoning-${index}`,
        body: {
          kind: 'reasoning',
          text: `Step ${index}: ${'Hidden process body. '.repeat(200)}`,
          elapsed_seconds: 1,
          finished: true,
        },
      }));
      const message = makeMessage(
        'large-process',
        'render-session',
        [...steps, textPart('answer', 'Stable final answer')],
        { parent_id: 'output-entry' },
      );
      fixture.emit(message);
      const entry = page.locator('#message-large-process');
      await entry.locator('[data-part="answer"] p').waitFor();
      const answer = await entry.locator('[data-part="answer"] p').elementHandle();
      const requests = () =>
        fixture.sockets.calls.filter(
          (call) => call.method === 'session/process' && call.params.message_id === message.id,
        );
      assert.equal(requests().length, 0, 'A collapsed message never requests its process');
      assert.equal(await entry.locator('[data-part]').count(), 1);
      assert.equal(await entry.locator('.thought-block').count(), 0);
      const overviewBytes = Buffer.byteLength(JSON.stringify(fixture.sockets.messageView(message)));
      assert.ok(overviewBytes < 2048, `Lightweight overview: ${overviewBytes} bytes`);
      await entry.getByRole('button', { name: '展开过程', exact: true }).click();
      console.log('Opened process', width, colorScheme);
      await page.waitForFunction(
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 49,
      );
      assert.equal(requests().length, 1);
      assert.equal(requests()[0].params.position.kind, 'latest');
      const scroller = entry.locator('.process-window');
      await page.waitForFunction(() => {
        const node = document.querySelector('#message-large-process .process-window');
        return node && node.scrollHeight - node.clientHeight - node.scrollTop < 2;
      });
      const anchor = await scroller.evaluate((node) => {
        const rect = node.getBoundingClientRect();
        const part = [...node.querySelectorAll('[data-part]')].find(
          (part) => part.getBoundingClientRect().bottom > rect.top,
        );
        return { id: part.dataset.part, top: part.getBoundingClientRect().top };
      });
      // Place the reader above the tail, so prepending must preserve a screen anchor.
      await scroller.evaluate((node) =>
        node.dispatchEvent(new WheelEvent('wheel', { deltaY: -20, bubbles: true })),
      );
      await entry
        .getByRole('button', { name: '更早的步骤', exact: true })
        .evaluate((button) => button.click());
      await page.waitForFunction(
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 99,
      );
      assert.equal(requests().length, 2);
      const shifted = await entry
        .locator(`[data-part="${anchor.id}"]`)
        .evaluate((node) => node.getBoundingClientRect().top);
      assert.ok(
        Math.abs(shifted - anchor.top) < 2,
        `Prepending keeps screen anchor (${shifted - anchor.top}px)`,
      );
      await answer.evaluate((node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        getSelection().removeAllRanges();
        getSelection().addRange(range);
      });
      await entry.getByRole('button', { name: '收起过程', exact: true }).evaluate((button) => button.click());
      await page.waitForFunction(() => !document.querySelector('#message-large-process .process-frame'));
      assert.equal(await entry.locator('.thought-block').count(), 0, 'Collapse releases heavy components');
      assert.ok(await answer.evaluate((node) => node.isConnected));
      assert.equal(await page.evaluate(() => getSelection().toString()), 'Stable final answer');
      await entry.getByRole('button', { name: '展开过程', exact: true }).evaluate((button) => button.click());
      await page.waitForFunction(
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 99,
      );
      assert.equal(requests().length, 2, 'Immutable cached pages reopen without downloading');
      assert.ok(await answer.evaluate((node) => node.isConnected));
      assert.equal(await page.evaluate(() => getSelection().toString()), 'Stable final answer');
      assert.deepEqual(errors, []);
      console.log(
        JSON.stringify({
          width,
          colorScheme,
          hiddenParts: 1000,
          overviewBytes,
          foldedParts: 1,
          firstPageParts: 50,
          processRequests: requests().length,
        }),
      );
      await page.close();
    }
} finally {
  await browser.close();
}
