import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { mockTextConversation, setTheme, waitForApp } from './test-helpers.js';

const profiles = [
  {
    name: 'bot',
    description: 'Bot profile',
    instructions: 'Handle requests.\nReport results.',
    tools: ['read', 'send_message'],
    skills: [],
    mcp_servers: [],
  },
  { name: 'default', description: 'Default profile', instructions: 'Complete general tasks.', tools: null },
  {
    name: 'explore',
    description: 'Explore profile',
    instructions: 'Trace relevant code.',
    tools: ['read', 'grep'],
  },
  { name: 'review', description: 'Review profile', instructions: 'Verify findings.', tools: ['read'] },
];

const server = await createServer({ server: { host: '127.0.0.1', port: 0, open: false } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const theme of ['light', 'dark']) {
    for (const viewport of [
      { width: 1440, height: 960 },
      { width: 375, height: 812 },
      { width: 320, height: 568 },
      { width: 812, height: 375 },
    ]) {
      const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
      const methods = [];
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.stack));
      const firstLoad = Promise.withResolvers();
      await mockTextConversation(page, 'Profile catalog');
      await page.route('**/api/**', async (route) => {
        const request = route.request();
        assert.equal(request.method(), 'GET', 'The fixture must not write settings');
        const path = new URL(request.url()).pathname;
        if (path === '/api/profiles') {
          methods.push(request.method());
          if (methods.length === 1) {
            await firstLoad.promise;
            return route.fulfill({ status: 503, json: { error: 'Fixture unavailable' } });
          }
          return route.fulfill({ json: { profiles } });
        }
        if (path === '/api/settings/skills') return route.fulfill({ json: [] });
        if (path === '/api/settings/extensions')
          return route.fulfill({ json: { mcp_servers: [], disabled_skills: [] } });
        assert.equal(path, '/api/settings/models');
        return route.fulfill({ json: {} });
      });
      await page.goto(server.resolvedUrls.local[0]);
      await waitForApp(page);
      await setTheme(page, theme);
      await page.keyboard.press('Control+,');
      const dialog = page.getByRole('dialog', { name: '全局设置' });
      await dialog.waitFor();
      assert.deepEqual(methods, [], 'Other settings do not fetch profiles');
      const tab = dialog.getByRole('tab', { name: 'Profile', exact: true });
      await tab.click();
      const panel = dialog.getByRole('tabpanel', { name: 'Profile', exact: true });
      assert.equal(await panel.getByRole('status').count(), 0, 'Short reads do not immediately show loading');
      assert.equal(await panel.locator('[aria-busy="true"]').count(), 1);
      await panel.getByRole('status').waitFor();
      firstLoad.resolve();
      await panel.getByRole('alert').waitFor();
      assert.equal(await panel.getByRole('alert').textContent(), 'Fixture unavailable');
      await panel.getByRole('button', { name: '重试', exact: true }).click();
      const list = panel.getByRole('list', { name: '内置 Profile' });
      await list.waitFor();
      assert.deepEqual(
        await list.getByRole('button').allTextContents(),
        profiles.map(({ name }) => name),
      );
      assert.equal(await panel.getByRole('button').count(), 4, 'Only expand controls are offered');
      const bot = list.getByRole('button', { name: 'bot', exact: true });
      await bot.focus();
      await page.keyboard.press('Enter');
      const botRow = list
        .getByRole('listitem')
        .filter({ has: page.getByRole('button', { name: 'bot', exact: true }) });
      await botRow.getByText('read、send_message', { exact: true }).waitFor();
      assert.equal(await bot.getAttribute('aria-expanded'), 'true');
      assert.ok(
        await bot.evaluate((node) => document.activeElement === node && node.matches(':focus-visible')),
      );
      assert.equal(await botRow.getByText('无（明确为空）', { exact: true }).count(), 2);
      assert.equal(await botRow.getByText(profiles[0].instructions).textContent(), profiles[0].instructions);
      const defaults = list.getByRole('button', { name: 'default', exact: true });
      await defaults.click();
      const defaultRow = list
        .getByRole('listitem')
        .filter({ has: page.getByRole('button', { name: 'default', exact: true }) });
      assert.equal(await defaultRow.getByText('未指定', { exact: true }).count(), 3);
      const dialogBody = dialog.locator('.settings-panels');
      assert.ok(await dialogBody.evaluate((node) => node.scrollWidth <= node.clientWidth));
      if (viewport.width < 1050) assert.ok((await bot.boundingBox()).height >= 44);
      const rowNode = await bot.elementHandle();
      await dialog.getByRole('tab', { name: '外观', exact: true }).click();
      await tab.click();
      assert.ok(
        await rowNode.evaluate((node) => node.isConnected && node.getAttribute('aria-expanded') === 'true'),
      );
      assert.deepEqual(methods, ['GET', 'GET'], 'Expansion and tab switching do not refetch or write');
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log('Built-in Profile settings: lazy read, retry, read-only details, keyboard and layout passed.');
} finally {
  await browser?.close();
  await server.close();
}
