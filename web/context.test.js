import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockConversation, waitForApp, makeMessage, textPart, expandProcesses } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const fixture = await mockConversation(page, 'Earlier answer');
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
    await waitForApp(page);
    const context = {
      id: 'rules',
      body: {
        kind: 'context',
        update: {
          kind: 'instructions',
          files: [{ path: '/workspace/AGENTS.md', body: 'First rule\nSecond rule' }],
        },
      },
    };
    const message = makeMessage(
      'context-output',
      'render-session',
      [context, textPart('context-answer', 'Answer after context')],
      {
        parent_id: 'output-entry',
        execution: {
          kind: 'running',
          started_at: '',
          usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
        },
      },
    );
    fixture.emit(message);
    const entry = page.locator('#message-context-output');
    await expandProcesses(page);
    const disclosure = entry.locator('[data-part="rules"]');
    await disclosure.waitFor();
    const summary = disclosure.getByRole('button');
    assert.equal(await summary.getAttribute('aria-expanded'), 'false');
    assert.equal(
      await disclosure.locator('.disclosure-content').isVisible(),
      false,
      'Folded context hides its body',
    );
    await summary.click();
    await disclosure.getByText('First rule\nSecond rule', { exact: false }).waitFor();
    const node = await summary.elementHandle();
    await summary.focus();
    fixture.emit({ ...message, parts: [context, textPart('context-answer', 'Updated answer')] });
    await entry.getByText('Updated answer', { exact: true }).waitFor();
    assert.ok(await node.evaluate((node) => node.isConnected && node === document.activeElement));
    assert.equal(await summary.getAttribute('aria-expanded'), 'true');
    assert.equal(
      await disclosure.locator('.prose').evaluate((node) => getComputedStyle(node).whiteSpace),
      'pre-wrap',
    );
    const revoked = { id: 'revoke', body: { kind: 'context', update: { kind: 'instructions', files: [] } } };
    fixture.emit({ ...message, parts: [context, revoked, textPart('context-answer', 'Revoked answer')] });
    const revoke = entry.locator('[data-part="revoke"]');
    await revoke.getByRole('button').click();
    await revoke.getByText('之前的指令已撤销', { exact: true }).waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.deepEqual(errors, []);
    await page.close();
    console.log(`Context disclosure verified at ${width}px`);
  }
} finally {
  await browser.close();
}
