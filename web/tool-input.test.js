import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  mockConversation,
  waitForApp,
  zeroUsage,
  toolPart,
  toolPreview,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Earlier answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      const input = { command: 'printf preparing', cwd: 'web' };
      const part = (id) =>
        toolPart({
          id,
          name: 'bash',
          phase: 'preparing',
          input,
          preview: toolPreview('printf preparing'),
        });
      const message = makeMessage(
        'tool-input',
        'render-session',
        [part('valid-input'), part('invalid-input'), part('scalar-input')],
        {
          parent_id: 'output-entry',
          execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
        },
      );
      fixture.emit(message);
      const entry = page.locator('#message-tool-input');
      const card = entry.locator('[data-part="valid-input"] .tool-card');
      const invalid = entry.locator('[data-part="invalid-input"] .tool-card');
      const scalar = entry.locator('[data-part="scalar-input"] .tool-card');
      await card.waitFor();
      assert.equal(
        await card.locator('.tool-hint').innerText(),
        'printf preparing',
        'First Preparing preview already summarizes complete input',
      );
      assert.equal(await invalid.locator('.tool-hint').innerText(), 'printf preparing');
      await card.locator('.tool-block').click();
      await invalid.locator('.tool-block').click();
      await scalar.locator('.tool-block').click();
      assert.equal(await card.getByRole('status').innerText(), '等待执行…');
      assert.equal(await entry.locator('.tool-input').count(), 0, 'Preparing arguments are not downloaded');
      assert.equal(await entry.locator('.tool-output').count(), 0, 'Preparing has no output');
      assert.equal(
        fixture.sockets.calls.filter((call) =>
          ['session/toolInput', 'session/toolResult'].includes(call.method),
        ).length,
        0,
      );
      await page.evaluate(() =>
        Object.defineProperty(navigator, 'clipboard', {
          configurable: true,
          value: { writeText: async (value) => (window.copiedToolInput = value) },
        }),
      );

      const originalCard = await card.elementHandle();
      const originalControl = await card.locator('.tool-block').elementHandle();
      await originalControl.evaluate((node) => {
        // Completion intentionally moves this step into the process with moveBefore.
        // Allow that state-preserving move, but detect detach/rebuild or lost focus.
        window.toolControlDisrupted = false;
        window.toolInputObserver = new MutationObserver((records) => {
          if (
            records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))) &&
            (!node.isConnected || node !== document.activeElement)
          )
            window.toolControlDisrupted = true;
        });
        window.toolInputObserver.observe(document.querySelector('#conversation'), {
          childList: true,
          subtree: true,
        });
      });
      await card.locator('.tool-block').focus();
      message.parts[0] = toolPart({
        id: 'valid-input',
        name: 'bash',
        input,
        preview: toolPreview('printf preparing'),
      });
      message.parts[2] = toolPart({ id: 'scalar-input', name: 'bash', input: null, preview: toolPreview() });
      fixture.emit(message);
      await page.waitForFunction(() =>
        document.querySelector('[data-part="valid-input"] .tool-input pre')?.textContent.includes('\n'),
      );
      assert.equal(await card.locator('.tool-input pre').innerText(), JSON.stringify(input, null, 2));
      assert.equal(
        await scalar.locator('.tool-input pre').innerText(),
        'null',
        'Running retains non-object input',
      );
      assert.equal(await scalar.locator('.tool-hint').count(), 0);
      assert.equal(await entry.locator('.tool-output').count(), 0, 'Running calls have no fabricated output');
      assert.equal(await card.locator('.tool-block').getAttribute('aria-expanded'), 'true');
      assert.ok(
        await originalControl.evaluate((node) => node.isConnected && node === document.activeElement),
        'Running retains the focused control',
      );

      message.parts[0] = toolPart({
        id: 'valid-input',
        name: 'bash',
        input,
        preview: toolPreview('printf preparing'),
        result: { kind: 'ok', text: 'Tool finished', attachments: [] },
      });
      message.parts[2] = toolPart({
        id: 'scalar-input',
        name: 'bash',
        input: null,
        preview: toolPreview(),
        result: { kind: 'error', error: 'Expected an object' },
      });
      fixture.emit(message);
      await card.locator('.tool-output').getByText('Tool finished', { exact: true }).waitFor();
      await scalar.getByRole('alert').getByText('Expected an object', { exact: true }).waitFor();
      assert.equal(
        await scalar.locator('.tool-input pre').innerText(),
        'null',
        'Finished retains non-object input',
      );
      assert.ok(
        await originalCard.evaluate((node) => node.isConnected),
        'Completion retains the same tool card',
      );
      assert.ok(
        await originalControl.evaluate((node) => node.isConnected && node === document.activeElement),
        'Completion retains the focused control',
      );
      assert.equal(
        await card.locator('.tool-block').getAttribute('aria-expanded'),
        'true',
        'Completion retains expanded details',
      );
      assert.equal(
        await page.evaluate(() => {
          window.toolInputObserver.disconnect();
          return window.toolControlDisrupted;
        }),
        false,
        'State transitions never disconnect or defocus the existing control',
      );

      // Completing a call must only append output, not replace the input section
      // the user is reading or copying.
      message.parts[1] = toolPart({ id: 'invalid-input', name: 'bash', input: null, preview: toolPreview() });
      fixture.emit(message);
      await invalid.locator('.tool-input pre').getByText('null', { exact: true }).waitFor();
      const inputSection = await invalid.locator('.tool-input').elementHandle();
      const copyControl = await invalid
        .getByRole('button', { name: '复制参数', exact: true })
        .elementHandle();
      await copyControl.focus();
      await invalid.locator('.tool-input pre').evaluate((node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        window.selectedInputNode = selection.anchorNode;
        window.inputWasReplaced = false;
        window.inputSectionObserver = new MutationObserver((records) => {
          if (
            records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))) &&
            (!node.isConnected || selection.anchorNode !== window.selectedInputNode)
          )
            window.inputWasReplaced = true;
        });
        window.inputSectionObserver.observe(document.querySelector('#conversation'), {
          childList: true,
          subtree: true,
        });
      });
      message.parts[1] = toolPart({
        id: 'invalid-input',
        name: 'bash',
        input: null,
        preview: toolPreview(),
        result: { kind: 'error', error: 'Invalid JSON' },
      });
      fixture.emit(message);
      await invalid.getByRole('alert').getByText('Invalid JSON', { exact: true }).waitFor();
      assert.ok(
        await inputSection.evaluate((node) => node.isConnected),
        'Completion retains the original input section',
      );
      assert.ok(
        await copyControl.evaluate((node) => node.isConnected && node === document.activeElement),
        'Completion retains the focused input copy button',
      );
      assert.equal(
        await page.evaluate(() => {
          window.inputSectionObserver.disconnect();
          return window.inputWasReplaced;
        }),
        false,
        'Completion never replaces the input subtree',
      );
      assert.ok(
        await page.evaluate(() => {
          const selection = window.getSelection();
          return selection.anchorNode === window.selectedInputNode && selection.toString() === 'null';
        }),
        'Completion retains the input selection node and range',
      );
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
        false,
        'Input does not overflow the page',
      );
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Tool input summaries, raw details, and DOM continuity passed (desktop/mobile, light/dark)');
} finally {
  await browser.close();
}
