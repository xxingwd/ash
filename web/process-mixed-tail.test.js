import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { conversationTurn, messageItem, mockTurnConversation, toolItem } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, watch: null, hmr: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const viewport of [
    { width: 1440, height: 960 },
    { width: 375, height: 812 },
  ]) {
    const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
    const turn = conversationTurn('mixed');
    const paragraph = 'First sentence of the paragraph.  \nMore words on the second line.  \nThe ending.';
    const items = [messageItem(turn.id, 'input', 0, 'Run the checks', { source: { kind: 'user' } })];
    for (let i = 0; i < 9; i++) {
      items.push(messageItem(turn.id, `note-${i}`, items.length, `${paragraph} ${i + 1}`));
      items.push(toolItem(turn.id, `tool-${i}`, items.length, { name: 'bash', description: 'Check' }).item);
    }
    items.push(messageItem(turn.id, 'final', items.length, 'Final response outside the process.'));
    await mockTurnConversation(page, { turns: [turn], items });
    await page.goto(`${server.resolvedUrls.local[0]}sessions/render-session`);
    const entry = page.locator('[data-turn="mixed"]');
    await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
    const port = entry.locator('.process-window');
    await port.getByText('The ending. 9', { exact: false }).waitFor({ state: 'attached' });
    await page.waitForFunction(() => {
      const node = document.querySelector('.process-window');
      return node.scrollTop > 0 && node.scrollHeight - node.clientHeight - node.scrollTop <= 1;
    });
    const state = () =>
      port.evaluate((node) => {
        const { bottom, height } = node.getBoundingClientRect();
        const groups = [...node.querySelectorAll('[data-process-group] > button')];
        return {
          scrollTop: node.scrollTop,
          height,
          lastVisible: groups.at(-1).getBoundingClientRect().bottom <= bottom + 1,
        };
      });
    const initial = await state();
    assert.ok(initial.lastVisible, 'automatic following still shows the last group');

    await port.evaluate((node) => {
      node.dataset.testSettled = 'false';
      node.addEventListener('scrollend', () => (node.dataset.testSettled = 'true'), { once: true });
    });
    await port.hover({ position: { x: 80, y: 75 } });
    await page.mouse.wheel(0, -71);
    await page.waitForFunction(
      () => document.querySelector('.process-window').dataset.testSettled === 'true',
    );
    const manual = await state();
    assert.ok(Math.abs(initial.scrollTop - manual.scrollTop - 71) <= 1);
    assert.equal(manual.height, initial.height, 'manual reading keeps the same window height');

    const typography = () =>
      port.evaluate((node) => ({
        prose: parseFloat(getComputedStyle(node.querySelector('.markdown > p')).lineHeight),
        group: node.querySelector('[data-process-group] > button').getBoundingClientRect().height,
        gap: parseFloat(getComputedStyle(node).rowGap),
      }));
    const gapUnits = viewport.width <= 700 ? 1 : 2;
    assert.deepEqual(await typography(), { prose: 24, group: 24, gap: 4 * gapUnits });
    await page.evaluate(() => (document.documentElement.style.fontSize = '18px'));
    assert.deepEqual(await typography(), { prose: 27, group: 27, gap: 4.5 * gapUnits });
    await page.close();
  }
  console.log('Mixed process history follows the tail and preserves native reading with shared row heights');
} finally {
  await browser?.close();
  await server.close();
}
