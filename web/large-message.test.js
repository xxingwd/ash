import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { mockTextConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const text = '中🙂文🌏'.repeat(250_000);
  await mockTextConversation(page, text);
  const started = performance.now();
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const content = page.locator('.markdown:visible').first();
  await content.waitFor({ timeout: 60000 });
  assert.equal((await content.textContent()).trimEnd(), text);
  assert.ok(
    await content.evaluate((node) => {
      const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) if (walker.currentNode.length > 513) return false;
      return true;
    }),
  );
  assert.deepEqual(errors, []);
  console.log(
    JSON.stringify({
      test: 'complete million Unicode paragraph in production UI',
      milliseconds: performance.now() - started,
      unicode_characters: 1_000_000,
      utf16_units: text.length,
    }),
  );
} finally {
  await browser.close();
}
