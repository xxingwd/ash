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
  for (const { width, height, fontSize } of [
    { width: 1440, height: 1128 },
    { width: 375, height: 812 },
    { width: 812, height: 375 },
    { width: 375, height: 812, fontSize: 17 },
  ]) {
    const page = await browser.newPage({ viewport: { width, height }, reducedMotion: 'reduce' });
    if (fontSize) {
      await page.addInitScript((value) => {
        document.addEventListener('DOMContentLoaded', () => {
          document.documentElement.style.fontSize = `${value}px`;
        });
      }, fontSize);
    }
    const turn = conversationTurn('scroll');
    const tools = Array.from({ length: 56 }, (_, i) =>
      toolItem(turn.id, `tool-${i}`, i + 1, {
        name: 'bash',
        description: `Step ${i + 1}`,
        result: { Ok: { text: 'Reported a line.\n'.repeat(100) + 'End of output', attachments: [] } },
      }),
    );
    await mockTurnConversation(page, {
      turns: [turn],
      items: [
        messageItem(turn.id, 'input', 0, 'Run steps', { source: { kind: 'user' } }),
        ...tools.map(({ item }) => item),
        messageItem(turn.id, 'final', 57, 'All done'),
      ],
      details: tools.map(({ detail }) => detail),
    });
    await page.goto(`${server.resolvedUrls.local[0]}sessions/render-session`);
    const entry = page.locator('[data-turn="scroll"]');
    await entry.getByRole('button', { name: '展开执行过程', exact: true }).click();
    const heading = entry.locator('[data-process-group] > button');
    const port = entry.locator('.process-window');
    const headingOffset = () =>
      heading.evaluate(
        (node) =>
          node.getBoundingClientRect().top - node.closest('.process-window').getBoundingClientRect().top,
      );
    await heading.waitFor();
    const before = await headingOffset();
    await heading.click();
    await port.locator('[data-item="tool-0"]').waitFor();
    const expanded = await heading.evaluate((node) => {
      const port = node.closest('.process-window');
      const view = port.getBoundingClientRect();
      const arrow = node.querySelector('svg').getBoundingClientRect();
      return {
        offset: node.getBoundingClientRect().top - view.top,
        arrowVisible: arrow.top >= view.top - 1 && arrow.bottom <= view.bottom + 1,
        height: view.height,
        cap: innerHeight * 0.54,
      };
    });
    assert.ok(Math.abs(expanded.offset - before) <= 1, 'expanding keeps the group heading in place');
    assert.ok(expanded.arrowVisible, 'the collapse arrow stays with the visible heading');
    assert.ok(Math.abs(expanded.height - expanded.cap) <= 1, 'long processes use the same viewport cap');
    const wheel = async (delta) => {
      await port.evaluate((node) => {
        node.dataset.testSettled = 'false';
        node.addEventListener('scrollend', () => (node.dataset.testSettled = 'true'), { once: true });
      });
      await port.hover({ position: { x: 80, y: 75 } });
      await page.mouse.wheel(0, delta);
      await page.waitForFunction(
        () => document.querySelector('.process-window').dataset.testSettled === 'true',
      );
    };
    const position = () => port.evaluate((node) => node.scrollTop);
    const start = await position();
    await wheel(173);
    const down = await position();
    assert.ok(Math.abs(down - start - 173) <= 1, 'the wheel moves several rows without snapping');
    await wheel(-91);
    assert.ok(Math.abs(down - (await position()) - 91) <= 1, 'reverse scrolling also stays native');

    const name = port.locator('[data-index] .tool-name').filter({ visible: true }).last();
    await name.click();
    await port.getByText(/End of output/).waitFor({ state: 'attached' });
    const freelyScrolled = await port.evaluate((node) => {
      const detail = node.querySelector('.tool-output');
      const top = detail.getBoundingClientRect().top - node.getBoundingClientRect().top + node.scrollTop;
      const target = Math.round(top + 153);
      node.scrollTop = target;
      return node.scrollTop === target && getComputedStyle(node).scrollSnapType === 'none';
    });
    assert.ok(freelyScrolled, 'expanded content remains freely scrollable');
    await page.close();
  }
  console.log('Compact process rows and expanded details scroll freely');
} finally {
  await browser?.close();
  await server.close();
}
