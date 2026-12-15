import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('resource split preserves widths and tree nodes; unbound Markdown links remain native', async () => {
  const { browser, page, serve } = await launchBrowser('test-fixtures/workspace-presentation.tsx');
  try {
    await serve();
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.goto('https://flat.test');
    const host = page.locator('#resource-fixture');
    const resizeHost = (width) =>
      host.evaluate((node, width) => {
        node.style.width = `${width}px`;
        node.style.height = '250px';
      }, width);
    const navigation = host.locator('.resource-navigation');
    const detail = host.locator('.resource-preview');
    const separator = host.getByRole('separator', { name: '调整文件树宽度' });
    const toggle = host.getByRole('button', { name: '显示文件树', exact: true });
    await resizeHost(420);
    await separator.waitFor();
    assert.equal((await navigation.boundingBox()).width, 156);
    assert.ok((await detail.boundingBox()).x < (await navigation.boundingBox()).x);
    await separator.press('ArrowLeft');
    await page.waitForFunction(() => document.querySelector('.resource-navigation').clientWidth === 166);
    await resizeHost(520);
    assert.equal((await navigation.boundingBox()).width, 166);
    assert.equal((await detail.boundingBox()).width, 350);
    const first = host.getByRole('treeitem', { name: 'entry-0' });
    const node = await first.elementHandle();
    await toggle.click();
    await navigation.waitFor({ state: 'hidden' });
    assert.equal((await detail.boundingBox()).width, 520);
    await toggle.click();
    await navigation.waitFor();
    assert.equal((await navigation.boundingBox()).width, 166);
    assert.ok(await first.evaluate((current, previous) => current === previous, node));
    await resizeHost(260);
    await separator.waitFor({ state: 'hidden' });
    assert.ok((await navigation.boundingBox()).y < (await detail.boundingBox()).y);
    await resizeHost(520);
    await separator.waitFor();
    assert.equal((await navigation.boundingBox()).width, 166);
    assert.equal((await first.boundingBox()).height, 26);
    await page.getByRole('button', { name: '125%' }).click();
    await page.waitForFunction(() => document.querySelector('.file-tree-row').offsetHeight === 33);
    assert.equal((await first.boundingBox()).height, 32.5);
    // Observe application cancellation before we suppress navigation for this isolated fixture.
    const click = (name, ctrlKey = false) =>
      page.getByRole('link', { name, exact: true }).evaluate((link, ctrlKey) => {
        let prevented;
        const event = new MouseEvent('click', { bubbles: true, cancelable: true, ctrlKey });
        window.addEventListener(
          'click',
          (event) => {
            prevented = event.defaultPrevented;
            event.preventDefault();
          },
          { once: true },
        );
        link.dispatchEvent(event);
        return prevented;
      }, ctrlKey);
    assert.equal(await click('Unbound link'), false);
    assert.equal(await click('Bound link', true), false);
    assert.equal(await click('Bound link'), true);
    assert.equal(await page.locator('output').textContent(), 'https://example.invalid/bound');
  } finally {
    await browser.close();
  }
});
