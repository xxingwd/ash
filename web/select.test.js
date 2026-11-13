import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

const entry = '\0virtual:select-test';
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'select-test',
      resolveId: (id) => (id === 'virtual:select-test' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
      import { createComponent, createSignal } from 'solid-js';
      import { render } from 'solid-js/web';
      import { SelectField } from '/src/components/select-field.tsx';
      import '/src/styles.css';
      const [value, setValue] = createSignal('0');
      const [options, setOptions] = createSignal(Array.from({ length: 35 }, (_, i) => ({ value: String(i), label: '项目 ' + i })));
      window.selectChanges = 0;
      window.selectOpenChanges = [];
      window.updateSelectOptions = () => setOptions((current) => [
        ...current.filter((option) => option.value !== '35').map((option) => ({ ...option, label: option.value === '10' ? '更新项目 10' : option.label })),
        { value: '35', label: '新增项目 35' },
      ]);
      render(() => createComponent(SelectField, {
        label: '项目筛选', get options() { return options(); },
        get value() { return value(); }, onChange: (next) => { window.selectChanges++; setValue(next); },
        onOpenChange: (open) => window.selectOpenChanges.push(open),
      }), document.getElementById('fixture'));
    `
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__select-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><body><div id="fixture" style="width:220px;margin:20px"></div><button id="outside">外部操作</button><script type="module" src="/@id/__x00__virtual:select-test"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
    // Do not let Playwright hide an accidentally restored native scrollbar.
    ignoreDefaultArgs: ['--hide-scrollbars'],
  });
  for (const width of [1440, 375]) {
    for (const colorScheme of ['light', 'dark']) {
      const page = await browser.newPage({ viewport: { width, height: 812 }, colorScheme });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      await page.goto(`${server.resolvedUrls.local[0]}__select-test`);
      const trigger = page.getByRole('button', { name: '项目筛选' });
      await trigger.click();
      const list = page.getByRole('listbox', { name: '项目筛选' });
      await list.waitFor();
      const metrics = await list.evaluate((node) => ({
        scrollbar: getComputedStyle(node).scrollbarWidth,
        gutter: node.offsetWidth - node.clientWidth,
        overflows: node.scrollHeight > node.clientHeight,
      }));
      assert.ok(metrics.overflows, 'Fixture must overflow');
      assert.equal(metrics.scrollbar, 'none', 'Long options use the shared overlay scrollbar');
      assert.equal(metrics.gutter, 0, 'Scrolling must not consume option width');
      const track = page.locator('.select-menu .scroll-track');
      await track.waitFor();
      await list.evaluate((node) => {
        node.scrollTop = 60;
      });
      await page.waitForFunction(
        () =>
          parseFloat(
            document.querySelector('.select-menu .scroll-thumb').style.transform.match(/[\d.]+/)[0],
          ) > 0,
      );
      const thumb = page.locator('.select-menu .scroll-thumb');
      const box = await thumb.boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2 + 60, { steps: 5 });
      await page.mouse.up();
      assert.ok(await list.evaluate((node) => node.scrollTop > 60), 'Overlay thumb remains draggable');
      assert.equal(await trigger.getAttribute('data-expanded'), '', 'Dragging does not dismiss the select');
      await page.waitForFunction(
        () => getComputedStyle(document.querySelector('.select-menu .scroll-track')).opacity === '0',
      );
      assert.ok(
        await list.evaluate((node) => node.contains(document.activeElement)),
        'An idle scrollbar hides without taking list focus away',
      );
      assert.equal(
        await list.evaluate((node) => node.offsetWidth - node.clientWidth),
        0,
        'Hiding the overlay keeps the same content width',
      );
      const selectedValue = await trigger.elementHandle();
      const listNode = await list.elementHandle();
      await page.evaluate(
        () =>
          new Promise((resolve) =>
            queueMicrotask(() => {
              window.updateSelectOptions();
              resolve();
            }),
          ),
      );
      await page.getByRole('option', { name: '新增项目 35', exact: true }).waitFor();
      assert.equal(
        await trigger.getAttribute('data-expanded'),
        '',
        'Async catalog changes keep the menu open',
      );
      assert.equal(
        await selectedValue.evaluate((node) => node.isConnected && node.textContent.trim() === '项目 0'),
        true,
        'Catalog updates retain the selected value and its trigger node',
      );
      assert.equal(
        await listNode.evaluate((node) => node.isConnected && node.contains(document.activeElement)),
        true,
        'Async catalog changes preserve the focused listbox',
      );
      assert.equal(await page.getByRole('option', { name: '更新项目 10', exact: true }).count(), 1);
      assert.equal(
        await page.evaluate(() => window.selectChanges),
        0,
        'Refreshing options is not a user selection',
      );
      assert.deepEqual(await page.evaluate(() => window.selectOpenChanges), [true]);
      await page.keyboard.press('End');
      await page.keyboard.press('Enter');
      await list.waitFor({ state: 'hidden' });
      assert.equal(
        await trigger.innerText(),
        '新增项目 35',
        'Keyboard selection reaches the asynchronously added final option',
      );
      await page.waitForFunction(() => document.activeElement === document.querySelector('.select-trigger'));
      assert.ok(
        await trigger.evaluate((node) => node === document.activeElement),
        'Selection restores trigger focus',
      );
      await trigger.click();
      await list.waitFor();
      await page.keyboard.press('Escape');
      await list.waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.activeElement === document.querySelector('.select-trigger'));
      await page.keyboard.press('Tab');
      const outside = page.locator('#outside');
      assert.equal(
        await outside.evaluate((node) => node === document.activeElement),
        true,
        'Escape then Tab leaves the select normally',
      );
      await page.evaluate(() => window.updateSelectOptions());
      assert.equal(
        await outside.evaluate((node) => node === document.activeElement),
        true,
        'Closed-menu catalog refresh never steals another control focus',
      );
      assert.deepEqual(errors, []);
      await page.close();
    }
  }
  console.log(
    'Select options: overlay width, thumb dragging and keyboard selection pass in both layouts and themes',
  );
} finally {
  await browser?.close();
  await server.close();
}
