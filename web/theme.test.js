import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import {
  conversationItem,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  waitForApp,
  openSettings,
  setTheme,
  expandProcesses,
  toolItem,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, colorScheme: 'light' });
const page = await context.newPage();
const errors = [];
context.on('page', (page) => page.on('pageerror', (error) => errors.push(error.message)));
page.on('pageerror', (error) => errors.push(error.message));
const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const tokens = (page) =>
  page.evaluate(() =>
    Object.fromEntries(
      ['--text', '--thinking', '--tool', '--accent', '--diff-added', '--diff-removed', '--skill'].map(
        (name) => [name, getComputedStyle(document.documentElement).getPropertyValue(name).trim()],
      ),
    ),
  );
async function fixture(page) {
  const turn = conversationTurn('theme-turn');
  const thought = conversationItem(turn.id, 'theme-thought', 0, {
    kind: 'reasoning',
    text: '## 检查主题\n\n**思考文字**比正文稍淡，仍然可以清晰阅读。',
    elapsed_seconds: 1,
    finished: true,
  });
  const tool = toolItem(turn.id, 'theme-tool', 1, {
    name: 'bash',
    description: 'pwd',
    input: { command: 'pwd', timeout: 30 },
    result: { Ok: { text: 'src/main.rs\n执行完成', attachments: [] } },
  });
  const answer = messageItem(
    turn.id,
    'theme-answer',
    2,
    '主题验证\n\n```rust\nfn main() { println!("Ash"); }\n```',
  );
  await mockTurnConversation(page, {
    turns: [turn],
    items: [thought, tool.item, answer],
    details: [tool.detail],
  });
}
try {
  await mkdir('../tmp/ui-review', { recursive: true });
  await context.addInitScript(() => {
    if (location.origin === 'null') return;
    localStorage.setItem(
      'ash.theme-profiles',
      JSON.stringify({
        light: { variant: 'light', theme: { ink: '#110000', surface: '#ffffdd', fonts: { ui: 'Inter' } } },
      }),
    );
  });
  await fixture(page);
  await page.goto(url);
  await waitForApp(page);
  await page.waitForFunction(() => document.querySelector('.code-block span[style]'));
  const code = await page.locator('.code-block code').elementHandle();
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
  assert.equal((await tokens(page))['--text'], '#e7e7e5');
  assert.ok(await code.evaluate((node) => node.isConnected), 'System scheme changes retain code nodes');
  await page.emulateMedia({ colorScheme: 'light' });
  await page.waitForFunction(() => document.documentElement.dataset.theme === 'light');
  await openSettings(page);
  const colorSelect = page.locator('button[aria-label="配色"]');
  await colorSelect.click();
  assert.deepEqual(await page.getByRole('option').allTextContents(), ['系统', '深色', '浅色']);
  assert.equal(
    await page.locator('#settings-dialog .select-menu').count(),
    1,
    'Nested selects stay in the dialog focus scope',
  );
  await page.keyboard.press('Escape');
  await page.getByRole('listbox', { name: '配色', exact: true }).waitFor({ state: 'hidden' });
  assert.equal(
    await page.locator('#settings-dialog').isVisible(),
    true,
    'Escape only closes the nested select',
  );
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '配色');
  await colorSelect.click();
  await page.getByRole('option', { name: '系统', exact: true }).click();
  assert.equal(await colorSelect.textContent(), '系统');
  assert.equal(await page.locator('.appearance-field').count(), 3);
  assert.equal(await page.locator('.theme-config, .theme-preview, .font-search[placeholder]').count(), 0);
  assert.equal(await page.getByLabel('代码配色', { exact: true }).count(), 0);
  assert.equal(await page.getByRole('button', { name: '移除 Inter', exact: true }).isVisible(), true);
  await page.locator('#close-settings').click();
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
  await expandProcesses(page);
  await page.getByRole('button', { name: '展开过程分组', exact: true }).click();
  await page.locator('[data-item=theme-thought] .disclosure-trigger').click();
  const thinking = await page
    .locator('[data-item=theme-thought] .markdown p')
    .evaluate((node) => getComputedStyle(node).color);
  const heading = await page
    .locator('[data-item=theme-thought] .markdown :is(h2,h3,h4)')
    .evaluate((node) => getComputedStyle(node).color);
  const reply = await page
    .locator('.conversation-step[data-step="text"] .markdown p')
    .evaluate((node) => getComputedStyle(node).color);
  assert.equal(thinking, heading);
  assert.notEqual(thinking, reply);
  await page.locator('[data-item=theme-tool] button.tool-name').click();
  await page.locator('.tool-output pre').waitFor();
  assert.equal(await page.locator('.tool-input pre').isVisible(), true);
  assert.match(await page.locator('.tool-input pre').innerText(), /pwd/);
  await page.locator('[data-item=theme-tool] button.tool-name').focus();
  await page.keyboard.press('Enter');
  await page.locator('.tool-card-body').waitFor({ state: 'hidden' });
  const light = await tokens(page);
  assert.equal(light['--text'], '#242424');
  assert.equal(light['--skill'], '#695b8c');
  assert.equal(light['--diff-added'], '#33734b');
  assert.notEqual(light['--thinking'], light['--text']);
  await page.reload();
  await waitForApp(page);
  assert.deepEqual(await tokens(page), light);
  await expandProcesses(page);
  await page.getByRole('button', { name: '展开过程分组', exact: true }).click();
  const sibling = await context.newPage();
  await fixture(sibling);
  await sibling.goto(url);
  await waitForApp(sibling);
  assert.deepEqual(await tokens(sibling), light);
  await setTheme(page, 'dark');
  await sibling.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
  assert.notEqual((await tokens(page))['--text'], light['--text']);
  await setTheme(page, 'light');
  await sibling.waitForFunction(() => document.documentElement.dataset.theme === 'light');
  assert.deepEqual(await tokens(sibling), light);
  for (const variant of ['light', 'dark']) {
    await setTheme(page, variant);
    await page.locator('[data-item=theme-thought] .disclosure-trigger').click();
    await page.locator('[data-item=theme-tool] button.tool-name').click();
    await page.locator('#conversation').evaluate((node) => (node.scrollTop = 0));
    await page.screenshot({ path: `../tmp/ui-review/tools-theme-${variant}.png` });
    await page.locator('[data-item=theme-thought] .disclosure-trigger').click();
    await page.locator('[data-item=theme-tool] button.tool-name').click();
  }
  await page.emulateMedia({ reducedMotion: 'reduce' });
  for (const size of [
    { width: 375, height: 812 },
    { width: 812, height: 375 },
  ]) {
    await page.setViewportSize(size);
    await page.evaluate(() => (document.documentElement.style.fontSize = '20px'));
    await page.locator('[data-item=theme-tool] button.tool-name').click();
    await page.locator('.tool-input pre').waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    const rowUnit = await page
      .locator('.process-window')
      .evaluate((node) => Number.parseFloat(getComputedStyle(node).lineHeight));
    assert.equal(
      (await page.locator('[data-item=theme-tool] .tool-card-header').boundingBox()).height,
      rowUnit,
    );
    assert.ok((await page.locator('[data-copy-output]').boundingBox()).height >= 44);
    await page.locator('[data-copy-output]').evaluate((node) => node.scrollIntoView({ block: 'center' }));
    await page.screenshot({ path: `../tmp/ui-review/tools-theme-${size.width}.png` });
    await page.locator('[data-item=theme-tool] button.tool-name').click();
  }
  assert.deepEqual(errors, []);
  console.log(
    'Compact tools, secondary thinking colors, theme persistence, cross-tab sync and responsive controls pass',
  );
} finally {
  await browser.close();
}
