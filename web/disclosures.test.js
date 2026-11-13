import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  mockConversation,
  waitForApp,
  makeMessage,
  textPart,
  toolPart,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const paragraphs = (prefix) => Array.from({ length: 50 }, (_, i) => `${prefix} paragraph ${i}`).join('\n\n');
try {
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    for (const colorScheme of ['light', 'dark']) {
      console.log(`Checking disclosures: ${viewport.width}px ${colorScheme}`);
      const page = await browser.newPage({ viewport, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, paragraphs('Earlier'));
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      const tools = Array.from({ length: 24 }, (_, i) =>
        toolPart({
          id: `disclosure-tool-${i}`,
          name: 'bash',
          preview: toolPreview(`echo ${i}`),
          input: { command: `echo ${i}` },
          result: {
            kind: 'ok',
            text: Array.from({ length: 80 }, (_, j) => `Output line ${j}`).join('\n'),
            attachments: [],
          },
        }),
      );
      const message = makeMessage(
        'disclosures',
        'render-session',
        [...tools, textPart('answer', paragraphs('Answer'))],
        { parent_id: 'output-entry' },
      );
      fixture.emit(message);
      const entry = page.locator('#message-disclosures');
      await entry.getByRole('button', { name: '展开过程' }).evaluate((node) => node.click());
      await frames(page);
      const win = entry.locator('.process-window');
      assert.ok(
        await win.evaluate((node) => node.scrollHeight > node.clientHeight),
        'The collapsed tool fixture fills the capped process viewport before opening details',
      );
      const control = entry.locator('[data-part="disclosure-tool-8"] .tool-block');
      await page.locator('#conversation').evaluate((host) => {
        host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -1 }));
        const win = document.querySelector('#message-disclosures .process-window');
        host.scrollTop +=
          win.getBoundingClientRect().top -
          host.getBoundingClientRect().top -
          (host.clientHeight - win.clientHeight - 32);
      });
      await frames(page);
      const before = await page.locator('#conversation').evaluate((host) => host.scrollTop);
      const stable = await control.elementHandle();
      await control.click();
      await frames(page);
      assert.ok(
        Math.abs((await page.locator('#conversation').evaluate((host) => host.scrollTop)) - before) <= 1,
        'Opening a tool inside a capped process does not move the outer conversation',
      );
      assert.ok(
        await stable.evaluate((node) => node.isConnected && node === document.activeElement),
        'Opening tool details retains the activated control and keyboard focus',
      );
      assert.ok(
        await win.evaluate((node) => {
          const control = node
            .querySelector('[data-part="disclosure-tool-8"] .tool-block')
            .getBoundingClientRect();
          const viewport = node.getBoundingClientRect();
          return control.top >= viewport.top - 1 && control.bottom <= viewport.bottom;
        }),
        'The inner viewport reveals the tool rather than leaving it clipped',
      );
      await control.click();
      await frames(page);

      // Hold scheduled reveals while a newer reading position and asynchronous layout growth arrive.
      await win.evaluate((node) => {
        node.scrollTop = 0;
        node.dispatchEvent(new Event('scroll'));
      });
      await frames(page);
      await page.evaluate(() => {
        const request = window.requestAnimationFrame.bind(window);
        const cancel = window.cancelAnimationFrame.bind(window);
        const pending = new Map();
        let serial = 0;
        window.requestAnimationFrame = (callback) => {
          const id = --serial;
          pending.set(id, callback);
          return id;
        };
        window.cancelAnimationFrame = (id) => (id < 0 ? pending.delete(id) : cancel(id));
        window.resumeDisclosureFrames = () => {
          window.requestAnimationFrame = request;
          window.cancelAnimationFrame = cancel;
          for (const callback of pending.values()) request(callback);
        };
        document.querySelector('[data-part="disclosure-tool-4"] .tool-block').click();
        const win = document.querySelector('#message-disclosures .process-window');
        win.scrollTop = 40;
        win.dispatchEvent(new Event('scroll'));
        // Model late sizing of pending tool details while their input/output is still loading.
        const output = win.querySelector('[data-part="disclosure-tool-4"] .tool-card-body');
        output.style.minHeight = '400px';
      });
      await page.evaluate(() => window.resumeDisclosureFrames());
      await frames(page);
      assert.equal(
        await win.evaluate((node) => node.scrollTop),
        40,
        'An older reveal cannot overwrite a newer reading position even when content grows',
      );

      // Passive message metadata updates are not a user request to move the reading viewport.
      const summary = makeMessage(
        'summary-disclosure',
        'render-session',
        [
          textPart('summary-prefix', paragraphs('Before summary')),
          {
            id: 'summary-content',
            body: {
              kind: 'summary',
              progress: {
                kind: 'finished',
                elapsed_seconds: 0,
                text: paragraphs('Summary'),
                covered_through: 'input-entry',
              },
            },
          },
          textPart('summary-answer', paragraphs('After summary')),
        ],
        { parent_id: 'disclosures' },
      );
      fixture.emit(summary);
      const details = page.locator('#message-summary-disclosure .summary-card');
      await page.locator('#message-summary-disclosure').getByRole('button', { name: '展开过程' }).click();
      await details.waitFor({ state: 'attached' });
      await frames(page);
      await page.locator('#conversation').evaluate((host) => {
        const details = document.querySelector('#message-summary-disclosure .summary-card');
        host.scrollTop += details.getBoundingClientRect().top - host.getBoundingClientRect().top - 150;
        host.dispatchEvent(new Event('scroll'));
      });
      await frames(page);
      const trigger = details.getByRole('button', { name: /上下文摘要/ });
      await trigger.click();
      await frames(page);
      const content = await details.locator('.markdown').elementHandle();
      assert.deepEqual(
        await content.evaluate((node) => {
          const frame = getComputedStyle(node.closest('.disclosure-content'));
          return {
            border: frame.borderLeftWidth,
            padding: frame.paddingLeft,
            margin: frame.marginTop,
            contentMargin: getComputedStyle(node).marginInlineStart,
          };
        }),
        { border: '1px', padding: '12px', margin: '4px', contentMargin: '0px' },
        'Summary Markdown uses the shared disclosure frame without extra indentation',
      );
      assert.equal(await trigger.getAttribute('aria-expanded'), 'true');
      assert.ok(
        await trigger.evaluate((node) => {
          const content = document.getElementById(node.getAttribute('aria-controls'));
          return (
            content && !content.hidden && content.contains(node.parentElement.querySelector('.markdown'))
          );
        }),
        'Summary exposes its mounted content through aria-controls',
      );
      const beforeRestore = await page.locator('#conversation').evaluate((host) => host.scrollTop);
      summary.execution.usage.output_tokens = 1;
      fixture.emit(summary);
      await page
        .locator('#message-summary-disclosure .message-stats')
        .getByText('1 out', { exact: true })
        .waitFor();
      await frames(page);
      assert.equal(
        await page.locator('#conversation').evaluate((host) => host.scrollTop),
        beforeRestore,
        'Updating an open summary does not scroll the conversation',
      );
      await trigger.click();
      await frames(page);
      assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
      await details.locator('.markdown').waitFor({ state: 'detached' });
      assert.equal(await details.locator('.markdown').isHidden(), true);
      assert.equal(
        await content.evaluate((node) => node.isConnected),
        false,
        'Collapsed summary releases Markdown',
      );
      await trigger.press('Enter');
      await frames(page);
      assert.equal(await trigger.getAttribute('aria-expanded'), 'true', 'Keyboard opening still works');
      await details.locator('.markdown').waitFor();
      assert.ok(
        await trigger.evaluate((node) => node === document.activeElement),
        'Keyboard reopening retains focus',
      );

      // Closing before the queued reveal runs must cancel it, even when the trigger is clipped.
      await trigger.click();
      const summaryWindow = page.locator('#message-summary-disclosure .process-window');
      await summaryWindow
        .getByText('Before summary paragraph 49', { exact: true })
        .waitFor({ state: 'attached' });
      await frames(page);
      await summaryWindow.evaluate((node) => {
        node.scrollTop = 0;
        node.dispatchEvent(new Event('scroll'));
      });
      await frames(page);
      const beforeClose = await summaryWindow.evaluate((node) => {
        const block = node.querySelector('.summary-card');
        if (block.getBoundingClientRect().top <= node.getBoundingClientRect().bottom + 16)
          throw new Error('The late-close fixture must place its summary below the process viewport');
        const top = node.scrollTop;
        const outerTop = node.closest('.conversation').scrollTop;
        block.querySelector('.disclosure-trigger').click();
        block.querySelector('.disclosure-trigger').click();
        return { top, outerTop };
      });
      await frames(page);
      assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
      assert.equal(
        await summaryWindow.evaluate((node) => node.scrollTop),
        beforeClose.top,
        'A summary closed before its queued reveal cannot move the process',
      );
      assert.equal(
        await page.locator('#conversation').evaluate((node) => node.scrollTop),
        beforeClose.outerTop,
        'A summary closed before its queued reveal cannot move the conversation',
      );
      const contextMessage = makeMessage(
        'context-disclosure',
        'render-session',
        [
          {
            id: 'context-rules',
            body: {
              kind: 'context',
              update: {
                kind: 'instructions',
                files: [{ path: '/workspace/AGENTS.md', body: 'Context disclosure rule' }],
              },
            },
          },
          textPart('context-answer', 'Answer after context'),
        ],
        { parent_id: 'summary-disclosure' },
      );
      fixture.emit(contextMessage);
      const contextEntry = page.locator('#message-context-disclosure');
      await contextEntry.getByRole('button', { name: '展开过程', exact: true }).click();
      const contextBlock = contextEntry.locator('[data-part="context-rules"]');
      const contextTrigger = contextBlock.getByRole('button');
      assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'false');
      await contextTrigger.focus();
      await contextTrigger.press('Enter');
      await contextBlock.locator('.prose').waitFor();
      assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'true');
      assert.ok(
        await contextTrigger.evaluate((node) => {
          const content = document.getElementById(node.getAttribute('aria-controls'));
          return content && !content.hidden && content.contains(node.parentElement.querySelector('.prose'));
        }),
        'Context uses the shared disclosure primitive and associates its trigger with visible content',
      );
      const contextControl = await contextTrigger.elementHandle();
      contextMessage.execution.usage.output_tokens = 2;
      fixture.emit(contextMessage);
      await contextEntry.locator('.message-stats').getByText('2 out', { exact: true }).waitFor();
      assert.ok(
        await contextControl.evaluate((node) => node.isConnected && node === document.activeElement),
        'A passive context update preserves the trigger node, keyboard focus and expanded state',
      );
      assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'true');
      await contextTrigger.press('Space');
      assert.equal(await contextTrigger.getAttribute('aria-expanded'), 'false');
      await contextBlock.locator('.prose').waitFor({ state: 'detached' });
      assert.equal(await contextBlock.locator('.prose').isVisible(), false);
      await contextTrigger.press('Enter');
      await contextBlock.locator('.prose').waitFor();
      await contextEntry
        .getByRole('button', { name: '收起过程', exact: true })
        .evaluate((node) => node.click());
      await page.waitForFunction(() => !document.querySelector('#message-context-disclosure .process-frame'));
      await contextEntry
        .getByRole('button', { name: '展开过程', exact: true })
        .evaluate((node) => node.click());
      await contextBlock.locator('.prose').waitFor();
      assert.equal(
        await contextTrigger.getAttribute('aria-expanded'),
        'true',
        'Context restores the existing expanded-state set when its process is remounted',
      );
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log(
    'Nested disclosure reveals, focus, stale scroll cancellation and passive summary updates pass on desktop/mobile in light/dark themes',
  );
} finally {
  await browser.close();
}
