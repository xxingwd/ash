import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { makeMessage, textPart, mockConversation, waitForApp, zeroUsage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      page.setDefaultTimeout(10000);
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Existing answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      for (const start of [20, 70]) {
        const id = `recovered-process-${start}`;
        const recoveredSteps = Array.from({ length: 70 }, (_, index) => ({
          id: `${id}-step-${index}`,
          durability: 'confirmed',
          body: { kind: 'reasoning', text: `Recovered ${index}`, elapsed_seconds: 1, finished: true },
        }));
        fixture.emit(
          makeMessage(id, 'render-session', [...recoveredSteps, textPart(`${id}-answer`, 'Still working')], {
            parent_id: start === 20 ? 'output-entry' : 'recovered-process-20',
            execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
          }),
        );
        const recovered = page.locator(`#message-${id}`);
        await recovered.locator(`[data-part="${id}-step-69"]`).waitFor();
        await page.evaluate(
          async ({ id, steps }) => {
            const { facts, conversation } = await import('/src/store.ts');
            facts.page('render-session', {
              kind: 'process',
              range: {
                range_id: `${id}-full`,
                session_id: 'render-session',
                message_id: id,
                start: 0,
                end: 70,
                before: null,
                after: null,
              },
              parts: steps.map((part, position) => ({ ...part, position })),
            });
            facts.releaseObservation('render-session');
            conversation.publish();
          },
          { id, steps: recoveredSteps },
        );
        await recovered.getByRole('button', { name: '补齐后续步骤', exact: true }).waitFor();
        const control = await recovered
          .locator(`[data-part="${id}-step-69"] .disclosure-trigger`)
          .elementHandle();
        await control.focus();
        await page.evaluate(
          async ({ id, start, steps }) => {
            const { facts, conversation } = await import('/src/store.ts');
            facts.page('render-session', {
              kind: 'process',
              range: {
                range_id: `${id}-terminal`,
                session_id: 'render-session',
                message_id: id,
                start,
                end: 70,
                before: {
                  session_id: 'render-session',
                  message_id: id,
                  part_id: `${id}-step-${Math.min(start, 69)}`,
                  confirmed_through: `${id}-step-69`,
                },
                after: null,
              },
              parts: steps.map((part, position) => ({ ...part, position })).slice(start),
            });
            conversation.publish();
          },
          { id, start, steps: recoveredSteps },
        );
        await recovered
          .getByRole('button', { name: '补齐后续步骤', exact: true })
          .waitFor({ state: 'detached' });
        assert.ok(
          await control.evaluate((node) => node.isConnected && node === document.activeElement),
          'A same-edge terminal page removes the gap without replacing the focused step',
        );
      }
      assert.deepEqual(errors, []);
      await page.close();
    }
  console.log('Recovered process endpoints and focused steps passed (desktop/mobile, light/dark)');
} finally {
  await browser.close();
}
