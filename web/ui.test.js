import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockTextConversation, waitForApp, setTheme } from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } }),
  errors = [];
page.on('pageerror', (e) => errors.push(e.message));
try {
  await mockTextConversation(page, 'Responsive conversation\n\n```rust\nfn main() {}\n```');
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('[data-item="render-session-output"]').waitFor();
  assert.equal(
    await page.locator('.sidebar-header .ash-logo').count(),
    1,
    'Navigation uses the shared Ash mark',
  );
  const composer = page.locator('.composer');
  const before = await composer.boundingBox();
  assert.equal(before.height, 94, 'The desktop composer has two shorter input rows and one control row');
  await page.locator('#message-input').click();
  const focused = await page.locator('#message-input').evaluate((node) => {
    const input = getComputedStyle(node),
      shell = getComputedStyle(node.closest('.composer'));
    return {
      inputOutline: input.outlineStyle,
      inputBorder: input.borderWidth,
      shellOutline: shell.outlineStyle,
      shellBorder: shell.borderWidth,
    };
  });
  assert.deepEqual(
    focused,
    { inputOutline: 'none', inputBorder: '0px', shellOutline: 'none', shellBorder: '0px' },
    'Focusing the composer adds no border or outline',
  );
  assert.deepEqual(await composer.boundingBox(), before, 'Focusing does not shift the composer');
  await page.locator('#message-input').press('Tab');
  assert.ok(
    await page.evaluate(
      () =>
        document.activeElement.matches(':focus-visible') &&
        getComputedStyle(document.activeElement).outlineStyle !== 'none',
    ),
    'Keyboard navigation retains a visible control focus',
  );
  await page.locator('#message-input').fill(Array(12).fill('A multiline draft').join('\n'));
  await page.waitForFunction(() => document.querySelector('#message-input').clientHeight > 100);
  await page.locator('#message-input').fill('');
  await page.waitForFunction(() => document.querySelector('#composer').clientHeight === 94);

  await page.keyboard.press('Control+,');
  const tabs = page.locator('.settings-nav');
  assert.equal(await tabs.getAttribute('aria-orientation'), 'vertical');
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.setViewportSize({ width: 375, height: 812 });
  await page.waitForFunction(
    () => document.querySelector('.settings-nav').getAttribute('aria-orientation') === 'horizontal',
  );
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.locator('#close-settings').click();
  await tabs.waitFor({ state: 'hidden' });
  assert.equal(
    await page.locator('#toggle-agents').getAttribute('aria-expanded'),
    'false',
    'Narrow layout exposes the actual drawer state',
  );

  for (const width of [1440, 812, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    // ScrollArea measures the resized viewport in its ResizeObserver and next animation frame.
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
      false,
      `No page overflow at ${width}px`,
    );
    const input = page.locator('#message-input');
    await input.fill('line one\nline two');
    const geometry = await page.locator('.composer').boundingBox();
    assert.ok(geometry.y >= 0 && geometry.y + geometry.height <= 812);
    await input.press('Shift+Enter');
    assert.equal((await input.inputValue()).split('\n').length, 3);
    await input.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true }));
      node.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
    });
    assert.ok((await input.inputValue()).includes('line one'));
  }
  await setTheme(page, 'dark');
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.reload();
  await waitForApp(page);
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.keyboard.press('Control+k');
  await page.locator('#command-palette').waitFor();
  await page.locator('#command-search').fill('不存在的命令');
  await page.getByText('没有匹配的命令或会话').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('#command-palette').waitFor({ state: 'hidden' });
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
