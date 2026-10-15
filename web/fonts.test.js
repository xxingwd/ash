import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { waitForApp, mockConversation, openSettings } from './test-helpers.js';

const origin = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178';
const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const page = await context.newPage();
const errors = [], fontRequests = [];
context.on('request', request => { if (request.resourceType() === 'font') fontRequests.push(request.url()); });
page.on('pageerror', error => errors.push(error.message));
context.on('page', page => page.on('pageerror', error => errors.push(error.message)));
const preferences = page => page.evaluate(() => JSON.parse(localStorage.getItem('ash.fonts')));
const bodyFont = page => page.locator('.markdown p').first().evaluate(node => getComputedStyle(node).fontFamily);
const addFont = async (page, group, name) => {
  const input = page.getByRole('combobox', { name: group, exact: true });
  await input.click();
  await input.fill(name);
  await page.getByRole('option', { name, exact: true }).click();
  await page.locator('.settings-heading').click();
  await page.locator('.font-menu').waitFor({ state: 'hidden' });
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
};
const removeFont = (page, name) => page.getByRole('button', { name: `移除 ${name}`, exact: true }).click();
const assertSharedFont = async page => {
  const fonts = await page.locator('.markdown p, .markdown h2, .markdown li, .markdown td, .markdown code, .tool-card-header strong, .tool-hint, .tool-card pre').evaluateAll(nodes => nodes.map(node => getComputedStyle(node).fontFamily));
  assert.ok(fonts.length >= 9, 'Inspect prose, headings, lists, tables, inline/fenced code and tool arguments/results');
  assert.ok(fonts.every(font => font === fonts[0]), `All text follows the configured font: ${JSON.stringify(fonts)}`);
};

try {
  await mockConversation(page, '# Font 标题\n\nAsh 中文正文与 English text `inline`。\n\n- List 列表\n\n| Table 表格 |\n| --- |\n| Value |\n\n```rust\nfn main() {}\n```', {
    tools: [{ id: 'font-tool', name: 'bash', arguments: { command: 'pwd' }, result: { Ok: 'done' } }],
  });
  await page.goto(origin);
  await waitForApp(page);
  await page.locator('.markdown p').first().waitFor();
  await page.locator('.tool-card-header').click();
  await page.locator('.markdown p').first().evaluate(node => window.originalParagraph = node);
  await assertSharedFont(page);
  await openSettings(page);
  assert.deepEqual(await page.getByLabel('配色', { exact: true }).locator('option').allTextContents(), ['系统', '深色', '浅色']);
  await page.getByLabel('配色', { exact: true }).selectOption('dark');
  assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), 'dark');
  await page.getByLabel('配色', { exact: true }).selectOption('system');
  assert.equal(await page.getByRole('button', { name: '移除 Cascadia Code', exact: true }).count(), 1);
  assert.equal(await page.getByRole('button', { name: '移除 微软雅黑', exact: true }).count(), 1);
  assert.match(await bodyFont(page), /Cascadia Code.*Microsoft YaHei/);

  await addFont(page, '英文字体', 'Inter');
  await addFont(page, '中文字体', '苹方');
  assert.deepEqual(await preferences(page), { english: ['cascadia', 'inter'], chinese: ['yahei', 'pingfang'] });
  assert.match(await bodyFont(page), /Cascadia Code.*Inter.*Microsoft YaHei.*PingFang SC/);
  await assertSharedFont(page);
  await removeFont(page, 'Cascadia Code');
  assert.match(await bodyFont(page), /^Inter/);
  await assertSharedFont(page);
  assert.ok(await page.locator('.markdown p').first().evaluate(node => node === window.originalParagraph), 'Font changes retain the message DOM');
  await page.locator('#close-settings').click();
  await page.reload();
  await waitForApp(page);
  await openSettings(page);
  assert.deepEqual(await preferences(page), { english: ['inter'], chinese: ['yahei', 'pingfang'] });
  await assertSharedFont(page);

  const sibling = await context.newPage();
  await mockConversation(sibling, 'Other tab');
  await sibling.goto(origin);
  await waitForApp(sibling);
  await openSettings(sibling);
  await addFont(sibling, '英文字体', 'Cascadia Code');
  await page.getByRole('button', { name: '移除 Cascadia Code', exact: true }).waitFor();
  assert.match(await bodyFont(page), /Inter.*Cascadia Code/);
  await assertSharedFont(page);
  await sibling.evaluate(() => localStorage.removeItem('ash.fonts'));
  await page.getByRole('button', { name: '移除 Inter', exact: true }).waitFor({ state: 'detached' });
  assert.equal(await page.getByRole('button', { name: '移除 苹方', exact: true }).count(), 0);
  assert.match(await bodyFont(page), /Cascadia Code.*Microsoft YaHei/);
  await sibling.close();

  const english = page.getByRole('combobox', { name: '英文字体', exact: true });
  await english.fill('no-such-font');
  await page.getByText('无匹配字体', { exact: true }).waitFor();
  assert.equal(await page.locator('.font-option').count(), 0);
  await english.fill('inter');
  assert.equal(await page.locator('.font-option').count(), 1, 'Search is case insensitive');
  await english.press('ArrowDown');
  await english.press('Enter');
  await page.locator('.settings-heading').click();
  assert.ok((await preferences(page)).english.includes('inter'), 'Keyboard selection updates the preference');
  await removeFont(page, 'Inter');
  await removeFont(page, 'Cascadia Code');
  await page.reload();
  await waitForApp(page);
  await openSettings(page);
  assert.deepEqual((await preferences(page)).english, [], 'An empty selection uses browser fallback and persists');
  await assertSharedFont(page);
  await addFont(page, '英文字体', 'Cascadia Code');

  await mkdir(new URL('../tmp/ui-review/', import.meta.url), { recursive: true });
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 960 });
    const overflow = await page.locator('#settings-dialog').evaluate(node => node.scrollWidth > node.clientWidth);
    assert.equal(overflow, false, `Font settings fit ${width}px`);
    if (width < 1051) assert.ok(await page.locator('.font-value, .font-trigger, .font-search').evaluateAll(nodes => nodes.every(node => node.getBoundingClientRect().height >= 44)), 'Touch font controls retain 44px targets');
    await page.screenshot({ path: new URL(`../tmp/ui-review/fonts-${width}.png`, import.meta.url).pathname });
  }
  assert.deepEqual(fontRequests, [], 'System fonts require no font downloads');
  assert.deepEqual(errors, []);
  console.log('Unified prose/code/tool fonts, ordered selection, live updates, message retention, persistence, cross-tab sync, empty fallback, keyboard and mobile layout pass');
} finally {
  await browser.close();
}
