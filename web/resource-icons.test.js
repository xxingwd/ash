import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';
import { mockTextConversation, waitForApp, setTheme } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const files = [
  ['main.rs', 'code'],
  ['app.toml', 'config'],
  ['README.md', 'text'],
  ['logo.svg', 'image'],
  ['backup.zip', 'archive'],
  ['unknown.bin', 'file'],
];
const url = 'https://preview.example.invalid/document';
try {
  await mockTextConversation(page, '[Website](' + url + ')\n\nFile: `main.rs`');
  await page.route(url, (route) =>
    route.fulfill({ contentType: 'text/html', body: '<h1>Local preview</h1>' }),
  );
  await page.route('**/api/workspace/**', (route) => {
    const request = new URL(route.request().url());
    const path = request.searchParams.get('path') || '';
    const resource = request.pathname.split('/').at(-1);
    let json;
    if (resource === 'tree')
      json = {
        path,
        truncated: false,
        entries:
          path === 'src'
            ? []
            : [
                { name: 'src', path: 'src', directory: true, symlink: false },
                ...files.map(([name]) => ({ name, path: name, directory: false, symlink: false })),
              ],
      };
    else if (resource === 'path') json = { path, directory: false };
    else if (resource === 'file') return route.fulfill({ contentType: 'text/plain', body: 'fn main() {}' });
    else return route.abort();
    return route.fulfill({ json });
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5194');
  await waitForApp(page);
  await page.getByRole('tab', { name: '文件', exact: true }).click();
  const tree = page.getByRole('tree');
  await tree.getByRole('treeitem', { name: 'main.rs', exact: true }).waitFor();
  for (const [name, kind] of files) {
    const icon = tree.getByRole('treeitem', { name, exact: true }).locator('svg.file-type-icon');
    assert.equal(await icon.getAttribute('data-file-type'), kind);
    assert.equal(await icon.getAttribute('aria-hidden'), 'true');
    const box = await icon.boundingBox();
    assert.equal(box.width, 14);
    assert.equal(box.height, 14);
  }
  const folder = tree.getByRole('treeitem', { name: 'src', exact: true });
  await folder.locator('svg.lucide-folder').waitFor();
  await folder.click();
  await folder.locator('svg.lucide-folder-open').waitFor();
  await folder.click();
  await folder.locator('svg.lucide-folder').waitFor();

  await tree.getByRole('treeitem', { name: 'main.rs', exact: true }).click();
  await page.locator('.resource-heading:visible svg[data-file-type="code"]').waitFor();
  await page.getByRole('link', { name: 'main.rs', exact: true }).click();
  const fileTab = page.getByRole('tab', { name: 'main.rs', exact: true });
  await fileTab.locator('svg[data-file-type="code"]').waitFor();
  assert.equal(await fileTab.locator('svg').count(), 1);
  await page.getByRole('link', { name: 'Website', exact: true }).click();
  const webTab = page.getByRole('tab', { name: 'preview.example.invalid', exact: true });
  await webTab.locator('svg.lucide-panels-top-left').waitFor();
  const heading = page.locator('.resource-heading:visible');
  await heading.locator('svg.lucide-panels-top-left').waitFor();
  assert.equal(await heading.locator('svg').getAttribute('aria-hidden'), 'true');
  assert.equal(await page.locator('svg.lucide-globe').count(), 0);
  assert.equal(await heading.locator('svg').evaluate((node) => getComputedStyle(node).width), '14px');

  await mkdir('../tmp/ui-review', { recursive: true });
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    // Keep the real tree + file title visible together for a compact visual check.
    await page.getByRole('tab', { name: '文件', exact: true }).click();
    await tree.getByRole('treeitem', { name: 'main.rs', exact: true }).click();
    await page.screenshot({ path: `../tmp/ui-review/resource-icons-${theme}.png` });
    await page.setViewportSize({ width: 375, height: 812 });
    await page.getByRole('button', { name: '工作区侧栏', exact: true }).click();
    await tree.getByRole('treeitem', { name: 'main.rs', exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    const mobileIcon = await tree
      .getByRole('treeitem', { name: 'main.rs', exact: true })
      .locator('svg')
      .boundingBox();
    assert.equal(mobileIcon.width, 14);
    await page.screenshot({ path: `../tmp/ui-review/resource-icons-${theme}-mobile.png` });
    await page.setViewportSize({ width: 1440, height: 960 });
  }
  assert.deepEqual(errors, []);
  console.log(
    'File-type SVGs, folder expansion, file titles/tabs and web preview icons pass in both themes and viewport sizes',
  );
} finally {
  await browser.close();
}
