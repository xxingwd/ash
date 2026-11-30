import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { mockTextConversation, waitForApp } from './test-helpers.js';

// Exercise the real App and resize handles without a backend or user configuration.
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  const base = `http://127.0.0.1:${server.httpServer.address().port}`;
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const colorScheme of ['light', 'dark']) {
    const page = await browser.newPage({ viewport: { width: 2560, height: 960 }, colorScheme });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await mockTextConversation(page, 'Resize panels without replacing this conversation.');
    await page.goto(`${base}/sessions/render-session`);
    await waitForApp(page);
    const input = page.locator('#message-input');
    await input.fill('Keep this draft');
    const left = page.getByRole('separator', { name: '调整项目侧栏宽度' });
    const right = page.getByRole('separator', { name: '调整工作区侧栏宽度' });
    const width = async (handle) => Number(await handle.getAttribute('aria-valuenow'));
    const maximum = async (handle) => Number(await handle.getAttribute('aria-valuemax'));
    assert.equal(await maximum(left), 896);
    assert.equal(await maximum(right), 1280);

    // A large pointer drag must stop at the percentage cap rather than the old pixel cap.
    const box = await left.boundingBox();
    await page.mouse.move(box.x + 4, box.y + 100);
    await page.mouse.down();
    await page.mouse.move(1800, box.y + 100, { steps: 8 });
    await page.mouse.up();
    assert.equal(await width(left), 896);
    for (let i = 0; i < 30; i++) await right.press('Shift+ArrowLeft');
    assert.equal(await width(right), 1280);
    assert.deepEqual(
      await page
        .locator('.workspace-grid')
        .evaluate((node) => getComputedStyle(node).gridTemplateColumns.split(' ').map(parseFloat)),
      [896, 384, 1280],
      'The rendered columns use viewport shares and retain conversation space',
    );
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:left')), '896');
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:right')), '1280');
    await page.reload();
    await waitForApp(page);
    assert.equal(await width(left), 896);
    assert.equal(await width(right), 1280);
    await input.fill('Keep this draft');
    const reloaded = await input.elementHandle();

    await page.setViewportSize({ width: 1440, height: 960 });
    await page.waitForFunction(
      () => document.querySelector('.resize-left').getAttribute('aria-valuemax') === '504',
    );
    assert.ok((await width(left)) <= 504);
    assert.ok((await width(right)) <= 720);
    assert.ok(1440 - (await width(left)) - (await width(right)) >= 360);
    await right.press('Home');
    await left.press('Home');
    assert.equal(await width(left), 240);
    assert.equal(await width(right), 360);
    assert.ok(await reloaded.evaluate((node) => node.isConnected));
    assert.equal(await input.inputValue(), 'Keep this draft');

    await page.setViewportSize({ width: 375, height: 812 });
    await left.waitFor({ state: 'hidden' });
    await right.waitFor({ state: 'hidden' });
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:left')), '240');
    assert.equal(await page.evaluate(() => localStorage.getItem('ash:width:right')), '360');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.ok(await reloaded.evaluate((node) => node.isConnected));
    assert.equal(await input.inputValue(), 'Keep this draft');
    assert.deepEqual(errors, []);
    await page.close();
    console.log(
      `PASS panel widths: percentage caps, persistence, keyboard reset, responsive continuity (${colorScheme})`,
    );
  }
} finally {
  await browser?.close();
  await server.close();
}
