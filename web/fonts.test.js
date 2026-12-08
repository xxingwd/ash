import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  waitForApp,
  mockTextConversation,
  openSettings,
  expandProcesses,
  conversationTurn,
  messageItem,
  mockTurnConversation,
  toolItem,
} from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const page = await context.newPage(),
  errors = [],
  fontRequests = [];
context.on('request', (r) => {
  if (r.resourceType() === 'font') fontRequests.push(r.url());
});
page.on('pageerror', (e) => errors.push(e.message));
const preferences = () => page.evaluate(() => JSON.parse(localStorage.getItem('ash.fonts')));
const sizeControl = (tab) => tab.getByRole('spinbutton', { name: '文字大小（%）' });
const removeFont = (page, name) => page.getByRole('button', { name: `移除 ${name}`, exact: true }).click();
async function addFont(page, name) {
  const input = page.getByRole('combobox', { name: '英文字体', exact: true });
  await input.fill(name);
  await page.getByRole('option', { name, exact: true }).click();
  await page.locator('.settings-heading').click();
  await page.locator('.font-menu').waitFor({ state: 'hidden' });
}
async function openTypographySample() {
  await expandProcesses(page);
  await page.getByRole('button', { name: '展开过程分组', exact: true }).click();
  await page.locator('[data-item=font-tool] button.tool-name').click();
  await page.locator('.tool-output pre').waitFor();
}
async function assertTypography() {
  const prose = await page
    .locator('.markdown p, .markdown h2, .markdown li, .markdown td, .tool-card-header .tool-name')
    .evaluateAll((nodes) => nodes.map((n) => getComputedStyle(n).fontFamily));
  const code = await page
    .locator('.markdown code, .tool-card pre')
    .evaluateAll((nodes) => nodes.map((n) => getComputedStyle(n).fontFamily));
  assert.ok(prose.length >= 5 && prose.every((f) => f === prose[0]), 'Interface and prose share a font');
  assert.ok(
    code.length >= 2 && code.every((f) => f === code[0] && f.includes('monospace')),
    'Code and tool output keep one monospace stack',
  );
  assert.notEqual(prose[0], code[0]);
}
try {
  const turn = conversationTurn('font-turn');
  const tool = toolItem(turn.id, 'font-tool', 0, {
    name: 'bash',
    description: 'pwd',
    input: { command: 'pwd' },
    result: { Ok: { text: 'done', attachments: [] } },
  });
  const answer = messageItem(
    turn.id,
    'font-answer',
    1,
    '# 标题\n\nAsh 中文与 English `inline`。\n\n- 列表\n\n| Table |\n| --- |\n| Value |\n\n```rust\nfn main() {}\n```',
  );
  await mockTurnConversation(page, { turns: [turn], items: [tool.item, answer], details: [tool.detail] });
  const origin = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5178';
  await page.goto(origin);
  await waitForApp(page);
  await openTypographySample();
  await page
    .locator('.markdown p')
    .first()
    .evaluate((n) => (window.originalParagraph = n));
  await assertTypography();
  await openSettings(page);
  assert.equal(await sizeControl(page).inputValue(), '100');
  await sizeControl(page).fill('');
  await sizeControl(page).pressSequentially('11');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '16px');
  await sizeControl(page).pressSequentially('2.5');
  assert.equal(await sizeControl(page).inputValue(), '112.5');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.text-scale')), '1.125');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '18px');
  await page.evaluate(() => {
    window.textScaleUpdates = 0;
    const observer = new MutationObserver((records) => (window.textScaleUpdates += records.length));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] });
  });
  await sizeControl(page).blur();
  assert.equal(
    await page.evaluate(() => window.textScaleUpdates),
    0,
    'blur after a valid edit does not reapply the scale',
  );
  assert.deepEqual(
    await page
      .locator('[data-item=font-answer] .markdown p')
      .first()
      .evaluate((node) => {
        const prose = getComputedStyle(node);
        const row = document.querySelector('.message-status');
        return [prose.fontSize, prose.lineHeight, row.getBoundingClientRect().height];
      }),
    ['15.75px', '27px', 27],
    'the same scale updates conversation prose and execution row height',
  );
  assert.equal(
    await page.locator('.appearance-preview p').evaluate((node) => getComputedStyle(node).fontSize),
    '15.75px',
  );
  assert.equal(await page.getByRole('button', { name: '移除 Inter', exact: true }).count(), 1);
  assert.equal(await page.getByRole('button', { name: '移除 苹方', exact: true }).count(), 1);
  await addFont(page, 'Cascadia Code');
  await removeFont(page, '思源黑体');
  assert.deepEqual(await preferences(), { english: ['inter', 'cascadia'], chinese: ['pingfang', 'yahei'] });
  await assertTypography();
  assert.ok(
    await page
      .locator('.markdown p')
      .first()
      .evaluate((n) => n === window.originalParagraph),
  );
  await page.locator('#close-settings').click();
  await page.reload();
  await waitForApp(page);
  await openSettings(page);
  assert.deepEqual(await preferences(), { english: ['inter', 'cascadia'], chinese: ['pingfang', 'yahei'] });
  assert.equal(await sizeControl(page).inputValue(), '112.5');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '18px');
  const sibling = await context.newPage();
  await mockTextConversation(sibling, 'Other tab');
  await sibling.goto(origin);
  await waitForApp(sibling);
  await openSettings(sibling);
  await sizeControl(sibling).fill('137.5');
  await page.waitForFunction(() => getComputedStyle(document.documentElement).fontSize === '22px');
  assert.equal(await sizeControl(page).inputValue(), '137.5');
  await removeFont(sibling, 'Cascadia Code');
  await page.getByRole('button', { name: '移除 Cascadia Code', exact: true }).waitFor({ state: 'detached' });
  await sibling.evaluate(() => localStorage.removeItem('ash.fonts'));
  await page.getByRole('button', { name: '移除 思源黑体', exact: true }).waitFor();
  await sibling.close();
  const input = page.getByRole('combobox', { name: '英文字体', exact: true });
  await input.fill('no-such-font');
  await page.getByText('无匹配字体', { exact: true }).waitFor();
  await input.fill('cascadia');
  await input.press('ArrowDown');
  await input.press('Enter');
  await page.locator('.settings-heading').click();
  assert.ok((await preferences()).english.includes('cascadia'));
  await removeFont(page, 'Inter');
  await removeFont(page, 'Cascadia Code');
  await page.reload();
  await waitForApp(page);
  await openTypographySample();
  await openSettings(page);
  assert.deepEqual((await preferences()).english, []);
  await assertTypography();
  await addFont(page, 'Inter');
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 960 });
    // Let responsive styles and the overlay scrollbar measure the new viewport.
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.equal(
      await page.locator('#settings-dialog').evaluate((n) => n.scrollWidth > n.clientWidth),
      false,
    );
    if (width < 1051) {
      const undersized = await page
        .locator('.appearance-settings')
        .locator('.font-value,.font-trigger,.font-search,[role="spinbutton"]')
        .filter({ visible: true })
        .evaluateAll((nodes) =>
          nodes
            .map((n) => ({
              name: n.getAttribute('aria-label') ?? n.className,
              height: n.getBoundingClientRect().height,
            }))
            .filter((n) => n.height < 44),
        );
      assert.deepEqual(undersized, [], `touch controls at ${width}px`);
    }
  }
  await sizeControl(page).fill('200');
  await sizeControl(page).press('Enter');
  assert.equal(await sizeControl(page).inputValue(), '150');
  await sizeControl(page).fill('');
  await sizeControl(page).blur();
  assert.equal(await sizeControl(page).inputValue(), '150');
  await sizeControl(page).fill('62.5');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '10px');
  await sizeControl(page).fill('25');
  await sizeControl(page).press('Enter');
  assert.equal(await sizeControl(page).inputValue(), '50');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.text-scale')), '0.5');
  await page.reload();
  await waitForApp(page);
  await openSettings(page);
  assert.equal(await sizeControl(page).inputValue(), '50');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '8px');
  await sizeControl(page).fill('100');
  assert.equal(await sizeControl(page).inputValue(), '100');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '16px');
  assert.equal(await page.evaluate(() => localStorage.getItem('ash.text-scale')), null);
  assert.deepEqual(fontRequests, []);
  assert.deepEqual(errors, []);
  console.log(
    'Font families and text scale update live, preserve DOM, persist, sync across tabs and work on narrow screens',
  );
} finally {
  await browser.close();
}
