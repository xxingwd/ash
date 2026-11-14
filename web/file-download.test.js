import assert from 'node:assert/strict';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright';
import { rpcCall, setTheme, waitForApp } from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL;
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(base, 'Set ASH_WEB_TEST_URL to an isolated browser_fixture URL');
assert.match(directory ?? '', /[/\\]ash-browser-[^/\\]+[/\\]workspace$/);
const projects = await rpcCall(base, 'project/list');
const project = projects.find((item) => item.directory === directory);
assert.ok(project, 'The isolated backend must register ASH_WEB_TEST_PROJECT');
const folderName = 'download-fixture';
const root = join(directory, folderName);
const saved = await mkdtemp(join(tmpdir(), 'ash-file-download-'));
const screenshots = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(screenshots, { recursive: true });
const textName = '中文 空格 #下载.txt';
const contents = new Map([
  [textName, Buffer.from(Array.from({ length: 300 }, (_, i) => `第 ${i + 1} 行：保留阅读与选区`).join('\n'))],
  ['empty.txt', Buffer.alloc(0)],
  ['large.bin', Buffer.alloc(3 * 1024 * 1024 + 17, 0x9a)],
  ['binary.dat', Buffer.from([0, 0xff, 1, 0xfe, 2])],
  [
    'large.svg',
    Buffer.from(
      '<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><!--' +
        'x'.repeat(3 * 1024 * 1024) +
        '--></svg>',
    ),
  ],
  ['broken.svg', Buffer.from('This is not a decodable SVG image')],
  ['preview-error.txt', Buffer.from('Download survives a preview error')],
  ['slow.txt', Buffer.from('Cancelled preview')],
  [
    'pending.svg',
    Buffer.from(
      '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><rect width="32" height="24"/></svg>',
    ),
  ],
  [
    'page.html',
    Buffer.from(
      '<h1>Untrusted HTML</h1><script>try{parent.document.documentElement.dataset.fileEscape="yes"}catch{document.body.dataset.parentAccess="blocked"}</script>',
    ),
  ],
  [
    'drawing.svg',
    Buffer.from(
      '<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="red"/><script>parent.document.documentElement.dataset.fileEscape="yes"</script></svg>',
    ),
  ],
]);
await mkdir(root, { recursive: true });
await Promise.all([...contents].map(([name, bytes]) => writeFile(join(root, name), bytes)));
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, acceptDownloads: true });
await context.addInitScript((id) => {
  if (window.top === window) localStorage.setItem('ash.last-project', id);
}, project.id);
const page = await context.newPage();
page.setDefaultTimeout(15000);
const errors = [];
const reads = [];
page.on('pageerror', (error) => errors.push(error.message));
page.on('request', (request) => {
  if (new URL(request.url()).pathname === '/api/workspace/tree') reads.push(request.url());
});
const row = (name) => page.getByRole('treeitem', { name, exact: true });
const preview = () => page.locator('.resource-preview:visible .resource-detail:visible');
const headerDownload = (name) =>
  preview().locator(`a[download][aria-label=${JSON.stringify(`下载 ${name}`)}]`);
const treeDownload = (name) => row(name).locator('..').locator('a[download]');
let downloadSerial = 0;
async function download(link, name, keyboard = false) {
  const event = page.waitForEvent('download');
  if (keyboard) await link.press('Enter');
  else await link.click();
  const result = await event;
  assert.equal(result.suggestedFilename(), name);
  const path = join(saved, `${downloadSerial++}.bin`);
  await result.saveAs(path);
  assert.equal(await result.failure(), null);
  assert.ok(
    (await readFile(path)).equals(contents.get(name)),
    `${name}: native download preserves all bytes`,
  );
}
async function assertPreviewCancelled(leave) {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const pattern = '**/api/workspace/file?**';
  const slow = (request) => new URL(request.url()).searchParams.get('path')?.endsWith('/slow.txt');
  const handler = async (route) => {
    if (!slow(route.request())) return route.continue();
    started.resolve();
    await release.promise;
    await route.fulfill({ contentType: 'text/plain', body: 'Obsolete preview' }).catch(() => {});
  };
  await page.route(pattern, handler);
  try {
    await row('slow.txt').click();
    await started.promise;
    const cancelled = page.waitForEvent('requestfailed', { predicate: slow });
    await leave();
    const request = await cancelled;
    assert.match(request.failure().errorText, /ABORTED|CANCELLED/i);
  } finally {
    release.resolve();
    await page.unroute(pattern, handler);
  }
}
async function showTree() {
  const show = page.getByRole('button', { name: '显示文件树', exact: true });
  if ((await show.isVisible()) && (await show.getAttribute('aria-pressed')) !== 'true') await show.click();
  await page.getByRole('tree', { name: '项目文件', exact: true }).waitFor();
}
try {
  await page.goto(`${base}/projects/${project.id}`);
  await waitForApp(page);
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  await row(folderName).click();
  await row(textName).click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  const source = await page.locator('.source-view:visible').elementHandle();
  const folder = await row(folderName).elementHandle();
  await source.evaluate((node) => {
    node.scrollTop = 120;
    const text = node.querySelector('[data-content]')?.firstChild;
    if (text) {
      const range = document.createRange();
      range.selectNodeContents(text);
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
    window.downloadContinuity = {
      source: node,
      scroll: node.scrollTop,
      selection: getSelection().toString(),
    };
  });
  const beforeReads = reads.length;
  await row(textName).focus();
  await download(headerDownload(textName), textName);
  assert.ok(
    await row(textName).evaluate((node) => node === document.activeElement),
    'Pointer download retains existing focus',
  );
  assert.ok(
    await source.evaluate((node) => {
      const before = window.downloadContinuity;
      return (
        node.isConnected &&
        node === before.source &&
        node.scrollTop === before.scroll &&
        getSelection().toString() === before.selection
      );
    }),
    'Header download preserves source identity, reading position and selection',
  );
  await download(treeDownload('large.bin'), 'large.bin');
  assert.equal(reads.length, beforeReads, 'Neither download entry refetches or rebuilds the tree');
  assert.ok(
    await folder.evaluate((node) => node.isConnected && node.getAttribute('aria-expanded') === 'true'),
  );
  assert.equal(
    await preview().locator('.resource-filename').innerText(),
    textName,
    'Tree download does not open its target',
  );
  await treeDownload(textName).focus();
  await download(treeDownload(textName), textName, true);
  assert.ok(
    await treeDownload(textName).evaluate((node) => node === document.activeElement),
    'Keyboard download retains its anchor',
  );
  await row('binary.dat').focus();
  await page.keyboard.press('Shift+F10');
  const menu = page.getByRole('menu', { name: '文件操作', exact: true });
  await menu.waitFor();
  const menuDownload = page.waitForEvent('download');
  await menu.getByRole('menuitem', { name: '下载文件', exact: true }).click();
  const fromMenu = await menuDownload;
  await fromMenu.saveAs(join(saved, 'menu.bin'));
  assert.ok((await readFile(join(saved, 'menu.bin'))).equals(contents.get('binary.dat')));
  assert.equal(await preview().locator('.resource-filename').innerText(), textName);

  for (const [name, message] of [
    ['large.bin', /2 MiB|2 MB|过大|too large/i],
    ['large.svg', /2 MiB|2 MB|过大|too large/i],
    ['binary.dat', /二进制/],
    ['broken.svg', /图片无法预览/],
  ]) {
    await row(name).click();
    await preview().getByText(message).waitFor();
    await headerDownload(name).waitFor();
    // These two byte streams were already downloaded through the tree/menu above.
    if (name !== 'large.bin' && name !== 'binary.dat') await download(headerDownload(name), name);
  }
  await row('empty.txt').click();
  await headerDownload('empty.txt').waitFor();
  await download(headerDownload('empty.txt'), 'empty.txt');
  await page.route('**/api/workspace/file?**', async (route) => {
    const url = new URL(route.request().url());
    if (url.searchParams.get('path')?.endsWith('/preview-error.txt') && !url.searchParams.has('download'))
      await route.fulfill({ status: 403, json: { error: 'Preview fixture denied' } });
    else await route.continue();
  });
  await row('preview-error.txt').click();
  await preview().getByText('Preview fixture denied', { exact: true }).waitFor();
  await download(headerDownload('preview-error.txt'), 'preview-error.txt');
  await page.unroute('**/api/workspace/file?**');
  await row('page.html').click();
  const frame = page.frameLocator('.html-preview:visible');
  await frame.getByRole('heading', { name: 'Untrusted HTML' }).waitFor();
  assert.equal(
    await page.locator('.html-preview:visible').getAttribute('sandbox'),
    'allow-scripts allow-forms',
  );
  await frame.locator('body[data-parent-access="blocked"]').waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.dataset.fileEscape), undefined);
  const imageStarted = Promise.withResolvers();
  const imageRelease = Promise.withResolvers();
  const pendingImageRoute = async (route) => {
    const url = new URL(route.request().url());
    if (!url.searchParams.get('path')?.endsWith('/pending.svg') || route.request().resourceType() !== 'image')
      return route.continue();
    imageStarted.resolve();
    await imageRelease.promise;
    await route.fulfill({ contentType: 'image/svg+xml', body: contents.get('pending.svg') }).catch(() => {});
  };
  await page.route('**/api/workspace/file?**', pendingImageRoute);
  try {
    await row('pending.svg').click();
    await imageStarted.promise;
    const pendingImage = await page.locator('img[src*="pending.svg"]').elementHandle();
    assert.equal(
      await preview().locator('.resource-filename').innerText(),
      'page.html',
      'An image header probe does not replace the ready preview before native image load',
    );
    await row('empty.txt').click();
    assert.ok(
      await pendingImage.evaluate((node) => !node.isConnected),
      'Switching removes the unready image owner rather than caching an unfinished image as ready',
    );
  } finally {
    imageRelease.resolve();
    await page.unroute('**/api/workspace/file?**', pendingImageRoute);
  }
  await row('drawing.svg').click();
  await page.waitForFunction(() => {
    const image = document.querySelector('.image-preview img');
    return image?.complete && image.naturalWidth === 80 && image.naturalHeight === 40;
  });
  assert.match(await page.locator('.image-preview img').getAttribute('src'), /^\/api\/workspace\/file\?/);
  assert.equal(await page.evaluate(() => document.documentElement.dataset.fileEscape), undefined);
  contents.set(
    'drawing.svg',
    Buffer.from(contents.get('drawing.svg').toString().replace('width="80"', 'width="96"')),
  );
  await writeFile(join(root, 'drawing.svg'), contents.get('drawing.svg'));
  await preview().getByRole('button', { name: '刷新预览', exact: true }).click();
  await page.waitForFunction(
    () => document.querySelector('.resource-detail:not([hidden]) .image-preview img')?.naturalWidth === 96,
  );
  await download(headerDownload('drawing.svg'), 'drawing.svg');

  const loadedImage = await page.locator('.resource-detail:not([hidden]) .image-preview img').elementHandle();
  await assertPreviewCancelled(() => row('empty.txt').click());
  await headerDownload('empty.txt').waitFor();
  await row('drawing.svg').click();
  await headerDownload('drawing.svg').waitFor();
  assert.ok(
    await loadedImage.evaluate(
      (node) =>
        node.isConnected &&
        node === document.querySelector('.resource-detail:not([hidden]) .image-preview img'),
    ),
    'Completed image previews keep their decoded DOM node across switches',
  );

  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375]) {
      await page.setViewportSize({ width, height: width === 1440 ? 960 : 812 });
      if (width === 375) {
        // Await the media-query owner's reconciliation, not the stale desktop aria-expanded value.
        await page.waitForFunction(
          () =>
            document.querySelector('#toggle-agents')?.getAttribute('aria-expanded') ===
            String(!!document.querySelector('.drawer-agents')),
        );
        if (!(await page.getByRole('dialog', { name: '工作区侧栏', exact: true }).isVisible()))
          await page.locator('#toggle-agents').click();
        await page.getByRole('dialog', { name: '工作区侧栏', exact: true }).waitFor();
      } else await page.waitForFunction(() => !document.querySelector('.drawer-agents'));
      await showTree();
      const before = await preview().locator('.resource-filename').innerText();
      if (width === 375) {
        const box = await treeDownload(textName).boundingBox();
        assert.ok(box.width >= 44 && box.height >= 44, 'Narrow tree download keeps a complete touch target');
      }
      if (theme === 'dark' && width === 375) await download(treeDownload(textName), textName);
      assert.equal(await preview().locator('.resource-filename').innerText(), before);
      await page.screenshot({ path: new URL(`file-download-${theme}-${width}.png`, screenshots).pathname });
      assert.ok(await folder.evaluate((node) => node.isConnected));
    }
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.waitForFunction(() => !document.querySelector('.drawer-agents'));
  await showTree();
  await assertPreviewCancelled(() => page.locator('[data-sidebar-projects] .session-row').first().click());

  const touchContext = await browser.newContext({
    viewport: { width: 375, height: 812 },
    isMobile: true,
    hasTouch: true,
    acceptDownloads: true,
  });
  try {
    await touchContext.addInitScript((id) => {
      if (window.top === window) localStorage.setItem('ash.last-project', id);
    }, project.id);
    const touchPage = await touchContext.newPage();
    touchPage.on('pageerror', (error) => errors.push(error.message));
    await touchPage.goto(`${base}/projects/${project.id}`);
    await waitForApp(touchPage);
    await touchPage.locator('#toggle-agents').tap();
    await touchPage.getByRole('tab', { name: '文件', exact: true }).tap();
    await touchPage.getByRole('treeitem', { name: folderName, exact: true }).tap();
    const touchRow = touchPage.getByRole('treeitem', { name: textName, exact: true });
    const target = touchRow.locator('..').locator('a[download]');
    const box = await target.boundingBox();
    assert.ok(box.width >= 44 && box.height >= 44);
    const event = touchPage.waitForEvent('download');
    await target.tap();
    const result = await event;
    await result.saveAs(join(saved, 'touch.bin'));
    assert.ok((await readFile(join(saved, 'touch.bin'))).equals(contents.get(textName)));
    await touchPage.getByText('选择文件查看内容', { exact: true }).waitFor();
    const heldBox = await touchRow.boundingBox();
    const touch = await touchContext.newCDPSession(touchPage);
    await touch.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: heldBox.x + 12, y: heldBox.y + 12 }],
    });
    const heldMenu = touchPage.getByRole('menu', { name: '文件操作', exact: true });
    await heldMenu.waitFor();
    await touch.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    const heldDownload = touchPage.waitForEvent('download');
    await heldMenu.getByRole('menuitem', { name: '下载文件', exact: true }).tap();
    await (await heldDownload).saveAs(join(saved, 'touch-menu.bin'));
    assert.ok((await readFile(join(saved, 'touch-menu.bin'))).equals(contents.get(textName)));
    await touchPage.getByText('选择文件查看内容', { exact: true }).waitFor();
  } finally {
    await touchContext.close();
  }
  assert.deepEqual(errors, []);
  console.log(
    'FILE native header/tree/menu downloads preserve bytes, filenames, DOM/focus/selection and reading; large/binary/error previews remain downloadable; HTML/SVG sandbox and desktop/narrow themes pass',
  );
} catch (error) {
  console.error(await page.locator('body').innerText());
  console.error(
    'FILE images',
    await page
      .locator('.image-preview img')
      .evaluateAll((images) =>
        images.map((image) => ({ src: image.src, width: image.naturalWidth, complete: image.complete })),
      ),
  );
  throw error;
} finally {
  await context.close();
  await browser.close();
  await rm(saved, { recursive: true, force: true });
  await rm(root, { recursive: true, force: true });
}
