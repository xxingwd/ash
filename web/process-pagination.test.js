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
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 50,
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
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 100,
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
      await page.waitForFunction(
        () => document.querySelector('#message-large-process .process-frame')?.dataset.collapsed === 'true',
      );
      assert.equal(await entry.locator('.thought-block').count(), 0, 'Collapse releases heavy components');
      assert.ok(await answer.evaluate((node) => node.isConnected));
      assert.equal(await page.evaluate(() => getSelection().toString()), 'Stable final answer');
      await entry.getByRole('button', { name: '展开过程', exact: true }).evaluate((button) => button.click());
      await page.waitForFunction(
        () => document.querySelectorAll('#message-large-process .process-window [data-part]').length === 100,
      );
      assert.equal(requests().length, 2, 'Immutable cached pages reopen without downloading');
      assert.ok(await answer.evaluate((node) => node.isConnected));
      assert.equal(await page.evaluate(() => getSelection().toString()), 'Stable final answer');
      const saved = await scroller.evaluate((node) => {
        const rect = node.getBoundingClientRect();
        const part = [...node.querySelectorAll('[data-part]')].find(
          (part) => part.getBoundingClientRect().bottom > rect.top,
        );
        return { id: part.dataset.part, offset: part.getBoundingClientRect().top - rect.top };
      });
      await entry.getByRole('button', { name: '收起过程', exact: true }).evaluate((button) => button.click());
      await page.waitForFunction(
        () => document.querySelector('#message-large-process .process-frame')?.dataset.collapsed === 'true',
      );
      // Exercise real cache pressure at the projection boundary, without a second body cache.
      const evictProcessPages = (pressure) =>
        page.evaluate(
          async ({ steps, pressure }) => {
            const { facts, conversation } = await import('/src/store.ts');
            if (pressure)
              facts.page(pressure.session_id, {
                kind: 'message',
                range_id: 'cache-pressure-message',
                message: pressure,
              });
            const sessionId = pressure?.session_id ?? 'render-session';
            const messageId = pressure?.id ?? 'large-process';
            const cursor = (part) => ({
              session_id: sessionId,
              message_id: messageId,
              part_id: part.id,
              confirmed_through: 'answer',
            });
            for (const [index, part] of steps.entries())
              facts.page(sessionId, {
                kind: 'process',
                range: {
                  range_id: `cache-pressure-${messageId}-${index}`,
                  session_id: sessionId,
                  message_id: messageId,
                  start: index,
                  end: index + 1,
                  before: index ? cursor(part) : null,
                  after: cursor(part),
                },
                parts: [{ ...part, position: index, durability: 'confirmed' }],
              });
            facts.trim();
            conversation.publish();
          },
          { steps: steps.slice(0, 98), pressure },
        );
      await evictProcessPages();
      assert.equal(
        await page.evaluate(async (id) => {
          const { facts } = await import('/src/store.ts');
          return facts.messages.get('large-process').parts.some((part) => part.id === id);
        }, saved.id),
        false,
        'Unused process pages and their bodies are evicted',
      );
      await entry.getByRole('button', { name: '展开过程', exact: true }).evaluate((button) => button.click());
      await entry.locator(`[data-part="${saved.id}"]`).waitFor();
      assert.equal(requests().length, 3);
      assert.equal(requests()[2].params.position.kind, 'anchor');
      assert.equal(requests()[2].params.position.cursor.part_id, saved.id);
      await page.waitForFunction(({ id, offset }) => {
        const host = document.querySelector('#message-large-process .process-window');
        const part = host?.querySelector(`[data-part="${id}"]`);
        return (
          part && Math.abs(part.getBoundingClientRect().top - host.getBoundingClientRect().top - offset) < 2
        );
      }, saved);
      assert.ok(await answer.evaluate((node) => node.isConnected));
      assert.equal(await page.evaluate(() => getSelection().toString()), 'Stable final answer');
      // A historical process without an outside answer has no visible anchor while its page is pending.
      const pendingMessage = makeMessage('pending-process', 'render-session', steps, {
        parent_id: message.id,
      });
      fixture.emit(pendingMessage);
      const pendingEntry = page.locator('#message-pending-process');
      await pendingEntry
        .getByRole('button', { name: '展开过程', exact: true })
        .evaluate((button) => button.click());
      const pendingScroller = pendingEntry.locator('.process-window');
      await page.waitForFunction(
        () => document.querySelectorAll('#message-pending-process .process-window [data-part]').length === 50,
      );
      const pendingRequests = () =>
        fixture.sockets.calls.filter(
          (call) => call.method === 'session/process' && call.params.message_id === pendingMessage.id,
        );
      await page.waitForFunction(() => {
        const node = document.querySelector('#message-pending-process .process-window');
        return node && node.scrollHeight - node.clientHeight - node.scrollTop < 2;
      });
      await pendingScroller.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
      // Keep a non-following, nonzero offset so an obsolete restore would visibly pull the reader back.
      await pendingScroller.evaluate(
        (node) =>
          new Promise((resolve) => {
            getSelection().removeAllRanges();
            node.addEventListener('scroll', resolve, { once: true });
            node.scrollTop = 320;
          }),
      );
      await page.waitForFunction(
        () => document.querySelector('#message-pending-process .process-window')?.scrollTop === 320,
      );
      const interrupted = await pendingScroller.evaluate((node) => {
        const rect = node.getBoundingClientRect();
        const part = [...node.querySelectorAll('[data-part]')].find(
          (part) => part.getBoundingClientRect().bottom > rect.top,
        );
        return { id: part.dataset.part, offset: part.getBoundingClientRect().top - rect.top };
      });
      assert.ok(Math.abs(interrupted.offset) > 2, 'The saved anchor requires a visible offset restore');
      await pendingEntry
        .getByRole('button', { name: '收起过程', exact: true })
        .evaluate((button) => button.click());
      await page.waitForFunction(
        () => document.querySelector('#message-pending-process .process-frame')?.hidden === true,
      );
      // Pressure in another session leaves this process completely unloaded, not merely missing its anchor.
      await evictProcessPages(
        fixture.sockets.messageView(
          makeMessage('pressure-process', 'pressure-session', [
            ...steps.slice(0, 98),
            textPart('answer', 'Cache pressure only'),
          ]),
        ),
      );
      assert.equal(
        await page.evaluate(async () => {
          const { facts } = await import('/src/store.ts');
          return facts.messages.get('pending-process').parts.length;
        }),
        0,
        'All process bodies are evicted before reopening',
      );
      // Keep subsequent pages gated too: an automatic earlier-page prepend is a separate scroll change.
      const pendingAnchor = new Promise((resolve) => {
        for (const socket of fixture.sockets) {
          const send = socket.send.bind(socket);
          socket.send = (raw) => {
            const packet = JSON.parse(raw);
            if (
              packet.method === 'page' &&
              packet.params.page.kind === 'process' &&
              packet.params.page.range.message_id === pendingMessage.id
            ) {
              resolve(() => send(raw));
            } else send(raw);
          };
        }
      });
      await pendingEntry
        .getByRole('button', { name: '展开过程', exact: true })
        .evaluate((button) => button.click());
      const deliverAnchor = await pendingAnchor;
      assert.equal(pendingRequests().length, 2);
      assert.equal(pendingRequests()[1].params.position.kind, 'anchor');
      assert.equal(pendingRequests()[1].params.position.cursor.part_id, interrupted.id);
      assert.equal(
        await pendingScroller.locator('[data-part]').count(),
        0,
        'Only paging is mounted while the anchor response is pending',
      );
      const intent =
        width === 1440
          ? colorScheme === 'light'
            ? 'wheel'
            : 'PageDown'
          : colorScheme === 'light'
            ? 'touchstart'
            : 'pointerdown';
      const beforeDelivery = await pendingScroller.evaluate((node, intent) => {
        if (intent === 'wheel') node.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
        else if (intent === 'PageDown')
          node.dispatchEvent(new KeyboardEvent('keydown', { key: intent, bubbles: true }));
        else if (intent === 'pointerdown') node.dispatchEvent(new PointerEvent(intent, { bubbles: true }));
        else node.dispatchEvent(new Event(intent, { bubbles: true }));
        return node.scrollTop;
      }, intent);
      deliverAnchor();
      await pendingEntry.locator(`[data-part="${interrupted.id}"]`).waitFor();
      // Wait for layout/ResizeObserver work after the gated page, not an arbitrary network delay.
      await pendingScroller.evaluate(
        () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
      );
      const afterDelivery = await pendingScroller.evaluate(
        (node, id) => ({
          top: node.scrollTop,
          offset:
            node.querySelector(`[data-part="${id}"]`).getBoundingClientRect().top -
            node.getBoundingClientRect().top,
        }),
        interrupted.id,
      );
      assert.ok(
        Math.abs(afterDelivery.top - beforeDelivery) < 2,
        `${intent} cancels a pending anchor restore (${afterDelivery.top - beforeDelivery}px)`,
      );
      assert.ok(
        Math.abs(afterDelivery.offset - interrupted.offset) > 2,
        'The delayed page does not restore the obsolete anchor offset',
      );
      assert.ok(await answer.evaluate((node) => node.isConnected));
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
          interruptedRestore: intent,
        }),
      );
      await page.close();
    }
} finally {
  await browser.close();
}
