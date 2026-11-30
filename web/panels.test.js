import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { mockTextConversation, waitForApp, rpcCall, setTheme } from './test-helpers.js';
const directory = process.env.ASH_WEB_TEST_PROJECT,
  base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
assert.ok(directory?.startsWith('/tmp/'));
await mkdir(`${directory}/panel-fixture`, { recursive: true });
await writeFile(`${directory}/panel-fixture/note.txt`, 'Independent file\n');
await writeFile(
  `${directory}/panel-fixture/long.txt`,
  Array.from({ length: 200 }, (_, index) => `Retained line ${index + 1}`).join('\n'),
);
const git = (...args) => execFileSync('git', args, { cwd: directory, stdio: 'pipe' });
git('init');
git('add', 'panel-fixture');
git(
  '-c',
  'user.name=Fixture',
  '-c',
  'user.email=fixture@example.invalid',
  'commit',
  '--allow-empty',
  '-m',
  'panel fixture',
);
await writeFile(`${directory}/panel-fixture/note.txt`, 'Staged file\n');
git('add', 'panel-fixture/note.txt');
await writeFile(`${directory}/panel-fixture/note.txt`, 'Independent file\n');
await rpcCall(base, 'project/create', { directory });
await mkdir('../tmp/ui-review', { recursive: true });
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } }),
  errors = [];
await page.addInitScript(() => Object.defineProperty(navigator, 'platform', { value: 'Linux x86_64' }));
page.on('pageerror', (e) => errors.push(e.message));
let reads = 0;
page.on('request', (request) => {
  if (new URL(request.url()).pathname.startsWith('/api/workspace/')) reads++;
});
const checkToggle = async (label, content) => {
  const layout = page.locator('.resource-layout:visible');
  const actionLabel = (action) => `${action}${label === 'Git 树' ? ' ' : ''}${label}`;
  const button = layout.getByRole('button', { name: actionLabel('显示'), exact: true });
  const navigation = await layout.locator('.resource-navigation').elementHandle();
  const viewer = content
    ? await layout.locator(`.resource-detail:not([hidden]) ${content}`).elementHandle()
    : undefined;
  const scrollTop = viewer ? await viewer.evaluate((node) => node.scrollTop) : undefined;
  const ratio = await layout.getAttribute('style');
  const readsBefore = reads;
  await layout.evaluate((node) => {
    window.removedResourceNodes = false;
    const retained = [
      node.querySelector('.resource-navigation'),
      node.querySelector('.resource-detail:not([hidden])'),
    ].filter(Boolean);
    window.resourceObserver = new MutationObserver((records) => {
      if (
        records.some((record) =>
          [...record.removedNodes].some((removed) =>
            retained.some((node) => removed === node || removed.contains?.(node)),
          ),
        )
      )
        window.removedResourceNodes = true;
    });
    window.resourceObserver.observe(node, { childList: true, subtree: true });
  });
  assert.equal(await button.getAttribute('aria-pressed'), 'true');
  await button.click();
  assert.equal(await button.getAttribute('aria-pressed'), 'false');
  await page.mouse.move(0, 0);
  await button.hover();
  await page
    .getByRole('tooltip')
    .filter({ hasText: `${actionLabel('显示')}（Ctrl+B）` })
    .waitFor();
  assert.equal(await layout.locator('.resource-navigation').isVisible(), false);
  assert.equal(await layout.getByRole('separator').count(), 0);
  assert.ok(
    await layout.evaluate((node) => {
      const preview = node.querySelector('.resource-preview').getBoundingClientRect(),
        bounds = node.getBoundingClientRect();
      return Math.abs(preview.width - bounds.width) <= 1;
    }),
    'Hiding the tree gives the detail the full panel width',
  );
  assert.ok(await button.evaluate((node) => node === document.activeElement));
  await button.press('Space');
  assert.equal(await button.getAttribute('aria-pressed'), 'true');
  await page.mouse.move(0, 0);
  await button.hover();
  await page
    .getByRole('tooltip')
    .filter({ hasText: `${actionLabel('隐藏')}（Ctrl+B）` })
    .waitFor();
  assert.equal(await layout.getAttribute('style'), ratio);
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.ok(
    await navigation.evaluate((node) => node.isConnected && getComputedStyle(node).display !== 'none'),
  );
  if (viewer) {
    assert.ok(await viewer.evaluate((node) => node.isConnected));
    assert.equal(
      await viewer.evaluate((node) => node.scrollTop),
      scrollTop,
      'Toggling preserves the detail reading position',
    );
  }
  assert.equal(reads, readsBefore, 'Toggling a retained tree does not refetch resources');
  assert.equal(
    await page.evaluate(() => {
      window.resourceObserver.disconnect();
      return window.removedResourceNodes;
    }),
    false,
    'Navigation and detail nodes stay mounted throughout the toggle',
  );
  const focused = content
    ? layout.locator(`.resource-detail:not([hidden]) ${content}`)
    : layout.getByRole('treeitem').first();
  await focused.focus();
  await page.keyboard.press('Control+b');
  assert.equal(
    await button.getAttribute('aria-pressed'),
    'false',
    'Ctrl+B hides only the focused browser tree',
  );
  assert.equal(await page.locator('.left-rail').isVisible(), page.viewportSize().width > 700);
  if (content) assert.ok(await focused.evaluate((node) => node === document.activeElement));
  else
    assert.ok(
      await layout.evaluate((node) => node === document.activeElement),
      'Hiding a focused tree keeps focus in its browser',
    );
  await page.keyboard.press('Control+b');
  assert.equal(await button.getAttribute('aria-pressed'), 'true', 'The next Ctrl+B reopens the same tree');
  if (viewer) {
    assert.ok(await viewer.evaluate((node) => node.isConnected));
    assert.equal(
      await viewer.evaluate((node) => node.scrollTop),
      scrollTop,
      'Keyboard toggles preserve reading position',
    );
  }
  assert.equal(reads, readsBefore, 'Keyboard toggles do not refetch resources');
  for (const region of [
    layout.locator('.resource-navigation .resource-heading'),
    layout.locator(
      '.resource-preview > .resource-toolbar .resource-heading, .resource-detail:not([hidden]) .resource-heading',
    ),
    layout.locator('.resource-navigation'),
  ]) {
    await page.locator('#message-input').focus();
    if ((await region.getAttribute('class')) === 'resource-navigation') {
      const box = await region.boundingBox();
      await region.click({ position: { x: box.width / 2, y: box.height - 12 } });
    } else {
      const box = await region.boundingBox();
      await region.click({ position: { x: box.width - 2, y: box.height - 2 } });
    }
    assert.ok(
      await layout.evaluate((node) => node.contains(document.activeElement)),
      'Clicking a header or blank space activates the whole browser',
    );
    await page.keyboard.press('Control+b');
    assert.equal(
      await button.getAttribute('aria-pressed'),
      'false',
      'Ctrl+B also works after clicking noninteractive browser areas',
    );
    await page.keyboard.press('Control+b');
    assert.equal(await button.getAttribute('aria-pressed'), 'true');
  }
  assert.equal(reads, readsBefore, 'Activating the whole browser does not refetch resources');
};
try {
  await mockTextConversation(
    page,
    'File: `panel-fixture/note.txt`\n\nDirectory: `panel-fixture/`\n\nWebsite: https://example.invalid/document',
    { directory },
  );
  await page.route('https://example.invalid/document', (r) =>
    r.fulfill({ contentType: 'text/html', body: '<h1>Bound browser</h1>' }),
  );
  await page.goto(base);
  await waitForApp(page);
  const tab = (name) => page.getByRole('tab', { name, exact: true });
  const checkTabShortcut = async (name, label) => {
    const selectedTab = tab(name);
    await selectedTab.click();
    const toggle = page.getByRole('button', { name: label, exact: true });
    await toggle.waitFor();
    const before = await toggle.getAttribute('aria-pressed');
    assert.ok(await selectedTab.evaluate((node) => node === document.activeElement));
    await page.keyboard.press('Control+b');
    assert.equal(
      await toggle.getAttribute('aria-pressed'),
      before === 'true' ? 'false' : 'true',
      'Switching tabs immediately activates its tree shortcut',
    );
    assert.ok(
      await selectedTab.evaluate((node) => node === document.activeElement),
      'The shortcut preserves tab focus and arrow navigation',
    );
    assert.equal(await page.locator('.left-rail').isVisible(), true);
    await page.keyboard.press('Control+b');
    assert.equal(await toggle.getAttribute('aria-pressed'), before);
  };
  const composer = page.locator('#message-input');
  await composer.fill('Keep this unsent draft');
  const message = await page
    .getByRole('link', { name: 'panel-fixture/note.txt', exact: true })
    .elementHandle();
  await checkTabShortcut('文件', '显示文件树');
  await page.getByRole('treeitem', { name: 'panel-fixture', exact: true }).waitFor();
  await checkToggle('文件树');
  const separator = page.getByRole('separator', { name: '调整文件树与预览比例' });
  await separator.focus();
  await page.keyboard.press('Control+b');
  assert.ok(
    await page.locator('.resource-layout:visible').evaluate((node) => node === document.activeElement),
    'Hiding a focused divider keeps the tree shortcut in its browser',
  );
  await page.keyboard.press('Control+b');
  await separator.waitFor();
  await page.getByRole('treeitem', { name: 'panel-fixture', exact: true }).click();
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  await checkToggle('文件树', '.source-view');
  assert.equal(
    await page.getByRole('treeitem', { name: 'panel-fixture', exact: true }).getAttribute('aria-expanded'),
    'true',
  );
  await composer.focus();
  await composer.evaluate((node) => node.setSelectionRange(5, 9));
  const treeButton = page.locator('button[aria-label="显示文件树"]:visible');
  await page.keyboard.press('Control+b');
  assert.equal(
    await page.locator('.left-rail').isVisible(),
    false,
    'Ctrl+B in the conversation keeps its existing sidebar behavior',
  );
  assert.equal(
    await treeButton.getAttribute('aria-pressed'),
    'true',
    'A conversation shortcut does not toggle the resource tree',
  );
  assert.equal(await composer.inputValue(), 'Keep this unsent draft');
  assert.deepEqual(
    await composer.evaluate((node) => [
      node.selectionStart,
      node.selectionEnd,
      node === document.activeElement,
    ]),
    [5, 9, true],
  );
  await page.keyboard.press('Control+b');
  assert.equal(await page.locator('.left-rail').isVisible(), true);
  await page.locator('.source-view:visible').focus();
  await page.keyboard.press('Control+Shift+b');
  await page.keyboard.press('Control+Alt+b');
  assert.equal(
    await page.locator('.right-rail').isVisible(),
    false,
    'Ctrl+Alt+B still toggles the workspace sidebar',
  );
  await page.keyboard.press('Control+Alt+b');
  assert.equal(await page.locator('.right-rail').isVisible(), true);
  assert.equal(await treeButton.getAttribute('aria-pressed'), 'true');
  await page.locator('.source-view:visible').focus();
  await page.keyboard.press('Control+k');
  const commandInput = page.getByRole('combobox');
  await commandInput.waitFor();
  await page.keyboard.press('Control+b');
  assert.equal(
    await treeButton.getAttribute('aria-pressed'),
    'true',
    'An open command palette does not toggle background trees',
  );
  await page.keyboard.press('Escape');
  await page.getByRole('treeitem', { name: 'long.txt', exact: true }).click();
  await page
    .locator('.source-view:visible [data-content]')
    .filter({ hasText: 'Retained line 1' })
    .first()
    .waitFor();
  await page.locator('.source-view:visible').evaluate((node) => (node.scrollTop = 220));
  assert.ok(await page.locator('.source-view:visible').evaluate((node) => node.scrollTop > 0));
  await checkToggle('文件树', '.source-view');
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).click();
  await page
    .locator('.source-view:visible [data-content]')
    .filter({ hasText: 'Independent file' })
    .first()
    .waitFor();
  assert.ok(await treeButton.isVisible(), 'Returning to a retained file keeps its tree toggle');
  await tab('文件').click({ button: 'right' });
  const workspaceMenu = page.getByRole('menu', { name: '工作区标签操作' });
  await workspaceMenu.waitFor();
  await page.keyboard.press('Control+b');
  assert.equal(
    await treeButton.getAttribute('aria-pressed'),
    'true',
    'A workspace context menu blocks background tree shortcuts',
  );
  await page.keyboard.press('Control+k');
  await commandInput.waitFor();
  await workspaceMenu.waitFor({ state: 'hidden' });
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.matches('[role="tab"][data-tab-value="files"]'));
  await page.locator('.resource-navigation:visible').evaluate((n) => (window.originalTree = n));
  await page.getByRole('link', { name: 'panel-fixture/note.txt', exact: true }).click();
  await page.locator('.standalone-preview:visible .source-view [data-content]').first().waitFor();
  assert.equal(
    (await page.locator('.source-view:visible [data-content]').first().innerText()).trim(),
    'Independent file',
  );
  assert.equal(
    await page.getByRole('button', { name: '显示文件树', exact: true }).getAttribute('aria-pressed'),
    'false',
    'A bound file starts with its tree hidden',
  );
  await page.getByRole('button', { name: '显示文件树', exact: true }).click();
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).waitFor();
  await checkToggle('文件树', '.source-view');
  const count = await page.locator('.workspace-tab-list [role=tab]').count();
  await page.getByRole('link', { name: 'panel-fixture/note.txt', exact: true }).click();
  assert.equal(
    await page.locator('.workspace-tab-list [role=tab]').count(),
    count,
    'Repeated target reuses one panel',
  );
  await tab('文件').click();
  assert.ok(await page.locator('.resource-navigation:visible').evaluate((n) => n === window.originalTree));
  await page.getByRole('link', { name: 'panel-fixture/', exact: true }).click();
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).waitFor();
  await checkToggle('文件树');
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).click();
  await page.locator('.source-view:visible [data-content]').first().waitFor();
  await checkToggle('文件树', '.source-view');
  await checkTabShortcut('Git', '显示 Git 树');
  await page.keyboard.press('ArrowLeft');
  assert.equal(await tab('文件').getAttribute('aria-selected'), 'true');
  await page.keyboard.press('Control+b');
  assert.equal(
    await page.getByRole('button', { name: '显示文件树', exact: true }).getAttribute('aria-pressed'),
    'false',
    'Keyboard tab switching also activates the selected tree',
  );
  await page.keyboard.press('Control+b');
  await checkTabShortcut('Git', '显示 Git 树');
  const changes = page.getByRole('tree', { name: 'Git 更改' });
  await changes.getByRole('treeitem').first().waitFor();
  await checkToggle('Git 树');
  await changes.locator('[data-path="panel-fixture/note.txt"]').click();
  await page
    .locator('.diff-view:visible [data-content]')
    .filter({ hasText: 'Independent file' })
    .first()
    .waitFor();
  await page.getByRole('button', { name: '并排显示差异', exact: true }).click();
  await page.locator('.diff-view:visible [data-diff-type="split"]').waitFor();
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    for (const width of [1440, 375, 320]) {
      await page.setViewportSize({ width, height: 812 });
      if (width < 1000) await page.locator('#toggle-agents').click();
      await checkToggle('Git 树', '.diff-view');
      assert.equal(
        await page.getByRole('button', { name: '并排显示差异', exact: true }).getAttribute('aria-pressed'),
        'true',
      );
      assert.ok(
        await page.locator('.resource-toolbar:visible .icon-button').evaluateAll((nodes) =>
          nodes.every((node) => {
            const box = node.getBoundingClientRect(),
              toolbar = node.closest('.resource-toolbar').getBoundingClientRect();
            return (
              box.left >= toolbar.left &&
              box.right <= toolbar.right + 1 &&
              box.right <= innerWidth &&
              (innerWidth > 1000 || (box.width >= 44 && box.height >= 44))
            );
          }),
        ),
        'Tree and diff actions stay visible at desktop and touch widths',
      );
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      await page.screenshot({ path: `../tmp/ui-review/panel-trees-${theme}-${width}.png` });
      if (width < 1000) await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
    }
    await page.setViewportSize({ width: 1440, height: 960 });
  }
  await tab('暂存区').click();
  await changes.locator('[data-path="panel-fixture/note.txt"]').click();
  await page
    .locator('.diff-view:visible [data-content]')
    .filter({ hasText: 'Staged file' })
    .first()
    .waitFor();
  await checkToggle('Git 树', '.diff-view');
  assert.equal(await tab('暂存区').getAttribute('aria-selected'), 'true');
  await tab('信息').click();
  await page.keyboard.press('Control+b');
  assert.equal(
    await page.locator('.left-rail').isVisible(),
    false,
    'A workspace view without a tree falls back to the sidebar shortcut',
  );
  await page.keyboard.press('Control+b');
  await tab('panel-fixture').click();
  await page.getByRole('button', { name: '关闭 panel-fixture', exact: true }).click();
  await checkTabShortcut('Git', '显示 Git 树');
  assert.equal(
    await page.locator('.workspace-tab-list [role=tab]').filter({ hasText: 'panel-fixture' }).count(),
    0,
    'Closing a bound browser disposes its shortcut owner',
  );
  assert.equal(await composer.inputValue(), 'Keep this unsent draft');
  assert.ok(
    await message.evaluate((node) => node.isConnected),
    'Resource shortcuts preserve the conversation DOM',
  );
  await page.getByRole('link', { name: 'https://example.invalid/document', exact: true }).click();
  await page.frameLocator('.web-preview:visible').getByRole('heading', { name: 'Bound browser' }).waitFor();
  await page.setViewportSize({ width: 375, height: 812 });
  // ScrollArea measures the resized viewport in its ResizeObserver and next animation frame.
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  const macPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  macPage.on('pageerror', (e) => errors.push(e.message));
  await macPage.addInitScript(() => Object.defineProperty(navigator, 'platform', { value: 'MacIntel' }));
  await mockTextConversation(macPage, 'Mac shortcut fixture', { directory });
  await macPage.goto(base);
  await waitForApp(macPage);
  const macTab = macPage.getByRole('tab', { name: '文件', exact: true });
  await macTab.click();
  const macToggle = macPage.getByRole('button', { name: '显示文件树', exact: true });
  await macToggle.waitFor();
  await macToggle.hover();
  await macPage.getByRole('tooltip').filter({ hasText: '隐藏文件树（⌘+B）' }).waitFor();
  await macPage.keyboard.press('Control+b');
  assert.equal(
    await macToggle.getAttribute('aria-pressed'),
    'true',
    'Mac leaves explicit Ctrl+B available to the focused control',
  );
  await macPage.keyboard.press('Meta+b');
  assert.equal(
    await macToggle.getAttribute('aria-pressed'),
    'false',
    'Mac uses Cmd+B for the selected browser immediately after tab activation',
  );
  assert.ok(await macTab.evaluate((node) => node === document.activeElement));
  assert.equal(await macPage.locator('.left-rail').isVisible(), true);
  await macPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Built-in and bound tree toggles retain navigation/details without refetch; Git scope and diff mode, keyboard, desktop/mobile themes, bound tabs and ownership pass',
  );
} finally {
  await browser.close();
}
