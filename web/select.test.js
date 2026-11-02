import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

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
      render(() => createComponent(SelectField, {
        label: '项目筛选', options: Array.from({ length: 35 }, (_, i) => ({ value: String(i), label: '项目 ' + i })),
        get value() { return value(); }, onChange: setValue,
      }), document.getElementById('fixture'));
    `
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__select-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><body><div id="fixture" style="width:220px;margin:20px"></div><script type="module" src="/@id/__x00__virtual:select-test"></script></body></html>',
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
      await page.keyboard.press('End');
      await page.keyboard.press('Enter');
      await list.waitFor({ state: 'hidden' });
      assert.equal(await trigger.innerText(), '项目 34', 'Keyboard selection still reaches the final option');
      assert.ok(
        await trigger.evaluate((node) => node === document.activeElement),
        'Selection restores trigger focus',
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
