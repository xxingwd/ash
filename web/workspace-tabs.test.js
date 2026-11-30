import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { mockTextConversation, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const host = 'a-very-long-resource-name-that-needs-an-ellipsis.example.invalid';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await mockTextConversation(page, `Website: https://${host}/document`);
  await page.route('**/api/workspace/tree?*', (route) =>
    route.fulfill({ json: { path: '/fixture/render', entries: [], truncated: false } }),
  );
  await page.route('**/api/workspace/git?*', (route) =>
    route.fulfill({ json: { root: '/fixture/render', files: [] } }),
  );
  await page.route(`https://${host}/document`, (route) =>
    route.fulfill({ contentType: 'text/html', body: '<input aria-label="Preview draft">' }),
  );
  await page.goto(base);
  await waitForApp(page);
  await page.getByRole('link', { name: `https://${host}/document`, exact: true }).click();
  const tab = page.getByRole('tab', { name: host, exact: true });
  const close = page.getByRole('button', { name: `关闭 ${host}`, exact: true });
  const preview = page.frameLocator('.web-preview:visible').getByLabel('Preview draft');
  await preview.fill('Retained draft');
  const frame = await page.locator('.web-preview:visible').elementHandle();
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await tab.click();
  assert.ok(await frame.evaluate((node) => node.isConnected));
  assert.equal(await preview.inputValue(), 'Retained draft');

  await page.setViewportSize({ width: 1051, height: 812 });
  await page.keyboard.press('Tab');
  await page.getByRole('tab', { name: '文件', exact: true }).focus();
  await tab.focus();
  await page.waitForFunction((host) => {
    const tab = [...document.querySelectorAll('[role=tab]')].find((node) => node.textContent === host);
    const root = tab.parentElement;
    const close = root.querySelector('.tab-close').getBoundingClientRect();
    const list = root.parentElement.getBoundingClientRect();
    return document.activeElement === tab && close.left >= list.left && close.right <= list.right + 1;
  }, host);
  await close.focus();
  assert.ok(await close.evaluate((node) => node === document.activeElement));
  await page.keyboard.press('Enter');
  await tab.waitFor({ state: 'detached' });
  assert.equal(
    await page.getByRole('tab', { name: '调试', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  assert.equal(await frame.evaluate((node) => node.isConnected), false);
  assert.deepEqual(errors, []);
  console.log('Long tab focus reveals its close button; keyboard close selects the previous panel.');
} finally {
  await browser.close();
}
