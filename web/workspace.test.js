import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import {
  waitForApp,
  setTheme,
  mockTextConversation,
  mockTurnConversation,
  conversationTurn,
  messageItem,
  rpcCall,
  trackTerminalOutput,
  expandProcesses,
  toolItem,
} from './test-helpers.js';

const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory?.startsWith('/tmp/'), 'Use an isolated browser fixture project');
const sample = `${directory}/preview-fixture`;
await mkdir(sample, { recursive: true });
await writeFile(`${sample}/note.txt`, 'original\n');
await writeFile(`${sample}/README.md`, '# Preview fixture\n\n**Local markdown**\n');
const git = (...args) => execFileSync('git', args, { cwd: directory, stdio: 'pipe' });
git('init');
git('add', 'preview-fixture');
git(
  '-c',
  'user.name=Fixture',
  '-c',
  'user.email=fixture@example.invalid',
  'commit',
  '--allow-empty',
  '-m',
  'browser fixture',
);
const fixtureCommit = git('rev-parse', 'HEAD').toString().trim();
git(
  '-c',
  'user.name=Fixture',
  '-c',
  'user.email=fixture@example.invalid',
  'commit',
  '--allow-empty',
  '-m',
  'browser follow-up',
);
await writeFile(`${sample}/note.txt`, 'staged fixture\n');
git('add', 'preview-fixture/note.txt');
await writeFile(`${sample}/note.txt`, 'working fixture\n');
await writeFile(`${sample}/new.txt`, 'new fixture\n');
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
const fixtureProject = await rpcCall(
  process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092',
  'project/create',
  { directory },
);
await context.addInitScript((id) => {
  if (window.top === window) localStorage.setItem('ash.last-project', id);
}, fixtureProject.id);
const page = await context.newPage();
await trackTerminalOutput(page);
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const tab = (name) => page.getByRole('tab', { name, exact: true });
const source = () => page.locator('.source-view:visible');
const sourceHasScrolled = () =>
  [...document.querySelectorAll('.source-view')].some((node) => node.offsetParent && node.scrollTop > 0);
const diff = () => page.locator('.diff-view:visible');
const assertRefreshKeepsPanel = async (page, button, request, content) => {
  const viewer = await content.elementHandle();
  const layout = await page.locator('.resource-layout:visible').elementHandle();
  let release;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  let markArrived;
  const arrived = new Promise((resolve) => {
    markArrived = resolve;
  });
  await page.route(request, async (route) => {
    markArrived();
    await held;
    await route.continue();
  });
  const click = page.getByRole('button', { name: button, exact: true }).click();
  await arrived;
  assert.equal(
    await page.locator('.workspace-tab-content:not([hidden])').getByText('正在加载面板…').count(),
    0,
    'Refreshing data does not replace the panel with its loading state',
  );
  assert.ok(await viewer.evaluate((node) => node.isConnected), 'Refreshing data keeps the viewer mounted');
  assert.ok(
    await layout.evaluate((node) => node.isConnected),
    'Refreshing data keeps the resource layout mounted',
  );
  release();
  await click;
  await page.waitForFunction((name) => {
    const button = [...document.querySelectorAll('.workspace-tab-content:not([hidden]) button')].find(
      (node) => node.getAttribute('aria-label') === name,
    );
    return button && !button.disabled;
  }, button);
  await page.unroute(request);
  assert.ok(await viewer.evaluate((node) => node.isConnected), 'A completed refresh keeps the same viewer');
};
const assertFailedRefreshKeepsPreview = async (page, request, content, failure) => {
  const viewer = await content.elementHandle();
  assert.ok(viewer);
  await page.route(request, (route) =>
    route.fulfill({
      status: 500,
      contentType: 'application/json',
      body: JSON.stringify({ error: failure }),
    }),
  );
  try {
    await page.getByRole('button', { name: '刷新预览', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: failure }).waitFor();
    assert.ok(await viewer.evaluate((node) => node.isConnected && node.checkVisibility()));
  } finally {
    await page.unroute(request);
  }
};
const assertOpenKeepsCurrent = async (open, request, current) => {
  let release;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  let markArrived;
  const arrived = new Promise((resolve) => {
    markArrived = resolve;
  });
  await page.route(request, async (route) => {
    markArrived();
    await held;
    await route.continue();
  });
  const click = open();
  await arrived;
  const pane = page.locator('.workspace-tab-content:not([hidden])');
  assert.equal(
    await pane.getByText(/正在读取/).count(),
    0,
    'Opening an unseen resource does not flash a loading state',
  );
  assert.equal(
    await pane.getByText(current, { exact: true }).count(),
    1,
    'The current detail stays until the new resource can render',
  );
  release();
  await click;
  await page.unroute(request);
};
const checkResourceHeaders = async (target = page) => {
  const layouts = await target.locator('.resource-toolbar:visible').evaluateAll((nodes) =>
    nodes.map((node) => {
      const bar = node.getBoundingClientRect();
      const actions = node.querySelector('.resource-actions');
      const heading = node.querySelector('.resource-heading').getBoundingClientRect();
      return {
        width: bar.width,
        scrollWidth: node.scrollWidth,
        overlap: actions?.children.length ? heading.right > actions.getBoundingClientRect().left + 1 : false,
        buttons: [...(actions?.querySelectorAll('button') ?? [])].map((button) => {
          const box = button.getBoundingClientRect();
          return {
            left: box.left - bar.left,
            right: box.right - bar.left,
            center: box.top + box.height / 2 - bar.top,
          };
        }),
      };
    }),
  );
  for (const layout of layouts) {
    assert.ok(
      layout.scrollWidth <= Math.ceil(layout.width) && !layout.overlap,
      `Header content yields its space to actions: ${JSON.stringify(layout)}`,
    );
    assert.ok(
      layout.buttons.every((button) => Math.abs(button.center - layout.buttons[0].center) <= 1),
      'Header actions never wrap',
    );
    assert.ok(
      layout.buttons.every((button) => button.left >= -1 && button.right <= layout.width + 1),
      `Every header action stays fully visible without scrolling: ${JSON.stringify(layout)}`,
    );
  }
};
const checkDiffHeader = async () => {
  await checkResourceHeaders();
  const toolbar = page.locator('.diff-pane:visible .resource-toolbar');
  assert.equal(
    await toolbar.locator('.resource-title').textContent(),
    'preview-fixture/note.txt',
    'Git titles retain the relative path at every pane width',
  );
  assert.ok(
    await toolbar.locator('.resource-kind').evaluate((node) => {
      const label = node.getBoundingClientRect();
      const button = node.closest('.resource-toolbar').querySelector('.icon-button').getBoundingClientRect();
      return label.height > 0 && Math.abs(label.top + label.height / 2 - button.top - button.height / 2) <= 1;
    }),
    'The Git scope label stays visible and centered with its action buttons',
  );
  assert.ok(
    await toolbar.locator('.icon-button').evaluateAll((nodes) => {
      const tops = nodes.map((node) => node.getBoundingClientRect().top);
      return tops.length > 0 && tops.every((top) => Math.abs(top - tops[0]) <= 1);
    }),
    'Diff actions remain on one line at every pane width',
  );
};
const terminalText = () =>
  page.locator('.terminal-host:visible').evaluate((host) => window.terminalOutput.get(host) || '');
const until = (fn) => page.waitForFunction(fn);
const checkTerminalLayout = () =>
  until(() => {
    const host = document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host');
    const screen = host?.querySelector('.xterm-screen');
    const viewport = host?.querySelector('.xterm-viewport');
    if (!screen || !viewport) return false;
    const bounds = screen.getBoundingClientRect(),
      visible = viewport.getBoundingClientRect();
    const dock = host.closest('.terminal-dock').getBoundingClientRect();
    return (
      bounds.width > 0 &&
      bounds.height > 0 &&
      bounds.left >= visible.left &&
      bounds.right <= visible.right + 1 &&
      bounds.top >= visible.top &&
      bounds.bottom <= visible.bottom + 1 &&
      bounds.right <= dock.right &&
      bounds.bottom <= dock.bottom &&
      dock.right <= innerWidth &&
      dock.bottom <= innerHeight
    );
  });
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  const initialWorkspaceTabs = await page.locator('.workspace-tab-list [role=tab]').count();
  await page.locator('#message-input').waitFor({ state: 'visible' });
  assert.equal(await tab('信息').getAttribute('aria-selected'), 'true');
  assert.deepEqual(
    await page.evaluate(() =>
      ['.sidebar-header', '.conversation-header', '.workspace-panel-heading'].map((selector) => {
        const box = document.querySelector(selector).getBoundingClientRect();
        return { top: box.top, height: box.height, bottom: box.bottom };
      }),
    ),
    Array(3).fill({ top: 0, height: 44, bottom: 44 }),
  );
  const left = page.locator('.resize-left'),
    right = page.locator('.resize-right');
  for (const [handle, delta] of [
    [left, 70],
    [right, -120],
  ]) {
    const box = await handle.boundingBox();
    const before = Number(await handle.getAttribute('aria-valuenow'));
    await page.mouse.move(box.x + 4, box.y + 120);
    await page.mouse.down();
    await page.mouse.move(box.x + 4 + delta, box.y + 120, { steps: 12 });
    await page.mouse.up();
    assert.equal(Number(await handle.getAttribute('aria-valuenow')), before + Math.abs(delta));
  }
  assert.ok(await page.locator('#main-content').evaluate((node) => node.clientWidth >= 360));
  await left.focus();
  await page.keyboard.press('ArrowLeft');
  assert.equal(await left.getAttribute('aria-valuenow'), '300');
  await page.getByRole('button', { name: '折叠项目侧栏', exact: true }).click();
  assert.equal(await page.locator('.left-rail').isVisible(), false);
  await page.locator('#toggle-projects').click();
  assert.equal(await page.locator('.left-rail').isVisible(), true);
  await page.getByRole('button', { name: '折叠工作区侧栏', exact: true }).click();
  assert.equal(await page.locator('.right-rail').isVisible(), false);
  await page.locator('#toggle-agents').click();
  assert.equal(await page.locator('.right-rail').isVisible(), true);
  await tab('文件').click();
  let directoryReads = 0;
  page.on('request', (request) => {
    const url = new URL(request.url());
    if (url.pathname === '/api/workspace/tree' && url.searchParams.get('path')?.endsWith('/preview-fixture'))
      directoryReads++;
  });
  const folder = page.getByRole('treeitem', { name: 'preview-fixture', exact: true });
  const folderRow = await folder.elementHandle();
  let releaseFolder;
  const folderHeld = new Promise((resolve) => {
    releaseFolder = resolve;
  });
  await page.route('**/api/workspace/tree?**', async (route) => {
    if (new URL(route.request().url()).searchParams.get('path')?.endsWith('/preview-fixture'))
      await folderHeld;
    await route.continue();
  });
  const opening = folder.click();
  await page.waitForRequest((request) =>
    new URL(request.url()).searchParams.get('path')?.endsWith('/preview-fixture'),
  );
  assert.equal(
    await folder.locator('.loading-spinner').count(),
    0,
    'Expanding a folder does not replace its row with a loading icon',
  );
  assert.ok(
    await folderRow.evaluate((node) => node.isConnected),
    'Expanding a folder keeps the original row',
  );
  releaseFolder();
  await opening;
  await page.unroute('**/api/workspace/tree?**');
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).waitFor();
  await folder.click();
  await folder.click();
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).waitFor();
  assert.equal(directoryReads, 1, 'Reopening a folder uses cached entries');
  await folder.focus();
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page
      .locator(`[role=treeitem][data-path="${sample}/README.md"]`)
      .evaluate((node) => node === document.activeElement),
    true,
    'Tree supports keyboard navigation',
  );
  let releaseRefresh;
  const refreshHeld = new Promise((resolve) => {
    releaseRefresh = resolve;
  });
  await page.route('**/api/workspace/tree?**', async (route) => {
    await refreshHeld;
    await route.continue();
  });
  const refreshButton = page.getByRole('button', { name: '刷新文件列表', exact: true });
  const refreshing = refreshButton.click();
  await page.waitForRequest((request) => request.url().includes('/api/workspace/tree'));
  assert.equal(
    await refreshButton.locator('.loading-spinner').count(),
    0,
    'Refreshing the file list keeps the refresh icon',
  );
  assert.equal(await refreshButton.getAttribute('aria-busy'), 'true');
  releaseRefresh();
  await refreshing;
  await page.unroute('**/api/workspace/tree?**');
  await page.waitForFunction(() => !document.querySelector('[aria-label="刷新文件列表"]').disabled);
  assert.equal(await folder.getAttribute('aria-expanded'), 'true', 'Refreshing retains expanded folders');
  await assertOpenKeepsCurrent(
    () => page.getByRole('treeitem', { name: 'note.txt', exact: true }).click(),
    '**/api/workspace/file?**',
    '选择文件查看内容',
  );
  await source().waitFor();
  await source().locator('[data-content]').first().waitFor();
  assert.equal((await source().locator('[data-content]').first().innerText()).trim(), 'working fixture');
  await checkResourceHeaders();
  assert.equal(await tab('文件').getAttribute('aria-selected'), 'true', 'Source stays in the files section');
  assert.equal(
    await page.getByRole('tree', { name: '项目文件' }).isVisible(),
    true,
    'Opening a source keeps its tree visible',
  );
  assert.equal(
    await page.locator('.preview-back').count(),
    0,
    'Resource selection does not navigate away from the tree',
  );
  assert.ok(
    await page
      .locator('.resource-navigation:visible')
      .evaluate(
        (node) =>
          node.getBoundingClientRect().right <=
          node.parentElement.querySelector('.resource-preview').getBoundingClientRect().left,
      ),
    'Tree remains to the left of its detail',
  );
  assert.equal(await page.locator('.workspace-tab-list [role=tab]').count(), initialWorkspaceTabs);
  await source().evaluate((node) => (window.retainedSource = node));
  const fileRequest = '**/api/workspace/file?**';
  await assertRefreshKeepsPanel(page, '刷新预览', fileRequest, source());
  await assertFailedRefreshKeepsPreview(page, fileRequest, source(), 'fixture file failure');
  assert.equal((await source().locator('[data-content]').first().innerText()).trim(), 'working fixture');
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).waitFor();
  assert.equal(
    await folder.getAttribute('aria-expanded'),
    'true',
    'Explorer remains expanded beside preview',
  );
  await folder.evaluate((node) => (window.retainedFolder = node));
  await page.locator(`[role=treeitem][data-path="${sample}/README.md"]`).click();
  await page.locator('.markdown-preview h2:visible').waitFor();
  assert.equal(await page.locator('.markdown-preview h2:visible').innerText(), 'Preview fixture');
  await page.getByRole('button', { name: '切换 Markdown 预览' }).click();
  await source().locator('[data-content]').first().waitFor();

  assert.equal(
    await folder.evaluate((node) => node === window.retainedFolder),
    true,
    'Selecting a different resource reuses the file-tree row',
  );
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).click();
  await source().waitFor();
  assert.equal(
    await source().evaluate((node) => node === window.retainedSource),
    true,
    'Reopening retains the source viewer',
  );

  await page.locator(`[role=treeitem][data-path="${sample}/README.md"]`).click();
  assert.equal(
    await page.locator('.markdown-preview h2:visible').innerText(),
    'Preview fixture',
    'Reopening defaults to Markdown reading mode even after viewing source',
  );
  assert.equal(
    await page.locator('.workspace-tab-list [role=tab]').count(),
    initialWorkspaceTabs,
    'Resources never add top-level tabs',
  );
  const filesSplit = page.getByRole('separator', { name: '调整文件树与预览比例', exact: true });
  const splitBox = await filesSplit.boundingBox();
  const splitBefore = Number(await filesSplit.getAttribute('aria-valuenow'));
  await page.mouse.move(splitBox.x + 2, splitBox.y + 80);
  await page.mouse.down();
  await page.mouse.move(splitBox.x + 42, splitBox.y + 80, { steps: 8 });
  await page.mouse.up();
  assert.ok(
    Number(await filesSplit.getAttribute('aria-valuenow')) > splitBefore,
    'Internal file split supports pointer dragging',
  );
  await filesSplit.focus();
  await page.keyboard.press('Home');
  await page.keyboard.press('ArrowRight');
  assert.equal(await filesSplit.getAttribute('aria-valuenow'), '36');
  await tab('Git').click();
  await tab('文件').click();
  assert.equal(
    await filesSplit.getAttribute('aria-valuenow'),
    '36',
    'The file split ratio survives workspace tab switches',
  );
  await writeFile(
    `${sample}/page.html`,
    '<style>h1{color:rgb(12,34,56)}</style><h1>Rendered local HTML</h1><script>document.body.dataset.ready="yes"</script>',
  );
  await page.getByRole('button', { name: '刷新文件列表', exact: true }).click();
  await page.getByRole('treeitem', { name: 'page.html', exact: true }).click();
  await page
    .frameLocator('.html-preview:visible')
    .getByRole('heading', { name: 'Rendered local HTML' })
    .waitFor();
  assert.equal(
    await page.locator('.html-preview:visible').getAttribute('sandbox'),
    'allow-scripts allow-forms',
  );
  await page.getByRole('button', { name: '切换 HTML 预览' }).click();
  await source().locator('[data-content]').first().waitFor();
  await page.getByRole('button', { name: '切换 HTML 预览' }).click();
  await page
    .frameLocator('.html-preview:visible')
    .getByRole('heading', { name: 'Rendered local HTML' })
    .waitFor();
  await tab('Git').click();
  assert.equal(
    await page.locator('.git-pane > .resource-toolbar').evaluate((node) => {
      const navigation = node.closest('.resource-navigation');
      return !!navigation && node.getBoundingClientRect().right <= navigation.getBoundingClientRect().right;
    }),
    true,
    'Git state controls belong to the navigation pane',
  );
  const gitSplit = page.getByRole('separator', { name: '调整 Git 树与差异比例', exact: true });
  await gitSplit.focus();
  await page.keyboard.press('ArrowLeft');
  assert.equal(await gitSplit.getAttribute('aria-valuenow'), '32');
  await tab('文件').click();
  await tab('Git').click();
  assert.equal(
    await gitSplit.getAttribute('aria-valuenow'),
    '32',
    'The Git split ratio survives workspace tab switches',
  );
  await page
    .getByRole('tree', { name: 'Git 更改' })
    .locator('[role=treeitem][data-path="preview-fixture/note.txt"]')
    .click();
  await diff()
    .locator('[data-line-type="change-addition"]')
    .filter({ hasText: 'working fixture' })
    .first()
    .waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .resource-toolbar .diff-summary').getAttribute('aria-label'),
    '新增 1 行，删除 1 行',
    'Git line counts appear in the title toolbar',
  );
  assert.equal(
    await diff().locator('.diff-summary').count(),
    0,
    'Git content has no separate statistics row',
  );
  await checkDiffHeader();
  await assertRefreshKeepsPanel(
    page,
    '刷新 Git 状态',
    '**/api/workspace/git?**',
    page.getByRole('tree', { name: 'Git 更改' }),
  );
  const diffRequest = '**/api/workspace/git/diff?**';
  await assertRefreshKeepsPanel(page, '刷新预览', diffRequest, diff());
  await assertFailedRefreshKeepsPreview(page, diffRequest, diff(), 'fixture diff failure');
  assert.equal(
    await page.locator('.diff-pane:visible .diff-summary').getAttribute('aria-label'),
    '新增 1 行，删除 1 行',
    'Counts still describe the visible diff when refresh fails',
  );
  await page.route(diffRequest, (route) =>
    route.fulfill({ contentType: 'application/json', body: JSON.stringify({ diff: '' }) }),
  );
  await page.getByRole('button', { name: '刷新预览', exact: true }).click();
  await diff().getByText('没有文本差异。', { exact: true }).waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .diff-summary').count(),
    0,
    'An empty diff has no title counts',
  );
  await page.unroute(diffRequest);
  await page.getByRole('button', { name: '刷新预览', exact: true }).click();
  await diff()
    .locator('[data-line-type="change-addition"]')
    .filter({ hasText: 'working fixture' })
    .first()
    .waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .diff-summary').getAttribute('aria-label'),
    '新增 1 行，删除 1 行',
    'A successful retry restores the title counts',
  );
  assert.ok(
    await page
      .locator('.diff-pane:visible .resource-toolbar')
      .evaluate(
        (node) => node.closest('.resource-preview') && !node.querySelector('[aria-label="刷新 Git 状态"]'),
      ),
    'The diff has its own header and controls',
  );
  for (const width of [375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    await page.locator('#toggle-agents').click();
    await diff()
      .locator('[data-line-type="change-addition"]')
      .filter({ hasText: 'working fixture' })
      .first()
      .waitFor();
    await checkDiffHeader();
    const scopeTabs = page.locator('.drawer-agents .git-areas');
    await scopeTabs.getByRole('tab', { name: '工作区', exact: true }).focus();
    await page.keyboard.press('ArrowRight');
    const stagedTab = scopeTabs.getByRole('tab', { name: '暂存区', exact: true });
    assert.equal(await stagedTab.getAttribute('aria-selected'), 'true');
    assert.ok(
      await stagedTab.evaluate((node) => {
        const tab = node.getBoundingClientRect(),
          viewport = node.closest('.git-areas').getBoundingClientRect();
        return tab.left < viewport.right && tab.right > viewport.left;
      }),
      'Compressed Git switches remain reachable through keyboard navigation',
    );
    await page.keyboard.press('ArrowLeft');
    // Geometry is checked after the drawer's finite entrance animation, not mid-translate.
    await page
      .locator('.drawer-agents')
      .evaluate((node) => Promise.all(node.getAnimations().map((animation) => animation.finished)));
    const bars = await page
      .locator(
        '.drawer-agents .git-pane > .resource-toolbar, .drawer-agents .diff-pane:visible .resource-toolbar',
      )
      .evaluateAll((nodes) =>
        nodes.map((node) => ({
          width: node.clientWidth,
          scrollWidth: node.scrollWidth,
        })),
      );
    assert.ok(
      bars.every((bar) => bar.scrollWidth <= bar.width),
      'Git and diff headers stay within their panes',
    );
    for (const button of await page
      .locator(
        '.drawer-agents .git-pane > .resource-toolbar .icon-button, .drawer-agents .diff-pane:visible .resource-toolbar .icon-button',
      )
      .all()) {
      const box = await button.boundingBox();
      assert.ok(
        box.x >= -0.01 && box.x + box.width <= width + 0.01 && box.width >= 43.99 && box.height >= 43.99,
        `Every header action remains reachable with a full touch target: ${JSON.stringify({ viewport: width, label: await button.getAttribute('aria-label'), box })}`,
      );
    }
    await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).click();
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.getByRole('button', { name: '并排显示差异' }).click();
  await diff().locator('[data-diff-type="split"]').waitFor();
  await page.getByRole('button', { name: '并排显示差异' }).click();
  await diff().locator('[data-diff-type="single"]').waitFor();

  await page.getByRole('button', { name: '以列表显示更改' }).click();
  await page.getByRole('treeitem', { name: 'preview-fixture/note.txt', exact: true }).waitFor();
  await page.getByRole('button', { name: '以列表显示更改' }).click();
  await tab('暂存区').click();
  await page
    .getByRole('tree', { name: 'Git 更改' })
    .locator('[role=treeitem][data-path="preview-fixture/note.txt"]')
    .click();
  await diff()
    .locator('[data-line-type="change-addition"]')
    .filter({ hasText: 'staged fixture' })
    .first()
    .waitFor();
  assert.equal(await tab('Git').getAttribute('aria-selected'), 'true', 'Staged diff remains in Git');

  await tab('历史').click();
  const commits = page.locator('.commit-row');
  await commits.first().waitFor();
  await checkResourceHeaders();
  assert.ok((await commits.count()) >= 2, 'History lists the repository commits');
  assert.equal(
    await commits.locator('.commit-graph circle').count(),
    await commits.count(),
    'Every commit has a graph node',
  );
  assert.ok(
    (await commits.locator('.commit-graph line, .commit-graph path').count()) >= 2,
    'Lane edges connect the commits',
  );
  await commits.first().click();
  await page.locator('.diff-pane:visible').getByText('该提交没有文本差异。', { exact: true }).waitFor();
  const headHash = await commits.first().getAttribute('data-hash');
  assert.ok(
    (await page.locator('.diff-pane:visible .resource-title').getAttribute('title')).startsWith(headHash),
    'Commit title names the selected commit',
  );
  await commits.and(page.locator(`[data-hash="${fixtureCommit}"]`)).click();
  await diff()
    .locator('[data-line-type="change-addition"]')
    .filter({ hasText: 'original' })
    .first()
    .waitFor();
  assert.equal(
    await page.locator('.diff-pane:visible .resource-filename').textContent(),
    'browser fixture',
    'Commit title keeps the subject when the hash yields space',
  );
  await checkResourceHeaders();
  await tab('工作区').click();
  await page.getByText('选择更改查看差异', { exact: true }).waitFor();

  await tab('信息').click();
  await page.keyboard.press('Control+Backquote');
  await until(
    () =>
      document.querySelector('.terminal-dock-content:not([hidden]) .terminal-pane')?.dataset.status ===
      'connected',
  );
  await checkTerminalLayout();
  assert.equal(
    await page.locator('.terminal-pane .resource-toolbar, .terminal-status').count(),
    0,
    'Terminal has no duplicate status/action toolbar',
  );
  assert.ok(await page.locator('.terminal-dock-heading').evaluate((node) => node.clientHeight <= 38));
  const input = page.locator('.xterm-helper-textarea:visible');
  assert.ok(
    await input.evaluate((node) => node === document.activeElement),
    'Opening a terminal focuses input',
  );
  await input.focus();
  await page.keyboard.type("export ASH_PREVIEW_KEEPALIVE=kept; printf '\\nASH_TERM_READY\\n'; pwd");
  await page.keyboard.press('Enter');
  await until(() =>
    (
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || ''
    ).includes('ASH_TERM_READY'),
  );
  await page.keyboard.press('Control+j');
  await page.locator('.terminal-dock').waitFor({ state: 'hidden' });
  assert.ok(
    await page.locator('#message-input').evaluate((node) => node === document.activeElement),
    'Hiding returns focus to the composer',
  );
  await page.keyboard.press('Control+Backquote');
  await page.locator('.terminal-dock').waitFor({ state: 'visible' });
  await checkTerminalLayout();
  assert.ok(
    await input.evaluate((node) => node === document.activeElement),
    'Restoring focuses the retained terminal',
  );
  await input.focus();
  await page.keyboard.type('printf \'\\nKEEP_%s\\n\' "$ASH_PREVIEW_KEEPALIVE"');
  await page.keyboard.press('Enter');
  await until(() =>
    (
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || ''
    ).includes('KEEP_kept'),
  );
  await input.focus();
  await page.keyboard.type('sleep 60');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Control+c');
  await page.keyboard.type("printf '\\nINTERRUPTED_OK\\n'");
  await page.keyboard.press('Enter');
  await until(() =>
    (
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || ''
    ).includes('INTERRUPTED_OK'),
  );
  await page.keyboard.press('Control+Shift+Backquote');
  await tab('终端 2').waitFor();
  await until(
    () =>
      document.querySelector('.terminal-dock-content:not([hidden]) .terminal-pane')?.dataset.status ===
      'connected',
  );
  await input.focus();
  await page.keyboard.type('printf \'\\nSECOND_TERMINAL=%s\\n\' "$ASH_PREVIEW_KEEPALIVE"');
  await page.keyboard.press('Enter');
  await until(() =>
    (
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || ''
    ).includes('SECOND_TERMINAL='),
  );
  await tab('终端 1').click();
  await input.focus();
  await page.keyboard.type('printf \'\\nORIGINAL_%s\\n\' "$ASH_PREVIEW_KEEPALIVE"');
  await page.keyboard.press('Enter');
  await until(() =>
    (
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || ''
    ).includes('ORIGINAL_kept'),
  );
  await page.getByRole('button', { name: '结束 终端 2', exact: true }).click();
  await tab('终端 2').waitFor({ state: 'detached' });
  await page.keyboard.press('Control+Alt+t');
  await tab('终端 2').waitFor();
  await until(
    () =>
      document.querySelector('.terminal-dock-content:not([hidden]) .terminal-pane')?.dataset.status ===
      'connected',
  );
  await page.getByRole('button', { name: '结束 终端 2', exact: true }).click();
  await tab('终端 2').waitFor({ state: 'detached' });
  assert.equal(await tab('终端 1').getAttribute('aria-selected'), 'true');
  await page.waitForFunction(() =>
    document.activeElement?.matches('.terminal-dock-content:not([hidden]) .xterm-helper-textarea'),
  );
  assert.ok(
    await input.evaluate((node) => node === document.activeElement),
    'Closing the active terminal focuses its neighbour',
  );
  const vertical = page.getByRole('separator', { name: '调整终端高度' });
  const heightBefore = Number(await vertical.getAttribute('aria-valuenow')),
    handle = await vertical.boundingBox();
  await page.mouse.move(handle.x + 120, handle.y + 4);
  await page.mouse.down();
  await page.mouse.move(handle.x + 120, handle.y - 66, { steps: 10 });
  await page.mouse.up();
  assert.equal(Number(await vertical.getAttribute('aria-valuenow')), heightBefore + 70);
  await checkTerminalLayout();
  assert.ok(await page.locator('#conversation').evaluate((node) => node.clientHeight >= 70));
  await page.keyboard.press('Control+b');
  assert.equal(await page.locator('.left-rail').isVisible(), false);
  await page.keyboard.press('Control+b');
  await page.keyboard.press('Control+Alt+b');
  assert.equal(await page.locator('.right-rail').isVisible(), false);
  await page.keyboard.press('Control+Alt+b');
  await setTheme(page, 'dark');
  await checkTerminalLayout();
  await page.screenshot({ path: '../tmp/ui-review/workspace-terminal-dark.png' });
  await right.focus();
  await page.keyboard.press('ArrowLeft');
  await input.focus();
  await page.keyboard.type(`/bin/sh -c 'printf "\\nSIZE=%s\\n" "$(stty size)"'`);
  await page.keyboard.press('Enter');
  await until(() =>
    /SIZE=\d+ \d+/.test(
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || '',
    ),
  );
  assert.ok((await terminalText()).includes(directory));
  await page.keyboard.press('Control+Alt+t');
  await tab('终端 2').waitFor();
  await until(
    () =>
      document.querySelector('.terminal-dock-content:not([hidden]) .terminal-pane')?.dataset.status ===
      'connected',
  );
  await input.focus();
  await page.keyboard.type('exit');
  await page.keyboard.press('Enter');
  await tab('终端 2').waitFor({ state: 'detached' });
  assert.equal(
    await tab('终端 1').getAttribute('aria-selected'),
    'true',
    'Exit selects the neighbouring terminal',
  );
  assert.ok(await input.evaluate((node) => node === document.activeElement));
  await page.keyboard.press('Control+Alt+t');
  await tab('终端 2').waitFor();
  await until(
    () =>
      document.querySelector('.terminal-dock-content:not([hidden]) .terminal-pane')?.dataset.status ===
      'connected',
  );
  await input.focus();
  await page.keyboard.type("printf '\\nBACKGROUND_EXIT_READY\\n'; sleep 1; exit");
  await page.keyboard.press('Enter');
  await until(() =>
    /\r?\nBACKGROUND_EXIT_READY\r?\n/.test(
      window.terminalOutput.get(
        document.querySelector('.terminal-dock-content:not([hidden]) .terminal-host'),
      ) || '',
    ),
  );
  await page.locator('#message-input').focus();
  await tab('终端 2').waitFor({ state: 'detached' });
  assert.equal(await tab('终端 1').getAttribute('aria-selected'), 'true');
  assert.ok(
    await page.locator('#message-input').evaluate((node) => node === document.activeElement),
    'Background exit preserves the composer focus',
  );
  await input.focus();
  await page.keyboard.type('exit');
  await page.keyboard.press('Enter');
  await page.locator('.terminal-dock').waitFor({ state: 'detached' });
  assert.ok(
    await page.locator('#message-input').evaluate((node) => node === document.activeElement),
    'Final exit closes the panel and restores composer focus',
  );
  assert.equal(await page.getByText('进程已退出', { exact: true }).count(), 0);
  await tab('文件').click();
  await page.getByRole('treeitem', { name: 'note.txt', exact: true }).click();
  await source().waitFor();
  await setTheme(page, 'light');
  await page.screenshot({ path: '../tmp/ui-review/workspace-preview-light.png' });
  for (const width of [375, 320, 1024]) {
    await page.setViewportSize({ width, height: 812 });
    await page.keyboard.press('Control+Backquote');
    await checkTerminalLayout();
    assert.equal(
      await page.evaluate(() => {
        const box = document.querySelector('.terminal-dock').getBoundingClientRect();
        return (
          box.bottom <= innerHeight &&
          document.documentElement.scrollWidth <= innerWidth &&
          document.querySelector('#conversation').clientHeight >= 70
        );
      }),
      true,
      'Bottom terminal fits a narrow viewport',
    );
    await page.getByRole('button', { name: '隐藏终端面板', exact: true }).click();
    await page.locator('#toggle-agents').click();
    await page.locator('.drawer-agents').waitFor();
    assert.equal(await page.getByRole('button', { name: '关闭状态侧栏', exact: true }).isVisible(), true);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await page.waitForFunction(() => !!document.activeElement?.closest('.drawer-agents'));
    await page.mouse.move(0, 0);
    const tooltip = page.getByRole('tooltip');
    if (await tooltip.isVisible()) {
      await page.keyboard.press('Escape');
      await tooltip.waitFor({ state: 'hidden' });
    }
    await page.keyboard.press('Escape');
    await page.locator('.drawer-agents').waitFor({ state: 'hidden' });
  }
  await page.setViewportSize({ width: 812, height: 375 });
  await page.keyboard.press('Control+Backquote');
  await checkTerminalLayout();
  assert.equal(
    await page.evaluate(
      () =>
        document.documentElement.scrollHeight <= innerHeight &&
        document.documentElement.scrollWidth <= innerWidth &&
        document.querySelector('#composer').getBoundingClientRect().bottom <= innerHeight,
    ),
    true,
    'Landscape retains the composer and terminal',
  );
  await page.getByRole('button', { name: '结束 终端 1', exact: true }).click();
  await page.locator('.terminal-dock').waitFor({ state: 'detached' });
  // Verify attach forwarding and explicit stop independently of xterm.
  const protocolTerminal = await rpcCall(new URL(page.url()).origin, 'terminal/create', {
    project_id: fixtureProject.id,
    terminal_id: crypto.randomUUID(),
  });
  const pid = await page.evaluate(
    (terminal) =>
      new Promise((resolve, reject) => {
        const url = new URL('/api/workspace/terminal', location.href);
        url.protocol = 'ws:';
        url.searchParams.set('project_id', terminal.project_id);
        url.searchParams.set('terminal_id', terminal.id);
        const socket = new WebSocket(url);
        socket.binaryType = 'arraybuffer';
        let output = '';
        const decoder = new TextDecoder();
        const timer = setTimeout(() => {
          socket.close();
          reject(new Error('PTY protocol timeout'));
        }, 10000);
        socket.onopen = () => {
          socket.send(JSON.stringify({ type: 'resize', cols: 120, rows: 35 }));
          socket.send(
            new TextEncoder().encode(
              'printf \'\\nASH_SHELL_PID=%s\\n\' "$$"; /bin/sh -c \'printf "ASH_SIZE=%s\\n" "$(stty size)"\'; printf \'ASH_UTF8=中文✓\\n\'; printf \'ASH_COLOR_ENV=%s,%s,%s\\n\' "$TERM" "$COLORTERM" "${NO_COLOR-unset}"\r',
            ),
          );
        };
        socket.onmessage = (event) => {
          if (event.data instanceof ArrayBuffer) output += decoder.decode(event.data, { stream: true });
          const match = /ASH_SHELL_PID=(\d+)/.exec(output);
          const colorEnv = /\r?\nASH_COLOR_ENV=([^\r\n]*)/.exec(output);
          if (
            colorEnv &&
            !/^(?:(?:screen|tmux)(?:-256color)?|xterm-256color),truecolor,unset$/.test(colorEnv[1])
          ) {
            clearTimeout(timer);
            socket.close();
            reject(new Error(`Unexpected PTY color environment: ${colorEnv[1]}`));
            return;
          }
          if (
            match &&
            colorEnv &&
            /ASH_SIZE=35 120/.test(output) &&
            /\r?\nASH_UTF8=中文✓\r?\n/.test(output)
          ) {
            clearTimeout(timer);
            socket.close();
            resolve(Number(match[1]));
          }
        };
        socket.onerror = () => {
          clearTimeout(timer);
          socket.close();
          reject(new Error('PTY protocol connection failed'));
        };
      }),
    protocolTerminal,
  );
  process.kill(pid, 0);
  await rpcCall(new URL(page.url()).origin, 'terminal/stop', {
    project_id: fixtureProject.id,
    terminal_id: protocolTerminal.id,
  });
  let exited = false;
  for (let attempt = 0; attempt < 50; attempt++) {
    try {
      process.kill(pid, 0);
    } catch (error) {
      if (error.code === 'ESRCH') {
        exited = true;
        break;
      }
      throw error;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  assert.equal(exited, true, 'Explicit stop ends the shell after disconnect preserved it');
  // Real Solid tool/Markdown components with deterministic wire data; previews still use the real server.
  const messageContext = await browser.newContext({ viewport: { width: 1440, height: 960 } });
  const messagePage = await messageContext.newPage();
  messagePage.on('pageerror', (error) => errors.push(error.message));
  const url = 'http://preview.example.invalid/document';
  await writeFile(
    `${sample}/lines.txt`,
    Array.from({ length: 80 }, (_, index) => `line ${index + 1}`).join('\n'),
  );
  await messagePage.route(url, (route) =>
    route.fulfill({ contentType: 'text/html', body: '<h1>Local web preview fixture</h1>' }),
  );
  const previewTurn = conversationTurn('preview-turn');
  const edit = toolItem(previewTurn.id, 'edit-preview', 0, {
    name: 'edit',
    description: 'preview-fixture/note.txt',
    resource: { kind: 'edit', path: 'preview-fixture/note.txt' },
    input: {
      path: 'preview-fixture/note.txt',
      edits: [{ oldText: 'old fragment\n', newText: 'new fragment\n' }],
    },
    result: { Ok: { text: 'Edited preview-fixture/note.txt', attachments: [] } },
  });
  const previewAnswer = messageItem(
    previewTurn.id,
    'preview-answer',
    1,
    `File: \`preview-fixture/note.txt:1\`\n\n正文：preview-fixture/note.txt:1，绝对路径 ${sample}/note.txt。\n\n定位：preview-fixture/lines.txt:42。 [\`查看源码\`](preview-fixture/lines.txt:42)\n\n网址：${url}，继续查看文件。 [Website](${url}) \`${url}\``,
  );
  await mockTurnConversation(messagePage, {
    directory,
    turns: [previewTurn],
    items: [edit.item, previewAnswer],
    details: [edit.detail],
  });
  await messagePage.goto(new URL('/', page.url()).href);
  await waitForApp(messagePage);
  await expandProcesses(messagePage);
  await messagePage.getByRole('button', { name: '展开过程分组', exact: true }).click();
  await messagePage.locator('.markdown a[data-resource-path]').first().click();
  await messagePage.locator('.source-view:visible').waitFor();
  assert.equal(
    (await messagePage.locator('.source-view:visible [data-content]').first().innerText()).trim(),
    'working fixture',
  );
  await messagePage.getByRole('button', { name: '折叠工作区侧栏', exact: true }).click();
  const bareFile = messagePage.getByRole('link', { name: 'preview-fixture/note.txt:1', exact: true }).nth(1);
  await bareFile.focus();
  await messagePage.keyboard.press('Enter');
  await messagePage.locator('.source-view:visible').waitFor();
  assert.equal(
    await messagePage.locator('.workspace-tab-list [role=tab]').count(),
    initialWorkspaceTabs + 1,
    'Repeated file links reuse a standalone preview tab',
  );
  assert.equal(
    await messagePage.locator('.resource-navigation:visible').count(),
    0,
    'Message previews have the full pane width',
  );
  assert.equal(
    await bareFile.evaluate((node) => getComputedStyle(node).textDecorationLine),
    'none',
    'File links stay plain until hover',
  );
  await bareFile.hover();
  assert.ok(
    await bareFile.evaluate((node) => getComputedStyle(node).textDecorationLine.includes('underline')),
    'File links underline on hover',
  );
  await messagePage.getByRole('link', { name: `${sample}/note.txt`, exact: true }).click();
  assert.equal(
    (await messagePage.locator('.source-view:visible [data-content]').first().innerText()).trim(),
    'working fixture',
    'Absolute file paths reach the preview API unchanged',
  );
  await messagePage.getByRole('link', { name: 'preview-fixture/lines.txt:42', exact: true }).click();
  await messagePage.waitForFunction(sourceHasScrolled);
  await messagePage.getByRole('link', { name: '查看源码', exact: true }).locator('code').click();
  assert.equal(
    await messagePage.locator('.resource-filename:visible').innerText(),
    'lines.txt',
    'A code-styled link label opens its target, not its label',
  );
  for (const theme of ['light', 'dark']) {
    await setTheme(messagePage, theme);
    await messagePage.screenshot({ path: `../tmp/ui-review/message-links-${theme}.png` });
  }
  await messagePage.locator('.tool-card[data-tool=edit] button.tool-file').click();
  await messagePage
    .locator('.diff-view:visible [data-line-type="change-addition"]')
    .filter({ hasText: 'new fragment' })
    .first()
    .waitFor();
  await messagePage.locator('.markdown a').filter({ hasText: 'Website' }).click();
  await messagePage.locator('.web-preview:visible').waitFor();
  assert.equal(await messagePage.locator('.web-preview:visible').getAttribute('src'), url);
  await messagePage
    .frameLocator('.web-preview:visible')
    .getByRole('heading', { name: 'Local web preview fixture' })
    .waitFor();
  const bareUrl = messagePage.getByRole('link', { name: url, exact: true });
  assert.equal(await bareUrl.count(), 2, 'Bare and inline-code URLs are both links');
  for (const link of await bareUrl.all()) {
    assert.equal(await link.getAttribute('href'), url, 'Chinese punctuation stays outside the URL');
    await link.click();
  }
  assert.equal(
    await messagePage.locator('.web-preview').count(),
    1,
    'Repeated URL previews reuse the retained resource',
  );
  await messagePage.setViewportSize({ width: 375, height: 812 });
  await messagePage.getByRole('link', { name: 'preview-fixture/lines.txt:42', exact: true }).click();
  await messagePage.getByRole('dialog', { name: '工作区侧栏', exact: true }).waitFor();
  await messagePage.locator('.source-view:visible').waitFor();
  await messagePage.waitForFunction(sourceHasScrolled);
  assert.equal(await messagePage.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  await messagePage.screenshot({ path: '../tmp/ui-review/message-links-mobile.png' });
  await messageContext.close();
  // Touch desktops can resize the rail below the width needed by four 44px actions.
  const touchContext = await browser.newContext({ viewport: { width: 1440, height: 960 }, hasTouch: true });
  const touchPage = await touchContext.newPage();
  touchPage.on('pageerror', (error) => errors.push(error.message));
  await touchPage.addInitScript(() => localStorage.setItem('ash:width:right', '280'));
  await mockTextConversation(touchPage, 'File: `preview-fixture/README.md`', { directory });
  await touchPage.goto(new URL('/', page.url()).href);
  await waitForApp(touchPage);
  await touchPage.getByRole('link', { name: 'preview-fixture/README.md', exact: true }).click();
  await touchPage.locator('.standalone-preview:visible .markdown-preview').waitFor();
  await touchPage.getByRole('button', { name: '显示文件树', exact: true }).click();
  await touchPage.getByRole('tree', { name: '项目文件', exact: true }).waitFor();
  assert.equal(await touchPage.locator('.resource-preview:visible .resource-actions button').count(), 4);
  await checkResourceHeaders(touchPage);
  assert.ok(
    await touchPage.locator('.resource-layout:visible').evaluate((node) => {
      const tree = node.querySelector('.resource-navigation').getBoundingClientRect();
      const preview = node.querySelector('.resource-preview').getBoundingClientRect();
      return tree.bottom <= preview.top + 1 && Math.abs(tree.width - preview.width) <= 1;
    }),
    'A narrow touch pane stacks its tree and preview regardless of screen width',
  );
  await touchContext.close();
  // A failed connection stays actionable; a successful shell exit removes the tab.
  const retryContext = await browser.newContext({ viewport: { width: 1440, height: 960 } });
  await retryContext.addInitScript((projectId) => {
    if (window.top !== window) return;
    localStorage.setItem('ash.last-project', projectId);
  }, fixtureProject.id);
  let rejectConnection = true;
  let failedConnections = 0;
  await retryContext.routeWebSocket(/\/api\/workspace\/terminal/, async (socket) => {
    if (rejectConnection) {
      failedConnections++;
      await socket.close({ code: 1011, reason: 'fixture connection failure' });
    } else socket.connectToServer();
  });
  const retryPage = await retryContext.newPage();
  retryPage.on('pageerror', (error) => errors.push(error.message));
  await retryPage.goto(new URL('/', page.url()).href);
  await waitForApp(retryPage);
  await retryPage.keyboard.press('Control+Backquote');
  await retryPage.getByRole('alert').filter({ hasText: '终端连接已断开' }).waitFor();
  assert.equal(
    await retryPage.getByRole('tab', { name: '终端 1', exact: true }).count(),
    1,
    'Connection failure keeps the tab for retry',
  );
  assert.ok(failedConnections > 1, 'The connection remained unavailable across automatic retries');
  rejectConnection = false;
  await retryPage.getByRole('button', { name: '重新连接', exact: true }).click();
  await retryPage.waitForFunction(
    () => document.querySelector('.terminal-pane')?.dataset.status === 'connected',
  );
  await retryPage.locator('.xterm-helper-textarea:visible').focus();
  await retryPage.keyboard.type('exit');
  await retryPage.keyboard.press('Enter');
  await retryPage.locator('.terminal-dock').waitFor({ state: 'detached' });
  await retryContext.close();
  // Bound DOM growth independently for large patches and large directories.
  await page.setViewportSize({ width: 1440, height: 960 });
  await writeFile(
    `${directory}/large.txt`,
    Array.from({ length: 4000 }, (_, i) => `line ${i + 1}${i === 0 ? ' ' + 'x'.repeat(512) : ''}`).join(
      '\n',
    ) + '\n',
  );
  await tab('Git').click();
  await tab('工作区').click();
  await page.getByRole('button', { name: '刷新 Git 状态', exact: true }).click();
  await page.waitForFunction(() => !document.querySelector('[aria-label="刷新 Git 状态"]').disabled);
  const changesTree = page.getByRole('tree', { name: 'Git 更改' });
  await changesTree.getByRole('treeitem').first().focus();
  await page.keyboard.press('End');
  await page.getByRole('treeitem', { name: 'large.txt', exact: true }).click();
  await diff().locator('[data-line-type="change-addition"]').first().waitFor();
  assert.equal(await changesTree.isVisible(), true, 'Selecting a diff retains the Git tree');
  const wrappedDiff = diff().locator('[data-overflow="wrap"]');
  assert.ok(
    await wrappedDiff.first().evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
    'Diff wraps without a horizontal scroll range',
  );
  assert.ok(
    (await diff().locator('[data-column-number]').count()) > 0,
    'Diff retains its original line numbers',
  );
  await page.getByRole('button', { name: '并排显示差异' }).click();
  await diff().locator('[data-diff-type="split"][data-overflow="wrap"]').waitFor();
  assert.ok(
    await wrappedDiff.first().evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
    'Both sides of a split diff wrap within the pane',
  );
  await page.getByRole('button', { name: '并排显示差异' }).click();
  assert.ok(
    (await diff().locator('[data-line-type]').count()) < 600,
    'A 4000-line diff renders a bounded viewport',
  );
  await diff().evaluate((node) => (node.scrollTop = node.scrollHeight));
  await diff()
    .locator('[data-line-type="change-addition"]')
    .filter({ hasText: /^line 4000\s*$/ })
    .first()
    .waitFor();
  await tab('文件').click();
  await page.getByRole('button', { name: '刷新文件列表', exact: true }).click();
  await page.getByRole('treeitem', { name: 'large.txt', exact: true }).click();
  await source().locator('[data-content]').first().waitFor();
  await source().locator('[data-content] [data-line="1"]').waitFor({ state: 'visible' });
  assert.ok(
    await source()
      .locator('[data-overflow="wrap"]')
      .first()
      .evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
    'Source wraps without a horizontal scroll range',
  );
  assert.equal(
    (await source().locator('[data-column-number]').first().innerText()).trim(),
    '1',
    'Wrapping preserves the original source line number',
  );
  await page.waitForFunction(() => {
    const host = [...document.querySelectorAll('.source-view')]
      .find((node) => node.offsetParent)
      ?.querySelector('diffs-container');
    return (
      (host?.shadowRoot?.querySelector('[data-content] [data-line="1"]')?.getBoundingClientRect().height ??
        0) > 44
    );
  });
  assert.ok(
    (await source().locator('[data-line]').count()) < 600,
    'Large source files also render a bounded viewport',
  );
  await source().evaluate((node) => (node.scrollTop = node.scrollHeight));
  await source().locator('[data-content]').filter({ hasText: 'line 4000' }).first().waitFor();
  const largeDirectory = `${directory}/generated`;
  await mkdir(largeDirectory, { recursive: true });
  await Promise.all(
    Array.from({ length: 600 }, (_, i) =>
      writeFile(`${largeDirectory}/file-${String(i).padStart(3, '0')}.ts`, 'export {};\n'),
    ),
  );
  await tab('文件').click();
  await page.getByRole('button', { name: '刷新文件列表', exact: true }).click();
  await page.getByRole('treeitem', { name: 'generated', exact: true }).click();
  await page.getByRole('treeitem', { name: 'file-000.ts', exact: true }).waitFor();
  const fileTree = page.getByRole('tree', { name: '项目文件' });
  assert.ok(
    (await fileTree.getByRole('treeitem').count()) < 100,
    'A 600-file folder renders a bounded viewport',
  );
  await page.getByRole('treeitem', { name: 'generated', exact: true }).focus();
  await page.keyboard.press('End');
  await page.getByRole('treeitem', { name: 'large.txt', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log(
    'Compact aligned headers, right-aligned Git refresh, terminal without duplicate toolbar, resizable sidebars, side-by-side file/Git trees and wrapped details with retained viewers, message file/URL links and desktop/mobile line positioning, staged/working Git diffs, bottom terminals, shortcuts/focus/multi-terminal keepalive, PTY input/resize/Ctrl+C/automatic-exit/error-retry/cleanup, themes and responsive layouts passed',
  );
} catch (error) {
  console.error(
    await page.evaluate(() => ({
      active: document.activeElement?.getAttribute('aria-label'),
      terminals: [...document.querySelectorAll('.terminal-pane')].map((node) => ({
        status: node.dataset.status,
        text: window.terminalOutput.get(node.querySelector('.terminal-host'))?.slice(-1200),
      })),
    })),
  );
  throw error;
} finally {
  await browser.close();
}
