import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite-plus';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  waitForApp,
} from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 960 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      const earlier = conversationTurn('earlier');
      const turn = conversationTurn('tool-input', {
        running: true,
        parent: { kind: 'end_of_turn', turn_id: earlier.id },
      });
      const input = { command: 'printf preparing', cwd: 'web' };
      const ids = ['valid-input', 'invalid-input', 'scalar-input'];
      const items = ids.map((id, position) =>
        conversationItem(
          turn.id,
          id,
          position,
          {
            kind: 'tool',
            call_id: id,
            name: 'bash',
            phase: 'preparing',
            description: 'printf preparing',
            resource: null,
            waiting_for_agent: false,
          },
          'temporary',
        ),
      );
      const details = items.map((item) => ({
        ...item,
        body: {
          kind: 'tool',
          call_id: item.id,
          name: 'bash',
          input: null,
          result: null,
        },
      }));
      const fixture = await mockTurnConversation(page, {
        session: { active_turn_id: turn.id },
        turns: [earlier, turn],
        items: [messageItem(earlier.id, 'earlier-text', 0, 'Earlier answer'), ...items],
        details,
      });
      const update = (index, phase, result = null) => {
        const item = items[index];
        item.body = { ...item.body, phase, description: index === 0 ? 'printf preparing' : null };
        details[index].body = { ...details[index].body, input: index === 0 ? input : null, result };
        fixture.event({
          kind: 'item_update',
          update: { session_id: 'render-session', turn_id: turn.id, item },
        });
        fixture.event({
          kind: 'item_detail_update',
          session_id: 'render-session',
          turn_id: turn.id,
          item_id: item.id,
          operation: { kind: 'replace', detail: details[index] },
        });
      };
      await page.goto(server.resolvedUrls.local[0]);
      await waitForApp(page);
      const entry = page.locator('[data-turn="tool-input"]');
      const group = entry.locator('[data-process-group]');
      if ((await group.getAttribute('aria-expanded')) === 'false') await group.click();
      const card = entry.locator('[data-item="valid-input"] .tool-card');
      const invalid = entry.locator('[data-item="invalid-input"] .tool-card');
      const scalar = entry.locator('[data-item="scalar-input"] .tool-card');
      await card.waitFor();
      assert.equal(await card.locator('.tool-summary-text').innerText(), 'printf preparing');
      assert.equal(await invalid.locator('.tool-summary-text').innerText(), 'printf preparing');
      for (const target of [card, invalid, scalar]) await target.locator('.tool-name').click();
      assert.equal(await card.getByRole('status').innerText(), '等待执行…');
      assert.equal(await entry.locator('.tool-input').count(), 0, 'Preparing has no fabricated arguments');
      assert.equal(await entry.locator('.tool-output').count(), 0);
      assert.equal(fixture.sockets.calls.filter((call) => call.method === 'session/itemDetail').length, 3);
      const originalCard = await card.elementHandle();
      const control = await card.locator('.tool-name').elementHandle();
      await control.focus();
      await control.evaluate((node) => {
        window.toolDisrupted = false;
        window.toolObserver = new MutationObserver((records) => {
          if (records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))))
            window.toolDisrupted = true;
        });
        window.toolObserver.observe(document.querySelector('#conversation'), {
          childList: true,
          subtree: true,
        });
      });
      update(0, 'running');
      update(2, 'running');
      const parameters = JSON.stringify(input, null, 2);
      await card.locator('.tool-input pre').getByText(parameters, { exact: true }).waitFor();
      assert.equal(await card.locator('.tool-input pre').innerText(), parameters);
      await scalar.locator('.tool-input pre').waitFor();
      assert.equal(await scalar.locator('.tool-input pre').innerText(), 'null');
      assert.equal(await entry.locator('.tool-output').count(), 0);
      assert.ok(await control.evaluate((node) => node.isConnected && node === document.activeElement));
      update(0, 'finished', { Ok: { text: 'Tool finished', attachments: [] } });
      update(2, 'failed', { Err: 'Expected an object' });
      await card.locator('.tool-output').getByText('Tool finished', { exact: true }).waitFor();
      await scalar.getByRole('alert').getByText('Expected an object', { exact: true }).waitFor();
      assert.equal(await scalar.locator('.tool-input pre').innerText(), 'null');
      assert.ok(await originalCard.evaluate((node) => node.isConnected));
      assert.ok(await control.evaluate((node) => node.isConnected && node === document.activeElement));
      assert.equal(await control.getAttribute('aria-expanded'), 'true');
      assert.equal(
        await page.evaluate(() => {
          window.toolObserver.disconnect();
          return window.toolDisrupted;
        }),
        false,
      );
      update(1, 'running');
      const pre = invalid.locator('.tool-input pre');
      await pre.getByText('null', { exact: true }).waitFor();
      const section = await invalid.locator('.tool-input').elementHandle();
      const copy = invalid.getByRole('button', { name: '复制输入', exact: true });
      await copy.focus();
      await pre.evaluate((node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        const selection = getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        window.selectedInputNode = selection.anchorNode;
        window.inputWasReplaced = false;
        window.inputObserver = new MutationObserver((records) => {
          if (records.some((record) => [...record.removedNodes].some((removed) => removed.contains(node))))
            window.inputWasReplaced = true;
        });
        window.inputObserver.observe(document.querySelector('#conversation'), {
          childList: true,
          subtree: true,
        });
      });
      update(1, 'failed', { Err: 'Invalid JSON' });
      await invalid.getByRole('alert').getByText('Invalid JSON', { exact: true }).waitFor();
      assert.ok(await section.evaluate((node) => node.isConnected));
      assert.ok(await copy.evaluate((node) => node === document.activeElement));
      assert.equal(
        await page.evaluate(() => {
          window.inputObserver.disconnect();
          return window.inputWasReplaced;
        }),
        false,
      );
      assert.ok(
        await page.evaluate(
          () =>
            getSelection().anchorNode === window.selectedInputNode && getSelection().toString() === 'null',
        ),
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Tool input summaries, details, and DOM continuity passed (desktop/mobile, light/dark)');
} finally {
  await browser?.close();
  await server.close();
}
