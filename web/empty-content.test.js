import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeMessage, mockConversation, textPart, waitForApp, zeroUsage } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const thought = (id, text, durability = 'confirmed') => ({
  id,
  durability,
  body: { kind: 'reasoning', text, elapsed_seconds: 0, finished: true },
});

try {
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const fixture = await mockConversation(page, 'Initial answer');
      await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
      await waitForApp(page);
      let parent = 'output-entry';
      const emit = (id, parts, values = {}) => {
        const message = makeMessage(id, 'render-session', parts, {
          parent_id: parent,
          ...values,
        });
        parent = id;
        fixture.emit(message);
        return { message, entry: page.locator(`#message-${id}`) };
      };
      const open = (entry) => entry.getByRole('button', { name: '展开过程', exact: true }).click();
      const assertNoToggle = async (entry) => {
        await entry.locator('.message-status:not(.message-status-toggle)').waitFor();
        assert.equal(await entry.locator('.message-status').isDisabled(), true);
      };

      const { entry: empty } = emit('empty-process', [
        thought('empty-thought', ''),
        thought('blank-thought', ' \n\u2003'),
        textPart('blank-text', ' \n'),
        textPart('empty-answer', 'Answer without a visible process'),
      ]);
      await open(empty);
      await assertNoToggle(empty);
      assert.equal(await empty.locator('.process-frame').count(), 0, 'Empty process has no frame');
      assert.equal(await empty.locator('.thought-block').count(), 0);
      await empty.getByText('Answer without a visible process', { exact: true }).waitFor();

      const { entry: receipt } = emit(
        'empty-with-receipt',
        [
          thought('receipt-blank-thought', ' '),
          { id: 'user-receipt', body: { kind: 'received', input_ids: ['input-entry'] } },
          textPart('receipt-answer', 'Answer after received input'),
        ],
        { user_receipts: [{ part_id: 'user-receipt', position: 1, input_ids: ['input-entry'] }] },
      );
      await open(receipt);
      await assertNoToggle(receipt);
      await receipt
        .locator('[data-input="input-entry"]')
        .getByText('检查渲染效果', { exact: true })
        .waitFor();

      for (const [index, text] of ['', ' \n\u2003'].entries()) {
        const { entry } = emit(`empty-summary-${index}`, [
          {
            id: `blank-summary-${index}`,
            body: {
              kind: 'summary',
              progress: {
                kind: 'finished',
                text,
                elapsed_seconds: 0,
                covered_through: 'input-entry',
                covered_part: null,
              },
            },
          },
          textPart(`summary-answer-${index}`, 'Answer after summary'),
        ]);
        await open(entry);
        const trigger = entry.locator('.summary-card .disclosure-trigger');
        await trigger.waitFor();
        assert.equal(await trigger.isDisabled(), true, 'Blank summaries cannot be expanded');
        await trigger.evaluate((node) => node.click());
        assert.equal(await trigger.getAttribute('aria-expanded'), 'false');
        assert.equal(await entry.locator('.summary-card .disclosure-content').count(), 0);
      }

      const { entry: paged } = emit('paged-process', [
        thought('earlier-thought', 'Visible thought on an earlier page'),
        ...Array.from({ length: 60 }, (_, index) => thought(`paged-blank-${index}`, ' ')),
        textPart('paged-answer', 'Answer after a partially loaded process'),
      ]);
      await open(paged);
      await paged.getByRole('button', { name: '更早的步骤', exact: true }).click();
      await paged.locator('[data-part="earlier-thought"]').waitFor();
      assert.equal(await paged.locator('.message-status').isDisabled(), false);
      await paged.locator('[data-part="earlier-thought"] .disclosure-trigger').click();
      await paged.getByText('Visible thought on an earlier page', { exact: true }).waitFor();

      const { message: streaming, entry: live } = emit(
        'live-empty-process',
        [
          { ...textPart('live-blank-text', ' '), durability: 'temporary' },
          { ...textPart('live-answer', ''), durability: 'temporary' },
        ],
        {
          execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
        },
      );
      await assertNoToggle(live);
      assert.equal(await live.locator('.process-frame').count(), 0);
      const reads = () =>
        fixture.sockets.calls.filter(
          (call) => call.method === 'session/process' && call.params.message_id === streaming.id,
        ).length;
      const before = reads();
      assert.equal(before, 1, 'Live process loads once before it is known to be empty');
      streaming.parts[0].body.text = ' Text arriving after an empty chunk';
      fixture.emit(streaming);
      await live.locator('[data-part="live-blank-text"]').waitFor();
      assert.equal(await live.locator('.message-status').isDisabled(), false);
      await frames(page);
      assert.equal(reads(), before, 'Hiding empty content retains the original range, without reloading');
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log(
    'Empty processes, blank summaries, receipts, partial pages and live empty-to-text updates pass in both themes and viewports',
  );
} finally {
  await browser.close();
}
